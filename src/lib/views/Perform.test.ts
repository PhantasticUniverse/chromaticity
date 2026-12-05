// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity
//
// W59 Perform view tests — routed-view backfill for the largest non-
// Settings/Author/MIDI view (1108 LoC, default route). Bundle source:
// `chromaticity-planning/ui-predev-bundle-v0.2-beta/views/perform.jsx`
// `PerformView` (variant === 'classic'). The view holds local `$state`
// only — no IPC, no store writes — so route/capability stores stay
// untouched and the only `afterEach` work is `cleanup()` plus the
// `vi.unstubAllGlobals()` paired with the rAF widget `matchMedia` stub.
//
// Per the user-memory `feedback_vitest_svelte_cleanup_required.md` the
// `afterEach(cleanup)` is mandatory; per `feedback_vitest_matchmedia_stubglobal.md`
// the AudioReactivity / VuStereo rAF widgets composed inside Perform
// consult `prefers-reduced-motion`, so `vi.stubGlobal('matchMedia', …)`
// is set up in `beforeEach` and torn down in `afterEach`. Canvas
// `getContext()` warnings from jsdom are expected and harmless; this
// suite never asserts widget internals beyond their landmark presence.
//
// Coverage axis (15 tests):
//   1. section landmark + 3-column structure
//   2. Scene Controls panel header (title + scene name)
//   3. Meta Controls panel header
//   4. Media panel header + media filter tablist
//   5. Audio Reactivity panel landmark
//   6. Scenes panel landmark + 14-row scene count tally
//   7. Composed widgets (CrossFader / VuStereo / AudioReactivity)
//   8. Media tab switching writes local state (active class + aria-selected)
//   9. Media-card click selects + flips aria-pressed; none is the default
//  10. Test-card media tile feeds scene media (push IPC) and keeps the scene preview
//  11. Scene-row click marks aria-current and pulses the active row
//  12. Rail mode buttons toggle aria-pressed (scenes / presets / edit / add)
//  13. Perform / Edit mode toggle marks the primary button
//  14. Media tab filter — Live shows webcam-kind only, Media excludes
//      webcam (Wave 2.4 Lane PERF.E); the prior setlist-<select>
//      coverage retired with the dropdown.
//  15. Default-paint state matches fixture defaults (active scene/media indices)

import '@testing-library/jest-dom/vitest';
import { within } from '@testing-library/dom';
import { cleanup, fireEvent, render } from '@testing-library/svelte';
import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { tick } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

// Wave 2.1 Lane A.4 — invoke mock for the preset-rail click +
// playlist-nav button assertions below. The view's mount-time
// `$effect` also calls `presetStore.refresh()` + `playlistStore.refresh()`
// which would otherwise dynamic-import-fail in vitest jsdom; the
// mock keeps the in-test invocations observable while the rest of
// the view's IPC paths (Lane A.1 loaded-scene hydrate, Lane A.2
// `dispatchAndRead`) swallow their no-runtime errors as before.
const { invokeMock } = vi.hoisted(() => ({
  invokeMock: vi.fn<(cmd: string, args?: unknown) => Promise<unknown>>(),
}));
vi.mock('@tauri-apps/api/core', () => ({
  invoke: invokeMock,
  isTauri: () => false,
}));

import Perform from './Perform.svelte';
import { BUNDLED_LIBRARY_CATALOG } from '../data/bundled-library-catalog';
import { MEDIA_DEFAULT_ACTIVE_INDEX, MEDIA_TABS } from '../data/perform-fixtures';
import { djAutopilotStore } from '../stores/djAutopilot.svelte';
import { clearCache as clearLibraryCache } from '../stores/library';
import { loadedSceneStore } from '../stores/loadedScene.svelte';
import { performVariantStore } from '../stores/performVariant.svelte';
import { playlistStore } from '../stores/playlist.svelte';
import { presetStore } from '../stores/preset.svelte';
import { routeStore } from '../stores/route.svelte';
import { sceneMediaStore } from '../stores/sceneMedia.svelte';
import { stageOutputStatusStore } from '../stores/stageOutputStatus.svelte';
import { youtubeLayerStore } from '../stores/youtubeLayer.svelte';

function stubMatchMedia(reduce: boolean): void {
  vi.stubGlobal('matchMedia', (query: string) => ({
    matches: reduce && query.includes('prefers-reduced-motion: reduce'),
    media: query,
    onchange: null,
    addListener: vi.fn(),
    removeListener: vi.fn(),
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
    dispatchEvent: vi.fn(),
  }));
}

type TauriConfig = {
  bundle?: {
    resources?: Record<string, string>;
  };
};

function bundledSceneResourceIds(): Set<string> {
  const configPath = join(process.cwd(), 'app/shell/tauri.conf.json');
  const config = JSON.parse(readFileSync(configPath, 'utf8')) as TauriConfig;
  const resources = Object.values(config.bundle?.resources ?? {});
  const ids = new Set<string>();
  for (const dest of resources) {
    const match = dest.match(
      /^scenes\/(?:library|welcome|examples)\/([^/]+)\.chroma\/scene\.json$/,
    );
    if (match?.[1]) ids.add(match[1]);
  }
  return ids;
}

beforeEach(() => {
  stubMatchMedia(false);
  // Wave 2.1 Lane B.1 — the layout-variant store is a module singleton
  // (persisted to localStorage). Force it to the bundle/wireframe
  // default before each test so prior cases that switched variant
  // can't leak into the next render.
  performVariantStore.set('classic');
  // Wave 2.1 Lane A.4 — reset preset + playlist singleton stores and
  // the invoke mock so prior cases can't leak active-preset /
  // cursor state into the next render. The default mock returns
  // `null` so mount-time `refresh()` calls in `$effect` see
  // "no active preset, cursor=0".
  invokeMock.mockReset();
  invokeMock.mockResolvedValue(null);
  presetStore.reset();
  playlistStore.reset();
  // Wave 2.4 Lane PERF.B — reset the loaded-scene store so the active
  // setlist row marker starts from the no-snapshot baseline. The
  // mount-time `loadedSceneStore.hydrate()` then dynamic-imports the
  // mocked invoke and resolves to `null` (no scene loaded).
  loadedSceneStore.reset();
  // Library store keeps a module-level cache; clear it so the
  // setlist-row click test re-fetches via the mocked invoke instead
  // of replaying a prior test's `null` cached value.
  clearLibraryCache();
  djAutopilotStore.reset();
  stageOutputStatusStore.reset();
  routeStore.set('perform');
  youtubeLayerStore.reset();
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  cleanup();
  djAutopilotStore.reset();
  stageOutputStatusStore.reset();
  sceneMediaStore.reset();
  // Restore the default variant, route, and YouTube layer for the next block.
  performVariantStore.set('classic');
  routeStore.set('perform');
  youtubeLayerStore.reset();
});

describe('Perform view', () => {
  it('renders the classic variant as the 2-column default layout', () => {
    const { container, getByLabelText } = render(Perform);
    expect(getByLabelText('Perform')).toBeInTheDocument();
    // Classic variant: left + right columns, no middle.
    expect(container.querySelector('.perform--classic')).not.toBeNull();
    expect(container.querySelector('.perform--console')).toBeNull();
    expect(container.querySelector('.perform__col-left')).not.toBeNull();
    expect(container.querySelector('.perform__col-right')).not.toBeNull();
    expect(container.querySelector('.perform__col-middle')).toBeNull();
    // Section carries data-variant for E2E / a11y inspection.
    expect(getByLabelText('Perform').getAttribute('data-variant')).toBe('classic');
  });

  it('renders the console variant as a 3-column layout when the store flips', () => {
    performVariantStore.set('console');
    const { container, getByLabelText } = render(Perform);
    expect(getByLabelText('Perform')).toBeInTheDocument();
    expect(container.querySelector('.perform--console')).not.toBeNull();
    expect(container.querySelector('.perform--classic')).toBeNull();
    expect(container.querySelector('.perform__col-left')).not.toBeNull();
    expect(container.querySelector('.perform__col-middle')).not.toBeNull();
    expect(container.querySelector('.perform__col-right')).not.toBeNull();
    expect(getByLabelText('Perform').getAttribute('data-variant')).toBe('console');
    // Preview lives inside the full-width studio letterbox wrapper in the middle column.
    const middleCol = container.querySelector('.perform__col-middle');
    expect(middleCol?.querySelector('.perform__preview > .preview')).not.toBeNull();
  });

  it('renders the Scene Controls panel with the Glitch scene name', () => {
    const { getByLabelText } = render(Perform);
    const panel = getByLabelText('Scene Controls');
    expect(panel).toBeInTheDocument();
    // Title is "Scene Controls · Glitch" — `Glitch` lives in its own
    // `<span class="panel__title-name">` so we can scope the assertion.
    expect(within(panel).getByText('Glitch')).toBeInTheDocument();
  });

  it('marks scene control rows whose preview adapter is not wired', () => {
    loadedSceneStore.snapshot = {
      id: 'demo-kaleido',
      path: '/fake/Resources/scenes/library/demo-kaleido.chroma',
      name: 'Demo Kaleido',
      credit: '',
      description: 'Six-fold radial mirror with drifting hue and a soft warp envelope.',
      controls: [
        {
          name: 'rotation_speed',
          kind: 'Slider',
          default: 0.25,
          min: 0,
          max: 1,
          ui_group: 'motion',
          description: null,
          label: null,
          labels: null,
          values: null,
        },
        {
          name: 'invert',
          kind: 'Toggle',
          default: false,
          min: null,
          max: null,
          ui_group: 'fx',
          description: null,
          label: null,
          labels: null,
          values: null,
        },
        {
          name: 'focus',
          kind: 'Xy',
          default: [0.5, 0.5],
          min: null,
          max: null,
          ui_group: 'geometry',
          description: null,
          label: null,
          labels: null,
          values: null,
        },
      ],
      schema_version: 1,
    };

    const { getByLabelText } = render(Perform);
    const panel = getByLabelText('Scene Controls');

    expect(within(panel).getByText('rotation_speed').closest('.cg-row')).toHaveAttribute(
      'data-preview-wired',
      'true',
    );
    expect(within(panel).getByText('invert').closest('.cg-row')).toHaveAttribute(
      'data-preview-wired',
      'true',
    );
    const focusRow = within(panel).getByText('focus').closest('.cg-row');
    expect(focusRow).toHaveAttribute('data-preview-wired', 'false');
    expect(focusRow).toHaveAttribute('title', 'engine-only — preview adapter not implemented');
  });

  it('renders the Meta Controls panel landmark', () => {
    const { getByLabelText } = render(Perform);
    const panel = getByLabelText('Meta Controls');
    expect(panel).toBeInTheDocument();
    expect(within(panel).getByText('Meta Controls')).toBeInTheDocument();
  });

  it('renders the Media panel with all three filter tabs', () => {
    const { getByLabelText, getByRole } = render(Perform);
    const panel = getByLabelText('Media');
    expect(panel).toBeInTheDocument();
    const tablist = getByRole('tablist', { name: 'Media filter' });
    expect(tablist).toBeInTheDocument();
    for (const tab of MEDIA_TABS) {
      expect(within(tablist).getByRole('tab', { name: tab })).toBeInTheDocument();
    }
    // Default active tab is `'all'`.
    expect(within(tablist).getByRole('tab', { name: 'all' })).toHaveAttribute(
      'aria-selected',
      'true',
    );
  });

  it('omits the Audio Reactivity panel in the classic variant', () => {
    const { queryByLabelText } = render(Perform);
    // Classic variant matches the bundle's `variant === "classic"`
    // branch (perform.jsx 149-167) — no Audio Reactivity panel.
    expect(queryByLabelText('Audio reactivity')).toBeNull();
  });

  it('renders the Audio Reactivity panel landmark in the console variant', () => {
    performVariantStore.set('console');
    const { getByLabelText } = render(Perform);
    const panel = getByLabelText('Audio reactivity');
    expect(panel).toBeInTheDocument();
    // The composed AudioReactivity widget exposes its own role=img wrapper.
    expect(
      within(panel).getByRole('img', { name: 'Audio reactivity preview' }),
    ).toBeInTheDocument();
  });

  it('renders the Scenes panel with the real bundled scene catalog count and zero fictional fixtures', () => {
    const { container, getByLabelText } = render(Perform);
    const panel = getByLabelText('Scenes');
    expect(panel).toBeInTheDocument();
    // Immediate first-paint fallback shows all BUNDLED_LIBRARY_CATALOG scenes.
    expect(within(panel).getByText(`${BUNDLED_LIBRARY_CATALOG.length} scenes`)).toBeInTheDocument();
    expect(container.textContent).toContain(BUNDLED_LIBRARY_CATALOG[0]!.title);
    expect(container.textContent).not.toContain('Quicksand');
    expect(container.textContent).not.toContain('Ink Shot');
    expect(container.textContent).not.toContain('Hex Array');
  });

  it('composes the expected widget primitives (CrossFader · VuStereo · AudioReactivity)', () => {
    // CrossFader + VuStereo render in both variants (Scene + Meta
    // Wave 2.3 Lane Q.2 (G.3 + G.4) — CrossFader removed from Scene
    // Controls and VuStereo removed from Meta Controls per the
    // canonical `perform.jsx` classic variant. Only AudioReactivity
    // remains; the chrome assertions now cover the panel presence
    // (Scene Controls + Meta Controls) plus AudioReactivity. The
    // CrossFader widget is still exported from `../widgets` for
    // future re-adoption; the VuStereo widget lives in the top bar
    // (Wave 2.1 Lane B.2 transport HUD).
    performVariantStore.set('console');
    const { container, getByLabelText } = render(Perform);
    expect(getByLabelText('Scene Controls')).not.toBeNull();
    expect(getByLabelText('Meta Controls')).not.toBeNull();
    // AudioReactivity only renders in the console variant per the
    // bundle; the panel exposes the canonical class.
    expect(container.querySelector('.audio-reactivity')).not.toBeNull();
  });

  it('clicking a media filter tab updates aria-selected + active class', async () => {
    const { getByRole } = render(Perform);
    const tablist = getByRole('tablist', { name: 'Media filter' });
    const liveTab = within(tablist).getByRole('tab', { name: 'live' });
    expect(liveTab).toHaveAttribute('aria-selected', 'false');
    await fireEvent.click(liveTab);
    expect(liveTab).toHaveAttribute('aria-selected', 'true');
    expect(liveTab).toHaveClass('tab--active');
    // Previously-active 'all' tab loses its selected state.
    expect(within(tablist).getByRole('tab', { name: 'all' })).toHaveAttribute(
      'aria-selected',
      'false',
    );
  });

  it('default-paints the first media card (none) as active and omits fake demo video placeholders', () => {
    const { container, getByTestId } = render(Perform);
    const cards = container.querySelectorAll('.media-card');
    // 4 real live/calibration sources (`none`, `webcam`, `display`, `test card`)
    // + 1 live `YouTube` card; zero fake `.mp4`/`.mov` placeholders.
    expect(cards.length).toBe(5);
    expect(container.textContent).not.toContain('jellyfish.mp4');
    expect(container.textContent).not.toContain('RoadTrip.mp4');
    expect(container.textContent).not.toContain('CloudAtlas.mp4');
    // `MEDIA_DEFAULT_ACTIVE_INDEX === 0` — the `none` tile (selection
    // drives live capture, so nothing is captured on mount).
    expect(MEDIA_DEFAULT_ACTIVE_INDEX).toBe(0);
    const activeCard = cards[MEDIA_DEFAULT_ACTIVE_INDEX];
    expect(activeCard).toBeDefined();
    expect(activeCard).toHaveAttribute('aria-pressed', 'true');
    // Shared-primitive backfill — `MediaCard` widget uses `.active`
    // (the bundle's class shape) instead of the W18 PR1 inline
    // `media-card--active` BEM modifier.
    expect(activeCard).toHaveClass('active');
    // Webcam tile is not active by default.
    expect(cards[1]).toHaveAttribute('aria-pressed', 'false');
    // `+ Add Media` action card is present in the strip.
    expect(getByTestId('media-add-action')).toBeInTheDocument();
  });

  it('clicking the test-card media tile feeds scene media and keeps the scene preview', async () => {
    invokeMock.mockImplementation(async (cmd: string) =>
      cmd === 'push_scene_media_frame' || cmd === 'clear_scene_media' ? 1 : null,
    );
    const { container } = render(Perform);
    expect(container.querySelector('[aria-label="Live scene preview · Glitch"]')).not.toBeNull();
    const testTile = container.querySelector(
      '.media-card[data-kind="test"]',
    ) as HTMLButtonElement | null;
    expect(testTile).not.toBeNull();
    if (!testTile) return;
    await fireEvent.click(testTile);
    expect(testTile).toHaveAttribute('aria-pressed', 'true');
    // Milestone 2a: the hero keeps the live scene (no TestCard swap) and
    // the test card is pushed to the shell as scene media.
    expect(container.querySelector('[aria-label="Live scene preview · Glitch"]')).not.toBeNull();
    await vi.waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith('push_scene_media_frame', expect.any(Uint8Array)),
    );
    // Selecting `none` clears it again.
    const noneTile = container.querySelector('.media-card[data-kind="none"]') as HTMLButtonElement;
    await fireEvent.click(noneTile);
    await vi.waitFor(() => expect(invokeMock).toHaveBeenCalledWith('clear_scene_media'));
  });

  it('marks the bundled scene row whose id matches the loaded snapshot', async () => {
    const targetIdx = BUNDLED_LIBRARY_CATALOG.findIndex((s) => s.id === 'gm-dyson-prismatic-lotus');
    expect(targetIdx).toBeGreaterThanOrEqual(0);
    const targetCard = BUNDLED_LIBRARY_CATALOG[targetIdx]!;
    loadedSceneStore.snapshot = {
      id: targetCard.id,
      path: `/fake/Resources/scenes/library/${targetCard.id}.chroma`,
      name: targetCard.title,
      credit: targetCard.credit,
      description: targetCard.description,
      controls: [],
      schema_version: 1,
    };
    const { container } = render(Perform);
    const rows = container.querySelectorAll('.scene-row');
    expect(rows.length).toBe(BUNDLED_LIBRARY_CATALOG.length);
    const activeRow = rows[targetIdx];
    expect(activeRow).toBeDefined();
    expect(activeRow).toHaveAttribute('aria-current', 'true');
    expect(activeRow?.querySelector('.scene-row__pulse')).not.toBeNull();
    // Other rows do NOT carry the active treatment.
    const otherRow = rows[0];
    expect(otherRow?.hasAttribute('aria-current')).toBe(false);
    expect(otherRow?.querySelector('.scene-row__pulse')).toBeNull();
  });

  it('hydrates from fetchBundledSceneCards and clicking a scene row dispatches load_scene with its bundled path', async () => {
    const KALEIDO_PATH = '/fake/Resources/scenes/library/demo-kaleido.chroma';
    const ORRERY_PATH = '/fake/Resources/scenes/library/gm-kerr-hologram-orrery.chroma';
    invokeMock.mockImplementation(async (cmd: string, args?: unknown) => {
      if (cmd === 'list_bundled_scene_packages') {
        return [
          {
            id: 'gm-kerr-hologram-orrery',
            title: 'Kerr Holographic Orrery',
            credit: 'Chromaticity',
            description: '',
            tags: ['3d'],
            categories: ['BUILT-IN'],
            path: ORRERY_PATH,
            format_tag: 'native-chroma-v1',
            source: 'Bundled',
          },
          {
            id: 'demo-kaleido',
            title: 'Demo Kaleido',
            credit: 'Chromaticity',
            description: '',
            tags: ['kaleido'],
            categories: ['BUILT-IN'],
            path: KALEIDO_PATH,
            format_tag: 'native-chroma-v1',
            source: 'Bundled',
          },
        ];
      }
      if (cmd === 'load_scene') {
        const { path } = (args ?? {}) as { path?: string };
        return {
          id: 'demo-kaleido',
          path: path ?? KALEIDO_PATH,
          name: 'Demo Kaleido',
          credit: '',
          description: '',
          controls: [],
          schema_version: 1,
        };
      }
      return null;
    });

    const { container, getByLabelText } = render(Perform);
    await flushMicrotasks();
    await flushMicrotasks();

    const panel = getByLabelText('Scenes');
    expect(within(panel).getByText('2 scenes')).toBeInTheDocument();
    const rows = container.querySelectorAll('.scene-row');
    expect(rows.length).toBe(2);

    invokeMock.mockClear();
    const target = rows[1] as HTMLButtonElement | undefined;
    expect(target).toBeDefined();
    if (!target) return;
    await fireEvent.click(target);
    await flushMicrotasks();
    await flushMicrotasks();
    expect(invokeMock).toHaveBeenCalledWith('load_scene', { path: KALEIDO_PATH });
  });

  it('every scene in BUNDLED_LIBRARY_CATALOG maps to a real shipped .chroma scene package', () => {
    const bundledIds = bundledSceneResourceIds();
    expect(BUNDLED_LIBRARY_CATALOG.length).toBeGreaterThan(0);
    for (const card of BUNDLED_LIBRARY_CATALOG) {
      const onDisk = existsSync(
        join(process.cwd(), 'resources/scenes/library', `${card.id}.chroma`),
      );
      expect(onDisk || bundledIds.has(card.id)).toBe(true);
    }
  });

  it('rail-mode buttons toggle scenes/presets and route Edit/Add to Author/Import', async () => {
    routeStore.set('perform');
    const { getByLabelText } = render(Perform);
    const rail = within(getByLabelText('Scenes')).getByRole('toolbar', {
      name: 'Scene panel mode',
    });
    const scenesBtn = within(rail).getByTitle('Scenes');
    const presetsBtn = within(rail).getByTitle('Presets');
    const editBtn = within(rail).getByTitle('Edit active scene in Author');
    const addBtn = within(rail).getByTitle('Import / add scene');
    // Default: scenes pressed, presets not.
    expect(scenesBtn).toHaveAttribute('aria-pressed', 'true');
    expect(presetsBtn).toHaveAttribute('aria-pressed', 'false');
    // Switch to presets.
    await fireEvent.click(presetsBtn);
    expect(presetsBtn).toHaveAttribute('aria-pressed', 'true');
    expect(scenesBtn).toHaveAttribute('aria-pressed', 'false');
    // Clicking Edit navigates to Author.
    await fireEvent.click(editBtn);
    expect(routeStore.current).toBe('author');
    // Clicking Add navigates to Import.
    await fireEvent.click(addBtn);
    expect(routeStore.current).toBe('import');
  });

  it('computes dynamic total set duration from the active scene count', () => {
    const { container } = render(Perform);
    const timecode = container.querySelector('.scene-panel__timecode');
    const totalSeconds = BUNDLED_LIBRARY_CATALOG.length * 120;
    const hours = String(Math.floor(totalSeconds / 3600)).padStart(2, '0');
    const minutes = String(Math.floor((totalSeconds % 3600) / 60)).padStart(2, '0');
    const seconds = String(totalSeconds % 60).padStart(2, '0');
    expect(timecode?.textContent?.trim()).toBe(`${hours}h ${minutes}m ${seconds}s`);
  });

  it('Perform / Edit mode toggle flips the primary button styling', async () => {
    const { container } = render(Perform);
    // The Scenes panel exposes a `.scene-panel__mode` row with the
    // exclusive Perform / Edit pair; scope the query there to avoid
    // colliding with the rail's titled `Edit` button.
    const modeRow = container.querySelector('.scene-panel__mode') as HTMLElement | null;
    expect(modeRow).not.toBeNull();
    if (modeRow === null) return;
    const performBtn = within(modeRow).getByRole('button', { name: 'Perform' });
    const editBtn = within(modeRow).getByRole('button', { name: 'Edit' });
    // Default: Perform pressed.
    expect(performBtn).toHaveAttribute('aria-pressed', 'true');
    expect(performBtn).toHaveClass('btn--primary');
    expect(editBtn).toHaveAttribute('aria-pressed', 'false');
    expect(editBtn).not.toHaveClass('btn--primary');
    // Click Edit; the primary marker migrates.
    await fireEvent.click(editBtn);
    expect(editBtn).toHaveAttribute('aria-pressed', 'true');
    expect(editBtn).toHaveClass('btn--primary');
    expect(performBtn).toHaveAttribute('aria-pressed', 'false');
    expect(performBtn).not.toHaveClass('btn--primary');
  });

  it('clicking the Live media tab filters the grid to live-capture cards (webcam kind)', async () => {
    // Tab pills filter the real media strip cleanly:
    //   - `all`   → 5 cards (`none`, `webcam`, `display`, `test card`, `YouTube`)
    //   - `live`  → 2 live-capture sources (`webcam`, `display`)
    //   - `media` → 3 non-live-capture sources (`none`, `test card`, `YouTube`)
    const { container, getByRole } = render(Perform);
    // Default: all 5 real source cards render under the `all` tab.
    expect(container.querySelectorAll('.media-card').length).toBe(5);
    const tablist = getByRole('tablist', { name: 'Media filter' });
    const liveTab = within(tablist).getByRole('tab', { name: 'live' });
    await fireEvent.click(liveTab);
    // Only the 2 live-capture webcam-kind cards remain.
    expect(container.querySelectorAll('.media-card').length).toBe(2);
    // Switch back to `all` — grid restores to all 5 real cards.
    await fireEvent.click(within(tablist).getByRole('tab', { name: 'all' }));
    expect(container.querySelectorAll('.media-card').length).toBe(5);
    // Switch to `media` — only non-webcam cards (`none`, `test card`, `YouTube`).
    await fireEvent.click(within(tablist).getByRole('tab', { name: 'media' }));
    expect(container.querySelectorAll('.media-card').length).toBe(3);
  });

  it('wires the YouTube card to youtubeLayerStore and routes + Add Media to Sources', async () => {
    const { getByTestId } = render(Perform);
    const ytCard = getByTestId('media-card-youtube');
    const addCard = getByTestId('media-add-action');

    // Empty YouTube store: card shows idle state and clicking opens Sources.
    expect(ytCard).toHaveAttribute('data-youtube-ready', 'false');
    expect(ytCard).toHaveAttribute('aria-pressed', 'false');
    await fireEvent.click(ytCard);
    expect(routeStore.current).toBe('sources');

    // Reset route and load a valid YouTube stream: card reflects the video ID
    // and clicking selects it without navigating away from Perform.
    routeStore.set('perform');
    youtubeLayerStore.load('dQw4w9WgXcQ');
    await flushMicrotasks();

    expect(ytCard).toHaveAttribute('data-youtube-ready', 'true');
    expect(ytCard.textContent).toContain('YouTube · dQw4w9WgXcQ');
    await fireEvent.click(ytCard);
    expect(routeStore.current).toBe('perform');
    expect(ytCard).toHaveAttribute('aria-pressed', 'true');
    expect(ytCard).toHaveClass('active');

    // Clicking `+ Add Media` always navigates to Sources.
    await fireEvent.click(addCard);
    expect(routeStore.current).toBe('sources');
  });

  it('renders the default Glitch preview label and Previous / Next nav buttons', () => {
    const { container, getByLabelText } = render(Perform);
    // Wave 2.3 Lane Q.2 (G.9 + G.10) — the bottom-left `.preview__label`
    // chip retired in favour of the bundle-faithful HUD chrome (LIVE
    // pulse + scene name top-left, OUT routing top-right). The active
    // scene name now lives inside `.preview__scene-label` adjacent to
    // the LIVE indicator.
    const sceneLabel = container.querySelector('.preview__scene-label');
    expect(sceneLabel?.textContent?.trim()).toBe('Glitch');
    expect(container.querySelector('.preview__live-tag')?.textContent?.trim()).toBe('PREVIEW');
    expect(container.querySelector('.preview__out-label')?.textContent?.trim()).toBe('MONITOR');
    // Nav row inside the Scenes panel exposes Previous / Next.
    const scenesPanel = getByLabelText('Scenes');
    expect(within(scenesPanel).getByRole('button', { name: /Previous/ })).toBeInTheDocument();
    expect(within(scenesPanel).getByRole('button', { name: /Next/ })).toBeInTheDocument();
    // Shuffle button + interactive CYCLE button.
    expect(within(scenesPanel).getByTitle('Shuffle')).toBeInTheDocument();
    expect(within(scenesPanel).getByRole('button', { name: 'CYCLE' })).toBeInTheDocument();
  });

  // Wave 2.1 Lane A.4 — preset + playlist IPC wiring assertions.
  // The view binds Previous / Next / Shuffle to `playlistStore` and
  // the preset rail to `presetStore`. The mount-time `$effect`
  // refreshes both stores; click handlers dispatch through the
  // mocked invoke. Cue caption + active-preset highlight react to
  // the engine read-back.

  /**
   * The view's click handlers wrap the async store calls with
   * `void` so the dispatch fires and the UI stays responsive; the
   * dynamic import inside the store resolves on a later microtask.
   * Drain a generous number of microtasks before asserting so the
   * `await import('@tauri-apps/api/core')` + the `invoke()` await
   * have both settled.
   */
  async function flushMicrotasks(): Promise<void> {
    for (let i = 0; i < 20; i += 1) {
      await Promise.resolve();
    }
    await tick();
  }

  it('clicking Next dispatches advance_playlist with step +1', async () => {
    const { getByLabelText } = render(Perform);
    // Let the mount-time `$effect` settle (it refreshes the
    // preset + playlist + loaded-scene stores via the mocked
    // invoke); only then clear the mock so the click's
    // `advance_playlist` shows up cleanly.
    await flushMicrotasks();
    invokeMock.mockClear();
    const scenesPanel = getByLabelText('Scenes');
    const nextBtn = within(scenesPanel).getByRole('button', { name: /Next/ });
    await fireEvent.click(nextBtn);
    await flushMicrotasks();
    // Click triggers `playlistStore.next()` which invokes
    // `advance_playlist { step: 1 }` followed by `playlist_position`.
    expect(invokeMock).toHaveBeenCalledWith('advance_playlist', { step: 1 });
  });

  it('clicking Previous dispatches advance_playlist with step -1', async () => {
    const { getByLabelText } = render(Perform);
    await flushMicrotasks();
    invokeMock.mockClear();
    const scenesPanel = getByLabelText('Scenes');
    const prevBtn = within(scenesPanel).getByRole('button', { name: /Previous/ });
    await fireEvent.click(prevBtn);
    await flushMicrotasks();
    expect(invokeMock).toHaveBeenCalledWith('advance_playlist', { step: -1 });
  });

  it('clicking Shuffle dispatches advance_playlist with step +1 (MVP minimum-viable)', async () => {
    const { getByLabelText } = render(Perform);
    await flushMicrotasks();
    invokeMock.mockClear();
    const scenesPanel = getByLabelText('Scenes');
    const shuffleBtn = within(scenesPanel).getByTitle('Shuffle');
    await fireEvent.click(shuffleBtn);
    await flushMicrotasks();
    // Engine has no shuffle / random command; MVP ships a single
    // forward step (see `playlistShuffle` in Perform.svelte).
    expect(invokeMock).toHaveBeenCalledWith('advance_playlist', { step: 1 });
  });

  it('switches to preset rail when railMode is presets and dispatches recall_preset on click', async () => {
    const { getByLabelText } = render(Perform);
    await flushMicrotasks();
    const scenesPanel = getByLabelText('Scenes');
    // Flip the rail toggle to presets.
    const rail = within(scenesPanel).getByRole('toolbar', { name: 'Scene panel mode' });
    await fireEvent.click(within(rail).getByTitle('Presets'));
    // Preset rail toolbar appears in place of the scene-row list.
    const presetRail = within(scenesPanel).getByRole('toolbar', { name: 'Preset slots' });
    expect(presetRail).toBeInTheDocument();
    // Twelve preset slot buttons.
    const slots = within(presetRail).getAllByRole('button');
    expect(slots.length).toBe(12);
    invokeMock.mockClear();
    // Click slot 3.
    const slot3 = slots[3];
    expect(slot3).toBeDefined();
    if (!slot3) return;
    await fireEvent.click(slot3);
    await flushMicrotasks();
    expect(invokeMock).toHaveBeenCalledWith('recall_preset', { id: 3 });
  });

  it('Cmd-click on a preset slot dispatches save_preset (Wave 2.4 PERF.C)', async () => {
    // Wave 2.4 PERF.C — Cmd-click (macOS) / Ctrl-click on a preset
    // rail slot saves the current control snapshot into the slot.
    // Mirrors the SnapBar Cmd-click-saves convention.
    const { getByLabelText } = render(Perform);
    await flushMicrotasks();
    const scenesPanel = getByLabelText('Scenes');
    const rail = within(scenesPanel).getByRole('toolbar', { name: 'Scene panel mode' });
    await fireEvent.click(within(rail).getByTitle('Presets'));
    const presetRail = within(scenesPanel).getByRole('toolbar', { name: 'Preset slots' });
    const slots = within(presetRail).getAllByRole('button');
    invokeMock.mockClear();
    const slot5 = slots[5];
    expect(slot5).toBeDefined();
    if (!slot5) return;
    await fireEvent.click(slot5, { metaKey: true });
    await flushMicrotasks();
    expect(invokeMock).toHaveBeenCalledWith('save_preset', { id: 5 });
    // Sanity: plain recall must not have fired alongside the save.
    expect(invokeMock).not.toHaveBeenCalledWith('recall_preset', { id: 5 });
  });

  it('Alt-click on a preset slot dispatches clear_preset without recall or save', async () => {
    const { getByLabelText } = render(Perform);
    await flushMicrotasks();
    const scenesPanel = getByLabelText('Scenes');
    const rail = within(scenesPanel).getByRole('toolbar', { name: 'Scene panel mode' });
    await fireEvent.click(within(rail).getByTitle('Presets'));
    const presetRail = within(scenesPanel).getByRole('toolbar', { name: 'Preset slots' });
    const slots = within(presetRail).getAllByRole('button');
    invokeMock.mockClear();
    const slot2 = slots[2];
    expect(slot2).toBeDefined();
    if (!slot2) return;
    expect(slot2).toHaveAttribute(
      'title',
      'Recall preset 2 (Cmd/Ctrl-click to save · Alt-click to clear)',
    );
    await fireEvent.click(slot2, { altKey: true });
    await flushMicrotasks();
    expect(invokeMock).toHaveBeenCalledWith('clear_preset', { id: 2 });
    expect(invokeMock).not.toHaveBeenCalledWith('recall_preset', { id: 2 });
    expect(invokeMock).not.toHaveBeenCalledWith('save_preset', { id: 2 });
    expect(within(scenesPanel).getByRole('status')).toHaveTextContent('Cleared preset 2');
  });

  it('renders populated-slot indicators for saved presets and updates on save/clear', async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'active_preset') return 1;
      if (cmd === 'list_saved_presets') return [1, 4];
      if (cmd === 'playlist_position') return 0;
      if (cmd === 'save_preset') return undefined;
      if (cmd === 'clear_preset') return true;
      return null;
    });
    const { getByLabelText } = render(Perform);
    await flushMicrotasks();
    const scenesPanel = getByLabelText('Scenes');
    await fireEvent.click(within(scenesPanel).getByTitle('Presets'));
    const presetRail = within(scenesPanel).getByRole('toolbar', { name: 'Preset slots' });
    const slots = within(presetRail).getAllByRole('button');

    // Hydrated saved slots 1 and 4 carry populated indicators and "(saved)" labels.
    expect(slots[1]).toHaveClass('preset-slot--saved');
    expect(slots[1]).toHaveAttribute('data-saved', 'true');
    expect(slots[1]).toHaveAttribute('aria-label', 'Preset 1 (saved)');
    expect(slots[1]?.getAttribute('title')).toContain('(saved)');
    expect(slots[1]?.querySelector('.preset-slot__dot')).not.toBeNull();

    expect(slots[4]).toHaveClass('preset-slot--saved');
    expect(slots[4]).toHaveAttribute('data-saved', 'true');

    // Unsaved slot 2 does not carry the saved indicator.
    expect(slots[2]).not.toHaveClass('preset-slot--saved');
    expect(slots[2]).toHaveAttribute('data-saved', 'false');
    expect(slots[2]).toHaveAttribute('aria-label', 'Preset 2');
    expect(slots[2]?.querySelector('.preset-slot__dot')).toBeNull();

    // Cmd-clicking slot 2 marks it saved immediately.
    await fireEvent.click(slots[2]!, { metaKey: true });
    await flushMicrotasks();
    expect(slots[2]).toHaveClass('preset-slot--saved');
    expect(slots[2]).toHaveAttribute('data-saved', 'true');
  });

  it('hydrates custom preset slot names in tooltips and renames via right-click inline input', async () => {
    invokeMock.mockImplementation(async (cmd: string, args?: unknown) => {
      if (cmd === 'active_preset') return 1;
      if (cmd === 'list_saved_preset_slots') {
        return [
          { slot: 1, name: 'Warm Wash' },
          { slot: 3, name: null },
        ];
      }
      if (cmd === 'playlist_position') return 0;
      if (cmd === 'rename_preset') {
        const rawName = (args as { name?: string | null } | undefined)?.name;
        const trimmed = rawName?.trim() ?? '';
        return trimmed.length > 0 ? trimmed : null;
      }
      return null;
    });

    const { getByLabelText } = render(Perform);
    await flushMicrotasks();
    const scenesPanel = getByLabelText('Scenes');
    await fireEvent.click(within(scenesPanel).getByTitle('Presets'));
    const presetRail = within(scenesPanel).getByRole('toolbar', { name: 'Preset slots' });
    const slots = within(presetRail).getAllByRole('button');

    // Hydrated named slot 1 shows the custom name in its tooltip and aria-label.
    expect(slots[1]).toHaveAttribute(
      'title',
      'Slot 1 — Warm Wash (click to recall, Shift+click to save, right-click to rename, Alt+click to clear)',
    );
    expect(slots[1]).toHaveAttribute('aria-label', 'Preset 1 — Warm Wash (saved)');

    // Right-clicking an unsaved slot (slot 2) does not open the rename form.
    await fireEvent.contextMenu(slots[2]!);
    expect(within(scenesPanel).queryByLabelText('Preset name')).toBeNull();

    // Right-clicking saved slot 1 opens the inline rename input prefilled with "Warm Wash".
    await fireEvent.contextMenu(slots[1]!);
    const renameInput = within(scenesPanel).getByLabelText('Preset name') as HTMLInputElement;
    expect(renameInput.value).toBe('Warm Wash');

    // Pressing Escape cancels without calling rename_preset.
    await fireEvent.keyDown(renameInput, { key: 'Escape' });
    expect(within(scenesPanel).queryByLabelText('Preset name')).toBeNull();
    expect(invokeMock).not.toHaveBeenCalledWith('rename_preset', expect.anything());

    // Right-click saved slot 3, type a new name, and submit.
    await fireEvent.contextMenu(slots[3]!);
    const renameInput3 = within(scenesPanel).getByLabelText('Preset name') as HTMLInputElement;
    await fireEvent.input(renameInput3, { target: { value: 'Strobe Peak' } });
    await fireEvent.click(within(scenesPanel).getByRole('button', { name: 'Save' }));
    await flushMicrotasks();

    expect(invokeMock).toHaveBeenCalledWith('rename_preset', {
      sceneId: null,
      slot: 3,
      name: 'Strobe Peak',
    });
    expect(within(scenesPanel).queryByLabelText('Preset name')).toBeNull();
    expect(slots[3]).toHaveAttribute(
      'title',
      'Slot 3 — Strobe Peak (click to recall, Shift+click to save, right-click to rename, Alt+click to clear)',
    );
  });

  it('reflects the engine active-preset read-back as the highlighted rail slot', async () => {
    // Engine reports active preset id 7 on the post-recall read-back.
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'active_preset') return 7;
      if (cmd === 'playlist_position') return 0;
      return null;
    });
    const { getByLabelText } = render(Perform);
    const scenesPanel = getByLabelText('Scenes');
    await fireEvent.click(within(scenesPanel).getByTitle('Presets'));
    // Recall slot 3; the engine read-back overrides with id 7 so the
    // active-rail highlight lands on slot 7 (engine-clamp-respecting
    // posture per the Lane A.2 control-dispatch precedent).
    const presetRail = within(scenesPanel).getByRole('toolbar', { name: 'Preset slots' });
    const slots = within(presetRail).getAllByRole('button');
    const slot3 = slots[3];
    expect(slot3).toBeDefined();
    if (!slot3) return;
    await fireEvent.click(slot3);
    // Resolve the async chain (recall → refresh → state update).
    await flushMicrotasks();
    const slot7 = slots[7];
    expect(slot7).toBeDefined();
    expect(slot7).toHaveAttribute('aria-pressed', 'true');
    expect(slot3).toHaveAttribute('aria-pressed', 'false');
  });

  it('renders the cue position caption bound to the playlist store', () => {
    const { getByLabelText } = render(Perform);
    const cue = getByLabelText('Playlist cue position');
    expect(cue.textContent).toContain(`Cue 1 of ${BUNDLED_LIBRARY_CATALOG.length}`);
  });

  it('loads scene-authored PRESETS from scene.json and hides the strip when a scene defines none', async () => {
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'read_scene_files') {
        return Promise.resolve({
          main_glsl: null,
          script_js: null,
          scene_json: JSON.stringify({
            PRESETS: [
              {
                NAME: 'Default',
                DESCRIPTION: 'Factory default look',
                VALUES: {
                  rotation_speed: 0.25,
                  invert: false,
                  focus: [0, 0],
                },
              },
              {
                NAME: 'Deep Warehouse',
                DESCRIPTION: 'Heavy calibrated bass look',
                VALUES: {
                  rotation_speed: 0.88,
                  invert: true,
                  focus: [0.45, 0.35],
                },
              },
            ],
          }),
        });
      }
      return Promise.resolve(0);
    });

    loadedSceneStore.snapshot = {
      id: 'demo-kaleido',
      path: '/fake/Resources/scenes/library/demo-kaleido.chroma',
      name: 'Demo Kaleido',
      credit: '',
      description: 'Six-fold radial mirror with drifting hue and a soft warp envelope.',
      controls: [
        {
          name: 'rotation_speed',
          kind: 'Slider',
          default: 0.25,
          min: 0,
          max: 1,
          ui_group: 'motion',
          description: null,
          label: null,
          labels: null,
          values: null,
        },
        {
          name: 'invert',
          kind: 'Toggle',
          default: false,
          min: null,
          max: null,
          ui_group: 'fx',
          description: null,
          label: null,
          labels: null,
          values: null,
        },
        {
          name: 'focus',
          kind: 'Xy',
          default: [0, 0],
          min: -1,
          max: 1,
          ui_group: 'geometry',
          description: null,
          label: null,
          labels: null,
          values: null,
        },
      ],
      schema_version: 1,
    };

    const { getByTestId, queryByTestId } = render(Perform);
    await flushMicrotasks();
    invokeMock.mockClear();

    const strip = getByTestId('factory-preset-strip');
    const defaultPill = within(strip).getByRole('button', { name: 'Default' });
    const warehousePill = within(strip).getByRole('button', { name: 'Deep Warehouse' });

    expect(defaultPill).toHaveAttribute('aria-pressed', 'true');
    expect(warehousePill).toHaveAttribute('aria-pressed', 'false');

    // Click "Deep Warehouse" — dispatches the scene's exact calibrated values.
    await fireEvent.click(warehousePill);
    await flushMicrotasks();

    expect(warehousePill).toHaveAttribute('aria-pressed', 'true');
    expect(defaultPill).toHaveAttribute('aria-pressed', 'false');
    expect(invokeMock).toHaveBeenCalledWith('set_control', { id: 0, value: 0.88 });
    expect(invokeMock).toHaveBeenCalledWith('set_control', { id: 1, value: 1 });
    expect(invokeMock).toHaveBeenCalledWith('set_control_2d', { id: 2, value: [0.45, 0.35] });

    // Click "Default" — restores calibrated defaults and flips aria-pressed back.
    invokeMock.mockClear();
    await fireEvent.click(defaultPill);
    await flushMicrotasks();

    expect(defaultPill).toHaveAttribute('aria-pressed', 'true');
    expect(warehousePill).toHaveAttribute('aria-pressed', 'false');
    expect(invokeMock).toHaveBeenCalledWith('set_control', { id: 0, value: 0.25 });
    expect(invokeMock).toHaveBeenCalledWith('set_control', { id: 1, value: 0 });
    expect(invokeMock).toHaveBeenCalledWith('set_control_2d', { id: 2, value: [0, 0] });

    // Switching to a scene with no PRESETS hides the strip completely.
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'read_scene_files') {
        return Promise.resolve({
          main_glsl: null,
          script_js: null,
          scene_json: JSON.stringify({ PRESETS: [] }),
        });
      }
      return Promise.resolve(0);
    });
    loadedSceneStore.snapshot = {
      ...loadedSceneStore.snapshot,
      id: 'benton-foil',
      path: '/fake/Resources/scenes/library/benton-foil.chroma',
      name: 'Benton Rainbow Foil',
    };
    await flushMicrotasks();
    expect(queryByTestId('factory-preset-strip')).toBeNull();
  });

  it('activates Momentary STROBE on pointerdown/keydown and releases on pointerup/keyup', async () => {
    const { container, getByTestId } = render(Perform);
    await flushMicrotasks();
    invokeMock.mockClear();

    const strobePad = getByTestId('meta-strobe-pad');
    expect(strobePad).toHaveAttribute('aria-pressed', 'false');

    // Pointer press activates strobe.
    await fireEvent.pointerDown(strobePad);
    await flushMicrotasks();
    expect(strobePad).toHaveAttribute('aria-pressed', 'true');
    expect(container.querySelector('.preview')).toHaveAttribute('data-strobe', 'true');
    expect(invokeMock).toHaveBeenCalledWith('set_control', { id: 1070, value: 1 });

    // Pointer release deactivates strobe.
    invokeMock.mockClear();
    await fireEvent.pointerUp(strobePad);
    await flushMicrotasks();
    expect(strobePad).toHaveAttribute('aria-pressed', 'false');
    expect(container.querySelector('.preview')).toHaveAttribute('data-strobe', 'false');
    expect(invokeMock).toHaveBeenCalledWith('set_control', { id: 1070, value: 0 });

    // Keyboard Space press/release also drives momentary strobe.
    invokeMock.mockClear();
    await fireEvent.keyDown(strobePad, { key: ' ' });
    await flushMicrotasks();
    expect(strobePad).toHaveAttribute('aria-pressed', 'true');
    expect(invokeMock).toHaveBeenCalledWith('set_control', { id: 1070, value: 1 });

    invokeMock.mockClear();
    await fireEvent.keyUp(strobePad, { key: ' ' });
    await flushMicrotasks();
    expect(strobePad).toHaveAttribute('aria-pressed', 'false');
    expect(invokeMock).toHaveBeenCalledWith('set_control', { id: 1070, value: 0 });
  });

  it('toggles BLACKOUT pad state, dispatches meta blackout control, and dims preview output', async () => {
    const { container, getByTestId } = render(Perform);
    await flushMicrotasks();
    invokeMock.mockClear();

    const blackoutPad = getByTestId('meta-blackout-pad');
    expect(blackoutPad).toHaveAttribute('aria-pressed', 'false');
    expect(container.querySelector('.preview__blackout-veil')).toBeNull();

    // First click enables blackout.
    await fireEvent.click(blackoutPad);
    await flushMicrotasks();
    expect(blackoutPad).toHaveAttribute('aria-pressed', 'true');
    expect(container.querySelector('.preview')).toHaveAttribute('data-blackout', 'true');
    expect(container.querySelector('.preview__blackout-veil')).not.toBeNull();
    expect(invokeMock).toHaveBeenCalledWith('set_control', { id: 1071, value: 1 });

    // Second click disables blackout and restores output.
    invokeMock.mockClear();
    await fireEvent.click(blackoutPad);
    await flushMicrotasks();
    expect(blackoutPad).toHaveAttribute('aria-pressed', 'false');
    expect(container.querySelector('.preview')).toHaveAttribute('data-blackout', 'false');
    expect(container.querySelector('.preview__blackout-veil')).toBeNull();
    expect(invokeMock).toHaveBeenCalledWith('set_control', { id: 1071, value: 0 });
  });

  it('toggles CYCLE transport button, cycles phrase intervals (8B / 16B / 32B), and pauses on manual scene click or Edit mode', async () => {
    const { getByTestId, queryByTestId, getByLabelText } = render(Perform);
    await flushMicrotasks();

    const autoBtn = getByTestId('scene-panel-auto');
    expect(autoBtn).toHaveAttribute('aria-pressed', 'false');
    expect(autoBtn.textContent?.trim()).toBe('CYCLE');
    expect(autoBtn.getAttribute('title')).toBe('Auto-advance scenes every 16 bars on the beat');
    expect(queryByTestId('scene-panel-auto-interval')).toBeNull();

    // Activate CYCLE -> shows CYCLE · 16B and phrase interval cycle button.
    await fireEvent.click(autoBtn);
    await tick();
    expect(djAutopilotStore.isActive).toBe(true);
    expect(autoBtn).toHaveAttribute('aria-pressed', 'true');
    expect(autoBtn.textContent?.trim()).toBe('CYCLE · 16B');
    expect(autoBtn.getAttribute('title')).toBe(
      'Auto-advance active (every 16 bars, 1.2s crossfade) — click to pause',
    );

    // Cycle phrase interval: 16B -> 32B -> 8B -> 16B.
    const intervalBtn = getByTestId('scene-panel-auto-interval');
    expect(intervalBtn.textContent?.trim()).toBe('16B');
    await fireEvent.click(intervalBtn);
    await tick();
    expect(djAutopilotStore.phraseIntervalBars).toBe(32);
    expect(autoBtn.textContent?.trim()).toBe('CYCLE · 32B');
    await fireEvent.click(intervalBtn);
    await tick();
    expect(djAutopilotStore.phraseIntervalBars).toBe(8);
    expect(autoBtn.textContent?.trim()).toBe('CYCLE · 8B');

    // Manual scene row click automatically pauses AUTO.
    const scenesPanel = getByLabelText('Scenes');
    const firstSceneRow = scenesPanel.querySelector(
      '.scene-panel__list button',
    ) as HTMLButtonElement;
    expect(firstSceneRow).not.toBeNull();
    await fireEvent.click(firstSceneRow);
    await tick();
    expect(djAutopilotStore.isActive).toBe(false);
    expect(autoBtn).toHaveAttribute('aria-pressed', 'false');

    // Re-enable AUTO, then switch to Edit mode -> automatically pauses AUTO.
    await fireEvent.click(autoBtn);
    await tick();
    expect(djAutopilotStore.isActive).toBe(true);
    const modeRow = scenesPanel.querySelector('.scene-panel__mode') as HTMLElement;
    const editBtn = within(modeRow).getByRole('button', { name: 'Edit' });
    await fireEvent.click(editBtn);
    await tick();
    expect(djAutopilotStore.isActive).toBe(false);
    expect(autoBtn).toHaveAttribute('aria-pressed', 'false');
  });

  it('shows PREVIEW when Stage Output is closed and ON OUTPUT when stageOutputStatusStore is open', async () => {
    const { getByTestId } = render(Perform);
    await flushMicrotasks();

    const statusBadge = getByTestId('perform-preview-status');
    expect(statusBadge.textContent?.trim()).toBe('PREVIEW');
    expect(statusBadge).not.toHaveClass('preview__live-tag--on-output');

    await stageOutputStatusStore.openOutput();
    await tick();
    expect(stageOutputStatusStore.isOutputOpen).toBe(true);
    expect(statusBadge.textContent?.trim()).toBe('ON OUTPUT');
    expect(statusBadge).toHaveClass('preview__live-tag--on-output');

    await stageOutputStatusStore.closeOutput();
    await tick();
    expect(statusBadge.textContent?.trim()).toBe('PREVIEW');
  });
});
