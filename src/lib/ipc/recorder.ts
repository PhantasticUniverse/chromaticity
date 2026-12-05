// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

/**
 * Typed Tauri IPC bridge for the Phase 7a crash-safe fMP4 recorder and rolling
 * replay buffer (`app/shell/src/commands/recorder.rs`).
 *
 * All commands degrade gracefully to `null` when invoked outside a Tauri
 * runtime (browser preview / Vitest) so UI controls remain testable and safe.
 */

import { invoke } from '@tauri-apps/api/core';

export type RecorderLifecycleState = 'idle' | 'recording' | 'stopping';

/** Serializable recorder + rolling replay-buffer snapshot returned across IPC. */
export interface RecorderStatusDto {
  readonly state: RecorderLifecycleState;
  readonly is_recording: boolean;
  readonly is_paused?: boolean;
  readonly separate_audio_tracks?: boolean;
  readonly width: number;
  readonly height: number;
  readonly started_ms: number | null;
  readonly fragments_written: number;
  readonly bytes_written: number;
  readonly replay_gop_count: number;
  readonly replay_packet_count: number;
  readonly replay_retained_bytes: number;
  readonly replay_retained_secs: number;
  readonly replay_duration_secs?: number;
  readonly replay_max_duration_secs: number;
}

/** Serializable result returned when flushing the rolling replay buffer to disk. */
export interface ReplaySaveResultDto {
  readonly path: string;
  readonly bytes_written: number;
  readonly gop_count: number;
  readonly packet_count: number;
  readonly duration_90khz: number;
}

/** Optional broadcast quality and geometry overrides for local fMP4 recordings. */
export interface RecordingQualityOptions {
  readonly crf?: number;
  readonly videoBitrateKbps?: number;
  readonly audioBitrateKbps?: number;
  readonly width?: number;
  readonly height?: number;
  readonly fps?: number;
  readonly separate_audio_tracks?: boolean;
}

/** Backward-compatible alias for {@link RecordingQualityOptions}. */
export type StartRecordingOptions = RecordingQualityOptions;

/** Start a crash-safe fMP4 recording session. Returns `null` outside Tauri. */
export async function startRecording(
  options?: RecordingQualityOptions,
): Promise<RecorderStatusDto | null> {
  try {
    const args: Record<string, number | boolean> = {};
    if (options?.width !== undefined) args.width = options.width;
    if (options?.height !== undefined) args.height = options.height;
    if (options?.crf !== undefined) args.crf = options.crf;
    if (options?.videoBitrateKbps !== undefined) args.videoBitrateKbps = options.videoBitrateKbps;
    if (options?.audioBitrateKbps !== undefined) args.audioBitrateKbps = options.audioBitrateKbps;
    if (options?.fps !== undefined) args.fps = options.fps;
    if (options?.separate_audio_tracks !== undefined) {
      args.separateAudioTracks = options.separate_audio_tracks;
    }
    if (Object.keys(args).length > 0) {
      return await invoke<RecorderStatusDto>('start_recording', args);
    }
    return await invoke<RecorderStatusDto>('start_recording');
  } catch {
    return null;
  }
}

/** Pause the active fMP4 recording session without finalizing the file. Returns `null` outside Tauri. */
export async function pauseRecording(): Promise<RecorderStatusDto | null> {
  try {
    return await invoke<RecorderStatusDto>('pause_recording');
  } catch {
    return null;
  }
}

/** Resume a paused fMP4 recording session. Returns `null` outside Tauri. */
export async function resumeRecording(): Promise<RecorderStatusDto | null> {
  try {
    return await invoke<RecorderStatusDto>('resume_recording');
  } catch {
    return null;
  }
}

/** Stop the active fMP4 recording session and flush buffered GOPs. Returns `null` outside Tauri. */
export async function stopRecording(): Promise<RecorderStatusDto | null> {
  try {
    return await invoke<RecorderStatusDto>('stop_recording');
  } catch {
    return null;
  }
}

/** Query the current recorder lifecycle and rolling replay-buffer status. Returns `null` outside Tauri. */
export async function getRecorderStatus(): Promise<RecorderStatusDto | null> {
  try {
    return await invoke<RecorderStatusDto>('get_recorder_status');
  } catch {
    return null;
  }
}

/** Push a composited JPEG frame via zero-copy raw binary IPC into the live replay ring & ffmpeg recorder. */
export async function pushRecorderJpegFrame(jpegBytes: Uint8Array): Promise<number | null> {
  try {
    return await invoke<number>('push_recorder_jpeg_frame', jpegBytes);
  } catch {
    return null;
  }
}

/** Update the rolling replay buffer duration in seconds (backend clamps to 5..=120 s). Returns `null` outside Tauri. */
export async function setReplayBufferDuration(durationSecs: number): Promise<number | null> {
  try {
    return await invoke<number>('set_replay_buffer_duration', { durationSecs });
  } catch {
    return null;
  }
}

/** Flush the rolling replay buffer to a standalone `.mp4` file. Returns `null` outside Tauri. */
export async function saveReplayBuffer(outputPath?: string): Promise<ReplaySaveResultDto | null> {
  try {
    if (outputPath !== undefined) {
      return await invoke<ReplaySaveResultDto>('save_replay_buffer', { outputPath });
    }
    return await invoke<ReplaySaveResultDto>('save_replay_buffer');
  } catch {
    return null;
  }
}
