// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

import '@testing-library/jest-dom/vitest';
import { cleanup, fireEvent, render } from '@testing-library/svelte';
import { tick } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import TwitchChatDock from './TwitchChatDock.svelte';
import { twitchChatStore, type TwitchWebSocketLike } from '../stores/twitchChat.svelte';

class MockSocket implements TwitchWebSocketLike {
  readyState = 0;
  onopen: ((event: Event) => void) | null = null;
  onmessage: ((event: MessageEvent) => void) | null = null;
  onerror: ((event: Event) => void) | null = null;
  onclose: ((event: CloseEvent) => void) | null = null;
  sent: string[] = [];

  send(data: string): void {
    this.sent.push(data);
  }

  close(): void {
    this.readyState = 3;
  }

  emitOpen(): void {
    this.readyState = 1;
    this.onopen?.(new Event('open'));
  }

  emitMessage(data: string): void {
    this.onmessage?.(new MessageEvent('message', { data }));
  }
}

describe('TwitchChatDock', () => {
  let sockets: MockSocket[];

  beforeEach(() => {
    sockets = [];
    twitchChatStore.reset();
    twitchChatStore.openDock();
    twitchChatStore.setWebSocketFactory(() => {
      const ws = new MockSocket();
      sockets.push(ws);
      return ws;
    });
  });

  afterEach(() => {
    cleanup();
    twitchChatStore.reset();
    vi.restoreAllMocks();
  });

  it('connects to a channel, renders badges/messages, and exposes popout link', async () => {
    const { getByTestId, getByText } = render(TwitchChatDock);

    expect(getByTestId('twitch-chat-status')).toHaveTextContent('Offline');
    expect(getByTestId('twitch-chat-empty')).toBeInTheDocument();

    const input = getByTestId('twitch-channel-input') as HTMLInputElement;
    await fireEvent.input(input, { target: { value: 'ChromaticityStage' } });
    await fireEvent.click(getByTestId('twitch-connect-btn'));

    const ws = sockets[0];
    if (!ws) throw new Error('expected socket');
    ws.emitOpen();
    ws.emitMessage(':tmi.twitch.tv 001 justinfan55555 :Welcome, GLHF!\r\n');
    ws.emitMessage(
      '@badges=moderator/1,subscriber/6;color=#FF00AA;display-name=ClubMod;id=m1;mod=1;tmi-sent-ts=1733370001000 :clubmod!clubmod@clubmod.tmi.twitch.tv PRIVMSG #chromaticitystage :Laser sync is sick!\r\n',
    );
    await tick();

    expect(getByTestId('twitch-chat-status')).toHaveTextContent('Live');
    expect(getByText('MOD')).toBeInTheDocument();
    expect(getByText('SUB')).toBeInTheDocument();
    expect(getByText('ClubMod:')).toBeInTheDocument();
    expect(getByText('Laser sync is sick!')).toBeInTheDocument();

    const popout = getByTestId('twitch-chat-popout') as HTMLAnchorElement;
    expect(popout.href).toBe('https://www.twitch.tv/popout/chromaticitystage/chat');
  });

  it('supports signing in to reply and stops keydown propagation to global hotkeys', async () => {
    const windowKeydown = vi.fn();
    window.addEventListener('keydown', windowKeydown);

    try {
      const { getByTestId } = render(TwitchChatDock);
      await fireEvent.input(getByTestId('twitch-channel-input'), {
        target: { value: 'dj_booth' },
      });

      await fireEvent.input(getByTestId('twitch-auth-username'), {
        target: { value: 'dj_host' },
      });
      await fireEvent.input(getByTestId('twitch-auth-token'), {
        target: { value: 'tok_secret_99' },
      });
      await fireEvent.click(getByTestId('twitch-auth-reconnect'));

      const ws = sockets[0];
      if (!ws) throw new Error('expected socket');
      ws.emitOpen();
      ws.emitMessage(':tmi.twitch.tv 001 dj_host :Welcome, GLHF!\r\n');
      await tick();

      const replyInput = getByTestId('twitch-reply-input') as HTMLInputElement;
      await fireEvent.keyDown(replyInput, { key: 'b' });
      expect(windowKeydown).not.toHaveBeenCalled();

      await fireEvent.input(replyInput, { target: { value: 'Shoutout to chat!' } });
      await fireEvent.click(getByTestId('twitch-send-btn'));

      expect(ws.sent).toContain('PRIVMSG #dj_booth :Shoutout to chat!');
      expect(replyInput.value).toBe('');
    } finally {
      window.removeEventListener('keydown', windowKeydown);
    }
  });

  it('closes the dock when clicking the close button', async () => {
    const { getByTestId } = render(TwitchChatDock);
    expect(twitchChatStore.dockOpen).toBe(true);
    await fireEvent.click(getByTestId('twitch-chat-close'));
    expect(twitchChatStore.dockOpen).toBe(false);
  });
});
