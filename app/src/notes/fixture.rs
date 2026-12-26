//! Deterministic synthetic vault fixture for offline smoke checks (`G4`).
//!
//! Zero private Atrium content. All seeded notes live strictly outside the
//! private SQLite index directory.

use std::fs;
use std::path::Path;

use crate::notes::model::today_ymd;
use crate::Store;

/// Total synthetic notes seeded by [`seed_fixture_vault`] (`>= 26`).
pub const FIXTURE_NOTE_COUNT: usize = 28;

/// Path-free results from [`run_fixture_self_check`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct FixtureCheck {
    /// Total indexed documents reported by `Store::health`.
    pub doc_count: u64,
    /// FTS5 hit count for `"pendant"`.
    pub search_hits: usize,
    /// Outgoing wikilinks on `welcome.md`.
    pub links: usize,
    /// Incoming backlinks on `welcome.md`.
    pub backlinks: usize,
    /// Relative path of the created probe capture.
    pub captured_path: String,
    /// Whether the duplicate-title capture was refused cleanly.
    pub duplicate_refused: bool,
    /// Whether `store.index_dir()` sits strictly outside `vault_dir`.
    pub index_outside_vault: bool,
}

fn core_notes() -> [(&'static str, &'static str); 6] {
    [
        (
            "welcome.md",
            "---\ntitle: Welcome\n---\n# Welcome\n\nSynthetic offline vault for Pendant.\nLinks: [[projects/pendant]], [[projects/lapis]], [[inbox/seed]].\n",
        ),
        (
            "index.md",
            "---\ntitle: Vault Index\n---\n# Vault Index\n\nStart at [[welcome]] or [[projects/pendant]].\n",
        ),
        (
            "projects/pendant.md",
            "---\ntitle: Pendant Notes\n---\n# Pendant Notes\n\nOffline pendant mobile reader powered by [[projects/lapis]] and [[projects/terminal]].\nBack to [[welcome]].\n",
        ),
        (
            "projects/lapis.md",
            "---\ntitle: Lapis Lattice\n---\n# Lapis Lattice\n\nEmbedded SQLite FTS5 index used by [[projects/pendant]].\n",
        ),
        (
            "projects/terminal.md",
            "---\ntitle: Native Terminal\n---\n# Native Terminal\n\nRead-only ANSI view for [[projects/pendant]].\n",
        ),
        (
            "inbox/seed.md",
            "---\ntitle: Seed Idea\n---\n# Seed Idea\n\nInitial inbox capture pointing back to [[welcome]].\n",
        ),
    ]
}

fn write_note(vault_dir: &Path, rel: &str, body: &str) -> Result<(), String> {
    let full = vault_dir.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("fixture mkdir failed ({:?})", e.kind()))?;
    }
    fs::write(&full, body).map_err(|e| format!("fixture write failed ({:?})", e.kind()))
}

fn seed_dated_notes(vault_dir: &Path) -> Result<usize, String> {
    let mut written = 0usize;
    for day in 20..=25u32 {
        let rel = format!("daily/2026-12-{day:02}.md");
        let body = format!(
            "---\ntitle: Daily 2026-12-{day:02}\n---\n# Daily 2026-12-{day:02}\n\nReviewed [[projects/pendant]] progress.\n"
        );
        write_note(vault_dir, &rel, &body)?;
        written += 1;
    }
    Ok(written)
}

fn seed_reference_notes(vault_dir: &Path) -> Result<usize, String> {
    let mut written = 0usize;
    for n in 1..=16u32 {
        let rel = format!("reference/note-{n:02}.md");
        let body = format!(
            "---\ntitle: Reference {n:02}\n---\n# Reference {n:02}\n\nSynthetic fixture entry {n} for offline search and folders.\n"
        );
        write_note(vault_dir, &rel, &body)?;
        written += 1;
    }
    Ok(written)
}

/// Seeds [`FIXTURE_NOTE_COUNT`] deterministic synthetic Markdown notes into `vault_dir`.
///
/// # Errors
///
/// Returns a path-free message if creating directories or writing files fails.
pub fn seed_fixture_vault(vault_dir: &Path) -> Result<usize, String> {
    if vault_dir.exists() {
        fs::remove_dir_all(vault_dir)
            .map_err(|e| format!("fixture reset failed ({:?})", e.kind()))?;
    }
    fs::create_dir_all(vault_dir).map_err(|e| format!("fixture root failed ({:?})", e.kind()))?;
    let mut written = 0usize;
    for (rel, body) in core_notes() {
        write_note(vault_dir, rel, body)?;
        written += 1;
    }
    written += seed_dated_notes(vault_dir)?;
    written += seed_reference_notes(vault_dir)?;
    Ok(written)
}

fn duplicate_refusal_ok<T, E>(dup_res: &Result<T, E>, before: &[u8], after: &[u8]) -> bool {
    dup_res.is_err() && before == after
}

fn verify_duplicate_capture(store: &Store, vault_dir: &Path) -> Result<(String, bool), String> {
    let created = today_ymd();
    let probe_title = "Fixture Probe";
    let first = store
        .capture(probe_title, Some("Synthetic probe body.\n"), &created)
        .map_err(|e| format!("fixture capture failed: {e}"))?;
    let note_file = vault_dir.join(&first.note.path);
    let first_bytes =
        fs::read(&note_file).map_err(|e| format!("fixture read-back failed ({:?})", e.kind()))?;
    let dup_res = store.capture(probe_title, Some("Overwrite attempt.\n"), &created);
    let after_bytes =
        fs::read(&note_file).map_err(|e| format!("fixture verify failed ({:?})", e.kind()))?;
    let refused = duplicate_refusal_ok(&dup_res, &first_bytes, &after_bytes);
    Ok((first.note.path, refused))
}

fn check_graph_and_search(store: &Store) -> Result<(u64, usize, usize, usize), String> {
    let health = store
        .health()
        .map_err(|e| format!("fixture health failed: {e}"))?;
    let hits = store
        .search("pendant", 20)
        .map_err(|e| format!("fixture search failed: {e}"))?;
    let detail = store
        .read_note("welcome.md")
        .map_err(|e| format!("fixture read failed: {e}"))?;
    Ok((
        health.documents_indexed,
        hits.len(),
        detail.links.len(),
        detail.backlinks.len(),
    ))
}

/// Runs the offline `G4` smoke verification sequence against an open fixture [`Store`].
///
/// # Errors
///
/// Returns a path-free message if any probe fails.
pub fn run_fixture_self_check(store: &Store, vault_dir: &Path) -> Result<FixtureCheck, String> {
    let (doc_count, search_hits, links, backlinks) = check_graph_and_search(store)?;
    let (captured_path, duplicate_refused) = verify_duplicate_capture(store, vault_dir)?;
    let index_outside_vault =
        crate::mirror::check_mirror_outside_index(vault_dir, store.index_dir()).is_ok();
    Ok(FixtureCheck {
        doc_count,
        search_hits,
        links,
        backlinks,
        captured_path,
        duplicate_refused,
        index_outside_vault,
    })
}

/// Formats one path-free `notes-ui:` log line for simulator smoke checks.
pub fn format_fixture_log(check: &FixtureCheck) -> String {
    format!(
        "notes-ui: fixture docs={} search_hits={} links={} backlinks={} duplicate_refused={} index_outside_vault={}",
        check.doc_count,
        check.search_hits,
        check.links,
        check.backlinks,
        check.duplicate_refused,
        check.index_outside_vault
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Config;

    #[test]
    fn seed_fixture_and_self_check_pass_offline() {
        let root = std::env::temp_dir().join(format!("pendant-notes-fix-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let vault = root.join("vault");
        let idx = root.join("index");

        let count = seed_fixture_vault(&vault);
        assert_eq!(count, Ok(FIXTURE_NOTE_COUNT));
        assert!(count.unwrap_or(0) >= 26);

        let store_res = crate::store::Store::open_for_read_test(
            Config {
                vault: vault.clone(),
                inbox: "inbox".into(),
            },
            idx,
        );
        assert!(store_res.is_ok(), "fixture store failed");
        if let Ok(store) = store_res {
            let check_res = run_fixture_self_check(&store, &vault);
            assert!(
                check_res.is_ok(),
                "fixture self-check failed: {check_res:?}"
            );
            if let Ok(check) = check_res {
                assert_eq!(check.doc_count, 28);
                assert!(check.search_hits >= 1);
                assert!(check.links >= 2);
                assert!(check.backlinks >= 2);
                assert!(check.duplicate_refused);
                assert!(check.captured_path.starts_with("inbox/"));
                assert!(vault.join(&check.captured_path).exists());
                assert!(check.index_outside_vault);
                assert!(format_fixture_log(&check).starts_with("notes-ui: fixture docs=28 "));
            }
            drop(store);
        }
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn duplicate_refusal_requires_both_error_and_unchanged_bytes() {
        assert!(duplicate_refusal_ok::<(), &str>(&Err("exists"), b"a", b"a"));
        assert!(!duplicate_refusal_ok::<(), &str>(&Ok(()), b"a", b"a"));
        assert!(!duplicate_refusal_ok::<(), &str>(
            &Err("exists"),
            b"a",
            b"b"
        ));
    }
}
