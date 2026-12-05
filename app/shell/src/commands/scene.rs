// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Scene-load IPC handler — Wave 2.1 Lane A.1.
//!
//! The [`load_scene`] handler takes a path to a `.chroma` package,
//! invokes [`chromaticity_scene::loader::load_chroma_dir`] to parse
//! `scene.json`, stores the resulting
//! [`chromaticity_scene::schema::Scene`] + path on
//! [`crate::state::AppState::loaded_scene`], and returns a normalized
//! [`LoadedScenePayload`] the Perform view's Scene Controls header +
//! control-panel surfaces bind against.
//!
//! **Engine-surface posture.** Lane A.1 deliberately does NOT widen
//! the engine [`chromaticity_runtime::Command`] envelope with a
//! `SceneLoad` variant. The runtime command-bus + observability
//! catalog + EV-STATE-REPLAY (row 32) + EV-PRESET-PLAYLIST (row 34) T2
//! corpora are choke-points that a single Lane A.1 PR should not push
//! through. The loaded scene is a shell-side concern until Wave 2.2's
//! render pipeline + control dispatch refactor consumes it through the
//! canonical command bus. The shell side mirrors the
//! [`crate::state::AppState::install_audio_and_scheduler`] / `Mutex<...>`
//! interior-mutability pattern that the audio runtime + scheduler
//! threads already use; the public surface is one Tauri command plus
//! one inner `*_impl(&AppState, ...)` function for unit-test coverage
//! without a Tauri runtime (matching the
//! [`super::control::set_control_impl`] precedent).
//!
//! Errors collapse to `Result<_, String>` so the Tauri serializer
//! carries a human-readable failure across the IPC boundary; the
//! engine-side [`chromaticity_scene::loader::LoadError`] feeds
//! [`std::fmt::Display`] into the wrapper.

use chromaticity_runtime::{Command, CommandBus, ControlId, ControlValue as RuntimeControlValue};
use chromaticity_scene::loader::load_chroma_dir;
use chromaticity_scene::schema::{ControlBound, ControlDecl, ControlValue, Scene};
use chromaticity_ui_bridge::{ControlSchemaPayload, LoadedScenePayload};
use std::path::{Path, PathBuf};
use tauri::State;

use crate::state::{AppState, LoadedSceneRecord};

/// Extract a string-typed `extensions` value for `key`, falling back
/// to an empty string when absent.
///
/// Mirrors the helper of the same name in [`super::library`]: the
/// `.chroma` JSON wire format flattens `TITLE` / `CREDIT` /
/// `DESCRIPTION` into [`Scene::extensions`], so reading them back is
/// a `serde_json::Map<String, serde_json::Value>` lookup.
fn extract_string(extensions: &serde_json::Map<String, serde_json::Value>, key: &str) -> String {
    extensions
        .get(key)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

/// Build a [`LoadedScenePayload`] from a parsed [`Scene`] + the on-
/// disk path. Pure function so tests can pin the field-mapping
/// without a Tauri runtime.
pub(crate) fn build_loaded_scene_payload(scene: &Scene, path: &Path) -> LoadedScenePayload {
    let id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let title = extract_string(&scene.extensions, "TITLE");
    let name = if title.is_empty() { id.clone() } else { title };

    let controls = scene
        .controls
        .iter()
        .cloned()
        .map(ControlSchemaPayload::from)
        .collect::<Vec<_>>();

    LoadedScenePayload {
        id,
        path: path.to_string_lossy().into_owned(),
        name,
        credit: extract_string(&scene.extensions, "CREDIT"),
        description: extract_string(&scene.extensions, "DESCRIPTION"),
        controls,
        schema_version: scene.header.schema_version,
    }
}

/// Load the `.chroma` directory at `path`, store the parsed scene on
/// `app`, and return the payload describing what was loaded.
///
/// Inner implementation invoked by both the Tauri wrapper and unit
/// tests; takes a borrowed [`AppState`] directly.
pub(crate) fn load_scene_impl(
    app: &AppState,
    path: String,
    fade_ms: Option<u32>,
) -> Result<LoadedScenePayload, String> {
    let path_buf = PathBuf::from(&path);

    // Parse the `.chroma` directory. `load_chroma_dir` validates the
    // `.chroma` extension + the `scene.json` entry-point + the JSON
    // shape before returning; any failure surfaces through Display.
    let scene = load_chroma_dir(&path_buf).map_err(|err| err.to_string())?;

    let payload = build_loaded_scene_payload(&scene, &path_buf);

    // Arm the live GPU preview engine if this `.chroma` package ships `main.glsl`.
    {
        let mut gpu_guard = match app.gpu_renderer.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        // A fade keeps the live scene on screen until the new one renders
        // and refuses a scene it cannot arm (ADR-007); without one this is
        // the hard cut it always was.
        match fade_ms.filter(|ms| *ms > 0) {
            Some(ms) => gpu_guard.set_scene_with_fade(
                payload.id.clone(),
                &path_buf,
                (ms.min(MAX_SCENE_FADE_MS) as f32) / 1000.0,
            )?,
            None => gpu_guard.set_scene(payload.id.clone(), &path_buf),
        }
    }

    // Arm the live QuickJS `script.js` host if this `.chroma` package ships `script.js`.
    {
        let mut script_guard = match app.script_host.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        script_guard.set_scene(payload.id.clone(), &path_buf);
    }

    // Clear the previous scene's in-memory preset bank and seed runtime
    // shader controls 0..MAX_SHADER_CONTROLS with this scene's authored
    // `DEFAULT` values (normalized into [0, 1] matching `Perform.svelte`
    // and `capture_scene_filmstrips`), resetting unused slots to 0.5 so
    // stale toggles or sliders from a previous scene never leak in.
    {
        let mut state = match app.state.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        state.clear_all_presets();
        for idx in 0..crate::render::MAX_SHADER_CONTROLS {
            let id = ControlId(idx as u32);
            if let Some(ctl) = scene.controls.get(idx) {
                let (scalar, xy) = normalize_scene_control_default(ctl);
                let _ = app.bus.dispatch_and_commit_into(
                    Command::ControlSet {
                        id,
                        value: RuntimeControlValue(scalar),
                    },
                    &mut state,
                );
                if let Some(vec2) = xy {
                    let _ = app.bus.dispatch_and_commit_into(
                        Command::ControlSet2D { id, value: vec2 },
                        &mut state,
                    );
                }
            } else {
                let _ = app.bus.dispatch_and_commit_into(
                    Command::ControlSet {
                        id,
                        value: RuntimeControlValue(0.5),
                    },
                    &mut state,
                );
            }
        }
    }

    // Store the parsed scene + path on AppState behind the mutex.
    // Mutex poison-recovery follows the workspace pattern: read
    // through `match lock() { Ok(g) => g, Err(p) => p.into_inner() }`
    // rather than panicking on a poisoned mutex.
    let record = LoadedSceneRecord {
        scene,
        path: path_buf,
    };
    match app.loaded_scene.lock() {
        Ok(mut guard) => {
            *guard = Some(record);
        }
        Err(poisoned) => {
            let mut guard = poisoned.into_inner();
            *guard = Some(record);
        }
    }

    Ok(payload)
}

/// Normalize a scene control's authored `DEFAULT` into `[0, 1]` for the
/// GPU shader control uniform slots (`chroma_Ctrl0..7`), returning an
/// optional `[x, y]` pair for `Vec2` (XY pad) controls.
fn normalize_scene_control_default(ctl: &ControlDecl) -> (f32, Option<[f32; 2]>) {
    let min = ctl.min.as_ref().and_then(ControlBound::as_scalar);
    let max = ctl.max.as_ref().and_then(ControlBound::as_scalar);
    let norm_scalar = |raw: f64| -> f32 {
        let v = match (min, max) {
            (Some(lo), Some(hi)) if hi > lo => (raw - lo) / (hi - lo),
            _ => raw,
        };
        if v.is_finite() {
            v.clamp(0.0, 1.0) as f32
        } else {
            0.5
        }
    };
    match &ctl.default {
        ControlValue::Bool(b) => (if *b { 1.0 } else { 0.0 }, None),
        ControlValue::Float(v) => (norm_scalar(*v), None),
        ControlValue::Vec2([x, y]) => {
            let nx = if x.is_finite() {
                x.clamp(0.0, 1.0) as f32
            } else {
                0.5
            };
            let ny = if y.is_finite() {
                y.clamp(0.0, 1.0) as f32
            } else {
                0.5
            };
            (nx, Some([nx, ny]))
        }
        ControlValue::Vec3(rgb) => (norm_scalar(rgb[0]), None),
        ControlValue::Vec4(rgba) => (norm_scalar(rgba[0]), None),
        _ => (0.5, None),
    }
}

/// Read the most recently loaded scene's payload, or `None` if no
/// scene has been loaded since process start.
///
/// Inner implementation invoked by both the Tauri wrapper and unit
/// tests.
fn loaded_scene_impl(app: &AppState) -> Result<Option<LoadedScenePayload>, String> {
    let guard = match app.loaded_scene.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    Ok(guard
        .as_ref()
        .map(|record| build_loaded_scene_payload(&record.scene, &record.path)))
}

/// Load the `.chroma` package at `path` and return its
/// [`LoadedScenePayload`] description.
///
/// Errors when the path is not a `.chroma` directory, when
/// `scene.json` is missing, or when `scene.json` fails to parse.
/// On success the parsed scene is stored on
/// [`crate::state::AppState::loaded_scene`] for subsequent Perform-
/// view binding.
#[tauri::command]
pub fn load_scene(
    app: tauri::AppHandle,
    app_state: State<'_, AppState>,
    path: String,
    fade_ms: Option<u32>,
) -> Result<LoadedScenePayload, String> {
    use tauri::Manager;
    let payload = load_scene_impl(app_state.inner(), path, fade_ms)?;
    if let Ok(dir) = app.path().app_data_dir() {
        crate::commands::preset::hydrate_scene_presets_from_disk(
            app_state.inner(),
            &dir,
            &payload.id,
        );
    }
    Ok(payload)
}

/// Longest scene crossfade `load_scene` accepts (30 s).
pub const MAX_SCENE_FADE_MS: u32 = 30_000;

/// Read the most recently loaded scene's payload, or `null` when
/// the runtime has not loaded a scene yet.
///
/// Used by the Perform view's mount-time hydration so the Scene
/// Controls header survives a route navigation that re-mounts the
/// component after a scene was loaded from the Library view.
#[tauri::command]
pub fn loaded_scene(app_state: State<'_, AppState>) -> Result<Option<LoadedScenePayload>, String> {
    loaded_scene_impl(app_state.inner())
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod tests {
    //! Evidence: EV-INTEGRATION-MATRIX (T1) — Wave 2.1 Lane A.1
    //! scene-load shell handler glue.
    //!
    //! T1 per docs/43 §15.5: pins the SHELL-side
    //! `parse path → load_chroma_dir → store on AppState → build payload`
    //! chain that is otherwise only exercised end-to-end through
    //! Tauri. Mirrors the [`super::control::tests`] precedent.
    //!
    //! Uses the repo-resident `engine/scene/tests/fixtures/scenes/library/demo-kaleido.chroma`
    //! fixture as the load target because the parsed schema is what
    //! the Perform Scene Controls panel binds against, and the fixture
    //! mirrors a representative six-control set (Slider / Slider /
    //! Knob / Toggle / Color / Xy).

    use super::{build_loaded_scene_payload, load_scene_impl, loaded_scene_impl};
    use crate::state::AppState;
    use chromaticity_scene::loader::load_chroma_dir;
    use chromaticity_ui_bridge::{
        ControlDefaultValuePayload, ControlKindPayload, LoadedScenePayload,
    };
    use std::path::Path;

    fn demo_kaleido_path() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../resources/scenes/library/demo-kaleido.chroma")
    }

    #[test]
    fn build_loaded_scene_payload_extracts_metadata_and_controls() {
        let path = demo_kaleido_path();
        let scene = load_chroma_dir(&path).expect("demo-kaleido fixture must load");

        let payload = build_loaded_scene_payload(&scene, &path);

        assert_eq!(payload.id, "demo-kaleido");
        assert_eq!(payload.name, "Demo Kaleido");
        assert_eq!(payload.credit, "chromaticity demo");
        assert!(payload.description.contains("kaleidoscope"));
        assert!(payload.path.ends_with("demo-kaleido.chroma"));
        assert_eq!(payload.schema_version, 1);

        // Demo-kaleido fixture declares 6 controls: segments
        // (Slider), rotation_speed (Slider), warp_amount (Knob),
        // invert (Toggle), tint (Color), focus (Xy).
        assert_eq!(payload.controls.len(), 6);
        let names: Vec<&str> = payload.controls.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "segments",
                "rotation_speed",
                "warp_amount",
                "invert",
                "tint",
                "focus",
            ],
        );

        // Pin the kind mapping against the engine ControlKind set.
        assert_eq!(payload.controls[0].kind, Some(ControlKindPayload::Slider));
        assert_eq!(payload.controls[2].kind, Some(ControlKindPayload::Knob));
        assert_eq!(payload.controls[3].kind, Some(ControlKindPayload::Toggle));
        assert_eq!(payload.controls[4].kind, Some(ControlKindPayload::Color));
        assert_eq!(payload.controls[5].kind, Some(ControlKindPayload::Xy));

        // Pin the default-value mapping: Slider segments defaults to
        // 6.0, Toggle invert defaults to `false`, Color tint defaults
        // to RGBA quadruple.
        assert_eq!(
            payload.controls[0].default,
            ControlDefaultValuePayload::Float(6.0),
        );
        assert_eq!(
            payload.controls[3].default,
            ControlDefaultValuePayload::Bool(false),
        );
        assert_eq!(
            payload.controls[4].default,
            ControlDefaultValuePayload::Vec4([0.62, 0.31, 0.88, 1.0]),
        );
        assert_eq!(
            payload.controls[5].default,
            ControlDefaultValuePayload::Vec2([0.5, 0.5]),
        );

        // Slider min/max round-trip.
        assert_eq!(payload.controls[0].min, Some(2.0));
        assert_eq!(payload.controls[0].max, Some(24.0));
    }

    #[test]
    fn build_loaded_scene_payload_falls_back_to_id_when_title_absent() {
        // Synthesize a Scene without a TITLE extension and confirm
        // `name` falls back to the file-stem id rather than emitting
        // an empty string the UI would render as blank chrome.
        let scene = chromaticity_scene::schema::Scene::default();
        let path = std::path::PathBuf::from("/tmp/no-title.chroma");
        let payload = build_loaded_scene_payload(&scene, &path);
        assert_eq!(payload.id, "no-title");
        assert_eq!(payload.name, "no-title");
        assert_eq!(payload.credit, "");
        assert_eq!(payload.description, "");
        assert!(payload.controls.is_empty());
    }

    #[test]
    fn load_scene_impl_then_loaded_scene_impl_round_trip() {
        let app = AppState::new();

        // Initially no scene loaded.
        assert!(loaded_scene_impl(&app).unwrap().is_none());

        let path = demo_kaleido_path().to_string_lossy().into_owned();
        let loaded: LoadedScenePayload = load_scene_impl(&app, path.clone(), None).unwrap();
        assert_eq!(loaded.id, "demo-kaleido");

        // Read-back via loaded_scene_impl returns the same payload.
        let after = loaded_scene_impl(&app).unwrap().expect("scene loaded");
        assert_eq!(after, loaded);
    }

    #[test]
    fn a_faded_load_keeps_the_live_scene_until_the_fade_and_a_plain_load_cuts() {
        let app = AppState::new();
        let kaleido = demo_kaleido_path().to_string_lossy().into_owned();
        let spectrum = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../resources/scenes/library/demo-spectrum.chroma")
            .to_string_lossy()
            .into_owned();
        load_scene_impl(&app, kaleido.clone(), None).unwrap();
        assert!(!app.gpu_renderer.lock().unwrap().is_fading());
        let faded = load_scene_impl(&app, spectrum, Some(1_500)).unwrap();
        assert_eq!(faded.id, "demo-spectrum");
        {
            let gpu = app.gpu_renderer.lock().unwrap();
            assert!(gpu.is_fading(), "a fade keeps the outgoing scene");
            assert_eq!(gpu.status().scene_id.as_deref(), Some("demo-spectrum"));
        }
        load_scene_impl(&app, kaleido, Some(0)).unwrap();
        assert!(
            !app.gpu_renderer.lock().unwrap().is_fading(),
            "0 ms is a hard cut"
        );
    }

    #[test]
    fn load_scene_impl_rejects_non_chroma_directory() {
        let app = AppState::new();
        // The crate root itself is a directory, but its extension is
        // not `.chroma`; `load_chroma_dir` must reject it.
        let path = env!("CARGO_MANIFEST_DIR").to_string();
        let result = load_scene_impl(&app, path, None);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            err.contains(".chroma") || err.contains("not a directory"),
            "expected .chroma rejection, got: {err}",
        );
    }

    #[test]
    fn load_scene_impl_overwrites_previously_loaded_scene() {
        let app = AppState::new();
        let path = demo_kaleido_path().to_string_lossy().into_owned();
        let _first = load_scene_impl(&app, path.clone(), None).unwrap();
        let second = load_scene_impl(&app, path.clone(), None).unwrap();
        // Same fixture → same payload. The test pins the "store
        // replaces previous record" path rather than a no-op append.
        assert_eq!(second.id, "demo-kaleido");
        let after = loaded_scene_impl(&app).unwrap().expect("scene loaded");
        assert_eq!(after, second);
    }

    #[test]
    fn load_scene_impl_seeds_authored_control_defaults_and_clears_stale_slots() {
        use chromaticity_runtime::ControlId;
        use std::path::PathBuf;

        let app = AppState::new();
        let nebula = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../resources/scenes/library/gm-quantum-ferro-nebula.chroma")
            .to_string_lossy()
            .into_owned();
        load_scene_impl(&app, nebula, None).unwrap();

        {
            let state = app.state.lock().unwrap();
            // index 0: speed DEFAULT 0.35 in [-1.0, 1.0] -> (0.35 - -1.0) / 2.0 = 0.675
            let speed = state.control_value(ControlId(0)).unwrap().0;
            assert!((speed - 0.675).abs() < 1e-4, "expected 0.675, got {speed}");
            // index 4: mirrorAxis DEFAULT false -> 0.0 (not 0.5!)
            assert_eq!(state.control_value(ControlId(4)).unwrap().0, 0.0);
            // index 8: intensity DEFAULT 0.78 -> 0.78 (not 0.5!)
            let intensity = state.control_value(ControlId(8)).unwrap().0;
            assert!(
                (intensity - 0.78).abs() < 1e-4,
                "expected 0.78, got {intensity}"
            );
            // index 9: invertSolar DEFAULT false -> 0.0 (not 0.5!)
            assert_eq!(state.control_value(ControlId(9)).unwrap().0, 0.0);
            // index 11: focus XY DEFAULT [0.5, 0.5]
            assert_eq!(state.xy_control_value(ControlId(11)), Some([0.5, 0.5]));
        }

        // Switching to a scene with fewer controls resets higher slots to 0.5.
        let kaleido = demo_kaleido_path().to_string_lossy().into_owned();
        load_scene_impl(&app, kaleido, None).unwrap();
        let state = app.state.lock().unwrap();
        assert_eq!(state.control_value(ControlId(9)).unwrap().0, 0.5);
    }
}
