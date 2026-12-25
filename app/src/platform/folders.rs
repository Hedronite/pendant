//! Platform folder access for both the D1 probe and Pack 4b offline vaults.
//!
//! - **iOS (`I1`):** `UIDocumentPickerViewController` opened in place.
//!   [`pick_vault`] and [`remembered_vault`] return a [`VaultAccess`] holding an
//!   RAII `ScopedVault` that keeps security-scoped access active until drop.
//! - **Android (`A1`):** `ACTION_OPEN_DOCUMENT_TREE` with read+write persistable
//!   grant (graceful read-only fallback). `DocumentsContract` mirrors `.md` files
//!   into `<data_dir>/vault-mirror/` and pushes captures via non-overwriting
//!   `createDocument`.
//!
//! Existing [`pick`] and [`remembered`] remain unchanged for `pendant://d1`.

use std::fmt;
use std::path::{Path, PathBuf};

/// What one look at a folder found (D1 probe).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FolderReport {
    /// `.md` files directly in the folder.
    pub md_top: usize,
    /// `.md` files in the folder and every folder under it.
    pub md_total: usize,
    /// Files that are not `.md`, at any depth.
    pub other_files: usize,
    /// Folders under the picked one, at any depth.
    pub folders: usize,
    /// The platform gave a POSIX path the app could open.
    pub posix_path: bool,
    /// Access was kept for later: a bookmark (iOS) or a persisted URI
    /// permission (Android).
    pub persisted: bool,
    /// This report came from kept access after a restart, not a new pick.
    pub restored: bool,
}

/// Counts produced by one Android mirror sync (zeros on in-place iOS/host).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SyncStats {
    /// Markdown files copied or updated into the mirror.
    pub copied: usize,
    /// Unchanged Markdown files skipped by `(size, lastModified)`.
    pub skipped: usize,
    /// Deleted Markdown files pruned from the mirror.
    pub pruned: usize,
}

impl SyncStats {
    /// Constructs a [`SyncStats`] summary.
    pub fn new(copied: usize, skipped: usize, pruned: usize) -> Self {
        Self {
            copied,
            skipped,
            pruned,
        }
    }
}

/// Errors returned when selecting, opening, syncing, or writing to a vault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderError {
    /// The person closed the picker.
    Cancelled,
    /// Nothing was picked before, or its access is gone.
    NothingKept,
    /// The platform refused, with a path-free reason.
    Platform(String),
    /// This target has no folder picker.
    Unsupported(&'static str),
    /// The persisted grant allows reading only.
    ReadOnly,
    /// A capture write-back refused to overwrite an existing file.
    AlreadyExists(String),
}

impl FolderError {
    fn fmt_vault(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadOnly => f.write_str("vault access is read-only"),
            Self::AlreadyExists(name) => write!(f, "capture target already exists: {name}"),
            Self::Cancelled | Self::NothingKept | Self::Platform(_) | Self::Unsupported(_) => {
                Ok(())
            }
        }
    }
}

impl fmt::Display for FolderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("no folder was picked"),
            Self::NothingKept => f.write_str("no folder access is kept"),
            Self::Platform(why) => write!(f, "the folder could not be read: {why}"),
            Self::Unsupported(why) => write!(f, "no folder picker here: {why}"),
            other => other.fmt_vault(f),
        }
    }
}

/// Opened vault access ready for `Store`, owning its platform lifetime guard.
#[derive(Debug)]
pub struct VaultAccess {
    vault_dir: PathBuf,
    writable: bool,
    persisted: bool,
    restored: bool,
    guard: imp::VaultGuard,
}

impl VaultAccess {
    /// Constructs a writable host/fixture [`VaultAccess`] from a local path.
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub fn from_local_path(vault_dir: PathBuf) -> Self {
        Self {
            vault_dir,
            writable: true,
            persisted: false,
            restored: false,
            guard: imp::VaultGuard,
        }
    }

    /// Constructs a read-only host/fixture [`VaultAccess`] from a local path.
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub fn from_local_path_readonly(vault_dir: PathBuf) -> Self {
        Self {
            vault_dir,
            writable: false,
            persisted: false,
            restored: false,
            guard: imp::VaultGuard,
        }
    }

    /// Local POSIX directory that `Store` opens and indexes.
    pub fn vault_dir(&self) -> &Path {
        &self.vault_dir
    }

    /// Whether capture write-back is allowed by the current platform grant.
    pub fn writable(&self) -> bool {
        self.writable
    }

    /// Whether vault access was persisted for relaunch.
    pub fn persisted(&self) -> bool {
        self.persisted
    }

    /// Whether this access was restored from kept state rather than freshly picked.
    pub fn restored(&self) -> bool {
        self.restored
    }

    /// Syncs remote `.md` changes into the local mirror (no-op on iOS/host).
    ///
    /// # Errors
    ///
    /// Returns [`FolderError`] when the provider cannot be walked or mirrored.
    pub async fn sync(&self) -> Result<SyncStats, FolderError> {
        imp::sync(&self.guard).await
    }

    /// Writes a new capture back to the remote document tree on Android.
    /// No-op on iOS/host where `Store` writes directly into `vault_dir`.
    ///
    /// # Errors
    ///
    /// Returns [`FolderError::ReadOnly`] without write grant,
    /// [`FolderError::AlreadyExists`] on collision, or [`FolderError::Platform`]
    /// on validation/provider failure.
    pub async fn write_back_capture(
        &self,
        inbox_rel_dir: &str,
        filename: &str,
        utf8_text: &str,
    ) -> Result<(), FolderError> {
        if !self.writable {
            return Err(FolderError::ReadOnly);
        }
        crate::mirror::validate_capture_target(inbox_rel_dir, filename)
            .map_err(|err| FolderError::Platform(err.to_string()))?;
        imp::write_back_capture(&self.guard, inbox_rel_dir, filename, utf8_text).await
    }
}

/// Whether `name` is a Markdown file name (`.md`, any case).
pub fn is_markdown(name: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
}

/// Counts a folder through its path. Hidden entries (a leading `.`) are
/// skipped, as a vault's tooling skips them; symlinks are not followed.
///
/// # Errors
///
/// Returns an `io::Error` if `root` or a subdirectory cannot be read.
pub fn count_tree(root: &Path) -> std::io::Result<FolderReport> {
    let mut report = FolderReport {
        posix_path: true,
        ..FolderReport::default()
    };
    walk(root, true, &mut report)?;
    Ok(report)
}

fn walk(dir: &Path, top: bool, report: &mut FolderReport) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            report.other_files += 1;
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            report.folders += 1;
            walk(&entry.path(), false, report)?;
        } else if kind.is_file() {
            if is_markdown(name) {
                report.md_total += 1;
                if top {
                    report.md_top += 1;
                }
            } else {
                report.other_files += 1;
            }
        }
    }
    Ok(())
}

/// Shows the platform's folder picker and reports on the folder picked (D1 probe).
///
/// # Errors
///
/// Returns [`FolderError`] when cancelled, unsupported, or unreadable.
pub async fn pick() -> Result<FolderReport, FolderError> {
    imp::pick().await
}

/// Reports on the folder picked before, through the access kept then (D1 probe).
///
/// # Errors
///
/// Returns [`FolderError`] when no access is kept, unsupported, or unreadable.
pub async fn remembered() -> Result<FolderReport, FolderError> {
    imp::remembered().await
}

/// Shows the platform folder picker and returns live [`VaultAccess`] for `Store`.
///
/// # Errors
///
/// Returns [`FolderError`] when cancelled, unsupported, or inaccessible.
pub async fn pick_vault() -> Result<VaultAccess, FolderError> {
    imp::pick_vault().await
}

/// Reopens the persisted vault and returns live [`VaultAccess`] for `Store`.
///
/// # Errors
///
/// Returns [`FolderError`] when nothing is kept, unsupported, or revoked.
pub async fn remembered_vault() -> Result<VaultAccess, FolderError> {
    imp::remembered_vault().await
}

/// Where kept access is written: a small file in the app's data directory.
/// Call it on the engine thread before opening pickers or spawning workers.
#[cfg(any(target_os = "ios", target_os = "android"))]
fn kept_file() -> Option<PathBuf> {
    nsh_core::prelude::data_dir().map(|dir| dir.join("d1-folder"))
}

/// Local mirror directory on Android (`<data_dir>/vault-mirror`).
/// Call it on the engine thread before spawning workers.
#[cfg(target_os = "android")]
fn mirror_dir() -> Option<PathBuf> {
    nsh_core::prelude::data_dir().map(|dir| dir.join("vault-mirror"))
}

/// Private index directory on Android (`<data_dir>/no_backup/notes-index`).
#[cfg(target_os = "android")]
fn index_dir_hint() -> Option<PathBuf> {
    nsh_core::prelude::data_dir().map(|dir| dir.join("no_backup").join("notes-index"))
}

#[cfg(target_os = "ios")]
#[path = "folders_ios.rs"]
mod imp;

#[cfg(target_os = "android")]
#[path = "folders_android.rs"]
mod imp;

#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod imp {
    use super::{FolderError, FolderReport, SyncStats, VaultAccess};

    const WHY: &str = "not a phone";

    #[derive(Debug)]
    pub(super) struct VaultGuard;

    pub(super) async fn pick() -> Result<FolderReport, FolderError> {
        Err(FolderError::Unsupported(WHY))
    }

    pub(super) async fn remembered() -> Result<FolderReport, FolderError> {
        Err(FolderError::Unsupported(WHY))
    }

    pub(super) async fn pick_vault() -> Result<VaultAccess, FolderError> {
        Err(FolderError::Unsupported(WHY))
    }

    pub(super) async fn remembered_vault() -> Result<VaultAccess, FolderError> {
        Err(FolderError::Unsupported(WHY))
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
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The D1 fixture's shape: 25 top-level notes, 3 other files, 1 nested folder with 5 `.md`.
    fn fixture() -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "pendant-d1-fixture-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let nested = root.join("nested");
        std::fs::create_dir_all(&nested).ok();
        for n in 1..=25 {
            std::fs::write(
                root.join(format!("note-{n:02}.md")),
                format!("# Fixture note {n}\n"),
            )
            .ok();
        }
        for (name, body) in [
            ("readme.txt", "made up"),
            ("data.json", "{}"),
            ("image.PNG", "x"),
        ] {
            std::fs::write(root.join(name), body).ok();
        }
        for n in 1..=5 {
            std::fs::write(nested.join(format!("deep-{n}.MD")), "# Nested\n").ok();
        }
        std::fs::write(root.join(".hidden.md"), "skipped").ok();
        root
    }

    #[test]
    fn the_fixture_counts_as_d1_expects() {
        let root = fixture();
        let report = count_tree(&root).ok();
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(
            report.map(|r| (r.md_top, r.md_total, r.other_files, r.folders, r.posix_path)),
            Some((25, 30, 3, 1, true))
        );
    }

    #[test]
    fn markdown_is_the_md_extension_in_any_case() {
        for yes in ["a.md", "b.MD", "c.Md", ".x.md"] {
            assert!(is_markdown(yes), "{yes}");
        }
        for no in ["a.markdown", "md", "a.md.txt", "a.mdx", "readme"] {
            assert!(!is_markdown(no), "{no}");
        }
    }

    #[test]
    fn folder_error_display_covers_all_variants() {
        assert_eq!(FolderError::Cancelled.to_string(), "no folder was picked");
        assert_eq!(
            FolderError::NothingKept.to_string(),
            "no folder access is kept"
        );
        assert!(FolderError::Platform("e".into()).to_string().contains("e"));
        assert!(FolderError::Unsupported("u").to_string().contains("u"));
        assert_eq!(
            FolderError::ReadOnly.to_string(),
            "vault access is read-only"
        );
        assert!(FolderError::AlreadyExists("n.md".into())
            .to_string()
            .contains("n.md"));
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[test]
    fn host_vault_access_and_stubs() {
        let stats = SyncStats::new(1, 2, 3);
        assert_eq!((stats.copied, stats.skipped, stats.pruned), (1, 2, 3));
        assert!(matches!(
            futures_block(pick()),
            Err(FolderError::Unsupported(_))
        ));
        assert!(matches!(
            futures_block(remembered()),
            Err(FolderError::Unsupported(_))
        ));
        assert!(matches!(
            futures_block(pick_vault()),
            Err(FolderError::Unsupported(_))
        ));
        assert!(matches!(
            futures_block(remembered_vault()),
            Err(FolderError::Unsupported(_))
        ));
        let rw = VaultAccess::from_local_path(PathBuf::from("/tmp/v"));
        assert_eq!(rw.vault_dir(), Path::new("/tmp/v"));
        assert!(rw.writable() && !rw.persisted() && !rw.restored());
        assert_eq!(futures_block(rw.sync()), Ok(SyncStats::default()));
        assert_eq!(
            futures_block(rw.write_back_capture("inbox", "note.md", "hi")),
            Ok(())
        );
        let ro = VaultAccess::from_local_path_readonly(PathBuf::from("/tmp/v"));
        assert_eq!(
            futures_block(ro.write_back_capture("inbox", "note.md", "hi")),
            Err(FolderError::ReadOnly)
        );
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn futures_block<F: std::future::Future>(future: F) -> F::Output {
        use std::task::{Context, Poll, Waker};
        let mut future = std::pin::pin!(future);
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(out) => out,
            Poll::Pending => unreachable!("the host stub completes at once"),
        }
    }
}
