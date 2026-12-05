// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

/**
 * Pure, zero-dependency IRCv3 parser for Twitch WebSocket chat frames.
 *
 * Supports `PRIVMSG` (including `/me` CTCP `ACTION`), `PING`, `NOTICE`,
 * `ROOMSTATE`, `USERSTATE`, and `001` welcome lines with IRCv3 `@tags`.
 */

export type TwitchBadgeKind = 'broadcaster' | 'moderator' | 'vip' | 'subscriber';

export type TwitchIrcMessage =
  | {
      readonly kind: 'privmsg';
      readonly id: string;
      readonly channel: string;
      readonly username: string;
      readonly displayName: string;
      readonly color: string | null;
      readonly badges: readonly TwitchBadgeKind[];
      readonly text: string;
      readonly timestampMs: number;
      readonly isAction: boolean;
      readonly isFirstMessage: boolean;
      readonly isMod: boolean;
    }
  | {
      readonly kind: 'ping';
      readonly payload: string;
    }
  | {
      readonly kind: 'notice';
      readonly channel: string | null;
      readonly msgId: string | null;
      readonly text: string;
    }
  | {
      readonly kind: 'roomstate';
      readonly channel: string;
      readonly tags: Readonly<Record<string, string>>;
    }
  | {
      readonly kind: 'userstate';
      readonly channel: string;
      readonly displayName: string | null;
      readonly color: string | null;
      readonly badges: readonly TwitchBadgeKind[];
    }
  | {
      readonly kind: 'welcome';
      readonly username: string;
      readonly text: string;
    }
  | {
      readonly kind: 'other';
      readonly command: string;
      readonly raw: string;
    };

const CHANNEL_PATTERN = /^[a-z0-9_]{1,25}$/;
const HEX_COLOR_PATTERN = /^#[0-9a-fA-F]{6}$/;
const BADGE_ORDER: readonly TwitchBadgeKind[] = ['broadcaster', 'moderator', 'vip', 'subscriber'];

/**
 * Normalize a user-supplied Twitch channel name, `#channel`, or Twitch URL
 * into a lowercase login matching `[a-z0-9_]{1,25}`. Returns `''` if invalid.
 */
export function normalizeChannelName(raw: string): string {
  let value = raw.trim();
  if (!value) return '';

  // Strip protocol + twitch.tv host (including popout/<channel>/chat URLs).
  value = value.replace(/^https?:\/\/(?:www\.|m\.)?twitch\.tv\//i, '');
  value = value.replace(/^(?:www\.|m\.)?twitch\.tv\//i, '');
  value = value.replace(/^popout\//i, '');

  // Strip leading `#` or `@`.
  value = value.replace(/^[#@]+/, '');

  // Drop trailing path, query string, or fragment.
  const slashIdx = value.indexOf('/');
  if (slashIdx !== -1) value = value.slice(0, slashIdx);
  const queryIdx = value.indexOf('?');
  if (queryIdx !== -1) value = value.slice(0, queryIdx);
  const hashIdx = value.indexOf('#');
  if (hashIdx !== -1) value = value.slice(0, hashIdx);

  const normalized = value.trim().toLowerCase();
  return CHANNEL_PATTERN.test(normalized) ? normalized : '';
}

/**
 * Ensure a Twitch IRC OAuth password has the required `oauth:` prefix.
 * Returns `''` when the input is blank or only `oauth:`.
 */
export function formatTwitchAuthPass(rawToken: string): string {
  const trimmed = rawToken.trim();
  if (!trimmed) return '';
  if (/^oauth:/i.test(trimmed)) {
    const rest = trimmed.slice(6).trim();
    return rest ? `oauth:${rest}` : '';
  }
  return `oauth:${trimmed}`;
}

function unescapeTagValue(raw: string): string {
  let out = '';
  for (let i = 0; i < raw.length; i += 1) {
    const ch = raw[i];
    if (ch === '\\' && i + 1 < raw.length) {
      const next = raw[i + 1];
      i += 1;
      if (next === ':') out += ';';
      else if (next === 's') out += ' ';
      else if (next === '\\') out += '\\';
      else if (next === 'r') out += '\r';
      else if (next === 'n') out += '\n';
      else out += next;
    } else {
      out += ch;
    }
  }
  return out;
}

/** Parse the IRCv3 `@k=v;k2=v2` section (without leading `@`). */
export function parseIrcTags(rawTagSection: string): Record<string, string> {
  const tags: Record<string, string> = {};
  if (!rawTagSection) return tags;

  for (const pair of rawTagSection.split(';')) {
    if (!pair) continue;
    const eqIdx = pair.indexOf('=');
    if (eqIdx === -1) {
      tags[pair] = '';
    } else {
      const key = pair.slice(0, eqIdx);
      const val = pair.slice(eqIdx + 1);
      if (key) {
        tags[key] = unescapeTagValue(val);
      }
    }
  }
  return tags;
}

/** Extract normalized badge kinds from the IRCv3 `badges` tag. */
export function parseBadges(rawBadges: string | undefined): readonly TwitchBadgeKind[] {
  if (!rawBadges) return [];
  const found = new Set<TwitchBadgeKind>();
  for (const entry of rawBadges.split(',')) {
    const name = entry.split('/')[0]?.trim().toLowerCase();
    if (name === 'broadcaster' || name === 'moderator' || name === 'vip' || name === 'subscriber') {
      found.add(name);
    }
  }
  return BADGE_ORDER.filter((badge) => found.has(badge));
}

function parseColor(rawColor: string | undefined): string | null {
  if (!rawColor) return null;
  const trimmed = rawColor.trim();
  return HEX_COLOR_PATTERN.test(trimmed) ? trimmed : null;
}

function extractUsernameFromPrefix(prefix: string): string {
  const bangIdx = prefix.indexOf('!');
  if (bangIdx > 0) return prefix.slice(0, bangIdx).toLowerCase();
  const atIdx = prefix.indexOf('@');
  if (atIdx > 0) return prefix.slice(0, atIdx).toLowerCase();
  return prefix.toLowerCase();
}

function stripChannelHash(raw: string | undefined): string {
  if (!raw) return '';
  return raw.startsWith('#') ? raw.slice(1).toLowerCase() : raw.toLowerCase();
}

function parseTimestampMs(rawTs: string | undefined, fallbackMs: number): number {
  if (!rawTs) return fallbackMs;
  const parsed = Number(rawTs);
  return Number.isFinite(parsed) && parsed > 0 ? parsed : fallbackMs;
}

/** Parse a single IRCv3 line into a typed `TwitchIrcMessage`, or `null` if blank/malformed. */
export function parseIrcLine(rawLine: string, nowMs: number = Date.now()): TwitchIrcMessage | null {
  const line = rawLine.replace(/\r?\n$/, '').trimEnd();
  if (!line) return null;

  let cursor = 0;
  let tags: Record<string, string> = {};

  if (line.startsWith('@')) {
    const spaceIdx = line.indexOf(' ');
    if (spaceIdx === -1) return null;
    tags = parseIrcTags(line.slice(1, spaceIdx));
    cursor = spaceIdx + 1;
    while (cursor < line.length && line[cursor] === ' ') cursor += 1;
  }

  let prefix = '';
  if (line[cursor] === ':') {
    const spaceIdx = line.indexOf(' ', cursor);
    if (spaceIdx === -1) return null;
    prefix = line.slice(cursor + 1, spaceIdx);
    cursor = spaceIdx + 1;
    while (cursor < line.length && line[cursor] === ' ') cursor += 1;
  }

  if (cursor >= line.length) return null;

  const rest = line.slice(cursor);
  const trailingMarker = rest.indexOf(' :');
  const head = trailingMarker === -1 ? rest : rest.slice(0, trailingMarker);
  const trailing = trailingMarker === -1 ? '' : rest.slice(trailingMarker + 2);

  const headParts = head.split(' ').filter((part) => part.length > 0);
  const command = headParts[0]?.toUpperCase();
  if (!command) return null;
  const params = headParts.slice(1);

  if (command === 'PING') {
    const payload = trailing || params[0]?.replace(/^:/, '') || 'tmi.twitch.tv';
    return { kind: 'ping', payload };
  }

  if (command === '001') {
    const username = params[0] ?? '';
    return { kind: 'welcome', username, text: trailing };
  }

  if (command === 'PRIVMSG') {
    const channel = stripChannelHash(params[0]);
    const username = extractUsernameFromPrefix(prefix);
    if (!channel || !username) return null;

    let text = trailing;
    let isAction = false;
    if (text.startsWith('\u0001ACTION ') && text.endsWith('\u0001')) {
      isAction = true;
      text = text.slice(8, -1);
    } else if (text.startsWith('\u0001ACTION ')) {
      isAction = true;
      text = text.slice(8);
    }

    const displayName = tags['display-name']?.trim() || username;
    const timestampMs = parseTimestampMs(tags['tmi-sent-ts'], nowMs);
    const id = tags['id']?.trim() || `${timestampMs}-${username}-${text.slice(0, 16)}`;
    const badges = parseBadges(tags['badges']);
    const isMod = tags['mod'] === '1' || badges.includes('moderator');

    return {
      kind: 'privmsg',
      id,
      channel,
      username,
      displayName,
      color: parseColor(tags['color']),
      badges,
      text,
      timestampMs,
      isAction,
      isFirstMessage: tags['first-msg'] === '1',
      isMod,
    };
  }

  if (command === 'NOTICE') {
    const rawTarget = params[0];
    const channel = rawTarget && rawTarget !== '*' ? stripChannelHash(rawTarget) : null;
    return {
      kind: 'notice',
      channel,
      msgId: tags['msg-id']?.trim() || null,
      text: trailing,
    };
  }

  if (command === 'ROOMSTATE') {
    const channel = stripChannelHash(params[0]);
    if (!channel) return null;
    return {
      kind: 'roomstate',
      channel,
      tags,
    };
  }

  if (command === 'USERSTATE') {
    const channel = stripChannelHash(params[0]);
    if (!channel) return null;
    return {
      kind: 'userstate',
      channel,
      displayName: tags['display-name']?.trim() || null,
      color: parseColor(tags['color']),
      badges: parseBadges(tags['badges']),
    };
  }

  return { kind: 'other', command, raw: line };
}

/** Parse a multi-line WebSocket IRC frame into typed messages. */
export function parseIrcFrame(
  frame: string,
  nowMs: number = Date.now(),
): readonly TwitchIrcMessage[] {
  if (!frame) return [];
  const results: TwitchIrcMessage[] = [];
  for (const rawLine of frame.split(/\r?\n/)) {
    const parsed = parseIrcLine(rawLine, nowMs);
    if (parsed) results.push(parsed);
  }
  return results;
}
