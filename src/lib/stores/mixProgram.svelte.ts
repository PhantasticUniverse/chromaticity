// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

/**
 * Explicit Lifecycle State Machine for the Shell GPU Mix Program Thread
 * (`app/shell/src/program_thread.rs`, Milestones 4c-2..4c-5).
 *
 * Replaces 7 scattered component-level flags in `Mix.svelte`
 * (`nativeOutputLive`, `localRecordingActive`, `nativeProgramActive`,
 * `nativeProgramLive`, `programGpuFrameReady`, `nativeSceneLayerIds`,
 * `lastSyncedProgramJson`) with one discriminated union and monotonic
 * sequence-token guards against out-of-order IPC responses.
 *
 * States:
 * - `idle`     — no consumer needs the shell GPU program thread.
 * - `syncing`  — `set_mix_program_spec` is in flight for `syncSeq`.
 * - `active`   — shell GPU program thread is running; `nativeLayerIds` are
 *                rendered natively in Rust (skipping webview bridge pushes).
 * - `fallback` — Tauri IPC unavailable or returned `null`; Mix stays on the
 *                webview Canvas2D path.
 *
 * Registered via `registerStateMachine('mixProgram', ...)` for diagnostics/AX.
 */

import { untrack } from 'svelte';

import { clearMixProgram, setMixProgramSpec, type MixProgramLayerDto } from '../ipc/mix';
import { registerStateMachine } from '../state/diagnostics';

export interface MixProgramConsumers {
  readonly nativeOutput: boolean;
  readonly recording: boolean;
  readonly streaming: boolean;
  readonly studioMonitor: boolean;
}

export type MixProgramMachine =
  | { readonly kind: 'idle' }
  | {
      readonly kind: 'syncing';
      readonly syncSeq: number;
      readonly consumers: MixProgramConsumers;
    }
  | {
      readonly kind: 'active';
      readonly syncSeq: number;
      readonly consumers: MixProgramConsumers;
      readonly nativeLayerIds: ReadonlySet<string>;
      readonly monitorFrameReady: boolean;
      readonly lastMonitorSeq: number | null;
    }
  | {
      readonly kind: 'fallback';
      readonly syncSeq: number;
      readonly consumers: MixProgramConsumers;
      readonly reason: string;
    };

function anyConsumerActive(c: MixProgramConsumers): boolean {
  return c.nativeOutput || c.recording || c.streaming || c.studioMonitor;
}

class MixProgramStore {
  private machine = $state.raw<MixProgramMachine>({ kind: 'idle' });
  private seq = 0;
  private lastSpecJson = '';

  constructor() {
    registerStateMachine('mixProgram', () =>
      untrack(() => {
        const m = this.machine;
        switch (m.kind) {
          case 'idle':
            return { kind: 'idle', nativeLayerCount: 0, monitorFrameReady: false };
          case 'syncing':
            return {
              kind: 'syncing',
              consumers: m.consumers,
              nativeLayerCount: 0,
              monitorFrameReady: false,
            };
          case 'active':
            return {
              kind: 'active',
              consumers: m.consumers,
              nativeLayerCount: m.nativeLayerIds.size,
              monitorFrameReady: m.monitorFrameReady,
              lastMonitorSeq: m.lastMonitorSeq,
            };
          case 'fallback':
            return {
              kind: 'fallback',
              consumers: m.consumers,
              reason: m.reason,
              nativeLayerCount: 0,
              monitorFrameReady: false,
            };
        }
      }),
    );
  }

  get state(): MixProgramMachine {
    return this.machine;
  }

  /** True when the shell GPU program thread is actively driving output. */
  get isActive(): boolean {
    return this.machine.kind === 'active';
  }

  /** True when the Studio Mode GPU Program monitor canvas has painted a frame. */
  get isMonitorFrameReady(): boolean {
    return this.machine.kind === 'active' && this.machine.monitorFrameReady;
  }

  /** True when `layerId` is rendered natively in Rust and needs no webview bridge push. */
  isLayerNative(layerId: string): boolean {
    return this.machine.kind === 'active' && this.machine.nativeLayerIds.has(layerId);
  }

  /** Human-readable status label for the Mix monitor HUD badge. */
  get hudBadgeLabel(): string {
    switch (this.machine.kind) {
      case 'active':
        return 'GPU NATIVE';
      case 'syncing':
        return 'GPU SYNC';
      case 'fallback':
        return 'WEBVIEW FALLBACK';
      case 'idle':
        return 'STANDBY';
    }
  }

  /**
   * Reconcile the shell GPU program thread against the current active consumers
   * and serialized layer stack. Deduplicates unchanged payloads and guards
   * against stale out-of-order IPC replies via `syncSeq`.
   */
  sync(
    consumers: MixProgramConsumers,
    layers: readonly MixProgramLayerDto[],
    dissolve?: {
      readonly dissolve_outgoing_layers?: readonly MixProgramLayerDto[];
      readonly dissolve_progress?: number;
    },
  ): void {
    untrack(() => {
      if (!anyConsumerActive(consumers)) {
        if (this.machine.kind !== 'idle') {
          this.clear();
        }
        return;
      }

      const serialized = JSON.stringify(dissolve ? { layers, dissolve } : layers);
      if (serialized === this.lastSpecJson && this.machine.kind === 'active') {
        // Consumers may have changed (e.g. recording started while native output was live);
        // keep the active state and update consumer metadata without re-sending identical layers.
        this.machine = { ...this.machine, consumers };
        return;
      }

      const mySeq = ++this.seq;
      this.lastSpecJson = serialized;
      const prevActive = this.machine.kind === 'active' ? this.machine : null;
      if (!prevActive) {
        this.machine = { kind: 'syncing', syncSeq: mySeq, consumers };
      }

      void setMixProgramSpec(layers, dissolve)
        .then((nativeIds) => {
          if (this.seq !== mySeq) return; // Superseded by a newer sync() or clear().
          if (nativeIds !== null) {
            this.machine = {
              kind: 'active',
              syncSeq: mySeq,
              consumers,
              nativeLayerIds: new Set(nativeIds),
              monitorFrameReady: prevActive?.monitorFrameReady ?? false,
              lastMonitorSeq: prevActive?.lastMonitorSeq ?? null,
            };
          } else {
            this.machine = {
              kind: 'fallback',
              syncSeq: mySeq,
              consumers,
              reason: 'ipc-unavailable',
            };
          }
        })
        .catch(() => {
          if (this.seq !== mySeq) return;
          this.machine = {
            kind: 'fallback',
            syncSeq: mySeq,
            consumers,
            reason: 'ipc-error',
          };
        });
    });
  }

  /** Record that the Studio Mode Program monitor painted GPU frame `frameSeq`. */
  markMonitorFramePainted(frameSeq: number): void {
    untrack(() => {
      if (this.machine.kind !== 'active') return;
      if (this.machine.monitorFrameReady && this.machine.lastMonitorSeq === frameSeq) return;
      this.machine = {
        ...this.machine,
        monitorFrameReady: true,
        lastMonitorSeq: frameSeq,
      };
    });
  }

  /** Reset the monitor-frame-ready flag when leaving Studio Mode. */
  clearMonitorFrameReady(): void {
    untrack(() => {
      if (this.machine.kind !== 'active' || !this.machine.monitorFrameReady) return;
      this.machine = {
        ...this.machine,
        monitorFrameReady: false,
      };
    });
  }

  /** Stop the shell GPU program thread and return cleanly to `idle`. */
  clear(): void {
    untrack(() => {
      this.seq += 1;
      this.lastSpecJson = '';
      this.machine = { kind: 'idle' };
      void clearMixProgram();
    });
  }

  /** Reset in-memory state for unit tests without triggering IPC side effects. */
  reset(): void {
    this.seq += 1;
    this.lastSpecJson = '';
    this.machine = { kind: 'idle' };
  }
}

export const mixProgramStore = new MixProgramStore();
