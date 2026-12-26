//! Thin native `nsh` Read-Only Tools Tab UI (Phase 2).
//!
//! Strictly read-only (zero mutating controls). All pure filtering, badge
//! colours, row formatters, and synthetic fixtures live in [`super::model`].

use nsh_base::nav_page;
use nsh_core::prelude::*;

use crate::net::live::spawn_detached;
use crate::net::tools::{
    FacetRun, FacetSession, PhantomRepo, ToolHealth, ToolsSummary, VigilAlert, VigilHost,
    VigilVerdict,
};
use crate::tools::model::{
    all_sections, facet_headline, fixture_tools_summary, format_facet_run, format_facet_session,
    format_phantom_repo, format_tools_fixture_log, format_vigil_alert, format_vigil_host,
    format_vigil_verdict, geode_headline, health_color, health_text_color, phantom_headline,
    vigil_headline, ToolsSection, GEODE_METADATA_NOTE,
};
use crate::{theme, Route};

#[derive(Clone, Copy)]
struct ToolsState {
    section: Signal<ToolsSection>,
    summary: Signal<Option<ToolsSummary>>,
    loading: Signal<bool>,
    error: Signal<Option<String>>,
}

#[derive(Clone, Copy)]
enum Mode {
    Live,
    Fixture,
}

/// Dispatches `Route::Tools` / `Route::ToolsFixture` without inflating `App`.
pub fn open_tools_page(route: &Route) -> NavPage {
    if *route == Route::ToolsFixture {
        tools_fixture_view()
    } else {
        tools_view()
    }
}

/// Live read-only Tools tab fetching `GET /v1/tools/summary` on mount and Refresh.
pub fn tools_view() -> NavPage {
    let st = new_state();
    trigger_refresh(st, Mode::Live);
    tools_page("Tools", st, Mode::Live)
}

/// Deterministic offline fixture mode for G4a simulator smoke checks.
pub fn tools_fixture_view() -> NavPage {
    let st = new_state();
    load_fixture(st);
    tools_page("Tools", st, Mode::Fixture)
}

fn new_state() -> ToolsState {
    ToolsState {
        section: signal(ToolsSection::All),
        summary: signal(None),
        loading: signal(false),
        error: signal(None),
    }
}

fn load_fixture(st: ToolsState) {
    let fx = fixture_tools_summary();
    crate::net::live::trace(&format_tools_fixture_log(&fx));
    st.error.set(None);
    st.loading.set(false);
    st.summary.set(Some(fx));
}

fn trigger_refresh(st: ToolsState, mode: Mode) {
    if matches!(mode, Mode::Fixture) {
        load_fixture(st);
        return;
    }
    fetch_live_summary(st);
}

fn fetch_live_summary(st: ToolsState) {
    st.loading.set(true);
    spawn_detached(async move {
        let outcome = load_from_bridge().await;
        apply_fetch_outcome(st, outcome);
    });
}

async fn load_from_bridge() -> Result<ToolsSummary, String> {
    let bridge = crate::bridge().map_err(|err| err.to_string())?;
    bridge.tools_summary().await.map_err(|err| err.to_string())
}

fn apply_fetch_ok(st: ToolsState, data: ToolsSummary) {
    st.error.set(None);
    st.summary.set(Some(data));
}

fn apply_fetch_outcome(st: ToolsState, outcome: Result<ToolsSummary, String>) {
    st.loading.set(false);
    outcome.map_or_else(
        |msg| st.error.set(Some(msg)),
        |data| apply_fetch_ok(st, data),
    );
}

fn tools_page(title: &str, st: ToolsState, mode: Mode) -> NavPage {
    nav_page()
        .title(title.to_owned())
        .bg(rgb(theme::GRAPHITE))
        .child(
            view()
                .flex_1()
                .flex_col()
                .bg(rgb(theme::GRAPHITE))
                .child(top_bar(st, mode))
                .child(error_banner(st.error))
                .child(cards_scroll(st)),
        )
}

fn top_bar(st: ToolsState, mode: Mode) -> impl IntoElement {
    view()
        .px_4()
        .py_2()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .border_b(px(1.0))
        .border_color(rgb(theme::LINE))
        .bg(rgb(theme::SURFACE))
        .child(filter_strip(st.section))
        .child(refresh_button(st, mode))
}

fn filter_strip(section: Signal<ToolsSection>) -> impl IntoElement {
    scroll()
        .horizontal()
        .flex_1()
        .child(view().flex_row().items_center().gap(px(6.0)).child(each(
            || all_sections().to_vec(),
            |sec: &ToolsSection| sec.test_id(),
            move |sec, _| filter_pill(section, sec.get_untracked()),
        )))
}

fn pill_colors(active: ToolsSection, target: ToolsSection) -> (u32, u32) {
    if active == target {
        (theme::TEAL, theme::TEXT)
    } else {
        (theme::LINE, theme::DIM)
    }
}

fn filter_pill(section: Signal<ToolsSection>, target: ToolsSection) -> impl IntoElement {
    view()
        .px_3()
        .py_1()
        .rounded(px(6.0))
        .test_id(target.test_id())
        .bg(move || rgb(pill_colors(section.get(), target).0))
        .on_press(move || section.set(target))
        .role(AccessibilityRole::Button)
        .child(
            text(target.label())
                .text_size(px(12.0))
                .text_color(move || rgb(pill_colors(section.get(), target).1)),
        )
}

fn refresh_button(st: ToolsState, mode: Mode) -> impl IntoElement {
    view()
        .px_3()
        .py_1()
        .rounded(px(6.0))
        .bg(rgb(theme::TEAL))
        .test_id("tools-refresh")
        .on_press(move || trigger_refresh(st, mode))
        .role(AccessibilityRole::Button)
        .child(
            text(move || if st.loading.get() { "…" } else { "Refresh" })
                .text_size(px(12.0))
                .text_color(rgb(theme::TEXT)),
        )
}

fn error_banner(error: Signal<Option<String>>) -> impl IntoElement {
    when(
        move || error.get().is_some(),
        move || {
            view()
                .px_4()
                .py_2()
                .border_b(px(1.0))
                .border_color(rgb(theme::GOLD))
                .bg(rgb(theme::SURFACE))
                .test_id("tools-error")
                .child(
                    text(move || error.get().unwrap_or_default())
                        .text_size(px(12.0))
                        .text_color(rgb(theme::GOLD)),
                )
        },
    )
}

fn cards_scroll(st: ToolsState) -> impl IntoElement {
    scroll().flex_1().child(
        view()
            .p_4()
            .flex_col()
            .gap(px(12.0))
            .child(when(
                move || st.section.get().shows_vigil(),
                move || vigil_card(st.summary),
            ))
            .child(when(
                move || st.section.get().shows_geode(),
                move || geode_card(st.summary),
            ))
            .child(when(
                move || st.section.get().shows_facet(),
                move || facet_card(st.summary),
            ))
            .child(when(
                move || st.section.get().shows_phantom(),
                move || phantom_card(st.summary),
            )),
    )
}

fn card_frame(title: &str, badge: impl IntoElement, body: impl IntoElement) -> impl IntoElement {
    view()
        .p_4()
        .flex_col()
        .gap(px(8.0))
        .rounded(px(8.0))
        .border(px(1.0))
        .border_color(rgb(theme::LINE))
        .bg(rgb(theme::SURFACE))
        .child(card_header(title, badge))
        .child(body)
}

fn card_header(title: &str, badge: impl IntoElement) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .justify_between()
        .child(
            text(title.to_owned())
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(theme::TEXT)),
        )
        .child(badge)
}

fn health_badge(
    summary: Signal<Option<ToolsSummary>>,
    pick: fn(&ToolsSummary) -> ToolHealth,
) -> impl IntoElement {
    view()
        .px_2()
        .py_1()
        .rounded(px(6.0))
        .bg(move || {
            let h = summary.get().map_or(ToolHealth::Unavailable, |s| pick(&s));
            rgb(health_color(h))
        })
        .child(
            text(move || {
                let h = summary.get().map_or(ToolHealth::Unavailable, |s| pick(&s));
                health_label_str(h)
            })
            .text_size(px(11.0))
            .text_color(move || {
                let h = summary.get().map_or(ToolHealth::Unavailable, |s| pick(&s));
                rgb(health_text_color(h))
            }),
        )
}

fn health_label_str(health: ToolHealth) -> String {
    crate::tools::model::health_label(health).to_owned()
}

fn dim_line(label: impl Fn() -> String + 'static) -> impl IntoElement {
    text(label).text_size(px(13.0)).text_color(rgb(theme::DIM))
}

fn row_text(line: impl Fn() -> String + 'static) -> impl IntoElement {
    text(line).text_size(px(12.0)).text_color(rgb(theme::TEXT))
}

fn vigil_card(summary: Signal<Option<ToolsSummary>>) -> impl IntoElement {
    let badge = health_badge(summary, |s| s.vigil.health);
    let body = view()
        .flex_col()
        .gap(px(4.0))
        .child(dim_line(move || {
            summary
                .get()
                .map_or_else(|| "Loading…".to_owned(), |s| vigil_headline(&s.vigil))
        }))
        .child(each(
            move || summary.get().map(|s| s.vigil.hosts).unwrap_or_default(),
            |h: &VigilHost| h.id.clone(),
            |h, _| row_text(move || format_vigil_host(&h.get())),
        ))
        .child(each(
            move || summary.get().map(|s| s.vigil.verdicts).unwrap_or_default(),
            |v: &VigilVerdict| v.source.clone(),
            |v, _| row_text(move || format_vigil_verdict(&v.get())),
        ))
        .child(each(
            move || summary.get().map(|s| s.vigil.alerts).unwrap_or_default(),
            |a: &VigilAlert| a.name.clone(),
            |a, _| row_text(move || format_vigil_alert(&a.get())),
        ));
    card_frame("Vigil", badge, body)
}

fn geode_card(summary: Signal<Option<ToolsSummary>>) -> impl IntoElement {
    let badge = health_badge(summary, |s| s.geode.health);
    let body = view()
        .flex_col()
        .gap(px(6.0))
        .child(dim_line(move || {
            summary
                .get()
                .map_or_else(|| "Loading…".to_owned(), |s| geode_headline(&s.geode))
        }))
        .child(
            text(GEODE_METADATA_NOTE)
                .test_id("geode-metadata-note")
                .text_size(px(12.0))
                .text_color(rgb(theme::GOLD)),
        );
    card_frame("Geode", badge, body)
}

fn facet_card(summary: Signal<Option<ToolsSummary>>) -> impl IntoElement {
    let badge = health_badge(summary, |s| s.facet.health);
    let body = view()
        .flex_col()
        .gap(px(4.0))
        .child(dim_line(move || {
            summary
                .get()
                .map_or_else(|| "Loading…".to_owned(), |s| facet_headline(&s.facet))
        }))
        .child(each(
            move || {
                summary
                    .get()
                    .map(|s| s.facet.recent_sessions)
                    .unwrap_or_default()
            },
            |s: &FacetSession| s.id.clone(),
            |s, _| row_text(move || format_facet_session(&s.get())),
        ))
        .child(each(
            move || {
                summary
                    .get()
                    .map(|s| s.facet.recent_runs)
                    .unwrap_or_default()
            },
            |r: &FacetRun| r.id.clone(),
            |r, _| row_text(move || format_facet_run(&r.get())),
        ));
    card_frame("Facet", badge, body)
}

fn phantom_card(summary: Signal<Option<ToolsSummary>>) -> impl IntoElement {
    let badge = health_badge(summary, |s| s.phantom.health);
    let body = view()
        .flex_col()
        .gap(px(4.0))
        .child(dim_line(move || {
            summary
                .get()
                .map_or_else(|| "Loading…".to_owned(), |s| phantom_headline(&s.phantom))
        }))
        .child(each(
            move || summary.get().map(|s| s.phantom.repos).unwrap_or_default(),
            |r: &PhantomRepo| r.key.clone(),
            |r, _| row_text(move || format_phantom_repo(&r.get())),
        ));
    card_frame("Phantom", badge, body)
}
