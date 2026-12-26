//! Wire DTOs and HTTP client method for `GET /v1/tools/summary` (Phase 2).
//!
//! Mirrors `crates/pendant-bridge/src/tools.rs` verbatim while ignoring unknown
//! future JSON fields.

use serde::{Deserialize, Serialize};

use super::{Bridge, NetError};

/// Bridge endpoint path for concurrent read-only tool summaries.
pub const TOOLS_SUMMARY_PATH: &str = "/v1/tools/summary";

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

/// Read-only status payload for Vigil.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct VigilStatus {
    /// Whether Vigil returned a valid summary document.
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
    /// Active alerts.
    pub alerts: Vec<VigilAlert>,
    /// Count of stale sources.
    pub stale_sources: usize,
    /// Optional path-scrubbed diagnostic note.
    pub note: Option<String>,
}

/// Read-only metadata status payload for Geode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct GeodeStatus {
    /// Whether at least one Geode metadata command answered.
    pub available: bool,
    /// Mapped health colour.
    pub health: ToolHealth,
    /// Always `true`: secret values are never exposed.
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

/// Session metadata row extracted from Facet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct FacetSession {
    /// Session identifier.
    pub id: String,
    /// Actor label.
    pub actor: String,
    /// Whether the session is open.
    pub open: bool,
    /// Optional start timestamp in epoch milliseconds.
    pub started_at_ms: Option<u64>,
}

/// Request-run metadata row extracted from Facet.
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

/// Read-only metadata status payload for Facet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct FacetStatus {
    /// Whether at least one Facet metadata command answered.
    pub available: bool,
    /// Mapped health colour.
    pub health: ToolHealth,
    /// Count of open sessions.
    pub open_sessions: usize,
    /// Recent sessions metadata.
    pub recent_sessions: Vec<FacetSession>,
    /// Recent request runs metadata.
    pub recent_runs: Vec<FacetRun>,
    /// Count of pinned requests.
    pub pin_count: usize,
    /// Optional path-scrubbed diagnostic note.
    pub note: Option<String>,
}

/// Per-repository index row extracted from Phantom.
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

/// Read-only status payload for Phantom.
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

/// Parses a `GET /v1/tools/summary` JSON payload into [`ToolsSummary`].
///
/// # Errors
/// Returns [`NetError::Decode`] if `body` is not valid JSON matching the schema.
pub fn parse_tools_summary(body: &str) -> Result<ToolsSummary, NetError> {
    serde_json::from_str(body).map_err(|err| NetError::Decode(err.to_string()))
}

impl Bridge {
    /// `GET /v1/tools/summary`: concurrent read-only status across all four tools.
    ///
    /// # Errors
    /// Returns [`NetError`] on transport, HTTP status, or JSON decode failure.
    pub async fn tools_summary(&self) -> Result<ToolsSummary, NetError> {
        self.get_json(TOOLS_SUMMARY_PATH).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_full_green_summary_and_ignores_extra_fields() {
        let raw = r#"{
            "generated_at_ms": 1735200000000,
            "future_top_level": true,
            "vigil": {"available":true,"health":"green","overall":"GREEN","generated_at":"2026-12-26T00:00:00Z","hosts":[{"id":"node-a","severity":"GREEN","reasons":[],"source":"simplex","extra":1}],"verdicts":[{"source":"augur","state":"ok","severity":"GREEN","reasons":[]}],"alerts":[],"stale_sources":0,"note":null},
            "geode": {"available":true,"health":"green","metadata_only":true,"audit_intact":true,"custody_state":"unlocked","keyring_count":2,"note":null},
            "facet": {"available":true,"health":"green","open_sessions":1,"recent_sessions":[{"id":"s1","actor":"halo","open":true,"started_at_ms":100}],"recent_runs":[{"id":"r1","name":"health","method":"GET","status":200,"duration_ms":5}],"pin_count":3,"note":null},
            "phantom": {"available":true,"health":"green","repo_count":1,"stale_count":0,"total_files":10,"total_symbols":100,"repos":[{"key":"k1","name":"demo","stale":false,"files":10,"symbols":100}],"note":null}
        }"#;
        let parsed = parse_tools_summary(raw).ok();
        assert_eq!(TOOLS_SUMMARY_PATH, "/v1/tools/summary");
        assert!(parsed.is_some());
        if let Some(s) = parsed {
            assert_eq!(s.generated_at_ms, 1_735_200_000_000);
            assert_eq!(s.vigil.health, ToolHealth::Green);
            assert!(s.geode.metadata_only);
            assert_eq!(s.facet.pin_count, 3);
            assert_eq!(s.phantom.total_symbols, 100);
            let roundtrip = serde_json::to_string(&s).unwrap_or_default();
            assert_eq!(parse_tools_summary(&roundtrip).ok(), Some(s));
        }
    }

    #[test]
    fn parses_yellow_red_alerts_partial_unavailable_and_rejects_bad_json() {
        let raw = r#"{
            "generated_at_ms": 42,
            "vigil": {"available":true,"health":"red","overall":"RED","generated_at":null,"hosts":[],"verdicts":[],"alerts":[{"severity":"RED","name":"Down","target":"svc","host":"node-b","since":"t0"}],"stale_sources":2,"note":null},
            "geode": {"available":false,"health":"unavailable","metadata_only":true,"audit_intact":null,"custody_state":"unavailable","keyring_count":null,"note":"offline"},
            "facet": {"available":false,"health":"unavailable","open_sessions":0,"recent_sessions":[],"recent_runs":[],"pin_count":0,"note":"no store"},
            "phantom": {"available":true,"health":"yellow","repo_count":1,"stale_count":1,"total_files":4,"total_symbols":12,"repos":[{"key":"k2","name":"stale-repo","stale":true,"files":4,"symbols":12}],"note":null}
        }"#;
        let s = parse_tools_summary(raw).ok();
        assert_eq!(s.as_ref().map(|x| x.vigil.health), Some(ToolHealth::Red));
        assert_eq!(s.as_ref().map(|x| x.vigil.alerts.len()), Some(1));
        assert_eq!(
            s.as_ref().map(|x| x.geode.health),
            Some(ToolHealth::Unavailable)
        );
        assert_eq!(s.as_ref().map(|x| x.facet.available), Some(false));
        assert_eq!(
            s.as_ref().map(|x| x.phantom.health),
            Some(ToolHealth::Yellow)
        );
        let err = parse_tools_summary("not json");
        assert!(matches!(err, Err(NetError::Decode(ref msg)) if !msg.is_empty()));
    }
}
