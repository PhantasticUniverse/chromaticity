// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity
//
// Wave 1c-β Phase 4 Lane B Syphon source-picker + output-publish
// singleton store, backed by `AsyncResource<readonly SyphonServerPayload[]>`.

import { untrack } from 'svelte';

import type { SyphonOutputStatusPayload } from '../ipc/bindings/SyphonOutputStatusPayload';
import type { SyphonServerPayload } from '../ipc/bindings/SyphonServerPayload';
import { listSyphonServers, publishSyphonOutput, unpublishSyphonOutput } from '../ipc/syphon';
import {
  beginRequest,
  failRequest,
  formatErrorMessage,
  idleResource,
  isResourceLoading,
  registerStateMachine,
  resourceError,
  succeedRequest,
  type AsyncResource,
} from '../state';

const PERSISTED_INPUT_KEY = 'chromaticity.syphon.selectedInput';
export const DEFAULT_OUTPUT_NAME = 'Chromaticity Performance';

export type SyphonOutputState =
  | { readonly kind: 'idle'; readonly status: SyphonOutputStatusPayload }
  | {
      readonly kind: 'publishing';
      readonly reqSeq: number;
      readonly status: SyphonOutputStatusPayload;
    }
  | { readonly kind: 'published'; readonly status: SyphonOutputStatusPayload }
  | {
      readonly kind: 'unpublishing';
      readonly reqSeq: number;
      readonly status: SyphonOutputStatusPayload;
    };

const INACTIVE_OUTPUT_STATUS: SyphonOutputStatusPayload = {
  active: false,
  server_name: null,
};

class SyphonStore {
  /** Explicit discriminated state machine for server enumeration. */
  serversMachine: AsyncResource<readonly SyphonServerPayload[]> = $state(idleResource([]));

  /** Operator-selected input server UUID, or `null`. */
  selectedInput = $state<string | null>(null);

  /** Explicit discriminated output-publish lifecycle (default-off per ADR-013 / ADR-016 / ADR-021 §10). */
  outputMachine: SyphonOutputState = $state({ kind: 'idle', status: INACTIVE_OUTPUT_STATUS });

  /** Last publish/unpublish error when distinct from server-list errors. */
  #outputError = $state<string | null>(null);

  #reqId = 0;
  #outputReqSeq = 0;

  get output(): SyphonOutputStatusPayload {
    return this.outputMachine.status;
  }

  get outputState(): SyphonOutputState['kind'] {
    return this.outputMachine.kind;
  }

  get isOutputBusy(): boolean {
    return this.outputMachine.kind === 'publishing' || this.outputMachine.kind === 'unpublishing';
  }

  get servers(): readonly SyphonServerPayload[] {
    return this.serversMachine.data;
  }

  set servers(value: readonly SyphonServerPayload[]) {
    this.serversMachine = { kind: 'ready', requestId: ++this.#reqId, data: value };
  }

  get isLoading(): boolean {
    return isResourceLoading(this.serversMachine);
  }

  get error(): string | null {
    return this.#outputError ?? resourceError(this.serversMachine);
  }

  set error(value: string | null) {
    this.#outputError = value;
  }

  async refreshServers(): Promise<void> {
    const reqId = ++this.#reqId;
    this.#outputError = null;
    this.serversMachine = beginRequest(
      untrack(() => this.serversMachine),
      reqId,
    );
    try {
      const fresh = await listSyphonServers();
      this.serversMachine = succeedRequest(
        untrack(() => this.serversMachine),
        reqId,
        fresh,
      );
    } catch (e) {
      this.serversMachine = failRequest(
        untrack(() => this.serversMachine),
        reqId,
        formatErrorMessage(e),
        [],
      );
    }
  }

  async publishOutput(name: string): Promise<void> {
    const current = untrack(() => this.outputMachine);
    if (current.kind === 'publishing' || current.kind === 'unpublishing') {
      return;
    }
    const reqSeq = ++this.#outputReqSeq;
    const priorStatus = current.status;
    this.#outputError = null;
    this.outputMachine = { kind: 'publishing', reqSeq, status: priorStatus };
    try {
      const next = await publishSyphonOutput(name);
      if (reqSeq !== this.#outputReqSeq) return;
      this.outputMachine = next.active
        ? { kind: 'published', status: next }
        : { kind: 'idle', status: next };
    } catch (e) {
      if (reqSeq !== this.#outputReqSeq) return;
      this.#outputError = formatErrorMessage(e);
      this.outputMachine = priorStatus.active
        ? { kind: 'published', status: priorStatus }
        : { kind: 'idle', status: priorStatus };
    }
  }

  async unpublishOutput(): Promise<void> {
    const current = untrack(() => this.outputMachine);
    if (current.kind === 'publishing' || current.kind === 'unpublishing') {
      return;
    }
    const reqSeq = ++this.#outputReqSeq;
    const priorStatus = current.status;
    this.#outputError = null;
    this.outputMachine = { kind: 'unpublishing', reqSeq, status: priorStatus };
    try {
      const next = await unpublishSyphonOutput();
      if (reqSeq !== this.#outputReqSeq) return;
      this.outputMachine = next.active
        ? { kind: 'published', status: next }
        : { kind: 'idle', status: next };
    } catch (e) {
      if (reqSeq !== this.#outputReqSeq) return;
      this.#outputError = formatErrorMessage(e);
      this.outputMachine = priorStatus.active
        ? { kind: 'published', status: priorStatus }
        : { kind: 'idle', status: priorStatus };
    }
  }

  selectInput(uuid: string | null): void {
    this.selectedInput = uuid;
    if (typeof localStorage === 'undefined') return;
    try {
      if (uuid) {
        localStorage.setItem(PERSISTED_INPUT_KEY, uuid);
      } else {
        localStorage.removeItem(PERSISTED_INPUT_KEY);
      }
    } catch {
      // Swallow storage exceptions — in-memory selection stays intact.
    }
  }

  loadPersistedSelection(): void {
    if (typeof localStorage === 'undefined') return;
    try {
      const persisted = localStorage.getItem(PERSISTED_INPUT_KEY);
      if (persisted) this.selectedInput = persisted;
    } catch {
      // Swallow — no persisted selection is the safe default.
    }
  }

  reset(): void {
    this.#reqId += 1;
    this.#outputReqSeq += 1;
    this.serversMachine = idleResource([]);
    this.selectedInput = null;
    this.outputMachine = { kind: 'idle', status: INACTIVE_OUTPUT_STATUS };
    this.#outputError = null;
  }
}

export const syphonStore = new SyphonStore();

registerStateMachine('syphon', () => ({
  kind: syphonStore.serversMachine.kind,
  serverCount: syphonStore.servers.length,
  outputState: syphonStore.outputMachine.kind,
  outputActive: syphonStore.output.active,
  error: syphonStore.error,
}));
