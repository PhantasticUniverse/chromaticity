// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Shell-side application state managed by Tauri.
//!
//! Composes the canonical [`chromaticity_runtime::state::State`] with an
//! [`chromaticity_runtime::InMemoryBus`]. The shell holds the only
//! mutable reference to `State` behind a [`Mutex`]; Tauri command
//! handlers acquire the lock, dispatch through the bus, and apply
//! committed events via [`chromaticity_runtime::InMemoryBus::commit_one_into`].
//!
//! Phase-1 D2 scope: a single-window shell whose state is owned by one
//! Tauri-managed [`AppState`]. Multi-window or worker-thread variants
//! land with the slice that introduces them.
//!
//! ## Bootstrap PR 2 — audio runtime + scheduler-tick lifecycle handles
//!
//! The Wave 1c-α-2 production-bootstrap wave wires the producer-side
//! audio runtime (PR 1's [`chromaticity_audio::runtime::AudioRuntime`])
//! together with the scheduler-tick consumer (Wave 1c-α PR 1's
//! [`chromaticity_runtime::scheduler::Scheduler`] +
//! [`chromaticity_runtime::scheduler::ipc::IpcEmit`]) into the Tauri
//! shell so audio-uniform data flows end-to-end in production.
//!
//! [`AppState`] owns an explicit [`ShellRuntime`] lifecycle state
//! machine:
//!
//! - [`ShellRuntime::Unbootstrapped`] — initial state from
//!   [`AppState::new`], leaving background threads unspawned so
//!   existing tests calling [`AppState::new`] continue to construct a
//!   runtime-free shell.
//! - [`ShellRuntime::Running`] — holds both the spawned
//!   [`SchedulerThreadHandle`] (driving
//!   [`chromaticity_runtime::scheduler::Scheduler::tick`] at ~60 Hz)
//!   and the producer-side [`AudioRuntimeHandle`] (spawned via
//!   [`AudioRuntime::spawn`]). Installed by the Tauri bootstrap path
//!   (`app/shell/src/lib.rs::run`) via
//!   [`AppState::install_audio_and_scheduler`] from inside the Tauri
//!   builder's `setup` callback, after [`AppState::new`] has already
//!   been registered with `manage`.
//! - [`ShellRuntime::Stopped`] — terminal state entered after
//!   explicit shutdown or drop.
//!
//! ## Ordered shutdown contract
//!
//! Teardown ordering at app shutdown is enforced in code inside
//! [`ShellRuntime::shutdown`] (invoked by both [`ShellRuntime::drop`]
//! and [`AppState::drop`]), NOT by struct field declaration order:
//!
//! 1. **Drop `scheduler_thread` first.** The state-commit thread must
//!    stop touching `AppState` before any other field is dropped —
//!    otherwise the thread could observe a half-dropped [`AppState`].
//!    [`SchedulerThreadHandle::drop`] signals shutdown and best-effort
//!    joins on a 2-second timeout.
//! 2. **Drop `audio` second.** The producer thread is independent of
//!    the scheduler; [`AudioRuntimeHandle::drop`] performs its own
//!    best-effort shutdown + 2-second join.

use chromaticity_audio::AudioUniformSnapshot;
use chromaticity_audio::runtime::{AudioRuntime, AudioRuntimeConfig, AudioRuntimeHandle};
use chromaticity_midi_adapter::MidiListenHandle;
use chromaticity_osc_adapter::adapter::UdpOscAdapter;
use chromaticity_osc_adapter::bindings::{OscDispatchAction, OscDispatchSink};
use chromaticity_osc_adapter::route_registry::OscRouteRegistry;
use chromaticity_osc_adapter::sender::OscSender;
use chromaticity_runtime::InMemoryBus;
use chromaticity_runtime::scheduler::audio::AudioPull;
use chromaticity_runtime::settings::Settings;
use chromaticity_runtime::state::State;
use chromaticity_scene::schema::Scene;
use chromaticity_ui_bridge::CrashResumeStatusPayload;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub mod ipc_emit;

/// Best-effort join timeout for the scheduler-tick thread on drop.
///
/// Mirrors the
/// [`chromaticity_audio::runtime::AudioRuntimeHandle`]
/// `DROP_JOIN_TIMEOUT` shape: poll [`JoinHandle::is_finished`] on a
/// 10ms cadence up to a 2-second deadline, then fall through (the
/// thread is detached on timeout; the OS reaps it on process exit).
const SCHEDULER_DROP_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Polling cadence inside the [`SchedulerThreadHandle`] drop join
/// loop.
const SCHEDULER_JOIN_POLL_STEP: Duration = Duration::from_millis(10);

/// Owns the spawned scheduler-tick thread and its shutdown signal.
///
/// The scheduler thread runs a drift-corrected ~60 Hz loop calling
/// [`chromaticity_runtime::scheduler::Scheduler::tick`] under the
/// [`AppState::state`] mutex. The shutdown flag is polled between
/// iterations; the [`Drop`] impl signals shutdown and best-effort
/// joins on a 2-second deadline.
///
/// Managed as part of [`ShellRuntime::Running`], whose explicit
/// [`ShellRuntime::shutdown`] / [`Drop`] tears this handle down
/// BEFORE the audio runtime handle.
pub struct SchedulerThreadHandle {
    join: Option<JoinHandle<()>>,
    shutdown: Arc<AtomicBool>,
}

impl core::fmt::Debug for SchedulerThreadHandle {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SchedulerThreadHandle")
            .field("running", &self.join.is_some())
            .field("shutdown_signalled", &self.shutdown.load(Ordering::Relaxed))
            .finish()
    }
}

impl SchedulerThreadHandle {
    /// Wrap a spawned thread + its shutdown flag.
    #[must_use]
    pub fn new(join: JoinHandle<()>, shutdown: Arc<AtomicBool>) -> Self {
        Self {
            join: Some(join),
            shutdown,
        }
    }

    /// Borrow the shutdown flag for the thread closure to poll.
    #[must_use]
    pub fn shutdown_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.shutdown)
    }

    fn shutdown_inner(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(handle) = self.join.take() {
            // Bounded best-effort join. `JoinHandle::join` has no
            // timeout API on stable Rust; approximate by polling
            // `is_finished` (stable since 1.61). Mirrors the
            // `AudioRuntimeHandle` shape in
            // `engine/audio/src/runtime.rs:410-422`.
            let deadline = Instant::now() + SCHEDULER_DROP_JOIN_TIMEOUT;
            while Instant::now() < deadline {
                if handle.is_finished() {
                    let _ = handle.join();
                    return;
                }
                std::thread::sleep(SCHEDULER_JOIN_POLL_STEP);
            }
            // Timeout: leak the handle. The thread continues until
            // process exit; the OS reaps it. Indicates a bug — the
            // shutdown flag fired but the thread didn't exit within
            // 2 seconds — and is observable through process tracing.
        }
    }
}

impl Drop for SchedulerThreadHandle {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

/// Explicit lifecycle state machine for the shell's background audio
/// producer and scheduler-tick threads.
///
/// Replaces the implicit pair of optional mutexes whose teardown order
/// previously depended on struct field declaration order. Both
/// [`Self::shutdown`] and [`Drop`] explicitly tear down
/// `scheduler_thread` BEFORE `audio` in code.
#[derive(Default)]
pub enum ShellRuntime {
    /// Initial state prior to Tauri bootstrap (or in runtime-free tests).
    #[default]
    Unbootstrapped,
    /// Active production runtime owning all background thread handles.
    Running {
        scheduler_thread: SchedulerThreadHandle,
        broadcast_audio_thread: Option<crate::broadcast_audio::BroadcastAudioHandle>,
        audio: Option<AudioRuntimeHandle>,
    },
    /// Explicitly shut down or dropped.
    Stopped,
}

impl core::fmt::Debug for ShellRuntime {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Unbootstrapped => f.write_str("ShellRuntime::Unbootstrapped"),
            Self::Running {
                scheduler_thread,
                broadcast_audio_thread,
                ..
            } => f
                .debug_struct("ShellRuntime::Running")
                .field("scheduler_thread", scheduler_thread)
                .field("broadcast_audio_thread", broadcast_audio_thread)
                .field("audio", &"<AudioRuntimeHandle>")
                .finish(),
            Self::Stopped => f.write_str("ShellRuntime::Stopped"),
        }
    }
}

impl ShellRuntime {
    /// Deterministic state label used by diagnostics and
    /// `inspect_state_machines`.
    #[must_use]
    pub fn state_name(&self) -> &'static str {
        match self {
            Self::Unbootstrapped => "unbootstrapped",
            Self::Running { .. } => "running",
            Self::Stopped => "stopped",
        }
    }

    /// Return `true` iff both background handles are currently active.
    #[must_use]
    pub fn is_running(&self) -> bool {
        matches!(self, Self::Running { .. })
    }

    /// Transition to [`Self::Stopped`], tearing down `scheduler_thread`
    /// BEFORE `audio` in code.
    ///
    /// Idempotent: calling `shutdown` when already `Stopped` (or
    /// `Unbootstrapped`) leaves the state machine in `Stopped` without
    /// touching any handles.
    pub fn shutdown(&mut self) {
        self.stop_scheduler_first();
        // Dropping the previous `Running` value invokes `Drop`, where
        // `stop_scheduler_first` is a no-op (join already taken) and
        // `audio` tears down second.
        *self = Self::Stopped;
    }

    fn stop_scheduler_first(&mut self) {
        if let Self::Running {
            scheduler_thread,
            broadcast_audio_thread,
            ..
        } = self
        {
            // Explicit ordered teardown in code:
            // 1. Stop and join the scheduler-tick thread first so it
            //    stops accessing AppState before the audio runtime
            //    tears down.
            scheduler_thread.shutdown_inner();
            // 2. Stop and join the broadcast-audio clock thread next so it
            //    stops touching `AppState::broadcast_audio` and
            //    `AppState::broadcast_mixer` before `audio` drops.
            if let Some(mut broadcast_audio) = broadcast_audio_thread.take() {
                broadcast_audio.shutdown();
            }
        }
    }
}

impl Drop for ShellRuntime {
    fn drop(&mut self) {
        // 1. Explicitly stop and join `scheduler_thread` BEFORE Rust
        //    drops the variant's fields (including `audio`).
        self.stop_scheduler_first();
        // 2. Rust then drops the variant's fields (`scheduler_thread`
        //    is already joined and a no-op; `audio` tears down second).
    }
}

/// Tauri-managed shell state.
///
/// Background thread teardown ordering is enforced explicitly in
/// [`AppState::drop`] and [`ShellRuntime::shutdown`] (scheduler thread
/// first, audio runtime second) rather than relying on struct field
/// declaration order.
/// Buffered observability events kept by the shell emitter (newest win).
/// Nothing drains it yet; at one `RuntimeUptime` per second this is
/// about an hour of history.
const OBSERVABILITY_BUFFER_CAPACITY: usize = 4096;

/// Unified OSC inbound adapter and canonical route registry state (R-M10).
///
/// Holding both `routes` and `adapter` behind a single [`Mutex`] eliminates
/// the TOCTOU rollback window between route-registry mutations and live
/// adapter bindings.
pub struct OscSubsystemState {
    pub routes: OscRouteRegistry,
    pub adapter: UdpOscAdapter,
}

impl OscSubsystemState {
    /// Atomically bind `route` to `target` in both the route registry and the
    /// live UDP adapter. If the adapter rejects `target`, restores the route's
    /// prior binding before returning the error.
    ///
    /// # Errors
    ///
    /// Returns an error if `target` is empty, `route` is unknown, or the
    /// adapter rejects the bind target syntax.
    pub fn bind_route(&mut self, route: &str, target: &str) -> Result<(), String> {
        let trimmed = target.trim();
        if trimmed.is_empty() {
            return Err("bind target must not be empty".to_string());
        }
        let previous_target = self
            .routes
            .snapshot()
            .into_iter()
            .find(|entry| entry.canonical == route)
            .and_then(|entry| entry.bind_target);

        self.routes
            .bind(route, trimmed)
            .map_err(|err| err.to_string())?;
        if let Err(err) = self.adapter.bind_route(route, trimmed) {
            match previous_target {
                Some(prev) => {
                    let _ = self.routes.bind(route, &prev);
                }
                None => {
                    let _ = self.routes.unbind(route);
                }
            }
            return Err(err.to_string());
        }
        Ok(())
    }

    /// Atomically clear the bind target for `route` in both the route registry
    /// and the live UDP adapter.
    ///
    /// # Errors
    ///
    /// Returns an error if `route` is not in the canonical route registry.
    pub fn unbind_route(&mut self, route: &str) -> Result<(), String> {
        self.routes.unbind(route).map_err(|err| err.to_string())?;
        self.adapter.unbind_route(route);
        Ok(())
    }
}

/// Explicit lifecycle state for the outbound OSC UDP sender (R-M10).
///
/// Distinguishes operator-disabled outbound transmission from a host-parse or
/// socket-bind failure instead of conflating both into `Option::None`.
#[derive(Debug)]
pub enum OscSenderState {
    /// Outbound OSC transmission is disabled by operator settings.
    Disabled,
    /// Outbound OSC socket is bound and ready to emit packets.
    Bound(OscSender),
    /// Outbound OSC is enabled, but host parsing or UDP bind failed.
    BindFailed(String),
}

impl OscSenderState {
    /// Explicit state label (`"disabled"`, `"bound"`, or `"bind_failed"`).
    #[must_use]
    pub fn state_name(&self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Bound(_) => "bound",
            Self::BindFailed(_) => "bind_failed",
        }
    }

    /// Legacy `inspect_state_machines` diagnostic label (`"ready"` or `"unavailable"`).
    #[must_use]
    pub fn diagnostic_label(&self) -> &'static str {
        match self {
            Self::Bound(_) => "ready",
            Self::Disabled | Self::BindFailed(_) => "unavailable",
        }
    }

    /// Return `true` iff the outbound UDP sender is currently bound.
    #[must_use]
    pub fn is_bound(&self) -> bool {
        matches!(self, Self::Bound(_))
    }

    /// Borrow the bound [`OscSender`], if any.
    #[must_use]
    pub fn as_sender(&self) -> Option<&OscSender> {
        match self {
            Self::Bound(sender) => Some(sender),
            Self::Disabled | Self::BindFailed(_) => None,
        }
    }

    /// Mutably borrow the bound [`OscSender`], if any.
    #[must_use]
    pub fn as_sender_mut(&mut self) -> Option<&mut OscSender> {
        match self {
            Self::Bound(sender) => Some(sender),
            Self::Disabled | Self::BindFailed(_) => None,
        }
    }

    /// Return the compat-alias emit count (0 when not bound).
    #[must_use]
    pub fn compat_alias_emits(&self) -> u64 {
        match self {
            Self::Bound(sender) => sender.compat_alias_emits(),
            Self::Disabled | Self::BindFailed(_) => 0,
        }
    }

    /// Return the bind failure diagnostic message when in [`Self::BindFailed`].
    #[must_use]
    pub fn failure_reason(&self) -> Option<&str> {
        match self {
            Self::BindFailed(reason) => Some(reason.as_str()),
            Self::Disabled | Self::Bound(_) => None,
        }
    }
}

/// Unified adaptive resolution scaling state (R-M10).
///
/// Consolidates the hysteresis controller, enable toggle, and logical base
/// render target dimensions under a single [`Mutex`] so telemetry reads and
/// frame-cost updates observe a consistent snapshot.
#[derive(Debug)]
pub struct AdaptiveScaleState {
    pub controller: chromaticity_render::gpu_cost::AdaptiveScaleController,
    pub enabled: bool,
    pub base_size: (u32, u32),
}

impl Default for AdaptiveScaleState {
    fn default() -> Self {
        Self {
            controller: chromaticity_render::gpu_cost::AdaptiveScaleController::default(),
            enabled: true,
            base_size: (1920, 1080),
        }
    }
}

pub struct AppState {
    /// Canonical runtime state guarded behind a mutex so command
    /// handlers can apply committed events serially.
    pub state: Mutex<State>,
    /// In-memory command bus — the single producer/commit seam the
    /// shell uses to mutate `state`.
    pub bus: InMemoryBus,
    /// Operator preferences document held behind a mutex so the
    /// Wave 2.1 Lane C.3 `get_settings` / `set_settings` IPC
    /// handlers serialise concurrent reads / writes. Defaults to
    /// [`Settings::default`] in [`AppState::new`]; the Tauri
    /// bootstrap path replaces the initial default by calling
    /// [`AppState::install_settings`] after loading the on-disk
    /// document (or falling back to default when no file yet
    /// exists).
    pub settings: Mutex<Settings>,
    /// Path to the on-disk TOML file backing [`Self::settings`].
    /// `Some(path)` once the Tauri bootstrap path resolves
    /// `app.path().app_data_dir()`; `None` in test contexts that
    /// don't bootstrap persistence (the in-memory mutex still
    /// works; the write-through file I/O is skipped).
    pub settings_path: Mutex<Option<PathBuf>>,
    /// Explicit lifecycle state machine owning the background
    /// scheduler-tick thread and audio producer runtime handles.
    /// Starts in [`ShellRuntime::Unbootstrapped`] in [`AppState::new`];
    /// [`AppState::install_audio_and_scheduler`] transitions it to
    /// [`ShellRuntime::Running`]; [`AppState::shutdown_runtime`] and
    /// [`AppState::drop`] transition it to [`ShellRuntime::Stopped`],
    /// explicitly dropping `scheduler_thread` before `audio`.
    pub runtime: Mutex<ShellRuntime>,
    /// Crash-resume recovery status recorded during Tauri bootstrap.
    ///
    /// `Some(payload)` when a saved crash-resume snapshot was found
    /// and restored on launch; `None` when starting fresh or when
    /// recovery failed. Owned directly by [`AppState`] rather than a
    /// process-global static so each instance is isolated and testable.
    pub crash_resume_status: Mutex<Option<CrashResumeStatusPayload>>,
    /// Active MIDI learn-mode listener handle. `Some` between a
    /// successful `start_midi_learn` IPC call and the matching
    /// `stop_midi_learn` (or until AppState teardown). The Wave 2.1
    /// Lane D.2 minimal-viable learn surface holds at most one active
    /// listener at a time: starting a new learn session replaces the
    /// prior handle, whose `Drop` impl closes the OS midir port
    /// deterministically. App shutdown drops AppState which drops the
    /// `Option` slot which drops the handle which closes the port —
    /// midir 0.10 documents [`MidiInputConnection::drop`] as "will
    /// close the connection when dropped", so no `MidiInputConnection`
    /// leaks on app exit.
    pub midi_learn_handle: Mutex<Option<MidiListenHandle>>,
    /// Persistent background MIDI performance listener handles keyed by `"input-<n>"`.
    /// Opened by `start_midi_performance_listener`, emitting `midi_performance_event`
    /// continuously during live shows so learned MIDI bindings drive controls in real time.
    /// Dropped deterministically on `stop_midi_performance_listener` and app shutdown.
    pub midi_perf_handles: Mutex<Vec<(String, MidiListenHandle)>>,
    /// Most recently loaded `.chroma` scene package and its on-disk
    /// path. Wave 2.1 Lane A.1 introduces this as a shell-side
    /// concern: the Library view's double-click handler invokes
    /// `load_scene(path)`, which parses the `.chroma` directory via
    /// [`chromaticity_scene::loader::load_chroma_dir`] and stores the
    /// resulting [`Scene`] here so the Perform view's Scene Controls
    /// panel can bind to the real control schema instead of the
    /// `perform-fixtures.ts` placeholder. `None` before the first
    /// load.
    ///
    /// **Not flowing through the canonical command bus on purpose.**
    /// Lane A.1 keeps the engine [`chromaticity_runtime::Command`]
    /// envelope frozen — adding a `SceneLoad` variant would touch the
    /// observability catalog, [`crate::state::AppState`]
    /// `apply_event` path, multiple drift pins, and the EV-STATE-REPLAY
    /// / EV-PRESET-PLAYLIST T2 corpora. The loaded scene is a shell-
    /// side concept until Wave 2.2 wires the render pipeline + control
    /// dispatch refactor against it; at that point the engine surface
    /// widens in a single coordinated PR.
    pub loaded_scene: Mutex<Option<LoadedSceneRecord>>,
    /// Unified OSC inbound adapter and canonical route binding registry (R-M10).
    ///
    /// Holding both under one mutex eliminates the TOCTOU rollback window
    /// between `OscRouteRegistry` edits and `UdpOscAdapter` route bindings.
    /// The adapter never mutates [`Self::state`] while polling; its dispatch
    /// sink appends [`OscDispatchAction`]s into [`Self::osc_dispatch_queue`].
    pub osc: Mutex<OscSubsystemState>,
    /// Bundled scene resource root (`<AppBundle>/Resources/scenes`).
    ///
    /// Installed during Tauri setup when resource-dir resolution is
    /// available. OSC `scene:<id>` dispatch uses this root plus the
    /// operator's persisted custom scene folders to resolve scene ids
    /// into `.chroma` packages without widening the runtime command
    /// bus.
    pub bundled_scene_root: Mutex<Option<PathBuf>>,
    /// Explicit outbound OSC sender state machine (R-M10).
    ///
    /// Distinguishes `Disabled`, `Bound(OscSender)`, and `BindFailed(String)`.
    pub osc_sender: Mutex<OscSenderState>,
    /// Queue of actions emitted by [`Self::osc_adapter`]'s sink.
    pub osc_dispatch_queue: Arc<Mutex<Vec<OscDispatchAction>>>,
    /// Current audio noise-floor gate threshold value.
    ///
    /// Shell-side state (not in the ADR-004 canonical [`State`] — that
    /// slot is class-e in `engine/runtime/src/crash_resume.rs` and is
    /// still a documented-deferred no-op). Defaults to `0.0` on
    /// construction. Updated by two paths:
    ///
    /// 1. **Inbound OSC** — when the adapter receives
    ///    `/audio/threshold {f}` on a route bound to `audio:threshold`,
    ///    [`drain_queued_osc_actions`] calls
    ///    [`apply_audio_threshold`](Self::apply_audio_threshold) and
    ///    emits the outbound announce (the `OscDirection::Both` contract,
    ///    PR9).
    /// 2. **Direct set** — the `set_audio_threshold` Tauri command calls
    ///    the same helper so the operator can set the threshold via the
    ///    `Shift+T` hotkey path (frontend-only today; the IPC surface is
    ///    provided here for when the hotkey handler is wired to a backend
    ///    command).
    pub audio_threshold: Mutex<f32>,
    /// Lock-free copy of the threshold read by the live audio producer,
    /// which applies the noise gate on every hop.
    pub audio_threshold_handle: chromaticity_audio::AudioThresholdHandle,
    /// Live GPU preview renderer (`wgpu` + `naga` GLSL 4.50).
    pub gpu_renderer: Mutex<crate::render::GpuPreviewEngine>,
    /// Explicit native stage-output lifecycle state machine (milestone 1b).
    pub native_output: Mutex<crate::native_output::NativeOutputState>,
    /// Unified adaptive resolution scaling state (controller, enabled toggle,
    /// and logical base render target size) behind a single mutex (R-M10).
    pub adaptive_scale: Mutex<AdaptiveScaleState>,
    /// Live multi-layer GPU compositor stack (`chromaticity_render::compositor::LayerStack`).
    pub compositor_stack: Mutex<chromaticity_render::compositor::LayerStack>,
    /// Live BPM override and beatmatch phase-scrub state applied to GPU uniforms.
    pub bpm_override: Mutex<crate::render::BpmOverrideState>,
    /// Active stereo channel pair selected for multi-channel DJ / Rekordbox capture
    /// (default `(0, 1)` = Ch 1–2 Master / REC OUT, isolating Headphone Cue Ch 3–4).
    pub audio_channel_pair:
        Arc<Mutex<chromaticity_runtime::rekordbox_bridge::ChannelPairSelection>>,
    /// Lock-free atomic stereo channel-pair handle shared with the live
    /// [`chromaticity_audio::runtime::AudioRuntime`] Core Audio / cpal callback.
    /// Updated immediately by `set_audio_channel_pair` with zero stream restart
    /// and zero mutex contention on the real-time audio thread.
    pub audio_channel_pair_atomic: chromaticity_audio::AudioChannelPairHandle,
    /// Lock-free atomic linear input-gain handle shared with the live
    /// [`chromaticity_audio::runtime::AudioRuntime`] producer thread.
    pub audio_input_gain_atomic: chromaticity_audio::AudioInputGainHandle,
    /// Indirect slot holding the active audio producer's shared snapshot handle.
    /// Swapped atomically during zero-restart audio input hot-swap so the
    /// scheduler thread reads from the newly spawned producer on the next tick.
    pub audio_snapshot_slot: Arc<Mutex<Arc<Mutex<AudioUniformSnapshot>>>>,
    /// Indirect slot holding the active audio producer's live 64-band FFT
    /// spectrum handle (`None` when unbootstrapped or stopped).
    pub audio_spectrum_64_slot: Mutex<Option<AudioSpectrum64Handle>>,
    /// Indirect slot holding the active audio producer's live 64-sample
    /// time-domain waveform handle (`None` when unbootstrapped or stopped).
    pub audio_waveform_64_slot: Mutex<Option<AudioWaveform64Handle>>,
    /// Phase 7a explicit single-mutex local recorder session (`Idle` / `Recording`).
    pub recorder_session: Mutex<crate::commands::recorder::RecorderSession>,
    /// Phase 7a keyframe-aligned rolling replay buffer ("save last 15–120 s").
    pub replay_buffer: Mutex<chromaticity_runtime::recorder::ReplayBuffer>,
    /// Rolling JPEG ring buffer (runtime-configurable `5..=120` s @ 30 fps,
    /// default 15 s) backing live Save Replay when composited JPEG frames are
    /// pushed from the live stage or Mix compositor.
    pub replay_jpeg_ring: Mutex<std::collections::VecDeque<crate::commands::recorder::ReplayFrame>>,
    /// Configured rolling replay buffer duration in seconds (`5..=120`, default `15`).
    pub replay_duration_secs: std::sync::atomic::AtomicU32,
    /// Optional user-assigned display names for saved preset slots in the active scene.
    pub preset_names: Mutex<std::collections::BTreeMap<u32, String>>,
    /// Latest scene-media frame (`chroma_Media`) pushed from the webview.
    pub scene_media: Mutex<crate::commands::media::SceneMediaSlot>,
    /// Explicit lifecycle state machine for the localhost YouTube media proxy (R-M9).
    pub youtube_proxy: Mutex<crate::commands::mix::YouTubeProxyState>,
    /// Managed live Twitch RTMPS/RTMP `ffmpeg` publisher child process and state machine.
    pub twitch_stream: Mutex<crate::commands::stream::TwitchStreamProcess>,
    /// Live QuickJS `script.js` host (ADR-012 sandboxed worker).
    pub script_host: Mutex<crate::script_host::ScriptHost>,
    /// Active entitlement token installed via `install_license` (ADR-009).
    pub entitlement_token: Mutex<Option<chromaticity_entitlement::Token>>,
    /// 4-bus broadcast audio mixer (Master, Mic, Media, Alerts) with per-bus gain/mute/solo/meters.
    pub broadcast_mixer: Mutex<chromaticity_audio::mixer::BroadcastMixer>,
    /// Newest Mix program frame for the native stage output (milestone 4b).
    pub program_feed: crate::program_feed::ProgramFeed,
    /// Explicit lifecycle state machine for the Mix program compositor thread (milestone 4c-2).
    pub program_thread: Mutex<crate::program_thread::ProgramThreadState>,
    /// Active bottom-to-top Mix program layer stack for the shell compositor (milestone 4c-2).
    pub program_spec: Mutex<Vec<crate::program_thread::ProgramLayerInput>>,
    /// Per-layer latest-frame bridge mailboxes for non-scene Mix layers (milestone 4c-2).
    pub program_mailboxes: crate::program_thread::ProgramBridgeMailboxes,
    /// Zero-copy latest composited program GPU texture for native output (milestone 4c-2).
    pub program_output: crate::program_thread::ProgramTextureOutput,
    /// Latest JPEG-encoded Mix program frame for the Mix program monitor (milestone 4c-3).
    pub program_jpeg: crate::program_thread::ProgramJpegOutput,
    /// Frames the webview preview received per second (top-bar FPS).
    pub preview_rate: Mutex<crate::frame_stats::RateMeter>,
    /// Frames the stage output showed per second (top-bar FPS while live).
    pub output_rate: Mutex<crate::frame_stats::RateMeter>,
    /// Captured PCM in, mixed program audio out (milestone 3b).
    pub broadcast_audio: crate::broadcast_audio::BroadcastAudio,
    /// Multi-source tempo clock coordinator (Pro DJ Link > Ableton Link > MIDI Clock > Audio).
    pub clock_sync: Mutex<chromaticity_runtime::clock_sync::ClockSyncCoordinator>,
    /// Phrase-aligned DJ auto-transition planner backed by Pro DJ Link / beat grid.
    pub auto_transition_planner:
        Mutex<chromaticity_runtime::pro_dj_link_listener::AutoTransitionPlanner>,
    /// 512-channel DMX512-A / Art-Net 4 lighting universe.
    pub dmx_universe: Mutex<chromaticity_runtime::dmx_artnet::DmxUniverse>,
    /// 2-button footswitch live setlist cue runner.
    pub cue_runner: Mutex<chromaticity_runtime::cue_runner::SetlistCueRunner>,
    /// ADR-017 external data ingestion engine (`chroma_Data_*` uniforms).
    pub data_ingest: Mutex<chromaticity_runtime::data_ingest::DataIngestEngine>,
    /// ADR-016 zero-default in-process observability metric emitter.
    pub observability_emitter: Arc<chromaticity_observability::emit::InMemoryEmitter>,
    /// Monotonic process-start timestamp for shader `chroma_Time.x`.
    pub started_at: Instant,
}

/// Shared handle to the live audio producer's 64-band log-spaced FFT spectrum.
pub type AudioSpectrum64Handle = Arc<Mutex<Option<[f32; 64]>>>;

/// Shared handle to the live 64-sample time-domain waveform written by
/// [`chromaticity_audio::runtime::AudioRuntime`].
pub type AudioWaveform64Handle = Arc<Mutex<Option<[f32; 64]>>>;

/// Scheduler-side [`AudioPull`] adapter backed by a swappable snapshot slot so
/// [`AppState::hot_swap_audio_input`] can replace the live audio producer thread
/// without restarting the scheduler thread or interrupting stage output.
pub struct SwappableAudioPull {
    slot: Arc<Mutex<Arc<Mutex<AudioUniformSnapshot>>>>,
}

impl AudioPull for SwappableAudioPull {
    fn pull_snapshot(&self) -> AudioUniformSnapshot {
        let handle = match self.slot.lock() {
            Ok(g) => Arc::clone(&g),
            Err(p) => Arc::clone(&p.into_inner()),
        };
        let guard = match handle.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        *guard
    }
}

struct QueuedOscDispatchSink {
    queue: Arc<Mutex<Vec<OscDispatchAction>>>,
}

impl OscDispatchSink for QueuedOscDispatchSink {
    fn dispatch(&self, action: OscDispatchAction) -> Result<(), String> {
        let mut guard = self
            .queue
            .lock()
            .map_err(|err| format!("osc dispatch queue mutex poisoned: {err}"))?;
        guard.push(action);
        Ok(())
    }
}

/// Composite record stored on [`AppState::loaded_scene`].
///
/// Carries the parsed [`Scene`] alongside the absolute path the
/// runtime loaded it from so the IPC handler can return both the
/// id (derived from the path's file-stem) and the on-disk location
/// without re-walking the filesystem.
#[derive(Debug, Clone)]
pub struct LoadedSceneRecord {
    pub scene: Scene,
    pub path: std::path::PathBuf,
}

impl AppState {
    /// Construct a fresh shell state with a default canonical
    /// [`State`] and a freshly-instantiated [`InMemoryBus`].
    ///
    /// [`Self::runtime`] starts in [`ShellRuntime::Unbootstrapped`];
    /// the Tauri bootstrap path transitions it to
    /// [`ShellRuntime::Running`] post-`manage` via
    /// [`Self::install_audio_and_scheduler`]. Existing tests that
    /// exercise command handlers without bootstrapping the runtime
    /// continue to work unchanged.
    #[must_use]
    pub fn new() -> Self {
        let osc_dispatch_queue = Arc::new(Mutex::new(Vec::new()));
        let mut osc_adapter = UdpOscAdapter::new();
        osc_adapter.set_dispatch_sink(Arc::new(QueuedOscDispatchSink {
            queue: Arc::clone(&osc_dispatch_queue),
        }));
        // Attempt to construct the initial outbound sender. Failure
        // (e.g. all ephemeral ports exhausted) is non-fatal and recorded
        // explicitly as `OscSenderState::BindFailed`.
        let osc_sender = match OscSender::new() {
            Ok(sender) => OscSenderState::Bound(sender),
            Err(err) => {
                eprintln!(
                    "[chromaticity-shell] osc outbound sender init failed: {err}; \
                     outbound OSC disabled until settings configure"
                );
                OscSenderState::BindFailed(err.to_string())
            }
        };
        Self {
            state: Mutex::new(State::default()),
            bus: InMemoryBus::in_memory(),
            settings: Mutex::new(Settings::default()),
            settings_path: Mutex::new(None),
            runtime: Mutex::new(ShellRuntime::Unbootstrapped),
            crash_resume_status: Mutex::new(None),
            midi_learn_handle: Mutex::new(None),
            midi_perf_handles: Mutex::new(Vec::new()),
            loaded_scene: Mutex::new(None),
            osc: Mutex::new(OscSubsystemState {
                routes: OscRouteRegistry::with_default_seed(),
                adapter: osc_adapter,
            }),
            bundled_scene_root: Mutex::new(None),
            osc_sender: Mutex::new(osc_sender),
            osc_dispatch_queue,
            audio_threshold: Mutex::new(0.0_f32),
            audio_threshold_handle: chromaticity_audio::AudioThresholdHandle::default(),
            gpu_renderer: Mutex::new(crate::render::GpuPreviewEngine::new()),
            native_output: Mutex::new(crate::native_output::NativeOutputState::default()),
            adaptive_scale: Mutex::new(AdaptiveScaleState::default()),
            compositor_stack: Mutex::new(chromaticity_render::compositor::LayerStack::new()),
            bpm_override: Mutex::new(crate::render::BpmOverrideState::default()),
            audio_channel_pair: Arc::new(Mutex::new(
                chromaticity_runtime::rekordbox_bridge::ChannelPairSelection::master_default(),
            )),
            audio_channel_pair_atomic: chromaticity_audio::AudioChannelPairHandle::default(),
            audio_input_gain_atomic: chromaticity_audio::AudioInputGainHandle::default(),
            audio_snapshot_slot: Arc::new(Mutex::new(Arc::new(Mutex::new(
                AudioUniformSnapshot::default(),
            )))),
            audio_spectrum_64_slot: Mutex::new(None),
            audio_waveform_64_slot: Mutex::new(None),
            recorder_session: Mutex::new(crate::commands::recorder::RecorderSession::default()),
            replay_buffer: Mutex::new(chromaticity_runtime::recorder::ReplayBuffer::new(
                crate::commands::recorder::DEFAULT_REPLAY_WINDOW_SECS,
                chromaticity_runtime::recorder::DEFAULT_REPLAY_MAX_BYTES,
            )),
            replay_jpeg_ring: Mutex::new(std::collections::VecDeque::new()),
            replay_duration_secs: std::sync::atomic::AtomicU32::new(
                crate::commands::recorder::DEFAULT_REPLAY_WINDOW_SECS,
            ),
            preset_names: Mutex::new(std::collections::BTreeMap::new()),
            scene_media: Mutex::new(crate::commands::media::SceneMediaSlot::default()),
            youtube_proxy: Mutex::new(crate::commands::mix::YouTubeProxyState::Stopped),
            twitch_stream: Mutex::new(crate::commands::stream::TwitchStreamProcess::new()),
            script_host: Mutex::new(crate::script_host::ScriptHost::new()),
            entitlement_token: Mutex::new(None),
            broadcast_mixer: Mutex::new(chromaticity_audio::mixer::BroadcastMixer::new(48_000)),
            broadcast_audio: crate::broadcast_audio::BroadcastAudio::new(),
            program_feed: crate::program_feed::ProgramFeed::default(),
            program_thread: Mutex::new(crate::program_thread::ProgramThreadState::default()),
            program_spec: Mutex::new(Vec::new()),
            program_mailboxes: crate::program_thread::ProgramBridgeMailboxes::default(),
            program_output: crate::program_thread::ProgramTextureOutput::default(),
            program_jpeg: crate::program_thread::ProgramJpegOutput::default(),
            preview_rate: Mutex::new(crate::frame_stats::RateMeter::default()),
            output_rate: Mutex::new(crate::frame_stats::RateMeter::default()),
            clock_sync: Mutex::new(chromaticity_runtime::clock_sync::ClockSyncCoordinator::new()),
            auto_transition_planner: Mutex::new(
                chromaticity_runtime::pro_dj_link_listener::AutoTransitionPlanner::new(
                    chromaticity_runtime::pro_dj_link_listener::AutoTransitionConfig::default(),
                ),
            ),
            dmx_universe: Mutex::new(chromaticity_runtime::dmx_artnet::DmxUniverse::new()),
            cue_runner: Mutex::new(chromaticity_runtime::cue_runner::SetlistCueRunner::new(
                Vec::new(),
            )),
            data_ingest: Mutex::new(chromaticity_runtime::data_ingest::DataIngestEngine::new()),
            observability_emitter: Arc::new(
                chromaticity_observability::emit::InMemoryEmitter::with_capacity_limit(
                    OBSERVABILITY_BUFFER_CAPACITY,
                ),
            ),
            started_at: Instant::now(),
        }
    }

    /// Install the bundled scene resource root used by OSC scene-load
    /// dispatch.
    pub fn install_bundled_scene_root(&self, root: PathBuf) {
        match self.bundled_scene_root.lock() {
            Ok(mut guard) => {
                *guard = Some(root);
            }
            Err(poisoned) => {
                let mut guard = poisoned.into_inner();
                *guard = Some(root);
            }
        }
    }

    /// Return a scheduler-ready [`SwappableAudioPull`] wired to this state's
    /// active audio snapshot slot.
    #[must_use]
    pub fn swappable_audio_pull(&self) -> SwappableAudioPull {
        SwappableAudioPull {
            slot: Arc::clone(&self.audio_snapshot_slot),
        }
    }

    /// Point the swappable audio pull slot at `handle` so the next scheduler
    /// tick reads from the new producer.
    pub fn install_audio_snapshot_handle(&self, handle: Arc<Mutex<AudioUniformSnapshot>>) {
        match self.audio_snapshot_slot.lock() {
            Ok(mut guard) => *guard = handle,
            Err(poisoned) => *poisoned.into_inner() = handle,
        }
    }

    /// Point the live 64-band spectrum slot at `handle` (`None` clears it).
    pub fn install_audio_spectrum_64_handle(&self, handle: Option<AudioSpectrum64Handle>) {
        match self.audio_spectrum_64_slot.lock() {
            Ok(mut guard) => *guard = handle,
            Err(poisoned) => *poisoned.into_inner() = handle,
        }
    }

    /// Read the latest live 64-band log-spaced FFT spectrum from the active
    /// audio runtime, or `None` when unavailable (unbootstrapped, stopped, or
    /// before the first live audio frame arrives).
    #[must_use]
    pub fn latest_spectrum_64(&self) -> Option<[f32; 64]> {
        let handle = match self.audio_spectrum_64_slot.lock() {
            Ok(guard) => guard.as_ref().map(Arc::clone),
            Err(poisoned) => poisoned.into_inner().as_ref().map(Arc::clone),
        }?;
        match handle.lock() {
            Ok(guard) => *guard,
            Err(poisoned) => *poisoned.into_inner(),
        }
    }

    /// Point the live 64-sample waveform slot at `handle` (`None` clears it).
    pub fn install_audio_waveform_64_handle(&self, handle: Option<AudioWaveform64Handle>) {
        match self.audio_waveform_64_slot.lock() {
            Ok(mut guard) => *guard = handle,
            Err(poisoned) => *poisoned.into_inner() = handle,
        }
    }

    /// Read the latest live 64-sample time-domain waveform from the active
    /// audio runtime, or `None` when unavailable (unbootstrapped, stopped, or
    /// before the first live audio frame arrives).
    #[must_use]
    pub fn latest_waveform_64(&self) -> Option<[f32; 64]> {
        let handle = match self.audio_waveform_64_slot.lock() {
            Ok(guard) => guard.as_ref().map(Arc::clone),
            Err(poisoned) => poisoned.into_inner().as_ref().map(Arc::clone),
        }?;
        match handle.lock() {
            Ok(guard) => *guard,
            Err(poisoned) => *poisoned.into_inner(),
        }
    }

    /// Hot-swap the live audio input device without restarting the scheduler
    /// thread or interrupting GPU stage output. Returns `Ok(true)` if a running
    /// audio runtime was replaced, or `Ok(false)` when the shell runtime is not
    /// bootstrapped (e.g. unit tests).
    pub fn hot_swap_audio_input(&self, preferred_input: Option<&str>) -> Result<bool, String> {
        let mut guard = match self.runtime.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if let ShellRuntime::Running { audio, .. } = &mut *guard {
            // Explicitly drop the previous audio runtime handle first so
            // exclusive-mode audio devices (CoreAudio/WASAPI) are released
            // cleanly before opening the replacement input device.
            let _ = audio.take();
            let input_gain_handle = self.live_audio_input_gain_handle();
            let audio_config = AudioRuntimeConfig {
                input_gain_linear: input_gain_handle.get_linear(),
                input_gain_handle: Some(input_gain_handle),
                channel_pair: self.live_audio_channel_pair_handle(),
                threshold: self.audio_threshold_handle.clone(),
                pcm_tap: Some(self.broadcast_audio.tap.clone()),
                ..AudioRuntimeConfig::default()
            };
            self.broadcast_audio
                .set_source_for_preference(preferred_input);
            let new_runtime = AudioRuntime::with_preferred_device(preferred_input, audio_config);
            let new_snapshot_handle = new_runtime.snapshot_handle();
            let new_spectrum_64_handle = new_runtime.spectrum_64_handle();
            let new_waveform_64_handle = new_runtime.waveform_64_handle();
            self.install_audio_snapshot_handle(new_snapshot_handle);
            self.install_audio_spectrum_64_handle(Some(new_spectrum_64_handle));
            self.install_audio_waveform_64_handle(Some(new_waveform_64_handle));
            *audio = Some(new_runtime.spawn());
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Replace the in-memory operator preferences document.
    ///
    /// Wave 2.1 Lane C.3: called from the Tauri builder's `setup`
    /// callback after [`Self::new`] is registered with `manage` and
    /// after the on-disk settings file has been loaded (or
    /// [`Settings::default`] resolved when no file yet exists).
    /// Mutex poison-recovery follows the workspace pattern: read
    /// through `match lock() { Ok(g) => g, Err(p) => p.into_inner() }`
    /// rather than panicking on a poisoned mutex.
    pub fn install_settings(&self, settings: Settings) {
        match self.settings.lock() {
            Ok(mut guard) => {
                *guard = settings;
            }
            Err(poisoned) => {
                let mut guard = poisoned.into_inner();
                *guard = settings;
            }
        }
    }

    /// Install the on-disk TOML path backing [`Self::settings`].
    ///
    /// Wave 2.1 Lane C.3: called from the Tauri builder's `setup`
    /// callback once `app.path().app_data_dir()` resolves. After
    /// install, `set_settings` writes through to this path; before
    /// install (test contexts), `set_settings` updates the
    /// in-memory mutex only.
    pub fn install_settings_path(&self, path: PathBuf) {
        match self.settings_path.lock() {
            Ok(mut guard) => {
                *guard = Some(path);
            }
            Err(poisoned) => {
                let mut guard = poisoned.into_inner();
                *guard = Some(path);
            }
        }
    }

    /// Install the audio runtime + scheduler-tick thread handles.
    ///
    /// Called from the Tauri builder's `setup` callback after
    /// [`Self::new`] is registered with `manage` and after the
    /// runtime + scheduler thread have been constructed against the
    /// managed [`AppState`]. Replaces any previously-installed
    /// [`ShellRuntime::Running`] handles by calling
    /// [`ShellRuntime::shutdown`] first (tearing down `scheduler_thread`
    /// before `audio` in code).
    ///
    /// Mutex poison-recovery follows the workspace pattern: read
    /// through `match lock() { Ok(g) => g, Err(p) => p.into_inner() }`
    /// rather than panicking on a poisoned mutex.
    pub fn install_audio_and_scheduler(
        &self,
        audio: AudioRuntimeHandle,
        scheduler_thread: SchedulerThreadHandle,
    ) {
        self.install_runtime_handles(audio, scheduler_thread, None);
    }

    /// Install the audio runtime, scheduler-tick thread, and optional
    /// broadcast-audio clock thread handles into [`Self::runtime`].
    pub fn install_runtime_handles(
        &self,
        audio: AudioRuntimeHandle,
        scheduler_thread: SchedulerThreadHandle,
        broadcast_audio_thread: Option<crate::broadcast_audio::BroadcastAudioHandle>,
    ) {
        let mut guard = match self.runtime.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if guard.is_running() {
            guard.shutdown();
        }
        self.install_audio_spectrum_64_handle(Some(audio.spectrum_64_handle()));
        self.install_audio_waveform_64_handle(Some(audio.waveform_64_handle()));
        *guard = ShellRuntime::Running {
            scheduler_thread,
            broadcast_audio_thread,
            audio: Some(audio),
        };
    }

    /// Explicitly transition [`Self::runtime`] to [`ShellRuntime::Stopped`],
    /// tearing down `scheduler_thread` before `audio`.
    pub fn shutdown_runtime(&self) {
        self.install_audio_spectrum_64_handle(None);
        self.install_audio_waveform_64_handle(None);
        let mut guard = match self.runtime.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.shutdown();
    }

    /// Return the deterministic state name of [`Self::runtime`]
    /// (`"unbootstrapped"`, `"running"`, or `"stopped"`).
    #[must_use]
    pub fn runtime_state_name(&self) -> &'static str {
        let guard = match self.runtime.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.state_name()
    }

    /// Return `true` iff [`Self::runtime`] is currently in
    /// [`ShellRuntime::Running`].
    #[must_use]
    pub fn is_running(&self) -> bool {
        let guard = match self.runtime.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.is_running()
    }

    /// Record (or clear) the crash-resume recovery status payload.
    pub fn set_crash_resume_status(&self, status: Option<CrashResumeStatusPayload>) {
        match self.crash_resume_status.lock() {
            Ok(mut guard) => {
                *guard = status;
            }
            Err(poisoned) => {
                let mut guard = poisoned.into_inner();
                *guard = status;
            }
        }
    }

    /// Read a clone of the current crash-resume recovery status payload.
    #[must_use]
    pub fn crash_resume_status(&self) -> Option<CrashResumeStatusPayload> {
        match self.crash_resume_status.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Return a deterministic JSON snapshot of every shell state machine.
    #[must_use]
    pub fn inspect_state_machines_snapshot(&self) -> serde_json::Value {
        let runtime = self.runtime_state_name();
        let loaded_scene = {
            let guard = match self.loaded_scene.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            match guard.as_ref() {
                Some(record) => record
                    .path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_string(),
                None => "none".to_string(),
            }
        };
        let midi_learn = {
            let guard = match self.midi_learn_handle.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            if guard.is_some() { "listening" } else { "idle" }
        };
        let midi_perf_listeners = {
            let guard = match self.midi_perf_handles.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.len()
        };
        let osc_sender = {
            let guard = match self.osc_sender.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.diagnostic_label()
        };
        let crash_resume = {
            let guard = match self.crash_resume_status.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            if guard.is_some() { "recovered" } else { "none" }
        };
        let settings_path_installed = {
            let guard = match self.settings_path.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.is_some()
        };
        let gpu_render = {
            let guard = match self.gpu_renderer.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.state_name()
        };
        let script_host = {
            let guard = match self.script_host.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.state_name()
        };
        let entitlement = {
            let guard = match self.entitlement_token.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            if guard.is_some() {
                "installed"
            } else {
                "unlicensed"
            }
        };
        let recorder = {
            let guard = match self.recorder_session.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.state_name()
        };
        let twitch_stream = {
            let guard = match self.twitch_stream.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.state_name()
        };
        let native_output = {
            let guard = match self.native_output.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.state_name()
        };
        let mix_program_thread = {
            let guard = match self.program_thread.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.state_name()
        };
        let mix_program_layers = {
            let guard = match self.program_spec.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.len()
        };
        let mix_program_mailboxes = self.program_mailboxes.len();
        let mix_program_texture_ready = self.program_output.latest().is_some();
        let (adaptive_scale_enabled, adaptive_scale_tier) = {
            let guard = match self.adaptive_scale.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            (guard.enabled, guard.controller.tier().label())
        };
        let scene_media = {
            let guard = match self.scene_media.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            if guard.frame.is_some() {
                "active"
            } else {
                "empty"
            }
        };
        let broadcast_mixer_hz = {
            let guard = match self.broadcast_mixer.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.sample_rate_hz()
        };
        let clock_sync_source = {
            let guard = match self.clock_sync.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            let elapsed_ms = self.started_at.elapsed().as_millis() as u64;
            format!("{:?}", guard.resolve(elapsed_ms).source)
        };
        let dmx_non_zero_channels = {
            let guard = match self.dmx_universe.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.channels().iter().filter(|&&v| v > 0).count()
        };
        let cue_runner = {
            let guard = match self.cue_runner.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            match guard.state() {
                chromaticity_runtime::cue_runner::CueRunnerState::Empty => "empty",
                chromaticity_runtime::cue_runner::CueRunnerState::Ready { .. } => "ready",
                chromaticity_runtime::cue_runner::CueRunnerState::Transitioning { .. } => {
                    "transitioning"
                }
            }
        };
        let data_ingest_sources = {
            let guard = match self.data_ingest.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.sources().len()
        };
        let observability_events = self.observability_emitter.len();
        serde_json::json!({
            "runtime": runtime,
            "loaded_scene": loaded_scene,
            "gpu_render": gpu_render,
            "script_host": script_host,
            "entitlement": entitlement,
            "recorder": recorder,
            "twitch_stream": twitch_stream,
            "native_output": native_output,
            "mix_program_thread": mix_program_thread,
            "mix_program_layers": mix_program_layers,
            "mix_program_mailboxes": mix_program_mailboxes,
            "mix_program_texture_ready": mix_program_texture_ready,
            "adaptive_scale_enabled": adaptive_scale_enabled,
            "adaptive_scale_tier": adaptive_scale_tier,
            "scene_media": scene_media,
            "broadcast_mixer_hz": broadcast_mixer_hz,
            "clock_sync_source": clock_sync_source,
            "dmx_non_zero_channels": dmx_non_zero_channels,
            "cue_runner": cue_runner,
            "data_ingest_sources": data_ingest_sources,
            "observability_events": observability_events,
            "midi_learn": midi_learn,
            "midi_perf_listeners": midi_perf_listeners,
            "osc_sender": osc_sender,
            "crash_resume": crash_resume,
            "settings_path_installed": settings_path_installed,
        })
    }

    /// Store `value` as the current audio threshold, clamping to `[0.0, 1.0]`.
    ///
    /// Called by [`crate::commands::osc::drain_queued_osc_actions`] when
    /// an inbound `OscDispatchAction::AudioThreshold` fires (the inbound
    /// path), and by the `set_audio_threshold` Tauri command (the
    /// direct-set path for the `Shift+T` hotkey).
    ///
    /// Returns the stored (post-clamp) value so callers can emit the
    /// outbound OSC announce with the same bit pattern that will be
    /// persisted.
    pub fn store_audio_threshold(&self, value: f32) -> f32 {
        let clamped = value.clamp(0.0_f32, 1.0_f32);
        match self.audio_threshold.lock() {
            Ok(mut guard) => {
                *guard = clamped;
            }
            Err(poisoned) => {
                let mut guard = poisoned.into_inner();
                *guard = clamped;
            }
        }
        self.audio_threshold_handle.set(clamped);
        clamped
    }

    /// Read the current audio threshold value.
    #[must_use]
    pub fn current_audio_threshold(&self) -> f32 {
        match self.audio_threshold.lock() {
            Ok(guard) => *guard,
            Err(poisoned) => *poisoned.into_inner(),
        }
    }

    /// Store a sanitized [`crate::render::BpmOverrideState`] and return it.
    pub fn store_bpm_override(
        &self,
        override_state: crate::render::BpmOverrideState,
    ) -> crate::render::BpmOverrideState {
        let sanitized = override_state.sanitized();
        match self.bpm_override.lock() {
            Ok(mut guard) => {
                *guard = sanitized;
            }
            Err(poisoned) => {
                let mut guard = poisoned.into_inner();
                *guard = sanitized;
            }
        }
        sanitized
    }

    /// Read the currently active [`crate::render::BpmOverrideState`].
    #[must_use]
    pub fn current_bpm_override(&self) -> crate::render::BpmOverrideState {
        match self.bpm_override.lock() {
            Ok(guard) => *guard,
            Err(poisoned) => *poisoned.into_inner(),
        }
    }

    /// Store the active stereo channel pair selection for multi-channel DJ capture,
    /// immediately updating the lock-free [`chromaticity_audio::AudioChannelPairHandle`]
    /// shared with the live audio runtime so Core Audio / cpal callbacks switch pairs
    /// with zero stream restart and zero Cue bleed.
    pub fn store_audio_channel_pair(
        &self,
        selection: chromaticity_runtime::rekordbox_bridge::ChannelPairSelection,
    ) {
        match self.audio_channel_pair.lock() {
            Ok(mut guard) => {
                *guard = selection;
            }
            Err(poisoned) => {
                let mut guard = poisoned.into_inner();
                *guard = selection;
            }
        }
        let left = selection.left_channel.min(usize::from(u16::MAX)) as u16;
        let right = selection.right_channel.min(usize::from(u16::MAX)) as u16;
        self.audio_channel_pair_atomic.set_pair(left, right);
    }

    /// Read the currently selected stereo channel pair for multi-channel DJ capture.
    #[must_use]
    pub fn current_audio_channel_pair(
        &self,
    ) -> chromaticity_runtime::rekordbox_bridge::ChannelPairSelection {
        match self.audio_channel_pair.lock() {
            Ok(guard) => *guard,
            Err(poisoned) => *poisoned.into_inner(),
        }
    }

    /// Clone the shared stereo channel-pair handle for downstream audio capture callbacks.
    #[must_use]
    pub fn audio_channel_pair_handle(
        &self,
    ) -> Arc<Mutex<chromaticity_runtime::rekordbox_bridge::ChannelPairSelection>> {
        Arc::clone(&self.audio_channel_pair)
    }

    /// Clone the lock-free [`chromaticity_audio::AudioChannelPairHandle`] bound to
    /// the live [`chromaticity_audio::runtime::AudioRuntime`].
    #[must_use]
    pub fn live_audio_channel_pair_handle(&self) -> chromaticity_audio::AudioChannelPairHandle {
        self.audio_channel_pair_atomic.clone()
    }

    /// Clone the lock-free [`chromaticity_audio::AudioInputGainHandle`] bound to
    /// the live [`chromaticity_audio::runtime::AudioRuntime`].
    #[must_use]
    pub fn live_audio_input_gain_handle(&self) -> chromaticity_audio::AudioInputGainHandle {
        self.audio_input_gain_atomic.clone()
    }

    /// Update the live audio runtime's input gain from normalized `[0, 1]`
    /// Settings value (`0.5` == unity `0 dB`, symmetric `±18 dB` range).
    pub fn set_live_input_gain_norm(&self, input_gain_norm: f32) {
        let clamped = if input_gain_norm.is_finite() {
            input_gain_norm.clamp(0.0, 1.0)
        } else {
            0.5
        };
        let gain_db = (clamped - 0.5) * 36.0;
        let linear = chromaticity_audio::metering::db_to_linear(gain_db);
        self.audio_input_gain_atomic.set_linear(linear);
    }

    /// Record a measured GPU frame time and base render target dimensions into
    /// [`Self::adaptive_scale`].
    pub fn record_gpu_frame_cost(&self, base_width: u32, base_height: u32, frame_time_ms: f32) {
        let mut guard = match self.adaptive_scale.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if base_width > 0 && base_height > 0 {
            guard.base_size = (base_width, base_height);
        }
        let _ = guard.controller.record_frame(frame_time_ms);
    }
}

impl Drop for AppState {
    fn drop(&mut self) {
        // Ensure background threads are torn down (scheduler_thread
        // before audio) BEFORE any other AppState field is dropped.
        crate::program_thread::clear(self);
        self.shutdown_runtime();
        // Ensure any running ffmpeg broadcast child process is killed and reaped.
        let mut stream_guard = match self.twitch_stream.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        stream_guard.terminate_child();
        drop(stream_guard);
        crate::commands::mix::shutdown_youtube_proxy(self);
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod app_state_pins {
    //! Evidence: EV-AUDIO-UNIFORM-IPC (T1) — Tauri-side lifecycle
    //! drift pins.
    //!
    //! T1 per `docs/43 §15.5`: each test pins a state-machine
    //! invariant the [`super::AppState`] /
    //! [`super::SchedulerThreadHandle`] composition must honour for
    //! the production-bootstrap wave's e2e wiring (PR 3) to compose
    //! correctly.
    //!
    //! Coverage:
    //! - `app_state_new_starts_with_no_lifecycle_handles` — the
    //!   non-bootstrap construction path leaves both handles
    //!   `None`; existing tests that drive command handlers without
    //!   bootstrapping the runtime keep working.
    //! - `scheduler_thread_handle_drop_signals_and_joins_within_timeout`
    //!   pins the bounded-join contract: dropping the handle stores
    //!   `true` on the shutdown flag and the thread (which polls the
    //!   flag) exits within ~100ms.
    //! - `scheduler_thread_handle_shutdown_flag_observable_to_thread`
    //!   pins that the shutdown flag clone given to the thread is
    //!   the same atomic the handle's drop signals.

    use super::{AppState, LoadedSceneRecord, SchedulerThreadHandle, ShellRuntime};
    use chromaticity_audio::runtime::{AudioRuntime, AudioRuntimeConfig};
    use chromaticity_scene::loader::load_chroma_dir;
    use chromaticity_ui_bridge::{CrashResumeStatusPayload, ResumeStatusPayload};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    fn spawn_test_scheduler(name: &str) -> (SchedulerThreadHandle, Arc<AtomicBool>) {
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_for_thread = Arc::clone(&shutdown);
        let join = thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                while !shutdown_for_thread.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(2));
                }
            })
            .unwrap();
        (
            SchedulerThreadHandle::new(join, Arc::clone(&shutdown)),
            shutdown,
        )
    }

    #[test]
    fn app_state_new_starts_with_no_lifecycle_handles() {
        let app_state = AppState::new();
        assert!(!app_state.is_running());
        assert_eq!(app_state.runtime_state_name(), "unbootstrapped");
        assert!(app_state.crash_resume_status().is_none());
        // Wave 2.1 Lane D.2 — fresh AppState carries no active
        // learn-mode listener; the first `start_midi_learn` IPC
        // call installs one.
        assert!(app_state.midi_learn_handle.lock().unwrap().is_none());
    }

    #[test]
    fn scheduler_thread_handle_drop_signals_and_joins_within_timeout() {
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_for_thread = Arc::clone(&shutdown);
        let iterations = Arc::new(AtomicU32::new(0));
        let iterations_for_thread = Arc::clone(&iterations);

        let join = thread::Builder::new()
            .name("test-scheduler-tick".into())
            .spawn(move || {
                while !shutdown_for_thread.load(Ordering::Relaxed) {
                    iterations_for_thread.fetch_add(1, Ordering::Relaxed);
                    thread::sleep(Duration::from_millis(5));
                }
            })
            .unwrap();
        let handle = SchedulerThreadHandle::new(join, Arc::clone(&shutdown));

        // Let the loop iterate a few times to confirm it's running.
        thread::sleep(Duration::from_millis(20));
        let pre_drop = iterations.load(Ordering::Relaxed);
        assert!(pre_drop > 0, "thread didn't iterate: {pre_drop}");

        // Drop signals shutdown + bounded join.
        let start = Instant::now();
        drop(handle);
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(500),
            "drop took {elapsed:?}, expected < 500ms",
        );
        assert!(shutdown.load(Ordering::Relaxed));

        // Iteration counter stabilises after thread exit.
        let post_drop = iterations.load(Ordering::Relaxed);
        thread::sleep(Duration::from_millis(50));
        let stable = iterations.load(Ordering::Relaxed);
        assert_eq!(post_drop, stable);
    }

    #[test]
    fn scheduler_thread_handle_shutdown_flag_observable_to_thread() {
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_for_thread = Arc::clone(&shutdown);

        let join = thread::Builder::new()
            .name("test-flag-observer".into())
            .spawn(move || {
                while !shutdown_for_thread.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(2));
                }
            })
            .unwrap();
        let handle = SchedulerThreadHandle::new(join, Arc::clone(&shutdown));

        // The handle exposes a shutdown-flag clone for the thread
        // closure; pin that the clone observes the same atomic the
        // handle's drop signals.
        let flag_clone = handle.shutdown_flag();
        assert!(!flag_clone.load(Ordering::Relaxed));
        drop(handle);
        assert!(flag_clone.load(Ordering::Relaxed));
    }

    #[test]
    fn install_audio_and_scheduler_replaces_existing_handles() {
        let app_state = AppState::new();

        let (sched_a, flag_a) = spawn_test_scheduler("test-replace-target-a");
        let runtime_a = AudioRuntime::new(AudioRuntimeConfig::default());
        let audio_a = runtime_a.spawn();

        app_state.install_audio_and_scheduler(audio_a, sched_a);
        assert!(app_state.is_running());
        assert_eq!(app_state.runtime_state_name(), "running");
        assert!(!flag_a.load(Ordering::Relaxed));

        let (sched_b, _flag_b) = spawn_test_scheduler("test-replace-target-b");
        let runtime_b = AudioRuntime::new(AudioRuntimeConfig::default());
        let audio_b = runtime_b.spawn();

        app_state.install_audio_and_scheduler(audio_b, sched_b);
        assert!(app_state.is_running());
        assert_eq!(app_state.runtime_state_name(), "running");

        // Replacing the running runtime calls `ShellRuntime::shutdown`,
        // which signals and joins the prior scheduler thread before
        // tearing down the prior audio runtime.
        assert!(
            flag_a.load(Ordering::Relaxed),
            "prior handle's shutdown didn't signal before replacement completed"
        );
    }

    #[test]
    fn shell_runtime_transitions_and_ordered_shutdown() {
        let mut rt = ShellRuntime::Unbootstrapped;
        assert_eq!(rt.state_name(), "unbootstrapped");
        assert!(!rt.is_running());

        let (sched, sched_flag) = spawn_test_scheduler("test-shell-runtime-order");
        let broadcast_flag = Arc::new(AtomicBool::new(false));
        let broadcast_flag_thread = Arc::clone(&broadcast_flag);
        let broadcast_join = thread::Builder::new()
            .name("test-shell-runtime-broadcast".into())
            .spawn(move || {
                while !broadcast_flag_thread.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(2));
                }
            })
            .unwrap();
        let broadcast_handle = crate::broadcast_audio::BroadcastAudioHandle::new(
            broadcast_join,
            Arc::clone(&broadcast_flag),
        );
        let audio = AudioRuntime::new(AudioRuntimeConfig::default()).spawn();
        rt = ShellRuntime::Running {
            scheduler_thread: sched,
            broadcast_audio_thread: Some(broadcast_handle),
            audio: Some(audio),
        };
        assert_eq!(rt.state_name(), "running");
        assert!(rt.is_running());
        assert!(!sched_flag.load(Ordering::Relaxed));
        assert!(!broadcast_flag.load(Ordering::Acquire));

        // Explicit shutdown transitions to Stopped and joins scheduler
        // and broadcast_audio before dropping audio.
        rt.shutdown();
        assert_eq!(rt.state_name(), "stopped");
        assert!(!rt.is_running());
        assert!(sched_flag.load(Ordering::Relaxed));
        assert!(broadcast_flag.load(Ordering::Acquire));

        // Idempotent second shutdown stays Stopped.
        rt.shutdown();
        assert_eq!(rt.state_name(), "stopped");
    }

    #[test]
    fn app_state_drop_shuts_down_running_runtime() {
        let (sched, sched_flag) = spawn_test_scheduler("test-app-state-drop");
        let audio = AudioRuntime::new(AudioRuntimeConfig::default()).spawn();
        let app_state = AppState::new();
        app_state.install_audio_and_scheduler(audio, sched);
        assert!(app_state.is_running());
        assert!(!sched_flag.load(Ordering::Relaxed));

        drop(app_state);
        assert!(
            sched_flag.load(Ordering::Relaxed),
            "AppState::drop must signal and join scheduler_thread"
        );
    }

    #[test]
    fn crash_resume_status_is_isolated_per_app_state() {
        let a = AppState::new();
        let b = AppState::new();
        assert!(a.crash_resume_status().is_none());
        assert!(b.crash_resume_status().is_none());

        let payload = CrashResumeStatusPayload {
            show_name: "Recovered runtime state".to_string(),
            controls: ResumeStatusPayload::Restored,
            snaps: ResumeStatusPayload::Restored,
            playlist: ResumeStatusPayload::Restored,
            adapters: ResumeStatusPayload::Restored,
            scene: ResumeStatusPayload::Partial,
            p50: 12,
        };
        a.set_crash_resume_status(Some(payload.clone()));

        assert_eq!(a.crash_resume_status(), Some(payload));
        assert!(
            b.crash_resume_status().is_none(),
            "crash_resume_status must not leak across AppState instances"
        );

        a.set_crash_resume_status(None);
        assert!(a.crash_resume_status().is_none());
    }

    #[test]
    fn inspect_state_machines_snapshot_reflects_all_shell_states() {
        let app_state = AppState::new();
        let initial = app_state.inspect_state_machines_snapshot();
        assert_eq!(initial["runtime"], "unbootstrapped");
        assert_eq!(initial["loaded_scene"], "none");
        assert_eq!(initial["midi_learn"], "idle");
        assert!(
            initial["osc_sender"] == "ready" || initial["osc_sender"] == "unavailable",
            "unexpected osc_sender state: {}",
            initial["osc_sender"]
        );
        assert_eq!(initial["crash_resume"], "none");
        assert_eq!(initial["settings_path_installed"], false);
        assert_eq!(initial["native_output"], "idle");
        assert_eq!(initial["mix_program_thread"], "idle");
        assert_eq!(initial["mix_program_layers"], 0);
        assert_eq!(initial["mix_program_mailboxes"], 0);
        assert_eq!(initial["mix_program_texture_ready"], false);
        assert_eq!(initial["adaptive_scale_enabled"], true);
        assert!(initial["adaptive_scale_tier"].is_string());
        assert_eq!(initial["scene_media"], "empty");
        assert_eq!(initial["broadcast_mixer_hz"], 48_000);
        assert!(initial["clock_sync_source"].is_string());
        assert_eq!(initial["dmx_non_zero_channels"], 0);
        assert_eq!(initial["cue_runner"], "empty");
        assert_eq!(initial["data_ingest_sources"], 0);
        assert_eq!(initial["observability_events"], 0);

        // Transition runtime -> running, settings_path -> installed,
        // crash_resume -> recovered, loaded_scene -> demo-kaleido,
        // osc_sender -> unavailable.
        let (sched, _flag) = spawn_test_scheduler("test-inspect-sm");
        let audio = AudioRuntime::new(AudioRuntimeConfig::default()).spawn();
        app_state.install_audio_and_scheduler(audio, sched);
        app_state.install_settings_path(PathBuf::from("/tmp/settings.toml"));
        app_state.set_crash_resume_status(Some(CrashResumeStatusPayload {
            show_name: "Recovered".to_string(),
            controls: ResumeStatusPayload::Restored,
            snaps: ResumeStatusPayload::Restored,
            playlist: ResumeStatusPayload::Restored,
            adapters: ResumeStatusPayload::Restored,
            scene: ResumeStatusPayload::Partial,
            p50: 4,
        }));
        let scene_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../resources/scenes/library/demo-kaleido.chroma");
        let scene = load_chroma_dir(&scene_path).unwrap();
        *app_state.loaded_scene.lock().unwrap() = Some(LoadedSceneRecord {
            scene,
            path: scene_path,
        });
        *app_state.osc_sender.lock().unwrap() = super::OscSenderState::Disabled;

        let active = app_state.inspect_state_machines_snapshot();
        assert_eq!(active["runtime"], "running");
        assert_eq!(active["loaded_scene"], "demo-kaleido");
        assert_eq!(active["midi_learn"], "idle");
        assert_eq!(active["osc_sender"], "unavailable");
        assert_eq!(active["crash_resume"], "recovered");
        assert_eq!(active["settings_path_installed"], true);

        // Transition runtime -> stopped.
        app_state.shutdown_runtime();
        let stopped = app_state.inspect_state_machines_snapshot();
        assert_eq!(stopped["runtime"], "stopped");
    }
}
