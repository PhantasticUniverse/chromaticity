/* SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary */
/* SPDX-FileCopyrightText: 2026 Chromaticity */
//
// Typed Tauri IPC wrappers for the Phase-1 D4 preset round-trip.
// Frontend callers invoke `recallPreset` to dispatch through the
// runtime command bus and read state back via `activePreset`. The
// engine-side `PresetId` is a transparent `u32` newtype with no
// validator (mirrors `ControlId`); the wrappers carry the raw `u32`
// across the boundary.

import { invoke } from '@tauri-apps/api/core';

import type { PresetId, SavedPresetSlot } from './bindings';

/// Recall the preset identified by `id`. Resolves once the runtime has
/// applied the committed event to canonical state.
export async function recallPreset(id: PresetId): Promise<void> {
  await invoke<void>('recall_preset', { id });
}

/// Wave 2.4 PERF.C — save the current control snapshot into the preset
/// slot identified by `id`. Resolves once the runtime has applied the
/// committed event (the engine snapshots `ControlStore.values` at
/// `State::apply_event` time and also activates the preset).
export async function savePreset(id: PresetId, name?: string | null): Promise<void> {
  if (name !== undefined) {
    await invoke<void>('save_preset', { id, name });
    return;
  }
  await invoke<void>('save_preset', { id });
}

/// Rename (or clear the name of) an occupied preset slot for `sceneId`
/// (passing `null` targets the active loaded scene). Returns the
/// backend-normalized display name, or `null` when cleared.
export async function renamePreset(
  slot: PresetId,
  name: string | null,
  sceneId: string | null = null,
): Promise<string | null> {
  return await invoke<string | null>('rename_preset', { sceneId, slot, name });
}

/// Return the sorted list of occupied preset slots with their optional
/// user-assigned display names for the active scene.
export async function listSavedPresetSlots(): Promise<SavedPresetSlot[]> {
  return await invoke<SavedPresetSlot[]>('list_saved_preset_slots');
}

/// Read the active preset id, or `null` when no preset has been
/// recalled.
export async function activePreset(): Promise<PresetId | null> {
  return await invoke<PresetId | null>('active_preset');
}
