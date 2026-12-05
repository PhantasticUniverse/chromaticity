// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Shell-owned Mix program compositor thread (milestone 4c-2).
//!
//! Runs [`chromaticity_render::ProgramCompositor`] on an absolute-deadline
//! 30 Hz thread inside [`crate::app_nap::with_app_nap_disabled`], independent
//! of the webview's `requestAnimationFrame` clock (which macOS stops when the
//! main window is minimised).
//!
//! ## Layer sources
//!
//! - **Library `.chroma` scene layers** (`kind == "shader"` whose `scene_id`
//!   resolves to a `.chroma` package with `main.glsl`) are rendered directly
//!   on the GPU via up to [`MAX_SCENE_LAYERS`] (4) independent
//!   [`crate::render::SceneSlot`]s sharing the shell's `wgpu::Device` and
//!   `wgpu::Queue` (`opaque: true`). They never pause when the webview stops.
//! - **Bridge layers** (webcam, screen capture, YouTube, local video, text,
//!   Syphon, or shader stand-ins without a `.chroma` package) read from
//!   per-layer latest-frame mailboxes ([`ProgramBridgeMailboxes`]). When a
//!   bridge mailbox goes stale (`> BRIDGE_FRESH_FOR`), the thread holds its
//!   last frame if `graphics.native_output_hold_mix` is enabled, or drops it
//!   to transparent while native scene layers keep animating.
//!
//! ## Zero-copy handoff to native output
//!
//! Each completed frame is copied on the GPU (`copy_texture_to_texture`) into
//! a double-buffered `Arc<wgpu::Texture>` pair on the shared `wgpu::Device`
//! and published into [`ProgramTextureOutput`]. [`crate::native_output`]
//! clones the `Arc<wgpu::Texture>` and draws it straight through
//! `SurfacePresenter::draw_scene` with zero CPU readback and zero lock
//! contention.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use chromaticity_audio::{AudioUniformSnapshot, SynAudioEnvelopeBank};
use chromaticity_render::wgpu;
use chromaticity_render::{
    MAX_PROGRAM_LAYERS, MixLayerSpec, MultipassRenderer, ProgramCompositor, ProgramLayer,
    ProgramLayerParams, TransitionMode,
};
use tauri::{AppHandle, Manager};

use crate::commands::render::gather_frame_inputs;
use crate::frame_stats::{Durations, REPORT_EVERY};
use crate::program_feed::decode_rgba;
use crate::render::{
    ExternalClockSample, SceneSlot, render_slot_visit, resolve_bpm_uniforms_with_clock,
};
use crate::state::AppState;

/// Default program render dimensions (matches broadcast 720p30 and 4b).
pub const PROGRAM_SIZE: (u32, u32) = (1280, 720);

/// Target frame interval for the shell program thread (~30 Hz).
pub const PROGRAM_TICK: Duration = Duration::from_nanos(33_333_333);

/// Maximum simultaneous native `.chroma` scene layers rendered per program.
pub const MAX_SCENE_LAYERS: usize = 4;

/// How long a bridge-pushed layer frame counts as fresh before the stale
/// policy (`graphics.native_output_hold_mix`) applies.
pub const BRIDGE_FRESH_FOR: Duration = Duration::from_millis(1500);

/// Largest accepted bridge RGBA dimension per edge.
pub const MAX_BRIDGE_DIM: u32 = 1920;

/// Largest accepted bridge payload size in bytes (1920 * 1080 * 4 + 12 header).
pub const MAX_BRIDGE_PAYLOAD_BYTES: usize = (1920 * 1080 * 4) + 12;

/// JPEG quality for recorder, replay ring, stream, and Mix program monitor (4c-3).
pub const PROGRAM_JPEG_QUALITY: u8 = 82;

/// Minimum interval between replay-ring pushes when neither recording nor
/// streaming is active (10 fps, matching Mix's previous webview cadence).
const REPLAY_RING_INTERVAL: Duration = Duration::from_millis(100);

/// How long after a `get_mix_program_frame` poll the program thread keeps
/// producing JPEGs for the Mix program monitor.
const MONITOR_ACTIVE_WINDOW: Duration = Duration::from_secs(1);

/// 4-byte magic prefix for raw RGBA8 bridge layer payloads:
/// `[b'R', b'G', b'B', b'A'][width u32 LE][height u32 LE][rgba bytes...]`.
const RGBA_MAGIC: [u8; 4] = *b"RGBA";
const RGBA_HEADER_LEN: usize = 12;

/// Audio band selector matching `Mix.svelte`'s `AudioLinkSource`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioLinkSource {
    Bass,
    Mid,
    High,
    Beat,
}

impl AudioLinkSource {
    /// Parse Mix's `audioLink.source` name.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "bass" => Self::Bass,
            "mid" => Self::Mid,
            "high" => Self::High,
            "beat" => Self::Beat,
            _ => return None,
        })
    }

    /// Evaluate the band level in `0.0..=1.0`, matching `Mix.svelte::liveAudioBand`.
    #[must_use]
    pub fn sample(self, audio: &AudioUniformSnapshot) -> f32 {
        let b = audio.fft_bands;
        let raw = match self {
            Self::Bass => (b[0] + b[1]) * 0.65,
            Self::Mid => ((b[2] + b[3] + b[4]) / 3.0) * 1.2,
            Self::High => ((b[5] + b[6] + b[7]) / 3.0) * 1.3,
            Self::Beat => audio.peak,
        };
        if raw.is_finite() {
            raw.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
}

/// Native Rust media source descriptor for a Mix program layer (milestone 4c-4).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum NativeMediaSource {
    /// Not a native media layer (handled as `.chroma` scene or webview bridge).
    #[default]
    None,
    /// Native `cosmic-text` overlay rasterized in Rust.
    Text { content: String, color_rgb: [u8; 3] },
    /// Static local image file (PNG/JPEG/WebP/GIF) decoded once in Rust.
    Image { path: PathBuf },
    /// Local video file or resolved YouTube stream or macOS screen capture via `ffmpeg`.
    Video {
        source: crate::native_media::VideoSource,
    },
    /// Live webcam capture via `nokhwa` (`input-native`; milestone 4c-5).
    Webcam { device_index: u32 },
}

/// One layer in the active Mix program stack (bottom-to-top draw order).
#[derive(Debug, Clone, PartialEq)]
pub struct ProgramLayerInput {
    /// Stable Mix layer identifier.
    pub id: String,
    /// Optional `.chroma` scene identifier when `kind == "shader"`.
    pub scene_id: Option<String>,
    /// Optional native Rust media source (text, image, video, or YouTube).
    pub native_media: NativeMediaSource,
    /// Compositor parameters (transform, crop, opacity, blend, keying, grade).
    pub spec: MixLayerSpec,
    /// Audio band for `spec.audio_link`, if any.
    pub audio_source: Option<AudioLinkSource>,
}

/// Decoded or encoded frame pushed by the webview for one bridge layer.
#[derive(Debug, Clone)]
pub enum BridgeFrame {
    /// Opaque JPEG bytes (decoded on seq change via `zune-jpeg`, `opaque: true`).
    Jpeg(Arc<Vec<u8>>),
    /// Straight-alpha RGBA8 pixels (row 0 = top, preserves transparency).
    Rgba {
        size: (u32, u32),
        bytes: Arc<Vec<u8>>,
    },
}

/// Latest frame received for a single bridge layer.
#[derive(Debug, Clone)]
pub struct BridgeSlot {
    pub seq: u64,
    pub arrived_at: Instant,
    pub frame: BridgeFrame,
}

/// Parse a raw IPC payload for `push_mix_layer_frame` into a [`BridgeFrame`].
///
/// Accepts either:
/// - a JPEG buffer starting with `0xFF 0xD8`, or
/// - an `"RGBA"`-prefixed frame: `[b"RGBA"][width u32 LE][height u32 LE][rgba]`.
///
/// # Errors
///
/// Rejects empty, oversized, unknown-format, or length-mismatched payloads.
pub fn parse_bridge_payload(body: &[u8]) -> Result<BridgeFrame, String> {
    if body.is_empty() {
        return Err("empty mix layer frame".into());
    }
    if body.len() > MAX_BRIDGE_PAYLOAD_BYTES {
        return Err(format!(
            "mix layer frame too large ({} bytes, max {MAX_BRIDGE_PAYLOAD_BYTES})",
            body.len()
        ));
    }
    if body.len() >= 2 && body[0] == 0xFF && body[1] == 0xD8 {
        return Ok(BridgeFrame::Jpeg(Arc::new(body.to_vec())));
    }
    if body.len() >= RGBA_HEADER_LEN && body[..4] == RGBA_MAGIC {
        let mut wb = [0u8; 4];
        let mut hb = [0u8; 4];
        wb.copy_from_slice(&body[4..8]);
        hb.copy_from_slice(&body[8..12]);
        let w = u32::from_le_bytes(wb);
        let h = u32::from_le_bytes(hb);
        if w == 0 || h == 0 || w > MAX_BRIDGE_DIM || h > MAX_BRIDGE_DIM {
            return Err(format!(
                "mix layer RGBA frame {w}x{h} outside 1..={MAX_BRIDGE_DIM}"
            ));
        }
        let expected = w as usize * h as usize * 4;
        let rgba = &body[RGBA_HEADER_LEN..];
        if rgba.len() != expected {
            return Err(format!(
                "mix layer RGBA frame {w}x{h} needs {expected} bytes, got {}",
                rgba.len()
            ));
        }
        return Ok(BridgeFrame::Rgba {
            size: (w, h),
            bytes: Arc::new(rgba.to_vec()),
        });
    }
    Err("mix layer frame must be JPEG (0xFF 0xD8) or RGBA-prefixed".into())
}

/// Thread-safe per-layer latest-frame mailboxes for webview-bridged Mix layers.
#[derive(Debug, Default)]
pub struct ProgramBridgeMailboxes {
    slots: Mutex<HashMap<String, BridgeSlot>>,
    seq: AtomicU64,
}

impl ProgramBridgeMailboxes {
    /// Store a parsed frame for `layer_id` at timestamp `now`, returning its sequence.
    pub fn push(&self, layer_id: String, frame: BridgeFrame, now: Instant) -> u64 {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let mut guard = match self.slots.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.insert(
            layer_id,
            BridgeSlot {
                seq,
                arrived_at: now,
                frame,
            },
        );
        seq
    }

    /// Snapshot the latest slot for `layer_id`, if any.
    #[must_use]
    pub fn get(&self, layer_id: &str) -> Option<BridgeSlot> {
        let guard = match self.slots.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.get(layer_id).cloned()
    }

    /// Retain only mailboxes belonging to active layer IDs so removed layers
    /// do not leak memory.
    pub fn retain_ids(&self, active_ids: &[String]) {
        let mut guard = match self.slots.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.retain(|id, _| active_ids.iter().any(|active| active == id));
    }

    /// Remove all layer mailboxes.
    pub fn clear(&self) {
        let mut guard = match self.slots.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.clear();
    }

    /// Number of active per-layer bridge mailboxes currently populated.
    #[must_use]
    pub fn len(&self) -> usize {
        let guard = match self.slots.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.len()
    }

    /// Return `true` when no bridge mailboxes are populated.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Debug, Default)]
struct ProgramTextureSlot {
    generation: u64,
    latest: Option<(u64, Arc<wgpu::Texture>)>,
}

/// Zero-copy latest composited program texture published by the program thread
/// and consumed by [`crate::native_output`].
///
/// Generation-gated so a dying `render_tick` from a previous thread generation
/// cannot publish a ghost Mix frame after [`Self::clear`] or a newer start.
#[derive(Debug, Default)]
pub struct ProgramTextureOutput {
    slot: Mutex<ProgramTextureSlot>,
    seq: AtomicU64,
}

impl ProgramTextureOutput {
    /// Set the active publisher generation and clear any stale texture from
    /// prior generations.
    pub fn set_generation(&self, generation: u64) {
        let mut guard = match self.slot.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if guard.generation != generation {
            guard.generation = generation;
            guard.latest = None;
        }
    }

    /// Publish a finished GPU texture only if `generation` matches the active
    /// generation, returning its monotonic sequence number or `None` if stale.
    pub fn publish_for_generation(
        &self,
        generation: u64,
        texture: Arc<wgpu::Texture>,
    ) -> Option<u64> {
        let mut guard = match self.slot.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if guard.generation != generation {
            return None;
        }
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        guard.latest = Some((seq, texture));
        Some(seq)
    }

    /// Publish a finished GPU texture at the current generation (used by unit tests).
    pub fn publish(&self, texture: Arc<wgpu::Texture>) -> u64 {
        let mut guard = match self.slot.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        guard.latest = Some((seq, texture));
        seq
    }

    /// Clone the newest published `(seq, Arc<wgpu::Texture>)`, if the Mix
    /// program compositor is active.
    #[must_use]
    pub fn latest(&self) -> Option<(u64, Arc<wgpu::Texture>)> {
        let guard = match self.slot.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard
            .latest
            .as_ref()
            .map(|(seq, tex)| (*seq, Arc::clone(tex)))
    }

    /// Advance the active generation and clear the published texture (returning
    /// native output to the Perform scene and rejecting any in-flight old-generation publish).
    pub fn clear(&self) {
        let mut guard = match self.slot.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.generation = guard.generation.wrapping_add(1);
        guard.latest = None;
    }

    /// Clear the published texture only if `generation` is still active so an
    /// exiting old thread never wipes a newly started generation's output.
    pub fn clear_for_generation(&self, generation: u64) {
        let mut guard = match self.slot.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if guard.generation == generation {
            guard.latest = None;
        }
    }
}

/// Sequence, pixel size, and JPEG bytes of one encoded Mix program frame.
pub type EncodedProgramFrame = (u64, (u32, u32), Arc<Vec<u8>>);

#[derive(Debug, Default)]
struct ProgramJpegSlot {
    generation: u64,
    latest: Option<EncodedProgramFrame>,
}

/// Latest JPEG-encoded Mix program frame shared with the Mix program monitor
/// (`get_mix_program_frame`, milestone 4c-3).
#[derive(Debug, Default)]
pub struct ProgramJpegOutput {
    slot: Mutex<ProgramJpegSlot>,
    last_polled_at: Mutex<Option<Instant>>,
}

impl ProgramJpegOutput {
    /// Set the active publisher generation and clear any stale JPEG from prior generations.
    pub fn set_generation(&self, generation: u64) {
        let mut guard = match self.slot.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if guard.generation != generation {
            guard.generation = generation;
            guard.latest = None;
        }
    }

    /// Store the latest encoded JPEG frame only if `generation` is still active.
    pub fn publish_for_generation(
        &self,
        generation: u64,
        seq: u64,
        size: (u32, u32),
        jpeg: Arc<Vec<u8>>,
    ) -> bool {
        let mut guard = match self.slot.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if guard.generation != generation {
            return false;
        }
        guard.latest = Some((seq, size, jpeg));
        true
    }

    /// Store the latest encoded JPEG frame for `seq` at the current generation.
    pub fn publish(&self, seq: u64, size: (u32, u32), jpeg: Arc<Vec<u8>>) {
        let mut guard = match self.slot.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.latest = Some((seq, size, jpeg));
    }

    /// Record a monitor poll at `now` and return the newest frame only when its
    /// sequence differs from `since_seq`.
    #[must_use]
    pub fn poll(&self, since_seq: Option<u64>, now: Instant) -> Option<EncodedProgramFrame> {
        {
            let mut polled = match self.last_polled_at.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            *polled = Some(now);
        }
        let guard = match self.slot.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let (seq, size, jpeg) = guard.latest.as_ref()?;
        if since_seq == Some(*seq) {
            return None;
        }
        Some((*seq, *size, Arc::clone(jpeg)))
    }

    /// Return `true` if a program monitor polled within [`MONITOR_ACTIVE_WINDOW`].
    #[must_use]
    pub fn has_recent_reader(&self, now: Instant) -> bool {
        let polled = match self.last_polled_at.lock() {
            Ok(g) => *g,
            Err(p) => *p.into_inner(),
        };
        polled.is_some_and(|t| now.saturating_duration_since(t) <= MONITOR_ACTIVE_WINDOW)
    }

    /// Advance the active generation and forget the cached JPEG frame and reader timestamp.
    pub fn clear(&self) {
        {
            let mut guard = match self.slot.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.generation = guard.generation.wrapping_add(1);
            guard.latest = None;
        }
        let mut polled = match self.last_polled_at.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        *polled = None;
    }

    /// Clear the cached JPEG frame only if `generation` is still active.
    pub fn clear_for_generation(&self, generation: u64) {
        let mut guard = match self.slot.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if guard.generation == generation {
            guard.latest = None;
        }
    }
}

/// Process-wide monotonic generation allocator for Mix program thread sessions.
static NEXT_PROGRAM_GENERATION: AtomicU64 = AtomicU64::new(1);

/// Optional Studio Mode A/B transition state paired with the active program spec.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProgramDissolveSpec {
    /// Outgoing Program A layer stack (bottom-to-top) during an active transition.
    pub outgoing_layers: Vec<ProgramLayerInput>,
    /// Transition progress in `0.0..=1.0` (`0.0` = outgoing A, `1.0` = incoming B).
    pub progress: f32,
    /// Active transition shader mode (default: [`TransitionMode::Dissolve`]).
    pub mode: TransitionMode,
}

impl ProgramDissolveSpec {
    /// Return `true` when an A/B crossfade is actively mid-transition.
    #[must_use]
    pub fn is_active(&self) -> bool {
        !self.outgoing_layers.is_empty()
            && self.progress.is_finite()
            && self.progress > 0.0
            && self.progress < 1.0
    }
}

/// Active Studio Mode A/B dissolve spec read by the shell program thread.
static PROGRAM_DISSOLVE: LazyLock<Mutex<ProgramDissolveSpec>> =
    LazyLock::new(|| Mutex::new(ProgramDissolveSpec::default()));

/// Explicit lifecycle state machine for the Mix program compositor thread.
///
/// Tracks a monotonic `generation` paired with [`ProgramTextureOutput`] and
/// [`ProgramJpegOutput`] so a dying `render_tick` cannot publish a ghost Mix
/// frame after [`clear`] or a subsequent [`set_spec`].
#[derive(Default)]
pub enum ProgramThreadState {
    /// No Mix program compositor thread is running.
    #[default]
    Idle,
    /// Mix program compositor thread is running for monotonic `generation`.
    Running {
        generation: u64,
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    },
}

impl core::fmt::Debug for ProgramThreadState {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Idle => f.write_str("ProgramThreadState::Idle"),
            Self::Running {
                generation,
                stop,
                thread,
            } => f
                .debug_struct("ProgramThreadState::Running")
                .field("generation", generation)
                .field("stop_signalled", &stop.load(Ordering::Acquire))
                .field("thread_active", &thread.is_some())
                .finish(),
        }
    }
}

impl ProgramThreadState {
    /// Deterministic lowercase lifecycle state label for diagnostics (`inspect_state_machines`).
    #[must_use]
    pub fn state_name(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running { stop, .. } => {
                if stop.load(Ordering::Acquire) {
                    "stopping"
                } else {
                    "running"
                }
            }
        }
    }

    /// Signal any running program thread to exit and transition to [`Self::Idle`].
    ///
    /// Joining runs off the calling thread inside [`Drop`] so IPC/main-thread
    /// callers never stall.
    pub fn stop(&mut self) {
        let prev = std::mem::replace(self, Self::Idle);
        drop(prev);
    }
}

impl Drop for ProgramThreadState {
    fn drop(&mut self) {
        if let Self::Running { stop, thread, .. } = self {
            stop.store(true, Ordering::Release);
            if let Some(thread) = thread.take() {
                std::thread::spawn(move || {
                    let _ = thread.join();
                });
            }
        }
    }
}

/// Update the active Mix program layer stack (bottom-to-top) and start or stop
/// the shell program thread accordingly.
///
/// # Errors
///
/// Returns an error if the shared GPU renderer cannot be initialized when
/// starting the program thread.
pub fn set_spec(app: &AppHandle, layers: Vec<ProgramLayerInput>) -> Result<(), String> {
    set_spec_with_dissolve(app, layers, Vec::new(), 0.0)
}

/// Update the active Mix program layer stack (bottom-to-top) together with an
/// optional Studio Mode A/B dissolve outgoing stack and progress (`0.0..=1.0`).
///
/// # Errors
///
/// Returns an error if the shared GPU renderer cannot be initialized when
/// starting the program thread.
pub fn set_spec_with_dissolve(
    app: &AppHandle,
    layers: Vec<ProgramLayerInput>,
    dissolve_outgoing_layers: Vec<ProgramLayerInput>,
    dissolve_progress: f32,
) -> Result<(), String> {
    set_spec_with_transition(
        app,
        layers,
        dissolve_outgoing_layers,
        dissolve_progress,
        TransitionMode::Dissolve,
    )
}

/// Update the active Mix program layer stack (bottom-to-top) together with an
/// optional Studio Mode A/B outgoing stack, transition progress (`0.0..=1.0`),
/// and [`TransitionMode`].
///
/// # Errors
///
/// Returns an error if the shared GPU renderer cannot be initialized when
/// starting the program thread.
pub fn set_spec_with_transition(
    app: &AppHandle,
    layers: Vec<ProgramLayerInput>,
    dissolve_outgoing_layers: Vec<ProgramLayerInput>,
    dissolve_progress: f32,
    transition_mode: TransitionMode,
) -> Result<(), String> {
    let state = app.state::<AppState>();
    let clamped: Vec<ProgramLayerInput> = layers.into_iter().take(MAX_PROGRAM_LAYERS).collect();
    let clamped_outgoing: Vec<ProgramLayerInput> = dissolve_outgoing_layers
        .into_iter()
        .take(MAX_PROGRAM_LAYERS)
        .collect();
    let progress = if dissolve_progress.is_finite() {
        dissolve_progress.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if clamped.is_empty() && clamped_outgoing.is_empty() {
        clear(state.inner());
        return Ok(());
    }
    let mut active_ids: Vec<String> = clamped.iter().map(|l| l.id.clone()).collect();
    for out_layer in &clamped_outgoing {
        if !active_ids.iter().any(|id| id == &out_layer.id) {
            active_ids.push(out_layer.id.clone());
        }
    }
    {
        let mut spec = match state.program_spec.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        *spec = clamped;
    }
    {
        let mut dissolve = match PROGRAM_DISSOLVE.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        *dissolve = ProgramDissolveSpec {
            outgoing_layers: clamped_outgoing,
            progress,
            mode: transition_mode,
        };
    }
    state.program_mailboxes.retain_ids(&active_ids);
    start_if_needed(app)
}

/// Stop the program thread (if running) and clear the spec, mailboxes, and
/// published output texture so native output immediately returns to Perform.
pub fn clear(state: &AppState) {
    {
        let mut guard = match state.program_thread.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.stop();
    }
    {
        let mut spec = match state.program_spec.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        spec.clear();
    }
    {
        let mut dissolve = match PROGRAM_DISSOLVE.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        *dissolve = ProgramDissolveSpec::default();
    }
    state.program_mailboxes.clear();
    state.program_output.clear();
    state.program_jpeg.clear();
}

fn start_if_needed(app: &AppHandle) -> Result<(), String> {
    let state = app.state::<AppState>();
    let mut guard = match state.program_thread.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    if let ProgramThreadState::Running { stop, .. } = &*guard {
        if !stop.load(Ordering::Acquire) {
            return Ok(());
        }
    }

    let (renderer, resource_dir) = {
        let mut gpu = match state.gpu_renderer.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let shared = gpu.renderer()?.share_device();
        let res_dir = gpu.resource_dir().map(PathBuf::from);
        (shared, res_dir)
    };

    let generation = NEXT_PROGRAM_GENERATION.fetch_add(1, Ordering::Relaxed);
    state.program_output.set_generation(generation);
    state.program_jpeg.set_generation(generation);

    let stop = Arc::new(AtomicBool::new(false));
    let thread = {
        let app = app.clone();
        let stop = Arc::clone(&stop);
        std::thread::Builder::new()
            .name("chromaticity-mix-program".into())
            .spawn(move || {
                crate::app_nap::with_app_nap_disabled(
                    "Chromaticity Mix program compositor",
                    move || {
                        run_loop(&app, generation, renderer, resource_dir, &stop);
                    },
                );
            })
            .map_err(|e| format!("mix program thread spawn: {e}"))?
    };
    *guard = ProgramThreadState::Running {
        generation,
        stop,
        thread: Some(thread),
    };
    Ok(())
}

/// Cached GPU texture for one bridge layer, re-uploaded only when its mailbox
/// sequence number changes.
struct CachedBridgeTexture {
    seq: u64,
    size: (u32, u32),
    opaque: bool,
    texture: wgpu::Texture,
}

/// Cached native `.chroma` scene slot paired with its own texture copy target
/// so multiple scene layers can be passed simultaneously to `ProgramCompositor`.
struct CachedSceneLayer {
    scene_id: String,
    slot: SceneSlot,
    texture: wgpu::Texture,
    last_rendered_frame: u64,
}

fn scene_cache_key(layer_id: &str, scene_id: &str) -> String {
    format!("{layer_id}\0{scene_id}")
}

enum ResolvedSource {
    Scene(String),
    Text(String),
    Image(String),
    Video(String),
    Webcam(String),
    Bridge(String),
}

/// Cached `cosmic-text` overlay texture, re-rasterized only when content or color changes.
struct CachedTextLayer {
    content: String,
    color_rgb: [u8; 3],
    texture: wgpu::Texture,
}

/// Cached static image texture decoded once via `image`.
struct CachedImageLayer {
    path: PathBuf,
    texture: wgpu::Texture,
}

/// Active `ffmpeg` rawvideo decoder + GPU texture for a local video, YouTube, or screen layer.
struct CachedVideoLayer {
    decoder: crate::native_media::FfmpegVideoDecoder,
    last_seq: u64,
    texture: wgpu::Texture,
}

/// Maximum automatic hot-plug reconnect attempts before a webcam layer settles
/// into [`WebcamLayerState::Failed`].
const MAX_WEBCAM_RECONNECT_ATTEMPTS: u32 = 5;

/// Base exponential backoff delay before the first webcam hot-plug reconnect attempt.
const WEBCAM_RECONNECT_BASE_BACKOFF: Duration = Duration::from_secs(1);

/// Upper cap on exponential backoff delay between webcam hot-plug reconnect attempts.
const WEBCAM_RECONNECT_MAX_BACKOFF: Duration = Duration::from_secs(8);

/// Explicit lifecycle state for a native `nokhwa` webcam Mix layer (milestone 4c-5).
///
/// Replaces the 2-`Option` + sentinel (`last_seq: 0`, `size: (0, 0)`) struct so
/// uninitialized textures, hot-plug reconnect backoff, and failed captures are
/// distinct compile-time variants.
enum WebcamLayerState {
    /// Opening or reconnecting the webcam device failed; avoids re-opening every 30 Hz tick until device changes.
    Failed { device_index: u32 },
    /// Capture stream faulted or reached EOF; waiting for bounded exponential backoff before retrying.
    Reconnecting {
        device_index: u32,
        next_retry_at: Instant,
        attempts: u32,
    },
    /// Capture stream is open and waiting for its first frame.
    Opening {
        device_index: u32,
        capture: crate::native_media::NativeWebcamCapture,
    },
    /// Capture stream is active and has uploaded at least one frame to `texture`.
    Streaming {
        device_index: u32,
        capture: crate::native_media::NativeWebcamCapture,
        last_seq: u64,
        size: (u32, u32),
        texture: wgpu::Texture,
    },
}

impl WebcamLayerState {
    fn device_index(&self) -> u32 {
        match self {
            Self::Failed { device_index }
            | Self::Reconnecting { device_index, .. }
            | Self::Opening { device_index, .. }
            | Self::Streaming { device_index, .. } => *device_index,
        }
    }

    fn texture(&self) -> Option<&wgpu::Texture> {
        match self {
            Self::Streaming { texture, .. } => Some(texture),
            Self::Failed { .. } | Self::Reconnecting { .. } | Self::Opening { .. } => None,
        }
    }
}

/// Compute bounded exponential backoff (`1s -> 2s -> 4s -> 8s`) for 1-indexed
/// webcam reconnect attempt `attempts`.
fn webcam_reconnect_backoff(attempts: u32) -> Duration {
    let shift = attempts.saturating_sub(1).min(3);
    let secs = WEBCAM_RECONNECT_BASE_BACKOFF
        .as_secs()
        .saturating_mul(1u64 << shift);
    Duration::from_secs(secs).min(WEBCAM_RECONNECT_MAX_BACKOFF)
}

/// Return `true` when a native webcam stream has terminated unexpectedly and
/// should enter hot-plug recovery.
fn is_webcam_stream_disconnected(state: &crate::native_media::MediaStreamState) -> bool {
    matches!(
        state,
        crate::native_media::MediaStreamState::Faulted(_)
            | crate::native_media::MediaStreamState::Eof
    )
}

/// Schedule the next [`WebcamLayerState::Reconnecting`] backoff step, or settle
/// into [`WebcamLayerState::Failed`] once [`MAX_WEBCAM_RECONNECT_ATTEMPTS`] is exceeded.
fn schedule_webcam_reconnect(
    device_index: u32,
    prior_attempts: u32,
    now: Instant,
) -> WebcamLayerState {
    let next_attempts = prior_attempts.saturating_add(1);
    if next_attempts > MAX_WEBCAM_RECONNECT_ATTEMPTS {
        WebcamLayerState::Failed { device_index }
    } else {
        WebcamLayerState::Reconnecting {
            device_index,
            next_retry_at: now + webcam_reconnect_backoff(next_attempts),
            attempts: next_attempts,
        }
    }
}

/// Advance one [`WebcamLayerState`] tick: monitors `Faulted`/`Eof` disconnects,
/// drives bounded exponential-backoff hot-plug reconnection, and uploads new frames.
fn advance_webcam_layer_state<FStart, FUpload>(
    current: WebcamLayerState,
    now: Instant,
    start_capture: FStart,
    mut upload_frame: FUpload,
) -> WebcamLayerState
where
    FStart: FnOnce(u32) -> Result<crate::native_media::NativeWebcamCapture, String>,
    FUpload: FnMut(Option<wgpu::Texture>, (u32, u32), (u32, u32), &[u8]) -> wgpu::Texture,
{
    match current {
        WebcamLayerState::Failed { device_index } => WebcamLayerState::Failed { device_index },
        WebcamLayerState::Reconnecting {
            device_index,
            next_retry_at,
            attempts,
        } => {
            if now < next_retry_at {
                WebcamLayerState::Reconnecting {
                    device_index,
                    next_retry_at,
                    attempts,
                }
            } else {
                match start_capture(device_index) {
                    Ok(capture) => WebcamLayerState::Opening {
                        device_index,
                        capture,
                    },
                    Err(_) => schedule_webcam_reconnect(device_index, attempts, now),
                }
            }
        }
        WebcamLayerState::Opening {
            device_index,
            capture,
        } => {
            if is_webcam_stream_disconnected(&capture.state()) {
                drop(capture);
                schedule_webcam_reconnect(device_index, 0, now)
            } else if let Some((seq, size, rgba)) = capture.latest() {
                let texture = upload_frame(None, (0, 0), size, &rgba);
                WebcamLayerState::Streaming {
                    device_index,
                    capture,
                    last_seq: seq,
                    size,
                    texture,
                }
            } else {
                WebcamLayerState::Opening {
                    device_index,
                    capture,
                }
            }
        }
        WebcamLayerState::Streaming {
            device_index,
            capture,
            mut last_seq,
            mut size,
            mut texture,
        } => {
            if is_webcam_stream_disconnected(&capture.state()) {
                drop(capture);
                schedule_webcam_reconnect(device_index, 0, now)
            } else {
                if let Some((seq, next_size, rgba)) = capture.latest() {
                    if seq != last_seq {
                        texture = upload_frame(Some(texture), size, next_size, &rgba);
                        size = next_size;
                        last_seq = seq;
                    }
                }
                WebcamLayerState::Streaming {
                    device_index,
                    capture,
                    last_seq,
                    size,
                    texture,
                }
            }
        }
    }
}

/// Reusable state owned exclusively by the program compositor thread (also
/// driven directly in unit/GPU tests without spawning a Tauri runtime).
struct ProgramWorker {
    renderer: MultipassRenderer,
    resource_dir: Option<PathBuf>,
    compositor: ProgramCompositor,
    out_buffers: [Arc<wgpu::Texture>; 2],
    out_index: usize,
    readback_buf: wgpu::Buffer,
    readback_bpr: u32,
    scene_layers: HashMap<String, CachedSceneLayer>,
    text_renderer: Option<crate::native_media::TextRenderer>,
    text_layers: HashMap<String, CachedTextLayer>,
    image_layers: HashMap<String, CachedImageLayer>,
    video_layers: HashMap<String, CachedVideoLayer>,
    webcam_layers: HashMap<String, WebcamLayerState>,
    bridge_textures: HashMap<String, CachedBridgeTexture>,
    envelopes: SynAudioEnvelopeBank,
    waveform_64: Option<[f32; 64]>,
    last_elapsed_secs: f32,
    frame_counter: u64,
}

impl ProgramWorker {
    fn new(renderer: MultipassRenderer, resource_dir: Option<PathBuf>) -> Self {
        let compositor = ProgramCompositor::new(&renderer);
        let make_out = |label| {
            Arc::new(renderer.device().create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: PROGRAM_SIZE.0,
                    height: PROGRAM_SIZE.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::COPY_DST
                    | wgpu::TextureUsages::COPY_SRC
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            }))
        };
        let unpadded_bpr = PROGRAM_SIZE.0 * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let readback_bpr = unpadded_bpr.div_ceil(align) * align;
        let readback_buf = renderer.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some("chromaticity-shell mix program readback"),
            size: u64::from(readback_bpr) * u64::from(PROGRAM_SIZE.1),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Self {
            out_buffers: [
                make_out("chromaticity-shell mix program out a"),
                make_out("chromaticity-shell mix program out b"),
            ],
            out_index: 0,
            readback_buf,
            readback_bpr,
            compositor,
            renderer,
            resource_dir,
            scene_layers: HashMap::new(),
            text_renderer: None,
            text_layers: HashMap::new(),
            image_layers: HashMap::new(),
            video_layers: HashMap::new(),
            webcam_layers: HashMap::new(),
            bridge_textures: HashMap::new(),
            envelopes: SynAudioEnvelopeBank::new(),
            waveform_64: None,
            last_elapsed_secs: 0.0,
            frame_counter: 0,
        }
    }

    /// Resolve textures for one layer list (bottom-to-top) using real unmangled
    /// layer IDs, updating per-layer GPU caches as needed.
    #[allow(clippy::too_many_arguments)]
    fn resolve_layer_stack(
        &mut self,
        layers: &[ProgramLayerInput],
        mailboxes: &ProgramBridgeMailboxes,
        hold_stale_bridge: bool,
        now: Instant,
        elapsed_secs: f32,
        audio: &AudioUniformSnapshot,
        spectrum_64: Option<[f32; 64]>,
        controls: crate::render::ShaderControls,
        script_uniforms: &crate::render::ScriptUniformTable,
        bpm_override: &crate::render::BpmOverrideState,
        external_clock: Option<ExternalClockSample>,
        envelopes: &chromaticity_audio::SynAudioEnvelopes,
        active_scene_count: &mut usize,
        resolve_scene: &mut impl FnMut(&str) -> Option<PathBuf>,
    ) -> Vec<(ResolvedSource, ProgramLayerParams)> {
        let mut resolved: Vec<(ResolvedSource, ProgramLayerParams)> =
            Vec::with_capacity(layers.len());

        for layer in layers {
            let pulse = layer.audio_source.map_or(0.0, |src| src.sample(audio));
            let mut params = layer.spec.params(pulse);
            if !params.draws() {
                continue;
            }

            let mut rendered_native = false;
            if let Some(scene_id) = layer.scene_id.as_deref() {
                let cache_key = scene_cache_key(&layer.id, scene_id);
                let already_rendered = self
                    .scene_layers
                    .get(&cache_key)
                    .is_some_and(|c| c.last_rendered_frame == self.frame_counter);
                if already_rendered {
                    params.opaque = true;
                    resolved.push((ResolvedSource::Scene(cache_key), params));
                    rendered_native = true;
                } else if *active_scene_count < MAX_SCENE_LAYERS {
                    let needs_load = self
                        .scene_layers
                        .get(&cache_key)
                        .is_none_or(|cached| cached.scene_id != scene_id);
                    if needs_load {
                        if let Some(dir) = resolve_scene(scene_id) {
                            let slot = SceneSlot::load(scene_id.to_string(), &dir);
                            if slot.is_active() {
                                let tex = create_layer_texture(
                                    self.renderer.device(),
                                    PROGRAM_SIZE,
                                    "chromaticity-shell mix scene layer",
                                );
                                self.scene_layers.insert(
                                    cache_key.clone(),
                                    CachedSceneLayer {
                                        scene_id: scene_id.to_string(),
                                        slot,
                                        texture: tex,
                                        last_rendered_frame: 0,
                                    },
                                );
                            } else {
                                self.scene_layers.remove(&cache_key);
                            }
                        } else {
                            self.scene_layers.remove(&cache_key);
                        }
                    }

                    if let Some(cached) = self.scene_layers.get_mut(&cache_key) {
                        let copy_res = render_slot_visit(
                            &mut cached.slot,
                            &self.renderer,
                            self.resource_dir.as_deref(),
                            PROGRAM_SIZE,
                            elapsed_secs,
                            self.frame_counter,
                            audio,
                            spectrum_64,
                            self.waveform_64,
                            controls,
                            script_uniforms,
                            bpm_override,
                            external_clock,
                            envelopes,
                            |src_tex| {
                                // Ensure our destination texture matches the slot's rendered format
                                // (scenes may output Rgba8Unorm, Rgba16Float, or Rgba32Float).
                                if cached.texture.format() != src_tex.format()
                                    || cached.texture.width() != src_tex.width()
                                    || cached.texture.height() != src_tex.height()
                                {
                                    cached.texture = create_typed_layer_texture(
                                        self.renderer.device(),
                                        (src_tex.width(), src_tex.height()),
                                        src_tex.format(),
                                        "chromaticity-shell mix scene layer",
                                    );
                                }
                                copy_texture(
                                    &self.renderer,
                                    src_tex,
                                    &cached.texture,
                                    (src_tex.width(), src_tex.height()),
                                );
                            },
                        );
                        if copy_res.is_ok() {
                            cached.last_rendered_frame = self.frame_counter;
                            *active_scene_count += 1;
                            params.opaque = true;
                            resolved.push((ResolvedSource::Scene(cache_key), params));
                            rendered_native = true;
                        }
                    }
                }
            }

            if rendered_native {
                continue;
            }

            // Native Rust media layers (milestone 4c-4): text (cosmic-text),
            // static images (image crate), and local video / YouTube (ffmpeg).
            match &layer.native_media {
                NativeMediaSource::Text { content, color_rgb } => {
                    let needs_raster = self
                        .text_layers
                        .get(&layer.id)
                        .is_none_or(|c| c.content != *content || c.color_rgb != *color_rgb);
                    if needs_raster {
                        let text_renderer = self
                            .text_renderer
                            .get_or_insert_with(crate::native_media::TextRenderer::new);
                        let rgba = text_renderer.render_rgba(content, *color_rgb, PROGRAM_SIZE);
                        let tex = match self.text_layers.remove(&layer.id) {
                            Some(existing) => existing.texture,
                            None => create_layer_texture(
                                self.renderer.device(),
                                PROGRAM_SIZE,
                                "chromaticity-shell mix text layer",
                            ),
                        };
                        upload_rgba(&self.renderer, &tex, PROGRAM_SIZE, &rgba);
                        self.text_layers.insert(
                            layer.id.clone(),
                            CachedTextLayer {
                                content: content.clone(),
                                color_rgb: *color_rgb,
                                texture: tex,
                            },
                        );
                    }
                    if self.text_layers.contains_key(&layer.id) {
                        params.opaque = false;
                        resolved.push((ResolvedSource::Text(layer.id.clone()), params));
                        continue;
                    }
                }
                NativeMediaSource::Image { path } => {
                    let needs_load = self
                        .image_layers
                        .get(&layer.id)
                        .is_none_or(|c| c.path != *path);
                    if needs_load {
                        if let Ok((size, rgba)) = crate::native_media::decode_image_file(path) {
                            let tex = create_layer_texture(
                                self.renderer.device(),
                                size,
                                "chromaticity-shell mix image layer",
                            );
                            upload_rgba(&self.renderer, &tex, size, &rgba);
                            self.image_layers.insert(
                                layer.id.clone(),
                                CachedImageLayer {
                                    path: path.clone(),
                                    texture: tex,
                                },
                            );
                        } else {
                            self.image_layers.remove(&layer.id);
                        }
                    }
                    if self.image_layers.contains_key(&layer.id) {
                        params.opaque = false;
                        resolved.push((ResolvedSource::Image(layer.id.clone()), params));
                        continue;
                    }
                }
                NativeMediaSource::Video { source } => {
                    let needs_spawn = self
                        .video_layers
                        .get(&layer.id)
                        .is_none_or(|c| c.decoder.source() != source);
                    if needs_spawn {
                        self.video_layers.remove(&layer.id);
                        if let Ok(decoder) = crate::native_media::FfmpegVideoDecoder::start(
                            source.clone(),
                            PROGRAM_SIZE,
                            30,
                        ) {
                            let tex = create_layer_texture(
                                self.renderer.device(),
                                PROGRAM_SIZE,
                                "chromaticity-shell mix video layer",
                            );
                            self.video_layers.insert(
                                layer.id.clone(),
                                CachedVideoLayer {
                                    decoder,
                                    last_seq: 0,
                                    texture: tex,
                                },
                            );
                        }
                    }
                    if let Some(cached) = self.video_layers.get_mut(&layer.id) {
                        if let Some((seq, rgba)) = cached.decoder.latest() {
                            if seq != cached.last_seq {
                                upload_rgba(
                                    &self.renderer,
                                    &cached.texture,
                                    cached.decoder.size(),
                                    &rgba,
                                );
                                cached.last_seq = seq;
                            }
                        }
                        if cached.last_seq > 0 {
                            params.opaque = false;
                            resolved.push((ResolvedSource::Video(layer.id.clone()), params));
                            continue;
                        }
                    }
                }
                NativeMediaSource::Webcam { device_index } => {
                    let needs_open = self
                        .webcam_layers
                        .get(&layer.id)
                        .is_none_or(|c| c.device_index() != *device_index);
                    if needs_open {
                        self.webcam_layers.remove(&layer.id);
                        let next_state =
                            match crate::native_media::NativeWebcamCapture::start(*device_index) {
                                Ok(capture) => WebcamLayerState::Opening {
                                    device_index: *device_index,
                                    capture,
                                },
                                Err(_) => WebcamLayerState::Failed {
                                    device_index: *device_index,
                                },
                            };
                        self.webcam_layers.insert(layer.id.clone(), next_state);
                    }
                    if let Some(current) = self.webcam_layers.remove(&layer.id) {
                        let renderer = &self.renderer;
                        let updated = advance_webcam_layer_state(
                            current,
                            now,
                            crate::native_media::NativeWebcamCapture::start,
                            |existing, prev_size, next_size, rgba| {
                                let tex = match existing {
                                    Some(tex) if prev_size == next_size => tex,
                                    _ => create_layer_texture(
                                        renderer.device(),
                                        next_size,
                                        "chromaticity-shell mix webcam layer",
                                    ),
                                };
                                upload_rgba(renderer, &tex, next_size, rgba);
                                tex
                            },
                        );
                        let ready = updated.texture().is_some();
                        self.webcam_layers.insert(layer.id.clone(), updated);
                        if ready {
                            params.opaque = true;
                            resolved.push((ResolvedSource::Webcam(layer.id.clone()), params));
                            continue;
                        }
                    }
                }
                NativeMediaSource::None => {}
            }

            // Bridge layer (webcam, screen, YouTube fallback, or stand-in).
            let Some(slot) = mailboxes.get(&layer.id) else {
                continue;
            };
            let is_fresh = now.saturating_duration_since(slot.arrived_at) <= BRIDGE_FRESH_FOR;
            if !is_fresh && !hold_stale_bridge {
                continue;
            }
            let needs_upload = self
                .bridge_textures
                .get(&layer.id)
                .is_none_or(|cached| cached.seq != slot.seq);
            if needs_upload {
                let decoded = match &slot.frame {
                    BridgeFrame::Jpeg(jpeg) => decode_rgba(jpeg).map(|(sz, rgba)| (sz, rgba, true)),
                    BridgeFrame::Rgba { size, bytes } => Ok((*size, bytes.as_ref().clone(), false)),
                };
                if let Ok((size, rgba, is_opaque)) = decoded {
                    let tex = match self.bridge_textures.remove(&layer.id) {
                        Some(existing) if existing.size == size => existing.texture,
                        _ => create_layer_texture(
                            self.renderer.device(),
                            size,
                            "chromaticity-shell mix bridge layer",
                        ),
                    };
                    upload_rgba(&self.renderer, &tex, size, &rgba);
                    self.bridge_textures.insert(
                        layer.id.clone(),
                        CachedBridgeTexture {
                            seq: slot.seq,
                            size,
                            opaque: is_opaque,
                            texture: tex,
                        },
                    );
                }
            }
            if let Some(cached) = self.bridge_textures.get(&layer.id) {
                if cached.opaque {
                    params.opaque = true;
                }
                resolved.push((ResolvedSource::Bridge(layer.id.clone()), params));
            }
        }

        resolved
    }

    /// Render one tick of `layers` (bottom-to-top) — or a true GPU A/B
    /// crossfade dissolve when `dissolve` is active — and return the newly
    /// populated `Arc<wgpu::Texture>` on the shared device.
    #[allow(clippy::too_many_arguments)]
    fn render_tick(
        &mut self,
        layers: &[ProgramLayerInput],
        dissolve: Option<&ProgramDissolveSpec>,
        mailboxes: &ProgramBridgeMailboxes,
        hold_stale_bridge: bool,
        now: Instant,
        elapsed_secs: f32,
        audio: &AudioUniformSnapshot,
        spectrum_64: Option<[f32; 64]>,
        controls: crate::render::ShaderControls,
        script_uniforms: &crate::render::ScriptUniformTable,
        bpm_override: &crate::render::BpmOverrideState,
        external_clock: Option<ExternalClockSample>,
        mut resolve_scene: impl FnMut(&str) -> Option<PathBuf>,
    ) -> Result<Arc<wgpu::Texture>, String> {
        let dt = (elapsed_secs - self.last_elapsed_secs).clamp(0.0, 0.1);
        self.last_elapsed_secs = elapsed_secs;
        let resolved_bpm =
            resolve_bpm_uniforms_with_clock(elapsed_secs, audio.bpm, bpm_override, external_clock);
        let envelopes = self.envelopes.advance(audio, dt, resolved_bpm.beat_time);
        self.frame_counter = self.frame_counter.wrapping_add(1);

        let outgoing_slice: &[ProgramLayerInput] = dissolve
            .filter(|d| d.is_active())
            .map_or(&[], |d| d.outgoing_layers.as_slice());

        let has_layer_id = |id: &str| {
            layers.iter().any(|l| l.id == id) || outgoing_slice.iter().any(|l| l.id == id)
        };
        let has_scene_key = |key: &str| {
            layers.iter().chain(outgoing_slice.iter()).any(|l| {
                l.scene_id
                    .as_deref()
                    .is_some_and(|sid| scene_cache_key(&l.id, sid) == key)
            })
        };

        // Prune caches for removed layers across both incoming and active outgoing stacks.
        self.scene_layers.retain(|key, _| has_scene_key(key));
        self.text_layers.retain(|id, _| has_layer_id(id));
        self.image_layers.retain(|id, _| has_layer_id(id));
        self.video_layers.retain(|id, _| has_layer_id(id));
        self.webcam_layers.retain(|id, _| has_layer_id(id));
        self.bridge_textures.retain(|id, _| has_layer_id(id));

        let mut active_scene_count = 0usize;
        let resolved_incoming = self.resolve_layer_stack(
            layers,
            mailboxes,
            hold_stale_bridge,
            now,
            elapsed_secs,
            audio,
            spectrum_64,
            controls,
            script_uniforms,
            bpm_override,
            external_clock,
            &envelopes,
            &mut active_scene_count,
            &mut resolve_scene,
        );

        let finished = if let Some(active_dissolve) = dissolve.filter(|d| d.is_active()) {
            let resolved_outgoing = self.resolve_layer_stack(
                &active_dissolve.outgoing_layers,
                mailboxes,
                hold_stale_bridge,
                now,
                elapsed_secs,
                audio,
                spectrum_64,
                controls,
                script_uniforms,
                bpm_override,
                external_clock,
                &envelopes,
                &mut active_scene_count,
                &mut resolve_scene,
            );
            let outgoing_comp = bind_resolved_layers(
                &resolved_outgoing,
                &self.scene_layers,
                &self.text_layers,
                &self.image_layers,
                &self.video_layers,
                &self.webcam_layers,
                &self.bridge_textures,
            );
            let incoming_comp = bind_resolved_layers(
                &resolved_incoming,
                &self.scene_layers,
                &self.text_layers,
                &self.image_layers,
                &self.video_layers,
                &self.webcam_layers,
                &self.bridge_textures,
            );
            self.compositor
                .composite_transition(
                    &self.renderer,
                    PROGRAM_SIZE,
                    &outgoing_comp,
                    &incoming_comp,
                    active_dissolve.progress,
                    active_dissolve.mode,
                )
                .map_err(|err| format!("program compositor transition failed: {err}"))?
        } else {
            let comp_layers = bind_resolved_layers(
                &resolved_incoming,
                &self.scene_layers,
                &self.text_layers,
                &self.image_layers,
                &self.video_layers,
                &self.webcam_layers,
                &self.bridge_textures,
            );
            self.compositor
                .composite(&self.renderer, PROGRAM_SIZE, &comp_layers)
                .map_err(|err| format!("program compositor failed: {err}"))?
        };

        let dst = Arc::clone(&self.out_buffers[self.out_index]);
        self.out_index ^= 1;
        copy_texture(&self.renderer, finished, &dst, PROGRAM_SIZE);
        Ok(dst)
    }

    /// Read back `tex` (`PROGRAM_SIZE`, `Rgba8Unorm`) into the reusable staging
    /// buffer and encode it to a baseline JPEG for recorder, replay ring,
    /// stream, and Mix program monitor consumers (milestone 4c-3).
    fn encode_jpeg(&self, tex: &wgpu::Texture, quality: u8) -> Result<Vec<u8>, String> {
        let (w, h) = PROGRAM_SIZE;
        let mut encoder =
            self.renderer
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("chromaticity-shell mix program readback"),
                });
        encoder.copy_texture_to_buffer(
            tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &self.readback_buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.readback_bpr),
                    rows_per_image: Some(h),
                },
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        self.renderer
            .queue()
            .submit(std::iter::once(encoder.finish()));

        let slice = self.readback_buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.renderer.device().poll(wgpu::PollType::wait());
        rx.recv()
            .map_err(|err| format!("program readback channel failed: {err}"))?
            .map_err(|err| format!("program readback map failed: {err}"))?;

        let mapped = slice.get_mapped_range();
        let unpadded_bpr = (w * 4) as usize;
        let padded_bpr = self.readback_bpr as usize;
        // Convert RGBA8 rows into tightly packed RGB8 for `image::codecs::jpeg::JpegEncoder`.
        let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
        for row in 0..(h as usize) {
            let start = row * padded_bpr;
            for px in mapped[start..start + unpadded_bpr].chunks_exact(4) {
                rgb.extend_from_slice(&px[..3]);
            }
        }
        drop(mapped);
        self.readback_buf.unmap();

        let mut jpeg = Vec::with_capacity(96 * 1024);
        let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, quality);
        enc.encode(&rgb, w, h, image::ExtendedColorType::Rgb8)
            .map_err(|err| format!("program jpeg encode failed: {err}"))?;
        Ok(jpeg)
    }
}

fn bind_resolved_layers<'a>(
    resolved: &[(ResolvedSource, ProgramLayerParams)],
    scene_layers: &'a HashMap<String, CachedSceneLayer>,
    text_layers: &'a HashMap<String, CachedTextLayer>,
    image_layers: &'a HashMap<String, CachedImageLayer>,
    video_layers: &'a HashMap<String, CachedVideoLayer>,
    webcam_layers: &'a HashMap<String, WebcamLayerState>,
    bridge_textures: &'a HashMap<String, CachedBridgeTexture>,
) -> Vec<ProgramLayer<'a>> {
    let mut comp_layers: Vec<ProgramLayer<'a>> = Vec::with_capacity(resolved.len());
    for (src, params) in resolved {
        let tex = match src {
            ResolvedSource::Scene(key) => scene_layers.get(key).map(|c| &c.texture),
            ResolvedSource::Text(id) => text_layers.get(id).map(|c| &c.texture),
            ResolvedSource::Image(id) => image_layers.get(id).map(|c| &c.texture),
            ResolvedSource::Video(id) => video_layers.get(id).map(|c| &c.texture),
            ResolvedSource::Webcam(id) => webcam_layers.get(id).and_then(WebcamLayerState::texture),
            ResolvedSource::Bridge(id) => bridge_textures.get(id).map(|c| &c.texture),
        };
        if let Some(source) = tex {
            comp_layers.push(ProgramLayer {
                source,
                params: *params,
            });
        }
    }
    comp_layers
}

fn create_layer_texture(device: &wgpu::Device, size: (u32, u32), label: &str) -> wgpu::Texture {
    create_typed_layer_texture(device, size, wgpu::TextureFormat::Rgba8Unorm, label)
}

fn create_typed_layer_texture(
    device: &wgpu::Device,
    size: (u32, u32),
    format: wgpu::TextureFormat,
    label: &str,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: size.0.max(1),
            height: size.1.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    })
}

fn copy_texture(
    renderer: &MultipassRenderer,
    src: &wgpu::Texture,
    dst: &wgpu::Texture,
    size: (u32, u32),
) {
    let mut encoder = renderer
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("chromaticity-shell mix texture copy"),
        });
    encoder.copy_texture_to_texture(
        src.as_image_copy(),
        dst.as_image_copy(),
        wgpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
    );
    renderer.queue().submit(std::iter::once(encoder.finish()));
}

fn upload_rgba(
    renderer: &MultipassRenderer,
    texture: &wgpu::Texture,
    size: (u32, u32),
    rgba: &[u8],
) {
    renderer.queue().write_texture(
        texture.as_image_copy(),
        rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(size.0 * 4),
            rows_per_image: Some(size.1),
        },
        wgpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
    );
}

fn run_loop(
    app: &AppHandle,
    generation: u64,
    renderer: MultipassRenderer,
    resource_dir: Option<PathBuf>,
    stop: &AtomicBool,
) {
    let state = app.state::<AppState>();
    let mut worker = ProgramWorker::new(renderer, resource_dir);
    let mut next_tick = Instant::now();
    let mut window_start = Instant::now();
    let mut last_replay_push = Instant::now()
        .checked_sub(REPLAY_RING_INTERVAL)
        .unwrap_or_else(Instant::now);
    let mut frames = 0u32;
    let mut missed_ticks = 0u32;
    let mut tick_cost = Durations::default();
    let mut errors = 0u32;

    while !stop.load(Ordering::Acquire) {
        let now = Instant::now();
        if now < next_tick {
            std::thread::sleep(next_tick - now);
            if stop.load(Ordering::Acquire) {
                break;
            }
        } else if now.saturating_duration_since(next_tick) > PROGRAM_TICK {
            // Fell behind by more than one frame: coalesce missed ticks rather
            // than bursting catch-up frames.
            missed_ticks += 1;
            next_tick = now;
        }
        next_tick += PROGRAM_TICK;

        let layers = {
            let guard = match state.program_spec.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.clone()
        };
        let dissolve = {
            let guard = match PROGRAM_DISSOLVE.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.clone()
        };
        if layers.is_empty() && !dissolve.is_active() {
            state.program_output.clear_for_generation(generation);
            state.program_jpeg.clear_for_generation(generation);
            continue;
        }

        let hold_stale = match state.settings.lock() {
            Ok(g) => g.graphics.native_output_hold_mix,
            Err(p) => p.into_inner().graphics.native_output_hold_mix,
        };
        let inputs = gather_frame_inputs(&state);
        worker.waveform_64 = inputs.waveform_64;
        let tick_start = Instant::now();
        let rendered = worker.render_tick(
            &layers,
            Some(&dissolve),
            &state.program_mailboxes,
            hold_stale,
            tick_start,
            inputs.elapsed_secs,
            &inputs.audio,
            inputs.spectrum_64,
            inputs.controls,
            &inputs.script_uniforms,
            &inputs.bpm_override,
            inputs.external_clock,
            |scene_id| crate::commands::osc::resolve_scene_dir(&state, scene_id),
        );

        if stop.load(Ordering::Acquire) {
            break;
        }

        match rendered {
            Ok(tex) => {
                let Some(seq) = state
                    .program_output
                    .publish_for_generation(generation, Arc::clone(&tex))
                else {
                    // This thread's generation was superseded by `clear()` or a new start.
                    break;
                };
                let recording_active = match state.recorder_session.lock() {
                    Ok(g) => g.is_disk_recording(),
                    Err(p) => p.into_inner().is_disk_recording(),
                };
                let streaming_active = match state.twitch_stream.lock() {
                    Ok(g) => g.is_accepting_frames(),
                    Err(p) => p.into_inner().is_accepting_frames(),
                };
                let monitor_active = state.program_jpeg.has_recent_reader(tick_start);
                let replay_due =
                    tick_start.saturating_duration_since(last_replay_push) >= REPLAY_RING_INTERVAL;

                if recording_active || streaming_active || monitor_active || replay_due {
                    match worker.encode_jpeg(&tex, PROGRAM_JPEG_QUALITY) {
                        Ok(jpeg_bytes) => {
                            let jpeg = Arc::new(jpeg_bytes);
                            if !state.program_jpeg.publish_for_generation(
                                generation,
                                seq,
                                PROGRAM_SIZE,
                                Arc::clone(&jpeg),
                            ) {
                                break;
                            }
                            if recording_active || replay_due {
                                last_replay_push = tick_start;
                                let _ = crate::commands::recorder::push_recorder_jpeg_frame_impl(
                                    &state, &jpeg,
                                );
                            }
                            if streaming_active {
                                let _ =
                                    crate::commands::stream::push_stream_frame_impl(&state, &jpeg);
                            }
                        }
                        Err(err) => {
                            if errors == 0 {
                                eprintln!("[chromaticity-shell] mix program jpeg: {err}");
                            }
                            errors += 1;
                        }
                    }
                }
                frames += 1;
            }
            Err(err) => {
                if errors == 0 {
                    eprintln!("[chromaticity-shell] mix program thread: {err}");
                }
                errors += 1;
            }
        }
        tick_cost.push(tick_start.elapsed());

        let elapsed = window_start.elapsed();
        if elapsed >= REPORT_EVERY {
            let fps = f64::from(frames) / elapsed.as_secs_f64();
            let cost = tick_cost
                .drain()
                .map_or_else(|| "none".to_string(), |s| s.to_string());
            eprintln!(
                "[chromaticity-shell] mix program: {fps:.1} fps ({frames} frames, missed {missed_ticks}, errors {errors}), tick {cost}"
            );
            window_start = Instant::now();
            frames = 0;
            missed_ticks = 0;
            errors = 0;
        }
    }

    state.program_output.clear_for_generation(generation);
    state.program_jpeg.clear_for_generation(generation);
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    //! Evidence: EV-RENDER-CONFORMANCE (T2) — shell Mix program worker composites
    //! native scene layers and bridge mailboxes onto a shared GPU texture, enforces
    //! the 4-scene cap, and honours the stale-bridge hold/drop policy.
    //! Evidence: EV-RENDER-CONFORMANCE (T1) — webcam hot-plug auto-recovery
    //! transitions Faulted/Eof captures through bounded exponential backoff
    //! (`1s -> 2s -> 4s -> 8s`) and settles to `Failed` after max attempts.

    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use chromaticity_audio::AudioUniformSnapshot;
    use chromaticity_render::{MixLayerSpec, MultipassRenderer, wgpu};

    use super::{
        AudioLinkSource, BRIDGE_FRESH_FOR, BridgeFrame, MAX_SCENE_LAYERS, MONITOR_ACTIVE_WINDOW,
        NativeMediaSource, PROGRAM_JPEG_QUALITY, PROGRAM_SIZE, ProgramBridgeMailboxes,
        ProgramDissolveSpec, ProgramJpegOutput, ProgramLayerInput, ProgramTextureOutput,
        ProgramWorker, parse_bridge_payload,
    };
    use crate::render::BpmOverrideState;

    fn read_center_pixel(renderer: &MultipassRenderer, tex: &wgpu::Texture) -> [u8; 4] {
        let bpr = 256u32;
        let buf = renderer.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some("test-readback"),
            size: u64::from(bpr),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = renderer
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: tex,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: PROGRAM_SIZE.0 / 2,
                    y: PROGRAM_SIZE.1 / 2,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bpr),
                    rows_per_image: Some(1),
                },
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        renderer.queue().submit(std::iter::once(enc.finish()));
        let slice = buf.slice(..4);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let _ = renderer.device().poll(wgpu::PollType::wait());
        rx.recv().unwrap().unwrap();
        let data = slice.get_mapped_range();
        let px = [data[0], data[1], data[2], data[3]];
        drop(data);
        buf.unmap();
        px
    }

    fn rgba_payload(w: u32, h: u32, px: [u8; 4]) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + (w * h * 4) as usize);
        out.extend_from_slice(b"RGBA");
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&h.to_le_bytes());
        for _ in 0..(w * h) {
            out.extend_from_slice(&px);
        }
        out
    }

    #[test]
    fn parse_bridge_payload_accepts_rgba_and_jpeg_and_rejects_bad_inputs() {
        let valid_rgba = rgba_payload(2, 2, [200, 100, 50, 255]);
        match parse_bridge_payload(&valid_rgba).unwrap() {
            BridgeFrame::Rgba { size, bytes } => {
                assert_eq!(size, (2, 2));
                assert_eq!(bytes.len(), 16);
            }
            BridgeFrame::Jpeg(_) => panic!("expected Rgba"),
        }
        assert!(matches!(
            parse_bridge_payload(&[0xFF, 0xD8, 0xFF, 0xD9]).unwrap(),
            BridgeFrame::Jpeg(_)
        ));
        assert!(parse_bridge_payload(&[]).is_err());
        assert!(parse_bridge_payload(b"NOPE12345678").is_err());
        // Truncated RGBA body
        assert!(parse_bridge_payload(&valid_rgba[..valid_rgba.len() - 1]).is_err());
    }

    #[test]
    fn audio_link_source_matches_mix_band_formulas() {
        let snap = AudioUniformSnapshot {
            fft_bands: [0.5, 0.5, 0.3, 0.3, 0.3, 0.2, 0.2, 0.2],
            peak: 0.77,
            ..AudioUniformSnapshot::default()
        };
        assert!((AudioLinkSource::Bass.sample(&snap) - 0.65).abs() < 1e-5);
        assert!((AudioLinkSource::Mid.sample(&snap) - 0.36).abs() < 1e-5);
        assert!((AudioLinkSource::High.sample(&snap) - 0.26).abs() < 1e-5);
        assert!((AudioLinkSource::Beat.sample(&snap) - 0.77).abs() < 1e-5);
    }

    #[test]
    fn worker_composites_bridge_layer_and_honours_stale_hold_vs_drop() {
        let Ok(renderer) = MultipassRenderer::new() else {
            return; // headless host without GPU
        };
        let mut worker = ProgramWorker::new(renderer.share_device(), None);
        let mailboxes = ProgramBridgeMailboxes::default();
        let t0 = Instant::now();
        let frame = parse_bridge_payload(&rgba_payload(4, 4, [240, 40, 20, 255])).unwrap();
        mailboxes.push("cam-1".into(), frame, t0);

        let layers = vec![ProgramLayerInput {
            id: "cam-1".into(),
            scene_id: None,
            native_media: NativeMediaSource::None,
            spec: MixLayerSpec::default(),
            audio_source: None,
        }];
        let audio = AudioUniformSnapshot::default();
        let bpm = BpmOverrideState::default();
        let script_uniforms = crate::render::ScriptUniformTable::default();

        // Fresh bridge frame draws red.
        let tex_fresh = worker
            .render_tick(
                &layers,
                None,
                &mailboxes,
                false,
                t0,
                0.1,
                &audio,
                None,
                [0.5; crate::render::MAX_SHADER_CONTROLS],
                &script_uniforms,
                &bpm,
                None,
                |_| None,
            )
            .unwrap();
        let px_fresh = read_center_pixel(&renderer, &tex_fresh);
        assert!(px_fresh[0] > 230 && px_fresh[1] < 60, "fresh={px_fresh:?}");

        // Stale + hold=true keeps showing red.
        let t_stale = t0 + BRIDGE_FRESH_FOR + Duration::from_secs(1);
        let tex_hold = worker
            .render_tick(
                &layers,
                None,
                &mailboxes,
                true,
                t_stale,
                2.0,
                &audio,
                None,
                [0.5; crate::render::MAX_SHADER_CONTROLS],
                &script_uniforms,
                &bpm,
                None,
                |_| None,
            )
            .unwrap();
        let px_hold = read_center_pixel(&renderer, &tex_hold);
        assert!(px_hold[0] > 230 && px_hold[1] < 60, "hold={px_hold:?}");

        // Stale + hold=false drops the bridge layer to program background [6, 7, 13].
        let tex_drop = worker
            .render_tick(
                &layers,
                None,
                &mailboxes,
                false,
                t_stale,
                2.1,
                &audio,
                None,
                [0.5; crate::render::MAX_SHADER_CONTROLS],
                &script_uniforms,
                &bpm,
                None,
                |_| None,
            )
            .unwrap();
        let px_drop = read_center_pixel(&renderer, &tex_drop);
        assert_eq!(px_drop, [6, 7, 13, 255], "drop={px_drop:?}");

        // Texture output slot publishes & clears cleanly.
        let output = ProgramTextureOutput::default();
        let seq = output.publish(Arc::clone(&tex_fresh));
        assert_eq!(seq, 1);
        assert_eq!(output.latest().map(|(s, _)| s), Some(1));
        output.clear();
        assert!(output.latest().is_none());
    }

    #[test]
    fn worker_renders_bundled_chroma_scene_and_caps_at_four_scene_layers() {
        let Ok(renderer) = MultipassRenderer::new() else {
            return;
        };
        let scene_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../resources/scenes/library/gm-kerr-hologram-orrery.chroma");
        if !scene_dir.join("main.glsl").is_file() {
            return;
        }
        let mut worker = ProgramWorker::new(renderer.share_device(), None);
        let mailboxes = ProgramBridgeMailboxes::default();
        let layers: Vec<ProgramLayerInput> = (0..(MAX_SCENE_LAYERS + 2))
            .map(|i| ProgramLayerInput {
                id: format!("scene-{i}"),
                scene_id: Some("gm-kerr-hologram-orrery".into()),
                native_media: NativeMediaSource::None,
                spec: MixLayerSpec {
                    opacity: 1.0,
                    ..MixLayerSpec::default()
                },
                audio_source: None,
            })
            .collect();
        let audio = AudioUniformSnapshot::default();
        let bpm = BpmOverrideState::default();
        let script_uniforms = crate::render::ScriptUniformTable::default();
        let tex = worker
            .render_tick(
                &layers,
                None,
                &mailboxes,
                false,
                Instant::now(),
                1.0,
                &audio,
                None,
                [0.5; crate::render::MAX_SHADER_CONTROLS],
                &script_uniforms,
                &bpm,
                None,
                |_| Some(scene_dir.clone()),
            )
            .unwrap();
        // Only MAX_SCENE_LAYERS slots should have been loaded/compiled.
        assert_eq!(worker.scene_layers.len(), MAX_SCENE_LAYERS);
        let px = read_center_pixel(&renderer, &tex);
        assert_eq!(px[3], 255, "opaque scene output must have alpha 255");
    }

    #[test]
    fn worker_encodes_valid_jpeg_and_program_jpeg_output_tracks_monitor_polls() {
        let Ok(renderer) = MultipassRenderer::new() else {
            return;
        };
        let mut worker = ProgramWorker::new(renderer.share_device(), None);
        let mailboxes = ProgramBridgeMailboxes::default();
        let t0 = Instant::now();
        let frame = parse_bridge_payload(&rgba_payload(4, 4, [30, 220, 60, 255])).unwrap();
        mailboxes.push("green-layer".into(), frame, t0);

        let layers = vec![ProgramLayerInput {
            id: "green-layer".into(),
            scene_id: None,
            native_media: NativeMediaSource::None,
            spec: MixLayerSpec::default(),
            audio_source: None,
        }];
        let audio = AudioUniformSnapshot::default();
        let bpm = BpmOverrideState::default();
        let script_uniforms = crate::render::ScriptUniformTable::default();
        let tex = worker
            .render_tick(
                &layers,
                None,
                &mailboxes,
                false,
                t0,
                0.2,
                &audio,
                None,
                [0.5; crate::render::MAX_SHADER_CONTROLS],
                &script_uniforms,
                &bpm,
                None,
                |_| None,
            )
            .unwrap();

        let jpeg = worker.encode_jpeg(&tex, PROGRAM_JPEG_QUALITY).unwrap();
        assert!(jpeg.len() > 100);
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
        assert_eq!(&jpeg[jpeg.len() - 2..], &[0xFF, 0xD9]);

        // Decode back via zune-jpeg and confirm center pixel is green.
        let (decoded_size, rgba) = crate::program_feed::decode_rgba(&jpeg).unwrap();
        assert_eq!(decoded_size, PROGRAM_SIZE);
        let center_idx =
            ((PROGRAM_SIZE.1 / 2) * PROGRAM_SIZE.0 + (PROGRAM_SIZE.0 / 2)) as usize * 4;
        assert!(
            rgba[center_idx + 1] > 200 && rgba[center_idx] < 60,
            "decoded center={:?}",
            &rgba[center_idx..center_idx + 4]
        );

        // Verify ProgramJpegOutput poll & reader window tracking.
        let out = ProgramJpegOutput::default();
        assert!(!out.has_recent_reader(t0));
        out.publish(7, PROGRAM_SIZE, Arc::new(jpeg));
        let first = out.poll(None, t0);
        assert_eq!(
            first.as_ref().map(|(s, sz, _)| (*s, *sz)),
            Some((7, PROGRAM_SIZE))
        );
        assert!(out.has_recent_reader(t0));
        // Same seq returns None (no redundant transfer).
        assert!(out.poll(Some(7), t0).is_none());
        // After MONITOR_ACTIVE_WINDOW expires, reader is no longer active.
        assert!(!out.has_recent_reader(t0 + MONITOR_ACTIVE_WINDOW + Duration::from_millis(50)));
        out.clear();
        assert!(out.poll(None, t0).is_none());
    }

    #[test]
    fn program_output_generation_gate_rejects_ghost_frames_after_clear() {
        let Ok(renderer) = MultipassRenderer::new() else {
            return; // headless host without GPU
        };
        let tex = Arc::new(super::create_layer_texture(
            renderer.device(),
            (4, 4),
            "ghost-frame-test",
        ));
        let out = ProgramTextureOutput::default();
        out.set_generation(1);
        assert_eq!(out.publish_for_generation(1, Arc::clone(&tex)), Some(1));
        assert!(out.latest().is_some());

        // `clear()` advances generation so a late publish from gen 1 is rejected.
        out.clear();
        assert!(out.latest().is_none());
        assert_eq!(out.publish_for_generation(1, Arc::clone(&tex)), None);
        assert!(out.latest().is_none());

        // A new generation 2 publishes cleanly, and gen 1's exit clear cannot wipe gen 2.
        out.set_generation(2);
        assert_eq!(out.publish_for_generation(2, Arc::clone(&tex)), Some(2));
        out.clear_for_generation(1);
        assert_eq!(out.latest().map(|(seq, _)| seq), Some(2));

        // Same generation gating on ProgramJpegOutput.
        let jpeg_out = ProgramJpegOutput::default();
        let t0 = Instant::now();
        jpeg_out.set_generation(1);
        assert!(jpeg_out.publish_for_generation(1, 1, (4, 4), Arc::new(vec![0xFF, 0xD8])));
        jpeg_out.clear();
        assert!(!jpeg_out.publish_for_generation(1, 2, (4, 4), Arc::new(vec![0xFF, 0xD8])));
        assert!(jpeg_out.poll(None, t0).is_none());
    }

    #[test]
    fn program_thread_state_stop_and_drop_signal_release_acquire() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let mut state = super::ProgramThreadState::default();
        assert_eq!(state.state_name(), "idle");

        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        state = super::ProgramThreadState::Running {
            generation: 1,
            stop: Arc::clone(&stop),
            thread: Some(thread),
        };
        assert_eq!(state.state_name(), "running");
        state.stop();
        assert_eq!(state.state_name(), "idle");
        assert!(stop.load(Ordering::Acquire));
    }

    #[test]
    fn worker_composites_true_ab_dissolve_with_unmangled_bridge_ids() {
        let Ok(renderer) = MultipassRenderer::new() else {
            return; // headless host without GPU
        };
        let mut worker = ProgramWorker::new(renderer.share_device(), None);
        let mailboxes = ProgramBridgeMailboxes::default();
        let t0 = Instant::now();
        mailboxes.push(
            "layer-a".into(),
            parse_bridge_payload(&rgba_payload(4, 4, [255, 255, 255, 255])).unwrap(),
            t0,
        );
        mailboxes.push(
            "layer-b".into(),
            parse_bridge_payload(&rgba_payload(4, 4, [255, 255, 255, 255])).unwrap(),
            t0,
        );

        let outgoing = vec![ProgramLayerInput {
            id: "layer-a".into(),
            scene_id: None,
            native_media: NativeMediaSource::None,
            spec: MixLayerSpec::default(),
            audio_source: None,
        }];
        let incoming = vec![ProgramLayerInput {
            id: "layer-b".into(),
            scene_id: None,
            native_media: NativeMediaSource::None,
            spec: MixLayerSpec::default(),
            audio_source: None,
        }];
        let dissolve = ProgramDissolveSpec {
            outgoing_layers: outgoing,
            progress: 0.5,
            mode: super::TransitionMode::Dissolve,
        };
        let audio = AudioUniformSnapshot::default();
        let bpm = BpmOverrideState::default();
        let script_uniforms = crate::render::ScriptUniformTable::default();

        // White + white at t=0.5 must stay bright white (>= 250), zero dark dip.
        let tex_white = worker
            .render_tick(
                &incoming,
                Some(&dissolve),
                &mailboxes,
                false,
                t0,
                0.1,
                &audio,
                None,
                [0.5; crate::render::MAX_SHADER_CONTROLS],
                &script_uniforms,
                &bpm,
                None,
                |_| None,
            )
            .unwrap();
        let px_white = read_center_pixel(&renderer, &tex_white);
        assert!(
            px_white[0] >= 250 && px_white[1] >= 250 && px_white[2] >= 250 && px_white[3] == 255,
            "white+white dissolve must stay bright white, got {px_white:?}"
        );

        // Red + blue at t=0.5 must blend to purple (~128, 0, 128).
        mailboxes.push(
            "layer-a".into(),
            parse_bridge_payload(&rgba_payload(4, 4, [255, 0, 0, 255])).unwrap(),
            t0,
        );
        mailboxes.push(
            "layer-b".into(),
            parse_bridge_payload(&rgba_payload(4, 4, [0, 0, 255, 255])).unwrap(),
            t0,
        );
        let tex_purple = worker
            .render_tick(
                &incoming,
                Some(&dissolve),
                &mailboxes,
                false,
                t0,
                0.2,
                &audio,
                None,
                [0.5; crate::render::MAX_SHADER_CONTROLS],
                &script_uniforms,
                &bpm,
                None,
                |_| None,
            )
            .unwrap();
        let px_purple = read_center_pixel(&renderer, &tex_purple);
        assert!(
            (126..=129).contains(&px_purple[0])
                && px_purple[1] <= 1
                && (126..=129).contains(&px_purple[2])
                && px_purple[3] == 255,
            "red+blue dissolve must be purple (~128, 0, 128), got {px_purple:?}"
        );
    }

    #[test]
    fn webcam_hot_plug_reconnect_backoff_and_max_attempts_settle_to_failed() {
        use crate::native_media::{MediaStreamState, NativeWebcamCapture};

        // Backoff schedule must follow 1s -> 2s -> 4s -> 8s (capped at 8s).
        assert_eq!(super::webcam_reconnect_backoff(1), Duration::from_secs(1));
        assert_eq!(super::webcam_reconnect_backoff(2), Duration::from_secs(2));
        assert_eq!(super::webcam_reconnect_backoff(3), Duration::from_secs(4));
        assert_eq!(super::webcam_reconnect_backoff(4), Duration::from_secs(8));
        assert_eq!(super::webcam_reconnect_backoff(5), Duration::from_secs(8));
        assert_eq!(super::webcam_reconnect_backoff(10), Duration::from_secs(8));

        let t0 = Instant::now();
        let faulted_capture = NativeWebcamCapture::mock_with_state(
            2,
            MediaStreamState::Faulted("usb camera unplugged".into()),
        );
        let opening = super::WebcamLayerState::Opening {
            device_index: 2,
            capture: faulted_capture,
        };

        // Opening(Faulted) must transition immediately to Reconnecting (attempt 1, +1s).
        let mut state = super::advance_webcam_layer_state(
            opening,
            t0,
            |_| unreachable!("must not start capture on initial fault transition"),
            |_, _, _, _| unreachable!("must not upload on faulted stream"),
        );
        assert!(state.texture().is_none());
        assert_eq!(state.device_index(), 2);

        let expected_backoffs = [1u64, 2, 4, 8, 8];
        let mut cursor = t0;
        for (idx, &secs) in expected_backoffs.iter().enumerate() {
            let expected_attempt = (idx as u32) + 1;
            let expected_retry_at = cursor + Duration::from_secs(secs);
            match &state {
                super::WebcamLayerState::Reconnecting {
                    device_index,
                    next_retry_at,
                    attempts,
                } => {
                    assert_eq!(*device_index, 2);
                    assert_eq!(*attempts, expected_attempt);
                    assert_eq!(*next_retry_at, expected_retry_at);
                }
                _ => panic!("expected Reconnecting on attempt {expected_attempt}"),
            }

            // Before next_retry_at, state must wait without invoking start_capture.
            let before_due = expected_retry_at
                .checked_sub(Duration::from_millis(10))
                .unwrap_or(cursor);
            state = super::advance_webcam_layer_state(
                state,
                before_due,
                |_| unreachable!("must not retry before next_retry_at"),
                |_, _, _, _| unreachable!(),
            );
            assert!(matches!(
                state,
                super::WebcamLayerState::Reconnecting { attempts, .. } if attempts == expected_attempt
            ));

            // At next_retry_at, a failed reconnect advances attempts (or settles to Failed on attempt 5).
            cursor = expected_retry_at;
            state = super::advance_webcam_layer_state(
                state,
                cursor,
                |dev| {
                    assert_eq!(dev, 2);
                    Err("camera still disconnected".into())
                },
                |_, _, _, _| unreachable!(),
            );
        }

        // After MAX_WEBCAM_RECONNECT_ATTEMPTS (5) failed retries, state settles to Failed.
        assert!(matches!(
            state,
            super::WebcamLayerState::Failed { device_index: 2 }
        ));

        // Verify hot-plug recovery succeeds when camera returns before max attempts.
        let eof_capture = NativeWebcamCapture::mock_with_state(0, MediaStreamState::Eof);
        let reconnecting = super::advance_webcam_layer_state(
            super::WebcamLayerState::Opening {
                device_index: 0,
                capture: eof_capture,
            },
            t0,
            |_| unreachable!(),
            |_, _, _, _| unreachable!(),
        );
        let recovered = super::advance_webcam_layer_state(
            reconnecting,
            t0 + Duration::from_secs(1),
            |dev| {
                assert_eq!(dev, 0);
                Ok(NativeWebcamCapture::mock_with_state(
                    dev,
                    MediaStreamState::Running,
                ))
            },
            |_, _, _, _| unreachable!(),
        );
        assert!(matches!(
            recovered,
            super::WebcamLayerState::Opening {
                device_index: 0,
                ..
            }
        ));

        // When a GPU is available, also verify Streaming(Faulted) -> Reconnecting.
        if let Ok(renderer) = MultipassRenderer::new() {
            let tex = super::create_layer_texture(renderer.device(), (4, 4), "webcam-fault-test");
            let streaming = super::WebcamLayerState::Streaming {
                device_index: 1,
                capture: NativeWebcamCapture::mock_with_state(
                    1,
                    MediaStreamState::Faulted("30 consecutive errors".into()),
                ),
                last_seq: 42,
                size: (4, 4),
                texture: tex,
            };
            let after_fault = super::advance_webcam_layer_state(
                streaming,
                t0,
                |_| unreachable!(),
                |_, _, _, _| unreachable!(),
            );
            assert!(matches!(
                after_fault,
                super::WebcamLayerState::Reconnecting {
                    device_index: 1,
                    attempts: 1,
                    next_retry_at,
                } if next_retry_at == t0 + Duration::from_secs(1)
            ));
        }
    }
}
