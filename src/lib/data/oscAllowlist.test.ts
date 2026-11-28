// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

import { describe, expect, it } from 'vitest';

import { parseAllowlistDraft } from './oscAllowlist';

describe('parseAllowlistDraft', () => {
  it('accepts addresses and CIDR blocks separated by commas or spaces', () => {
    expect(parseAllowlistDraft('192.168.1.0/24, 10.0.0.5  ::1 fd00::/8')).toEqual({
      ok: true,
      entries: ['192.168.1.0/24', '10.0.0.5', '::1', 'fd00::/8'],
    });
  });

  it('treats a blank draft as the empty (accept-all) list', () => {
    expect(parseAllowlistDraft('  ,  ')).toEqual({ ok: true, entries: [] });
  });

  it.each(['192.168.1', '256.0.0.1', '10.0.0.0/33', '::/129', 'host.local', '10.0.0.0/x', '1/2/3'])(
    'rejects %s',
    (bad) => {
      const result = parseAllowlistDraft(bad);
      expect(result.ok).toBe(false);
    },
  );
});
