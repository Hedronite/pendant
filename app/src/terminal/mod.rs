//! Native terminal view over `nsh_base::Terminal` (Pack 2b, read-only).
//!
//! Pure decoding, backpressure queuing, metrics, palette, and synthetic flood
//! generation live in [`feed`], [`palette`], and [`bench`] so host unit tests
//! verify every contract independently of the UI shell.

pub mod bench;
pub mod feed;
pub mod palette;
pub mod view;

pub use bench::{
    format_bench_line, generate_bench_frames, run_host_bench, synthetic_frame, BENCH_FRAME_COUNT,
};
pub use feed::{
    decode_frame, format_metrics_footer, ChunkKind, ChunkQueue, DecodeError, FrameMetrics,
    MetricsSummary, TerminalChunk, MAX_BASE64_BYTES, MAX_FRAME_BYTES, MAX_QUEUED_BYTES,
    MAX_QUEUED_CHUNKS, MAX_SAMPLES,
};
pub use palette::{pendant_palette, rgb_hsla, ANSI_16};
pub use view::{terminal_bench, terminal_view};
