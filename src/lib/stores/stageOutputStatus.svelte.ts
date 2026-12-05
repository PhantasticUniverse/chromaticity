// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

/**
 * Single explicit state-machine source of truth for:
 * - `StageOutputMachine`: live stage output window with 1-click immediate open
 *   and 2-click 3 s safety arm-to-close confirmation timer
 *   (`closed | opening | open | closing`).
 * - `RecorderMachine`: crash-safe fMP4 recorder lifecycle with monotonic
 *   `reqSeq` (`idle | starting | recording | stopping`) so stale 1 s polls
 *   never overwrite fresh operator toggles.
 * - Rolling replay save status and adaptive-scaling IPC transitions.
 *
 * Consumed by `TopBar.svelte`, `Mix.svelte`, and `SceneCanvas.svelte`
 * (retiring the legacy `chromaticity:recording-change` `CustomEvent` and
 * duplicate 1 s poll loops), and registered with `src/lib/state/diagnostics.ts`
 * so both developers and agents can inspect output/recording readiness
 * deterministically via `inspectAllStateMachines()`.
 */

import { isTauri } from '@tauri-apps/api/core';
import { untrack } from 'svelte';

import { devSessionLogStore } from './devSessionLog.svelte';
import {
  closeOutputWindow,
  getOutputWindowStatus,
  openOutputWindow,
  toggleOutputFullscreen,
  type OutputWindowStatus,
} from '../ipc/output';
import {
  getRecorderStatus,
  pauseRecording as pauseRecordingIpc,
  resumeRecording as resumeRecordingIpc,
  saveReplayBuffer,
  setReplayBufferDuration,
  startRecording,
  stopRecording,
  type RecordingQualityOptions,
  type ReplaySaveResultDto,
} from '../ipc/recorder';
import { registerStateMachine } from '../state/diagnostics';

export const GO_LIVE_ARM_WINDOW_MS = 3000;
export const STAGE_OUTPUT_POLL_INTERVAL_MS = 1000;
export const RECORDING_QUALITY_STORAGE_KEY = 'chromaticity.recordingQuality.v1';
export const DEFAULT_REPLAY_DURATION_SECS = 15;

function sanitizeRecordingQuality(raw: unknown): RecordingQualityOptions {
  if (!raw || typeof raw !== 'object') return {};
  const obj = raw as Record<string, unknown>;
  const next: {
    crf?: number;
    videoBitrateKbps?: number;
    audioBitrateKbps?: number;
    width?: number;
    height?: number;
    fps?: number;
    separate_audio_tracks?: boolean;
  } = {};
  if (typeof obj.crf === 'number' && Number.isFinite(obj.crf)) next.crf = obj.crf;
  if (typeof obj.videoBitrateKbps === 'number' && Number.isFinite(obj.videoBitrateKbps)) {
    next.videoBitrateKbps = obj.videoBitrateKbps;
  }
  if (typeof obj.audioBitrateKbps === 'number' && Number.isFinite(obj.audioBitrateKbps)) {
    next.audioBitrateKbps = obj.audioBitrateKbps;
  }
  if (typeof obj.width === 'number' && Number.isFinite(obj.width)) next.width = obj.width;
  if (typeof obj.height === 'number' && Number.isFinite(obj.height)) next.height = obj.height;
  if (typeof obj.fps === 'number' && Number.isFinite(obj.fps)) next.fps = obj.fps;
  if (typeof obj.separate_audio_tracks === 'boolean') {
    next.separate_audio_tracks = obj.separate_audio_tracks;
  }
  return next;
}

function loadPersistedRecordingQuality(): RecordingQualityOptions {
  if (typeof localStorage === 'undefined') return {};
  try {
    const raw = localStorage.getItem(RECORDING_QUALITY_STORAGE_KEY);
    if (!raw) return {};
    return sanitizeRecordingQuality(JSON.parse(raw));
  } catch {
    return {};
  }
}

function persistRecordingQuality(quality: RecordingQualityOptions): void {
  if (typeof localStorage === 'undefined') return;
  try {
    localStorage.setItem(RECORDING_QUALITY_STORAGE_KEY, JSON.stringify(quality));
  } catch {
    // Ignore storage quota / private-mode restrictions.
  }
}

export type NativeOutputState = 'unknown' | 'live' | 'closed';
export type ReplaySaveState = 'idle' | 'saving' | 'saved' | 'preview';

export type StageOutputMachine =
  | { readonly kind: 'closed' }
  | { readonly kind: 'opening' }
  | {
      readonly kind: 'open';
      readonly fullscreen: boolean;
      readonly native: boolean;
      readonly armedToCloseUntilMs: number | null;
    }
  | { readonly kind: 'closing' };

export type RecorderMachine =
  | { readonly kind: 'idle' }
  | { readonly kind: 'starting'; readonly reqSeq: number }
  | {
      readonly kind: 'recording';
      readonly reqSeq: number;
      readonly startedAtMs: number;
      readonly fragmentsWritten: number;
      readonly paused: boolean;
      readonly pausedAccumulatedMs: number;
      readonly pausedAtMs: number | null;
    }
  | { readonly kind: 'stopping'; readonly reqSeq: number };

export interface StageOutputSnapshot {
  readonly stageOutput: StageOutputMachine;
  readonly recorder: RecorderMachine;
  readonly nativeOutput: NativeOutputState;
  readonly recording: boolean;
  readonly recordingQuality: RecordingQualityOptions;
  readonly replay: ReplaySaveState;
  readonly adaptivePending: boolean;
}

class StageOutputStatusStore {
  private stageOutputState = $state<StageOutputMachine>({
    kind: 'closed',
  });
  private recorderState = $state<RecorderMachine>({ kind: 'idle' });
  private nativeOutputState = $state<NativeOutputState>('unknown');
  private recordingQualityState = $state<RecordingQualityOptions>(loadPersistedRecordingQuality());
  private replayState = $state<ReplaySaveState>('idle');
  private replayDurationSecsState = $state<number>(DEFAULT_REPLAY_DURATION_SECS);
  private lastReplayPathState = $state<string | null>(null);
  private adaptivePendingState = $state<boolean>(false);

  #outputReqSeq = 0;
  #recorderReqSeq = 0;
  #replayDurationReqSeq = 0;
  #armTimer: ReturnType<typeof setTimeout> | null = null;
  #replayFeedbackTimer: ReturnType<typeof setTimeout> | null = null;
  #pollTimer: ReturnType<typeof setInterval> | null = null;
  #pollConsumers = 0;

  constructor() {
    registerStateMachine('stageOutputStatus', () => ({
      state: this.nativeOutputState,
      stageOutput: this.stageOutputState.kind,
      fullscreen: this.isOutputFullscreen,
      goLiveArmed: this.isGoLiveArmed,
      recorder: this.recorderState.kind,
      recording: this.isRecording,
      recordingQuality: this.recordingQualityState,
      replay: this.replayState,
      adaptivePending: this.adaptivePendingState,
    }));
  }

  get stageOutput(): StageOutputMachine {
    return this.stageOutputState;
  }

  get recorder(): RecorderMachine {
    return this.recorderState;
  }

  get isOutputOpen(): boolean {
    return this.stageOutputState.kind === 'open';
  }

  get isOutputFullscreen(): boolean {
    return this.stageOutputState.kind === 'open' && this.stageOutputState.fullscreen;
  }

  get isOutputBusy(): boolean {
    return this.stageOutputState.kind === 'opening' || this.stageOutputState.kind === 'closing';
  }

  get isGoLiveArmed(): boolean {
    if (this.stageOutputState.kind === 'open') {
      return this.stageOutputState.armedToCloseUntilMs !== null;
    }
    return false;
  }

  get nativeOutput(): NativeOutputState {
    return this.nativeOutputState;
  }

  get isNativeOutputLive(): boolean {
    return this.nativeOutputState === 'live';
  }

  get isRecording(): boolean {
    return this.recorderState.kind === 'recording';
  }

  get isRecordingPaused(): boolean {
    return this.recorderState.kind === 'recording' && this.recorderState.paused;
  }

  get recordingStartedAtMs(): number | null {
    return this.recorderState.kind === 'recording' ? this.recorderState.startedAtMs : null;
  }

  /** Active recording duration in ms, freezing cleanly while paused without jumping on resume. */
  recordingElapsedMs(nowMs = Date.now()): number {
    const rec = this.recorderState;
    if (rec.kind !== 'recording') return 0;
    const effectiveNow = rec.paused && rec.pausedAtMs !== null ? rec.pausedAtMs : nowMs;
    return Math.max(0, effectiveNow - rec.startedAtMs - rec.pausedAccumulatedMs);
  }

  get fragmentsWritten(): number {
    return this.recorderState.kind === 'recording' ? this.recorderState.fragmentsWritten : 0;
  }

  get isRecordingBusy(): boolean {
    return this.recorderState.kind === 'starting' || this.recorderState.kind === 'stopping';
  }

  get recordingQuality(): RecordingQualityOptions {
    return this.recordingQualityState;
  }

  get replay(): ReplaySaveState {
    return this.replayState;
  }

  get replayDurationSecs(): number {
    return this.replayDurationSecsState;
  }

  get lastReplayPath(): string | null {
    return this.lastReplayPathState;
  }

  get isAdaptivePending(): boolean {
    return this.adaptivePendingState;
  }

  get snapshot(): StageOutputSnapshot {
    return {
      stageOutput: this.stageOutputState,
      recorder: this.recorderState,
      nativeOutput: this.nativeOutputState,
      recording: this.isRecording,
      recordingQuality: this.recordingQualityState,
      replay: this.replayState,
      adaptivePending: this.adaptivePendingState,
    };
  }

  /**
   * Reference-counted 1 s polling loop shared across `TopBar`, `Mix`, and
   * `SceneCanvas`. Returns a release callback suitable for Svelte `$effect`
   * cleanup; stops the timer when the last consumer unmounts.
   */
  acquirePolling(): () => void {
    return untrack(() => {
      this.#pollConsumers += 1;
      if (this.#pollConsumers === 1) {
        const tick = (): void => {
          void this.pollRecorderStatus();
          void this.pollOutputStatus();
        };
        tick();
        this.#pollTimer = setInterval(tick, STAGE_OUTPUT_POLL_INTERVAL_MS);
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

  /** Poll the backend stage output window status (no-op outside Tauri). */
  async pollOutputStatus(): Promise<void> {
    if (!isTauri()) return;
    if (this.isOutputBusy) return;
    const reqSeq = ++this.#outputReqSeq;
    try {
      const status = await getOutputWindowStatus();
      if (reqSeq !== this.#outputReqSeq) return;
      this.#applyOutputStatus(status, true);
    } catch (err) {
      if (reqSeq !== this.#outputReqSeq) return;
      this.setNativeOutputLive(false);
      devSessionLogStore.record(
        'output',
        'output.error',
        { action: 'poll', message: err instanceof Error ? err.message : String(err) },
        'error',
      );
    }
  }

  /**
   * Immediately open the external stage output window (1-click, no arming friction).
   * Transitions `closed -> opening -> open` with monotonic `reqSeq` protection.
   */
  async openOutput(options?: {
    fullscreen?: boolean;
    monitorIndex?: number | undefined;
  }): Promise<void> {
    if (this.stageOutputState.kind !== 'closed') return;
    this.#clearArmTimer();
    const reqSeq = ++this.#outputReqSeq;
    untrack(() => {
      this.stageOutputState = { kind: 'opening' };
    });
    try {
      const status = await openOutputWindow({
        fullscreen: options?.fullscreen ?? false,
        monitorIndex: options?.monitorIndex,
      });
      if (reqSeq !== this.#outputReqSeq) return;
      this.#applyOutputStatus(status, false);
      if (status.open) {
        devSessionLogStore.record('output', 'output.open', {
          fullscreen: status.fullscreen,
          native: status.native === true,
          width: status.width,
          height: status.height,
        });
      }
    } catch (err) {
      if (reqSeq !== this.#outputReqSeq) return;
      untrack(() => {
        this.stageOutputState = { kind: 'closed' };
      });
      devSessionLogStore.record(
        'output',
        'output.error',
        { action: 'open', message: err instanceof Error ? err.message : String(err) },
        'error',
      );
    }
  }

  /**
   * Close the external stage output window immediately.
   * Transitions `open -> closing -> closed` with monotonic `reqSeq` protection.
   */
  async closeOutput(): Promise<void> {
    const current = this.stageOutputState;
    if (current.kind !== 'open') return;
    this.disarmGoLive();
    const prevFullscreen = current.fullscreen;
    const prevNative = current.native;
    const reqSeq = ++this.#outputReqSeq;
    untrack(() => {
      this.stageOutputState = { kind: 'closing' };
    });
    try {
      const status = await closeOutputWindow();
      if (reqSeq !== this.#outputReqSeq) return;
      this.#applyOutputStatus(status, false);
      if (!status.open) {
        devSessionLogStore.record('output', 'output.close', { prevNative });
      }
    } catch (err) {
      if (reqSeq !== this.#outputReqSeq) return;
      untrack(() => {
        this.stageOutputState = {
          kind: 'open',
          fullscreen: prevFullscreen,
          native: prevNative,
          armedToCloseUntilMs: null,
        };
      });
      devSessionLogStore.record(
        'output',
        'output.error',
        { action: 'close', message: err instanceof Error ? err.message : String(err) },
        'error',
      );
    }
  }

  /**
   * TopBar external Stage Output button handler:
   * - When `closed`: opens output window immediately on 1 click.
   * - When `open` and not armed: arms `armedToCloseUntilMs` for `GO_LIVE_ARM_WINDOW_MS` (3 s)
   *   to prevent accidental mid-show blackouts.
   * - When `open` and armed: closes the output window.
   */
  async handleOutputClick(options?: { monitorIndex?: number | undefined }): Promise<void> {
    const current = this.stageOutputState;
    if (current.kind === 'opening' || current.kind === 'closing') {
      return;
    }

    if (current.kind === 'closed') {
      await this.openOutput({
        fullscreen: false,
        monitorIndex: options?.monitorIndex,
      });
      return;
    }

    // current.kind === 'open'
    if (current.armedToCloseUntilMs === null) {
      this.#armGoLive();
      return;
    }
    await this.closeOutput();
  }

  /** Thin alias for `handleOutputClick()` preserved for callers and tests. */
  async handleGoLiveClick(options?: { monitorIndex?: number | undefined }): Promise<void> {
    await this.handleOutputClick(options);
  }

  /** Toggle fullscreen on an open stage output window. */
  async toggleFullscreen(): Promise<void> {
    if (this.stageOutputState.kind !== 'open') return;
    const reqSeq = ++this.#outputReqSeq;
    try {
      const status = await toggleOutputFullscreen();
      if (reqSeq !== this.#outputReqSeq) return;
      this.#applyOutputStatus(status, true);
      devSessionLogStore.record('output', 'output.fullscreen', {
        fullscreen: status.fullscreen,
      });
    } catch (err) {
      // Non-fatal in headless / browser preview mode.
      devSessionLogStore.record(
        'output',
        'output.error',
        { action: 'fullscreen', message: err instanceof Error ? err.message : String(err) },
        'error',
      );
    }
  }

  /** Thin alias for `toggleFullscreen()`. */
  async toggleOutputFullscreen(): Promise<void> {
    await this.toggleFullscreen();
  }

  /** Clear any active close-safety arm timer and disarm the button. */
  disarmGoLive(): void {
    this.#clearArmTimer();
    untrack(() => {
      if (
        this.stageOutputState.kind === 'open' &&
        this.stageOutputState.armedToCloseUntilMs !== null
      ) {
        this.stageOutputState = {
          kind: 'open',
          fullscreen: this.stageOutputState.fullscreen,
          native: this.stageOutputState.native,
          armedToCloseUntilMs: null,
        };
      }
    });
  }

  /** Poll recorder status; stale responses are discarded via monotonic `reqSeq`. */
  async pollRecorderStatus(): Promise<void> {
    if (this.isRecordingBusy) return;
    const reqSeq = ++this.#recorderReqSeq;
    const durationSeq = this.#replayDurationReqSeq;
    const status = await getRecorderStatus();
    if (reqSeq !== this.#recorderReqSeq || !status) return;
    untrack(() => {
      if (status.is_recording) {
        const nowMs = Date.now();
        const prevRec = this.recorderState.kind === 'recording' ? this.recorderState : null;
        const startedAtMs = prevRec ? prevRec.startedAtMs : nowMs;
        const fragmentsWritten =
          typeof status.fragments_written === 'number' && Number.isFinite(status.fragments_written)
            ? status.fragments_written
            : prevRec
              ? prevRec.fragmentsWritten
              : 0;
        const nextPaused = status.is_paused === true;
        let pausedAccumulatedMs = prevRec ? prevRec.pausedAccumulatedMs : 0;
        let pausedAtMs = prevRec ? prevRec.pausedAtMs : null;
        if (nextPaused && !prevRec?.paused) {
          pausedAtMs = nowMs;
        } else if (!nextPaused && prevRec?.paused) {
          if (prevRec.pausedAtMs !== null) {
            pausedAccumulatedMs += Math.max(0, nowMs - prevRec.pausedAtMs);
          }
          pausedAtMs = null;
        }
        this.recorderState = {
          kind: 'recording',
          reqSeq,
          startedAtMs,
          fragmentsWritten,
          paused: nextPaused,
          pausedAccumulatedMs,
          pausedAtMs,
        };
      } else {
        this.recorderState = { kind: 'idle' };
      }
      if (durationSeq === this.#replayDurationReqSeq) {
        const reported = status.replay_duration_secs ?? status.replay_max_duration_secs;
        if (typeof reported === 'number' && Number.isFinite(reported) && reported > 0) {
          this.replayDurationSecsState = reported;
        }
      }
    });
  }

  /** Toggle local fMP4 recording with monotonic `reqSeq` and in-flight guard. */
  async toggleRecording(): Promise<void> {
    if (this.isRecordingBusy) return;
    const reqSeq = ++this.#recorderReqSeq;
    const prevRec = this.recorderState.kind === 'recording' ? this.recorderState : null;
    const wasRecording = prevRec !== null;
    const prevStartedAtMs = prevRec ? prevRec.startedAtMs : Date.now();
    const prevFragmentsWritten = prevRec ? prevRec.fragmentsWritten : 0;
    const prevPaused = prevRec ? prevRec.paused : false;
    const prevPausedAccumulatedMs = prevRec ? prevRec.pausedAccumulatedMs : 0;
    const prevPausedAtMs = prevRec ? prevRec.pausedAtMs : null;
    untrack(() => {
      this.recorderState = wasRecording
        ? { kind: 'stopping', reqSeq }
        : { kind: 'starting', reqSeq };
    });
    try {
      const status = wasRecording
        ? await stopRecording()
        : await startRecording(this.recordingQualityState);
      if (reqSeq !== this.#recorderReqSeq) return;
      untrack(() => {
        if (status?.is_recording) {
          const fragmentsWritten =
            typeof status.fragments_written === 'number' &&
            Number.isFinite(status.fragments_written)
              ? status.fragments_written
              : prevFragmentsWritten;
          const nowMs = Date.now();
          const paused = status.is_paused === true;
          this.recorderState = {
            kind: 'recording',
            reqSeq,
            startedAtMs: wasRecording ? prevStartedAtMs : nowMs,
            fragmentsWritten,
            paused,
            pausedAccumulatedMs: wasRecording ? prevPausedAccumulatedMs : 0,
            pausedAtMs: paused ? (wasRecording ? (prevPausedAtMs ?? nowMs) : nowMs) : null,
          };
        } else {
          this.recorderState = { kind: 'idle' };
        }
      });
      if (!wasRecording && status?.is_recording) {
        devSessionLogStore.record('recorder', 'recorder.start', {
          quality: this.recordingQualityState,
        });
      } else if (wasRecording && !status?.is_recording) {
        devSessionLogStore.record('recorder', 'recorder.stop', {
          fragmentsWritten: status?.fragments_written ?? prevFragmentsWritten,
        });
      }
    } catch (err) {
      if (reqSeq !== this.#recorderReqSeq) return;
      untrack(() => {
        this.recorderState = wasRecording
          ? {
              kind: 'recording',
              reqSeq,
              startedAtMs: prevStartedAtMs,
              fragmentsWritten: prevFragmentsWritten,
              paused: prevPaused,
              pausedAccumulatedMs: prevPausedAccumulatedMs,
              pausedAtMs: prevPausedAtMs,
            }
          : { kind: 'idle' };
      });
      devSessionLogStore.record(
        'recorder',
        'recorder.error',
        {
          action: wasRecording ? 'stop' : 'start',
          message: err instanceof Error ? err.message : String(err),
        },
        'error',
      );
    }
  }

  /** Pause the active fMP4 recording without closing the output file. */
  async pauseRecording(): Promise<void> {
    const current = this.recorderState;
    if (current.kind !== 'recording' || current.paused) return;
    const reqSeq = ++this.#recorderReqSeq;
    const status = await pauseRecordingIpc();
    if (reqSeq !== this.#recorderReqSeq) return;
    const latest = this.recorderState;
    if (latest.kind !== 'recording') return;
    if (status !== null && !status.is_recording) {
      untrack(() => {
        this.recorderState = { kind: 'idle' };
      });
      return;
    }
    if (status !== null && status.is_paused === false) {
      return;
    }
    const fragmentsWritten =
      status &&
      typeof status.fragments_written === 'number' &&
      Number.isFinite(status.fragments_written)
        ? status.fragments_written
        : latest.fragmentsWritten;
    untrack(() => {
      this.recorderState = {
        kind: 'recording',
        reqSeq,
        startedAtMs: latest.startedAtMs,
        fragmentsWritten,
        paused: true,
        pausedAccumulatedMs: latest.pausedAccumulatedMs,
        pausedAtMs: Date.now(),
      };
    });
    devSessionLogStore.record('recorder', 'recorder.pause', { fragmentsWritten });
  }

  /** Resume a paused fMP4 recording without jumping the elapsed timer. */
  async resumeRecording(): Promise<void> {
    const current = this.recorderState;
    if (current.kind !== 'recording' || !current.paused) return;
    const reqSeq = ++this.#recorderReqSeq;
    const status = await resumeRecordingIpc();
    if (reqSeq !== this.#recorderReqSeq) return;
    const latest = this.recorderState;
    if (latest.kind !== 'recording') return;
    if (status !== null && !status.is_recording) {
      untrack(() => {
        this.recorderState = { kind: 'idle' };
      });
      return;
    }
    if (status !== null && status.is_paused === true) {
      return;
    }
    const nowMs = Date.now();
    const addedPauseMs = latest.pausedAtMs !== null ? Math.max(0, nowMs - latest.pausedAtMs) : 0;
    const fragmentsWritten =
      status &&
      typeof status.fragments_written === 'number' &&
      Number.isFinite(status.fragments_written)
        ? status.fragments_written
        : latest.fragmentsWritten;
    untrack(() => {
      this.recorderState = {
        kind: 'recording',
        reqSeq,
        startedAtMs: latest.startedAtMs,
        fragmentsWritten,
        paused: false,
        pausedAccumulatedMs: latest.pausedAccumulatedMs + addedPauseMs,
        pausedAtMs: null,
      };
    });
    devSessionLogStore.record('recorder', 'recorder.resume', { fragmentsWritten });
  }

  setNativeOutputLive(live: boolean): void {
    untrack(() => {
      this.nativeOutputState = live ? 'live' : 'closed';
    });
  }

  setRecording(active: boolean): void {
    const reqSeq = ++this.#recorderReqSeq;
    untrack(() => {
      if (active) {
        const prev = this.recorderState.kind === 'recording' ? this.recorderState : null;
        this.recorderState = {
          kind: 'recording',
          reqSeq,
          startedAtMs: prev ? prev.startedAtMs : Date.now(),
          fragmentsWritten: prev ? prev.fragmentsWritten : 0,
          paused: prev ? prev.paused : false,
          pausedAccumulatedMs: prev ? prev.pausedAccumulatedMs : 0,
          pausedAtMs: prev ? prev.pausedAtMs : null,
        };
      } else {
        this.recorderState = { kind: 'idle' };
      }
    });
  }

  setRecordingQuality(patch: RecordingQualityOptions): void {
    untrack(() => {
      const merged = sanitizeRecordingQuality({
        ...this.recordingQualityState,
        ...patch,
      });
      this.recordingQualityState = merged;
      persistRecordingQuality(merged);
    });
  }

  setReplay(next: ReplaySaveState): void {
    untrack(() => {
      this.replayState = next;
    });
  }

  /** Update the rolling replay buffer duration via IPC (`5..=120` s) with optimistic local state. */
  async setReplayDuration(durationSecs: number): Promise<number> {
    if (!Number.isFinite(durationSecs) || durationSecs <= 0) {
      return this.replayDurationSecsState;
    }
    const reqSeq = ++this.#replayDurationReqSeq;
    untrack(() => {
      this.replayDurationSecsState = durationSecs;
    });
    const applied = await setReplayBufferDuration(durationSecs);
    if (reqSeq !== this.#replayDurationReqSeq) {
      return this.replayDurationSecsState;
    }
    if (applied !== null && Number.isFinite(applied) && applied > 0) {
      untrack(() => {
        this.replayDurationSecsState = applied;
      });
      devSessionLogStore.record('recorder', 'replay.duration', { durationSecs: applied });
      return applied;
    }
    devSessionLogStore.record('recorder', 'replay.duration', { durationSecs });
    return durationSecs;
  }

  /** Save the rolling replay buffer to disk and surface a 3 s status notice. */
  async saveReplay(): Promise<ReplaySaveResultDto | null> {
    if (this.replayState === 'saving') return null;
    this.#clearReplayFeedbackTimer();
    untrack(() => {
      this.replayState = 'saving';
    });
    const result = await saveReplayBuffer();
    untrack(() => {
      this.lastReplayPathState = result?.path ?? null;
      this.replayState = result !== null ? 'saved' : 'preview';
    });
    devSessionLogStore.record('recorder', 'replay.save', {
      saved: result !== null,
      gopCount: result?.gop_count ?? 0,
      bytesWritten: result?.bytes_written ?? 0,
    });
    this.#replayFeedbackTimer = setTimeout(() => {
      this.#replayFeedbackTimer = null;
      untrack(() => {
        this.replayState = 'idle';
      });
    }, 3000);
    return result;
  }

  setAdaptivePending(pending: boolean): void {
    untrack(() => {
      this.adaptivePendingState = pending;
    });
  }

  reset(): void {
    this.#outputReqSeq += 1;
    this.#recorderReqSeq += 1;
    this.#replayDurationReqSeq += 1;
    this.#clearArmTimer();
    this.#clearReplayFeedbackTimer();
    if (this.#pollTimer !== null) {
      clearInterval(this.#pollTimer);
      this.#pollTimer = null;
    }
    this.#pollConsumers = 0;
    untrack(() => {
      this.stageOutputState = { kind: 'closed' };
      this.recorderState = { kind: 'idle' };
      this.nativeOutputState = 'unknown';
      this.recordingQualityState = {};
      this.replayState = 'idle';
      this.replayDurationSecsState = DEFAULT_REPLAY_DURATION_SECS;
      this.lastReplayPathState = null;
      this.adaptivePendingState = false;
    });
    if (typeof localStorage !== 'undefined') {
      try {
        localStorage.removeItem(RECORDING_QUALITY_STORAGE_KEY);
      } catch {
        // Ignore storage errors.
      }
    }
  }

  #armGoLive(): void {
    this.#clearArmTimer();
    const untilMs = Date.now() + GO_LIVE_ARM_WINDOW_MS;
    untrack(() => {
      if (this.stageOutputState.kind === 'open') {
        this.stageOutputState = {
          kind: 'open',
          fullscreen: this.stageOutputState.fullscreen,
          native: this.stageOutputState.native,
          armedToCloseUntilMs: untilMs,
        };
      }
    });
    this.#armTimer = setTimeout(() => {
      this.#armTimer = null;
      this.disarmGoLive();
    }, GO_LIVE_ARM_WINDOW_MS);
  }

  #clearArmTimer(): void {
    if (this.#armTimer !== null) {
      clearTimeout(this.#armTimer);
      this.#armTimer = null;
    }
  }

  #clearReplayFeedbackTimer(): void {
    if (this.#replayFeedbackTimer !== null) {
      clearTimeout(this.#replayFeedbackTimer);
      this.#replayFeedbackTimer = null;
    }
  }

  #applyOutputStatus(status: OutputWindowStatus, preserveArm: boolean): void {
    const isNative = status.open && status.native === true;
    untrack(() => {
      if (status.open) {
        const armedToCloseUntilMs =
          preserveArm && this.stageOutputState.kind === 'open'
            ? this.stageOutputState.armedToCloseUntilMs
            : null;
        if (armedToCloseUntilMs === null) {
          this.#clearArmTimer();
        }
        this.stageOutputState = {
          kind: 'open',
          fullscreen: status.fullscreen,
          native: isNative,
          armedToCloseUntilMs,
        };
      } else {
        this.#clearArmTimer();
        this.stageOutputState = {
          kind: 'closed',
        };
      }
      this.nativeOutputState = isNative ? 'live' : 'closed';
    });
  }
}

export const stageOutputStatusStore = new StageOutputStatusStore();
