// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

/**
 * Typed Tauri IPC bridge for Mix view GPU cost telemetry, adaptive resolution
 * scaling, and compositor capabilities (`app/shell/src/commands/mix.rs`).
 *
 * All commands degrade gracefully to `null` when invoked outside a Tauri
 * runtime (browser preview / Vitest) so UI controls remain testable and safe.
 */

import { invoke, isTauri } from '@tauri-apps/api/core';

export type GpuCostTier = 'Light' | 'Medium' | 'Heavy';

/** Serializable GPU cost & adaptive-scaling telemetry snapshot returned across IPC. */
export interface GpuCostTelemetryDto {
  readonly tier: GpuCostTier;
  readonly ema_ms: number;
  readonly current_scale: number;
  readonly scaled_width: number;
  readonly scaled_height: number;
  readonly adaptive_enabled: boolean;
}

/** Serializable GPU multi-layer compositor capability summary returned across IPC. */
export interface CompositorCapabilitiesDto {
  readonly blend_modes: readonly string[];
  readonly max_layers: number;
  readonly active_layer_count: number;
  readonly ready: boolean;
}

/** Query live GPU cost tier, EMA frame time, and adaptive scale state. Returns `null` outside Tauri. */
export async function getGpuCostTelemetry(): Promise<GpuCostTelemetryDto | null> {
  try {
    return await invoke<GpuCostTelemetryDto>('get_gpu_cost_telemetry');
  } catch {
    return null;
  }
}

/** Enable or disable adaptive resolution scaling and return the updated telemetry snapshot. Returns `null` outside Tauri. */
export async function setAdaptiveScaleEnabled(
  enabled: boolean,
): Promise<GpuCostTelemetryDto | null> {
  try {
    return await invoke<GpuCostTelemetryDto>('set_adaptive_scale_enabled', { enabled });
  } catch {
    return null;
  }
}

/** Serializable resolved direct video stream for a YouTube visual layer. */
export interface YouTubeStreamDto {
  readonly video_id: string;
  readonly title: string;
  readonly stream_url: string;
}

/** Query supported compositor blend modes, layer capacity, and readiness. Returns `null` outside Tauri. */
export async function getCompositorCapabilities(): Promise<CompositorCapabilitiesDto | null> {
  try {
    return await invoke<CompositorCapabilitiesDto>('get_compositor_capabilities');
  } catch {
    return null;
  }
}

/** Result of resolving a native YouTube stream, preserving diagnostic errors. */
export interface YouTubeStreamResolution {
  readonly stream: YouTubeStreamDto | null;
  readonly error: string | null;
}

/**
 * Resolve a direct playable MP4/video stream URL for a validated 11-character
 * YouTube video ID via the desktop shell (`yt-dlp`), returning any IPC/resolver
 * error so the UI can surface diagnostics instead of silently falling back.
 */
export async function resolveYouTubeStreamDetailed(
  videoId: string,
): Promise<YouTubeStreamResolution> {
  try {
    const stream = await invoke<YouTubeStreamDto>('resolve_youtube_stream', { videoId });
    return { stream, error: null };
  } catch (err: unknown) {
    const message =
      err instanceof Error ? err.message : typeof err === 'string' ? err : 'IPC unavailable';
    return { stream: null, error: message };
  }
}

/**
 * Resolve a direct playable MP4/video stream URL for a validated 11-character
 * YouTube video ID via the desktop shell (`yt-dlp`), bypassing WKWebView
 * iframe Error 153 restrictions. Returns `null` outside Tauri or if unavailable.
 */
export async function resolveYouTubeStream(videoId: string): Promise<YouTubeStreamDto | null> {
  const result = await resolveYouTubeStreamDetailed(videoId);
  return result.stream;
}

export interface MixChromaKeyDto {
  readonly key_color: string;
  readonly similarity: number;
  readonly smoothness: number;
  readonly spill: number;
}

export interface MixLumaKeyDto {
  readonly threshold: number;
  readonly feather: number;
  readonly invert: boolean;
}

export interface MixColorGradeDto {
  readonly brightness: number;
  readonly contrast: number;
  readonly saturation: number;
  readonly hue: number;
  readonly gamma: number;
  readonly invert: number;
  readonly sepia: number;
  readonly grayscale: number;
}

export interface MixAudioLinkDto {
  readonly target: string;
  readonly source: string;
  readonly amount: number;
}

/** Full Mix layer specification sent to the shell GPU program thread (milestone 4c-2). */
export interface MixProgramLayerDto {
  readonly id: string;
  readonly kind: string;
  readonly scene_id: string | null;
  readonly opacity: number;
  readonly blend_mode: string;
  readonly x: number;
  readonly y: number;
  readonly scale_x: number;
  readonly scale_y: number;
  readonly rotation_deg: number;
  readonly crop_top: number;
  readonly crop_right: number;
  readonly crop_bottom: number;
  readonly crop_left: number;
  readonly chroma_key: MixChromaKeyDto | null;
  readonly luma_key: MixLumaKeyDto | null;
  readonly color_grade: MixColorGradeDto | null;
  readonly mirror: string | null;
  readonly vignette?: number;
  readonly chromatic_aberration?: number;
  readonly scanlines?: number;
  readonly blur?: number;
  readonly bloom?: number;
  readonly audio_link: MixAudioLinkDto | null;
  readonly text_content?: string | null;
  readonly text_color?: string | null;
  readonly media_path?: string | null;
  readonly media_url?: string | null;
  readonly webcam_active?: boolean;
  readonly webcam_index?: number | null;
  readonly screen_active?: boolean;
}

/** Supported GPU Studio Mode transition modes (`app/shell/src/commands/mix.rs`). */
export type MixTransitionMode =
  | 'dissolve'
  | 'wipe_left'
  | 'wipe_right'
  | 'wipe_up'
  | 'wipe_down'
  | 'slide_left'
  | 'slide_right';

/** Optional Studio Mode A/B transition state passed alongside the active program layers. */
export interface MixTransitionSpec {
  readonly dissolve_outgoing_layers?: readonly MixProgramLayerDto[];
  readonly dissolve_progress?: number;
  readonly transition_mode?: MixTransitionMode;
}

/** Full Mix program specification including optional Studio Mode A/B dissolve state. */
export interface MixProgramSpecDto {
  readonly layers: readonly MixProgramLayerDto[];
  readonly dissolve_outgoing_layers?: readonly MixProgramLayerDto[];
  readonly dissolve_progress?: number;
  readonly transition_mode?: MixTransitionMode;
}

/**
 * Pack a straight-alpha RGBA8 frame with the 12-byte `"RGBA"` header expected
 * by `push_mix_layer_frame`.
 */
export function packRgbaBridgeFrame(
  width: number,
  height: number,
  rgba: Uint8ClampedArray,
): Uint8Array {
  const out = new Uint8Array(12 + rgba.byteLength);
  out[0] = 0x52; // 'R'
  out[1] = 0x47; // 'G'
  out[2] = 0x42; // 'B'
  out[3] = 0x41; // 'A'
  const view = new DataView(out.buffer);
  view.setUint32(4, width, true);
  view.setUint32(8, height, true);
  out.set(rgba, 12);
  return out;
}

/**
 * Push the active Mix program layer stack (top-to-bottom) to the shell GPU
 * program compositor thread. Optionally includes Studio Mode A/B dissolve
 * outgoing layers and crossfade progress (`0 < t < 1`) so the GPU performs
 * a true A/B render-target crossfade without ID mangling. Returns the IDs of
 * layers resolved as native `.chroma` scenes, or `null` outside Tauri / on error.
 */
export async function setMixProgramSpec(
  layers: readonly MixProgramLayerDto[],
  dissolve?: MixTransitionSpec,
): Promise<string[] | null> {
  if (!isTauri()) return null;
  try {
    const payload: Record<string, unknown> = { layers };
    const outgoing = dissolve?.dissolve_outgoing_layers;
    const progress = dissolve?.dissolve_progress;
    if (
      outgoing &&
      outgoing.length > 0 &&
      progress !== undefined &&
      Number.isFinite(progress) &&
      progress > 0 &&
      progress < 1
    ) {
      payload.dissolveOutgoingLayers = outgoing;
      payload.dissolveProgress = progress;
      if (dissolve?.transition_mode) {
        payload.transitionMode = dissolve.transition_mode;
      }
    }
    return await invoke<string[]>('set_mix_program_spec', payload);
  } catch {
    return null;
  }
}

/**
 * Push one bridge frame (JPEG or `"RGBA"`-prefixed RGBA8) for a non-native
 * Mix layer into the shell's latest-frame mailbox.
 */
export async function pushMixLayerFrame(
  layerId: string,
  payload: Uint8Array,
): Promise<number | null> {
  if (!isTauri()) return null;
  try {
    return await invoke<number>('push_mix_layer_frame', payload, {
      headers: { 'x-layer-id': layerId },
    });
  } catch {
    return null;
  }
}

/**
 * Stop the shell GPU program thread and clear its output texture and bridge
 * mailboxes so native output returns immediately to the Perform scene.
 */
export async function clearMixProgram(): Promise<void> {
  if (!isTauri()) return;
  try {
    await invoke('clear_mix_program');
  } catch {
    // Non-fatal outside Tauri.
  }
}

/** One decoded header + JPEG payload returned by `get_mix_program_frame`. */
export interface MixProgramFrame {
  readonly seq: number;
  readonly width: number;
  readonly height: number;
  readonly jpeg: Uint8Array;
}

/**
 * Poll the latest JPEG-encoded Rust Mix program frame for the Mix program
 * monitor (milestone 4c-3). Returns `null` outside Tauri or when no frame newer
 * than `sinceSeq` is ready.
 */
export async function getMixProgramFrame(
  sinceSeq?: number | null,
): Promise<MixProgramFrame | null> {
  if (!isTauri()) return null;
  try {
    const raw = await invoke<ArrayBuffer | Uint8Array>('get_mix_program_frame', {
      sinceSeq: sinceSeq ?? null,
    });
    const bytes = raw instanceof Uint8Array ? raw : new Uint8Array(raw);
    if (bytes.byteLength <= 16) return null;
    const view = new DataView(bytes.buffer, bytes.byteOffset, 16);
    const seq = Number(view.getBigUint64(0, true));
    const width = view.getUint32(8, true);
    const height = view.getUint32(12, true);
    const jpeg = bytes.subarray(16);
    return { seq, width, height, jpeg };
  } catch {
    return null;
  }
}

/**
 * Stage a browser `File` (image or local video) into the shell's temp media
 * directory so Rust (`image` / `ffmpeg`) can decode it natively (milestone 4c-4).
 * Returns the local file path, or `null` outside Tauri / on error.
 */
export async function stageMixMediaFile(file: File): Promise<string | null> {
  if (!isTauri()) return null;
  try {
    const buf = await file.arrayBuffer();
    return await invoke<string>('stage_mix_media_file', new Uint8Array(buf), {
      headers: { 'x-file-name': file.name || 'media.bin' },
    });
  } catch {
    return null;
  }
}
