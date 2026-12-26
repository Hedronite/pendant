//! Native terminal view over `nsh_base::Terminal` (Pack 6 interactive, locked
//! by default).
//!
//! Pure decoding, backpressure queuing, metrics, palette, input encoding,
//! key-bar specs, and synthetic flood generation live in [`feed`], [`palette`],
//! [`input`], [`keybar_model`], and [`bench`] so host unit tests verify every
//! contract independently of the UI shell.

pub mod bench;
pub mod feed;
pub mod input;
pub mod keybar;
pub mod keybar_model;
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
pub use input::{
    chunk_input_bytes, encode_key_bar, encode_text_input, normalize_smart_punctuation,
    KeyBarAction, KeyBarOutput, ResizeTracker, ScrollDir, StickyCtrl, DEFAULT_SCROLL_LINES,
    MAX_RESIZE_COLS, MAX_RESIZE_ROWS, MAX_WS_INPUT_BYTES,
};
pub use keybar_model::{
    control_status_label, echo_vectors, format_control_banner, format_echo_line, is_control_active,
    key_bar_specs, u32_to_u16_sat, KeyBarKind, KeyBarSpec,
};
pub use palette::{pendant_palette, rgb_hsla, ANSI_16};
pub use view::{open_terminal_page, terminal_bench, terminal_echo, terminal_view};
