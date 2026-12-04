// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Shell-side live `script.js` host backed by `chromaticity-script`
//! (`rquickjs` QuickJS sandbox with ADR-012 watchdog + 16 MiB memory cap).
//!
//! Because `rquickjs::Runtime` is `!Send`, the host isolates QuickJS on a
//! dedicated lazily-spawned worker thread (`chromaticity-script-host`) and
//! communicates via bounded synchronous request/reply channels. [`AppState`]
//! remains `Send + Sync` with zero `unsafe` code.

use chromaticity_audio::{AudioUniformSnapshot, SynAudioEnvelopeBank, SynAudioEnvelopes};
use chromaticity_script::{
    ScriptCommand, ScriptCommandError, ScriptCommandSender, ScriptRuntime, ScriptValue,
};
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// Explicit lifecycle state of the shell `script.js` host.
#[derive(Debug, Clone)]
pub enum ScriptHostState {
    /// No scene loaded, or the loaded scene has no `script.js`.
    Idle,
    /// A scene's `script.js` is loaded inside QuickJS and executing per tick.
    Active {
        scene_id: String,
        ticks_executed: u64,
        last_emitted_count: usize,
    },
    /// The scene's `script.js` failed to parse, timed out, or threw at runtime.
    Error { scene_id: String, message: String },
}

/// Serializable status snapshot surfaced to `inspect_state_machines` and UI.
#[derive(Debug, Clone, Serialize)]
pub struct ScriptHostStatus {
    pub state: &'static str,
    pub scene_id: Option<String>,
    pub ticks_executed: u64,
    pub last_emitted_count: usize,
    pub error: Option<String>,
}

/// Reactive scalar writes emitted by `script.js` via `__chromaticityEmit`.
#[derive(Debug, Default, Clone)]
pub struct ScriptTickOutput {
    pub emitted: HashMap<String, f32>,
}

enum WorkerRequest {
    Load {
        source: String,
        reply: Sender<Result<ScriptTickOutput, String>>,
    },
    Tick {
        elapsed_secs: f32,
        dt: f32,
        frame: u64,
        rms: f32,
        peak: f32,
        bpm: f32,
        envelopes: SynAudioEnvelopes,
        on_beat: f32,
        beat_time: f32,
        reply: Sender<Result<ScriptTickOutput, String>>,
    },
    ControlChange {
        name: String,
        prev: f32,
        next: f32,
        reply: Sender<Result<ScriptTickOutput, String>>,
    },
    Clear,
    Shutdown,
}

/// Sanitize a floating-point scalar before interpolating into QuickJS source.
#[inline]
fn sanitize_js_f32(value: f32) -> f32 {
    if value.is_finite() { value } else { 0.0 }
}

/// Native scripting API (`inputs.*` / `uniforms.*` proxies plus
/// `setUniform(name, val)` and `chroma_*` / `TIME` globals) injected before
/// evaluating a scene's `script.js`.
const SCRIPT_API_PREAMBLE: &str = r#"
(function __chromaticityInstallScriptApi() {
  const __inputsBacking = Object.create(null);
  const __uniformsBacking = Object.create(null);

  function __safeEmit(name, val) {
    if (typeof name !== 'string' || name.length === 0) {
      return;
    }
    if (typeof val === 'number') {
      if (Number.isFinite(val)) {
        __uniformsBacking[name] = val;
        if (typeof __chromaticityEmit === 'function') {
          __chromaticityEmit(name, val);
        }
      }
      return;
    }
    if (typeof val === 'boolean') {
      const numeric = val ? 1.0 : 0.0;
      __uniformsBacking[name] = numeric;
      if (typeof __chromaticityEmit === 'function') {
        __chromaticityEmit(name, numeric);
      }
      return;
    }
    if (Array.isArray(val)) {
      const suffixes = ['_x', '_y', '_z', '_w'];
      for (let i = 0; i < val.length && i < suffixes.length; i++) {
        const elem = val[i];
        if (typeof elem === 'number' && Number.isFinite(elem)) {
          const key = name + suffixes[i];
          __uniformsBacking[key] = elem;
          if (typeof __chromaticityEmit === 'function') {
            __chromaticityEmit(key, elem);
          }
        }
      }
    }
  }

  const __handlers = {
    onChange: Object.create(null),
    onOffToOn: Object.create(null),
    onOnToOff: Object.create(null),
    whileOn: Object.create(null),
    whileOff: Object.create(null),
  };
  function __pushHandler(bucket, name, fn) {
    if (typeof name !== 'string' || typeof fn !== 'function') return;
    if (!bucket[name]) bucket[name] = [];
    bucket[name].push(fn);
  }
  globalThis.onChange = function onChange(name, fn) { __pushHandler(__handlers.onChange, name, fn); };
  globalThis.onOffToOn = function onOffToOn(name, fn) { __pushHandler(__handlers.onOffToOn, name, fn); };
  globalThis.onOnToOff = function onOnToOff(name, fn) { __pushHandler(__handlers.onOnToOff, name, fn); };
  globalThis.whileOn = function whileOn(name, fn) { __pushHandler(__handlers.whileOn, name, fn); };
  globalThis.whileOff = function whileOff(name, fn) { __pushHandler(__handlers.whileOff, name, fn); };
  globalThis.randomizeControl = function randomizeControl(name) {
    if (typeof name === 'string' && name.length > 0) {
      const val = Math.random();
      __inputsBacking[name] = val;
      __safeEmit('__ctrl_random_' + name, val);
    }
  };
  globalThis.defaultControl = function defaultControl(name) {
    if (typeof name === 'string' && name.length > 0) {
      __safeEmit('__ctrl_default_' + name, 1.0);
    }
  };
  globalThis.__chromaticityNotifyControl = function __chromaticityNotifyControl(name, prev, next) {
    __inputsBacking[name] = next;
    const list = __handlers.onChange[name];
    if (list) { for (let i = 0; i < list.length; i++) list[i](next, prev); }
    if (prev <= 0.5 && next > 0.5 && __handlers.onOffToOn[name]) {
      const a = __handlers.onOffToOn[name];
      for (let i = 0; i < a.length; i++) a[i](next);
    }
    if (prev > 0.5 && next <= 0.5 && __handlers.onOnToOff[name]) {
      const a = __handlers.onOnToOff[name];
      for (let i = 0; i < a.length; i++) a[i](next);
    }
  };
  globalThis.__chromaticityTickControlHandlers = function __chromaticityTickControlHandlers(dt) {
    for (const name in __handlers.whileOn) {
      if ((__inputsBacking[name] || 0) > 0.5) {
        const a = __handlers.whileOn[name];
        for (let i = 0; i < a.length; i++) a[i](dt);
      }
    }
    for (const name in __handlers.whileOff) {
      if ((__inputsBacking[name] || 0) <= 0.5) {
        const a = __handlers.whileOff[name];
        for (let i = 0; i < a.length; i++) a[i](dt);
      }
    }
  };

  globalThis.__chromaticitySyncGlobals = function __chromaticitySyncGlobals(
    elapsedSecs,
    frame,
    rms,
    peak,
    bpm,
    level,
    bassLevel,
    midLevel,
    midHighLevel,
    highLevel,
    hits,
    bassHits,
    midHits,
    midHighHits,
    highHits,
    presence,
    bassPresence,
    midPresence,
    midHighPresence,
    highPresence,
    audioTime,
    bassTime,
    midTime,
    midHighTime,
    highTime,
    fadeInOut,
    intensity,
    bpmConfidence,
    randomOnBeat,
    onBeat,
    beatTime
  ) {
    const map = {
      chroma_Time: elapsedSecs,
      chroma_Frame: frame,
      chroma_AudioRMS: rms,
      chroma_AudioPeak: peak,
      TIME: elapsedSecs,
      chroma_AudioTime: audioTime,
      chroma_BassTime: bassTime,
      chroma_MidTime: midTime,
      chroma_MidHighTime: midHighTime,
      chroma_HighTime: highTime,
      chroma_BPM: bpm,
      chroma_BPMConfidence: bpmConfidence,
      chroma_RandomOnBeat: randomOnBeat,
      chroma_FadeInOut: fadeInOut,
      chroma_Intensity: intensity,
      chroma_Level: level,
      chroma_Hits: hits,
      chroma_Presence: presence,
      chroma_BassLevel: bassLevel,
      chroma_BassHits: bassHits,
      chroma_BassPresence: bassPresence,
      chroma_MidLevel: midLevel,
      chroma_MidHits: midHits,
      chroma_MidPresence: midPresence,
      chroma_MidHighLevel: midHighLevel,
      chroma_MidHighHits: midHighHits,
      chroma_MidHighPresence: midHighPresence,
      chroma_HighLevel: highLevel,
      chroma_HighHits: highHits,
      chroma_HighPresence: highPresence,
      chroma_OnBeat: onBeat,
      chroma_BeatTime: beatTime,
    };
    for (const k in map) {
      globalThis[k] = map[k];
      __inputsBacking[k] = map[k];
    }
  };

  globalThis.__chromaticitySyncGlobals(
    0, 0, 0, 0, 120,
    0, 0, 0, 0, 0,
    0, 0, 0, 0, 0,
    0, 0, 0, 0, 0,
    0, 0, 0, 0, 0,
    1, 0.5, 0, 0.5, 0, 0
  );

  globalThis.setUniform = function setUniform(name, val) {
    __safeEmit(name, val);
  };

  if (typeof globalThis.print !== 'function') {
    globalThis.print = function print() {};
  }
  if (typeof globalThis.log !== 'function') {
    globalThis.log = function log() {};
  }

  globalThis.inputs = new Proxy(__inputsBacking, {
    get(target, prop) {
      if (typeof prop === 'symbol') {
        return target[prop];
      }
      if (Object.prototype.hasOwnProperty.call(target, prop)) {
        return target[prop];
      }
      const globalVal = globalThis[prop];
      if (typeof globalVal === 'number' && Number.isFinite(globalVal)) {
        return globalVal;
      }
      return 0.0;
    },
    set(target, prop, value) {
      if (typeof prop === 'string') {
        target[prop] = value;
      }
      return true;
    },
    has() {
      return true;
    }
  });

  globalThis.uniforms = new Proxy(__uniformsBacking, {
    get(target, prop) {
      if (typeof prop === 'symbol') {
        return target[prop];
      }
      if (Object.prototype.hasOwnProperty.call(target, prop)) {
        return target[prop];
      }
      return 0.0;
    },
    set(target, prop, value) {
      if (typeof prop === 'string') {
        target[prop] = value;
        __safeEmit(prop, value);
      }
      return true;
    }
  });
})();
"#;

struct CollectingSender {
    writes: Arc<Mutex<HashMap<String, f32>>>,
}

impl ScriptCommandSender for CollectingSender {
    fn send(&self, cmd: ScriptCommand) -> Result<(), ScriptCommandError> {
        let (name, value) = match cmd {
            ScriptCommand::ReactiveWrite { name, value } => (name, value),
            ScriptCommand::TypedReactiveWrite { symbol, value } => {
                (symbol.name().to_string(), value)
            }
            _ => return Ok(()),
        };
        let scalar = match value {
            ScriptValue::Number(v) => v as f32,
            ScriptValue::Bool(b) => {
                if b {
                    1.0
                } else {
                    0.0
                }
            }
            _ => return Ok(()),
        };
        if !scalar.is_finite() {
            return Ok(());
        }
        if let Ok(mut map) = self.writes.lock() {
            map.insert(name, scalar);
        }
        Ok(())
    }
}

/// Explicit lifecycle state of the background QuickJS worker thread.
///
/// Ensures a dead/disconnected worker channel is never retained permanently in
/// `ScriptHost` and can always be reaped and respawned cleanly.
enum WorkerChannel {
    /// No worker thread spawned yet (or a dead worker was reaped).
    Stopped,
    /// Active worker thread with its request channel and join handle.
    Running {
        tx: Sender<WorkerRequest>,
        join: JoinHandle<()>,
    },
}

/// Long-lived shell `script.js` host owned by [`crate::state::AppState`].
pub struct ScriptHost {
    state: ScriptHostState,
    worker: WorkerChannel,
    last_emitted: HashMap<String, f32>,
    envelopes: SynAudioEnvelopeBank,
    /// Clock value of the previous [`ScriptHost::tick_at`] call, so `dt`
    /// follows real time however many consumers request frames.
    last_tick_elapsed: Option<f32>,
}

/// `dt` for the first tick after a scene loads.
const FIRST_TICK_DT: f32 = 1.0 / 60.0;

/// Largest `dt` handed to a script (a stall or a paused window must not
/// jump a script's simulation forward).
const MAX_TICK_DT: f32 = 0.1;

impl Default for ScriptHost {
    fn default() -> Self {
        Self::new()
    }
}

impl ScriptHost {
    /// Construct an idle script host (no worker thread spawned until a
    /// scene with `script.js` is loaded).
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: ScriptHostState::Idle,
            worker: WorkerChannel::Stopped,
            last_emitted: HashMap::new(),
            last_tick_elapsed: None,
            envelopes: SynAudioEnvelopeBank::new(),
        }
    }

    /// Arm the script host from a `.chroma` scene directory.
    ///
    /// If `<scene_dir>/script.js` exists, spawns the QuickJS worker thread
    /// (if needed), evaluates the script, and calls `setup()` if defined.
    pub fn set_scene(&mut self, scene_id: String, scene_dir: &Path) {
        let script_path = scene_dir.join("script.js");
        if !script_path.is_file() {
            self.clear_scene();
            return;
        }
        match std::fs::read_to_string(&script_path) {
            Ok(source) => self.set_inline_script(scene_id, source),
            Err(err) => {
                self.last_emitted.clear();
                self.last_tick_elapsed = None;
                self.state = ScriptHostState::Error {
                    scene_id,
                    message: format!("failed to read {}: {err}", script_path.display()),
                };
            }
        }
    }

    /// Arm an in-memory `script.js` source directly (used by tests and live Author).
    ///
    /// If the background QuickJS worker died unexpectedly, transparently resets
    /// the dead channel and respawns a fresh worker once before reporting an error.
    pub fn set_inline_script(&mut self, scene_id: String, source: String) {
        self.last_emitted.clear();
        self.last_tick_elapsed = None;
        // Imported `.synScene` scripts reference reference-format names;
        // translate them to the native API (no-op for native scripts).
        let source = crate::syn_compat::adapt_syn_script(&source);

        for attempt in 0..2 {
            if let Err(err) = self.ensure_worker() {
                self.state = ScriptHostState::Error {
                    scene_id,
                    message: err,
                };
                return;
            }
            let (reply_tx, reply_rx) = mpsc::channel();
            let send_ok = match &self.worker {
                WorkerChannel::Running { tx, .. } => tx
                    .send(WorkerRequest::Load {
                        source: source.clone(),
                        reply: reply_tx,
                    })
                    .is_ok(),
                WorkerChannel::Stopped => false,
            };
            if !send_ok {
                self.reset_dead_worker();
                if attempt == 0 {
                    continue;
                }
                self.state = ScriptHostState::Error {
                    scene_id,
                    message: "script host worker disconnected".into(),
                };
                return;
            }
            match reply_rx.recv() {
                Ok(Ok(out)) => {
                    let count = out.emitted.len();
                    self.last_emitted = out.emitted;
                    self.state = ScriptHostState::Active {
                        scene_id,
                        ticks_executed: 0,
                        last_emitted_count: count,
                    };
                    return;
                }
                Ok(Err(err)) => {
                    self.state = ScriptHostState::Error {
                        scene_id,
                        message: err,
                    };
                    return;
                }
                Err(_) => {
                    self.reset_dead_worker();
                    if attempt == 0 {
                        continue;
                    }
                    self.state = ScriptHostState::Error {
                        scene_id,
                        message: "script host worker reply channel closed".into(),
                    };
                    return;
                }
            }
        }
    }

    /// Disarm the script host back to [`ScriptHostState::Idle`].
    pub fn clear_scene(&mut self) {
        self.last_emitted.clear();
        self.last_tick_elapsed = None;
        let disconnected = match &self.worker {
            WorkerChannel::Running { tx, .. } => tx.send(WorkerRequest::Clear).is_err(),
            WorkerChannel::Stopped => false,
        };
        if disconnected {
            self.reset_dead_worker();
        }
        self.state = ScriptHostState::Idle;
    }

    /// [`Self::tick`] with `dt` taken from the clock: the time since the
    /// previous `tick_at`, clamped to `0..=0.1` s (1/60 s on the first tick
    /// after a scene loads). The preview and the native stage output each
    /// request frames, so a fixed `dt` per call would run `update(dt)`
    /// faster the more consumers are live; with a clock-derived `dt` the
    /// script's time advances at real speed whatever the call rate.
    pub fn tick_at(
        &mut self,
        elapsed_secs: f32,
        frame: u64,
        audio: &AudioUniformSnapshot,
    ) -> HashMap<String, f32> {
        let dt = match self.last_tick_elapsed {
            Some(prev) if elapsed_secs.is_finite() => (elapsed_secs - prev).clamp(0.0, MAX_TICK_DT),
            _ => FIRST_TICK_DT,
        };
        if elapsed_secs.is_finite() {
            self.last_tick_elapsed = Some(elapsed_secs);
        }
        self.tick(elapsed_secs, dt, frame, audio)
    }

    /// Execute one frame tick of the active `script.js` (`update(dt)` if defined).
    ///
    /// Returns the map of reactive scalar values emitted during this tick.
    /// When idle or errored, returns an empty map without erroring.
    pub fn tick(
        &mut self,
        elapsed_secs: f32,
        dt: f32,
        frame: u64,
        audio: &AudioUniformSnapshot,
    ) -> HashMap<String, f32> {
        let scene_id = match &self.state {
            ScriptHostState::Active { scene_id, .. } => scene_id.clone(),
            ScriptHostState::Idle | ScriptHostState::Error { .. } => return HashMap::new(),
        };
        if !matches!(self.worker, WorkerChannel::Running { .. }) {
            self.state = ScriptHostState::Error {
                scene_id,
                message: "script host worker disconnected".into(),
            };
            return HashMap::new();
        }
        let (reply_tx, reply_rx) = mpsc::channel();
        let elapsed_secs = sanitize_js_f32(elapsed_secs);
        let dt = sanitize_js_f32(dt);
        let rms = sanitize_js_f32(audio.rms).clamp(0.0, 1.0);
        let peak = sanitize_js_f32(audio.peak).clamp(0.0, 1.0);
        let bpm = sanitize_js_f32(audio.bpm).max(0.0);
        let beat_time = if bpm > 0.0 {
            sanitize_js_f32(elapsed_secs * (bpm / 60.0))
        } else {
            0.0
        };
        let on_beat = if bpm > 0.0 && beat_time.fract() < 0.12 {
            1.0
        } else {
            0.0
        };
        let envelopes = self.envelopes.advance(audio, dt, beat_time);

        let send_ok = match &self.worker {
            WorkerChannel::Running { tx, .. } => tx
                .send(WorkerRequest::Tick {
                    elapsed_secs,
                    dt,
                    frame,
                    rms,
                    peak,
                    bpm,
                    envelopes,
                    on_beat,
                    beat_time,
                    reply: reply_tx,
                })
                .is_ok(),
            WorkerChannel::Stopped => false,
        };
        if !send_ok {
            self.reset_dead_worker();
            self.state = ScriptHostState::Error {
                scene_id,
                message: "script host worker disconnected".into(),
            };
            return HashMap::new();
        }
        match reply_rx.recv() {
            Ok(Ok(out)) => {
                let count = out.emitted.len();
                self.last_emitted.extend(out.emitted.clone());
                if let ScriptHostState::Active {
                    ticks_executed,
                    last_emitted_count,
                    ..
                } = &mut self.state
                {
                    *ticks_executed = ticks_executed.saturating_add(1);
                    *last_emitted_count = count;
                }
                out.emitted
            }
            Ok(Err(err)) => {
                self.state = ScriptHostState::Error {
                    scene_id,
                    message: err,
                };
                HashMap::new()
            }
            Err(_) => {
                self.reset_dead_worker();
                self.state = ScriptHostState::Error {
                    scene_id,
                    message: "script host worker reply channel closed".into(),
                };
                HashMap::new()
            }
        }
    }

    /// Notify the active `script.js` of a control value transition so
    /// `onChange`, `onOffToOn`, and `onOnToOff` handlers execute.
    pub fn notify_control_change(
        &mut self,
        name: &str,
        prev: f32,
        next: f32,
    ) -> HashMap<String, f32> {
        let scene_id = match &self.state {
            ScriptHostState::Active { scene_id, .. } => scene_id.clone(),
            ScriptHostState::Idle | ScriptHostState::Error { .. } => return HashMap::new(),
        };
        let (reply_tx, reply_rx) = mpsc::channel();
        let send_ok = match &self.worker {
            WorkerChannel::Running { tx, .. } => tx
                .send(WorkerRequest::ControlChange {
                    name: name.to_string(),
                    prev: sanitize_js_f32(prev),
                    next: sanitize_js_f32(next),
                    reply: reply_tx,
                })
                .is_ok(),
            WorkerChannel::Stopped => false,
        };
        if !send_ok {
            self.reset_dead_worker();
            self.state = ScriptHostState::Error {
                scene_id,
                message: "script host worker disconnected".into(),
            };
            return HashMap::new();
        }
        match reply_rx.recv() {
            Ok(Ok(out)) => {
                self.last_emitted.extend(out.emitted.clone());
                out.emitted
            }
            Ok(Err(_)) => HashMap::new(),
            Err(_) => {
                self.reset_dead_worker();
                self.state = ScriptHostState::Error {
                    scene_id,
                    message: "script host worker reply channel closed".into(),
                };
                HashMap::new()
            }
        }
    }

    /// Read-only status snapshot for `inspect_state_machines`.
    #[must_use]
    pub fn status(&self) -> ScriptHostStatus {
        match &self.state {
            ScriptHostState::Idle => ScriptHostStatus {
                state: "idle",
                scene_id: None,
                ticks_executed: 0,
                last_emitted_count: 0,
                error: None,
            },
            ScriptHostState::Active {
                scene_id,
                ticks_executed,
                last_emitted_count,
            } => ScriptHostStatus {
                state: "active",
                scene_id: Some(scene_id.clone()),
                ticks_executed: *ticks_executed,
                last_emitted_count: *last_emitted_count,
                error: None,
            },
            ScriptHostState::Error { scene_id, message } => ScriptHostStatus {
                state: "error",
                scene_id: Some(scene_id.clone()),
                ticks_executed: 0,
                last_emitted_count: 0,
                error: Some(message.clone()),
            },
        }
    }

    /// Short state tag for `inspect_state_machines`.
    #[must_use]
    pub fn state_name(&self) -> &'static str {
        match &self.state {
            ScriptHostState::Idle => "idle",
            ScriptHostState::Active { .. } => "active",
            ScriptHostState::Error { .. } => "error",
        }
    }

    /// Last accumulated emitted values from `script.js`.
    #[must_use]
    pub fn last_emitted(&self) -> &HashMap<String, f32> {
        &self.last_emitted
    }

    /// Reap a disconnected or exited worker thread and reset `self.worker` to
    /// [`WorkerChannel::Stopped`] so the next load spawns a fresh worker.
    fn reset_dead_worker(&mut self) {
        if let WorkerChannel::Running { tx, join } =
            std::mem::replace(&mut self.worker, WorkerChannel::Stopped)
        {
            drop(tx);
            if join.is_finished() {
                let _ = join.join();
            }
        }
    }

    fn ensure_worker(&mut self) -> Result<(), String> {
        let already_dead = match &self.worker {
            WorkerChannel::Running { join, .. } => join.is_finished(),
            WorkerChannel::Stopped => false,
        };
        if already_dead {
            self.reset_dead_worker();
        }
        if matches!(self.worker, WorkerChannel::Running { .. }) {
            return Ok(());
        }
        let (tx, rx) = mpsc::channel();
        let join = std::thread::Builder::new()
            .name("chromaticity-script-host".into())
            .spawn(move || run_script_worker(rx))
            .map_err(|err| format!("failed to spawn script host worker: {err}"))?;
        self.worker = WorkerChannel::Running { tx, join };
        Ok(())
    }
}

impl Drop for ScriptHost {
    fn drop(&mut self) {
        if let WorkerChannel::Running { tx, join } =
            std::mem::replace(&mut self.worker, WorkerChannel::Stopped)
        {
            let _ = tx.send(WorkerRequest::Shutdown);
            drop(tx);
            let _ = join.join();
        }
    }
}

type SharedWriteMap = Arc<Mutex<HashMap<String, f32>>>;

fn run_script_worker(rx: Receiver<WorkerRequest>) {
    let mut active_runtime: Option<(ScriptRuntime, SharedWriteMap)> = None;

    while let Ok(req) = rx.recv() {
        match req {
            WorkerRequest::Load { source, reply } => {
                let writes = Arc::new(Mutex::new(HashMap::new()));
                let sender = Arc::new(CollectingSender {
                    writes: Arc::clone(&writes),
                });
                let runtime_res = ScriptRuntime::new()
                    .and_then(|rt| rt.with_watchdog(1, 4))
                    .and_then(|rt| rt.with_memory_limit(16 * 1024 * 1024))
                    .and_then(|rt| rt.with_command_sender(sender));
                let runtime = match runtime_res {
                    Ok(rt) => rt,
                    Err(err) => {
                        active_runtime = None;
                        let _ = reply.send(Err(format!("script runtime init failed: {err}")));
                        continue;
                    }
                };

                let init_source = format!(
                    "{SCRIPT_API_PREAMBLE}\n{source}\n;if (typeof setup === 'function') {{ setup(); }}\n"
                );
                match runtime.execute(&init_source) {
                    Ok(_) => {
                        let emitted = drain_writes(&writes);
                        active_runtime = Some((runtime, writes));
                        let _ = reply.send(Ok(ScriptTickOutput { emitted }));
                    }
                    Err(err) => {
                        active_runtime = None;
                        let _ = reply.send(Err(format!("script load failed: {err}")));
                    }
                }
            }
            WorkerRequest::Tick {
                elapsed_secs,
                dt,
                frame,
                rms,
                peak,
                bpm,
                envelopes,
                on_beat,
                beat_time,
                reply,
            } => {
                let Some((runtime, writes)) = active_runtime.as_ref() else {
                    let _ = reply.send(Ok(ScriptTickOutput::default()));
                    continue;
                };
                let tick_script = format!(
                    "globalThis.__chromaticitySyncGlobals(\
                        {elapsed_secs}, {frame}, {rms}, {peak}, {bpm}, \
                        {}, {}, {}, {}, {}, \
                        {}, {}, {}, {}, {}, \
                        {}, {}, {}, {}, {}, \
                        {}, {}, {}, {}, {}, \
                        {}, {}, {}, {}, \
                        {on_beat}, {beat_time}\
                     );\
                     globalThis.__chromaticityTickControlHandlers({dt});\
                     if (typeof update === 'function') {{ update({dt}); }}",
                    envelopes.level,
                    envelopes.bass_level,
                    envelopes.mid_level,
                    envelopes.mid_high_level,
                    envelopes.high_level,
                    envelopes.hits,
                    envelopes.bass_hits,
                    envelopes.mid_hits,
                    envelopes.mid_high_hits,
                    envelopes.high_hits,
                    envelopes.presence,
                    envelopes.bass_presence,
                    envelopes.mid_presence,
                    envelopes.mid_high_presence,
                    envelopes.high_presence,
                    envelopes.time,
                    envelopes.bass_time,
                    envelopes.mid_time,
                    envelopes.mid_high_time,
                    envelopes.high_time,
                    envelopes.fade_in_out,
                    envelopes.intensity,
                    envelopes.bpm_confidence,
                    envelopes.random_on_beat,
                );
                match runtime.execute(&tick_script) {
                    Ok(_) => {
                        let emitted = drain_writes(writes);
                        let _ = reply.send(Ok(ScriptTickOutput { emitted }));
                    }
                    Err(err) => {
                        active_runtime = None;
                        let _ = reply.send(Err(format!("script update failed: {err}")));
                    }
                }
            }
            WorkerRequest::ControlChange {
                name,
                prev,
                next,
                reply,
            } => {
                let Some((runtime, writes)) = active_runtime.as_ref() else {
                    let _ = reply.send(Ok(ScriptTickOutput::default()));
                    continue;
                };
                let escaped = serde_json::to_string(&name).unwrap_or_else(|_| "\"\"".into());
                let script =
                    format!("globalThis.__chromaticityNotifyControl({escaped}, {prev}, {next});");
                match runtime.execute(&script) {
                    Ok(_) => {
                        let emitted = drain_writes(writes);
                        let _ = reply.send(Ok(ScriptTickOutput { emitted }));
                    }
                    Err(err) => {
                        let _ = reply.send(Err(format!("script control handler failed: {err}")));
                    }
                }
            }
            WorkerRequest::Clear => {
                active_runtime = None;
            }
            WorkerRequest::Shutdown => {
                break;
            }
        }
    }
}

fn drain_writes(writes: &Arc<Mutex<HashMap<String, f32>>>) -> HashMap<String, f32> {
    match writes.lock() {
        Ok(mut map) => std::mem::take(&mut *map),
        Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod script_host_pins {
    //! Evidence: EV-SCRIPT-CONTRACT (T1) — validates QuickJS script host
    //! lifecycle (`Idle`, `Active`, `Error`), control handlers, real-time `dt`
    //! clamping, and automatic recovery from a dead worker channel.

    use super::*;

    #[test]
    fn script_host_executes_setup_and_update_and_collects_emits() {
        let mut host = ScriptHost::new();
        assert_eq!(host.state_name(), "idle");

        host.set_inline_script(
            "test-script".into(),
            r#"
            let phase = 0;
            function setup() {
                __chromaticityEmit("ctrl_0", 0.25);
            }
            function update(dt) {
                phase += dt;
                __chromaticityEmit("ctrl_0", Math.min(1.0, 0.25 + phase));
            }
            "#
            .into(),
        );
        assert_eq!(host.state_name(), "active");
        assert!((host.last_emitted().get("ctrl_0").copied().unwrap_or(0.0) - 0.25).abs() < 1e-4);

        let out = host.tick(0.5, 0.5, 1, &AudioUniformSnapshot::default());
        assert!((out.get("ctrl_0").copied().unwrap_or(0.0) - 0.75).abs() < 1e-4);
        assert_eq!(host.status().ticks_executed, 1);
    }

    #[test]
    fn script_host_syntax_error_transitions_to_error_without_panicking() {
        let mut host = ScriptHost::new();
        host.set_inline_script("broken".into(), "function (( {".into());
        assert_eq!(host.state_name(), "error");
        assert!(host.status().error.is_some());
    }

    #[test]
    fn tick_at_advances_script_time_at_clock_speed_with_two_consumers() {
        let mut host = ScriptHost::new();
        host.set_inline_script(
            "dt-sum".into(),
            r#"
            var total = 0;
            function update(dt) {
                total += dt;
                setUniform('total', total);
            }
            "#
            .into(),
        );
        assert_eq!(host.state_name(), "active");
        let audio = AudioUniformSnapshot::default();
        // One second of clock: a 60 Hz preview and a 120 Hz native output
        // interleaved (180 calls). The first call contributes 1/60 s.
        let mut calls: Vec<f32> = (0..60).map(|i| i as f32 / 60.0 + 0.003).collect();
        calls.extend((0..=120).map(|i| i as f32 / 120.0));
        calls.sort_by(f32::total_cmp);
        let mut out = HashMap::new();
        for (frame, t) in calls.iter().enumerate() {
            out = host.tick_at(*t, frame as u64, &audio);
        }
        let total = out.get("total").copied().unwrap();
        assert!(
            (total - (1.0 + 1.0 / 60.0)).abs() < 1e-3,
            "script time {total} s after 1 s of clock"
        );

        // A long stall is clamped, and a scene reload restarts the clock.
        let out = host.tick_at(5.0, 999, &audio);
        assert!((out.get("total").copied().unwrap() - (total + MAX_TICK_DT)).abs() < 1e-4);
    }

    #[test]
    fn script_host_set_uniform_and_globals_update_every_tick() {
        let mut host = ScriptHost::new();
        host.set_inline_script(
            "syn-modern".into(),
            r#"
            function update(dt) {
                setUniform('my_pulse', chroma_BassLevel);
                setUniform('bands_sum', chroma_MidLevel + chroma_MidHighLevel + chroma_HighLevel);
                setUniform('level_val', chroma_Level);
                setUniform('beat_val', chroma_BeatTime);
                setUniform('on_beat', chroma_OnBeat);
                setUniform('time_diff', Math.abs(chroma_AudioTime - TIME));
                setUniform('bpm_val', chroma_BPM);
                setUniform('vec_pair', [chroma_BassLevel, chroma_HighLevel]);
            }
            "#
            .into(),
        );
        assert_eq!(host.state_name(), "active");

        let audio = AudioUniformSnapshot {
            bpm: 120.0,
            rms: 0.55,
            peak: 0.85,
            fft_bands: [0.9, 0.7, 0.6, 0.4, 0.3, 0.2, 0.2, 0.1],
            ..AudioUniformSnapshot::default()
        };
        let out = host.tick(1.0, 1.0 / 60.0, 60, &audio);
        assert_eq!(host.state_name(), "active");
        assert!(host.status().error.is_none());

        assert!((out.get("my_pulse").copied().unwrap() - 0.8).abs() < 1e-4);
        // mid = 0.5, midHigh = 0.25, high = 0.15 => sum = 0.9
        assert!((out.get("bands_sum").copied().unwrap() - 0.9).abs() < 1e-4);
        assert!((out.get("level_val").copied().unwrap() - 0.55).abs() < 1e-4);
        // 1.0s at 120 BPM => 2.0 beats (exact integer => on_beat == 1.0)
        assert!((out.get("beat_val").copied().unwrap() - 2.0).abs() < 1e-4);
        assert!((out.get("on_beat").copied().unwrap() - 1.0).abs() < 1e-4);
        // chroma_AudioTime is energy-integrated (distinct from wall-clock TIME)
        assert!(out.get("time_diff").copied().unwrap() > 0.0);
        assert!((out.get("bpm_val").copied().unwrap() - 120.0).abs() < 1e-4);
        assert!((out.get("vec_pair_x").copied().unwrap() - 0.8).abs() < 1e-4);
        assert!((out.get("vec_pair_y").copied().unwrap() - 0.15).abs() < 1e-4);

        // Every emitted value must be finite.
        assert!(out.values().all(|v| v.is_finite()));
    }

    #[test]
    fn script_host_fires_control_event_handlers_and_real_envelopes() {
        let mut host = ScriptHost::new();
        host.set_inline_script(
            "syn-events".into(),
            r#"
            let changes = 0;
            let rises = 0;
            onChange('intensity', (next, prev) => {
                changes += 1;
                setUniform('delta', next - prev);
            });
            onOffToOn('flash', () => {
                rises += 1;
                setUniform('rises', rises);
            });
            function update(dt) {
                setUniform('bass_hits', chroma_BassHits);
                setUniform('bass_pres', chroma_BassPresence);
                setUniform('audio_t', chroma_AudioTime);
            }
            "#
            .into(),
        );
        let out = host.notify_control_change("intensity", 0.2, 0.75);
        assert!((out.get("delta").copied().unwrap_or(0.0) - 0.55).abs() < 1e-4);
        let out2 = host.notify_control_change("flash", 0.0, 1.0);
        assert!((out2.get("rises").copied().unwrap_or(0.0) - 1.0).abs() < 1e-4);

        let audio = AudioUniformSnapshot {
            bpm: 128.0,
            rms: 0.6,
            peak: 0.9,
            fft_bands: [0.9, 0.8, 0.5, 0.4, 0.3, 0.2, 0.1, 0.1],
            ..AudioUniformSnapshot::default()
        };
        let tick = host.tick(0.5, 1.0 / 60.0, 1, &audio);
        assert!(tick.get("bass_hits").copied().unwrap_or(0.0) > 0.0);
        assert!(tick.get("bass_pres").copied().unwrap_or(0.0) > 0.0);
        assert!(tick.get("audio_t").copied().unwrap_or(0.0) > 0.0);
    }

    #[test]
    fn script_host_detects_dead_worker_and_recovers_on_reload() {
        let mut host = ScriptHost::new();
        host.set_inline_script(
            "initial".into(),
            "function setup() { setUniform('alive', 1.0); }".into(),
        );
        assert_eq!(host.state_name(), "active");

        // Simulate the QuickJS worker thread dying unexpectedly by replacing
        // `worker` with a disconnected channel + already-exited thread handle.
        let (dead_tx, dead_rx) = mpsc::channel();
        drop(dead_rx);
        let dead_join = std::thread::spawn(|| {});
        while !dead_join.is_finished() {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let old = std::mem::replace(
            &mut host.worker,
            WorkerChannel::Running {
                tx: dead_tx,
                join: dead_join,
            },
        );
        if let WorkerChannel::Running { tx, join } = old {
            let _ = tx.send(WorkerRequest::Shutdown);
            drop(tx);
            let _ = join.join();
        }

        // `tick` detects the disconnected channel, resets the worker to Stopped,
        // and transitions to Error instead of staying permanently wedged.
        let out = host.tick(0.1, 0.016, 1, &AudioUniformSnapshot::default());
        assert!(out.is_empty());
        assert_eq!(host.state_name(), "error");
        assert!(matches!(host.worker, WorkerChannel::Stopped));

        // Reloading a scene transparently respawns a healthy worker.
        host.set_inline_script(
            "recovered".into(),
            "function setup() { setUniform('recovered', 42.0); }".into(),
        );
        assert_eq!(host.state_name(), "active");
        assert!((host.last_emitted().get("recovered").copied().unwrap_or(0.0) - 42.0).abs() < 1e-4);

        // Even if the worker dies right before `set_inline_script`, one call recovers cleanly.
        let (dead_tx2, dead_rx2) = mpsc::channel();
        drop(dead_rx2);
        let dead_join2 = std::thread::spawn(|| {});
        let old2 = std::mem::replace(
            &mut host.worker,
            WorkerChannel::Running {
                tx: dead_tx2,
                join: dead_join2,
            },
        );
        if let WorkerChannel::Running { tx, join } = old2 {
            let _ = tx.send(WorkerRequest::Shutdown);
            drop(tx);
            let _ = join.join();
        }
        host.set_inline_script(
            "auto-recovered".into(),
            "function setup() { setUniform('auto', 7.0); }".into(),
        );
        assert_eq!(host.state_name(), "active");
        assert!((host.last_emitted().get("auto").copied().unwrap_or(0.0) - 7.0).abs() < 1e-4);
    }
}
