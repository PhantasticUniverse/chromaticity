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

const { invokeMock, isTauriMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  isTauriMock: vi.fn<() => boolean>(() => false),
}));

vi.mock('@tauri-apps/api/core', () => ({
  invoke: invokeMock,
  isTauri: isTauriMock,
}));

describe('playlistStore', () => {
  beforeEach(() => {
    invokeMock.mockReset();
    isTauriMock.mockReset();
    isTauriMock.mockReturnValue(false);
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

  it('setQuantizeToBeat(true) aligns cue advance to clockSyncStore.beatPhase and exposes PlaylistScheduleState', async () => {
    vi.useFakeTimers();
    isTauriMock.mockReturnValue(true);
    // 120 BPM => 500 ms beat period; beat_phase = 0.30 => 0.70 * 500 ms = 350 ms until next beat.
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'get_clock_sync_status') {
        return {
          active_source: 'MIDI Clock (0xF8)',
          bpm: 120,
          beat_phase: 0.3,
        };
      }
      return undefined;
    });

    const { clockSyncStore } = await import('./clockSync.svelte');
    const { playlistStore } = await import('./playlist.svelte');
    const { inspectAllStateMachines } = await import('../state');
    clockSyncStore.reset();
    await clockSyncStore.refresh();
    playlistStore.reset();

    expect(playlistStore.schedule.kind).toBe('idle');
    playlistStore.saveCue('festival-set-dusk', 1, { duration: '00:02' });
    playlistStore.setQuantizeToBeat(true);
    playlistStore.play({ cueIndex: 1, autoAdvance: true });

    expect(playlistStore.schedule.kind).toBe('cue_timer');
    expect((inspectAllStateMachines()['playlist'] as Record<string, unknown>)['schedule']).toBe(
      'cue_timer',
    );

    // Cue duration expires at 2_000 ms, entering awaiting_beat for 350 ms.
    vi.advanceTimersByTime(2_000);
    expect(playlistStore.activeCueIndex).toBe(1);
    expect(playlistStore.schedule.kind).toBe('awaiting_beat');
    expect((inspectAllStateMachines()['playlist'] as Record<string, unknown>)['schedule']).toBe(
      'awaiting_beat',
    );

    vi.advanceTimersByTime(349);
    expect(playlistStore.activeCueIndex).toBe(1);

    vi.advanceTimersByTime(1);
    expect(playlistStore.activeCueIndex).toBe(2);
    expect(playlistStore.schedule.kind).toBe('cue_timer');

    playlistStore.pause();
    expect(playlistStore.schedule.kind).toBe('idle');
    expect((inspectAllStateMachines()['playlist'] as Record<string, unknown>)['schedule']).toBe(
      'idle',
    );
    clockSyncStore.reset();
  });

  it('setQuantizeToBeat(true) falls back immediately to raw duration when BPM is 0 or unavailable', async () => {
    vi.useFakeTimers();

    const { audioSnapshotStore } = await import('./audioSnapshot.svelte');
    const { clockSyncStore } = await import('./clockSync.svelte');
    const { playlistStore } = await import('./playlist.svelte');
    clockSyncStore.reset();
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

  it('all 10 default FESTIVAL_SET_CUES resolve to real bundled scenes in BUNDLED_LIBRARY_CATALOG', async () => {
    const { BUNDLED_LIBRARY_CATALOG } = await import('../data/bundled-library-catalog');
    const { FESTIVAL_SET_CUES } = await import('../data/playlist-fixtures');

    expect(FESTIVAL_SET_CUES.length).toBe(10);
    for (const cue of FESTIVAL_SET_CUES) {
      const normalized = cue.scene.trim().toLowerCase();
      const match = BUNDLED_LIBRARY_CATALOG.find(
        (card) => card.id.toLowerCase() === normalized || card.title.toLowerCase() === normalized,
      );
      expect(
        match,
        `Cue ${cue.index} (${cue.name}) scene "${cue.scene}" must exist in catalog`,
      ).toBeDefined();
    }
  });

  it('loadCueScene loads the bundled scene and recalls numeric preset slots via presetStore', async () => {
    const { BUNDLED_LIBRARY_CATALOG } = await import('../data/bundled-library-catalog');
    const { FESTIVAL_SET_CUES } = await import('../data/playlist-fixtures');
    const { presetStore } = await import('./preset.svelte');
    const { playlistStore } = await import('./playlist.svelte');
    playlistStore.reset();
    presetStore.reset();

    const recallSpy = vi.spyOn(presetStore, 'recall').mockResolvedValue(undefined);
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'list_bundled_scene_packages') return [...BUNDLED_LIBRARY_CATALOG];
      if (cmd === 'load_scene') return { id: 'wind-carved-dunes', name: 'Wind-Carved Dunes' };
      return undefined;
    });

    // Cue with numeric preset slot -> recalls preset slot 3.
    const cue1 = FESTIVAL_SET_CUES[0]!;
    await playlistStore.loadCueScene({ ...cue1, preset: 3 });
    expect(recallSpy).toHaveBeenCalledWith(3);

    // Cue with named label preset ("default") -> does not call presetStore.recall.
    recallSpy.mockClear();
    await playlistStore.loadCueScene(cue1);
    expect(recallSpy).not.toHaveBeenCalled();

    // Cue with numeric controlPreset string ("slot 5") -> recalls preset slot 5.
    await playlistStore.loadCueScene({ ...cue1, controlPreset: 'slot 5' });
    expect(recallSpy).toHaveBeenCalledWith(5);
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

  it('registerStateMachine("playlist", ...) exposes schedule, quantizeToBeat, autoAdvance, and loop', async () => {
    const { playlistStore } = await import('./playlist.svelte');
    const { inspectAllStateMachines } = await import('../state');
    playlistStore.reset();

    playlistStore.setAutoAdvance(false);
    playlistStore.setQuantizeToBeat(true);
    playlistStore.setLoop(false);

    const snapshot = inspectAllStateMachines()['playlist'] as Record<string, unknown> | undefined;
    expect(snapshot).toBeDefined();
    expect(snapshot?.['schedule']).toBe('idle');
    expect(snapshot?.['autoAdvance']).toBe(false);
    expect(snapshot?.['quantizeToBeat']).toBe(true);
    expect(snapshot?.['loop']).toBe(false);
  });

  it('createPlaylist() creates unique persisted playlists and survives reload', async () => {
    const { PLAYLIST_LIST_STORAGE_KEY, playlistStore } = await import('./playlist.svelte');
    playlistStore.reset();

    const firstId = playlistStore.createPlaylist('Late Night Club');
    const secondId = playlistStore.createPlaylist('Late Night Club');

    expect(firstId).toBe('late-night-club');
    expect(secondId).toBe('late-night-club-2');
    expect(
      playlistStore.playlists.some((p) => p.id === firstId && p.name === 'Late Night Club'),
    ).toBe(true);
    expect(playlistStore.cuesFor(firstId)).toEqual([]);
    expect(localStorage.getItem(PLAYLIST_LIST_STORAGE_KEY)).toContain('Late Night Club');

    // Re-importing the module loads the persisted playlists from localStorage.
    vi.resetModules();
    const reloaded = await import('./playlist.svelte');
    expect(reloaded.playlistStore.playlists.some((p) => p.id === firstId)).toBe(true);
    expect(reloaded.playlistStore.playlists.some((p) => p.id === secondId)).toBe(true);
    reloaded.playlistStore.reset();
  });

  it('addCue() appends real scene cues with clean 1-based indexing and persists', async () => {
    const { PLAYLIST_CUES_STORAGE_KEY, playlistStore } = await import('./playlist.svelte');
    playlistStore.reset();

    const id = playlistStore.createPlaylist('Club Set');
    playlistStore.addCue(id, 'Kerr Holographic Orrery');
    playlistStore.addCue(id, 'Dyson Prismatic Lotus');

    const cues = playlistStore.cuesFor(id);
    expect(cues.length).toBe(2);
    expect(cues[0]?.index).toBe(1);
    expect(cues[0]?.scene).toBe('Kerr Holographic Orrery');
    expect(cues[1]?.index).toBe(2);
    expect(cues[1]?.scene).toBe('Dyson Prismatic Lotus');
    expect(localStorage.getItem(PLAYLIST_CUES_STORAGE_KEY)).toContain('Dyson Prismatic Lotus');
    playlistStore.reset();
  });

  it('moveCue() reorders cues up/down, re-indexes cleanly, preserves schedule state, and persists', async () => {
    vi.useFakeTimers();
    const { PLAYLIST_CUES_STORAGE_KEY, playlistStore } = await import('./playlist.svelte');
    playlistStore.reset();

    const id = playlistStore.createPlaylist('Order Test');
    playlistStore.addCue(id, 'Kerr Holographic Orrery');
    playlistStore.addCue(id, 'Dyson Prismatic Lotus');
    playlistStore.addCue(id, 'Cyber Torus Knot');

    // Start playback on cue 2 so schedule enters explicit `cue_timer` state.
    playlistStore.play({ playlistId: id, cueIndex: 2, autoAdvance: true });
    expect(playlistStore.schedule.kind).toBe('cue_timer');
    expect(playlistStore.activeCueIndex).toBe(2);

    // Move cue 2 up -> becomes index 1; activeCueIndex follows it; schedule preserved.
    playlistStore.moveCue(id, 2, 'up');
    expect(playlistStore.cuesFor(id).map((c) => [c.index, c.scene])).toEqual([
      [1, 'Dyson Prismatic Lotus'],
      [2, 'Kerr Holographic Orrery'],
      [3, 'Cyber Torus Knot'],
    ]);
    expect(playlistStore.activeCueIndex).toBe(1);
    expect(playlistStore.schedule.kind).toBe('cue_timer');

    // Boundary no-op: moving index 1 up does nothing.
    playlistStore.moveCue(id, 1, 'up');
    expect(playlistStore.cuesFor(id)[0]?.scene).toBe('Dyson Prismatic Lotus');

    // Move cue 2 down -> swaps with cue 3 and persists.
    playlistStore.moveCue(id, 2, 'down');
    expect(playlistStore.cuesFor(id).map((c) => [c.index, c.scene])).toEqual([
      [1, 'Dyson Prismatic Lotus'],
      [2, 'Cyber Torus Knot'],
      [3, 'Kerr Holographic Orrery'],
    ]);
    expect(localStorage.getItem(PLAYLIST_CUES_STORAGE_KEY)).toContain('Cyber Torus Knot');
    playlistStore.reset();
  });

  it('advanceActiveCue advances activeCueIndex, wraps on loop, updates cursor, and loads scene with fadeMs', async () => {
    const { BUNDLED_LIBRARY_CATALOG } = await import('../data/bundled-library-catalog');
    const { loadedSceneStore } = await import('./loadedScene.svelte');
    const { playlistStore } = await import('./playlist.svelte');
    playlistStore.reset();

    const loadSpy = vi.spyOn(loadedSceneStore, 'load').mockResolvedValue(null);
    const commands: Array<[string, unknown]> = [];
    invokeMock.mockImplementation(async (cmd: string, args?: unknown) => {
      commands.push([cmd, args]);
      if (cmd === 'list_bundled_scene_packages') return [...BUNDLED_LIBRARY_CATALOG];
      if (cmd === 'advance_playlist') return undefined;
      if (cmd === 'playlist_position') return 1;
      return undefined;
    });

    expect(playlistStore.activeCueIndex).toBe(1);
    await playlistStore.advanceActiveCue(1200);

    expect(playlistStore.activeCueIndex).toBe(2);
    expect(
      commands.some(
        ([cmd, args]) => cmd === 'advance_playlist' && JSON.stringify(args) === '{"step":1}',
      ),
    ).toBe(true);
    expect(loadSpy).toHaveBeenCalledWith(expect.any(String), { fadeMs: 1200 });

    // Wrapping to cue 1 when loop=true at the last cue.
    const cues = playlistStore.cuesFor(playlistStore.activePlaylistId);
    const lastIndex = cues[cues.length - 1]!.index;
    playlistStore.activeCueIndex = lastIndex;
    playlistStore.setLoop(true);
    loadSpy.mockClear();

    await playlistStore.advanceActiveCue(800);
    expect(playlistStore.activeCueIndex).toBe(1);
    expect(loadSpy).toHaveBeenCalledWith(expect.any(String), { fadeMs: 800 });

    // Does not wrap when loop=false at the last cue.
    playlistStore.activeCueIndex = lastIndex;
    playlistStore.setLoop(false);
    loadSpy.mockClear();

    await playlistStore.advanceActiveCue(800);
    expect(playlistStore.activeCueIndex).toBe(lastIndex);
    expect(loadSpy).not.toHaveBeenCalled();

    playlistStore.reset();
  });
});

describe('computeBeatQuantizeWaitMs', () => {
  it('computes bounded beat-phase waits from fractional beatPhase and falls back to 0 for invalid inputs', async () => {
    const { computeBeatQuantizeWaitMs, MAX_BEAT_QUANTIZE_WAIT_MS } =
      await import('./playlist.svelte');
    // 120 BPM => 500 ms period.
    expect(computeBeatQuantizeWaitMs(120, 0)).toBe(0);
    expect(computeBeatQuantizeWaitMs(120, 1)).toBe(0);
    expect(computeBeatQuantizeWaitMs(120, 0.3)).toBe(350);
    expect(computeBeatQuantizeWaitMs(120, 0.998)).toBe(1);
    expect(computeBeatQuantizeWaitMs(120, 2.3)).toBe(350);
    // Very slow BPM (15 BPM => 4000 ms period) clamps to MAX_BEAT_QUANTIZE_WAIT_MS.
    expect(computeBeatQuantizeWaitMs(15, 0.1)).toBe(MAX_BEAT_QUANTIZE_WAIT_MS);
    // Invalid / non-positive BPM or missing beatPhase falls back immediately.
    expect(computeBeatQuantizeWaitMs(0, 0.3)).toBe(0);
    expect(computeBeatQuantizeWaitMs(-90, 0.3)).toBe(0);
    expect(computeBeatQuantizeWaitMs(Number.NaN, 0.3)).toBe(0);
    expect(computeBeatQuantizeWaitMs(Number.POSITIVE_INFINITY, 0.3)).toBe(0);
    expect(computeBeatQuantizeWaitMs(null, 0.3)).toBe(0);
    expect(computeBeatQuantizeWaitMs(undefined, 0.3)).toBe(0);
    expect(computeBeatQuantizeWaitMs(120, null)).toBe(0);
    expect(computeBeatQuantizeWaitMs(120, undefined)).toBe(0);
    expect(computeBeatQuantizeWaitMs(120, Number.NaN)).toBe(0);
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
