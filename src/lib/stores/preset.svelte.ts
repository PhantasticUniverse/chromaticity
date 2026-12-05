// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity
//
// Wave 2.1 Lane A.4 preset IPC consumer store. In-memory `$state`-
// backed singleton wrapping the `recall_preset` + `active_preset` +
// `save_preset` + `clear_preset` Tauri commands shipped by
// `app/shell/src/commands/preset.rs`, with monotonic request sequencing
// and diagnostics registration (`preset`).

import type { PresetId, SavedPresetSlot } from '../ipc/bindings';
import { registerStateMachine } from '../state/diagnostics';

export type PresetStorePhase =
  | 'idle'
  | 'loading'
  | 'recalling'
  | 'saving'
  | 'clearing'
  | 'renaming';

function parseSavedSlots(slots: readonly SavedPresetSlot[]): {
  ids: PresetId[];
  names: Record<number, string>;
} {
  const ids: PresetId[] = [];
  const names: Record<number, string> = {};
  for (const entry of slots) {
    if (typeof entry?.slot !== 'number') continue;
    ids.push(entry.slot);
    if (typeof entry.name === 'string' && entry.name.trim().length > 0) {
      names[entry.slot] = entry.name.trim();
    }
  }
  return { ids, names };
}

class PresetStore {
  /** Active preset id reported by the engine, or `null` when none recalled. */
  activeId: PresetId | null = $state(null);

  /** Set of preset slot ids that currently hold a saved control snapshot. */
  savedIds: ReadonlySet<PresetId> = $state(new Set());

  /** User-assigned display names keyed by preset slot id. */
  savedSlotNames: Readonly<Record<number, string>> = $state({});

  /** Most recently cleared preset slot id (for explicit Alt-click clear feedback). */
  lastClearedId: PresetId | null = $state(null);

  /** Current async lifecycle phase for observability. */
  phase: PresetStorePhase = $state('idle');

  /** Monotonic request sequence so stale IPC completions never clobber newer operations. */
  #reqSeq = 0;

  /**
   * Read the engine's current active preset and saved slot ids + names.
   * Used for mount-time hydration and as the post-commit read-back
   * step inside `recall()` / `save()`.
   */
  async refresh(): Promise<void> {
    const reqSeq = ++this.#reqSeq;
    this.phase = 'loading';
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      const id = await invoke<PresetId | null>('active_preset');
      if (reqSeq !== this.#reqSeq) return;
      this.activeId = id;
      let hydratedFromSlots = false;
      try {
        const slots = await invoke<SavedPresetSlot[]>('list_saved_preset_slots');
        if (reqSeq !== this.#reqSeq) return;
        if (Array.isArray(slots)) {
          const { ids, names } = parseSavedSlots(slots);
          this.savedIds = new Set(ids);
          this.savedSlotNames = names;
          hydratedFromSlots = true;
        }
      } catch {
        // Fall back to `list_saved_presets` when `list_saved_preset_slots`
        // is unavailable or unmocked.
      }
      if (!hydratedFromSlots) {
        try {
          const saved = await invoke<PresetId[]>('list_saved_presets');
          if (reqSeq !== this.#reqSeq) return;
          if (Array.isArray(saved)) {
            this.savedIds = new Set(saved);
          }
        } catch {
          // Swallow — `list_saved_presets` may be unavailable outside Tauri
          // or in partial test mocks; keep existing `savedIds`.
        }
      }
    } catch {
      // Swallow — no Tauri runtime available; `activeId` stays at
      // its previous value and consumers fall back to the default
      // (typically `null` at startup).
    } finally {
      if (reqSeq === this.#reqSeq) {
        this.phase = 'idle';
      }
    }
  }

  /**
   * Dispatch a `recall_preset` for `id` and then refresh `activeId`
   * via `active_preset`. Resolves once the round-trip completes.
   */
  async recall(id: PresetId): Promise<void> {
    const reqSeq = ++this.#reqSeq;
    this.phase = 'recalling';
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      await invoke<void>('recall_preset', { id });
      if (reqSeq !== this.#reqSeq) return;
      const active = await invoke<PresetId | null>('active_preset');
      if (reqSeq !== this.#reqSeq) return;
      this.activeId = active;
      this.lastClearedId = null;
    } catch {
      // Swallow — no Tauri runtime available; `activeId` stays at
      // its previous value. Vite dev / vitest jsdom both hit this
      // path by design.
    } finally {
      if (reqSeq === this.#reqSeq) {
        this.phase = 'idle';
      }
    }
  }

  /**
   * Wave 2.4 PERF.C — save the current control snapshot into preset
   * slot `id`. The engine snapshots `ControlStore.values` and also
   * activates the preset at `State::apply_event` time, so the
   * post-save refresh picks up `id` as the new `activeId`.
   */
  async save(id: PresetId, name?: string | null): Promise<void> {
    const reqSeq = ++this.#reqSeq;
    this.phase = 'saving';
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      if (name !== undefined) {
        await invoke<void>('save_preset', { id, name });
      } else {
        await invoke<void>('save_preset', { id });
      }
      if (reqSeq !== this.#reqSeq) return;
      this.savedIds = new Set([...this.savedIds, id]);
      if (name !== undefined) {
        const nextNames: Record<number, string> = { ...this.savedSlotNames };
        const trimmed = name?.trim() ?? '';
        if (trimmed.length > 0) {
          nextNames[id] = trimmed;
        } else {
          delete nextNames[id];
        }
        this.savedSlotNames = nextNames;
      }
      this.lastClearedId = null;
      const active = await invoke<PresetId | null>('active_preset');
      if (reqSeq !== this.#reqSeq) return;
      this.activeId = active;
    } catch {
      // Swallow — no Tauri runtime available; `activeId` stays at
      // its previous value. Vite dev / vitest jsdom both hit this
      // path by design.
    } finally {
      if (reqSeq === this.#reqSeq) {
        this.phase = 'idle';
      }
    }
  }

  /**
   * Rename (or clear the name of) an occupied preset slot via `rename_preset`.
   * Passing `sceneId = null` targets the active loaded scene.
   */
  async rename(slot: PresetId, name: string | null, sceneId: string | null = null): Promise<void> {
    const reqSeq = ++this.#reqSeq;
    this.phase = 'renaming';
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      const normalized = await invoke<string | null>('rename_preset', { sceneId, slot, name });
      if (reqSeq !== this.#reqSeq) return;
      const nextNames: Record<number, string> = { ...this.savedSlotNames };
      const resolved =
        normalized === undefined
          ? (name?.trim() ?? '') || null
          : typeof normalized === 'string' && normalized.trim().length > 0
            ? normalized.trim()
            : null;
      if (resolved !== null) {
        nextNames[slot] = resolved;
      } else {
        delete nextNames[slot];
      }
      this.savedSlotNames = nextNames;
    } catch {
      // Swallow — no Tauri runtime available; `savedSlotNames` stays at
      // its previous value.
    } finally {
      if (reqSeq === this.#reqSeq) {
        this.phase = 'idle';
      }
    }
  }

  /**
   * Milestone 5d — clear preset slot `id` via `clear_preset`, remove it
   * from `savedIds` and `savedSlotNames`, and perform post-commit
   * `active_preset` and `list_saved_presets` read-backs so the UI
   * reflects the engine's updated state.
   */
  async clear(id: PresetId): Promise<void> {
    const reqSeq = ++this.#reqSeq;
    this.phase = 'clearing';
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      await invoke<boolean>('clear_preset', { id });
      if (reqSeq !== this.#reqSeq) return;
      this.savedIds = new Set([...this.savedIds].filter((savedId) => savedId !== id));
      if (id in this.savedSlotNames) {
        const nextNames: Record<number, string> = { ...this.savedSlotNames };
        delete nextNames[id];
        this.savedSlotNames = nextNames;
      }
      this.lastClearedId = id;
      const active = await invoke<PresetId | null>('active_preset');
      if (reqSeq !== this.#reqSeq) return;
      this.activeId = active;
      try {
        const saved = await invoke<PresetId[]>('list_saved_presets');
        if (reqSeq !== this.#reqSeq) return;
        if (Array.isArray(saved)) {
          const nextSaved = new Set(saved);
          this.savedIds = nextSaved;
          const prunedNames: Record<number, string> = {};
          for (const [key, value] of Object.entries(this.savedSlotNames)) {
            const slotNum = Number(key);
            if (nextSaved.has(slotNum)) {
              prunedNames[slotNum] = value;
            }
          }
          this.savedSlotNames = prunedNames;
        }
      } catch {
        // Swallow — keep the optimistic removal when `list_saved_presets` is unavailable.
      }
    } catch {
      // Swallow — no Tauri runtime available; `activeId` stays at
      // its previous value. Vite dev / vitest jsdom both hit this
      // path by design.
    } finally {
      if (reqSeq === this.#reqSeq) {
        this.phase = 'idle';
      }
    }
  }

  /** Reset the store to the no-preset baseline (test harness). */
  reset(): void {
    this.#reqSeq += 1;
    this.phase = 'idle';
    this.activeId = null;
    this.savedIds = new Set();
    this.savedSlotNames = {};
    this.lastClearedId = null;
  }
}

export const presetStore = new PresetStore();

registerStateMachine('preset', () => ({
  state: presetStore.phase,
  activeId: presetStore.activeId,
  savedCount: presetStore.savedIds.size,
}));
