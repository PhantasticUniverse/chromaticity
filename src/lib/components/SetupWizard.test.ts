// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

import '@testing-library/jest-dom/vitest';
import { cleanup, fireEvent, render, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const { invokeMock, isTauriMock, listenMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  isTauriMock: vi.fn<() => boolean>(() => false),
  listenMock: vi.fn(async () => () => {}),
}));

vi.mock('@tauri-apps/api/core', () => ({
  invoke: invokeMock,
  isTauri: isTauriMock,
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: listenMock,
}));

import SetupWizard from './SetupWizard.svelte';
import { routeStore } from '../stores/route.svelte';
import { SETUP_WIZARD_STORAGE_KEY, setupWizardStore } from '../stores/setupWizard.svelte';

describe('SetupWizard component', () => {
  beforeEach(() => {
    invokeMock.mockReset();
    isTauriMock.mockReset();
    isTauriMock.mockReturnValue(false);
    listenMock.mockReset();
    listenMock.mockResolvedValue(() => {});
    window.localStorage.removeItem(SETUP_WIZARD_STORAGE_KEY);
    setupWizardStore.resetForTest();
    routeStore.set('welcome');
  });

  afterEach(() => {
    setupWizardStore.close();
    cleanup();
  });

  it('renders nothing while closed and opens as an accessible modal with Desktop Preview Mode notice', () => {
    const { queryByRole, getByRole, getByTestId } = render(SetupWizard);
    expect(queryByRole('dialog')).toBeNull();

    setupWizardStore.open('welcome');
    return waitFor(() => {
      const dialog = getByRole('dialog');
      expect(dialog).toHaveAttribute('aria-modal', 'true');
      expect(dialog).toHaveAttribute('aria-labelledby', 'setup-wizard-title');
      expect(getByTestId('desktop-preview-notice')).toHaveTextContent('Desktop Preview Mode');
    });
  });

  it('allows multi-select profile picking, custom step picking, and stepping through to summary + Launchpad', async () => {
    setupWizardStore.open('welcome');
    const { getByRole, getByTestId, getByText } = render(SetupWizard);

    // Toggle off default vj_stage and pick broadcast_mix + custom osc_show_control
    await fireEvent.click(getByRole('button', { name: /VJ Stage Rig/ }));
    await fireEvent.click(getByRole('button', { name: /Twitch \/ Broadcast Mix/ }));
    await fireEvent.click(getByRole('button', { name: /Start Setup/ }));

    // Step 1: audio
    expect(getByRole('heading', { level: 3, name: 'Audio Input & Level' })).toBeInTheDocument();
    await fireEvent.click(getByRole('button', { name: 'Run Audio Check' }));
    await waitFor(() => {
      expect(getByTestId('wizard-step-status')).toHaveTextContent(/Desktop Preview Mode/);
    });

    await fireEvent.click(getByRole('button', { name: 'Accept Silent Standby' }));
    expect(getByTestId('wizard-step-status')).toHaveTextContent(/PASSED/);

    // Step 2: camera_media
    await fireEvent.click(getByRole('button', { name: 'Next Step' }));
    expect(getByRole('heading', { level: 3, name: 'Camera, Screen & Media' })).toBeInTheDocument();
    expect(getByText(/Syphon \(macOS\):/)).toBeInTheDocument();
    expect(getByText(/Build-Gated \/ Planned/)).toBeInTheDocument();

    // Step 3: broadcast_rec
    await fireEvent.click(getByRole('button', { name: 'Skip Step' }));
    expect(getByRole('heading', { level: 3, name: 'Recording & Broadcast' })).toBeInTheDocument();

    const keyInput = getByRole('textbox', { name: /Twitch RTMPS Ingest URL/ });
    expect(keyInput).toHaveValue('rtmps://live.twitch.tv/app');

    // Finish -> Summary & Launchpad
    await fireEvent.click(getByRole('button', { name: 'Finish Setup' }));
    expect(getByText(/Rig configuration saved/)).toBeInTheDocument();

    // Per-row Re-test jumps back to the step
    const retestButtons = getByRole('table').querySelectorAll('button');
    expect(retestButtons.length).toBe(3);
    await fireEvent.click(retestButtons[0]!);
    expect(getByRole('heading', { level: 3, name: 'Audio Input & Level' })).toBeInTheDocument();

    // Finish again and launch Mix from Launchpad
    setupWizardStore.finish();
    await waitFor(() => {
      expect(getByRole('button', { name: 'Open Mix' })).toBeInTheDocument();
    });
    await fireEvent.click(getByRole('button', { name: 'Open Mix' }));
    expect(routeStore.current).toBe('mix');
    expect(setupWizardStore.isOpen).toBe(false);
  });

  it('closes on Escape key and exposes honest MIDI Ableton Link planned note', async () => {
    setupWizardStore.open('settings');
    const { getByRole, getByText } = render(SetupWizard);

    await fireEvent.click(getByRole('button', { name: /VJ Stage Rig/ }));
    await fireEvent.click(getByRole('button', { name: /OSC \/ DMX Show Control/ }));
    await fireEvent.click(getByRole('button', { name: /Start Setup/ }));

    expect(getByRole('heading', { level: 3, name: 'MIDI & Clock' })).toBeInTheDocument();
    expect(getByText(/Ableton Link: Planned/)).toBeInTheDocument();

    await fireEvent.keyDown(getByRole('dialog'), { key: 'Escape' });
    expect(setupWizardStore.isOpen).toBe(false);
  });

  it('invokes live Tauri IPC commands for OSC verification when isTauri() is true', async () => {
    isTauriMock.mockReturnValue(true);
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'set_settings') return undefined;
      if (cmd === 'osc_health_snapshot') {
        return {
          state: 'Healthy',
          attempted_binds: 1,
          local_addr: '127.0.0.1:9000',
          compat_alias_emits: 0n,
          allowlist_rejected: 0n,
          rate_limited_messages: 0n,
          recent_diagnostics: [],
        };
      }
      if (cmd === 'osc_routes_snapshot') {
        return [{ route: '/chroma/meta/blackout', target: null }];
      }
      return null;
    });

    setupWizardStore.open('settings');
    setupWizardStore.toggleProfile('vj_stage');
    setupWizardStore.toggleCustomStep('osc_show_control');
    setupWizardStore.startTesting();

    const { getByRole, getByTestId } = render(SetupWizard);
    await fireEvent.click(getByRole('button', { name: 'Verify OSC Adapter' }));

    await waitFor(() => {
      expect(getByTestId('wizard-step-status')).toHaveTextContent(
        /OSC Healthy on 127\.0\.0\.1:9000/,
      );
    });
    expect(invokeMock).toHaveBeenCalledWith('osc_health_snapshot');
    expect(invokeMock).toHaveBeenCalledWith('osc_routes_snapshot');
  });

  it('resolves 3 s recording test as warned when bytes_written > 0 (init segment) but fragments_written === 0', async () => {
    vi.useFakeTimers();
    isTauriMock.mockReturnValue(true);
    const baseStatus = {
      state: 'recording',
      is_recording: true,
      width: 1920,
      height: 1080,
      started_ms: 1000,
      fragments_written: 0,
      bytes_written: 1024,
      replay_gop_count: 0,
      replay_packet_count: 0,
      replay_retained_bytes: 0,
      replay_retained_secs: 0,
      replay_max_duration_secs: 30,
    };
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'start_recording') return baseStatus;
      if (cmd === 'get_recorder_status') return baseStatus;
      if (cmd === 'stop_recording') return { ...baseStatus, state: 'idle', is_recording: false };
      return null;
    });

    setupWizardStore.open('settings');
    setupWizardStore.toggleProfile('vj_stage');
    setupWizardStore.toggleCustomStep('broadcast_rec');
    setupWizardStore.startTesting();

    const { getByRole, getByTestId } = render(SetupWizard);
    await fireEvent.click(getByRole('button', { name: 'Run 3 s Recording Test' }));
    await vi.advanceTimersByTimeAsync(3000);

    expect(getByTestId('wizard-step-status')).toHaveTextContent(/WARNED/);
    expect(getByTestId('wizard-step-status')).toHaveTextContent(/0 video frames/);
    expect(setupWizardStore.machine.kind).toBe('testing_step');
    if (setupWizardStore.machine.kind === 'testing_step') {
      expect(setupWizardStore.machine.outcomes.broadcast_rec.status).toBe('warned');
    }
    vi.useRealTimers();
  });

  it('resolves 3 s recording test as passed when fragments_written > 0', async () => {
    vi.useFakeTimers();
    isTauriMock.mockReturnValue(true);
    const activeStatus = {
      state: 'recording',
      is_recording: true,
      width: 1920,
      height: 1080,
      started_ms: 1000,
      fragments_written: 3,
      bytes_written: 65_536,
      replay_gop_count: 3,
      replay_packet_count: 90,
      replay_retained_bytes: 65_536,
      replay_retained_secs: 3,
      replay_max_duration_secs: 30,
    };
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'start_recording') return { ...activeStatus, fragments_written: 0 };
      if (cmd === 'get_recorder_status') return activeStatus;
      if (cmd === 'stop_recording') return { ...activeStatus, state: 'idle', is_recording: false };
      return null;
    });

    setupWizardStore.open('settings');
    setupWizardStore.toggleProfile('vj_stage');
    setupWizardStore.toggleCustomStep('broadcast_rec');
    setupWizardStore.startTesting();

    const { getByRole, getByTestId } = render(SetupWizard);
    await fireEvent.click(getByRole('button', { name: 'Run 3 s Recording Test' }));
    await vi.advanceTimersByTimeAsync(3000);

    expect(getByTestId('wizard-step-status')).toHaveTextContent(/PASSED/);
    expect(getByTestId('wizard-step-status')).toHaveTextContent(/3 fragment\(s\)/);
    if (setupWizardStore.machine.kind === 'testing_step') {
      expect(setupWizardStore.machine.outcomes.broadcast_rec.status).toBe('passed');
    }
    vi.useRealTimers();
  });

  it('tears down recording deterministically when closed mid-startRecording', async () => {
    isTauriMock.mockReturnValue(true);
    let resolveStart: ((value: unknown) => void) | null = null;
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'start_recording') {
        return new Promise((resolve) => {
          resolveStart = resolve;
        });
      }
      if (cmd === 'stop_recording') {
        return Promise.resolve({
          state: 'idle',
          is_recording: false,
          fragments_written: 0,
          bytes_written: 0,
        });
      }
      return Promise.resolve(null);
    });

    setupWizardStore.open('settings');
    setupWizardStore.toggleProfile('vj_stage');
    setupWizardStore.toggleCustomStep('broadcast_rec');
    setupWizardStore.startTesting();

    const { getByRole } = render(SetupWizard);
    await fireEvent.click(getByRole('button', { name: 'Run 3 s Recording Test' }));
    expect(resolveStart).not.toBeNull();

    // Close wizard while start_recording is still in flight.
    setupWizardStore.close();

    // Now start_recording resolves — SetupWizard must immediately stop_recording.
    resolveStart!({
      state: 'recording',
      is_recording: true,
      fragments_written: 0,
      bytes_written: 1024,
    });
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith('stop_recording');
    });
  });

  it('tears down MIDI Learn listener and backend session when closed mid-startMidiLearn', async () => {
    isTauriMock.mockReturnValue(true);
    const unlistenSpy = vi.fn();
    listenMock.mockResolvedValue(unlistenSpy);

    let resolveStartMidiLearn: ((value: unknown) => void) | null = null;
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'start_midi_learn') {
        return new Promise((resolve) => {
          resolveStartMidiLearn = resolve;
        });
      }
      if (cmd === 'stop_midi_learn') {
        return Promise.resolve(undefined);
      }
      return Promise.resolve(null);
    });

    setupWizardStore.open('settings');
    setupWizardStore.toggleProfile('vj_stage');
    setupWizardStore.toggleCustomStep('midi');
    setupWizardStore.startTesting();

    const { getByRole } = render(SetupWizard);
    await fireEvent.click(getByRole('button', { name: 'Listen for MIDI Learn' }));

    await waitFor(() => {
      expect(resolveStartMidiLearn).not.toBeNull();
    });

    // Close wizard while start_midi_learn is still in flight.
    setupWizardStore.close();
    expect(unlistenSpy).toHaveBeenCalledTimes(1);

    // Now start_midi_learn resolves — SetupWizard must call stop_midi_learn and not double-unlisten.
    resolveStartMidiLearn!(undefined);
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith('stop_midi_learn');
    });
    expect(unlistenSpy).toHaveBeenCalledTimes(1);
  });
});
