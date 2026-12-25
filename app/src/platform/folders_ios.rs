//! iOS `I1`: `UIDocumentPickerViewController` opened in place with RAII scope.
//!
//! `ScopedVault` keeps security-scoped access open across `Store` operations
//! and balances every `startAccessingSecurityScopedResource` with
//! `stopAccessingSecurityScopedResource` in `Drop`. Bookmark files are kept
//! under `data_dir()/d1-folder` (resolved on the engine thread before hopping
//! to UIKit's main thread) and renewed atomically when stale.

use std::cell::RefCell;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};

use objc2::rc::Retained;
use objc2::runtime::{Bool, ProtocolObject};
use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_foundation::{
    NSArray, NSData, NSObject, NSObjectProtocol, NSURLBookmarkCreationOptions,
    NSURLBookmarkResolutionOptions, NSURL,
};
use objc2_ui_kit::{
    UIApplication, UIDocumentPickerDelegate, UIDocumentPickerViewController, UIViewController,
    UIWindowScene,
};
use objc2_uniform_type_identifiers::{UTType, UTTypeFolder};

use super::{count_tree, kept_file, FolderError, FolderReport, SyncStats, VaultAccess};

type Outcome = Result<FolderReport, FolderError>;
type VaultMeta = Result<(PathBuf, bool, bool, u64), FolderError>;

static NEXT_SCOPE_ID: AtomicU64 = AtomicU64::new(1);

/// Active security-scoped `NSURL` retained on the main thread.
struct MainScope {
    url: Retained<NSURL>,
    scoped: bool,
}

impl Drop for MainScope {
    fn drop(&mut self) {
        if self.scoped {
            // SAFETY: balances the `startAccessingSecurityScopedResource` call
            // recorded when this `MainScope` was constructed.
            unsafe { self.url.stopAccessingSecurityScopedResource() };
        }
    }
}

thread_local! {
    /// Live delegate while the picker sheet is presented.
    static PENDING: RefCell<Option<Retained<Delegate>>> = const { RefCell::new(None) };
    /// Active security-scoped URLs kept on the main thread (`NSURL` is not `Send`).
    static ACTIVE_SCOPES: RefCell<Vec<(u64, MainScope)>> = const { RefCell::new(Vec::new()) };
}

fn register_scope(
    url: Retained<NSURL>,
    keep: Option<&Path>,
) -> Result<(u64, PathBuf, bool), FolderError> {
    // SAFETY: live file URL from the document picker or a resolved bookmark.
    let scoped = unsafe { url.startAccessingSecurityScopedResource() };
    let path_ns = url.path();
    let scope = MainScope { url, scoped };
    let Some(path_ns) = path_ns else {
        drop(scope);
        return Err(FolderError::Platform("the picked URL has no path".into()));
    };
    let persisted = keep.is_some_and(|file| keep_bookmark(&scope.url, file).is_ok());
    let id = NEXT_SCOPE_ID.fetch_add(1, Ordering::Relaxed);
    let path = PathBuf::from(path_ns.to_string());
    ACTIVE_SCOPES.with(|scopes| scopes.borrow_mut().push((id, scope)));
    Ok((id, path, persisted))
}

fn release_scope(id: u64) {
    drop(nsh_core::prelude::run_on_main_thread(move || {
        ACTIVE_SCOPES.with(|scopes| scopes.borrow_mut().retain(|(entry_id, _)| *entry_id != id));
    }));
}

/// RAII handle releasing the main-thread security-scoped URL when dropped.
pub(super) struct VaultGuard {
    scope_id: u64,
}

impl fmt::Debug for VaultGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopedVault")
            .field("scope_id", &self.scope_id)
            .finish()
    }
}

impl Drop for VaultGuard {
    fn drop(&mut self) {
        release_scope(self.scope_id);
    }
}

type ReplyFn = Box<dyn FnOnce(Option<Retained<NSURL>>, Option<&Path>)>;

struct Ivars {
    reply: RefCell<Option<ReplyFn>>,
    /// Bookmark destination resolved on the engine thread before opening UIKit.
    keep: Option<PathBuf>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PendantFolderPicker"]
    #[ivars = Ivars]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl UIDocumentPickerDelegate for Delegate {
        #[unsafe(method(documentPicker:didPickDocumentsAtURLs:))]
        fn did_pick(&self, _picker: &UIDocumentPickerViewController, urls: &NSArray<NSURL>) {
            let keep = self.ivars().keep.as_deref();
            self.finish_pick(urls.firstObject(), keep);
        }

        #[unsafe(method(documentPickerWasCancelled:))]
        fn cancelled(&self, _picker: &UIDocumentPickerViewController) {
            self.finish_cancelled();
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker, reply: ReplyFn, keep: Option<PathBuf>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            reply: RefCell::new(Some(reply)),
            keep,
        });
        // SAFETY: NSObject's init on a freshly allocated instance.
        unsafe { msg_send![super(this), init] }
    }

    fn finish_pick(&self, url: Option<Retained<NSURL>>, keep: Option<&Path>) {
        if let Some(reply) = self.ivars().reply.borrow_mut().take() {
            reply(url, keep);
        }
        PENDING.with(|pending| pending.borrow_mut().take());
    }

    fn finish_cancelled(&self) {
        if let Some(reply) = self.ivars().reply.borrow_mut().take() {
            reply(None, None);
        }
        PENDING.with(|pending| pending.borrow_mut().take());
    }
}

fn report_reply(tx: Sender<Outcome>) -> ReplyFn {
    Box::new(move |url, keep| {
        let outcome = url.map_or(Err(FolderError::Cancelled), |u| look(&u, keep));
        tx.send(outcome).ok();
    })
}

fn vault_reply(tx: Sender<VaultMeta>) -> ReplyFn {
    Box::new(move |url, keep| {
        let outcome = url.map_or(Err(FolderError::Cancelled), |u| {
            register_scope(u, keep).map(|(id, path, persisted)| (path, persisted, false, id))
        });
        tx.send(outcome).ok();
    })
}

fn restore_vault_scope(bytes: &[u8], file: &Path) -> VaultMeta {
    let (url, is_stale) = resolve_bookmark(bytes)?;
    register_scope(url, is_stale.then_some(file)).map(|(id, path, _)| (path, true, true, id))
}

/// Counts the folder at `url` inside its security scope (D1 probe).
fn look(url: &NSURL, keep: Option<&Path>) -> Outcome {
    // SAFETY: live file URL from the picker or a resolved bookmark.
    let scoped = unsafe { url.startAccessingSecurityScopedResource() };
    let outcome = (|| {
        let path = url
            .path()
            .ok_or_else(|| FolderError::Platform("the picked URL has no path".into()))?;
        let mut report = count_tree(Path::new(&path.to_string()))
            .map_err(|err| FolderError::Platform(err.kind().to_string()))?;
        if let Some(file) = keep {
            report.persisted = keep_bookmark(url, file).is_ok();
        }
        Ok(report)
    })();
    if scoped {
        // SAFETY: balances the start above.
        unsafe { url.stopAccessingSecurityScopedResource() };
    }
    outcome
}

/// Writes bookmark bytes atomically via sibling temp file + rename.
fn keep_bookmark(url: &NSURL, file: &Path) -> Result<(), FolderError> {
    let data = url
        .bookmarkDataWithOptions_includingResourceValuesForKeys_relativeToURL_error(
            NSURLBookmarkCreationOptions(0),
            None,
            None,
        )
        .map_err(|err| FolderError::Platform(err.localizedDescription().to_string()))?;
    let dir = file.parent();
    if let Some(dir) = dir {
        std::fs::create_dir_all(dir)
            .map_err(|err| FolderError::Platform(err.kind().to_string()))?;
    }
    let tmp = file.with_extension("tmp");
    std::fs::write(&tmp, data.to_vec())
        .map_err(|err| FolderError::Platform(err.kind().to_string()))?;
    std::fs::rename(&tmp, file).map_err(|err| FolderError::Platform(err.kind().to_string()))
}

fn presenter(mtm: MainThreadMarker) -> Option<Retained<UIViewController>> {
    let app = UIApplication::sharedApplication(mtm);
    let scenes = app.connectedScenes();
    let window = scenes
        .allObjects()
        .iter()
        .filter_map(|scene| scene.downcast::<UIWindowScene>().ok())
        .find_map(|scene| scene.keyWindow().or_else(|| scene.windows().firstObject()))?;
    let mut top = window.rootViewController()?;
    while let Some(next) = top.presentedViewController() {
        top = next;
    }
    Some(top)
}

async fn present_picker(
    make_reply: impl FnOnce() -> ReplyFn + Send + 'static,
    keep: Option<PathBuf>,
) -> Result<(), FolderError> {
    let shown = nsh_core::prelude::run_on_main_thread(move || {
        let Some(mtm) = MainThreadMarker::new() else {
            return Err(FolderError::Platform("not on the main thread".into()));
        };
        let presenter =
            presenter(mtm).ok_or(FolderError::Platform("no window to present from".into()))?;
        // SAFETY: framework constant alive for the process lifetime.
        let folder: &UTType = unsafe { UTTypeFolder };
        let types = NSArray::from_slice(&[folder]);
        let picker = UIDocumentPickerViewController::initForOpeningContentTypes(
            UIDocumentPickerViewController::alloc(mtm),
            &types,
        );
        picker.setAllowsMultipleSelection(false);
        let delegate = Delegate::new(mtm, make_reply(), keep);
        picker.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        PENDING.with(|pending| *pending.borrow_mut() = Some(delegate));
        presenter.presentViewController_animated_completion(&picker, true, None);
        Ok(())
    })
    .await
    .map_err(|err| FolderError::Platform(format!("{err:?}")))?;
    shown
}

pub(super) async fn pick() -> Outcome {
    let keep = kept_file();
    let (tx, rx) = mpsc::channel::<Outcome>();
    present_picker(move || report_reply(tx), keep).await?;
    wait(rx).await
}

pub(super) async fn pick_vault() -> Result<VaultAccess, FolderError> {
    let keep = kept_file();
    let (tx, rx) = mpsc::channel::<VaultMeta>();
    present_picker(move || vault_reply(tx), keep).await?;
    let (path, persisted, restored, scope_id) = wait(rx).await?;
    Ok(VaultAccess {
        vault_dir: path,
        writable: true,
        persisted,
        restored,
        guard: VaultGuard { scope_id },
    })
}

fn resolve_bookmark(bytes: &[u8]) -> Result<(Retained<NSURL>, bool), FolderError> {
    let data = NSData::with_bytes(bytes);
    let mut stale = Bool::NO;
    // SAFETY: `stale` is a live mutable `Bool` for the duration of the call.
    let url = unsafe {
        NSURL::URLByResolvingBookmarkData_options_relativeToURL_bookmarkDataIsStale_error(
            &data,
            NSURLBookmarkResolutionOptions(0),
            None,
            &mut stale,
        )
    };
    url.map(|u| (u, stale.as_bool()))
        .map_err(|_err| FolderError::NothingKept)
}

pub(super) async fn remembered() -> Outcome {
    let file = kept_file().ok_or(FolderError::NothingKept)?;
    let bytes = std::fs::read(&file).map_err(|_err| FolderError::NothingKept)?;
    let (tx, rx) = mpsc::channel::<Outcome>();
    drop(
        nsh_core::prelude::run_on_main_thread(move || {
            let outcome = match resolve_bookmark(&bytes) {
                Ok((url, is_stale)) => {
                    look(&url, is_stale.then_some(file.as_path())).map(|report| FolderReport {
                        persisted: true,
                        restored: true,
                        ..report
                    })
                }
                Err(err) => Err(err),
            };
            tx.send(outcome).ok();
        })
        .await,
    );
    wait(rx).await
}

pub(super) async fn remembered_vault() -> Result<VaultAccess, FolderError> {
    let file = kept_file().ok_or(FolderError::NothingKept)?;
    let bytes = std::fs::read(&file).map_err(|_err| FolderError::NothingKept)?;
    let (tx, rx) = mpsc::channel::<VaultMeta>();
    drop(
        nsh_core::prelude::run_on_main_thread(move || {
            tx.send(restore_vault_scope(&bytes, &file)).ok();
        })
        .await,
    );
    let (path, persisted, restored, scope_id) = wait(rx).await?;
    Ok(VaultAccess {
        vault_dir: path,
        writable: true,
        persisted,
        restored,
        guard: VaultGuard { scope_id },
    })
}

pub(super) async fn sync(_guard: &VaultGuard) -> Result<SyncStats, FolderError> {
    Ok(SyncStats::default())
}

pub(super) async fn write_back_capture(
    _guard: &VaultGuard,
    _inbox_rel_dir: &str,
    _filename: &str,
    _utf8_text: &str,
) -> Result<(), FolderError> {
    Ok(())
}

async fn wait<T: Send + 'static>(
    answer: mpsc::Receiver<Result<T, FolderError>>,
) -> Result<T, FolderError> {
    crate::net::pair::off_thread(move || {
        answer
            .recv()
            .map_err(|err| FolderError::Platform(format!("the picker did not answer ({err})")))?
    })
    .await
    .unwrap_or_else(|| Err(FolderError::Platform("no worker thread".into())))
}
