//! Pure state reducer and path-free error formatting for offline Notes UI.

use crate::notes::model::{format_vault_status, VaultMode};
use crate::StoreError;

/// Active tab on Notes Home.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum NotesTab {
    /// Recently modified notes sorted newest-first.
    #[default]
    Recents,
    /// Folder drill-down browser.
    Folders,
}

/// Current vault connection state shown on Notes Home.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum VaultStatus {
    /// No vault is connected yet.
    #[default]
    Unlinked,
    /// Restoring or opening a vault off the UI thread.
    Loading,
    /// Vault is open and indexed.
    Linked {
        /// Number of indexed Markdown documents.
        notes: u64,
        /// Whether capture write-back is allowed.
        writable: bool,
        /// Whether a manual refresh/sync is in flight.
        syncing: bool,
    },
    /// Connection failed with a path-free user message.
    Error(String),
}

/// Sync state toggle for [`NotesEvent::SetSyncing`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SyncState {
    /// Sync finished or idle.
    Idle,
    /// Sync currently in flight.
    Active,
}

/// Lightweight FTS5 hit row rendered by Notes Home.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SearchItem {
    /// Vault-relative path to open in `Route::Note`.
    pub rel_path: String,
    /// Display title.
    pub title: String,
    /// Plain-text snippet.
    pub snippet: String,
}

impl SearchItem {
    /// Builds one search result row.
    pub fn new(
        rel_path: impl Into<String>,
        title: impl Into<String>,
        snippet: impl Into<String>,
    ) -> Self {
        Self {
            rel_path: rel_path.into(),
            title: title.into(),
            snippet: snippet.into(),
        }
    }
}

/// Status of the Quick Capture screen.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum CaptureStatus {
    /// Form is ready for input.
    #[default]
    Idle,
    /// Capture job is running on the worker thread.
    Saving,
    /// Note was written cleanly (no overwrite).
    Saved {
        /// Vault-relative path of the created note.
        rel_path: String,
    },
    /// Capture was refused (blank title, duplicate, read-only, or worker error).
    Refused(String),
}

/// Pure UI state for Notes Home.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct NotesState {
    /// Vault connection & sync status.
    pub status: VaultStatus,
    /// Active browser tab (`Recents` or `Folders`).
    pub tab: NotesTab,
    /// Current folder prefix when browsing `Folders`.
    pub folder: String,
    /// Current search query text.
    pub query: String,
    /// Latest FTS5 search results.
    pub results: Vec<SearchItem>,
}

/// Events folded into [`NotesState`] via [`NotesState::apply`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum NotesEvent {
    /// Begin restoring or connecting a vault.
    StartLoad,
    /// Vault connected and indexed.
    Linked {
        /// Indexed note count.
        notes: u64,
        /// Write grant availability.
        writable: bool,
    },
    /// Toggle syncing flag while linked.
    SetSyncing(SyncState),
    /// Vault connection failed.
    LinkFailed(String),
    /// Vault disconnected.
    Unlinked,
    /// Switch between Recents and Folders.
    SelectTab(NotesTab),
    /// Change current folder prefix.
    OpenFolder(String),
    /// Update search query (empty clears results).
    SetQuery(String),
    /// Replace search results.
    SetResults(Vec<SearchItem>),
}

impl NotesState {
    /// Applies one event deterministically.
    pub fn apply(&mut self, event: NotesEvent) {
        if let Some(rest) = self.apply_vault(event) {
            self.apply_view(rest);
        }
    }

    fn apply_vault(&mut self, event: NotesEvent) -> Option<NotesEvent> {
        match event {
            NotesEvent::StartLoad => self.status = VaultStatus::Loading,
            NotesEvent::Linked { notes, writable } => {
                self.status = VaultStatus::Linked {
                    notes,
                    writable,
                    syncing: false,
                };
            }
            NotesEvent::SetSyncing(syncing) => self.set_syncing(syncing),
            other => return self.apply_vault_reset(other),
        }
        None
    }

    fn apply_vault_reset(&mut self, event: NotesEvent) -> Option<NotesEvent> {
        match event {
            NotesEvent::LinkFailed(msg) => self.status = VaultStatus::Error(msg),
            NotesEvent::Unlinked => self.reset_unlinked(),
            other => return Some(other),
        }
        None
    }

    fn apply_view(&mut self, event: NotesEvent) {
        match event {
            NotesEvent::SelectTab(tab) => self.tab = tab,
            NotesEvent::OpenFolder(prefix) => self.folder = prefix,
            NotesEvent::SetQuery(query) => self.set_query(query),
            NotesEvent::SetResults(results) => self.results = results,
            _ => {}
        }
    }

    fn set_syncing(&mut self, syncing: SyncState) {
        if let VaultStatus::Linked {
            syncing: current, ..
        } = &mut self.status
        {
            *current = matches!(syncing, SyncState::Active);
        }
    }

    fn reset_unlinked(&mut self) {
        self.status = VaultStatus::Unlinked;
        self.folder.clear();
        self.query.clear();
        self.results.clear();
    }

    fn set_query(&mut self, query: String) {
        if query.trim().is_empty() {
            self.results.clear();
        }
        self.query = query;
    }
}

/// Formats the compact status label for Notes Home.
fn linked_status_mode(status: &VaultStatus) -> Option<(u64, VaultMode)> {
    match status {
        VaultStatus::Linked {
            notes,
            syncing: true,
            ..
        } => Some((*notes, VaultMode::Syncing)),
        VaultStatus::Linked {
            notes,
            writable: true,
            ..
        } => Some((*notes, VaultMode::Synced)),
        VaultStatus::Linked { notes, .. } => Some((*notes, VaultMode::ReadOnly)),
        _ => None,
    }
}

/// Formats the compact status label for Notes Home.
pub fn vault_status_label(status: &VaultStatus) -> String {
    if let Some((notes, mode)) = linked_status_mode(status) {
        return format_vault_status(notes, mode);
    }
    match status {
        VaultStatus::Loading => "Opening vault…".into(),
        VaultStatus::Error(msg) => msg.clone(),
        _ => "No vault connected".into(),
    }
}

/// Formats the status message shown on Quick Capture.
pub fn capture_status_label(status: &CaptureStatus) -> String {
    match status {
        CaptureStatus::Idle => String::new(),
        CaptureStatus::Saving => "Saving…".into(),
        CaptureStatus::Saved { rel_path } => format!("Saved {rel_path}"),
        CaptureStatus::Refused(msg) => msg.clone(),
    }
}

/// Whether a capture error string indicates an already-existing note.
pub fn is_duplicate_error(msg: &str) -> bool {
    let lower = msg.to_lowercase();
    lower.contains("already exists") || lower.contains("exists")
}

fn capture_error_msg(inner: &lapis_notes::Error) -> String {
    if is_duplicate_error(&inner.to_string()) {
        "A note with that title already exists; existing file left unchanged.".into()
    } else {
        "Could not create note.".into()
    }
}

fn format_storage_error(err: &StoreError) -> String {
    match err {
        StoreError::Backup(_) => "Private index storage unavailable.".into(),
        StoreError::Index(_) => "Index unavailable.".into(),
        _ => "Notes worker stopped.".into(),
    }
}

/// Maps a [`StoreError`] to a crisp, path-free user message for Quick Capture.
pub fn format_capture_error(err: &StoreError) -> String {
    match err {
        StoreError::Capture(inner) => capture_error_msg(inner),
        StoreError::Date(_) => "Date must be YYYY-MM-DD.".into(),
        StoreError::Path(_) => "Invalid note path.".into(),
        other => format_storage_error(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reducer_handles_full_lifecycle() {
        let mut s = NotesState::default();
        assert_eq!(s.status, VaultStatus::Unlinked);
        assert_eq!(s.tab, NotesTab::Recents);

        s.apply(NotesEvent::StartLoad);
        assert_eq!(s.status, VaultStatus::Loading);

        s.apply(NotesEvent::Linked {
            notes: 28,
            writable: false,
        });
        s.apply(NotesEvent::SetSyncing(SyncState::Active));
        assert_eq!(
            s.status,
            VaultStatus::Linked {
                notes: 28,
                writable: false,
                syncing: true
            }
        );
    }

    #[test]
    fn reducer_handles_view_and_error_events() {
        let mut s = NotesState::default();
        s.apply(NotesEvent::Linked {
            notes: 1,
            writable: true,
        });
        s.apply(NotesEvent::SelectTab(NotesTab::Folders));
        s.apply(NotesEvent::OpenFolder("projects".into()));
        s.apply(NotesEvent::SetQuery("pendant".into()));
        s.apply(NotesEvent::SetResults(vec![SearchItem::new(
            "projects/pendant.md",
            "Pendant",
            "offline",
        )]));
        assert_eq!(s.tab, NotesTab::Folders);
        assert_eq!(s.folder, "projects");
        assert_eq!(s.results.len(), 1);

        s.apply(NotesEvent::SetQuery("   ".into()));
        assert!(s.results.is_empty());
    }

    #[test]
    fn reducer_handles_unlink_and_errors() {
        let mut s = NotesState::default();
        s.apply(NotesEvent::Linked {
            notes: 2,
            writable: true,
        });
        s.apply(NotesEvent::OpenFolder("p".into()));
        s.apply(NotesEvent::SetQuery("q".into()));
        s.apply(NotesEvent::Unlinked);
        assert_eq!(s.status, VaultStatus::Unlinked);
        assert!(s.folder.is_empty());
        assert!(s.query.is_empty());

        s.apply(NotesEvent::SetSyncing(SyncState::Active));
        assert_eq!(s.status, VaultStatus::Unlinked);

        s.apply(NotesEvent::LinkFailed("revoked".into()));
        assert_eq!(s.status, VaultStatus::Error("revoked".into()));
    }

    #[test]
    fn status_labels_cover_all_variants() {
        assert_eq!(
            vault_status_label(&VaultStatus::Unlinked),
            "No vault connected"
        );
        assert_eq!(vault_status_label(&VaultStatus::Loading), "Opening vault…");
        assert_eq!(
            vault_status_label(&VaultStatus::Linked {
                notes: 3,
                writable: true,
                syncing: false
            }),
            "3 notes · synced"
        );
        assert_eq!(
            vault_status_label(&VaultStatus::Linked {
                notes: 3,
                writable: false,
                syncing: false
            }),
            "3 notes · read-only"
        );
        assert_eq!(
            vault_status_label(&VaultStatus::Linked {
                notes: 3,
                writable: true,
                syncing: true
            }),
            "3 notes · syncing…"
        );
        assert_eq!(
            vault_status_label(&VaultStatus::Error("boom".into())),
            "boom"
        );
    }

    #[test]
    fn capture_status_labels_cover_all_variants() {
        assert_eq!(capture_status_label(&CaptureStatus::Idle), "");
        assert_eq!(capture_status_label(&CaptureStatus::Saving), "Saving…");
        assert_eq!(
            capture_status_label(&CaptureStatus::Saved {
                rel_path: "inbox/a.md".into()
            }),
            "Saved inbox/a.md"
        );
        assert_eq!(
            capture_status_label(&CaptureStatus::Refused("dup".into())),
            "dup"
        );
    }

    #[test]
    fn capture_errors_scrub_paths_and_highlight_duplicates() {
        assert!(is_duplicate_error("file already exists"));
        assert!(!is_duplicate_error("permission denied"));

        let dup = StoreError::Capture(lapis_notes::Error::Path(
            "/secret/inbox/a.md already exists".into(),
        ));
        let msg = format_capture_error(&dup);
        assert!(msg.contains("already exists"));
        assert!(!msg.contains("/secret/"));

        let other_cap = StoreError::Capture(lapis_notes::Error::Usage("bad".into()));
        assert_eq!(format_capture_error(&other_cap), "Could not create note.");
        assert_eq!(
            format_capture_error(&StoreError::Date("x".into())),
            "Date must be YYYY-MM-DD."
        );
        assert_eq!(
            format_capture_error(&StoreError::Path("x".into())),
            "Invalid note path."
        );
        assert_eq!(
            format_capture_error(&StoreError::Backup("x".into())),
            "Private index storage unavailable."
        );
        assert_eq!(
            format_capture_error(&StoreError::Index(lapis_lattice::Error::Usage("x".into()))),
            "Index unavailable."
        );
        assert_eq!(
            format_capture_error(&StoreError::Worker("x".into())),
            "Notes worker stopped."
        );
        assert_eq!(CaptureStatus::default(), CaptureStatus::Idle);
    }
}
