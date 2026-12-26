//! Native `nsh_base::Terminal` pages (interactive Pack 6, locked by default).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use nsh_base::{nav_page, terminal, Terminal, TerminalApi, TerminalEvent};
use nsh_core::prelude::*;

use crate::net::control::{self, can_send_write, ControlState};
use crate::net::live::{live, Live};
use crate::terminal::bench::{
    elapsed_us, format_bench_line, generate_bench_frames, BENCH_FRAME_COUNT,
};
use crate::terminal::feed::{format_metrics_footer, ChunkKind, FrameMetrics, MetricsSummary};
use crate::terminal::input::{encode_text_input, ResizeTracker, StickyCtrl};
use crate::terminal::keybar::{control_header, key_bar_row, refusal_banner};
use crate::terminal::keybar_model::{
    echo_vectors, encode_if_attached, evaluate_echo_output, is_control_active,
    next_resize_if_attached,
};
use crate::terminal::palette::pendant_palette;
use crate::{theme, Route};

#[derive(Clone, Copy)]
struct FeedSignals {
    metrics: Signal<MetricsSummary>,
    resyncs: Signal<u64>,
    frames: Signal<u64>,
    last_seq: Signal<Option<u64>>,
}

fn open_terminal_tool(route: &Route) -> NavPage {
    if *route == Route::TerminalBench {
        terminal_bench()
    } else {
        terminal_echo()
    }
}

/// Dispatches terminal routes from `App` without inflating `App`'s complexity.
pub fn open_terminal_page(route: Route) -> NavPage {
    if let Route::Terminal(pane) = route {
        terminal_view(&pane)
    } else {
        open_terminal_tool(&route)
    }
}

fn wire_live_drain(
    live: Live,
    pane_id: String,
    term_ref: ComponentRef<Terminal>,
    sig: FeedSignals,
) {
    let stats_state = Rc::new(RefCell::new(FrameMetrics::new()));
    effect(move || drain_once(live, &pane_id, term_ref, &stats_state, sig));
}

fn drain_once(
    live: Live,
    pane_id: &str,
    term_ref: ComponentRef<Terminal>,
    stats_state: &Rc<RefCell<FrameMetrics>>,
    sig: FeedSignals,
) {
    let _tick = live
        .panes
        .with(|panes| panes.get(pane_id).map(|p| (p.seq.frames, p.queue.len())));
    let (chunks, needs_resync, seq_last, frames) = live.drain_chunks(pane_id);
    if needs_resync {
        trigger_resync(live, pane_id, sig.resyncs);
    }
    sig.frames.set(frames);
    sig.last_seq.set(seq_last);
    maybe_apply_chunks(term_ref, stats_state, sig.metrics, &chunks);
}

fn trigger_resync(live: Live, pane_id: &str, resyncs: Signal<u64>) {
    live.resync(pane_id);
    resyncs.update(|n| *n = n.saturating_add(1));
}

fn maybe_apply_chunks(
    term_ref: ComponentRef<Terminal>,
    stats_state: &Rc<RefCell<FrameMetrics>>,
    metrics: Signal<MetricsSummary>,
    chunks: &[crate::terminal::TerminalChunk],
) {
    if !chunks.is_empty() {
        apply_chunks(term_ref, stats_state, metrics, chunks);
    }
}

fn write_one_chunk(
    api: &TerminalApi,
    tracker: &mut FrameMetrics,
    chunk: &crate::terminal::TerminalChunk,
) {
    let start = Instant::now();
    if chunk.kind == ChunkKind::Reset {
        api.reset();
    }
    api.write_bytes(&chunk.bytes);
    tracker.record(chunk.bytes.len(), elapsed_us(start));
}

fn apply_chunks(
    term_ref: ComponentRef<Terminal>,
    stats_state: &Rc<RefCell<FrameMetrics>>,
    metrics: Signal<MetricsSummary>,
    chunks: &[crate::terminal::TerminalChunk],
) {
    let Some(api) = term_ref.api::<TerminalApi>() else {
        return;
    };
    let mut tracker = stats_state.borrow_mut();
    chunks
        .iter()
        .for_each(|chunk| write_one_chunk(&api, &mut tracker, chunk));
    metrics.set(tracker.summary());
}

fn focus_after_attach(term_ref: ComponentRef<Terminal>, tracker: &Rc<RefCell<ResizeTracker>>) {
    tracker.borrow_mut().reset();
    if let Some(api) = term_ref.api::<TerminalApi>() {
        api.focus();
    }
}

fn wire_focus_on_attach(
    live: Live,
    term_ref: ComponentRef<Terminal>,
    resize_tracker: Rc<RefCell<ResizeTracker>>,
) {
    effect(move || {
        if matches!(live.control.get(), ControlState::Attached) {
            focus_after_attach(term_ref, &resize_tracker);
        }
    });
}

fn on_term_data(live: Live, pane: &str, sticky: Signal<StickyCtrl>, data: &SharedString) {
    let state = live.control.get_untracked();
    let mut mode = sticky.get_untracked();
    let chunks = encode_if_attached(&state, &mut mode, data.as_str());
    sticky.set(mode);
    chunks
        .into_iter()
        .for_each(|chunk| control::send_input(live, pane, &chunk));
}

fn on_term_resize(
    live: Live,
    pane: &str,
    resize_tracker: &Rc<RefCell<ResizeTracker>>,
    ev: &TerminalEvent,
) {
    if let TerminalEvent::Resize(cols, rows) = ev {
        let state = live.control.get_untracked();
        let next = next_resize_if_attached(&state, &mut resize_tracker.borrow_mut(), *cols, *rows);
        next.into_iter()
            .for_each(|(c, r)| control::send_resize(live, pane, c, r));
    }
}

fn term_surface_readonly(term_ref: ComponentRef<Terminal>) -> impl IntoElement {
    terminal()
        .component_ref(&term_ref)
        .palette(Some(pendant_palette()))
        .send_composing(false)
        .read_only(true)
        .flex_1()
}

fn interactive_term_surface(
    live: Live,
    pane: String,
    term_ref: ComponentRef<Terminal>,
    sticky: Signal<StickyCtrl>,
    resize_tracker: Rc<RefCell<ResizeTracker>>,
) -> impl IntoElement {
    let data_pane = pane.clone();
    terminal()
        .component_ref(&term_ref)
        .palette(Some(pendant_palette()))
        .send_composing(false)
        .read_only(move || !can_send_write(&live.control.get()))
        .on_data(move |data: &SharedString| on_term_data(live, &data_pane, sticky, data))
        .on_resize(move |ev: &TerminalEvent| on_term_resize(live, &pane, &resize_tracker, ev))
        .flex_1()
}

fn terminal_body(
    live: Live,
    pane: String,
    term_ref: ComponentRef<Terminal>,
    sticky: Signal<StickyCtrl>,
    resize_tracker: Rc<RefCell<ResizeTracker>>,
    sig: FeedSignals,
) -> impl IntoElement {
    view()
        .flex_1()
        .flex_col()
        .bg(rgb(theme::GRAPHITE))
        .child(control_header(live, pane.clone(), sticky))
        .child(refusal_banner(live))
        .child(interactive_term_surface(
            live,
            pane.clone(),
            term_ref,
            sticky,
            resize_tracker,
        ))
        .child(key_bar_row(live, pane.clone(), sticky, term_ref))
        .child(metrics_footer(live, pane, sig))
}

/// Opens a live terminal view for `pane_id` (strictly read-only until unlocked).
pub fn terminal_view(pane_id: &str) -> NavPage {
    let live = live();
    let term_ref: ComponentRef<Terminal> = component_ref();
    let sticky = signal(StickyCtrl::Off);
    let resize_tracker = Rc::new(RefCell::new(ResizeTracker::new()));
    let sig = FeedSignals {
        metrics: signal(MetricsSummary::default()),
        resyncs: signal(0u64),
        frames: signal(0u64),
        last_seq: signal(None::<u64>),
    };
    live.watch(pane_id);
    let cleanup_pane = pane_id.to_owned();
    cleanup(move || {
        if is_control_active(&live.control.get_untracked()) {
            control::detach_control(live, &cleanup_pane);
        }
        live.unwatch(&cleanup_pane);
    });
    wire_live_drain(live, pane_id.to_owned(), term_ref, sig);
    wire_focus_on_attach(live, term_ref, Rc::clone(&resize_tracker));
    nav_page()
        .title(pane_id.to_owned())
        .bg(rgb(theme::GRAPHITE))
        .child(terminal_body(
            live,
            pane_id.to_owned(),
            term_ref,
            sticky,
            resize_tracker,
            sig,
        ))
}

fn run_bench_replay(
    term_ref: ComponentRef<Terminal>,
    metrics: Signal<MetricsSummary>,
    done: Signal<bool>,
) {
    let mount_start = Instant::now();
    spawn(async move {
        let frames = generate_bench_frames(BENCH_FRAME_COUNT);
        let mut tracker = FrameMetrics::with_capacity(BENCH_FRAME_COUNT);
        let first_ms = mount_start.elapsed().as_millis();
        crate::net::live::trace(&format!("term-bench: first-frame-ms={first_ms}"));
        if let Some(api) = term_ref.api::<TerminalApi>() {
            replay_into_api(&api, &frames, &mut tracker);
        } else {
            crate::net::live::trace("term-bench: api-missing");
        }
        let summary = tracker.summary();
        crate::net::live::trace(&format_bench_line("ios-sim", &summary));
        metrics.set(summary);
        done.set(true);
    });
}

fn replay_into_api(api: &TerminalApi, frames: &[Vec<u8>], tracker: &mut FrameMetrics) {
    api.reset();
    for chunk in frames {
        let start = Instant::now();
        api.write_bytes(chunk);
        tracker.record(chunk.len(), elapsed_us(start));
    }
}

fn bench_footer(metrics: Signal<MetricsSummary>, done: Signal<bool>) -> impl IntoElement {
    view()
        .px_4()
        .py_2()
        .border_t(px(1.0))
        .border_color(rgb(theme::LINE))
        .bg(rgb(theme::SURFACE))
        .child(
            text(move || {
                if done.get() {
                    format_bench_line("sim", &metrics.get())
                } else {
                    "term-bench: running…".to_owned()
                }
            })
            .text_size(px(12.0))
            .text_color(rgb(theme::DIM)),
        )
}

/// Deterministic offline ANSI flood replay mode for §3f simulator benchmarks.
pub fn terminal_bench() -> NavPage {
    let term_ref: ComponentRef<Terminal> = component_ref();
    let metrics = signal(MetricsSummary::default());
    let done = signal(false);
    run_bench_replay(term_ref, metrics, done);
    nav_page()
        .title("Terminal Bench")
        .bg(rgb(theme::GRAPHITE))
        .child(
            view()
                .flex_1()
                .flex_col()
                .bg(rgb(theme::GRAPHITE))
                .child(term_surface_readonly(term_ref))
                .child(bench_footer(metrics, done)),
        )
}

fn replay_echo_sample(
    api: &TerminalApi,
    sticky: &mut StickyCtrl,
    tracker: &mut FrameMetrics,
    sample: &str,
) {
    let start = Instant::now();
    let bytes: Vec<u8> = encode_text_input(sticky, sample)
        .into_iter()
        .flatten()
        .collect();
    api.write_bytes(&bytes);
    api.write_bytes(b"\r\n");
    api.clear_input();
    tracker.record(bytes.len(), elapsed_us(start));
}

fn execute_echo_probe(api: &TerminalApi) -> String {
    api.reset();
    let mut tracker = FrameMetrics::with_capacity(20);
    let mut sticky = StickyCtrl::Off;
    echo_vectors()
        .into_iter()
        .for_each(|sample| replay_echo_sample(api, &mut sticky, &mut tracker, sample));
    evaluate_echo_output(&tracker.summary(), &api.text())
}

fn run_echo_probe(term_ref: ComponentRef<Terminal>, status: Signal<String>) {
    spawn(async move {
        let line = term_ref.api::<TerminalApi>().map_or_else(
            || "term-echo: api-missing".to_owned(),
            |api| execute_echo_probe(&api),
        );
        crate::net::live::trace(&line);
        status.set(line);
    });
}

fn echo_footer(status: Signal<String>) -> impl IntoElement {
    view()
        .px_4()
        .py_2()
        .border_t(px(1.0))
        .border_color(rgb(theme::LINE))
        .bg(rgb(theme::SURFACE))
        .child(
            text(move || status.get())
                .text_size(px(12.0))
                .text_color(rgb(theme::DIM)),
        )
}

/// Deterministic offline interactive echo + smart-quotes + IME smoke page (G4a).
pub fn terminal_echo() -> NavPage {
    let term_ref: ComponentRef<Terminal> = component_ref();
    let status = signal(String::from("term-echo: running…"));
    run_echo_probe(term_ref, status);
    nav_page()
        .title("Terminal Echo")
        .bg(rgb(theme::GRAPHITE))
        .child(
            view()
                .flex_1()
                .flex_col()
                .bg(rgb(theme::GRAPHITE))
                .child(
                    terminal()
                        .component_ref(&term_ref)
                        .palette(Some(pendant_palette()))
                        .send_composing(false)
                        .read_only(false)
                        .flex_1(),
                )
                .child(echo_footer(status)),
        )
}

fn metrics_footer(live: Live, pane: String, sig: FeedSignals) -> impl IntoElement {
    view()
        .px_4()
        .py_2()
        .flex_row()
        .items_center()
        .justify_between()
        .border_t(px(1.0))
        .border_color(rgb(theme::LINE))
        .bg(rgb(theme::SURFACE))
        .child(
            text(move || {
                format_metrics_footer(
                    sig.frames.get(),
                    sig.last_seq.get(),
                    &sig.metrics.get(),
                    sig.resyncs.get(),
                )
            })
            .text_size(px(12.0))
            .text_color(rgb(theme::DIM)),
        )
        .child(resync_button(live, pane, sig.resyncs))
}

fn resync_button(live: Live, pane: String, resyncs: Signal<u64>) -> impl IntoElement {
    view()
        .px_3()
        .py_1()
        .rounded(px(6.0))
        .bg(rgb(theme::TEAL))
        .test_id("terminal-resync")
        .on_press(move || {
            live.resync(&pane);
            resyncs.update(|n| *n = n.saturating_add(1));
        })
        .child(
            text("Resync")
                .text_size(px(12.0))
                .text_color(rgb(theme::TEXT)),
        )
}
