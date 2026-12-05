// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Broadcast audio clock (milestone 3b).
//!
//! The live capture source pushes PCM into [`BroadcastAudio::tap`] (see
//! `chromaticity_audio::pcm_tap`). A dedicated thread drains it in
//! [`BLOCK_FRAMES`] blocks on its own 10 ms clock, routes the block to the
//! live source's bus of the 4-bus [`BroadcastMixer`] (system audio → the
//! `master` bus, any other input → `mic`), and appends the mixed stereo
//! output to every registered program sink ([`BroadcastAudio::add_sink`]):
//! one ring per consumer (recorder, replay, stream), so each drains at its
//! own pace. The mixer's meters therefore reflect real
//! audio; the previous scheduler-tick feed (a constant block of the scalar
//! RMS) is gone.
//!
//! Latency is bounded on the input side: when more than [`TRIM_ABOVE`]
//! frames are waiting (the capture side ran ahead, e.g. after a stall) the
//! oldest are dropped down to [`TRIM_KEEP`]. The device clock and this
//! thread's clock drift slowly apart; that shows up as occasional
//! underruns (padded with silence) or trims, both counted. Steering the
//! resampler ratio to absorb drift is a later step.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use chromaticity_audio::cpal_source::SYSTEM_AUDIO_PREFERENCE;
use chromaticity_audio::mixer::{BroadcastMixer, BusId};
use chromaticity_audio::pcm_tap::{BROADCAST_RATE_HZ, PcmTap};
use chromaticity_audio::runtime::{AudioRuntime, AudioRuntimeConfig, AudioRuntimeHandle};
use tauri::{AppHandle, Manager};

/// Frames per mixer block: 10 ms at [`BROADCAST_RATE_HZ`].
pub const BLOCK_FRAMES: usize = (BROADCAST_RATE_HZ / 100) as usize;

/// Input backlog (frames) above which the oldest input is dropped: 50 ms.
pub const TRIM_ABOVE: usize = BLOCK_FRAMES * 5;

/// Input backlog kept after a trim: 20 ms.
pub const TRIM_KEEP: usize = BLOCK_FRAMES * 2;

/// Capture-side ring: half a second.
const TAP_FRAMES: usize = (BROADCAST_RATE_HZ / 2) as usize;

/// How much mixed program audio is kept for Save Replay: the 15 s replay
/// window plus slack.
pub const REPLAY_AUDIO_WINDOW: Duration = Duration::from_secs(16);

/// Length of one mixer block.
const BLOCK_DURATION: Duration = Duration::from_millis(10);

/// A mixed block and the clock time at which it ends.
#[derive(Debug)]
struct ReplayBlock {
    end: Instant,
    samples: Box<[f32]>,
}

/// Tap fill the drift controller steers towards: 20 ms.
pub const DRIFT_TARGET_FRAMES: f64 = (BLOCK_FRAMES * 2) as f64;

/// Largest ratio correction the controller applies: ±2000 ppm, well beyond
/// real crystal tolerances (tens of ppm) and inaudible as pitch.
const DRIFT_MAX_CORRECTION: f64 = 0.002;

/// Proportional drift control: the tap's fill (smoothed over about a
/// second) is driven to [`DRIFT_TARGET_FRAMES`] by nudging the capture
/// resampler's ratio so the error would clear in about five seconds. Two
/// clocks a few ppm apart then never meet the trim or underrun limits.
#[derive(Debug, Clone)]
pub struct DriftController {
    fill_ema: f64,
    primed: bool,
}

impl Default for DriftController {
    fn default() -> Self {
        Self {
            fill_ema: DRIFT_TARGET_FRAMES,
            primed: false,
        }
    }
}

impl DriftController {
    /// Smoothing per 10 ms block: a one-second time constant.
    const EMA_ALPHA: f64 = 0.01;
    /// Seconds over which a fill error is corrected.
    const CORRECT_SECS: f64 = 5.0;

    /// Feed the fill after a block (frames); returns the relative ratio
    /// for the capture resampler (below 1 when the fill is too high).
    pub fn update(&mut self, fill_frames: usize) -> f64 {
        let fill = fill_frames as f64;
        if self.primed {
            self.fill_ema += Self::EMA_ALPHA * (fill - self.fill_ema);
        } else {
            self.fill_ema = fill;
            self.primed = true;
        }
        let error_secs = (self.fill_ema - DRIFT_TARGET_FRAMES) / f64::from(BROADCAST_RATE_HZ);
        let correction =
            (error_secs / Self::CORRECT_SECS).clamp(-DRIFT_MAX_CORRECTION, DRIFT_MAX_CORRECTION);
        1.0 - correction
    }
}

/// Program-sink ring: half a second.
const SINK_FRAMES: usize = (BROADCAST_RATE_HZ / 2) as usize;

const BUS_MASTER: u8 = 0;
const BUS_MIC: u8 = 1;

/// Explicit lifecycle state machine for the optional secondary microphone
/// capture stream owned by [`BroadcastAudio`].
#[derive(Debug, Default)]
pub enum SecondaryMicCaptureState {
    /// No secondary microphone capture stream is active.
    #[default]
    Idle,
    /// Actively capturing secondary microphone audio into the `mic` bus tap via
    /// a dedicated [`AudioRuntimeHandle`].
    Capturing {
        device_name: String,
        _runtime: Box<AudioRuntimeHandle>,
    },
}

impl SecondaryMicCaptureState {
    /// Deterministic lowercase state label for diagnostics.
    #[must_use]
    pub const fn state_name(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Capturing { .. } => "capturing",
        }
    }

    /// Active secondary microphone device name, if capturing.
    #[must_use]
    pub fn device_name(&self) -> Option<&str> {
        match self {
            Self::Idle => None,
            Self::Capturing { device_name, .. } => Some(device_name.as_str()),
        }
    }
}

/// Shared broadcast-audio state held by `AppState`.
#[derive(Debug)]
pub struct BroadcastAudio {
    /// Captured PCM at 48 kHz stereo, filled by the audio runtime.
    pub tap: PcmTap,
    /// Optional secondary microphone PCM tap mixed simultaneously alongside
    /// the primary `MasterAudio` tap.
    mic_tap: Mutex<Option<PcmTap>>,
    /// Explicit capture lifecycle owning the secondary microphone runtime.
    mic_capture: Mutex<SecondaryMicCaptureState>,
    sinks: Mutex<Vec<(u64, PcmTap)>>,
    replay: Mutex<std::collections::VecDeque<ReplayBlock>>,
    replay_window_secs: AtomicU64,
    drift: Mutex<DriftController>,
    steering: AtomicBool,
    ratio_ppm: std::sync::atomic::AtomicI64,
    next_sink: AtomicU64,
    source_bus: AtomicU8,
    trimmed_frames: AtomicU64,
    blocks: AtomicU64,
}

impl Default for BroadcastAudio {
    fn default() -> Self {
        Self::new()
    }
}

impl BroadcastAudio {
    /// Empty rings; the live source starts on the `master` bus.
    #[must_use]
    pub fn new() -> Self {
        Self {
            tap: PcmTap::new_steerable(TAP_FRAMES),
            mic_tap: Mutex::new(None),
            mic_capture: Mutex::new(SecondaryMicCaptureState::Idle),
            sinks: Mutex::new(Vec::new()),
            replay: Mutex::new(std::collections::VecDeque::new()),
            replay_window_secs: AtomicU64::new(REPLAY_AUDIO_WINDOW.as_secs()),
            drift: Mutex::new(DriftController::default()),
            steering: AtomicBool::new(true),
            ratio_ppm: std::sync::atomic::AtomicI64::new(0),
            next_sink: AtomicU64::new(1),
            source_bus: AtomicU8::new(BUS_MASTER),
            trimmed_frames: AtomicU64::new(0),
            blocks: AtomicU64::new(0),
        }
    }

    /// A plain pass-through tap with drift steering off, so tests of the
    /// mixing, routing and replay logic see bit-exact samples.
    #[cfg(test)]
    fn unsteered() -> Self {
        let mut audio = Self::new();
        audio.tap = PcmTap::new(TAP_FRAMES);
        audio.steering.store(false, Ordering::Relaxed);
        audio
    }

    /// Register a program sink: a ring that receives every mixed block
    /// from now on. Returns its id (for [`Self::remove_sink`]) and the ring.
    pub fn add_sink(&self) -> (u64, PcmTap) {
        let id = self.next_sink.fetch_add(1, Ordering::Relaxed);
        let ring = PcmTap::new(SINK_FRAMES);
        self.lock_sinks().push((id, ring.clone()));
        (id, ring)
    }

    /// Stop feeding the sink `id`.
    pub fn remove_sink(&self, id: u64) {
        self.lock_sinks().retain(|(sink, _)| *sink != id);
    }

    fn lock_sinks(&self) -> std::sync::MutexGuard<'_, Vec<(u64, PcmTap)>> {
        match self.sinks.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }

    /// Configure the audio replay retention window in seconds (`5..=120` s,
    /// stored with 1 s of slack) and immediately prune blocks older than the
    /// new window.
    pub fn set_replay_duration_secs(&self, duration_secs: u32) {
        let window_secs = u64::from(duration_secs.clamp(5, 120)).saturating_add(1);
        self.replay_window_secs
            .store(window_secs, Ordering::Relaxed);
        let window = Duration::from_secs(window_secs);
        let mut replay = match self.replay.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if let Some(latest_end) = replay.back().map(|b| b.end) {
            while replay
                .front()
                .is_some_and(|b| latest_end.saturating_duration_since(b.end) > window)
            {
                replay.pop_front();
            }
        }
    }

    /// `frames` stereo frames of program audio starting at clock time
    /// `from`, from the replay history (interleaved, 48 kHz). Each block
    /// is placed by its own clock time, so the result lines up with frames
    /// stamped on the same clock; anything the history does not cover is
    /// silence.
    #[must_use]
    pub fn replay_window(&self, from: Instant, frames: usize) -> Vec<f32> {
        let mut out = vec![0.0_f32; frames * 2];
        let replay = match self.replay.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let rate = f64::from(BROADCAST_RATE_HZ);
        for block in replay.iter() {
            let start = block.end.checked_sub(BLOCK_DURATION).unwrap_or(block.end);
            // Signed offset of the block start from `from`, in frames.
            let offset = match start.checked_duration_since(from) {
                Some(d) => (d.as_secs_f64() * rate).round() as i64,
                None => -((from.duration_since(start).as_secs_f64() * rate).round() as i64),
            };
            for (j, pair) in block.samples.chunks_exact(2).enumerate() {
                let idx = offset + j as i64;
                if idx >= 0 && (idx as usize) < frames {
                    let at = idx as usize * 2;
                    out[at] = pair[0];
                    out[at + 1] = pair[1];
                }
            }
        }
        out
    }

    /// Route the live source by its device preference: system audio to
    /// the `master` bus, any other input (mic, line-in, named device) to
    /// `mic`.
    pub fn set_source_for_preference(&self, preference: Option<&str>) {
        let bus = if preference == Some(SYSTEM_AUDIO_PREFERENCE) {
            BUS_MASTER
        } else {
            BUS_MIC
        };
        self.source_bus.store(bus, Ordering::Relaxed);
    }

    /// The bus the live source currently feeds.
    #[must_use]
    pub fn source_bus(&self) -> BusId {
        match self.source_bus.load(Ordering::Relaxed) {
            BUS_MIC => BusId::Microphone,
            _ => BusId::MasterAudio,
        }
    }

    /// Attach a secondary microphone [`PcmTap`] so [`Self::step`] mixes both
    /// `BusId::MasterAudio` (primary tap) and `BusId::Microphone` (secondary
    /// tap) simultaneously into the program output.
    pub fn set_secondary_mic_tap(&self, tap: PcmTap) {
        let mut guard = match self.mic_tap.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        *guard = Some(tap);
    }

    /// Detach any active secondary microphone [`PcmTap`].
    pub fn clear_secondary_mic_tap(&self) {
        let mut guard = match self.mic_tap.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        *guard = None;
    }

    /// Return a cloned handle to the active secondary microphone tap, if any.
    #[must_use]
    pub fn secondary_mic_tap(&self) -> Option<PcmTap> {
        let guard = match self.mic_tap.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.clone()
    }

    /// Return the active secondary microphone device name, if capturing.
    #[must_use]
    pub fn secondary_mic_device(&self) -> Option<String> {
        let guard = match self.mic_capture.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.device_name().map(str::to_owned)
    }

    /// Return the deterministic lowercase secondary microphone capture state
    /// (`"idle"` or `"capturing"`).
    #[must_use]
    pub fn secondary_mic_state_name(&self) -> &'static str {
        let guard = match self.mic_capture.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.state_name()
    }

    /// Attach a dedicated secondary microphone capture runtime feeding
    /// [`Self::set_secondary_mic_tap`], or detach cleanly when `device_name`
    /// is `None` (or whitespace-only).
    ///
    /// Any previous secondary microphone runtime is shut down and joined
    /// outside the mutex lock so callers never block other audio threads.
    pub fn attach_secondary_mic_device(
        &self,
        device_name: Option<String>,
    ) -> Result<Option<String>, String> {
        let normalized = device_name
            .map(|raw| raw.trim().to_owned())
            .filter(|s| !s.is_empty());

        let Some(name) = normalized else {
            self.clear_secondary_mic_tap();
            let prev = {
                let mut guard = match self.mic_capture.lock() {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
                std::mem::replace(&mut *guard, SecondaryMicCaptureState::Idle)
            };
            drop(prev);
            return Ok(None);
        };

        if name.chars().any(char::is_control) {
            return Err(
                "secondary microphone device name must not contain control characters".to_owned(),
            );
        }

        let mic_tap = PcmTap::new(TAP_FRAMES);
        let config = AudioRuntimeConfig {
            pcm_tap: Some(mic_tap.clone()),
            ..AudioRuntimeConfig::default()
        };
        let runtime = AudioRuntime::with_preferred_device(Some(&name), config);
        let handle = runtime.spawn();

        self.set_secondary_mic_tap(mic_tap);
        let prev = {
            let mut guard = match self.mic_capture.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            std::mem::replace(
                &mut *guard,
                SecondaryMicCaptureState::Capturing {
                    device_name: name.clone(),
                    _runtime: Box::new(handle),
                },
            )
        };
        drop(prev);

        Ok(Some(name))
    }

    /// Turn clock-drift steering on or off (on by default).
    pub fn set_drift_steering(&self, on: bool) {
        self.steering.store(on, Ordering::Relaxed);
        if !on {
            self.tap.set_ratio_relative(1.0);
            self.ratio_ppm.store(0, Ordering::Relaxed);
        }
    }

    /// Current drift correction applied to the capture resampler, in ppm.
    #[must_use]
    pub fn drift_correction_ppm(&self) -> i64 {
        self.ratio_ppm.load(Ordering::Relaxed)
    }

    /// Input frames dropped to bound latency.
    #[must_use]
    pub fn trimmed_frames(&self) -> u64 {
        self.trimmed_frames.load(Ordering::Relaxed)
    }

    /// Mixer blocks processed.
    #[must_use]
    pub fn blocks(&self) -> u64 {
        self.blocks.load(Ordering::Relaxed)
    }

    /// One mixer block: drain [`BLOCK_FRAMES`] from the tap (silence where
    /// it runs dry), mix it on the live source's bus, append the result to
    /// every program sink. `input` / `output` are scratch buffers of
    /// `BLOCK_FRAMES * 2` samples.
    pub fn step(&self, mixer: &Mutex<BroadcastMixer>, input: &mut [f32], output: &mut [f32]) {
        self.step_at(Instant::now(), mixer, input, output);
    }

    /// [`Self::step`] for the block that ends at clock time `end` (the
    /// broadcast thread passes its schedule, so blocks mixed back to back
    /// after a stall still get their own times in the replay history).
    pub fn step_at(
        &self,
        end: Instant,
        mixer: &Mutex<BroadcastMixer>,
        input: &mut [f32],
        output: &mut [f32],
    ) {
        let trimmed = self.tap.trim(TRIM_ABOVE, TRIM_KEEP);
        if trimmed > 0 {
            self.trimmed_frames
                .fetch_add(trimmed as u64, Ordering::Relaxed);
        }
        self.tap.pop_into(input);
        if self.steering.load(Ordering::Relaxed) {
            let fill = self.tap.stats().buffered_frames;
            let ratio = match self.drift.lock() {
                Ok(mut g) => g.update(fill),
                Err(p) => p.into_inner().update(fill),
            };
            self.tap.set_ratio_relative(ratio);
            self.ratio_ppm
                .store(((ratio - 1.0) * 1e6).round() as i64, Ordering::Relaxed);
        }
        let primary_bus = self.source_bus();
        let mut mic_buf = [0.0_f32; BLOCK_FRAMES * 2];
        let mic_active = if primary_bus == BusId::MasterAudio {
            if let Some(mic_tap) = self.secondary_mic_tap() {
                let mic_trimmed = mic_tap.trim(TRIM_ABOVE, TRIM_KEEP);
                if mic_trimmed > 0 {
                    self.trimmed_frames
                        .fetch_add(mic_trimmed as u64, Ordering::Relaxed);
                }
                let mic_len = input.len().min(mic_buf.len());
                mic_tap.pop_into(&mut mic_buf[..mic_len]);
                Some(mic_len)
            } else {
                None
            }
        } else {
            None
        };
        {
            let mut mixer = match mixer.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            if let Some(mic_len) = mic_active {
                mixer.mix_stereo_block(
                    &[
                        (BusId::MasterAudio, &*input),
                        (BusId::Microphone, &mic_buf[..mic_len]),
                    ],
                    output,
                );
            } else {
                mixer.mix_stereo_block(&[(primary_bus, &*input)], output);
            }
        }
        {
            let mut sinks = self.lock_sinks();
            // A sink whose consumer is gone (dropped without
            // `remove_sink`) is held only here: stop feeding it.
            sinks.retain(|(_, sink)| sink.is_shared());
            for (_, sink) in sinks.iter() {
                sink.push(BROADCAST_RATE_HZ, 2, output);
            }
        }
        {
            let mut replay = match self.replay.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            replay.push_back(ReplayBlock {
                end,
                samples: output.into(),
            });
            let window = Duration::from_secs(self.replay_window_secs.load(Ordering::Relaxed));
            while replay
                .front()
                .is_some_and(|b| end.saturating_duration_since(b.end) > window)
            {
                replay.pop_front();
            }
        }
        self.blocks.fetch_add(1, Ordering::Relaxed);
    }
}

/// Best-effort join timeout for the broadcast-audio thread on shutdown/drop.
const BROADCAST_AUDIO_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Polling cadence inside [`BroadcastAudioHandle::shutdown`].
const BROADCAST_AUDIO_JOIN_POLL_STEP: Duration = Duration::from_millis(10);

/// Drop-guarded handle owning the spawned broadcast-audio thread and its
/// shutdown signal (R-M5).
pub struct BroadcastAudioHandle {
    join: Option<JoinHandle<()>>,
    shutdown: Arc<AtomicBool>,
}

impl std::fmt::Debug for BroadcastAudioHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BroadcastAudioHandle")
            .field("running", &self.join.is_some())
            .field("shutdown_signalled", &self.shutdown.load(Ordering::Acquire))
            .finish()
    }
}

impl BroadcastAudioHandle {
    /// Wrap a spawned broadcast-audio thread and its shutdown flag.
    #[must_use]
    pub fn new(join: JoinHandle<()>, shutdown: Arc<AtomicBool>) -> Self {
        Self {
            join: Some(join),
            shutdown,
        }
    }

    /// Borrow the shutdown flag observed by the thread.
    #[must_use]
    pub fn shutdown_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.shutdown)
    }

    /// Signal the broadcast-audio thread to exit and perform a bounded join.
    /// Idempotent when called more than once.
    pub fn shutdown(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(handle) = self.join.take() {
            let deadline = Instant::now() + BROADCAST_AUDIO_JOIN_TIMEOUT;
            while Instant::now() < deadline {
                if handle.is_finished() {
                    let _ = handle.join();
                    return;
                }
                std::thread::sleep(BROADCAST_AUDIO_JOIN_POLL_STEP);
            }
        }
    }
}

impl Drop for BroadcastAudioHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Run [`BroadcastAudio::step`] every 10 ms until `shutdown` is set. A
/// late wake-up runs the missed blocks back to back, up to 50 ms; beyond
/// that the clock resynchronises (the gap is padded by the sinks).
///
/// # Errors
///
/// Returns the spawn error if the thread cannot be created.
pub fn spawn(app: AppHandle, shutdown: Arc<AtomicBool>) -> std::io::Result<BroadcastAudioHandle> {
    let shutdown_for_thread = Arc::clone(&shutdown);
    let join = std::thread::Builder::new()
        .name("chromaticity-broadcast-audio".into())
        .spawn(move || {
            let period = Duration::from_millis(10);
            let mut input = vec![0.0_f32; BLOCK_FRAMES * 2];
            let mut output = vec![0.0_f32; BLOCK_FRAMES * 2];
            let mut next = Instant::now() + period;
            let log_stats = std::env::var("CHROMA_AUDIO_STATS").is_ok_and(|v| v == "1");
            let mut next_log = Instant::now() + Duration::from_secs(5);
            while !shutdown_for_thread.load(Ordering::Acquire) {
                if log_stats && Instant::now() >= next_log {
                    next_log += Duration::from_secs(5);
                    let state = app.state::<crate::state::AppState>();
                    log_stats_line(&state.broadcast_audio, &state.broadcast_mixer);
                }
                let now = Instant::now();
                if let Some(wait) = next.checked_duration_since(now) {
                    std::thread::sleep(wait);
                    continue;
                }
                if now.duration_since(next) > period * 5 {
                    next = now;
                }
                let state = app.state::<crate::state::AppState>();
                state.broadcast_audio.step_at(
                    next,
                    &state.broadcast_mixer,
                    &mut input,
                    &mut output,
                );
                next += period;
            }
        })?;
    Ok(BroadcastAudioHandle::new(join, shutdown))
}

/// One `CHROMA_AUDIO_STATS=1` line: tap counters and the live meters.
fn log_stats_line(audio: &BroadcastAudio, mixer: &Mutex<BroadcastMixer>) {
    let tap = audio.tap.stats();
    let (bus, master) = {
        let m = match mixer.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        (m.bus_meter(audio.source_bus()), m.master_meter())
    };
    let db = |v: f32| {
        if v > 0.0 {
            20.0 * v.log10()
        } else {
            f32::NEG_INFINITY
        }
    };
    eprintln!(
        "[chromaticity-shell] broadcast audio: source {} Hz on {:?}, in {} / out {} frames, buffered {} frames, underrun {}, overflow {}, trimmed {}, dropped input {}, drift correction {} ppm; bus peak {:.1} dBFS, master peak {:.1} / rms {:.1} dBFS, {} blocks",
        tap.source_rate_hz,
        audio.source_bus(),
        tap.input_frames,
        tap.output_frames,
        tap.buffered_frames,
        tap.underrun_frames,
        tap.overflow_frames,
        audio.trimmed_frames(),
        tap.dropped_input_frames,
        audio.drift_correction_ppm(),
        bus.map_or(f32::NEG_INFINITY, |b| db(b.left_peak.max(b.right_peak))),
        db(master.left_peak.max(master.right_peak)),
        db(master.left_rms.max(master.right_rms)),
        audio.blocks(),
    );
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod tests {
    //! Evidence: EV-AUDIO-ROUTING-MATRIX (T1) — broadcast audio mixer clock,
    //! drift steering, sink routing, and Drop-guarded thread shutdown.

    use super::*;
    use chromaticity_audio::mixer::BusConfig;

    fn tone(frames: usize) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| {
                let v = 0.25 * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 48_000.0).sin();
                [v, v]
            })
            .collect()
    }

    fn run_block(audio: &BroadcastAudio, mixer: &Mutex<BroadcastMixer>) -> Vec<f32> {
        let (id, sink) = audio.add_sink();
        let mut input = vec![0.0; BLOCK_FRAMES * 2];
        let mut output = vec![0.0; BLOCK_FRAMES * 2];
        audio.step(mixer, &mut input, &mut output);
        audio.remove_sink(id);
        let mut program = vec![0.0; BLOCK_FRAMES * 2];
        assert_eq!(sink.pop_into(&mut program), BLOCK_FRAMES);
        program
    }

    #[test]
    fn replay_window_places_blocks_by_their_clock_time() {
        let audio = BroadcastAudio::unsteered();
        let mixer = Mutex::new(BroadcastMixer::new(48_000));
        let t0 = Instant::now();
        let mut input = vec![0.0; BLOCK_FRAMES * 2];
        let mut output = vec![0.0; BLOCK_FRAMES * 2];
        // Ten blocks, each a constant value k, ending at t0 + (k + 1) * 10 ms.
        for k in 0..10u64 {
            audio
                .tap
                .push(48_000, 2, &vec![k as f32 * 0.01; BLOCK_FRAMES * 2]);
            audio.step_at(
                t0 + Duration::from_millis(10 * (k + 1)),
                &mixer,
                &mut input,
                &mut output,
            );
        }
        // 30 ms starting 25 ms in: half of block 2, all of 3 and 4, half of 5.
        let w = audio.replay_window(t0 + Duration::from_millis(25), 1_440);
        assert_eq!(w.len(), 1_440 * 2);
        let at = |frame: usize| w[frame * 2];
        assert!((at(0) - 0.02).abs() < 1e-6);
        assert!((at(239) - 0.02).abs() < 1e-6);
        assert!((at(240) - 0.03).abs() < 1e-6);
        assert!((at(1_200) - 0.05).abs() < 1e-6);
        // Before the history starts: silence, then block 0.
        let early = audio.replay_window(t0 - Duration::from_millis(5), 480);
        assert!(early[..240 * 2].iter().all(|&v| v == 0.0));
        assert!((early[240 * 2] - 0.0).abs() < 1e-6 && early.len() == 960);
    }

    /// A device clock `ppm` off nominal, delivering 512-frame callbacks,
    /// against the 10 ms mixer clock for `secs` simulated seconds. Returns
    /// (trimmed, underrun frames) counted after the first 60 s, and the
    /// final fill.
    fn simulate_drift(ppm: f64, secs: u64, steering: bool) -> (u64, u64, usize) {
        let audio = BroadcastAudio::new();
        audio.set_drift_steering(steering);
        let mixer = Mutex::new(BroadcastMixer::new(48_000));
        let mut input = vec![0.0; BLOCK_FRAMES * 2];
        let mut output = vec![0.0; BLOCK_FRAMES * 2];
        let chunk = vec![0.1_f32; 512 * 2];
        let device_rate = 48_000.0 * (1.0 + ppm * 1e-6);
        let mut delivered = 0.0_f64;
        let t0 = Instant::now();
        let mut baseline = (0, 0);
        for block in 1..=(secs * 100) {
            let due = device_rate * block as f64 / 100.0;
            while delivered + 512.0 <= due {
                audio.tap.push(48_000, 2, &chunk);
                delivered += 512.0;
            }
            audio.step_at(
                t0 + Duration::from_millis(10 * block),
                &mixer,
                &mut input,
                &mut output,
            );
            if block == 6_000 {
                baseline = (audio.trimmed_frames(), audio.tap.stats().underrun_frames);
            }
        }
        (
            audio.trimmed_frames() - baseline.0,
            audio.tap.stats().underrun_frames - baseline.1,
            audio.tap.stats().buffered_frames,
        )
    }

    /// Closed loop against a model of the tap (no resampling, so it runs
    /// in milliseconds): the device adds `rate * ratio` frames per 10 ms
    /// block in 512-frame callbacks, the mixer takes 480.
    fn model_drift(ppm: f64, secs: u64, steering: bool) -> (f64, f64) {
        let mut c = DriftController::default();
        let device = 480.0 * (1.0 + ppm * 1e-6);
        let mut fill = DRIFT_TARGET_FRAMES;
        let mut ratio = 1.0;
        let (mut lo, mut hi) = (f64::MAX, f64::MIN);
        let mut owed = 0.0;
        for block in 0..secs * 100 {
            owed += device * ratio;
            while owed >= 512.0 {
                fill += 512.0;
                owed -= 512.0;
            }
            fill = (fill - 480.0).max(0.0);
            if steering {
                ratio = c.update(fill as usize);
            }
            if block > 2_000 {
                lo = lo.min(fill);
                hi = hi.max(fill);
            }
        }
        (lo, hi)
    }

    #[test]
    fn drift_control_loop_holds_the_fill_between_the_limits() {
        for ppm in [500.0, -500.0, 1_500.0, -1_500.0] {
            let (lo, hi) = model_drift(ppm, 600, true);
            assert!(
                lo > 0.0 && hi < TRIM_ABOVE as f64,
                "{ppm} ppm steered: {lo}..{hi}"
            );
        }
        let (_, hi) = model_drift(500.0, 600, false);
        assert!(
            hi >= TRIM_ABOVE as f64,
            "fast unsteered clock should overfill: {hi}"
        );
        let (lo, _) = model_drift(-500.0, 600, false);
        assert!(lo <= 0.0, "slow unsteered clock should run dry: {lo}");
    }

    /// The same check through the real steerable tap and resampler.
    /// Slow in a debug build; run with `cargo test --release -p
    /// chromaticity-app --lib drift_steering -- --ignored`.
    #[test]
    #[ignore = "slow in debug builds (real sinc resampling of 800 simulated seconds)"]
    fn drift_steering_keeps_a_fast_or_slow_device_clock_inside_the_limits() {
        for ppm in [500.0, -500.0] {
            let (trimmed, underrun, fill) = simulate_drift(ppm, 200, true);
            assert_eq!(
                (trimmed, underrun),
                (0, 0),
                "{ppm} ppm steered, fill {fill}"
            );
            assert!(fill < TRIM_ABOVE, "{ppm} ppm fill {fill}");
        }
        // The same clocks unsteered do hit the limits (the test means
        // something): fast fills up to the trim, slow runs dry.
        let (trimmed, _, _) = simulate_drift(500.0, 200, false);
        assert!(trimmed > 0, "fast unsteered clock never trimmed");
        let (_, underrun, _) = simulate_drift(-500.0, 200, false);
        assert!(underrun > 0, "slow unsteered clock never ran dry");
    }

    #[test]
    fn drift_controller_moves_the_ratio_against_the_fill_error() {
        let mut c = DriftController::default();
        assert!((c.update(DRIFT_TARGET_FRAMES as usize) - 1.0).abs() < 1e-9);
        let mut r = 1.0;
        for _ in 0..1_000 {
            r = c.update(2_400);
        }
        assert!(
            (1.0 - DRIFT_MAX_CORRECTION..1.0).contains(&r),
            "too full slows output: {r}"
        );
        let mut c = DriftController::default();
        for _ in 0..1_000 {
            r = c.update(0);
        }
        assert!(
            r > 1.0 && r <= 1.0 + DRIFT_MAX_CORRECTION,
            "too empty speeds output: {r}"
        );
    }

    #[test]
    fn every_sink_gets_each_block_until_removed() {
        let audio = BroadcastAudio::new();
        let mixer = Mutex::new(BroadcastMixer::new(48_000));
        let (a, ring_a) = audio.add_sink();
        let (_b, ring_b) = audio.add_sink();
        let mut input = vec![0.0; BLOCK_FRAMES * 2];
        let mut output = vec![0.0; BLOCK_FRAMES * 2];
        audio.step(&mixer, &mut input, &mut output);
        audio.remove_sink(a);
        audio.step(&mixer, &mut input, &mut output);
        assert_eq!(ring_a.stats().buffered_frames, BLOCK_FRAMES);
        assert_eq!(ring_b.stats().buffered_frames, BLOCK_FRAMES * 2);
        // Dropping the consumer's handle removes the sink on the next block.
        drop(ring_b);
        audio.step(&mixer, &mut input, &mut output);
        assert!(audio.lock_sinks().is_empty());
    }

    #[test]
    fn system_audio_reaches_the_program_through_the_master_bus() {
        let audio = BroadcastAudio::unsteered();
        audio.set_source_for_preference(Some(SYSTEM_AUDIO_PREFERENCE));
        assert_eq!(audio.source_bus(), BusId::MasterAudio);
        let mixer = Mutex::new(BroadcastMixer::new(48_000));
        let input = tone(BLOCK_FRAMES);
        audio.tap.push(48_000, 2, &input);
        let program = run_block(&audio, &mixer);
        // Unity gain, centre pan (stereo balance is unity at centre), well
        // under the limiter ceiling: the block passes through unchanged.
        for (a, b) in program.iter().zip(&input) {
            assert!((a - b).abs() < 1e-5, "{a} vs {b}");
        }
        let meter = mixer.lock().unwrap().bus_meter(BusId::MasterAudio).unwrap();
        assert!(meter.left_peak > 0.24, "real meter, got {meter:?}");
    }

    #[test]
    fn a_mic_source_follows_the_mic_fader_and_mute() {
        let audio = BroadcastAudio::unsteered();
        audio.set_source_for_preference(Some("default"));
        assert_eq!(audio.source_bus(), BusId::Microphone);
        let mixer = Mutex::new(BroadcastMixer::new(48_000));
        mixer.lock().unwrap().configure_bus(
            BusId::Microphone,
            BusConfig {
                muted: true,
                ..BusConfig::default()
            },
        );
        audio.tap.push(48_000, 2, &tone(BLOCK_FRAMES));
        assert!(run_block(&audio, &mixer).iter().all(|&v| v == 0.0));
        // Muting master does not touch a mic source.
        let mixer = Mutex::new(BroadcastMixer::new(48_000));
        mixer.lock().unwrap().configure_bus(
            BusId::MasterAudio,
            BusConfig {
                muted: true,
                ..BusConfig::default()
            },
        );
        audio.tap.push(48_000, 2, &tone(BLOCK_FRAMES));
        assert!(run_block(&audio, &mixer).iter().any(|&v| v != 0.0));
    }

    #[test]
    fn a_backlog_is_trimmed_and_a_dry_tap_gives_silence() {
        let audio = BroadcastAudio::unsteered();
        let mixer = Mutex::new(BroadcastMixer::new(48_000));
        audio.tap.push(48_000, 2, &tone(TRIM_ABOVE + 1_000));
        run_block(&audio, &mixer);
        assert_eq!(
            audio.trimmed_frames() as usize,
            TRIM_ABOVE + 1_000 - TRIM_KEEP
        );
        assert_eq!(audio.tap.stats().buffered_frames, TRIM_KEEP - BLOCK_FRAMES);
        run_block(&audio, &mixer);
        let silent = run_block(&audio, &mixer);
        assert!(silent.iter().all(|&v| v == 0.0));
        assert_eq!(audio.tap.stats().underrun_frames as usize, BLOCK_FRAMES);
        assert_eq!(audio.blocks(), 3);
    }

    #[test]
    fn broadcast_audio_handle_drop_signals_and_joins_within_timeout() {
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_for_thread = Arc::clone(&shutdown);
        let ticks = Arc::new(AtomicU64::new(0));
        let ticks_for_thread = Arc::clone(&ticks);

        let join = std::thread::Builder::new()
            .name("test-broadcast-audio-handle".into())
            .spawn(move || {
                while !shutdown_for_thread.load(Ordering::Acquire) {
                    ticks_for_thread.fetch_add(1, Ordering::Relaxed);
                    std::thread::sleep(Duration::from_millis(5));
                }
            })
            .unwrap();
        let handle = BroadcastAudioHandle::new(join, Arc::clone(&shutdown));
        let observed_flag = handle.shutdown_flag();
        assert!(!observed_flag.load(Ordering::Acquire));

        std::thread::sleep(Duration::from_millis(20));
        assert!(ticks.load(Ordering::Relaxed) > 0);

        let started = Instant::now();
        drop(handle);
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "BroadcastAudioHandle::drop should join promptly"
        );
        assert!(observed_flag.load(Ordering::Acquire));

        let post = ticks.load(Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(post, ticks.load(Ordering::Relaxed));
    }

    #[test]
    fn simultaneous_master_and_secondary_mic_taps_mix_with_independent_bus_controls() {
        let audio = BroadcastAudio::unsteered();
        audio.set_source_for_preference(Some(SYSTEM_AUDIO_PREFERENCE));
        assert_eq!(audio.source_bus(), BusId::MasterAudio);

        let mic_tap = PcmTap::new(TAP_FRAMES);
        audio.set_secondary_mic_tap(mic_tap.clone());
        assert!(audio.secondary_mic_tap().is_some());

        let mixer = Mutex::new(BroadcastMixer::new(48_000));
        let master_samples = vec![0.20_f32; BLOCK_FRAMES * 2];
        let mic_samples = vec![0.10_f32; BLOCK_FRAMES * 2];

        // 1. Both buses unmuted at unity gain: program output sums master + mic (0.30).
        audio.tap.push(48_000, 2, &master_samples);
        mic_tap.push(48_000, 2, &mic_samples);
        let summed = run_block(&audio, &mixer);
        for &sample in &summed {
            assert!(
                (sample - 0.30).abs() < 1e-4,
                "expected master (0.20) + mic (0.10) = 0.30, got {sample}"
            );
        }
        {
            let m = mixer.lock().unwrap();
            let master_meter = m.bus_meter(BusId::MasterAudio).unwrap();
            let mic_meter = m.bus_meter(BusId::Microphone).unwrap();
            assert!((master_meter.left_peak - 0.20).abs() < 1e-4);
            assert!((mic_meter.left_peak - 0.10).abs() < 1e-4);
        }

        // 2. Muting Microphone silences only the secondary mic tap; MasterAudio still passes.
        mixer.lock().unwrap().configure_bus(
            BusId::Microphone,
            BusConfig {
                muted: true,
                ..BusConfig::default()
            },
        );
        audio.tap.push(48_000, 2, &master_samples);
        mic_tap.push(48_000, 2, &mic_samples);
        let master_only = run_block(&audio, &mixer);
        for &sample in &master_only {
            assert!(
                (sample - 0.20).abs() < 1e-4,
                "expected master-only 0.20 when mic muted, got {sample}"
            );
        }

        // 3. Unmuting Microphone while attenuating MasterAudio by -6.0206 dB (~0.5x)
        //    yields 0.10 (master) + 0.10 (mic) = 0.20.
        {
            let mut m = mixer.lock().unwrap();
            m.configure_bus(BusId::Microphone, BusConfig::default());
            m.configure_bus(
                BusId::MasterAudio,
                BusConfig {
                    gain_db: -6.020_6,
                    ..BusConfig::default()
                },
            );
        }
        audio.tap.push(48_000, 2, &master_samples);
        mic_tap.push(48_000, 2, &mic_samples);
        let scaled_sum = run_block(&audio, &mixer);
        for &sample in &scaled_sum {
            assert!(
                (sample - 0.20).abs() < 1e-3,
                "expected 0.10 (attenuated master) + 0.10 (unity mic) = 0.20, got {sample}"
            );
        }

        // 4. Clearing the secondary mic tap removes its contribution cleanly.
        audio.clear_secondary_mic_tap();
        assert!(audio.secondary_mic_tap().is_none());
        mixer
            .lock()
            .unwrap()
            .configure_bus(BusId::MasterAudio, BusConfig::default());
        audio.tap.push(48_000, 2, &master_samples);
        mic_tap.push(48_000, 2, &mic_samples);
        let after_clear = run_block(&audio, &mixer);
        for &sample in &after_clear {
            assert!(
                (sample - 0.20).abs() < 1e-4,
                "expected master-only 0.20 after clear_secondary_mic_tap, got {sample}"
            );
        }
    }

    #[test]
    fn attach_and_clear_secondary_mic_device_transitions_state_cleanly() {
        let audio = BroadcastAudio::new();
        assert_eq!(audio.secondary_mic_state_name(), "idle");
        assert!(audio.secondary_mic_device().is_none());
        assert!(audio.secondary_mic_tap().is_none());

        // Control characters are rejected without mutating idle state.
        let invalid_err = audio
            .attach_secondary_mic_device(Some("bad\0mic".to_owned()))
            .unwrap_err();
        assert!(invalid_err.contains("control characters"));
        assert_eq!(audio.secondary_mic_state_name(), "idle");
        assert!(audio.secondary_mic_tap().is_none());

        // Attaching a device transitions Idle -> Capturing and installs a live tap.
        let attached = audio
            .attach_secondary_mic_device(Some("  Test Studio Mic  ".to_owned()))
            .expect("attach secondary mic");
        assert_eq!(attached.as_deref(), Some("Test Studio Mic"));
        assert_eq!(audio.secondary_mic_state_name(), "capturing");
        assert_eq!(
            audio.secondary_mic_device().as_deref(),
            Some("Test Studio Mic")
        );
        assert!(audio.secondary_mic_tap().is_some());

        // Re-attaching swaps cleanly to the new device name.
        let replaced = audio
            .attach_secondary_mic_device(Some("Backup USB Mic".to_owned()))
            .expect("replace secondary mic");
        assert_eq!(replaced.as_deref(), Some("Backup USB Mic"));
        assert_eq!(audio.secondary_mic_state_name(), "capturing");
        assert_eq!(
            audio.secondary_mic_device().as_deref(),
            Some("Backup USB Mic")
        );
        assert!(audio.secondary_mic_tap().is_some());

        // Detaching with None transitions Capturing -> Idle and clears the tap.
        let cleared = audio
            .attach_secondary_mic_device(None)
            .expect("detach secondary mic");
        assert!(cleared.is_none());
        assert_eq!(audio.secondary_mic_state_name(), "idle");
        assert!(audio.secondary_mic_device().is_none());
        assert!(audio.secondary_mic_tap().is_none());

        // Whitespace-only input also detaches cleanly (idempotent when idle).
        let blank = audio
            .attach_secondary_mic_device(Some("   ".to_owned()))
            .expect("detach whitespace mic");
        assert!(blank.is_none());
        assert_eq!(audio.secondary_mic_state_name(), "idle");
    }
}
