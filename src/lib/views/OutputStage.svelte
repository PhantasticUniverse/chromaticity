<!--
SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
SPDX-FileCopyrightText: 2026 Chromaticity
-->

<script lang="ts">
  import { onDestroy, onMount } from 'svelte';

  import { toggleOutputFullscreen } from '../ipc/output';
  import { loadedSceneStore } from '../stores/loadedScene.svelte';
  import { stageFxStore } from '../stores/stageFx.svelte';
  import {
    sceneKindFromMetadata,
    sceneSeedFromMetadata,
  } from '../widgets/scene-kind-from-metadata';
  import SceneCanvas from '../widgets/SceneCanvas.svelte';

  // Milestone 1b: in native mode a GPU surface covers this page and draws
  // the picture (including blackout / strobe); the page only keeps the
  // keyboard, double-click and cursor handling, and renders nothing.
  const isNative =
    typeof window !== 'undefined' &&
    new URLSearchParams(window.location.search).get('native') === '1';

  let isFullscreen = $state(false);
  let mirrorCanvasEl = $state<HTMLCanvasElement | null>(null);
  let mirrorActive = $state(false);
  let programChannel: BroadcastChannel | null = null;
  let mirrorIdleTimer: ReturnType<typeof setTimeout> | null = null;
  let hydratePollTimer: ReturnType<typeof setInterval> | null = null;

  // Blackout / strobe follow the shell's state, not this window's copy of
  // the main window's store (which nothing in this window ever changed).
  let stopStageFx: (() => void) | null = null;

  onMount(() => {
    if (isNative) return;
    stopStageFx = stageFxStore.start();
    void loadedSceneStore.hydrate();
    hydratePollTimer = setInterval(() => {
      void loadedSceneStore.hydrate();
    }, 2000);

    if (typeof BroadcastChannel === 'undefined') return;
    try {
      programChannel = new BroadcastChannel('chromaticity-stage-program');
      programChannel.onmessage = (ev: MessageEvent) => {
        const data = ev.data as { readonly bitmap?: ImageBitmap; readonly clear?: boolean } | null;
        if (!data) return;
        if (data.clear) {
          mirrorActive = false;
          return;
        }
        if (data.bitmap && mirrorCanvasEl) {
          if (mirrorCanvasEl.width !== data.bitmap.width) {
            mirrorCanvasEl.width = data.bitmap.width;
          }
          if (mirrorCanvasEl.height !== data.bitmap.height) {
            mirrorCanvasEl.height = data.bitmap.height;
          }
          const ctx = mirrorCanvasEl.getContext('2d');
          ctx?.drawImage(data.bitmap, 0, 0);
          data.bitmap.close();
          mirrorActive = true;
          if (mirrorIdleTimer !== null) clearTimeout(mirrorIdleTimer);
          mirrorIdleTimer = setTimeout(() => {
            mirrorActive = false;
          }, 1500);
        }
      };
    } catch {
      // BroadcastChannel unavailable in restricted contexts.
    }
  });

  onDestroy(() => {
    stopStageFx?.();
    stopStageFx = null;
    if (hydratePollTimer !== null) {
      clearInterval(hydratePollTimer);
      hydratePollTimer = null;
    }
    if (mirrorIdleTimer !== null) clearTimeout(mirrorIdleTimer);
    programChannel?.close();
    programChannel = null;
  });

  const sceneKind = $derived(
    sceneKindFromMetadata({
      id: loadedSceneStore.snapshot?.id ?? 'glitch',
      name: loadedSceneStore.snapshot?.name ?? 'Glitch',
    }),
  );
  const sceneSeed = $derived(
    sceneSeedFromMetadata({
      id: loadedSceneStore.snapshot?.id ?? 'glitch',
      name: loadedSceneStore.snapshot?.name ?? 'Glitch',
    }),
  );

  async function handleToggleFullscreen(): Promise<void> {
    try {
      const status = await toggleOutputFullscreen();
      isFullscreen = status.fullscreen;
    } catch {
      // Ignore in browser preview without Tauri window.
    }
  }

  function handleKeydown(event: KeyboardEvent): void {
    if (event.key === 'f' || event.key === 'F') {
      event.preventDefault();
      void handleToggleFullscreen();
    } else if (event.key === 'Escape' && isFullscreen) {
      event.preventDefault();
      void handleToggleFullscreen();
    }
  }
</script>

<svelte:window onkeydown={handleKeydown} />

<main
  class="output-stage"
  data-testid="output-stage"
  ondblclick={() => void handleToggleFullscreen()}
>
  <div class="output-stage__canvas" data-native={isNative ? 'true' : undefined}>
    {#if isNative}
      <!-- Native surface draws above this page. -->
    {:else if stageFxStore.fx.blackout}
      <div class="output-stage__blackout" aria-label="Stage blackout active"></div>
    {:else}
      <canvas
        bind:this={mirrorCanvasEl}
        class="output-stage__mirror"
        class:output-stage__mirror--visible={mirrorActive}
        aria-label="Composited program mirror"
      ></canvas>
      {#if !mirrorActive}
        <SceneCanvas
          kind={sceneKind}
          seed={sceneSeed}
          audio={true}
          gpuLive={true}
          maxWidth={1280}
          maxHeight={720}
          frameConsumer="output"
        />
      {/if}
    {/if}
    {#if stageFxStore.fx.strobe}
      <div class="output-stage__strobe" aria-hidden="true"></div>
    {/if}
  </div>
</main>

<style>
  .output-stage {
    position: fixed;
    inset: 0;
    background: #000;
    overflow: hidden;
    user-select: none;
    cursor: none;
  }

  .output-stage__canvas {
    position: relative;
    width: 100%;
    height: 100%;
  }

  .output-stage__mirror {
    display: none;
    width: 100%;
    height: 100%;
    object-fit: contain;
    background: #000;
  }

  .output-stage__mirror--visible {
    display: block;
  }

  .output-stage__blackout {
    position: absolute;
    inset: 0;
    background: #000;
  }

  .output-stage__strobe {
    position: absolute;
    inset: 0;
    background: rgba(255, 255, 255, 0.85);
    pointer-events: none;
    animation: output-strobe 80ms steps(2, end) infinite;
  }

  @keyframes output-strobe {
    0% {
      opacity: 0;
    }
    50% {
      opacity: 1;
    }
    100% {
      opacity: 0;
    }
  }
</style>
