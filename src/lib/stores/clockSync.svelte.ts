// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity
//
// Live 24 PPQN MIDI Clock (`0xF8`) and multi-source tempo clock sync store.
// Polls `get_clock_sync_status` via a single ref-counted interval when running
// inside Tauri, guards out-of-order responses with a monotonic `#reqSeq`, and
// registers its explicit state machine with `src/lib/state/diagnostics.ts`.

import { isTauri } from '@tauri-apps/api/core';
import { untrack } from 'svelte';

import { getClockSyncStatus } from '../ipc/subsystems';
import { registerStateMachine } from '../state/diagnostics';

export const CLOCK_SYNC_POLL_INTERVAL_MS = 500;

export type ClockSyncMachine =
  | { readonly kind: 'idle' }
  | {
      readonly kind: 'polling';
      readonly activeSource: string;
      readonly bpm: number;
      readonly beatPhase: number;
    }
  | {
      readonly kind: 'locked';
      readonly activeSource: string;
      readonly bpm: number;
      readonly beatPhase: number;
    };

class ClockSyncStore {
  private state = $state<ClockSyncMachine>({ kind: 'idle' });

  #reqSeq = 0;
  #pollTimer: ReturnType<typeof setInterval> | null = null;
  #pollConsumers = 0;

  get machine(): ClockSyncMachine {
    return this.state;
  }

  get activeSource(): string {
    return this.state.kind === 'idle' ? 'Internal' : this.state.activeSource;
  }

  get bpm(): number {
    return this.state.kind === 'idle' ? 0 : this.state.bpm;
  }

  get beatPhase(): number {
    return this.state.kind === 'idle' ? 0 : this.state.beatPhase;
  }

  get isMidiClockLocked(): boolean {
    return this.activeSource.toLowerCase().includes('midi') && this.bpm > 0;
  }

  /**
   * Reference-counted polling loop shared across `MIDI.svelte` and
   * `TopBar.svelte`. Returns an idempotent release callback suitable for
   * Svelte `$effect` cleanup; stops the timer when the last consumer unmounts.
   */
  acquirePolling(intervalMs = CLOCK_SYNC_POLL_INTERVAL_MS): () => void {
    return untrack(() => {
      this.#pollConsumers += 1;
      if (this.#pollConsumers === 1) {
        const tick = (): void => {
          void this.refresh();
        };
        tick();
        this.#pollTimer = setInterval(tick, intervalMs);
      }
      let released = false;
      return () => {
        if (released) return;
        released = true;
        this.#pollConsumers = Math.max(0, this.#pollConsumers - 1);
        if (this.#pollConsumers === 0 && this.#pollTimer !== null) {
          clearInterval(this.#pollTimer);
          this.#pollTimer = null;
        }
      };
    });
  }

  /** Poll `get_clock_sync_status` once (no-op outside Tauri). */
  async refresh(): Promise<void> {
    if (typeof isTauri !== 'function' || !isTauri()) return;
    const reqSeq = ++this.#reqSeq;
    try {
      const status = await getClockSyncStatus();
      if (reqSeq !== this.#reqSeq) return;
      const activeSource = status.active_source;
      const bpm = Number.isFinite(status.bpm) ? status.bpm : 0;
      const beatPhase = Number.isFinite(status.beat_phase) ? status.beat_phase : 0;
      const locked = activeSource.toLowerCase().includes('midi') && bpm > 0;
      untrack(() => {
        this.state = {
          kind: locked ? 'locked' : 'polling',
          activeSource,
          bpm,
          beatPhase,
        };
      });
    } catch {
      // Swallow transient IPC or non-Tauri rejections; keep last known state.
    }
  }

  /** Reset store state and halt any active polling timer (test harness). */
  reset(): void {
    this.#reqSeq += 1;
    if (this.#pollTimer !== null) {
      clearInterval(this.#pollTimer);
      this.#pollTimer = null;
    }
    this.#pollConsumers = 0;
    untrack(() => {
      this.state = { kind: 'idle' };
    });
  }
}

export const clockSyncStore = new ClockSyncStore();

registerStateMachine('clockSync', () => ({
  state: clockSyncStore.machine.kind,
  activeSource: clockSyncStore.activeSource,
  bpm: clockSyncStore.bpm,
  midiLocked: clockSyncStore.isMidiClockLocked,
}));
