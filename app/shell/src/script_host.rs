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
        control_bounds: HashMap<String, (f32, f32)>,
        reply: Sender<Result<ScriptTickOutput, String>>,
    },
    SetControlBounds {
        bounds: HashMap<String, (f32, f32)>,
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

/// Normalize a `[min, max]` control bound pair, returning `None` if either
/// endpoint is non-finite.
#[inline]
fn normalize_bounds(min: f32, max: f32) -> Option<(f32, f32)> {
    if !min.is_finite() || !max.is_finite() {
        return None;
    }
    Some((min.min(max), min.max(max)))
}

/// Serialize registered control `[min, max]` bounds into a safe JS call that
/// populates the QuickJS host's `__controlBounds` table.
fn format_control_bounds_js(bounds: &HashMap<String, (f32, f32)>) -> String {
    if bounds.is_empty() {
        return "globalThis.__chromaticitySetControlBounds({});".to_string();
    }
    let mut map = serde_json::Map::with_capacity(bounds.len());
    for (name, &(min, max)) in bounds {
        if let Some((lo, hi)) = normalize_bounds(min, max) {
            let mut entry = serde_json::Map::with_capacity(2);
            entry.insert("min".to_string(), serde_json::Value::from(f64::from(lo)));
            entry.insert("max".to_string(), serde_json::Value::from(f64::from(hi)));
            map.insert(name.clone(), serde_json::Value::Object(entry));
        }
    }
    let json = serde_json::Value::Object(map).to_string();
    format!("globalThis.__chromaticitySetControlBounds({json});")
}

/// Best-effort extraction of declared `[MIN, MAX]` control bounds from a
/// `.chroma` scene directory's `scene.json`.
fn read_scene_control_bounds(scene_dir: &Path) -> HashMap<String, (f32, f32)> {
    let mut bounds = HashMap::new();
    let Ok(raw) = std::fs::read_to_string(scene_dir.join("scene.json")) else {
        return bounds;
    };
    let Ok(root) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return bounds;
    };
    let Some(controls) = root.get("CONTROLS").and_then(serde_json::Value::as_array) else {
        return bounds;
    };
    for ctrl in controls {
        let Some(name) = ctrl.get("NAME").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let min = ctrl.get("MIN").and_then(serde_json::Value::as_f64);
        let max = ctrl.get("MAX").and_then(serde_json::Value::as_f64);
        if let (Some(lo), Some(hi)) = (min, max) {
            if let Some(pair) = normalize_bounds(lo as f32, hi as f32) {
                bounds.insert(name.to_string(), pair);
            }
        }
    }
    bounds
}

/// Native scripting API (`inputs.*` / `uniforms.*` proxies, `setUniform`,
/// `setControl`, deterministic range-scaled `randomizeControl`, `BPMCounter`,
/// `Timer`, `Vec2`, `Vec3`, and `chroma_*` / `TIME` globals) injected before
/// evaluating a scene's `script.js`.
const SCRIPT_API_PREAMBLE: &str = r#"
(function __chromaticityInstallScriptApi() {
  const __inputsBacking = Object.create(null);
  const __uniformsBacking = Object.create(null);
  const __controlBounds = Object.create(null);
  let __lastDt = 1.0 / 60.0;
  let __rngState = 0x6D2B79F5 >>> 0;

  function __nextRandom01() {
    __rngState = (__rngState + 0x6D2B79F5) >>> 0;
    let t = Math.imul(__rngState ^ (__rngState >>> 15), 1 | __rngState);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296.0;
  }

  globalThis.__chromaticitySetControlBounds = function __chromaticitySetControlBounds(map) {
    for (const k in __controlBounds) {
      delete __controlBounds[k];
    }
    if (!map || typeof map !== 'object') {
      return;
    }
    for (const name in map) {
      const entry = map[name];
      if (
        entry &&
        typeof entry.min === 'number' &&
        typeof entry.max === 'number' &&
        Number.isFinite(entry.min) &&
        Number.isFinite(entry.max)
      ) {
        const lo = Math.min(entry.min, entry.max);
        const hi = Math.max(entry.min, entry.max);
        __controlBounds[name] = { min: lo, max: hi };
      }
    }
  };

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
  globalThis.setControl = function setControl(name, value) {
    if (typeof name !== 'string' || name.length === 0) {
      return undefined;
    }
    let numeric;
    if (typeof value === 'number') {
      if (!Number.isFinite(value)) {
        return undefined;
      }
      numeric = value;
    } else if (typeof value === 'boolean') {
      numeric = value ? 1.0 : 0.0;
    } else {
      return undefined;
    }
    const bounds = __controlBounds[name];
    const applied = bounds
      ? Math.min(bounds.max, Math.max(bounds.min, numeric))
      : numeric;
    __inputsBacking[name] = applied;
    __safeEmit('__ctrl_set_' + name, applied);
    return applied;
  };
  globalThis.randomizeControl = function randomizeControl(name) {
    if (typeof name !== 'string' || name.length === 0) {
      return undefined;
    }
    const u = __nextRandom01();
    const bounds = __controlBounds[name];
    const val = bounds ? bounds.min + u * (bounds.max - bounds.min) : u;
    __inputsBacking[name] = val;
    __safeEmit('__ctrl_random_' + name, val);
    return val;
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
    if (typeof dt === 'number' && Number.isFinite(dt) && dt >= 0) {
      __lastDt = dt;
    }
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

  function BPMCounter(initialBpm) {
    if (!(this instanceof BPMCounter)) {
      return new BPMCounter(initialBpm);
    }
    this.time = 0.0;
    this.didTick = false;
    this.bpm = (typeof initialBpm === 'number' && Number.isFinite(initialBpm) && initialBpm >= 0)
      ? initialBpm
      : (typeof globalThis.chroma_BPM === 'number' && Number.isFinite(globalThis.chroma_BPM) ? globalThis.chroma_BPM : 120.0);
  }
  BPMCounter.prototype.updateTime = function updateTime(bpmOrRate, dt) {
    let stepBeats = 0.0;
    if (arguments.length >= 2) {
      const bpmVal = (typeof bpmOrRate === 'number' && Number.isFinite(bpmOrRate) && bpmOrRate > 0)
        ? bpmOrRate
        : 0.0;
      const dtVal = (typeof dt === 'number' && Number.isFinite(dt) && dt > 0)
        ? dt
        : 0.0;
      this.bpm = bpmVal;
      stepBeats = (bpmVal / 60.0) * dtVal;
    } else {
      const rate = (typeof bpmOrRate === 'number' && Number.isFinite(bpmOrRate))
        ? bpmOrRate
        : 1.0;
      const currentBpm = (typeof globalThis.chroma_BPM === 'number' && Number.isFinite(globalThis.chroma_BPM) && globalThis.chroma_BPM > 0)
        ? globalThis.chroma_BPM
        : this.bpm;
      this.bpm = currentBpm;
      const dtVal = (typeof __lastDt === 'number' && Number.isFinite(__lastDt) && __lastDt > 0)
        ? __lastDt
        : 0.0;
      stepBeats = (currentBpm / 60.0) * dtVal * rate;
    }
    const prevBeat = Math.floor(this.time);
    this.time += stepBeats;
    const nextBeat = Math.floor(this.time);
    this.didTick = nextBeat > prevBeat;
    return this.time;
  };
  BPMCounter.prototype.reset = function reset() {
    this.time = 0.0;
    this.didTick = false;
  };
  globalThis.BPMCounter = BPMCounter;

  function Timer(initialTime) {
    if (!(this instanceof Timer)) {
      return new Timer(initialTime);
    }
    this.time = (typeof initialTime === 'number' && Number.isFinite(initialTime)) ? initialTime : 0.0;
  }
  Timer.prototype.updateTime = function updateTime(rate, dt) {
    const r = (typeof rate === 'number' && Number.isFinite(rate)) ? rate : 1.0;
    const stepDt = (typeof dt === 'number' && Number.isFinite(dt))
      ? dt
      : ((typeof __lastDt === 'number' && Number.isFinite(__lastDt)) ? __lastDt : 0.0);
    this.time += r * stepDt;
    return this.time;
  };
  Timer.prototype.reset = function reset() {
    this.time = 0.0;
  };
  globalThis.Timer = Timer;

  function Vec2(x, y) {
    if (!(this instanceof Vec2)) {
      return new Vec2(x, y);
    }
    this.x = (typeof x === 'number' && Number.isFinite(x)) ? x : 0.0;
    this.y = (typeof y === 'number' && Number.isFinite(y)) ? y : 0.0;
  }
  Vec2.prototype.add = function add(v) {
    const vx = (v && typeof v.x === 'number' && Number.isFinite(v.x)) ? v.x : 0.0;
    const vy = (v && typeof v.y === 'number' && Number.isFinite(v.y)) ? v.y : 0.0;
    return new Vec2(this.x + vx, this.y + vy);
  };
  Vec2.prototype.sub = function sub(v) {
    const vx = (v && typeof v.x === 'number' && Number.isFinite(v.x)) ? v.x : 0.0;
    const vy = (v && typeof v.y === 'number' && Number.isFinite(v.y)) ? v.y : 0.0;
    return new Vec2(this.x - vx, this.y - vy);
  };
  Vec2.prototype.mul = function mul(s) {
    const scalar = (typeof s === 'number' && Number.isFinite(s)) ? s : 0.0;
    return new Vec2(this.x * scalar, this.y * scalar);
  };
  Vec2.prototype.len = function len() {
    return Math.hypot(this.x, this.y);
  };
  Vec2.prototype.normalize = function normalize() {
    const l = this.len();
    if (l === 0.0 || !Number.isFinite(l)) {
      return new Vec2(0.0, 0.0);
    }
    return new Vec2(this.x / l, this.y / l);
  };
  Vec2.prototype.lerp = function lerp(v, t) {
    const vx = (v && typeof v.x === 'number' && Number.isFinite(v.x)) ? v.x : 0.0;
    const vy = (v && typeof v.y === 'number' && Number.isFinite(v.y)) ? v.y : 0.0;
    const alpha = (typeof t === 'number' && Number.isFinite(t)) ? t : 0.0;
    return new Vec2(
      this.x + (vx - this.x) * alpha,
      this.y + (vy - this.y) * alpha
    );
  };
  Vec2.prototype.clone = function clone() {
    return new Vec2(this.x, this.y);
  };
  globalThis.Vec2 = Vec2;

  function Vec3(x, y, z) {
    if (!(this instanceof Vec3)) {
      return new Vec3(x, y, z);
    }
    this.x = (typeof x === 'number' && Number.isFinite(x)) ? x : 0.0;
    this.y = (typeof y === 'number' && Number.isFinite(y)) ? y : 0.0;
    this.z = (typeof z === 'number' && Number.isFinite(z)) ? z : 0.0;
  }
  Vec3.prototype.add = function add(v) {
    const vx = (v && typeof v.x === 'number' && Number.isFinite(v.x)) ? v.x : 0.0;
    const vy = (v && typeof v.y === 'number' && Number.isFinite(v.y)) ? v.y : 0.0;
    const vz = (v && typeof v.z === 'number' && Number.isFinite(v.z)) ? v.z : 0.0;
    return new Vec3(this.x + vx, this.y + vy, this.z + vz);
  };
  Vec3.prototype.sub = function sub(v) {
    const vx = (v && typeof v.x === 'number' && Number.isFinite(v.x)) ? v.x : 0.0;
    const vy = (v && typeof v.y === 'number' && Number.isFinite(v.y)) ? v.y : 0.0;
    const vz = (v && typeof v.z === 'number' && Number.isFinite(v.z)) ? v.z : 0.0;
    return new Vec3(this.x - vx, this.y - vy, this.z - vz);
  };
  Vec3.prototype.mul = function mul(s) {
    const scalar = (typeof s === 'number' && Number.isFinite(s)) ? s : 0.0;
    return new Vec3(this.x * scalar, this.y * scalar, this.z * scalar);
  };
  Vec3.prototype.len = function len() {
    return Math.hypot(this.x, this.y, this.z);
  };
  Vec3.prototype.normalize = function normalize() {
    const l = this.len();
    if (l === 0.0 || !Number.isFinite(l)) {
      return new Vec3(0.0, 0.0, 0.0);
    }
    return new Vec3(this.x / l, this.y / l, this.z / l);
  };
  Vec3.prototype.lerp = function lerp(v, t) {
    const vx = (v && typeof v.x === 'number' && Number.isFinite(v.x)) ? v.x : 0.0;
    const vy = (v && typeof v.y === 'number' && Number.isFinite(v.y)) ? v.y : 0.0;
    const vz = (v && typeof v.z === 'number' && Number.isFinite(v.z)) ? v.z : 0.0;
    const alpha = (typeof t === 'number' && Number.isFinite(t)) ? t : 0.0;
    return new Vec3(
      this.x + (vx - this.x) * alpha,
      this.y + (vy - this.y) * alpha,
      this.z + (vz - this.z) * alpha
    );
  };
  Vec3.prototype.clone = function clone() {
    return new Vec3(this.x, this.y, this.z);
  };
  globalThis.Vec3 = Vec3;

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
    control_bounds: HashMap<String, (f32, f32)>,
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
            control_bounds: HashMap::new(),
            last_tick_elapsed: None,
            envelopes: SynAudioEnvelopeBank::new(),
        }
    }

    /// Replace the declared `[min, max]` bounds table used to clamp
    /// `setControl(name, value)` and scale `randomizeControl(name)`.
    ///
    /// Non-finite entries are ignored; inverted pairs `(max, min)` are
    /// normalized to `(min, max)`. If a script is currently active, the
    /// updated bounds are pushed to the QuickJS worker immediately.
    pub fn set_control_bounds(&mut self, bounds: HashMap<String, (f32, f32)>) {
        self.control_bounds = bounds
            .into_iter()
            .filter_map(|(name, (min, max))| normalize_bounds(min, max).map(|pair| (name, pair)))
            .collect();
        self.push_control_bounds_to_worker();
    }

    /// Register or update a single control's `[min, max]` bounds.
    pub fn register_control_bounds(&mut self, name: impl Into<String>, min: f32, max: f32) {
        if let Some(pair) = normalize_bounds(min, max) {
            self.control_bounds.insert(name.into(), pair);
            self.push_control_bounds_to_worker();
        }
    }

    /// Read-only view of the registered control `[min, max]` bounds.
    #[must_use]
    pub fn control_bounds(&self) -> &HashMap<String, (f32, f32)> {
        &self.control_bounds
    }

    fn push_control_bounds_to_worker(&mut self) {
        if !matches!(self.state, ScriptHostState::Active { .. }) {
            return;
        }
        let disconnected = match &self.worker {
            WorkerChannel::Running { tx, .. } => tx
                .send(WorkerRequest::SetControlBounds {
                    bounds: self.control_bounds.clone(),
                })
                .is_err(),
            WorkerChannel::Stopped => false,
        };
        if disconnected {
            self.reset_dead_worker();
        }
    }

    /// Arm the script host from a `.chroma` scene directory.
    ///
    /// If `<scene_dir>/script.js` exists, extracts any declared control
    /// `[MIN, MAX]` bounds from `scene.json`, spawns the QuickJS worker thread
    /// (if needed), evaluates the script, and calls `setup()` if defined.
    pub fn set_scene(&mut self, scene_id: String, scene_dir: &Path) {
        let script_path = scene_dir.join("script.js");
        if !script_path.is_file() {
            self.clear_scene();
            return;
        }
        self.control_bounds = read_scene_control_bounds(scene_dir);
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
                        control_bounds: self.control_bounds.clone(),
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
        self.control_bounds.clear();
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
            WorkerRequest::Load {
                source,
                control_bounds,
                reply,
            } => {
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

                let bounds_js = format_control_bounds_js(&control_bounds);
                let init_source = format!(
                    "{SCRIPT_API_PREAMBLE}\n{bounds_js}\n{source}\n;if (typeof setup === 'function') {{ setup(); }}\n"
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
            WorkerRequest::SetControlBounds { bounds } => {
                if let Some((runtime, _)) = active_runtime.as_ref() {
                    let bounds_js = format_control_bounds_js(&bounds);
                    let _ = runtime.execute(&bounds_js);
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

    #[test]
    fn script_host_set_control_clamps_returns_and_emits() {
        let mut host = ScriptHost::new();
        let mut bounds = HashMap::new();
        bounds.insert("gain".into(), (-2.0_f32, 5.0_f32));
        // Inverted pair should be normalized to [10.0, 20.0].
        bounds.insert("inverted".into(), (20.0_f32, 10.0_f32));
        host.set_control_bounds(bounds);

        host.set_inline_script(
            "set-control-test".into(),
            r#"
            function update(dt) {
                const hi = setControl('gain', 99.0);
                setUniform('ret_hi', hi);
                setUniform('inp_hi', inputs.gain);

                const lo = setControl('gain', -50.0);
                setUniform('ret_lo', lo);

                const mid = setControl('gain', 1.5);
                setUniform('ret_mid', mid);
                setUniform('inp_mid', inputs.gain);

                const inv = setControl('inverted', 5.0);
                setUniform('ret_inv', inv);

                const free = setControl('unbounded', 42.5);
                setUniform('ret_free', free);

                const bad = setControl('gain', NaN);
                setUniform('bad_undef', bad === undefined ? 1.0 : 0.0);
            }
            "#
            .into(),
        );
        assert_eq!(host.state_name(), "active");

        let out = host.tick(0.1, 1.0 / 60.0, 1, &AudioUniformSnapshot::default());
        assert!((out.get("ret_hi").copied().unwrap() - 5.0).abs() < 1e-4);
        assert!((out.get("inp_hi").copied().unwrap() - 5.0).abs() < 1e-4);
        assert!((out.get("ret_lo").copied().unwrap() - (-2.0)).abs() < 1e-4);
        assert!((out.get("ret_mid").copied().unwrap() - 1.5).abs() < 1e-4);
        assert!((out.get("inp_mid").copied().unwrap() - 1.5).abs() < 1e-4);
        assert!((out.get("__ctrl_set_gain").copied().unwrap() - 1.5).abs() < 1e-4);
        assert!((out.get("ret_inv").copied().unwrap() - 10.0).abs() < 1e-4);
        assert!((out.get("__ctrl_set_inverted").copied().unwrap() - 10.0).abs() < 1e-4);
        assert!((out.get("ret_free").copied().unwrap() - 42.5).abs() < 1e-4);
        assert!((out.get("__ctrl_set_unbounded").copied().unwrap() - 42.5).abs() < 1e-4);
        assert!((out.get("bad_undef").copied().unwrap() - 1.0).abs() < 1e-4);

        // Live bounds registration updates an already-active script context.
        host.register_control_bounds("unbounded", 0.0, 10.0);
        let out2 = host.tick(0.2, 1.0 / 60.0, 2, &AudioUniformSnapshot::default());
        assert!((out2.get("ret_free").copied().unwrap() - 10.0).abs() < 1e-4);
        assert!((out2.get("__ctrl_set_unbounded").copied().unwrap() - 10.0).abs() < 1e-4);
    }

    #[test]
    fn script_host_randomize_control_is_range_scaled_and_deterministic() {
        let script = r#"
            function update(dt) {
                const a = randomizeControl('scaled');
                const b = randomizeControl('scaled');
                const u = randomizeControl('fallback');
                setUniform('a', a);
                setUniform('b', b);
                setUniform('u', u);
                setUniform('inp_scaled', inputs.scaled);
            }
        "#;

        let run_once = || {
            let mut host = ScriptHost::new();
            host.register_control_bounds("scaled", -10.0, 20.0);
            host.set_inline_script("rand-det".into(), script.into());
            assert_eq!(host.state_name(), "active");
            host.tick(0.1, 1.0 / 60.0, 1, &AudioUniformSnapshot::default())
        };

        let first = run_once();
        let second = run_once();

        // Bit-for-bit determinism across independent host runs.
        assert_eq!(first.get("a"), second.get("a"));
        assert_eq!(first.get("b"), second.get("b"));
        assert_eq!(first.get("u"), second.get("u"));

        let a = first.get("a").copied().unwrap();
        let b = first.get("b").copied().unwrap();
        let u = first.get("u").copied().unwrap();
        assert!(
            (-10.0..=20.0).contains(&a),
            "scaled sample a={a} outside [-10, 20]"
        );
        assert!(
            (-10.0..=20.0).contains(&b),
            "scaled sample b={b} outside [-10, 20]"
        );
        assert!(
            (a - b).abs() > 1e-5,
            "consecutive PRNG draws should advance state"
        );
        assert!(
            (0.0..=1.0).contains(&u),
            "unbounded fallback sample u={u} outside [0, 1]"
        );
        assert!((first.get("inp_scaled").copied().unwrap() - b).abs() < 1e-4);
        assert!((first.get("__ctrl_random_scaled").copied().unwrap() - b).abs() < 1e-4);
        assert!((first.get("__ctrl_random_fallback").copied().unwrap() - u).abs() < 1e-4);
    }

    #[test]
    fn script_host_bpm_counter_and_timer_helpers() {
        let mut host = ScriptHost::new();
        host.set_inline_script(
            "time-helpers".into(),
            r#"
            const bpmExplicit = new BPMCounter(120);
            const bpmImplicit = new BPMCounter();
            const timer = new Timer();
            let step = 0;

            function update(dt) {
                step += 1;
                if (step === 1) {
                    // Explicit updateTime(bpm, dt): 120 BPM * 0.25s = 0.5 beats (no tick yet).
                    bpmExplicit.updateTime(120, 0.25);
                    setUniform('exp_t1', bpmExplicit.time);
                    setUniform('exp_tick1', bpmExplicit.didTick ? 1 : 0);
                    setUniform('exp_bpm1', bpmExplicit.bpm);

                    // Another 0.25s crosses beat 1.0 => didTick = true.
                    bpmExplicit.updateTime(120, 0.25);
                    setUniform('exp_t2', bpmExplicit.time);
                    setUniform('exp_tick2', bpmExplicit.didTick ? 1 : 0);

                    // Reset restores time = 0 and didTick = false.
                    bpmExplicit.reset();
                    setUniform('exp_reset_t', bpmExplicit.time);
                    setUniform('exp_reset_tick', bpmExplicit.didTick ? 1 : 0);

                    // Implicit updateTime(rate) uses current chroma_BPM (120) and tick dt (0.25).
                    // rate = 2.0 => (120/60) * 0.25 * 2.0 = 1.0 beat => didTick = true.
                    bpmImplicit.updateTime(2.0);
                    setUniform('imp_t', bpmImplicit.time);
                    setUniform('imp_tick', bpmImplicit.didTick ? 1 : 0);
                    setUniform('imp_bpm', bpmImplicit.bpm);

                    // Timer explicit (rate, dt) + implicit (rate using tick dt) + reset.
                    timer.updateTime(2.0, 0.5);
                    setUniform('timer_t1', timer.time);
                    timer.updateTime(4.0);
                    setUniform('timer_t2', timer.time);
                    timer.reset();
                    setUniform('timer_reset', timer.time);
                }
            }
            "#
            .into(),
        );
        assert_eq!(host.state_name(), "active");

        let audio = AudioUniformSnapshot {
            bpm: 120.0,
            ..AudioUniformSnapshot::default()
        };
        let out = host.tick(0.25, 0.25, 1, &audio);
        assert_eq!(host.state_name(), "active");
        assert!((out.get("exp_t1").copied().unwrap() - 0.5).abs() < 1e-4);
        assert!((out.get("exp_tick1").copied().unwrap() - 0.0).abs() < 1e-4);
        assert!((out.get("exp_bpm1").copied().unwrap() - 120.0).abs() < 1e-4);
        assert!((out.get("exp_t2").copied().unwrap() - 1.0).abs() < 1e-4);
        assert!((out.get("exp_tick2").copied().unwrap() - 1.0).abs() < 1e-4);
        assert!((out.get("exp_reset_t").copied().unwrap() - 0.0).abs() < 1e-4);
        assert!((out.get("exp_reset_tick").copied().unwrap() - 0.0).abs() < 1e-4);
        assert!((out.get("imp_t").copied().unwrap() - 1.0).abs() < 1e-4);
        assert!((out.get("imp_tick").copied().unwrap() - 1.0).abs() < 1e-4);
        assert!((out.get("imp_bpm").copied().unwrap() - 120.0).abs() < 1e-4);
        assert!((out.get("timer_t1").copied().unwrap() - 1.0).abs() < 1e-4);
        assert!((out.get("timer_t2").copied().unwrap() - 2.0).abs() < 1e-4);
        assert!((out.get("timer_reset").copied().unwrap() - 0.0).abs() < 1e-4);
    }

    #[test]
    fn script_host_vec2_and_vec3_helpers() {
        let mut host = ScriptHost::new();
        host.set_inline_script(
            "vec-helpers".into(),
            r#"
            function setup() {
                const z2 = new Vec2();
                const a2 = new Vec2(3, 4);
                const b2 = Vec2(1, -2);
                const add2 = a2.add(b2);
                const sub2 = a2.sub(b2);
                const mul2 = a2.mul(2);
                const n2 = a2.normalize();
                const zn2 = z2.normalize();
                const l2 = a2.lerp(b2, 0.5);
                const c2 = a2.clone();
                c2.x = 99;

                setUniform('v2_add_x', add2.x);
                setUniform('v2_add_y', add2.y);
                setUniform('v2_sub_x', sub2.x);
                setUniform('v2_sub_y', sub2.y);
                setUniform('v2_mul_x', mul2.x);
                setUniform('v2_mul_y', mul2.y);
                setUniform('v2_len', a2.len());
                setUniform('v2_nx', n2.x);
                setUniform('v2_ny', n2.y);
                setUniform('v2_zn_len', zn2.len());
                setUniform('v2_lx', l2.x);
                setUniform('v2_ly', l2.y);
                setUniform('v2_orig_x', a2.x);

                const z3 = new Vec3();
                const a3 = new Vec3(2, 3, 6);
                const b3 = Vec3(4, 1, -2);
                const add3 = a3.add(b3);
                const sub3 = a3.sub(b3);
                const mul3 = a3.mul(0.5);
                const n3 = a3.normalize();
                const zn3 = z3.normalize();
                const l3 = a3.lerp(b3, 0.25);
                const c3 = a3.clone();
                c3.z = -100;

                setUniform('v3_add_x', add3.x);
                setUniform('v3_add_y', add3.y);
                setUniform('v3_add_z', add3.z);
                setUniform('v3_sub_x', sub3.x);
                setUniform('v3_sub_y', sub3.y);
                setUniform('v3_sub_z', sub3.z);
                setUniform('v3_mul_x', mul3.x);
                setUniform('v3_mul_y', mul3.y);
                setUniform('v3_mul_z', mul3.z);
                setUniform('v3_len', a3.len());
                setUniform('v3_nx', n3.x);
                setUniform('v3_ny', n3.y);
                setUniform('v3_nz', n3.z);
                setUniform('v3_zn_len', zn3.len());
                setUniform('v3_lx', l3.x);
                setUniform('v3_ly', l3.y);
                setUniform('v3_lz', l3.z);
                setUniform('v3_orig_z', a3.z);
            }
            "#
            .into(),
        );
        assert_eq!(host.state_name(), "active");
        let out = host.last_emitted();

        assert!((out.get("v2_add_x").copied().unwrap() - 4.0).abs() < 1e-4);
        assert!((out.get("v2_add_y").copied().unwrap() - 2.0).abs() < 1e-4);
        assert!((out.get("v2_sub_x").copied().unwrap() - 2.0).abs() < 1e-4);
        assert!((out.get("v2_sub_y").copied().unwrap() - 6.0).abs() < 1e-4);
        assert!((out.get("v2_mul_x").copied().unwrap() - 6.0).abs() < 1e-4);
        assert!((out.get("v2_mul_y").copied().unwrap() - 8.0).abs() < 1e-4);
        assert!((out.get("v2_len").copied().unwrap() - 5.0).abs() < 1e-4);
        assert!((out.get("v2_nx").copied().unwrap() - 0.6).abs() < 1e-4);
        assert!((out.get("v2_ny").copied().unwrap() - 0.8).abs() < 1e-4);
        assert!((out.get("v2_zn_len").copied().unwrap() - 0.0).abs() < 1e-4);
        assert!((out.get("v2_lx").copied().unwrap() - 2.0).abs() < 1e-4);
        assert!((out.get("v2_ly").copied().unwrap() - 1.0).abs() < 1e-4);
        assert!((out.get("v2_orig_x").copied().unwrap() - 3.0).abs() < 1e-4);

        assert!((out.get("v3_add_x").copied().unwrap() - 6.0).abs() < 1e-4);
        assert!((out.get("v3_add_y").copied().unwrap() - 4.0).abs() < 1e-4);
        assert!((out.get("v3_add_z").copied().unwrap() - 4.0).abs() < 1e-4);
        assert!((out.get("v3_sub_x").copied().unwrap() - (-2.0)).abs() < 1e-4);
        assert!((out.get("v3_sub_y").copied().unwrap() - 2.0).abs() < 1e-4);
        assert!((out.get("v3_sub_z").copied().unwrap() - 8.0).abs() < 1e-4);
        assert!((out.get("v3_mul_x").copied().unwrap() - 1.0).abs() < 1e-4);
        assert!((out.get("v3_mul_y").copied().unwrap() - 1.5).abs() < 1e-4);
        assert!((out.get("v3_mul_z").copied().unwrap() - 3.0).abs() < 1e-4);
        assert!((out.get("v3_len").copied().unwrap() - 7.0).abs() < 1e-4);
        assert!((out.get("v3_nx").copied().unwrap() - (2.0 / 7.0)).abs() < 1e-4);
        assert!((out.get("v3_ny").copied().unwrap() - (3.0 / 7.0)).abs() < 1e-4);
        assert!((out.get("v3_nz").copied().unwrap() - (6.0 / 7.0)).abs() < 1e-4);
        assert!((out.get("v3_zn_len").copied().unwrap() - 0.0).abs() < 1e-4);
        assert!((out.get("v3_lx").copied().unwrap() - 2.5).abs() < 1e-4);
        assert!((out.get("v3_ly").copied().unwrap() - 2.5).abs() < 1e-4);
        assert!((out.get("v3_lz").copied().unwrap() - 4.0).abs() < 1e-4);
        assert!((out.get("v3_orig_z").copied().unwrap() - 6.0).abs() < 1e-4);
    }
}
