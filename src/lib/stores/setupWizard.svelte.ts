// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

/**
 * Explicit discriminated state machine for the Connection & Rig Setup Wizard.
 *
 * Zero loose booleans (`isOpen`, `isTesting`, `isDone`): every lifecycle state
 * is represented as a branch of `SetupWizardMachine`, registered in
 * `src/lib/state/diagnostics.ts` for operator/agent inspection.
 */

import { untrack } from 'svelte';

import { registerStateMachine } from '../state/diagnostics';

export type SetupProfileId =
  | 'vj_stage'
  | 'dj_rekordbox'
  | 'broadcast_mix'
  | 'shader_author'
  | 'show_control'
  | 'custom';

export type SetupStepId =
  | 'audio'
  | 'output'
  | 'camera_media'
  | 'midi'
  | 'osc_show_control'
  | 'broadcast_rec';

export type SetupEntrySource = 'welcome' | 'settings' | 'help' | 'first_launch';

export type LaunchpadRoute = 'perform' | 'mix' | 'author' | 'osc';

export type StepOutcome =
  | { readonly status: 'pending' }
  | { readonly status: 'running'; readonly runSeq: number; readonly label: string }
  | { readonly status: 'passed'; readonly summary: string }
  | { readonly status: 'warned'; readonly summary: string; readonly remediation?: string }
  | { readonly status: 'failed'; readonly error: string; readonly remediation?: string }
  | { readonly status: 'skipped'; readonly reason?: string };

export type ResolvedStepOutcome = Exclude<
  StepOutcome,
  | { readonly status: 'pending' }
  | { readonly status: 'running'; readonly runSeq: number; readonly label: string }
>;

export type SetupWizardMachine =
  | {
      readonly kind: 'closed';
      readonly completedBefore: boolean;
      readonly lastCompletedAtIso: string | null;
    }
  | {
      readonly kind: 'selecting_profile';
      readonly selectedProfiles: readonly SetupProfileId[];
      readonly customSteps: readonly SetupStepId[];
      readonly entrySource: SetupEntrySource;
    }
  | {
      readonly kind: 'testing_step';
      readonly selectedProfiles: readonly SetupProfileId[];
      readonly steps: readonly SetupStepId[];
      readonly activeIndex: number;
      readonly outcomes: Readonly<Record<SetupStepId, StepOutcome>>;
    }
  | {
      readonly kind: 'complete';
      readonly selectedProfiles: readonly SetupProfileId[];
      readonly steps: readonly SetupStepId[];
      readonly outcomes: Readonly<Record<SetupStepId, StepOutcome>>;
      readonly completedAtIso: string;
    };

export interface SetupProfileDescriptor {
  readonly id: SetupProfileId;
  readonly label: string;
  readonly description: string;
  readonly steps: readonly SetupStepId[];
  readonly targetTime: string;
  readonly launchpadRoute: LaunchpadRoute;
}

export interface SetupStepDescriptor {
  readonly id: SetupStepId;
  readonly title: string;
  readonly shortLabel: string;
  readonly description: string;
}

export interface PersistedSetupWizardState {
  readonly version: 1;
  readonly completedAtIso: string;
  readonly profiles: readonly SetupProfileId[];
}

export const SETUP_WIZARD_STORAGE_KEY = 'chromaticity.setupWizard.v1';

export const CANONICAL_STEP_ORDER: readonly SetupStepId[] = [
  'audio',
  'output',
  'camera_media',
  'midi',
  'osc_show_control',
  'broadcast_rec',
];

export const SETUP_PROFILES: readonly SetupProfileDescriptor[] = [
  {
    id: 'vj_stage',
    label: 'VJ Stage Rig',
    description: 'FOH/line-in audio reactivity, secondary projector output, and hardware MIDI.',
    steps: ['audio', 'output', 'midi'],
    targetTime: '~45 s',
    launchpadRoute: 'perform',
  },
  {
    id: 'dj_rekordbox',
    label: 'DJ / Rekordbox Set',
    description: 'System audio or Pioneer/AlphaTheta Master vs. Cue isolation and stage output.',
    steps: ['audio', 'output'],
    targetTime: '~30 s',
    launchpadRoute: 'perform',
  },
  {
    id: 'broadcast_mix',
    label: 'Twitch / Broadcast Mix',
    description:
      'Audio input, webcam/compositor layers, 4-bus mixer, fMP4 recorder, RTMPS, Twitch Chat Dock, and global Shift+R Replay Buffer.',
    steps: ['audio', 'camera_media', 'broadcast_rec'],
    targetTime: '~60 s',
    launchpadRoute: 'mix',
  },
  {
    id: 'shader_author',
    label: 'Shader Authoring',
    description: 'Audio reactivity check and optional secondary preview monitor.',
    steps: ['audio', 'output'],
    targetTime: '~25 s',
    launchpadRoute: 'author',
  },
  {
    id: 'show_control',
    label: 'OSC / DMX Show Control',
    description: '24 PPQN MIDI Clock (0xF8), CIDR-hardened OSC, Art-Net 4 UDP, and footswitches.',
    steps: ['midi', 'osc_show_control'],
    targetTime: '~45 s',
    launchpadRoute: 'osc',
  },
  {
    id: 'custom',
    label: 'Custom Connections',
    description: 'Pick any subset of hardware and protocol checks to run.',
    steps: [],
    targetTime: 'Variable',
    launchpadRoute: 'perform',
  },
];

export const SETUP_STEPS: readonly SetupStepDescriptor[] = [
  {
    id: 'audio',
    title: 'Audio Input & Level',
    shortLabel: 'Audio',
    description: 'Select audio input, configure DJ Master/Cue isolation, and verify FFT levels.',
  },
  {
    id: 'output',
    title: 'Stage Output & Display',
    shortLabel: 'Output',
    description: 'Assign a secondary projector or LED wall and verify fullscreen stage output.',
  },
  {
    id: 'camera_media',
    title: 'Camera, Screen & Media',
    shortLabel: 'Camera',
    description: 'Verify camera enumeration, compositor readiness, and optional webcam preview.',
  },
  {
    id: 'midi',
    title: 'MIDI & Clock',
    shortLabel: 'MIDI',
    description: 'Detect MIDI ports, test live MIDI Learn, and inspect 24 PPQN (0xF8) clock sync.',
  },
  {
    id: 'osc_show_control',
    title: 'OSC & Show Control',
    shortLabel: 'OSC / DMX',
    description: 'Verify OSC bind health, CIDR allowlist, Art-Net UDP output, and footswitch cues.',
  },
  {
    id: 'broadcast_rec',
    title: 'Recording & Broadcast',
    shortLabel: 'Broadcast',
    description: 'Check 4-bus mixer, A/V lip-sync delay, 3 s fMP4 recording, and RTMPS config.',
  },
];

const VALID_PROFILE_IDS = new Set<string>(SETUP_PROFILES.map((p) => p.id));

function isSetupProfileId(value: unknown): value is SetupProfileId {
  return typeof value === 'string' && VALID_PROFILE_IDS.has(value);
}

/**
 * Compute the canonical ordered union of setup steps for the selected profiles
 * and optional custom step picks.
 */
export function computeOrderedSteps(
  selectedProfiles: readonly SetupProfileId[],
  customSteps: readonly SetupStepId[] = [],
): readonly SetupStepId[] {
  const included: SetupStepId[] = [];
  for (const profileId of selectedProfiles) {
    if (profileId === 'custom') {
      for (const stepId of customSteps) {
        if (!included.includes(stepId)) included.push(stepId);
      }
      continue;
    }
    const descriptor = SETUP_PROFILES.find((p) => p.id === profileId);
    if (descriptor) {
      for (const stepId of descriptor.steps) {
        if (!included.includes(stepId)) included.push(stepId);
      }
    }
  }
  return CANONICAL_STEP_ORDER.filter((stepId) => included.includes(stepId));
}

/**
 * Derive tailored launchpad routes (deduplicated, ordered) from selected profiles.
 */
export function computeLaunchpadRoutes(
  selectedProfiles: readonly SetupProfileId[],
): readonly LaunchpadRoute[] {
  const routes: LaunchpadRoute[] = [];
  for (const profileId of selectedProfiles) {
    const descriptor = SETUP_PROFILES.find((p) => p.id === profileId);
    if (descriptor && !routes.includes(descriptor.launchpadRoute)) {
      routes.push(descriptor.launchpadRoute);
    }
  }
  if (routes.length === 0) {
    return ['perform'];
  }
  return routes;
}

function createInitialOutcomes(): Readonly<Record<SetupStepId, StepOutcome>> {
  return {
    audio: { status: 'pending' },
    output: { status: 'pending' },
    camera_media: { status: 'pending' },
    midi: { status: 'pending' },
    osc_show_control: { status: 'pending' },
    broadcast_rec: { status: 'pending' },
  };
}

export function readPersistedSetupState(): PersistedSetupWizardState | null {
  try {
    if (typeof window === 'undefined' || typeof window.localStorage === 'undefined') {
      return null;
    }
    const raw = window.localStorage.getItem(SETUP_WIZARD_STORAGE_KEY);
    if (!raw) return null;
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== 'object') return null;
    const candidate = parsed as Record<string, unknown>;
    if (candidate.version !== 1) return null;
    if (typeof candidate.completedAtIso !== 'string' || !candidate.completedAtIso) return null;
    if (!Array.isArray(candidate.profiles)) return null;
    const profiles = candidate.profiles.filter(isSetupProfileId);
    return {
      version: 1,
      completedAtIso: candidate.completedAtIso,
      profiles,
    };
  } catch {
    return null;
  }
}

export function writePersistedSetupState(state: PersistedSetupWizardState): void {
  try {
    if (typeof window === 'undefined' || typeof window.localStorage === 'undefined') {
      return;
    }
    window.localStorage.setItem(SETUP_WIZARD_STORAGE_KEY, JSON.stringify(state));
  } catch {
    // Private browsing, quota exceeded, or SSR/test environment without storage.
  }
}

function initialClosedMachine(): SetupWizardMachine {
  const persisted = readPersistedSetupState();
  return {
    kind: 'closed',
    completedBefore: persisted !== null,
    lastCompletedAtIso: persisted?.completedAtIso ?? null,
  };
}

export type TeardownHook = () => void | Promise<void>;

class SetupWizardStore {
  machine = $state<SetupWizardMachine>(initialClosedMachine());

  #runSeq = 0;
  #teardownHooks = new Set<TeardownHook>();

  get isOpen(): boolean {
    return this.machine.kind !== 'closed';
  }

  get activeStep(): SetupStepId | null {
    return this.machine.kind === 'testing_step'
      ? (this.machine.steps[this.machine.activeIndex] ?? null)
      : null;
  }

  get completedBefore(): boolean {
    if (this.machine.kind === 'closed') {
      return this.machine.completedBefore;
    }
    if (this.machine.kind === 'complete') {
      return true;
    }
    return readPersistedSetupState() !== null;
  }

  get currentRunSeq(): number {
    return this.#runSeq;
  }

  /**
   * Register a deterministic hardware teardown hook (e.g., stopping MediaStream
   * tracks, calling `stopMidiLearn()`, or stopping an active test recording).
   * Returns an unregister callback.
   */
  registerTeardown(hook: TeardownHook): () => void {
    this.#teardownHooks.add(hook);
    return () => {
      this.#teardownHooks.delete(hook);
    };
  }

  #runTeardowns(): void {
    for (const hook of this.#teardownHooks) {
      try {
        const result = hook();
        if (result && typeof (result as Promise<void>).catch === 'function') {
          void (result as Promise<void>).catch(() => {});
        }
      } catch {
        // Teardown hooks are best-effort and must never block transitions.
      }
    }
  }

  open(entrySource: SetupEntrySource = 'welcome'): void {
    const persisted = readPersistedSetupState();
    const defaultProfiles: readonly SetupProfileId[] =
      persisted && persisted.profiles.length > 0 ? persisted.profiles : ['vj_stage'];
    this.#runSeq += 1;
    this.machine = {
      kind: 'selecting_profile',
      selectedProfiles: [...defaultProfiles],
      customSteps: [],
      entrySource,
    };
  }

  close(): void {
    this.#runTeardowns();
    this.#runSeq += 1;
    const persisted = readPersistedSetupState();
    const cur = untrack(() => this.machine);
    const completedAtIso =
      cur.kind === 'complete'
        ? cur.completedAtIso
        : cur.kind === 'closed'
          ? cur.lastCompletedAtIso
          : (persisted?.completedAtIso ?? null);
    this.machine = {
      kind: 'closed',
      completedBefore: completedAtIso !== null,
      lastCompletedAtIso: completedAtIso,
    };
  }

  toggleProfile(profileId: SetupProfileId): void {
    const cur = untrack(() => this.machine);
    if (cur.kind !== 'selecting_profile') return;
    const exists = cur.selectedProfiles.includes(profileId);
    const nextProfiles = exists
      ? cur.selectedProfiles.filter((id) => id !== profileId)
      : [...cur.selectedProfiles, profileId];
    this.machine = {
      ...cur,
      selectedProfiles: nextProfiles,
    };
  }

  toggleCustomStep(stepId: SetupStepId): void {
    const cur = untrack(() => this.machine);
    if (cur.kind !== 'selecting_profile') return;
    const exists = cur.customSteps.includes(stepId);
    const nextCustomSteps = exists
      ? cur.customSteps.filter((id) => id !== stepId)
      : CANONICAL_STEP_ORDER.filter((id) => id === stepId || cur.customSteps.includes(id));
    const nextProfiles: readonly SetupProfileId[] =
      !exists && !cur.selectedProfiles.includes('custom')
        ? [...cur.selectedProfiles, 'custom']
        : cur.selectedProfiles;
    this.machine = {
      ...cur,
      selectedProfiles: nextProfiles,
      customSteps: nextCustomSteps,
    };
  }

  startTesting(): void {
    const cur = untrack(() => this.machine);
    if (cur.kind !== 'selecting_profile') return;
    const steps = computeOrderedSteps(cur.selectedProfiles, cur.customSteps);
    if (steps.length === 0) return;
    this.#runSeq += 1;
    this.machine = {
      kind: 'testing_step',
      selectedProfiles: [...cur.selectedProfiles],
      steps,
      activeIndex: 0,
      outcomes: createInitialOutcomes(),
    };
  }

  backToProfiles(): void {
    const cur = untrack(() => this.machine);
    if (cur.kind !== 'testing_step' && cur.kind !== 'complete') return;
    this.#runTeardowns();
    this.#runSeq += 1;
    this.machine = {
      kind: 'selecting_profile',
      selectedProfiles: [...cur.selectedProfiles],
      customSteps: cur.selectedProfiles.includes('custom') ? [...cur.steps] : [],
      entrySource: 'welcome',
    };
  }

  beginStepTest(stepId: SetupStepId, label: string): number {
    const cur = untrack(() => this.machine);
    if (cur.kind !== 'testing_step') return -1;
    if (!cur.steps.includes(stepId)) return -1;
    this.#runSeq += 1;
    const runSeq = this.#runSeq;
    this.machine = {
      ...cur,
      outcomes: {
        ...cur.outcomes,
        [stepId]: { status: 'running', runSeq, label },
      },
    };
    return runSeq;
  }

  resolveStepOutcome(stepId: SetupStepId, runSeq: number, outcome: ResolvedStepOutcome): boolean {
    const cur = untrack(() => this.machine);
    if (cur.kind !== 'testing_step') return false;
    if (runSeq !== this.#runSeq) return false;
    const existing = cur.outcomes[stepId];
    if (existing.status !== 'running' || existing.runSeq !== runSeq) return false;
    this.machine = {
      ...cur,
      outcomes: {
        ...cur.outcomes,
        [stepId]: outcome,
      },
    };
    return true;
  }

  setStepOutcomeDirect(stepId: SetupStepId, outcome: ResolvedStepOutcome): void {
    const cur = untrack(() => this.machine);
    if (cur.kind !== 'testing_step') return;
    this.#runSeq += 1;
    this.machine = {
      ...cur,
      outcomes: {
        ...cur.outcomes,
        [stepId]: outcome,
      },
    };
  }

  skipActiveStep(reason = 'Skipped by operator'): void {
    const cur = untrack(() => this.machine);
    if (cur.kind !== 'testing_step') return;
    const stepId = cur.steps[cur.activeIndex];
    if (!stepId) return;
    this.#runTeardowns();
    this.#runSeq += 1;
    const nextOutcomes: Readonly<Record<SetupStepId, StepOutcome>> = {
      ...cur.outcomes,
      [stepId]: { status: 'skipped', reason },
    };
    if (cur.activeIndex + 1 < cur.steps.length) {
      this.machine = {
        ...cur,
        activeIndex: cur.activeIndex + 1,
        outcomes: nextOutcomes,
      };
    } else {
      this.#completeWith(cur.selectedProfiles, cur.steps, nextOutcomes);
    }
  }

  nextStep(): void {
    const cur = untrack(() => this.machine);
    if (cur.kind !== 'testing_step') return;
    this.#runTeardowns();
    this.#runSeq += 1;
    if (cur.activeIndex + 1 < cur.steps.length) {
      this.machine = {
        ...cur,
        activeIndex: cur.activeIndex + 1,
      };
    } else {
      this.#completeWith(cur.selectedProfiles, cur.steps, cur.outcomes);
    }
  }

  prevStep(): void {
    const cur = untrack(() => this.machine);
    if (cur.kind !== 'testing_step') return;
    this.#runTeardowns();
    this.#runSeq += 1;
    if (cur.activeIndex > 0) {
      this.machine = {
        ...cur,
        activeIndex: cur.activeIndex - 1,
      };
    } else {
      this.backToProfiles();
    }
  }

  goToStep(stepId: SetupStepId): void {
    const cur = untrack(() => this.machine);
    if (cur.kind !== 'testing_step' && cur.kind !== 'complete') return;
    const idx = cur.steps.indexOf(stepId);
    if (idx < 0) return;
    this.#runTeardowns();
    this.#runSeq += 1;
    this.machine = {
      kind: 'testing_step',
      selectedProfiles: cur.selectedProfiles,
      steps: cur.steps,
      activeIndex: idx,
      outcomes: cur.outcomes,
    };
  }

  finish(): void {
    const cur = untrack(() => this.machine);
    if (cur.kind !== 'testing_step') return;
    this.#runTeardowns();
    this.#runSeq += 1;
    this.#completeWith(cur.selectedProfiles, cur.steps, cur.outcomes);
  }

  #completeWith(
    selectedProfiles: readonly SetupProfileId[],
    steps: readonly SetupStepId[],
    outcomes: Readonly<Record<SetupStepId, StepOutcome>>,
  ): void {
    const resolvedOutcomes: Record<SetupStepId, StepOutcome> = { ...outcomes };
    for (const stepId of steps) {
      const outcome = resolvedOutcomes[stepId];
      if (outcome.status === 'pending' || outcome.status === 'running') {
        resolvedOutcomes[stepId] = { status: 'skipped', reason: 'Skipped on finish' };
      }
    }
    const completedAtIso = new Date().toISOString();
    writePersistedSetupState({
      version: 1,
      completedAtIso,
      profiles: [...selectedProfiles],
    });
    this.machine = {
      kind: 'complete',
      selectedProfiles: [...selectedProfiles],
      steps: [...steps],
      outcomes: resolvedOutcomes,
      completedAtIso,
    };
  }

  resetForTest(): void {
    this.#teardownHooks.clear();
    this.#runSeq = 0;
    this.machine = initialClosedMachine();
  }
}

export const setupWizardStore = new SetupWizardStore();

registerStateMachine('setupWizard', () => {
  const m = setupWizardStore.machine;
  return {
    kind: m.kind,
    activeStep: m.kind === 'testing_step' ? (m.steps[m.activeIndex] ?? null) : null,
    stepCount: m.kind === 'testing_step' || m.kind === 'complete' ? m.steps.length : 0,
    completedBefore: setupWizardStore.completedBefore,
  };
});
