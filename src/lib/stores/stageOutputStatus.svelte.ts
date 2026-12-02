// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

/**
 * Explicit state machine tracking the live stage output window, active local
 * recording, rolling replay save status, and adaptive-scaling IPC transitions.
 *
 * Replaces scattered view-local booleans in `Mix.svelte` and registers with
 * `src/lib/state/diagnostics.ts` so both developers and agents can inspect
 * broadcast/output readiness deterministically via `inspectAllStateMachines()`.
 */

import { untrack } from 'svelte';

import { registerStateMachine } from '../state/diagnostics';

export type NativeOutputState = 'unknown' | 'live' | 'closed';
export type ReplaySaveState = 'idle' | 'saving' | 'saved' | 'preview';

export interface StageOutputSnapshot {
  readonly nativeOutput: NativeOutputState;
  readonly recording: boolean;
  readonly replay: ReplaySaveState;
  readonly adaptivePending: boolean;
}

class StageOutputStatusStore {
  private nativeOutputState = $state<NativeOutputState>('unknown');
  private recordingState = $state<boolean>(false);
  private replayState = $state<ReplaySaveState>('idle');
  private adaptivePendingState = $state<boolean>(false);

  constructor() {
    registerStateMachine('stageOutputStatus', () => ({
      state: this.nativeOutputState,
      recording: this.recordingState,
      replay: this.replayState,
      adaptivePending: this.adaptivePendingState,
    }));
  }

  get nativeOutput(): NativeOutputState {
    return this.nativeOutputState;
  }

  get isNativeOutputLive(): boolean {
    return this.nativeOutputState === 'live';
  }

  get isRecording(): boolean {
    return this.recordingState;
  }

  get replay(): ReplaySaveState {
    return this.replayState;
  }

  get isAdaptivePending(): boolean {
    return this.adaptivePendingState;
  }

  get snapshot(): StageOutputSnapshot {
    return {
      nativeOutput: this.nativeOutputState,
      recording: this.recordingState,
      replay: this.replayState,
      adaptivePending: this.adaptivePendingState,
    };
  }

  setNativeOutputLive(live: boolean): void {
    untrack(() => {
      this.nativeOutputState = live ? 'live' : 'closed';
    });
  }

  setRecording(active: boolean): void {
    untrack(() => {
      this.recordingState = active;
    });
  }

  setReplay(next: ReplaySaveState): void {
    untrack(() => {
      this.replayState = next;
    });
  }

  setAdaptivePending(pending: boolean): void {
    untrack(() => {
      this.adaptivePendingState = pending;
    });
  }

  reset(): void {
    untrack(() => {
      this.nativeOutputState = 'unknown';
      this.recordingState = false;
      this.replayState = 'idle';
      this.adaptivePendingState = false;
    });
  }
}

export const stageOutputStatusStore = new StageOutputStatusStore();
