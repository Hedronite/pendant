//! Bounded async CLI runner and `GET`-only Axum sub-router for `/v1/tools/*`.
//!
//! Security invariants:
//! - Zero shell interpolation (`Command::new` with fixed allowlisted argv).
//! - `Stdio::null()` stdin, `kill_on_drop(true)`, `3s` timeout, `256 KiB` stdout cap.
//! - Host paths scrubbed from every note string.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::routing::get;
use axum::{Json, Router};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::tools::{
    parse_facet_status, parse_geode_status, parse_phantom_repos, parse_vigil_summary,
    scrub_host_paths, FacetStatus, GeodeStatus, PhantomStatus, ToolsSummary, VigilStatus,
    FACET_HISTORY_ARGV, FACET_PINS_ARGV, FACET_SESSIONS_ARGV, GEODE_AUDIT_ARGV, GEODE_CUSTODY_ARGV,
    GEODE_KEYRING_ARGV, PHANTOM_REPOS_ARGV, VIGIL_ARGV,
};
use crate::AppState;

const CMD_TIMEOUT: Duration = Duration::from_secs(3);
pub(crate) const MAX_STDOUT_BYTES: usize = 256 * 1024;

#[derive(Debug)]
struct CmdOut {
    exit_code: Option<i32>,
    stdout: String,
    truncated: bool,
}

fn env_override(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn home_dir() -> Option<PathBuf> {
    env_override("HOME").map(PathBuf::from)
}

pub(crate) fn resolve_bin(override_var: &str, default_abs: &str, fallback: &str) -> String {
    if let Some(custom) = env_override(override_var) {
        return custom;
    }
    if std::path::Path::new(default_abs).exists() {
        default_abs.to_owned()
    } else {
        fallback.to_owned()
    }
}

pub(crate) fn resolve_phantom_bin() -> String {
    if let Some(custom) = env_override("PENDANT_PHANTOM_BIN") {
        return custom;
    }
    if let Some(local) = home_dir().map(|h| h.join(".local/bin/phantom-fractal")) {
        if local.exists() {
            return local.display().to_string();
        }
    }
    "phantom-fractal".to_owned()
}

pub(crate) fn resolve_vigil_cmd() -> (String, Vec<String>) {
    if let Some(bin) = env_override("PENDANT_VIGIL_BIN") {
        return (bin, VIGIL_ARGV.iter().map(|s| (*s).to_owned()).collect());
    }
    let script = env_override("PENDANT_VIGIL_SCRIPT").unwrap_or_else(|| {
        home_dir()
            .map(|h| {
                h.join(".agents/skills/vigil/vigil.nu")
                    .display()
                    .to_string()
            })
            .unwrap_or_else(|| "vigil.nu".to_owned())
    });
    let mut argv = vec![script];
    argv.extend(VIGIL_ARGV.iter().map(|s| (*s).to_owned()));
    ("nu".to_owned(), argv)
}

pub(crate) async fn read_capped<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<(String, bool), String> {
    let mut buf = Vec::with_capacity(4096);
    let mut limited = reader.take((MAX_STDOUT_BYTES + 1) as u64);
    limited
        .read_to_end(&mut buf)
        .await
        .map_err(|err| format!("stdout read failed: {}", err.kind()))?;
    let truncated = buf.len() > MAX_STDOUT_BYTES;
    if truncated {
        buf.truncate(MAX_STDOUT_BYTES);
    }
    Ok((String::from_utf8_lossy(&buf).into_owned(), truncated))
}

async fn run_cmd(bin: &str, argv: &[&str]) -> Result<CmdOut, String> {
    let mut cmd = Command::new(bin);
    cmd.args(argv)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|err| scrub_host_paths(&format!("spawn failed: {}", err.kind())))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "stdout pipe missing".to_owned())?;
    let fut = async {
        let (text, truncated) = read_capped(&mut stdout).await?;
        let status = child
            .wait()
            .await
            .map_err(|err| format!("wait failed: {}", err.kind()))?;
        Ok::<CmdOut, String>(CmdOut {
            exit_code: status.code(),
            stdout: text,
            truncated,
        })
    };
    tokio::time::timeout(CMD_TIMEOUT, fut)
        .await
        .map_err(|err| format!("command timed out ({err})"))?
}

async fn collect_vigil() -> VigilStatus {
    let (bin, owned) = resolve_vigil_cmd();
    let argv: Vec<&str> = owned.iter().map(String::as_str).collect();
    let out = match run_cmd(&bin, &argv).await {
        Ok(out) => out,
        Err(err) => return VigilStatus::unavailable(err),
    };
    if out.truncated {
        return VigilStatus::unavailable("vigil output exceeded 256 KiB cap");
    }
    if !matches!(out.exit_code, Some(0..=2)) {
        return VigilStatus::unavailable("vigil returned no summary verdict");
    }
    parse_vigil_summary(&out.stdout).unwrap_or_else(VigilStatus::unavailable)
}

pub(crate) async fn optional_json_out(bin: &str, argv: &[&str]) -> Option<String> {
    let out = run_cmd(bin, argv).await.ok()?;
    if out.truncated || out.stdout.trim().is_empty() {
        return None;
    }
    Some(out.stdout)
}

async fn collect_geode() -> GeodeStatus {
    let bin = resolve_bin(
        "PENDANT_GEODE_BIN",
        "/usr/local/libexec/hedronite/bin/geode",
        "geode",
    );
    let (audit, custody, keyring) = tokio::join!(
        optional_json_out(&bin, GEODE_AUDIT_ARGV),
        optional_json_out(&bin, GEODE_CUSTODY_ARGV),
        optional_json_out(&bin, GEODE_KEYRING_ARGV),
    );
    parse_geode_status(audit.as_deref(), custody.as_deref(), keyring.as_deref())
}

async fn collect_facet() -> FacetStatus {
    let bin = resolve_bin(
        "PENDANT_FACET_BIN",
        "/usr/local/libexec/hedronite/bin/facet",
        "facet",
    );
    let (sessions, history, pins) = tokio::join!(
        optional_json_out(&bin, FACET_SESSIONS_ARGV),
        optional_json_out(&bin, FACET_HISTORY_ARGV),
        optional_json_out(&bin, FACET_PINS_ARGV),
    );
    parse_facet_status(sessions.as_deref(), history.as_deref(), pins.as_deref())
}

async fn collect_phantom() -> PhantomStatus {
    let bin = resolve_phantom_bin();
    let out = match run_cmd(&bin, PHANTOM_REPOS_ARGV).await {
        Ok(out) => out,
        Err(err) => return PhantomStatus::unavailable(err),
    };
    if out.truncated {
        return PhantomStatus::unavailable("phantom output exceeded 256 KiB cap");
    }
    if out.exit_code != Some(0) {
        return PhantomStatus::unavailable("phantom repos returned non-zero");
    }
    parse_phantom_repos(&out.stdout).unwrap_or_else(PhantomStatus::unavailable)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

async fn summary_handler() -> Json<ToolsSummary> {
    let (vigil, geode, facet, phantom) = tokio::join!(
        collect_vigil(),
        collect_geode(),
        collect_facet(),
        collect_phantom(),
    );
    Json(ToolsSummary {
        generated_at_ms: now_ms(),
        vigil,
        geode,
        facet,
        phantom,
    })
}

async fn vigil_handler() -> Json<VigilStatus> {
    Json(collect_vigil().await)
}

async fn geode_handler() -> Json<GeodeStatus> {
    Json(collect_geode().await)
}

async fn facet_handler() -> Json<FacetStatus> {
    Json(collect_facet().await)
}

async fn phantom_handler() -> Json<PhantomStatus> {
    Json(collect_phantom().await)
}

/// Mounts the five read-only `GET /v1/tools/*` routes behind `require_host`.
pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/v1/tools/summary", get(summary_handler))
        .route("/v1/tools/vigil", get(vigil_handler))
        .route("/v1/tools/geode", get(geode_handler))
        .route("/v1/tools/facet", get(facet_handler))
        .route("/v1/tools/phantom", get(phantom_handler))
}
