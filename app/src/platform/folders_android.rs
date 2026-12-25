//! Android `A1`: `ACTION_OPEN_DOCUMENT_TREE` mirror and non-overwriting write-back.
//!
//! Calls static methods on `com.hedronite.pendant.PendantFolders` via JNI.
//! Read+write persistable permission is requested with graceful read-only
//! fallback; Markdown files mirror into `<data_dir>/vault-mirror/` (strictly
//! outside `no_backup/notes-index`), and captures push via `createDocument`.

use std::path::{Path, PathBuf};

use jni::objects::{JString, JValue};

use crate::keystore::with_java;

use super::{
    index_dir_hint, kept_file, mirror_dir, FolderError, FolderReport, SyncStats, VaultAccess,
};

const CLASS: &str = "com/hedronite/pendant/PendantFolders";
const PICK_SECONDS: i32 = 120;

const ERROR_CANCELLED: i32 = 1;
const ERROR_NO_ACTIVITY: i32 = -2;
const ERROR_INTERRUPTED: i32 = -3;
const ERROR_PROVIDER: i32 = -4;
const ERROR_NOT_KEPT: i32 = -5;
const ERROR_READ_ONLY: i32 = -6;
const ERROR_EXISTS: i32 = -7;
const ERROR_INVALID_NAME: i32 = -8;

const PLATFORM_MESSAGES: &[(i32, &str)] = &[
    (ERROR_INVALID_NAME, "invalid path segment"),
    (ERROR_NO_ACTIVITY, "no foreground screen"),
    (ERROR_INTERRUPTED, "the picker did not answer"),
    (ERROR_PROVIDER, "the provider refused the folder"),
];

#[derive(Debug)]
pub(super) struct VaultGuard {
    tree: String,
    mirror_dir: PathBuf,
}

fn make_cancelled() -> FolderError {
    FolderError::Cancelled
}
fn make_not_kept() -> FolderError {
    FolderError::NothingKept
}
fn make_read_only() -> FolderError {
    FolderError::ReadOnly
}
fn make_exists() -> FolderError {
    FolderError::AlreadyExists("capture already exists".into())
}

const SPECIAL_ERRORS: &[(i32, fn() -> FolderError)] = &[
    (ERROR_CANCELLED, make_cancelled),
    (ERROR_NOT_KEPT, make_not_kept),
    (ERROR_READ_ONLY, make_read_only),
    (ERROR_EXISTS, make_exists),
];

fn error_of(code: i32) -> FolderError {
    SPECIAL_ERRORS
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(_, make)| make())
        .or_else(|| {
            PLATFORM_MESSAGES
                .iter()
                .find(|(c, _)| *c == code)
                .map(|(_, msg)| FolderError::Platform((*msg).into()))
        })
        .unwrap_or_else(|| FolderError::Platform(format!("provider status {code}")))
}

fn call_pick_tree() -> Result<String, FolderError> {
    let (value, code) = with_java(CLASS, |env, class| {
        let result = env
            .call_static_method(
                class,
                "pick",
                "(I)Ljava/lang/String;",
                &[JValue::Int(PICK_SECONDS)],
            )?
            .l()?;
        let code = env.get_static_field(class, "lastError", "I")?.i()?;
        if result.is_null() {
            return Ok((None, code));
        }
        let text: String = env.get_string(&JString::from(result))?.into();
        Ok((Some(text), code))
    })
    .map_err(|err| FolderError::Platform(err.to_string()))?;
    value.ok_or_else(|| error_of(code))
}

fn call_count(tree: &str) -> Result<String, FolderError> {
    let owned = tree.to_owned();
    let (value, code) = with_java(CLASS, |env, class| {
        let jt = env.new_string(&owned)?;
        let result = env
            .call_static_method(
                class,
                "count",
                "(Ljava/lang/String;)Ljava/lang/String;",
                &[JValue::Object(&jt)],
            )?
            .l()?;
        let code = env.get_static_field(class, "lastError", "I")?.i()?;
        if result.is_null() {
            return Ok((None, code));
        }
        let text: String = env.get_string(&JString::from(result))?.into();
        Ok((Some(text), code))
    })
    .map_err(|err| FolderError::Platform(err.to_string()))?;
    value.ok_or_else(|| error_of(code))
}

fn call_sync_mirror(tree: &str, mirror_str: &str) -> Result<String, FolderError> {
    let (tree_o, mirror_o) = (tree.to_owned(), mirror_str.to_owned());
    let (value, code) = with_java(CLASS, |env, class| {
        let jt = env.new_string(&tree_o)?;
        let jm = env.new_string(&mirror_o)?;
        let result = env
            .call_static_method(
                class,
                "syncMirror",
                "(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
                &[JValue::Object(&jt), JValue::Object(&jm)],
            )?
            .l()?;
        let code = env.get_static_field(class, "lastError", "I")?.i()?;
        if result.is_null() {
            return Ok((None, code));
        }
        let text: String = env.get_string(&JString::from(result))?.into();
        Ok((Some(text), code))
    })
    .map_err(|err| FolderError::Platform(err.to_string()))?;
    value.ok_or_else(|| error_of(code))
}

fn call_bool_tree(method: &str, tree: &str) -> Result<bool, FolderError> {
    let tree_owned = tree.to_owned();
    with_java(CLASS, |env, class| {
        let text = env.new_string(&tree_owned)?;
        env.call_static_method(
            class,
            method,
            "(Ljava/lang/String;)Z",
            &[JValue::Object(&text)],
        )?
        .z()
    })
    .map_err(|err| FolderError::Platform(err.to_string()))
}

fn call_write_capture(
    tree: &str,
    inbox_rel_dir: &str,
    filename: &str,
    utf8_text: &str,
) -> Result<(), FolderError> {
    let (tree_o, dir_o, file_o, body_o) = (
        tree.to_owned(),
        inbox_rel_dir.to_owned(),
        filename.to_owned(),
        utf8_text.to_owned(),
    );
    let (ok, code) = with_java(CLASS, |env, class| {
        let jt = env.new_string(&tree_o)?;
        let jd = env.new_string(&dir_o)?;
        let jf = env.new_string(&file_o)?;
        let jb = env.new_string(&body_o)?;
        let ok = env
            .call_static_method(
                class,
                "writeCapture",
                "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Z",
                &[
                    JValue::Object(&jt),
                    JValue::Object(&jd),
                    JValue::Object(&jf),
                    JValue::Object(&jb),
                ],
            )?
            .z()?;
        let code = env.get_static_field(class, "lastError", "I")?.i()?;
        Ok((ok, code))
    })
    .map_err(|err| FolderError::Platform(err.to_string()))?;
    if ok {
        Ok(())
    } else {
        Err(error_of(code))
    }
}

/// "mdTop,mdTotal,otherFiles,folders" as a [`FolderReport`].
fn parse_counts(text: &str) -> Result<FolderReport, FolderError> {
    let numbers: Vec<usize> = text
        .split(',')
        .map(|part| part.trim().parse::<usize>())
        .collect::<Result<_, _>>()
        .map_err(|err| FolderError::Platform(format!("unreadable counts ({err})")))?;
    let [md_top, md_total, other_files, folders] = numbers[..] else {
        return Err(FolderError::Platform("unreadable counts".into()));
    };
    Ok(FolderReport {
        md_top,
        md_total,
        other_files,
        folders,
        posix_path: false,
        persisted: false,
        restored: false,
    })
}

/// "copied,skipped,pruned" as [`SyncStats`].
fn parse_sync_stats(text: &str) -> Result<SyncStats, FolderError> {
    let numbers: Vec<usize> = text
        .split(',')
        .map(|part| part.trim().parse::<usize>())
        .collect::<Result<_, _>>()
        .map_err(|err| FolderError::Platform(format!("unreadable sync stats ({err})")))?;
    let [copied, skipped, pruned] = numbers[..] else {
        return Err(FolderError::Platform("unreadable sync stats".into()));
    };
    Ok(SyncStats::new(copied, skipped, pruned))
}

fn persist_tree(file: Option<&Path>, tree: &str) -> bool {
    file.is_some_and(|path| {
        path.parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(path, tree))
            .is_ok()
    })
}

fn sync_blocking(tree: &str, mirror: &Path) -> Result<SyncStats, FolderError> {
    let mirror_str = mirror
        .to_str()
        .ok_or_else(|| FolderError::Platform("mirror path is not UTF-8".into()))?;
    let line = call_sync_mirror(tree, mirror_str)?;
    parse_sync_stats(&line)
}

fn check_mirror_safe(mirror: &Path, index: Option<&Path>) -> Result<(), FolderError> {
    if let Some(index_dir) = index {
        crate::mirror::check_mirror_outside_index(mirror, index_dir)
            .map_err(|err| FolderError::Platform(err.to_string()))?;
    }
    Ok(())
}

pub(super) async fn pick() -> Result<FolderReport, FolderError> {
    let file = kept_file();
    crate::net::pair::off_thread(move || {
        let tree = call_pick_tree()?;
        let persisted = persist_tree(file.as_deref(), &tree);
        let counts = call_count(&tree)?;
        Ok(FolderReport {
            persisted,
            ..parse_counts(&counts)?
        })
    })
    .await
    .unwrap_or_else(|| Err(FolderError::Platform("no worker thread".into())))
}

pub(super) async fn remembered() -> Result<FolderReport, FolderError> {
    let file = kept_file().ok_or(FolderError::NothingKept)?;
    crate::net::pair::off_thread(move || {
        let tree = std::fs::read_to_string(file).map_err(|_err| FolderError::NothingKept)?;
        if !call_bool_tree("kept", &tree)? {
            return Err(FolderError::NothingKept);
        }
        let counts = call_count(&tree)?;
        Ok(FolderReport {
            persisted: true,
            restored: true,
            ..parse_counts(&counts)?
        })
    })
    .await
    .unwrap_or_else(|| Err(FolderError::Platform("no worker thread".into())))
}

fn open_vault_after_tree(
    tree: String,
    mirror: PathBuf,
    persisted: bool,
    restored: bool,
) -> Result<VaultAccess, FolderError> {
    let writable = call_bool_tree("isWritable", &tree).unwrap_or(false);
    let _stats = sync_blocking(&tree, &mirror)?;
    Ok(VaultAccess {
        vault_dir: mirror.clone(),
        writable,
        persisted,
        restored,
        guard: VaultGuard {
            tree,
            mirror_dir: mirror,
        },
    })
}

pub(super) async fn pick_vault() -> Result<VaultAccess, FolderError> {
    let file = kept_file();
    let mirror = mirror_dir().ok_or_else(|| FolderError::Platform("no mirror directory".into()))?;
    check_mirror_safe(&mirror, index_dir_hint().as_deref())?;
    crate::net::pair::off_thread(move || {
        let tree = call_pick_tree()?;
        let persisted = persist_tree(file.as_deref(), &tree);
        open_vault_after_tree(tree, mirror, persisted, false)
    })
    .await
    .unwrap_or_else(|| Err(FolderError::Platform("no worker thread".into())))
}

pub(super) async fn remembered_vault() -> Result<VaultAccess, FolderError> {
    let file = kept_file().ok_or(FolderError::NothingKept)?;
    let mirror = mirror_dir().ok_or_else(|| FolderError::Platform("no mirror directory".into()))?;
    check_mirror_safe(&mirror, index_dir_hint().as_deref())?;
    crate::net::pair::off_thread(move || {
        let tree = std::fs::read_to_string(file).map_err(|_err| FolderError::NothingKept)?;
        if !call_bool_tree("kept", &tree)? {
            return Err(FolderError::NothingKept);
        }
        open_vault_after_tree(tree, mirror, true, true)
    })
    .await
    .unwrap_or_else(|| Err(FolderError::Platform("no worker thread".into())))
}

pub(super) async fn sync(guard: &VaultGuard) -> Result<SyncStats, FolderError> {
    let tree = guard.tree.clone();
    let mirror = guard.mirror_dir.clone();
    crate::net::pair::off_thread(move || sync_blocking(&tree, &mirror))
        .await
        .unwrap_or_else(|| Err(FolderError::Platform("no worker thread".into())))
}

pub(super) async fn write_back_capture(
    guard: &VaultGuard,
    inbox_rel_dir: &str,
    filename: &str,
    utf8_text: &str,
) -> Result<(), FolderError> {
    let tree = guard.tree.clone();
    let inbox = inbox_rel_dir.to_owned();
    let name = filename.to_owned();
    let body = utf8_text.to_owned();
    crate::net::pair::off_thread(move || call_write_capture(&tree, &inbox, &name, &body))
        .await
        .unwrap_or_else(|| Err(FolderError::Platform("no worker thread".into())))
}

#[cfg(test)]
mod tests {
    use super::{parse_counts, parse_sync_stats};

    #[test]
    fn counts_and_sync_stats_parse_from_java_lines() {
        let report = parse_counts("25,30,3,1").ok();
        assert_eq!(
            report.map(|r| (r.md_top, r.md_total, r.other_files, r.folders, r.posix_path)),
            Some((25, 30, 3, 1, false))
        );
        assert!(parse_counts("1,2,3").is_err());
        assert!(parse_counts("a,b,c,d").is_err());

        let stats = parse_sync_stats("4,10,2").ok();
        assert_eq!(
            stats.map(|s| (s.copied, s.skipped, s.pruned)),
            Some((4, 10, 2))
        );
        assert!(parse_sync_stats("1,2").is_err());
        assert!(parse_sync_stats("a,b,c").is_err());
    }
}
