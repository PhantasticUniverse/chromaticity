// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Live GPU preview frame and telemetry Tauri commands.

use crate::render::{
    BpmOverrideMode, BpmOverrideState, DEFAULT_MANUAL_BPM, ExternalClockSample, GpuPreviewEngine,
    GpuRenderStatus, resolve_bpm_uniforms_with_clock,
};
use crate::state::AppState;
use chromaticity_audio::AudioUniformSnapshot;
use chromaticity_runtime::clock_sync::ClockSourceKind;
use chromaticity_runtime::{CommandBus, ControlId};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use tauri::State;

/// Default thumbnail width in pixels.
const THUMBNAIL_DEFAULT_WIDTH: u32 = 320;

/// Default thumbnail height in pixels.
const THUMBNAIL_DEFAULT_HEIGHT: u32 = 180;

/// Minimum thumbnail dimension in pixels.
const THUMBNAIL_MIN_DIM: u32 = 32;

/// Maximum thumbnail width in pixels.
const THUMBNAIL_MAX_WIDTH: u32 = 640;

/// Maximum thumbnail height in pixels.
const THUMBNAIL_MAX_HEIGHT: u32 = 360;

/// Fixed timestamp (seconds) for deterministic scene thumbnail capture.
const THUMBNAIL_ELAPSED_SECS: f32 = 2.5;

/// Fixed frame index for deterministic scene thumbnail capture.
const THUMBNAIL_FRAME_INDEX: u64 = 150;

/// Shared offscreen GPU preview engine for library thumbnail rendering so the
/// Metal/wgpu device is initialized once across thumbnail requests.
static THUMBNAIL_ENGINE: OnceLock<Mutex<GpuPreviewEngine>> = OnceLock::new();

/// Install the packaged Tauri `resource_dir` on the shared thumbnail GPU engine
/// so bundled `#include "lygia/..."` and `#include "hg_sdf/..."` scenes render
/// thumbnails cleanly outside a git checkout.
pub fn set_thumbnail_resource_dir(dir: std::path::PathBuf) {
    let mutex = THUMBNAIL_ENGINE.get_or_init(|| Mutex::new(GpuPreviewEngine::new()));
    let mut engine = match mutex.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    engine.set_resource_dir(dir);
}

/// Meta Controls config and CPU reference pass now live in
/// `chromaticity_render::meta_pass`; re-exported for existing callers.
pub use chromaticity_render::{MetaColorConfig, apply_meta_color_pass};

/// Render the currently active `.chroma` scene's `main.glsl` on the GPU at
/// `(width, height)` and return raw RGBA8 pixels as a binary IPC response.
#[tauri::command]
pub fn render_gpu_frame(
    app_state: State<'_, AppState>,
    width: u32,
    height: u32,
    consumer: Option<String>,
) -> Result<tauri::ipc::Response, String> {
    let started = std::time::Instant::now();
    let inputs = gather_frame_inputs(&app_state);
    let (bytes, last_frame_ms) = {
        let (media_seq, media_frame) = crate::commands::media::scene_media_snapshot(&app_state);
        let mut gpu = match app_state.gpu_renderer.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        gpu.sync_media(media_seq, media_frame.as_deref())?;
        match inputs.spectrum_64 {
            Some(bins) => gpu.set_spectrum_64(bins),
            None => gpu.clear_spectrum_64(),
        }
        match inputs.waveform_64 {
            Some(samples) => gpu.set_waveform_64(&samples),
            None => gpu.clear_waveform_64(),
        }
        gpu.set_script_uniforms(inputs.script_uniforms);
        // Meta Controls run on the GPU before the single readback.
        let bytes = gpu.render_frame_with_meta_and_clock(
            width,
            height,
            inputs.elapsed_secs,
            inputs.frame,
            &inputs.audio,
            inputs.controls,
            &inputs.bpm_override,
            inputs.external_clock,
            &inputs.meta,
        )?;
        let last_frame_ms = gpu.status().last_frame_ms;
        (bytes, last_frame_ms)
    };
    app_state.record_gpu_frame_cost(width, height, last_frame_ms);
    crate::frame_stats::record_preview_frame(started, (width, height));
    // The canvas-path stage output window identifies itself; everything
    // else is the in-app preview.
    let meter = if consumer.as_deref() == Some("output") {
        &app_state.output_rate
    } else {
        &app_state.preview_rate
    };
    match meter.lock() {
        Ok(mut m) => m.record(std::time::Instant::now()),
        Err(p) => p.into_inner().record(std::time::Instant::now()),
    }
    Ok(tauri::ipc::Response::new(bytes))
}

/// Everything one rendered frame depends on besides the scene itself.
#[derive(Debug, Clone)]
pub(crate) struct FrameInputs {
    pub elapsed_secs: f32,
    pub frame: u64,
    pub audio: AudioUniformSnapshot,
    pub spectrum_64: Option<[f32; 64]>,
    pub waveform_64: Option<[f32; 64]>,
    pub controls: crate::render::ShaderControls,
    pub script_uniforms: crate::render::ScriptUniformTable,
    pub meta: MetaColorConfig,
    pub bpm_override: crate::render::BpmOverrideState,
    pub external_clock: Option<ExternalClockSample>,
}

/// Snapshot the active external MIDI Clock tempo & beat phase from
/// [`AppState::clock_sync`] at `now_ms`, returning `Some` only when
/// `ClockSyncCoordinator` is actively locked to `MidiClock` with a positive BPM.
pub(crate) fn resolve_external_clock_sample(
    app_state: &AppState,
    now_ms: u64,
) -> Option<ExternalClockSample> {
    let coord = match app_state.clock_sync.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let resolved = coord.resolve(now_ms);
    if resolved.source == ClockSourceKind::MidiClock
        && resolved.bpm.is_finite()
        && resolved.bpm > 0.0
    {
        Some(ExternalClockSample {
            bpm: resolved.bpm,
            beat_phase: resolved.beat_phase,
        })
    } else {
        None
    }
}

/// Gather the inputs for the next frame: controls (with XY packing), Meta
/// Controls, audio, BPM override, active MIDI Clock sample, and one `script.js`
/// tick whose control writes are committed back to canonical state. Shared by
/// the webview preview (`render_gpu_frame`), the native stage output, and the
/// Mix program thread so they never diverge.
pub(crate) fn gather_frame_inputs(app_state: &AppState) -> FrameInputs {
    let elapsed = app_state.started_at.elapsed();
    let elapsed_secs = elapsed.as_secs_f32();
    let now_ms = elapsed.as_millis().min(u128::from(u64::MAX)) as u64;
    let bpm_override = app_state.current_bpm_override();
    let external_clock = resolve_external_clock_sample(app_state, now_ms);
    let (frame, audio, mut controls, meta_cfg) = {
        let state_guard = match app_state.state.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let frame = state_guard.frame();
        let audio = state_guard
            .latest_audio_snapshot()
            .copied()
            .unwrap_or_else(AudioUniformSnapshot::default);
        let mut controls = [0.5_f32; crate::render::MAX_SHADER_CONTROLS];
        for (i, slot) in controls.iter_mut().enumerate() {
            if let Some(val) = state_guard.control_value(ControlId(i as u32)) {
                *slot = val.0;
            }
        }
        // Pack 2D XY pad controls (legacy index 5 -> slots 5..6, flagship index 11 -> slots 11..12).
        if let Some([x, y]) = state_guard.xy_control_value(ControlId(5)) {
            controls[5] = x;
            controls[6] = y;
        }
        if let Some([x, y]) = state_guard.xy_control_value(ControlId(11)) {
            controls[11] = x;
            controls[12] = y;
        }
        let mut meta_cfg = MetaColorConfig::default();
        if let Some(v) = state_guard.control_value(ControlId(1000)) {
            meta_cfg.invert = v.0 >= 0.5;
        }
        if let Some(v) = state_guard.control_value(ControlId(1001)) {
            meta_cfg.brightness = v.0.clamp(-1.0, 1.0);
        }
        if let Some(v) = state_guard.control_value(ControlId(1002)) {
            meta_cfg.gamma = if v.0 > 0.05 { v.0 } else { 1.0 };
        }
        if let Some(v) = state_guard.control_value(ControlId(1003)) {
            meta_cfg.contrast = v.0.clamp(0.0, 3.0);
        }
        if let Some(v) = state_guard.control_value(ControlId(1004)) {
            meta_cfg.hue_offset = v.0;
        }
        if let Some(v) = state_guard.control_value(ControlId(1005)) {
            meta_cfg.saturation = v.0.clamp(0.0, 2.5);
        }
        if let Some(v) = state_guard.control_value(ControlId(1010)) {
            meta_cfg.vert_mirror = v.0 >= 0.5;
        }
        if let Some(v) = state_guard.control_value(ControlId(1011)) {
            meta_cfg.hor_mirror = v.0 >= 0.5;
        }
        if let Some(v) = state_guard.control_value(ControlId(1040)) {
            meta_cfg.limit_colors = v.0 >= 0.5;
        }
        (frame, audio, controls, meta_cfg)
    };

    let resolved_bpm =
        resolve_bpm_uniforms_with_clock(elapsed_secs, audio.bpm, &bpm_override, external_clock);
    let mut script_audio = audio;
    script_audio.bpm = resolved_bpm.bpm;

    // Tick the QuickJS `script.js` host if active, apply any `randomizeControl`
    // / `defaultControl` requests back to canonical state, fold emitted
    // `ctrl_0..ctrl_31` reactive overrides into this frame's uniform controls,
    // and pack arbitrary named `setUniform('name', value)` floats into the
    // 16-slot `chroma_ScriptUniform0..3` table.
    let (emitted, script_uniforms) = {
        let mut script_guard = match app_state.script_host.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let emitted = script_guard.tick_at(elapsed_secs, frame, &script_audio);
        let script_uniforms = crate::render::pack_script_uniforms(script_guard.last_emitted());
        (emitted, script_uniforms)
    };
    for (i, slot) in controls.iter_mut().enumerate() {
        let key = format!("ctrl_{i}");
        if let Some(&val) = emitted.get(&key) {
            *slot = val;
        }
    }
    if emitted.keys().any(|k| {
        k.starts_with("__ctrl_set_")
            || k.starts_with("__ctrl_random_")
            || k.starts_with("__ctrl_default_")
    }) {
        let control_map: Vec<(usize, String, f32)> = app_state
            .loaded_scene
            .lock()
            .ok()
            .and_then(|g| {
                g.as_ref().map(|rec| {
                    rec.scene
                        .controls
                        .iter()
                        .enumerate()
                        .map(|(idx, c)| {
                            let def = match &c.default {
                                chromaticity_scene::schema::ControlValue::Float(v) => *v as f32,
                                chromaticity_scene::schema::ControlValue::Bool(b) => {
                                    if *b {
                                        1.0
                                    } else {
                                        0.0
                                    }
                                }
                                _ => 0.5,
                            };
                            (idx, c.name.clone(), def)
                        })
                        .collect()
                })
            })
            .unwrap_or_default();
        if !control_map.is_empty() {
            if let Ok(mut state_guard) = app_state.state.lock() {
                for (idx, name, default_val) in control_map {
                    let next = if let Some(&set_val) = emitted.get(&format!("__ctrl_set_{name}")) {
                        Some(set_val)
                    } else if let Some(&rnd) = emitted.get(&format!("__ctrl_random_{name}")) {
                        Some(rnd)
                    } else if emitted.contains_key(&format!("__ctrl_default_{name}")) {
                        Some(default_val)
                    } else {
                        None
                    };
                    if let Some(val) = next {
                        let _ = app_state.bus.dispatch_and_commit_into(
                            chromaticity_runtime::Command::ControlSet {
                                id: ControlId(idx as u32),
                                value: chromaticity_runtime::ControlValue(val),
                            },
                            &mut state_guard,
                        );
                        if idx < controls.len() {
                            controls[idx] = val;
                        }
                    }
                }
            }
        }
    }

    let spectrum_64 = app_state.latest_spectrum_64();
    let waveform_64 = app_state.latest_waveform_64();
    FrameInputs {
        elapsed_secs,
        frame,
        audio,
        spectrum_64,
        waveform_64,
        controls,
        script_uniforms,
        meta: meta_cfg,
        bpm_override,
        external_clock,
    }
}

/// Inner implementation for [`set_bpm_override`], unit-testable without a Tauri runtime.
pub fn set_bpm_override_impl(
    app: &AppState,
    mode: &str,
    bpm: Option<f32>,
    phase_offset_beats: Option<f32>,
    resync_epoch_ms: Option<u64>,
    resync_now: Option<bool>,
) -> Result<BpmOverrideState, String> {
    let prev = app.current_bpm_override();
    let parsed_mode = match mode.trim().to_ascii_lowercase().as_str() {
        "auto" => BpmOverrideMode::Auto,
        "manual" => {
            let fallback = match prev.mode {
                BpmOverrideMode::Manual { bpm: prev_bpm } => prev_bpm,
                _ => DEFAULT_MANUAL_BPM,
            };
            BpmOverrideMode::Manual {
                bpm: bpm.unwrap_or(fallback),
            }
        }
        "off" => BpmOverrideMode::Off,
        other => {
            return Err(format!(
                "unsupported BPM override mode {other:?}; expected \"auto\", \"manual\", or \"off\""
            ));
        }
    };

    let next_phase = phase_offset_beats.unwrap_or(prev.phase_offset_beats);
    let next_resync_epoch_ms = if resync_now.unwrap_or(false) {
        app.started_at
            .elapsed()
            .as_millis()
            .min(u128::from(u64::MAX)) as u64
    } else if let Some(epoch_ms) = resync_epoch_ms {
        epoch_ms
    } else {
        prev.resync_epoch_ms
    };

    let next = BpmOverrideState {
        mode: parsed_mode,
        phase_offset_beats: next_phase,
        resync_epoch_ms: next_resync_epoch_ms,
    };
    Ok(app.store_bpm_override(next))
}

/// Inner implementation for [`get_bpm_override`], unit-testable without a Tauri runtime.
pub fn get_bpm_override_impl(app: &AppState) -> Result<BpmOverrideState, String> {
    Ok(app.current_bpm_override())
}

/// Update the live BPM synchronization mode (`"auto"` | `"manual"` | `"off"`),
/// optional manual tempo, beatmatch phase scrub (`phase_offset_beats`), and
/// beat-0 resync anchor (`resync_epoch_ms` or `resync_now: true`).
#[tauri::command]
pub fn set_bpm_override(
    app_state: State<'_, AppState>,
    mode: String,
    bpm: Option<f32>,
    phase_offset_beats: Option<f32>,
    resync_epoch_ms: Option<u64>,
    resync_now: Option<bool>,
) -> Result<BpmOverrideState, String> {
    set_bpm_override_impl(
        app_state.inner(),
        &mode,
        bpm,
        phase_offset_beats,
        resync_epoch_ms,
        resync_now,
    )
}

/// Return the currently active live BPM override and beatmatch phase-scrub state.
#[tauri::command]
pub fn get_bpm_override(app_state: State<'_, AppState>) -> Result<BpmOverrideState, String> {
    get_bpm_override_impl(app_state.inner())
}

/// Return the current GPU preview engine status (state, active scene id,
/// frames rendered, last frame time in ms, and error if any).
#[tauri::command]
pub fn gpu_render_status(app_state: State<'_, AppState>) -> Result<GpuRenderStatus, String> {
    let mut status = {
        let gpu = match app_state.gpu_renderer.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        gpu.status()
    };
    let now = std::time::Instant::now();
    let rate = |m: &std::sync::Mutex<crate::frame_stats::RateMeter>| match m.lock() {
        Ok(mut g) => g.per_second(now),
        Err(p) => p.into_inner().per_second(now),
    };
    status.preview_fps = rate(&app_state.preview_rate);
    status.output_fps = rate(&app_state.output_rate);
    Ok(status)
}

/// Compile and arm an in-memory GLSL 4.50 fragment shader from the Author
/// editor, running an immediate 16×16 `naga` + `wgpu` validation pass so
/// compile diagnostics surface synchronously while live preview updates.
#[tauri::command]
pub fn compile_and_preview_shader(
    app_state: State<'_, AppState>,
    scene_id: String,
    fragment_glsl: String,
) -> Result<GpuRenderStatus, String> {
    let mut gpu = match app_state.gpu_renderer.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    gpu.set_inline_shader(scene_id, fragment_glsl);
    let _ = gpu.render_frame(
        16,
        16,
        0.0,
        0,
        &AudioUniformSnapshot::default(),
        [0.5; crate::render::MAX_SHADER_CONTROLS],
    )?;
    Ok(gpu.status())
}

/// Pure GPU thumbnail renderer for a `.chroma` scene directory.
///
/// Reads `<scene_path>/main.glsl`, clamps `(width, height)` to
/// `32..=640` × `32..=360`, and renders a single RGBA8 frame at
/// `elapsed_secs = 2.5` with a representative musical preview audio snapshot.
pub fn render_scene_thumbnail_impl(
    scene_path: &Path,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, String> {
    let shader_path = scene_path.join("main.glsl");
    if !shader_path.is_file() {
        return Err(format!("scene shader not found: {}", shader_path.display()));
    }

    let w = width.clamp(THUMBNAIL_MIN_DIM, THUMBNAIL_MAX_WIDTH);
    let h = height.clamp(THUMBNAIL_MIN_DIM, THUMBNAIL_MAX_HEIGHT);
    let scene_id = scene_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("thumbnail-scene")
        .to_string();

    let preview_audio = AudioUniformSnapshot {
        bpm: 128.0,
        rms: 0.45,
        peak: 0.72,
        fft_bands: [0.6, 0.5, 0.4, 0.35, 0.3, 0.25, 0.2, 0.15],
        ..AudioUniformSnapshot::default()
    };

    let mutex = THUMBNAIL_ENGINE.get_or_init(|| Mutex::new(GpuPreviewEngine::new()));
    let mut engine = match mutex.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    engine.set_scene(scene_id, scene_path);
    engine.render_frame(
        w,
        h,
        THUMBNAIL_ELAPSED_SECS,
        THUMBNAIL_FRAME_INDEX,
        &preview_audio,
        [0.5; crate::render::MAX_SHADER_CONTROLS],
    )
}

/// Render a live GPU RGBA8 thumbnail for a `.chroma` scene package at
/// `(width, height)` (default `320×180`, clamped to `32..=640` × `32..=360`).
#[tauri::command]
pub fn render_scene_thumbnail(
    scene_path: String,
    width: Option<u32>,
    height: Option<u32>,
) -> Result<tauri::ipc::Response, String> {
    let w = width.unwrap_or(THUMBNAIL_DEFAULT_WIDTH);
    let h = height.unwrap_or(THUMBNAIL_DEFAULT_HEIGHT);
    let bytes = render_scene_thumbnail_impl(Path::new(&scene_path), w, h)?;
    Ok(tauri::ipc::Response::new(bytes))
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod tests {
    //! Evidence: EV-RENDER-CONFORMANCE (T1) — verifies `FrameInputs` carries
    //! live 64-band `spectrum_64` and packed `script_uniforms` across all
    //! render paths, plus BPM override and MIDI Clock routing.

    use super::*;

    #[test]
    fn render_scene_thumbnail_impl_renders_non_black_rgba_frame_from_local_scene() {
        let scenes_root = std::env::var_os("CHROMATICITY_LOCAL_SCENES_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("..")
                    .join("..")
                    .join(".local")
                    .join("scenes")
            });
        if !scenes_root.is_dir() {
            return;
        }
        let mut candidates: Vec<_> = std::fs::read_dir(&scenes_root)
            .expect("read .local/scenes")
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.extension().and_then(|s| s.to_str()) == Some("chroma")
                    && p.join("main.glsl").is_file()
            })
            .collect();
        candidates.sort();
        let Some(scene_dir) = candidates.first() else {
            return;
        };

        let bytes = render_scene_thumbnail_impl(scene_dir, 160, 90)
            .expect("thumbnail render should succeed on Metal/wgpu");
        assert_eq!(bytes.len(), 160 * 90 * 4);
        assert!(
            bytes
                .chunks_exact(4)
                .any(|px| px[0] > 0 || px[1] > 0 || px[2] > 0),
            "rendered thumbnail for {} should not be all-black",
            scene_dir.display()
        );
    }

    #[test]
    fn render_scene_thumbnail_impl_rejects_missing_shader() {
        let missing = std::env::temp_dir().join("chromaticity-nonexistent-scene-thumb.chroma");
        let err = render_scene_thumbnail_impl(&missing, 160, 90)
            .expect_err("missing main.glsl should return Err");
        assert!(err.contains("scene shader not found"));
    }

    #[test]
    fn bpm_override_ipc_transitions_auto_manual_off_and_phase_scrub() {
        let app = AppState::new();
        let initial = get_bpm_override_impl(&app).expect("initial bpm override");
        assert_eq!(initial, BpmOverrideState::default());
        assert_eq!(initial.mode, BpmOverrideMode::Auto);

        // Lock manual 130 BPM with +0.125 beat phase scrub and explicit resync epoch.
        let manual =
            set_bpm_override_impl(&app, "manual", Some(130.0), Some(0.125), Some(1500), None)
                .expect("manual bpm override");
        assert_eq!(manual.mode, BpmOverrideMode::Manual { bpm: 130.0 });
        assert_eq!(manual.phase_offset_beats, 0.125);
        assert_eq!(manual.resync_epoch_ms, 1500);
        assert_eq!(
            get_bpm_override_impl(&app).expect("read back manual"),
            manual
        );

        // Clamp out-of-range manual BPM (e.g. 999.0 -> 300.0) and test resync_now.
        let clamped = set_bpm_override_impl(&app, "manual", Some(999.0), None, None, Some(true))
            .expect("clamped manual");
        assert_eq!(clamped.mode, BpmOverrideMode::Manual { bpm: 300.0 });
        assert_eq!(clamped.phase_offset_beats, 0.125);

        // Disable BPM sync.
        let off = set_bpm_override_impl(&app, "off", None, Some(0.0), None, None).expect("off");
        assert_eq!(off.mode, BpmOverrideMode::Off);
        assert_eq!(off.phase_offset_beats, 0.0);

        // Return to Auto with negative phase scrub.
        let auto =
            set_bpm_override_impl(&app, "AUTO", None, Some(-0.25), Some(0), None).expect("auto");
        assert_eq!(auto.mode, BpmOverrideMode::Auto);
        assert_eq!(auto.phase_offset_beats, -0.25);
        assert_eq!(auto.resync_epoch_ms, 0);

        // Reject unknown mode.
        let err = set_bpm_override_impl(&app, "turbo", None, None, None, None)
            .expect_err("unknown mode should fail");
        assert!(err.contains("unsupported BPM override mode"));
    }

    #[test]
    fn meta_color_pass_transforms_invert_mirror_and_brightness() {
        let mut pixels = vec![
            40, 80, 120, 255, // (0, 0)
            200, 100, 50, 255, // (1, 0)
        ];
        let cfg = MetaColorConfig {
            invert: true,
            hor_mirror: true,
            ..Default::default()
        };
        apply_meta_color_pass(&mut pixels, 2, 1, &cfg);
        // Horizontal mirror copies left pixel (40,80,120) to right, then invert maps it to (215,175,135).
        assert_eq!(&pixels[0..4], &[215, 175, 135, 255]);
        assert_eq!(&pixels[4..8], &[215, 175, 135, 255]);
    }

    #[test]
    fn midi_clock_0xf8_drives_shader_bpm_in_auto_while_manual_and_off_take_precedence() {
        use crate::commands::midi::route_midi_clock_to_coordinator;
        use crate::render::{
            MAX_SHADER_CONTROLS, build_standard_uniforms_with_clock,
            resolve_bpm_uniforms_with_clock,
        };
        use chromaticity_midi_adapter::MidiMessage;
        use chromaticity_render::UniformValue;

        let app = AppState::new();
        // Feed a steady 128 BPM 24-PPQN MIDI Clock stream (0xFA Start + 36x 0xF8).
        // 128 BPM -> 60_000_000 / (128 * 24) = 19_531.25 us per pulse.
        // 36 pulses = 1.5 beats -> beat_phase = 12 / 24 = 0.5.
        assert!(route_midi_clock_to_coordinator(
            &app,
            &MidiMessage::Start,
            0
        ));
        let mut t_us = 0_u64;
        for _ in 0..36 {
            assert!(route_midi_clock_to_coordinator(
                &app,
                &MidiMessage::MidiClock,
                t_us
            ));
            t_us += 19_531;
        }
        let now_ms = t_us / 1_000;
        let ext = super::resolve_external_clock_sample(&app, now_ms)
            .expect("locked MIDI clock must produce an ExternalClockSample");
        assert!(
            (ext.bpm - 128.0).abs() < 0.5,
            "expected ~128 BPM from 0xF8 stream, got {}",
            ext.bpm
        );
        assert!(
            (ext.beat_phase - 0.5).abs() < 1e-4,
            "expected beat_phase 0.5 after 36 pulses, got {}",
            ext.beat_phase
        );

        let audio = AudioUniformSnapshot {
            bpm: 95.0,
            ..AudioUniformSnapshot::default()
        };

        // 1. Auto mode: MIDI Clock BPM and beat phase override audio BPM in shader uniforms.
        let auto = get_bpm_override_impl(&app).unwrap();
        assert_eq!(auto.mode, BpmOverrideMode::Auto);
        let uniforms_auto = build_standard_uniforms_with_clock(
            (64, 64),
            1.0,
            60,
            &audio,
            [0.5; MAX_SHADER_CONTROLS],
            &auto,
            Some(ext),
        );
        let chroma_bpm_auto = uniforms_auto
            .iter()
            .find(|u| u.name == "chroma_BPM")
            .expect("chroma_BPM uniform");
        match chroma_bpm_auto.value {
            UniformValue::Vec4([bpm, beat_time, _on_beat, _bpm_sin]) => {
                assert!(
                    (bpm - ext.bpm).abs() < 1e-4,
                    "Auto mode must feed MIDI Clock BPM {}, got {bpm}",
                    ext.bpm
                );
                assert!(
                    (beat_time.rem_euclid(1.0) - ext.beat_phase).abs() < 1e-4,
                    "Auto mode must feed MIDI Clock beat_phase {}, got {}",
                    ext.beat_phase,
                    beat_time.rem_euclid(1.0)
                );
            }
            ref other => panic!("expected Vec4 for chroma_BPM, got {other:?}"),
        }

        // 2. Manual mode: takes precedence over MIDI Clock.
        let manual =
            set_bpm_override_impl(&app, "manual", Some(140.0), Some(0.0), Some(0), None).unwrap();
        let resolved_manual = resolve_bpm_uniforms_with_clock(1.0, audio.bpm, &manual, Some(ext));
        assert!(
            (resolved_manual.bpm - 140.0).abs() < 1e-4,
            "Manual override must win over MIDI Clock, got {}",
            resolved_manual.bpm
        );

        // 3. Off mode: takes precedence over MIDI Clock and zeroes BPM uniforms.
        let off = set_bpm_override_impl(&app, "off", None, Some(0.0), Some(0), None).unwrap();
        let resolved_off = resolve_bpm_uniforms_with_clock(1.0, audio.bpm, &off, Some(ext));
        assert_eq!(resolved_off.bpm, 0.0);
        assert_eq!(resolved_off.beat_time, 0.0);
        assert_eq!(resolved_off.on_beat, 0.0);
        assert_eq!(resolved_off.bpm_sin, 0.0);
    }

    #[test]
    fn gather_frame_inputs_carries_script_uniforms_and_live_spectrum_64() {
        let app = AppState::new();

        // Unbootstrapped shell has no live 64-band spectrum or waveform yet.
        let initial = gather_frame_inputs(&app);
        assert!(initial.spectrum_64.is_none());
        assert!(initial.waveform_64.is_none());
        assert!(initial.script_uniforms.names.is_empty());

        // Install an inline script.js emitting both a ctrl override and a custom uniform.
        {
            let mut host = app.script_host.lock().unwrap();
            host.set_inline_script(
                "frame-inputs-test".into(),
                r#"
                function update(dt) {
                    setUniform('ctrl_0', 0.75);
                    setUniform('custom_pulse', 0.625);
                }
                "#
                .into(),
            );
        }

        // Install a live 64-band spectrum handle with a distinctive bin pattern.
        let mut live_bins = [0.0_f32; 64];
        live_bins[12] = 0.9;
        live_bins[48] = 0.4;
        let handle = std::sync::Arc::new(Mutex::new(Some(live_bins)));
        app.install_audio_spectrum_64_handle(Some(handle));

        let mut live_wave = [0.0_f32; 64];
        live_wave[8] = 0.75;
        live_wave[40] = -0.5;
        let wave_handle = std::sync::Arc::new(Mutex::new(Some(live_wave)));
        app.install_audio_waveform_64_handle(Some(wave_handle));

        let inputs = gather_frame_inputs(&app);
        assert_eq!(inputs.spectrum_64, Some(live_bins));
        assert_eq!(inputs.waveform_64, Some(live_wave));
        assert_eq!(
            inputs.script_uniforms.names,
            vec!["custom_pulse".to_string()]
        );
        assert!((inputs.script_uniforms.values[0] - 0.625).abs() < 1e-4);
        assert!((inputs.controls[0] - 0.75).abs() < 1e-4);

        // Clearing the spectrum and waveform handles returns to None.
        app.install_audio_spectrum_64_handle(None);
        app.install_audio_waveform_64_handle(None);
        let cleared = gather_frame_inputs(&app);
        assert!(cleared.spectrum_64.is_none());
        assert!(cleared.waveform_64.is_none());
    }
}
