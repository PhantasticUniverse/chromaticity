<!--
SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
SPDX-FileCopyrightText: 2026 Chromaticity
-->

<script lang="ts">
  // OBS-style continuous broadcast horizontal dBFS level meter built on
  // the shared logarithmic dBFS scale (`src/lib/audio/metering.ts`):
  // - Continuous recessed 8 px track with zone-calibrated gradient fill
  //   (nominal green -> caution amber -> hot red, clipped to the live
  //   level so colors always correspond to true dBFS thresholds).
  // - Crisp 2 px vertical peak-hold hairline tracking the recent maximum.
  // - Subtle EBU -18 dBFS alignment notch and compact dB scale ticks.
  // - Clean tabular readout with click-to-reset peak pill when enabled.
  //
  // Inputs are dBFS values already smoothed by the shared metering
  // ballistics in the CALLER. `silent` renders the neutral no-signal state.

  import {
    dbToFraction,
    formatDb,
    METER_FLOOR_DB,
    REFERENCE_TICK_DB,
    zoneForDb,
    type MeterZone,
  } from '../audio/metering';

  let {
    levelDb = METER_FLOOR_DB,
    peakDb,
    silent = false,
    ariaLabel,
    showReadout = false,
    onResetPeak,
  }: {
    /** Current smoothed level in dBFS (already ballistics-shaped by the caller). */
    levelDb?: number;
    /** Held peak marker in dBFS. Omitted => tracks the level. */
    peakDb?: number;
    /** Retained for caller API compatibility; continuous bar renders full-resolution width. */
    bars?: number;
    /** Render the no-signal state. */
    silent?: boolean;
    ariaLabel?: string;
    /** Show the numeric current/held dB readout beside the bar. */
    showReadout?: boolean;
    /** When provided, clicking the peak pill clears the held peak. */
    onResetPeak?: () => void;
  } = $props();

  const SCALE_TICKS_DB = [-48, -36, -18, -6, 0] as const;

  const heldDb = $derived(typeof peakDb === 'number' ? Math.max(peakDb, levelDb) : levelDb);
  const levelFrac = $derived(silent ? 0 : dbToFraction(levelDb));
  const peakFrac = $derived(silent ? 0 : Math.max(levelFrac, dbToFraction(heldDb)));
  const levelPct = $derived(Math.round(levelFrac * 1000) / 10);
  const peakPct = $derived(Math.round(peakFrac * 1000) / 10);
  const refPct = $derived(Math.round(dbToFraction(REFERENCE_TICK_DB) * 1000) / 10);

  // Exact gradient zone stops derived from the shared dB scale so fill
  // color transitions line up with `zoneForDb` (-9 dBFS amber, -1 dBFS red).
  const amberStopPct = Math.round(dbToFraction(-9) * 1000) / 10;
  const redStopPct = Math.round(dbToFraction(-1) * 1000) / 10;

  const levelZone = $derived<MeterZone>(zoneForDb(levelDb));
  const peakZone = $derived<MeterZone>(zoneForDb(heldDb));

  // Always surface the no-signal state to assistive tech, even when a
  // caller passes an explicit ariaLabel.
  const label = $derived(
    silent
      ? `${ariaLabel ?? 'Level'} — no signal`
      : (ariaLabel ?? `Level ${formatDb(levelDb)} dBFS`),
  );
</script>

<div class="meter-row">
  <div class="meter-wrap">
    <div
      class="meter"
      class:silent
      role="img"
      aria-label={label}
      data-level-pct={levelPct}
      data-peak-pct={peakPct}
      data-zone={levelZone}
    >
      <div class="meter__track">
        <div
          class="meter__fill"
          class:green={levelZone === 'green'}
          class:amber={levelZone === 'amber'}
          class:red={levelZone === 'red'}
          style:clip-path={`inset(0 ${Math.max(0, 100 - levelPct)}% 0 0)`}
          style:background={`linear-gradient(90deg, var(--color-ok, var(--color-primary)) 0%, var(--color-ok, var(--color-primary)) ${amberStopPct}%, var(--color-warning) ${amberStopPct}%, var(--color-warning) ${redStopPct}%, var(--color-danger) ${redStopPct}%, var(--color-danger) 100%)`}
        ></div>
        <span
          class="meter__ref"
          style:left={`${refPct}%`}
          title="-18 dBFS nominal reference"
          aria-hidden="true"
        ></span>
        {#if !silent && peakPct > 0}
          <span
            class="meter__peak"
            class:green={peakZone === 'green'}
            class:amber={peakZone === 'amber'}
            class:red={peakZone === 'red'}
            style:left={`min(calc(100% - 2px), ${peakPct}%)`}
            aria-hidden="true"
          ></span>
        {/if}
      </div>
      {#if silent}
        <span class="meter__no-signal">no signal</span>
      {/if}
    </div>
    <div class="meter__scale" aria-hidden="true">
      {#each SCALE_TICKS_DB as db (db)}
        <span
          class="meter__tick"
          class:meter__tick--ref={db === REFERENCE_TICK_DB}
          style:left={`${Math.round(dbToFraction(db) * 1000) / 10}%`}
        >
          {db}
        </span>
      {/each}
    </div>
  </div>
  {#if showReadout}
    <div class="meter__readout">
      <span class="meter__db" class:silent>{silent ? '—' : formatDb(levelDb)}</span>
      <span class="meter__db-unit">dB</span>
      {#if onResetPeak}
        <button
          type="button"
          class="meter__reset"
          class:meter__reset--hot={!silent && peakZone === 'red'}
          title="Held peak — click to reset"
          onclick={onResetPeak}
        >
          <span class="meter__held-prefix">PK</span>
          <span class="meter__held">{silent ? '—' : formatDb(heldDb)}</span>
        </button>
      {:else}
        <span class="meter__held" title="Held peak">
          PK {silent ? '—' : formatDb(heldDb)}
        </span>
      {/if}
    </div>
  {/if}
</div>

<style>
  .meter-row {
    display: flex;
    align-items: flex-start;
    gap: var(--space-3, 12px);
    flex: 1;
    min-width: 0;
  }
  .meter-wrap {
    display: flex;
    flex-direction: column;
    gap: 3px;
    flex: 1;
    min-width: 0;
    padding-top: 3px;
  }
  .meter {
    position: relative;
    height: 8px;
    width: 100%;
    border-radius: 999px;
    background: var(--color-bg-3, rgba(255, 255, 255, 0.06));
    box-shadow: inset 0 1px 2px rgba(0, 0, 0, 0.55);
    overflow: visible;
  }
  .meter__track {
    position: relative;
    width: 100%;
    height: 100%;
    border-radius: inherit;
    overflow: hidden;
  }
  .meter__fill {
    position: absolute;
    inset: 0;
    border-radius: inherit;
    transition: clip-path 0.045s linear;
  }
  .meter.silent .meter__fill {
    opacity: 0;
  }
  /* Subtle EBU -18 dBFS nominal reference tick inside the recessed track. */
  .meter__ref {
    position: absolute;
    top: 0;
    bottom: 0;
    width: 1px;
    background: rgba(255, 255, 255, 0.28);
    pointer-events: none;
  }
  /* Crisp 2 px OBS-style peak-hold hairline. */
  .meter__peak {
    position: absolute;
    top: 0;
    bottom: 0;
    width: 2px;
    border-radius: 1px;
    background: var(--color-text-1, #f8fafc);
    box-shadow: 0 0 4px rgba(255, 255, 255, 0.45);
    pointer-events: none;
    transition: left 0.045s linear;
  }
  .meter__peak.amber {
    background: var(--color-warning);
    box-shadow: 0 0 4px color-mix(in srgb, var(--color-warning) 60%, transparent);
  }
  .meter__peak.red {
    background: var(--color-danger);
    box-shadow: 0 0 5px color-mix(in srgb, var(--color-danger) 75%, transparent);
  }
  .meter__scale {
    position: relative;
    height: 11px;
    width: 100%;
    user-select: none;
  }
  .meter__tick {
    position: absolute;
    top: 0;
    transform: translateX(-50%);
    font-size: 9px;
    line-height: 1;
    font-variant-numeric: tabular-nums;
    color: var(--color-text-3);
    opacity: 0.7;
  }
  .meter__tick:last-child {
    transform: translateX(-100%);
  }
  .meter__tick--ref {
    color: var(--color-text-2);
    opacity: 0.9;
  }
  .meter__no-signal {
    position: absolute;
    top: 50%;
    left: 50%;
    transform: translate(-50%, -50%);
    padding: 1px 6px;
    border-radius: 999px;
    background: rgba(12, 14, 22, 0.92);
    font-size: 9px;
    letter-spacing: 0.08em;
    text-transform: uppercase;
    color: var(--color-text-3);
    pointer-events: none;
    white-space: nowrap;
  }
  .meter__readout {
    display: flex;
    align-items: center;
    gap: 4px;
    font-variant-numeric: tabular-nums;
    font-size: 11px;
    white-space: nowrap;
    line-height: 1;
  }
  .meter__db {
    color: var(--color-text-1);
    min-width: 4ch;
    text-align: right;
    font-weight: 500;
  }
  .meter__db.silent {
    color: var(--color-text-3);
  }
  .meter__db-unit {
    color: var(--color-text-3);
    font-size: 10px;
    margin-right: 4px;
  }
  .meter__held-prefix {
    font-size: 9px;
    letter-spacing: 0.05em;
    color: var(--color-text-3);
  }
  .meter__held {
    color: var(--color-text-2);
    font-size: 10px;
    min-width: 3.6ch;
    text-align: right;
  }
  .meter__reset {
    display: inline-flex;
    align-items: baseline;
    gap: 4px;
    background: var(--color-bg-3, rgba(255, 255, 255, 0.05));
    border: 1px solid transparent;
    border-radius: var(--radius-xs, 4px);
    color: var(--color-text-2);
    cursor: pointer;
    padding: 2px 6px;
    font-size: 10px;
    font-variant-numeric: tabular-nums;
    transition:
      border-color 0.12s ease,
      color 0.12s ease,
      background 0.12s ease;
  }
  .meter__reset:hover {
    color: var(--color-text-1);
    border-color: var(--color-line-2);
    background: var(--color-bg-2, rgba(255, 255, 255, 0.08));
  }
  .meter__reset--hot {
    border-color: color-mix(in srgb, var(--color-danger) 65%, transparent);
    color: var(--color-danger);
  }
</style>
