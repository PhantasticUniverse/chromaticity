// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

/**
 * Twitch live chat WebSocket store and explicit connection state machine.
 *
 * Connects directly to Twitch IRC-over-WebSocket (`wss://irc-ws.chat.twitch.tv:443`)
 * with zero-OAuth read-only mode by default (`justinfan<5-digits>`), and optional
 * session-only OAuth authentication for replying from inside Chromaticity.
 *
 * Security hygiene:
 * - `channel` persists in `localStorage` (`chromaticity.twitch.channel.v1`).
 * - `authUsername` and `oauthToken` live strictly in memory + `sessionStorage`
 *   and are never written to `localStorage`, logged, or emitted in diagnostics.
 */

import { untrack } from 'svelte';

import { devSessionLogStore } from './devSessionLog.svelte';
import { registerStateMachine } from '../state/diagnostics';
import {
  formatTwitchAuthPass,
  normalizeChannelName,
  parseIrcFrame,
  type TwitchBadgeKind,
} from '../twitch/ircParser';

export const TWITCH_IRC_WS_URL = 'wss://irc-ws.chat.twitch.tv:443';
export const TWITCH_CHANNEL_STORAGE_KEY = 'chromaticity.twitch.channel.v1';
const TWITCH_SESSION_AUTH_KEY = 'chromaticity.twitch.auth.session.v1';
export const MAX_TWITCH_CHAT_MESSAGES = 200;
export const MAX_RECONNECT_ATTEMPTS = 5;
const RECONNECT_DELAYS_MS: readonly number[] = [1000, 2000, 4000, 8000, 16000];

export type TwitchChatConnectionState =
  | { readonly kind: 'disconnected' }
  | { readonly kind: 'connecting'; readonly channel: string; readonly attempt: number }
  | {
      readonly kind: 'connected';
      readonly channel: string;
      readonly authenticated: boolean;
      readonly username: string | null;
    }
  | {
      readonly kind: 'reconnecting';
      readonly channel: string;
      readonly attempt: number;
      readonly reason: string;
    }
  | { readonly kind: 'error'; readonly channel: string; readonly message: string };

export interface TwitchChatMessage {
  readonly id: string;
  readonly username: string;
  readonly displayName: string;
  readonly color: string | null;
  readonly badges: readonly TwitchBadgeKind[];
  readonly text: string;
  readonly timestampMs: number;
  readonly isAction: boolean;
  readonly isSelf: boolean;
}

export interface TwitchWebSocketLike {
  readyState: number;
  onopen: ((event: Event) => void) | null;
  onmessage: ((event: MessageEvent) => void) | null;
  onerror: ((event: Event) => void) | null;
  onclose: ((event: CloseEvent) => void) | null;
  send(data: string): void;
  close(code?: number, reason?: string): void;
}

export type TwitchWebSocketFactory = (url: string) => TwitchWebSocketLike;

const WS_OPEN = 1;

function readStorage(storage: Storage | null, key: string): string | null {
  if (!storage) return null;
  try {
    return storage.getItem(key);
  } catch {
    return null;
  }
}

function writeStorage(storage: Storage | null, key: string, value: string): void {
  if (!storage) return;
  try {
    storage.setItem(key, value);
  } catch {
    // Ignore quota/privacy-mode errors.
  }
}

function removeStorage(storage: Storage | null, key: string): void {
  if (!storage) return;
  try {
    storage.removeItem(key);
  } catch {
    // Ignore storage errors.
  }
}

function safeLocalStorage(): Storage | null {
  return typeof globalThis.localStorage !== 'undefined' ? globalThis.localStorage : null;
}

function safeSessionStorage(): Storage | null {
  return typeof globalThis.sessionStorage !== 'undefined' ? globalThis.sessionStorage : null;
}

function randomJustinfanNick(): string {
  const num = 10000 + Math.floor(Math.random() * 90000);
  return `justinfan${num}`;
}

function defaultWebSocketFactory(url: string): TwitchWebSocketLike {
  return new WebSocket(url) as unknown as TwitchWebSocketLike;
}

class TwitchChatStore {
  connection = $state<TwitchChatConnectionState>({ kind: 'disconnected' });
  channel = $state<string>('');
  authUsername = $state<string>('');
  messages = $state<readonly TwitchChatMessage[]>([]);
  dockOpen = $state<boolean>(false);
  unreadCount = $state<number>(0);

  // Kept strictly in memory + sessionStorage; never exposed in diagnostics.
  private oauthToken = '';
  private selfDisplayName: string | null = null;
  private selfColor: string | null = null;
  private selfBadges: readonly TwitchBadgeKind[] = [];

  private socket: TwitchWebSocketLike | null = null;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private generation = 0;
  private userDisconnected = false;
  private currentAttempt = 0;
  private localMsgSeq = 0;
  private wsFactory: TwitchWebSocketFactory = defaultWebSocketFactory;

  constructor() {
    this.hydrateFromStorage();
    registerStateMachine('twitchChat', () =>
      untrack(() => ({
        connectionKind: this.connection.kind,
        channel: this.channel,
        authenticated: this.isAuthenticated,
        hasSessionAuth: this.hasSessionCredentials,
        dockOpen: this.dockOpen,
        messageCount: this.messages.length,
        unreadCount: this.unreadCount,
      })),
    );
  }

  get isConnected(): boolean {
    return this.connection.kind === 'connected';
  }

  get isAuthenticated(): boolean {
    return this.connection.kind === 'connected' && this.connection.authenticated;
  }

  get hasSessionCredentials(): boolean {
    return Boolean(this.authUsername && this.oauthToken);
  }

  private hydrateFromStorage(): void {
    const savedChannel = readStorage(safeLocalStorage(), TWITCH_CHANNEL_STORAGE_KEY);
    if (savedChannel) {
      const normalized = normalizeChannelName(savedChannel);
      if (normalized) this.channel = normalized;
    }

    const rawSession = readStorage(safeSessionStorage(), TWITCH_SESSION_AUTH_KEY);
    if (rawSession) {
      try {
        const parsed = JSON.parse(rawSession) as { username?: unknown; token?: unknown };
        if (typeof parsed.username === 'string' && typeof parsed.token === 'string') {
          const user = normalizeChannelName(parsed.username);
          const token = formatTwitchAuthPass(parsed.token);
          if (user && token) {
            this.authUsername = user;
            this.oauthToken = token;
          }
        }
      } catch {
        // Ignore malformed session payload.
      }
    }
  }

  setWebSocketFactory(factory: TwitchWebSocketFactory | null): void {
    this.wsFactory = factory ?? defaultWebSocketFactory;
  }

  setChannel(rawChannel: string): string {
    const normalized = normalizeChannelName(rawChannel);
    this.channel = normalized;
    if (normalized) {
      writeStorage(safeLocalStorage(), TWITCH_CHANNEL_STORAGE_KEY, normalized);
    } else {
      removeStorage(safeLocalStorage(), TWITCH_CHANNEL_STORAGE_KEY);
    }
    return normalized;
  }

  setSessionCredentials(rawUsername: string, rawToken: string): boolean {
    const user = normalizeChannelName(rawUsername);
    const token = formatTwitchAuthPass(rawToken);
    if (!user || !token) {
      this.clearSessionCredentials();
      return false;
    }
    this.authUsername = user;
    this.oauthToken = token;
    writeStorage(
      safeSessionStorage(),
      TWITCH_SESSION_AUTH_KEY,
      JSON.stringify({ username: user, token }),
    );
    return true;
  }

  clearSessionCredentials(): void {
    this.authUsername = '';
    this.oauthToken = '';
    this.selfDisplayName = null;
    this.selfColor = null;
    this.selfBadges = [];
    removeStorage(safeSessionStorage(), TWITCH_SESSION_AUTH_KEY);
  }

  openDock(): void {
    this.dockOpen = true;
    this.unreadCount = 0;
  }

  closeDock(): void {
    this.dockOpen = false;
  }

  toggleDock(): void {
    if (this.dockOpen) {
      this.closeDock();
    } else {
      this.openDock();
    }
  }

  clearMessages(): void {
    this.messages = [];
    this.unreadCount = 0;
  }

  connect(rawChannel?: string): boolean {
    const target = rawChannel !== undefined ? this.setChannel(rawChannel) : this.channel;
    if (!target) {
      this.connection = {
        kind: 'error',
        channel: '',
        message: 'Enter a valid Twitch channel name (1–25 letters, numbers, or underscores).',
      };
      devSessionLogStore.record(
        'chat',
        'chat.error',
        { channel: '', authenticated: this.hasSessionCredentials, attempt: 0 },
        'error',
      );
      return false;
    }

    this.teardownSocketAndTimer();
    this.userDisconnected = false;
    this.currentAttempt = 1;
    this.messages = [];
    this.unreadCount = 0;
    this.openSocket(target, 1);
    return true;
  }

  disconnect(): void {
    const prevChannel = this.channel;
    const prevAuthenticated = this.isAuthenticated;
    const wasActive = this.connection.kind !== 'disconnected';
    this.userDisconnected = true;
    this.currentAttempt = 0;
    this.teardownSocketAndTimer();
    this.connection = { kind: 'disconnected' };
    if (wasActive) {
      devSessionLogStore.record('chat', 'chat.disconnected', {
        channel: prevChannel,
        authenticated: prevAuthenticated,
        attempt: 0,
      });
    }
  }

  sendMessage(rawText: string): boolean {
    if (this.connection.kind !== 'connected' || !this.connection.authenticated) {
      return false;
    }
    if (!this.socket || this.socket.readyState !== WS_OPEN) {
      return false;
    }
    // Strip CR/LF to prevent IRC command injection.
    const text = rawText.replace(/[\r\n]+/g, ' ').trim();
    if (!text) return false;

    const channel = this.connection.channel;
    this.socket.send(`PRIVMSG #${channel} :${text}`);

    const username = this.connection.username ?? this.authUsername;
    this.localMsgSeq += 1;
    this.appendMessage({
      id: `local-${Date.now()}-${this.localMsgSeq}`,
      username,
      displayName: this.selfDisplayName ?? username,
      color: this.selfColor,
      badges: this.selfBadges,
      text,
      timestampMs: Date.now(),
      isAction: false,
      isSelf: true,
    });
    return true;
  }

  reset(): void {
    this.userDisconnected = true;
    this.currentAttempt = 0;
    this.teardownSocketAndTimer();
    this.connection = { kind: 'disconnected' };
    this.channel = '';
    this.messages = [];
    this.dockOpen = false;
    this.unreadCount = 0;
    this.localMsgSeq = 0;
    this.clearSessionCredentials();
    removeStorage(safeLocalStorage(), TWITCH_CHANNEL_STORAGE_KEY);
    this.wsFactory = defaultWebSocketFactory;
  }

  private teardownSocketAndTimer(): void {
    this.generation += 1;
    if (this.reconnectTimer !== null) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    const existing = this.socket;
    this.socket = null;
    if (existing) {
      existing.onopen = null;
      existing.onmessage = null;
      existing.onerror = null;
      existing.onclose = null;
      try {
        existing.close(1000, 'client disconnect');
      } catch {
        // Ignore already-closed sockets.
      }
    }
  }

  private openSocket(channel: string, attempt: number): void {
    const gen = ++this.generation;
    const authenticated = this.hasSessionCredentials;
    const authUser = authenticated ? this.authUsername : null;
    const authPass = authenticated ? this.oauthToken : 'SCHMOOPIIE';
    const nick = authUser ?? randomJustinfanNick();

    this.connection = { kind: 'connecting', channel, attempt };

    let ws: TwitchWebSocketLike;
    try {
      ws = this.wsFactory(TWITCH_IRC_WS_URL);
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Unable to open WebSocket connection';
      this.connection = { kind: 'error', channel, message };
      devSessionLogStore.record('chat', 'chat.error', { channel, authenticated, attempt }, 'error');
      return;
    }

    this.socket = ws;

    ws.onopen = () => {
      if (gen !== this.generation) return;
      ws.send('CAP REQ :twitch.tv/tags twitch.tv/commands');
      ws.send(`PASS ${authPass}`);
      ws.send(`NICK ${nick}`);
      ws.send(`JOIN #${channel}`);
    };

    ws.onmessage = (event: MessageEvent) => {
      if (gen !== this.generation) return;
      const raw = typeof event.data === 'string' ? event.data : '';
      if (!raw) return;

      for (const parsed of parseIrcFrame(raw)) {
        if (parsed.kind === 'ping') {
          ws.send(`PONG :${parsed.payload || 'tmi.twitch.tv'}`);
        } else if (parsed.kind === 'welcome' || parsed.kind === 'roomstate') {
          this.currentAttempt = 0;
          if (this.connection.kind !== 'connected' || this.connection.channel !== channel) {
            this.connection = {
              kind: 'connected',
              channel,
              authenticated,
              username: authUser,
            };
            devSessionLogStore.record('chat', 'chat.connected', {
              channel,
              authenticated,
              attempt,
            });
          }
        } else if (parsed.kind === 'userstate') {
          this.selfDisplayName = parsed.displayName;
          this.selfColor = parsed.color;
          this.selfBadges = parsed.badges;
        } else if (parsed.kind === 'notice') {
          const lower = parsed.text.toLowerCase();
          if (
            lower.includes('login authentication failed') ||
            lower.includes('improperly formatted auth') ||
            lower.includes('login unsuccessful')
          ) {
            this.userDisconnected = true;
            this.teardownSocketAndTimer();
            this.connection = {
              kind: 'error',
              channel,
              message: parsed.text || 'Twitch authentication failed.',
            };
            devSessionLogStore.record(
              'chat',
              'chat.error',
              { channel, authenticated, attempt },
              'error',
            );
            return;
          }
        } else if (parsed.kind === 'privmsg') {
          this.appendMessage({
            id: parsed.id,
            username: parsed.username,
            displayName: parsed.displayName,
            color: parsed.color,
            badges: parsed.badges,
            text: parsed.text,
            timestampMs: parsed.timestampMs,
            isAction: parsed.isAction,
            isSelf: authenticated && authUser !== null && parsed.username === authUser,
          });
        }
      }
    };

    ws.onerror = () => {
      // Browser WebSockets always follow onerror with onclose; let onclose drive reconnects.
    };

    ws.onclose = (event: CloseEvent) => {
      if (gen !== this.generation) return;
      this.socket = null;
      if (this.userDisconnected) {
        this.connection = { kind: 'disconnected' };
        devSessionLogStore.record('chat', 'chat.disconnected', {
          channel,
          authenticated,
          attempt: 0,
        });
        return;
      }

      const nextAttempt = this.currentAttempt + 1;
      const reason =
        event.reason || (event.code ? `Connection closed (${event.code})` : 'Disconnected');
      if (nextAttempt > MAX_RECONNECT_ATTEMPTS) {
        this.connection = {
          kind: 'error',
          channel,
          message: `Lost connection after ${MAX_RECONNECT_ATTEMPTS} retries (${reason}).`,
        };
        devSessionLogStore.record(
          'chat',
          'chat.error',
          { channel, authenticated, attempt: nextAttempt },
          'error',
        );
        return;
      }

      this.currentAttempt = nextAttempt;
      this.connection = {
        kind: 'reconnecting',
        channel,
        attempt: nextAttempt,
        reason,
      };
      devSessionLogStore.record(
        'chat',
        'chat.reconnecting',
        { channel, authenticated, attempt: nextAttempt },
        'warn',
      );
      const delayMs = RECONNECT_DELAYS_MS[nextAttempt - 1] ?? 16000;
      this.reconnectTimer = setTimeout(() => {
        if (gen !== this.generation || this.userDisconnected) return;
        this.reconnectTimer = null;
        this.openSocket(channel, nextAttempt);
      }, delayMs);
    };
  }

  private appendMessage(msg: TwitchChatMessage): void {
    const next = [...this.messages, msg];
    this.messages =
      next.length > MAX_TWITCH_CHAT_MESSAGES
        ? next.slice(next.length - MAX_TWITCH_CHAT_MESSAGES)
        : next;
    if (!this.dockOpen && !msg.isSelf) {
      this.unreadCount += 1;
    }
  }
}

export const twitchChatStore = new TwitchChatStore();
