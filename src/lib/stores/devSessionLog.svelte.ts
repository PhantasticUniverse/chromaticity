// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

/**
 * Dev Mode / Session Diagnostics Logger store.
 *
 * Lets operators toggle detailed session logging before a DJ gig or test run
 * and export a structured JSON report afterward for post-session review.
 *
 * - Explicit discriminated-union state machine (`DevModeState`) registered with
 *   `registerStateMachine('devSessionLog', ...)`.
 * - Bounded in-memory ring buffer of up to 2000 structured `DevLogEntry` rows.
 * - Recursive secret redaction guard (`/key|token|secret|password|auth/i`) so
 *   stream keys and OAuth tokens can never leak into stored or exported logs.
 * - Crash-recovery `localStorage` mirror of the latest 250 entries.
 * - Automatic `window` `error` and `unhandledrejection` capture while active.
 */

import { inspectAllStateMachines, registerStateMachine } from '../state/diagnostics';

export const DEV_MODE_ENABLED_STORAGE_KEY = 'chromaticity.devMode.enabled.v1';
export const DEV_MODE_BUFFER_STORAGE_KEY = 'chromaticity.devMode.buffer.v1';
export const DEV_LOG_MAX_ENTRIES = 2000;
export const DEV_LOG_PERSISTED_TAIL = 250;

const SENSITIVE_KEY_PATTERN =
  /key|token|secret|password|passphrase|authorization|credential|auth_?(?:header|token|key|pass)/i;
const REDACTED_VALUE = '[REDACTED]';

export type DevModeState =
  | { readonly kind: 'off' }
  | {
      readonly kind: 'recording';
      readonly sessionId: string;
      readonly startedAtIso: string;
    };

export type DevLogCategory =
  | 'session'
  | 'audio'
  | 'scene'
  | 'output'
  | 'recorder'
  | 'stream'
  | 'midi'
  | 'chat'
  | 'error';

export type DevLogLevel = 'info' | 'warn' | 'error';

export interface DevLogEntry {
  readonly seq: number;
  readonly ts: string; // ISO-8601 UTC
  readonly elapsedMs: number;
  readonly category: DevLogCategory;
  readonly level: DevLogLevel;
  readonly event: string;
  readonly detail?: Record<string, unknown>;
}

export interface DevSessionReport {
  readonly schemaVersion: 1;
  readonly sessionId: string | null;
  readonly startedAtIso: string | null;
  readonly exportedAtIso: string;
  readonly entryCount: number;
  readonly countsByLevel: Readonly<Record<DevLogLevel, number>>;
  readonly frontendStateMachines: Readonly<Record<string, Readonly<Record<string, unknown>>>>;
  readonly shellStateMachines: Record<string, unknown> | null;
  readonly entries: readonly DevLogEntry[];
}

const VALID_CATEGORIES: ReadonlySet<string> = new Set<DevLogCategory>([
  'session',
  'audio',
  'scene',
  'output',
  'recorder',
  'stream',
  'midi',
  'chat',
  'error',
]);

const VALID_LEVELS: ReadonlySet<string> = new Set<DevLogLevel>(['info', 'warn', 'error']);

function formatSessionId(date: Date): string {
  const pad = (n: number): string => String(n).padStart(2, '0');
  return (
    `session-${date.getUTCFullYear()}${pad(date.getUTCMonth() + 1)}${pad(date.getUTCDate())}` +
    `T${pad(date.getUTCHours())}${pad(date.getUTCMinutes())}${pad(date.getUTCSeconds())}Z`
  );
}

function sanitizeValue(value: unknown, seen: WeakSet<object>): unknown {
  if (
    value === null ||
    value === undefined ||
    typeof value === 'string' ||
    typeof value === 'number' ||
    typeof value === 'boolean'
  ) {
    return value;
  }

  if (typeof value === 'bigint') {
    return value.toString();
  }

  if (typeof value === 'symbol' || typeof value === 'function') {
    return String(value);
  }

  if (value instanceof Date) {
    return Number.isNaN(value.getTime()) ? 'Invalid Date' : value.toISOString();
  }

  if (value instanceof Error) {
    return {
      name: value.name,
      message: value.message,
      ...(typeof value.stack === 'string' ? { stack: value.stack } : {}),
    };
  }

  if (typeof value === 'object') {
    if (seen.has(value)) {
      return '[Circular]';
    }
    seen.add(value);

    if (Array.isArray(value)) {
      return value.map((item) => sanitizeValue(item, seen));
    }

    const out: Record<string, unknown> = {};
    for (const [key, entryValue] of Object.entries(value as Record<string, unknown>)) {
      if (SENSITIVE_KEY_PATTERN.test(key)) {
        out[key] = REDACTED_VALUE;
      } else {
        out[key] = sanitizeValue(entryValue, seen);
      }
    }
    return out;
  }

  return String(value);
}

/**
 * Recursively redact any key matching `/key|token|secret|password|auth/i`
 * to `'[REDACTED]'` so stream keys and OAuth tokens never enter the log buffer.
 */
export function redactSensitiveDetail(detail: Record<string, unknown>): Record<string, unknown> {
  const seen = new WeakSet<object>();
  seen.add(detail);
  const sanitized: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(detail)) {
    if (SENSITIVE_KEY_PATTERN.test(key)) {
      sanitized[key] = REDACTED_VALUE;
    } else {
      sanitized[key] = sanitizeValue(value, seen);
    }
  }
  return sanitized;
}

function normalizePersistedEntry(raw: unknown): DevLogEntry | null {
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) {
    return null;
  }
  const obj = raw as Record<string, unknown>;
  if (
    typeof obj.seq !== 'number' ||
    !Number.isFinite(obj.seq) ||
    typeof obj.ts !== 'string' ||
    typeof obj.elapsedMs !== 'number' ||
    !Number.isFinite(obj.elapsedMs) ||
    typeof obj.category !== 'string' ||
    !VALID_CATEGORIES.has(obj.category) ||
    typeof obj.level !== 'string' ||
    !VALID_LEVELS.has(obj.level) ||
    typeof obj.event !== 'string' ||
    obj.event.length === 0
  ) {
    return null;
  }

  const base: DevLogEntry = {
    seq: Math.max(1, Math.floor(obj.seq)),
    ts: obj.ts,
    elapsedMs: Math.max(0, Math.floor(obj.elapsedMs)),
    category: obj.category as DevLogCategory,
    level: obj.level as DevLogLevel,
    event: obj.event,
  };

  if (typeof obj.detail === 'object' && obj.detail !== null && !Array.isArray(obj.detail)) {
    return {
      ...base,
      detail: redactSensitiveDetail(obj.detail as Record<string, unknown>),
    };
  }

  return base;
}

function loadPersistedBuffer(): DevLogEntry[] {
  if (typeof localStorage === 'undefined') return [];
  try {
    const raw = localStorage.getItem(DEV_MODE_BUFFER_STORAGE_KEY);
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    const candidateList = Array.isArray(parsed)
      ? parsed
      : typeof parsed === 'object' &&
          parsed !== null &&
          Array.isArray((parsed as Record<string, unknown>).entries)
        ? ((parsed as Record<string, unknown>).entries as unknown[])
        : [];
    const normalized: DevLogEntry[] = [];
    for (const item of candidateList) {
      const entry = normalizePersistedEntry(item);
      if (entry) {
        normalized.push(entry);
      }
    }
    return normalized.slice(-DEV_LOG_MAX_ENTRIES);
  } catch {
    return [];
  }
}

function loadPersistedEnabled(): boolean {
  if (typeof localStorage === 'undefined') return false;
  try {
    return localStorage.getItem(DEV_MODE_ENABLED_STORAGE_KEY) === 'true';
  } catch {
    return false;
  }
}

function persistEnabled(enabled: boolean): void {
  if (typeof localStorage === 'undefined') return;
  try {
    localStorage.setItem(DEV_MODE_ENABLED_STORAGE_KEY, enabled ? 'true' : 'false');
  } catch {
    // Ignore storage quota or privacy-mode errors so live sets never fail.
  }
}

function persistBuffer(entries: readonly DevLogEntry[]): void {
  if (typeof localStorage === 'undefined') return;
  try {
    const tail = entries.slice(-DEV_LOG_PERSISTED_TAIL);
    localStorage.setItem(DEV_MODE_BUFFER_STORAGE_KEY, JSON.stringify(tail));
  } catch {
    // Ignore storage quota or privacy-mode errors so live sets never fail.
  }
}

function formatRejectionReason(reason: unknown): unknown {
  if (reason instanceof Error) {
    return {
      name: reason.name,
      message: reason.message,
      ...(typeof reason.stack === 'string' ? { stack: reason.stack } : {}),
    };
  }
  if (typeof reason === 'object' && reason !== null) {
    return redactSensitiveDetail(reason as Record<string, unknown>);
  }
  return reason === undefined ? 'undefined' : String(reason);
}

class DevSessionLogStore {
  state = $state.raw<DevModeState>({ kind: 'off' });
  entries = $state.raw<readonly DevLogEntry[]>([]);

  private _startedAtMs = 0;
  private _nextSeq = 1;
  private _listenersAttached = false;

  private readonly _onWindowError = (event: ErrorEvent): void => {
    const detail: Record<string, unknown> = {
      message: event.message || 'Uncaught error',
    };
    if (event.filename) detail.filename = event.filename;
    if (typeof event.lineno === 'number' && event.lineno > 0) detail.lineno = event.lineno;
    if (typeof event.colno === 'number' && event.colno > 0) detail.colno = event.colno;
    if (event.error instanceof Error && typeof event.error.stack === 'string') {
      detail.stack = event.error.stack;
    }
    this.record('error', 'window.error', detail, 'error');
  };

  private readonly _onUnhandledRejection = (event: PromiseRejectionEvent): void => {
    this.record(
      'error',
      'window.unhandledrejection',
      { reason: formatRejectionReason(event.reason) },
      'error',
    );
  };

  get isEnabled(): boolean {
    return this.state.kind === 'recording';
  }

  get entryCount(): number {
    return this.entries.length;
  }

  private _attachWindowListeners(): void {
    if (this._listenersAttached || typeof window === 'undefined') return;
    window.addEventListener('error', this._onWindowError);
    window.addEventListener('unhandledrejection', this._onUnhandledRejection);
    this._listenersAttached = true;
  }

  private _detachWindowListeners(): void {
    if (!this._listenersAttached || typeof window === 'undefined') return;
    window.removeEventListener('error', this._onWindowError);
    window.removeEventListener('unhandledrejection', this._onUnhandledRejection);
    this._listenersAttached = false;
  }

  private _startSession(restoredEntryCount = 0): void {
    const now = new Date();
    const startedAtIso = now.toISOString();
    const sessionId = formatSessionId(now);
    this._startedAtMs = now.getTime();
    this.state = {
      kind: 'recording',
      sessionId,
      startedAtIso,
    };
    this._attachWindowListeners();

    const detail: Record<string, unknown> = {
      sessionId,
      stateMachines: inspectAllStateMachines(),
    };
    if (restoredEntryCount > 0) {
      detail.restoredEntryCount = restoredEntryCount;
    }
    this.record('session', 'session.start', detail, 'info');
  }

  /**
   * Restore crash-recovery buffer and persisted enabled preference from
   * `localStorage`. Called automatically on module initialization and
   * exposed for deterministic startup/recovery tests.
   */
  hydrateFromStorage(): void {
    this._detachWindowListeners();
    const restored = loadPersistedBuffer();
    this.entries = restored;
    this._nextSeq = restored.reduce((maxSeq, entry) => Math.max(maxSeq, entry.seq), 0) + 1;
    this.state = { kind: 'off' };
    this._startedAtMs = 0;

    if (loadPersistedEnabled()) {
      this._startSession(restored.length);
    }
  }

  enable(): void {
    if (this.state.kind === 'recording') return;
    persistEnabled(true);
    this._startSession(0);
  }

  disable(): void {
    if (this.state.kind === 'off') return;
    this.record('session', 'session.stop', { sessionId: this.state.sessionId }, 'info');
    this._detachWindowListeners();
    this.state = { kind: 'off' };
    this._startedAtMs = 0;
    persistEnabled(false);
  }

  toggle(): void {
    if (this.state.kind === 'recording') {
      this.disable();
    } else {
      this.enable();
    }
  }

  record(
    category: DevLogCategory,
    event: string,
    detail?: Record<string, unknown>,
    level: DevLogLevel = 'info',
  ): DevLogEntry | null {
    if (this.state.kind === 'off') return null;

    const nowMs = Date.now();
    const entry: DevLogEntry = {
      seq: this._nextSeq++,
      ts: new Date(nowMs).toISOString(),
      elapsedMs: Math.max(0, nowMs - this._startedAtMs),
      category,
      level,
      event,
      ...(detail !== undefined ? { detail: redactSensitiveDetail(detail) } : {}),
    };

    const next =
      this.entries.length >= DEV_LOG_MAX_ENTRIES
        ? [...this.entries.slice(this.entries.length - DEV_LOG_MAX_ENTRIES + 1), entry]
        : [...this.entries, entry];

    this.entries = next;
    persistBuffer(next);
    return entry;
  }

  clear(): void {
    this.entries = [];
    this._nextSeq = 1;
    if (typeof localStorage !== 'undefined') {
      try {
        localStorage.removeItem(DEV_MODE_BUFFER_STORAGE_KEY);
      } catch {
        // Ignore storage errors.
      }
    }
  }

  buildReport(shellStateMachines: Record<string, unknown> | null = null): DevSessionReport {
    const countsByLevel: Record<DevLogLevel, number> = {
      info: 0,
      warn: 0,
      error: 0,
    };
    for (const entry of this.entries) {
      countsByLevel[entry.level] += 1;
    }

    return {
      schemaVersion: 1,
      sessionId: this.state.kind === 'recording' ? this.state.sessionId : null,
      startedAtIso: this.state.kind === 'recording' ? this.state.startedAtIso : null,
      exportedAtIso: new Date().toISOString(),
      entryCount: this.entries.length,
      countsByLevel,
      frontendStateMachines: inspectAllStateMachines(),
      shellStateMachines,
      entries: [...this.entries],
    };
  }

  exportJson(shellStateMachines: Record<string, unknown> | null = null): string {
    return JSON.stringify(this.buildReport(shellStateMachines), null, 2);
  }

  downloadReport(shellStateMachines: Record<string, unknown> | null = null): void {
    if (
      typeof document === 'undefined' ||
      typeof Blob === 'undefined' ||
      typeof URL === 'undefined' ||
      typeof URL.createObjectURL !== 'function'
    ) {
      return;
    }

    const report = this.buildReport(shellStateMachines);
    const json = JSON.stringify(report, null, 2);
    const filenameSession = report.sessionId ?? formatSessionId(new Date());
    const blob = new Blob([json], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    const link = document.createElement('a');
    link.href = url;
    link.download = `chromaticity-${filenameSession}.json`;
    link.click();
    if (typeof URL.revokeObjectURL === 'function') {
      URL.revokeObjectURL(url);
    }
  }

  /** Reset in-memory state, window listeners, and persisted storage (for tests). */
  reset(): void {
    this._detachWindowListeners();
    this.state = { kind: 'off' };
    this.entries = [];
    this._startedAtMs = 0;
    this._nextSeq = 1;
    if (typeof localStorage !== 'undefined') {
      try {
        localStorage.removeItem(DEV_MODE_ENABLED_STORAGE_KEY);
        localStorage.removeItem(DEV_MODE_BUFFER_STORAGE_KEY);
      } catch {
        // Ignore storage errors.
      }
    }
  }
}

export const devSessionLogStore = new DevSessionLogStore();

registerStateMachine('devSessionLog', () => ({
  kind: devSessionLogStore.state.kind,
  sessionId:
    devSessionLogStore.state.kind === 'recording' ? devSessionLogStore.state.sessionId : null,
  startedAtIso:
    devSessionLogStore.state.kind === 'recording' ? devSessionLogStore.state.startedAtIso : null,
  entryCount: devSessionLogStore.entries.length,
}));

devSessionLogStore.hydrateFromStorage();
