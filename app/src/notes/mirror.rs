//! Pure vault-mirror path sanitization, delta planning, and capture checks.
//!
//! Host-unit-tested rules shared by Android `A1` (`DocumentsContract` mirror)
//! and capture write-back. Every public struct and enum is `#[non_exhaustive]`.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Component, Path};

/// Errors produced by mirror path validation, overlap checks, or write-back.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum MirrorError {
    /// A path or display name was empty, hidden, absolute, traversed, or non-`.md`.
    InvalidPath(String),
    /// The mirror directory overlapped the private SQLite index directory.
    IndexOverlap,
    /// A capture target already existed in the vault inbox.
    AlreadyExists(String),
}

impl fmt::Display for MirrorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath(reason) => write!(f, "invalid mirror path: {reason}"),
            Self::IndexOverlap => f.write_str("mirror directory overlaps index directory"),
            Self::AlreadyExists(target) => write!(f, "capture target already exists: {target}"),
        }
    }
}

impl std::error::Error for MirrorError {}

/// Entry kind observed in a remote document tree or local mirror.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum EntryKind {
    /// Regular file entry considered for mirroring when ending in `.md`.
    File,
    /// Symbolic link entry (always skipped).
    Symlink,
}

/// Metadata for one remote or local mirror entry considered during delta sync.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct MirrorEntry {
    /// Vault-relative path using `/` separators.
    pub rel_path: String,
    /// File size in bytes.
    pub size: u64,
    /// Modification time in milliseconds since Unix epoch.
    pub mtime_ms: u64,
    /// Entry kind (symlinks are always skipped).
    pub kind: EntryKind,
}

impl MirrorEntry {
    /// Builds a regular file entry for delta planning.
    pub fn file(rel_path: impl Into<String>, size: u64, mtime_ms: u64) -> Self {
        Self {
            rel_path: rel_path.into(),
            size,
            mtime_ms,
            kind: EntryKind::File,
        }
    }

    /// Builds a symlink entry (always skipped by [`plan_mirror`]).
    pub fn symlink(rel_path: impl Into<String>) -> Self {
        Self {
            rel_path: rel_path.into(),
            size: 0,
            mtime_ms: 0,
            kind: EntryKind::Symlink,
        }
    }
}

/// Deterministic delta-sync plan computed by [`plan_mirror`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct MirrorPlan {
    /// Relative paths to copy from the remote tree into the local mirror.
    pub to_copy: Vec<String>,
    /// Relative paths already matching `(size, mtime_ms)` in the local mirror.
    pub unchanged_skip: Vec<String>,
    /// Relative paths present locally but absent from the remote tree.
    pub to_prune: Vec<String>,
}

/// Whether `name` ends with `.md` (ASCII case-insensitive).
pub fn is_markdown_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
}

/// Whether a path segment is hidden (leading `.`).
pub fn is_hidden_segment(segment: &str) -> bool {
    segment.starts_with('.')
}

fn has_bad_chars(text: &str) -> bool {
    text.is_empty() || text.contains('/') || text.contains('\\') || text.contains('\0')
}

/// Validates one display name or folder segment received from a document provider.
///
/// # Errors
///
/// Returns [`MirrorError::InvalidPath`] for empty, hidden, traversal, slash,
/// backslash, or NUL-bearing names.
pub fn validate_display_name(name: &str) -> Result<(), MirrorError> {
    let bad = has_bad_chars(name) || is_hidden_segment(name);
    if bad {
        return Err(MirrorError::InvalidPath("unsafe display name".into()));
    }
    Ok(())
}

fn collect_safe_segments(rel_path: &str) -> Result<Vec<&str>, MirrorError> {
    let mut parts = Vec::new();
    for component in Path::new(rel_path).components() {
        let Component::Normal(seg) = component else {
            return Err(MirrorError::InvalidPath("non-normal component".into()));
        };
        let text = seg
            .to_str()
            .ok_or_else(|| MirrorError::InvalidPath("non-UTF-8 segment".into()))?;
        validate_display_name(text)?;
        parts.push(text);
    }
    Ok(parts)
}

/// Validates a vault-relative `.md` path for mirroring.
///
/// # Errors
///
/// Returns [`MirrorError::InvalidPath`] if the path is empty, absolute,
/// contains traversal, hidden segments, backslashes, NUL bytes, or is not `.md`.
pub fn validate_mirror_rel_path(rel_path: &str) -> Result<String, MirrorError> {
    let parts = collect_safe_segments(rel_path)?;
    let last = parts
        .last()
        .copied()
        .filter(|name| is_markdown_name(name))
        .ok_or_else(|| MirrorError::InvalidPath("not a markdown file".into()))?;
    let _ = last;
    Ok(parts.join("/"))
}

/// Validates a capture write-back target (`inbox_rel_dir/filename`).
///
/// # Errors
///
/// Returns [`MirrorError::InvalidPath`] if any directory segment or filename
/// is unsafe or `filename` does not end with `.md`.
pub fn validate_capture_target(inbox_rel_dir: &str, filename: &str) -> Result<String, MirrorError> {
    validate_display_name(filename)?;
    if !is_markdown_name(filename) {
        return Err(MirrorError::InvalidPath("capture must be markdown".into()));
    }
    let mut parts = Vec::new();
    for seg in inbox_rel_dir.split('/') {
        validate_display_name(seg)?;
        parts.push(seg);
    }
    parts.push(filename);
    Ok(parts.join("/"))
}

/// Refuses capture write-back when `target_rel` already exists (ASCII case-insensitive).
///
/// # Errors
///
/// Returns [`MirrorError::AlreadyExists`] if a matching entry is present.
pub fn check_capture_no_overwrite(
    target_rel: &str,
    existing_paths: &[String],
) -> Result<(), MirrorError> {
    if existing_paths
        .iter()
        .any(|existing| existing.eq_ignore_ascii_case(target_rel))
    {
        return Err(MirrorError::AlreadyExists(target_rel.to_owned()));
    }
    Ok(())
}

fn has_only_clean_components(path: &Path) -> bool {
    !path.as_os_str().is_empty() && !path.components().any(|c| matches!(c, Component::ParentDir))
}

/// Verifies `mirror_dir` is strictly outside `index_dir` (and vice versa).
///
/// # Errors
///
/// Returns [`MirrorError::IndexOverlap`] if either path is empty, contains
/// `..`, equals the other, or is nested inside the other.
pub fn check_mirror_outside_index(mirror_dir: &Path, index_dir: &Path) -> Result<(), MirrorError> {
    if !has_only_clean_components(mirror_dir) || !has_only_clean_components(index_dir) {
        return Err(MirrorError::IndexOverlap);
    }
    if mirror_dir.starts_with(index_dir) || index_dir.starts_with(mirror_dir) {
        return Err(MirrorError::IndexOverlap);
    }
    Ok(())
}

fn is_bad_segment(segment: &str) -> bool {
    segment.is_empty() || segment == "." || segment == ".."
}

fn split_checked_segments(raw: &str) -> Result<Vec<&str>, MirrorError> {
    if raw.contains('\0') || raw.contains('\\') {
        return Err(MirrorError::InvalidPath("unsafe entry path".into()));
    }
    let segments: Vec<&str> = raw.split('/').collect();
    if segments.iter().any(|s| is_bad_segment(s)) {
        return Err(MirrorError::InvalidPath("traversal segment".into()));
    }
    Ok(segments)
}

fn classify_entry(entry: &MirrorEntry) -> Result<Option<String>, MirrorError> {
    if entry.kind == EntryKind::Symlink {
        return Ok(None);
    }
    let segments = split_checked_segments(&entry.rel_path)?;
    let skip = segments.iter().any(|s| is_hidden_segment(s))
        || !segments.last().is_some_and(|s| is_markdown_name(s));
    if skip {
        return Ok(None);
    }
    Ok(Some(segments.join("/")))
}

fn index_entries(entries: &[MirrorEntry]) -> Result<BTreeMap<String, (u64, u64)>, MirrorError> {
    let mut map = BTreeMap::new();
    for entry in entries {
        if let Some(path) = classify_entry(entry)? {
            map.insert(path, (entry.size, entry.mtime_ms));
        }
    }
    Ok(map)
}

/// Computes which `.md` files to copy, skip, or prune between `remote` and `local`.
///
/// Hidden files/dirs, symlinks, and non-`.md` files are skipped. Unsafe path
/// characters or traversal segments return [`MirrorError::InvalidPath`].
///
/// # Errors
///
/// Returns [`MirrorError::InvalidPath`] when any non-symlink entry carries an
/// unsafe path.
pub fn plan_mirror(
    remote: &[MirrorEntry],
    local: &[MirrorEntry],
) -> Result<MirrorPlan, MirrorError> {
    let remote_map = index_entries(remote)?;
    let local_map = index_entries(local)?;
    let mut plan = MirrorPlan::default();
    for (path, meta) in &remote_map {
        if local_map.get(path) == Some(meta) {
            plan.unchanged_skip.push(path.clone());
        } else {
            plan.to_copy.push(path.clone());
        }
    }
    plan.to_prune = local_map
        .keys()
        .filter(|path| !remote_map.contains_key(*path))
        .cloned()
        .collect();
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_name_and_mirror_path_validation() {
        for bad in ["", ".", "..", ".hidden", ".git", "a/b", "a\\b", "a\0b"] {
            assert!(validate_display_name(bad).is_err(), "bad={bad:?}");
        }
        assert!(validate_display_name("note-01.md").is_ok());

        for bad in [
            "",
            "/etc/passwd.md",
            "../x.md",
            "a/../b.md",
            "./a.md",
            ".hidden/a.md",
            "dir/.secret.md",
            "a\\b.md",
            "a\0b.md",
            "readme.txt",
        ] {
            assert!(validate_mirror_rel_path(bad).is_err(), "bad={bad:?}");
        }
        assert_eq!(
            validate_mirror_rel_path("notes/Alpha.MD"),
            Ok("notes/Alpha.MD".into())
        );
        assert!(is_markdown_name("a.md"));
        assert!(!is_markdown_name("a.txt"));
        assert!(is_hidden_segment(".obsidian"));
        assert!(!is_hidden_segment("obsidian"));
    }

    #[test]
    fn capture_target_and_no_overwrite_checks() {
        assert_eq!(
            validate_capture_target("inbox", "seed.md"),
            Ok("inbox/seed.md".into())
        );
        assert_eq!(
            validate_capture_target("daily/2026", "note.MD"),
            Ok("daily/2026/note.MD".into())
        );
        for (dir, file) in [
            ("", "a.md"),
            ("../inbox", "a.md"),
            (".hidden", "a.md"),
            ("inbox", "a.txt"),
            ("inbox", "../a.md"),
            ("inbox", ".a.md"),
            ("a\\b", "a.md"),
            ("a\0b", "a.md"),
        ] {
            assert!(validate_capture_target(dir, file).is_err(), "{dir}/{file}");
        }
        let existing = vec!["inbox/Seed.md".to_owned()];
        assert!(matches!(
            check_capture_no_overwrite("inbox/seed.md", &existing),
            Err(MirrorError::AlreadyExists(_))
        ));
        assert!(check_capture_no_overwrite("inbox/other.md", &existing).is_ok());
    }

    #[test]
    fn mirror_outside_index_rejects_overlap_and_traversal() {
        let base = Path::new("/data/user/0/com.hedronite.pendant");
        let mirror = base.join("vault-mirror");
        let index = base.join("no_backup/notes-index");
        assert!(check_mirror_outside_index(&mirror, &index).is_ok());
        assert!(check_mirror_outside_index(&index, &index).is_err());
        assert!(check_mirror_outside_index(&index.join("sub"), &index).is_err());
        assert!(check_mirror_outside_index(&base.join("no_backup"), &index).is_err());
        assert!(check_mirror_outside_index(Path::new("/a/../b"), &index).is_err());
        assert!(check_mirror_outside_index(Path::new(""), &index).is_err());
    }

    #[test]
    fn plan_mirror_handles_copy_skip_and_prune() {
        let remote = vec![
            MirrorEntry::file("same.md", 10, 100),
            MirrorEntry::file("changed.md", 20, 200),
            MirrorEntry::file("new.MD", 5, 300),
            MirrorEntry::file(".obsidian/config.md", 1, 1),
            MirrorEntry::symlink("link.md"),
            MirrorEntry::file("photo.png", 99, 1),
        ];
        let local = vec![
            MirrorEntry::file("same.md", 10, 100),
            MirrorEntry::file("changed.md", 18, 150),
            MirrorEntry::file("deleted.md", 7, 50),
            MirrorEntry::file(".hidden.md", 1, 1),
        ];
        assert_eq!(
            plan_mirror(&remote, &local),
            Ok(MirrorPlan {
                to_copy: vec!["changed.md".into(), "new.MD".into()],
                unchanged_skip: vec!["same.md".into()],
                to_prune: vec!["deleted.md".into()],
            })
        );
    }

    #[test]
    fn plan_mirror_rejects_unsafe_paths_and_formats_errors() {
        let bad_remote = vec![MirrorEntry::file("../escape.md", 1, 1)];
        assert!(matches!(
            plan_mirror(&bad_remote, &[]),
            Err(MirrorError::InvalidPath(_))
        ));
        let bad_local = vec![MirrorEntry::file("a\\b.md", 1, 1)];
        assert!(matches!(
            plan_mirror(&[], &bad_local),
            Err(MirrorError::InvalidPath(_))
        ));
        assert!(matches!(
            plan_mirror(&[MirrorEntry::file("a//b.md", 1, 1)], &[]),
            Err(MirrorError::InvalidPath(_))
        ));
        assert!(matches!(
            plan_mirror(&[MirrorEntry::file("/abs.md", 1, 1)], &[]),
            Err(MirrorError::InvalidPath(_))
        ));
        assert!(matches!(
            plan_mirror(&[MirrorEntry::file("bad\0.md", 1, 1)], &[]),
            Err(MirrorError::InvalidPath(_))
        ));
        assert!(matches!(
            plan_mirror(&[MirrorEntry::file("", 1, 1)], &[]),
            Err(MirrorError::InvalidPath(_))
        ));
        assert_eq!(
            MirrorError::InvalidPath("x".into()).to_string(),
            "invalid mirror path: x"
        );
        assert_eq!(
            MirrorError::IndexOverlap.to_string(),
            "mirror directory overlaps index directory"
        );
        assert_eq!(
            MirrorError::AlreadyExists("n.md".into()).to_string(),
            "capture target already exists: n.md"
        );
    }
}
