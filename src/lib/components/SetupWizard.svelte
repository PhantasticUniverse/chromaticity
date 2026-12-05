<!--
SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
SPDX-FileCopyrightText: 2026 Chromaticity
-->

<script lang="ts">
  import { invoke, isTauri } from '@tauri-apps/api/core';
  import { listen, type UnlistenFn } from '@tauri-apps/api/event';
  import { untrack } from 'svelte';

  import { listAudioDevices, setAudioThreshold } from '../ipc/audio';
  import type {
    AudioDevicePayload,
    CameraDevicePayload,
    MidiDevicePayload,
    OscHealthSnapshot,
    OscRoutePayload,
    SettingsPayload,
  } from '../ipc/bindings';
  import { MIDI_LEARN_EVENT, listMidiDevices, startMidiLearn, stopMidiLearn } from '../ipc/midi';
  import { getCompositorCapabilities, type CompositorCapabilitiesDto } from '../ipc/mix';
  import { oscRoutesSnapshot } from '../ipc/osc';
  import {
    DISPLAY_AUTO,
    closeOutputWindow,
    displaySettingForMonitor,
    getOutputWindowStatus,
    listOutputMonitors,
    monitorIndexForDisplaySetting,
    openOutputWindow,
    toggleOutputFullscreen,
    type MonitorSummary,
    type OutputWindowStatus,
  } from '../ipc/output';
  import { getRecorderStatus, startRecording, stopRecording } from '../ipc/recorder';
  import { setSettings } from '../ipc/settings';
  import {
    getDjDeviceProfile,
    inferDjDeviceProfileFallback,
    setAudioChannelPair,
    type DjDeviceProfilePayload,
  } from '../ipc/showtime';
  import {
    getStreamStatus,
    listStreamAudioDevices,
    type StreamAudioDeviceDto,
    type StreamStatusDto,
  } from '../ipc/stream';
  import {
    dispatchFootswitchAction,
    getBroadcastMixerStatus,
    getClockSyncStatus,
    sendDmxArtnetFrame,
    setBroadcastAudioDelay,
    type BroadcastMixerStatusDto,
    type ClockSyncStatusDto,
  } from '../ipc/subsystems';
  import { audioSnapshotStore } from '../stores/audioSnapshot.svelte';
  import { routeStore } from '../stores/route.svelte';
  import { settingsStore } from '../stores/settings.svelte';
  import {
    SETUP_PROFILES,
    SETUP_STEPS,
    computeLaunchpadRoutes,
    computeOrderedSteps,
    setupWizardStore,
    type LaunchpadRoute,
    type SetupStepId,
    type StepOutcome,
  } from '../stores/setupWizard.svelte';

  interface ChannelPairChoice {
    readonly id: string;
    readonly left: number;
    readonly right: number;
    readonly label: string;
  }

  const CHANNEL_PAIR_CHOICES: readonly ChannelPairChoice[] = [
    { id: '0-1', left: 0, right: 1, label: 'Ch 1-2 (Master / REC OUT)' },
    { id: '2-3', left: 2, right: 3, label: 'Ch 3-4 (Headphone Cue / Deck)' },
    { id: '4-5', left: 4, right: 5, label: 'Ch 5-6' },
    { id: '6-7', left: 6, right: 7, label: 'Ch 7-8' },
  ];

  const LAUNCHPAD_LABELS: Record<
    LaunchpadRoute,
    { readonly label: string; readonly hint: string }
  > = {
    perform: { label: 'Open Perform', hint: 'Live VJ & DJ stage deck' },
    mix: { label: 'Open Mix', hint: 'Multi-layer compositor & broadcast' },
    author: { label: 'Open Author', hint: 'Live GLSL & JS shader IDE' },
    osc: { label: 'Open OSC', hint: 'Show-control routing & telemetry' },
  };

  const machine = $derived(setupWizardStore.machine);
  const desktopRuntime = $derived(isTauri());

  const computedProfileSteps = $derived(
    machine.kind === 'selecting_profile'
      ? computeOrderedSteps(machine.selectedProfiles, machine.customSteps)
      : [],
  );

  const activeStepId = $derived<SetupStepId | null>(
    machine.kind === 'testing_step' ? (machine.steps[machine.activeIndex] ?? null) : null,
  );

  const activeStepDescriptor = $derived(
    activeStepId ? (SETUP_STEPS.find((s) => s.id === activeStepId) ?? null) : null,
  );

  const activeOutcome = $derived<StepOutcome>(
    machine.kind === 'testing_step' && activeStepId
      ? machine.outcomes[activeStepId]
      : { status: 'pending' },
  );

  const isDjProfileSelected = $derived(
    machine.kind === 'testing_step' && machine.selectedProfiles.includes('dj_rekordbox'),
  );

  const launchpadRoutes = $derived<readonly LaunchpadRoute[]>(
    machine.kind === 'complete' ? computeLaunchpadRoutes(machine.selectedProfiles) : ['perform'],
  );

  // Modal focus & keyboard management
  let dialogEl: HTMLDivElement | undefined = $state();
  let previouslyFocused: HTMLElement | null = null;

  // Step 1: Audio state
  let audioDevices = $state<readonly AudioDevicePayload[]>([]);
  let selectedAudioDevice = $state<string>('system-audio');
  let selectedChannelPair = $state<string>('0-1');
  let djProfile = $state<DjDeviceProfilePayload>(
    inferDjDeviceProfileFallback('System Audio (built-in)', 2),
  );
  let audioThreshold = $state<number>(0.02);

  // Step 2: Output state
  let monitors = $state<readonly MonitorSummary[]>([]);
  let selectedDisplay = $state<string>(DISPLAY_AUTO);
  let outputStatus = $state<OutputWindowStatus | null>(null);

  // Explicit discriminated unions for active hardware probe lifecycles
  // (zero loose booleans or untracked timers/unlisten handles).
  type WebcamProbeState =
    | { readonly kind: 'idle' }
    | { readonly kind: 'starting'; readonly seq: number }
    | { readonly kind: 'active'; readonly seq: number; readonly stream: MediaStream }
    | { readonly kind: 'error'; readonly message: string };

  type MidiProbeState =
    | { readonly kind: 'idle' }
    | { readonly kind: 'starting'; readonly seq: number; readonly unlisten: UnlistenFn | null }
    | {
        readonly kind: 'listening';
        readonly seq: number;
        readonly portId: string;
        readonly unlisten: UnlistenFn;
      };

  type RecordingProbeState =
    | { readonly kind: 'idle' }
    | { readonly kind: 'starting'; readonly seq: number }
    | {
        readonly kind: 'recording';
        readonly seq: number;
        readonly timerId: ReturnType<typeof setTimeout> | null;
        readonly cancelWait: (() => void) | null;
      }
    | { readonly kind: 'stopping'; readonly seq: number };

  // Step 3: Camera & Media state
  let cameras = $state<readonly CameraDevicePayload[]>([]);
  let compositorCaps = $state<CompositorCapabilitiesDto | null>(null);
  let webcamPreviewEl: HTMLVideoElement | undefined = $state();
  let webcamProbe = $state<WebcamProbeState>({ kind: 'idle' });
  const webcamPreviewActive = $derived(webcamProbe.kind === 'active');
  const webcamError = $derived(webcamProbe.kind === 'error' ? webcamProbe.message : null);

  function readWebcamProbe(): WebcamProbeState {
    return webcamProbe;
  }

  // Step 4: MIDI & Clock state
  let midiDevices = $state<readonly MidiDevicePayload[]>([]);
  let selectedMidiPortId = $state<string>('');
  let midiProbe = $state<MidiProbeState>({ kind: 'idle' });
  const midiLearnActive = $derived(midiProbe.kind !== 'idle');
  let lastMidiLearnSummary = $state<string | null>(null);
  let clockStatus = $state<ClockSyncStatusDto | null>(null);

  function readMidiProbe(): MidiProbeState {
    return midiProbe;
  }

  // Step 5: OSC & Show Control state
  let oscLocalIp = $state<string>('127.0.0.1');
  let oscPort = $state<number>(9000);
  let oscOutHost = $state<string>('127.0.0.1');
  let oscOutPort = $state<number>(9001);
  let oscAllowlistText = $state<string>('127.0.0.1/32');
  let oscHealth = $state<OscHealthSnapshot | null>(null);
  let oscRoutes = $state<readonly OscRoutePayload[]>([]);
  let artnetLastBytes = $state<number | null>(null);
  let footswitchLastState = $state<string | null>(null);

  // Step 6: Broadcast & Recording state
  let mixerStatus = $state<BroadcastMixerStatusDto | null>(null);
  let broadcastDelayMs = $state<number>(0);
  let streamAudioDevices = $state<readonly StreamAudioDeviceDto[]>([]);
  let streamStatus = $state<StreamStatusDto | null>(null);
  let twitchIngestUrl = $state<string>('rtmps://live.twitch.tv/app');
  let twitchStreamKey = $state<string>('');
  let recordingProbe = $state<RecordingProbeState>({ kind: 'idle' });
  const recordingTestActive = $derived(recordingProbe.kind !== 'idle');

  function readRecordingProbe(): RecordingProbeState {
    return recordingProbe;
  }

  // Derived audio level readouts
  const liveAudioRms = $derived(audioSnapshotStore.snapshot?.rms ?? 0);
  const liveAudioPeak = $derived(audioSnapshotStore.snapshot?.peak ?? 0);
  const liveAudioDegraded = $derived(audioSnapshotStore.snapshot?.degraded ?? false);

  function stopActiveWebcamPreview(): void {
    const current = webcamProbe;
    if (current.kind === 'active') {
      for (const track of current.stream.getTracks()) {
        track.stop();
      }
    }
    if (webcamPreviewEl) {
      webcamPreviewEl.srcObject = null;
    }
    webcamProbe = { kind: 'idle' };
  }

  async function stopActiveMidiLearn(): Promise<void> {
    const current = midiProbe;
    if (current.kind === 'idle') return;
    midiProbe = { kind: 'idle' };
    if (current.unlisten) {
      current.unlisten();
    }
    if (current.kind === 'listening' && isTauri()) {
      try {
        await stopMidiLearn();
      } catch {
        // Best-effort cleanup on exit.
      }
    }
  }

  async function stopActiveRecordingTest(): Promise<void> {
    const current = recordingProbe;
    if (current.kind === 'idle') return;
    if (current.kind === 'recording') {
      if (current.timerId !== null) {
        clearTimeout(current.timerId);
      }
      current.cancelWait?.();
    }
    recordingProbe = { kind: 'idle' };
    if (current.kind === 'recording' && isTauri()) {
      await stopRecording();
    }
  }

  function wipeTransientSecrets(): void {
    twitchStreamKey = '';
  }

  // Register deterministic hardware teardown with setupWizardStore.
  $effect(() => {
    const unregister = setupWizardStore.registerTeardown(async () => {
      stopActiveWebcamPreview();
      await stopActiveMidiLearn();
      await stopActiveRecordingTest();
      wipeTransientSecrets();
    });
    return () => {
      unregister();
      stopActiveWebcamPreview();
      void stopActiveMidiLearn();
      void stopActiveRecordingTest();
      wipeTransientSecrets();
    };
  });

  // Focus management when opening/closing the modal.
  $effect(() => {
    const open = setupWizardStore.isOpen;
    if (open) {
      untrack(() => {
        const active = document.activeElement;
        previouslyFocused = active instanceof HTMLElement ? active : null;
        selectedAudioDevice = settingsStore.snapshot.audio.input_device || 'system-audio';
        selectedDisplay = settingsStore.snapshot.graphics.display || DISPLAY_AUTO;
        oscLocalIp = settingsStore.snapshot.osc.local_ip || '127.0.0.1';
        oscPort = settingsStore.snapshot.osc.port || 9000;
        oscOutHost = settingsStore.snapshot.osc.out_host || '127.0.0.1';
        oscOutPort = settingsStore.snapshot.osc.out_port || 9001;
        oscAllowlistText = settingsStore.snapshot.osc.allowed_sources.join(', ');
        queueMicrotask(() => dialogEl?.focus());
      });
    } else {
      untrack(() => {
        if (previouslyFocused) {
          previouslyFocused.focus();
          previouslyFocused = null;
        }
      });
    }
  });

  // Subscribe to audio snapshots while on the audio step.
  $effect(() => {
    if (activeStepId === 'audio') {
      untrack(() => {
        void audioSnapshotStore.subscribe();
      });
    }
  });

  function handleDialogKeydown(event: KeyboardEvent): void {
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      setupWizardStore.close();
      return;
    }
    if (event.key !== 'Tab' || !dialogEl) return;
    const focusables = Array.from(
      dialogEl.querySelectorAll<HTMLElement>(
        'button:not([disabled]), input:not([disabled]), select:not([disabled]), summary, [tabindex]:not([tabindex="-1"])',
      ),
    );
    if (focusables.length === 0) return;
    const first = focusables[0];
    const last = focusables[focusables.length - 1];
    if (!first || !last) return;
    if (event.shiftKey && document.activeElement === first) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && document.activeElement === last) {
      event.preventDefault();
      first.focus();
    }
  }

  async function persistSettingsPatch(): Promise<void> {
    if (!isTauri()) return;
    const plain = $state.snapshot(settingsStore.snapshot) as SettingsPayload;
    await setSettings(plain);
  }

  // ---- Step 1: Audio ----
  async function refreshAudioSetup(): Promise<void> {
    const seq = setupWizardStore.beginStepTest('audio', 'Scanning audio devices & signal…');
    if (seq < 0) return;

    if (!isTauri()) {
      djProfile = inferDjDeviceProfileFallback(selectedAudioDevice, 2);
      setupWizardStore.resolveStepOutcome('audio', seq, {
        status: 'warned',
        summary: 'Desktop Preview Mode — live audio capture requires the native desktop app.',
        remediation:
          'Launch the Tauri desktop app to test live audio input and macOS Process Tap capture.',
      });
      return;
    }

    try {
      const devices = await listAudioDevices();
      if (seq !== setupWizardStore.currentRunSeq) return;
      audioDevices = devices;

      const matched = devices.find((d) => d.id === selectedAudioDevice);
      const deviceLabel =
        selectedAudioDevice === 'system-audio'
          ? 'System Audio (built-in)'
          : (matched?.name ?? selectedAudioDevice);
      const channels = matched && matched.max_channels > 0 ? matched.max_channels : 2;
      const resolvedProfile = await getDjDeviceProfile(deviceLabel, channels);
      if (seq !== setupWizardStore.currentRunSeq) return;
      djProfile = resolvedProfile ?? inferDjDeviceProfileFallback(deviceLabel, channels);

      const snap = audioSnapshotStore.snapshot;
      if (snap && !snap.degraded && snap.peak > audioThreshold) {
        setupWizardStore.resolveStepOutcome('audio', seq, {
          status: 'passed',
          summary: `Live signal detected on ${deviceLabel} (peak ${snap.peak.toFixed(2)} > gate ${audioThreshold.toFixed(2)}).`,
        });
      } else {
        setupWizardStore.resolveStepOutcome('audio', seq, {
          status: 'warned',
          summary: `Enumerated ${devices.length} input device(s), but live peak is below threshold (${audioThreshold.toFixed(2)}).`,
          remediation:
            'Play audio or check macOS System Settings -> Privacy & Security -> Microphone / Screen & System Audio Recording (Process Tap).',
        });
      }
    } catch (err: unknown) {
      setupWizardStore.resolveStepOutcome('audio', seq, {
        status: 'failed',
        error: err instanceof Error ? err.message : String(err),
        remediation:
          'Verify macOS Microphone / Screen & System Audio Recording permissions and retry.',
      });
    }
  }

  async function applyAudioDevice(deviceId: string): Promise<void> {
    selectedAudioDevice = deviceId;
    settingsStore.update({ audio: { input_device: deviceId } });
    const matched = audioDevices.find((d) => d.id === deviceId);
    const label =
      deviceId === 'system-audio' ? 'System Audio (built-in)' : (matched?.name ?? deviceId);
    const channels = matched && matched.max_channels > 0 ? matched.max_channels : 2;
    djProfile = inferDjDeviceProfileFallback(label, channels);
    if (!isTauri()) return;
    try {
      await persistSettingsPatch();
      const profile = await getDjDeviceProfile(label, channels);
      if (profile) djProfile = profile;
    } catch {
      // Non-fatal: user can re-run the Audio check to inspect errors.
    }
  }

  async function applyChannelPair(pairId: string): Promise<void> {
    selectedChannelPair = pairId;
    const choice = CHANNEL_PAIR_CHOICES.find((c) => c.id === pairId);
    if (!choice || !isTauri()) return;
    await setAudioChannelPair(choice.left, choice.right);
  }

  async function applyAudioThreshold(nextValue: number): Promise<void> {
    const clamped = Math.max(0, Math.min(1, Number.isFinite(nextValue) ? nextValue : 0));
    audioThreshold = clamped;
    if (!isTauri()) return;
    await setAudioThreshold(clamped);
  }

  function acceptSilentStandby(): void {
    setupWizardStore.setStepOutcomeDirect('audio', {
      status: 'passed',
      summary: `Silent standby accepted for ${selectedAudioDevice} (gate ${audioThreshold.toFixed(2)}).`,
    });
  }

  // ---- Step 2: Output ----
  async function scanOutputMonitors(): Promise<void> {
    const seq = setupWizardStore.beginStepTest('output', 'Enumerating displays & output status…');
    if (seq < 0) return;
    try {
      const [foundMonitors, status] = await Promise.all([
        listOutputMonitors(),
        getOutputWindowStatus(),
      ]);
      if (seq !== setupWizardStore.currentRunSeq) return;
      monitors = foundMonitors;
      outputStatus = status;
      if (!isTauri()) {
        setupWizardStore.resolveStepOutcome('output', seq, {
          status: 'warned',
          summary: `Desktop Preview Mode — ${foundMonitors.length} browser display reported.`,
          remediation: 'Open the native desktop app to test dedicated secondary-display output.',
        });
        return;
      }
      if (status.open) {
        setupWizardStore.resolveStepOutcome('output', seq, {
          status: 'passed',
          summary: `Stage output open (${status.width}x${status.height}${status.fullscreen ? ', fullscreen' : ''}).`,
        });
      } else if (foundMonitors.length <= 1) {
        setupWizardStore.resolveStepOutcome('output', seq, {
          status: 'passed',
          summary: 'Single-display setup detected. Use Ctrl-Cmd-F for fullscreen stage toggle.',
        });
      } else {
        setupWizardStore.resolveStepOutcome('output', seq, {
          status: 'warned',
          summary: `Found ${foundMonitors.length} displays; stage output window is currently closed.`,
          remediation: 'Click "Open Stage Output" to verify your secondary projector or LED wall.',
        });
      }
    } catch (err: unknown) {
      setupWizardStore.resolveStepOutcome('output', seq, {
        status: 'failed',
        error: err instanceof Error ? err.message : String(err),
      });
    }
  }

  async function handleOpenStageOutput(): Promise<void> {
    const seq = setupWizardStore.beginStepTest('output', 'Opening stage output window…');
    if (seq < 0) return;
    settingsStore.update({ graphics: { display: selectedDisplay } });
    try {
      await persistSettingsPatch();
      const monitorIndex = monitorIndexForDisplaySetting(selectedDisplay);
      const status = await openOutputWindow({ fullscreen: false, monitorIndex });
      if (seq !== setupWizardStore.currentRunSeq) return;
      outputStatus = status;
      if (!isTauri()) {
        setupWizardStore.resolveStepOutcome('output', seq, {
          status: 'warned',
          summary: 'Desktop Preview Mode — simulated stage output open.',
        });
      } else if (status.open) {
        setupWizardStore.resolveStepOutcome('output', seq, {
          status: 'passed',
          summary: `Stage output verified open (${status.width}x${status.height}).`,
        });
      } else {
        setupWizardStore.resolveStepOutcome('output', seq, {
          status: 'failed',
          error: 'Output window did not report open=true.',
        });
      }
    } catch (err: unknown) {
      setupWizardStore.resolveStepOutcome('output', seq, {
        status: 'failed',
        error: err instanceof Error ? err.message : String(err),
      });
    }
  }

  async function handleToggleOutputFullscreen(): Promise<void> {
    const status = await toggleOutputFullscreen();
    outputStatus = status;
  }

  async function handleCloseStageOutput(): Promise<void> {
    const status = await closeOutputWindow();
    outputStatus = status;
  }

  // ---- Step 3: Camera & Media ----
  async function scanCameraAndCompositor(): Promise<void> {
    const seq = setupWizardStore.beginStepTest('camera_media', 'Scanning cameras & compositor…');
    if (seq < 0) return;
    if (!isTauri()) {
      setupWizardStore.resolveStepOutcome('camera_media', seq, {
        status: 'warned',
        summary: 'Desktop Preview Mode — native nokhwa camera scan runs in the desktop shell.',
        remediation:
          'You can still test browser webcam preview below, or skip if not using live cameras.',
      });
      return;
    }
    try {
      const [foundCameras, caps] = await Promise.all([
        invoke<CameraDevicePayload[]>('list_camera_devices'),
        getCompositorCapabilities(),
      ]);
      if (seq !== setupWizardStore.currentRunSeq) return;
      cameras = foundCameras;
      compositorCaps = caps;
      if (foundCameras.length > 0 || caps?.ready) {
        setupWizardStore.resolveStepOutcome('camera_media', seq, {
          status: 'passed',
          summary: `Found ${foundCameras.length} camera(s); compositor ${caps?.ready ? `ready (${caps.max_layers} layers)` : 'standby'}.`,
        });
      } else {
        setupWizardStore.resolveStepOutcome('camera_media', seq, {
          status: 'warned',
          summary: 'No cameras detected and compositor reported not ready.',
          remediation:
            'Check macOS System Settings -> Privacy & Security -> Camera (Continuity Camera requires same Apple ID + Wi-Fi/BT).',
        });
      }
    } catch (err: unknown) {
      setupWizardStore.resolveStepOutcome('camera_media', seq, {
        status: 'failed',
        error: err instanceof Error ? err.message : String(err),
        remediation: 'Check macOS System Settings -> Privacy & Security -> Camera.',
      });
    }
  }

  async function toggleWebcamPreview(): Promise<void> {
    if (webcamProbe.kind === 'active' || webcamProbe.kind === 'starting') {
      stopActiveWebcamPreview();
      return;
    }
    if (typeof navigator === 'undefined' || !navigator.mediaDevices?.getUserMedia) {
      webcamProbe = {
        kind: 'error',
        message: 'Browser MediaDevices API is unavailable in this environment.',
      };
      return;
    }
    const runSeq = setupWizardStore.currentRunSeq;
    webcamProbe = { kind: 'starting', seq: runSeq };
    try {
      const stream = await navigator.mediaDevices.getUserMedia({ video: true, audio: false });
      const postWebcam = readWebcamProbe();
      if (
        runSeq !== setupWizardStore.currentRunSeq ||
        postWebcam.kind !== 'starting' ||
        postWebcam.seq !== runSeq
      ) {
        for (const track of stream.getTracks()) {
          track.stop();
        }
        return;
      }
      webcamProbe = { kind: 'active', seq: runSeq, stream };
      queueMicrotask(() => {
        const curWebcam = readWebcamProbe();
        if (webcamPreviewEl && curWebcam.kind === 'active') {
          webcamPreviewEl.srcObject = curWebcam.stream;
        }
      });
      setupWizardStore.setStepOutcomeDirect('camera_media', {
        status: 'passed',
        summary: 'Live webcam preview verified (tracks release automatically on step exit).',
      });
    } catch (err: unknown) {
      const errWebcam = readWebcamProbe();
      if (
        runSeq !== setupWizardStore.currentRunSeq ||
        errWebcam.kind !== 'starting' ||
        errWebcam.seq !== runSeq
      ) {
        return;
      }
      webcamProbe = {
        kind: 'error',
        message: err instanceof Error ? err.message : String(err),
      };
    }
  }

  // ---- Step 4: MIDI & Clock ----
  async function scanMidiAndClock(): Promise<void> {
    const seq = setupWizardStore.beginStepTest('midi', 'Scanning MIDI ports & 0xF8 clock…');
    if (seq < 0) return;
    if (!isTauri()) {
      setupWizardStore.resolveStepOutcome('midi', seq, {
        status: 'warned',
        summary: 'Desktop Preview Mode — USB/IAC MIDI port scan requires the desktop app.',
        remediation: 'Connect a MIDI controller in the desktop app or skip this step.',
      });
      return;
    }
    try {
      const devices = await listMidiDevices();
      if (seq !== setupWizardStore.currentRunSeq) return;
      midiDevices = devices;
      if (devices.length > 0 && !selectedMidiPortId) {
        selectedMidiPortId = devices[0]?.id ?? '';
      }
      try {
        await invoke<number>('start_midi_performance_listener');
      } catch {
        // Listener may already be running or unavailable when 0 ports exist.
      }
      const clock = await getClockSyncStatus();
      if (seq !== setupWizardStore.currentRunSeq) return;
      clockStatus = clock;

      if (devices.length > 0) {
        setupWizardStore.resolveStepOutcome('midi', seq, {
          status: 'passed',
          summary: `Detected ${devices.length} MIDI port(s); clock source ${clock.active_source} (${clock.bpm.toFixed(1)} BPM).`,
        });
      } else {
        setupWizardStore.resolveStepOutcome('midi', seq, {
          status: 'warned',
          summary: `No MIDI hardware detected; clock source ${clock.active_source}.`,
          remediation: 'Reconnect USB-MIDI or check macOS Audio MIDI Setup.',
        });
      }
    } catch (err: unknown) {
      setupWizardStore.resolveStepOutcome('midi', seq, {
        status: 'failed',
        error: err instanceof Error ? err.message : String(err),
        remediation: 'Reconnect USB-MIDI or verify macOS Audio MIDI Setup.',
      });
    }
  }

  async function toggleMidiLearn(): Promise<void> {
    if (midiProbe.kind !== 'idle') {
      await stopActiveMidiLearn();
      return;
    }
    if (!isTauri()) {
      lastMidiLearnSummary = 'Desktop Preview Mode — MIDI Learn requires native desktop runtime.';
      return;
    }
    const runSeq = setupWizardStore.currentRunSeq;
    const portId = selectedMidiPortId || midiDevices[0]?.id || 'input-0';
    midiProbe = { kind: 'starting', seq: runSeq, unlisten: null };
    let safeUnlisten: UnlistenFn | null = null;
    try {
      const rawUnlisten = await listen<unknown>(MIDI_LEARN_EVENT, (event) => {
        if (runSeq !== setupWizardStore.currentRunSeq) return;
        const detail =
          typeof event.payload === 'string' ? event.payload : JSON.stringify(event.payload);
        lastMidiLearnSummary = `Received MIDI Learn event: ${detail}`;
        setupWizardStore.setStepOutcomeDirect('midi', {
          status: 'passed',
          summary: `Decoded live MIDI Learn event on ${portId}.`,
        });
        void stopActiveMidiLearn();
      });
      let unlistened = false;
      safeUnlisten = () => {
        if (unlistened) return;
        unlistened = true;
        rawUnlisten();
      };
      const postListen = readMidiProbe();
      if (
        runSeq !== setupWizardStore.currentRunSeq ||
        postListen.kind !== 'starting' ||
        postListen.seq !== runSeq
      ) {
        safeUnlisten();
        return;
      }
      midiProbe = { kind: 'starting', seq: runSeq, unlisten: safeUnlisten };

      await startMidiLearn(portId);
      const postStart = readMidiProbe();
      if (
        runSeq !== setupWizardStore.currentRunSeq ||
        postStart.kind !== 'starting' ||
        postStart.seq !== runSeq
      ) {
        safeUnlisten();
        try {
          await stopMidiLearn();
        } catch {
          // Best-effort cleanup when wizard closed or stepped away mid-IPC.
        }
        return;
      }
      midiProbe = { kind: 'listening', seq: runSeq, portId, unlisten: safeUnlisten };
      lastMidiLearnSummary = `Listening on ${portId} — move a hardware knob or fader…`;
    } catch (err: unknown) {
      safeUnlisten?.();
      const errMidi = readMidiProbe();
      if (errMidi.kind !== 'idle' && errMidi.seq === runSeq) {
        midiProbe = { kind: 'idle' };
      }
      if (runSeq === setupWizardStore.currentRunSeq) {
        lastMidiLearnSummary = err instanceof Error ? err.message : String(err);
      }
    }
  }

  // ---- Step 5: OSC & Show Control ----
  async function verifyOscAdapter(): Promise<void> {
    const seq = setupWizardStore.beginStepTest(
      'osc_show_control',
      'Applying OSC & probing health…',
    );
    if (seq < 0) return;

    const allowedSources = oscAllowlistText
      .split(',')
      .map((s) => s.trim())
      .filter((s) => s.length > 0);
    settingsStore.update({
      osc: {
        local_ip: oscLocalIp.trim() || '127.0.0.1',
        port: Math.max(1024, Math.min(65535, Math.round(oscPort))),
        out_host: oscOutHost.trim() || '127.0.0.1',
        out_port: Math.max(1024, Math.min(65535, Math.round(oscOutPort))),
        allowed_sources: allowedSources,
      },
    });

    if (!isTauri()) {
      setupWizardStore.resolveStepOutcome('osc_show_control', seq, {
        status: 'warned',
        summary: 'Desktop Preview Mode — OSC UDP bind check runs in the native desktop app.',
        remediation: 'OSC settings saved in preview memory; run desktop app to bind UDP.',
      });
      return;
    }

    try {
      await persistSettingsPatch();
      const [health, routes] = await Promise.all([
        invoke<OscHealthSnapshot>('osc_health_snapshot'),
        oscRoutesSnapshot(),
      ]);
      if (seq !== setupWizardStore.currentRunSeq) return;
      oscHealth = health;
      oscRoutes = routes;

      if (health.state === 'Healthy' && health.local_addr) {
        setupWizardStore.resolveStepOutcome('osc_show_control', seq, {
          status: 'passed',
          summary: `OSC Healthy on ${health.local_addr} (${routes.length} canonical routes).`,
        });
      } else {
        setupWizardStore.resolveStepOutcome('osc_show_control', seq, {
          status: 'warned',
          summary: `OSC state is ${health.state}${health.local_addr ? ` (${health.local_addr})` : ' (unbound)'}.`,
          remediation:
            'Check macOS System Settings -> Privacy & Security -> Local Network and ADR-013 loopback (127.0.0.1) / CIDR syntax.',
        });
      }
    } catch (err: unknown) {
      setupWizardStore.resolveStepOutcome('osc_show_control', seq, {
        status: 'failed',
        error: err instanceof Error ? err.message : String(err),
        remediation:
          'Verify CIDR syntax (e.g. 127.0.0.1/32, 192.168.1.0/24) and macOS Local Network permission.',
      });
    }
  }

  async function runArtnetTest(): Promise<void> {
    if (!isTauri()) {
      artnetLastBytes = 0;
      return;
    }
    try {
      artnetLastBytes = await sendDmxArtnetFrame(0, '127.0.0.1:6454');
    } catch {
      artnetLastBytes = 0;
    }
  }

  async function runFootswitchTest(): Promise<void> {
    if (!isTauri()) {
      footswitchLastState = 'preview-mode';
      return;
    }
    try {
      const res = await dispatchFootswitchAction('next');
      footswitchLastState = `${res.state} (blackout: ${res.blackout ? 'on' : 'off'})`;
    } catch (err: unknown) {
      footswitchLastState = err instanceof Error ? err.message : String(err);
    }
  }

  // ---- Step 6: Recording & Broadcast ----
  async function inspectBroadcastMixer(): Promise<void> {
    const seq = setupWizardStore.beginStepTest(
      'broadcast_rec',
      'Inspecting 4-bus mixer & stream devices…',
    );
    if (seq < 0) return;

    if (!isTauri()) {
      setupWizardStore.resolveStepOutcome('broadcast_rec', seq, {
        status: 'warned',
        summary: 'Desktop Preview Mode — native broadcast mixer & fMP4 recorder require desktop.',
      });
      return;
    }

    try {
      const [mixer, audioDevs, stream] = await Promise.all([
        getBroadcastMixerStatus(),
        listStreamAudioDevices(),
        getStreamStatus(),
      ]);
      if (seq !== setupWizardStore.currentRunSeq) return;
      mixerStatus = mixer;
      broadcastDelayMs = mixer.audio_delay_ms;
      streamAudioDevices = audioDevs;
      streamStatus = stream;
      setupWizardStore.resolveStepOutcome('broadcast_rec', seq, {
        status: 'passed',
        summary: `Mixer ready (${mixer.buses.length} buses @ ${mixer.sample_rate_hz} Hz, delay ${mixer.audio_delay_ms} ms); ${audioDevs.length} capture device(s).`,
      });
    } catch (err: unknown) {
      setupWizardStore.resolveStepOutcome('broadcast_rec', seq, {
        status: 'failed',
        error: err instanceof Error ? err.message : String(err),
      });
    }
  }

  async function applyBroadcastDelay(delayMs: number): Promise<void> {
    const clamped = Math.max(0, Math.min(500, Math.round(delayMs)));
    broadcastDelayMs = clamped;
    if (!isTauri()) return;
    try {
      mixerStatus = await setBroadcastAudioDelay(clamped);
    } catch {
      // Non-fatal.
    }
  }

  async function runThreeSecondRecordingTest(): Promise<void> {
    const seq = setupWizardStore.beginStepTest('broadcast_rec', 'Running 3 s fMP4 recording test…');
    if (seq < 0) return;
    if (!isTauri()) {
      setupWizardStore.resolveStepOutcome('broadcast_rec', seq, {
        status: 'warned',
        summary: 'Desktop Preview Mode — 3 s fMP4 test requires native desktop recorder.',
      });
      return;
    }
    recordingProbe = { kind: 'starting', seq };
    try {
      const started = await startRecording();
      const postStartRec = readRecordingProbe();
      if (
        seq !== setupWizardStore.currentRunSeq ||
        postStartRec.kind !== 'starting' ||
        postStartRec.seq !== seq
      ) {
        if (started) {
          await stopRecording();
        }
        const afterStop = readRecordingProbe();
        if (afterStop.kind !== 'idle' && afterStop.seq === seq) {
          recordingProbe = { kind: 'idle' };
        }
        return;
      }
      if (!started) {
        recordingProbe = { kind: 'idle' };
        setupWizardStore.resolveStepOutcome('broadcast_rec', seq, {
          status: 'failed',
          error: 'start_recording returned null.',
        });
        return;
      }
      await new Promise<void>((resolve) => {
        const timerId = setTimeout(() => {
          const curRec = readRecordingProbe();
          if (curRec.kind === 'recording' && curRec.seq === seq) {
            recordingProbe = { kind: 'recording', seq, timerId: null, cancelWait: null };
          }
          resolve();
        }, 3000);
        recordingProbe = { kind: 'recording', seq, timerId, cancelWait: resolve };
      });
      const postWaitRec = readRecordingProbe();
      if (
        seq !== setupWizardStore.currentRunSeq ||
        postWaitRec.kind !== 'recording' ||
        postWaitRec.seq !== seq
      ) {
        return;
      }
      recordingProbe = { kind: 'stopping', seq };
      const midStatus = await getRecorderStatus();
      if (seq !== setupWizardStore.currentRunSeq) {
        await stopRecording();
        const afterAbort = readRecordingProbe();
        if (afterAbort.kind !== 'idle' && afterAbort.seq === seq) {
          recordingProbe = { kind: 'idle' };
        }
        return;
      }
      const stopped = await stopRecording();
      const postStopRec = readRecordingProbe();
      if (postStopRec.kind !== 'idle' && postStopRec.seq === seq) {
        recordingProbe = { kind: 'idle' };
      }
      if (seq !== setupWizardStore.currentRunSeq) return;
      const fragmentsWritten = Math.max(
        midStatus?.fragments_written ?? 0,
        stopped?.fragments_written ?? 0,
      );
      const bytesWritten = Math.max(midStatus?.bytes_written ?? 0, stopped?.bytes_written ?? 0);
      if (fragmentsWritten > 0) {
        setupWizardStore.resolveStepOutcome('broadcast_rec', seq, {
          status: 'passed',
          summary: `3 s crash-safe fMP4 test passed (${fragmentsWritten} fragment(s), ${bytesWritten} bytes written).`,
        });
      } else {
        setupWizardStore.resolveStepOutcome('broadcast_rec', seq, {
          status: 'warned',
          summary:
            'Recorder started cleanly, but 0 video frames were pushed during the 3 s window (0 media fragments written).',
          remediation: 'Open Perform or Mix to feed frames into the recorder, then re-test.',
        });
      }
    } catch (err: unknown) {
      const errRec = readRecordingProbe();
      if (errRec.kind !== 'idle' && errRec.seq === seq) {
        recordingProbe = { kind: 'idle' };
      }
      setupWizardStore.resolveStepOutcome('broadcast_rec', seq, {
        status: 'failed',
        error: err instanceof Error ? err.message : String(err),
      });
    }
  }

  async function runTwitchDryRunCheck(): Promise<void> {
    const seq = setupWizardStore.beginStepTest('broadcast_rec', 'Validating Twitch RTMPS config…');
    if (seq < 0) return;

    const url = twitchIngestUrl.trim();
    const validScheme = url.startsWith('rtmps://') || url.startsWith('rtmp://');
    const hasKey = twitchStreamKey.trim().length > 0;
    const status = isTauri() ? await getStreamStatus() : null;
    if (seq !== setupWizardStore.currentRunSeq) return;
    streamStatus = status;

    if (!validScheme) {
      setupWizardStore.resolveStepOutcome('broadcast_rec', seq, {
        status: 'failed',
        error: 'Ingest URL must start with rtmps:// or rtmp://.',
      });
      return;
    }
    if (!hasKey) {
      setupWizardStore.resolveStepOutcome('broadcast_rec', seq, {
        status: 'warned',
        summary: `Ingest URL syntax valid (${url}), but stream key is empty.`,
        remediation:
          'Paste a Twitch stream key to validate format (never persisted or logged; wiped on close).',
      });
      return;
    }
    setupWizardStore.resolveStepOutcome('broadcast_rec', seq, {
      status: 'passed',
      summary: `Dry-run validated for ${url} (stream key redacted; backend state: ${status?.state ?? 'preview'}).`,
    });
  }

  function launchRoute(route: LaunchpadRoute): void {
    routeStore.set(route);
    setupWizardStore.close();
  }

  function formatStepTitle(stepId: SetupStepId): string {
    return SETUP_STEPS.find((s) => s.id === stepId)?.title ?? stepId;
  }

  function formatOutcomeSummary(outcome: StepOutcome): string {
    switch (outcome.status) {
      case 'pending':
        return 'Not tested yet';
      case 'running':
        return outcome.label;
      case 'passed':
      case 'warned':
        return outcome.summary;
      case 'failed':
        return outcome.error;
      case 'skipped':
        return outcome.reason ?? 'Skipped';
    }
  }
</script>

{#if machine.kind !== 'closed'}
  <div class="wizard-backdrop" role="presentation">
    <div
      class="wizard-modal"
      role="dialog"
      aria-modal="true"
      aria-labelledby="setup-wizard-title"
      tabindex="-1"
      bind:this={dialogEl}
      onkeydown={handleDialogKeydown}
    >
      <header class="wizard-header">
        <div class="wizard-header__title-group">
          <h2 id="setup-wizard-title" class="wizard-title">Connection &amp; Rig Setup Wizard</h2>
          <p class="wizard-subtitle">
            {#if machine.kind === 'selecting_profile'}
              Step 0 · Choose your rig profile(s)
            {:else if machine.kind === 'testing_step' && activeStepDescriptor}
              Step {machine.activeIndex + 1} of {machine.steps.length} · {activeStepDescriptor.title}
            {:else if machine.kind === 'complete'}
              Setup Summary &amp; Launchpad
            {/if}
          </p>
        </div>
        <div class="wizard-header__actions">
          {#if !desktopRuntime}
            <span class="wizard-badge wizard-badge--preview" data-testid="desktop-preview-notice">
              Desktop Preview Mode
            </span>
          {/if}
          <button
            type="button"
            class="wizard-close-btn"
            onclick={() => setupWizardStore.close()}
            aria-label="Close Setup Wizard"
          >
            ×
          </button>
        </div>
      </header>

      {#if !desktopRuntime}
        <p class="wizard-preview-banner">
          Desktop Preview Mode: running outside the native Tauri shell. Hardware IPC probes degrade
          safely without errors so you can preview the full onboarding flow.
        </p>
      {/if}

      <div class="wizard-body">
        {#if machine.kind === 'selecting_profile'}
          <section class="wizard-section" aria-label="Rig profile selection">
            <p class="wizard-lead">
              Select one or more performance workflows. We will only run the hardware checks needed
              for your rig — every step is non-blocking and skippable.
            </p>
            <div class="wizard-profile-grid">
              {#each SETUP_PROFILES as profile (profile.id)}
                {@const selected = machine.selectedProfiles.includes(profile.id)}
                <button
                  type="button"
                  class="wizard-profile-card"
                  class:wizard-profile-card--selected={selected}
                  aria-pressed={selected ? 'true' : 'false'}
                  onclick={() => setupWizardStore.toggleProfile(profile.id)}
                >
                  <span class="wizard-profile-card__head">
                    <span class="wizard-profile-card__label">{profile.label}</span>
                    <span class="wizard-profile-card__time">{profile.targetTime}</span>
                  </span>
                  <span class="wizard-profile-card__desc">{profile.description}</span>
                </button>
              {/each}
            </div>

            {#if machine.selectedProfiles.includes('custom')}
              <fieldset class="wizard-custom-steps">
                <legend>Custom connection checks</legend>
                <div class="wizard-checkbox-grid">
                  {#each SETUP_STEPS as step (step.id)}
                    <label class="wizard-checkbox-label">
                      <input
                        type="checkbox"
                        checked={machine.customSteps.includes(step.id)}
                        onchange={() => setupWizardStore.toggleCustomStep(step.id)}
                      />
                      <span>{step.title}</span>
                    </label>
                  {/each}
                </div>
              </fieldset>
            {/if}

            <div class="wizard-plan-summary">
              <strong>Selected checks ({computedProfileSteps.length}):</strong>
              {#if computedProfileSteps.length > 0}
                <span>
                  {computedProfileSteps.map((id) => formatStepTitle(id)).join(' -> ')}
                </span>
              {:else}
                <span>Choose at least one profile or custom step to begin.</span>
              {/if}
            </div>
          </section>
        {:else if machine.kind === 'testing_step' && activeStepId && activeStepDescriptor}
          <div class="wizard-stepper" aria-label="Wizard progress">
            {#each machine.steps as stepId, idx (stepId)}
              {@const stepOutcome = machine.outcomes[stepId]}
              <button
                type="button"
                class="wizard-step-pill"
                class:wizard-step-pill--active={idx === machine.activeIndex}
                class:wizard-step-pill--passed={stepOutcome.status === 'passed'}
                class:wizard-step-pill--warned={stepOutcome.status === 'warned'}
                class:wizard-step-pill--failed={stepOutcome.status === 'failed'}
                aria-current={idx === machine.activeIndex ? 'step' : undefined}
                onclick={() => setupWizardStore.goToStep(stepId)}
              >
                {idx + 1}. {SETUP_STEPS.find((s) => s.id === stepId)?.shortLabel ?? stepId}
              </button>
            {/each}
          </div>

          <div
            class="wizard-status"
            class:wizard-status--passed={activeOutcome.status === 'passed'}
            class:wizard-status--warned={activeOutcome.status === 'warned'}
            class:wizard-status--failed={activeOutcome.status === 'failed'}
            role="status"
            aria-live="polite"
            data-testid="wizard-step-status"
          >
            <strong class="wizard-status__badge">{activeOutcome.status.toUpperCase()}</strong>
            <span class="wizard-status__text">{formatOutcomeSummary(activeOutcome)}</span>
            {#if (activeOutcome.status === 'warned' || activeOutcome.status === 'failed') && activeOutcome.remediation}
              <p class="wizard-status__remediation">{activeOutcome.remediation}</p>
            {/if}
          </div>

          <section class="wizard-step-panel" aria-label={activeStepDescriptor.title}>
            <h3 class="wizard-step-heading">{activeStepDescriptor.title}</h3>
            <p class="wizard-step-desc">{activeStepDescriptor.description}</p>

            {#if activeStepId === 'audio'}
              <div class="wizard-form-grid">
                <div class="wizard-field">
                  <label for="wiz-audio-device">Audio Input Device</label>
                  <select
                    id="wiz-audio-device"
                    value={selectedAudioDevice}
                    onchange={(e) => void applyAudioDevice(e.currentTarget.value)}
                  >
                    <option value="system-audio">System Audio (built-in)</option>
                    <option value="default">Host Default Input</option>
                    {#each audioDevices as dev (dev.id)}
                      <option value={dev.id}>{dev.name} ({dev.max_channels} ch)</option>
                    {/each}
                  </select>
                </div>

                <div class="wizard-field">
                  <label for="wiz-audio-threshold">
                    Noise-Gate Threshold ({audioThreshold.toFixed(2)})
                  </label>
                  <input
                    id="wiz-audio-threshold"
                    type="range"
                    min="0"
                    max="1"
                    step="0.01"
                    value={String(audioThreshold)}
                    oninput={(e) => void applyAudioThreshold(Number(e.currentTarget.value))}
                  />
                </div>
              </div>

              <div class="wizard-meter-row" aria-label="Live audio input level">
                <span>RMS: {liveAudioRms.toFixed(3)}</span>
                <span>Peak: {liveAudioPeak.toFixed(3)}</span>
                <span>Engine: {liveAudioDegraded ? 'Degraded' : 'Ready'}</span>
              </div>

              <details class="wizard-drawer" open={isDjProfileSelected || djProfile.recognized}>
                <summary>
                  DJ / Rekordbox Master vs. Cue Isolation ({djProfile.display_name})
                </summary>
                <p class="wizard-hint">{djProfile.notes}</p>
                <div class="wizard-field">
                  <label for="wiz-dj-pair">Active Stereo Channel Pair</label>
                  <select
                    id="wiz-dj-pair"
                    value={selectedChannelPair}
                    onchange={(e) => void applyChannelPair(e.currentTarget.value)}
                  >
                    {#each CHANNEL_PAIR_CHOICES as pair (pair.id)}
                      <option value={pair.id}>{pair.label}</option>
                    {/each}
                  </select>
                </div>
              </details>

              <p class="wizard-hint">
                macOS tip: grant access under System Settings -&gt; Privacy &amp; Security -&gt;
                Microphone or Screen &amp; System Audio Recording (macOS 14.6+ Process Tap).
              </p>

              <div class="wizard-action-row">
                <button
                  type="button"
                  class="wizard-btn wizard-btn--primary"
                  onclick={() => void refreshAudioSetup()}
                >
                  Run Audio Check
                </button>
                <button type="button" class="wizard-btn" onclick={acceptSilentStandby}>
                  Accept Silent Standby
                </button>
              </div>
            {:else if activeStepId === 'output'}
              <div class="wizard-field">
                <label for="wiz-output-display">Target Stage Display</label>
                <select
                  id="wiz-output-display"
                  value={selectedDisplay}
                  onchange={(e) => {
                    selectedDisplay = e.currentTarget.value;
                    settingsStore.update({ graphics: { display: selectedDisplay } });
                  }}
                >
                  <option value={DISPLAY_AUTO}>Automatic (secondary display when connected)</option>
                  {#each monitors as m (m.index)}
                    <option value={displaySettingForMonitor(m.index)}>
                      Display {m.index + 1} · {m.name} ({m.width}x{m.height}){m.is_primary
                        ? ' · primary'
                        : ''}
                    </option>
                  {/each}
                </select>
              </div>

              {#if outputStatus}
                <p class="wizard-readout">
                  Output Window: {outputStatus.open ? 'Open' : 'Closed'} ·
                  {outputStatus.width}x{outputStatus.height}
                  {outputStatus.fullscreen ? ' · Fullscreen' : ''}
                </p>
              {/if}

              <p class="wizard-hint">
                Single-display setups can pass without a projector; use Ctrl-Cmd-F to toggle
                fullscreen stage output.
              </p>

              <div class="wizard-action-row">
                <button
                  type="button"
                  class="wizard-btn wizard-btn--primary"
                  onclick={() => void scanOutputMonitors()}
                >
                  Scan Displays
                </button>
                <button
                  type="button"
                  class="wizard-btn"
                  onclick={() => void handleOpenStageOutput()}
                >
                  Open Stage Output
                </button>
                <button
                  type="button"
                  class="wizard-btn"
                  onclick={() => void handleToggleOutputFullscreen()}
                >
                  Toggle Fullscreen
                </button>
                <button
                  type="button"
                  class="wizard-btn"
                  onclick={() => void handleCloseStageOutput()}
                >
                  Close Output
                </button>
              </div>
            {:else if activeStepId === 'camera_media'}
              <div class="wizard-action-row">
                <button
                  type="button"
                  class="wizard-btn wizard-btn--primary"
                  onclick={() => void scanCameraAndCompositor()}
                >
                  Scan Cameras &amp; Compositor
                </button>
                <button type="button" class="wizard-btn" onclick={() => void toggleWebcamPreview()}>
                  {webcamPreviewActive ? 'Stop Webcam Preview' : 'Test Webcam Preview'}
                </button>
              </div>

              {#if cameras.length > 0}
                <ul class="wizard-list">
                  {#each cameras as cam (cam.device_id)}
                    <li>{cam.display_name} ({cam.kind})</li>
                  {/each}
                </ul>
              {/if}

              {#if compositorCaps}
                <p class="wizard-readout">
                  Compositor: {compositorCaps.ready ? 'Ready' : 'Standby'} · Max
                  {compositorCaps.max_layers} layers · {compositorCaps.blend_modes.length} blend modes
                </p>
              {/if}

              {#if webcamError}
                <p class="wizard-error-text">{webcamError}</p>
              {/if}

              {#if webcamPreviewActive}
                <video
                  class="wizard-webcam-preview"
                  bind:this={webcamPreviewEl}
                  autoplay
                  muted
                  playsinline
                >
                  <track kind="captions" />
                </video>
              {/if}

              <details class="wizard-drawer">
                <summary>External Video Transports (Syphon / Spout / NDI)</summary>
                <ul class="wizard-list">
                  <li>
                    <strong>Syphon (macOS):</strong> Build-Gated / Planned (Syphon.framework is not linked
                    in default builds).
                  </li>
                  <li><strong>Spout (Windows):</strong> Planned.</li>
                  <li><strong>NDI:</strong> Planned.</li>
                </ul>
              </details>

              <p class="wizard-hint">
                macOS tip: grant Camera access in System Settings -&gt; Privacy &amp; Security -&gt;
                Camera.
              </p>
            {:else if activeStepId === 'midi'}
              <div class="wizard-form-grid">
                <div class="wizard-field">
                  <label for="wiz-midi-port">MIDI Input Port</label>
                  <select id="wiz-midi-port" bind:value={selectedMidiPortId}>
                    {#if midiDevices.length === 0}
                      <option value="">No MIDI ports enumerated</option>
                    {:else}
                      {#each midiDevices as dev (dev.id)}
                        <option value={dev.id}>{dev.name} ({dev.kind})</option>
                      {/each}
                    {/if}
                  </select>
                </div>
              </div>

              {#if clockStatus}
                <p class="wizard-readout">
                  MIDI Clock (0xF8): source {clockStatus.active_source} · {clockStatus.bpm.toFixed(
                    1,
                  )} BPM
                </p>
              {/if}

              {#if lastMidiLearnSummary}
                <p class="wizard-readout">{lastMidiLearnSummary}</p>
              {/if}

              <p class="wizard-hint">
                Sync posture: 24 PPQN MIDI Clock (0xF8) active · <strong
                  >Ableton Link: Planned</strong
                >.
              </p>

              <div class="wizard-action-row">
                <button
                  type="button"
                  class="wizard-btn wizard-btn--primary"
                  onclick={() => void scanMidiAndClock()}
                >
                  Scan MIDI &amp; Clock
                </button>
                <button type="button" class="wizard-btn" onclick={() => void toggleMidiLearn()}>
                  {midiLearnActive ? 'Stop MIDI Learn' : 'Listen for MIDI Learn'}
                </button>
              </div>
            {:else if activeStepId === 'osc_show_control'}
              <div class="wizard-form-grid">
                <div class="wizard-field">
                  <label for="wiz-osc-ip">OSC Listen IP</label>
                  <input id="wiz-osc-ip" type="text" bind:value={oscLocalIp} />
                </div>
                <div class="wizard-field">
                  <label for="wiz-osc-port">OSC Listen Port</label>
                  <input
                    id="wiz-osc-port"
                    type="number"
                    min="1024"
                    max="65535"
                    value={String(oscPort)}
                    oninput={(e) => (oscPort = Number(e.currentTarget.value))}
                  />
                </div>
                <div class="wizard-field">
                  <label for="wiz-osc-out-host">OSC Outbound Host</label>
                  <input id="wiz-osc-out-host" type="text" bind:value={oscOutHost} />
                </div>
                <div class="wizard-field">
                  <label for="wiz-osc-out-port">OSC Outbound Port</label>
                  <input
                    id="wiz-osc-out-port"
                    type="number"
                    min="1024"
                    max="65535"
                    value={String(oscOutPort)}
                    oninput={(e) => (oscOutPort = Number(e.currentTarget.value))}
                  />
                </div>
              </div>

              <div class="wizard-field">
                <label for="wiz-osc-cidr">CIDR Source Allowlist (comma-separated)</label>
                <input
                  id="wiz-osc-cidr"
                  type="text"
                  bind:value={oscAllowlistText}
                  placeholder="127.0.0.1/32, 192.168.1.0/24"
                />
              </div>

              {#if oscHealth}
                <p class="wizard-readout">
                  OSC Health: {oscHealth.state} · Bound: {oscHealth.local_addr ?? 'unbound'} · Routes:
                  {oscRoutes.length}
                </p>
              {/if}

              {#if artnetLastBytes !== null}
                <p class="wizard-readout">
                  Art-Net UDP test (127.0.0.1:6454): sent {artnetLastBytes} bytes
                </p>
              {/if}

              {#if footswitchLastState !== null}
                <p class="wizard-readout">Footswitch test: {footswitchLastState}</p>
              {/if}

              <p class="wizard-hint">
                ADR-013 security posture: defaults to loopback (127.0.0.1). Add LAN subnets via CIDR
                notation and allow macOS Local Network access when receiving from external desks.
              </p>

              <div class="wizard-action-row">
                <button
                  type="button"
                  class="wizard-btn wizard-btn--primary"
                  onclick={() => void verifyOscAdapter()}
                >
                  Verify OSC Adapter
                </button>
                <button type="button" class="wizard-btn" onclick={() => void runArtnetTest()}>
                  Send Art-Net Test Frame
                </button>
                <button type="button" class="wizard-btn" onclick={() => void runFootswitchTest()}>
                  Test Footswitch
                </button>
              </div>
            {:else if activeStepId === 'broadcast_rec'}
              <div class="wizard-form-grid">
                <div class="wizard-field">
                  <label for="wiz-broadcast-delay">
                    A/V Lip-Sync Audio Delay ({broadcastDelayMs} ms)
                  </label>
                  <input
                    id="wiz-broadcast-delay"
                    type="range"
                    min="0"
                    max="500"
                    step="5"
                    value={String(broadcastDelayMs)}
                    oninput={(e) => void applyBroadcastDelay(Number(e.currentTarget.value))}
                  />
                </div>
                <div class="wizard-field">
                  <label for="wiz-twitch-ingest">Twitch RTMPS Ingest URL</label>
                  <input id="wiz-twitch-ingest" type="text" bind:value={twitchIngestUrl} />
                </div>
              </div>

              <div class="wizard-field">
                <label for="wiz-twitch-key">
                  Twitch Stream Key (Dry-run only · never saved or logged)
                </label>
                <input
                  id="wiz-twitch-key"
                  type="password"
                  autocomplete="off"
                  bind:value={twitchStreamKey}
                  placeholder="live_..."
                />
              </div>

              {#if mixerStatus}
                <p class="wizard-readout">
                  4-Bus Mixer: {mixerStatus.buses.length} buses @ {mixerStatus.sample_rate_hz} Hz · Capture
                  devices: {streamAudioDevices.length}
                </p>
              {/if}

              {#if streamStatus}
                <p class="wizard-readout">
                  Stream Backend: {streamStatus.state} ({streamStatus.protocol})
                </p>
              {/if}

              <p class="wizard-hint">
                Operator tips: select <strong>Program Mix</strong> in Mix's Twitch Audio selector,
                open the <strong>Twitch Chat Dock</strong> via <strong>CHAT</strong> in Mix or the
                TopBar, and press global <strong>Shift+R</strong> anytime to save a 15s / 30s / 60s Replay
                Buffer clip.
              </p>

              <div class="wizard-action-row">
                <button
                  type="button"
                  class="wizard-btn wizard-btn--primary"
                  onclick={() => void inspectBroadcastMixer()}
                >
                  Inspect Broadcast Mixer
                </button>
                <button
                  type="button"
                  class="wizard-btn"
                  disabled={recordingTestActive}
                  onclick={() => void runThreeSecondRecordingTest()}
                >
                  {recordingTestActive ? 'Recording (3 s)…' : 'Run 3 s Recording Test'}
                </button>
                <button
                  type="button"
                  class="wizard-btn"
                  onclick={() => void runTwitchDryRunCheck()}
                >
                  Validate Stream Config
                </button>
              </div>
            {/if}
          </section>
        {:else if machine.kind === 'complete'}
          <section class="wizard-section" aria-label="Setup summary">
            <p class="wizard-lead">
              Rig configuration saved. Re-test any step below or jump straight into your workspace.
            </p>
            <table class="wizard-summary-table">
              <thead>
                <tr>
                  <th scope="col">Step</th>
                  <th scope="col">Status</th>
                  <th scope="col">Details</th>
                  <th scope="col">Action</th>
                </tr>
              </thead>
              <tbody>
                {#each machine.steps as stepId (stepId)}
                  {@const outcome = machine.outcomes[stepId]}
                  <tr>
                    <td>{formatStepTitle(stepId)}</td>
                    <td>
                      <span class="wizard-badge wizard-badge--{outcome.status}">
                        {outcome.status}
                      </span>
                    </td>
                    <td>{formatOutcomeSummary(outcome)}</td>
                    <td>
                      <button
                        type="button"
                        class="wizard-btn wizard-btn--small"
                        onclick={() => setupWizardStore.goToStep(stepId)}
                      >
                        Re-test
                      </button>
                    </td>
                  </tr>
                {/each}
              </tbody>
            </table>

            <div class="wizard-launchpad">
              <h3 class="wizard-step-heading">Launchpad</h3>
              <div class="wizard-action-row">
                {#each launchpadRoutes as route (route)}
                  <button
                    type="button"
                    class="wizard-btn wizard-btn--primary"
                    onclick={() => launchRoute(route)}
                  >
                    {LAUNCHPAD_LABELS[route].label}
                  </button>
                {/each}
                <button type="button" class="wizard-btn" onclick={() => setupWizardStore.close()}>
                  Done
                </button>
              </div>
              <p class="wizard-hint">
                Diagnostics tip: enable <strong>Dev Mode — Session Diagnostics Logger</strong> in
                <strong>Settings → Diagnostics</strong> to capture runtime events and export a
                secret-redacted <code>.json</code> session bundle.
              </p>
            </div>
          </section>
        {/if}
      </div>

      <footer class="wizard-footer">
        {#if machine.kind === 'selecting_profile'}
          <button type="button" class="wizard-btn" onclick={() => setupWizardStore.close()}>
            Skip for Now
          </button>
          <button
            type="button"
            class="wizard-btn wizard-btn--primary"
            disabled={computedProfileSteps.length === 0}
            onclick={() => setupWizardStore.startTesting()}
          >
            Start Setup ({computedProfileSteps.length})
          </button>
        {:else if machine.kind === 'testing_step'}
          <button type="button" class="wizard-btn" onclick={() => setupWizardStore.prevStep()}>
            Back
          </button>
          <div class="wizard-footer__right">
            <button
              type="button"
              class="wizard-btn"
              onclick={() => setupWizardStore.skipActiveStep()}
            >
              Skip Step
            </button>
            <button
              type="button"
              class="wizard-btn wizard-btn--primary"
              onclick={() => setupWizardStore.nextStep()}
            >
              {machine.activeIndex + 1 < machine.steps.length ? 'Next Step' : 'Finish Setup'}
            </button>
          </div>
        {:else if machine.kind === 'complete'}
          <button
            type="button"
            class="wizard-btn"
            onclick={() => setupWizardStore.backToProfiles()}
          >
            Change Profiles
          </button>
          <button
            type="button"
            class="wizard-btn wizard-btn--primary"
            onclick={() => setupWizardStore.close()}
          >
            Close Wizard
          </button>
        {/if}
      </footer>
    </div>
  </div>
{/if}

<style>
  .wizard-backdrop {
    position: fixed;
    inset: 0;
    z-index: 1020;
    background: rgba(8, 10, 14, 0.78);
    display: grid;
    place-items: center;
    padding: var(--space-lg, 16px);
  }

  .wizard-modal {
    width: min(780px, 100%);
    max-height: min(88vh, 820px);
    display: flex;
    flex-direction: column;
    font-family: var(--font-family-sans, 'Inter', 'Helvetica Neue', Helvetica, Arial, sans-serif);
    font-size: var(--font-size-body-md, 13px);
    background: var(--color-bg-1, #13161d);
    color: var(--color-text-0, #f4f6fa);
    border: 1px solid var(--color-line-2, #2b3140);
    border-radius: var(--radius-lg, 12px);
    box-shadow: 0 24px 64px rgba(0, 0, 0, 0.55);
    overflow: hidden;
  }

  .wizard-modal :where(button, input, select) {
    font-family: inherit;
  }

  .wizard-modal:focus {
    outline: 2px solid var(--color-primary, #7c5cff);
    outline-offset: 2px;
  }

  .wizard-header {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--space-md, 12px);
    padding: var(--space-lg, 16px) var(--space-xl, 20px);
    border-bottom: 1px solid var(--color-line-1, #232836);
    background: var(--color-bg-2, #181c26);
  }

  .wizard-title {
    margin: 0;
    font-size: var(--font-size-display-sm, 1.15rem);
    font-weight: 600;
    color: var(--color-text-0, #f4f6fa);
  }

  .wizard-subtitle {
    margin: 4px 0 0;
    font-size: var(--font-size-body-sm, 0.85rem);
    color: var(--color-text-2, #a5adbe);
  }

  .wizard-header__actions {
    display: flex;
    align-items: center;
    gap: var(--space-sm, 8px);
  }

  .wizard-close-btn {
    width: 32px;
    height: 32px;
    border-radius: var(--radius-sm, 6px);
    border: 1px solid var(--color-line-2, #2b3140);
    background: var(--color-bg-3, #202634);
    color: var(--color-text-0, #f4f6fa);
    font-size: 1.1rem;
    cursor: pointer;
  }

  .wizard-preview-banner {
    margin: 0;
    padding: var(--space-sm, 8px) var(--space-xl, 20px);
    background: var(--color-bg-3, #202634);
    border-bottom: 1px solid var(--color-line-1, #232836);
    font-size: var(--font-size-body-sm, 0.82rem);
    color: var(--color-text-1, #d2d7e3);
  }

  .wizard-body {
    flex: 1;
    overflow-y: auto;
    padding: var(--space-xl, 20px);
    display: flex;
    flex-direction: column;
    gap: var(--space-md, 14px);
  }

  .wizard-lead {
    margin: 0 0 var(--space-md, 12px);
    font-size: var(--font-size-body-sm, 0.88rem);
    color: var(--color-text-1, #d2d7e3);
    line-height: 1.5;
  }

  .wizard-profile-grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: var(--space-md, 12px);
  }

  @media (max-width: 620px) {
    .wizard-profile-grid,
    .wizard-form-grid {
      grid-template-columns: 1fr;
    }
  }

  .wizard-profile-card {
    display: flex;
    flex-direction: column;
    gap: 6px;
    text-align: left;
    padding: var(--space-md, 12px);
    border-radius: var(--radius-md, 8px);
    border: 1px solid var(--color-line-2, #2b3140);
    background: var(--color-bg-2, #181c26);
    color: var(--color-text-0, #f4f6fa);
    cursor: pointer;
  }

  .wizard-profile-card--selected {
    border-color: var(--color-primary, #7c5cff);
    background: color-mix(in oklab, var(--color-primary, #7c5cff) 16%, var(--color-bg-2, #181c26));
  }

  .wizard-profile-card__head {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 8px;
  }

  .wizard-profile-card__label {
    font-weight: 600;
    font-size: var(--font-size-body-md, 0.94rem);
  }

  .wizard-profile-card__time {
    font-family: var(--font-family-mono, monospace);
    font-size: var(--font-size-mono-sm, 0.78rem);
    color: var(--color-text-2, #a5adbe);
  }

  .wizard-profile-card__desc {
    font-size: var(--font-size-body-sm, 0.82rem);
    color: var(--color-text-2, #a5adbe);
    line-height: 1.4;
  }

  .wizard-custom-steps {
    margin: var(--space-md, 12px) 0 0;
    padding: var(--space-md, 12px);
    border: 1px solid var(--color-line-2, #2b3140);
    border-radius: var(--radius-md, 8px);
  }

  .wizard-checkbox-grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 8px;
  }

  .wizard-checkbox-label {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: var(--font-size-body-sm, 0.85rem);
  }

  .wizard-plan-summary {
    margin-top: var(--space-md, 12px);
    padding: var(--space-sm, 10px) var(--space-md, 12px);
    background: var(--color-bg-2, #181c26);
    border-radius: var(--radius-sm, 6px);
    font-size: var(--font-size-body-sm, 0.84rem);
    color: var(--color-text-1, #d2d7e3);
  }

  .wizard-stepper {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }

  .wizard-step-pill {
    padding: 5px 10px;
    border-radius: var(--radius-sm, 6px);
    border: 1px solid var(--color-line-2, #2b3140);
    background: var(--color-bg-2, #181c26);
    color: var(--color-text-1, #d2d7e3);
    font-size: 0.78rem;
    cursor: pointer;
  }

  .wizard-step-pill--active {
    border-color: var(--color-primary, #7c5cff);
    color: var(--color-text-0, #f4f6fa);
    font-weight: 600;
  }

  .wizard-step-pill--passed {
    border-color: #2ea043;
  }

  .wizard-step-pill--warned {
    border-color: #d29922;
  }

  .wizard-step-pill--failed {
    border-color: #f85149;
  }

  .wizard-status {
    padding: var(--space-sm, 10px) var(--space-md, 12px);
    border-radius: var(--radius-sm, 6px);
    border: 1px solid var(--color-line-2, #2b3140);
    background: var(--color-bg-2, #181c26);
    font-size: var(--font-size-body-sm, 0.84rem);
  }

  .wizard-status--passed {
    border-color: #2ea043;
  }

  .wizard-status--warned {
    border-color: #d29922;
  }

  .wizard-status--failed {
    border-color: #f85149;
  }

  .wizard-status__badge {
    margin-right: 8px;
    font-family: var(--font-family-mono, monospace);
    font-size: 0.75rem;
  }

  .wizard-status__remediation {
    margin: 6px 0 0;
    color: var(--color-text-2, #a5adbe);
  }

  .wizard-step-panel {
    display: flex;
    flex-direction: column;
    gap: var(--space-md, 12px);
  }

  .wizard-step-heading {
    margin: 0;
    font-size: var(--font-size-body-lg, 1rem);
    color: var(--color-text-0, #f4f6fa);
  }

  .wizard-step-desc,
  .wizard-hint,
  .wizard-readout {
    margin: 0;
    font-size: var(--font-size-body-sm, 0.84rem);
    color: var(--color-text-2, #a5adbe);
    line-height: 1.45;
  }

  .wizard-readout {
    font-family: var(--font-family-mono, monospace);
    color: var(--color-text-1, #d2d7e3);
  }

  .wizard-error-text {
    margin: 0;
    color: #ff7b72;
    font-size: var(--font-size-body-sm, 0.84rem);
  }

  .wizard-form-grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: var(--space-md, 12px);
  }

  .wizard-field {
    display: flex;
    flex-direction: column;
    gap: 4px;
    font-size: var(--font-size-body-sm, 0.84rem);
  }

  .wizard-field input[type='text'],
  .wizard-field input[type='number'],
  .wizard-field input[type='password'],
  .wizard-field select {
    padding: 7px 10px;
    border-radius: var(--radius-sm, 6px);
    border: 1px solid var(--color-line-2, #2b3140);
    background: var(--color-bg-0, #0d1016);
    color: var(--color-text-0, #f4f6fa);
    font-size: var(--font-size-body-sm, 0.85rem);
  }

  .wizard-meter-row {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-md, 16px);
    padding: 8px 12px;
    border-radius: var(--radius-sm, 6px);
    background: var(--color-bg-0, #0d1016);
    font-family: var(--font-family-mono, monospace);
    font-size: 0.8rem;
  }

  .wizard-drawer {
    padding: 10px 12px;
    border: 1px solid var(--color-line-2, #2b3140);
    border-radius: var(--radius-sm, 6px);
    background: var(--color-bg-2, #181c26);
    font-size: var(--font-size-body-sm, 0.84rem);
  }

  .wizard-drawer summary {
    cursor: pointer;
    font-weight: 600;
    color: var(--color-text-0, #f4f6fa);
  }

  .wizard-list {
    margin: 8px 0 0;
    padding-left: 18px;
    font-size: var(--font-size-body-sm, 0.84rem);
    color: var(--color-text-1, #d2d7e3);
  }

  .wizard-webcam-preview {
    width: 100%;
    max-width: 360px;
    border-radius: var(--radius-sm, 6px);
    border: 1px solid var(--color-line-2, #2b3140);
    background: #000;
  }

  .wizard-action-row {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-sm, 8px);
  }

  .wizard-summary-table {
    width: 100%;
    border-collapse: collapse;
    font-size: var(--font-size-body-sm, 0.84rem);
  }

  .wizard-summary-table th,
  .wizard-summary-table td {
    text-align: left;
    padding: 8px 10px;
    border-bottom: 1px solid var(--color-line-1, #232836);
  }

  .wizard-launchpad {
    margin-top: var(--space-md, 14px);
    display: flex;
    flex-direction: column;
    gap: var(--space-sm, 8px);
  }

  .wizard-badge {
    display: inline-block;
    padding: 2px 8px;
    border-radius: 999px;
    font-family: var(--font-family-mono, monospace);
    font-size: 0.74rem;
    text-transform: uppercase;
    background: var(--color-bg-3, #202634);
    color: var(--color-text-0, #f4f6fa);
    border: 1px solid var(--color-line-2, #2b3140);
  }

  .wizard-badge--passed {
    border-color: #2ea043;
  }

  .wizard-badge--warned {
    border-color: #d29922;
  }

  .wizard-badge--failed {
    border-color: #f85149;
  }

  .wizard-footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-sm, 8px);
    padding: var(--space-md, 14px) var(--space-xl, 20px);
    border-top: 1px solid var(--color-line-1, #232836);
    background: var(--color-bg-2, #181c26);
  }

  .wizard-footer__right {
    display: flex;
    gap: var(--space-sm, 8px);
  }

  .wizard-btn {
    padding: 7px 14px;
    border-radius: var(--radius-sm, 6px);
    border: 1px solid var(--color-line-2, #2b3140);
    background: var(--color-bg-3, #202634);
    color: var(--color-text-0, #f4f6fa);
    font-size: var(--font-size-body-sm, 0.84rem);
    font-weight: 500;
    cursor: pointer;
  }

  .wizard-btn--primary {
    background: var(--color-primary, #7c5cff);
    border-color: var(--color-primary, #7c5cff);
    color: var(--color-on-primary, #ffffff);
  }

  .wizard-btn--small {
    padding: 4px 10px;
    font-size: 0.78rem;
  }

  .wizard-btn:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }

  .wizard-btn:focus-visible,
  .wizard-close-btn:focus-visible,
  .wizard-profile-card:focus-visible,
  .wizard-step-pill:focus-visible {
    outline: 2px solid var(--color-primary, #7c5cff);
    outline-offset: 2px;
  }
</style>
