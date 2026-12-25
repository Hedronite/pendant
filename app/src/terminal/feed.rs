//! Pure terminal frame decoding, bounded backpressure queue, and latency stats.

use std::collections::VecDeque;
use std::fmt;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;

use crate::net::ws;

/// Maximum decoded byte size accepted for a single terminal frame (`1 MiB`).
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;
/// Maximum base64 character length that can decode to [`MAX_FRAME_BYTES`].
pub const MAX_BASE64_BYTES: usize = MAX_FRAME_BYTES.div_ceil(3) * 4;
/// Maximum number of queued chunks retained per watched pane.
pub const MAX_QUEUED_CHUNKS: usize = 256;
/// Maximum total decoded bytes retained per watched pane (`4 MiB`).
pub const MAX_QUEUED_BYTES: usize = 4 * 1024 * 1024;
/// Maximum latency samples retained in [`FrameMetrics`].
pub const MAX_SAMPLES: usize = 4096;

/// Errors returned when decoding an incoming [`ws::Frame`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecodeError {
    /// The encoded or decoded frame exceeded its named byte cap.
    TooLarge {
        /// Actual byte length seen.
        len: usize,
        /// Configured ceiling.
        max: usize,
    },
    /// The frame payload was not valid standard base64.
    InvalidBase64(String),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { len, max } => {
                write!(f, "terminal frame size {len} exceeds cap {max}")
            }
            Self::InvalidBase64(msg) => write!(f, "invalid base64 terminal frame: {msg}"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// How an applied [`TerminalChunk`] updates the terminal emulator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ChunkKind {
    /// Full snapshot: reset emulator state, then write `bytes`.
    Reset,
    /// Incremental ANSI delta: append `bytes`.
    Delta,
    /// Initial scrollback text sent when a watch begins.
    Scrollback,
}

/// One decoded chunk ready to be applied to `TerminalApi`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct TerminalChunk {
    /// Whether to reset or append.
    pub kind: ChunkKind,
    /// Bridge sequence number (`0` for scrollback).
    pub seq: u64,
    /// Raw terminal bytes (may split UTF-8 or escape sequences across deltas).
    pub bytes: Vec<u8>,
}

/// Decodes one [`ws::Frame`] from standard base64 while enforcing [`MAX_FRAME_BYTES`].
///
/// # Errors
///
/// Returns [`DecodeError::TooLarge`] when the encoded or decoded length exceeds
/// the cap, or [`DecodeError::InvalidBase64`] when `frame.bytes` is invalid.
pub fn decode_frame(frame: &ws::Frame) -> Result<TerminalChunk, DecodeError> {
    let encoded_len = frame.bytes.len();
    if encoded_len > MAX_BASE64_BYTES {
        return Err(DecodeError::TooLarge {
            len: encoded_len,
            max: MAX_BASE64_BYTES,
        });
    }
    let bytes = STANDARD
        .decode(frame.bytes.as_bytes())
        .map_err(|err| DecodeError::InvalidBase64(err.to_string()))?;
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(DecodeError::TooLarge {
            len: bytes.len(),
            max: MAX_FRAME_BYTES,
        });
    }
    let kind = if frame.full {
        ChunkKind::Reset
    } else {
        ChunkKind::Delta
    };
    Ok(TerminalChunk {
        kind,
        seq: frame.seq,
        bytes,
    })
}

/// Bounded FIFO buffer for decoded chunks belonging to one watched pane.
///
/// On overflow it drops stale chunks (incremental frames first when full) and
/// sets `needs_resync` so the caller asks the bridge for one fresh full frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkQueue {
    chunks: VecDeque<TerminalChunk>,
    queued_bytes: usize,
    max_chunks: usize,
    max_bytes: usize,
    last_seq: Option<u64>,
    frames: u64,
    dropped: u64,
    gap_resyncs: u64,
    needs_resync: bool,
    total_bytes: u64,
}

impl Default for ChunkQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl ChunkQueue {
    /// Creates a queue with [`MAX_QUEUED_CHUNKS`] and [`MAX_QUEUED_BYTES`].
    pub fn new() -> Self {
        Self::with_limits(MAX_QUEUED_CHUNKS, MAX_QUEUED_BYTES)
    }

    /// Creates a queue with explicit chunk and byte ceilings.
    pub fn with_limits(max_chunks: usize, max_bytes: usize) -> Self {
        Self {
            chunks: VecDeque::new(),
            queued_bytes: 0,
            max_chunks: max_chunks.max(1),
            max_bytes: max_bytes.max(1),
            last_seq: None,
            frames: 0,
            dropped: 0,
            gap_resyncs: 0,
            needs_resync: false,
            total_bytes: 0,
        }
    }

    /// Decodes and enqueues `frame`, tracking sequence gaps and backpressure.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError`] when `frame` fails base64 or size validation.
    pub fn push_frame(&mut self, frame: &ws::Frame) -> Result<(), DecodeError> {
        let chunk = decode_frame(frame)?;
        self.note_seq(chunk.seq, chunk.kind);
        self.enqueue(chunk);
        Ok(())
    }

    /// Enqueues initial scrollback text ahead of incremental deltas.
    pub fn push_scrollback(&mut self, text: &str) {
        let bytes = text.as_bytes().to_vec();
        self.enqueue(TerminalChunk {
            kind: ChunkKind::Scrollback,
            seq: 0,
            bytes,
        });
    }

    /// Removes and returns all currently buffered chunks in FIFO order.
    pub fn drain(&mut self) -> Vec<TerminalChunk> {
        self.queued_bytes = 0;
        self.chunks.drain(..).collect()
    }

    /// Returns whether a resync is currently pending without clearing it.
    pub fn needs_resync(&self) -> bool {
        self.needs_resync
    }

    /// Clears and returns whether a resync should be requested from the bridge.
    pub fn take_resync(&mut self) -> bool {
        let needed = self.needs_resync;
        self.needs_resync = false;
        needed
    }

    /// Number of buffered chunks awaiting apply.
    pub fn len(&self) -> usize {
        self.chunks.len()
    }

    /// Whether no chunks are buffered.
    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    /// Total decoded bytes currently buffered.
    pub fn queued_bytes(&self) -> usize {
        self.queued_bytes
    }

    /// Cumulative decoded bytes accepted into the queue.
    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    /// Total frames observed via [`Self::push_frame`].
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Total chunks dropped due to queue backpressure.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Number of sequence gaps detected on incremental frames.
    pub fn gap_resyncs(&self) -> u64 {
        self.gap_resyncs
    }

    /// Highest sequence number observed.
    pub fn last_seq(&self) -> Option<u64> {
        self.last_seq
    }

    fn note_seq(&mut self, seq: u64, kind: ChunkKind) {
        if let Some(prev) = self.last_seq {
            if kind == ChunkKind::Delta && seq > prev.saturating_add(1) {
                self.gap_resyncs = self.gap_resyncs.saturating_add(1);
                self.needs_resync = true;
            }
        }
        self.last_seq = Some(self.last_seq.map_or(seq, |prev| prev.max(seq)));
        self.frames = self.frames.saturating_add(1);
    }

    fn clear_for_reset(&mut self) {
        self.dropped = self.dropped.saturating_add(self.chunks.len() as u64);
        self.chunks.clear();
        self.queued_bytes = 0;
    }

    fn evict_for(&mut self, incoming: usize) {
        while self.chunks.len() >= self.max_chunks
            || (self.queued_bytes.saturating_add(incoming) > self.max_bytes
                && !self.chunks.is_empty())
        {
            let Some(evicted) = self.chunks.pop_front() else {
                break;
            };
            self.queued_bytes = self.queued_bytes.saturating_sub(evicted.bytes.len());
            self.dropped = self.dropped.saturating_add(1);
            self.needs_resync = true;
        }
    }

    fn enqueue(&mut self, chunk: TerminalChunk) {
        let chunk_len = chunk.bytes.len();
        if chunk.kind == ChunkKind::Reset {
            self.clear_for_reset();
        }
        self.evict_for(chunk_len);
        if chunk_len > self.max_bytes {
            self.dropped = self.dropped.saturating_add(1);
            self.needs_resync = true;
            return;
        }
        self.queued_bytes = self.queued_bytes.saturating_add(chunk_len);
        self.total_bytes = self.total_bytes.saturating_add(chunk_len as u64);
        self.chunks.push_back(chunk);
    }
}

/// Snapshot of terminal apply latency and throughput.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
#[non_exhaustive]
pub struct MetricsSummary {
    /// Total frames recorded.
    pub n: usize,
    /// Median apply time in microseconds.
    pub p50_us: u64,
    /// 95th percentile apply time in microseconds.
    pub p95_us: u64,
    /// Total bytes applied.
    pub total_bytes: u64,
    /// Throughput in MiB/s across cumulative recorded apply duration.
    pub throughput_mb_s: f64,
}

/// Bounded ring of per-frame apply timings in microseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameMetrics {
    samples_us: VecDeque<u64>,
    max_samples: usize,
    count: usize,
    total_bytes: u64,
    total_us: u64,
}

impl Default for FrameMetrics {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameMetrics {
    /// Creates a tracker retaining up to [`MAX_SAMPLES`] durations.
    pub fn new() -> Self {
        Self::with_capacity(MAX_SAMPLES)
    }

    /// Creates a tracker retaining up to `max_samples` durations.
    pub fn with_capacity(max_samples: usize) -> Self {
        Self {
            samples_us: VecDeque::new(),
            max_samples: max_samples.max(1),
            count: 0,
            total_bytes: 0,
            total_us: 0,
        }
    }

    /// Records one applied chunk of `bytes` taking `duration_us` microseconds.
    pub fn record(&mut self, bytes: usize, duration_us: u64) {
        if self.samples_us.len() >= self.max_samples {
            let _ = self.samples_us.pop_front();
        }
        self.samples_us.push_back(duration_us);
        self.count = self.count.saturating_add(1);
        self.total_bytes = self.total_bytes.saturating_add(bytes as u64);
        self.total_us = self.total_us.saturating_add(duration_us);
    }

    /// Computes median, p95, and throughput over the recorded timings.
    pub fn summary(&self) -> MetricsSummary {
        if self.samples_us.is_empty() {
            return MetricsSummary::default();
        }
        let mut sorted: Vec<u64> = self.samples_us.iter().copied().collect();
        sorted.sort_unstable();
        let p50_us = percentile(&sorted, 50);
        let p95_us = percentile(&sorted, 95);
        let throughput_mb_s = if self.total_us == 0 {
            0.0
        } else {
            let mib = self.total_bytes as f64 / (1024.0 * 1024.0);
            let secs = self.total_us as f64 / 1_000_000.0;
            mib / secs
        };
        MetricsSummary {
            n: self.count,
            p50_us,
            p95_us,
            total_bytes: self.total_bytes,
            throughput_mb_s,
        }
    }
}

fn percentile(sorted: &[u64], pct: usize) -> u64 {
    let last = sorted.len().saturating_sub(1);
    let idx = last.saturating_mul(pct) / 100;
    sorted.get(idx).copied().unwrap_or(0)
}

/// Formats the compact footer line rendered below the terminal view.
pub fn format_metrics_footer(
    frames: u64,
    last_seq: Option<u64>,
    metrics: &MetricsSummary,
    resyncs: u64,
) -> String {
    let seq = last_seq.map_or_else(|| "-".to_owned(), |s| s.to_string());
    format!(
        "frames {frames} · seq {seq} · p50/p95 {}/{} µs · resyncs {resyncs}",
        metrics.p50_us, metrics.p95_us
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_frame(seq: u64, kind: ChunkKind, raw: &[u8]) -> ws::Frame {
        ws::Frame {
            v: ws::VERSION,
            pane: "w1:p1".to_owned(),
            full: kind == ChunkKind::Reset,
            seq,
            bytes: STANDARD.encode(raw),
            width: 80,
            height: 24,
        }
    }

    #[test]
    fn decode_frame_handles_delta_and_reset() {
        let delta = mk_frame(2, ChunkKind::Delta, b"\x1b[32mhi\x1b[0m");
        assert_eq!(
            decode_frame(&delta),
            Ok(TerminalChunk {
                kind: ChunkKind::Delta,
                seq: 2,
                bytes: b"\x1b[32mhi\x1b[0m".to_vec(),
            })
        );

        let full = mk_frame(3, ChunkKind::Reset, b"reset");
        assert_eq!(
            decode_frame(&full),
            Ok(TerminalChunk {
                kind: ChunkKind::Reset,
                seq: 3,
                bytes: b"reset".to_vec(),
            })
        );
    }

    #[test]
    fn decode_frame_rejects_bad_base64_and_oversize() {
        let bad = ws::Frame {
            bytes: "!!!not-base64!!!".to_owned(),
            ..mk_frame(1, ChunkKind::Delta, b"")
        };
        let bad_err = decode_frame(&bad).err();
        assert!(matches!(bad_err, Some(DecodeError::InvalidBase64(_))));
        assert!(bad_err
            .map(|e| e.to_string().starts_with("invalid base64 terminal frame: "))
            .unwrap_or(false));

        let huge_encoded = ws::Frame {
            bytes: "A".repeat(MAX_BASE64_BYTES + 4),
            ..mk_frame(1, ChunkKind::Delta, b"")
        };
        let huge_err = decode_frame(&huge_encoded).err();
        assert_eq!(
            huge_err.as_ref(),
            Some(&DecodeError::TooLarge {
                len: MAX_BASE64_BYTES + 4,
                max: MAX_BASE64_BYTES
            })
        );
        assert_eq!(
            huge_err.map(|e| e.to_string()),
            Some(format!(
                "terminal frame size {} exceeds cap {}",
                MAX_BASE64_BYTES + 4,
                MAX_BASE64_BYTES
            ))
        );

        let exact_raw_ok = mk_frame(1, ChunkKind::Delta, &vec![b'x'; MAX_FRAME_BYTES]);
        assert_eq!(
            decode_frame(&exact_raw_ok).map(|c| c.bytes.len()),
            Ok(MAX_FRAME_BYTES)
        );
        let exact_raw_over = mk_frame(1, ChunkKind::Delta, &vec![b'x'; MAX_FRAME_BYTES + 1]);
        assert!(matches!(
            decode_frame(&exact_raw_over),
            Err(DecodeError::TooLarge { .. })
        ));
    }

    #[test]
    fn queue_tracks_gaps_overflow_reset_and_scrollback() {
        let mut q = ChunkQueue::with_limits(2, 10);
        assert_eq!(q.max_chunks, 2);
        assert_eq!(q.max_bytes, 10);
        assert!(q.is_empty());
        assert_eq!(q.last_seq(), None);
        assert_eq!(q.gap_resyncs(), 0);
        assert!(!q.take_resync());

        q.push_scrollback("hi");
        assert!(!q.is_empty());
        assert_eq!(q.len(), 1);
        assert_eq!(q.queued_bytes(), 2);

        assert_eq!(q.push_frame(&mk_frame(1, ChunkKind::Delta, b"abc")), Ok(()));
        assert_eq!(q.last_seq(), Some(1));
        assert_eq!(q.frames(), 1);
        assert_eq!(q.gap_resyncs(), 0);
        assert!(!q.take_resync());

        // Pushing a third chunk evicts scrollback and requests resync.
        assert_eq!(q.push_frame(&mk_frame(2, ChunkKind::Delta, b"def")), Ok(()));
        assert_eq!(q.dropped(), 1);
        assert!(q.needs_resync());
        assert!(q.take_resync());
        assert!(!q.needs_resync());
        assert!(!q.take_resync());

        // Sequence gap on incremental delta sets gap_resyncs and needs_resync.
        assert_eq!(q.push_frame(&mk_frame(5, ChunkKind::Delta, b"gap")), Ok(()));
        assert_eq!(q.gap_resyncs(), 1);
        assert!(q.take_resync());

        // Full reset clears stale queued chunks first.
        assert_eq!(
            q.push_frame(&mk_frame(6, ChunkKind::Reset, b"full")),
            Ok(())
        );
        let drained = q.drain();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained.first().map(|c| c.kind), Some(ChunkKind::Reset));
        assert!(q.is_empty());
        assert_eq!(q.queued_bytes(), 0);
        assert!(q.total_bytes() >= 4);

        assert_eq!(ChunkQueue::default().max_chunks, MAX_QUEUED_CHUNKS);
    }

    #[test]
    fn metrics_compute_percentiles_throughput_and_footer() {
        let mut m = FrameMetrics::with_capacity(4);
        assert_eq!(m.max_samples, 4);
        assert_eq!(m.summary(), MetricsSummary::default());

        m.record(1024 * 1024, 0);
        assert_eq!(m.summary().throughput_mb_s, 0.0);

        let mut m2 = FrameMetrics::with_capacity(10);
        for d in [10, 20, 30, 40, 50, 60, 70, 80, 90, 100] {
            m2.record(1024 * 1024, d * 1000);
        }
        let s = m2.summary();
        assert_eq!(s.n, 10);
        assert_eq!(s.p50_us, 50_000);
        assert_eq!(s.p95_us, 90_000);
        assert_eq!(s.total_bytes, 10 * 1024 * 1024);
        assert!(s.throughput_mb_s > 18.0 && s.throughput_mb_s < 19.0);

        let footer = format_metrics_footer(12, Some(99), &s, 2);
        assert_eq!(
            footer,
            "frames 12 · seq 99 · p50/p95 50000/90000 µs · resyncs 2"
        );
        assert!(format_metrics_footer(0, None, &MetricsSummary::default(), 0).contains("seq -"));
        assert_eq!(FrameMetrics::default().max_samples, MAX_SAMPLES);
    }

    #[test]
    fn queue_byte_bounds_and_out_of_order_seq() {
        let mut q_bytes = ChunkQueue::with_limits(4, 6);
        assert_eq!(
            q_bytes.push_frame(&mk_frame(1, ChunkKind::Delta, b"abc")),
            Ok(())
        );
        assert_eq!(
            q_bytes.push_frame(&mk_frame(2, ChunkKind::Delta, b"def")),
            Ok(())
        );
        assert_eq!(q_bytes.len(), 2);
        assert_eq!(q_bytes.dropped(), 0);
        assert!(!q_bytes.take_resync());
        assert_eq!(
            q_bytes.push_frame(&mk_frame(3, ChunkKind::Delta, b"g")),
            Ok(())
        );
        assert_eq!(q_bytes.dropped(), 1);
        assert!(q_bytes.take_resync());
        assert_eq!(
            q_bytes.push_frame(&mk_frame(2, ChunkKind::Delta, b"h")),
            Ok(())
        );
        assert_eq!(q_bytes.gap_resyncs(), 0);
        assert_eq!(q_bytes.last_seq(), Some(3));
    }

    #[test]
    fn constants_match_documented_caps() {
        assert_eq!(MAX_FRAME_BYTES, 1_048_576);
        assert_eq!(MAX_BASE64_BYTES, 1_398_104);
        assert_eq!(MAX_QUEUED_BYTES, 4_194_304);
    }

    #[test]
    fn queue_single_chunk_exact_and_over_max_bytes() {
        let mut q = ChunkQueue::with_limits(2, 10);
        assert_eq!(
            q.push_frame(&mk_frame(7, ChunkKind::Delta, b"0123456789")),
            Ok(())
        );
        assert_eq!(q.len(), 1);
        assert!(!q.take_resync());
        assert_eq!(
            q.push_frame(&mk_frame(8, ChunkKind::Delta, b"0123456789abcdef")),
            Ok(())
        );
        assert!(q.is_empty());
        assert!(q.take_resync());
    }
}
