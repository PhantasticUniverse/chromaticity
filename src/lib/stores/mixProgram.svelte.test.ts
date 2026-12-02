// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { mixProgramStore } from './mixProgram.svelte';
import { clearMixProgram, setMixProgramSpec, type MixProgramLayerDto } from '../ipc/mix';
import { inspectAllStateMachines, registeredStateMachineNames } from '../state/diagnostics';

vi.mock('../ipc/mix', () => ({
  setMixProgramSpec: vi.fn(),
  clearMixProgram: vi.fn().mockResolvedValue(undefined),
}));

const SAMPLE_LAYER: MixProgramLayerDto = {
  id: 'layer-shader-1',
  kind: 'shader',
  scene_id: 'gm-kerr-hologram-orrery',
  opacity: 1,
  blend_mode: 'normal',
  x: 0,
  y: 0,
  scale_x: 1,
  scale_y: 1,
  rotation_deg: 0,
  crop_top: 0,
  crop_right: 0,
  crop_bottom: 0,
  crop_left: 0,
  chroma_key: null,
  luma_key: null,
  color_grade: null,
  mirror: null,
  audio_link: null,
};

describe('mixProgramStore', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mixProgramStore.reset();
  });

  afterEach(() => {
    mixProgramStore.reset();
  });

  it('starts idle and registers with the diagnostics registry', () => {
    expect(mixProgramStore.state.kind).toBe('idle');
    expect(mixProgramStore.isActive).toBe(false);
    expect(mixProgramStore.hudBadgeLabel).toBe('STANDBY');
    expect(registeredStateMachineNames()).toContain('mixProgram');
    expect(inspectAllStateMachines().mixProgram).toEqual({
      kind: 'idle',
      nativeLayerCount: 0,
      monitorFrameReady: false,
    });
  });

  it('transitions idle -> syncing -> active and tracks native layer IDs and monitor readiness', async () => {
    vi.mocked(setMixProgramSpec).mockResolvedValueOnce(['layer-shader-1']);

    mixProgramStore.sync(
      { nativeOutput: true, recording: false, streaming: false, studioMonitor: true },
      [SAMPLE_LAYER],
    );
    expect(mixProgramStore.state.kind).toBe('syncing');
    expect(mixProgramStore.hudBadgeLabel).toBe('GPU SYNC');

    await vi.waitFor(() => {
      expect(mixProgramStore.isActive).toBe(true);
    });
    expect(mixProgramStore.isLayerNative('layer-shader-1')).toBe(true);
    expect(mixProgramStore.isLayerNative('layer-webcam-1')).toBe(false);
    expect(mixProgramStore.hudBadgeLabel).toBe('GPU NATIVE');

    mixProgramStore.markMonitorFramePainted(42);
    expect(mixProgramStore.isMonitorFrameReady).toBe(true);
    expect(inspectAllStateMachines().mixProgram).toMatchObject({
      kind: 'active',
      nativeLayerCount: 1,
      monitorFrameReady: true,
      lastMonitorSeq: 42,
    });

    // Clearing returns to idle and invokes clearMixProgram.
    mixProgramStore.clear();
    expect(mixProgramStore.state.kind).toBe('idle');
    expect(clearMixProgram).toHaveBeenCalledTimes(1);
  });

  it('ignores stale out-of-order setMixProgramSpec replies after clear()', async () => {
    const deferred: { resolve: (ids: string[] | null) => void } = {
      resolve: () => {},
    };
    vi.mocked(setMixProgramSpec).mockReturnValueOnce(
      new Promise<string[] | null>((resolve) => {
        deferred.resolve = resolve;
      }),
    );

    mixProgramStore.sync(
      { nativeOutput: true, recording: false, streaming: false, studioMonitor: false },
      [SAMPLE_LAYER],
    );
    expect(mixProgramStore.state.kind).toBe('syncing');

    // Clear before IPC resolves; late reply must NOT resurrect `active` state.
    mixProgramStore.clear();
    expect(mixProgramStore.state.kind).toBe('idle');

    deferred.resolve(['layer-shader-1']);
    await Promise.resolve();
    await Promise.resolve();
    expect(mixProgramStore.state.kind).toBe('idle');
    expect(mixProgramStore.isActive).toBe(false);
  });

  it('transitions to fallback when IPC returns null (browser preview)', async () => {
    vi.mocked(setMixProgramSpec).mockResolvedValueOnce(null);

    mixProgramStore.sync(
      { nativeOutput: false, recording: false, streaming: false, studioMonitor: true },
      [SAMPLE_LAYER],
    );

    await vi.waitFor(() => {
      expect(mixProgramStore.state.kind).toBe('fallback');
    });
    expect(mixProgramStore.hudBadgeLabel).toBe('WEBVIEW FALLBACK');
    expect(mixProgramStore.isActive).toBe(false);
  });
});
