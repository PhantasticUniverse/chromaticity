// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity
//
// Stage blackout / strobe as seen by the output window.
//
// The main window's `liveFxStore` lives in that window's JavaScript and
// never reached the output window, so the stage output ignored Blackout
// and Strobe. This store follows the shell's canonical state instead:
// `get_live_fx` on start, the `live-fx-changed` event for low latency, and
// a short poll as a safety net for changes that bypass `set_control`
// (OSC, MIDI, scripts).

import type { LiveFxPayload } from '../ipc/bindings';
import { registerStateMachine } from '../state';

/** Safety-net poll interval for changes that emit no event. */
export const STAGE_FX_POLL_MS = 250;

type UnlistenFn = () => void;

class StageFxStore {
  fx = $state<LiveFxPayload>({ blackout: false, strobe: false });

  #timer: ReturnType<typeof setInterval> | null = null;
  #unlisten: UnlistenFn | null = null;
  #running = false;
  /** Bumped by every event, so an older poll reply cannot overwrite it. */
  #eventSeq = 0;

  async #refresh(): Promise<void> {
    const seq = this.#eventSeq;
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      const next = await invoke<LiveFxPayload>('get_live_fx');
      if (this.#running && seq === this.#eventSeq) this.fx = next;
    } catch {
      // Outside the desktop shell there is no live FX source.
    }
  }

  /** Start following the shell; returns a stop function. */
  start(): () => void {
    if (this.#running) return () => this.stop();
    this.#running = true;
    void this.#refresh();
    this.#timer = setInterval(() => void this.#refresh(), STAGE_FX_POLL_MS);
    void (async () => {
      try {
        const { listen } = await import('@tauri-apps/api/event');
        const unlisten = await listen<LiveFxPayload>('live-fx-changed', (event) => {
          if (!this.#running) return;
          this.#eventSeq += 1;
          this.fx = event.payload;
        });
        if (this.#running) this.#unlisten = unlisten;
        else unlisten();
      } catch {
        // Event bridge unavailable (browser preview); the poll still runs.
      }
    })();
    return () => this.stop();
  }

  stop(): void {
    this.#running = false;
    if (this.#timer !== null) clearInterval(this.#timer);
    this.#timer = null;
    this.#unlisten?.();
    this.#unlisten = null;
  }
}

export const stageFxStore = new StageFxStore();

registerStateMachine('stageFx', () => ({ ...stageFxStore.fx }));
