// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity
//
// W35 Playlist view tests — exercise the inspector edit-mode added on
// top of the W13 PR3 cue-table render. The W13 read-mostly contract is
// preserved (Save / Delete remain inert; cue-table rows still display
// the underlying fixture values not the in-progress draft); these
// tests focus on the form-fields-track-selection contract and on the
// `trigger` field round-trip.
//
// `afterEach(cleanup)` per the user-memory
// `feedback_vitest_svelte_cleanup_required.md` convention.

import '@testing-library/jest-dom/vitest';
import { cleanup, fireEvent, render } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import Playlist from './Playlist.svelte';
import {
  PLAYLIST_CUES_STORAGE_KEY,
  PLAYLIST_LIST_STORAGE_KEY,
  playlistStore,
} from '../stores/playlist.svelte';
import { presetStore } from '../stores/preset.svelte';

describe('Playlist view (W35 inspector edit-mode)', () => {
  beforeEach(() => {
    playlistStore.reset();
    presetStore.reset();
  });

  afterEach(() => {
    vi.useRealTimers();
    cleanup();
    playlistStore.reset();
    presetStore.reset();
  });

  it('renders the playlist sidebar with the five fixture entries', () => {
    const { getByRole } = render(Playlist);
    // Each playlist is a button in the sidebar list.
    expect(getByRole('button', { name: /Festival Set \/ Dusk/ })).toBeInTheDocument();
    expect(getByRole('button', { name: /Ambient Pool/ })).toBeInTheDocument();
    expect(getByRole('button', { name: /Hard Techno/ })).toBeInTheDocument();
    expect(getByRole('button', { name: /Sound Check/ })).toBeInTheDocument();
    expect(getByRole('button', { name: /Demo Scenes/ })).toBeInTheDocument();
  });

  it('renders the 10-row cue table for the festival set', () => {
    const { container } = render(Playlist);
    const rows = container.querySelectorAll('.playlist-view__cue-table tbody tr');
    expect(rows.length).toBe(10);
  });

  it('opens the inspector populated with First Drop (default selection)', () => {
    const { getByLabelText } = render(Playlist);
    const labelInput = getByLabelText('Cue label') as HTMLInputElement;
    expect(labelInput.value).toBe('First Drop');
    const sceneSelect = getByLabelText('Cue scene') as HTMLSelectElement;
    expect(sceneSelect.value).toBe('Cyber Filament Loom');
    const durationInput = getByLabelText('Cue duration') as HTMLInputElement;
    expect(durationInput.value).toBe('03:30');
    const triggerSelect = getByLabelText('Cue trigger') as HTMLSelectElement;
    // First Drop has trigger='auto'.
    expect(triggerSelect.value).toBe('auto');
  });

  it('updates the form fields when a different cue is selected', async () => {
    const { container, getByLabelText } = render(Playlist);
    const rows = container.querySelectorAll('.playlist-view__cue-table tbody tr');
    // Row 4 in the table is "Peak" (index 3 in DOM = index 4 in fixture data,
    // since the table is 1-indexed by `cue.index`). Cue 4 has trigger='beat'.
    const peakRow = rows[3];
    expect(peakRow).toBeDefined();
    if (!peakRow) return;
    await fireEvent.click(peakRow);
    const labelInput = getByLabelText('Cue label') as HTMLInputElement;
    expect(labelInput.value).toBe('Peak');
    const sceneSelect = getByLabelText('Cue scene') as HTMLSelectElement;
    expect(sceneSelect.value).toBe('Quantum Ferro-Chromatic Singularity');
    const triggerSelect = getByLabelText('Cue trigger') as HTMLSelectElement;
    expect(triggerSelect.value).toBe('beat');
  });

  it('typing into the label input updates the inspector heading', async () => {
    const { getByLabelText, getByRole } = render(Playlist);
    const labelInput = getByLabelText('Cue label') as HTMLInputElement;
    await fireEvent.input(labelInput, { target: { value: 'First Drop · edited' } });
    expect(labelInput.value).toBe('First Drop · edited');
    // The inspector heading binds to `cueDraft.label`, so it reflects the
    // edit live without any save-roundtrip.
    expect(getByRole('heading', { name: /First Drop · edited/ })).toBeInTheDocument();
  });

  it('discards in-progress edits when the cue selection changes', async () => {
    const { container, getByLabelText } = render(Playlist);
    const labelInput = getByLabelText('Cue label') as HTMLInputElement;
    await fireEvent.input(labelInput, { target: { value: 'edited but unsaved' } });
    expect(labelInput.value).toBe('edited but unsaved');
    // Click cue 4 (Peak) — the draft resets to Peak's stored values.
    const rows = container.querySelectorAll('.playlist-view__cue-table tbody tr');
    const peakRow = rows[3];
    expect(peakRow).toBeDefined();
    if (!peakRow) return;
    await fireEvent.click(peakRow);
    expect((getByLabelText('Cue label') as HTMLInputElement).value).toBe('Peak');
    // Re-selecting First Drop does NOT restore the prior edit — drafts are
    // local-state-only and discarded on selection swap (matching the
    // bundle's uncontrolled-input semantics).
    const firstDropRow = rows[2];
    expect(firstDropRow).toBeDefined();
    if (!firstDropRow) return;
    await fireEvent.click(firstDropRow);
    expect((getByLabelText('Cue label') as HTMLInputElement).value).toBe('First Drop');
  });

  it('renders Save and Delete action buttons in the inspector', () => {
    const { getByRole } = render(Playlist);
    expect(getByRole('button', { name: 'Save' })).toBeInTheDocument();
    expect(getByRole('button', { name: 'Delete' })).toBeInTheDocument();
  });

  it('renders a SceneStill canvas thumbnail per cue row (Wave 2.2 R.1)', () => {
    const { container } = render(Playlist);
    const thumbs = container.querySelectorAll('.playlist-view__cue-thumb canvas.scene-still');
    // One thumbnail per visible cue row in the festival fixture.
    expect(thumbs.length).toBe(10);
  });

  it('switching to an empty playlist hides the inspector form', async () => {
    const { getByRole, getByText, queryByLabelText } = render(Playlist);
    // Inspector form is present at default (Festival Set selected).
    expect(queryByLabelText('Cue label')).not.toBeNull();
    await fireEvent.click(getByRole('button', { name: /Ambient Pool/ }));
    // Empty playlist: cue table renders the EmptyState placeholder; the
    // inspector form unmounts (no `selectedCue`).
    expect(queryByLabelText('Cue label')).toBeNull();
    expect(getByText(/select a cue to inspect/)).toBeInTheDocument();
  });

  it('G6.5 — Play/Pause toggle updates playlistStore playback state', async () => {
    const { getByRole } = render(Playlist);
    const playBtn = getByRole('button', { name: 'Play' });
    expect(playBtn).toHaveAttribute('aria-pressed', 'false');
    expect(playlistStore.playback).toBe('stopped');

    await fireEvent.click(playBtn);
    expect(playlistStore.playback).toBe('playing');
    const pauseBtn = getByRole('button', { name: 'Pause' });
    expect(pauseBtn).toHaveAttribute('aria-pressed', 'true');

    await fireEvent.click(pauseBtn);
    expect(playlistStore.playback).toBe('stopped');
  });

  it('G6.5 — Shuffle switches to a different cue in the active playlist', async () => {
    const { getByLabelText, getByRole } = render(Playlist);
    expect((getByLabelText('Cue label') as HTMLInputElement).value).toBe('First Drop');

    await fireEvent.click(getByRole('button', { name: 'Shuffle' }));
    expect((getByLabelText('Cue label') as HTMLInputElement).value).not.toBe('First Drop');
  });

  it('G6.5 — Save commits cue edits to playlistStore and persists to localStorage', async () => {
    const { container, getByLabelText, getByRole } = render(Playlist);
    const labelInput = getByLabelText('Cue label') as HTMLInputElement;
    await fireEvent.input(labelInput, { target: { value: 'First Drop · Live' } });
    await fireEvent.click(getByRole('button', { name: 'Save' }));

    const rows = container.querySelectorAll('.playlist-view__cue-table tbody tr');
    expect(rows[2]?.textContent).toContain('First Drop · Live');
    expect(localStorage.getItem(PLAYLIST_CUES_STORAGE_KEY)).toContain('First Drop · Live');
  });

  it('G6.5 — Delete removes the selected cue from playlistStore and updates table count', async () => {
    const { container, getByRole } = render(Playlist);
    expect(container.querySelectorAll('.playlist-view__cue-table tbody tr').length).toBe(10);

    const deleteBtn = getByRole('button', { name: 'Delete' });
    await fireEvent.click(deleteBtn);
    expect(container.querySelectorAll('.playlist-view__cue-table tbody tr').length).toBe(10);
    await fireEvent.click(getByRole('button', { name: 'Confirm Delete' }));
    expect(container.querySelectorAll('.playlist-view__cue-table tbody tr').length).toBe(9);
  });

  it('M5d — auto advance, quantize to beat, and loop toggles are enabled, bound to playlistStore, and drop (planned)', async () => {
    const { container, getByLabelText } = render(Playlist);
    expect(container.textContent).not.toContain('(planned)');

    const autoAdvanceToggle = getByLabelText('auto advance') as HTMLInputElement;
    const quantizeToggle = getByLabelText('quantize to beat') as HTMLInputElement;
    const loopToggle = getByLabelText('loop') as HTMLInputElement;

    expect(autoAdvanceToggle).not.toBeDisabled();
    expect(quantizeToggle).not.toBeDisabled();
    expect(loopToggle).not.toBeDisabled();

    // Baseline defaults from playlistStore.
    expect(autoAdvanceToggle.checked).toBe(true);
    expect(quantizeToggle.checked).toBe(false);
    expect(loopToggle.checked).toBe(true);

    await fireEvent.click(autoAdvanceToggle);
    expect(playlistStore.autoAdvance).toBe(false);
    expect(autoAdvanceToggle.checked).toBe(false);

    await fireEvent.click(quantizeToggle);
    expect(playlistStore.quantizeToBeat).toBe(true);
    expect(quantizeToggle.checked).toBe(true);

    await fireEvent.click(loopToggle);
    expect(playlistStore.loop).toBe(false);
    expect(loopToggle.checked).toBe(false);
  });

  it('M5d — Play passes live store automation flags and follows activeCueIndex on auto-advance', async () => {
    vi.useFakeTimers();
    playlistStore.saveCue('festival-set-dusk', 3, { duration: '00:02' });

    const { container, getByLabelText, getByRole } = render(Playlist);
    const quantizeToggle = getByLabelText('quantize to beat') as HTMLInputElement;
    await fireEvent.click(quantizeToggle);
    expect(playlistStore.quantizeToBeat).toBe(true);

    await fireEvent.click(getByRole('button', { name: 'Play' }));
    expect(playlistStore.playback).toBe('playing');
    expect(playlistStore.activeCueIndex).toBe(3);
    expect(playlistStore.autoAdvance).toBe(true);
    expect(playlistStore.quantizeToBeat).toBe(true);
    expect(playlistStore.loop).toBe(true);

    const rows = container.querySelectorAll('.playlist-view__cue-table tbody tr');
    expect(rows[2]).toHaveAttribute('data-playing', 'true');

    // No live BPM snapshot -> falls back to raw 2s cue duration and advances to cue 4 ("Peak").
    await vi.advanceTimersByTimeAsync(2_000);
    expect(playlistStore.activeCueIndex).toBe(4);
    expect((getByLabelText('Cue label') as HTMLInputElement).value).toBe('Peak');
    expect(rows[3]).toHaveAttribute('data-playing', 'true');
  });

  it('creates a new playlist via + New, selects it, and persists to localStorage', async () => {
    const { getByLabelText, getByRole } = render(Playlist);

    await fireEvent.click(getByRole('button', { name: '+ New' }));
    const nameInput = getByLabelText('New playlist name') as HTMLInputElement;
    await fireEvent.input(nameInput, { target: { value: 'Afterhours Set' } });
    await fireEvent.click(getByRole('button', { name: 'Create' }));

    expect(getByRole('button', { name: /Afterhours Set/ })).toBeInTheDocument();
    expect(getByRole('heading', { name: 'Afterhours Set' })).toBeInTheDocument();
    expect(localStorage.getItem(PLAYLIST_LIST_STORAGE_KEY)).toContain('Afterhours Set');
  });

  it('adds a bundled scene cue via + Add Cue and selects it in the inspector', async () => {
    const { container, getByLabelText, getByRole } = render(Playlist);

    // Switch to an empty playlist first and add a cue from the bundled catalog.
    await fireEvent.click(getByRole('button', { name: /Ambient Pool/ }));
    expect(container.querySelectorAll('.playlist-view__cue-table tbody tr').length).toBe(0);

    await fireEvent.click(getByRole('button', { name: '+ Add Cue' }));
    const sceneSelect = getByLabelText('Add cue scene') as HTMLSelectElement;
    await fireEvent.change(sceneSelect, { target: { value: 'Dyson Prismatic Lotus' } });
    await fireEvent.click(getByRole('button', { name: 'Add' }));

    const rows = container.querySelectorAll('.playlist-view__cue-table tbody tr');
    expect(rows.length).toBe(1);
    expect(rows[0]?.textContent).toContain('Dyson Prismatic Lotus');
    expect((getByLabelText('Cue label') as HTMLInputElement).value).toBe('Dyson Prismatic Lotus');
    expect(localStorage.getItem(PLAYLIST_CUES_STORAGE_KEY)).toContain('Dyson Prismatic Lotus');
  });

  it('reorders cues with per-cue up/down buttons and keeps selection following the moved cue', async () => {
    const { container, getByLabelText, getByRole } = render(Playlist);

    // Default selected cue is index 3 ("First Drop"); cue 2 is "Warmup" (or row 2).
    const initialRows = container.querySelectorAll('.playlist-view__cue-table tbody tr');
    const row2NameBefore = initialRows[1]?.querySelector('.playlist-view__cue-name')?.textContent;
    expect(initialRows[2]?.querySelector('.playlist-view__cue-name')?.textContent).toBe(
      'First Drop',
    );

    // Move "First Drop" up one slot -> becomes row 2 (index 2).
    await fireEvent.click(getByRole('button', { name: 'Move First Drop up' }));

    const afterUpRows = container.querySelectorAll('.playlist-view__cue-table tbody tr');
    expect(afterUpRows[1]?.querySelector('.playlist-view__cue-name')?.textContent).toBe(
      'First Drop',
    );
    expect(afterUpRows[2]?.querySelector('.playlist-view__cue-name')?.textContent).toBe(
      row2NameBefore,
    );
    // Selection follows "First Drop".
    expect((getByLabelText('Cue label') as HTMLInputElement).value).toBe('First Drop');

    // Move "First Drop" back down -> returns to row 3.
    await fireEvent.click(getByRole('button', { name: 'Move First Drop down' }));
    const afterDownRows = container.querySelectorAll('.playlist-view__cue-table tbody tr');
    expect(afterDownRows[2]?.querySelector('.playlist-view__cue-name')?.textContent).toBe(
      'First Drop',
    );
  });

  it('exposes numeric preset slots Slot 1 through Slot 12 in the Control Preset selector', async () => {
    const { container, getByLabelText, getByRole } = render(Playlist);
    const presetSelect = getByLabelText('Cue control preset') as HTMLSelectElement;
    const optionValues = Array.from(presetSelect.options).map((o) => o.value);

    for (let slot = 1; slot <= 12; slot += 1) {
      expect(optionValues).toContain(`Slot ${slot}`);
    }

    await fireEvent.change(presetSelect, { target: { value: 'Slot 4' } });
    expect(presetSelect.value).toBe('Slot 4');

    await fireEvent.click(getByRole('button', { name: 'Save' }));
    const rows = container.querySelectorAll('.playlist-view__cue-table tbody tr');
    expect(rows[2]?.querySelector('.playlist-view__cue-preset')?.textContent?.trim()).toBe(
      'Slot 4',
    );
  });

  it('displays custom preset names alongside slot numbers in the Control Preset dropdown', () => {
    presetStore.savedSlotNames = { 1: 'Warm Wash', 4: 'Laser Sweep' };
    const { getByLabelText } = render(Playlist);
    const presetSelect = getByLabelText('Cue control preset') as HTMLSelectElement;
    const slot1Option = Array.from(presetSelect.options).find((o) => o.value === 'Slot 1');
    const slot2Option = Array.from(presetSelect.options).find((o) => o.value === 'Slot 2');
    const slot4Option = Array.from(presetSelect.options).find((o) => o.value === 'Slot 4');

    expect(slot1Option?.textContent).toBe('Slot 1 — Warm Wash');
    expect(slot2Option?.textContent).toBe('Slot 2');
    expect(slot4Option?.textContent).toBe('Slot 4 — Laser Sweep');
  });
});
