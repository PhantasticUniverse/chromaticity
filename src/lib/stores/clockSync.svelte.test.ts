// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const { invokeMock, isTauriMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  isTauriMock: vi.fn<() => boolean>(() => false),
}));

vi.mock('@tauri-apps/api/core', () => ({
  invoke: invokeMock,
  isTauri: isTauriMock,
}));

import { clockSyncStore } from './clockSync.svelte';
import { inspectAllStateMachines } from '../state/diagnostics';

describe('clockSyncStore', () => {
  beforeEach(() => {
    invokeMock.mockReset();
    isTauriMock.mockReset();
    isTauriMock.mockReturnValue(false);
    clockSyncStore.reset();
    vi.useFakeTimers();
  });

  afterEach(() => {
    clockSyncStore.reset();
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it('starts idle and skips IPC when isTauri() is false', async () => {
    expect(clockSyncStore.machine).toEqual({ kind: 'idle' });
    expect(clockSyncStore.activeSource).toBe('Internal');
    expect(clockSyncStore.bpm).toBe(0);
    expect(clockSyncStore.beatPhase).toBe(0);
    expect(clockSyncStore.isMidiClockLocked).toBe(false);

    await clockSyncStore.refresh();

    expect(invokeMock).not.toHaveBeenCalled();
    expect(clockSyncStore.machine.kind).toBe('idle');
  });

  it('transitions idle -> polling (Internal) -> locked (MidiClock) -> polling', async () => {
    isTauriMock.mockReturnValue(true);

    invokeMock.mockResolvedValueOnce({
      active_source: 'Internal',
      bpm: 120,
      beat_phase: 0.25,
    });
    await clockSyncStore.refresh();
    expect(clockSyncStore.machine).toEqual({
      kind: 'polling',
      activeSource: 'Internal',
      bpm: 120,
      beatPhase: 0.25,
    });
    expect(clockSyncStore.isMidiClockLocked).toBe(false);

    invokeMock.mockResolvedValueOnce({
      active_source: 'MidiClock',
      bpm: 128.5,
      beat_phase: 0.5,
    });
    await clockSyncStore.refresh();
    expect(clockSyncStore.machine).toEqual({
      kind: 'locked',
      activeSource: 'MidiClock',
      bpm: 128.5,
      beatPhase: 0.5,
    });
    expect(clockSyncStore.isMidiClockLocked).toBe(true);
    expect(clockSyncStore.bpm).toBe(128.5);
    expect(clockSyncStore.beatPhase).toBe(0.5);

    // Zero BPM on MidiClock must not report locked.
    invokeMock.mockResolvedValueOnce({
      active_source: 'MidiClock',
      bpm: 0,
      beat_phase: 0,
    });
    await clockSyncStore.refresh();
    expect(clockSyncStore.machine.kind).toBe('polling');
    expect(clockSyncStore.isMidiClockLocked).toBe(false);
  });

  it('ref-counts acquirePolling() across multiple consumers and stops when last releases', async () => {
    isTauriMock.mockReturnValue(true);
    invokeMock.mockResolvedValue({
      active_source: 'MidiClock',
      bpm: 132,
      beat_phase: 0.1,
    });

    const releaseA = clockSyncStore.acquirePolling(500);
    const releaseB = clockSyncStore.acquirePolling(500);

    // Only one immediate poll when first consumer acquires.
    expect(invokeMock).toHaveBeenCalledTimes(1);
    expect(invokeMock).toHaveBeenCalledWith('get_clock_sync_status');

    await vi.advanceTimersByTimeAsync(500);
    expect(invokeMock).toHaveBeenCalledTimes(2);

    // Releasing consumer A keeps polling alive for consumer B (and double-release is safe).
    releaseA();
    releaseA();
    await vi.advanceTimersByTimeAsync(500);
    expect(invokeMock).toHaveBeenCalledTimes(3);

    // Releasing the last consumer halts the interval.
    releaseB();
    await vi.advanceTimersByTimeAsync(1500);
    expect(invokeMock).toHaveBeenCalledTimes(3);
  });

  it('rejects stale out-of-order refresh() responses via monotonic reqSeq', async () => {
    isTauriMock.mockReturnValue(true);
    let resolveFirst!: (val: { active_source: string; bpm: number; beat_phase: number }) => void;
    let callCount = 0;

    invokeMock.mockImplementation(() => {
      callCount += 1;
      if (callCount === 1) {
        return new Promise((resolve) => {
          resolveFirst = resolve;
        });
      }
      return Promise.resolve({
        active_source: 'MidiClock',
        bpm: 140,
        beat_phase: 0.75,
      });
    });

    const first = clockSyncStore.refresh();
    const second = clockSyncStore.refresh();
    await second;

    expect(clockSyncStore.isMidiClockLocked).toBe(true);
    expect(clockSyncStore.bpm).toBe(140);

    // First (stale) reply resolves later with Internal / 90 BPM — must be ignored.
    resolveFirst({ active_source: 'Internal', bpm: 90, beat_phase: 0.1 });
    await first;

    expect(clockSyncStore.isMidiClockLocked).toBe(true);
    expect(clockSyncStore.activeSource).toBe('MidiClock');
    expect(clockSyncStore.bpm).toBe(140);
  });

  it('registers clockSync in diagnostics snapshot', async () => {
    isTauriMock.mockReturnValue(true);
    invokeMock.mockResolvedValueOnce({
      active_source: 'MidiClock',
      bpm: 126,
      beat_phase: 0.4,
    });

    await clockSyncStore.refresh();

    expect(inspectAllStateMachines().clockSync).toEqual({
      state: 'locked',
      activeSource: 'MidiClock',
      bpm: 126,
      midiLocked: true,
    });
  });
});
