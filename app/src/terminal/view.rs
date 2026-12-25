//! Native `nsh_base::Terminal` pages (read-only for Pack 2b).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use nsh_base::{nav_page, terminal, Terminal, TerminalApi};
use nsh_core::prelude::*;

use crate::net::live::{live, Live};
use crate::terminal::bench::{
    elapsed_us, format_bench_line, generate_bench_frames, BENCH_FRAME_COUNT,
};
use crate::terminal::feed::{format_metrics_footer, ChunkKind, FrameMetrics, MetricsSummary};
use crate::terminal::palette::pendant_palette;
use crate::theme;

#[derive(Clone, Copy)]
struct FeedSignals {
    metrics: Signal<MetricsSummary>,
    resyncs: Signal<u64>,
    frames: Signal<u64>,
    last_seq: Signal<Option<u64>>,
}

fn wire_live_drain(
    live: Live,
    pane_id: String,
    term_ref: ComponentRef<Terminal>,
    sig: FeedSignals,
) {
    let stats_state = Rc::new(RefCell::new(FrameMetrics::new()));
    effect(move || {
        drain_once(live, &pane_id, term_ref, &stats_state, sig);
    });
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
        .with(|panes| panes.get(pane_id).map(|p| p.seq.frames));
    let (chunks, needs_resync, seq_last, frames) = live.drain_chunks(pane_id);
    maybe_resync(live, pane_id, needs_resync, sig.resyncs);
    sig.frames.set(frames);
    sig.last_seq.set(seq_last);
    maybe_apply_chunks(term_ref, stats_state, sig.metrics, chunks);
}

fn maybe_resync(live: Live, pane_id: &str, needs_resync: bool, resyncs: Signal<u64>) {
    if needs_resync {
        live.resync(pane_id);
        resyncs.update(|n| *n = n.saturating_add(1));
    }
}

fn maybe_apply_chunks(
    term_ref: ComponentRef<Terminal>,
    stats_state: &Rc<RefCell<FrameMetrics>>,
    metrics: Signal<MetricsSummary>,
    chunks: Vec<crate::terminal::TerminalChunk>,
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
    chunks: Vec<crate::terminal::TerminalChunk>,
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

fn term_surface(term_ref: ComponentRef<Terminal>) -> impl IntoElement {
    terminal()
        .component_ref(&term_ref)
        .palette(Some(pendant_palette()))
        .read_only(true)
        .flex_1()
}

/// Opens a live read-only terminal view for `pane_id`.
pub fn terminal_view(pane_id: &str) -> NavPage {
    let live = live();
    let term_ref: ComponentRef<Terminal> = component_ref();
    let sig = FeedSignals {
        metrics: signal(MetricsSummary::default()),
        resyncs: signal(0u64),
        frames: signal(0u64),
        last_seq: signal(None::<u64>),
    };
    live.watch(pane_id);
    let cleanup_pane = pane_id.to_owned();
    cleanup(move || live.unwatch(&cleanup_pane));
    wire_live_drain(live, pane_id.to_owned(), term_ref, sig);
    let resync_pane = pane_id.to_owned();
    nav_page()
        .title(pane_id.to_owned())
        .bg(rgb(theme::GRAPHITE))
        .child(
            view()
                .flex_1()
                .flex_col()
                .bg(rgb(theme::GRAPHITE))
                .child(term_surface(term_ref))
                .child(metrics_footer(live, resync_pane, sig)),
        )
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
                .child(term_surface(term_ref))
                .child(bench_footer(metrics, done)),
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
