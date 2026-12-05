// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

import { describe, expect, it } from 'vitest';

import {
  formatTwitchAuthPass,
  normalizeChannelName,
  parseIrcFrame,
  parseIrcLine,
} from './ircParser';

describe('normalizeChannelName', () => {
  it('normalizes plain names, #channel, @channel, and Twitch URLs', () => {
    expect(normalizeChannelName('Chromaticity_DJ')).toBe('chromaticity_dj');
    expect(normalizeChannelName('  #ChromaticityLive  ')).toBe('chromaticitylive');
    expect(normalizeChannelName('@chroma_vj')).toBe('chroma_vj');
    expect(normalizeChannelName('https://www.twitch.tv/ClubVisuals')).toBe('clubvisuals');
    expect(normalizeChannelName('https://twitch.tv/popout/ClubVisuals/chat?popout=')).toBe(
      'clubvisuals',
    );
    expect(normalizeChannelName('twitch.tv/dj_zero/videos')).toBe('dj_zero');
  });

  it('rejects invalid or empty channel names', () => {
    expect(normalizeChannelName('')).toBe('');
    expect(normalizeChannelName('   ')).toBe('');
    expect(normalizeChannelName('bad-name')).toBe('');
    expect(normalizeChannelName('a'.repeat(26))).toBe('');
  });
});

describe('formatTwitchAuthPass', () => {
  it('adds oauth: prefix when missing and normalizes existing prefix', () => {
    expect(formatTwitchAuthPass('abc123XYZ')).toBe('oauth:abc123XYZ');
    expect(formatTwitchAuthPass('oauth:abc123XYZ')).toBe('oauth:abc123XYZ');
    expect(formatTwitchAuthPass('OAUTH:abc123XYZ')).toBe('oauth:abc123XYZ');
    expect(formatTwitchAuthPass('  ')).toBe('');
    expect(formatTwitchAuthPass('oauth:')).toBe('');
  });
});

describe('parseIrcLine', () => {
  it('parses a tagged PRIVMSG with badges, color, first-msg, and timestamp', () => {
    const raw =
      '@badge-info=;badges=moderator/1,subscriber/12,vip/1;color=#9146FF;display-name=DJ_Nova;first-msg=1;id=msg-42;mod=1;tmi-sent-ts=1733370000123 :dj_nova!dj_nova@dj_nova.tmi.twitch.tv PRIVMSG #chromaticity :Drop the strobe!';
    const parsed = parseIrcLine(raw);
    expect(parsed).toEqual({
      kind: 'privmsg',
      id: 'msg-42',
      channel: 'chromaticity',
      username: 'dj_nova',
      displayName: 'DJ_Nova',
      color: '#9146FF',
      badges: ['moderator', 'vip', 'subscriber'],
      text: 'Drop the strobe!',
      timestampMs: 1733370000123,
      isAction: false,
      isFirstMessage: true,
      isMod: true,
    });
  });

  it('parses /me CTCP ACTION messages', () => {
    const raw =
      '@badges=broadcaster/1;color=#FF5500;display-name=HostVJ;id=act-1;mod=0;tmi-sent-ts=1733370000999 :hostvj!hostvj@hostvj.tmi.twitch.tv PRIVMSG #stage :\u0001ACTION switches to Kaleidoscope\u0001';
    const parsed = parseIrcLine(raw);
    expect(parsed).toMatchObject({
      kind: 'privmsg',
      id: 'act-1',
      channel: 'stage',
      username: 'hostvj',
      displayName: 'HostVJ',
      badges: ['broadcaster'],
      text: 'switches to Kaleidoscope',
      isAction: true,
      isMod: false,
    });
  });

  it('parses PING, NOTICE, ROOMSTATE, USERSTATE, and 001 welcome lines', () => {
    expect(parseIrcLine('PING :tmi.twitch.tv')).toEqual({
      kind: 'ping',
      payload: 'tmi.twitch.tv',
    });

    expect(
      parseIrcLine(
        '@msg-id=msg_rejected :tmi.twitch.tv NOTICE #chromaticity :Login authentication failed',
      ),
    ).toEqual({
      kind: 'notice',
      channel: 'chromaticity',
      msgId: 'msg_rejected',
      text: 'Login authentication failed',
    });

    expect(
      parseIrcLine('@emote-only=0;slow=5 :tmi.twitch.tv ROOMSTATE #chromaticity'),
    ).toMatchObject({
      kind: 'roomstate',
      channel: 'chromaticity',
      tags: { 'emote-only': '0', slow: '5' },
    });

    expect(
      parseIrcLine(
        '@badges=broadcaster/1;color=#00FFAA;display-name=HostVJ :tmi.twitch.tv USERSTATE #chromaticity',
      ),
    ).toEqual({
      kind: 'userstate',
      channel: 'chromaticity',
      displayName: 'HostVJ',
      color: '#00FFAA',
      badges: ['broadcaster'],
    });

    expect(parseIrcLine(':tmi.twitch.tv 001 justinfan12345 :Welcome, GLHF!')).toEqual({
      kind: 'welcome',
      username: 'justinfan12345',
      text: 'Welcome, GLHF!',
    });
  });

  it('returns null for blank or malformed lines and parses multi-line frames', () => {
    expect(parseIrcLine('')).toBeNull();
    expect(parseIrcLine('   \r\n')).toBeNull();
    expect(parseIrcLine('@broken-tags-only')).toBeNull();
    expect(parseIrcLine(':prefix-only')).toBeNull();
    expect(parseIrcLine(':tmi.twitch.tv PRIVMSG #missinguser :hello')).toMatchObject({
      kind: 'privmsg',
      username: 'tmi.twitch.tv',
    });

    const frame = 'PING :tmi.twitch.tv\r\n:tmi.twitch.tv 001 justinfan11111 :Welcome, GLHF!\r\n';
    const messages = parseIrcFrame(frame);
    expect(messages).toHaveLength(2);
    expect(messages[0]?.kind).toBe('ping');
    expect(messages[1]?.kind).toBe('welcome');
  });
});
