//! Thin offline native `nsh` pages for Notes Home, Reader, Quick Capture,
//! and the deterministic `notes-fixture` verification route.
//!
//! Zero network, HTTP, WebSocket, or WebView egress. Pure logic lives in
//! `model`, `state`, and `fixture` (`>=90%` covered); every function here
//! stays at `CC <= 2` so CRAP stays `<= 6` even at `0%` host coverage.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use nsh_base::nav_page;
use nsh_core::element::input;
use nsh_core::prelude::*;

use crate::folders::{self, FolderError, VaultAccess};
use crate::net::live::{spawn_detached, trace};
use crate::net::pair::off_thread;
use crate::notes::fixture::{format_fixture_log, run_fixture_self_check, seed_fixture_vault};
use crate::notes::model::{flatten_folder_rows, sort_recents, FolderRow, DEFAULT_INBOX};
use crate::notes::state::{vault_status_label, NotesTab, SearchItem, VaultStatus};
use crate::notes::view_pages::{note_capture, note_reader};
use crate::theme;
use crate::{Config, Nav, NoteSummary, Route, Store, StoreError};

const REFRESH_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_DOCS: u32 = 500;
const MAX_SEARCH_HITS: u32 = 50;
const WORKER_START_ERR: &str = "notes worker failed to start";

pub(super) type SharedStore = Arc<Mutex<Store>>;
type Opened = (SharedStore, Arc<RefreshTick>, u64, Vec<NoteSummary>);
type FixtureLoaded = (Opened, String);

#[derive(Clone, Copy)]
enum RefreshKind {
    Launch,
    Foreground,
}

#[derive(Clone, Copy)]
pub(super) enum WriteGrant {
    ReadOnly,
    ReadWrite,
}

impl WriteGrant {
    fn from_vault(vault: &VaultAccess) -> Self {
        if vault.writable() {
            Self::ReadWrite
        } else {
            Self::ReadOnly
        }
    }

    pub(super) fn is_writable(self) -> bool {
        matches!(self, Self::ReadWrite)
    }
}

#[derive(Clone, Copy)]
enum LoadOrigin {
    Restore,
    Pick,
}

#[derive(Default)]
struct RefreshTick {
    gen: Mutex<u64>,
    cv: Condvar,
}

impl RefreshTick {
    fn bump(&self) {
        if let Ok(mut guard) = self.gen.lock() {
            *guard = guard.saturating_add(1);
            self.cv.notify_all();
        }
    }

    fn current(&self) -> u64 {
        self.gen.lock().map_or(0, |g| *g)
    }

    fn wait_after(&self, before: u64) {
        if let Ok(guard) = self.gen.lock() {
            drop(
                self.cv
                    .wait_timeout_while(guard, REFRESH_TIMEOUT, |g| *g <= before),
            );
        }
    }
}

pub(super) struct Session {
    pub(super) vault: Option<Rc<VaultAccess>>,
    pub(super) store: SharedStore,
    tick: Arc<RefreshTick>,
    pub(super) grant: WriteGrant,
}

thread_local! {
    static SESSION: RefCell<Option<Rc<Session>>> = const { RefCell::new(None) };
}

pub(super) fn current_session() -> Option<Rc<Session>> {
    SESSION.with(|slot| slot.borrow().clone())
}

fn set_session(session: Rc<Session>) {
    SESSION.with(|slot| *slot.borrow_mut() = Some(session));
}

#[derive(Clone, Copy)]
struct HomeSignals {
    status: Signal<VaultStatus>,
    tab: Signal<NotesTab>,
    folder: Signal<String>,
    query: Signal<String>,
    results: Signal<Vec<SearchItem>>,
    docs: Signal<Vec<NoteSummary>>,
    banner: Signal<Option<String>>,
    page: Owner,
    nav: Nav,
}

impl HomeSignals {
    fn new(nav: Nav) -> Self {
        Self {
            status: signal(VaultStatus::Unlinked),
            tab: signal(NotesTab::Recents),
            folder: signal(String::new()),
            query: signal(String::new()),
            results: signal(Vec::new()),
            docs: signal(Vec::new()),
            banner: signal(None),
            page: Owner::current(),
            nav,
        }
    }
}

fn worker_err<T>(opt: Option<Result<T, StoreError>>) -> Result<T, StoreError> {
    opt.unwrap_or_else(|| Err(StoreError::Worker(WORKER_START_ERR.into())))
}

pub(super) fn worker_msg<T>(opt: Option<Result<T, String>>) -> Result<T, String> {
    opt.unwrap_or_else(|| Err(WORKER_START_ERR.into()))
}

pub(super) fn lock_store(
    store: &SharedStore,
) -> Result<std::sync::MutexGuard<'_, Store>, StoreError> {
    store
        .lock()
        .map_err(|e| StoreError::Worker(format!("store lock failed: {e}")))
}

/// Dispatches any Notes [`Route`] to its native offline page.
pub fn open_notes_page(nav: Nav, route: Route) -> NavPage {
    if let Route::Note(rel_path) = route {
        return note_reader(nav, rel_path);
    }
    open_non_reader(nav, &route)
}

fn open_non_reader(nav: Nav, route: &Route) -> NavPage {
    if matches!(route, Route::NoteCapture) {
        return note_capture(nav);
    }
    open_home_variant(nav, route)
}

fn open_home_variant(nav: Nav, route: &Route) -> NavPage {
    if matches!(route, Route::NotesFixture) {
        notes_fixture_home(nav)
    } else {
        notes_home(nav)
    }
}

fn open_store_with_tick(vault_dir: PathBuf) -> Result<(SharedStore, Arc<RefreshTick>), StoreError> {
    let tick = Arc::new(RefreshTick::default());
    let cb_tick = Arc::clone(&tick);
    let cfg = Config {
        vault: vault_dir,
        inbox: DEFAULT_INBOX.to_owned(),
    };
    let store = Store::open(cfg, Box::new(move |_, _| cb_tick.bump()))?;
    Ok((Arc::new(Mutex::new(store)), tick))
}

fn trigger_refresh(guard: &Store, kind: RefreshKind) -> Result<(), StoreError> {
    if matches!(kind, RefreshKind::Launch) {
        guard.launched()
    } else {
        guard.foregrounded()
    }
}

fn fetch_snapshot(
    store: &SharedStore,
    tick: &Arc<RefreshTick>,
    kind: RefreshKind,
) -> Result<(u64, Vec<NoteSummary>), StoreError> {
    let before = tick.current();
    let guard = lock_store(store)?;
    trigger_refresh(&guard, kind)?;
    tick.wait_after(before);
    Ok((
        guard.health()?.documents_indexed,
        guard.list_documents(None, MAX_DOCS)?,
    ))
}

fn apply_linked(home: HomeSignals, grant: WriteGrant, count: u64, docs: Vec<NoteSummary>) {
    home.docs.set(docs);
    home.status.set(VaultStatus::Linked {
        notes: count,
        writable: grant.is_writable(),
        syncing: false,
    });
}

fn apply_snapshot(
    home: HomeSignals,
    grant: WriteGrant,
    res: Result<(u64, Vec<NoteSummary>), StoreError>,
) {
    if home.page.is_live() {
        apply_snapshot_live(home, grant, res);
    }
}

fn apply_snapshot_live(
    home: HomeSignals,
    grant: WriteGrant,
    res: Result<(u64, Vec<NoteSummary>), StoreError>,
) {
    res.map_or_else(
        |err| home.status.set(VaultStatus::Error(err.to_string())),
        |(count, docs)| apply_linked(home, grant, count, docs),
    );
}

fn open_store_and_load(vault_dir: PathBuf) -> Result<Opened, StoreError> {
    let (store, tick) = open_store_with_tick(vault_dir)?;
    let (count, docs) = fetch_snapshot(&store, &tick, RefreshKind::Launch)?;
    Ok((store, tick, count, docs))
}

fn attach_vault(home: HomeSignals, vault: VaultAccess) {
    let grant = WriteGrant::from_vault(&vault);
    let vault_dir = vault.vault_dir().to_path_buf();
    let vault = Rc::new(vault);
    spawn_detached(async move {
        let opened = worker_err(off_thread(move || open_store_and_load(vault_dir)).await);
        finish_attach(home, vault, grant, opened);
    });
}

fn finish_attach(
    home: HomeSignals,
    vault: Rc<VaultAccess>,
    grant: WriteGrant,
    opened: Result<Opened, StoreError>,
) {
    opened.map_or_else(
        |err| apply_snapshot(home, grant, Err(err)),
        |bundle| commit_attach(home, vault, grant, bundle),
    );
}

fn commit_attach(home: HomeSignals, vault: Rc<VaultAccess>, grant: WriteGrant, bundle: Opened) {
    let (store, tick, count, docs) = bundle;
    set_session(Rc::new(Session {
        vault: Some(vault),
        store,
        tick,
        grant,
    }));
    apply_snapshot(home, grant, Ok((count, docs)));
}

fn set_unlinked_if_live(home: HomeSignals) {
    if home.page.is_live() {
        home.status.set(VaultStatus::Unlinked);
    }
}

fn show_vault_error(home: HomeSignals, err: &FolderError, origin: LoadOrigin) {
    if home.page.is_live() {
        set_vault_error_live(home, err, origin);
    }
}

fn set_vault_error_live(home: HomeSignals, err: &FolderError, origin: LoadOrigin) {
    let next = if matches!(origin, LoadOrigin::Restore) {
        VaultStatus::Unlinked
    } else {
        VaultStatus::Error(err.to_string())
    };
    home.status.set(next);
}

fn handle_vault_result(
    home: HomeSignals,
    res: Result<VaultAccess, FolderError>,
    origin: LoadOrigin,
) {
    res.map_or_else(
        |err| handle_vault_err(home, &err, origin),
        |vault| attach_vault(home, vault),
    );
}

fn handle_vault_err(home: HomeSignals, err: &FolderError, origin: LoadOrigin) {
    if matches!(err, FolderError::Cancelled) {
        set_unlinked_if_live(home);
    } else {
        show_vault_error(home, err, origin);
    }
}

fn restore_vault(home: HomeSignals) {
    home.status.set(VaultStatus::Loading);
    spawn_detached(async move {
        handle_vault_result(home, folders::remembered_vault().await, LoadOrigin::Restore);
    });
}

fn pick_new_vault(home: HomeSignals) {
    home.banner.set(None);
    home.status.set(VaultStatus::Loading);
    spawn_detached(async move {
        handle_vault_result(home, folders::pick_vault().await, LoadOrigin::Pick);
    });
}

fn mark_syncing(home: HomeSignals, grant: WriteGrant) {
    home.status.update(|st| {
        if let VaultStatus::Linked { notes, .. } = *st {
            *st = VaultStatus::Linked {
                notes,
                writable: grant.is_writable(),
                syncing: true,
            };
        }
    });
}

fn sync_vault(home: HomeSignals) {
    let Some(session) = current_session() else {
        return;
    };
    run_sync(home, session);
}

fn run_sync(home: HomeSignals, session: Rc<Session>) {
    mark_syncing(home, session.grant);
    spawn_detached(async move {
        let sync_res = sync_session_vault(&session).await;
        finish_sync(home, &session, &sync_res);
    });
}

async fn sync_session_vault(session: &Session) -> Result<folders::SyncStats, FolderError> {
    if let Some(v) = &session.vault {
        v.sync().await
    } else {
        Ok(folders::SyncStats::default())
    }
}

fn report_sync_err(home: HomeSignals, sync_res: &Result<folders::SyncStats, FolderError>) {
    if let Err(err) = sync_res {
        set_banner_if_live(home, format!("Sync failed: {err}"));
    }
}

fn set_banner_if_live(home: HomeSignals, msg: String) {
    if home.page.is_live() {
        home.banner.set(Some(msg));
    }
}

fn finish_sync(
    home: HomeSignals,
    session: &Session,
    sync_res: &Result<folders::SyncStats, FolderError>,
) {
    report_sync_err(home, sync_res);
    let store = Arc::clone(&session.store);
    let tick = Arc::clone(&session.tick);
    let grant = session.grant;
    spawn_detached(async move {
        let snap = worker_err(
            off_thread(move || fetch_snapshot(&store, &tick, RefreshKind::Foreground)).await,
        );
        apply_snapshot(home, grant, snap);
    });
}

fn store_search(store: &SharedStore, query: &str) -> Result<Vec<SearchItem>, StoreError> {
    let hits = lock_store(store)?.search(query, MAX_SEARCH_HITS)?;
    Ok(hits
        .into_iter()
        .map(|h| SearchItem::new(h.path, h.title, h.snippet.unwrap_or_default()))
        .collect())
}

fn apply_search_results(
    home: HomeSignals,
    sent_query: &str,
    res: Result<Vec<SearchItem>, StoreError>,
) {
    if is_current_query(home, sent_query) {
        set_search_ok(home, res);
    }
}

fn is_current_query(home: HomeSignals, sent_query: &str) -> bool {
    home.page.is_live() && home.query.get_untracked() == sent_query
}

fn set_search_ok(home: HomeSignals, res: Result<Vec<SearchItem>, StoreError>) {
    if let Ok(items) = res {
        home.results.set(items);
    }
}

fn run_search(home: HomeSignals, raw: &str) {
    let query = raw.to_owned();
    home.query.set(query.clone());
    if query.trim().is_empty() {
        home.results.set(Vec::new());
    } else {
        dispatch_search(home, query);
    }
}

fn dispatch_search(home: HomeSignals, query: String) {
    let Some(session) = current_session() else {
        return;
    };
    let store = Arc::clone(&session.store);
    spawn_detached(async move {
        let q = query.clone();
        let res = worker_err(off_thread(move || store_search(&store, &q)).await);
        apply_search_results(home, &query, res);
    });
}

fn seed_and_check_fixture(vault_dir: &std::path::Path) -> Result<FixtureLoaded, String> {
    seed_fixture_vault(vault_dir)?;
    let (store, tick) = open_store_with_tick(vault_dir.to_path_buf())
        .map_err(|e| format!("fixture open failed: {e}"))?;
    let _ = fetch_snapshot(&store, &tick, RefreshKind::Launch)
        .map_err(|e| format!("fixture load failed: {e}"))?;
    let check = run_check_locked(&store, vault_dir)?;
    let (count, docs) = fetch_snapshot(&store, &tick, RefreshKind::Foreground)
        .map_err(|e| format!("fixture reload failed: {e}"))?;
    Ok(((store, tick, count, docs), format_fixture_log(&check)))
}

fn run_check_locked(
    store: &SharedStore,
    vault_dir: &std::path::Path,
) -> Result<crate::notes::fixture::FixtureCheck, String> {
    let guard = lock_store(store).map_err(|e| e.to_string())?;
    run_fixture_self_check(&guard, vault_dir)
}

fn fixture_vault_dir() -> PathBuf {
    nsh_core::prelude::data_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("notes-fixture-vault")
}

fn finish_fixture_load(home: HomeSignals, loaded: Result<FixtureLoaded, String>) {
    loaded.map_or_else(
        |err| report_fixture_err(home, &err),
        |(bundle, line)| commit_fixture(home, bundle, &line),
    );
}

fn commit_fixture(home: HomeSignals, bundle: Opened, line: &str) {
    let (store, tick, count, docs) = bundle;
    trace(line);
    set_session(Rc::new(Session {
        vault: None,
        store,
        tick,
        grant: WriteGrant::ReadWrite,
    }));
    apply_linked(home, WriteGrant::ReadWrite, count, docs);
}

fn report_fixture_err(home: HomeSignals, err: &str) {
    trace(&format!("notes-ui: fixture error={err}"));
    if home.page.is_live() {
        home.status.set(VaultStatus::Error(err.to_owned()));
    }
}

fn start_fixture_load(home: HomeSignals) {
    home.status.set(VaultStatus::Loading);
    let vault_dir = fixture_vault_dir();
    spawn_detached(async move {
        let loaded = worker_msg(off_thread(move || seed_and_check_fixture(&vault_dir)).await);
        finish_fixture_load(home, loaded);
    });
}

pub(super) fn action_pill(
    id: &'static str,
    label: &'static str,
    color: u32,
    press: impl Fn() + 'static,
) -> impl IntoElement {
    text(label)
        .test_id(id)
        .text_size(px(13.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(color))
        .on_press(press)
        .role(AccessibilityRole::Button)
}

fn list_row(nav: Nav, title: String, subtitle: String, rel_path: String) -> impl IntoElement {
    view()
        .flex_col()
        .gap_1()
        .px_3()
        .py_2()
        .border_b_1()
        .border_color(rgb(theme::LINE))
        .on_press(move || nav.push(Route::Note(rel_path.clone())))
        .role(AccessibilityRole::Button)
        .child(
            text(title)
                .text_size(px(15.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(theme::TEXT)),
        )
        .child(
            text(subtitle)
                .text_size(px(12.0))
                .text_color(rgb(theme::DIM)),
        )
}

fn home_header(home: HomeSignals) -> impl IntoElement {
    view()
        .h(px(48.0))
        .flex_row()
        .items_center()
        .justify_between()
        .border_b_1()
        .border_color(rgb(theme::LINE))
        .bg(rgb(theme::SURFACE))
        .px_4()
        .child(
            text("Notes")
                .text_size(px(17.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(theme::TEXT)),
        )
        .child(
            view()
                .flex_row()
                .gap_3()
                .child(action_pill("notes-sync", "Sync", theme::TEAL, move || {
                    sync_vault(home)
                }))
                .child(action_pill(
                    "notes-capture",
                    "+ Capture",
                    theme::GOLD,
                    move || home.nav.push(Route::NoteCapture),
                )),
        )
}

fn unlinked_panel(home: HomeSignals) -> impl IntoElement {
    view()
        .flex_1()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_3()
        .p_4()
        .child(
            text("Connect a local Markdown vault to search, browse, and capture offline.")
                .text_size(px(14.0))
                .text_color(rgb(theme::DIM)),
        )
        .child(action_pill(
            "notes-connect",
            "Connect Vault",
            theme::TEAL,
            move || pick_new_vault(home),
        ))
}

pub(super) fn styled_input(
    id: &'static str,
    placeholder: &'static str,
) -> nsh_core::element::Input {
    input()
        .test_id(id)
        .placeholder(placeholder)
        .text_size(px(14.0))
        .text_color(rgb(theme::TEXT))
        .bg(rgb(theme::SURFACE))
        .border_1()
        .border_color(rgb(theme::LINE))
        .rounded_md()
        .px_3()
        .py_2()
}

fn search_bar(home: HomeSignals) -> impl IntoElement {
    styled_input("notes-search", "Search notes…")
        .auto_capitalize(AutoCapitalize::None)
        .auto_correct(false)
        .on_change(move |raw: &str| run_search(home, raw))
}

fn tab_bar(home: HomeSignals) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .justify_between()
        .child(
            view()
                .flex_row()
                .gap_3()
                .child(action_pill(
                    "notes-tab-recents",
                    "Recents",
                    theme::TEAL,
                    move || home.tab.set(NotesTab::Recents),
                ))
                .child(action_pill(
                    "notes-tab-folders",
                    "Folders",
                    theme::TEAL,
                    move || home.tab.set(NotesTab::Folders),
                )),
        )
        .child(action_pill(
            "notes-change-vault",
            "Change Vault",
            theme::DIM,
            move || pick_new_vault(home),
        ))
}

fn folder_row(home: HomeSignals, label: String, next: String) -> impl IntoElement {
    view()
        .px_3()
        .py_2()
        .border_b_1()
        .border_color(rgb(theme::LINE))
        .on_press(move || home.folder.set(next.clone()))
        .role(AccessibilityRole::Button)
        .child(text(label).text_size(px(15.0)).text_color(rgb(theme::TEAL)))
}

fn render_folder_item(home: HomeSignals, row: FolderRow) -> impl IntoElement {
    if let FolderRow::Note(note) = row {
        return list_row(home.nav, note.title, note.rel_path.clone(), note.rel_path).into_element();
    }
    render_nav_folder_item(home, row).into_element()
}

fn render_nav_folder_item(home: HomeSignals, row: FolderRow) -> impl IntoElement {
    if let FolderRow::Dir { label, next } = row {
        return folder_row(home, label, next).into_element();
    }
    render_up_item(home, row).into_element()
}

fn render_up_item(home: HomeSignals, row: FolderRow) -> impl IntoElement {
    let parent = if let FolderRow::Up { parent } = row {
        parent
    } else {
        String::new()
    };
    folder_row(home, "..".into(), parent)
}

fn folder_browser(home: HomeSignals) -> impl IntoElement {
    view().flex_col().child(each(
        move || flatten_folder_rows(&home.docs.get(), &home.folder.get()),
        FolderRow::key,
        move |row, _| render_folder_item(home, row.get()),
    ))
}

fn recents_list(home: HomeSignals) -> impl IntoElement {
    view().flex_col().child(each(
        move || sort_recents(&home.docs.get()),
        |n: &NoteSummary| n.rel_path.clone(),
        move |n, _| {
            let n = n.get();
            list_row(home.nav, n.title, n.rel_path.clone(), n.rel_path)
        },
    ))
}

fn search_results_list(home: HomeSignals) -> impl IntoElement {
    view().flex_col().child(each(
        move || home.results.get(),
        |item: &SearchItem| item.rel_path.clone(),
        move |item, _| {
            let item = item.get();
            list_row(home.nav, item.title, item.snippet, item.rel_path)
        },
    ))
}

fn show_tab(home: HomeSignals, tab: NotesTab) -> bool {
    home.query.get().trim().is_empty() && home.tab.get() == tab
}

fn browse_body(home: HomeSignals) -> impl IntoElement {
    view()
        .flex_1()
        .flex_col()
        .gap_3()
        .p_4()
        .child(search_bar(home))
        .child(tab_bar(home))
        .child(
            scroll()
                .flex_1()
                .child(when(
                    move || !home.query.get().trim().is_empty(),
                    move || search_results_list(home),
                ))
                .child(when(
                    move || show_tab(home, NotesTab::Recents),
                    move || recents_list(home),
                ))
                .child(when(
                    move || show_tab(home, NotesTab::Folders),
                    move || folder_browser(home),
                )),
        )
}

fn home_shell(home: HomeSignals) -> NavPage {
    nav_page()
        .title("Notes")
        .header(home_header(home))
        .bg(rgb(theme::GRAPHITE))
        .child(
            view()
                .flex_1()
                .flex_col()
                .bg(rgb(theme::GRAPHITE))
                .child(
                    text(move || vault_status_label(&home.status.get()))
                        .test_id("notes-status")
                        .text_size(px(12.0))
                        .text_color(rgb(theme::DIM))
                        .px_4()
                        .py_2(),
                )
                .child(when(
                    move || home.banner.get().is_some(),
                    move || {
                        text(move || home.banner.get().unwrap_or_default())
                            .text_size(px(12.0))
                            .text_color(rgb(theme::GOLD))
                            .px_4()
                    },
                ))
                .child(when(
                    move || matches!(home.status.get(), VaultStatus::Linked { .. }),
                    move || browse_body(home),
                ))
                .child(when(
                    move || !matches!(home.status.get(), VaultStatus::Linked { .. }),
                    move || unlinked_panel(home),
                )),
        )
}

fn notes_home(nav: Nav) -> NavPage {
    let home = HomeSignals::new(nav);
    restore_vault(home);
    home_shell(home)
}

fn notes_fixture_home(nav: Nav) -> NavPage {
    let home = HomeSignals::new(nav);
    start_fixture_load(home);
    home_shell(home)
}
