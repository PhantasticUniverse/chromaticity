// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity
//
// Meter widget tests — OBS-style continuous horizontal dBFS bar built on
// `src/lib/audio/metering.ts`: `levelDb` maps to a clipped gradient fill
// via `dbToFraction`, a 2 px peak-hold hairline tracks `peakDb`, `silent`
// renders the neutral no-signal state, and clicking the peak pill calls
// `onResetPeak`.
//
// `afterEach(cleanup)` per `feedback_vitest_svelte_cleanup_required.md`.

import '@testing-library/jest-dom/vitest';
import { cleanup, fireEvent, render } from '@testing-library/svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

import Meter from './Meter.svelte';
import { dbToFraction, formatDb } from '../audio/metering';

describe('Meter widget (dBFS)', () => {
  afterEach(() => {
    cleanup();
  });

  it('scales the continuous fill width to the logarithmic dB level', () => {
    const { container } = render(Meter, { props: { levelDb: -30 } });
    const meter = container.querySelector('.meter');
    const expectedPct = Math.round(dbToFraction(-30) * 1000) / 10;
    expect(Number(meter?.getAttribute('data-level-pct'))).toBe(expectedPct);
    expect(container.querySelector('.meter__fill')?.classList.contains('green')).toBe(true);
  });

  it('reports the active dB zone (green / amber / red) on fill and peak hairline', () => {
    const { container, rerender } = render(Meter, { props: { levelDb: -18, peakDb: -6 } });
    expect(container.querySelector('.meter__fill')?.classList.contains('green')).toBe(true);
    expect(container.querySelector('.meter__peak')?.classList.contains('amber')).toBe(true);

    void rerender({ levelDb: -0.5, peakDb: 0 });
    expect(container.querySelector('.meter__fill')?.classList.contains('red')).toBe(true);
    expect(container.querySelector('.meter__peak')?.classList.contains('red')).toBe(true);
  });

  it('positions the peak-hold hairline at the held dB position above the fill', () => {
    const { container } = render(Meter, { props: { levelDb: -42, peakDb: -12 } });
    const meter = container.querySelector('.meter');
    const expectedPeak = Math.round(dbToFraction(-12) * 1000) / 10;
    expect(Number(meter?.getAttribute('data-peak-pct'))).toBe(expectedPeak);
    expect(container.querySelector('.meter__peak')).not.toBeNull();
  });

  it('tracks the level with the peak hairline when peakDb is omitted', () => {
    const { container } = render(Meter, { props: { levelDb: -30 } });
    const meter = container.querySelector('.meter');
    const expectedPct = Math.round(dbToFraction(-30) * 1000) / 10;
    expect(Number(meter?.getAttribute('data-peak-pct'))).toBe(expectedPct);
  });

  it('renders the no-signal state when silent', () => {
    const { container } = render(Meter, { props: { levelDb: -80, silent: true } });
    expect(container.querySelector('.meter')?.classList.contains('silent')).toBe(true);
    expect(Number(container.querySelector('.meter')?.getAttribute('data-level-pct'))).toBe(0);
    expect(container.querySelector('.meter__peak')).toBeNull();
    expect(container.querySelector('.meter__no-signal')?.textContent?.trim()).toBe('no signal');
    expect(container.querySelector('.meter')?.getAttribute('aria-label')).toBe('Level — no signal');
  });

  it('announces the no-signal state via aria even when a custom ariaLabel is set', () => {
    const { container } = render(Meter, {
      props: { levelDb: -80, silent: true, ariaLabel: 'Audio input monitor' },
    });
    expect(container.querySelector('.meter')?.getAttribute('aria-label')).toBe(
      'Audio input monitor — no signal',
    );
  });

  it('shows the numeric dB readout and peak pill when requested', () => {
    const { container } = render(Meter, {
      props: { levelDb: -12.3, peakDb: -6, showReadout: true },
    });
    expect(container.querySelector('.meter__readout')).not.toBeNull();
    expect(container.querySelector('.meter__db')?.textContent?.trim()).toBe(formatDb(-12.3));
    expect(container.querySelector('.meter__held')?.textContent?.trim()).toContain(formatDb(-6));
  });

  it('invokes onResetPeak when the peak-hold pill is clicked', async () => {
    const onResetPeak = vi.fn();
    const { container } = render(Meter, {
      props: { levelDb: -6, peakDb: -3, showReadout: true, onResetPeak },
    });
    const reset = container.querySelector('.meter__reset') as HTMLButtonElement | null;
    expect(reset).not.toBeNull();
    if (reset) await fireEvent.click(reset);
    expect(onResetPeak).toHaveBeenCalledOnce();
  });

  it('defaults the ARIA label to the dBFS level', () => {
    const { container } = render(Meter, { props: { levelDb: -12.3 } });
    expect(container.querySelector('.meter')?.getAttribute('aria-label')).toBe(
      `Level ${formatDb(-12.3)} dBFS`,
    );
  });

  it('honours an explicit ariaLabel prop', () => {
    const { container } = render(Meter, {
      props: { levelDb: -12, ariaLabel: 'Audio input monitor' },
    });
    expect(container.querySelector('.meter')?.getAttribute('aria-label')).toBe(
      'Audio input monitor',
    );
  });
});
