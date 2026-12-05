<!--
SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
SPDX-FileCopyrightText: 2026 Chromaticity
-->

<script lang="ts">
  import { untrack } from 'svelte';

  import { twitchChatStore } from '../stores/twitchChat.svelte';
  import { normalizeChannelName, type TwitchBadgeKind } from '../twitch/ircParser';

  const BADGE_LABELS: Readonly<Record<TwitchBadgeKind, string>> = {
    broadcaster: 'HOST',
    moderator: 'MOD',
    vip: 'VIP',
    subscriber: 'SUB',
  };

  let channelInput = $state(twitchChatStore.channel);
  let authUserInput = $state(twitchChatStore.authUsername);
  let authTokenInput = $state('');
  let replyInput = $state('');
  let authError = $state<string | null>(null);
  let logEl = $state<HTMLDivElement | null>(null);
  let pinnedToBottom = $state(true);

  const connection = $derived(twitchChatStore.connection);
  const messages = $derived(twitchChatStore.messages);
  const isActiveConnection = $derived(
    connection.kind === 'connected' ||
      connection.kind === 'connecting' ||
      connection.kind === 'reconnecting',
  );
  const isAuthenticated = $derived(twitchChatStore.isAuthenticated);

  const normalizedChannel = $derived(normalizeChannelName(channelInput) || twitchChatStore.channel);
  const popoutUrl = $derived(
    normalizedChannel ? `https://www.twitch.tv/popout/${normalizedChannel}/chat` : null,
  );

  const statusLabel = $derived.by(() => {
    switch (connection.kind) {
      case 'connected':
        return 'Live';
      case 'connecting':
        return 'Connecting';
      case 'reconnecting':
        return 'Reconnecting';
      case 'error':
        return 'Offline';
      case 'disconnected':
        return 'Offline';
    }
  });

  const statusTone = $derived.by(() => {
    switch (connection.kind) {
      case 'connected':
        return 'live';
      case 'connecting':
      case 'reconnecting':
        return 'warn';
      case 'error':
        return 'error';
      case 'disconnected':
        return 'off';
    }
  });

  // Keep local channel input synchronized if store channel changes externally.
  $effect(() => {
    const storeChannel = twitchChatStore.channel;
    untrack(() => {
      if (storeChannel && !channelInput) {
        channelInput = storeChannel;
      }
    });
  });

  // Auto-scroll to bottom when new messages arrive unless user scrolled up.
  $effect(() => {
    const count = messages.length;
    untrack(() => {
      if (count > 0 && pinnedToBottom && logEl) {
        logEl.scrollTop = logEl.scrollHeight;
      }
    });
  });

  function formatTimestamp(ms: number): string {
    const date = new Date(ms);
    const hours = String(date.getHours()).padStart(2, '0');
    const mins = String(date.getMinutes()).padStart(2, '0');
    return `${hours}:${mins}`;
  }

  function handleLogScroll(): void {
    if (!logEl) return;
    const distanceFromBottom = logEl.scrollHeight - logEl.scrollTop - logEl.clientHeight;
    pinnedToBottom = distanceFromBottom <= 28;
  }

  function stopHotkeyLeak(event: KeyboardEvent): void {
    event.stopPropagation();
  }

  function handleChannelSubmit(event: SubmitEvent): void {
    event.preventDefault();
    if (isActiveConnection) {
      twitchChatStore.disconnect();
      return;
    }
    const target = channelInput.trim();
    if (twitchChatStore.connect(target)) {
      channelInput = twitchChatStore.channel;
    }
  }

  function handleAuthSubmit(event: SubmitEvent): void {
    event.preventDefault();
    authError = null;
    const ok = twitchChatStore.setSessionCredentials(authUserInput, authTokenInput);
    if (!ok) {
      authError = 'Enter a valid Twitch username and OAuth token.';
      return;
    }
    // Clear raw token from component input state once stored in session memory.
    authTokenInput = '';
    const target = channelInput.trim() || twitchChatStore.channel;
    if (target) {
      twitchChatStore.connect(target);
      channelInput = twitchChatStore.channel;
    }
  }

  function handleSignOut(): void {
    twitchChatStore.clearSessionCredentials();
    if (twitchChatStore.channel) {
      twitchChatStore.connect(twitchChatStore.channel);
    }
  }

  function handleReplySubmit(event: SubmitEvent): void {
    event.preventDefault();
    const text = replyInput.trim();
    if (!text) return;
    if (twitchChatStore.sendMessage(text)) {
      replyInput = '';
      pinnedToBottom = true;
    }
  }
</script>

<aside class="twitch-dock" aria-label="Twitch chat" data-testid="twitch-chat-dock">
  <header class="twitch-dock__header">
    <div class="twitch-dock__title-row">
      <span class="twitch-dock__title">TWITCH CHAT</span>
      <span
        class="twitch-dock__status twitch-dock__status--{statusTone}"
        data-testid="twitch-chat-status"
        role="status"
      >
        <span class="twitch-dock__status-dot" aria-hidden="true"></span>
        {statusLabel}
      </span>
    </div>
    <div class="twitch-dock__header-actions">
      {#if popoutUrl}
        <a
          class="twitch-dock__popout"
          href={popoutUrl}
          target="_blank"
          rel="noopener noreferrer"
          data-testid="twitch-chat-popout"
          title="Open Twitch chat popout in browser"
        >
          Popout
        </a>
      {/if}
      <button
        type="button"
        class="twitch-dock__close"
        aria-label="Close Twitch chat dock"
        data-testid="twitch-chat-close"
        onclick={() => twitchChatStore.closeDock()}
      >
        ×
      </button>
    </div>
  </header>

  <form class="twitch-dock__channel-bar" onsubmit={handleChannelSubmit}>
    <input
      type="text"
      class="twitch-dock__input"
      placeholder="channel name or twitch.tv/..."
      aria-label="Twitch channel name"
      data-testid="twitch-channel-input"
      autocomplete="off"
      spellcheck="false"
      bind:value={channelInput}
      onkeydown={stopHotkeyLeak}
    />
    <button
      type="submit"
      class="twitch-dock__btn"
      class:twitch-dock__btn--danger={isActiveConnection}
      data-testid="twitch-connect-btn"
    >
      {isActiveConnection ? 'Disconnect' : 'Connect'}
    </button>
  </form>

  {#if connection.kind === 'error'}
    <div class="twitch-dock__error" role="alert" data-testid="twitch-chat-error">
      {connection.message}
    </div>
  {:else if connection.kind === 'reconnecting'}
    <div class="twitch-dock__notice" role="status">
      Reconnecting (attempt {connection.attempt})… {connection.reason}
    </div>
  {/if}

  <div
    class="twitch-dock__log"
    role="log"
    aria-live="polite"
    aria-label="Twitch chat messages"
    data-testid="twitch-chat-log"
    bind:this={logEl}
    onscroll={handleLogScroll}
  >
    {#if messages.length === 0}
      <div class="twitch-dock__empty" data-testid="twitch-chat-empty">
        {#if connection.kind === 'connected'}
          <p class="twitch-dock__empty-title">Connected to #{connection.channel}</p>
          <p class="twitch-dock__empty-copy">
            Waiting for live messages.
            {connection.authenticated
              ? `Signed in as ${connection.username}.`
              : 'Read-only mode active (zero-OAuth).'}
          </p>
        {:else}
          <p class="twitch-dock__empty-title">Read-only Twitch Chat</p>
          <p class="twitch-dock__empty-copy">
            Enter a channel name above to watch live chat without OAuth or leaving Chromaticity.
          </p>
        {/if}
      </div>
    {:else}
      {#each messages as msg (msg.id)}
        <div
          class="twitch-dock__msg"
          class:twitch-dock__msg--self={msg.isSelf}
          class:twitch-dock__msg--action={msg.isAction}
          data-testid="twitch-chat-msg"
        >
          <span class="twitch-dock__time">{formatTimestamp(msg.timestampMs)}</span>
          {#each msg.badges as badge (badge)}
            <span class="twitch-dock__badge twitch-dock__badge--{badge}">
              {BADGE_LABELS[badge]}
            </span>
          {/each}
          <span class="twitch-dock__author" style:color={msg.color ?? 'var(--color-primary)'}>
            {msg.displayName}{#if !msg.isAction}:{/if}
          </span>
          <span class="twitch-dock__text">{msg.text}</span>
        </div>
      {/each}
    {/if}
  </div>

  <footer class="twitch-dock__footer">
    {#if isAuthenticated}
      <form class="twitch-dock__reply-form" onsubmit={handleReplySubmit}>
        <input
          type="text"
          class="twitch-dock__input"
          placeholder="Send a message…"
          aria-label="Send Twitch chat message"
          data-testid="twitch-reply-input"
          autocomplete="off"
          bind:value={replyInput}
          onkeydown={stopHotkeyLeak}
        />
        <button
          type="submit"
          class="twitch-dock__btn twitch-dock__btn--primary"
          data-testid="twitch-send-btn"
        >
          Send
        </button>
      </form>
      <div class="twitch-dock__auth-bar">
        <span class="twitch-dock__auth-user">Replying as {twitchChatStore.authUsername}</span>
        <button
          type="button"
          class="twitch-dock__link-btn"
          data-testid="twitch-signout-btn"
          onclick={handleSignOut}
        >
          Read-only
        </button>
      </div>
    {:else}
      <details class="twitch-dock__auth-details" data-testid="twitch-auth-details">
        <summary class="twitch-dock__auth-summary">Sign in to reply</summary>
        <form class="twitch-dock__auth-form" onsubmit={handleAuthSubmit}>
          <input
            type="text"
            class="twitch-dock__input"
            placeholder="Twitch username"
            aria-label="Twitch username"
            data-testid="twitch-auth-username"
            autocomplete="username"
            bind:value={authUserInput}
            onkeydown={stopHotkeyLeak}
          />
          <input
            type="password"
            class="twitch-dock__input"
            placeholder="OAuth token (oauth:...)"
            aria-label="Twitch OAuth token"
            data-testid="twitch-auth-token"
            autocomplete="off"
            bind:value={authTokenInput}
            onkeydown={stopHotkeyLeak}
          />
          {#if authError}
            <p class="twitch-dock__auth-error" role="alert">{authError}</p>
          {/if}
          <div class="twitch-dock__auth-actions">
            <span class="twitch-dock__auth-note">Stored in session memory only.</span>
            <button
              type="submit"
              class="twitch-dock__btn twitch-dock__btn--primary"
              data-testid="twitch-auth-reconnect"
            >
              Reconnect
            </button>
          </div>
        </form>
      </details>
    {/if}
  </footer>
</aside>

<style>
  .twitch-dock {
    display: flex;
    flex-direction: column;
    min-height: 0;
    height: 100%;
    background: var(--color-bg-1);
    border-left: 1px solid var(--color-line-2);
    color: var(--color-text-0);
    font-family: var(--font-family-sans);
    overflow: hidden;
  }

  .twitch-dock__header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-xs);
    padding: var(--space-xs) var(--space-sm);
    background: var(--color-bg-2);
    border-bottom: 1px solid var(--color-line-1);
    flex-shrink: 0;
  }

  .twitch-dock__title-row {
    display: flex;
    align-items: center;
    gap: var(--space-xs);
    min-width: 0;
  }

  .twitch-dock__title {
    font-family: var(--font-family-mono);
    font-size: 11px;
    font-weight: 700;
    letter-spacing: 0.08em;
    color: var(--color-text-1);
    white-space: nowrap;
  }

  .twitch-dock__status {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 2px 6px;
    border-radius: var(--radius-xs);
    font-family: var(--font-family-mono);
    font-size: 10px;
    font-weight: 600;
    letter-spacing: 0.04em;
    text-transform: uppercase;
    border: 1px solid var(--color-line-2);
    background: var(--color-bg-1);
    color: var(--color-text-2);
  }

  .twitch-dock__status-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: currentColor;
  }

  .twitch-dock__status--live {
    border-color: var(--color-primary);
    color: var(--color-primary);
  }

  .twitch-dock__status--warn {
    border-color: var(--color-warning, #f59e0b);
    color: var(--color-warning, #f59e0b);
  }

  .twitch-dock__status--error {
    border-color: var(--color-danger, #ef4444);
    color: var(--color-danger, #ef4444);
  }

  .twitch-dock__header-actions {
    display: flex;
    align-items: center;
    gap: var(--space-xs);
    flex-shrink: 0;
  }

  .twitch-dock__popout {
    font-family: var(--font-family-mono);
    font-size: 10px;
    color: var(--color-text-2);
    text-decoration: none;
    padding: 2px 6px;
    border: 1px solid var(--color-line-2);
    border-radius: var(--radius-xs);
  }

  .twitch-dock__popout:hover {
    color: var(--color-text-0);
    border-color: var(--color-primary);
  }

  .twitch-dock__close {
    background: transparent;
    border: none;
    color: var(--color-text-2);
    cursor: pointer;
    font-size: 16px;
    line-height: 1;
    padding: 2px 4px;
  }

  .twitch-dock__close:hover {
    color: var(--color-text-0);
  }

  .twitch-dock__channel-bar {
    display: flex;
    gap: var(--space-xs);
    padding: var(--space-xs) var(--space-sm);
    background: var(--color-bg-1);
    border-bottom: 1px solid var(--color-line-1);
    flex-shrink: 0;
  }

  .twitch-dock__input {
    flex: 1;
    min-width: 0;
    height: 28px;
    padding: 0 var(--space-xs);
    background: var(--color-bg-2);
    border: 1px solid var(--color-line-2);
    border-radius: var(--radius-xs);
    color: var(--color-text-0);
    font-family: var(--font-family-mono);
    font-size: 11px;
  }

  .twitch-dock__input:focus {
    outline: none;
    border-color: var(--color-primary);
  }

  .twitch-dock__btn {
    height: 28px;
    padding: 0 var(--space-sm);
    background: var(--color-bg-2);
    border: 1px solid var(--color-line-2);
    border-radius: var(--radius-xs);
    color: var(--color-text-0);
    font-family: var(--font-family-mono);
    font-size: 11px;
    font-weight: 600;
    cursor: pointer;
    white-space: nowrap;
  }

  .twitch-dock__btn:hover {
    border-color: var(--color-primary);
  }

  .twitch-dock__btn--primary {
    background: var(--color-primary);
    border-color: var(--color-primary);
    color: #0b0c10;
  }

  .twitch-dock__btn--danger {
    border-color: var(--color-danger, #ef4444);
    color: var(--color-danger, #ef4444);
  }

  .twitch-dock__error,
  .twitch-dock__notice {
    padding: var(--space-xs) var(--space-sm);
    font-size: 11px;
    border-bottom: 1px solid var(--color-line-1);
    flex-shrink: 0;
  }

  .twitch-dock__error {
    background: color-mix(in srgb, var(--color-danger, #ef4444) 14%, var(--color-bg-1));
    color: var(--color-text-0);
  }

  .twitch-dock__notice {
    background: var(--color-bg-2);
    color: var(--color-text-2);
    font-family: var(--font-family-mono);
  }

  .twitch-dock__log {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: var(--space-sm);
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .twitch-dock__empty {
    margin: auto 0;
    padding: var(--space-md);
    text-align: center;
    color: var(--color-text-2);
  }

  .twitch-dock__empty-title {
    margin: 0 0 var(--space-xs);
    font-family: var(--font-family-mono);
    font-size: 11px;
    font-weight: 700;
    color: var(--color-text-1);
    text-transform: uppercase;
    letter-spacing: 0.06em;
  }

  .twitch-dock__empty-copy {
    margin: 0;
    font-size: 12px;
    line-height: 1.45;
  }

  .twitch-dock__msg {
    font-size: 12px;
    line-height: 1.45;
    word-break: break-word;
  }

  .twitch-dock__msg--self {
    padding: 2px 4px;
    border-radius: var(--radius-xs);
    background: color-mix(in srgb, var(--color-primary) 10%, transparent);
  }

  .twitch-dock__msg--action .twitch-dock__text {
    font-style: italic;
    color: var(--color-text-1);
  }

  .twitch-dock__time {
    font-family: var(--font-family-mono);
    font-size: 10px;
    color: var(--color-text-2);
    margin-right: 4px;
  }

  .twitch-dock__badge {
    display: inline-block;
    padding: 1px 4px;
    margin-right: 4px;
    border-radius: 3px;
    font-family: var(--font-family-mono);
    font-size: 9px;
    font-weight: 700;
    letter-spacing: 0.04em;
    vertical-align: middle;
  }

  .twitch-dock__badge--broadcaster {
    background: #dc2626;
    color: #ffffff;
  }

  .twitch-dock__badge--moderator {
    background: #16a34a;
    color: #052e16;
  }

  .twitch-dock__badge--vip {
    background: #db2777;
    color: #ffffff;
  }

  .twitch-dock__badge--subscriber {
    background: #7c3aed;
    color: #ffffff;
  }

  .twitch-dock__author {
    font-weight: 700;
    margin-right: 4px;
  }

  .twitch-dock__text {
    color: var(--color-text-0);
  }

  .twitch-dock__footer {
    padding: var(--space-xs) var(--space-sm);
    background: var(--color-bg-2);
    border-top: 1px solid var(--color-line-1);
    flex-shrink: 0;
  }

  .twitch-dock__reply-form {
    display: flex;
    gap: var(--space-xs);
  }

  .twitch-dock__auth-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    margin-top: 4px;
    font-family: var(--font-family-mono);
    font-size: 10px;
    color: var(--color-text-2);
  }

  .twitch-dock__link-btn {
    background: transparent;
    border: none;
    color: var(--color-text-2);
    font-family: var(--font-family-mono);
    font-size: 10px;
    cursor: pointer;
    text-decoration: underline;
    padding: 0;
  }

  .twitch-dock__link-btn:hover {
    color: var(--color-text-0);
  }

  .twitch-dock__auth-details {
    font-size: 11px;
  }

  .twitch-dock__auth-summary {
    cursor: pointer;
    font-family: var(--font-family-mono);
    font-size: 11px;
    color: var(--color-text-1);
    user-select: none;
  }

  .twitch-dock__auth-form {
    display: flex;
    flex-direction: column;
    gap: var(--space-xs);
    margin-top: var(--space-xs);
  }

  .twitch-dock__auth-actions {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-xs);
  }

  .twitch-dock__auth-note {
    font-size: 10px;
    color: var(--color-text-2);
  }

  .twitch-dock__auth-error {
    margin: 0;
    font-size: 11px;
    color: var(--color-danger, #ef4444);
  }
</style>
