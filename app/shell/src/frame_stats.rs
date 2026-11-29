// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Frame-pacing statistics for the live render paths (milestone 1c).
//!
//! [`FramePacing`] records the interval between successive frames and
//! [`Durations`] records a per-frame cost; both drain into percentile
//! summaries that the native stage output logs every few seconds. The
//! webview preview (`render_gpu_frame`) logs the same summaries when
//! `CHROMA_FRAME_STATS=1` is set, so the two paths can be compared from
//! the same terminal.
//!
//! These are software timings: they stop where the frame is handed to the
//! compositor (`present`, or the IPC reply). They are not glass-to-glass
//! latency.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// p50 / p99 / max of a set of millisecond samples.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Summary {
    /// Number of samples.
    pub count: usize,
    /// Median, in ms.
    pub p50: f64,
    /// 99th percentile (nearest rank), in ms.
    pub p99: f64,
    /// Largest sample, in ms.
    pub max: f64,
}

impl std::fmt::Display for Summary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "p50 {:.2} / p99 {:.2} / max {:.2} ms",
            self.p50, self.p99, self.max
        )
    }
}

/// Millisecond samples drained into a [`Summary`].
#[derive(Debug, Default)]
pub struct Durations {
    samples_ms: Vec<f64>,
}

impl Durations {
    /// Record one sample.
    pub fn push(&mut self, d: Duration) {
        self.samples_ms.push(d.as_secs_f64() * 1000.0);
    }

    /// Summarise and clear; `None` when no sample was recorded.
    pub fn drain(&mut self) -> Option<Summary> {
        let mut s = std::mem::take(&mut self.samples_ms);
        if s.is_empty() {
            return None;
        }
        s.sort_by(f64::total_cmp);
        // Nearest-rank percentile: the smallest sample with at least p% of
        // the samples at or below it.
        let rank = |p: f64| {
            let idx = ((p * s.len() as f64).ceil() as usize).clamp(1, s.len()) - 1;
            s[idx]
        };
        Some(Summary {
            count: s.len(),
            p50: rank(0.50),
            p99: rank(0.99),
            max: s[s.len() - 1],
        })
    }
}

/// Interval between successive [`FramePacing::mark`] calls.
#[derive(Debug, Default)]
pub struct FramePacing {
    last: Option<Instant>,
    intervals: Durations,
}

impl FramePacing {
    /// Mark a frame at `now`.
    pub fn mark(&mut self, now: Instant) {
        if let Some(last) = self.last {
            self.intervals.push(now.saturating_duration_since(last));
        }
        self.last = Some(now);
    }

    /// Summarise and clear the intervals seen so far (the last mark is
    /// kept so the next window's first interval is still measured).
    pub fn drain(&mut self) -> Option<Summary> {
        self.intervals.drain()
    }
}

/// Frames delivered per second: the number of [`RateMeter::record`] calls
/// in the last second. Feeds the top bar's FPS readout, which used to
/// show `1000 / render ms` (a theoretical ceiling, capped at 240).
#[derive(Debug, Default)]
pub struct RateMeter {
    times: std::collections::VecDeque<Instant>,
}

impl RateMeter {
    const WINDOW: Duration = Duration::from_secs(1);
    /// More than any real display rate; bounds memory.
    const MAX_EVENTS: usize = 1000;

    /// Count one delivered frame at `now`.
    pub fn record(&mut self, now: Instant) {
        self.times.push_back(now);
        if self.times.len() > Self::MAX_EVENTS {
            self.times.pop_front();
        }
        self.expire(now);
    }

    /// Frames in the second up to `now` (0 once frames stop arriving).
    pub fn per_second(&mut self, now: Instant) -> f32 {
        self.expire(now);
        self.times.len() as f32
    }

    fn expire(&mut self, now: Instant) {
        while self
            .times
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) > Self::WINDOW)
        {
            self.times.pop_front();
        }
    }
}

/// How often the summaries are logged.
pub const REPORT_EVERY: Duration = Duration::from_secs(5);

/// Opt-in stats for the webview preview's `render_gpu_frame` calls.
#[derive(Debug)]
struct PreviewStats {
    window_start: Instant,
    pacing: FramePacing,
    cost: Durations,
    size: (u32, u32),
}

fn preview_stats_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("CHROMA_FRAME_STATS").is_ok_and(|v| v == "1"))
}

/// Record one `render_gpu_frame` call that started at `started` (before
/// the frame inputs were gathered) and finished now; logs a summary every
/// [`REPORT_EVERY`]. A no-op unless `CHROMA_FRAME_STATS=1`.
pub fn record_preview_frame(started: Instant, size: (u32, u32)) {
    if !preview_stats_enabled() {
        return;
    }
    static STATS: OnceLock<Mutex<PreviewStats>> = OnceLock::new();
    let stats = STATS.get_or_init(|| {
        Mutex::new(PreviewStats {
            window_start: Instant::now(),
            pacing: FramePacing::default(),
            cost: Durations::default(),
            size,
        })
    });
    let mut s = match stats.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let now = Instant::now();
    s.pacing.mark(started);
    s.cost.push(now.saturating_duration_since(started));
    s.size = size;
    let elapsed = now.saturating_duration_since(s.window_start);
    if elapsed >= REPORT_EVERY {
        let cost = s.cost.drain();
        let pacing = s.pacing.drain();
        if let Some(cost) = cost {
            let interval = pacing.map_or_else(|| "n/a".to_owned(), |p| p.to_string());
            eprintln!(
                "[chromaticity-shell] preview frames: {:.1}/s at {}x{}, call (inputs + render + Meta + readback) {cost}, interval {interval}",
                cost.count as f64 / elapsed.as_secs_f64(),
                s.size.0,
                s.size.1,
            );
        }
        s.window_start = now;
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod tests {
    use super::*;

    #[test]
    fn rate_meter_counts_the_last_second_and_falls_to_zero() {
        let t0 = Instant::now();
        let mut m = RateMeter::default();
        for i in 0..120u64 {
            m.record(t0 + Duration::from_micros(i * 8_333));
        }
        let at = t0 + Duration::from_micros(119 * 8_333);
        assert!((m.per_second(at) - 120.0).abs() < 1.5);
        // 60 more at half the rate: the window now holds only those.
        for i in 1..=60u64 {
            m.record(at + Duration::from_micros(i * 16_667));
        }
        let later = at + Duration::from_micros(60 * 16_667);
        assert!((m.per_second(later) - 60.0).abs() < 1.5);
        assert_eq!(m.per_second(later + Duration::from_secs(2)), 0.0);
    }

    #[test]
    fn percentiles_use_nearest_rank() {
        let mut d = Durations::default();
        for ms in 1..=100u64 {
            d.push(Duration::from_millis(ms));
        }
        let s = d.drain().unwrap();
        assert_eq!(s.count, 100);
        assert!((s.p50 - 50.0).abs() < 1e-9);
        assert!((s.p99 - 99.0).abs() < 1e-9);
        assert!((s.max - 100.0).abs() < 1e-9);
        assert!(d.drain().is_none(), "drain clears the samples");
    }

    #[test]
    fn single_sample_is_every_percentile() {
        let mut d = Durations::default();
        d.push(Duration::from_millis(7));
        let s = d.drain().unwrap();
        assert!((s.p50 - 7.0).abs() < 1e-9 && (s.p99 - 7.0).abs() < 1e-9);
    }

    #[test]
    fn pacing_measures_intervals_across_drains() {
        let t0 = Instant::now();
        let mut p = FramePacing::default();
        p.mark(t0);
        assert!(p.drain().is_none(), "one mark has no interval");
        p.mark(t0 + Duration::from_millis(8));
        p.mark(t0 + Duration::from_millis(25));
        let s = p.drain().unwrap();
        assert_eq!(s.count, 2);
        assert!((s.max - 17.0).abs() < 1e-6);
        p.mark(t0 + Duration::from_millis(33));
        assert!((p.drain().unwrap().p50 - 8.0).abs() < 1e-6);
    }
}
