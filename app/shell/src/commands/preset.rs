// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Preset recall IPC handlers — Phase-1 D4.
//!
//! Mirrors the D2 control and D3 Snap round-trip patterns: the mutator
//! ([`recall_preset`]) wraps the raw `u32` into a
//! [`chromaticity_runtime::PresetId`], dispatches a
//! [`chromaticity_runtime::Command::PresetRecall`] through the bus held
//! in [`crate::state::AppState`], drains older queued commands, and
//! applies its own committed event to canonical state via
//! [`chromaticity_runtime::CommandBus::dispatch_and_commit_into`]. The reader
//! ([`active_preset`]) projects the resulting state back across the IPC
//! boundary as `Option<u32>`.
//!
//! Errors collapse to `Result<_, String>` so the Tauri serializer
//! carries a human-readable failure across the IPC boundary;
//! [`chromaticity_runtime::CommandBusError`] feeds [`std::fmt::Display`]
//! into the wrapper.
//!
//! Each Tauri-facing handler is a thin wrapper over an inner
//! `*_impl(&AppState, ...)` function so the round-trip glue is unit
//! testable without a Tauri runtime.

use chromaticity_runtime::{Command, CommandBus, ControlId, ControlValue, PresetId};
use chromaticity_ui_bridge::SavedPresetSlot;
use std::collections::BTreeMap;
use std::path::Path;
use tauri::{Manager, State};

use crate::state::AppState;

const PRESETS_FILENAME: &str = "presets.json";
const MAX_PERSISTED_CONTROL_ID: u32 = 64;
/// Neutral shader default (`0.5`) matching `commands::render::render_gpu_frame`
/// so startup preset hydration never clobbers unset controls to `0.0`.
const NEUTRAL_STARTUP_CONTROL_DEFAULT: f32 = 0.5;

/// Maximum UTF-8 character length of a user-assigned preset name.
const MAX_PRESET_NAME_CHARS: usize = 64;

fn normalize_preset_name(name: Option<String>) -> Option<String> {
    let raw = name?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(MAX_PRESET_NAME_CHARS).collect())
}

#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
struct PresetSnapshotDisk {
    #[serde(default)]
    scalars: BTreeMap<u32, f32>,
    #[serde(default)]
    xy: BTreeMap<u32, [f32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
}

type PresetBankDisk = BTreeMap<u32, PresetSnapshotDisk>;

/// Versioned preset persistence container supporting both legacy global
/// presets (`global`) and scene-scoped preset banks (`scenes[scene_id]`).
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
struct PresetStoreV2 {
    version: u32,
    #[serde(default)]
    global: PresetBankDisk,
    #[serde(default)]
    scenes: BTreeMap<String, PresetBankDisk>,
}

fn load_preset_store(path: &Path) -> PresetStoreV2 {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return PresetStoreV2 {
            version: 2,
            ..Default::default()
        };
    };
    if let Ok(v2) = serde_json::from_str::<PresetStoreV2>(&raw) {
        if v2.version >= 2 {
            return v2;
        }
    }
    let global = serde_json::from_str::<PresetBankDisk>(&raw).unwrap_or_default();
    PresetStoreV2 {
        version: 2,
        global,
        scenes: BTreeMap::new(),
    }
}

fn active_scene_key(app: &AppState) -> Option<String> {
    let guard = match app.loaded_scene.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    guard.as_ref().and_then(|rec| {
        rec.path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    })
}

fn write_preset_store(data_dir: &Path, store: &PresetStoreV2) {
    let path = data_dir.join(PRESETS_FILENAME);
    if let Err(err) = std::fs::create_dir_all(data_dir) {
        eprintln!("[chromaticity][preset] create_dir_all failed: {err}");
        return;
    }
    if let Ok(json) = serde_json::to_string_pretty(store) {
        let tmp = data_dir.join(format!(".{PRESETS_FILENAME}.{}.tmp", std::process::id()));
        if std::fs::write(&tmp, json.as_bytes()).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

#[cfg(test)]
fn persist_preset_snapshot(app: &AppState, data_dir: &Path, id: u32) {
    persist_preset_snapshot_with_name(app, data_dir, id, None);
}

fn persist_preset_snapshot_with_name(
    app: &AppState,
    data_dir: &Path,
    id: u32,
    name_override: Option<Option<String>>,
) {
    let (scalars, xy) = {
        let state = match app.state.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let mut scalars = BTreeMap::new();
        let mut xy = BTreeMap::new();
        for cid in 0..MAX_PERSISTED_CONTROL_ID {
            if let Some(val) = state.control_value(ControlId(cid)) {
                scalars.insert(cid, val.0);
            }
            if let Some(pair) = state.xy_control_value(ControlId(cid)) {
                xy.insert(cid, pair);
            }
        }
        (scalars, xy)
    };

    let path = data_dir.join(PRESETS_FILENAME);
    let mut store = load_preset_store(&path);
    let bank = if let Some(scene_key) = active_scene_key(app) {
        store.scenes.entry(scene_key).or_default()
    } else {
        &mut store.global
    };
    let resolved_name = match name_override {
        Some(explicit) => normalize_preset_name(explicit),
        None => bank.get(&id).and_then(|existing| existing.name.clone()),
    };
    bank.insert(
        id,
        PresetSnapshotDisk {
            scalars,
            xy,
            name: resolved_name.clone(),
        },
    );
    write_preset_store(data_dir, &store);

    let mut names = match app.preset_names.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    if let Some(label) = resolved_name {
        names.insert(id, label);
    } else {
        names.remove(&id);
    }
}

fn hydrate_bank_into_state(app: &AppState, bank: PresetBankDisk) {
    if bank.is_empty() {
        return;
    }
    {
        let mut names = match app.preset_names.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        for (&preset_id, snap) in &bank {
            if let Some(label) = normalize_preset_name(snap.name.clone()) {
                names.insert(preset_id, label);
            }
        }
    }
    let mut state = match app.state.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let mut prior_scalars: Vec<(u32, f32)> = Vec::new();
    let mut prior_xy: Vec<(u32, [f32; 2])> = Vec::new();
    for cid in 0..MAX_PERSISTED_CONTROL_ID {
        if let Some(val) = state.control_value(ControlId(cid)) {
            prior_scalars.push((cid, val.0));
        }
        if let Some(pair) = state.xy_control_value(ControlId(cid)) {
            prior_xy.push((cid, pair));
        }
    }
    for (preset_id, snap) in bank {
        // Reset controls before applying each preset snapshot so previous presets
        // do not bleed values into subsequent slots.
        for cid in 0..MAX_PERSISTED_CONTROL_ID {
            if state.control_value(ControlId(cid)).is_some() && !snap.scalars.contains_key(&cid) {
                let _ = app.bus.dispatch_and_commit_into(
                    Command::ControlSet {
                        id: ControlId(cid),
                        value: ControlValue(0.0),
                    },
                    &mut state,
                );
            }
            if state.xy_control_value(ControlId(cid)).is_some() && !snap.xy.contains_key(&cid) {
                let _ = app.bus.dispatch_and_commit_into(
                    Command::ControlSet2D {
                        id: ControlId(cid),
                        value: [0.0, 0.0],
                    },
                    &mut state,
                );
            }
        }
        for (cid, val) in snap.scalars {
            let _ = app.bus.dispatch_and_commit_into(
                Command::ControlSet {
                    id: ControlId(cid),
                    value: ControlValue(val),
                },
                &mut state,
            );
        }
        for (cid, pair) in snap.xy {
            let _ = app.bus.dispatch_and_commit_into(
                Command::ControlSet2D {
                    id: ControlId(cid),
                    value: pair,
                },
                &mut state,
            );
        }
        let _ = app.bus.dispatch_and_commit_into(
            Command::PresetSave {
                id: PresetId(preset_id),
            },
            &mut state,
        );
    }
    // Reset live controls after hydrating presets so the last preset in
    // `presets.json` never leaks onto fresh startup state, while preserving
    // the neutral `0.5` shader default (`[0.5, 0.5]` for XY) on fresh startup.
    if prior_scalars.is_empty() && prior_xy.is_empty() {
        for cid in 0..MAX_PERSISTED_CONTROL_ID {
            if state.control_value(ControlId(cid)).is_some() {
                let _ = app.bus.dispatch_and_commit_into(
                    Command::ControlSet {
                        id: ControlId(cid),
                        value: ControlValue(NEUTRAL_STARTUP_CONTROL_DEFAULT),
                    },
                    &mut state,
                );
            }
            if state.xy_control_value(ControlId(cid)).is_some() {
                let _ = app.bus.dispatch_and_commit_into(
                    Command::ControlSet2D {
                        id: ControlId(cid),
                        value: [
                            NEUTRAL_STARTUP_CONTROL_DEFAULT,
                            NEUTRAL_STARTUP_CONTROL_DEFAULT,
                        ],
                    },
                    &mut state,
                );
            }
        }
    } else {
        for (cid, val) in prior_scalars {
            let _ = app.bus.dispatch_and_commit_into(
                Command::ControlSet {
                    id: ControlId(cid),
                    value: ControlValue(val),
                },
                &mut state,
            );
        }
        for (cid, pair) in prior_xy {
            let _ = app.bus.dispatch_and_commit_into(
                Command::ControlSet2D {
                    id: ControlId(cid),
                    value: pair,
                },
                &mut state,
            );
        }
    }
}

/// Hydrate previously persisted preset control snapshots (both scalar and 2D XY)
/// from `<data_dir>/presets.json` into canonical [`AppState::state`] on startup,
/// isolating each preset so keys never leak across preset slots.
pub fn hydrate_presets_from_disk(app: &AppState, data_dir: &Path) {
    {
        let mut state = match app.state.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        state.clear_all_presets();
    }
    {
        let mut names = match app.preset_names.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        names.clear();
    }
    let store = load_preset_store(&data_dir.join(PRESETS_FILENAME));
    if let Some(scene_key) = active_scene_key(app) {
        if let Some(scene_bank) = store.scenes.get(&scene_key) {
            hydrate_bank_into_state(app, scene_bank.clone());
            return;
        }
    }
    hydrate_bank_into_state(app, store.global);
}

/// Hydrate the scene-scoped preset bank for `scene_id` from `<data_dir>/presets.json`,
/// clearing any previously loaded scene's in-memory presets first and falling back
/// to the global bank when no scene-specific presets exist yet.
pub fn hydrate_scene_presets_from_disk(app: &AppState, data_dir: &Path, scene_id: &str) {
    {
        let mut state = match app.state.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        state.clear_all_presets();
    }
    {
        let mut names = match app.preset_names.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        names.clear();
    }
    let store = load_preset_store(&data_dir.join(PRESETS_FILENAME));
    if let Some(scene_bank) = store.scenes.get(scene_id) {
        hydrate_bank_into_state(app, scene_bank.clone());
    } else if !store.global.is_empty() {
        hydrate_bank_into_state(app, store.global);
    }
}

fn recall_preset_impl(app: &AppState, id: u32) -> Result<(), String> {
    let mut state = app
        .state
        .lock()
        .map_err(|err| format!("state mutex poisoned: {err}"))?;
    app.bus
        .dispatch_and_commit_into(Command::PresetRecall { id: PresetId(id) }, &mut state)
        .map_err(|err| err.to_string())?;
    Ok(())
}

fn save_preset_impl(app: &AppState, id: u32) -> Result<(), String> {
    // Wave 2.4 PERF.C: dispatch `Command::PresetSave { id }` and let
    // the canonical state commit thread snapshot the current
    // `ControlStore` into the preset bank via `State::apply_event`.
    // Mirrors `recall_preset_impl`'s
    // `lock → dispatch_and_commit_into` chain.
    let mut state = app
        .state
        .lock()
        .map_err(|err| format!("state mutex poisoned: {err}"))?;
    app.bus
        .dispatch_and_commit_into(Command::PresetSave { id: PresetId(id) }, &mut state)
        .map_err(|err| err.to_string())?;
    Ok(())
}

fn active_preset_impl(app: &AppState) -> Result<Option<u32>, String> {
    let state = app
        .state
        .lock()
        .map_err(|err| format!("state mutex poisoned: {err}"))?;
    Ok(state.active_preset().map(|p| p.0))
}

pub(crate) fn list_saved_presets_impl(app: &AppState) -> Result<Vec<u32>, String> {
    let state = app
        .state
        .lock()
        .map_err(|err| format!("state mutex poisoned: {err}"))?;
    Ok(state.saved_preset_ids().into_iter().map(|p| p.0).collect())
}

pub(crate) fn list_saved_preset_slots_impl(app: &AppState) -> Result<Vec<SavedPresetSlot>, String> {
    let ids = list_saved_presets_impl(app)?;
    let names = match app.preset_names.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    Ok(ids
        .into_iter()
        .map(|slot| SavedPresetSlot {
            slot,
            name: names.get(&slot).cloned(),
        })
        .collect())
}

pub(crate) fn rename_preset_impl(
    app: &AppState,
    data_dir: Option<&Path>,
    scene_id: Option<String>,
    slot: u32,
    name: Option<String>,
) -> Result<Option<String>, String> {
    let normalized = normalize_preset_name(name);
    let target_scene = scene_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let active_scene = active_scene_key(app);
    let targets_active_bank = match (&target_scene, &active_scene) {
        (Some(req), Some(act)) => req == act,
        (None, _) => true,
        (Some(_), None) => false,
    };

    let mut found = false;
    if let Some(dir) = data_dir {
        let path = dir.join(PRESETS_FILENAME);
        let mut store = load_preset_store(&path);
        let entry = match target_scene.as_deref().or(active_scene.as_deref()) {
            Some(scene_key) => store
                .scenes
                .get_mut(scene_key)
                .and_then(|bank| bank.get_mut(&slot)),
            None => store.global.get_mut(&slot),
        };
        if let Some(snap) = entry {
            snap.name = normalized.clone();
            write_preset_store(dir, &store);
            found = true;
        }
    }

    if targets_active_bank {
        let exists_in_memory = {
            let state = app
                .state
                .lock()
                .map_err(|err| format!("state mutex poisoned: {err}"))?;
            state.saved_preset_ids().iter().any(|p| p.0 == slot)
        };
        if exists_in_memory {
            found = true;
        }
        if found {
            let mut names = match app.preset_names.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            if let Some(ref label) = normalized {
                names.insert(slot, label.clone());
            } else {
                names.remove(&slot);
            }
        }
    }

    if !found {
        return Err(format!("preset slot {slot} is not saved"));
    }
    Ok(normalized)
}

pub(crate) fn clear_preset_impl(
    app: &AppState,
    data_dir: Option<&Path>,
    id: u32,
) -> Result<bool, String> {
    let removed_in_memory = {
        let mut state = app
            .state
            .lock()
            .map_err(|err| format!("state mutex poisoned: {err}"))?;
        state.clear_preset(PresetId(id))
    };
    {
        let mut names = match app.preset_names.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        names.remove(&id);
    }
    let removed_on_disk = data_dir
        .map(|dir| clear_preset_snapshot(app, dir, id))
        .unwrap_or(false);
    Ok(removed_in_memory || removed_on_disk)
}

/// Recall the preset identified by `id` and apply the committed event
/// to canonical state synchronously.
#[tauri::command]
pub fn recall_preset(app_state: State<'_, AppState>, id: u32) -> Result<(), String> {
    recall_preset_impl(app_state.inner(), id)
}

/// Save the current `ControlStore` snapshot into the preset bank keyed by `id`
/// and persist the full control snapshot atomically to `<app_data_dir>/presets.json`.
///
/// When `name` is `Some(...)`, updates (or clears if blank) the slot's display
/// name; when `name` is `None`, preserves any existing slot name.
#[tauri::command]
pub fn save_preset(
    app: tauri::AppHandle,
    app_state: State<'_, AppState>,
    id: u32,
    name: Option<String>,
) -> Result<(), String> {
    save_preset_impl(app_state.inner(), id)?;
    let name_override = name.map(Some);
    if let Some(ref explicit) = name_override {
        let normalized = normalize_preset_name(explicit.clone());
        let mut names = match app_state.preset_names.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if let Some(label) = normalized {
            names.insert(id, label);
        } else {
            names.remove(&id);
        }
    }
    if let Ok(dir) = app.path().app_data_dir() {
        persist_preset_snapshot_with_name(app_state.inner(), &dir, id, name_override);
    }
    Ok(())
}

/// Rename an existing saved preset slot (or clear its name when `name` is `None`
/// or blank) and persist the updated metadata to `<app_data_dir>/presets.json`.
///
/// When `scene_id` is omitted or empty, targets the active scene's bank (or the
/// global bank when no scene is loaded).
#[tauri::command]
pub fn rename_preset(
    app: tauri::AppHandle,
    app_state: State<'_, AppState>,
    scene_id: Option<String>,
    slot: u32,
    name: Option<String>,
) -> Result<Option<String>, String> {
    let dir = app.path().app_data_dir().ok();
    rename_preset_impl(app_state.inner(), dir.as_deref(), scene_id, slot, name)
}

fn clear_preset_snapshot(app: &AppState, data_dir: &Path, id: u32) -> bool {
    let path = data_dir.join(PRESETS_FILENAME);
    let mut store = load_preset_store(&path);
    let removed = if let Some(scene_key) = active_scene_key(app) {
        store
            .scenes
            .get_mut(&scene_key)
            .and_then(|bank| bank.remove(&id))
            .is_some()
    } else {
        store.global.remove(&id).is_some()
    };
    if removed {
        write_preset_store(data_dir, &store);
    }
    removed
}

/// Remove a saved preset slot from both canonical in-memory state (clearing
/// `active_preset` when it matches) and the active scene's preset bank (or
/// global bank when no scene is loaded) in `<app_data_dir>/presets.json`.
#[tauri::command]
pub fn clear_preset(
    app: tauri::AppHandle,
    app_state: State<'_, AppState>,
    id: u32,
) -> Result<bool, String> {
    let dir = app.path().app_data_dir().ok();
    clear_preset_impl(app_state.inner(), dir.as_deref(), id)
}

/// Return the sorted list of occupied preset slot IDs for the active scene in
/// canonical state.
#[tauri::command]
pub fn list_saved_presets(app_state: State<'_, AppState>) -> Result<Vec<u32>, String> {
    list_saved_presets_impl(app_state.inner())
}

/// Return the sorted list of occupied preset slots with their optional user-assigned
/// display names for the active scene.
#[tauri::command]
pub fn list_saved_preset_slots(
    app_state: State<'_, AppState>,
) -> Result<Vec<SavedPresetSlot>, String> {
    list_saved_preset_slots_impl(app_state.inner())
}

/// Return the active preset id, or `None` when no preset has been
/// recalled.
#[tauri::command]
pub fn active_preset(app_state: State<'_, AppState>) -> Result<Option<u32>, String> {
    active_preset_impl(app_state.inner())
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod tests {
    //! Evidence: EV-PRESET-PLAYLIST (T1) — Preset recall, save, clear,
    //! scene-scoped hydration, and saved-slot listing shell handler glue.
    //!
    //! Unit tests for the D4 preset round-trip handler glue. Pins the
    //! SHELL-side `dispatch_and_commit_into → readback` chain.
    //! `PresetId` is a transparent `u32` newtype with no validator, so
    //! there is no invalid-input test to write.

    use super::{
        active_preset_impl, clear_preset_impl, list_saved_presets_impl, recall_preset_impl,
        save_preset_impl,
    };
    use crate::state::AppState;
    use chromaticity_runtime::{Command, CommandBus, PresetId};

    #[test]
    fn recall_preset_then_active_preset_round_trip() {
        let app = AppState::new();
        recall_preset_impl(&app, 42).unwrap();
        assert_eq!(active_preset_impl(&app).unwrap(), Some(42));
    }

    #[test]
    fn active_preset_initial_is_none() {
        let app = AppState::new();
        assert_eq!(active_preset_impl(&app).unwrap(), None);
    }

    #[test]
    fn recall_preset_overwrites_active() {
        let app = AppState::new();
        recall_preset_impl(&app, 1).unwrap();
        recall_preset_impl(&app, 2).unwrap();
        assert_eq!(active_preset_impl(&app).unwrap(), Some(2));
    }

    #[test]
    fn save_preset_then_active_preset_round_trip() {
        // Wave 2.4 PERF.C — saving a preset activates it on the
        // canonical-state side. Mirrors `recall_preset_then_active`
        // shape.
        let app = AppState::new();
        save_preset_impl(&app, 5).unwrap();
        assert_eq!(active_preset_impl(&app).unwrap(), Some(5));
    }

    #[test]
    fn recall_preset_readback_includes_own_command_after_queued_work() {
        let app = AppState::new();
        app.bus
            .dispatch(Command::PresetRecall { id: PresetId(1) })
            .unwrap();

        recall_preset_impl(&app, 2).unwrap();

        assert_eq!(active_preset_impl(&app).unwrap(), Some(2));
    }

    #[test]
    fn save_preset_readback_includes_own_command_after_queued_work() {
        let app = AppState::new();
        app.bus
            .dispatch(Command::PresetRecall { id: PresetId(1) })
            .unwrap();

        save_preset_impl(&app, 5).unwrap();

        assert_eq!(active_preset_impl(&app).unwrap(), Some(5));
    }

    #[test]
    fn persist_and_hydrate_preserves_scalars_and_xy_without_cross_preset_bleed() {
        use super::{hydrate_presets_from_disk, persist_preset_snapshot};
        use chromaticity_runtime::{ControlId, ControlValue};

        let tmp_dir =
            std::env::temp_dir().join(format!("chromaticity-preset-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);

        // Save preset 1 with scalar control 0 = 0.75 and XY control 2 = [0.25, 0.85]
        let app1 = AppState::new();
        {
            let mut st = app1.state.lock().unwrap();
            app1.bus
                .dispatch_and_commit_into(
                    Command::ControlSet {
                        id: ControlId(0),
                        value: ControlValue(0.75),
                    },
                    &mut st,
                )
                .unwrap();
            app1.bus
                .dispatch_and_commit_into(
                    Command::ControlSet2D {
                        id: ControlId(2),
                        value: [0.25, 0.85],
                    },
                    &mut st,
                )
                .unwrap();
        }
        save_preset_impl(&app1, 1).unwrap();
        persist_preset_snapshot(&app1, &tmp_dir, 1);

        // Save preset 2 on a fresh state with only scalar control 1 = 0.42 (no control 0 or XY 2)
        let app2 = AppState::new();
        {
            let mut st = app2.state.lock().unwrap();
            app2.bus
                .dispatch_and_commit_into(
                    Command::ControlSet {
                        id: ControlId(1),
                        value: ControlValue(0.42),
                    },
                    &mut st,
                )
                .unwrap();
        }
        save_preset_impl(&app2, 2).unwrap();
        persist_preset_snapshot(&app2, &tmp_dir, 2);

        // Hydrate into a brand-new AppState and verify neutral startup defaults
        // before recalling any preset, then verify both presets recall cleanly.
        let hydrated = AppState::new();
        hydrate_presets_from_disk(&hydrated, &tmp_dir);
        {
            let st = hydrated.state.lock().unwrap();
            assert!((st.control_value(ControlId(0)).unwrap().0 - 0.5).abs() < 1e-5);
            assert!((st.control_value(ControlId(1)).unwrap().0 - 0.5).abs() < 1e-5);
            let xy = st.xy_control_value(ControlId(2)).unwrap();
            assert!((xy[0] - 0.5).abs() < 1e-5 && (xy[1] - 0.5).abs() < 1e-5);
        }

        recall_preset_impl(&hydrated, 1).unwrap();
        {
            let st = hydrated.state.lock().unwrap();
            assert!((st.control_value(ControlId(0)).unwrap().0 - 0.75).abs() < 1e-5);
            let xy = st.xy_control_value(ControlId(2)).unwrap();
            assert!((xy[0] - 0.25).abs() < 1e-5 && (xy[1] - 0.85).abs() < 1e-5);
        }

        recall_preset_impl(&hydrated, 2).unwrap();
        {
            let st = hydrated.state.lock().unwrap();
            assert!((st.control_value(ControlId(1)).unwrap().0 - 0.42).abs() < 1e-5);
            // Control 0 and XY 2 must be reset to 0.0 rather than bleeding 0.75 / [0.25, 0.85]
            assert!(st.control_value(ControlId(0)).unwrap().0.abs() < 1e-5);
            let xy = st.xy_control_value(ControlId(2)).unwrap();
            assert!(xy[0].abs() < 1e-5 && xy[1].abs() < 1e-5);
        }

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn scene_scoped_presets_isolate_banks_per_scene_and_migrate_legacy_v1() {
        use super::{
            hydrate_presets_from_disk, hydrate_scene_presets_from_disk, persist_preset_snapshot,
        };
        use crate::state::LoadedSceneRecord;
        use chromaticity_runtime::{ControlId, ControlValue};
        use chromaticity_scene::loader::load_chroma_dir;

        let tmp_dir = std::env::temp_dir().join(format!(
            "chromaticity-preset-scene-scope-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);

        let scene_a_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../resources/scenes/library/demo-kaleido.chroma");
        let scene_b_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../resources/scenes/library/demo-spectrum.chroma");
        let scene_a = load_chroma_dir(&scene_a_path).unwrap();
        let scene_b = load_chroma_dir(&scene_b_path).unwrap();

        // Save preset 1 for scene A with control 0 = 0.91.
        let app_a = AppState::new();
        *app_a.loaded_scene.lock().unwrap() = Some(LoadedSceneRecord {
            scene: scene_a,
            path: scene_a_path,
        });
        {
            let mut st = app_a.state.lock().unwrap();
            app_a
                .bus
                .dispatch_and_commit_into(
                    Command::ControlSet {
                        id: ControlId(0),
                        value: ControlValue(0.91),
                    },
                    &mut st,
                )
                .unwrap();
        }
        save_preset_impl(&app_a, 1).unwrap();
        persist_preset_snapshot(&app_a, &tmp_dir, 1);

        // Save preset 1 for scene B with control 0 = 0.14.
        let app_b = AppState::new();
        *app_b.loaded_scene.lock().unwrap() = Some(LoadedSceneRecord {
            scene: scene_b,
            path: scene_b_path,
        });
        {
            let mut st = app_b.state.lock().unwrap();
            app_b
                .bus
                .dispatch_and_commit_into(
                    Command::ControlSet {
                        id: ControlId(0),
                        value: ControlValue(0.14),
                    },
                    &mut st,
                )
                .unwrap();
        }
        save_preset_impl(&app_b, 1).unwrap();
        persist_preset_snapshot(&app_b, &tmp_dir, 1);

        // Hydrate scene A -> recall preset 1 -> must get 0.91.
        let fresh_a = AppState::new();
        hydrate_scene_presets_from_disk(&fresh_a, &tmp_dir, "demo-kaleido");
        recall_preset_impl(&fresh_a, 1).unwrap();
        assert!(
            (fresh_a
                .state
                .lock()
                .unwrap()
                .control_value(ControlId(0))
                .unwrap()
                .0
                - 0.91)
                .abs()
                < 1e-5
        );

        // Hydrate scene B -> recall preset 1 -> must get 0.14.
        let fresh_b = AppState::new();
        hydrate_scene_presets_from_disk(&fresh_b, &tmp_dir, "demo-spectrum");
        recall_preset_impl(&fresh_b, 1).unwrap();
        assert!(
            (fresh_b
                .state
                .lock()
                .unwrap()
                .control_value(ControlId(0))
                .unwrap()
                .0
                - 0.14)
                .abs()
                < 1e-5
        );

        // Legacy v1 flat map must still hydrate into global bank without loss.
        std::fs::write(
            tmp_dir.join("presets.json"),
            r#"{"1":{"scalars":{"0":0.63},"xy":{}}}"#,
        )
        .unwrap();
        let legacy = AppState::new();
        hydrate_presets_from_disk(&legacy, &tmp_dir);
        recall_preset_impl(&legacy, 1).unwrap();
        assert!(
            (legacy
                .state
                .lock()
                .unwrap()
                .control_value(ControlId(0))
                .unwrap()
                .0
                - 0.63)
                .abs()
                < 1e-5
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn clear_preset_snapshot_removes_only_target_scene_slot() {
        use super::{clear_preset_snapshot, load_preset_store, persist_preset_snapshot};
        use crate::state::LoadedSceneRecord;
        use chromaticity_scene::loader::load_chroma_dir;

        let tmp_dir = std::env::temp_dir().join(format!(
            "chromaticity-preset-clear-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);

        let scene_a_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../resources/scenes/library/demo-kaleido.chroma");
        let scene_b_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../resources/scenes/library/demo-spectrum.chroma");
        let app_a = AppState::new();
        *app_a.loaded_scene.lock().unwrap() = Some(LoadedSceneRecord {
            scene: load_chroma_dir(&scene_a_path).unwrap(),
            path: scene_a_path,
        });
        persist_preset_snapshot(&app_a, &tmp_dir, 1);

        let app_b = AppState::new();
        *app_b.loaded_scene.lock().unwrap() = Some(LoadedSceneRecord {
            scene: load_chroma_dir(&scene_b_path).unwrap(),
            path: scene_b_path,
        });
        persist_preset_snapshot(&app_b, &tmp_dir, 1);

        assert!(clear_preset_snapshot(&app_a, &tmp_dir, 1));
        assert!(!clear_preset_snapshot(&app_a, &tmp_dir, 1));

        let store = load_preset_store(&tmp_dir.join("presets.json"));
        assert!(!store.scenes["demo-kaleido"].contains_key(&1));
        assert!(store.scenes["demo-spectrum"].contains_key(&1));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn clear_preset_impl_removes_slot_in_memory_and_clears_active_preset() {
        use super::{load_preset_store, persist_preset_snapshot};
        use crate::state::LoadedSceneRecord;
        use chromaticity_runtime::{ControlId, ControlValue};
        use chromaticity_scene::loader::load_chroma_dir;

        let tmp_dir = std::env::temp_dir().join(format!(
            "chromaticity-preset-clear-mem-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);

        let scene_a_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../resources/scenes/library/demo-kaleido.chroma");
        let app = AppState::new();
        *app.loaded_scene.lock().unwrap() = Some(LoadedSceneRecord {
            scene: load_chroma_dir(&scene_a_path).unwrap(),
            path: scene_a_path,
        });

        // Save slot 2 with control 0 = 0.88.
        {
            let mut st = app.state.lock().unwrap();
            app.bus
                .dispatch_and_commit_into(
                    Command::ControlSet {
                        id: ControlId(0),
                        value: ControlValue(0.88),
                    },
                    &mut st,
                )
                .unwrap();
        }
        save_preset_impl(&app, 2).unwrap();
        persist_preset_snapshot(&app, &tmp_dir, 2);
        assert_eq!(active_preset_impl(&app).unwrap(), Some(2));
        assert_eq!(list_saved_presets_impl(&app).unwrap(), vec![2]);

        // Mutate control 0 to 0.25, then clear slot 2.
        {
            let mut st = app.state.lock().unwrap();
            app.bus
                .dispatch_and_commit_into(
                    Command::ControlSet {
                        id: ControlId(0),
                        value: ControlValue(0.25),
                    },
                    &mut st,
                )
                .unwrap();
        }
        assert!(clear_preset_impl(&app, Some(&tmp_dir), 2).unwrap());
        assert_eq!(active_preset_impl(&app).unwrap(), None);
        assert!(list_saved_presets_impl(&app).unwrap().is_empty());

        // Disk bank must also have slot 2 removed.
        let store = load_preset_store(&tmp_dir.join("presets.json"));
        assert!(!store.scenes["demo-kaleido"].contains_key(&2));

        // Recalling cleared slot 2 must NOT restore stale 0.88.
        recall_preset_impl(&app, 2).unwrap();
        let val = app
            .state
            .lock()
            .unwrap()
            .control_value(ControlId(0))
            .unwrap()
            .0;
        assert!(
            (val - 0.25).abs() < 1e-5,
            "cleared preset must not restore old value 0.88, got {val}"
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn loading_scene_b_clears_scene_a_in_memory_presets() {
        use super::{hydrate_scene_presets_from_disk, persist_preset_snapshot};
        use crate::commands::scene::load_scene_impl;
        use chromaticity_runtime::{ControlId, ControlValue};

        let tmp_dir = std::env::temp_dir().join(format!(
            "chromaticity-preset-scene-switch-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);

        let scene_a_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../resources/scenes/library/demo-kaleido.chroma");
        let scene_b_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../resources/scenes/library/demo-spectrum.chroma");

        let app = AppState::new();
        load_scene_impl(&app, scene_a_path.to_string_lossy().into_owned(), None).unwrap();

        // Save slots 1 and 4 on Scene A.
        {
            let mut st = app.state.lock().unwrap();
            app.bus
                .dispatch_and_commit_into(
                    Command::ControlSet {
                        id: ControlId(0),
                        value: ControlValue(0.93),
                    },
                    &mut st,
                )
                .unwrap();
        }
        save_preset_impl(&app, 4).unwrap();
        persist_preset_snapshot(&app, &tmp_dir, 4);
        save_preset_impl(&app, 1).unwrap();
        persist_preset_snapshot(&app, &tmp_dir, 1);
        assert_eq!(list_saved_presets_impl(&app).unwrap(), vec![1, 4]);
        assert_eq!(active_preset_impl(&app).unwrap(), Some(1));

        // Switch to Scene B (which has NO saved presets on disk) and hydrate.
        let payload_b =
            load_scene_impl(&app, scene_b_path.to_string_lossy().into_owned(), None).unwrap();
        hydrate_scene_presets_from_disk(&app, &tmp_dir, &payload_b.id);

        assert!(
            list_saved_presets_impl(&app).unwrap().is_empty(),
            "Scene A presets must not leak into Scene B"
        );
        assert_eq!(active_preset_impl(&app).unwrap(), None);

        // Save slot 3 on Scene B and verify Scene A's slots return on switch back.
        save_preset_impl(&app, 3).unwrap();
        persist_preset_snapshot(&app, &tmp_dir, 3);
        assert_eq!(list_saved_presets_impl(&app).unwrap(), vec![3]);

        let payload_a =
            load_scene_impl(&app, scene_a_path.to_string_lossy().into_owned(), None).unwrap();
        hydrate_scene_presets_from_disk(&app, &tmp_dir, &payload_a.id);
        assert_eq!(list_saved_presets_impl(&app).unwrap(), vec![1, 4]);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn list_saved_presets_reflects_save_clear_and_scene_switch() {
        use super::{hydrate_scene_presets_from_disk, persist_preset_snapshot};
        use crate::commands::scene::load_scene_impl;

        let tmp_dir = std::env::temp_dir().join(format!(
            "chromaticity-preset-list-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);

        let scene_a_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../resources/scenes/library/demo-kaleido.chroma");
        let scene_b_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../resources/scenes/library/demo-spectrum.chroma");

        let app = AppState::new();
        assert!(list_saved_presets_impl(&app).unwrap().is_empty());

        load_scene_impl(&app, scene_a_path.to_string_lossy().into_owned(), None).unwrap();
        save_preset_impl(&app, 5).unwrap();
        persist_preset_snapshot(&app, &tmp_dir, 5);
        save_preset_impl(&app, 2).unwrap();
        persist_preset_snapshot(&app, &tmp_dir, 2);
        save_preset_impl(&app, 7).unwrap();
        persist_preset_snapshot(&app, &tmp_dir, 7);
        assert_eq!(list_saved_presets_impl(&app).unwrap(), vec![2, 5, 7]);

        assert!(clear_preset_impl(&app, Some(&tmp_dir), 5).unwrap());
        assert_eq!(list_saved_presets_impl(&app).unwrap(), vec![2, 7]);

        // Switch to Scene B, save slot 0, verify sorted list is [0].
        let payload_b =
            load_scene_impl(&app, scene_b_path.to_string_lossy().into_owned(), None).unwrap();
        hydrate_scene_presets_from_disk(&app, &tmp_dir, &payload_b.id);
        assert!(list_saved_presets_impl(&app).unwrap().is_empty());
        save_preset_impl(&app, 0).unwrap();
        persist_preset_snapshot(&app, &tmp_dir, 0);
        assert_eq!(list_saved_presets_impl(&app).unwrap(), vec![0]);

        // Switch back to Scene A -> must see [2, 7] (slot 5 stayed cleared).
        let payload_a =
            load_scene_impl(&app, scene_a_path.to_string_lossy().into_owned(), None).unwrap();
        hydrate_scene_presets_from_disk(&app, &tmp_dir, &payload_a.id);
        assert_eq!(list_saved_presets_impl(&app).unwrap(), vec![2, 7]);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn preset_names_save_rename_clear_and_reload_round_trip() {
        use super::{
            SavedPresetSlot, hydrate_scene_presets_from_disk, list_saved_preset_slots_impl,
            load_preset_store, persist_preset_snapshot_with_name, rename_preset_impl,
        };
        use crate::commands::scene::load_scene_impl;

        let tmp_dir = std::env::temp_dir().join(format!(
            "chromaticity-preset-names-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);

        let scene_a_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../resources/scenes/library/demo-kaleido.chroma");
        let app = AppState::new();
        let payload_a =
            load_scene_impl(&app, scene_a_path.to_string_lossy().into_owned(), None).unwrap();

        // Save slot 1 with an explicit trimmed name, and slot 2 unnamed.
        save_preset_impl(&app, 1).unwrap();
        persist_preset_snapshot_with_name(&app, &tmp_dir, 1, Some(Some("  Warm Drop  ".into())));
        save_preset_impl(&app, 2).unwrap();
        persist_preset_snapshot_with_name(&app, &tmp_dir, 2, None);

        assert_eq!(
            list_saved_preset_slots_impl(&app).unwrap(),
            vec![
                SavedPresetSlot {
                    slot: 1,
                    name: Some("Warm Drop".into()),
                },
                SavedPresetSlot {
                    slot: 2,
                    name: None,
                },
            ]
        );

        // Re-saving slot 1 with `name_override = None` preserves its existing name.
        save_preset_impl(&app, 1).unwrap();
        persist_preset_snapshot_with_name(&app, &tmp_dir, 1, None);
        assert_eq!(
            list_saved_preset_slots_impl(&app).unwrap()[0]
                .name
                .as_deref(),
            Some("Warm Drop")
        );

        // Rename slot 2 and clear slot 1's name with blank whitespace.
        assert_eq!(
            rename_preset_impl(
                &app,
                Some(&tmp_dir),
                Some(payload_a.id.clone()),
                2,
                Some("Strobe Peak".into()),
            )
            .unwrap(),
            Some("Strobe Peak".into())
        );
        assert_eq!(
            rename_preset_impl(&app, Some(&tmp_dir), None, 1, Some("   ".into())).unwrap(),
            None
        );

        // Renaming an unsaved slot must return an error.
        assert!(
            rename_preset_impl(&app, Some(&tmp_dir), None, 9, Some("Ghost".into())).is_err(),
            "renaming an unsaved slot must fail"
        );

        // Reload into a brand-new AppState (load scene -> hydrate) and verify names persisted.
        let reloaded = AppState::new();
        let _ =
            load_scene_impl(&reloaded, scene_a_path.to_string_lossy().into_owned(), None).unwrap();
        hydrate_scene_presets_from_disk(&reloaded, &tmp_dir, &payload_a.id);
        assert_eq!(
            list_saved_preset_slots_impl(&reloaded).unwrap(),
            vec![
                SavedPresetSlot {
                    slot: 1,
                    name: None,
                },
                SavedPresetSlot {
                    slot: 2,
                    name: Some("Strobe Peak".into()),
                },
            ]
        );

        // Clearing slot 2 removes both the slot and its name from memory and disk.
        assert!(clear_preset_impl(&reloaded, Some(&tmp_dir), 2).unwrap());
        assert_eq!(
            list_saved_preset_slots_impl(&reloaded).unwrap(),
            vec![SavedPresetSlot {
                slot: 1,
                name: None,
            }]
        );
        let store = load_preset_store(&tmp_dir.join("presets.json"));
        assert!(!store.scenes[&payload_a.id].contains_key(&2));

        // Legacy v2 JSON without `name` fields deserializes cleanly.
        std::fs::write(
            tmp_dir.join("presets.json"),
            r#"{"version":2,"global":{},"scenes":{"demo-kaleido":{"3":{"scalars":{"0":0.5},"xy":{}}}}}"#,
        )
        .unwrap();
        let legacy = AppState::new();
        hydrate_scene_presets_from_disk(&legacy, &tmp_dir, "demo-kaleido");
        assert_eq!(
            list_saved_preset_slots_impl(&legacy).unwrap(),
            vec![SavedPresetSlot {
                slot: 3,
                name: None,
            }]
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
