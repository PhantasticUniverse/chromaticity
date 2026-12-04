// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

import { beforeEach, describe, expect, it, vi } from 'vitest';

import {
  computeLaunchpadRoutes,
  computeOrderedSteps,
  readPersistedSetupState,
  SETUP_WIZARD_STORAGE_KEY,
  setupWizardStore,
} from './setupWizard.svelte';
import { inspectAllStateMachines } from '../state/diagnostics';

describe('setupWizardStore', () => {
  beforeEach(() => {
    window.localStorage.removeItem(SETUP_WIZARD_STORAGE_KEY);
    setupWizardStore.resetForTest();
  });

  it('starts closed and registers in the diagnostics state-machine registry', () => {
    expect(setupWizardStore.machine.kind).toBe('closed');
    expect(setupWizardStore.isOpen).toBe(false);
    expect(setupWizardStore.completedBefore).toBe(false);

    const snapshot = inspectAllStateMachines();
    expect(snapshot['setupWizard']).toEqual({
      kind: 'closed',
      activeStep: null,
      stepCount: 0,
      completedBefore: false,
    });
  });

  it('computes canonical ordered union of steps across all 6 profiles', () => {
    expect(computeOrderedSteps(['vj_stage'])).toEqual(['audio', 'output', 'midi']);
    expect(computeOrderedSteps(['dj_rekordbox'])).toEqual(['audio', 'output']);
    expect(computeOrderedSteps(['broadcast_mix'])).toEqual([
      'audio',
      'camera_media',
      'broadcast_rec',
    ]);
    expect(computeOrderedSteps(['shader_author'])).toEqual(['audio', 'output']);
    expect(computeOrderedSteps(['show_control'])).toEqual(['midi', 'osc_show_control']);
    expect(computeOrderedSteps(['custom'], ['broadcast_rec', 'audio'])).toEqual([
      'audio',
      'broadcast_rec',
    ]);

    // Multi-profile union preserves canonical ordering without duplicates.
    expect(computeOrderedSteps(['show_control', 'broadcast_mix', 'vj_stage'])).toEqual([
      'audio',
      'output',
      'camera_media',
      'midi',
      'osc_show_control',
      'broadcast_rec',
    ]);
  });

  it('derives deduplicated launchpad routes from selected profiles', () => {
    expect(computeLaunchpadRoutes(['broadcast_mix', 'show_control'])).toEqual(['mix', 'osc']);
    expect(computeLaunchpadRoutes(['vj_stage', 'dj_rekordbox'])).toEqual(['perform']);
    expect(computeLaunchpadRoutes([])).toEqual(['perform']);
  });

  it('transitions closed -> selecting_profile -> testing_step -> complete and persists to localStorage', () => {
    setupWizardStore.open('welcome');
    expect(setupWizardStore.machine.kind).toBe('selecting_profile');
    expect(setupWizardStore.isOpen).toBe(true);

    setupWizardStore.toggleProfile('vj_stage'); // deselect default
    setupWizardStore.toggleProfile('dj_rekordbox');
    setupWizardStore.startTesting();

    expect(setupWizardStore.machine.kind).toBe('testing_step');
    if (setupWizardStore.machine.kind === 'testing_step') {
      expect(setupWizardStore.machine.steps).toEqual(['audio', 'output']);
      expect(setupWizardStore.machine.activeIndex).toBe(0);
    }

    const seq = setupWizardStore.beginStepTest('audio', 'Checking audio');
    expect(seq).toBeGreaterThan(0);
    expect(
      setupWizardStore.resolveStepOutcome('audio', seq, {
        status: 'passed',
        summary: 'Live input detected',
      }),
    ).toBe(true);

    setupWizardStore.nextStep();
    expect(setupWizardStore.activeStep).toBe('output');

    setupWizardStore.skipActiveStep('Single display');
    expect(setupWizardStore.machine.kind).toBe('complete');

    const persisted = readPersistedSetupState();
    expect(persisted).not.toBeNull();
    expect(persisted?.version).toBe(1);
    expect(persisted?.profiles).toEqual(['dj_rekordbox']);

    setupWizardStore.close();
    expect(setupWizardStore.machine.kind).toBe('closed');
    if (setupWizardStore.machine.kind === 'closed') {
      expect(setupWizardStore.machine.completedBefore).toBe(true);
      expect(setupWizardStore.machine.lastCompletedAtIso).toBeTruthy();
    }
  });

  it('ignores stale async replies via monotonic runSeq on re-run, skip, and close', () => {
    setupWizardStore.open('settings');
    setupWizardStore.startTesting();

    const seq1 = setupWizardStore.beginStepTest('audio', 'Run 1');
    const seq2 = setupWizardStore.beginStepTest('audio', 'Run 2');
    expect(seq2).toBeGreaterThan(seq1);

    // Stale reply for seq1 must be ignored.
    expect(
      setupWizardStore.resolveStepOutcome('audio', seq1, {
        status: 'failed',
        error: 'Stale timeout',
      }),
    ).toBe(false);

    // Fresh reply for seq2 is accepted.
    expect(
      setupWizardStore.resolveStepOutcome('audio', seq2, {
        status: 'passed',
        summary: 'Fresh pass',
      }),
    ).toBe(true);

    // Advance and start a test, then skip before it resolves.
    setupWizardStore.nextStep();
    const seq3 = setupWizardStore.beginStepTest('output', 'Checking monitor');
    setupWizardStore.skipActiveStep('Skipped');
    expect(
      setupWizardStore.resolveStepOutcome('output', seq3, {
        status: 'passed',
        summary: 'Late output reply',
      }),
    ).toBe(false);

    // Start a test on midi, then close before it resolves.
    const seq4 = setupWizardStore.beginStepTest('midi', 'Scanning MIDI');
    setupWizardStore.close();
    expect(
      setupWizardStore.resolveStepOutcome('midi', seq4, {
        status: 'passed',
        summary: 'Late midi reply',
      }),
    ).toBe(false);
  });

  it('invokes registered teardown hooks on step transitions, goToStep, and close', () => {
    const teardown = vi.fn();
    const unregister = setupWizardStore.registerTeardown(teardown);

    setupWizardStore.open('help');
    setupWizardStore.startTesting();

    setupWizardStore.nextStep();
    expect(teardown).toHaveBeenCalledTimes(1);

    setupWizardStore.prevStep();
    expect(teardown).toHaveBeenCalledTimes(2);

    setupWizardStore.finish();
    expect(teardown).toHaveBeenCalledTimes(3);
    expect(setupWizardStore.machine.kind).toBe('complete');

    // Re-test from summary table via goToStep
    setupWizardStore.goToStep('audio');
    expect(teardown).toHaveBeenCalledTimes(4);
    expect(setupWizardStore.machine.kind).toBe('testing_step');
    expect(setupWizardStore.activeStep).toBe('audio');

    setupWizardStore.close();
    expect(teardown).toHaveBeenCalledTimes(5);

    unregister();
    setupWizardStore.open('welcome');
    setupWizardStore.close();
    expect(teardown).toHaveBeenCalledTimes(5);
  });

  it('supports custom step selection and ignores startTesting when 0 steps selected', () => {
    setupWizardStore.open('welcome');
    setupWizardStore.toggleProfile('vj_stage'); // deselect
    setupWizardStore.startTesting();
    expect(setupWizardStore.machine.kind).toBe('selecting_profile');

    setupWizardStore.toggleCustomStep('osc_show_control');
    setupWizardStore.startTesting();
    expect(setupWizardStore.machine.kind).toBe('testing_step');
    if (setupWizardStore.machine.kind === 'testing_step') {
      expect(setupWizardStore.machine.steps).toEqual(['osc_show_control']);
    }
  });
});
