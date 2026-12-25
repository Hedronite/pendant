//! Offline native Note Reader and Quick Capture pages (split from `view.rs`
//! so every module stays comfortably under 1000 lines).

use std::rc::Rc;
use std::sync::Arc;

use nsh_base::nav_page;
use nsh_core::prelude::*;

#[cfg(target_os = "android")]
use crate::folders::{FolderError, VaultAccess};
use crate::net::live::spawn_detached;
use crate::net::pair::off_thread;
use crate::notes::model::{
    link_label, navigable_link_target, preview_body, today_ymd, validate_capture_form,
    CaptureDraft, DEFAULT_INBOX,
};
use crate::notes::state::{capture_status_label, format_capture_error, CaptureStatus};
use crate::notes::view::{
    action_pill, current_session, lock_store, styled_input, worker_msg, Session, SharedStore,
};
use crate::theme;
use crate::{Nav, NoteDetail, NoteLink, Route};

fn link_pill(nav: Nav, link: &NoteLink) -> impl IntoElement {
    let label = link_label(link);
    if let Some(target) = navigable_link_target(link) {
        return text(label)
            .text_size(px(12.0))
            .text_color(rgb(theme::TEAL))
            .on_press(move || nav.push(Route::Note(target.clone())))
            .role(AccessibilityRole::Button)
            .into_element();
    }
    text(label)
        .text_size(px(12.0))
        .text_color(rgb(theme::DIM))
        .into_element()
}

fn link_section(nav: Nav, heading: &'static str, links: Vec<NoteLink>) -> impl IntoElement {
    let mut pills = view().flex_row().gap_3();
    for link in links {
        pills = pills.child(link_pill(nav, &link));
    }
    view()
        .flex_col()
        .gap_2()
        .child(
            text(heading)
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(theme::DIM)),
        )
        .child(pills)
}

fn read_note_locked(store: &SharedStore, rel_path: &str) -> Result<NoteDetail, String> {
    lock_store(store)
        .map_err(|e| e.to_string())?
        .read_note(rel_path)
        .map_err(|e| e.to_string())
}

fn load_note_detail(
    rel_path: String,
    detail: Signal<Option<NoteDetail>>,
    err_msg: Signal<String>,
    page: Owner,
) {
    let Some(session) = current_session() else {
        err_msg.set("No vault connected.".into());
        return;
    };
    let store = Arc::clone(&session.store);
    spawn_detached(async move {
        let res = worker_msg(off_thread(move || read_note_locked(&store, &rel_path)).await);
        apply_note_detail(detail, err_msg, page, res);
    });
}

fn apply_note_detail(
    detail: Signal<Option<NoteDetail>>,
    err_msg: Signal<String>,
    page: Owner,
    res: Result<NoteDetail, String>,
) {
    if page.is_live() {
        set_note_detail_live(detail, err_msg, res);
    }
}

fn set_note_detail_live(
    detail: Signal<Option<NoteDetail>>,
    err_msg: Signal<String>,
    res: Result<NoteDetail, String>,
) {
    res.map_or_else(
        |msg| err_msg.set(msg),
        |loaded| {
            err_msg.set(String::new());
            detail.set(Some(loaded));
        },
    );
}

fn reader_body(nav: Nav, detail: NoteDetail) -> impl IntoElement {
    let preview = preview_body(&detail.body);
    let notice = if preview.truncated {
        "Note truncated for display."
    } else {
        ""
    };
    view()
        .flex_col()
        .gap_3()
        .p_4()
        .child(
            text(detail.title)
                .text_size(px(20.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(theme::TEXT)),
        )
        .child(
            text(detail.rel_path)
                .text_size(px(12.0))
                .text_color(rgb(theme::DIM)),
        )
        .child(
            text(preview.text)
                .text_size(px(15.0))
                .text_color(rgb(theme::TEXT)),
        )
        .child(
            text(notice)
                .text_size(px(12.0))
                .text_color(rgb(theme::GOLD)),
        )
        .child(link_section(nav, "Links", detail.links))
        .child(link_section(nav, "Backlinks", detail.backlinks))
}

pub(super) fn note_reader(nav: Nav, rel_path: String) -> NavPage {
    let page = Owner::current();
    let detail = signal(None::<NoteDetail>);
    let err_msg = signal(String::from("Loading note…"));
    load_note_detail(rel_path.clone(), detail, err_msg, page);
    nav_page().title(rel_path).bg(rgb(theme::GRAPHITE)).child(
        scroll()
            .flex_1()
            .child(when(
                move || !err_msg.get().is_empty(),
                move || {
                    text(move || err_msg.get())
                        .text_size(px(14.0))
                        .text_color(rgb(theme::DIM))
                        .p_4()
                },
            ))
            .child(each(
                move || detail.get().into_iter().collect::<Vec<_>>(),
                |d: &NoteDetail| d.rel_path.clone(),
                move |d, _| reader_body(nav, d.get()),
            )),
    )
}

#[derive(Clone, Copy)]
struct CaptureSignals {
    title: Signal<String>,
    body: Signal<String>,
    status: Signal<CaptureStatus>,
    page: Owner,
}

fn capture_locked(store: &SharedStore, draft: &CaptureDraft, date: &str) -> Result<String, String> {
    lock_store(store)
        .map_err(|e| e.to_string())?
        .capture(&draft.title, draft.body.as_deref(), date)
        .map(|c| c.note.path)
        .map_err(|e| format_capture_error(&e))
}

fn submit_capture(cap: CaptureSignals) {
    validate_capture_form(
        &cap.title.get_untracked(),
        &cap.body.get_untracked(),
        DEFAULT_INBOX,
    )
    .map_or_else(
        |msg| cap.status.set(CaptureStatus::Refused(msg)),
        |draft| submit_capture_draft(cap, draft),
    );
}

fn submit_capture_draft(cap: CaptureSignals, draft: CaptureDraft) {
    let Some(session) = current_session() else {
        return cap
            .status
            .set(CaptureStatus::Refused("Connect a vault first.".into()));
    };
    if session.grant.is_writable() {
        dispatch_capture(cap, session, draft);
    } else {
        cap.status
            .set(CaptureStatus::Refused("Vault is read-only.".into()));
    }
}

fn dispatch_capture(cap: CaptureSignals, session: Rc<Session>, draft: CaptureDraft) {
    cap.status.set(CaptureStatus::Saving);
    let date = today_ymd();
    let store = Arc::clone(&session.store);
    spawn_detached(async move {
        let res = worker_msg(off_thread(move || capture_locked(&store, &draft, &date)).await);
        finish_capture(cap, &session, res);
    });
}

fn finish_capture(cap: CaptureSignals, session: &Session, res: Result<String, String>) {
    res.map_or_else(
        |msg| set_capture_status(cap, CaptureStatus::Refused(msg)),
        |rel_path| write_back_if_android(cap, session, rel_path),
    );
}

fn set_capture_status(cap: CaptureSignals, next: CaptureStatus) {
    if cap.page.is_live() {
        cap.status.set(next);
    }
}

#[cfg(target_os = "android")]
fn write_back_if_android(cap: CaptureSignals, session: &Session, rel_path: String) {
    let Some(vault) = session.vault.as_ref().map(Rc::clone) else {
        return set_capture_status(cap, CaptureStatus::Saved { rel_path });
    };
    write_back_with_vault(cap, vault, rel_path);
}

#[cfg(target_os = "android")]
fn write_back_with_vault(cap: CaptureSignals, vault: Rc<VaultAccess>, rel_path: String) {
    let Some((inbox, filename)) = crate::notes::model::split_capture_rel(&rel_path) else {
        return set_capture_status(cap, CaptureStatus::Saved { rel_path });
    };
    let full = vault.vault_dir().join(&rel_path);
    spawn_detached(async move {
        let text = match std::fs::read_to_string(&full) {
            Ok(t) => t,
            Err(e) => {
                let msg = format!("Read-back failed ({:?}).", e.kind());
                return set_capture_status(cap, CaptureStatus::Refused(msg));
            }
        };
        finish_write_back(
            cap,
            vault.write_back_capture(&inbox, &filename, &text).await,
            rel_path,
        );
    });
}

#[cfg(target_os = "android")]
fn finish_write_back(cap: CaptureSignals, res: Result<(), FolderError>, rel_path: String) {
    if let Err(err) = res {
        set_capture_status(cap, CaptureStatus::Refused(err.to_string()));
    } else {
        set_capture_status(cap, CaptureStatus::Saved { rel_path });
    }
}

#[cfg(not(target_os = "android"))]
fn write_back_if_android(cap: CaptureSignals, _session: &Session, rel_path: String) {
    set_capture_status(cap, CaptureStatus::Saved { rel_path });
}

fn capture_form(cap: CaptureSignals) -> impl IntoElement {
    view()
        .flex_1()
        .flex_col()
        .gap_3()
        .p_4()
        .bg(rgb(theme::GRAPHITE))
        .child(
            text(format!("Bucket: {DEFAULT_INBOX}/ · {}", today_ymd()))
                .text_size(px(12.0))
                .text_color(rgb(theme::DIM)),
        )
        .child(
            styled_input("capture-title", "Note title")
                .on_change(move |t: &str| cap.title.set(t.to_owned())),
        )
        .child(
            styled_input("capture-body", "Write note body…")
                .multiline(true)
                .flex_1()
                .on_change(move |b: &str| cap.body.set(b.to_owned())),
        )
        .child(action_pill(
            "capture-save",
            "Save Note",
            theme::TEAL,
            move || submit_capture(cap),
        ))
        .child(
            text(move || capture_status_label(&cap.status.get()))
                .test_id("capture-status")
                .text_size(px(13.0))
                .text_color(rgb(theme::GOLD)),
        )
}

pub(super) fn note_capture(_nav: Nav) -> NavPage {
    let cap = CaptureSignals {
        title: signal(String::new()),
        body: signal(String::new()),
        status: signal(CaptureStatus::Idle),
        page: Owner::current(),
    };
    nav_page()
        .title("Quick Capture")
        .bg(rgb(theme::GRAPHITE))
        .child(capture_form(cap))
}
