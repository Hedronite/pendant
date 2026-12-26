//! Read-only Hedronaut Tools tab view-model, formatters, and UI (Phase 2).

pub mod model;
pub mod view;

pub use model::{
    all_sections, facet_headline, fixture_tools_summary, format_facet_run, format_facet_session,
    format_phantom_repo, format_tools_fixture_log, format_vigil_alert, format_vigil_host,
    format_vigil_verdict, geode_headline, health_color, health_label, health_text_color,
    phantom_headline, vigil_headline, ToolsSection, GEODE_METADATA_NOTE,
};
pub use view::{open_tools_page, tools_fixture_view, tools_view};
