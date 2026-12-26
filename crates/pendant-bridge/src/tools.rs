//! Pure DTOs, allowlisted CLI command specs, JSON parsers, and path scrubbing
//! for the read-only `/v1/tools/*` bridge endpoints (Phase 2).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Shared health rating serialized as lowercase wire strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum ToolHealth {
    /// Tool answered cleanly with no warnings or stale state.
    Green,
    /// Tool answered with warnings or stale data.
    Yellow,
    /// Tool reported a critical failure or broken integrity.
    Red,
    /// Tool is missing, timed out, or returned unreadable output.
    Unavailable,
}

/// Top-level `/v1/tools/summary` response combining all four adapters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ToolsSummary {
    /// Unix epoch timestamp in milliseconds when the summary was assembled.
    pub generated_at_ms: u64,
    /// Vigil fleet summary status.
    pub vigil: VigilStatus,
    /// Geode metadata-only custody status.
    pub geode: GeodeStatus,
    /// Facet request-history metadata status.
    pub facet: FacetStatus,
    /// Phantom code-graph index status.
    pub phantom: PhantomStatus,
}

/// Per-host row extracted from `vigil.summary/v0`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct VigilHost {
    /// Host slug.
    pub id: String,
    /// Severity string from Vigil.
    pub severity: String,
    /// Reason codes explaining severity.
    pub reasons: Vec<String>,
    /// Reporting source identifier.
    pub source: String,
}

/// Authority verdict row extracted from `vigil.summary/v0`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct VigilVerdict {
    /// Authority source slug (e.g. `simplex`, `augur`).
    pub source: String,
    /// Freshness/read state string.
    pub state: String,
    /// Severity string.
    pub severity: String,
    /// Reason codes attached to the verdict.
    pub reasons: Vec<String>,
}

/// Active alert row extracted from `vigil.summary/v0`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct VigilAlert {
    /// Alert severity string.
    pub severity: String,
    /// Alert rule or check name.
    pub name: String,
    /// Optional target label.
    pub target: Option<String>,
    /// Optional host slug.
    pub host: Option<String>,
    /// Optional start timestamp string.
    pub since: Option<String>,
}

/// Read-only status payload for `GET /v1/tools/vigil`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct VigilStatus {
    /// Whether Vigil returned a valid `vigil.summary/v0` document.
    pub available: bool,
    /// Mapped health colour.
    pub health: ToolHealth,
    /// Raw `overall` string from Vigil if available.
    pub overall: Option<String>,
    /// Summary `generated_at` timestamp string.
    pub generated_at: Option<String>,
    /// Per-host rows.
    pub hosts: Vec<VigilHost>,
    /// Authority verdicts.
    pub verdicts: Vec<VigilVerdict>,
    /// Active Augur alerts.
    pub alerts: Vec<VigilAlert>,
    /// Count of sources whose state is not `ok` or `fresh`.
    pub stale_sources: usize,
    /// Optional path-scrubbed diagnostic note.
    pub note: Option<String>,
}

impl VigilStatus {
    /// Constructs an unavailable Vigil status with a scrubbed note.
    pub(crate) fn unavailable(note: impl Into<String>) -> Self {
        Self {
            available: false,
            health: ToolHealth::Unavailable,
            overall: None,
            generated_at: None,
            hosts: Vec::new(),
            verdicts: Vec::new(),
            alerts: Vec::new(),
            stale_sources: 0,
            note: Some(scrub_host_paths(&note.into())),
        }
    }
}

/// Read-only metadata status payload for `GET /v1/tools/geode`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct GeodeStatus {
    /// Whether at least one Geode metadata subcommand answered.
    pub available: bool,
    /// Mapped health colour.
    pub health: ToolHealth,
    /// Always `true`: secret values are never read or returned.
    pub metadata_only: bool,
    /// Audit chain integrity verdict when reported.
    pub audit_intact: Option<bool>,
    /// Custody state (`"unlocked"`, `"locked"`, `"offline"`, or `"unavailable"`).
    pub custody_state: String,
    /// Number of keyring entries when reported.
    pub keyring_count: Option<usize>,
    /// Optional path-scrubbed diagnostic note.
    pub note: Option<String>,
}

impl GeodeStatus {
    /// Constructs an unavailable Geode metadata status with a scrubbed note.
    pub(crate) fn unavailable(note: impl Into<String>) -> Self {
        Self {
            available: false,
            health: ToolHealth::Unavailable,
            metadata_only: true,
            audit_intact: None,
            custody_state: "unavailable".to_owned(),
            keyring_count: None,
            note: Some(scrub_host_paths(&note.into())),
        }
    }
}

/// Session metadata row extracted from `facet sessions --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct FacetSession {
    /// Session identifier.
    pub id: String,
    /// Actor label.
    pub actor: String,
    /// Whether the session has no `endedAt`.
    pub open: bool,
    /// Optional start timestamp in epoch milliseconds.
    pub started_at_ms: Option<u64>,
}

/// Request-run metadata row extracted from `facet history --json --limit 15`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct FacetRun {
    /// Run identifier.
    pub id: String,
    /// Request display name or selector.
    pub name: String,
    /// HTTP method string.
    pub method: String,
    /// Optional HTTP status code.
    pub status: Option<u16>,
    /// Optional latency in milliseconds.
    pub duration_ms: Option<u64>,
}

/// Read-only metadata status payload for `GET /v1/tools/facet`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct FacetStatus {
    /// Whether at least one Facet metadata subcommand answered cleanly.
    pub available: bool,
    /// Mapped health colour.
    pub health: ToolHealth,
    /// Count of open sessions.
    pub open_sessions: usize,
    /// Recent sessions metadata (no cwd, headers, or tokens).
    pub recent_sessions: Vec<FacetSession>,
    /// Recent request runs metadata (no bodies or headers).
    pub recent_runs: Vec<FacetRun>,
    /// Count of pinned requests.
    pub pin_count: usize,
    /// Optional path-scrubbed diagnostic note.
    pub note: Option<String>,
}

impl FacetStatus {
    /// Constructs an unavailable Facet status with a scrubbed note.
    pub(crate) fn unavailable(note: impl Into<String>) -> Self {
        Self {
            available: false,
            health: ToolHealth::Unavailable,
            open_sessions: 0,
            recent_sessions: Vec::new(),
            recent_runs: Vec::new(),
            pin_count: 0,
            note: Some(scrub_host_paths(&note.into())),
        }
    }
}

/// Per-repository index row extracted from `phantom-fractal repos --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PhantomRepo {
    /// Stable repository index key.
    pub key: String,
    /// Short display name.
    pub name: String,
    /// Whether the index is stale when reported.
    pub stale: Option<bool>,
    /// Indexed file count.
    pub files: u64,
    /// Indexed symbol count.
    pub symbols: u64,
}

/// Read-only status payload for `GET /v1/tools/phantom`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PhantomStatus {
    /// Whether Phantom returned a valid repository list.
    pub available: bool,
    /// Mapped health colour.
    pub health: ToolHealth,
    /// Total indexed repositories.
    pub repo_count: usize,
    /// Count of repositories marked `stale: true`.
    pub stale_count: usize,
    /// Sum of indexed files across repositories.
    pub total_files: u64,
    /// Sum of indexed symbols across repositories.
    pub total_symbols: u64,
    /// Repository rows.
    pub repos: Vec<PhantomRepo>,
    /// Optional path-scrubbed diagnostic note.
    pub note: Option<String>,
}

impl PhantomStatus {
    /// Constructs an unavailable Phantom status with a scrubbed note.
    pub(crate) fn unavailable(note: impl Into<String>) -> Self {
        Self {
            available: false,
            health: ToolHealth::Unavailable,
            repo_count: 0,
            stale_count: 0,
            total_files: 0,
            total_symbols: 0,
            repos: Vec::new(),
            note: Some(scrub_host_paths(&note.into())),
        }
    }
}

/// Fixed allowlisted CLI subcommand specs (zero shell interpolation).
pub(crate) const VIGIL_ARGV: &[&str] = &["summary", "--json"];
pub(crate) const GEODE_AUDIT_ARGV: &[&str] = &["--output", "json", "audit"];
pub(crate) const GEODE_CUSTODY_ARGV: &[&str] = &["--output", "json", "custody"];
pub(crate) const GEODE_KEYRING_ARGV: &[&str] = &["--output", "json", "keyring"];
pub(crate) const FACET_SESSIONS_ARGV: &[&str] = &["sessions", "--json"];
pub(crate) const FACET_HISTORY_ARGV: &[&str] = &["history", "--json", "--limit", "15"];
pub(crate) const FACET_PINS_ARGV: &[&str] = &["pins", "--json"];
pub(crate) const PHANTOM_REPOS_ARGV: &[&str] = &["repos", "--json"];

const PATH_PREFIXES: &[&str] = &["/Users/", "/home/", "/var/", "/private/", "/tmp/", "~/"];

/// Replaces host filesystem paths starting with known prefixes with `[redacted-path]`.
pub fn scrub_host_paths(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = find_earliest_prefix(rest) {
        out.push_str(rest.get(..idx).unwrap_or_default());
        out.push_str("[redacted-path]");
        let after = rest.get(idx..).unwrap_or_default();
        let skip = after.find(is_path_terminator).unwrap_or(after.len());
        rest = after.get(skip..).unwrap_or_default();
    }
    out.push_str(rest);
    out
}

fn find_earliest_prefix(text: &str) -> Option<usize> {
    PATH_PREFIXES
        .iter()
        .filter_map(|prefix| text.find(prefix))
        .min()
}

fn is_path_terminator(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | ';' | ')' | ']' | '}' | '>' | ':')
}

fn opt_str(val: &Value, key: &str) -> Option<String> {
    val.get(key).and_then(Value::as_str).map(scrub_host_paths)
}

fn str_or_empty(val: &Value, key: &str) -> String {
    opt_str(val, key).unwrap_or_default()
}

fn str_vec(val: &Value, key: &str) -> Vec<String> {
    val.get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(scrub_host_paths)
                .collect()
        })
        .unwrap_or_default()
}

fn map_vigil_health(overall: Option<&str>) -> ToolHealth {
    match overall.map(str::to_ascii_lowercase).as_deref() {
        Some("green") => ToolHealth::Green,
        Some("yellow") => ToolHealth::Yellow,
        Some("red") => ToolHealth::Red,
        _ => ToolHealth::Unavailable,
    }
}

fn parse_vigil_hosts(val: &Value) -> Vec<VigilHost> {
    val.get("hosts")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|h| VigilHost {
                    id: str_or_empty(h, "id"),
                    severity: str_or_empty(h, "severity"),
                    reasons: str_vec(h, "reasons"),
                    source: str_or_empty(h, "source"),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_vigil_verdicts(val: &Value) -> Vec<VigilVerdict> {
    val.get("verdicts")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|v| VigilVerdict {
                    source: str_or_empty(v, "source"),
                    state: str_or_empty(v, "state"),
                    severity: str_or_empty(v, "severity"),
                    reasons: str_vec(v, "reasons"),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_vigil_alerts(val: &Value) -> Vec<VigilAlert> {
    val.get("augur")
        .and_then(|a| a.get("alerts"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|a| VigilAlert {
                    severity: str_or_empty(a, "severity"),
                    name: str_or_empty(a, "name"),
                    target: opt_str(a, "target"),
                    host: opt_str(a, "host"),
                    since: opt_str(a, "since").or_else(|| opt_str(a, "starts_at")),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn count_stale_sources(val: &Value) -> usize {
    val.get("sources")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter(|s| {
                    let st = s.get("state").and_then(Value::as_str).unwrap_or("");
                    !matches!(st.to_ascii_lowercase().as_str(), "ok" | "fresh")
                })
                .count()
        })
        .unwrap_or(0)
}

/// Parses a `vigil.summary/v0` JSON stdout document (valid for exits `0`/`1`/`2`).
///
/// # Errors
/// Returns a scrubbed error message if `stdout` is invalid JSON or lacks a known `overall` colour.
pub(crate) fn parse_vigil_summary(stdout: &str) -> Result<VigilStatus, String> {
    let val: Value =
        serde_json::from_str(stdout).map_err(|err| format!("invalid vigil json: {err}"))?;
    let overall = opt_str(&val, "overall");
    let health = map_vigil_health(overall.as_deref());
    if health == ToolHealth::Unavailable {
        return Err("missing or unknown vigil overall colour".to_owned());
    }
    Ok(VigilStatus {
        available: true,
        health,
        overall,
        generated_at: opt_str(&val, "generated_at"),
        hosts: parse_vigil_hosts(&val),
        verdicts: parse_vigil_verdicts(&val),
        alerts: parse_vigil_alerts(&val),
        stale_sources: count_stale_sources(&val),
        note: None,
    })
}

fn parse_geode_audit(raw: Option<&str>) -> Option<bool> {
    let val: Value = serde_json::from_str(raw?).ok()?;
    val.get("intact")
        .or_else(|| val.get("chain_ok"))
        .or_else(|| val.get("ok"))
        .and_then(Value::as_bool)
}

fn parse_geode_custody(raw: Option<&str>) -> String {
    let Some(text) = raw else {
        return "unavailable".to_owned();
    };
    let Ok(val) = serde_json::from_str::<Value>(text) else {
        return "offline".to_owned();
    };
    let raw_state = val
        .get("state")
        .or_else(|| val.get("status"))
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase);
    match raw_state.as_deref() {
        Some("unlocked") => "unlocked".to_owned(),
        Some("locked") => "locked".to_owned(),
        Some("offline") => "offline".to_owned(),
        _ => custody_from_bool(&val),
    }
}

fn custody_from_bool(val: &Value) -> String {
    match val.get("unlocked").and_then(Value::as_bool) {
        Some(true) => "unlocked".to_owned(),
        Some(false) => "locked".to_owned(),
        None => "offline".to_owned(),
    }
}

fn parse_geode_keyring(raw: Option<&str>) -> Option<usize> {
    let val: Value = serde_json::from_str(raw?).ok()?;
    val.get("keys")
        .or_else(|| val.get("entries"))
        .or_else(|| val.get("recipients"))
        .and_then(Value::as_array)
        .map(Vec::len)
        .or_else(|| {
            val.get("count")
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
        })
}

fn geode_health(audit_intact: Option<bool>, custody: &str) -> ToolHealth {
    if audit_intact == Some(false) {
        ToolHealth::Red
    } else if custody == "unlocked" && audit_intact == Some(true) {
        ToolHealth::Green
    } else {
        ToolHealth::Yellow
    }
}

/// Combines Geode `audit`, `custody`, and `keyring` metadata outputs.
pub(crate) fn parse_geode_status(
    audit: Option<&str>,
    custody: Option<&str>,
    keyring: Option<&str>,
) -> GeodeStatus {
    let audit_intact = parse_geode_audit(audit);
    let custody_state = parse_geode_custody(custody);
    let keyring_count = parse_geode_keyring(keyring);
    if audit_intact.is_none() && custody.is_none() && keyring_count.is_none() {
        return GeodeStatus::unavailable("geode metadata unavailable");
    }
    let health = geode_health(audit_intact, &custody_state);
    GeodeStatus {
        available: true,
        health,
        metadata_only: true,
        audit_intact,
        custody_state,
        keyring_count,
        note: None,
    }
}

fn parse_facet_sessions(raw: Option<&str>) -> Vec<FacetSession> {
    let Some(val) = raw.and_then(|t| serde_json::from_str::<Value>(t).ok()) else {
        return Vec::new();
    };
    val.get("sessions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|s| FacetSession {
                    id: str_or_empty(s, "id"),
                    actor: str_or_empty(s, "actor"),
                    open: s.get("endedAt").is_none_or(Value::is_null),
                    started_at_ms: s.get("startedAt").and_then(Value::as_u64),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_facet_runs(raw: Option<&str>) -> Vec<FacetRun> {
    let Some(val) = raw.and_then(|t| serde_json::from_str::<Value>(t).ok()) else {
        return Vec::new();
    };
    val.get("runs")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().map(map_facet_run).collect())
        .unwrap_or_default()
}

fn map_facet_run(r: &Value) -> FacetRun {
    let name = opt_str(r, "name")
        .or_else(|| opt_str(r, "request"))
        .unwrap_or_default();
    let status = r
        .get("status")
        .and_then(Value::as_u64)
        .and_then(|n| u16::try_from(n).ok());
    let duration_ms = r
        .get("durationMs")
        .or_else(|| r.get("duration_ms"))
        .and_then(Value::as_u64);
    FacetRun {
        id: str_or_empty(r, "id"),
        name,
        method: str_or_empty(r, "method"),
        status,
        duration_ms,
    }
}

fn parse_facet_pin_count(raw: Option<&str>) -> usize {
    raw.and_then(|t| serde_json::from_str::<Value>(t).ok())
        .and_then(|val| val.get("pins").and_then(Value::as_array).map(Vec::len))
        .unwrap_or(0)
}

fn facet_has_data(sessions: Option<&str>, history: Option<&str>, pins: Option<&str>) -> bool {
    [sessions, history, pins].into_iter().any(|item| {
        item.and_then(|t| serde_json::from_str::<Value>(t).ok())
            .is_some_and(|v| v.get("error").is_none())
    })
}

/// Combines Facet `sessions`, `history`, and `pins` outputs (metadata only).
pub(crate) fn parse_facet_status(
    sessions: Option<&str>,
    history: Option<&str>,
    pins: Option<&str>,
) -> FacetStatus {
    if !facet_has_data(sessions, history, pins) {
        return FacetStatus::unavailable("facet store unavailable");
    }
    let recent_sessions = parse_facet_sessions(sessions);
    let open_sessions = recent_sessions.iter().filter(|s| s.open).count();
    let recent_runs = parse_facet_runs(history);
    let pin_count = parse_facet_pin_count(pins);
    FacetStatus {
        available: true,
        health: ToolHealth::Green,
        open_sessions,
        recent_sessions,
        recent_runs,
        pin_count,
        note: None,
    }
}

fn parse_phantom_repo(val: &Value) -> PhantomRepo {
    PhantomRepo {
        key: str_or_empty(val, "key"),
        name: str_or_empty(val, "name"),
        stale: val.get("stale").and_then(Value::as_bool),
        files: val.get("files").and_then(Value::as_u64).unwrap_or(0),
        symbols: val.get("symbols").and_then(Value::as_u64).unwrap_or(0),
    }
}

/// Parses `phantom-fractal repos --json` stdout into [`PhantomStatus`].
///
/// # Errors
/// Returns a scrubbed error message if `stdout` is invalid JSON or lacks a `repos` array.
pub(crate) fn parse_phantom_repos(stdout: &str) -> Result<PhantomStatus, String> {
    let val: Value =
        serde_json::from_str(stdout).map_err(|err| format!("invalid phantom json: {err}"))?;
    let arr = val
        .get("data")
        .and_then(|d| d.get("repos"))
        .or_else(|| val.get("repos"))
        .and_then(Value::as_array)
        .ok_or_else(|| "missing phantom repos array".to_owned())?;
    let repos: Vec<PhantomRepo> = arr.iter().map(parse_phantom_repo).collect();
    let stale_count = repos.iter().filter(|r| r.stale == Some(true)).count();
    let total_files = repos
        .iter()
        .map(|r| r.files)
        .fold(0u64, u64::saturating_add);
    let total_symbols = repos
        .iter()
        .map(|r| r.symbols)
        .fold(0u64, u64::saturating_add);
    let health = if stale_count > 0 {
        ToolHealth::Yellow
    } else {
        ToolHealth::Green
    };
    Ok(PhantomStatus {
        available: true,
        health,
        repo_count: repos.len(),
        stale_count,
        total_files,
        total_symbols,
        repos,
        note: None,
    })
}
