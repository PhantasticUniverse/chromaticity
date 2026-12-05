// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity
//
// W51 AppShell shell-component tests — covers the W12 PR3 / W27 PR1 /
// W28 PR1 / W29 PR1 / W33a / W44 orchestration: route → view dispatch,
// always-on chrome (TopBar / SidebarRail / StatusBar), Perform-gated
// SnapBar mount, DegradedBanner default-on + dismiss + action routing,
// CrashResumeBanner default-off, Cmd+K / Ctrl+K window keydown listener
// for the CommandPalette, and the WatermarkOverlay capability gate.
//
// `routeStore` and `capabilitiesStore` are runes-backed singletons; the
// `afterEach` resets both back to their seed values so cross-test state
// cannot leak. `cleanup()` per `feedback_vitest_svelte_cleanup_required
// .md`. Several view branches (`AudioUniforms`, `Author`, `MIDI`) read
// `window.matchMedia` at mount time — `vi.stubGlobal('matchMedia', …)`
// per `feedback_vitest_matchmedia_stubglobal.md` covers them whether or
// not we route through them.

import '@testing-library/jest-dom/vitest';
import { cleanup, fireEvent, render } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import AppShell from './AppShell.svelte';
import * as recorderIpc from './ipc/recorder';
import { overlayStack } from './state';
import { capabilitiesStore, type CapabilitiesSnapshot } from './stores/capabilities.svelte';
import { djAutopilotStore } from './stores/djAutopilot.svelte';
import { midiBindingsStore } from './stores/midiBindings.svelte';
import { playlistStore } from './stores/playlist.svelte';
import { routeStore } from './stores/route.svelte';
import { setupWizardStore } from './stores/setupWizard.svelte';
import { stageDockStore } from './stores/stageDock.svelte';
import { stageOutputStatusStore } from './stores/stageOutputStatus.svelte';

function stubMatchMedia(): void {
  vi.stubGlobal('matchMedia', (query: string) => ({
    matches: false,
    media: query,
    onchange: null,
    addListener: vi.fn(),
    removeListener: vi.fn(),
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
    dispatchEvent: vi.fn(),
  }));
}

const SEED_CAPABILITIES: CapabilitiesSnapshot = capabilitiesStore.snapshot;

describe('AppShell orchestration', () => {
  beforeEach(() => {
    stubMatchMedia();
  });

  afterEach(() => {
    djAutopilotStore.reset();
    stageDockStore.reset();
    stageOutputStatusStore.reset();
    playlistStore.reset();
    setupWizardStore.close();
    overlayStack.reset();
    routeStore.set('perform');
    capabilitiesStore.setSnapshot(SEED_CAPABILITIES);
    cleanup();
    vi.useRealTimers();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it('renders the always-on chrome (topbar / rail / status / main grid)', () => {
    const { container } = render(AppShell);
    expect(container.querySelector('.app-shell')).not.toBeNull();
    expect(container.querySelector('.app-shell__topbar')).not.toBeNull();
    expect(container.querySelector('.app-shell__rail')).not.toBeNull();
    expect(container.querySelector('.app-shell__main')).not.toBeNull();
    expect(container.querySelector('.app-shell__status')).not.toBeNull();
    // SidebarRail's identifying nav + StatusBar's identifying footer must
    // both render regardless of the active route.
    expect(container.querySelector('nav.sidebar-rail')).not.toBeNull();
    expect(container.querySelector('footer.status-bar')).not.toBeNull();
  });

  it('routes to the Welcome view when routeStore.current=welcome', () => {
    routeStore.set('welcome');
    const { container } = render(AppShell);
    expect(container.querySelector('.welcome__headline')).not.toBeNull();
  });

  it('routes to the Settings view when routeStore.current=settings', () => {
    routeStore.set('settings');
    const { getByRole } = render(AppShell);
    // Settings emits an `<h1>Settings</h1>` per its top-of-view header.
    expect(getByRole('heading', { level: 1, name: 'Settings' })).toBeInTheDocument();
  });

  it('mounts the SnapBar only on the perform route', () => {
    routeStore.set('perform');
    const performRender = render(AppShell);
    expect(performRender.container.querySelector('.app-shell__snapbar')).not.toBeNull();
    expect(
      performRender.container.querySelector('.snap-bar[aria-label="Snap slots"]'),
    ).not.toBeNull();
    cleanup();

    routeStore.set('welcome');
    const welcomeRender = render(AppShell);
    expect(welcomeRender.container.querySelector('.app-shell__snapbar')).toBeNull();
    expect(welcomeRender.container.querySelector('.snap-bar')).toBeNull();
  });

  // Wave 2.3 Lane Q.2 (G.2) — DegradedBanner default visibility now
  // matches the bundle's `tweaks.emptyStates: false` default
  // (`Chromaticity.html` line 53), so the banner stays absent in the
  // unsigned local build until real adapter-health probing wires (or
  // the visibility flag is flipped in devtools). The previous two
  // tests asserted the always-on default-true posture; we keep the
  // wiring-coverage by collapsing them into a single "stays absent
  // by default" assertion.
  it('does not render the DegradedBanner by default (visibility flag off)', () => {
    routeStore.set('perform');
    const { container } = render(AppShell);
    expect(container.querySelector('.degraded-banner')).toBeNull();
  });

  it('does not render the CrashResumeBanner by default (visibility flag off)', () => {
    const { container } = render(AppShell);
    expect(container.querySelector('.crash-resume')).toBeNull();
  });

  it('opens the CommandPalette on Cmd+K and toggles it closed on a second Cmd+K', async () => {
    const { container } = render(AppShell);
    expect(container.querySelector('.command-palette')).toBeNull();
    await fireEvent.keyDown(window, { key: 'k', metaKey: true });
    expect(container.querySelector('.command-palette')).not.toBeNull();
    await fireEvent.keyDown(window, { key: 'k', metaKey: true });
    expect(container.querySelector('.command-palette')).toBeNull();
  });

  it('opens the CommandPalette on Ctrl+K (Windows / Linux modifier)', async () => {
    const { container } = render(AppShell);
    await fireEvent.keyDown(window, { key: 'k', ctrlKey: true });
    expect(container.querySelector('.command-palette')).not.toBeNull();
  });

  it('Cmd+K calls preventDefault to suppress the browser default search shortcut', async () => {
    render(AppShell);
    const event = new KeyboardEvent('keydown', { key: 'k', metaKey: true, cancelable: true });
    window.dispatchEvent(event);
    expect(event.defaultPrevented).toBe(true);
  });

  it('does not open the CommandPalette when shift is held with Cmd+K (modifier guard)', async () => {
    const { container } = render(AppShell);
    await fireEvent.keyDown(window, { key: 'k', metaKey: true, shiftKey: true });
    expect(container.querySelector('.command-palette')).toBeNull();
  });

  it('renders the WatermarkOverlay when the render.watermark.off capability is denied', () => {
    capabilitiesStore.setSnapshot({
      licensed: false,
      capabilities: {},
      platform: 'macos',
    });
    const { container } = render(AppShell);
    const watermark = container.querySelector('.watermark');
    expect(watermark).not.toBeNull();
    expect(watermark?.textContent).toContain('Chromaticity');
  });

  it('hides the WatermarkOverlay when the render.watermark.off capability is held', () => {
    capabilitiesStore.setSnapshot({
      licensed: true,
      capabilities: { 'render.watermark.off': true },
      platform: 'macos',
    });
    const { container } = render(AppShell);
    expect(container.querySelector('.watermark')).toBeNull();
  });

  it('removes the window keydown listener when the AppShell unmounts', () => {
    const { unmount, container } = render(AppShell);
    unmount();
    // After unmount the keydown handler must be detached: dispatching
    // Cmd+K must NOT toggle a CommandPalette into existence anywhere
    // (the document is now empty of AppShell-rooted markup, but a
    // leaked listener would still flip `commandPaletteOpen` and any
    // ghost render of the widget — checking the document for the
    // dialog class is the observable contract).
    fireEvent.keyDown(window, { key: 'k', metaKey: true });
    expect(container.querySelector('.command-palette')).toBeNull();
    expect(document.querySelector('.command-palette')).toBeNull();
  });

  it('mounts SetupWizard, syncs overlayStack setup-wizard, and closes cleanly on Escape', async () => {
    const { queryByRole, getByRole } = render(AppShell);
    expect(queryByRole('dialog', { name: 'Connection & Rig Setup Wizard' })).toBeNull();

    setupWizardStore.open('welcome');
    await vi.waitFor(() => {
      expect(getByRole('dialog', { name: 'Connection & Rig Setup Wizard' })).toBeInTheDocument();
      expect(overlayStack.isOpen('setup-wizard')).toBe(true);
    });

    await fireEvent.keyDown(window, { key: 'Escape' });
    await vi.waitFor(() => {
      expect(setupWizardStore.isOpen).toBe(false);
      expect(overlayStack.isOpen('setup-wizard')).toBe(false);
    });
  });

  it('auto-starts the MIDI performance listener on mount even with 0 learned bindings (0xF8 clock flow)', async () => {
    midiBindingsStore.reset();
    expect(midiBindingsStore.bindings.length).toBe(0);
    const startSpy = vi.spyOn(midiBindingsStore, 'startListening').mockResolvedValue(0);

    render(AppShell);

    await vi.waitFor(() => {
      expect(startSpy).toHaveBeenCalledTimes(1);
    });
  });

  it('labels the docked preview drawer header MONITOR · <Scene> on secondary routes', async () => {
    routeStore.set('library');
    stageDockStore.setOpen(true);
    const { container } = render(AppShell);

    const title = container.querySelector('.stage-dock__title');
    expect(title?.textContent?.trim()).toBe('MONITOR · Glitch');
  });

  it('excludes the docked MONITOR drawer on settings to avoid duplicate preview canvases', () => {
    expect(stageDockStore.isEligibleRoute('settings')).toBe(false);
    routeStore.set('settings');
    stageDockStore.setOpen(true);
    const { container } = render(AppShell);

    expect(container.querySelector('.stage-dock__title')).toBeNull();
  });

  it('labels the toggle-stage-dock CommandPalette action meta as MONITOR', async () => {
    const { container } = render(AppShell);
    await fireEvent.keyDown(window, { key: 'k', metaKey: true });

    const rows = Array.from(container.querySelectorAll('.command-palette__row'));
    const dockRow = rows.find((row) =>
      row
        .querySelector('.command-palette__row-label')
        ?.textContent?.includes('View: Toggle Stage Monitor Dock'),
    );
    expect(dockRow).toBeDefined();
    expect(dockRow?.querySelector('.command-palette__row-meta')?.textContent?.trim()).toBe(
      'MONITOR',
    );
  });

  it('drives playlistStore.advanceActiveCue with djAutopilotStore.crossfadeMs on phrase ticks', async () => {
    vi.useFakeTimers();
    const advanceSpy = vi.spyOn(playlistStore, 'advanceActiveCue').mockResolvedValue(undefined);
    djAutopilotStore.enable({ phraseIntervalBars: 8, crossfadeMs: 1500 });

    render(AppShell);
    // 8 bars * 4 beats * (60_000 / 120 BPM) = 16_000 ms
    await vi.advanceTimersByTimeAsync(16_050);

    expect(advanceSpy).toHaveBeenCalledWith(1500);
  });

  it('triggers save_replay_buffer globally on Shift+R from any route and shows status toast', async () => {
    const saveSpy = vi.spyOn(recorderIpc, 'saveReplayBuffer').mockResolvedValue({
      path: '/recordings/replay-global.mp4',
      bytes_written: 256_000,
      gop_count: 15,
      packet_count: 450,
      duration_90khz: 1_350_000,
    });

    routeStore.set('library');
    const { getByTestId } = render(AppShell);

    const event = new KeyboardEvent('keydown', {
      key: 'R',
      shiftKey: true,
      cancelable: true,
    });
    window.dispatchEvent(event);
    expect(event.defaultPrevented).toBe(true);

    await vi.waitFor(() => {
      expect(saveSpy).toHaveBeenCalledTimes(1);
      expect(getByTestId('app-replay-toast')).toHaveTextContent('Replay saved (15s)');
    });
  });

  it('ignores global Shift+R inside editable elements or when Cmd/Ctrl/Alt modifiers are held', async () => {
    const saveSpy = vi.spyOn(recorderIpc, 'saveReplayBuffer').mockResolvedValue(null);

    routeStore.set('perform');
    render(AppShell);

    const input = document.createElement('input');
    document.body.appendChild(input);
    const select = document.createElement('select');
    document.body.appendChild(select);
    const textarea = document.createElement('textarea');
    document.body.appendChild(textarea);

    try {
      await fireEvent.keyDown(input, { key: 'R', shiftKey: true });
      await fireEvent.keyDown(select, { key: 'R', shiftKey: true });
      await fireEvent.keyDown(textarea, { key: 'R', shiftKey: true });
      await fireEvent.keyDown(window, { key: 'R', shiftKey: true, metaKey: true });
      await fireEvent.keyDown(window, { key: 'R', shiftKey: true, ctrlKey: true });
      await fireEvent.keyDown(window, { key: 'R', shiftKey: true, altKey: true });
      expect(saveSpy).not.toHaveBeenCalled();
    } finally {
      input.remove();
      select.remove();
      textarea.remove();
    }
  });
});
