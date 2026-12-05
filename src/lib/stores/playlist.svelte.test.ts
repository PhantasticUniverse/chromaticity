// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity
//
// Wave 2.1 Lane A.4 playlist store tests. Validates the
// `advance_playlist` + `playlist_position` invocation paths,
// reactive state propagation, and the no-Tauri-runtime swallow
// path. Engine-side cursor saturation at `i64::MAX` / `i64::MIN` is
// pinned in `engine/runtime/src/state.rs`; these tests stay on the
// store surface.
//
// `vi.hoisted` invoke-mock pattern per the
// `feedback_vitest_invoke_mock_hoisted.md` user-memory convention —
// hoisted `vi.mock` factories cannot reference module-scope `const`s.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const { invokeMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
}));

vi.mock('@tauri-apps/api/core', () => ({
  invoke: invokeMock,
}));

describe('playlistStore', () => {
  beforeEach(() => {
    invokeMock.mockReset();
    vi.resetModules();
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it('refresh() invokes playlist_position and stores the returned cursor', async () => {
    invokeMock.mockResolvedValueOnce(5);
    const { playlistStore } = await import('./playlist.svelte');
    playlistStore.reset();

    await playlistStore.refresh();

    expect(invokeMock).toHaveBeenCalledWith('playlist_position');
    expect(playlistStore.position).toBe(5);
  });

  it('advance() invokes advance_playlist with step then refreshes position', async () => {
    const calls: Array<[string, unknown]> = [];
    invokeMock.mockImplementation(async (cmd: string, args?: unknown) => {
      calls.push([cmd, args]);
      if (cmd === 'advance_playlist') return undefined;
      if (cmd === 'playlist_position') return 4;
      throw new Error(`unhandled-${cmd}`);
    });
    const { playlistStore } = await import('./playlist.svelte');
    playlistStore.reset();

    await playlistStore.advance(3);

    expect(calls.length).toBe(2);
    expect(calls[0]).toEqual(['advance_playlist', { step: 3 }]);
    expect(calls[1]?.[0]).toBe('playlist_position');
    expect(playlistStore.position).toBe(4);
  });

  it('next() advances by +1 and reflects the engine read-back', async () => {
    const calls: Array<[string, unknown]> = [];
    invokeMock.mockImplementation(async (cmd: string, args?: unknown) => {
      calls.push([cmd, args]);
      if (cmd === 'advance_playlist') return undefined;
      if (cmd === 'playlist_position') return 1;
      throw new Error(`unhandled-${cmd}`);
    });
    const { playlistStore } = await import('./playlist.svelte');
    playlistStore.reset();

    await playlistStore.next();

    expect(calls[0]).toEqual(['advance_playlist', { step: 1 }]);
    expect(playlistStore.position).toBe(1);
  });

  it('previous() advances by -1 and reflects the engine read-back', async () => {
    const calls: Array<[string, unknown]> = [];
    invokeMock.mockImplementation(async (cmd: string, args?: unknown) => {
      calls.push([cmd, args]);
      if (cmd === 'advance_playlist') return undefined;
      if (cmd === 'playlist_position') return -1;
      throw new Error(`unhandled-${cmd}`);
    });
    const { playlistStore } = await import('./playlist.svelte');
    playlistStore.reset();

    await playlistStore.previous();

    expect(calls[0]).toEqual(['advance_playlist', { step: -1 }]);
    expect(playlistStore.position).toBe(-1);
  });

  it('refresh() swallows invoke rejection (no Tauri runtime) and leaves position unchanged', async () => {
    invokeMock.mockRejectedValueOnce(new Error('not running in tauri'));
    const { playlistStore } = await import('./playlist.svelte');
    playlistStore.reset();

    await expect(playlistStore.refresh()).resolves.toBeUndefined();
    expect(playlistStore.position).toBe(0);
  });

  it('advance() swallows invoke rejection and leaves position unchanged', async () => {
    invokeMock.mockRejectedValueOnce(new Error('not running in tauri'));
    const { playlistStore } = await import('./playlist.svelte');
    playlistStore.reset();

    await expect(playlistStore.advance(2)).resolves.toBeUndefined();
    expect(playlistStore.position).toBe(0);
  });

  it('reset() returns position and automation flags to baseline and clears timers', async () => {
    vi.useFakeTimers();
    invokeMock.mockResolvedValueOnce(8);
    const { playlistStore } = await import('./playlist.svelte');
    playlistStore.reset();
    await playlistStore.refresh();
    expect(playlistStore.position).toBe(8);

    playlistStore.saveCue('festival-set-dusk', 1, { duration: '00:02' });
    playlistStore.setQuantizeToBeat(true);
    playlistStore.setLoop(false);
    playlistStore.play({ cueIndex: 1, autoAdvance: true });

    playlistStore.reset();

    expect(playlistStore.position).toBe(0);
    expect(playlistStore.playback).toBe('stopped');
    expect(playlistStore.autoAdvance).toBe(true);
    expect(playlistStore.quantizeToBeat).toBe(false);
    expect(playlistStore.loop).toBe(true);

    // Pending timer must have been cancelled on reset.
    vi.advanceTimersByTime(5_000);
    expect(playlistStore.activeCueIndex).toBe(1);
    expect(playlistStore.playback).toBe('stopped');
  });

  it('setAutoAdvance(false) cancels pending timer while keeping playback playing, and setAutoAdvance(true) reschedules', async () => {
    vi.useFakeTimers();
    const { playlistStore } = await import('./playlist.svelte');
    playlistStore.reset();
    playlistStore.saveCue('festival-set-dusk', 1, { duration: '00:02' });

    playlistStore.play({ cueIndex: 1, autoAdvance: true });
    expect(playlistStore.playback).toBe('playing');
    expect(playlistStore.activeCueIndex).toBe(1);

    playlistStore.setAutoAdvance(false);
    expect(playlistStore.autoAdvance).toBe(false);
    expect(playlistStore.playback).toBe('playing');

    vi.advanceTimersByTime(5_000);
    expect(playlistStore.activeCueIndex).toBe(1);
    expect(playlistStore.playback).toBe('playing');

    playlistStore.setAutoAdvance(true);
    expect(playlistStore.autoAdvance).toBe(true);
    vi.advanceTimersByTime(2_000);
    expect(playlistStore.activeCueIndex).toBe(2);

    playlistStore.pause();
  });

  it('setQuantizeToBeat(true) aligns cue advance to the next beat boundary when BPM is ready', async () => {
    vi.useFakeTimers();
    // 120 BPM => 500 ms beat period. Starting at 10_150 ms + 2_000 ms cue
    // expires at 12_150 ms, which is 350 ms before the 12_500 ms beat boundary.
    vi.setSystemTime(10_150);

    const { audioSnapshotStore } = await import('./audioSnapshot.svelte');
    const { playlistStore } = await import('./playlist.svelte');
    playlistStore.reset();
    audioSnapshotStore.snapshot = {
      bpm: 120,
      bpm_availability: 'Ready',
      rms: 0.4,
      peak: 0.8,
      fft_bands: [0, 0, 0, 0, 0, 0, 0, 0],
      fft_availability: 'Ready',
      degraded: false,
    };
    playlistStore.saveCue('festival-set-dusk', 1, { duration: '00:02' });
    playlistStore.setQuantizeToBeat(true);
    playlistStore.play({ cueIndex: 1, autoAdvance: true });

    // Cue duration expires at 2_000 ms, but beat boundary is 350 ms away.
    vi.advanceTimersByTime(2_000);
    expect(playlistStore.activeCueIndex).toBe(1);

    vi.advanceTimersByTime(349);
    expect(playlistStore.activeCueIndex).toBe(1);

    vi.advanceTimersByTime(1);
    expect(playlistStore.activeCueIndex).toBe(2);

    playlistStore.pause();
    audioSnapshotStore.snapshot = null;
  });

  it('setQuantizeToBeat(true) falls back immediately to raw duration when BPM is 0 or unavailable', async () => {
    vi.useFakeTimers();
    vi.setSystemTime(10_150);

    const { audioSnapshotStore } = await import('./audioSnapshot.svelte');
    const { playlistStore } = await import('./playlist.svelte');
    playlistStore.reset();
    audioSnapshotStore.snapshot = {
      bpm: 0,
      bpm_availability: 'Ready',
      rms: 0,
      peak: 0,
      fft_bands: [0, 0, 0, 0, 0, 0, 0, 0],
      fft_availability: 'Ready',
      degraded: false,
    };
    playlistStore.saveCue('festival-set-dusk', 1, { duration: '00:02' });
    playlistStore.setQuantizeToBeat(true);
    playlistStore.play({ cueIndex: 1, autoAdvance: true });

    vi.advanceTimersByTime(2_000);
    expect(playlistStore.activeCueIndex).toBe(2);

    playlistStore.pause();
    audioSnapshotStore.snapshot = null;
  });

  it('setLoop(false) pauses after the final cue whereas setLoop(true) wraps to cue 1', async () => {
    vi.useFakeTimers();
    const { playlistStore } = await import('./playlist.svelte');
    playlistStore.reset();
    const cues = playlistStore.cuesFor('festival-set-dusk');
    const lastCue = cues[cues.length - 1];
    expect(lastCue).toBeDefined();
    if (!lastCue) return;
    playlistStore.saveCue('festival-set-dusk', lastCue.index, { duration: '00:02' });

    playlistStore.setLoop(true);
    playlistStore.play({ cueIndex: lastCue.index, autoAdvance: true });
    vi.advanceTimersByTime(2_000);
    expect(playlistStore.playback).toBe('playing');
    expect(playlistStore.activeCueIndex).toBe(cues[0]?.index);
    playlistStore.pause();

    playlistStore.setLoop(false);
    playlistStore.play({ cueIndex: lastCue.index, autoAdvance: true });
    vi.advanceTimersByTime(2_000);
    expect(playlistStore.playback).toBe('stopped');
    expect(playlistStore.activeCueIndex).toBe(lastCue.index);
  });

  it('registerStateMachine("playlist", ...) exposes quantizeToBeat alongside autoAdvance and loop', async () => {
    const { playlistStore } = await import('./playlist.svelte');
    const { inspectAllStateMachines } = await import('../state');
    playlistStore.reset();

    playlistStore.setAutoAdvance(false);
    playlistStore.setQuantizeToBeat(true);
    playlistStore.setLoop(false);

    const snapshot = inspectAllStateMachines()['playlist'] as Record<string, unknown> | undefined;
    expect(snapshot).toBeDefined();
    expect(snapshot?.['autoAdvance']).toBe(false);
    expect(snapshot?.['quantizeToBeat']).toBe(true);
    expect(snapshot?.['loop']).toBe(false);
  });
});

describe('computeBeatQuantizeWaitMs', () => {
  it('computes bounded beat-boundary waits and falls back to 0 for invalid BPM', async () => {
    const { computeBeatQuantizeWaitMs, MAX_BEAT_QUANTIZE_WAIT_MS } =
      await import('./playlist.svelte');
    // 120 BPM => 500 ms period.
    expect(computeBeatQuantizeWaitMs(120, 1_000)).toBe(0);
    expect(computeBeatQuantizeWaitMs(120, 1_150)).toBe(350);
    expect(computeBeatQuantizeWaitMs(120, 1_499)).toBe(1);
    // Very slow BPM (15 BPM => 4000 ms period) clamps to MAX_BEAT_QUANTIZE_WAIT_MS.
    expect(computeBeatQuantizeWaitMs(15, 100)).toBe(MAX_BEAT_QUANTIZE_WAIT_MS);
    // Invalid / non-positive BPM falls back immediately.
    expect(computeBeatQuantizeWaitMs(0, 1_150)).toBe(0);
    expect(computeBeatQuantizeWaitMs(-90, 1_150)).toBe(0);
    expect(computeBeatQuantizeWaitMs(Number.NaN, 1_150)).toBe(0);
    expect(computeBeatQuantizeWaitMs(Number.POSITIVE_INFINITY, 1_150)).toBe(0);
    expect(computeBeatQuantizeWaitMs(null, 1_150)).toBe(0);
    expect(computeBeatQuantizeWaitMs(undefined, 1_150)).toBe(0);
  });
});

describe('cueFadeMs', () => {
  it('reads a fade cue crossfade and cuts otherwise', async () => {
    const { cueFadeMs } = await import('./playlist.svelte');
    expect(cueFadeMs({ transition: 'fade', crossfade: '06.4s' })).toBe(6400);
    expect(cueFadeMs({ transition: 'fade', crossfade: '2' })).toBe(2000);
    expect(cueFadeMs({ transition: 'fade', crossfade: '90s' })).toBe(30_000);
    expect(cueFadeMs({ transition: 'cut', crossfade: '06.4s' })).toBe(0);
    expect(cueFadeMs({ transition: 'fade', crossfade: '4 bars' })).toBe(0);
  });
});
