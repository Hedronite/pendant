//! Pendant's notes store: the Lapis vault on the phone, offline.
//!
//! One worker thread owns the [`Engine`]. The UI thread only hands it jobs, so
//! opening the index, refreshing it, searching and capturing never run on the
//! UI thread. The index lives in a directory the store picks in app-private
//! storage, never in the vault, and is excluded from backups. Search is
//! keyword (FTS5); the embedder is `None`. Capture goes through
//! [`lapis_notes::create_new`], which writes a new file and never overwrites.
//! Nothing here spawns a process or opens a network connection.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use lapis_lattice::{Engine, Hit, RefreshReport};
use lapis_notes::{CreateRequest, WrittenNote};

#[path = "read.rs"]
mod read;
pub use read::{NoteDetail, NoteLink, NoteSummary, VaultHealth};

/// Name of the store's worker thread.
pub const WORKER: &str = "pendant-notes";

/// The index directory's name inside the app's private storage.
const INDEX: &str = "notes-index";

/// Where the store reads the vault. There is no index directory here: the
/// store picks it in app-private storage (see [`Store::open`]), so a caller
/// cannot name one, a symlink included.
#[derive(Debug, Clone)]
pub struct Config {
    /// The vault root. The store writes nothing in it except a new capture.
    pub vault: PathBuf,
    /// The inbox bucket captures land in. Always passed to `create_new`, so
    /// the vault's `.lapis/vault.json` is never consulted.
    pub inbox: String,
}

/// Why a refresh ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    Launch,
    Foreground,
}

/// Called on the worker thread when a refresh ends. A UI must hop to its own
/// thread before touching views.
pub type OnRefresh = Box<dyn Fn(Trigger, Result<RefreshReport, StoreError>) + Send>;

/// A capture written to the vault.
#[derive(Debug, Clone)]
pub struct Captured {
    pub note: WrittenNote,
    /// Why the new note is not searchable yet. The file is on disk either
    /// way, and the next refresh indexes it. Never carries a path, so a UI
    /// may log it.
    pub index_error: Option<String>,
}

/// Errors returned by the local notes index and capture store.
#[derive(Debug)]
pub enum StoreError {
    /// The engine refused or failed: confinement, SQLite, I/O.
    Index(lapis_lattice::Error),
    /// `create_new` refused or failed, an existing note included.
    Capture(lapis_notes::Error),
    /// The index directory could not be kept out of backups.
    Backup(String),
    /// `created` is not a `YYYY-MM-DD` date.
    Date(String),
    /// The worker thread could not start or has stopped.
    Worker(String),
    /// A note path was invalid, escaped the vault, or could not be read.
    Path(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Index(e) => write!(f, "index: {e}"),
            StoreError::Capture(e) => write!(f, "capture: {e}"),
            StoreError::Backup(m) => write!(f, "backup exclusion: {m}"),
            StoreError::Date(m) => write!(f, "date: {m}"),
            StoreError::Worker(m) => write!(f, "notes worker: {m}"),
            StoreError::Path(m) => write!(f, "note path: {m}"),
        }
    }
}

impl std::error::Error for StoreError {}

enum Job {
    Refresh(Trigger),
    Search {
        query: String,
        limit: u32,
        reply: Sender<Result<Vec<Hit>, StoreError>>,
    },
    Capture {
        title: String,
        body: Option<String>,
        created: String,
        reply: Sender<Result<Captured, StoreError>>,
    },
    Read(read::ReadJob),
}

/// The notes store. Dropping it stops the worker after its current job.
pub struct Store {
    jobs: Option<Sender<Job>>,
    worker: Option<JoinHandle<()>>,
    index_dir: PathBuf,
}

impl Store {
    /// Start the worker and open the index in the app's private storage:
    /// `Library/Application Support/Pendant/notes-index` under the app's home
    /// on iOS, `no_backup/notes-index` in the app's data directory on Android.
    /// Returns once the index is open, or with the refusal. Nothing the caller
    /// passes names that directory:
    ///
    /// ```no_run
    /// use pendant_app::{Config, Store};
    /// let config = Config { vault: "/vault".into(), inbox: "inbox".into() };
    /// let store = Store::open(config, Box::new(|_, _| {}));
    /// ```
    ///
    /// ```compile_fail,E0560
    /// use pendant_app::{Config, Store};
    /// let config = Config {
    ///     vault: "/vault".into(),
    ///     index_dir: "/tmp/link-to-anywhere".into(),
    ///     inbox: "inbox".into(),
    /// };
    /// let store = Store::open(config, Box::new(|_, _| {}));
    /// ```
    ///
    /// ```compile_fail,E0061
    /// use pendant_app::{Config, Store};
    /// let config = Config { vault: "/vault".into(), inbox: "inbox".into() };
    /// let store = Store::open(config, "/tmp/link-to-anywhere", Box::new(|_, _| {}));
    /// ```
    pub fn open(config: Config, on_refresh: OnRefresh) -> Result<Store, StoreError> {
        Store::open_in(config, app_index_dir()?, on_refresh)
    }

    /// The engine still refuses an index directory that is the vault, inside
    /// it, reached through `..`, or through a symlink into it, before anything
    /// is written. Not public: only [`app_index_dir`] and tests choose `index_dir`.
    fn open_in(
        config: Config,
        index_dir: PathBuf,
        on_refresh: OnRefresh,
    ) -> Result<Store, StoreError> {
        let (jobs, queue) = mpsc::channel();
        let (opened, open_result) = mpsc::channel();
        let worker = thread::Builder::new()
            .name(WORKER.into())
            .spawn(move || match open_engine(&config, &index_dir) {
                Ok(engine) => {
                    let _ = opened.send(Ok(engine.db_path()));
                    run(engine, &config, queue, on_refresh);
                }
                Err(err) => {
                    let _ = opened.send(Err(err));
                }
            })
            .map_err(|e| StoreError::Worker(e.to_string()))?;
        let db = open_result
            .recv()
            .map_err(|_| StoreError::Worker("stopped while opening".into()))??;
        let index_dir = db.parent().map(Path::to_path_buf).unwrap_or_default();
        Ok(Store {
            jobs: Some(jobs),
            worker: Some(worker),
            index_dir,
        })
    }

    #[cfg(test)]
    pub(super) fn open_for_read_test(
        config: Config,
        index_dir: PathBuf,
    ) -> Result<Store, StoreError> {
        let (tx, rx) = mpsc::channel();
        let store = Store::open_in(
            config,
            index_dir,
            Box::new(move |trigger, res| {
                let _ = tx.send((trigger, res.map(|_| ())));
            }),
        )?;
        store.launched()?;
        let _ = rx
            .recv()
            .map_err(|e| StoreError::Worker(format!("stopped ({e})")))?;
        Ok(store)
    }

    /// The resolved index directory.
    pub fn index_dir(&self) -> &Path {
        &self.index_dir
    }

    /// Queue a refresh for app launch. Returns at once; the result goes to
    /// the `on_refresh` callback.
    pub fn launched(&self) -> Result<(), StoreError> {
        self.send(Job::Refresh(Trigger::Launch))
    }

    /// Queue a refresh for the app coming to the foreground.
    pub fn foregrounded(&self) -> Result<(), StoreError> {
        self.send(Job::Refresh(Trigger::Foreground))
    }

    /// Keyword search. Waits for the worker, so call it off the UI thread.
    pub fn search(&self, query: &str, limit: u32) -> Result<Vec<Hit>, StoreError> {
        self.ask(|reply| Job::Search {
            query: query.to_string(),
            limit,
            reply,
        })
    }

    /// Lists indexed documents (optional folder `prefix`), sorted newest-first
    /// with path tie-break. Waits for the worker, so call off the UI thread.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if the worker stopped or the index query failed.
    pub fn list_documents(
        &self,
        prefix: Option<&str>,
        limit: u32,
    ) -> Result<Vec<NoteSummary>, StoreError> {
        self.ask(|reply| {
            Job::Read(read::ReadJob::List {
                prefix: prefix.map(str::to_string),
                limit,
                reply,
            })
        })
    }

    /// Reads one vault-confined Markdown note with outgoing wikilinks and
    /// incoming backlinks. Waits for the worker, so call off the UI thread.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Path`] when `rel_path` is invalid, escapes the
    /// vault, or cannot be read, or [`StoreError::Worker`] if stopped.
    pub fn read_note(&self, rel_path: &str) -> Result<NoteDetail, StoreError> {
        self.ask(|reply| {
            Job::Read(read::ReadJob::Read {
                rel_path: rel_path.to_string(),
                reply,
            })
        })
    }

    /// Returns path-free index counts and graph state. Waits for the worker,
    /// so call off the UI thread.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if the worker stopped or the index query failed.
    pub fn health(&self) -> Result<VaultHealth, StoreError> {
        self.ask(|reply| Job::Read(read::ReadJob::Health { reply }))
    }

    /// Write a new note into the inbox bucket, stamped `created` (`YYYY-MM-DD`,
    /// the caller's local date). A title whose note already exists is refused
    /// and the existing file is left as it is. Waits for the worker, so call
    /// it off the UI thread.
    pub fn capture(
        &self,
        title: &str,
        body: Option<&str>,
        created: &str,
    ) -> Result<Captured, StoreError> {
        check_date(created)?;
        self.ask(|reply| Job::Capture {
            title: title.to_string(),
            body: body.map(str::to_string),
            created: created.to_string(),
            reply,
        })
    }

    fn ask<T>(
        &self,
        make_job: impl FnOnce(Sender<Result<T, StoreError>>) -> Job,
    ) -> Result<T, StoreError> {
        let (reply, answer) = mpsc::channel();
        self.send(make_job(reply))?;
        answer
            .recv()
            .map_err(|_| StoreError::Worker("stopped".into()))?
    }

    fn send(&self, job: Job) -> Result<(), StoreError> {
        self.jobs
            .as_ref()
            .and_then(|jobs| jobs.send(job).ok())
            .ok_or_else(|| StoreError::Worker("stopped".into()))
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        self.jobs.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn open_engine(config: &Config, index_dir: &Path) -> Result<Engine, StoreError> {
    check_backup_location(index_dir)?;
    // Confinement is the engine's: it resolves the directory, refuses `..`,
    // the vault and anything inside it, and writes nothing when it refuses.
    let engine = Engine::open_in(&config.vault, index_dir, None).map_err(StoreError::Index)?;
    if let Some(dir) = engine.db_path().parent() {
        exclude_from_backup(dir)?;
    }
    Ok(engine)
}

fn run(mut engine: Engine, config: &Config, queue: Receiver<Job>, on_refresh: OnRefresh) {
    for job in queue {
        match job {
            Job::Refresh(trigger) => {
                on_refresh(trigger, engine.refresh().map_err(StoreError::Index))
            }
            Job::Search {
                query,
                limit,
                reply,
            } => {
                let _ = reply.send(engine.search(&query, limit).map_err(StoreError::Index));
            }
            Job::Capture {
                title,
                body,
                created,
                reply,
            } => {
                let _ = reply.send(capture(&mut engine, config, title, body, created));
            }
            Job::Read(job) => read::dispatch_job(&engine, &config.vault, job),
        }
    }
}

fn capture(
    engine: &mut Engine,
    config: &Config,
    title: String,
    body: Option<String>,
    created: String,
) -> Result<Captured, StoreError> {
    let req = CreateRequest {
        title,
        body,
        created,
        inbox: Some(config.inbox.clone()),
        ..Default::default()
    };
    let note = lapis_notes::create_new(&config.vault, &req, None).map_err(StoreError::Capture)?;
    let index_error = engine
        .reindex_path(&note.path)
        .err()
        .map(|e| index_failure(&e));
    Ok(Captured { note, index_error })
}

/// The engine's own messages can carry vault paths (an I/O error, a refused
/// note, a SQLite message), so only the kind of failure goes out.
pub(super) fn index_failure(e: &lapis_lattice::Error) -> String {
    match e {
        lapis_lattice::Error::Usage(_) => "the index refused the note".into(),
        lapis_lattice::Error::Io(e) => {
            format!("the index could not read the note ({:?})", e.kind())
        }
        lapis_lattice::Error::Sqlite(e) => match e.sqlite_error_code() {
            Some(code) => format!("the index could not store the note (SQLite {code:?})"),
            None => "the index could not store the note (SQLite)".into(),
        },
    }
}

fn check_date(created: &str) -> Result<(), StoreError> {
    let b = created.as_bytes();
    let digits = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
    let ok = b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && digits(0..4)
        && digits(5..7)
        && digits(8..10)
        && (1..=12).contains(&created[5..7].parse::<u8>().unwrap_or(0))
        && (1..=31).contains(&created[8..10].parse::<u8>().unwrap_or(0));
    if ok {
        Ok(())
    } else {
        Err(StoreError::Date(format!("{created:?} is not YYYY-MM-DD")))
    }
}

/// The index directory in the app's private storage. It comes from the
/// platform, never from a caller.
fn app_index_dir() -> Result<PathBuf, StoreError> {
    #[cfg(target_os = "android")]
    let dir = android_data_dir()?.join("no_backup").join(INDEX);
    // iOS sets HOME to the app's sandbox container. macOS dev hosts use the
    // user's own Library.
    #[cfg(target_vendor = "apple")]
    let dir = home()?
        .join("Library/Application Support/Pendant")
        .join(INDEX);
    #[cfg(not(any(target_os = "android", target_vendor = "apple")))]
    let dir = home()?.join(".local/share/pendant").join(INDEX);
    Ok(dir)
}

#[cfg(not(target_os = "android"))]
fn home() -> Result<PathBuf, StoreError> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())
        .ok_or_else(|| StoreError::Backup("HOME is not set to an absolute path".into()))
}

/// This app's data directory on internal storage, laid out the way Android
/// lays out `Context.getDataDir()`: `/data/user/<user>/<package>`. The user is
/// the process uid over 100000; the package is the process name up to `:`.
#[cfg(target_os = "android")]
fn android_data_dir() -> Result<PathBuf, StoreError> {
    use std::os::unix::fs::MetadataExt;
    let proc_err = |e: std::io::Error| StoreError::Backup(format!("/proc/self: {e}"));
    let uid = std::fs::metadata("/proc/self").map_err(proc_err)?.uid();
    let cmdline = std::fs::read("/proc/self/cmdline").map_err(proc_err)?;
    data_dir_for(uid, &cmdline)
        .ok_or_else(|| StoreError::Backup("the process name is not an app package".into()))
}

#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
fn data_dir_for(uid: u32, cmdline: &[u8]) -> Option<PathBuf> {
    let name = cmdline.split(|b| *b == 0).next()?;
    let package = std::str::from_utf8(name).ok()?.split(':').next()?;
    let segment_ok = |s: &str| {
        s.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    if !package.contains('.') || !package.split('.').all(segment_ok) {
        return None;
    }
    Some(PathBuf::from(format!(
        "/data/user/{}/{package}",
        uid / 100_000
    )))
}

/// Backup hygiene, not the platform no-backup API. This is not
/// `Context.getNoBackupFilesDir()`: nothing here calls into Android, and no
/// symlink is resolved. It checks the path's shape only: the index must sit
/// in the `no_backup` directory directly inside `data_dir`, the app's own
/// data directory, which Auto Backup and device transfer leave out. A
/// `no_backup` component anywhere else is a decoy and fails, and so does any
/// `..`. It is not a security boundary.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
fn in_no_backup(index_dir: &Path, data_dir: &Path) -> bool {
    use std::path::Component;
    let Ok(rest) = index_dir.strip_prefix(data_dir.join("no_backup")) else {
        return false;
    };
    rest.components().next().is_some()
        && rest.components().all(|c| matches!(c, Component::Normal(_)))
}

fn check_backup_location(index_dir: &Path) -> Result<(), StoreError> {
    #[cfg(target_os = "android")]
    if !in_no_backup(index_dir, &android_data_dir()?) {
        return Err(StoreError::Backup(
            "the index is not in the app's no_backup directory".into(),
        ));
    }
    let _ = index_dir;
    Ok(())
}

#[cfg(target_vendor = "apple")]
fn exclude_from_backup(dir: &Path) -> Result<(), StoreError> {
    use objc2_foundation::{NSNumber, NSString, NSURLIsExcludedFromBackupKey, NSURL};
    let path = dir
        .to_str()
        .ok_or_else(|| StoreError::Backup(format!("{} is not UTF-8", dir.display())))?;
    let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(path), true);
    let yes = NSNumber::new_bool(true);
    // SAFETY: `url` is a typed file NSURL built from a UTF-8 path above, and
    // `yes` is an NSNumber, the value type NSURLIsExcludedFromBackupKey takes.
    // The key is a Foundation constant read only here. objc2 turns the
    // NSError out-parameter into the `Err` that is mapped below, so a failure
    // is returned, not dropped.
    let set =
        unsafe { url.setResourceValue_forKey_error(Some(&yes), NSURLIsExcludedFromBackupKey) };
    set.map_err(|e| StoreError::Backup(e.localizedDescription().to_string()))
}

/// Android: the location is the exclusion, checked before the index opened.
/// Desktop dev hosts keep no phone backup.
#[cfg(not(target_vendor = "apple"))]
fn exclude_from_backup(_dir: &Path) -> Result<(), StoreError> {
    Ok(())
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
