// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity
//
// Client-side check for the OSC "allowed senders" field (ADR-013 §2), so
// a typo is caught before it reaches `set_settings`. The shell parses the
// list again (`chromaticity_osc_adapter::limits::SourceAllowlist`) and
// rejects anything malformed, so this is a convenience, not the gate.

export type AllowlistDraft =
  | { readonly ok: true; readonly entries: readonly string[] }
  | { readonly ok: false; readonly error: string };

const IPV4_OCTET = '(25[0-5]|2[0-4]\\d|1\\d\\d|[1-9]?\\d)';
const IPV4 = new RegExp(`^${IPV4_OCTET}(\\.${IPV4_OCTET}){3}$`);

function isIpv6(addr: string): boolean {
  if (!addr.includes(':') || !/^[0-9a-fA-F:.]+$/.test(addr)) return false;
  try {
    // The WHATWG URL parser implements the full IPv6 literal grammar.
    new URL(`http://[${addr}]/`);
    return true;
  } catch {
    return false;
  }
}

/** Validate one entry: an address or `address/prefix`. */
export function allowlistEntryError(entry: string): string | null {
  const [addr = '', prefix, extra] = entry.split('/');
  if (extra !== undefined) return `'${entry}' has more than one '/'`;
  const v4 = IPV4.test(addr);
  if (!v4 && !isIpv6(addr)) return `'${entry}' is not an IPv4 or IPv6 address`;
  if (prefix === undefined) return null;
  const max = v4 ? 32 : 128;
  if (!/^\d{1,3}$/.test(prefix) || Number(prefix) > max) {
    return `'${entry}' needs a prefix length from 0 to ${max}`;
  }
  return null;
}

/** Split a comma- or whitespace-separated draft into validated entries. */
export function parseAllowlistDraft(draft: string): AllowlistDraft {
  const entries = draft
    .split(/[\s,]+/)
    .map((s) => s.trim())
    .filter((s) => s.length > 0);
  for (const entry of entries) {
    const error = allowlistEntryError(entry);
    if (error) return { ok: false, error };
  }
  return { ok: true, entries };
}
