// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import {
  DEV_LOG_MAX_ENTRIES,
  DEV_LOG_PERSISTED_TAIL,
  DEV_MODE_BUFFER_STORAGE_KEY,
  DEV_MODE_ENABLED_STORAGE_KEY,
  devSessionLogStore,
  redactSensitiveDetail,
  type DevLogEntry,
} from './devSessionLog.svelte';
import { inspectAllStateMachines } from '../state/diagnostics';

describe('devSessionLogStore', () => {
  beforeEach(() => {
    vi.useRealTimers();
    devSessionLogStore.reset();
  });

  afterEach(() => {
    vi.useRealTimers();
    devSessionLogStore.reset();
  });

  it('starts off by default, registers as a state machine, and ignores record() while off', () => {
    expect(devSessionLogStore.state).toEqual({ kind: 'off' });
    expect(devSessionLogStore.isEnabled).toBe(false);
    expect(devSessionLogStore.entryCount).toBe(0);

    const ignored = devSessionLogStore.record('audio', 'audio.device.changed', {
      deviceId: 'built-in',
    });
    expect(ignored).toBeNull();
    expect(devSessionLogStore.entryCount).toBe(0);

    const machines = inspectAllStateMachines();
    expect(machines.devSessionLog).toEqual({
      kind: 'off',
      sessionId: null,
      startedAtIso: null,
      entryCount: 0,
    });
  });

  it('persists enable/disable/toggle, formats sessionId, and logs session.start with state machines', () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-12-05T14:09:08.000Z'));

    devSessionLogStore.enable();

    expect(devSessionLogStore.isEnabled).toBe(true);
    expect(devSessionLogStore.state).toEqual({
      kind: 'recording',
      sessionId: 'session-20261205T140908Z',
      startedAtIso: '2026-12-05T14:09:08.000Z',
    });
    expect(localStorage.getItem(DEV_MODE_ENABLED_STORAGE_KEY)).toBe('true');

    expect(devSessionLogStore.entries).toHaveLength(1);
    const startEntry = devSessionLogStore.entries[0];
    expect(startEntry).toBeDefined();
    expect(startEntry?.category).toBe('session');
    expect(startEntry?.event).toBe('session.start');
    expect(startEntry?.level).toBe('info');
    expect(startEntry?.elapsedMs).toBe(0);
    expect(startEntry?.detail?.stateMachines).toBeDefined();
    expect(
      (startEntry?.detail?.stateMachines as Record<string, unknown>)?.devSessionLog,
    ).toMatchObject({
      kind: 'recording',
      sessionId: 'session-20261205T140908Z',
    });

    // Calling enable() again while already recording is a no-op.
    devSessionLogStore.enable();
    expect(devSessionLogStore.entries).toHaveLength(1);

    vi.advanceTimersByTime(1500);
    devSessionLogStore.toggle();

    expect(devSessionLogStore.state).toEqual({ kind: 'off' });
    expect(devSessionLogStore.isEnabled).toBe(false);
    expect(localStorage.getItem(DEV_MODE_ENABLED_STORAGE_KEY)).toBe('false');
    expect(devSessionLogStore.entries).toHaveLength(2);
    expect(devSessionLogStore.entries[1]?.event).toBe('session.stop');
    expect(devSessionLogStore.entries[1]?.elapsedMs).toBe(1500);
  });

  it('recursively redacts sensitive keys such as streamKey and oauthToken', () => {
    const direct = redactSensitiveDetail({
      streamKey: 'live_123456_secretvalue',
      oauthToken: 'oauth:abcdef',
      nested: {
        api_secret: 'shh',
        password: 'hunter2',
        Authorization: 'Bearer xyz',
        safeValue: 42,
      },
      items: [{ clientSecret: 'top-secret', label: 'Twitch' }],
      channel: 'dj_chromaticity',
    });

    expect(direct).toEqual({
      streamKey: '[REDACTED]',
      oauthToken: '[REDACTED]',
      nested: {
        api_secret: '[REDACTED]',
        password: '[REDACTED]',
        Authorization: '[REDACTED]',
        safeValue: 42,
      },
      items: [{ clientSecret: '[REDACTED]', label: 'Twitch' }],
      channel: 'dj_chromaticity',
    });

    devSessionLogStore.enable();
    const entry = devSessionLogStore.record('stream', 'stream.start', {
      ingestUrl: 'rtmp://live.twitch.tv/app',
      streamKey: 'live_999_do_not_leak',
      chatConfig: {
        oauthToken: 'oauth:supersecret',
        channel: 'test_channel',
      },
    });

    expect(entry?.detail).toEqual({
      ingestUrl: 'rtmp://live.twitch.tv/app',
      streamKey: '[REDACTED]',
      chatConfig: {
        oauthToken: '[REDACTED]',
        channel: 'test_channel',
      },
    });

    const exported = devSessionLogStore.exportJson();
    expect(exported).not.toContain('live_999_do_not_leak');
    expect(exported).not.toContain('oauth:supersecret');
    expect(exported).toContain('[REDACTED]');
  });

  it('enforces the 2000-entry ring buffer cap and mirrors only the latest 250 entries to localStorage', () => {
    devSessionLogStore.enable();

    for (let i = 0; i < DEV_LOG_MAX_ENTRIES + 45; i++) {
      devSessionLogStore.record('scene', 'scene.tick', { index: i });
    }

    expect(devSessionLogStore.entryCount).toBe(DEV_LOG_MAX_ENTRIES);
    const first = devSessionLogStore.entries[0];
    const last = devSessionLogStore.entries[devSessionLogStore.entries.length - 1];
    // 1 initial session.start + (2000 + 45) ticks = 2046 total events -> seq 47..2046 kept.
    expect(first?.seq).toBe(47);
    expect(last?.seq).toBe(DEV_LOG_MAX_ENTRIES + 46);

    const persistedRaw = localStorage.getItem(DEV_MODE_BUFFER_STORAGE_KEY);
    expect(persistedRaw).not.toBeNull();
    const persisted = JSON.parse(persistedRaw ?? '[]') as DevLogEntry[];
    expect(persisted).toHaveLength(DEV_LOG_PERSISTED_TAIL);
    expect(persisted[0]?.seq).toBe(DEV_LOG_MAX_ENTRIES + 46 - DEV_LOG_PERSISTED_TAIL + 1);
    expect(persisted[persisted.length - 1]?.seq).toBe(DEV_LOG_MAX_ENTRIES + 46);
  });

  it('restores persisted buffer on startup for crash recovery and resumes recording when enabled', () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-12-05T15:00:00.000Z'));

    devSessionLogStore.enable();
    devSessionLogStore.record('audio', 'audio.input.selected', { id: 'ddj-flx10' });
    devSessionLogStore.record('output', 'output.opened', { monitor: 1 }, 'warn');

    // Simulate reload: snapshot persisted keys, wipe in-memory state, restore keys, and hydrate.
    const savedEnabled = localStorage.getItem(DEV_MODE_ENABLED_STORAGE_KEY);
    const savedBuffer = localStorage.getItem(DEV_MODE_BUFFER_STORAGE_KEY);
    devSessionLogStore.reset();
    expect(devSessionLogStore.entryCount).toBe(0);

    if (savedEnabled !== null) localStorage.setItem(DEV_MODE_ENABLED_STORAGE_KEY, savedEnabled);
    if (savedBuffer !== null) localStorage.setItem(DEV_MODE_BUFFER_STORAGE_KEY, savedBuffer);

    vi.setSystemTime(new Date('2026-12-05T15:05:00.000Z'));
    devSessionLogStore.hydrateFromStorage();

    expect(devSessionLogStore.isEnabled).toBe(true);
    expect(devSessionLogStore.state).toEqual({
      kind: 'recording',
      sessionId: 'session-20261205T150500Z',
      startedAtIso: '2026-12-05T15:05:00.000Z',
    });
    // 3 restored entries + 1 fresh session.start entry.
    expect(devSessionLogStore.entries).toHaveLength(4);
    expect(devSessionLogStore.entries[1]?.event).toBe('audio.input.selected');
    expect(devSessionLogStore.entries[2]?.event).toBe('output.opened');
    expect(devSessionLogStore.entries[3]?.event).toBe('session.start');
    expect(devSessionLogStore.entries[3]?.detail?.restoredEntryCount).toBe(3);
    expect(devSessionLogStore.entries[3]?.seq).toBe(4);
  });

  it('captures window error and unhandledrejection events while enabled and cleans up on disable', () => {
    devSessionLogStore.enable();

    const errEvent = new ErrorEvent('error', {
      message: 'WebGL context lost',
      filename: 'renderer.ts',
      lineno: 88,
      colno: 12,
    });
    window.dispatchEvent(errEvent);

    const rejectionEvent = new Event('unhandledrejection') as PromiseRejectionEvent;
    Object.defineProperty(rejectionEvent, 'reason', {
      value: new Error('IPC timeout'),
    });
    window.dispatchEvent(rejectionEvent);

    const errorEntries = devSessionLogStore.entries.filter((e) => e.category === 'error');
    expect(errorEntries).toHaveLength(2);
    expect(errorEntries[0]?.event).toBe('window.error');
    expect(errorEntries[0]?.level).toBe('error');
    expect(errorEntries[0]?.detail).toMatchObject({
      message: 'WebGL context lost',
      filename: 'renderer.ts',
      lineno: 88,
      colno: 12,
    });
    expect(errorEntries[1]?.event).toBe('window.unhandledrejection');
    expect(errorEntries[1]?.level).toBe('error');
    expect(errorEntries[1]?.detail?.reason).toMatchObject({
      name: 'Error',
      message: 'IPC timeout',
    });

    // After disable(), listeners must be removed so further window errors are not recorded.
    devSessionLogStore.disable();
    const countAfterDisable = devSessionLogStore.entryCount;
    window.dispatchEvent(new ErrorEvent('error', { message: 'Ignored after disable' }));
    expect(devSessionLogStore.entryCount).toBe(countAfterDisable);
  });

  it('builds a structured report, exports deterministic JSON, downloads, and clears cleanly', () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-12-05T16:30:00.000Z'));

    devSessionLogStore.enable();
    devSessionLogStore.record('midi', 'midi.device.connected', { name: 'DDJ-FLX10' }, 'info');
    devSessionLogStore.record('audio', 'audio.xrun', { droppedFrames: 2 }, 'warn');
    devSessionLogStore.record('recorder', 'recorder.error', { code: 'ENOSPC' }, 'error');

    const shellSnapshot = { audio_engine: { status: 'running' } };
    const report = devSessionLogStore.buildReport(shellSnapshot);

    expect(report.schemaVersion).toBe(1);
    expect(report.sessionId).toBe('session-20261205T163000Z');
    expect(report.startedAtIso).toBe('2026-12-05T16:30:00.000Z');
    expect(report.exportedAtIso).toBe('2026-12-05T16:30:00.000Z');
    expect(report.entryCount).toBe(4);
    expect(report.countsByLevel).toEqual({ info: 2, warn: 1, error: 1 });
    expect(report.shellStateMachines).toEqual(shellSnapshot);
    expect(report.frontendStateMachines.devSessionLog).toBeDefined();

    const jsonA = devSessionLogStore.exportJson(shellSnapshot);
    const jsonB = devSessionLogStore.exportJson(shellSnapshot);
    expect(jsonA).toBe(jsonB);
    expect(JSON.parse(jsonA)).toEqual(report);

    // Verify downloadReport triggers an anchor download with the expected filename.
    const createObjectURLSpy = vi
      .spyOn(URL, 'createObjectURL')
      .mockReturnValue('blob:chromaticity-test');
    const revokeObjectURLSpy = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
    const anchorClickSpy = vi
      .spyOn(HTMLAnchorElement.prototype, 'click')
      .mockImplementation(() => {});
    const createElementSpy = vi.spyOn(document, 'createElement');

    devSessionLogStore.downloadReport(shellSnapshot);

    expect(createObjectURLSpy).toHaveBeenCalledTimes(1);
    expect(anchorClickSpy).toHaveBeenCalledTimes(1);
    expect(revokeObjectURLSpy).toHaveBeenCalledWith('blob:chromaticity-test');
    const anchorResult = createElementSpy.mock.results.find(
      (res) => res.value instanceof HTMLAnchorElement,
    );
    expect((anchorResult?.value as HTMLAnchorElement | undefined)?.download).toBe(
      'chromaticity-session-20261205T163000Z.json',
    );

    createObjectURLSpy.mockRestore();
    revokeObjectURLSpy.mockRestore();
    anchorClickSpy.mockRestore();
    createElementSpy.mockRestore();

    devSessionLogStore.clear();
    expect(devSessionLogStore.entryCount).toBe(0);
    expect(localStorage.getItem(DEV_MODE_BUFFER_STORAGE_KEY)).toBeNull();
  });
});
