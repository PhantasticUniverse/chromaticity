// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity
//
// Wave 2.1 Lane A.4 preset store tests. Validates the
// `recall_preset` + `active_preset` invocation paths, reactive state
// propagation, and the no-Tauri-runtime swallow path.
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

describe('presetStore', () => {
  beforeEach(() => {
    invokeMock.mockReset();
    vi.resetModules();
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('refresh() invokes active_preset and list_saved_presets and stores returned state', async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'active_preset') return 7;
      if (cmd === 'list_saved_presets') return [2, 7, 11];
      throw new Error(`unhandled-${cmd}`);
    });
    const { presetStore } = await import('./preset.svelte');
    presetStore.reset();

    await presetStore.refresh();

    expect(invokeMock).toHaveBeenCalledWith('active_preset');
    expect(invokeMock).toHaveBeenCalledWith('list_saved_presets');
    expect(presetStore.activeId).toBe(7);
    expect([...presetStore.savedIds]).toEqual([2, 7, 11]);
  });

  it('refresh() stores null when the engine reports no active preset', async () => {
    invokeMock.mockResolvedValueOnce(null);
    const { presetStore } = await import('./preset.svelte');
    presetStore.reset();

    await presetStore.refresh();

    expect(presetStore.activeId).toBeNull();
  });

  it('recall() invokes recall_preset with id then refreshes activeId', async () => {
    const calls: Array<[string, unknown]> = [];
    invokeMock.mockImplementation(async (cmd: string, args?: unknown) => {
      calls.push([cmd, args]);
      if (cmd === 'recall_preset') return undefined;
      if (cmd === 'active_preset') return 12;
      throw new Error(`unhandled-${cmd}`);
    });
    const { presetStore } = await import('./preset.svelte');
    presetStore.reset();

    await presetStore.recall(12);

    expect(calls.length).toBe(2);
    expect(calls[0]).toEqual(['recall_preset', { id: 12 }]);
    expect(calls[1]?.[0]).toBe('active_preset');
    expect(presetStore.activeId).toBe(12);
  });

  it('recall() reflects an engine clamp by storing the read-back id, not the input', async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'recall_preset') return undefined;
      if (cmd === 'active_preset') return 3; // engine reports a different id
      throw new Error(`unhandled-${cmd}`);
    });
    const { presetStore } = await import('./preset.svelte');
    presetStore.reset();

    await presetStore.recall(99);

    expect(presetStore.activeId).toBe(3);
  });

  it('refresh() swallows invoke rejection (no Tauri runtime) and leaves activeId unchanged', async () => {
    invokeMock.mockRejectedValueOnce(new Error('not running in tauri'));
    const { presetStore } = await import('./preset.svelte');
    presetStore.reset();

    await expect(presetStore.refresh()).resolves.toBeUndefined();
    expect(presetStore.activeId).toBeNull();
  });

  it('recall() swallows invoke rejection and leaves activeId unchanged', async () => {
    invokeMock.mockRejectedValueOnce(new Error('not running in tauri'));
    const { presetStore } = await import('./preset.svelte');
    presetStore.reset();

    await expect(presetStore.recall(5)).resolves.toBeUndefined();
    expect(presetStore.activeId).toBeNull();
  });

  it('save() invokes save_preset with id then refreshes activeId (Wave 2.4 PERF.C)', async () => {
    const calls: Array<[string, unknown]> = [];
    invokeMock.mockImplementation(async (cmd: string, args?: unknown) => {
      calls.push([cmd, args]);
      if (cmd === 'save_preset') return undefined;
      if (cmd === 'active_preset') return 4;
      throw new Error(`unhandled-${cmd}`);
    });
    const { presetStore } = await import('./preset.svelte');
    presetStore.reset();

    await presetStore.save(4);

    expect(calls.length).toBe(2);
    expect(calls[0]).toEqual(['save_preset', { id: 4 }]);
    expect(calls[1]?.[0]).toBe('active_preset');
    expect(presetStore.activeId).toBe(4);
    expect(presetStore.savedIds.has(4)).toBe(true);
  });

  it('save() swallows invoke rejection and leaves activeId unchanged', async () => {
    invokeMock.mockRejectedValueOnce(new Error('not running in tauri'));
    const { presetStore } = await import('./preset.svelte');
    presetStore.reset();

    await expect(presetStore.save(5)).resolves.toBeUndefined();
    expect(presetStore.activeId).toBeNull();
  });

  it('clear() invokes clear_preset with id then refreshes activeId and list_saved_presets', async () => {
    const calls: Array<[string, unknown]> = [];
    invokeMock.mockImplementation(async (cmd: string, args?: unknown) => {
      calls.push([cmd, args]);
      if (cmd === 'save_preset') return undefined;
      if (cmd === 'clear_preset') return true;
      if (cmd === 'active_preset') {
        return calls.some(([c]) => c === 'clear_preset') ? null : 6;
      }
      if (cmd === 'list_saved_presets') {
        return calls.some(([c]) => c === 'clear_preset') ? [] : [6];
      }
      throw new Error(`unhandled-${cmd}`);
    });
    const { presetStore } = await import('./preset.svelte');
    presetStore.reset();

    await presetStore.save(6);
    expect(presetStore.activeId).toBe(6);
    expect(presetStore.savedIds.has(6)).toBe(true);

    calls.length = 0;
    await presetStore.clear(6);

    expect(calls.length).toBe(3);
    expect(calls[0]).toEqual(['clear_preset', { id: 6 }]);
    expect(calls[1]?.[0]).toBe('active_preset');
    expect(calls[2]?.[0]).toBe('list_saved_presets');
    expect(presetStore.activeId).toBeNull();
    expect(presetStore.savedIds.has(6)).toBe(false);
    expect(presetStore.lastClearedId).toBe(6);
    expect(presetStore.phase).toBe('idle');
  });

  it('clear() swallows invoke rejection and leaves activeId unchanged', async () => {
    invokeMock.mockResolvedValueOnce(4);
    const { presetStore } = await import('./preset.svelte');
    presetStore.reset();
    await presetStore.refresh();
    expect(presetStore.activeId).toBe(4);

    invokeMock.mockRejectedValueOnce(new Error('not running in tauri'));
    await expect(presetStore.clear(4)).resolves.toBeUndefined();
    expect(presetStore.activeId).toBe(4);
    expect(presetStore.phase).toBe('idle');
  });

  it('reset() returns activeId to the baseline null', async () => {
    invokeMock.mockResolvedValueOnce(9);
    const { presetStore } = await import('./preset.svelte');
    presetStore.reset();
    await presetStore.refresh();
    expect(presetStore.activeId).toBe(9);

    presetStore.reset();

    expect(presetStore.activeId).toBeNull();
  });

  it('registers preset in diagnostics and ignores stale refresh() responses', async () => {
    let resolveStaleRefresh!: (id: number | null) => void;
    let activePresetCalls = 0;
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'active_preset') {
        activePresetCalls += 1;
        if (activePresetCalls === 1) {
          return new Promise<number | null>((resolve) => {
            resolveStaleRefresh = resolve;
          });
        }
        return Promise.resolve(7);
      }
      if (cmd === 'recall_preset') return Promise.resolve(undefined);
      return Promise.reject(new Error(`unexpected ${cmd}`));
    });

    const { presetStore } = await import('./preset.svelte');
    const { inspectAllStateMachines } = await import('../state/diagnostics');
    presetStore.reset();

    const staleRefresh = presetStore.refresh();
    await vi.waitFor(() => expect(activePresetCalls).toBe(1));

    await presetStore.recall(7);
    expect(presetStore.activeId).toBe(7);

    // Stale refresh resolves with 1 — must be ignored!
    resolveStaleRefresh(1);
    await staleRefresh;

    expect(presetStore.activeId).toBe(7);
    expect(inspectAllStateMachines().preset).toEqual({
      state: 'idle',
      activeId: 7,
      savedCount: 0,
    });
  });

  it('refresh() hydrates savedIds and savedSlotNames from list_saved_preset_slots', async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'active_preset') return 1;
      if (cmd === 'list_saved_preset_slots') {
        return [
          { slot: 1, name: 'Warm Wash' },
          { slot: 4, name: null },
        ];
      }
      throw new Error(`unhandled-${cmd}`);
    });
    const { presetStore } = await import('./preset.svelte');
    presetStore.reset();

    await presetStore.refresh();

    expect(invokeMock).toHaveBeenCalledWith('list_saved_preset_slots');
    expect([...presetStore.savedIds]).toEqual([1, 4]);
    expect(presetStore.savedSlotNames).toEqual({ 1: 'Warm Wash' });
  });

  it('rename() invokes rename_preset and updates or clears savedSlotNames', async () => {
    invokeMock.mockImplementation(async (cmd: string, args?: { name?: string | null }) => {
      if (cmd === 'rename_preset') {
        const trimmed = args?.name?.trim() ?? '';
        return trimmed.length > 0 ? trimmed : null;
      }
      throw new Error(`unhandled-${cmd}`);
    });
    const { presetStore } = await import('./preset.svelte');
    presetStore.reset();

    await presetStore.rename(2, '  Deep Pulse  ');

    expect(invokeMock).toHaveBeenCalledWith('rename_preset', {
      sceneId: null,
      slot: 2,
      name: '  Deep Pulse  ',
    });
    expect(presetStore.savedSlotNames).toEqual({ 2: 'Deep Pulse' });

    await presetStore.rename(2, null);

    expect(invokeMock).toHaveBeenCalledWith('rename_preset', {
      sceneId: null,
      slot: 2,
      name: null,
    });
    expect(presetStore.savedSlotNames).toEqual({});
  });

  it('save(id, name) sets slot name and clear(id) removes it', async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'save_preset') return undefined;
      if (cmd === 'active_preset') return 3;
      if (cmd === 'clear_preset') return true;
      if (cmd === 'list_saved_presets') return [];
      throw new Error(`unhandled-${cmd}`);
    });
    const { presetStore } = await import('./preset.svelte');
    presetStore.reset();

    await presetStore.save(3, 'Neon Grid');
    expect(invokeMock).toHaveBeenCalledWith('save_preset', { id: 3, name: 'Neon Grid' });
    expect(presetStore.savedSlotNames[3]).toBe('Neon Grid');

    await presetStore.clear(3);
    expect(presetStore.savedSlotNames[3]).toBeUndefined();
  });
});
