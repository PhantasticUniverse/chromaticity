// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

#![forbid(unsafe_code)]

//! Raw PCM tap for broadcast audio (milestone 3b).
//!
//! The capture path ([`crate::runtime::AudioRuntime`]) hands every pulled
//! frame to a [`PcmTap`] after the channel-pair selection and before the
//! analysis gain and noise gate, so broadcast audio is the source as
//! captured. The tap converts it to interleaved stereo, resamples it to
//! [`BROADCAST_RATE_HZ`] with rubato's async sinc resampler when the
//! source runs at another rate, and keeps it in a bounded ring that the
//! broadcast mixer drains on its own clock.
//!
//! The ring is the boundary between two clocks (the capture device and
//! the mixer's), so it never blocks either side: a full ring drops its
//! oldest frames and an empty one pads silence, and both are counted in
//! [`PcmTapStats`]. The tap is `Clone` and outlives any one capture
//! source: a hot-swapped runtime is handed the same tap, and a new source
//! rate rebuilds only the resampler.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{
    Adjustable, Async, FixedAsync, Resampler, SincInterpolationParameters, WindowFunction,
};

/// Sample rate of the broadcast mix and everything downstream of it.
pub const BROADCAST_RATE_HZ: u32 = 48_000;

/// Input frames per resampler call.
const RESAMPLE_CHUNK: usize = 480;

/// Sinc length for the resampler (rubato's recommended quality range).
const SINC_LEN: usize = 128;

/// Counters for a [`PcmTap`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PcmTapStats {
    /// Stereo frames waiting in the ring.
    pub buffered_frames: usize,
    /// Rate of the source currently feeding the tap (0 before any input).
    pub source_rate_hz: u32,
    /// Frames dropped because the ring was full (oldest first).
    pub overflow_frames: u64,
    /// Frames padded with silence because the ring ran dry.
    pub underrun_frames: u64,
    /// Input frames dropped because no resampler could be built or a
    /// resampler call failed.
    pub dropped_input_frames: u64,
    /// Frames pushed in, at their source rate.
    pub input_frames: u64,
    /// Frames added to the ring, at [`BROADCAST_RATE_HZ`].
    pub output_frames: u64,
}

struct TapInner {
    capacity_frames: usize,
    ring: VecDeque<f32>,
    source_rate_hz: u32,
    resampler: Option<Async<f32>>,
    /// Interleaved stereo at the source rate, waiting for a full chunk.
    pending: Vec<f32>,
    scratch_out: Vec<f32>,
    overflow_frames: u64,
    underrun_frames: u64,
    dropped_input_frames: u64,
    input_frames: u64,
    output_frames: u64,
    /// The source rate has no working resampler; input is dropped.
    unsupported_rate: bool,
    /// Always resample (even at the broadcast rate) so the ratio can be
    /// steered against clock drift; see [`PcmTap::new_steerable`].
    steerable: bool,
    /// Relative resampling ratio applied on top of the rate conversion.
    ratio_rel: f64,
}

/// Shared handle to the broadcast PCM ring. See the module docs.
#[derive(Clone)]
pub struct PcmTap {
    inner: Arc<Mutex<TapInner>>,
}

impl std::fmt::Debug for PcmTap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PcmTap")
            .field("stats", &self.stats())
            .finish()
    }
}

impl PcmTap {
    /// A tap holding at most `capacity_frames` stereo frames at
    /// [`BROADCAST_RATE_HZ`] (at least one chunk).
    #[must_use]
    pub fn new(capacity_frames: usize) -> Self {
        Self::build(capacity_frames, false)
    }

    /// Like [`PcmTap::new`], but the source always goes through the
    /// resampler, even at [`BROADCAST_RATE_HZ`], so
    /// [`PcmTap::set_ratio_relative`] can absorb the slow drift between
    /// the capture device's clock and the consumer's.
    #[must_use]
    pub fn new_steerable(capacity_frames: usize) -> Self {
        Self::build(capacity_frames, true)
    }

    fn build(capacity_frames: usize, steerable: bool) -> Self {
        let capacity_frames = capacity_frames.max(RESAMPLE_CHUNK);
        Self {
            inner: Arc::new(Mutex::new(TapInner {
                capacity_frames,
                ring: VecDeque::with_capacity(capacity_frames * 2),
                source_rate_hz: 0,
                resampler: None,
                pending: Vec::new(),
                scratch_out: Vec::new(),
                overflow_frames: 0,
                underrun_frames: 0,
                dropped_input_frames: 0,
                input_frames: 0,
                output_frames: 0,
                unsupported_rate: false,
                steerable,
                ratio_rel: 1.0,
            })),
        }
    }

    fn lock(&self) -> MutexGuard<'_, TapInner> {
        match self.inner.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }

    /// Append captured samples: `channels`-interleaved at
    /// `sample_rate_hz`. Mono is copied to both sides; with more than two
    /// channels the first two are used. Never blocks on the consumer.
    pub fn push(&self, sample_rate_hz: u32, channels: u16, samples: &[f32]) {
        if sample_rate_hz == 0 || channels == 0 || samples.is_empty() {
            return;
        }
        let ch = usize::from(channels);
        let mut inner = self.lock();
        if sample_rate_hz != inner.source_rate_hz {
            inner.set_source_rate(sample_rate_hz);
        }
        let frames = samples.len() / ch;
        inner.input_frames += frames as u64;
        if inner.unsupported_rate {
            inner.dropped_input_frames += frames as u64;
            return;
        }
        let stereo = samples.chunks_exact(ch).flat_map(|f| {
            let l = sanitize(f[0]);
            let r = if ch == 1 { l } else { sanitize(f[1]) };
            [l, r]
        });
        if inner.resampler.is_none() {
            inner.append_output(stereo);
        } else {
            inner.pending.extend(stereo);
            inner.drain_resampler();
        }
    }

    /// Fill `out` (interleaved stereo at [`BROADCAST_RATE_HZ`]) from the
    /// ring, padding silence where it runs dry. Returns the number of
    /// frames that came from the ring.
    pub fn pop_into(&self, out: &mut [f32]) -> usize {
        let want = out.len() / 2;
        let mut inner = self.lock();
        let have = (inner.ring.len() / 2).min(want);
        for (dst, src) in out.iter_mut().zip(inner.ring.drain(..have * 2)) {
            *dst = src;
        }
        out[have * 2..].fill(0.0);
        inner.underrun_frames += (want - have) as u64;
        have
    }

    /// If more than `above` frames are buffered, drop the oldest so that
    /// `keep` remain (bounds latency when the producer ran ahead, e.g.
    /// after a stall). Returns the frames dropped; they are not counted
    /// as overflow.
    pub fn trim(&self, above: usize, keep: usize) -> usize {
        let mut inner = self.lock();
        let frames = inner.ring.len() / 2;
        if frames <= above {
            return 0;
        }
        let drop_frames = frames - keep.min(frames);
        inner.ring.drain(..drop_frames * 2);
        drop_frames
    }

    /// Whether another handle to this tap exists besides `self` (a sink
    /// whose consumer has gone is held only by its producer).
    #[must_use]
    pub fn is_shared(&self) -> bool {
        Arc::strong_count(&self.inner) > 1
    }

    /// Nudge the resampling ratio: values below 1 produce slightly fewer
    /// output frames per input frame (the consumer is falling behind),
    /// above 1 slightly more. Clamped to ±1 %; ramped smoothly over the
    /// next chunk. A no-op for a tap without a resampler.
    pub fn set_ratio_relative(&self, rel: f64) {
        let rel = if rel.is_finite() {
            rel.clamp(0.99, 1.01)
        } else {
            1.0
        };
        let mut inner = self.lock();
        inner.ratio_rel = rel;
        if let Some(r) = inner.resampler.as_mut() {
            let _ = r.set_resample_ratio_relative(rel, true);
        }
    }

    /// Drop everything buffered (counters are kept).
    pub fn clear(&self) {
        let mut inner = self.lock();
        inner.ring.clear();
        inner.pending.clear();
        if let Some(r) = inner.resampler.as_mut() {
            r.reset();
        }
    }

    /// Current counters.
    #[must_use]
    pub fn stats(&self) -> PcmTapStats {
        let inner = self.lock();
        PcmTapStats {
            buffered_frames: inner.ring.len() / 2,
            source_rate_hz: inner.source_rate_hz,
            overflow_frames: inner.overflow_frames,
            underrun_frames: inner.underrun_frames,
            dropped_input_frames: inner.dropped_input_frames,
            input_frames: inner.input_frames,
            output_frames: inner.output_frames,
        }
    }
}

fn sanitize(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

impl TapInner {
    fn set_source_rate(&mut self, rate: u32) {
        self.source_rate_hz = rate;
        self.pending.clear();
        self.unsupported_rate = false;
        self.resampler = None;
        if rate == BROADCAST_RATE_HZ && !self.steerable {
            return;
        }
        let params = SincInterpolationParameters::new(SINC_LEN, WindowFunction::BlackmanHarris2);
        match Async::<f32>::new_sinc(
            f64::from(BROADCAST_RATE_HZ) / f64::from(rate),
            1.1,
            &params,
            RESAMPLE_CHUNK,
            2,
            FixedAsync::Input,
        ) {
            Ok(mut r) => {
                if (self.ratio_rel - 1.0).abs() > f64::EPSILON {
                    let _ = r.set_resample_ratio_relative(self.ratio_rel, false);
                }
                self.scratch_out = vec![0.0; r.output_frames_max() * 2];
                self.resampler = Some(r);
            }
            Err(_) => self.unsupported_rate = true,
        }
    }

    fn drain_resampler(&mut self) {
        loop {
            let Some(resampler) = self.resampler.as_mut() else {
                return;
            };
            let need = resampler.input_frames_next();
            if self.pending.len() / 2 < need {
                return;
            }
            let out_max = resampler.output_frames_max();
            let result = {
                let input = InterleavedSlice::new(&self.pending[..need * 2], 2, need);
                let output = InterleavedSlice::new_mut(&mut self.scratch_out[..], 2, out_max);
                match (input, output) {
                    (Ok(input), Ok(mut output)) => resampler
                        .process_into_buffer(&input, &mut output, None)
                        .ok(),
                    _ => None,
                }
            };
            self.pending.drain(..need * 2);
            match result {
                Some((_, produced)) => {
                    let out = std::mem::take(&mut self.scratch_out);
                    self.append_output(out[..produced * 2].iter().copied());
                    self.scratch_out = out;
                }
                None => self.dropped_input_frames += need as u64,
            }
        }
    }

    fn append_output(&mut self, samples: impl IntoIterator<Item = f32>) {
        let before = self.ring.len();
        self.ring.extend(samples);
        self.output_frames += ((self.ring.len() - before) / 2) as u64;
        let frames = self.ring.len() / 2;
        if frames > self.capacity_frames {
            let excess = frames - self.capacity_frames;
            self.ring.drain(..excess * 2);
            self.overflow_frames += excess as u64;
        }
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod tests {
    //! Evidence: EV-AUDIO-TRACE (T1) — broadcast PCM tap: stereo
    //! conversion, 44.1 kHz → 48 kHz resampling keeps pitch and duration,
    //! overflow / underrun accounting, rate changes keep buffered audio.

    use super::*;

    fn sine(rate: u32, freq: f64, frames: usize, channels: u16) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| {
                let v = (0.5
                    * (2.0 * std::f64::consts::PI * freq * i as f64 / f64::from(rate)).sin())
                    as f32;
                std::iter::repeat_n(v, usize::from(channels))
            })
            .collect()
    }

    /// Frequency of the left channel from its rising zero crossings.
    fn measured_freq(stereo: &[f32], rate: u32) -> f64 {
        let left: Vec<f32> = stereo.iter().step_by(2).copied().collect();
        let crossings: Vec<usize> = (1..left.len())
            .filter(|&i| left[i - 1] < 0.0 && left[i] >= 0.0)
            .collect();
        let (first, last) = (crossings[0], crossings[crossings.len() - 1]);
        (crossings.len() - 1) as f64 * f64::from(rate) / (last - first) as f64
    }

    #[test]
    fn stereo_at_48k_passes_through_exactly() {
        let tap = PcmTap::new(48_000);
        let input: Vec<f32> = (0..960).map(|i| i as f32 / 960.0).collect();
        tap.push(48_000, 2, &input);
        let mut out = vec![0.0; 960];
        assert_eq!(tap.pop_into(&mut out), 480);
        assert_eq!(out, input);
        assert_eq!(tap.stats().underrun_frames, 0);
    }

    #[test]
    fn mono_is_copied_to_both_sides_and_nan_is_zeroed() {
        let tap = PcmTap::new(48_000);
        tap.push(48_000, 1, &[0.25, f32::NAN, -0.5]);
        let mut out = vec![9.0; 6];
        assert_eq!(tap.pop_into(&mut out), 3);
        assert_eq!(out, vec![0.25, 0.25, 0.0, 0.0, -0.5, -0.5]);
    }

    #[test]
    fn resampling_44k1_to_48k_keeps_pitch_and_duration() {
        let tap = PcmTap::new(96_000);
        let input = sine(44_100, 1000.0, 44_100, 2);
        for chunk in input.chunks(2 * 441) {
            tap.push(44_100, 2, chunk);
        }
        let stats = tap.stats();
        assert_eq!(stats.source_rate_hz, 44_100);
        // One second in → one second out, less the resampler's pending
        // input and delay (well under 20 ms).
        assert!(
            (47_000..=48_000).contains(&stats.buffered_frames),
            "{} frames",
            stats.buffered_frames
        );
        let mut out = vec![0.0; stats.buffered_frames * 2];
        tap.pop_into(&mut out);
        // Skip the resampler's start-up delay before measuring pitch.
        let f = measured_freq(&out[4_800..], BROADCAST_RATE_HZ);
        assert!((f - 1000.0).abs() < 0.5, "measured {f} Hz");
        let peak = out[4_800..].iter().fold(0.0_f32, |m, v| m.max(v.abs()));
        assert!((peak - 0.5).abs() < 0.01, "peak {peak}");
    }

    #[test]
    fn full_ring_drops_oldest_and_empty_ring_pads_silence() {
        let tap = PcmTap::new(480);
        let first: Vec<f32> = vec![1.0; 480 * 2];
        let second: Vec<f32> = vec![2.0; 240 * 2];
        tap.push(48_000, 2, &first);
        tap.push(48_000, 2, &second);
        assert_eq!(tap.stats().overflow_frames, 240);
        let mut out = vec![0.0; 600 * 2];
        assert_eq!(tap.pop_into(&mut out), 480);
        // Oldest 240 frames of `first` went; the newest data is last.
        assert!(out[..240 * 2].iter().all(|&v| v == 1.0));
        assert!(out[240 * 2..480 * 2].iter().all(|&v| v == 2.0));
        assert!(out[480 * 2..].iter().all(|&v| v == 0.0));
        assert_eq!(tap.stats().underrun_frames, 120);
    }

    #[test]
    fn trim_keeps_the_newest_frames_only_above_the_threshold() {
        let tap = PcmTap::new(48_000);
        let input: Vec<f32> = (0..3_000).flat_map(|i| [i as f32, i as f32]).collect();
        tap.push(48_000, 2, &input);
        assert_eq!(tap.trim(3_000, 960), 0, "at the threshold nothing goes");
        assert_eq!(tap.trim(2_400, 960), 2_040);
        let mut out = vec![0.0; 2];
        tap.pop_into(&mut out);
        assert_eq!(out, vec![2_040.0, 2_040.0]);
        assert_eq!(tap.stats().overflow_frames, 0);
    }

    #[test]
    fn a_steerable_tap_resamples_48k_and_its_ratio_changes_the_output_rate() {
        let tap = PcmTap::new_steerable(96_000);
        let input = sine(48_000, 1000.0, 48_000, 2);
        for chunk in input.chunks(2 * 480) {
            tap.push(48_000, 2, chunk);
        }
        let unity = tap.stats().output_frames;
        assert!((47_000..=48_000).contains(&unity), "{unity}");
        // 0.5 % fewer output frames for the next second of input.
        tap.set_ratio_relative(0.995);
        for chunk in input.chunks(2 * 480) {
            tap.push(48_000, 2, chunk);
        }
        let second = tap.stats().output_frames - unity;
        let expected = 48_000.0 * 0.995;
        assert!(
            (second as f64 - expected).abs() < 120.0,
            "{second} frames vs {expected}"
        );
    }

    #[test]
    fn a_source_rate_change_keeps_what_is_buffered() {
        let tap = PcmTap::new(96_000);
        tap.push(48_000, 2, &vec![0.5; 480 * 2]);
        tap.push(44_100, 2, &sine(44_100, 1000.0, 4_410, 2));
        let stats = tap.stats();
        assert_eq!(stats.source_rate_hz, 44_100);
        assert!(stats.buffered_frames > 480, "{stats:?}");
        let mut out = vec![0.0; 480 * 2];
        tap.pop_into(&mut out);
        assert!(out.iter().all(|&v| v == 0.5));
    }
}
