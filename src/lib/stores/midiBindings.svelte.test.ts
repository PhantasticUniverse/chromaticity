// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

import { beforeEach, describe, expect, test, vi } from 'vitest';

const { invokeMock, listenMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  listenMock: vi.fn(),
}));

vi.mock('@tauri-apps/api/core', () => ({
  invoke: invokeMock,
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: listenMock,
}));

import { MIDI_BINDINGS_STORAGE_KEY, midiBindingsStore } from './midiBindings.svelte';
import type { MidiLearnEventPayload } from '../ipc/bindings/MidiLearnEventPayload';
import { inspectAllStateMachines } from '../state/diagnostics';

const SAMPLE_CC: MidiLearnEventPayload = {
  port_id: 'midi-0',
  raw_bytes: [0xb0, 74, 100],
  channel: 1,
  kind: 'ControlChange',
  note_or_cc: 74,
  velocity_or_value: 100,
};

describe('midiBindingsStore', () => {
  beforeEach(() => {
    invokeMock.mockReset();
    listenMock.mockReset();
    midiBindingsStore.reset();
  });

  test('binds, looks up, persists, and unbinds learned MIDI events', () => {
    const entry = midiBindingsStore.bind('scene.warp_amount', SAMPLE_CC);
    expect(midiBindingsStore.bindings).toHaveLength(1);
    expect(midiBindingsStore.targetFor(SAMPLE_CC)).toBe('scene.warp_amount');
    expect(localStorage.getItem(MIDI_BINDINGS_STORAGE_KEY)).toContain('scene.warp_amount');

    // Rebinding the same CC replaces the prior target cleanly.
    midiBindingsStore.bind('scene.speed', SAMPLE_CC);
    expect(midiBindingsStore.bindings).toHaveLength(1);
    expect(midiBindingsStore.targetFor(SAMPLE_CC)).toBe('scene.speed');

    midiBindingsStore.unbind(entry.id);
    expect(midiBindingsStore.bindings).toHaveLength(0);
    expect(midiBindingsStore.targetFor(SAMPLE_CC)).toBeNull();
  });

  test('coalesces concurrent startListening() calls so listen() is attached once without leaking unlisten', async () => {
    const unlistenSpy = vi.fn();
    let resolveListen!: (fn: () => void) => void;
    listenMock.mockImplementation(
      () =>
        new Promise<() => void>((resolve) => {
          resolveListen = resolve;
        }),
    );
    invokeMock.mockResolvedValue(2);

    const p1 = midiBindingsStore.startListening();
    expect(midiBindingsStore.listener.kind).toBe('starting');

    // Second concurrent call must coalesce onto the in-flight session.
    const p2 = midiBindingsStore.startListening();

    await vi.waitFor(() => expect(listenMock).toHaveBeenCalledTimes(1));
    resolveListen(unlistenSpy);

    const [c1, c2] = await Promise.all([p1, p2]);
    expect(c1).toBe(2);
    expect(c2).toBe(2);
    expect(listenMock).toHaveBeenCalledTimes(1);
    expect(midiBindingsStore.listener.kind).toBe('listening');
    expect(midiBindingsStore.activePorts).toBe(2);
    expect(inspectAllStateMachines().midiBindings).toMatchObject({
      state: 'listening',
      listening: true,
      activePorts: 2,
    });

    await midiBindingsStore.stopListening();
    expect(unlistenSpy).toHaveBeenCalledTimes(1);
    expect(midiBindingsStore.listener).toEqual({ kind: 'idle' });
  });

  test('detaches late listen() handle if stopListening() is called while starting', async () => {
    const unlistenSpy = vi.fn();
    let resolveListen!: (fn: () => void) => void;
    listenMock.mockImplementation(
      () =>
        new Promise<() => void>((resolve) => {
          resolveListen = resolve;
        }),
    );
    invokeMock.mockResolvedValue(1);

    const startPromise = midiBindingsStore.startListening();
    await vi.waitFor(() => expect(listenMock).toHaveBeenCalledTimes(1));

    await midiBindingsStore.stopListening();
    expect(midiBindingsStore.listener).toEqual({ kind: 'idle' });

    // Late listen() completion must detach itself immediately and stay idle.
    resolveListen(unlistenSpy);
    const count = await startPromise;
    expect(count).toBe(0);
    expect(unlistenSpy).toHaveBeenCalledTimes(1);
    expect(midiBindingsStore.listener).toEqual({ kind: 'idle' });
  });
});
