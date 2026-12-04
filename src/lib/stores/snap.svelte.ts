// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity
//
// Wave 2.1 Lane A.3 Snap IPC consumer store. In-memory `$state`-backed
// singleton wrapping the `recall_snap` / `save_snap` / `clear_snap` /
// `active_snap_slot` / `snap_slot_saved` Tauri commands exposed by
// `app/shell/src/commands/snap.rs`, with monotonic request sequencing
// and diagnostics registration (`snap`).

import { registerStateMachine } from '../state/diagnostics';

/** Number of SnapBar slots exposed to the widget. The engine surface
 *  is 16 slots (`SnapSlotId::MAX = 15`); the SnapBar surface trims that
 *  to the first 8 per the bundle's `extras.jsx` fixture. */
export const SNAP_SLOT_COUNT = 8;

export type SnapStorePhase = 'idle' | 'loading' | 'recalling' | 'saving' | 'clearing';

class SnapStore {
  /** Active SnapBar slot (1-indexed), or `null` when none is recalled. */
  activeSlot: number | null = $state(null);

  /** Per-slot saved-state mask indexed by `slot - 1` (i.e. saved[0]
   *  is the saved state for SnapBar slot 1). Length always equals
   *  `SNAP_SLOT_COUNT`. */
  saved: boolean[] = $state(Array.from({ length: SNAP_SLOT_COUNT }, () => false));

  /** Most recent error message from a failed `recall`/`save`/`clear`/
   *  `refresh` call, or `null` on success. */
  error: string | null = $state(null);

  /** Current async lifecycle phase for observability. */
  phase: SnapStorePhase = $state('idle');

  /** Monotonic request sequence so stale IPC completions never clobber newer operations. */
  #reqSeq = 0;

  /**
   * Hydrate `activeSlot` + `saved[]` from the engine by invoking
   * `active_snap_slot` once and `snap_slot_saved` once per slot.
   * Idempotent — callers can call this on every widget mount.
   */
  async refresh(): Promise<void> {
    const reqSeq = ++this.#reqSeq;
    this.phase = 'loading';
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      const engineActive = await invoke<number | null>('active_snap_slot');
      const savedQueries: Promise<boolean>[] = [];
      for (let engineSlot = 0; engineSlot < SNAP_SLOT_COUNT; engineSlot += 1) {
        savedQueries.push(invoke<boolean>('snap_slot_saved', { slot: engineSlot }));
      }
      const saved = await Promise.all(savedQueries);
      if (reqSeq !== this.#reqSeq) return;
      // Map engine slot 0..7 back to SnapBar slot 1..8 for `activeSlot`.
      this.activeSlot =
        engineActive !== null && engineActive >= 0 && engineActive < SNAP_SLOT_COUNT
          ? engineActive + 1
          : null;
      this.saved = saved;
      this.error = null;
    } catch {
      // Swallow — no Tauri runtime available; state stays at the
      // no-snap baseline so the SnapBar widget renders empty.
    } finally {
      if (reqSeq === this.#reqSeq) {
        this.phase = 'idle';
      }
    }
  }

  /**
   * Dispatch a `recall_snap` for the SnapBar `slot` (1-indexed) and
   * update `activeSlot` to point at that slot on success. Rejection
   * is captured in `error` and `activeSlot` stays unchanged.
   */
  async recall(slot: number): Promise<void> {
    const reqSeq = ++this.#reqSeq;
    this.phase = 'recalling';
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      await invoke<void>('recall_snap', { slot: slot - 1 });
      if (reqSeq !== this.#reqSeq) return;
      this.activeSlot = slot;
      this.error = null;
    } catch (err) {
      if (reqSeq !== this.#reqSeq) return;
      this.error = err instanceof Error ? err.message : String(err);
    } finally {
      if (reqSeq === this.#reqSeq) {
        this.phase = 'idle';
      }
    }
  }

  /**
   * Dispatch a `save_snap` for the SnapBar `slot` (1-indexed) and mark
   * the slot as saved on success.
   */
  async save(slot: number): Promise<void> {
    const reqSeq = ++this.#reqSeq;
    this.phase = 'saving';
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      await invoke<void>('save_snap', { slot: slot - 1 });
      if (reqSeq !== this.#reqSeq) return;
      const next = [...this.saved];
      const idx = slot - 1;
      if (idx >= 0 && idx < next.length) {
        next[idx] = true;
      }
      this.saved = next;
      this.error = null;
    } catch (err) {
      if (reqSeq !== this.#reqSeq) return;
      this.error = err instanceof Error ? err.message : String(err);
    } finally {
      if (reqSeq === this.#reqSeq) {
        this.phase = 'idle';
      }
    }
  }

  /**
   * Dispatch a `clear_snap` for the SnapBar `slot` (1-indexed) and
   * mark the slot as empty on success; if the cleared slot was the
   * active one, `activeSlot` flips to `null`.
   */
  async clear(slot: number): Promise<void> {
    const reqSeq = ++this.#reqSeq;
    this.phase = 'clearing';
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      await invoke<void>('clear_snap', { slot: slot - 1 });
      if (reqSeq !== this.#reqSeq) return;
      const next = [...this.saved];
      const idx = slot - 1;
      if (idx >= 0 && idx < next.length) {
        next[idx] = false;
      }
      this.saved = next;
      if (this.activeSlot === slot) {
        this.activeSlot = null;
      }
      this.error = null;
    } catch (err) {
      if (reqSeq !== this.#reqSeq) return;
      this.error = err instanceof Error ? err.message : String(err);
    } finally {
      if (reqSeq === this.#reqSeq) {
        this.phase = 'idle';
      }
    }
  }

  /** Reset the store to the no-snap baseline (test harness). */
  reset(): void {
    this.#reqSeq += 1;
    this.phase = 'idle';
    this.activeSlot = null;
    this.saved = Array.from({ length: SNAP_SLOT_COUNT }, () => false);
    this.error = null;
  }
}

export const snapStore = new SnapStore();

registerStateMachine('snap', () => ({
  state: snapStore.phase,
  activeSlot: snapStore.activeSlot,
  savedCount: snapStore.saved.filter(Boolean).length,
  error: snapStore.error,
}));
