//! Pure view-model, filter state, badge mappers, row formatters, and
//! deterministic synthetic fixture for the read-only Tools tab (Phase 2).

use crate::net::tools::{
    FacetRun, FacetSession, FacetStatus, GeodeStatus, PhantomRepo, PhantomStatus, ToolHealth,
    ToolsSummary, VigilAlert, VigilHost, VigilStatus, VigilVerdict,
};
use crate::theme;

const HEALTH_RED: u32 = 0xC94A4A;

/// Explicit safety disclaimer rendered on the Geode metadata card.
pub const GEODE_METADATA_NOTE: &str = "Metadata only — secret values are never exposed.";

/// Active filter selection across the read-only Tools screen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum ToolsSection {
    /// Show all four tool cards.
    #[default]
    All,
    /// Show only the Vigil card.
    Vigil,
    /// Show only the Geode card.
    Geode,
    /// Show only the Facet card.
    Facet,
    /// Show only the Phantom card.
    Phantom,
}

const ALL_SECTIONS: &[ToolsSection] = &[
    ToolsSection::All,
    ToolsSection::Vigil,
    ToolsSection::Geode,
    ToolsSection::Facet,
    ToolsSection::Phantom,
];

/// Ordered slice of all Tools filter tabs.
pub fn all_sections() -> &'static [ToolsSection] {
    ALL_SECTIONS
}

impl ToolsSection {
    /// Short tab button label.
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Vigil => "Vigil",
            Self::Geode => "Geode",
            Self::Facet => "Facet",
            Self::Phantom => "Phantom",
        }
    }

    /// Deterministic test identifier for the filter button.
    pub fn test_id(self) -> &'static str {
        match self {
            Self::All => "tools-filter-all",
            Self::Vigil => "tools-filter-vigil",
            Self::Geode => "tools-filter-geode",
            Self::Facet => "tools-filter-facet",
            Self::Phantom => "tools-filter-phantom",
        }
    }

    /// Whether the Vigil card is visible under this filter.
    pub fn shows_vigil(self) -> bool {
        matches!(self, Self::All | Self::Vigil)
    }

    /// Whether the Geode card is visible under this filter.
    pub fn shows_geode(self) -> bool {
        matches!(self, Self::All | Self::Geode)
    }

    /// Whether the Facet card is visible under this filter.
    pub fn shows_facet(self) -> bool {
        matches!(self, Self::All | Self::Facet)
    }

    /// Whether the Phantom card is visible under this filter.
    pub fn shows_phantom(self) -> bool {
        matches!(self, Self::All | Self::Phantom)
    }
}

/// Human-readable label for a [`ToolHealth`] badge.
pub fn health_label(health: ToolHealth) -> &'static str {
    match health {
        ToolHealth::Green => "Green",
        ToolHealth::Yellow => "Yellow",
        ToolHealth::Red => "Red",
        ToolHealth::Unavailable => "Unavailable",
    }
}

/// Theme hex colour for a [`ToolHealth`] badge background.
pub fn health_color(health: ToolHealth) -> u32 {
    match health {
        ToolHealth::Green => theme::TEAL,
        ToolHealth::Yellow => theme::GOLD,
        ToolHealth::Red => HEALTH_RED,
        ToolHealth::Unavailable => theme::LINE,
    }
}

/// Concise headline string for the Vigil fleet summary card.
pub fn vigil_headline(status: &VigilStatus) -> String {
    if !status.available {
        return unavailable_text(status.note.as_deref());
    }
    let overall = status.overall.as_deref().unwrap_or("UNKNOWN");
    format!(
        "{overall} · {} hosts · {} alerts · {} stale",
        status.hosts.len(),
        status.alerts.len(),
        status.stale_sources
    )
}

/// Concise headline string for the Geode metadata-only card.
pub fn geode_headline(status: &GeodeStatus) -> String {
    if !status.available {
        return unavailable_text(status.note.as_deref());
    }
    let audit = match status.audit_intact {
        Some(true) => "intact",
        Some(false) => "broken",
        None => "unknown",
    };
    let keys = status
        .keyring_count
        .map_or_else(|| "?".to_owned(), |n| n.to_string());
    format!(
        "audit {audit} · custody {} · {keys} keys",
        status.custody_state
    )
}

/// Concise headline string for the Facet metadata card.
pub fn facet_headline(status: &FacetStatus) -> String {
    if !status.available {
        return unavailable_text(status.note.as_deref());
    }
    format!(
        "{} open · {} runs · {} pins",
        status.open_sessions,
        status.recent_runs.len(),
        status.pin_count
    )
}

/// Single-line metadata summary for one Facet HTTP run (zero bodies/headers).
pub fn format_facet_run(run: &FacetRun) -> String {
    let status = run
        .status
        .map_or_else(|| "—".to_owned(), |code| code.to_string());
    let timing = run
        .duration_ms
        .map_or_else(|| "—".to_owned(), |ms| format!("{ms}ms"));
    format!("{} {} · {status} · {timing}", run.method, run.name)
}

/// Concise headline string for the Phantom index card.
pub fn phantom_headline(status: &PhantomStatus) -> String {
    if !status.available {
        return unavailable_text(status.note.as_deref());
    }
    format!(
        "{} repos · {} stale · {} files · {} symbols",
        status.repo_count, status.stale_count, status.total_files, status.total_symbols
    )
}

/// Single-line summary for one indexed Phantom repository.
pub fn format_phantom_repo(repo: &PhantomRepo) -> String {
    let freshness = match repo.stale {
        Some(true) => "stale",
        Some(false) => "fresh",
        None => "unknown",
    };
    format!(
        "{} · {freshness} · {} files · {} symbols",
        repo.name, repo.files, repo.symbols
    )
}

fn unavailable_text(note: Option<&str>) -> String {
    match note {
        Some(msg) if !msg.is_empty() => format!("Unavailable · {msg}"),
        _ => "Unavailable".to_owned(),
    }
}

/// Deterministic synthetic summary with zero real hostnames, secrets, or paths.
pub fn fixture_tools_summary() -> ToolsSummary {
    ToolsSummary {
        generated_at_ms: 1_735_200_000_000,
        vigil: fixture_vigil(),
        geode: fixture_geode(),
        facet: fixture_facet(),
        phantom: fixture_phantom(),
    }
}

fn make_host(id: &str) -> VigilHost {
    VigilHost {
        id: id.into(),
        severity: "GREEN".into(),
        reasons: Vec::new(),
        source: "simplex".into(),
    }
}

fn make_verdict(source: &str) -> VigilVerdict {
    VigilVerdict {
        source: source.into(),
        state: "ok".into(),
        severity: "GREEN".into(),
        reasons: Vec::new(),
    }
}

fn fixture_vigil() -> VigilStatus {
    VigilStatus {
        available: true,
        health: ToolHealth::Green,
        overall: Some("GREEN".into()),
        generated_at: Some("2026-12-26T00:00:00Z".into()),
        hosts: vec![
            make_host("node-alpha"),
            make_host("node-beta"),
            make_host("node-gamma"),
        ],
        verdicts: vec![make_verdict("simplex"), make_verdict("augur")],
        alerts: vec![VigilAlert {
            severity: "YELLOW".into(),
            name: "SampleDiskNotice".into(),
            target: Some("vol-0".into()),
            host: Some("node-gamma".into()),
            since: Some("2026-12-26T00:00:00Z".into()),
        }],
        stale_sources: 0,
        note: None,
    }
}

fn fixture_geode() -> GeodeStatus {
    GeodeStatus {
        available: true,
        health: ToolHealth::Yellow,
        metadata_only: true,
        audit_intact: Some(true),
        custody_state: "locked".to_owned(),
        keyring_count: Some(2),
        note: None,
    }
}

fn make_session(id: &str, actor: &str, ts: u64) -> FacetSession {
    FacetSession {
        id: id.into(),
        actor: actor.into(),
        open: true,
        started_at_ms: Some(ts),
    }
}

fn make_run(id: &str, name: &str, ms: u64) -> FacetRun {
    FacetRun {
        id: id.into(),
        name: name.into(),
        method: "GET".into(),
        status: Some(200),
        duration_ms: Some(ms),
    }
}

fn fixture_facet() -> FacetStatus {
    FacetStatus {
        available: true,
        health: ToolHealth::Green,
        open_sessions: 1,
        recent_sessions: vec![
            make_session("sess-1", "agent-a", 1_735_199_900_000),
            FacetSession {
                open: false,
                ..make_session("sess-2", "agent-b", 1_735_190_000_000)
            },
        ],
        recent_runs: vec![
            make_run("run-1", "health", 4),
            make_run("run-2", "snapshot", 11),
            make_run("run-3", "events", 7),
        ],
        pin_count: 2,
        note: None,
    }
}

fn make_repo(key: &str, name: &str, files: u64, symbols: u64) -> PhantomRepo {
    PhantomRepo {
        key: key.into(),
        name: name.into(),
        stale: Some(false),
        files,
        symbols,
    }
}

fn fixture_phantom() -> PhantomStatus {
    PhantomStatus {
        available: true,
        health: ToolHealth::Green,
        repo_count: 3,
        stale_count: 0,
        total_files: 512,
        total_symbols: 8420,
        repos: vec![
            make_repo("repo-1", "core-engine", 240, 4120),
            make_repo("repo-2", "edge-client", 180, 2980),
            make_repo("repo-3", "schema-kit", 92, 1320),
        ],
        note: None,
    }
}

/// Foreground text colour paired with [`health_color`].
pub fn health_text_color(health: ToolHealth) -> u32 {
    if health == ToolHealth::Yellow {
        theme::GRAPHITE
    } else {
        theme::TEXT
    }
}

/// Single-line label for one Vigil host row.
pub fn format_vigil_host(host: &VigilHost) -> String {
    format!("{} · {} · {}", host.id, host.severity, host.source)
}

/// Single-line label for one Vigil authority verdict row.
pub fn format_vigil_verdict(verdict: &VigilVerdict) -> String {
    format!(
        "{} · {} · {}",
        verdict.source, verdict.state, verdict.severity
    )
}

/// Single-line label for one Vigil alert row.
pub fn format_vigil_alert(alert: &VigilAlert) -> String {
    let host = alert.host.as_deref().unwrap_or("—");
    format!("{} · {} · {host}", alert.severity, alert.name)
}

/// Single-line metadata label for one Facet session row.
pub fn format_facet_session(session: &FacetSession) -> String {
    let state = if session.open { "open" } else { "closed" };
    format!("{} · {state}", session.actor)
}

/// Emits the structured `tools-ui: fixture ...` log line for G4a smoke verification.
pub fn format_tools_fixture_log(summary: &ToolsSummary) -> String {
    let overall = summary.vigil.overall.as_deref().unwrap_or("UNKNOWN");
    let intact = summary.geode.audit_intact.unwrap_or(false);
    format!(
        "tools-ui: fixture vigil={overall} hosts={} geode_intact={intact} facet_runs={} phantom_repos={} metadata_only={}",
        summary.vigil.hosts.len(),
        summary.facet.recent_runs.len(),
        summary.phantom.repo_count,
        summary.geode.metadata_only
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sections_filters_and_health_badges() {
        assert_eq!(all_sections().len(), 5);
        assert_eq!(ToolsSection::default(), ToolsSection::All);
        assert_eq!(ToolsSection::All.label(), "All");
        assert_eq!(ToolsSection::Vigil.label(), "Vigil");
        assert_eq!(ToolsSection::Geode.label(), "Geode");
        assert_eq!(ToolsSection::Facet.label(), "Facet");
        assert_eq!(ToolsSection::Phantom.label(), "Phantom");
        assert_eq!(ToolsSection::All.test_id(), "tools-filter-all");
        assert_eq!(ToolsSection::Vigil.test_id(), "tools-filter-vigil");
        assert_eq!(ToolsSection::Geode.test_id(), "tools-filter-geode");
        assert_eq!(ToolsSection::Facet.test_id(), "tools-filter-facet");
        assert_eq!(ToolsSection::Phantom.test_id(), "tools-filter-phantom");
    }

    #[test]
    fn section_visibility_matches_selected_tab() {
        assert!(ToolsSection::All.shows_vigil() && ToolsSection::All.shows_geode());
        assert!(ToolsSection::All.shows_facet() && ToolsSection::All.shows_phantom());
        assert!(ToolsSection::Vigil.shows_vigil() && !ToolsSection::Vigil.shows_geode());
        assert!(ToolsSection::Geode.shows_geode() && !ToolsSection::Geode.shows_facet());
        assert!(ToolsSection::Facet.shows_facet() && !ToolsSection::Facet.shows_phantom());
        assert!(ToolsSection::Phantom.shows_phantom() && !ToolsSection::Phantom.shows_vigil());
    }

    #[test]
    fn health_labels_and_colors_match_theme() {
        assert_eq!(health_label(ToolHealth::Green), "Green");
        assert_eq!(health_label(ToolHealth::Yellow), "Yellow");
        assert_eq!(health_label(ToolHealth::Red), "Red");
        assert_eq!(health_label(ToolHealth::Unavailable), "Unavailable");
        assert_eq!(health_color(ToolHealth::Green), theme::TEAL);
        assert_eq!(health_color(ToolHealth::Yellow), theme::GOLD);
        assert_eq!(health_color(ToolHealth::Red), HEALTH_RED);
        assert_eq!(health_color(ToolHealth::Unavailable), theme::LINE);
    }

    #[test]
    fn headlines_and_row_formatters_cover_all_states() {
        let fx = fixture_tools_summary();
        assert_eq!(
            vigil_headline(&fx.vigil),
            "GREEN · 3 hosts · 1 alerts · 0 stale"
        );
        assert_eq!(
            geode_headline(&fx.geode),
            "audit intact · custody locked · 2 keys"
        );
        assert_eq!(facet_headline(&fx.facet), "1 open · 3 runs · 2 pins");
        assert_eq!(
            phantom_headline(&fx.phantom),
            "3 repos · 0 stale · 512 files · 8420 symbols"
        );
        assert_eq!(
            fx.facet
                .recent_runs
                .first()
                .map(format_facet_run)
                .as_deref(),
            Some("GET health · 200 · 4ms")
        );
        let missing = FacetRun {
            id: "x".into(),
            name: "p".into(),
            method: "GET".into(),
            status: None,
            duration_ms: None,
        };
        assert_eq!(format_facet_run(&missing), "GET p · — · —");
        assert_eq!(
            fx.phantom.repos.first().map(format_phantom_repo).as_deref(),
            Some("core-engine · fresh · 240 files · 4120 symbols")
        );
    }

    #[test]
    fn formatters_cover_stale_unknown_and_broken_states() {
        let mut fx = fixture_tools_summary();
        let stale = PhantomRepo {
            key: "k".into(),
            name: "old".into(),
            stale: Some(true),
            files: 1,
            symbols: 2,
        };
        let unk = PhantomRepo {
            key: "k".into(),
            name: "u".into(),
            stale: None,
            files: 1,
            symbols: 2,
        };
        assert!(
            format_phantom_repo(&stale).contains("stale")
                && format_phantom_repo(&unk).contains("unknown")
        );
        fx.geode.audit_intact = Some(false);
        assert!(geode_headline(&fx.geode).contains("broken"));
        fx.geode.audit_intact = None;
        fx.geode.keyring_count = None;
        assert!(
            geode_headline(&fx.geode).contains("unknown")
                && geode_headline(&fx.geode).contains("? keys")
        );
    }

    #[test]
    fn unavailable_notes_and_fixture_log_format() {
        let mut fx = fixture_tools_summary();
        assert_eq!(
            format_tools_fixture_log(&fx),
            "tools-ui: fixture vigil=GREEN hosts=3 geode_intact=true facet_runs=3 phantom_repos=3 metadata_only=true"
        );
        assert!(fx.geode.metadata_only && GEODE_METADATA_NOTE.contains("Metadata only"));
        fx.vigil.available = false;
        fx.vigil.note = Some("timed out".into());
        assert_eq!(vigil_headline(&fx.vigil), "Unavailable · timed out");
        fx.geode.available = false;
        fx.geode.note = Some(String::new());
        assert_eq!(geode_headline(&fx.geode), "Unavailable");
        fx.facet.available = false;
        fx.facet.note = None;
        assert_eq!(facet_headline(&fx.facet), "Unavailable");
        fx.phantom.available = false;
        assert_eq!(phantom_headline(&fx.phantom), "Unavailable");
    }

    #[test]
    fn badge_text_colors_and_vigil_row_formatters() {
        let fx = fixture_tools_summary();
        assert_eq!(health_text_color(ToolHealth::Yellow), theme::GRAPHITE);
        assert_eq!(health_text_color(ToolHealth::Green), theme::TEXT);
        assert_eq!(
            fx.vigil.hosts.first().map(format_vigil_host).as_deref(),
            Some("node-alpha · GREEN · simplex")
        );
        assert_eq!(
            fx.vigil
                .verdicts
                .first()
                .map(format_vigil_verdict)
                .as_deref(),
            Some("simplex · ok · GREEN")
        );
        assert_eq!(
            fx.vigil.alerts.first().map(format_vigil_alert).as_deref(),
            Some("YELLOW · SampleDiskNotice · node-gamma")
        );
    }

    #[test]
    fn alert_fallback_and_facet_session_formatters() {
        let fx = fixture_tools_summary();
        let no_host = VigilAlert {
            severity: "RED".into(),
            name: "Down".into(),
            target: None,
            host: None,
            since: None,
        };
        assert_eq!(format_vigil_alert(&no_host), "RED · Down · —");
        assert_eq!(
            fx.facet
                .recent_sessions
                .first()
                .map(format_facet_session)
                .as_deref(),
            Some("agent-a · open")
        );
        assert_eq!(
            fx.facet
                .recent_sessions
                .get(1)
                .map(format_facet_session)
                .as_deref(),
            Some("agent-b · closed")
        );
    }
}
