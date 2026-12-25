//! Vault-confined note reading, document listing, and path-free health views.
//!
//! All functions here run on the `pendant-notes` worker thread. Raw host and
//! vault paths are scrubbed from every returned error and struct.

use std::cmp::Reverse;
use std::fs;
use std::path::{Component, Path, PathBuf};

use lapis_lattice::{Document, Engine, Health, ListParams, Neighbor};

use super::{index_failure, StoreError};

/// One indexed note row for recents and folder listings.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct NoteSummary {
    /// Path relative to the vault root using `/` separators.
    pub rel_path: String,
    /// Display title (indexed title, else file stem).
    pub title: String,
    /// Parent folder relative to the vault root (empty string at root).
    pub folder: String,
    /// File modification time in milliseconds since Unix epoch, if recorded.
    pub updated_at: Option<u64>,
}

/// One resolved or unresolved wikilink edge on a note.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct NoteLink {
    /// Target (or source, for backlinks) note path relative to the vault.
    pub path: Option<String>,
    /// Raw link target written inside `[[...]]`.
    pub dst_raw: String,
    /// Optional display alias (`[[target|alias]]`).
    pub alias: Option<String>,
    /// Optional heading anchor (`[[target#anchor]]`).
    pub anchor: Option<String>,
    /// Whether the target resolved to an indexed note.
    pub resolved: bool,
}

/// Full contents and hop-1 link neighborhood of one vault-confined note.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct NoteDetail {
    /// Path relative to the vault root using `/` separators.
    pub rel_path: String,
    /// Display title (indexed title, else first `# ` heading, else file stem).
    pub title: String,
    /// Raw UTF-8 Markdown contents.
    pub body: String,
    /// Outgoing wikilinks (`engine.neighbors(path, "out")`).
    pub links: Vec<NoteLink>,
    /// Incoming backlinks (`engine.neighbors(path, "in")`).
    pub backlinks: Vec<NoteLink>,
}

/// Path-free counts describing the local notes index.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct VaultHealth {
    /// Engine status string (for example `"ok"`).
    pub status: String,
    /// Number of indexed Markdown documents.
    pub documents_indexed: u64,
    /// Indexed paths missing on disk, new walkable files, or mtime drift.
    pub stale_documents: u64,
    /// Total searchable text chunks in the index.
    pub chunks: u64,
    /// Total vector embeddings stored (`0` when semantic search is off).
    pub vectors: u64,
    /// Whether the wikilink graph has been built at least once.
    pub graph_built: bool,
    /// Total wikilink edges recorded.
    pub edges: u64,
    /// Total unresolved (dangling) wikilink edges.
    pub dangling_links: u64,
}

/// Extracts the parent folder of a vault-relative path (`""` at vault root).
pub(super) fn folder_of(rel_path: &str) -> String {
    rel_path
        .rsplit_once('/')
        .map_or_else(String::new, |(parent, _)| parent.to_owned())
}

/// Extracts the filename stem of a vault-relative path as a fallback title.
pub(super) fn stem_of(rel_path: &str) -> String {
    Path::new(rel_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(rel_path)
        .to_owned()
}

/// Picks the best display title: indexed title, first `# ` heading, or stem.
pub(super) fn extract_title(rel_path: &str, body: &str, indexed_title: Option<&str>) -> String {
    if let Some(title) = indexed_title.map(str::trim).filter(|s| !s.is_empty()) {
        return title.to_owned();
    }
    if let Some(heading) = body.lines().find_map(|line| {
        line.strip_prefix("# ")
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }) {
        return heading.to_owned();
    }
    stem_of(rel_path)
}

/// Converts a Lapis [`Document`] into a path-safe [`NoteSummary`].
pub(super) fn summarize_doc(doc: Document) -> NoteSummary {
    let title = extract_title(&doc.path, "", doc.title.as_deref());
    let folder = folder_of(&doc.path);
    NoteSummary {
        rel_path: doc.path,
        title,
        folder,
        updated_at: doc.updated_at,
    }
}

/// Converts and sorts documents newest-first, tie-breaking by relative path.
pub(super) fn summarize_documents(docs: Vec<Document>) -> Vec<NoteSummary> {
    let mut rows: Vec<NoteSummary> = docs.into_iter().map(summarize_doc).collect();
    rows.sort_by(|a, b| {
        Reverse(a.updated_at.unwrap_or(0))
            .cmp(&Reverse(b.updated_at.unwrap_or(0)))
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    rows
}

/// Converts a Lapis [`Neighbor`] into [`NoteLink`].
pub(super) fn map_link(n: Neighbor) -> NoteLink {
    NoteLink {
        path: n.path,
        dst_raw: n.dst_raw,
        alias: n.alias,
        anchor: n.anchor,
        resolved: n.resolved,
    }
}

/// Converts a Lapis [`Health`] into path-free [`VaultHealth`].
pub(super) fn map_health(h: Health) -> VaultHealth {
    VaultHealth {
        status: h.status,
        documents_indexed: h.documents_indexed,
        stale_documents: h.stale_documents,
        chunks: h.chunks,
        vectors: h.vectors,
        graph_built: h.graph.built,
        edges: h.graph.edges,
        dangling_links: h.graph.dangling_links,
    }
}

/// Validates that `rel_path` contains only normal relative path components.
pub(super) fn validate_rel_path(rel_path: &str) -> Result<String, StoreError> {
    if rel_path.is_empty() || rel_path.contains('\0') || rel_path.contains('\\') {
        return Err(StoreError::Path("invalid note path".into()));
    }
    let mut parts = Vec::new();
    for component in Path::new(rel_path).components() {
        let Component::Normal(seg) = component else {
            return Err(StoreError::Path(
                "note path must be relative without traversal".into(),
            ));
        };
        let text = seg
            .to_str()
            .ok_or_else(|| StoreError::Path("note path is not valid UTF-8".into()))?;
        parts.push(text);
    }
    Ok(parts.join("/"))
}

/// Verifies `rel_path` resolves canonically to a regular file inside `vault`.
pub(super) fn confined_note_path(
    vault: &Path,
    rel_path: &str,
) -> Result<(String, PathBuf), StoreError> {
    let normalized = validate_rel_path(rel_path)?;
    let vault_canon = fs::canonicalize(vault)
        .map_err(|e| StoreError::Path(format!("vault directory unavailable ({:?})", e.kind())))?;
    let resolved = fs::canonicalize(vault_canon.join(&normalized))
        .map_err(|e| StoreError::Path(format!("note not found ({:?})", e.kind())))?;
    if !resolved.starts_with(&vault_canon) {
        return Err(StoreError::Path("note path escapes vault".into()));
    }
    let is_file = fs::metadata(&resolved)
        .map(|m| m.is_file())
        .unwrap_or(false);
    if !is_file {
        return Err(StoreError::Path("note is not a file".into()));
    }
    Ok((normalized, resolved))
}

/// Queries indexed documents for the worker thread.
pub(super) fn list_with_engine(
    engine: &Engine,
    prefix: Option<&str>,
    limit: u32,
) -> Result<Vec<NoteSummary>, StoreError> {
    let params = ListParams {
        prefix: prefix.map(str::to_owned),
        limit,
        ..ListParams::default()
    };
    let docs = engine
        .documents(&params)
        .map_err(|e| StoreError::Path(index_failure(&e)))?;
    Ok(summarize_documents(docs))
}

/// Reads one vault-confined note and its hop-1 links/backlinks on the worker.
pub(super) fn read_with_engine(
    engine: &Engine,
    vault: &Path,
    rel_path: &str,
) -> Result<NoteDetail, StoreError> {
    let (normalized, resolved) = confined_note_path(vault, rel_path)?;
    let body = fs::read_to_string(&resolved)
        .map_err(|e| StoreError::Path(format!("note could not be read ({:?})", e.kind())))?;
    let indexed_title = engine
        .documents(&ListParams {
            prefix: Some(normalized.clone()),
            ..ListParams::default()
        })
        .ok()
        .and_then(|docs| docs.into_iter().find(|d| d.path == normalized))
        .and_then(|doc| doc.title);
    let title = extract_title(&normalized, &body, indexed_title.as_deref());
    let links = engine
        .neighbors(&normalized, "out")
        .map_err(|e| StoreError::Path(index_failure(&e)))?
        .into_iter()
        .map(map_link)
        .collect();
    let backlinks = engine
        .neighbors(&normalized, "in")
        .map_err(|e| StoreError::Path(index_failure(&e)))?
        .into_iter()
        .map(map_link)
        .collect();
    Ok(NoteDetail {
        rel_path: normalized,
        title,
        body,
        links,
        backlinks,
    })
}

/// Reads path-free index counts on the worker thread.
pub(super) fn health_with_engine(engine: &Engine) -> Result<VaultHealth, StoreError> {
    let health = engine
        .health()
        .map_err(|e| StoreError::Path(index_failure(&e)))?;
    Ok(map_health(health))
}

/// Worker-thread read/list/health job variants dispatched by [`dispatch_job`].
pub(super) enum ReadJob {
    List {
        prefix: Option<String>,
        limit: u32,
        reply: std::sync::mpsc::Sender<Result<Vec<NoteSummary>, StoreError>>,
    },
    Read {
        rel_path: String,
        reply: std::sync::mpsc::Sender<Result<NoteDetail, StoreError>>,
    },
    Health {
        reply: std::sync::mpsc::Sender<Result<VaultHealth, StoreError>>,
    },
}

/// Runs one read/list/health job on the worker thread.
pub(super) fn dispatch_job(engine: &Engine, vault: &Path, job: ReadJob) {
    match job {
        ReadJob::List {
            prefix,
            limit,
            reply,
        } => {
            reply
                .send(list_with_engine(engine, prefix.as_deref(), limit))
                .ok();
        }
        ReadJob::Read { rel_path, reply } => {
            reply.send(read_with_engine(engine, vault, &rel_path)).ok();
        }
        ReadJob::Health { reply } => {
            reply.send(health_with_engine(engine)).ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use lapis_lattice::{Document, Graph, Health, Neighbor};

    use super::*;
    use crate::{Config, Store};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn rm(path: &Path) {
        fs::remove_dir_all(path).ok();
    }

    fn temp_dir(label: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pendant-read-test-{label}-{}-{n}",
            std::process::id()
        ));
        rm(&dir);
        fs::create_dir_all(&dir).ok();
        dir
    }

    fn mk_doc(path: &str, title: Option<&str>, updated_at: Option<u64>) -> Document {
        Document {
            path: path.into(),
            kind: "markdown".into(),
            title: title.map(str::to_owned),
            domain: None,
            doc_type: None,
            status: None,
            priority: None,
            tags: Vec::new(),
            updated_at,
            hash: None,
        }
    }

    #[test]
    fn title_folder_and_sorting_helpers_are_deterministic() {
        assert_eq!(folder_of("root.md"), "");
        assert_eq!(folder_of("a/b/note.md"), "a/b");
        assert_eq!(stem_of("a/b/hello-world.md"), "hello-world");
        assert_eq!(
            extract_title("a.md", "# Heading\nbody", Some("Meta")),
            "Meta"
        );
        assert_eq!(
            extract_title("a.md", "# Heading\nbody", Some("   ")),
            "Heading"
        );
        assert_eq!(extract_title("a.md", "plain body", None), "a");

        let rows = summarize_documents(vec![
            mk_doc("z.md", None, Some(100)),
            mk_doc("b.md", Some("B"), Some(200)),
            mk_doc("a.md", Some("A"), Some(200)),
            mk_doc("old.md", None, None),
        ]);
        let paths: Vec<&str> = rows.iter().map(|r| r.rel_path.as_str()).collect();
        assert_eq!(paths, vec!["a.md", "b.md", "z.md", "old.md"]);
        assert_eq!(rows.first().map(|r| r.title.as_str()), Some("A"));
        assert_eq!(rows.get(2).map(|r| r.folder.as_str()), Some(""));
    }

    #[test]
    fn map_link_and_map_health_scrub_db_path() {
        let link = map_link(Neighbor {
            path: Some("target.md".into()),
            dst_raw: "target".into(),
            alias: Some("T".into()),
            anchor: Some("sec".into()),
            resolved: true,
            dir: "out".into(),
        });
        assert_eq!(link.path.as_deref(), Some("target.md"));
        assert_eq!(link.dst_raw, "target");
        assert_eq!(link.alias.as_deref(), Some("T"));
        assert_eq!(link.anchor.as_deref(), Some("sec"));
        assert!(link.resolved);

        let health = map_health(Health {
            status: "ok".into(),
            documents_indexed: 3,
            stale_documents: 1,
            db_path: "/secret/host/path/lattice.db".into(),
            embedder: "none",
            embed_model: None,
            embed_dim: None,
            chunks: 12,
            vectors: 0,
            graph: Graph {
                built: true,
                edges: 5,
                dangling_links: 2,
            },
        });
        assert_eq!(health.status, "ok");
        assert_eq!(health.documents_indexed, 3);
        assert_eq!(health.stale_documents, 1);
        assert_eq!(health.chunks, 12);
        assert_eq!(health.vectors, 0);
        assert!(health.graph_built);
        assert_eq!(health.edges, 5);
        assert_eq!(health.dangling_links, 2);
        assert!(!format!("{health:?}").contains("/secret/"));
    }

    #[test]
    fn validate_and_confine_reject_traversal_and_symlink_escape() {
        for bad in [
            "",
            "/etc/passwd",
            "../secret.md",
            "a/../b.md",
            "./a.md",
            "a\\b.md",
            "bad\0.md",
        ] {
            assert!(validate_rel_path(bad).is_err(), "must reject {bad:?}");
        }
        assert_eq!(
            validate_rel_path("inbox/note.md").ok(),
            Some("inbox/note.md".into())
        );

        let root = temp_dir("confine");
        let vault = root.join("vault");
        let outside = root.join("outside.md");
        assert!(fs::create_dir_all(vault.join("sub")).is_ok());
        assert!(fs::write(&outside, "secret outside").is_ok());
        assert!(fs::write(vault.join("ok.md"), "inside").is_ok());
        assert!(symlink(&outside, vault.join("escape.md")).is_ok());

        let err = confined_note_path(&vault, "escape.md").err();
        assert!(err.is_some());
        let msg = err.map(|e| e.to_string()).unwrap_or_default();
        assert!(msg.contains("escapes vault"), "got {msg}");
        assert!(
            !msg.contains(&root.display().to_string()),
            "leaked path: {msg}"
        );

        assert!(confined_note_path(&vault, "sub").is_err());
        assert!(confined_note_path(&vault, "missing.md").is_err());
        let ok = confined_note_path(&vault, "ok.md");
        assert_eq!(ok.as_ref().ok().map(|p| p.0.as_str()), Some("ok.md"));

        rm(&root);
    }

    fn seed_two_note_vault(root: &Path) -> Result<Store, StoreError> {
        let vault = root.join("vault");
        let idx = root.join("index");
        fs::create_dir_all(vault.join("inbox"))
            .map_err(|e| StoreError::Path(format!("mkdir failed ({:?})", e.kind())))?;
        fs::write(
            vault.join("alpha.md"),
            "---\ntitle: Alpha Meta\n---\n# Alpha Heading\n\nSee [[inbox/beta]].\n",
        )
        .map_err(|e| StoreError::Path(format!("write alpha failed ({:?})", e.kind())))?;
        fs::write(
            vault.join("alpha-two.md"),
            "---\ntitle: Wrong Alpha\n---\n# Wrong\n",
        )
        .map_err(|e| StoreError::Path(format!("write alpha-two failed ({:?})", e.kind())))?;
        fs::write(
            vault.join("inbox/beta.md"),
            "# Beta\n\nBack to [[alpha]].\n",
        )
        .map_err(|e| StoreError::Path(format!("write beta failed ({:?})", e.kind())))?;
        Store::open_for_read_test(
            Config {
                vault,
                inbox: "inbox".into(),
            },
            idx,
        )
    }

    fn check_alpha_detail(store: &Store) {
        let d = store.read_note("alpha.md").ok();
        assert_eq!(d.as_ref().map(|x| x.rel_path.as_str()), Some("alpha.md"));
        assert_eq!(d.as_ref().map(|x| x.title.as_str()), Some("Alpha Meta"));
        assert!(d
            .as_ref()
            .is_some_and(|x| x.body.contains("[[inbox/beta]]")));
        assert_eq!(
            d.as_ref().map(|x| (x.links.len(), x.backlinks.len())),
            Some((1, 1))
        );
    }

    #[test]
    fn store_list_read_and_health_work_off_ui_thread() {
        let root = temp_dir("store-ops");
        let root_str = root.display().to_string();
        let Ok(store) = seed_two_note_vault(&root) else {
            rm(&root);
            return;
        };
        let health_res = store.health();
        assert_eq!(
            health_res
                .as_ref()
                .ok()
                .map(|h| (h.documents_indexed, h.graph_built)),
            Some((3, true))
        );
        assert!(!format!("{health_res:?}").contains(&root_str));
        assert_eq!(
            store.list_documents(None, 20).ok().map(|v| v.len()),
            Some(3)
        );
        assert_eq!(store.list_documents(None, 2).ok().map(|v| v.len()), Some(2));
        assert_eq!(
            store
                .list_documents(Some("inbox"), 20)
                .ok()
                .map(|v| v.len()),
            Some(1)
        );
        check_alpha_detail(&store);
        drop(store);
        rm(&root);
    }

    #[test]
    fn read_note_finds_frontmatter_title_past_default_limit() {
        let root = temp_dir("prefix-cap");
        let vault = root.join("vault");
        fs::create_dir_all(&vault).ok();
        for i in 0..52 {
            fs::write(vault.join(format!("a-{i:02}.md")), "# Filler\n").ok();
        }
        fs::write(
            vault.join("z-target.md"),
            "---\ntitle: Target Meta\n---\n# Target Heading\n",
        )
        .ok();
        let store = Store::open_for_read_test(
            Config {
                vault,
                inbox: "inbox".into(),
            },
            root.join("index"),
        );
        let detail = store
            .as_ref()
            .ok()
            .and_then(|s| s.read_note("z-target.md").ok());
        assert_eq!(
            detail.as_ref().map(|d| d.title.as_str()),
            Some("Target Meta")
        );
        drop(store);
        rm(&root);
    }
}
