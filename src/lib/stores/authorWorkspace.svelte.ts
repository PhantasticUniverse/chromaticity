// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

/**
 * Explicit state machine for the Author IDE disk-hydration, live GPU shader
 * compilation, and preview pause lifecycle.
 *
 * Replaces loose `diskHydrateSeq`, `liveCompileDiagnostic`, and `paused` flags
 * in `Author.svelte`, prevents stale out-of-order disk reads via monotonic
 * sequence IDs, and registers with `src/lib/state/diagnostics.ts`.
 */

import { untrack } from 'svelte';

import { registerStateMachine } from '../state/diagnostics';

export type AuthorHydrationState =
  | { readonly state: 'idle' }
  | { readonly state: 'loading'; readonly scenePath: string; readonly seq: number }
  | { readonly state: 'ready'; readonly scenePath: string }
  | { readonly state: 'error'; readonly scenePath: string; readonly message: string };

export type AuthorCompileState =
  | { readonly state: 'idle' }
  | { readonly state: 'compiling'; readonly sceneId: string }
  | {
      readonly state: 'ok';
      readonly sceneId: string;
      readonly frameMs: number;
      readonly message: string;
    }
  | { readonly state: 'error'; readonly sceneId: string; readonly message: string };

class AuthorWorkspaceStore {
  private hydrationState = $state<AuthorHydrationState>({ state: 'idle' });
  private compileState = $state<AuthorCompileState>({ state: 'idle' });
  private pausedState = $state<boolean>(false);
  private hydrateSeq = 0;

  constructor() {
    registerStateMachine('authorWorkspace', () => ({
      state: this.compileState.state,
      hydration: this.hydrationState.state,
      paused: this.pausedState,
      scenePath: 'scenePath' in this.hydrationState ? this.hydrationState.scenePath : null,
      sceneId: 'sceneId' in this.compileState ? this.compileState.sceneId : null,
    }));
  }

  get hydration(): AuthorHydrationState {
    return this.hydrationState;
  }

  get compile(): AuthorCompileState {
    return this.compileState;
  }

  get paused(): boolean {
    return this.pausedState;
  }

  get compileDiagnostic(): { level: 'ok' | 'warn'; tag: string; message: string } | null {
    if (this.compileState.state === 'ok') {
      return { level: 'ok', tag: 'wgpu', message: this.compileState.message };
    }
    if (this.compileState.state === 'error') {
      return { level: 'warn', tag: 'wgpu', message: this.compileState.message };
    }
    return null;
  }

  beginHydrate(scenePath: string): number {
    return untrack(() => {
      const seq = ++this.hydrateSeq;
      this.hydrationState = { state: 'loading', scenePath, seq };
      return seq;
    });
  }

  completeHydrate(seq: number, scenePath: string): boolean {
    return untrack(() => {
      if (seq !== this.hydrateSeq) return false;
      this.hydrationState = { state: 'ready', scenePath };
      return true;
    });
  }

  failHydrate(seq: number, scenePath: string, message: string): boolean {
    return untrack(() => {
      if (seq !== this.hydrateSeq) return false;
      this.hydrationState = { state: 'error', scenePath, message };
      return true;
    });
  }

  beginCompile(sceneId: string): void {
    untrack(() => {
      this.compileState = { state: 'compiling', sceneId };
    });
  }

  completeCompile(sceneId: string, frameMs: number): void {
    untrack(() => {
      this.compileState = {
        state: 'ok',
        sceneId,
        frameMs,
        message: `Compiled & rendered (${frameMs.toFixed(1)} ms)`,
      };
    });
  }

  failCompile(sceneId: string, message: string): void {
    untrack(() => {
      this.compileState = { state: 'error', sceneId, message };
    });
  }

  clearCompileDiagnostic(): void {
    untrack(() => {
      this.compileState = { state: 'idle' };
    });
  }

  togglePaused(): boolean {
    return untrack(() => {
      this.pausedState = !this.pausedState;
      return this.pausedState;
    });
  }

  setPaused(paused: boolean): void {
    untrack(() => {
      this.pausedState = paused;
    });
  }

  reset(): void {
    untrack(() => {
      this.hydrateSeq += 1;
      this.hydrationState = { state: 'idle' };
      this.compileState = { state: 'idle' };
      this.pausedState = false;
    });
  }
}

export const authorWorkspaceStore = new AuthorWorkspaceStore();
