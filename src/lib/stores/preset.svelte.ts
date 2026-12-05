// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity
//
// Wave 2.1 Lane A.4 preset IPC consumer store. In-memory `$state`-
// backed singleton wrapping the `recall_preset` + `active_preset` +
// `save_preset` + `clear_preset` Tauri commands shipped by
// `app/shell/src/commands/preset.rs`, with monotonic request sequencing
// and diagnostics registration (`preset`).

import type { PresetId } from '../ipc/bindings';
import { registerStateMachine } from '../state/diagnostics';

export type PresetStorePhase = 'idle' | 'loading' | 'recalling' | 'saving' | 'clearing';

class PresetStore {
  /** Active preset id reported by the engine, or `null` when none recalled. */
  activeId: PresetId | null = $state(null);

  /** Set of preset slot ids that currently hold a saved control snapshot. */
  savedIds: ReadonlySet<PresetId> = $state(new Set());

  /** Most recently cleared preset slot id (for explicit Alt-click clear feedback). */
  lastClearedId: PresetId | null = $state(null);

  /** Current async lifecycle phase for observability. */
  phase: PresetStorePhase = $state('idle');

  /** Monotonic request sequence so stale IPC completions never clobber newer operations. */
  #reqSeq = 0;

  /**
   * Read the engine's current active preset and saved slot ids.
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
  async save(id: PresetId): Promise<void> {
    const reqSeq = ++this.#reqSeq;
    this.phase = 'saving';
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      await invoke<void>('save_preset', { id });
      if (reqSeq !== this.#reqSeq) return;
      this.savedIds = new Set([...this.savedIds, id]);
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
   * Milestone 5d — clear preset slot `id` via `clear_preset`, remove it
   * from `savedIds`, and perform post-commit `active_preset` and
   * `list_saved_presets` read-backs so the UI reflects the engine's
   * updated state.
   */
  async clear(id: PresetId): Promise<void> {
    const reqSeq = ++this.#reqSeq;
    this.phase = 'clearing';
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      await invoke<boolean>('clear_preset', { id });
      if (reqSeq !== this.#reqSeq) return;
      this.savedIds = new Set([...this.savedIds].filter((savedId) => savedId !== id));
      this.lastClearedId = id;
      const active = await invoke<PresetId | null>('active_preset');
      if (reqSeq !== this.#reqSeq) return;
      this.activeId = active;
      try {
        const saved = await invoke<PresetId[]>('list_saved_presets');
        if (reqSeq !== this.#reqSeq) return;
        if (Array.isArray(saved)) {
          this.savedIds = new Set(saved);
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
    this.lastClearedId = null;
  }
}

export const presetStore = new PresetStore();

registerStateMachine('preset', () => ({
  state: presetStore.phase,
  activeId: presetStore.activeId,
  savedCount: presetStore.savedIds.size,
}));
