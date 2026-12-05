// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { devSessionLogStore } from './devSessionLog.svelte';
import {
  MAX_TWITCH_CHAT_MESSAGES,
  TWITCH_CHANNEL_STORAGE_KEY,
  twitchChatStore,
  type TwitchWebSocketLike,
} from './twitchChat.svelte';
import { inspectAllStateMachines } from '../state/diagnostics';

class FakeWebSocket implements TwitchWebSocketLike {
  readyState = 0;
  onopen: ((event: Event) => void) | null = null;
  onmessage: ((event: MessageEvent) => void) | null = null;
  onerror: ((event: Event) => void) | null = null;
  onclose: ((event: CloseEvent) => void) | null = null;
  sent: string[] = [];
  closed = false;

  send(data: string): void {
    this.sent.push(data);
  }

  close(): void {
    this.closed = true;
    this.readyState = 3;
  }

  emitOpen(): void {
    this.readyState = 1;
    this.onopen?.(new Event('open'));
  }

  emitMessage(data: string): void {
    this.onmessage?.(new MessageEvent('message', { data }));
  }

  emitClose(code = 1006, reason = 'network drop'): void {
    this.readyState = 3;
    this.onclose?.({ code, reason } as CloseEvent);
  }
}

describe('twitchChatStore', () => {
  let sockets: FakeWebSocket[];

  beforeEach(() => {
    vi.useFakeTimers();
    sockets = [];
    twitchChatStore.reset();
    twitchChatStore.setWebSocketFactory(() => {
      const ws = new FakeWebSocket();
      sockets.push(ws);
      return ws;
    });
  });

  afterEach(() => {
    twitchChatStore.reset();
    devSessionLogStore.reset();
    vi.useRealTimers();
  });

  it('connects anonymously in read-only mode, responds to PING, and buffers PRIVMSG', () => {
    expect(twitchChatStore.connect('https://twitch.tv/ChromaticityLive')).toBe(true);
    expect(twitchChatStore.channel).toBe('chromaticitylive');
    expect(localStorage.getItem(TWITCH_CHANNEL_STORAGE_KEY)).toBe('chromaticitylive');
    expect(twitchChatStore.connection).toEqual({
      kind: 'connecting',
      channel: 'chromaticitylive',
      attempt: 1,
    });

    const ws = sockets[0];
    if (!ws) throw new Error('expected socket');
    ws.emitOpen();

    expect(ws.sent[0]).toBe('CAP REQ :twitch.tv/tags twitch.tv/commands');
    expect(ws.sent[1]).toBe('PASS SCHMOOPIIE');
    expect(ws.sent[2]).toMatch(/^NICK justinfan\d{5}$/);
    expect(ws.sent[3]).toBe('JOIN #chromaticitylive');

    ws.emitMessage(':tmi.twitch.tv 001 justinfan12345 :Welcome, GLHF!\r\n');
    expect(twitchChatStore.connection).toEqual({
      kind: 'connected',
      channel: 'chromaticitylive',
      authenticated: false,
      username: null,
    });

    ws.emitMessage('PING :tmi.twitch.tv\r\n');
    expect(ws.sent[4]).toBe('PONG :tmi.twitch.tv');

    // Dock is closed, so incoming messages increment unreadCount.
    ws.emitMessage(
      '@badges=moderator/1;color=#00FF88;display-name=ModAlex;id=m1;mod=1;tmi-sent-ts=1733370001000 :modalex!modalex@modalex.tmi.twitch.tv PRIVMSG #chromaticitylive :Awesome visuals!\r\n',
    );
    expect(twitchChatStore.messages).toHaveLength(1);
    expect(twitchChatStore.messages[0]).toMatchObject({
      id: 'm1',
      displayName: 'ModAlex',
      badges: ['moderator'],
      text: 'Awesome visuals!',
      isSelf: false,
    });
    expect(twitchChatStore.unreadCount).toBe(1);

    // Read-only cannot send messages.
    expect(twitchChatStore.sendMessage('hello')).toBe(false);

    // Opening the dock resets unreadCount.
    twitchChatStore.openDock();
    expect(twitchChatStore.dockOpen).toBe(true);
    expect(twitchChatStore.unreadCount).toBe(0);
  });

  it('authenticates with session credentials, sends PRIVMSG, and never leaks tokens', () => {
    expect(twitchChatStore.setSessionCredentials('DJ_Host', 'supersecret123')).toBe(true);
    // Token must NEVER appear in localStorage or diagnostics.
    expect(JSON.stringify(localStorage)).not.toContain('supersecret123');
    const diagnostics = inspectAllStateMachines();
    expect(JSON.stringify(diagnostics.twitchChat)).not.toContain('supersecret123');
    expect(diagnostics.twitchChat).toMatchObject({
      hasSessionAuth: true,
    });

    twitchChatStore.connect('stagechannel');
    const ws = sockets[0];
    if (!ws) throw new Error('expected socket');
    ws.emitOpen();

    expect(ws.sent[1]).toBe('PASS oauth:supersecret123');
    expect(ws.sent[2]).toBe('NICK dj_host');

    ws.emitMessage(':tmi.twitch.tv 001 dj_host :Welcome, GLHF!\r\n');
    expect(twitchChatStore.isAuthenticated).toBe(true);

    expect(twitchChatStore.sendMessage('Next track dropping!\r\nPRIVMSG #evil :injected')).toBe(
      true,
    );
    expect(ws.sent[4]).toBe('PRIVMSG #stagechannel :Next track dropping! PRIVMSG #evil :injected');
    expect(twitchChatStore.messages).toHaveLength(1);
    expect(twitchChatStore.messages[0]).toMatchObject({
      username: 'dj_host',
      isSelf: true,
    });
  });

  it('auto-reconnects with exponential backoff and ignores stale socket callbacks', () => {
    twitchChatStore.connect('live_vj');
    const first = sockets[0];
    if (!first) throw new Error('expected socket');
    first.emitOpen();
    first.emitMessage(':tmi.twitch.tv 001 justinfan11111 :Welcome, GLHF!\r\n');

    first.emitClose(1006, 'dropped');
    expect(twitchChatStore.connection).toEqual({
      kind: 'reconnecting',
      channel: 'live_vj',
      attempt: 1,
      reason: 'dropped',
    });

    vi.advanceTimersByTime(1000);
    expect(sockets).toHaveLength(2);
    expect(twitchChatStore.connection).toEqual({
      kind: 'connecting',
      channel: 'live_vj',
      attempt: 1,
    });

    // Stale callback from first socket must not corrupt state.
    first.emitClose(1006, 'stale');
    expect(twitchChatStore.connection.kind).toBe('connecting');

    // Explicit disconnect stops reconnect attempts.
    twitchChatStore.disconnect();
    expect(twitchChatStore.connection).toEqual({ kind: 'disconnected' });
    vi.advanceTimersByTime(30_000);
    expect(sockets).toHaveLength(2);
  });

  it('caps message buffer at MAX_TWITCH_CHAT_MESSAGES', () => {
    twitchChatStore.openDock();
    twitchChatStore.connect('busy_room');
    const ws = sockets[0];
    if (!ws) throw new Error('expected socket');
    ws.emitOpen();
    ws.emitMessage(':tmi.twitch.tv 001 justinfan11111 :Welcome, GLHF!\r\n');

    for (let i = 0; i < MAX_TWITCH_CHAT_MESSAGES + 25; i += 1) {
      ws.emitMessage(
        `@id=m-${i};tmi-sent-ts=${1733370000000 + i} :user${i}!user${i}@user${i}.tmi.twitch.tv PRIVMSG #busy_room :msg ${i}\r\n`,
      );
    }

    expect(twitchChatStore.messages).toHaveLength(MAX_TWITCH_CHAT_MESSAGES);
    expect(twitchChatStore.messages[0]?.id).toBe('m-25');
    expect(twitchChatStore.messages[MAX_TWITCH_CHAT_MESSAGES - 1]?.id).toBe(
      `m-${MAX_TWITCH_CHAT_MESSAGES + 24}`,
    );
  });

  it('records chat lifecycle events in devSessionLogStore without leaking OAuth tokens', () => {
    devSessionLogStore.enable();
    const secretToken = 'oauth:super_secret_chat_token_999';
    twitchChatStore.setSessionCredentials('dj_chrome', secretToken);

    twitchChatStore.connect('dj_chrome');
    const ws = sockets[0];
    if (!ws) throw new Error('expected socket');
    ws.emitOpen();
    ws.emitMessage(':tmi.twitch.tv 001 dj_chrome :Welcome, GLHF!\r\n');
    ws.emitClose(1006, 'network drop');
    twitchChatStore.disconnect();

    const chatEntries = devSessionLogStore.entries.filter((entry) => entry.category === 'chat');
    expect(chatEntries.map((entry) => entry.event)).toEqual([
      'chat.connected',
      'chat.reconnecting',
      'chat.disconnected',
    ]);
    expect(JSON.stringify(chatEntries)).not.toContain(secretToken);
  });
});
