//! Synthetic ANSI flood generator and host `VtEmulator` benchmark (Pack 2b §3f).
//!
//! All data is synthetic (zero live session content).

use std::time::Instant;

use nsh_base::{TerminalEmulator, TerminalSize, VtEmulator};

use crate::terminal::feed::{FrameMetrics, MetricsSummary};

/// Default synthetic frame count for §3f flood measurements (`>= 1000`).
pub const BENCH_FRAME_COUNT: usize = 1200;

/// Converts a `Duration` microsecond count to `u64`, saturating on overflow.
pub fn elapsed_us(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX)
}

/// Builds one synthetic `observe`-shaped ANSI chunk exercising flood text,
/// SGR colors, cursor positioning, and UTF-8 box drawing.
pub fn synthetic_frame(index: usize) -> Vec<u8> {
    let fg = 31 + (index % 6);
    let row = 1 + (index % 24);
    match index % 4 {
        0 => format!("\x1b[{row};1H\x1b[{fg}m[frame {index:04}] yes yes yes yes yes yes yes\x1b[0m\r\n")
            .into_bytes(),
        1 => format!("\x1b[1;{fg}m┌──────────────────────────────┐\x1b[0m\r\n│ status={index:04} ok=true        │\r\n└──────────────────────────────┘\r\n")
            .into_bytes(),
        2 => format!(
            "\x1b[38;2;{};{};{}mtruecolor chunk #{index:04} — payload\x1b[0m\r\n",
            (index * 7) % 256,
            (index * 13) % 256,
            (index * 29) % 256
        )
        .into_bytes(),
        _ => format!("output line {index:04}: abcdefghijklmnopqrstuvwxyz 0123456789\r\n")
            .into_bytes(),
    }
}

/// Generates `count` deterministic synthetic ANSI frames.
pub fn generate_bench_frames(count: usize) -> Vec<Vec<u8>> {
    (0..count).map(synthetic_frame).collect()
}

/// Feeds `count` synthetic ANSI frames through `nsh_base::VtEmulator` on host
/// and returns measured apply latency and throughput.
pub fn run_host_bench(count: usize) -> MetricsSummary {
    let frames = generate_bench_frames(count);
    let mut emulator = VtEmulator::new(TerminalSize::new(80, 24), 1000);
    let mut metrics = FrameMetrics::with_capacity(count.max(1));
    for chunk in &frames {
        let start = Instant::now();
        emulator.feed(chunk);
        metrics.record(chunk.len(), elapsed_us(start));
    }
    metrics.summary()
}

/// Formats one machine-readable §3f benchmark log line.
pub fn format_bench_line(label: &str, m: &MetricsSummary) -> String {
    format!(
        "term-bench: label={label} n={} p50_us={} p95_us={} total_bytes={} throughput_mb_s={:.2}",
        m.n, m.p50_us, m.p95_us, m.total_bytes, m.throughput_mb_s
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generator_covers_all_variants_and_host_bench_runs_cleanly() {
        let frames = generate_bench_frames(4);
        assert_eq!(frames.len(), 4);
        assert!(frames
            .first()
            .and_then(|f| std::str::from_utf8(f).ok())
            .is_some_and(|s| s.starts_with("\x1b[1;1H\x1b[31m") && s.contains("yes ")));
        assert!(frames
            .get(1)
            .and_then(|f| std::str::from_utf8(f).ok())
            .is_some_and(|s| s.starts_with("\x1b[1;32m") && s.contains('┌')));
        assert!(frames
            .get(2)
            .and_then(|f| std::str::from_utf8(f).ok())
            .is_some_and(|s| s.starts_with("\x1b[38;2;14;26;58m")));
        assert!(frames
            .get(3)
            .and_then(|f| std::str::from_utf8(f).ok())
            .is_some_and(|s| s.contains("output line")));
        let f4 = String::from_utf8(synthetic_frame(4)).unwrap_or_default();
        assert!(f4.starts_with("\x1b[5;1H\x1b[35m"));
        let f12 = String::from_utf8(synthetic_frame(12)).unwrap_or_default();
        assert!(f12.starts_with("\x1b[13;1H\x1b[31m"));
        let f24 = String::from_utf8(synthetic_frame(24)).unwrap_or_default();
        assert!(f24.starts_with("\x1b[1;1H\x1b[31m"));

        let t0 = Instant::now();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let dt = elapsed_us(t0);
        assert!(
            dt >= 1_000,
            "elapsed_us should measure real ms sleep, got {dt}"
        );

        let summary = run_host_bench(BENCH_FRAME_COUNT);
        assert_eq!(summary.n, BENCH_FRAME_COUNT);
        assert!(summary.total_bytes > 50_000);
        let line = format_bench_line("host-vt", &summary);
        assert!(line.starts_with("term-bench: label=host-vt n=1200 "));
    }
}
