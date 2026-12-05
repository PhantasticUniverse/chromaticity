// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Phase-4a Wave 1c-α-2 production-bootstrap PR 1: producer-side
//! audio-analysis runtime entrypoint.
//!
//! Wave 1c-α (PRs 338 / 339 / 340) shipped the cross-seam payload
//! contract for `EV-AUDIO-UNIFORM-IPC` (row 83): the producer-side
//! `AudioUniformSnapshotPayload` ts-rs newtype, the
//! `engine/runtime` `IpcEmit` trait + tick-step at AFTER-observability,
//! the consumer-side `audioSnapshot.svelte.ts` singleton store, and
//! dual-mode retrofits to the `AudioReactivity` / `BpmRing` /
//! `BeatDots` widgets. Wave 1c-α explicitly recorded five deferred
//! axes; the first axis ("live end-to-end producer→Tauri-emit→consumer
//! wiring") is the production-bootstrap wave's scope.
//!
//! This module is **PR 1 of the production-bootstrap wave**: a
//! composition-layer entrypoint wrapping the existing producer-side
//! surfaces ([`crate::cpal_source::try_default_input`],
//! [`crate::ingest_negotiation::IngestNegotiator`],
//! [`crate::silent::SilentSource`], [`crate::bpm::BpmEstimator`],
//! [`crate::uniforms::extract_uniform_snapshot`]) into a single
//! thread-spawnable unit. The runtime owns an
//! `Arc<Mutex<AudioUniformSnapshot>>` shared seam that the
//! scheduler-tick consumer reads via
//! `engine/runtime/src/scheduler/audio.rs::MutexAudioPull`. PR 2 of
//! this wave wires the Tauri-side `IpcEmit` adapter + scheduler
//! bootstrap; PR 3 lands the e2e IPC wire test + the Wave 1c-α-2
//! closing docs.
//!
//! # Composition shape
//!
//! [`AudioRuntime::new`] tries
//! [`crate::cpal_source::try_default_input`] for the primary ingest
//! source. CI runners and headless test environments frequently lack
//! a default input device; on construction-time failure the runtime
//! falls back to wrapping a [`crate::silent::SilentSource`] (with a
//! `u32::MAX` hop budget) as the negotiator's primary, rather than
//! routing through the negotiator's internal silent-fallback (which
//! expects a *failing* primary to drive the fallback transition).
//! Both paths produce a runnable runtime; the silent-only path
//! produces zero-extraction snapshots indefinitely.
//!
//! # Thread-loop contract
//!
//! [`AudioRuntime::spawn`] returns an [`AudioRuntimeHandle`] that
//! owns the producer thread's `JoinHandle` plus a shutdown
//! [`crossbeam_channel::Sender`]. The thread runs:
//!
//! ```text
//! loop {
//!     if shutdown_rx.try_recv() is Ok(()) | Disconnected { break }
//!     match negotiator.try_pull(&mut frame) {
//!         Ready => {
//!             let analysis_frame = analysis_window.observe(&frame);
//!             let snapshot = extract_uniform_snapshot(&analysis_frame);
//!             let smoothed_bpm = bpm_estimator.observe(&analysis_frame);
//!             *shared.lock() = AudioUniformSnapshot { bpm: smoothed_bpm, ..snapshot };
//!         }
//!         WouldBlock => sleep(500us),  // back off briefly
//!         Closed     => sleep(2ms),    // negotiator handles fallback transition
//!     }
//! }
//! ```
//!
//! Thread-loop invariants:
//!
//! - **No panics escape the thread.** The body of every loop
//!   iteration runs under `std::panic::catch_unwind(AssertUnwindSafe(...))`.
//!   On caught panic the loop exits without further snapshot writes;
//!   the last-good snapshot stays in place per ADR-019 §6.
//! - **Lock-poison recovery.** The shared mutex follows the same
//!   `match lock() { Ok(g) => *g, Err(p) => *p.into_inner() }` pattern
//!   that `engine/runtime/src/scheduler/audio.rs::MutexAudioPull`
//!   uses (lines 91-106). A poisoned mutex never aborts the thread;
//!   the runtime resumes writing into the recovered guard.
//! - **No `.unwrap()` / `.expect()` outside `#[cfg(test)]`.** The
//!   workspace `clippy::unwrap_used = deny` + `clippy::expect_used =
//!   deny` lints apply; the loop uses `match` / `if let` /
//!   `unwrap_or_else` instead.
//! - **No `unsafe`.** Workspace `unsafe_code = forbid` applies;
//!   `catch_unwind` is safe Rust.
//!
//! # Producer / consumer seam
//!
//! [`AudioRuntime::snapshot_handle`] (and the same accessor on
//! [`AudioRuntimeHandle`]) returns a clone of the
//! `Arc<Mutex<AudioUniformSnapshot>>` the producer thread writes
//! into. The scheduler-tick consumer (PR 2's bootstrap path)
//! constructs a `MutexAudioPull` over the same handle and routes the
//! per-tick snapshot pull → `IpcEmit::emit_audio_uniform_snapshot`
//! step. Wave 1c-α-2 PR 1 (this PR) ships only the producer side; PR
//! 2 wires the Tauri-side `IpcEmit` adapter and the scheduler
//! bootstrap.
//!
//! Evidence: EV-AUDIO-UNIFORM-IPC (T1) — the producer-side runtime
//! contributes T1 drift pins on the composition layer alongside the
//! existing `app/ui-bridge/tests/audio_uniform_payload_round_trip.rs`
//! T2 corpus and the `engine/runtime/src/scheduler/ipc.rs` T1 pins.

use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Sender, TryRecvError, bounded};

use crate::bpm::BpmEstimator;
use crate::cpal_source::{
    AudioChannelPairHandle, extract_stereo_pair_to_mono_and_stereo,
    try_default_input_with_channel_pair, try_input_by_preference_with_channel_pair,
};
use crate::frame::AudioFrame;
use crate::ingest::{IngestBoundary, IngestStatus};
use crate::ingest_negotiation::{IngestModeCriteria, IngestNegotiator, IngestSource};
use crate::metering::apply_input_gain;
use crate::silent::SilentSource;
use crate::spectrum::{
    SPECTRUM_BANDS_64, WAVEFORM_SAMPLES_64, compute_log_spectrum_64, compute_waveform_64,
};
use crate::uniforms::{
    AudioAnalysisWindow, AudioAxisAvailability, AudioUniformSnapshot, BPM_DEFAULT, FFT_WINDOW_SIZE,
    extract_live_metering_snapshot,
};

/// Canonical 4 Hz cadence for tempo autocorrelation updates inside the live
/// producer loop (matches `BpmEstimator`'s 8-frame ≈ 2 s design window while
/// keeping per-callback RMS/peak/FFT latency at ~21 ms and CPU < 1%).
const BPM_UPDATE_INTERVAL: Duration = Duration::from_millis(250);

/// Pacing sleep when running on [`SilentSource`] (either construction-time
/// silent fallback or negotiator [`IngestSource::SilentFallback`]) so the
/// producer thread never spins a CPU core at 100% when no audio device is active.
const SILENT_FALLBACK_BACKOFF: Duration = Duration::from_millis(2);

/// Lock-free atomic linear input-gain multiplier shared between `Settings` IPC
/// and the live [`AudioRuntime`] producer thread so Input Gain changes take
/// effect immediately without restarting the audio stream.
#[derive(Debug, Clone)]
pub struct AudioInputGainHandle {
    bits: Arc<AtomicU32>,
}

impl AudioInputGainHandle {
    /// Construct a handle initialized to `linear` (non-finite or negative values
    /// fall back to `1.0` unity).
    #[must_use]
    pub fn new(linear: f32) -> Self {
        let sanitized = if linear.is_finite() && linear >= 0.0 {
            linear
        } else {
            1.0
        };
        Self {
            bits: Arc::new(AtomicU32::new(sanitized.to_bits())),
        }
    }

    /// Atomically update the linear gain multiplier (non-finite/negative ignored
    /// in favor of `1.0`).
    pub fn set_linear(&self, linear: f32) {
        let sanitized = if linear.is_finite() && linear >= 0.0 {
            linear
        } else {
            1.0
        };
        self.bits.store(sanitized.to_bits(), Ordering::Release);
    }

    /// Atomically read the current linear gain multiplier.
    #[must_use]
    pub fn get_linear(&self) -> f32 {
        f32::from_bits(self.bits.load(Ordering::Acquire))
    }
}

impl Default for AudioInputGainHandle {
    fn default() -> Self {
        Self::new(1.0)
    }
}

/// Lock-free noise-gate threshold (`chroma_Threshold`, `[0, 1]` on the RMS
/// scale) shared between the shell (`set_audio_threshold`, OSC
/// `/audio/threshold`, the Shift+T hotkey) and the live producer thread.
/// `0.0` (the default) disables the gate.
#[derive(Debug, Clone, Default)]
pub struct AudioThresholdHandle {
    bits: Arc<AtomicU32>,
}

impl AudioThresholdHandle {
    /// Atomically set the threshold, clamped to `[0, 1]` (non-finite -> 0).
    pub fn set(&self, threshold: f32) {
        let sanitized = if threshold.is_finite() {
            threshold.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.bits.store(sanitized.to_bits(), Ordering::Release);
    }

    /// Atomically read the threshold.
    #[must_use]
    pub fn get(&self) -> f32 {
        f32::from_bits(self.bits.load(Ordering::Acquire))
    }
}

/// Apply the noise gate (`docs/architecture/36-reactive-symbol-catalog.md`
/// §2.10): when the hop's RMS is below `threshold`, publish zeroed level,
/// peak and spectrum so every level / hit uniform derived from them reads
/// silent. Tempo and availability fields are kept. `threshold <= 0`
/// disables the gate.
#[must_use]
pub fn apply_noise_gate(
    mut snapshot: AudioUniformSnapshot,
    threshold: f32,
) -> AudioUniformSnapshot {
    if threshold > 0.0 && snapshot.rms < threshold {
        snapshot.rms = 0.0;
        snapshot.peak = 0.0;
        snapshot.fft_bands = [0.0; crate::uniforms::FFT_BAND_COUNT];
    }
    snapshot
}

/// Back-off when [`IngestStatus::Pending`] or
/// [`IngestStatus::WouldBlock`] is observed.
///
/// Tuned to the §7.1 hop cadence (375 Hz nominal -> ~2.67ms per hop);
/// a 500us back-off yields ~5 retry attempts per nominal hop, which
/// keeps the analyser thread responsive without busy-spinning.
const WOULD_BLOCK_BACKOFF: Duration = Duration::from_micros(500);

/// Back-off when [`IngestStatus::Closed`] is observed.
///
/// On `Closed` the negotiator handles the fallback transition; the
/// brief sleep keeps the loop from spinning while the negotiator's
/// criteria flip the active source for the next iteration.
const CLOSED_BACKOFF: Duration = Duration::from_millis(2);

/// Drop-time best-effort join timeout for [`AudioRuntimeHandle`].
const DROP_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Configuration for [`AudioRuntime`].
///
/// Tweakable knobs for the composed runtime. Defaults match the
/// existing per-component baselines: an 8-frame BPM history-window
/// (matches [`BpmEstimator::new`]) and the
/// [`IngestModeCriteria::default`] two-failures + one-success
/// Reliability/Fallback policy.
#[derive(Debug, Clone)]
pub struct AudioRuntimeConfig {
    /// Window size for the smoothed BPM estimator. Default 8 frames.
    /// Validated `1..=128` by [`BpmEstimator::with_window`]; an
    /// invalid value falls back to [`BpmEstimator::new`] at
    /// construction time.
    pub bpm_window: usize,
    /// [`IngestModeCriteria`] for the negotiator. Defaults to the
    /// Reliability/Fallback policy two-failures + one-success rule.
    /// Invalid criteria fall back to [`IngestModeCriteria::default`]
    /// at construction time.
    pub criteria: IngestModeCriteria,
    /// Linear input-gain multiplier applied to captured frames prior to
    /// analysis (ADR-023 §7). Defaults to `1.0` (unity, bit-identical
    /// fast path preserving all existing `EV-AUDIO-TRACE` goldens).
    /// Non-finite or negative values fall back to `1.0`.
    pub input_gain_linear: f32,
    /// Optional lock-free atomic input-gain handle. When provided, the live
    /// producer thread reads gain dynamically on every frame so `Settings`
    /// Input Gain updates apply immediately without restarting the stream.
    pub input_gain_handle: Option<AudioInputGainHandle>,
    /// Lock-free atomic stereo channel-pair selector (`(left, right)`,
    /// 0-indexed, default `(0, 1)` = Ch 1-2 Master) used by multi-channel
    /// capture streams to isolate a single stereo pair without restarting
    /// the stream.
    pub channel_pair: AudioChannelPairHandle,
    /// Lock-free noise-gate threshold read on every hop (default 0 = off).
    pub threshold: AudioThresholdHandle,
    /// Optional broadcast PCM tap. Every pulled frame is pushed to it after
    /// the channel-pair selection and before the input gain and noise gate
    /// (milestone 3b). Pass the same tap to a hot-swapped runtime so the
    /// broadcast mix keeps its buffer.
    pub pcm_tap: Option<crate::pcm_tap::PcmTap>,
}

impl Default for AudioRuntimeConfig {
    fn default() -> Self {
        Self {
            bpm_window: 8,
            criteria: IngestModeCriteria::default(),
            input_gain_linear: 1.0,
            input_gain_handle: None,
            channel_pair: AudioChannelPairHandle::default(),
            threshold: AudioThresholdHandle::default(),
            pcm_tap: None,
        }
    }
}

/// Producer-side audio-analysis runtime.
///
/// Composes the existing cpal-source + ingest-negotiator +
/// bpm-estimator + uniform-extractor surfaces into a single
/// thread-spawnable unit. Owns an `Arc<Mutex<AudioUniformSnapshot>>`
/// shared seam that the scheduler-tick consumer reads via
/// `engine/runtime/src/scheduler/audio.rs::MutexAudioPull`.
///
/// # Construction
///
/// [`AudioRuntime::new`] builds with the default cpal input device.
/// On cpal failure (CI runners, headless environments, missing
/// devices) the runtime falls back to a [`SilentSource`]-only
/// configuration that produces zero snapshots indefinitely.
///
/// # Threading
///
/// [`AudioRuntime::spawn`] consumes the runtime and returns an
/// [`AudioRuntimeHandle`] that owns the spawned producer thread.
pub struct AudioRuntime {
    negotiator: IngestNegotiator,
    estimator: BpmEstimator,
    input_gain: AudioInputGainHandle,
    is_silent_primary: bool,
    channel_pair: AudioChannelPairHandle,
    threshold: AudioThresholdHandle,
    pcm_tap: Option<crate::pcm_tap::PcmTap>,
    shared: Arc<Mutex<AudioUniformSnapshot>>,
    shared_spectrum_64: Arc<Mutex<Option<[f32; SPECTRUM_BANDS_64]>>>,
    shared_waveform_64: Arc<Mutex<Option<[f32; WAVEFORM_SAMPLES_64]>>>,
}

impl core::fmt::Debug for AudioRuntime {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("AudioRuntime")
            .field("estimator_window", &self.estimator.window())
            .field("negotiator_active", &self.negotiator.active_source())
            .field("channel_pair", &self.channel_pair.get_pair())
            .finish_non_exhaustive()
    }
}

impl AudioRuntime {
    /// Construct a runtime with the default cpal input device.
    ///
    /// Falls back to a [`SilentSource`]-only configuration if
    /// [`try_default_input_with_channel_pair`] returns an error (no
    /// default device, unsupported sample format, stream-build /
    /// stream-play failure). The fallback path produces zero snapshots
    /// indefinitely; consumers see [`AudioUniformSnapshot::default`]
    /// values with the BPM smoothed across the silent frames'
    /// per-frame autocorrelation result.
    ///
    /// Invalid [`AudioRuntimeConfig::bpm_window`] values fall back to
    /// [`BpmEstimator::new`]'s default window. Invalid
    /// [`AudioRuntimeConfig::criteria`] values fall back to the
    /// negotiator's default criteria.
    #[must_use]
    pub fn new(config: AudioRuntimeConfig) -> Self {
        let channel_pair = config.channel_pair.clone();
        match try_default_input_with_channel_pair(channel_pair) {
            Ok(cpal_source) => Self::from_primary(cpal_source, config),
            Err(_) => {
                let mut rt = Self::from_primary(SilentSource::new(u32::MAX), config);
                rt.is_silent_primary = true;
                rt
            }
        }
    }

    /// Construct a runtime honouring a persisted operator device
    /// preference at startup.
    ///
    /// Wave 2.8 Lane AUD.SRC: closes the cosmetic-only gap on the
    /// Wave 2.6 Lane AUD.A Input Device dropdown — previously
    /// `AudioRuntime::new` always bound the host's default input
    /// device (microphone on macOS) and the persisted
    /// `settings.audio.input_device` was inert. This constructor takes
    /// the persisted preference string and resolves it via
    /// [`try_input_by_preference_with_channel_pair`]:
    ///
    /// - `None` or the Wave 2.1 sentinel `"default"` → host default
    ///   input (matches [`AudioRuntime::new`] semantics).
    /// - A sanitised id from `enumerate_input_devices` (e.g.
    ///   `"input-blackhole-16ch"`) or a raw cpal device name → that
    ///   device is bound.
    /// - A preference that does not resolve against the current host
    ///   (operator unplugged BlackHole, switched audio profiles, etc.)
    ///   → falls back to the host default input with a one-shot stderr
    ///   warning; runtime still constructs successfully.
    /// - cpal failure on either path → falls back to a
    ///   [`SilentSource`]-only configuration that produces zero
    ///   snapshots indefinitely (matches [`AudioRuntime::new`]).
    ///
    /// "Apply at startup" only — true "apply without restart" needs
    /// producer-thread restart semantics + 60 Hz scheduler-tick
    /// coordination and is a future wave. The Settings → Audio hint
    /// copy notes the restart requirement to the operator.
    ///
    /// Evidence: `EV-INTEGRATION-MATRIX` (audio arm, Wave 2.8 Lane
    /// AUD.SRC).
    #[must_use]
    pub fn with_preferred_device(preference: Option<&str>, config: AudioRuntimeConfig) -> Self {
        let channel_pair = config.channel_pair.clone();
        match try_input_by_preference_with_channel_pair(preference, channel_pair) {
            Ok(cpal_source) => Self::from_primary(cpal_source, config),
            Err(_) => {
                let mut rt = Self::from_primary(SilentSource::new(u32::MAX), config);
                rt.is_silent_primary = true;
                rt
            }
        }
    }

    /// Test-seam constructor: build a runtime over an arbitrary
    /// [`IngestBoundary`] primary plus the supplied config.
    ///
    /// Used by [`AudioRuntime::new`] for both the cpal and silent-
    /// fallback paths, and by the in-source T1 drift pins below to
    /// inject scripted ingest sources without touching the cpal
    /// device API.
    pub(crate) fn from_primary<P>(primary: P, config: AudioRuntimeConfig) -> Self
    where
        P: IngestBoundary + Send + 'static,
    {
        let mut is_silent_primary = false;
        let negotiator = match IngestNegotiator::new(primary).with_criteria(config.criteria) {
            Ok(n) => n,
            Err(_) => {
                is_silent_primary = true;
                IngestNegotiator::new(SilentSource::new(u32::MAX))
            }
        };
        let estimator = match BpmEstimator::with_window(config.bpm_window) {
            Ok(e) => e,
            Err(_) => BpmEstimator::new(),
        };
        let input_gain = config
            .input_gain_handle
            .unwrap_or_else(|| AudioInputGainHandle::new(config.input_gain_linear));
        Self {
            negotiator,
            estimator,
            input_gain,
            is_silent_primary,
            channel_pair: config.channel_pair,
            threshold: config.threshold,
            pcm_tap: config.pcm_tap,
            shared: Arc::new(Mutex::new(AudioUniformSnapshot::default())),
            shared_spectrum_64: Arc::new(Mutex::new(None)),
            shared_waveform_64: Arc::new(Mutex::new(None)),
        }
    }

    /// Borrow the shared snapshot mutex without spawning a thread.
    ///
    /// Returned handle is the same `Arc<Mutex<AudioUniformSnapshot>>`
    /// the spawned producer thread writes to; cloning is cheap
    /// (`Arc::clone`).
    #[must_use]
    pub fn snapshot_handle(&self) -> Arc<Mutex<AudioUniformSnapshot>> {
        Arc::clone(&self.shared)
    }

    /// Borrow the shared live 64-band log-spaced FFT spectrum mutex without
    /// spawning a thread.
    #[must_use]
    pub fn spectrum_64_handle(&self) -> Arc<Mutex<Option<[f32; SPECTRUM_BANDS_64]>>> {
        Arc::clone(&self.shared_spectrum_64)
    }

    /// Read the most recent live 64-band log-spaced FFT spectrum, or `None`
    /// before the first live audio frame has been analysed.
    #[must_use]
    pub fn latest_spectrum_64(&self) -> Option<[f32; SPECTRUM_BANDS_64]> {
        match self.shared_spectrum_64.lock() {
            Ok(guard) => *guard,
            Err(poisoned) => *poisoned.into_inner(),
        }
    }

    /// Borrow the shared live 64-sample time-domain waveform mutex without
    /// spawning a thread.
    #[must_use]
    pub fn waveform_64_handle(&self) -> Arc<Mutex<Option<[f32; WAVEFORM_SAMPLES_64]>>> {
        Arc::clone(&self.shared_waveform_64)
    }

    /// Read the most recent live 64-sample time-domain waveform, or `None`
    /// before the first live audio frame has been analysed.
    #[must_use]
    pub fn latest_waveform_64(&self) -> Option<[f32; WAVEFORM_SAMPLES_64]> {
        match self.shared_waveform_64.lock() {
            Ok(guard) => *guard,
            Err(poisoned) => *poisoned.into_inner(),
        }
    }

    /// Clone the lock-free [`AudioChannelPairHandle`] bound to this runtime.
    #[must_use]
    pub fn channel_pair_handle(&self) -> AudioChannelPairHandle {
        self.channel_pair.clone()
    }

    /// Spawn the producer thread.
    ///
    /// Returns an [`AudioRuntimeHandle`] that owns the thread's
    /// `JoinHandle` plus a shutdown signal. Dropping the handle is
    /// best-effort: the shutdown signal fires and a 2-second join
    /// timeout caps the producer thread's exit.
    pub fn spawn(self) -> AudioRuntimeHandle {
        let Self {
            mut negotiator,
            mut estimator,
            input_gain,
            is_silent_primary,
            channel_pair,
            threshold,
            pcm_tap,
            shared,
            shared_spectrum_64,
            shared_waveform_64,
        } = self;
        let shared_for_thread = Arc::clone(&shared);
        let shared_spectrum_64_for_thread = Arc::clone(&shared_spectrum_64);
        let shared_waveform_64_for_thread = Arc::clone(&shared_waveform_64);
        let channel_pair_for_thread = channel_pair.clone();
        let input_gain_for_thread = input_gain.clone();
        let (shutdown_tx, shutdown_rx) = bounded::<()>(1);

        let join = thread::Builder::new()
            .name("chromaticity-audio-runtime".into())
            .spawn(move || {
                let mut frame = AudioFrame::default();
                let mut analysis_window = AudioAnalysisWindow::default();
                let mut cached_bpm = BPM_DEFAULT;
                let mut last_bpm_update: Option<Instant> = None;
                let mut prev_bpm_ready = false;
                loop {
                    match shutdown_rx.try_recv() {
                        Ok(()) | Err(TryRecvError::Disconnected) => break,
                        Err(TryRecvError::Empty) => {}
                    }

                    // Wrap the per-iteration body in catch_unwind so a
                    // panic in any composed surface (extractor /
                    // estimator / negotiator) exits the loop instead
                    // of unwinding the thread. Last-good snapshot
                    // stays in place per ADR-019 §6.
                    let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| {
                        let status = negotiator.try_pull(&mut frame);
                        match status {
                            IngestStatus::Ready => {
                                if frame.channels() > 2 {
                                    let (left, right) = channel_pair_for_thread.get_pair();
                                    let (_, stereo) = extract_stereo_pair_to_mono_and_stereo(
                                        frame.samples(),
                                        usize::from(frame.channels()),
                                        usize::from(left),
                                        usize::from(right),
                                    );
                                    frame = AudioFrame::new(frame.sample_rate_hz(), 2, stereo);
                                }
                                if let Some(tap) = pcm_tap.as_ref() {
                                    tap.push(
                                        frame.sample_rate_hz(),
                                        frame.channels(),
                                        frame.samples(),
                                    );
                                }
                                let gain_linear = input_gain_for_thread.get_linear();
                                if (gain_linear - 1.0).abs() > f32::EPSILON {
                                    apply_input_gain(frame.samples_mut(), gain_linear);
                                }
                                analysis_window.push(&frame);
                                let bpm_ready = analysis_window.is_bpm_ready();
                                if !bpm_ready && prev_bpm_ready {
                                    // Sample rate changed and reset the rolling window:
                                    // clear stale tempo history so old BPM doesn't bleed in.
                                    estimator.reset();
                                    cached_bpm = BPM_DEFAULT;
                                    last_bpm_update = None;
                                }
                                let bpm_availability = if bpm_ready {
                                    AudioAxisAvailability::Ready
                                } else {
                                    AudioAxisAvailability::Warming
                                };
                                let now = Instant::now();
                                let should_update_bpm = bpm_ready
                                    && (!prev_bpm_ready
                                        || last_bpm_update.is_none_or(|prev| {
                                            now.duration_since(prev) >= BPM_UPDATE_INTERVAL
                                        }));
                                if should_update_bpm {
                                    let full_frame = analysis_window.full_frame();
                                    cached_bpm = estimator.observe(&full_frame);
                                    last_bpm_update = Some(now);
                                }
                                prev_bpm_ready = bpm_ready;

                                let recent_frame = analysis_window.recent_frame(FFT_WINDOW_SIZE);
                                let raw_snapshot = extract_live_metering_snapshot(
                                    &recent_frame,
                                    cached_bpm,
                                    bpm_availability,
                                );
                                let gate_threshold = threshold.get();
                                let gated =
                                    gate_threshold > 0.0 && raw_snapshot.rms < gate_threshold;
                                let merged = apply_noise_gate(raw_snapshot, gate_threshold);
                                let spectrum_64 = if gated {
                                    [0.0_f32; SPECTRUM_BANDS_64]
                                } else {
                                    compute_log_spectrum_64(
                                        recent_frame.samples(),
                                        recent_frame.sample_rate_hz() as f32,
                                    )
                                };
                                let waveform_64 = if gated {
                                    [0.0_f32; WAVEFORM_SAMPLES_64]
                                } else {
                                    compute_waveform_64(recent_frame.samples())
                                };
                                match shared_for_thread.lock() {
                                    Ok(mut guard) => {
                                        *guard = merged;
                                    }
                                    Err(poisoned) => {
                                        // Lock-poison recovery: the
                                        // mutex was poisoned by an
                                        // earlier panic on the
                                        // consumer side. Recover the
                                        // inner guard and resume
                                        // writing.
                                        let mut guard = poisoned.into_inner();
                                        *guard = merged;
                                    }
                                }
                                match shared_spectrum_64_for_thread.lock() {
                                    Ok(mut guard) => {
                                        *guard = Some(spectrum_64);
                                    }
                                    Err(poisoned) => {
                                        let mut guard = poisoned.into_inner();
                                        *guard = Some(spectrum_64);
                                    }
                                }
                                match shared_waveform_64_for_thread.lock() {
                                    Ok(mut guard) => {
                                        *guard = Some(waveform_64);
                                    }
                                    Err(poisoned) => {
                                        let mut guard = poisoned.into_inner();
                                        *guard = Some(waveform_64);
                                    }
                                }
                                if is_silent_primary
                                    || negotiator.active_source() == IngestSource::SilentFallback
                                {
                                    LoopStep::Backoff(SILENT_FALLBACK_BACKOFF)
                                } else {
                                    LoopStep::Continue
                                }
                            }
                            IngestStatus::Pending | IngestStatus::WouldBlock => {
                                LoopStep::Backoff(WOULD_BLOCK_BACKOFF)
                            }
                            IngestStatus::Closed => LoopStep::Backoff(CLOSED_BACKOFF),
                        }
                    }));

                    match outcome {
                        Ok(LoopStep::Continue) => {}
                        Ok(LoopStep::Backoff(d)) => thread::sleep(d),
                        Err(_panic) => {
                            // Caught panic: don't touch the snapshot
                            // (last-good stays in place per ADR-019
                            // §6), exit the loop. Best-effort
                            // observability emit would go here once
                            // the audio crate has a panic-safe
                            // emission surface; today the crate's
                            // observability module fires per-pull
                            // counters that already cover the
                            // `Closed` outcome the analyser will
                            // observe once the producer exits.
                            break;
                        }
                    }
                }
            })
            .ok();

        AudioRuntimeHandle {
            shared,
            shared_spectrum_64,
            shared_waveform_64,
            channel_pair,
            shutdown_tx: Some(shutdown_tx),
            join,
        }
    }
}

/// Internal control-flow tag for the producer-thread loop body.
///
/// Returned by the per-iteration `catch_unwind` closure so the outer
/// loop can decide whether to back off the negotiator or just
/// continue.
enum LoopStep {
    Continue,
    Backoff(Duration),
}

/// Handle to a spawned audio runtime.
///
/// Owns the producer thread's `JoinHandle` plus a shutdown channel.
/// The Drop impl signals shutdown and best-effort-joins the thread
/// with a 2-second timeout; explicit [`AudioRuntimeHandle::shutdown`]
/// is provided for tests and graceful app exit paths.
pub struct AudioRuntimeHandle {
    shared: Arc<Mutex<AudioUniformSnapshot>>,
    shared_spectrum_64: Arc<Mutex<Option<[f32; SPECTRUM_BANDS_64]>>>,
    shared_waveform_64: Arc<Mutex<Option<[f32; WAVEFORM_SAMPLES_64]>>>,
    channel_pair: AudioChannelPairHandle,
    shutdown_tx: Option<Sender<()>>,
    join: Option<JoinHandle<()>>,
}

impl core::fmt::Debug for AudioRuntimeHandle {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("AudioRuntimeHandle")
            .field("running", &self.join.is_some())
            .field("channel_pair", &self.channel_pair.get_pair())
            .finish_non_exhaustive()
    }
}

impl AudioRuntimeHandle {
    /// Shared snapshot the scheduler-tick consumer reads.
    #[must_use]
    pub fn snapshot_handle(&self) -> Arc<Mutex<AudioUniformSnapshot>> {
        Arc::clone(&self.shared)
    }

    /// Shared live 64-band log-spaced FFT spectrum handle.
    #[must_use]
    pub fn spectrum_64_handle(&self) -> Arc<Mutex<Option<[f32; SPECTRUM_BANDS_64]>>> {
        Arc::clone(&self.shared_spectrum_64)
    }

    /// Read the most recent live 64-band log-spaced FFT spectrum, or `None`
    /// before the first live audio frame has been analysed.
    #[must_use]
    pub fn latest_spectrum_64(&self) -> Option<[f32; SPECTRUM_BANDS_64]> {
        match self.shared_spectrum_64.lock() {
            Ok(guard) => *guard,
            Err(poisoned) => *poisoned.into_inner(),
        }
    }

    /// Shared live 64-sample time-domain waveform handle.
    #[must_use]
    pub fn waveform_64_handle(&self) -> Arc<Mutex<Option<[f32; WAVEFORM_SAMPLES_64]>>> {
        Arc::clone(&self.shared_waveform_64)
    }

    /// Read the most recent live 64-sample time-domain waveform, or `None`
    /// before the first live audio frame has been analysed.
    #[must_use]
    pub fn latest_waveform_64(&self) -> Option<[f32; WAVEFORM_SAMPLES_64]> {
        match self.shared_waveform_64.lock() {
            Ok(guard) => *guard,
            Err(poisoned) => *poisoned.into_inner(),
        }
    }

    /// Lock-free stereo channel-pair selector bound to this runtime.
    #[must_use]
    pub fn channel_pair_handle(&self) -> AudioChannelPairHandle {
        self.channel_pair.clone()
    }

    /// Signal the producer thread to stop and join it.
    ///
    /// The Drop impl already does this on a best-effort basis; the
    /// explicit method is for tests and graceful app-exit paths that
    /// want to observe the join completion.
    pub fn shutdown(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            // Best-effort send: a full channel (capacity 1) means a
            // shutdown is already pending; either way the thread
            // exits on the next loop iteration. A disconnected
            // receiver means the thread already exited.
            let _ = tx.try_send(());
        }
        if let Some(handle) = self.join.take() {
            // Bounded best-effort join: if the producer thread is
            // wedged, don't block app-exit beyond DROP_JOIN_TIMEOUT.
            // Cross-platform `JoinHandle::join` has no timeout API;
            // we approximate by polling `is_finished` (stable since
            // Rust 1.61) on a short cadence and falling through if
            // the timeout expires. The thread is detached on
            // timeout; OS reaps it on process exit.
            let deadline = Instant::now() + DROP_JOIN_TIMEOUT;
            while Instant::now() < deadline {
                if handle.is_finished() {
                    let _ = handle.join();
                    return;
                }
                thread::sleep(Duration::from_millis(10));
            }
            // Timeout: leak the handle (thread continues until
            // process exit). This path indicates a bug — the
            // shutdown signal fired but the thread didn't exit
            // within 2 seconds — and is observable through process
            // tracing.
        }
    }
}

impl Drop for AudioRuntimeHandle {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod runtime_pins {
    //! Evidence: EV-AUDIO-UNIFORM-IPC (T1) — drift pins on the
    //! producer-side audio-analysis runtime composition layer.
    //!
    //! T1 per `docs/43 §15.5`: each test pins a documented
    //! state-machine invariant the [`super::AudioRuntime`] /
    //! [`super::AudioRuntimeHandle`] composition must honour for the
    //! production-bootstrap wave's downstream IPC-emit path (PR 2's
    //! Tauri adapter, PR 3's e2e wire test) to compose correctly.
    //! The cross-seam payload-shape contract is pinned T1 by
    //! `engine/runtime/src/scheduler/ipc.rs` and T2 by
    //! `app/ui-bridge/tests/audio_uniform_payload_round_trip.rs`;
    //! this module pins the producer-side composition.
    //!
    //! Coverage:
    //! - `runtime_with_silent_only_config_produces_zero_snapshots`
    //!   pins the silent-fallback baseline (zero RMS / peak / bands;
    //!   BPM at the `BPM_DEFAULT` 120 floor the silent-frame
    //!   autocorrelation returns).
    //! - `runtime_shutdown_signal_joins_thread_cleanly` pins the
    //!   explicit-shutdown happy path within a bounded timeout.
    //! - `runtime_lock_poisoning_recovers_snapshot_value` pins the
    //!   `lock().unwrap_or_else(|p| p.into_inner())` posture from
    //!   `engine/runtime/src/scheduler/audio.rs:91-106`.
    //! - `runtime_handle_drop_signals_shutdown_implicitly` pins the
    //!   Drop-time best-effort join.
    //! - `runtime_default_input_device_unavailable_falls_back_to_silent`
    //!   pins the [`AudioRuntime::new`] cpal-failure fallback path
    //!   via the `from_primary` test seam.

    use super::*;
    use crate::frame::DEFAULT_SAMPLE_RATE_HZ;
    use crate::observability;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Sleep budget per polling step inside the test asserts. Tuned
    /// to the analyser hop cadence so the producer thread observes a
    /// handful of `Ready` outcomes before the test makes its
    /// snapshot assertion.
    const SETTLE_DURATION: Duration = Duration::from_millis(50);

    /// Polling step duration when waiting for thread exit.
    const POLL_STEP: Duration = Duration::from_millis(5);

    #[test]
    fn runtime_with_silent_only_config_produces_zero_snapshots() {
        let _serialize = observability::test_serialize_lock();
        let primary = SilentSource::new(u32::MAX);
        let runtime = AudioRuntime::from_primary(primary, AudioRuntimeConfig::default());
        let snapshot_handle = runtime.snapshot_handle();
        let handle = runtime.spawn();

        // Let the producer thread observe frames until BPM settles to 120.0.
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut snapshot = *snapshot_handle.lock().unwrap();
        while (snapshot.bpm - 120.0).abs() >= f32::EPSILON && Instant::now() < deadline {
            thread::sleep(POLL_STEP);
            snapshot = *snapshot_handle.lock().unwrap();
        }
        assert_eq!(snapshot.rms, 0.0);
        assert_eq!(snapshot.peak, 0.0);
        for band in snapshot.fft_bands {
            assert_eq!(band, 0.0);
        }
        assert!(
            (snapshot.bpm - 120.0).abs() < f32::EPSILON,
            "expected BPM at 120.0 silent-frame fallback, got {}",
            snapshot.bpm,
        );

        handle.shutdown();
    }

    #[test]
    fn runtime_rms_and_peak_are_computed_over_analysis_window() {
        let _serialize = observability::test_serialize_lock();

        #[derive(Debug)]
        struct ScriptedFrames {
            frames: VecDeque<AudioFrame>,
            pulls: Arc<AtomicU32>,
        }

        impl IngestBoundary for ScriptedFrames {
            fn try_pull(&mut self, out: &mut AudioFrame) -> IngestStatus {
                self.pulls.fetch_add(1, Ordering::Relaxed);
                match self.frames.pop_front() {
                    Some(frame) => {
                        *out = frame;
                        IngestStatus::Ready
                    }
                    None => IngestStatus::Pending,
                }
            }
        }

        let pulls = Arc::new(AtomicU32::new(0));
        let frames = VecDeque::from([
            AudioFrame::new(DEFAULT_SAMPLE_RATE_HZ, 1, vec![1.0; 128]),
            AudioFrame::new(DEFAULT_SAMPLE_RATE_HZ, 1, vec![0.0; 128]),
        ]);
        let runtime = AudioRuntime::from_primary(
            ScriptedFrames {
                frames,
                pulls: Arc::clone(&pulls),
            },
            AudioRuntimeConfig::default(),
        );
        let snapshot_handle = runtime.snapshot_handle();
        let handle = runtime.spawn();

        let deadline = Instant::now() + Duration::from_secs(1);
        while pulls.load(Ordering::Relaxed) < 3 && Instant::now() < deadline {
            thread::sleep(POLL_STEP);
        }
        assert!(
            pulls.load(Ordering::Relaxed) >= 3,
            "runtime did not consume the scripted frames",
        );

        let snapshot = *snapshot_handle.lock().unwrap();
        let expected_rms = std::f32::consts::FRAC_1_SQRT_2;
        assert!(
            (snapshot.rms - expected_rms).abs() < 1e-5,
            "expected windowed RMS {expected_rms}, got {}",
            snapshot.rms,
        );
        assert_eq!(snapshot.peak, 1.0);

        handle.shutdown();
    }

    #[test]
    fn runtime_shutdown_signal_joins_thread_cleanly() {
        let _serialize = observability::test_serialize_lock();
        let primary = SilentSource::new(u32::MAX);
        let runtime = AudioRuntime::from_primary(primary, AudioRuntimeConfig::default());
        let handle = runtime.spawn();

        // Capture the inner JoinHandle's finished-state polling via
        // an explicit shutdown call; the call returns once the
        // thread is joined or the 2-second drop-timeout expires.
        let start = Instant::now();
        handle.shutdown();
        let elapsed = start.elapsed();

        // 2-second drop-timeout is the ceiling; the silent-only
        // runtime should exit well under 100ms.
        assert!(
            elapsed < Duration::from_millis(500),
            "shutdown took {elapsed:?}, expected < 500ms",
        );
    }

    #[test]
    fn runtime_lock_poisoning_recovers_snapshot_value() {
        let _serialize = observability::test_serialize_lock();
        let primary = SilentSource::new(u32::MAX);
        let runtime = AudioRuntime::from_primary(primary, AudioRuntimeConfig::default());
        let shared = runtime.snapshot_handle();

        // Seed a non-zero sentinel before poisoning so recovery must actively
        // overwrite it with the new silent-frame snapshot (not pass on no-op).
        let poison_target = Arc::clone(&shared);
        let poisoner = thread::spawn(move || {
            let mut guard = poison_target.lock().unwrap();
            guard.rms = 0.77;
            guard.peak = 0.88;
            panic!("intentional poison for runtime lock-poison recovery test");
        });
        // Wait for the panicking thread to drop the guard.
        let _ = poisoner.join();
        assert!(shared.is_poisoned(), "expected mutex to be poisoned");

        // Now spawn the runtime; its first Ready outcome should
        // recover the poison and overwrite the sentinel with a fresh snapshot.
        let handle = runtime.spawn();
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut snapshot = match shared.lock() {
            Ok(g) => *g,
            Err(p) => *p.into_inner(),
        };
        while snapshot.rms != 0.0 && Instant::now() < deadline {
            thread::sleep(POLL_STEP);
            snapshot = match shared.lock() {
                Ok(g) => *g,
                Err(p) => *p.into_inner(),
            };
        }
        assert_eq!(snapshot.rms, 0.0);
        assert_eq!(snapshot.peak, 0.0);

        handle.shutdown();
    }

    #[test]
    fn runtime_handle_drop_signals_shutdown_implicitly() {
        let _serialize = observability::test_serialize_lock();

        // Use a flag wired through a custom IngestBoundary impl to
        // confirm the producer thread observed shutdown by counting
        // try_pull invocations and asserting they stop after drop.
        #[derive(Debug)]
        struct CountingSilent {
            pulls: Arc<std::sync::atomic::AtomicU32>,
        }

        impl IngestBoundary for CountingSilent {
            fn try_pull(&mut self, out: &mut AudioFrame) -> IngestStatus {
                self.pulls.fetch_add(1, Ordering::Relaxed);
                *out = AudioFrame::new(DEFAULT_SAMPLE_RATE_HZ, 1, vec![0.0; 128]);
                let status = IngestStatus::Ready;
                observability::record_pull_outcome(&status, 128);
                status
            }
        }

        let pulls = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let primary = CountingSilent {
            pulls: Arc::clone(&pulls),
        };
        let runtime = AudioRuntime::from_primary(primary, AudioRuntimeConfig::default());
        let handle = runtime.spawn();

        thread::sleep(SETTLE_DURATION);
        let pulls_pre_drop = pulls.load(Ordering::Relaxed);
        assert!(
            pulls_pre_drop > 0,
            "expected at least one pull before drop, got {pulls_pre_drop}",
        );

        // Drop without explicit shutdown.
        drop(handle);

        // Poll for the pull counter to stabilise (thread has exited).
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut last = pulls.load(Ordering::Relaxed);
        let mut stable_for = Duration::ZERO;
        let mut stabilised = false;
        while Instant::now() < deadline {
            thread::sleep(POLL_STEP);
            let now = pulls.load(Ordering::Relaxed);
            if now == last {
                stable_for += POLL_STEP;
                if stable_for >= Duration::from_millis(50) {
                    stabilised = true;
                    break;
                }
            } else {
                stable_for = Duration::ZERO;
                last = now;
            }
        }
        assert!(
            stabilised,
            "pull counter never stabilised after drop; thread didn't exit (last={last})",
        );
    }

    #[test]
    fn runtime_default_input_device_unavailable_falls_back_to_silent() {
        let _serialize = observability::test_serialize_lock();

        // The production AudioRuntime::new() path tries cpal first
        // and falls back to SilentSource on error. We exercise the
        // fallback path directly via the from_primary test seam
        // with a SilentSource — the same construction
        // AudioRuntime::new() takes when try_default_input() fails.
        // This pins the silent-fallback path's runnability without
        // depending on the test environment's cpal device state.
        let runtime =
            AudioRuntime::from_primary(SilentSource::new(u32::MAX), AudioRuntimeConfig::default());
        let snapshot_handle = runtime.snapshot_handle();
        let handle = runtime.spawn();

        let deadline = Instant::now() + Duration::from_secs(1);
        let mut snapshot = match snapshot_handle.lock() {
            Ok(g) => *g,
            Err(p) => *p.into_inner(),
        };
        while (snapshot.bpm - 120.0).abs() >= f32::EPSILON && Instant::now() < deadline {
            thread::sleep(POLL_STEP);
            snapshot = match snapshot_handle.lock() {
                Ok(g) => *g,
                Err(p) => *p.into_inner(),
            };
        }
        assert_eq!(snapshot.rms, 0.0);
        assert!((snapshot.bpm - 120.0).abs() < f32::EPSILON);

        handle.shutdown();
    }

    #[test]
    fn runtime_config_defaults_match_component_baselines() {
        let cfg = AudioRuntimeConfig::default();
        assert_eq!(cfg.bpm_window, 8);
        assert_eq!(cfg.criteria, IngestModeCriteria::default());
        assert_eq!(cfg.input_gain_linear, 1.0);
        assert_eq!(cfg.channel_pair.get_pair(), (0, 1));
    }

    #[test]
    fn runtime_config_invalid_bpm_window_falls_back_to_default() {
        // Window 0 is rejected by BpmEstimator::with_window; the
        // runtime falls back to BpmEstimator::new (default 8).
        let cfg = AudioRuntimeConfig {
            bpm_window: 0,
            criteria: IngestModeCriteria::default(),
            input_gain_linear: 1.0,
            ..AudioRuntimeConfig::default()
        };
        let runtime = AudioRuntime::from_primary(SilentSource::new(1), cfg);
        assert_eq!(runtime.estimator.window(), 8);
    }

    #[test]
    fn runtime_applies_non_unity_input_gain_before_analysis() {
        let _serialize = observability::test_serialize_lock();

        #[derive(Debug)]
        struct OneShotFrame {
            frame: Option<AudioFrame>,
            pulls: Arc<AtomicU32>,
        }

        impl IngestBoundary for OneShotFrame {
            fn try_pull(&mut self, out: &mut AudioFrame) -> IngestStatus {
                self.pulls.fetch_add(1, Ordering::Relaxed);
                match self.frame.take() {
                    Some(frame) => {
                        *out = frame;
                        IngestStatus::Ready
                    }
                    None => IngestStatus::Pending,
                }
            }
        }

        let pulls = Arc::new(AtomicU32::new(0));
        let tap = crate::pcm_tap::PcmTap::new(48_000);
        let cfg = AudioRuntimeConfig {
            input_gain_linear: 2.0,
            pcm_tap: Some(tap.clone()),
            ..AudioRuntimeConfig::default()
        };
        let runtime = AudioRuntime::from_primary(
            OneShotFrame {
                frame: Some(AudioFrame::new(DEFAULT_SAMPLE_RATE_HZ, 1, vec![0.25; 128])),
                pulls: Arc::clone(&pulls),
            },
            cfg,
        );
        let snapshot_handle = runtime.snapshot_handle();
        let handle = runtime.spawn();

        let deadline = Instant::now() + Duration::from_secs(1);
        while pulls.load(Ordering::Relaxed) < 2 && Instant::now() < deadline {
            thread::sleep(POLL_STEP);
        }
        assert!(pulls.load(Ordering::Relaxed) >= 2);

        let snapshot = *snapshot_handle.lock().unwrap();
        assert!(
            (snapshot.rms - 0.5).abs() < 1e-5,
            "expected gained RMS 0.5, got {}",
            snapshot.rms
        );
        assert!(
            (snapshot.peak - 0.5).abs() < 1e-5,
            "expected gained peak 0.5, got {}",
            snapshot.peak
        );
        // The broadcast tap gets the frame as captured (before the gain),
        // mono copied to stereo.
        let mut tapped = vec![0.0_f32; 128 * 2];
        assert_eq!(tap.pop_into(&mut tapped), 128);
        assert!(tapped.iter().all(|&v| (v - 0.25).abs() < 1e-6));

        handle.shutdown();
    }

    #[test]
    fn noise_gate_zeroes_levels_below_threshold_and_keeps_tempo() {
        // Audit 2026-11-28: the stored threshold gated nothing.
        let loud = AudioUniformSnapshot {
            bpm: 128.0,
            rms: 0.30,
            peak: 0.60,
            fft_bands: [0.5; crate::uniforms::FFT_BAND_COUNT],
            ..AudioUniformSnapshot::default()
        };
        let quiet = AudioUniformSnapshot { rms: 0.05, ..loud };
        let gated = super::apply_noise_gate(quiet, 0.10);
        assert_eq!((gated.rms, gated.peak), (0.0, 0.0));
        assert!(gated.fft_bands.iter().all(|v| *v == 0.0));
        assert_eq!(gated.bpm, 128.0, "tempo survives the gate");
        assert_eq!(
            super::apply_noise_gate(loud, 0.10),
            loud,
            "above threshold: unchanged"
        );
        assert_eq!(
            super::apply_noise_gate(quiet, 0.0),
            quiet,
            "threshold 0 disables the gate"
        );

        let handle = super::AudioThresholdHandle::default();
        assert_eq!(handle.get(), 0.0);
        handle.set(1.7);
        assert_eq!(handle.get(), 1.0);
        handle.set(f32::NAN);
        assert_eq!(handle.get(), 0.0);
    }

    #[test]
    fn live_input_gain_handle_updates_sanitizes_and_reads_atomically() {
        let gain = AudioInputGainHandle::default();
        assert_eq!(gain.get_linear(), 1.0);
        gain.set_linear(2.5);
        assert!((gain.get_linear() - 2.5).abs() < 1e-6);
        gain.set_linear(f32::NAN);
        assert_eq!(gain.get_linear(), 1.0);
        gain.set_linear(-3.0);
        assert_eq!(gain.get_linear(), 1.0);
    }
}
