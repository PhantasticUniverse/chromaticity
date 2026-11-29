// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity
//
// The output window must follow the shell's blackout / strobe state:
// `get_live_fx` on mount and the `live-fx-changed` event afterwards.

import '@testing-library/jest-dom/vitest';
import { cleanup, render } from '@testing-library/svelte';
import { tick } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const { invokeMock, listenMock, handlers } = vi.hoisted(() => {
  const handlers: Array<(event: { payload: unknown }) => void> = [];
  return {
    handlers,
    invokeMock: vi.fn(),
    listenMock: vi.fn((_name: string, cb: (event: { payload: unknown }) => void) => {
      handlers.push(cb);
      return Promise.resolve(() => {});
    }),
  };
});

vi.mock('@tauri-apps/api/core', () => ({ invoke: invokeMock }));
vi.mock('@tauri-apps/api/event', () => ({ listen: listenMock }));

import OutputStage from './OutputStage.svelte';
import { stageFxStore } from '../stores/stageFx.svelte';

async function flush(): Promise<void> {
  for (let i = 0; i < 5; i++) {
    await new Promise((resolve) => setTimeout(resolve, 0));
    await tick();
  }
}

describe('OutputStage live FX', () => {
  beforeEach(() => {
    vi.stubGlobal('matchMedia', (query: string) => ({
      matches: false,
      media: query,
      addEventListener: () => {},
      removeEventListener: () => {},
      addListener: () => {},
      removeListener: () => {},
      onchange: null,
      dispatchEvent: () => false,
    }));
    handlers.length = 0;
    invokeMock.mockReset();
    listenMock.mockClear();
    stageFxStore.stop();
    stageFxStore.fx = { blackout: false, strobe: false };
  });

  afterEach(() => {
    cleanup();
    stageFxStore.stop();
    vi.unstubAllGlobals();
  });

  it('blacks out when the shell reports blackout on mount', async () => {
    invokeMock.mockImplementation((cmd: string) =>
      cmd === 'get_live_fx'
        ? Promise.resolve({ blackout: true, strobe: false })
        : new Promise(() => {}),
    );
    const { findByLabelText } = render(OutputStage);
    expect(await findByLabelText('Stage blackout active')).toBeInTheDocument();
  });

  it('follows live-fx-changed events for strobe and blackout', async () => {
    invokeMock.mockImplementation((cmd: string) =>
      cmd === 'get_live_fx'
        ? Promise.resolve({ blackout: false, strobe: false })
        : new Promise(() => {}),
    );
    const { container, queryByLabelText } = render(OutputStage);
    await flush();
    expect(listenMock).toHaveBeenCalledWith('live-fx-changed', expect.any(Function));
    expect(queryByLabelText('Stage blackout active')).toBeNull();

    handlers.forEach((h) => h({ payload: { blackout: false, strobe: true } }));
    await flush();
    expect(container.querySelector('.output-stage__strobe')).not.toBeNull();

    handlers.forEach((h) => h({ payload: { blackout: true, strobe: false } }));
    await flush();
    expect(queryByLabelText('Stage blackout active')).toBeInTheDocument();
    expect(container.querySelector('.output-stage__strobe')).toBeNull();
  });

  it('renders no picture of its own in native mode', async () => {
    const original = window.location.href;
    window.history.replaceState(null, '', '/?mode=output&native=1');
    try {
      invokeMock.mockReturnValue(new Promise(() => {}));
      const { container } = render(OutputStage);
      await flush();
      expect(container.querySelector('[data-native="true"]')).not.toBeNull();
      expect(container.querySelector('canvas')).toBeNull();
      expect(invokeMock).not.toHaveBeenCalledWith('get_live_fx');
    } finally {
      window.history.replaceState(null, '', original);
    }
  });
});
