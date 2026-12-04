// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const { invokeMock, isTauriMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  isTauriMock: vi.fn(() => false),
}));

vi.mock('@tauri-apps/api/core', () => ({
  invoke: invokeMock,
  isTauri: isTauriMock,
}));

import { GO_LIVE_ARM_WINDOW_MS, stageOutputStatusStore } from './stageOutputStatus.svelte';
import { inspectAllStateMachines } from '../state/diagnostics';

describe('stageOutputStatusStore', () => {
  beforeEach(() => {
    invokeMock.mockReset();
    isTauriMock.mockReturnValue(false);
    stageOutputStatusStore.reset();
  });

  afterEach(() => {
    stageOutputStatusStore.reset();
    vi.useRealTimers();
  });

  it('starts in deterministic initial state and registers in diagnostics', () => {
    expect(stageOutputStatusStore.snapshot).toEqual({
      stageOutput: { kind: 'closed', armedToOpenUntilMs: null },
      recorder: { kind: 'idle' },
      nativeOutput: 'unknown',
      recording: false,
      replay: 'idle',
      adaptivePending: false,
    });
    const machines = inspectAllStateMachines();
    expect(machines.stageOutputStatus).toEqual({
      state: 'unknown',
      stageOutput: 'closed',
      fullscreen: false,
      goLiveArmed: false,
      recorder: 'idle',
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

  it('enforces two-step GO LIVE arming, auto-disarm timer, and prevents double-open races', async () => {
    vi.useFakeTimers();
    isTauriMock.mockReturnValue(true);

    let resolveOpen!: (value: {
      open: boolean;
      fullscreen: boolean;
      width: number;
      height: number;
      native: boolean;
    }) => void;
    const openPromise = new Promise<{
      open: boolean;
      fullscreen: boolean;
      width: number;
      height: number;
      native: boolean;
    }>((resolve) => {
      resolveOpen = resolve;
    });
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'open_output_window') return openPromise;
      if (cmd === 'close_output_window') {
        return Promise.resolve({
          open: false,
          fullscreen: false,
          width: 0,
          height: 0,
          native: false,
        });
      }
      return Promise.reject(new Error(`unexpected ${cmd}`));
    });

    // First click arms to open and auto-disarms after GO_LIVE_ARM_WINDOW_MS.
    await stageOutputStatusStore.handleGoLiveClick();
    expect(stageOutputStatusStore.stageOutput.kind).toBe('closed');
    expect(stageOutputStatusStore.isGoLiveArmed).toBe(true);

    await vi.advanceTimersByTimeAsync(GO_LIVE_ARM_WINDOW_MS + 10);
    expect(stageOutputStatusStore.isGoLiveArmed).toBe(false);

    // Arm again, then confirm: transitions to `opening`; rapid second click is ignored.
    await stageOutputStatusStore.handleGoLiveClick();
    expect(stageOutputStatusStore.isGoLiveArmed).toBe(true);

    const openCall = stageOutputStatusStore.handleGoLiveClick();
    expect(stageOutputStatusStore.stageOutput).toEqual({ kind: 'opening' });
    expect(stageOutputStatusStore.isOutputBusy).toBe(true);

    // Concurrent click while opening must NOT trigger a second IPC call.
    await stageOutputStatusStore.handleGoLiveClick();
    await vi.advanceTimersByTimeAsync(0);
    expect(invokeMock).toHaveBeenCalledTimes(1);

    resolveOpen({ open: true, fullscreen: false, width: 1920, height: 1080, native: true });
    await openCall;

    expect(stageOutputStatusStore.stageOutput).toEqual({
      kind: 'open',
      fullscreen: false,
      native: true,
      armedToCloseUntilMs: null,
    });
    expect(stageOutputStatusStore.isNativeOutputLive).toBe(true);

    // Two-step close: arm then confirm.
    await stageOutputStatusStore.handleGoLiveClick();
    expect(stageOutputStatusStore.isGoLiveArmed).toBe(true);
    await stageOutputStatusStore.handleGoLiveClick();
    expect(stageOutputStatusStore.stageOutput).toEqual({
      kind: 'closed',
      armedToOpenUntilMs: null,
    });
    expect(stageOutputStatusStore.isNativeOutputLive).toBe(false);
  });

  it('prevents a stale recorder status poll from overwriting a fresh toggleRecording()', async () => {
    let resolvePoll!: (value: { state: 'idle'; is_recording: boolean }) => void;
    const stalePollPromise = new Promise<{ state: 'idle'; is_recording: boolean }>((resolve) => {
      resolvePoll = resolve;
    });

    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'get_recorder_status') return stalePollPromise;
      if (cmd === 'start_recording') {
        return Promise.resolve({ state: 'recording', is_recording: true });
      }
      return Promise.reject(new Error(`unexpected ${cmd}`));
    });

    // Start a slow poll (reqSeq = 1), then toggle recording (reqSeq = 2).
    const pollCall = stageOutputStatusStore.pollRecorderStatus();
    await stageOutputStatusStore.toggleRecording();
    expect(stageOutputStatusStore.recorder.kind).toBe('recording');
    expect(stageOutputStatusStore.isRecording).toBe(true);

    // Now the stale poll resolves with `is_recording: false` — must be ignored!
    resolvePoll({ state: 'idle', is_recording: false });
    await pollCall;

    expect(stageOutputStatusStore.recorder.kind).toBe('recording');
    expect(stageOutputStatusStore.isRecording).toBe(true);
  });

  it('shares a single reference-counted polling interval across consumers and cleans up on release', async () => {
    vi.useFakeTimers();
    let pollCount = 0;
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'get_recorder_status') {
        pollCount += 1;
        return Promise.resolve({ state: 'idle', is_recording: false });
      }
      return Promise.reject(new Error('unused'));
    });

    const releaseA = stageOutputStatusStore.acquirePolling();
    const releaseB = stageOutputStatusStore.acquirePolling();
    expect(pollCount).toBe(1);

    await vi.advanceTimersByTimeAsync(1050);
    expect(pollCount).toBe(2);

    releaseA();
    await vi.advanceTimersByTimeAsync(1050);
    expect(pollCount).toBe(3);

    releaseB();
    await vi.advanceTimersByTimeAsync(2100);
    expect(pollCount).toBe(3);
  });
});
