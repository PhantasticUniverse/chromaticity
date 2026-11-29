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
use tauri::{AppHandle, Manager};

/// Frames per mixer block: 10 ms at [`BROADCAST_RATE_HZ`].
pub const BLOCK_FRAMES: usize = (BROADCAST_RATE_HZ / 100) as usize;

/// Input backlog (frames) above which the oldest input is dropped: 50 ms.
pub const TRIM_ABOVE: usize = BLOCK_FRAMES * 5;

/// Input backlog kept after a trim: 20 ms.
pub const TRIM_KEEP: usize = BLOCK_FRAMES * 2;

/// Capture-side ring: half a second.
const TAP_FRAMES: usize = (BROADCAST_RATE_HZ / 2) as usize;

/// Program-sink ring: half a second.
const SINK_FRAMES: usize = (BROADCAST_RATE_HZ / 2) as usize;

const BUS_MASTER: u8 = 0;
const BUS_MIC: u8 = 1;

/// Shared broadcast-audio state held by `AppState`.
#[derive(Debug)]
pub struct BroadcastAudio {
    /// Captured PCM at 48 kHz stereo, filled by the audio runtime.
    pub tap: PcmTap,
    sinks: Mutex<Vec<(u64, PcmTap)>>,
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
            tap: PcmTap::new(TAP_FRAMES),
            sinks: Mutex::new(Vec::new()),
            next_sink: AtomicU64::new(1),
            source_bus: AtomicU8::new(BUS_MASTER),
            trimmed_frames: AtomicU64::new(0),
            blocks: AtomicU64::new(0),
        }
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
        let trimmed = self.tap.trim(TRIM_ABOVE, TRIM_KEEP);
        if trimmed > 0 {
            self.trimmed_frames
                .fetch_add(trimmed as u64, Ordering::Relaxed);
        }
        self.tap.pop_into(input);
        {
            let mut mixer = match mixer.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            mixer.mix_stereo_block(&[(self.source_bus(), &*input)], output);
        }
        for (_, sink) in self.lock_sinks().iter() {
            sink.push(BROADCAST_RATE_HZ, 2, output);
        }
        self.blocks.fetch_add(1, Ordering::Relaxed);
    }
}

/// Run [`BroadcastAudio::step`] every 10 ms until `shutdown` is set. A
/// late wake-up runs the missed blocks back to back, up to 50 ms; beyond
/// that the clock resynchronises (the gap is padded by the sinks).
///
/// # Errors
///
/// Returns the spawn error if the thread cannot be created.
pub fn spawn(app: AppHandle, shutdown: Arc<AtomicBool>) -> std::io::Result<JoinHandle<()>> {
    std::thread::Builder::new()
        .name("chromaticity-broadcast-audio".into())
        .spawn(move || {
            let period = Duration::from_millis(10);
            let mut input = vec![0.0_f32; BLOCK_FRAMES * 2];
            let mut output = vec![0.0_f32; BLOCK_FRAMES * 2];
            let mut next = Instant::now() + period;
            let log_stats = std::env::var("CHROMA_AUDIO_STATS").is_ok_and(|v| v == "1");
            let mut next_log = Instant::now() + Duration::from_secs(5);
            while !shutdown.load(Ordering::Acquire) {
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
                state
                    .broadcast_audio
                    .step(&state.broadcast_mixer, &mut input, &mut output);
                next += period;
            }
        })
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
        "[chromaticity-shell] broadcast audio: source {} Hz on {:?}, in {} / out {} frames, buffered {} frames, underrun {}, overflow {}, trimmed {}, dropped input {}; bus peak {:.1} dBFS, master peak {:.1} / rms {:.1} dBFS, {} blocks",
        tap.source_rate_hz,
        audio.source_bus(),
        tap.input_frames,
        tap.output_frames,
        tap.buffered_frames,
        tap.underrun_frames,
        tap.overflow_frames,
        audio.trimmed_frames(),
        tap.dropped_input_frames,
        bus.map_or(f32::NEG_INFINITY, |b| db(b.left_peak.max(b.right_peak))),
        db(master.left_peak.max(master.right_peak)),
        db(master.left_rms.max(master.right_rms)),
        audio.blocks(),
    );
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod tests {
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
    }

    #[test]
    fn system_audio_reaches_the_program_through_the_master_bus() {
        let audio = BroadcastAudio::new();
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
        let audio = BroadcastAudio::new();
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
        let audio = BroadcastAudio::new();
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
}
