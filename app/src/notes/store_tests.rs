use super::*;
use std::sync::mpsc::Receiver;
use std::thread::ThreadId;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Unique per call: pid, nanos and a counter.
fn dir(name: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!(
        "pendant-store-{name}-{}-{n}-{seq}",
        std::process::id()
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Two made-up notes.
fn vault() -> PathBuf {
    let d = dir("vault");
    std::fs::create_dir_all(d.join("notes")).unwrap();
    std::fs::write(
        d.join("notes/Welcome.md"),
        "---\nname: Welcome\n---\n# Welcome\n\nSee [[Alpha]].\n",
    )
    .unwrap();
    std::fs::write(
        d.join("notes/Alpha.md"),
        "---\nname: Alpha\n---\n# Alpha\n\nMarigold first, then back to [[Welcome]].\n",
    )
    .unwrap();
    d
}

/// Every file under `root` with its bytes, sorted.
fn tree(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    fn walk(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let ft = entry.file_type().unwrap();
            if ft.is_dir() {
                walk(&entry.path(), out);
            } else if ft.is_file() {
                out.push((entry.path(), std::fs::read(entry.path()).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out.sort();
    out
}

struct Refreshed {
    trigger: Trigger,
    result: Result<RefreshReport, StoreError>,
    thread: Option<String>,
    id: ThreadId,
}

fn config(vault: &Path) -> Config {
    Config {
        vault: vault.to_path_buf(),
        inbox: "inbox".into(),
    }
}

/// Tests pick a scratch index directory through the crate-private
/// `open_in`; the public `open` takes none.
fn open(config: Config, index_dir: &Path) -> (Store, Receiver<Refreshed>) {
    let (tx, rx) = mpsc::channel();
    let store = Store::open_in(
        config,
        index_dir.to_path_buf(),
        Box::new(move |trigger, result| {
            let me = thread::current();
            let _sent = tx.send(Refreshed {
                trigger,
                result,
                thread: me.name().map(str::to_string),
                id: me.id(),
            });
        }),
    )
    .unwrap();
    (store, rx)
}

fn next(done: &Receiver<Refreshed>) -> Refreshed {
    done.recv_timeout(Duration::from_secs(60)).unwrap()
}

fn counts(r: &RefreshReport) -> (u64, u64, u64) {
    (r.added, r.updated, r.removed)
}

/// The `-shm` file is left out: SQLite updates its read marks on every read.
fn index_files(db: &Path) -> Vec<Option<Vec<u8>>> {
    let wal = PathBuf::from(format!("{}-wal", db.display()));
    vec![std::fs::read(db).ok(), std::fs::read(wal).ok()]
}

fn rows(db: &Path) -> Vec<Vec<rusqlite::types::Value>> {
    let conn = rusqlite::Connection::open(db).unwrap();
    let mut stmt = conn
        .prepare("SELECT path, mtime, size, hash FROM documents ORDER BY path")
        .unwrap();
    stmt.query_map([], |r| (0..4).map(|i| r.get(i)).collect())
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn paths(store: &Store, query: &str) -> Vec<String> {
    store
        .search(query, 10)
        .unwrap()
        .into_iter()
        .map(|h| h.path)
        .collect()
}

#[cfg(target_vendor = "apple")]
fn excluded_from_backup(dir: &Path) -> bool {
    use objc2_foundation::{NSNumber, NSString, NSURLIsExcludedFromBackupKey, NSURL};
    let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(dir.to_str().unwrap()), true);
    let mut value = None;
    // SAFETY: a typed file NSURL, a Foundation key constant, and an
    // out-slot objc2 types as Option<Retained<AnyObject>>.
    unsafe { url.getResourceValue_forKey_error(&mut value, NSURLIsExcludedFromBackupKey) }.unwrap();
    value
        .and_then(|v| v.downcast::<NSNumber>().ok())
        .is_some_and(|n| n.as_bool())
}

/// G1a: the index builds in app storage outside the vault, the vault gains
/// no file, the directory is excluded from backups, and search reads it.
#[test]
fn the_index_lives_outside_the_vault_and_out_of_backups() {
    let v = vault();
    let before = tree(&v);
    let app = dir("app");
    let index = app.join("Library/Application Support/notes-index");
    let (store, done) = open(config(&v), &index);

    assert_eq!(store.index_dir(), index.canonicalize().unwrap());
    assert!(store.index_dir().join("lattice.sqlite").is_file());
    store.launched().unwrap();
    let r = next(&done);
    assert_eq!(counts(&r.result.unwrap()), (2, 0, 0));
    assert_eq!(paths(&store, "marigold"), ["notes/Alpha.md"]);
    assert_eq!(tree(&v), before, "the vault gains no file");
    #[cfg(target_vendor = "apple")]
    assert!(
        excluded_from_backup(store.index_dir()),
        "the index directory is excluded from backups"
    );
    drop(store);
    std::fs::remove_dir_all(&v).ok();
    std::fs::remove_dir_all(&app).ok();
}

/// G1b: the vault, a directory inside it, a `..` walk back into it, and a
/// symlink into it are each refused, and nothing appears anywhere.
#[cfg(unix)]
#[test]
fn an_index_in_the_vault_is_refused_before_a_write() {
    let v = vault();
    let before = tree(&v);
    let outside = dir("outside");
    std::os::unix::fs::symlink(v.join("notes"), outside.join("in-vault")).unwrap();
    let cases = [
        v.clone(),
        v.join("idx"),
        outside.join("..").join(v.file_name().unwrap()).join("idx"),
        outside.join("in-vault"),
        outside.join("in-vault/deeper"),
    ];
    for index in cases {
        let err = Store::open_in(config(&v), index.clone(), Box::new(|_, _| {})).err();
        assert!(
            matches!(err, Some(StoreError::Index(lapis_lattice::Error::Usage(_)))),
            "{}: {err:?}",
            index.display()
        );
        assert!(
            !index.join("lattice.sqlite").exists(),
            "{}",
            index.display()
        );
    }
    assert_eq!(tree(&v), before, "a refusal writes nothing in the vault");
    let left: Vec<_> = std::fs::read_dir(&outside)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(
        left,
        ["in-vault"],
        "a refusal creates nothing outside it either"
    );
    std::fs::remove_dir_all(&outside).ok();
    std::fs::remove_dir_all(&v).ok();
}

/// G2a: launch and foreground refreshes run on the store's worker, not on
/// the thread that asked for them.
#[test]
fn refresh_runs_off_the_calling_thread() {
    let v = vault();
    let app = dir("app");
    let (store, done) = open(config(&v), &app.join("index"));
    let ui = thread::current().id();

    store.launched().unwrap();
    store.foregrounded().unwrap();
    for want in [Trigger::Launch, Trigger::Foreground] {
        let r = next(&done);
        assert_eq!(r.trigger, want);
        assert!(r.result.is_ok());
        assert_eq!(r.thread.as_deref(), Some(WORKER));
        assert_ne!(r.id, ui, "refresh ran on the caller's thread");
    }
    drop(store);
    std::fs::remove_dir_all(&v).ok();
    std::fs::remove_dir_all(&app).ok();
}

/// G2b: a refresh with nothing changed commits nothing and leaves the
/// index files' bytes as they were.
#[test]
fn a_no_change_refresh_writes_nothing() {
    let v = vault();
    let app = dir("app");
    let (store, done) = open(config(&v), &app.join("index"));
    store.launched().unwrap();
    assert_eq!(counts(&next(&done).result.unwrap()), (2, 0, 0));

    let db = store.index_dir().join("lattice.sqlite");
    // data_version moves when another connection commits.
    let probe = rusqlite::Connection::open(&db).unwrap();
    let version = || {
        probe
            .query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    let v0 = version();
    let files = index_files(&db);
    assert!(
        files.first().and_then(Option::as_ref).is_some(),
        "the index file exists"
    );

    store.foregrounded().unwrap();
    assert_eq!(counts(&next(&done).result.unwrap()), (0, 0, 0));
    assert_eq!(version(), v0, "the no-change refresh committed");
    assert_eq!(index_files(&db), files, "the no-change refresh wrote bytes");
    drop(probe);
    drop(store);
    std::fs::remove_dir_all(&v).ok();
    std::fs::remove_dir_all(&app).ok();
}

/// G2b: a refresh that fails after it already rewrote a changed note rolls
/// back whole: the rows and the index file's bytes are the prior ones, and
/// the next refresh still applies the change.
#[test]
fn a_failed_refresh_rolls_back() {
    let v = vault();
    let app = dir("app");
    let (store, done) = open(config(&v), &app.join("index"));
    store.launched().unwrap();
    assert_eq!(counts(&next(&done).result.unwrap()), (2, 0, 0));

    let db = store.index_dir().join("lattice.sqlite");
    let probe = rusqlite::Connection::open(&db).unwrap();
    // Changed rows are rewritten before new files are added, so aborting
    // the add fails the refresh after a write in the same transaction.
    arm_boom_trigger(&probe);
    let prior_rows = rows(&db);
    let prior_bytes = std::fs::read(&db).unwrap();
    write_boom_changes(&v);
    store.foregrounded().unwrap();
    let err = next(&done).result;
    assert!(
        err.as_ref()
            .is_err_and(|e| e.to_string().contains("forced failure")),
        "{err:?}"
    );
    assert_eq!(rows(&db), prior_rows, "the rewritten row rolled back");
    assert_eq!(
        std::fs::read(&db).unwrap(),
        prior_bytes,
        "the index file kept its bytes"
    );
    assert!(
        paths(&store, "zinnia").is_empty(),
        "the rolled-back text is not searchable"
    );
    assert_eq!(
        paths(&store, "marigold"),
        ["notes/Alpha.md"],
        "the prior text still is"
    );

    probe.execute_batch("DROP TRIGGER boom;").unwrap();
    store.foregrounded().unwrap();
    assert_eq!(counts(&next(&done).result.unwrap()), (1, 1, 0));
    assert_eq!(paths(&store, "zinnia"), ["notes/Alpha.md"]);
    teardown(probe, store, &v, &app);
}

/// G3a, G3b: capture writes into the configured inbox with `created` set,
/// ignores the vault's own inbox setting, is searchable at once, and a
/// second capture of the same title is refused with the first file's
/// bytes unchanged.
#[test]
fn capture_writes_a_new_note_and_never_overwrites() {
    let v = vault();
    write_vault_inbox_override(&v);
    let app = dir("app");
    let (store, done) = open(config(&v), &app.join("index"));
    store.launched().unwrap();
    next(&done).result.unwrap();

    let first = store
        .capture("Seed order", Some("Cosmos and larkspur.\n"), "2026-10-30")
        .unwrap();
    assert!(first.note.path.starts_with("inbox/"), "{}", first.note.path);
    assert!(
        !v.join("elsewhere").exists(),
        "the vault's own inbox setting was read"
    );
    assert_eq!(first.index_error, None);
    let written = std::fs::read(v.join(&first.note.path)).unwrap();
    let text = String::from_utf8(written.clone()).unwrap();
    assert!(
        text.lines()
            .any(|l| l.starts_with("created:") && l.contains("2026-10-30")),
        "{text}"
    );
    assert_eq!(paths(&store, "larkspur"), [first.note.path.as_str()]);

    let second = store.capture("Seed order", Some("Different bytes.\n"), "2026-10-31");
    assert!(matches!(second, Err(StoreError::Capture(_))), "{second:?}");
    assert_eq!(
        std::fs::read(v.join(&first.note.path)).unwrap(),
        written,
        "the first note was overwritten"
    );
    assert_eq!(
        std::fs::read_dir(v.join("inbox")).unwrap().count(),
        1,
        "no second file appeared"
    );
    drop(store);
    std::fs::remove_dir_all(&v).ok();
    std::fs::remove_dir_all(&app).ok();
}

/// A malformed `created` is refused before the worker writes anything.
#[test]
fn capture_refuses_a_date_that_is_not_iso() {
    let v = vault();
    let app = dir("app");
    let (store, _done) = open(config(&v), &app.join("index"));
    for bad in [
        "30/10/2026",
        "2026-13-01",
        "2026-10-00",
        "2026-1-5",
        "2026-10-30T12:00",
        "",
    ] {
        let r = store.capture("Dated", None, bad);
        assert!(matches!(r, Err(StoreError::Date(_))), "{bad:?}: {r:?}");
    }
    assert!(!v.join("inbox").exists());
    drop(store);
    std::fs::remove_dir_all(&v).ok();
    std::fs::remove_dir_all(&app).ok();
}

/// G0d: a reindex failure whose engine message carries the vault's path
/// comes back on `index_error` with no path in it, and the note is still
/// written.
#[test]
fn a_reindex_failure_carries_no_vault_path() {
    let v = vault();
    let app = dir("app");
    let (store, done) = open(config(&v), &app.join("index"));
    store.launched().unwrap();
    next(&done).result.unwrap();

    let leak = v.canonicalize().unwrap().join("inbox/Leak.md");
    let probe = rusqlite::Connection::open(store.index_dir().join("lattice.sqlite")).unwrap();
    probe
        .execute_batch(&format!(
            "CREATE TRIGGER leak BEFORE INSERT ON documents WHEN NEW.path LIKE 'inbox/%' \
                 BEGIN SELECT RAISE(ABORT, '{}'); END;",
            leak.display()
        ))
        .unwrap();

    let captured = store
        .capture("Leak", Some("Body.\n"), "2026-10-30")
        .unwrap();
    assert!(v.join(&captured.note.path).is_file(), "the note is written");
    assert!(captured.index_error.is_some(), "the reindex failed");
    let message = captured.index_error.unwrap_or_default();
    assert!(!message.contains('/'), "{message}");
    assert!(!message.contains(v.to_str().unwrap()), "{message}");
    assert!(!message.contains("Leak"), "{message}");
    drop(probe);
    drop(store);
    std::fs::remove_dir_all(&v).ok();
    std::fs::remove_dir_all(&app).ok();
}

/// G0b: only the `no_backup` directly inside the app's data directory
/// passes. A decoy `no_backup` anywhere else fails, and so does `..`.
#[test]
fn a_decoy_no_backup_component_fails_the_hygiene_check() {
    let data = Path::new("/data/user/0/com.hedronite.pendant");
    let ok = |p: &str| in_no_backup(Path::new(p), data);
    assert!(ok(
        "/data/user/0/com.hedronite.pendant/no_backup/notes-index"
    ));
    for decoy in [
        "/data/user/0/com.hedronite.pendant/files/no_backup/notes-index",
        "/data/user/0/com.hedronite.pendant/cache/no_backup",
        "/sdcard/no_backup/notes-index",
        "/storage/emulated/0/Android/data/com.hedronite.pendant/no_backup/notes-index",
        "/data/user/0/com.other.app/no_backup/notes-index",
        "/data/user/10/com.hedronite.pendant/no_backup/notes-index",
        "/data/user/0/com.hedronite.pendant/no_backup/../files/notes-index",
        "/data/user/0/com.hedronite.pendant/no_backup/./notes-index/..",
        "/data/user/0/com.hedronite.pendant/no_backup",
        "/data/user/0/com.hedronite.pendant/files/notes-index",
    ] {
        assert!(!ok(decoy), "{decoy}");
    }
}

/// The data directory comes from the process uid and name, never from a
/// caller, and a process name that is not a package gives none.
#[test]
fn the_android_data_dir_is_derived_from_the_process() {
    let d = |uid, cmd: &[u8]| data_dir_for(uid, cmd).map(|p| p.display().to_string());
    assert_eq!(
        d(10_123, b"com.hedronite.pendant\0"),
        Some("/data/user/0/com.hedronite.pendant".into())
    );
    assert_eq!(
        d(1_010_123, b"com.hedronite.pendant:sync\0"),
        Some("/data/user/10/com.hedronite.pendant".into())
    );
    for bad in [
        &b"sh\0"[..],
        b"../../tmp\0",
        b"com.x/../y\0",
        b"com..x\0",
        b"\0",
        b"",
    ] {
        assert_eq!(d(10_123, bad), None, "{:?}", String::from_utf8_lossy(bad));
    }
}

/// G0c: the public `open` names its own index directory in app-private
/// storage; `Config` has no field to name another (see the compile_fail
/// examples on `Store::open`).
#[cfg(not(target_os = "android"))]
#[test]
fn the_index_directory_is_the_apps_own() {
    let dir = app_index_dir().unwrap();
    assert!(dir.starts_with(home().unwrap()), "{}", dir.display());
    assert!(dir.ends_with(INDEX), "{}", dir.display());
}

fn arm_boom_trigger(probe: &rusqlite::Connection) {
    probe
        .execute_batch(
            "CREATE TRIGGER boom BEFORE INSERT ON documents WHEN NEW.path = 'notes/Boom.md' \
                 BEGIN SELECT RAISE(ABORT, 'forced failure'); END;",
        )
        .unwrap();
    probe
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .unwrap();
}

fn write_boom_changes(v: &Path) {
    std::fs::write(
        v.join("notes/Alpha.md"),
        "---\nname: Alpha\n---\n# Alpha\n\nZinnia now, a longer line.\n",
    )
    .unwrap();
    std::fs::write(v.join("notes/Boom.md"), "# Boom\n").unwrap();
}

fn write_vault_inbox_override(v: &Path) {
    std::fs::create_dir_all(v.join(".lapis")).unwrap();
    std::fs::write(
        v.join(".lapis/vault.json"),
        r#"{"buckets":{"inbox":"elsewhere"}}"#,
    )
    .unwrap();
}

#[test]
fn store_error_display_covers_all_variants() {
    assert_eq!(
        StoreError::Backup("b".into()).to_string(),
        "backup exclusion: b"
    );
    assert_eq!(StoreError::Date("d".into()).to_string(), "date: d");
    assert_eq!(
        StoreError::Worker("w".into()).to_string(),
        "notes worker: w"
    );
    assert_eq!(StoreError::Path("p".into()).to_string(), "note path: p");
    assert!(StoreError::Index(lapis_lattice::Error::Usage("u".into()))
        .to_string()
        .starts_with("index: "));
    assert!(StoreError::Capture(lapis_notes::Error::Usage("c".into()))
        .to_string()
        .starts_with("capture: "));
}

fn teardown(probe: rusqlite::Connection, store: Store, v: &Path, app: &Path) {
    drop(probe);
    drop(store);
    std::fs::remove_dir_all(v).ok();
    std::fs::remove_dir_all(app).ok();
}
