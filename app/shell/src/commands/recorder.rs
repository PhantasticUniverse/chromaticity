// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Phase 7a crash-safe fMP4 recorder and rolling replay buffer IPC handlers.
//!
//! Exposes [`start_recording`], [`stop_recording`], [`get_recorder_status`], and
//! [`save_replay_buffer`] backed by [`chromaticity_runtime::recorder`]
//! (`Fmp4Muxer`, `Fmp4MuxerConfig`, `ReplayBuffer`, `RecorderState`) managed on
//! [`AppState`].

#![forbid(unsafe_code)]

use crate::state::AppState;
use chromaticity_runtime::recorder::{
    DEFAULT_SAMPLE_DURATION_90KHZ, EncodedPacket, Fmp4Muxer, Fmp4MuxerConfig, RecorderState,
    ReplayBuffer, TIMESCALE_90KHZ,
};
use serde::{Deserialize, Serialize};
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

use chromaticity_audio::pcm_tap::BROADCAST_RATE_HZ;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{Manager, State};

/// Subdirectory under `app.path().app_data_dir()` where default replay files are saved.
const RECORDINGS_SUBDIR: &str = "recordings";

/// Default rolling replay ring duration in seconds (15 s).
pub const DEFAULT_REPLAY_WINDOW_SECS: u32 = 15;

/// Minimum runtime-configurable rolling replay ring duration in seconds.
pub const MIN_REPLAY_WINDOW_SECS: u32 = 5;

/// Maximum runtime-configurable rolling replay ring duration in seconds.
pub const MAX_REPLAY_WINDOW_SECS: u32 = 120;

/// Default wall-clock span the live rolling replay ring retains.
pub const REPLAY_WINDOW: Duration = Duration::from_secs(DEFAULT_REPLAY_WINDOW_SECS as u64);

/// Hard cap on retained replay frames at the default 15 s window (15 s at 30 fps),
/// bounding memory regardless of push cadence.
#[cfg(test)]
const MAX_REPLAY_JPEG_FRAMES: usize =
    (DEFAULT_REPLAY_WINDOW_SECS as usize) * (REPLAY_OUTPUT_FPS as usize);

/// Clamp a caller-supplied replay duration to [`MIN_REPLAY_WINDOW_SECS`]..=[`MAX_REPLAY_WINDOW_SECS`].
#[must_use]
pub const fn clamp_replay_duration_secs(duration_secs: u32) -> u32 {
    if duration_secs < MIN_REPLAY_WINDOW_SECS {
        MIN_REPLAY_WINDOW_SECS
    } else if duration_secs > MAX_REPLAY_WINDOW_SECS {
        MAX_REPLAY_WINDOW_SECS
    } else {
        duration_secs
    }
}

/// Hard frame cap for a given clamped replay duration at [`REPLAY_OUTPUT_FPS`].
#[must_use]
const fn max_replay_jpeg_frames_for_secs(duration_secs: u32) -> usize {
    let clamped = clamp_replay_duration_secs(duration_secs);
    (clamped as usize).saturating_mul(REPLAY_OUTPUT_FPS as usize)
}

/// Constant frame rate replays are written at; frames are resampled to it
/// from their push timestamps so playback runs in real time whatever the
/// push cadence was (100 ms idle, ~33 ms while recording).
pub const REPLAY_OUTPUT_FPS: u32 = 30;

/// One JPEG frame in the rolling replay ring, stamped when it was pushed.
#[derive(Debug, Clone)]
pub struct ReplayFrame {
    /// Push time.
    pub at: Instant,
    /// Encoded JPEG bytes.
    pub jpeg: Vec<u8>,
}

/// Append a frame and drop everything older than `window_secs` (clamped to
/// `5..=120` s) before it and anything beyond `window_secs * REPLAY_OUTPUT_FPS`.
pub fn push_replay_frame_with_window(
    ring: &mut std::collections::VecDeque<ReplayFrame>,
    at: Instant,
    jpeg: Vec<u8>,
    window_secs: u32,
) {
    let clamped_secs = clamp_replay_duration_secs(window_secs);
    let window = Duration::from_secs(u64::from(clamped_secs));
    let max_frames = max_replay_jpeg_frames_for_secs(clamped_secs);
    ring.push_back(ReplayFrame { at, jpeg });
    while ring.len() > max_frames {
        ring.pop_front();
    }
    while let Some(front) = ring.front() {
        if at.saturating_duration_since(front.at) > window {
            ring.pop_front();
        } else {
            break;
        }
    }
}

/// Prune an existing JPEG replay ring in place to honour `window_secs`
/// (`5..=120` s) and its corresponding frame cap.
pub fn prune_replay_jpeg_ring(
    ring: &mut std::collections::VecDeque<ReplayFrame>,
    window_secs: u32,
) {
    let clamped_secs = clamp_replay_duration_secs(window_secs);
    let window = Duration::from_secs(u64::from(clamped_secs));
    let max_frames = max_replay_jpeg_frames_for_secs(clamped_secs);
    while ring.len() > max_frames {
        ring.pop_front();
    }
    if let Some(latest_at) = ring.back().map(|f| f.at) {
        while let Some(front) = ring.front() {
            if latest_at.saturating_duration_since(front.at) > window {
                ring.pop_front();
            } else {
                break;
            }
        }
    }
}

/// Append a frame and drop everything older than [`REPLAY_WINDOW`] before it
/// (and anything beyond [`MAX_REPLAY_JPEG_FRAMES`]).
pub fn push_replay_frame(
    ring: &mut std::collections::VecDeque<ReplayFrame>,
    at: Instant,
    jpeg: Vec<u8>,
) {
    push_replay_frame_with_window(ring, at, jpeg, DEFAULT_REPLAY_WINDOW_SECS);
}

/// Resample frames pushed at `offsets` (time since the first frame,
/// ascending) onto a constant `fps` grid. Returns, for each output tick
/// from the first frame to the last, the index of the newest frame pushed
/// at or before that tick, so the written video plays back in real time.
#[must_use]
pub fn replay_schedule(offsets: &[Duration], fps: u32) -> Vec<usize> {
    let Some(last) = offsets.last() else {
        return Vec::new();
    };
    let fps = fps.max(1);
    let ticks = (last.as_secs_f64() * f64::from(fps)).floor() as usize + 1;
    let mut out = Vec::with_capacity(ticks);
    let mut current = 0usize;
    for k in 0..ticks {
        let t = k as f64 / f64::from(fps);
        while current + 1 < offsets.len() && offsets[current + 1].as_secs_f64() <= t + 1e-9 {
            current += 1;
        }
        out.push(current);
    }
    out
}

/// Stereo channel count for isolated multi-track WAV sidecar recordings.
const WAV_CHANNELS: u16 = 2;

/// Bit depth for isolated multi-track PCM WAV sidecar recordings (16-bit signed LE).
const WAV_BITS_PER_SAMPLE: u16 = 16;

/// Maximum RIFF32 WAV data payload bytes (`u32::MAX - 36`, ~6.2 hours at 48 kHz stereo 16-bit).
const MAX_WAV_DATA_BYTES: u64 = (u32::MAX as u64) - 36;

/// Convert a single `f32` audio sample in `[-1.0, 1.0]` to signed 16-bit PCM,
/// mapping non-finite values to silence.
#[must_use]
fn f32_to_pcm16(sample: f32) -> i16 {
    if !sample.is_finite() {
        return 0;
    }
    let clamped = sample.clamp(-1.0, 1.0);
    (clamped * 32_767.0).round() as i16
}

/// Build a 44-byte RIFF/WAVE header for 48 kHz stereo 16-bit signed PCM.
#[must_use]
fn build_wav_header(data_bytes: u32) -> [u8; 44] {
    let riff_size = 36_u32.saturating_add(data_bytes);
    let block_align = WAV_CHANNELS * (WAV_BITS_PER_SAMPLE / 8);
    let byte_rate = BROADCAST_RATE_HZ * u32::from(block_align);
    let mut header = [0_u8; 44];
    header[0..4].copy_from_slice(b"RIFF");
    header[4..8].copy_from_slice(&riff_size.to_le_bytes());
    header[8..12].copy_from_slice(b"WAVE");
    header[12..16].copy_from_slice(b"fmt ");
    header[16..20].copy_from_slice(&16_u32.to_le_bytes());
    header[20..22].copy_from_slice(&1_u16.to_le_bytes());
    header[22..24].copy_from_slice(&WAV_CHANNELS.to_le_bytes());
    header[24..28].copy_from_slice(&BROADCAST_RATE_HZ.to_le_bytes());
    header[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    header[32..34].copy_from_slice(&block_align.to_le_bytes());
    header[34..36].copy_from_slice(&WAV_BITS_PER_SAMPLE.to_le_bytes());
    header[36..40].copy_from_slice(b"data");
    header[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    header
}

/// Derive the `<stem>-master.wav` and `<stem>-mic.wav` sidecar paths next to `mp4_path`.
#[must_use]
pub fn sidecar_wav_paths(mp4_path: &Path) -> (PathBuf, PathBuf) {
    let parent = mp4_path.parent().unwrap_or_else(|| Path::new(""));
    let stem = mp4_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("recording");
    (
        parent.join(format!("{stem}-master.wav")),
        parent.join(format!("{stem}-mic.wav")),
    )
}

/// Constant-memory streaming 48 kHz stereo 16-bit PCM WAV writer.
///
/// Writes a 44-byte RIFF/WAVE header on creation, streams quantized PCM blocks
/// straight to disk through a `BufWriter`, and patches the RIFF and `data`
/// chunk lengths on [`Self::finish`].
pub struct StreamingWavWriter {
    path: PathBuf,
    writer: BufWriter<std::fs::File>,
    data_bytes: u64,
}

impl std::fmt::Debug for StreamingWavWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamingWavWriter")
            .field("path", &self.path)
            .field("data_bytes", &self.data_bytes)
            .finish()
    }
}

impl StreamingWavWriter {
    /// Create a new WAV file at `path` and write its initial 44-byte RIFF/WAVE header.
    pub fn create(path: PathBuf) -> Result<Self, String> {
        let file = std::fs::File::create(&path)
            .map_err(|err| format!("failed to create WAV sidecar {}: {err}", path.display()))?;
        let mut writer = BufWriter::new(file);
        writer
            .write_all(&build_wav_header(0))
            .map_err(|err| format!("failed to write WAV header to {}: {err}", path.display()))?;
        Ok(Self {
            path,
            writer,
            data_bytes: 0,
        })
    }

    /// Stream interleaved `f32` stereo samples as 16-bit little-endian PCM bytes.
    ///
    /// Stops appending once [`MAX_WAV_DATA_BYTES`] is reached so the RIFF32
    /// header lengths never overflow.
    pub fn write_f32_samples(&mut self, samples: &[f32]) -> Result<(), String> {
        if samples.is_empty() || self.data_bytes >= MAX_WAV_DATA_BYTES {
            return Ok(());
        }
        let remaining_bytes = MAX_WAV_DATA_BYTES - self.data_bytes;
        let max_samples = usize::try_from(remaining_bytes / 2).unwrap_or(usize::MAX);
        let to_write = samples.len().min(max_samples);
        // Keep stereo frame alignment (pairs of L/R samples).
        let aligned = to_write - (to_write % usize::from(WAV_CHANNELS));
        if aligned == 0 {
            return Ok(());
        }
        let mut bytes = Vec::with_capacity(aligned * 2);
        for &sample in &samples[..aligned] {
            bytes.extend_from_slice(&f32_to_pcm16(sample).to_le_bytes());
        }
        self.writer
            .write_all(&bytes)
            .map_err(|err| format!("failed to write PCM to {}: {err}", self.path.display()))?;
        self.data_bytes = self.data_bytes.saturating_add(bytes.len() as u64);
        Ok(())
    }

    /// Total PCM payload bytes written so far.
    #[must_use]
    pub const fn data_bytes(&self) -> u64 {
        self.data_bytes
    }

    /// Flush buffered PCM data, patch the RIFF and `data` chunk sizes in the
    /// 44-byte WAV header, and sync the file to disk.
    pub fn finish(mut self) -> Result<PathBuf, String> {
        self.writer
            .flush()
            .map_err(|err| format!("failed to flush WAV sidecar {}: {err}", self.path.display()))?;
        let mut file = self.writer.into_inner().map_err(|err| {
            format!(
                "failed to finalize WAV sidecar {}: {err}",
                self.path.display()
            )
        })?;
        let data_u32 =
            u32::try_from(self.data_bytes.min(MAX_WAV_DATA_BYTES)).unwrap_or(u32::MAX - 36);
        let riff_u32 = 36_u32.saturating_add(data_u32);
        file.seek(SeekFrom::Start(4)).map_err(|err| {
            format!(
                "failed to seek WAV RIFF size in {}: {err}",
                self.path.display()
            )
        })?;
        file.write_all(&riff_u32.to_le_bytes()).map_err(|err| {
            format!(
                "failed to patch WAV RIFF size in {}: {err}",
                self.path.display()
            )
        })?;
        file.seek(SeekFrom::Start(40)).map_err(|err| {
            format!(
                "failed to seek WAV data size in {}: {err}",
                self.path.display()
            )
        })?;
        file.write_all(&data_u32.to_le_bytes()).map_err(|err| {
            format!(
                "failed to patch WAV data size in {}: {err}",
                self.path.display()
            )
        })?;
        let _ = file.sync_all();
        Ok(self.path)
    }
}

/// Background streaming sidecar WAV recorder attached to a dedicated
/// [`crate::broadcast_audio::BroadcastAudio`] program sink.
pub struct MultiTrackAudioRecorder {
    master_path: PathBuf,
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    sink_id: u64,
    thread: Option<JoinHandle<Result<PathBuf, String>>>,
}

impl std::fmt::Debug for MultiTrackAudioRecorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MultiTrackAudioRecorder")
            .field("master_path", &self.master_path)
            .field("sink_id", &self.sink_id)
            .field("paused", &self.paused.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

impl MultiTrackAudioRecorder {
    /// Start streaming `<stem>-master.wav` from a dedicated `BroadcastAudio` sink.
    fn start(
        mp4_path: &Path,
        audio: &crate::broadcast_audio::BroadcastAudio,
    ) -> Result<Self, String> {
        let (master_path, _mic_path) = sidecar_wav_paths(mp4_path);
        let mut writer = StreamingWavWriter::create(master_path.clone())?;
        let (sink_id, sink) = audio.add_sink();
        let stop = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let paused_bg = Arc::clone(&paused);

        let thread = std::thread::Builder::new()
            .name("chromaticity-multitrack-wav".into())
            .spawn(move || {
                let block_frames = crate::broadcast_audio::BLOCK_FRAMES;
                let trim_keep = block_frames * 2;
                let mut buf = vec![0.0_f32; block_frames * usize::from(WAV_CHANNELS)];
                while !stop_bg.load(Ordering::Acquire) {
                    if paused_bg.load(Ordering::Acquire) {
                        let _ = sink.trim(trim_keep, trim_keep);
                        std::thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    let buffered = sink.stats().buffered_frames;
                    if buffered >= block_frames {
                        let to_read = buffered.min(block_frames);
                        let slice = &mut buf[..to_read * usize::from(WAV_CHANNELS)];
                        let popped = sink.pop_into(slice);
                        if popped > 0 {
                            writer
                                .write_f32_samples(&slice[..popped * usize::from(WAV_CHANNELS)])?;
                        }
                    } else {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
                if !paused_bg.load(Ordering::Acquire) {
                    loop {
                        let buffered = sink.stats().buffered_frames;
                        if buffered == 0 {
                            break;
                        }
                        let to_read = buffered.min(block_frames);
                        let slice = &mut buf[..to_read * usize::from(WAV_CHANNELS)];
                        let popped = sink.pop_into(slice);
                        if popped == 0 {
                            break;
                        }
                        writer.write_f32_samples(&slice[..popped * usize::from(WAV_CHANNELS)])?;
                    }
                }
                writer.finish()
            })
            .map_err(|err| {
                audio.remove_sink(sink_id);
                let _ = std::fs::remove_file(&master_path);
                format!("failed to spawn multi-track WAV writer thread: {err}")
            })?;

        Ok(Self {
            master_path,
            stop,
            paused,
            sink_id,
            thread: Some(thread),
        })
    }

    fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    fn finish(mut self, audio: &crate::broadcast_audio::BroadcastAudio) -> Result<PathBuf, String> {
        self.stop.store(true, Ordering::Release);
        audio.remove_sink(self.sink_id);
        match self.thread.take() {
            Some(handle) => match handle.join() {
                Ok(res) => res,
                Err(_) => Err(format!(
                    "multi-track WAV writer thread panicked for {}",
                    self.master_path.display()
                )),
            },
            None => Ok(self.master_path.clone()),
        }
    }

    fn abort(mut self, audio: &crate::broadcast_audio::BroadcastAudio) {
        self.stop.store(true, Ordering::Release);
        audio.remove_sink(self.sink_id);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        let _ = std::fs::remove_file(&self.master_path);
    }
}

impl Drop for MultiTrackAudioRecorder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

/// Exclusive output sink for an active local recording session.
///
/// Replaces the mutually exclusive `file: Option<File>` + `encoder: Option<PacedEncoder>`
/// fields so a `(None, None)` zombie state is unrepresentable by construction.
#[derive(Debug)]
pub enum RecordingSink {
    /// In-memory muxer recording (no on-disk `.mp4` path).
    MemoryOnly,
    /// Open on-disk fMP4 file receiving raw H.264 NAL fragments or awaiting the
    /// first composited JPEG frame before handing the path to `PacedEncoder`.
    RawFile { path: PathBuf, file: std::fs::File },
    /// Active paced `ffmpeg` H.264 + AAC fragmented-MP4 encoder writing to `path`.
    PacedEncoder {
        path: PathBuf,
        encoder: crate::paced_encoder::PacedEncoder,
        frames: u64,
    },
}

/// Explicit single-mutex lifecycle state machine for the local fMP4 recorder.
///
/// Unifies the previously split `recorder_muxer` and `recorder_output_file`
/// mutexes so `start`, `stop`, and `program_thread` frame pushes cannot observe
/// torn states or leak corrupt 0-frame `.mp4` files.
#[derive(Debug)]
/// Singleton behind `AppState::recorder` Mutex; boxing adds indirection without
/// saving memory across instances.
#[allow(clippy::large_enum_variant)]
pub enum RecorderSession {
    /// No recording active; retains the most recent muxer configuration for
    /// status snapshots and replay-buffer flushes.
    Idle { last_config: Fmp4MuxerConfig },
    /// Active recording session owning the fMP4 muxer, exclusive sink, quality options,
    /// pause gate, and optional streaming multi-track WAV recorder.
    Recording {
        muxer: Box<Fmp4Muxer>,
        sink: RecordingSink,
        quality: RecordingQualityOptions,
        paused: bool,
        multi_track: Option<MultiTrackAudioRecorder>,
    },
}

impl Default for RecorderSession {
    fn default() -> Self {
        Self::Idle {
            last_config: Fmp4MuxerConfig::default(),
        }
    }
}

impl RecorderSession {
    /// Deterministic lowercase lifecycle state label for diagnostics (`inspect_state_machines`).
    #[must_use]
    pub fn state_name(&self) -> &'static str {
        match self {
            Self::Idle { .. } => "idle",
            Self::Recording { paused: true, .. } => "paused",
            Self::Recording { muxer, .. } => muxer.state().label(),
        }
    }

    /// Returns `true` iff a recording session is actively running (including while paused).
    #[must_use]
    pub fn is_recording(&self) -> bool {
        matches!(self, Self::Recording { .. })
    }

    /// Returns `true` iff an active recording session is currently paused.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        matches!(self, Self::Recording { paused: true, .. })
    }

    /// Returns `true` iff an unpaused on-disk recording session (`RawFile` or `PacedEncoder`)
    /// is actively running and should receive composited JPEG frames.
    #[must_use]
    pub fn is_disk_recording(&self) -> bool {
        matches!(
            self,
            Self::Recording {
                sink: RecordingSink::RawFile { .. } | RecordingSink::PacedEncoder { .. },
                paused: false,
                ..
            }
        )
    }

    /// Active or most recently configured [`Fmp4MuxerConfig`].
    #[must_use]
    pub fn config(&self) -> &Fmp4MuxerConfig {
        match self {
            Self::Idle { last_config } => last_config,
            Self::Recording { muxer, .. } => muxer.config(),
        }
    }
}

/// Output frame rate of local recordings (divides 48 kHz, so every frame
/// carries exactly 1600 audio frames).
pub const RECORDING_FPS: u32 = 30;

/// Minimum allowed Constant Rate Factor for local recordings (highest quality).
pub const MIN_RECORDING_CRF: u8 = 14;
/// Maximum allowed Constant Rate Factor for local recordings (smallest file).
pub const MAX_RECORDING_CRF: u8 = 35;
/// Minimum allowed target video bitrate in kbps for local recordings.
pub const MIN_RECORDING_VIDEO_BITRATE_KBPS: u32 = 1_000;
/// Maximum allowed target video bitrate in kbps for local recordings.
pub const MAX_RECORDING_VIDEO_BITRATE_KBPS: u32 = 50_000;
/// Minimum allowed AAC audio bitrate in kbps for local recordings.
pub const MIN_RECORDING_AUDIO_BITRATE_KBPS: u32 = 64;
/// Maximum allowed AAC audio bitrate in kbps for local recordings.
pub const MAX_RECORDING_AUDIO_BITRATE_KBPS: u32 = 320;
/// Default AAC audio bitrate in kbps for local recordings.
pub const DEFAULT_RECORDING_AUDIO_BITRATE_KBPS: u32 = 192;
/// Minimum allowed output frame rate for local recordings.
pub const MIN_RECORDING_FPS: u32 = 15;
/// Maximum allowed output frame rate for local recordings.
pub const MAX_RECORDING_FPS: u32 = 60;

/// Optional broadcast quality and geometry overrides for local fMP4 recordings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingQualityOptions {
    /// Constant Rate Factor for quality-based H.264 encoding (clamped to `14..=35`).
    pub crf: Option<u8>,
    /// Target video bitrate in kbps (clamped to `1000..=50_000`).
    pub video_bitrate_kbps: Option<u32>,
    /// Target AAC audio bitrate in kbps (clamped to `64..=320`, default `192`).
    pub audio_bitrate_kbps: Option<u32>,
    /// Optional output video width in pixels.
    pub width: Option<u32>,
    /// Optional output video height in pixels.
    pub height: Option<u32>,
    /// Optional output frame rate in frames per second (clamped to `15..=60`, default `30`).
    pub fps: Option<u32>,
    /// When `true`, stream isolated 48 kHz stereo PCM WAV sidecars next to the `.mp4`.
    #[serde(default)]
    pub separate_audio_tracks: bool,
}

impl RecordingQualityOptions {
    /// Return a copy with all numeric quality knobs clamped to safe broadcast bounds.
    #[must_use]
    pub fn clamped(&self) -> Self {
        Self {
            crf: self
                .crf
                .map(|v| v.clamp(MIN_RECORDING_CRF, MAX_RECORDING_CRF)),
            video_bitrate_kbps: self.video_bitrate_kbps.map(|v| {
                v.clamp(
                    MIN_RECORDING_VIDEO_BITRATE_KBPS,
                    MAX_RECORDING_VIDEO_BITRATE_KBPS,
                )
            }),
            audio_bitrate_kbps: self.audio_bitrate_kbps.map(|v| {
                v.clamp(
                    MIN_RECORDING_AUDIO_BITRATE_KBPS,
                    MAX_RECORDING_AUDIO_BITRATE_KBPS,
                )
            }),
            width: self.width,
            height: self.height,
            fps: self
                .fps
                .map(|v| v.clamp(MIN_RECORDING_FPS, MAX_RECORDING_FPS)),
            separate_audio_tracks: self.separate_audio_tracks,
        }
    }

    /// Effective recording FPS after clamping, defaulting to [`RECORDING_FPS`].
    #[must_use]
    pub fn effective_fps(&self) -> u32 {
        self.fps.map_or(RECORDING_FPS, |v| {
            v.clamp(MIN_RECORDING_FPS, MAX_RECORDING_FPS)
        })
    }
}

/// How long `stop_recording` waits for ffmpeg to finalise the file.
const RECORDING_FINISH_TIMEOUT: Duration = Duration::from_secs(10);

/// Maps a clamped Constant Rate Factor (`14..=35`, lower = higher quality)
/// inversely onto macOS VideoToolbox `-q:v` quality (`85..=35`, higher =
/// higher quality).
#[must_use]
pub fn crf_to_videotoolbox_qv(crf: u8) -> u8 {
    let clamped = crf.clamp(MIN_RECORDING_CRF, MAX_RECORDING_CRF);
    let offset = u32::from(clamped - MIN_RECORDING_CRF);
    let crf_span = u32::from(MAX_RECORDING_CRF - MIN_RECORDING_CRF);
    // Linear inverse map: CRF 14 -> q:v 85, CRF 35 -> q:v 35 (span = 50).
    let qv_drop = (offset * 50 + crf_span / 2) / crf_span;
    85_u8.saturating_sub(qv_drop as u8)
}

/// ffmpeg codec / container arguments for a local recording to `path`:
/// H.264 (VideoToolbox on macOS, libx264 elsewhere) and AAC in fragmented
/// MP4, so a crash still leaves a playable file.
fn recording_output_args(path: &Path, quality: &RecordingQualityOptions) -> Vec<String> {
    let encoder = if cfg!(target_os = "macos") {
        "h264_videotoolbox"
    } else {
        "libx264"
    };
    recording_output_args_for_encoder(path, quality, encoder)
}

/// Pure encoder-parameterized helper for [`recording_output_args`].
///
/// When `video_bitrate_kbps` is set, emits `-b:v <kbps>k`. Otherwise, when
/// `crf` is set, emits `-q:v <qv>` for `h264_videotoolbox` (which ignores
/// `-crf`) and `-crf <crf>` for `libx264`.
fn recording_output_args_for_encoder(
    path: &Path,
    quality: &RecordingQualityOptions,
    encoder: &str,
) -> Vec<String> {
    let clamped = quality.clamped();
    let mut args = vec!["-c:v".into(), encoder.into()];

    if let Some(bitrate_kbps) = clamped.video_bitrate_kbps {
        args.push("-b:v".into());
        args.push(format!("{bitrate_kbps}k"));
    } else if let Some(crf) = clamped.crf {
        if encoder == "h264_videotoolbox" {
            args.push("-q:v".into());
            args.push(crf_to_videotoolbox_qv(crf).to_string());
        } else {
            args.push("-crf".into());
            args.push(crf.to_string());
        }
    }
    match (clamped.width, clamped.height) {
        (Some(w), Some(h)) => {
            let safe_w = w.clamp(2, u32::from(u16::MAX));
            let safe_h = h.clamp(2, u32::from(u16::MAX));
            args.push("-vf".into());
            args.push(format!("scale={safe_w}:{safe_h}"));
        }
        (Some(w), None) => {
            let safe_w = w.clamp(2, u32::from(u16::MAX));
            args.push("-vf".into());
            args.push(format!("scale={safe_w}:-2"));
        }
        (None, Some(h)) => {
            let safe_h = h.clamp(2, u32::from(u16::MAX));
            args.push("-vf".into());
            args.push(format!("scale=-2:{safe_h}"));
        }
        (None, None) => {}
    }
    if let Some(fps) = clamped.fps {
        args.push("-r".into());
        args.push(fps.to_string());
    }

    let audio_kbps = clamped
        .audio_bitrate_kbps
        .unwrap_or(DEFAULT_RECORDING_AUDIO_BITRATE_KBPS);
    args.extend([
        "-pix_fmt".into(),
        "yuv420p".into(),
        "-c:a".into(),
        "aac".into(),
        "-b:a".into(),
        format!("{audio_kbps}k"),
        "-movflags".into(),
        "+frag_keyframe+empty_moov+default_base_moof".into(),
        path.display().to_string(),
    ]);
    args
}

/// Monotonic counter used to disambiguate atomic temporary files within a process.
static TMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Serializable recorder and rolling replay-buffer status snapshot returned across IPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecorderStatusDto {
    /// Explicit lifecycle state label: `"idle"`, `"recording"`, `"paused"`, or `"stopping"`.
    pub state: String,
    /// `true` iff the recorder is actively in a recording session (`"recording"` or `"paused"`).
    pub is_recording: bool,
    /// `true` iff an active recording session is currently paused.
    #[serde(default)]
    pub is_paused: bool,
    /// `true` iff the active recording session is writing isolated multi-track WAV sidecars.
    #[serde(default)]
    pub separate_audio_tracks: bool,
    /// Active or configured video width in pixels.
    pub width: u16,
    /// Active or configured video height in pixels.
    pub height: u16,
    /// Recording session start timestamp in Unix milliseconds (`None` when not recording).
    pub started_ms: Option<u64>,
    /// Complete `moof` + `mdat` fragments written in the active session.
    pub fragments_written: u64,
    /// Total fMP4 bytes written in the active session (init segment + fragments).
    pub bytes_written: u64,
    /// Number of keyframe-aligned GOP segments currently retained in the replay buffer.
    pub replay_gop_count: usize,
    /// Total encoded packets currently retained in the replay buffer.
    pub replay_packet_count: usize,
    /// Total compressed payload bytes currently retained in the replay buffer.
    pub replay_retained_bytes: usize,
    /// Retained replay buffer duration in whole seconds.
    pub replay_retained_secs: u64,
    /// Active runtime-configured rolling replay buffer duration in seconds (`5..=120`).
    pub replay_duration_secs: u32,
    /// Configured rolling replay buffer duration ceiling in seconds.
    pub replay_max_duration_secs: u32,
}

/// Serializable result returned by [`save_replay_buffer`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplaySaveResultDto {
    /// Absolute filesystem path of the written standalone fMP4 file.
    pub path: String,
    /// Total bytes written to disk (`ftyp` + `moov` + `moof`/`mdat` fragments).
    pub bytes_written: usize,
    /// Number of GOP segments flushed into the file.
    pub gop_count: usize,
    /// Number of encoded video packets flushed into the file.
    pub packet_count: usize,
    /// Total retained duration of the saved replay in 90 kHz ticks.
    pub duration_90khz: u64,
}

fn current_unix_ms() -> u64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(dur) => u64::try_from(dur.as_millis()).unwrap_or(u64::MAX),
        Err(_) => 0,
    }
}

fn current_unix_secs() -> u64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(dur) => dur.as_secs(),
        Err(_) => 0,
    }
}

fn validate_dimension(label: &str, value: Option<u32>, default_val: u16) -> Result<u16, String> {
    match value {
        None => Ok(default_val),
        Some(0) => Err(format!("recorder {label} must be greater than zero")),
        Some(v) => u16::try_from(v).map_err(|_| {
            format!(
                "recorder {label} ({v}) exceeds ISO BMFF maximum ({})",
                u16::MAX
            )
        }),
    }
}

struct LiveRecorderTelemetry {
    ffmpeg_frames: u64,
    active_file_bytes: u64,
    jpeg_ring_frames: usize,
    jpeg_ring_bytes: usize,
}

fn collect_live_telemetry(
    session: &RecorderSession,
    jpeg_ring: Option<&std::collections::VecDeque<ReplayFrame>>,
) -> LiveRecorderTelemetry {
    let (ffmpeg_frames, active_file_bytes) = match session {
        RecorderSession::Recording {
            sink: RecordingSink::PacedEncoder { path, frames, .. },
            ..
        } if *frames > 0 => {
            let bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            (*frames, bytes)
        }
        _ => (0, 0),
    };
    let (jpeg_ring_frames, jpeg_ring_bytes) = match jpeg_ring {
        Some(ring) => (ring.len(), ring.iter().map(|f| f.jpeg.len()).sum()),
        None => (0, 0),
    };
    LiveRecorderTelemetry {
        ffmpeg_frames,
        active_file_bytes,
        jpeg_ring_frames,
        jpeg_ring_bytes,
    }
}

fn build_status_dto(
    session: &RecorderSession,
    replay: &ReplayBuffer,
    live: &LiveRecorderTelemetry,
    replay_duration_secs: u32,
) -> RecorderStatusDto {
    let (state, width, height, is_paused, separate_audio_tracks) = match session {
        RecorderSession::Idle { last_config } => (
            RecorderState::Idle,
            last_config.width,
            last_config.height,
            false,
            false,
        ),
        RecorderSession::Recording {
            muxer,
            quality,
            paused,
            ..
        } => (
            muxer.state(),
            muxer.config().width,
            muxer.config().height,
            *paused,
            quality.separate_audio_tracks,
        ),
    };

    let (started_ms, fragments_written, bytes_written) = match state {
        RecorderState::Recording {
            started_ms,
            fragments_written,
            bytes_written,
        } => (
            Some(started_ms),
            fragments_written.max(live.ffmpeg_frames),
            bytes_written.max(live.active_file_bytes),
        ),
        RecorderState::Idle | RecorderState::Stopping => (None, 0, 0),
    };

    let (replay_gop_count, replay_packet_count, replay_retained_bytes, replay_retained_secs) =
        if replay.packet_count() > 0 {
            (
                replay.gop_count(),
                replay.packet_count(),
                replay.retained_bytes(),
                replay.retained_duration_90khz() / u64::from(TIMESCALE_90KHZ),
            )
        } else if live.jpeg_ring_frames > 0 {
            (
                1,
                live.jpeg_ring_frames,
                live.jpeg_ring_bytes,
                (live.jpeg_ring_frames as u64) / 10,
            )
        } else {
            (0, 0, 0, 0)
        };

    let state_label = if is_paused {
        "paused".to_string()
    } else {
        state.label().to_string()
    };

    RecorderStatusDto {
        state: state_label,
        is_recording: matches!(state, RecorderState::Recording { .. }),
        is_paused,
        separate_audio_tracks,
        width,
        height,
        started_ms,
        fragments_written,
        bytes_written,
        replay_gop_count,
        replay_packet_count,
        replay_retained_bytes,
        replay_retained_secs,
        replay_duration_secs,
        replay_max_duration_secs: replay.max_duration_secs(),
    }
}

/// Validate a caller-supplied output path or construct the default
/// `<default_data_dir>/recordings/replay-<ts>.mp4` destination.
fn resolve_replay_output_path(
    default_data_dir: &Path,
    output_path: Option<String>,
) -> Result<PathBuf, String> {
    let Some(raw) = output_path else {
        let ts = current_unix_secs();
        let filename = format!("replay-{ts}.mp4");
        return Ok(default_data_dir.join(RECORDINGS_SUBDIR).join(filename));
    };

    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("replay output path must not be empty".to_string());
    }
    if trimmed.contains('\0') {
        return Err("replay output path must not contain NUL bytes".to_string());
    }

    let path = PathBuf::from(trimmed);
    if !path.is_absolute() {
        return Err("replay output path must be an absolute path".to_string());
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err("replay output path must not contain parent-directory traversal (`..`)".into());
    }

    let is_mp4 = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"));
    if !is_mp4 || path.file_name().is_none() {
        return Err("replay output path must specify a `.mp4` filename".to_string());
    }

    Ok(path)
}

fn write_bytes_atomically(target_path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = target_path.parent().ok_or_else(|| {
        format!(
            "replay output path {} has no parent directory",
            target_path.display()
        )
    })?;

    std::fs::create_dir_all(parent).map_err(|err| {
        format!(
            "failed to create recordings directory {}: {err}",
            parent.display()
        )
    })?;

    let seq = TMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".replay.{}.{seq}.tmp", std::process::id());
    let tmp_path = parent.join(tmp_name);

    let write_result = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_result {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!(
            "failed to write temporary replay file {}: {err}",
            tmp_path.display()
        ));
    }

    if let Err(err) = std::fs::rename(&tmp_path, target_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!(
            "failed to commit replay file {}: {err}",
            target_path.display()
        ));
    }

    Ok(())
}

/// Inner implementation for [`start_recording`], optionally backing the session
/// with a real on-disk `.mp4` file under `data_dir/recordings/` and explicit
/// broadcast quality overrides.
pub fn start_recording_to_dir_with_options_impl(
    app: &AppState,
    data_dir: Option<&Path>,
    quality: RecordingQualityOptions,
) -> Result<RecorderStatusDto, String> {
    let default_cfg = Fmp4MuxerConfig::default();
    let resolved_width = validate_dimension("width", quality.width, default_cfg.width)?;
    let resolved_height = validate_dimension("height", quality.height, default_cfg.height)?;
    let clamped_quality = quality.clamped();

    let mut session_guard = match app.recorder_session.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };

    if session_guard.is_recording() {
        return Err(format!(
            "invalid recorder state transition: cannot `start` from `{}`",
            session_guard.state_name()
        ));
    }

    let config = Fmp4MuxerConfig {
        width: resolved_width,
        height: resolved_height,
        ..default_cfg
    };
    let mut muxer = Fmp4Muxer::new(config).map_err(|err| err.to_string())?;
    let init_segment = muxer
        .start(current_unix_ms())
        .map_err(|err| err.to_string())?;

    let (sink, multi_track) = if let Some(base_dir) = data_dir {
        let dir = base_dir.join(RECORDINGS_SUBDIR);
        std::fs::create_dir_all(&dir).map_err(|err| {
            format!(
                "failed to create recordings directory {}: {err}",
                dir.display()
            )
        })?;
        let seq = TMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let target_path = dir.join(format!("recording-{}-{seq}.mp4", current_unix_secs()));
        let mut file = std::fs::File::create(&target_path).map_err(|err| {
            format!(
                "failed to create recording file {}: {err}",
                target_path.display()
            )
        })?;
        if let Err(err) = file.write_all(&init_segment) {
            drop(file);
            let _ = std::fs::remove_file(&target_path);
            return Err(format!(
                "failed to write fMP4 init segment to {}: {err}",
                target_path.display()
            ));
        }
        if let Err(err) = file.flush() {
            drop(file);
            let _ = std::fs::remove_file(&target_path);
            return Err(format!(
                "failed to flush fMP4 init segment to {}: {err}",
                target_path.display()
            ));
        }
        let multi_track = if clamped_quality.separate_audio_tracks {
            match MultiTrackAudioRecorder::start(&target_path, &app.broadcast_audio) {
                Ok(mt) => Some(mt),
                Err(err) => {
                    drop(file);
                    let _ = std::fs::remove_file(&target_path);
                    return Err(err);
                }
            }
        } else {
            None
        };
        (
            RecordingSink::RawFile {
                path: target_path,
                file,
            },
            multi_track,
        )
    } else {
        (RecordingSink::MemoryOnly, None)
    };

    *session_guard = RecorderSession::Recording {
        muxer: Box::new(muxer),
        sink,
        quality: clamped_quality,
        paused: false,
        multi_track,
    };

    let live = {
        let ring_guard = match app.replay_jpeg_ring.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        collect_live_telemetry(&session_guard, Some(&ring_guard))
    };
    let replay_guard = match app.replay_buffer.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let duration_secs = app.replay_duration_secs.load(Ordering::Relaxed);
    Ok(build_status_dto(
        &session_guard,
        &replay_guard,
        &live,
        duration_secs,
    ))
}

/// Inner implementation for [`start_recording`], optionally backing the session
/// with a real on-disk `.mp4` file under `data_dir/recordings/`.
pub fn start_recording_to_dir_impl(
    app: &AppState,
    data_dir: Option<&Path>,
    width: Option<u32>,
    height: Option<u32>,
) -> Result<RecorderStatusDto, String> {
    start_recording_to_dir_with_options_impl(
        app,
        data_dir,
        RecordingQualityOptions {
            width,
            height,
            ..RecordingQualityOptions::default()
        },
    )
}

/// Inner implementation for [`start_recording`] (in-memory muxer without disk path).
pub fn start_recording_impl(
    app: &AppState,
    width: Option<u32>,
    height: Option<u32>,
) -> Result<RecorderStatusDto, String> {
    start_recording_to_dir_impl(app, None, width, height)
}

/// Inner implementation for [`stop_recording`].
pub fn stop_recording_impl(app: &AppState) -> Result<RecorderStatusDto, String> {
    let mut session_guard = match app.recorder_session.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };

    if !session_guard.is_recording() {
        return Err(
            "invalid recorder state transition: cannot `begin_stop` from `idle`".to_string(),
        );
    }

    let last_config = session_guard.config().clone();
    let prev = std::mem::replace(
        &mut *session_guard,
        RecorderSession::Idle {
            last_config: last_config.clone(),
        },
    );

    let RecorderSession::Recording {
        mut muxer,
        sink,
        multi_track,
        ..
    } = prev
    else {
        return Err(
            "invalid recorder state transition: cannot `begin_stop` from `idle`".to_string(),
        );
    };

    let had_muxer_fragments = matches!(
        muxer.state(),
        RecorderState::Recording {
            fragments_written,
            ..
        } if fragments_written > 0
    );
    muxer.begin_stop().map_err(|err| err.to_string())?;
    let final_fragment = muxer.finish_stop().map_err(|err| err.to_string())?;

    let sink_result: Result<(), String> = match sink {
        RecordingSink::MemoryOnly => Ok(()),
        RecordingSink::PacedEncoder { path, encoder, .. } => {
            // Closing both inputs lets ffmpeg flush its final fragment.
            encoder
                .finish(RECORDING_FINISH_TIMEOUT)
                .map(|_| ())
                .map_err(|err| format!("recording {} may be incomplete: {err}", path.display()))
        }
        RecordingSink::RawFile { path, mut file } => {
            let has_final = final_fragment
                .as_ref()
                .is_some_and(|bytes| !bytes.is_empty());
            if has_final {
                if let Some(fragment_bytes) = final_fragment {
                    file.write_all(&fragment_bytes).map_err(|err| {
                        format!(
                            "failed to write final fMP4 fragment to {}: {err}",
                            path.display()
                        )
                    })?;
                }
                let _ = file.sync_all();
            } else if !had_muxer_fragments {
                // Neither ffmpeg nor the raw fMP4 muxer wrote any video frames —
                // remove the init-segment-only `.mp4` cleanly instead of leaving
                // an unplayable 0-frame file on disk.
                drop(file);
                let _ = std::fs::remove_file(&path);
            } else {
                let _ = file.sync_all();
            }
            Ok(())
        }
    };

    // Always finalize multi-track WAV sidecar even if the video sink returned an error.
    let wav_result = match multi_track {
        Some(mt) => mt.finish(&app.broadcast_audio).map(|_| ()),
        None => Ok(()),
    };
    sink_result?;
    wav_result?;

    let live = {
        let ring_guard = match app.replay_jpeg_ring.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        collect_live_telemetry(&session_guard, Some(&ring_guard))
    };
    let replay_guard = match app.replay_buffer.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let duration_secs = app.replay_duration_secs.load(Ordering::Relaxed);
    Ok(build_status_dto(
        &session_guard,
        &replay_guard,
        &live,
        duration_secs,
    ))
}

/// Inner implementation for [`pause_recording`].
pub fn pause_recording_impl(app: &AppState) -> Result<RecorderStatusDto, String> {
    let mut session_guard = match app.recorder_session.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };

    match &mut *session_guard {
        RecorderSession::Idle { .. } => {
            return Err(
                "invalid recorder state transition: cannot `pause` from `idle`".to_string(),
            );
        }
        RecorderSession::Recording { paused: true, .. } => {
            return Err(
                "invalid recorder state transition: cannot `pause` from `paused`".to_string(),
            );
        }
        RecorderSession::Recording {
            sink,
            paused,
            multi_track,
            ..
        } => {
            *paused = true;
            if let RecordingSink::PacedEncoder { encoder, .. } = sink {
                encoder.set_paused(true);
            }
            if let Some(mt) = multi_track.as_ref() {
                mt.set_paused(true);
            }
        }
    }

    let live = {
        let ring_guard = match app.replay_jpeg_ring.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        collect_live_telemetry(&session_guard, Some(&ring_guard))
    };
    let replay_guard = match app.replay_buffer.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let duration_secs = app.replay_duration_secs.load(Ordering::Relaxed);
    Ok(build_status_dto(
        &session_guard,
        &replay_guard,
        &live,
        duration_secs,
    ))
}

/// Inner implementation for [`resume_recording`].
pub fn resume_recording_impl(app: &AppState) -> Result<RecorderStatusDto, String> {
    let mut session_guard = match app.recorder_session.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };

    match &mut *session_guard {
        RecorderSession::Idle { .. } => {
            return Err(
                "invalid recorder state transition: cannot `resume` from `idle`".to_string(),
            );
        }
        RecorderSession::Recording { paused: false, .. } => {
            return Err(
                "invalid recorder state transition: cannot `resume` from `recording`".to_string(),
            );
        }
        RecorderSession::Recording {
            sink,
            paused,
            multi_track,
            ..
        } => {
            *paused = false;
            if let RecordingSink::PacedEncoder { encoder, .. } = sink {
                encoder.set_paused(false);
            }
            if let Some(mt) = multi_track.as_ref() {
                mt.set_paused(false);
            }
        }
    }

    let live = {
        let ring_guard = match app.replay_jpeg_ring.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        collect_live_telemetry(&session_guard, Some(&ring_guard))
    };
    let replay_guard = match app.replay_buffer.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let duration_secs = app.replay_duration_secs.load(Ordering::Relaxed);
    Ok(build_status_dto(
        &session_guard,
        &replay_guard,
        &live,
        duration_secs,
    ))
}

/// Inner implementation for [`get_recorder_status`].
pub fn get_recorder_status_impl(app: &AppState) -> Result<RecorderStatusDto, String> {
    let session_guard = match app.recorder_session.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let live = {
        let ring_guard = match app.replay_jpeg_ring.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        collect_live_telemetry(&session_guard, Some(&ring_guard))
    };
    let replay_guard = match app.replay_buffer.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let duration_secs = app.replay_duration_secs.load(Ordering::Relaxed);
    Ok(build_status_dto(
        &session_guard,
        &replay_guard,
        &live,
        duration_secs,
    ))
}

/// Inner implementation for [`save_replay_buffer`].
pub fn save_replay_buffer_impl(
    app: &AppState,
    default_data_dir: &Path,
    output_path: Option<String>,
) -> Result<ReplaySaveResultDto, String> {
    let target_path = resolve_replay_output_path(default_data_dir, output_path)?;

    let muxer_config = {
        let session_guard = match app.recorder_session.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        session_guard.config().clone()
    };

    let (fmp4_bytes, gop_count, packet_count, duration_90khz) = {
        let replay_guard = match app.replay_buffer.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let bytes = replay_guard.flush_to_fmp4(&muxer_config);
        (
            bytes,
            replay_guard.gop_count(),
            replay_guard.packet_count(),
            replay_guard.retained_duration_90khz(),
        )
    };

    if fmp4_bytes.is_empty() {
        // Fallback to the live rolling JPEG ring buffer when no raw H.264 NAL packets
        // were pushed directly into `Fmp4Muxer`.
        let jpeg_frames: Vec<ReplayFrame> = {
            let ring = match app.replay_jpeg_ring.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            ring.iter().cloned().collect()
        };
        if jpeg_frames.is_empty() {
            return Err("replay buffer is empty: no keyframes available to save".to_string());
        }
        if let Some(parent) = target_path.parent() {
            std::fs::create_dir_all(parent).map_err(|err| {
                format!(
                    "failed to create recordings directory {}: {err}",
                    parent.display()
                )
            })?;
        }
        let encoder = if cfg!(target_os = "macos") {
            "h264_videotoolbox"
        } else {
            "libx264"
        };
        let ffmpeg_bin = crate::commands::stream::resolve_ffmpeg_binary().ok_or_else(|| {
            "saving replay buffer requires ffmpeg (checked /opt/homebrew/bin/ffmpeg, /usr/local/bin/ffmpeg, and PATH)"
                .to_string()
        })?;
        let first_at = jpeg_frames.first().map(|f| f.at);
        let offsets: Vec<Duration> = jpeg_frames
            .iter()
            .map(|f| first_at.map_or(Duration::ZERO, |t0| f.at.saturating_duration_since(t0)))
            .collect();
        let schedule = replay_schedule(&offsets, REPLAY_OUTPUT_FPS);

        // The program audio for exactly the frames written: frame k shows
        // at k / fps from the first frame's arrival, on the same clock the
        // mixer stamps its blocks with. Written to a temporary raw file so
        // ffmpeg reads both inputs offline.
        let audio_frames = schedule.len() * (BROADCAST_RATE_HZ / REPLAY_OUTPUT_FPS) as usize;
        let audio_samples = first_at.map_or_else(Vec::new, |t0| {
            app.broadcast_audio.replay_window(t0, audio_frames)
        });
        let audio_path = target_path.with_extension("audio.f32");
        let mut audio_bytes = Vec::with_capacity(audio_samples.len() * 4);
        for v in &audio_samples {
            audio_bytes.extend_from_slice(&v.to_le_bytes());
        }
        std::fs::write(&audio_path, &audio_bytes).map_err(|err| {
            format!(
                "failed to write replay audio {}: {err}",
                audio_path.display()
            )
        })?;
        let result = (|| {
            let mut child = std::process::Command::new(ffmpeg_bin)
                .args([
                    "-y",
                    "-loglevel",
                    "error",
                    "-f",
                    "mjpeg",
                    "-framerate",
                    &REPLAY_OUTPUT_FPS.to_string(),
                    "-i",
                    "pipe:0",
                    "-f",
                    "f32le",
                    "-ar",
                    &BROADCAST_RATE_HZ.to_string(),
                    "-ac",
                    "2",
                    "-i",
                ])
                .arg(&audio_path)
                .args([
                    "-map",
                    "0:v:0",
                    "-map",
                    "1:a:0",
                    "-c:v",
                    encoder,
                    "-pix_fmt",
                    "yuv420p",
                    "-c:a",
                    "aac",
                    "-b:a",
                    "192k",
                    "-movflags",
                    "+frag_keyframe+empty_moov+default_base_moof",
                ])
                .arg(&target_path)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .map_err(|err| format!("saving replay buffer requires ffmpeg: {err}"))?;
            if let Some(mut stdin) = child.stdin.take() {
                for &idx in &schedule {
                    if stdin.write_all(&jpeg_frames[idx].jpeg).is_err() {
                        break;
                    }
                }
            }
            let output = child
                .wait_with_output()
                .map_err(|err| format!("ffmpeg replay flush failed: {err}"))?;
            if output.status.success() {
                Ok(())
            } else {
                Err(format!(
                    "ffmpeg replay flush exited with {}: {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                ))
            }
        })();
        let _ = std::fs::remove_file(&audio_path);
        result?;
        let bytes_written = std::fs::metadata(&target_path)
            .map(|m| m.len() as usize)
            .unwrap_or(0);
        let frame_count = schedule.len();
        let duration_90khz = (frame_count as u64)
            .saturating_mul(u64::from(TIMESCALE_90KHZ) / u64::from(REPLAY_OUTPUT_FPS));
        return Ok(ReplaySaveResultDto {
            path: target_path.to_string_lossy().into_owned(),
            bytes_written,
            gop_count: 1,
            packet_count: frame_count,
            duration_90khz,
        });
    }

    write_bytes_atomically(&target_path, &fmp4_bytes)?;

    Ok(ReplaySaveResultDto {
        path: target_path.to_string_lossy().into_owned(),
        bytes_written: fmp4_bytes.len(),
        gop_count,
        packet_count,
        duration_90khz,
    })
}

/// Start a crash-safe Fragmented MP4 recording session.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub fn start_recording(
    app: tauri::AppHandle,
    app_state: State<'_, AppState>,
    width: Option<u32>,
    height: Option<u32>,
    crf: Option<u8>,
    video_bitrate_kbps: Option<u32>,
    audio_bitrate_kbps: Option<u32>,
    fps: Option<u32>,
    separate_audio_tracks: Option<bool>,
    quality: Option<RecordingQualityOptions>,
) -> Result<RecorderStatusDto, String> {
    let data_dir = app.path().app_data_dir().ok();
    let base = quality.unwrap_or_default();
    let resolved_quality = RecordingQualityOptions {
        crf: crf.or(base.crf),
        video_bitrate_kbps: video_bitrate_kbps.or(base.video_bitrate_kbps),
        audio_bitrate_kbps: audio_bitrate_kbps.or(base.audio_bitrate_kbps),
        width: width.or(base.width),
        height: height.or(base.height),
        fps: fps.or(base.fps),
        separate_audio_tracks: separate_audio_tracks.unwrap_or(base.separate_audio_tracks),
    };
    start_recording_to_dir_with_options_impl(
        app_state.inner(),
        data_dir.as_deref(),
        resolved_quality,
    )
}

/// Pause the active Fragmented MP4 recording session without finalizing the file.
#[tauri::command]
pub fn pause_recording(app_state: State<'_, AppState>) -> Result<RecorderStatusDto, String> {
    pause_recording_impl(app_state.inner())
}

/// Resume a paused Fragmented MP4 recording session.
#[tauri::command]
pub fn resume_recording(app_state: State<'_, AppState>) -> Result<RecorderStatusDto, String> {
    resume_recording_impl(app_state.inner())
}

/// Stop the active Fragmented MP4 recording session and flush any buffered GOP.
#[tauri::command]
pub fn stop_recording(app_state: State<'_, AppState>) -> Result<RecorderStatusDto, String> {
    stop_recording_impl(app_state.inner())
}

/// Return the current recorder lifecycle and rolling replay-buffer status snapshot.
#[tauri::command]
pub fn get_recorder_status(app_state: State<'_, AppState>) -> Result<RecorderStatusDto, String> {
    get_recorder_status_impl(app_state.inner())
}

/// Push one encoded frame payload into the rolling replay buffer and, when
/// actively recording, into the fMP4 muxer (flushing completed `moof` + `mdat`
/// fragments straight to the active on-disk `.mp4` file).
pub fn push_recorder_packet_impl(
    app: &AppState,
    payload: Vec<u8>,
    is_keyframe: bool,
    pts_90khz: u64,
) -> Result<RecorderStatusDto, String> {
    if payload.is_empty() {
        return Err("recorder packet payload must not be empty".into());
    }
    if payload.len() >= 2 && payload[0] == 0xFF && payload[1] == 0xD8 {
        return Err(
            "recorder requires H.264 NAL units (avc1); raw JPEG frames cannot be muxed into fMP4"
                .into(),
        );
    }
    let packet = EncodedPacket {
        pts_90khz,
        dts_90khz: pts_90khz,
        duration_90khz: DEFAULT_SAMPLE_DURATION_90KHZ,
        is_keyframe,
        data: payload,
    };

    let mut replay_guard = match app.replay_buffer.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    replay_guard.push_packet(packet.clone());

    let mut session_guard = match app.recorder_session.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    if let RecorderSession::Recording {
        muxer,
        sink,
        paused: false,
        ..
    } = &mut *session_guard
    {
        if let Some(fragment) = muxer.push_packet(packet).map_err(|err| err.to_string())? {
            if let RecordingSink::RawFile { path, file } = sink {
                file.write_all(&fragment).map_err(|err| {
                    format!("failed to write fMP4 fragment to {}: {err}", path.display())
                })?;
                file.flush().map_err(|err| {
                    format!("failed to flush fMP4 fragment to {}: {err}", path.display())
                })?;
            }
        }
    }

    let live = {
        let ring_guard = match app.replay_jpeg_ring.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        collect_live_telemetry(&session_guard, Some(&ring_guard))
    };
    let duration_secs = app.replay_duration_secs.load(Ordering::Relaxed);
    Ok(build_status_dto(
        &session_guard,
        &replay_guard,
        &live,
        duration_secs,
    ))
}

/// Push an encoded video frame into the live fMP4 recorder and rolling replay buffer.
#[tauri::command]
pub fn push_recorder_frame(
    app_state: State<'_, AppState>,
    payload: Vec<u8>,
    is_keyframe: bool,
    pts_90khz: u64,
) -> Result<RecorderStatusDto, String> {
    push_recorder_packet_impl(app_state.inner(), payload, is_keyframe, pts_90khz)
}

/// Transitions a `RawFile` recording session to `PacedEncoder` using `ffmpeg_bin`,
/// cleaning up the 0-frame init-only `.mp4` and returning to `Idle` if
/// `PacedEncoder::start` fails so no `(None, None)` zombie can ever exist.
fn promote_raw_file_to_paced(
    session: &mut RecorderSession,
    ffmpeg_bin: &Path,
    broadcast_audio: &crate::broadcast_audio::BroadcastAudio,
    first_jpeg: Vec<u8>,
) -> Result<u64, String> {
    let last_config = session.config().clone();
    let prev = std::mem::replace(
        session,
        RecorderSession::Idle {
            last_config: last_config.clone(),
        },
    );
    let RecorderSession::Recording {
        mut muxer,
        sink: RecordingSink::RawFile { path, file },
        quality,
        paused,
        multi_track,
    } = prev
    else {
        *session = prev;
        return Ok(0);
    };

    // Close the raw fMP4 File handle before ffmpeg -y takes the path.
    drop(file);

    let output_args = recording_output_args(&path, &quality);
    match crate::paced_encoder::PacedEncoder::start(
        ffmpeg_bin,
        quality.effective_fps(),
        &["-y".into(), "-loglevel".into(), "error".into()],
        &output_args,
        broadcast_audio,
        first_jpeg,
    ) {
        Ok(encoder) => {
            if paused {
                encoder.set_paused(true);
            }
            let frames = encoder.frames();
            *session = RecorderSession::Recording {
                muxer,
                sink: RecordingSink::PacedEncoder {
                    path,
                    encoder,
                    frames,
                },
                quality,
                paused,
                multi_track,
            };
            Ok(frames)
        }
        Err(err) => {
            // Remove the init-segment-only `.mp4` and any sidecar WAV, and settle to Idle.
            if let Some(mt) = multi_track {
                mt.abort(broadcast_audio);
            }
            let _ = std::fs::remove_file(&path);
            let _ = muxer.begin_stop();
            let _ = muxer.finish_stop();
            *session = RecorderSession::Idle { last_config };
            Err(format!("local video recording: {err}"))
        }
    }
}

/// Push a single composited JPEG frame into the rolling replay ring buffer and,
/// when a local disk recording session is active, into the `ffmpeg` H.264
/// fragmented-MP4 subprocess so clicking REC produces a playable `.mp4` on disk.
pub fn push_recorder_jpeg_frame_impl(app: &AppState, jpeg_bytes: &[u8]) -> Result<u64, String> {
    if jpeg_bytes.len() < 2 || jpeg_bytes[0] != 0xFF || jpeg_bytes[1] != 0xD8 {
        return Err("push_recorder_jpeg_frame requires a valid JPEG payload (0xFF 0xD8)".into());
    }
    // Always retain the latest frames in the rolling replay ring buffer.
    {
        let window_secs = app.replay_duration_secs.load(Ordering::Relaxed);
        let mut ring = match app.replay_jpeg_ring.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        push_replay_frame_with_window(&mut ring, Instant::now(), jpeg_bytes.to_vec(), window_secs);
    }

    let mut session_guard = match app.recorder_session.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    match &mut *session_guard {
        RecorderSession::Idle { .. }
        | RecorderSession::Recording {
            sink: RecordingSink::MemoryOnly,
            ..
        } => Ok(0),
        RecorderSession::Recording {
            paused: true,
            sink: RecordingSink::PacedEncoder { frames, .. },
            ..
        } => Ok(*frames),
        RecorderSession::Recording {
            paused: true,
            sink: RecordingSink::RawFile { .. },
            ..
        } => Ok(0),
        RecorderSession::Recording {
            paused: false,
            sink: RecordingSink::PacedEncoder {
                encoder, frames, ..
            },
            ..
        } => {
            if let Some(err) = encoder.error() {
                return Err(format!("local recording stopped: {err}"));
            }
            encoder.push_frame(jpeg_bytes.to_vec());
            *frames = encoder.frames();
            Ok(*frames)
        }
        RecorderSession::Recording {
            paused: false,
            sink: RecordingSink::RawFile { .. },
            ..
        } => {
            let ffmpeg_bin = crate::commands::stream::resolve_ffmpeg_binary().ok_or_else(|| {
                "local video recording requires ffmpeg (checked /opt/homebrew/bin/ffmpeg, /usr/local/bin/ffmpeg, and PATH)"
                    .to_string()
            })?;
            promote_raw_file_to_paced(
                &mut session_guard,
                &ffmpeg_bin,
                &app.broadcast_audio,
                jpeg_bytes.to_vec(),
            )
        }
    }
}

/// Tauri IPC handler for pushing a composited JPEG frame via raw binary IPC (`InvokeBody::Raw`).
#[tauri::command]
pub fn push_recorder_jpeg_frame(
    app_state: State<'_, AppState>,
    request: tauri::ipc::Request<'_>,
) -> Result<u64, String> {
    match request.body() {
        tauri::ipc::InvokeBody::Raw(bytes) => {
            push_recorder_jpeg_frame_impl(app_state.inner(), bytes)
        }
        tauri::ipc::InvokeBody::Json(_) => {
            Err("push_recorder_jpeg_frame requires raw binary Uint8Array/ArrayBuffer body".into())
        }
    }
}

/// Inner implementation for [`set_replay_buffer_duration`].
///
/// Updates the runtime rolling replay duration (`5..=120` s; typical presets
/// `15`, `30`, `60` s) across the JPEG replay ring, the fMP4 `ReplayBuffer`,
/// and the broadcast-audio replay window, pruning any excess history in place.
pub fn set_replay_buffer_duration_impl(app: &AppState, duration_secs: u32) -> Result<u32, String> {
    let clamped = clamp_replay_duration_secs(duration_secs);
    app.replay_duration_secs.store(clamped, Ordering::Relaxed);
    {
        let mut replay = match app.replay_buffer.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        replay.set_max_duration_secs(clamped);
    }
    {
        let mut ring = match app.replay_jpeg_ring.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        prune_replay_jpeg_ring(&mut ring, clamped);
    }
    app.broadcast_audio.set_replay_duration_secs(clamped);
    Ok(clamped)
}

/// Set the rolling replay buffer duration in seconds (clamped to `5..=120` s;
/// typical operator presets are `15`, `30`, or `60` s) and return the effective
/// clamped duration.
#[tauri::command]
pub fn set_replay_buffer_duration(
    app_state: State<'_, AppState>,
    duration_secs: u32,
) -> Result<u32, String> {
    set_replay_buffer_duration_impl(app_state.inner(), duration_secs)
}

/// Flush the rolling replay buffer into a standalone playable Fragmented MP4 file.
///
/// Writes to `<app_data_dir>/recordings/replay-<ts>.mp4` when `output_path` is `None`,
/// or validates and atomically writes to the caller-supplied absolute `.mp4` path.
#[tauri::command]
pub fn save_replay_buffer(
    app: tauri::AppHandle,
    app_state: State<'_, AppState>,
    output_path: Option<String>,
) -> Result<ReplaySaveResultDto, String> {
    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|err| format!("failed to resolve app data directory: {err}"))?;
    save_replay_buffer_impl(app_state.inner(), &data_dir, output_path)
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod tests {
    //! Evidence: EV-DETERMINISM (T1) — Verifies the Phase 7a shell recorder
    //! lifecycle (`start_recording -> get_recorder_status -> stop_recording`),
    //! safe path validation, and standalone fMP4 replay-buffer disk flush.

    use super::*;
    use chromaticity_runtime::recorder::{
        DEFAULT_SAMPLE_DURATION_90KHZ, EncodedPacket, parse_box_headers,
    };

    fn make_temp_dir(label: &str) -> PathBuf {
        let seq = TMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "chromaticity-recorder-test-{label}-{}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn seed_replay_buffer(app: &AppState) {
        let mut replay = app.replay_buffer.lock().expect("lock replay buffer");
        replay.push_packet(EncodedPacket {
            pts_90khz: 90_000,
            dts_90khz: 90_000,
            duration_90khz: DEFAULT_SAMPLE_DURATION_90KHZ,
            is_keyframe: true,
            data: vec![0x00, 0x00, 0x00, 0x04, 0x65, 0x88, 0x84, 0x21],
        });
        replay.push_packet(EncodedPacket {
            pts_90khz: 91_500,
            dts_90khz: 91_500,
            duration_90khz: DEFAULT_SAMPLE_DURATION_90KHZ,
            is_keyframe: false,
            data: vec![0x00, 0x00, 0x00, 0x03, 0x41, 0x9A, 0x01],
        });
        replay.push_packet(EncodedPacket {
            pts_90khz: 93_000,
            dts_90khz: 93_000,
            duration_90khz: DEFAULT_SAMPLE_DURATION_90KHZ,
            is_keyframe: true,
            data: vec![0x00, 0x00, 0x00, 0x04, 0x65, 0x88, 0x99, 0x10],
        });
    }

    #[test]
    fn start_status_stop_recording_lifecycle_round_trip() {
        let app = AppState::new();

        // Initially idle with default 1920x1080 dimensions.
        let idle = get_recorder_status_impl(&app).expect("initial status");
        assert_eq!(idle.state, "idle");
        assert!(!idle.is_recording);
        assert_eq!(idle.width, 1920);
        assert_eq!(idle.height, 1080);
        assert!(idle.started_ms.is_none());
        assert_eq!(idle.bytes_written, 0);

        // Stopping while idle must error.
        let stop_err = stop_recording_impl(&app).expect_err("stop while idle must fail");
        assert!(stop_err.contains("begin_stop"));

        // Invalid dimensions must be rejected cleanly before mutating state.
        let zero_err = start_recording_impl(&app, Some(0), Some(720))
            .expect_err("zero width must be rejected");
        assert!(zero_err.contains("greater than zero"));
        let huge_err = start_recording_impl(&app, Some(100_000), Some(720))
            .expect_err("overflow width must be rejected");
        assert!(huge_err.contains("exceeds ISO BMFF maximum"));

        // Start recording at 1280x720.
        let started = start_recording_impl(&app, Some(1280), Some(720)).expect("start recording");
        assert_eq!(started.state, "recording");
        assert!(started.is_recording);
        assert_eq!(started.width, 1280);
        assert_eq!(started.height, 720);
        assert!(started.started_ms.is_some());
        assert!(
            started.bytes_written > 0,
            "init segment bytes must be accounted for"
        );

        // get_recorder_status reflects the active recording session.
        let active = get_recorder_status_impl(&app).expect("active status");
        assert_eq!(active, started);
        assert_eq!(
            app.inspect_state_machines_snapshot()["recorder"],
            "recording"
        );

        // Starting again while already recording must fail.
        let double_start =
            start_recording_impl(&app, None, None).expect_err("double start must fail");
        assert!(double_start.contains("cannot `start` from `recording`"));

        // Stop recording transitions back to idle.
        let stopped = stop_recording_impl(&app).expect("stop recording");
        assert_eq!(stopped.state, "idle");
        assert!(!stopped.is_recording);
        assert_eq!(stopped.width, 1280);
        assert_eq!(stopped.height, 720);
        assert!(stopped.started_ms.is_none());
        assert_eq!(app.inspect_state_machines_snapshot()["recorder"], "idle");
    }

    #[test]
    fn save_replay_buffer_writes_standalone_fmp4_and_validates_paths() {
        let app = AppState::new();
        let dir = make_temp_dir("replay");

        // Empty buffer returns a clear error without creating a file.
        let empty_err =
            save_replay_buffer_impl(&app, &dir, None).expect_err("empty buffer must fail");
        assert!(empty_err.contains("replay buffer is empty"));
        assert!(!dir.join(RECORDINGS_SUBDIR).exists());

        // Seed two GOPs (3 packets) into the rolling replay buffer.
        seed_replay_buffer(&app);

        // Reject unsafe or malformed caller-supplied paths.
        assert!(
            save_replay_buffer_impl(&app, &dir, Some("relative/replay.mp4".into())).is_err(),
            "relative path must be rejected"
        );
        assert!(
            save_replay_buffer_impl(
                &app,
                &dir,
                Some(dir.join("../escape.mp4").to_string_lossy().into_owned()),
            )
            .is_err(),
            "parent traversal must be rejected"
        );
        assert!(
            save_replay_buffer_impl(
                &app,
                &dir,
                Some(dir.join("not-video.txt").to_string_lossy().into_owned()),
            )
            .is_err(),
            "non-mp4 extension must be rejected"
        );

        // Default path: `<app_data_dir>/recordings/replay-<ts>.mp4`.
        let default_res =
            save_replay_buffer_impl(&app, &dir, None).expect("save replay to default dir");
        let default_path = PathBuf::from(&default_res.path);
        assert!(default_path.is_file());
        assert_eq!(
            default_path.parent(),
            Some(dir.join(RECORDINGS_SUBDIR).as_path())
        );
        let file_name = default_path
            .file_name()
            .and_then(|n| n.to_str())
            .expect("utf-8 filename");
        assert!(file_name.starts_with("replay-") && file_name.ends_with(".mp4"));
        assert_eq!(default_res.gop_count, 2);
        assert_eq!(default_res.packet_count, 3);
        assert_eq!(
            default_res.duration_90khz,
            u64::from(DEFAULT_SAMPLE_DURATION_90KHZ) * 3
        );

        // Verify the saved file is a valid standalone ISO BMFF fMP4 (`ftyp`, `moov`, `moof`, `mdat`, ...).
        let bytes = std::fs::read(&default_path).expect("read saved replay");
        assert_eq!(bytes.len(), default_res.bytes_written);
        let boxes = parse_box_headers(&bytes).expect("valid ISO BMFF boxes");
        let box_types: Vec<[u8; 4]> = boxes.iter().map(|b| b.box_type).collect();
        assert_eq!(
            box_types,
            vec![*b"ftyp", *b"moov", *b"moof", *b"mdat", *b"moof", *b"mdat"]
        );

        // Explicit safe absolute `.mp4` path also succeeds.
        let explicit_target = dir.join("custom").join("drop-moment.mp4");
        let explicit_res = save_replay_buffer_impl(
            &app,
            &dir,
            Some(explicit_target.to_string_lossy().into_owned()),
        )
        .expect("save replay to explicit path");
        assert_eq!(PathBuf::from(&explicit_res.path), explicit_target);
        assert!(explicit_target.is_file());
        assert_eq!(explicit_res.bytes_written, default_res.bytes_written);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stop_recording_removes_empty_init_only_file_and_status_reports_jpeg_ring() {
        let app = AppState::new();
        let dir = make_temp_dir("empty-stop");

        let started = start_recording_to_dir_impl(&app, Some(&dir), Some(1280), Some(720))
            .expect("start recording to dir");
        assert!(started.is_recording);

        let rec_dir = dir.join(RECORDINGS_SUBDIR);
        let created_files: Vec<PathBuf> = std::fs::read_dir(&rec_dir)
            .expect("read recordings dir")
            .filter_map(|e| e.ok().map(|entry| entry.path()))
            .collect();
        assert_eq!(created_files.len(), 1);
        assert!(created_files[0].is_file());

        // Stopping with 0 frames and no ffmpeg child must remove the empty init-only `.mp4`.
        let stopped = stop_recording_impl(&app).expect("stop empty recording");
        assert!(!stopped.is_recording);
        assert!(
            !created_files[0].exists(),
            "empty init-segment-only mp4 must be removed on stop"
        );

        // Pushing JPEG frames into the idle replay ring is reflected in get_recorder_status.
        let fake_jpeg = [0xFFu8, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0xFF, 0xD9];
        for _ in 0..20 {
            push_recorder_jpeg_frame_impl(&app, &fake_jpeg).expect("push idle jpeg");
        }
        let status = get_recorder_status_impl(&app).expect("status with jpeg ring");
        assert_eq!(status.replay_gop_count, 1);
        assert_eq!(status.replay_packet_count, 20);
        assert_eq!(status.replay_retained_bytes, 20 * fake_jpeg.len());
        assert_eq!(status.replay_retained_secs, 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replay_schedule_resamples_mixed_cadence_to_real_time() {
        let ms = |v: u64| std::time::Duration::from_millis(v);
        // 100 ms idle pushes, then ~33 ms pushes once recording starts.
        let offsets = [ms(0), ms(100), ms(200), ms(233), ms(266), ms(300)];
        let schedule = replay_schedule(&offsets, 30);
        // 0.3 s at 30 fps = ticks 0..=9; each tick shows the newest frame
        // pushed at or before it, so playback lasts as long as capture.
        assert_eq!(schedule, vec![0, 0, 0, 1, 1, 1, 2, 3, 4, 5]);
        assert!(replay_schedule(&[], 30).is_empty());
        assert_eq!(replay_schedule(&[ms(0)], 30), vec![0]);
    }

    #[test]
    fn replay_ring_keeps_fifteen_seconds_whatever_the_push_cadence() {
        use std::collections::VecDeque;
        let t0 = std::time::Instant::now();
        // Idle cadence (100 ms) for 20 s: only the last 15 s survive
        // (the old frame-count cap kept 45 s at this cadence).
        let mut ring = VecDeque::new();
        for i in 0..=200u64 {
            push_replay_frame(
                &mut ring,
                t0 + std::time::Duration::from_millis(i * 100),
                vec![0xFF],
            );
        }
        let span = ring.back().unwrap().at - ring.front().unwrap().at;
        assert_eq!(span, REPLAY_WINDOW);
        assert_eq!(ring.len(), 151);
        // A burst faster than 30 fps is bounded by the frame cap.
        let mut burst = VecDeque::new();
        for i in 0..1_000u64 {
            push_replay_frame(
                &mut burst,
                t0 + std::time::Duration::from_millis(i * 5),
                vec![0xFF],
            );
        }
        assert_eq!(burst.len(), MAX_REPLAY_JPEG_FRAMES);
    }

    #[test]
    fn failed_paced_encoder_promotion_removes_zero_frame_mp4_and_returns_to_idle() {
        let app = AppState::new();
        let dir = make_temp_dir("failed-paced");

        let started = start_recording_to_dir_impl(&app, Some(&dir), Some(1280), Some(720))
            .expect("start recording to dir");
        assert!(started.is_recording);

        let rec_dir = dir.join(RECORDINGS_SUBDIR);
        let created_files: Vec<PathBuf> = std::fs::read_dir(&rec_dir)
            .expect("read recordings dir")
            .filter_map(|e| e.ok().map(|entry| entry.path()))
            .collect();
        assert_eq!(created_files.len(), 1);
        assert!(created_files[0].is_file());

        // Simulate PacedEncoder::start failing with a missing ffmpeg binary.
        let mut guard = app.recorder_session.lock().expect("lock recorder_session");
        let err = promote_raw_file_to_paced(
            &mut guard,
            Path::new("/nonexistent/chromaticity-missing-ffmpeg"),
            &app.broadcast_audio,
            vec![0xFF, 0xD8, 0xFF, 0xD9],
        )
        .expect_err("missing ffmpeg must fail promotion");
        assert!(err.contains("local video recording"));
        assert!(!guard.is_recording());
        assert_eq!(guard.state_name(), "idle");
        assert_eq!(guard.config().width, 1280);
        assert_eq!(guard.config().height, 720);
        drop(guard);

        // Corrupt 0-frame init-only `.mp4` must have been deleted automatically.
        assert!(
            !created_files[0].exists(),
            "0-frame mp4 must be removed when PacedEncoder::start fails"
        );
        assert_eq!(app.inspect_state_machines_snapshot()["recorder"], "idle");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recording_output_args_default_preserves_legacy_flags() {
        let path = Path::new("/tmp/default-recording.mp4");
        let args = recording_output_args(path, &RecordingQualityOptions::default());
        let expected_encoder = if cfg!(target_os = "macos") {
            "h264_videotoolbox"
        } else {
            "libx264"
        };
        assert_eq!(
            args,
            vec![
                "-c:v",
                expected_encoder,
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-b:a",
                "192k",
                "-movflags",
                "+frag_keyframe+empty_moov+default_base_moof",
                "/tmp/default-recording.mp4",
            ]
        );
    }

    #[test]
    fn crf_to_videotoolbox_qv_maps_clamped_crf_inversely() {
        assert_eq!(crf_to_videotoolbox_qv(1), 85);
        assert_eq!(crf_to_videotoolbox_qv(MIN_RECORDING_CRF), 85);
        assert_eq!(crf_to_videotoolbox_qv(20), 71);
        assert_eq!(crf_to_videotoolbox_qv(MAX_RECORDING_CRF), 35);
        assert_eq!(crf_to_videotoolbox_qv(99), 35);
        // Monotonically non-increasing across the entire clamped CRF range.
        for crf in MIN_RECORDING_CRF..MAX_RECORDING_CRF {
            assert!(
                crf_to_videotoolbox_qv(crf) >= crf_to_videotoolbox_qv(crf + 1),
                "expected q:v to decrease as CRF increases ({crf} -> {})",
                crf + 1
            );
        }
    }

    #[test]
    fn recording_output_args_applies_custom_crf_bitrate_resolution_and_fps() {
        let path = Path::new("/tmp/custom-recording.mp4");
        // Bitrate-targeted mode emits `-b:v` and omits quality-only `-crf`/`-q:v`.
        let bitrate_quality = RecordingQualityOptions {
            crf: Some(20),
            video_bitrate_kbps: Some(8_500),
            audio_bitrate_kbps: Some(256),
            width: Some(1920),
            height: Some(1080),
            fps: Some(60),
            separate_audio_tracks: false,
        };
        let args = recording_output_args(path, &bitrate_quality);
        assert!(args.windows(2).any(|w| w == ["-b:v", "8500k"]));
        assert!(!args.iter().any(|a| a == "-crf" || a == "-q:v"));
        assert!(args.windows(2).any(|w| w == ["-vf", "scale=1920:1080"]));
        assert!(args.windows(2).any(|w| w == ["-r", "60"]));
        assert!(args.windows(2).any(|w| w == ["-b:a", "256k"]));
        assert_eq!(
            args.last().map(String::as_str),
            Some("/tmp/custom-recording.mp4")
        );
        assert_eq!(bitrate_quality.effective_fps(), 60);

        // Quality-based mode (`video_bitrate_kbps: None`) emits `-q:v` on VideoToolbox
        // and `-crf` on libx264.
        let crf_only = RecordingQualityOptions {
            crf: Some(20),
            video_bitrate_kbps: None,
            audio_bitrate_kbps: Some(256),
            width: Some(1920),
            height: Some(1080),
            fps: Some(60),
            separate_audio_tracks: false,
        };
        let vt_args = recording_output_args_for_encoder(path, &crf_only, "h264_videotoolbox");
        assert!(vt_args.windows(2).any(|w| w == ["-q:v", "71"]));
        assert!(!vt_args.iter().any(|a| a == "-crf" || a == "-b:v"));

        let x264_args = recording_output_args_for_encoder(path, &crf_only, "libx264");
        assert!(x264_args.windows(2).any(|w| w == ["-crf", "20"]));
        assert!(!x264_args.iter().any(|a| a == "-q:v" || a == "-b:v"));
    }

    #[test]
    fn recording_output_args_clamps_out_of_range_quality_options() {
        let path = Path::new("/tmp/clamped-recording.mp4");

        // Below-minimum values clamp to safe lower bounds.
        let low = RecordingQualityOptions {
            crf: Some(1),
            video_bitrate_kbps: Some(50),
            audio_bitrate_kbps: Some(8),
            width: Some(1280),
            height: None,
            fps: Some(2),
            separate_audio_tracks: false,
        };
        let low_args = recording_output_args(path, &low);
        assert!(low_args.windows(2).any(|w| w == ["-b:v", "1000k"]));
        assert!(low_args.windows(2).any(|w| w == ["-b:a", "64k"]));
        assert!(low_args.windows(2).any(|w| w == ["-vf", "scale=1280:-2"]));
        assert!(low_args.windows(2).any(|w| w == ["-r", "15"]));
        assert_eq!(low.effective_fps(), 15);

        let low_crf_only = RecordingQualityOptions {
            video_bitrate_kbps: None,
            ..low
        };
        let low_vt = recording_output_args_for_encoder(path, &low_crf_only, "h264_videotoolbox");
        assert!(low_vt.windows(2).any(|w| w == ["-q:v", "85"]));
        let low_x264 = recording_output_args_for_encoder(path, &low_crf_only, "libx264");
        assert!(low_x264.windows(2).any(|w| w == ["-crf", "14"]));

        // Above-maximum values clamp to safe upper bounds.
        let high = RecordingQualityOptions {
            crf: Some(99),
            video_bitrate_kbps: Some(500_000),
            audio_bitrate_kbps: Some(999),
            width: None,
            height: Some(720),
            fps: Some(240),
            separate_audio_tracks: false,
        };
        let high_args = recording_output_args(path, &high);
        assert!(high_args.windows(2).any(|w| w == ["-b:v", "50000k"]));
        assert!(high_args.windows(2).any(|w| w == ["-b:a", "320k"]));
        assert!(high_args.windows(2).any(|w| w == ["-vf", "scale=-2:720"]));
        assert!(high_args.windows(2).any(|w| w == ["-r", "60"]));
        assert_eq!(high.effective_fps(), 60);

        let high_crf_only = RecordingQualityOptions {
            video_bitrate_kbps: None,
            ..high
        };
        let high_vt = recording_output_args_for_encoder(path, &high_crf_only, "h264_videotoolbox");
        assert!(high_vt.windows(2).any(|w| w == ["-q:v", "35"]));
        let high_x264 = recording_output_args_for_encoder(path, &high_crf_only, "libx264");
        assert!(high_x264.windows(2).any(|w| w == ["-crf", "35"]));
    }

    #[test]
    fn configurable_replay_duration_prunes_jpeg_and_fmp4_rings_and_clamps_bounds() {
        let app = AppState::new();
        let initial = get_recorder_status_impl(&app).expect("initial status");
        assert_eq!(initial.replay_duration_secs, 15);
        assert_eq!(initial.replay_max_duration_secs, 15);

        // Clamping: below 5 -> 5, above 120 -> 120, presets 30 / 60 pass through.
        assert_eq!(set_replay_buffer_duration_impl(&app, 1).unwrap(), 5);
        assert_eq!(set_replay_buffer_duration_impl(&app, 999).unwrap(), 120);
        assert_eq!(set_replay_buffer_duration_impl(&app, 60).unwrap(), 60);

        // Push 50 seconds of JPEG frames at 2 fps (101 frames spanning 0..=50 s) under 60 s cap.
        let t0 = std::time::Instant::now();
        {
            let mut ring = app.replay_jpeg_ring.lock().unwrap();
            let window_secs = app.replay_duration_secs.load(Ordering::Relaxed);
            for i in 0..=100u64 {
                push_replay_frame_with_window(
                    &mut ring,
                    t0 + Duration::from_millis(i * 500),
                    vec![0xFF, 0xD8, 0xFF, 0xD9],
                    window_secs,
                );
            }
            let span = ring.back().unwrap().at - ring.front().unwrap().at;
            assert_eq!(span, Duration::from_secs(50));
            assert_eq!(ring.len(), 101);
        }

        // Shrinking to 30 s immediately prunes the JPEG ring to 30 s.
        assert_eq!(set_replay_buffer_duration_impl(&app, 30).unwrap(), 30);
        {
            let ring = app.replay_jpeg_ring.lock().unwrap();
            let span = ring.back().unwrap().at - ring.front().unwrap().at;
            assert_eq!(span, Duration::from_secs(30));
            assert_eq!(ring.len(), 61);
        }

        // Shrinking to 15 s prunes further to 15 s and updates status snapshot.
        assert_eq!(set_replay_buffer_duration_impl(&app, 15).unwrap(), 15);
        {
            let ring = app.replay_jpeg_ring.lock().unwrap();
            let span = ring.back().unwrap().at - ring.front().unwrap().at;
            assert_eq!(span, Duration::from_secs(15));
            assert_eq!(ring.len(), 31);
        }
        let status = get_recorder_status_impl(&app).expect("updated status");
        assert_eq!(status.replay_duration_secs, 15);
        assert_eq!(status.replay_max_duration_secs, 15);

        // Verify fMP4 ReplayBuffer also evicts GOPs when duration shrinks.
        assert_eq!(set_replay_buffer_duration_impl(&app, 30).unwrap(), 30);
        {
            let mut replay = app.replay_buffer.lock().unwrap();
            // 20 one-second keyframes (90_000 ticks each = 20 s total).
            for sec in 0..20u64 {
                replay.push_packet(EncodedPacket {
                    pts_90khz: sec * 90_000,
                    dts_90khz: sec * 90_000,
                    duration_90khz: 90_000,
                    is_keyframe: true,
                    data: vec![0x00, 0x00, 0x00, 0x04, 0x65, 0x88, 0x84, 0x21],
                });
            }
            assert_eq!(replay.gop_count(), 20);
        }
        assert_eq!(set_replay_buffer_duration_impl(&app, 10).unwrap(), 10);
        {
            let replay = app.replay_buffer.lock().unwrap();
            assert_eq!(replay.gop_count(), 10);
            assert_eq!(replay.max_duration_secs(), 10);
        }
    }

    #[test]
    fn pause_and_resume_recording_state_transitions_and_frame_gating() {
        let app = AppState::new();
        let dir = make_temp_dir("pause-resume");

        // Pausing or resuming while idle must fail cleanly.
        let pause_idle_err = pause_recording_impl(&app).expect_err("pause while idle must fail");
        assert!(pause_idle_err.contains("cannot `pause` from `idle`"));
        let resume_idle_err = resume_recording_impl(&app).expect_err("resume while idle must fail");
        assert!(resume_idle_err.contains("cannot `resume` from `idle`"));

        // Start a disk-backed recording session.
        let started = start_recording_to_dir_impl(&app, Some(&dir), Some(1280), Some(720))
            .expect("start recording");
        assert_eq!(started.state, "recording");
        assert!(started.is_recording);
        assert!(!started.is_paused);

        // Resuming while actively recording must fail.
        let resume_active_err =
            resume_recording_impl(&app).expect_err("resume while recording must fail");
        assert!(resume_active_err.contains("cannot `resume` from `recording`"));

        // Pause recording.
        let paused = pause_recording_impl(&app).expect("pause recording");
        assert_eq!(paused.state, "paused");
        assert!(paused.is_recording);
        assert!(paused.is_paused);
        assert_eq!(app.inspect_state_machines_snapshot()["recorder"], "paused");
        {
            let guard = app.recorder_session.lock().unwrap();
            assert!(guard.is_recording());
            assert!(guard.is_paused());
            assert!(
                !guard.is_disk_recording(),
                "paused recording must gate disk recording push cadence"
            );
        }

        // Double pause must fail.
        let double_pause = pause_recording_impl(&app).expect_err("double pause must fail");
        assert!(double_pause.contains("cannot `pause` from `paused`"));

        // Pushing JPEG frames while paused must still update the replay ring
        // while skipping the active recording sink (no ffmpeg promotion).
        let fake_jpeg = [0xFFu8, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0xFF, 0xD9];
        for _ in 0..5 {
            let frames =
                push_recorder_jpeg_frame_impl(&app, &fake_jpeg).expect("push jpeg while paused");
            assert_eq!(frames, 0, "paused RawFile must not promote or advance");
        }
        let status_after_jpeg = get_recorder_status_impl(&app).expect("status while paused");
        assert!(status_after_jpeg.is_paused);
        assert_eq!(status_after_jpeg.replay_packet_count, 5);

        // Pushing H.264 packets while paused updates replay buffer but skips muxer fragments.
        let nal_key = vec![0x00, 0x00, 0x00, 0x04, 0x65, 0x88, 0x84, 0x21];
        let after_pkt1 = push_recorder_packet_impl(&app, nal_key.clone(), true, 90_000)
            .expect("push packet 1 while paused");
        let after_pkt2 = push_recorder_packet_impl(&app, nal_key, true, 93_000)
            .expect("push packet 2 while paused");
        assert_eq!(after_pkt1.fragments_written, 0);
        assert_eq!(after_pkt2.fragments_written, 0);
        assert_eq!(after_pkt2.replay_gop_count, 2);

        // Resume transitions back to active recording.
        let resumed = resume_recording_impl(&app).expect("resume recording");
        assert_eq!(resumed.state, "recording");
        assert!(resumed.is_recording);
        assert!(!resumed.is_paused);
        assert_eq!(
            app.inspect_state_machines_snapshot()["recorder"],
            "recording"
        );

        // Pause again and verify stop_recording finalizes cleanly while paused.
        let paused_again = pause_recording_impl(&app).expect("pause again");
        assert!(paused_again.is_paused);
        let stopped = stop_recording_impl(&app).expect("stop while paused must succeed");
        assert_eq!(stopped.state, "idle");
        assert!(!stopped.is_recording);
        assert!(!stopped.is_paused);
        assert_eq!(app.inspect_state_machines_snapshot()["recorder"], "idle");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn separate_audio_tracks_options_serialization_and_streaming_wav_sidecar() {
        // Default deserialization omits `separate_audio_tracks` -> false.
        let default_opts: RecordingQualityOptions =
            serde_json::from_str("{}").expect("deserialize default options");
        assert!(!default_opts.separate_audio_tracks);

        // Explicit `separate_audio_tracks: true` survives serde round-trip and clamping.
        let opts: RecordingQualityOptions =
            serde_json::from_str(r#"{"crf": 20, "separate_audio_tracks": true}"#)
                .expect("deserialize separate_audio_tracks");
        assert!(opts.separate_audio_tracks);
        assert!(opts.clamped().separate_audio_tracks);

        // Sidecar path derivation.
        let (master_p, mic_p) = sidecar_wav_paths(Path::new("/tmp/recordings/set-01.mp4"));
        assert_eq!(master_p, PathBuf::from("/tmp/recordings/set-01-master.wav"));
        assert_eq!(mic_p, PathBuf::from("/tmp/recordings/set-01-mic.wav"));

        // Direct StreamingWavWriter unit check (header layout + NaN/clipping sanitization).
        let dir = make_temp_dir("wav-sidecar");
        let direct_wav = dir.join("direct-master.wav");
        {
            let mut writer = StreamingWavWriter::create(direct_wav.clone()).expect("create wav");
            writer
                .write_f32_samples(&[0.5, -0.5, 2.0, -2.0, f32::NAN, f32::INFINITY])
                .expect("write pcm");
            assert_eq!(writer.data_bytes(), 12);
            let finished = writer.finish().expect("finish wav");
            assert_eq!(finished, direct_wav);
        }
        let raw = std::fs::read(&direct_wav).expect("read direct wav");
        assert_eq!(raw.len(), 44 + 12);
        assert_eq!(&raw[0..4], b"RIFF");
        assert_eq!(
            u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]),
            36 + 12
        );
        assert_eq!(&raw[8..12], b"WAVE");
        assert_eq!(&raw[12..16], b"fmt ");
        assert_eq!(u16::from_le_bytes([raw[20], raw[21]]), 1); // PCM
        assert_eq!(u16::from_le_bytes([raw[22], raw[23]]), 2); // stereo
        assert_eq!(
            u32::from_le_bytes([raw[24], raw[25], raw[26], raw[27]]),
            BROADCAST_RATE_HZ
        );
        assert_eq!(u16::from_le_bytes([raw[34], raw[35]]), 16); // 16-bit
        assert_eq!(&raw[36..40], b"data");
        assert_eq!(u32::from_le_bytes([raw[40], raw[41], raw[42], raw[43]]), 12);
        // Verify NaN/Infinity mapped to 0 and +/-2.0 clamped to +/-32767.
        assert_eq!(i16::from_le_bytes([raw[48], raw[49]]), 32_767);
        assert_eq!(i16::from_le_bytes([raw[50], raw[51]]), -32_767);
        assert_eq!(i16::from_le_bytes([raw[52], raw[53]]), 0);
        assert_eq!(i16::from_le_bytes([raw[54], raw[55]]), 0);

        // End-to-end recorder session with `separate_audio_tracks: true`.
        let app = AppState::new();
        app.broadcast_audio.set_drift_steering(false);
        let started = start_recording_to_dir_with_options_impl(
            &app,
            Some(&dir),
            RecordingQualityOptions {
                separate_audio_tracks: true,
                ..RecordingQualityOptions::default()
            },
        )
        .expect("start multi-track recording");
        assert!(started.is_recording);
        assert!(started.separate_audio_tracks);

        // Push 2 blocks of 48 kHz stereo audio through BroadcastAudio.
        let block_samples = crate::broadcast_audio::BLOCK_FRAMES * 2;
        let tone = vec![0.25_f32; block_samples];
        let mut input = vec![0.0_f32; block_samples];
        let mut output = vec![0.0_f32; block_samples];
        for _ in 0..2 {
            app.broadcast_audio.tap.push(BROADCAST_RATE_HZ, 2, &tone);
            app.broadcast_audio
                .step(&app.broadcast_mixer, &mut input, &mut output);
        }

        // Stop recording and verify the finalized `<stem>-master.wav` sidecar exists and is valid.
        let stopped = stop_recording_impl(&app).expect("stop multi-track recording");
        assert!(!stopped.is_recording);
        assert!(!stopped.separate_audio_tracks);

        let rec_dir = dir.join(RECORDINGS_SUBDIR);
        let wav_files: Vec<PathBuf> = std::fs::read_dir(&rec_dir)
            .expect("read recordings dir")
            .filter_map(|e| e.ok().map(|entry| entry.path()))
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("wav"))
            .collect();
        assert_eq!(
            wav_files.len(),
            1,
            "expected one finalized -master.wav sidecar"
        );
        let master_name = wav_files[0]
            .file_name()
            .and_then(|n| n.to_str())
            .expect("utf8 wav name");
        assert!(
            master_name.ends_with("-master.wav"),
            "unexpected sidecar filename: {master_name}"
        );
        let wav_bytes = std::fs::read(&wav_files[0]).expect("read master wav");
        assert!(
            wav_bytes.len() > 44,
            "expected streamed PCM samples beyond 44-byte WAV header, got {} bytes",
            wav_bytes.len()
        );
        assert_eq!(&wav_bytes[0..4], b"RIFF");
        assert_eq!(&wav_bytes[8..12], b"WAVE");
        let riff_len =
            u32::from_le_bytes([wav_bytes[4], wav_bytes[5], wav_bytes[6], wav_bytes[7]]) as usize;
        let data_len =
            u32::from_le_bytes([wav_bytes[40], wav_bytes[41], wav_bytes[42], wav_bytes[43]])
                as usize;
        assert_eq!(riff_len, wav_bytes.len() - 8);
        assert_eq!(data_len, wav_bytes.len() - 44);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
