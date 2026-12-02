// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

import { beforeEach, describe, expect, it } from 'vitest';

import { authorWorkspaceStore } from './authorWorkspace.svelte';
import { inspectAllStateMachines } from '../state/diagnostics';

describe('authorWorkspaceStore', () => {
  beforeEach(() => {
    authorWorkspaceStore.reset();
  });

  it('registers in diagnostics and tracks hydration sequence guards', () => {
    const seq1 = authorWorkspaceStore.beginHydrate('/scenes/a.chroma');
    const seq2 = authorWorkspaceStore.beginHydrate('/scenes/b.chroma');

    // Stale completion for seq1 must be ignored.
    expect(authorWorkspaceStore.completeHydrate(seq1, '/scenes/a.chroma')).toBe(false);
    expect(authorWorkspaceStore.hydration).toEqual({
      state: 'loading',
      scenePath: '/scenes/b.chroma',
      seq: seq2,
    });

    expect(authorWorkspaceStore.completeHydrate(seq2, '/scenes/b.chroma')).toBe(true);
    expect(authorWorkspaceStore.hydration).toEqual({
      state: 'ready',
      scenePath: '/scenes/b.chroma',
    });

    const machines = inspectAllStateMachines();
    expect(machines.authorWorkspace).toMatchObject({
      state: 'idle',
      hydration: 'ready',
      paused: false,
      scenePath: '/scenes/b.chroma',
    });
  });

  it('tracks live compile diagnostics and preview pause state', () => {
    authorWorkspaceStore.beginCompile('demo-kaleido');
    expect(authorWorkspaceStore.compile.state).toBe('compiling');

    authorWorkspaceStore.completeCompile('demo-kaleido', 2.4);
    expect(authorWorkspaceStore.compileDiagnostic).toEqual({
      level: 'ok',
      tag: 'wgpu',
      message: 'Compiled & rendered (2.4 ms)',
    });

    authorWorkspaceStore.failCompile('demo-kaleido', 'syntax error');
    expect(authorWorkspaceStore.compileDiagnostic).toEqual({
      level: 'warn',
      tag: 'wgpu',
      message: 'syntax error',
    });

    expect(authorWorkspaceStore.togglePaused()).toBe(true);
    expect(authorWorkspaceStore.paused).toBe(true);
  });
});
