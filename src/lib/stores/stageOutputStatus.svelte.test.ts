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

import { devSessionLogStore } from './devSessionLog.svelte';
import {
  GO_LIVE_ARM_WINDOW_MS,
  RECORDING_QUALITY_STORAGE_KEY,
  stageOutputStatusStore,
} from './stageOutputStatus.svelte';
import { inspectAllStateMachines } from '../state/diagnostics';

describe('stageOutputStatusStore', () => {
  beforeEach(() => {
    invokeMock.mockReset();
    isTauriMock.mockReturnValue(false);
    stageOutputStatusStore.reset();
  });

  afterEach(() => {
    stageOutputStatusStore.reset();
    devSessionLogStore.reset();
    vi.useRealTimers();
  });

  it('starts in deterministic initial state and registers in diagnostics', () => {
    expect(stageOutputStatusStore.snapshot).toEqual({
      stageOutput: { kind: 'closed' },
      recorder: { kind: 'idle' },
      nativeOutput: 'unknown',
      recording: false,
      recordingQuality: {},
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
      recordingQuality: {},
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

  it('opens immediately on 1 click, prevents double-open races, and enforces 2-click 3s safety close', async () => {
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

    // 1-click immediate open: transitions directly to `opening`; rapid second click is ignored.
    const openCall = stageOutputStatusStore.handleOutputClick();
    expect(stageOutputStatusStore.stageOutput).toEqual({ kind: 'opening' });
    expect(stageOutputStatusStore.isOutputBusy).toBe(true);
    expect(stageOutputStatusStore.isGoLiveArmed).toBe(false);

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

    // First click while open arms safety close and auto-disarms after GO_LIVE_ARM_WINDOW_MS.
    await stageOutputStatusStore.handleOutputClick();
    expect(stageOutputStatusStore.stageOutput.kind).toBe('open');
    expect(stageOutputStatusStore.isGoLiveArmed).toBe(true);

    await vi.advanceTimersByTimeAsync(GO_LIVE_ARM_WINDOW_MS + 10);
    expect(stageOutputStatusStore.isGoLiveArmed).toBe(false);
    expect(stageOutputStatusStore.stageOutput.kind).toBe('open');

    // Two-step close: arm then confirm within 3s.
    await stageOutputStatusStore.handleGoLiveClick();
    expect(stageOutputStatusStore.isGoLiveArmed).toBe(true);
    await stageOutputStatusStore.handleGoLiveClick();
    expect(stageOutputStatusStore.stageOutput).toEqual({
      kind: 'closed',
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

  it('persists recordingQuality in localStorage and forwards it into start_recording IPC', async () => {
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'start_recording') {
        return Promise.resolve({ state: 'recording', is_recording: true });
      }
      return Promise.resolve({ state: 'idle', is_recording: false });
    });

    stageOutputStatusStore.setRecordingQuality({ crf: 18, fps: 60, audioBitrateKbps: 256 });
    expect(stageOutputStatusStore.recordingQuality).toEqual({
      crf: 18,
      fps: 60,
      audioBitrateKbps: 256,
    });
    expect(JSON.parse(localStorage.getItem(RECORDING_QUALITY_STORAGE_KEY) ?? '{}')).toEqual({
      crf: 18,
      fps: 60,
      audioBitrateKbps: 256,
    });

    await stageOutputStatusStore.toggleRecording();
    expect(invokeMock).toHaveBeenCalledWith('start_recording', {
      crf: 18,
      fps: 60,
      audioBitrateKbps: 256,
    });
    expect(stageOutputStatusStore.isRecording).toBe(true);
  });

  it('emits output and recorder lifecycle entries into devSessionLogStore when enabled', async () => {
    isTauriMock.mockReturnValue(true);
    devSessionLogStore.enable();
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'open_output_window') {
        return Promise.resolve({
          open: true,
          fullscreen: false,
          width: 1920,
          height: 1080,
          native: true,
        });
      }
      if (cmd === 'toggle_output_fullscreen') {
        return Promise.resolve({
          open: true,
          fullscreen: true,
          width: 1920,
          height: 1080,
          native: true,
        });
      }
      if (cmd === 'close_output_window') {
        return Promise.resolve({
          open: false,
          fullscreen: false,
          width: 0,
          height: 0,
          native: false,
        });
      }
      if (cmd === 'start_recording') {
        return Promise.resolve({ state: 'recording', is_recording: true, fragments_written: 1 });
      }
      if (cmd === 'stop_recording') {
        return Promise.resolve({ state: 'idle', is_recording: false, fragments_written: 5 });
      }
      if (cmd === 'set_replay_buffer_duration') {
        return Promise.resolve(30);
      }
      if (cmd === 'save_replay_buffer') {
        return Promise.resolve({
          path: '/tmp/replay.mp4',
          bytes_written: 1024,
          gop_count: 4,
          packet_count: 120,
          duration_90khz: 900_000,
        });
      }
      return Promise.reject(new Error(`unexpected ${cmd}`));
    });

    await stageOutputStatusStore.openOutput();
    await stageOutputStatusStore.toggleFullscreen();
    await stageOutputStatusStore.closeOutput();
    await stageOutputStatusStore.toggleRecording();
    expect(stageOutputStatusStore.recordingStartedAtMs).toBeTypeOf('number');
    await stageOutputStatusStore.toggleRecording();
    expect(stageOutputStatusStore.recordingStartedAtMs).toBeNull();
    await stageOutputStatusStore.setReplayDuration(30);
    await stageOutputStatusStore.saveReplay();

    const events = devSessionLogStore.entries.map((entry) => `${entry.category}:${entry.event}`);
    expect(events).toEqual(
      expect.arrayContaining([
        'output:output.open',
        'output:output.fullscreen',
        'output:output.close',
        'recorder:recorder.start',
        'recorder:recorder.stop',
        'recorder:replay.duration',
        'recorder:replay.save',
      ]),
    );
  });

  it('pauses and resumes recording without jumping elapsed time and logs recorder.pause/resume', async () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-12-05T15:00:00.000Z'));
    devSessionLogStore.enable();
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'start_recording') {
        return Promise.resolve({
          state: 'recording',
          is_recording: true,
          is_paused: false,
          fragments_written: 1,
        });
      }
      if (cmd === 'pause_recording') {
        return Promise.resolve({
          state: 'recording',
          is_recording: true,
          is_paused: true,
          fragments_written: 3,
        });
      }
      if (cmd === 'resume_recording') {
        return Promise.resolve({
          state: 'recording',
          is_recording: true,
          is_paused: false,
          fragments_written: 3,
        });
      }
      return Promise.reject(new Error(`unexpected ${cmd}`));
    });

    await stageOutputStatusStore.toggleRecording();
    expect(stageOutputStatusStore.isRecording).toBe(true);
    expect(stageOutputStatusStore.isRecordingPaused).toBe(false);

    vi.advanceTimersByTime(5_000);
    expect(stageOutputStatusStore.recordingElapsedMs(Date.now())).toBe(5_000);

    await stageOutputStatusStore.pauseRecording();
    expect(invokeMock).toHaveBeenCalledWith('pause_recording');
    expect(stageOutputStatusStore.isRecordingPaused).toBe(true);

    // Timer remains frozen across 10s while paused.
    vi.advanceTimersByTime(10_000);
    expect(stageOutputStatusStore.recordingElapsedMs(Date.now())).toBe(5_000);

    await stageOutputStatusStore.resumeRecording();
    expect(invokeMock).toHaveBeenCalledWith('resume_recording');
    expect(stageOutputStatusStore.isRecordingPaused).toBe(false);
    expect(stageOutputStatusStore.recordingElapsedMs(Date.now())).toBe(5_000);

    // Timer continues cleanly from 5s after resume.
    vi.advanceTimersByTime(3_000);
    expect(stageOutputStatusStore.recordingElapsedMs(Date.now())).toBe(8_000);

    const events = devSessionLogStore.entries.map((entry) => `${entry.category}:${entry.event}`);
    expect(events).toEqual(
      expect.arrayContaining(['recorder:recorder.pause', 'recorder:recorder.resume']),
    );
  });

  it('persists separate_audio_tracks in recordingQuality and forwards separateAudioTracks to start_recording', async () => {
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'start_recording') {
        return Promise.resolve({
          state: 'recording',
          is_recording: true,
          separate_audio_tracks: true,
        });
      }
      return Promise.resolve({ state: 'idle', is_recording: false });
    });

    stageOutputStatusStore.setRecordingQuality({ separate_audio_tracks: true });
    expect(stageOutputStatusStore.recordingQuality).toEqual({ separate_audio_tracks: true });
    expect(JSON.parse(localStorage.getItem(RECORDING_QUALITY_STORAGE_KEY) ?? '{}')).toEqual({
      separate_audio_tracks: true,
    });

    await stageOutputStatusStore.toggleRecording();
    expect(invokeMock).toHaveBeenCalledWith('start_recording', {
      separateAudioTracks: true,
    });
  });
});
