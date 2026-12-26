//! Pure view-model helpers for offline Notes UI (Pack 4b G3).
//!
//! No `nsh`, filesystem, or network dependencies: every function here is
//! host-unit-tested directly for `>= 90%` coverage, `CRAP <= 6`, and zero
//! missed mutants.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::{NoteLink, NoteSummary};

/// Default inbox folder name used by Quick Capture.
pub const DEFAULT_INBOX: &str = "inbox";

/// Display cap for offline Markdown note bodies (guards huge notes cleanly).
pub const MAX_DISPLAY_BODY_BYTES: usize = 128 * 1024;

/// Vault sync/access mode for status display (`API-3`: enum over bool params).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum VaultMode {
    /// Vault is writable and up to date.
    Synced,
    /// Vault grant is read-only.
    ReadOnly,
    /// Manual refresh/sync is in flight.
    Syncing,
}

/// Sorted view of one folder level derived from a flat [`NoteSummary`] list.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct FolderListing {
    /// Normalized current prefix (`""` at vault root, no leading/trailing `/`).
    pub current: String,
    /// Parent prefix when not at root (`Some("")` for top-level folders).
    pub parent: Option<String>,
    /// Immediate child folder names, sorted ascending.
    pub folders: Vec<String>,
    /// Notes living directly in `current`, sorted by title then path.
    pub notes: Vec<NoteSummary>,
}

/// Bounded note body ready for native offline rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct BodyPreview {
    /// Safe UTF-8 text within the display cap.
    pub text: String,
    /// Whether bytes beyond the cap were omitted.
    pub truncated: bool,
}

/// Validated Quick Capture draft ready for `Store::capture`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CaptureDraft {
    /// Trimmed non-empty note title.
    pub title: String,
    /// Optional trimmed body (`None` when blank).
    pub body: Option<String>,
    /// Non-empty inbox bucket prefix.
    pub inbox: String,
}

/// Trims leading/trailing slashes and normalizes empty root prefixes to `""`.
pub fn normalize_prefix(raw: &str) -> String {
    raw.trim().trim_matches('/').to_owned()
}

/// Returns the parent folder prefix, or `None` when already at the vault root.
pub fn parent_folder(prefix: &str) -> Option<String> {
    let norm = normalize_prefix(prefix);
    if norm.is_empty() {
        return None;
    }
    Some(
        norm.rsplit_once('/')
            .map_or_else(String::new, |(parent, _)| parent.to_owned()),
    )
}

/// Joins a parent folder prefix and child segment without duplicate slashes.
pub fn join_folder(parent: &str, child: &str) -> String {
    let base = normalize_prefix(parent);
    let seg = normalize_prefix(child);
    if base.is_empty() {
        seg
    } else {
        format!("{base}/{seg}")
    }
}

/// Returns notes sorted newest-first by `updated_at`, then path ascending.
pub fn sort_recents(docs: &[NoteSummary]) -> Vec<NoteSummary> {
    let mut out = docs.to_vec();
    out.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    out
}

fn push_unique_folder(folders: &mut Vec<String>, name: &str) {
    if !folders.iter().any(|existing| existing == name) {
        folders.push(name.to_owned());
    }
}

fn strip_folder_prefix<'a>(rel_path: &'a str, current: &str) -> Option<&'a str> {
    if current.is_empty() {
        Some(rel_path)
    } else {
        rel_path
            .strip_prefix(current)
            .and_then(|s| s.strip_prefix('/'))
    }
}

/// One flat row in the reactive Folders browser (`each()` key-stable).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum FolderRow {
    /// Navigate up to `parent` (`""` means vault root).
    Up {
        /// Target parent folder prefix.
        parent: String,
    },
    /// Drill into a child folder.
    Dir {
        /// Display label (e.g. `"projects/"`).
        label: String,
        /// Full normalized folder prefix.
        next: String,
    },
    /// Open one Markdown note.
    Note(NoteSummary),
}

impl FolderRow {
    /// Unique stable key for `nsh_core::prelude::each(...)`.
    pub fn key(&self) -> String {
        match self {
            Self::Up { parent } => format!("up:{parent}"),
            Self::Dir { next, .. } => format!("dir:{next}"),
            Self::Note(note) => format!("note:{}", note.rel_path),
        }
    }
}

/// Flattens a folder level into reactive rows ordered: `..`, folders, notes.
pub fn flatten_folder_rows(docs: &[NoteSummary], prefix: &str) -> Vec<FolderRow> {
    let listing = build_folder_listing(docs, prefix);
    let mut rows = Vec::new();
    if let Some(parent) = listing.parent {
        rows.push(FolderRow::Up { parent });
    }
    for sub in listing.folders {
        let next = join_folder(&listing.current, &sub);
        rows.push(FolderRow::Dir {
            label: format!("{sub}/"),
            next,
        });
    }
    rows.extend(listing.notes.into_iter().map(FolderRow::Note));
    rows
}

/// Builds the folder browser listing for `prefix` from indexed summaries.
pub fn build_folder_listing(docs: &[NoteSummary], prefix: &str) -> FolderListing {
    let current = normalize_prefix(prefix);
    let parent = parent_folder(&current);
    let mut folders = Vec::new();
    let mut notes = Vec::new();
    for doc in docs {
        let Some(rest) = strip_folder_prefix(&doc.rel_path, &current) else {
            continue;
        };
        if let Some((dir, _)) = rest.split_once('/') {
            push_unique_folder(&mut folders, dir);
        } else {
            notes.push(doc.clone());
        }
    }
    folders.sort();
    notes.sort_by(|a, b| {
        a.title
            .cmp(&b.title)
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    FolderListing {
        current,
        parent,
        folders,
        notes,
    }
}

/// Caps a Markdown note body at `max_bytes` on a valid UTF-8 boundary.
pub fn preview_body_with_cap(raw: &str, max_bytes: usize) -> BodyPreview {
    if raw.len() <= max_bytes {
        return BodyPreview {
            text: raw.to_owned(),
            truncated: false,
        };
    }
    let mut end = max_bytes;
    while !raw.is_char_boundary(end) {
        end -= 1;
    }
    BodyPreview {
        text: raw.get(..end).unwrap_or_default().to_owned(),
        truncated: true,
    }
}

/// Caps a Markdown note body at [`MAX_DISPLAY_BODY_BYTES`].
pub fn preview_body(raw: &str) -> BodyPreview {
    preview_body_with_cap(raw, MAX_DISPLAY_BODY_BYTES)
}

/// Picks the display label for a wikilink/backlink pill.
pub fn link_label(link: &NoteLink) -> String {
    if let Some(alias) = link
        .alias
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return alias.to_owned();
    }
    let raw = link.dst_raw.trim();
    if !raw.is_empty() {
        return raw.to_owned();
    }
    link.path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("(link)")
        .to_owned()
}

/// Returns the target note path only when the link resolved cleanly.
pub fn navigable_link_target(link: &NoteLink) -> Option<String> {
    if !link.resolved {
        return None;
    }
    link.path
        .as_deref()
        .filter(|p| !p.is_empty() && !p.contains("..") && !p.starts_with('/') && !p.contains('\0'))
        .map(str::to_owned)
}

fn calc_gregorian(days_since_epoch: i64) -> (i64, u64, u64) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = u64::try_from(z - era * 146_097).unwrap_or(0);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = i64::try_from(yoe).unwrap_or(0) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + i64::from(m <= 2), m, d)
}

/// Converts days since Unix epoch (`1970-01-01`) to proleptic Gregorian `(y, m, d)`.
pub fn days_to_ymd(days_since_epoch: i64) -> (i32, u32, u32) {
    let (year, month, day) = calc_gregorian(days_since_epoch);
    (
        i32::try_from(year).unwrap_or(0),
        u32::try_from(month).unwrap_or(1),
        u32::try_from(day).unwrap_or(1),
    )
}

/// Formats `(year, month, day)` as `YYYY-MM-DD`.
pub fn format_date_ymd(year: i32, month: u32, day: u32) -> String {
    format!("{year:04}-{month:02}-{day:02}")
}

/// Formats Unix epoch seconds as UTC `YYYY-MM-DD`.
pub fn epoch_secs_to_ymd(secs: u64) -> String {
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let (y, m, d) = days_to_ymd(days);
    format_date_ymd(y, m, d)
}

/// Returns today's UTC date formatted as `YYYY-MM-DD`.
pub fn today_ymd() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    epoch_secs_to_ymd(secs)
}

/// Formats the compact vault status line shown on Notes Home.
pub fn format_vault_status(note_count: u64, mode: VaultMode) -> String {
    let noun = if note_count == 1 { "note" } else { "notes" };
    let state = match mode {
        VaultMode::Syncing => "syncing…",
        VaultMode::Synced => "synced",
        VaultMode::ReadOnly => "read-only",
    };
    format!("{note_count} {noun} · {state}")
}

/// Validates Quick Capture form fields without touching the filesystem.
///
/// # Errors
///
/// Returns a user-facing error message when the title or inbox is blank.
pub fn validate_capture_form(title: &str, body: &str, inbox: &str) -> Result<CaptureDraft, String> {
    let trimmed_title = title.trim();
    if trimmed_title.is_empty() {
        return Err("Enter a note title first.".into());
    }
    let trimmed_inbox = inbox.trim();
    if trimmed_inbox.is_empty() {
        return Err("Inbox bucket is not configured.".into());
    }
    let body_opt = Some(body.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Ok(CaptureDraft {
        title: trimmed_title.to_owned(),
        body: body_opt,
        inbox: trimmed_inbox.to_owned(),
    })
}

/// Splits a vault-relative path into `(inbox_rel_dir, filename)` for Android write-back.
pub fn split_capture_rel(rel_path: &str) -> Option<(String, String)> {
    rel_path
        .rsplit_once('/')
        .filter(|(dir, file)| !dir.is_empty() && !file.is_empty())
        .map(|(dir, file)| (dir.to_owned(), file.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy)]
    enum LinkState {
        Resolved,
        Unresolved,
    }

    fn mk_summary(path: &str, title: &str, updated_at: Option<u64>) -> NoteSummary {
        NoteSummary {
            rel_path: path.into(),
            title: title.into(),
            folder: parent_folder(path).unwrap_or_default(),
            updated_at,
        }
    }

    fn mk_link(path: Option<&str>, dst: &str, alias: Option<&str>, state: LinkState) -> NoteLink {
        NoteLink {
            path: path.map(str::to_owned),
            dst_raw: dst.into(),
            alias: alias.map(str::to_owned),
            anchor: None,
            resolved: matches!(state, LinkState::Resolved),
        }
    }

    #[test]
    fn folder_listing_and_navigation_helpers() {
        let docs = vec![
            mk_summary("welcome.md", "Welcome", Some(300)),
            mk_summary("projects/pendant.md", "Pendant", Some(200)),
            mk_summary("projects/lapis.md", "Lapis", Some(100)),
            mk_summary("daily/2026-12-25.md", "Today", Some(400)),
            mk_summary("projects/sub/deep.md", "Deep", Some(50)),
        ];
        let root = build_folder_listing(&docs, "");
        assert_eq!(root.current, "");
        assert_eq!(root.parent, None);
        assert_eq!(root.folders, vec!["daily", "projects"]);
        assert_eq!(root.notes.len(), 1);
        assert_eq!(
            root.notes.first().map(|n| n.rel_path.as_str()),
            Some("welcome.md")
        );

        let proj = build_folder_listing(&docs, "/projects/");
        assert_eq!(proj.current, "projects");
        assert_eq!(proj.parent, Some(String::new()));
        assert_eq!(proj.folders, vec!["sub"]);
        assert_eq!(
            proj.notes
                .iter()
                .map(|n| n.title.as_str())
                .collect::<Vec<_>>(),
            vec!["Lapis", "Pendant"]
        );

        let sub = build_folder_listing(&docs, &join_folder("projects", "sub"));
        assert_eq!(sub.parent, Some("projects".into()));
        assert_eq!(sub.notes.len(), 1);
        assert_eq!(join_folder("", "inbox"), "inbox");
        assert_eq!(parent_folder("/"), None);

        let recents = sort_recents(&docs);
        assert_eq!(
            recents.first().map(|n| n.rel_path.as_str()),
            Some("daily/2026-12-25.md")
        );
    }

    #[test]
    fn preview_body_respects_utf8_boundaries() {
        let short = preview_body("hello");
        assert_eq!(short.text, "hello");
        assert!(!short.truncated);

        let multi = "ééé"; // 6 bytes
        let cut = preview_body_with_cap(multi, 3);
        assert_eq!(cut.text, "é");
        assert!(cut.truncated);
        assert!(!preview_body(&"a".repeat(131_072)).truncated);
        assert!(preview_body(&"a".repeat(131_073)).truncated);
    }

    #[test]
    fn link_labels_and_targets_enforce_safety() {
        assert_eq!(
            link_label(&mk_link(
                Some("a.md"),
                "a",
                Some("Alias"),
                LinkState::Resolved
            )),
            "Alias"
        );
        assert_eq!(
            link_label(&mk_link(
                Some("a.md"),
                "Target",
                Some(" "),
                LinkState::Resolved
            )),
            "Target"
        );
        assert_eq!(
            link_label(&mk_link(Some("a.md"), "", None, LinkState::Resolved)),
            "a.md"
        );
        assert_eq!(
            link_label(&mk_link(None, "", None, LinkState::Unresolved)),
            "(link)"
        );
    }

    #[test]
    fn navigable_targets_enforce_safety() {
        assert_eq!(
            navigable_link_target(&mk_link(Some("a.md"), "a", None, LinkState::Resolved)),
            Some("a.md".into())
        );
        assert_eq!(
            navigable_link_target(&mk_link(Some("a.md"), "a", None, LinkState::Unresolved)),
            None
        );
        assert_eq!(
            navigable_link_target(&mk_link(Some("../x.md"), "x", None, LinkState::Resolved)),
            None
        );
        assert_eq!(
            navigable_link_target(&mk_link(Some("/x.md"), "x", None, LinkState::Resolved)),
            None
        );
    }

    #[test]
    fn date_status_and_capture_form_helpers() {
        assert_eq!(days_to_ymd(0), (1970, 1, 1));
        assert_eq!(days_to_ymd(10_957), (2000, 1, 1));
        assert_eq!(days_to_ymd(30), (1970, 1, 31));
        assert_eq!(days_to_ymd(-25_508), (1900, 3, 1));
        assert_eq!(days_to_ymd(11_016), (2000, 2, 29));
        assert_eq!(days_to_ymd(11_017), (2000, 3, 1));
        assert_eq!(days_to_ymd(47_541), (2100, 3, 1));
        assert_eq!(days_to_ymd(157_113), (2400, 2, 29));
        assert_eq!(days_to_ymd(-135_080), (1600, 3, 1));
        assert_eq!(days_to_ymd(-98_556), (1700, 3, 1));
        assert_eq!(days_to_ymd(-62_032), (1800, 3, 1));
        assert_eq!(days_to_ymd(20_812), (2026, 12, 25));
        assert_eq!(days_to_ymd(-1), (1969, 12, 31));
        assert_eq!(format_date_ymd(2026, 1, 5), "2026-01-05");
        assert_eq!(epoch_secs_to_ymd(86_400 * 20_812 + 42), "2026-12-25");
        assert_eq!(today_ymd().len(), 10);

        assert_eq!(format_vault_status(1, VaultMode::Synced), "1 note · synced");
        assert_eq!(
            format_vault_status(28, VaultMode::ReadOnly),
            "28 notes · read-only"
        );
        assert_eq!(
            format_vault_status(2, VaultMode::Syncing),
            "2 notes · syncing…"
        );
    }

    #[test]
    fn capture_form_and_split_helpers() {
        assert!(validate_capture_form("  ", "body", "inbox").is_err());
        assert!(validate_capture_form("Title", "body", "").is_err());
        let ok = validate_capture_form("  Seed ", "  hello  ", "inbox").ok();
        assert_eq!(
            ok.as_ref()
                .map(|d| (d.title.as_str(), d.body.as_deref(), d.inbox.as_str())),
            Some(("Seed", Some("hello"), "inbox"))
        );
        assert_eq!(
            split_capture_rel("inbox/2026-12-25-seed.md"),
            Some(("inbox".into(), "2026-12-25-seed.md".into()))
        );
        assert_eq!(split_capture_rel("root.md"), None);
        assert_eq!(split_capture_rel("/root.md"), None);
        assert_eq!(split_capture_rel("inbox/"), None);
    }

    #[test]
    fn flatten_folder_rows_emits_stable_keys_in_order() {
        let docs = vec![
            mk_summary("welcome.md", "Welcome", Some(1)),
            mk_summary("projects/pendant.md", "Pendant", Some(2)),
            mk_summary("projects/sub/deep.md", "Deep", Some(3)),
        ];
        let root_rows = flatten_folder_rows(&docs, "");
        let root_keys: Vec<String> = root_rows.iter().map(FolderRow::key).collect();
        assert_eq!(root_keys, vec!["dir:projects", "note:welcome.md"]);

        let proj_rows = flatten_folder_rows(&docs, "projects");
        let proj_keys: Vec<String> = proj_rows.iter().map(FolderRow::key).collect();
        assert_eq!(
            proj_keys,
            vec!["up:", "dir:projects/sub", "note:projects/pendant.md"]
        );
        assert!(matches!(
            proj_rows.get(1),
            Some(FolderRow::Dir { label, next }) if label == "sub/" && next == "projects/sub"
        ));
    }
}
