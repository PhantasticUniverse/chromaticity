// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity
//
// Wave 2.1 Lane A.4 + Phase 4 playlist IPC consumer store.
// Explicit `PlaylistPlaybackState` (`'stopped' | 'playing'`), real timed
// auto-advance playback engine with scene switching via `loadedSceneStore`,
// cue-list persistence, shuffle selection, and diagnostics registration.

import { audioSnapshotStore } from './audioSnapshot.svelte';
import { clockSyncStore } from './clockSync.svelte';
import { fetchBundledSceneCards } from './library';
import { loadedSceneStore } from './loadedScene.svelte';
import { presetStore } from './preset.svelte';
import { resolveSetlistRowToSceneId } from '../data/perform-setlist-resolver';
import {
  FESTIVAL_SET_CUES,
  PLAYLISTS,
  SCENE_OPTIONS,
  type CueFixture,
  type PlaylistFixture,
} from '../data/playlist-fixtures';
import { registerStateMachine } from '../state';

/** Longest crossfade a cue can ask for (matches the shell's limit). */
const MAX_CUE_FADE_MS = 30_000;

/**
 * The crossfade a cue asks for, in ms: its `crossfade` text (`'06.4s'`,
 * `'2s'`, `'1.5'`) when its transition is `fade`, otherwise 0 (a cut).
 * Unparseable text is a cut.
 */
export function cueFadeMs(cue: Pick<CueFixture, 'transition' | 'crossfade'>): number {
  if (cue.transition !== 'fade') return 0;
  const match = /^\s*(\d+(?:\.\d+)?)\s*s?\s*$/i.exec(cue.crossfade);
  if (!match?.[1]) return 0;
  return Math.min(MAX_CUE_FADE_MS, Math.round(Number.parseFloat(match[1]) * 1000));
}

export const PLAYLIST_CUES_STORAGE_KEY = 'chromaticity.playlist.cues.v1';
export const PLAYLIST_LIST_STORAGE_KEY = 'chromaticity.playlist.list.v1';

export type PlaylistPlaybackState = 'stopped' | 'playing';

export type PlaylistScheduleState =
  | { readonly kind: 'idle' }
  | { readonly kind: 'cue_timer'; readonly timerId: ReturnType<typeof setTimeout> }
  | { readonly kind: 'awaiting_beat'; readonly timerId: ReturnType<typeof setTimeout> };

export interface PlaylistPlayOptions {
  readonly playlistId?: string;
  readonly cueIndex?: number;
  readonly autoAdvance?: boolean;
  readonly quantizeToBeat?: boolean;
  readonly loop?: boolean;
}

type CueMap = Record<string, readonly CueFixture[]>;

const DEFAULT_CUE_DURATION_MS = 180_000;
const MIN_CUE_DURATION_MS = 1_000;

/** Upper bound on beat-quantized cue-advance wait after cue duration expiry. */
export const MAX_BEAT_QUANTIZE_WAIT_MS = 2_000;

/**
 * Compute milliseconds until the next beat boundary at `bpm` given a real
 * fractional `beatPhase` in `[0, 1)`. Returns `0` immediately when `bpm` is
 * invalid or `<= 0` or `beatPhase` is unavailable, and clamps waits to
 * `[0, MAX_BEAT_QUANTIZE_WAIT_MS]`.
 */
export function computeBeatQuantizeWaitMs(
  bpm: number | null | undefined,
  beatPhase: number | null | undefined,
): number {
  if (bpm === null || bpm === undefined || !Number.isFinite(bpm) || bpm <= 0) {
    return 0;
  }
  if (beatPhase === null || beatPhase === undefined || !Number.isFinite(beatPhase)) {
    return 0;
  }
  const beatPeriodMs = 60_000 / bpm;
  if (!Number.isFinite(beatPeriodMs) || beatPeriodMs <= 0) {
    return 0;
  }
  const normalizedPhase = ((beatPhase % 1) + 1) % 1;
  const remainingFraction = (1 - normalizedPhase) % 1;
  const remainingMs = remainingFraction * beatPeriodMs;
  return Math.min(MAX_BEAT_QUANTIZE_WAIT_MS, Math.max(0, Math.round(remainingMs)));
}

function readLiveBeatClock(): { readonly bpm: number; readonly beatPhase: number } | null {
  const clockBpm =
    Number.isFinite(clockSyncStore.bpm) && clockSyncStore.bpm > 0 ? clockSyncStore.bpm : 0;
  const audioSnap = audioSnapshotStore.snapshot;
  const audioBpm =
    audioSnap &&
    audioSnap.bpm_availability === 'Ready' &&
    Number.isFinite(audioSnap.bpm) &&
    audioSnap.bpm > 0
      ? audioSnap.bpm
      : 0;
  const effectiveBpm = clockBpm > 0 ? clockBpm : audioBpm;
  if (effectiveBpm <= 0) return null;
  const hasBeatPhase = clockSyncStore.bpm > 0 || clockSyncStore.isMidiClockLocked;
  return {
    bpm: effectiveBpm,
    beatPhase: hasBeatPhase ? clockSyncStore.beatPhase : 0,
  };
}

/**
 * Parse a numeric preset slot from `cue.preset` or `cue.controlPreset`
 * (e.g. `3`, `"3"`, `"preset:3"`, `"slot 3"`). Named label presets such as
 * `"default"` or `"Hard Techno"` return `null`.
 */
export function parseCuePresetId(cue: Pick<CueFixture, 'controlPreset' | 'preset'>): number | null {
  const raw = cue.preset !== undefined ? cue.preset : cue.controlPreset;
  if (typeof raw === 'number') {
    return Number.isSafeInteger(raw) && raw >= 0 ? raw : null;
  }
  const trimmed = raw.trim();
  const match = /^(?:(?:preset|slot)[:.\s-]*)?(\d+)$/i.exec(trimmed);
  if (!match?.[1]) return null;
  const parsed = Number.parseInt(match[1], 10);
  return Number.isSafeInteger(parsed) && parsed >= 0 ? parsed : null;
}

/**
 * Parse a `"MM:SS"` or `"HH:MM:SS"` cue duration string into milliseconds.
 * Returns `DEFAULT_CUE_DURATION_MS` if malformed; clamps to `>= 1000 ms`.
 */
export function parseCueDurationMs(duration: string): number {
  const parts = duration
    .trim()
    .split(':')
    .map((segment) => Number.parseInt(segment, 10));
  if (parts.some((n) => !Number.isFinite(n) || n < 0)) {
    return DEFAULT_CUE_DURATION_MS;
  }
  let totalSeconds = 0;
  if (parts.length === 2) {
    totalSeconds = (parts[0] ?? 0) * 60 + (parts[1] ?? 0);
  } else if (parts.length === 3) {
    totalSeconds = (parts[0] ?? 0) * 3600 + (parts[1] ?? 0) * 60 + (parts[2] ?? 0);
  } else {
    return DEFAULT_CUE_DURATION_MS;
  }
  return Math.max(MIN_CUE_DURATION_MS, totalSeconds * 1000);
}

function defaultPlaylists(): readonly PlaylistFixture[] {
  return PLAYLISTS.map((p) => ({ ...p }));
}

function loadPersistedPlaylists(): readonly PlaylistFixture[] {
  if (typeof localStorage === 'undefined') return defaultPlaylists();
  try {
    const raw = localStorage.getItem(PLAYLIST_LIST_STORAGE_KEY);
    if (!raw) return defaultPlaylists();
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return defaultPlaylists();
    const valid = parsed.filter(
      (item): item is PlaylistFixture =>
        typeof item === 'object' &&
        item !== null &&
        typeof (item as Record<string, unknown>).id === 'string' &&
        typeof (item as Record<string, unknown>).name === 'string',
    );
    return valid.length > 0 ? valid : defaultPlaylists();
  } catch {
    return defaultPlaylists();
  }
}

function slugifyPlaylistId(name: string, existingIds: ReadonlySet<string>): string {
  const base =
    name
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, '-')
      .replace(/^-+|-+$/g, '') || 'playlist';
  if (!existingIds.has(base)) return base;
  let suffix = 2;
  while (existingIds.has(`${base}-${suffix}`)) {
    suffix += 1;
  }
  return `${base}-${suffix}`;
}

function reindexCues(cues: readonly CueFixture[]): readonly CueFixture[] {
  return cues.map((cue, idx) => ({ ...cue, index: idx + 1 }));
}

function defaultCueMap(): CueMap {
  return {
    'festival-set-dusk': FESTIVAL_SET_CUES.map((c) => ({ ...c })),
  };
}

function loadPersistedCues(): CueMap {
  if (typeof localStorage === 'undefined') return defaultCueMap();
  try {
    const raw = localStorage.getItem(PLAYLIST_CUES_STORAGE_KEY);
    if (!raw) return defaultCueMap();
    const parsed: unknown = JSON.parse(raw);
    if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) {
      return defaultCueMap();
    }
    const entries = Object.entries(parsed as Record<string, unknown>);
    const valid: CueMap = {};
    for (const [playlistId, cues] of entries) {
      if (Array.isArray(cues)) {
        valid[playlistId] = cues as CueFixture[];
      }
    }
    return Object.keys(valid).length > 0 ? valid : defaultCueMap();
  } catch {
    return defaultCueMap();
  }
}

class PlaylistStore {
  /** Engine cursor position, defaulting to 0 before any advance. */
  position: number = $state(0);

  /** Explicit playback transport state (`'stopped' | 'playing'`). */
  playback: PlaylistPlaybackState = $state('stopped');

  /** Active playlist ID being driven by the playback engine. */
  activePlaylistId: string = $state('festival-set-dusk');

  /** Active cue index within `activePlaylistId`. */
  activeCueIndex: number = $state(1);

  /** Whether playback automatically advances to the next cue on duration expiry. */
  autoAdvance: boolean = $state(true);

  /** Whether auto-advance aligns cue changes to the next detected audio beat boundary. */
  quantizeToBeat: boolean = $state(false);

  /** Whether playback wraps back to the first cue after the final cue completes. */
  loop: boolean = $state(true);

  /** Persisted playlist directory. */
  playlists: readonly PlaylistFixture[] = $state(loadPersistedPlaylists());

  /** Persisted cue lists keyed by playlist id. */
  cuesByPlaylist: CueMap = $state(loadPersistedCues());

  /** Explicit timer scheduling state machine (`idle | cue_timer | awaiting_beat`). */
  schedule: PlaylistScheduleState = $state({ kind: 'idle' });

  cuesFor(playlistId: string): readonly CueFixture[] {
    return this.cuesByPlaylist[playlistId] ?? [];
  }

  createPlaylist(name: string): string {
    const trimmed = name.trim() || 'Untitled Playlist';
    const existingIds = new Set<string>([
      ...this.playlists.map((p) => p.id),
      ...Object.keys(this.cuesByPlaylist),
    ]);
    const id = slugifyPlaylistId(trimmed, existingIds);
    this.playlists = [...this.playlists, { id, name: trimmed }];
    this.cuesByPlaylist = { ...this.cuesByPlaylist, [id]: [] };
    this.#persist();
    return id;
  }

  addCue(playlistId: string, sceneTitle: string): void {
    const existing = this.cuesByPlaylist[playlistId] ?? [];
    const resolvedScene = sceneTitle.trim() || SCENE_OPTIONS[0] || 'Kerr Holographic Orrery';
    const nextCue: CueFixture = {
      index: existing.length + 1,
      name: resolvedScene,
      scene: resolvedScene,
      duration: '03:00',
      crossfade: '04.0s',
      transition: 'fade',
      cp1: [0.25, 0.1],
      cp2: [0.75, 0.9],
      snap: '1',
      controlPreset: 'default',
      trigger: 'auto',
    };
    const updated = reindexCues([...existing, nextCue]);
    this.cuesByPlaylist = { ...this.cuesByPlaylist, [playlistId]: updated };
    this.#persist();
  }

  moveCue(playlistId: string, index: number, direction: 'up' | 'down'): void {
    const existing = this.cuesByPlaylist[playlistId] ?? [];
    const pos = existing.findIndex((cue) => cue.index === index);
    if (pos < 0) return;
    const targetPos = direction === 'up' ? pos - 1 : pos + 1;
    if (targetPos < 0 || targetPos >= existing.length) return;

    const swapped = [...existing];
    const movingCue = swapped[pos];
    const neighborCue = swapped[targetPos];
    if (!movingCue || !neighborCue) return;
    swapped[pos] = neighborCue;
    swapped[targetPos] = movingCue;

    const reindexed = reindexCues(swapped);
    this.cuesByPlaylist = { ...this.cuesByPlaylist, [playlistId]: reindexed };

    if (this.activePlaylistId === playlistId) {
      if (this.activeCueIndex === movingCue.index) {
        this.activeCueIndex = targetPos + 1;
      } else if (this.activeCueIndex === neighborCue.index) {
        this.activeCueIndex = pos + 1;
      }
    }
    this.#persist();
  }

  saveCue(playlistId: string, index: number, patch: Partial<Omit<CueFixture, 'index'>>): void {
    const existing = this.cuesByPlaylist[playlistId] ?? [];
    const updated = existing.map((cue) => (cue.index === index ? { ...cue, ...patch } : cue));
    this.cuesByPlaylist = { ...this.cuesByPlaylist, [playlistId]: updated };
    this.#persist();
  }

  deleteCue(playlistId: string, index: number): void {
    const existing = this.cuesByPlaylist[playlistId] ?? [];
    const updated = existing.filter((cue) => cue.index !== index);
    this.cuesByPlaylist = { ...this.cuesByPlaylist, [playlistId]: updated };
    this.#persist();
  }

  async refresh(): Promise<void> {
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      const pos = await invoke<number>('playlist_position');
      this.position = pos;
    } catch {
      // Outside Tauri: preserve current cursor.
    }
  }

  async advance(step: number): Promise<void> {
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      await invoke<void>('advance_playlist', { step });
      await this.refresh();
    } catch {
      // Outside Tauri: preserve current cursor.
    }
  }

  async next(): Promise<void> {
    await this.advance(1);
  }

  async previous(): Promise<void> {
    await this.advance(-1);
  }

  /** Jump by a non-zero pseudo-random step within `cueCount` (falls back to +1 when <= 2). */
  async shuffle(cueCount = 8): Promise<void> {
    const span = Math.max(2, cueCount);
    const step = 1 + Math.floor(Math.random() * (span - 1));
    await this.advance(step);
  }

  /** Load the scene associated with `cue` into the runtime engine and recall its preset slot if numeric. */
  async loadCueScene(cue: CueFixture, fadeMsOverride?: number): Promise<void> {
    const resolvedFadeMs =
      fadeMsOverride !== undefined && Number.isFinite(fadeMsOverride)
        ? Math.min(MAX_CUE_FADE_MS, Math.max(0, Math.round(fadeMsOverride)))
        : cueFadeMs(cue);
    try {
      const cards = await fetchBundledSceneCards();
      const normalized = cue.scene.trim().toLowerCase();
      const directMatch = cards.find(
        (c) => c.id.toLowerCase() === normalized || c.title.toLowerCase() === normalized,
      );
      if (directMatch) {
        await loadedSceneStore.load(directMatch.path, { fadeMs: resolvedFadeMs });
      } else {
        const targetId = resolveSetlistRowToSceneId({ name: cue.scene, kind: '' });
        if (targetId !== null) {
          const card = cards.find((c) => c.id === targetId);
          if (card) {
            await loadedSceneStore.load(card.path, { fadeMs: resolvedFadeMs });
          }
        }
      }
    } catch {
      // Outside Tauri or scene unavailable: continue playback safely.
    }

    const presetId = parseCuePresetId(cue);
    if (presetId !== null) {
      try {
        await presetStore.recall(presetId);
      } catch {
        // Outside Tauri or preset unavailable: continue playback safely.
      }
    }
  }

  /**
   * Advance `activeCueIndex` within `activePlaylistId` (wrapping to cue 1 when `loop` is true),
   * advance the engine cursor via `advance(1)`, and load + crossfade the target cue scene.
   */
  async advanceActiveCue(fadeMs?: number): Promise<void> {
    const cues = this.cuesFor(this.activePlaylistId);
    if (cues.length === 0) return;

    const pos = cues.findIndex((c) => c.index === this.activeCueIndex);
    const nextPos = pos >= 0 ? pos + 1 : 0;
    let targetCue: CueFixture | undefined;
    if (nextPos < cues.length) {
      targetCue = cues[nextPos];
    } else if (this.loop) {
      targetCue = cues[0];
    } else {
      return;
    }
    if (!targetCue) return;

    this.activeCueIndex = targetCue.index;
    await this.advance(1);
    await this.loadCueScene(targetCue, fadeMs);
  }

  setAutoAdvance(enabled: boolean): void {
    this.autoAdvance = enabled;
    if (!enabled) {
      this.#clearSchedule();
      return;
    }
    if (this.playback === 'playing' && this.schedule.kind === 'idle') {
      const cues = this.cuesFor(this.activePlaylistId);
      const current = cues.find((c) => c.index === this.activeCueIndex) ?? cues[0];
      if (current) {
        this.#scheduleNextCue(current);
      }
    }
  }

  setQuantizeToBeat(enabled: boolean): void {
    this.quantizeToBeat = enabled;
    if (!enabled && this.schedule.kind === 'awaiting_beat') {
      this.#clearSchedule();
      if (this.playback === 'playing' && this.autoAdvance) {
        this.#advanceToNextCue();
      }
    }
  }

  setLoop(enabled: boolean): void {
    this.loop = enabled;
  }

  play(options?: PlaylistPlayOptions): void {
    if (options?.playlistId !== undefined) this.activePlaylistId = options.playlistId;
    if (options?.cueIndex !== undefined) this.activeCueIndex = options.cueIndex;
    if (options?.autoAdvance !== undefined) this.autoAdvance = options.autoAdvance;
    if (options?.quantizeToBeat !== undefined) this.quantizeToBeat = options.quantizeToBeat;
    if (options?.loop !== undefined) this.loop = options.loop;

    this.playback = 'playing';
    const cues = this.cuesFor(this.activePlaylistId);
    const current = cues.find((c) => c.index === this.activeCueIndex) ?? cues[0];
    if (current) {
      this.activeCueIndex = current.index;
      void this.loadCueScene(current);
      this.#scheduleNextCue(current);
    }
  }

  pause(): void {
    this.#clearSchedule();
    this.playback = 'stopped';
  }

  togglePlayback(options?: PlaylistPlayOptions): void {
    if (this.playback === 'playing') {
      this.pause();
    } else {
      this.play(options);
    }
  }

  reset(): void {
    this.#clearSchedule();
    this.position = 0;
    this.playback = 'stopped';
    this.activePlaylistId = 'festival-set-dusk';
    this.activeCueIndex = 1;
    this.autoAdvance = true;
    this.quantizeToBeat = false;
    this.loop = true;
    this.playlists = defaultPlaylists();
    this.cuesByPlaylist = defaultCueMap();
    if (typeof localStorage !== 'undefined') {
      try {
        localStorage.removeItem(PLAYLIST_CUES_STORAGE_KEY);
        localStorage.removeItem(PLAYLIST_LIST_STORAGE_KEY);
      } catch {
        // Ignore storage errors in restricted environments.
      }
    }
  }

  #clearSchedule(): void {
    if (this.schedule.kind !== 'idle') {
      clearTimeout(this.schedule.timerId);
      this.schedule = { kind: 'idle' };
    }
  }

  #advanceToNextCue(): void {
    const cues = this.cuesFor(this.activePlaylistId);
    if (cues.length === 0) {
      this.pause();
      return;
    }

    const pos = cues.findIndex((c) => c.index === this.activeCueIndex);
    const nextPos = pos >= 0 ? pos + 1 : 0;
    if (nextPos < cues.length) {
      const nextCue = cues[nextPos];
      if (!nextCue) return;
      this.activeCueIndex = nextCue.index;
      void this.advance(1);
      void this.loadCueScene(nextCue);
      this.#scheduleNextCue(nextCue);
    } else if (this.loop) {
      const firstCue = cues[0];
      if (!firstCue) return;
      this.activeCueIndex = firstCue.index;
      void this.advance(1);
      void this.loadCueScene(firstCue);
      this.#scheduleNextCue(firstCue);
    } else {
      this.pause();
    }
  }

  #scheduleNextCue(current: CueFixture): void {
    this.#clearSchedule();
    if (this.playback !== 'playing' || !this.autoAdvance) return;

    const delayMs = parseCueDurationMs(current.duration);
    const cueTimerId = setTimeout(() => {
      this.schedule = { kind: 'idle' };
      if (this.playback !== 'playing' || !this.autoAdvance) return;

      if (this.quantizeToBeat) {
        const beatClock = readLiveBeatClock();
        const quantizeWaitMs = beatClock
          ? computeBeatQuantizeWaitMs(beatClock.bpm, beatClock.beatPhase)
          : 0;
        if (quantizeWaitMs > 0) {
          const beatTimerId = setTimeout(() => {
            this.schedule = { kind: 'idle' };
            if (this.playback !== 'playing' || !this.autoAdvance) return;
            this.#advanceToNextCue();
          }, quantizeWaitMs);
          this.schedule = { kind: 'awaiting_beat', timerId: beatTimerId };
          return;
        }
      }

      this.#advanceToNextCue();
    }, delayMs);
    this.schedule = { kind: 'cue_timer', timerId: cueTimerId };
  }

  #persist(): void {
    if (typeof localStorage === 'undefined') return;
    try {
      localStorage.setItem(PLAYLIST_CUES_STORAGE_KEY, JSON.stringify(this.cuesByPlaylist));
      localStorage.setItem(PLAYLIST_LIST_STORAGE_KEY, JSON.stringify(this.playlists));
    } catch {
      // Ignore quota / private-mode errors.
    }
  }
}

export const playlistStore = new PlaylistStore();

registerStateMachine('playlist', () => ({
  playback: playlistStore.playback,
  schedule: playlistStore.schedule.kind,
  position: playlistStore.position,
  activePlaylistId: playlistStore.activePlaylistId,
  activeCueIndex: playlistStore.activeCueIndex,
  autoAdvance: playlistStore.autoAdvance,
  quantizeToBeat: playlistStore.quantizeToBeat,
  loop: playlistStore.loop,
  playlistCount: playlistStore.playlists.length,
}));
