// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

import { beforeEach, describe, expect, it } from 'vitest';

import { stageOutputStatusStore } from './stageOutputStatus.svelte';
import { inspectAllStateMachines } from '../state/diagnostics';

describe('stageOutputStatusStore', () => {
  beforeEach(() => {
    stageOutputStatusStore.reset();
  });

  it('starts in deterministic initial state and registers in diagnostics', () => {
    expect(stageOutputStatusStore.snapshot).toEqual({
      nativeOutput: 'unknown',
      recording: false,
      replay: 'idle',
      adaptivePending: false,
    });
    const machines = inspectAllStateMachines();
    expect(machines.stageOutputStatus).toEqual({
      state: 'unknown',
      recording: false,
      replay: 'idle',
      adaptivePending: false,
    });
  });

  it('transitions native output, recording, replay, and adaptive flags cleanly', () => {
    stageOutputStatusStore.setNativeOutputLive(true);
    stageOutputStatusStore.setRecording(true);
    stageOutputStatusStore.setReplay('saving');
    stageOutputStatusStore.setAdaptivePending(true);

    expect(stageOutputStatusStore.isNativeOutputLive).toBe(true);
    expect(stageOutputStatusStore.isRecording).toBe(true);
    expect(stageOutputStatusStore.replay).toBe('saving');
    expect(stageOutputStatusStore.isAdaptivePending).toBe(true);

    stageOutputStatusStore.setReplay('saved');
    stageOutputStatusStore.setNativeOutputLive(false);
    expect(stageOutputStatusStore.nativeOutput).toBe('closed');
    expect(stageOutputStatusStore.replay).toBe('saved');
  });
});
