//! Native `nsh_base::Terminal` pages (read-only for Pack 2b).

use std::time::Instant;

use nsh_base::{nav_page, terminal, Terminal, TerminalApi};
use nsh_core::prelude::*;

use crate::net::live::{live, Live};
use crate::terminal::bench::{format_bench_line, generate_bench_frames, BENCH_FRAME_COUNT};
use crate::terminal::feed::{format_metrics_footer, ChunkKind, FrameMetrics, MetricsSummary};
use crate::terminal::palette::pendant_palette;
use crate::{theme, Nav};

/// Opens a live read-only terminal view for `pane_id`.
pub fn terminal_view(_nav: Nav, pane_id: String) -> NavPage {
    let live = live();
    let term_ref: ComponentRef<Terminal> = component_ref();
    let metrics = signal(MetricsSummary::default());
    let stats_state = std::rc::Rc::new(std::cell::RefCell::new(FrameMetrics::new()));
    let resync_count = signal(0u64);
    let frames_seen = signal(0u64);
    let last_seq = signal(None::<u64>);

    let watch_pane = pane_id.clone();
    live.watch(&watch_pane);
    let cleanup_pane = pane_id.clone();
    cleanup(move || live.unwatch(&cleanup_pane));

    let drain_pane = pane_id.clone();
    effect(move || {
        let _tick = live
            .panes
            .with(|panes| panes.get(&drain_pane).map(|p| p.seq.frames));
        let (chunks, needs_resync, seq_last, frames) = live.drain_chunks(&drain_pane);
        if needs_resync {
            live.resync(&drain_pane);
            resync_count.update(|n| *n = n.saturating_add(1));
        }
        frames_seen.set(frames);
        last_seq.set(seq_last);
        if chunks.is_empty() {
            return;
        }
        if let Some(api) = term_ref.api::<TerminalApi>() {
            let mut tracker = stats_state.borrow_mut();
            for chunk in chunks {
                let start = Instant::now();
                if chunk.kind == ChunkKind::Reset {
                    api.reset();
                }
                api.write_bytes(&chunk.bytes);
                tracker.record(chunk.bytes.len(), start.elapsed().as_micros() as u64);
            }
            metrics.set(tracker.summary());
        }
    });

    let resync_pane = pane_id.clone();
    let header_title = pane_id.clone();
    nav_page()
        .title(header_title)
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
                        .read_only(true)
                        .flex_1(),
                )
                .child(metrics_footer(
                    live,
                    resync_pane,
                    frames_seen,
                    last_seq,
                    metrics,
                    resync_count,
                )),
        )
}

/// Deterministic offline ANSI flood replay mode for §3f simulator benchmarks.
pub fn terminal_bench(_nav: Nav) -> NavPage {
    let term_ref: ComponentRef<Terminal> = component_ref();
    let metrics = signal(MetricsSummary::default());
    let done = signal(false);

    let mount_start = Instant::now();
    spawn(async move {
        let frames = generate_bench_frames(BENCH_FRAME_COUNT);
        let mut tracker = FrameMetrics::with_capacity(BENCH_FRAME_COUNT);
        let first_frame_ms = mount_start.elapsed().as_millis();
        crate::net::live::trace(&format!("term-bench: first-frame-ms={first_frame_ms}"));
        if let Some(api) = term_ref.api::<TerminalApi>() {
            api.reset();
            for chunk in &frames {
                let start = Instant::now();
                api.write_bytes(chunk);
                tracker.record(chunk.len(), start.elapsed().as_micros() as u64);
            }
        }
        let summary = tracker.summary();
        crate::net::live::trace(&format_bench_line("ios-sim", &summary));
        metrics.set(summary);
        done.set(true);
    });

    nav_page()
        .title("Terminal Bench")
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
                        .read_only(true)
                        .flex_1(),
                )
                .child(
                    view()
                        .px_4()
                        .py_2()
                        .border_t(px(1.0))
                        .border_color(rgb(theme::LINE))
                        .bg(rgb(theme::SURFACE))
                        .child(
                            text(move || {
                                let m = metrics.get();
                                if done.get() {
                                    format_bench_line("sim", &m)
                                } else {
                                    "term-bench: running…".to_owned()
                                }
                            })
                            .text_size(px(12.0))
                            .text_color(rgb(theme::DIM)),
                        ),
                ),
        )
}

fn metrics_footer(
    live: Live,
    pane: String,
    frames: Signal<u64>,
    last_seq: Signal<Option<u64>>,
    metrics: Signal<MetricsSummary>,
    resyncs: Signal<u64>,
) -> impl IntoElement {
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
                format_metrics_footer(frames.get(), last_seq.get(), &metrics.get(), resyncs.get())
            })
            .text_size(px(12.0))
            .text_color(rgb(theme::DIM)),
        )
        .child(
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
                ),
        )
}
