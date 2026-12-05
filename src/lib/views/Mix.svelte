<!--
SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
SPDX-FileCopyrightText: 2026 Chromaticity
-->
<script lang="ts">
  import { onDestroy, onMount, untrack } from 'svelte';

  import {
    getGpuCostTelemetry,
    getMixProgramFrame,
    packRgbaBridgeFrame,
    pushMixLayerFrame,
    setAdaptiveScaleEnabled,
    stageMixMediaFile,
    type GpuCostTelemetryDto,
    type MixProgramLayerDto,
    type MixTransitionMode,
    type MixTransitionSpec,
  } from '../ipc/mix';
  import { clearProgramFrame, pushProgramFrame } from '../ipc/output';
  import { pushRecorderJpegFrame } from '../ipc/recorder';
  import {
    getStreamStatus,
    listStreamAudioDevices,
    pushStreamFrame,
    type StreamAudioDeviceDto,
  } from '../ipc/stream';
  import {
    getBroadcastMixerStatus,
    setBroadcastAudioDelay,
    setBroadcastBusConfig,
    setBroadcastTalkover,
  } from '../ipc/subsystems';
  import { audioSnapshotStore } from '../stores/audioSnapshot.svelte';
  import { devSessionLogStore } from '../stores/devSessionLog.svelte';
  import { fetchBundledSceneCards } from '../stores/library';
  import {
    DEFAULT_BROADCAST_FPS,
    DEFAULT_BROADCAST_HEIGHT,
    DEFAULT_BROADCAST_INGEST_URL,
    DEFAULT_BROADCAST_WIDTH,
    liveBroadcastStore,
  } from '../stores/liveBroadcast.svelte';
  import { liveMediaStore } from '../stores/liveMedia.svelte';
  import { loadedSceneStore } from '../stores/loadedScene.svelte';
  import { mixProgramStore } from '../stores/mixProgram.svelte';
  import { routeStore } from '../stores/route.svelte';
  import { stageOutputStatusStore } from '../stores/stageOutputStatus.svelte';
  import { twitchChatStore } from '../stores/twitchChat.svelte';
  import {
    BLEND_MODE_OPTIONS,
    DEFAULT_SHADER_SCENE_ID,
    FX_PRESETS,
    LAYER_SOURCE_CATALOG,
    MIX_SHADER_SCENES,
    videoMixerStore,
    type AudioLinkFilter,
    type AudioLinkSource,
    type AudioLinkTarget,
    type BlendMode,
    type ChromaKeyFilter,
    type ColorGradeFilter,
    type FxPresetId,
    type LayerFilter,
    type LayerSourceKind,
    type LumaKeyFilter,
    type MirrorMode,
    type MixLayer,
    type MixShaderSceneOption,
    type StylizeFilter,
  } from '../stores/videoMixer.svelte';
  import { youtubeLayerStore } from '../stores/youtubeLayer.svelte';
  import { formatElapsedHms } from '../utils/formatElapsed';
  import { applyPixelKeyingToImageData, buildLayerCssFilter } from '../utils/liveVideoFx';
  import {
    linearToMeterRatio,
    stepMeterBallistics,
    type MeterBallisticsState,
  } from '../utils/meterBallistics';
  import { drawProgramLayer, PROGRAM_BACKGROUND, programLayerText } from '../utils/programCanvas';
  import {
    sceneKindFromMetadata,
    sceneSeedFromMetadata,
  } from '../widgets/scene-kind-from-metadata';
  import SceneCanvas from '../widgets/SceneCanvas.svelte';

  const DEFAULT_GPU_TELEMETRY: GpuCostTelemetryDto = {
    tier: 'Light',
    ema_ms: 0,
    current_scale: 1,
    scaled_width: 1920,
    scaled_height: 1080,
    adaptive_enabled: true,
  };

  const TWITCH_BITRATE_OPTIONS: ReadonlyArray<number> = [3500, 4500, 6000];
  /** Streams the BroadcastMixer output (the live input with the Mix faders),
   *  written with the video from one clock; value matches `PROGRAM_MIX_AUDIO` in
   *  `app/shell/src/commands/stream.rs`. */
  const PROGRAM_MIX_AUDIO_OPTION: StreamAudioDeviceDto = {
    value: 'program-mix',
    label: 'Program Mix (Chromaticity audio)',
  };
  const FALLBACK_TWITCH_AUDIO_DEVICE_OPTIONS: ReadonlyArray<StreamAudioDeviceDto> = [
    { value: '', label: 'Silent (Visuals Only)' },
    PROGRAM_MIX_AUDIO_OPTION,
    { value: ':0', label: 'Live System / Mic (:0)' },
    { value: ':1', label: 'Live Audio (:1)' },
  ];
  let twitchAudioDeviceOptions = $state<readonly StreamAudioDeviceDto[]>(
    FALLBACK_TWITCH_AUDIO_DEVICE_OPTIONS,
  );

  type ResizeCorner = 'nw' | 'ne' | 'sw' | 'se';

  type StageDragState =
    | { readonly kind: 'idle' }
    | {
        readonly kind: 'move';
        readonly pointerId: number;
        readonly layerId: string;
        readonly startClientX: number;
        readonly startClientY: number;
        readonly originX: number;
        readonly originY: number;
        readonly originScaleX: number;
        readonly originScaleY: number;
        readonly snapGuideX: boolean;
        readonly snapGuideY: boolean;
      }
    | {
        readonly kind: 'resize';
        readonly pointerId: number;
        readonly layerId: string;
        readonly startClientX: number;
        readonly startClientY: number;
        readonly originX: number;
        readonly originY: number;
        readonly originScaleX: number;
        readonly originScaleY: number;
        readonly corner: ResizeCorner;
      };

  let addMenuOpen = $state(false);
  let confirmDeleteLayerId = $state<string | null>(null);
  let confirmDeleteTimer: ReturnType<typeof setTimeout> | null = null;

  function clearConfirmDeleteTimer(): void {
    if (confirmDeleteTimer !== null) {
      clearTimeout(confirmDeleteTimer);
      confirmDeleteTimer = null;
    }
  }

  function handleRemoveLayerClick(layerId: string): void {
    if (confirmDeleteLayerId === layerId) {
      clearConfirmDeleteTimer();
      confirmDeleteLayerId = null;
      delete bridgePushStates[layerId];
      videoMixerStore.removeLayer(layerId);
      return;
    }
    confirmDeleteLayerId = layerId;
    clearConfirmDeleteTimer();
    confirmDeleteTimer = setTimeout(() => {
      confirmDeleteLayerId = null;
      confirmDeleteTimer = null;
    }, 3000);
  }
  let sectionShaderOpen = $state(true);
  let sectionYouTubeOpen = $state(true);
  let sectionScreenOpen = $state(true);
  let sectionMediaOpen = $state(true);
  let sectionTransformOpen = $state(true);
  let sectionCompositingOpen = $state(true);
  let sectionFiltersOpen = $state(true);
  let dragState = $state<StageDragState>({ kind: 'idle' });
  const isDragging = $derived(dragState.kind !== 'idle');
  const snapGuideX = $derived(dragState.kind === 'move' && dragState.snapGuideX);
  const snapGuideY = $derived(dragState.kind === 'move' && dragState.snapGuideY);
  let stageCanvasEl = $state<HTMLDivElement | null>(null);
  let programCanvasEl = $state<HTMLDivElement | null>(null);
  let gpuTelemetry = $state<GpuCostTelemetryDto>(DEFAULT_GPU_TELEMETRY);
  const adaptivePending = $derived(stageOutputStatusStore.isAdaptivePending);
  const replayStatus = $derived(stageOutputStatusStore.replay);
  const replayDurationSecs = $derived(stageOutputStatusStore.replayDurationSecs);
  const REPLAY_DURATION_PRESETS: readonly number[] = [15, 30, 60];
  const STUDIO_TRANSITION_MODES: ReadonlyArray<{
    readonly value: MixTransitionMode;
    readonly label: string;
  }> = [
    { value: 'dissolve', label: 'Dissolve' },
    { value: 'wipe_left', label: 'Wipe Left' },
    { value: 'wipe_right', label: 'Wipe Right' },
    { value: 'wipe_up', label: 'Wipe Up' },
    { value: 'wipe_down', label: 'Wipe Down' },
    { value: 'slide_left', label: 'Slide Left' },
    { value: 'slide_right', label: 'Slide Right' },
  ];
  let studioTransitionMode = $state<MixTransitionMode>('dissolve');

  function parseTransitionMode(raw: string): MixTransitionMode {
    const match = STUDIO_TRANSITION_MODES.find((mode) => mode.value === raw);
    return match ? match.value : 'dissolve';
  }
  let youtubeUrlInput = $state('');
  let youtubeInteractive = $state(false);
  let youtubeVideoEl = $state<HTMLVideoElement | null>(null);
  const youtubeUserPaused = $derived(youtubeLayerStore.userPaused);
  const youtubeCurrentTime = $derived(youtubeLayerStore.currentTime);
  const youtubeDuration = $derived(youtubeLayerStore.duration);
  const youtubePlaybackRate = $derived(youtubeLayerStore.playbackRate);
  const YOUTUBE_SPEED_OPTIONS: ReadonlyArray<number> = [0.5, 0.75, 1, 1.25, 1.5, 2];
  let twitchDrawerOpen = $state(false);
  let twitchIngestUrl = $state(DEFAULT_BROADCAST_INGEST_URL);
  let twitchStreamKey = $state('');
  let twitchBitrateKbps = $state<number>(6000);
  let twitchAudioDevice = $state<string | null>(PROGRAM_MIX_AUDIO_OPTION.value);
  let simulcastTargets = $state<string[]>(['', '', '']);

  const streamStatus = $derived(liveBroadcastStore.status);
  const streamPending = $derived(liveBroadcastStore.isPending);
  const streamError = $derived(liveBroadcastStore.error);

  const webcamStream = $derived(liveMediaStore.webcamStream);
  const webcamPending = $derived(liveMediaStore.webcamPending);
  const webcamError = $derived(liveMediaStore.webcamError);
  const screenStream = $derived(liveMediaStore.screenStream);
  const screenPending = $derived(liveMediaStore.screenPending);
  const screenError = $derived(liveMediaStore.screenError);
  const localMedia = $derived(liveMediaStore.localMedia);
  const localMediaUrl = $derived(localMedia.kind === 'loaded' ? localMedia.url : null);
  const localMediaKind = $derived(localMedia.kind === 'loaded' ? localMedia.mediaKind : null);
  const localMediaName = $derived(localMedia.kind === 'loaded' ? localMedia.name : null);
  const youtubeResolve = $derived(liveMediaStore.youtubeResolve);
  const youtubeNativeStream = $derived(
    youtubeResolve.kind === 'resolved' ? youtubeResolve.stream : null,
  );
  const youtubeResolving = $derived(youtubeResolve.kind === 'resolving');
  const youtubeResolveError = $derived(
    youtubeResolve.kind === 'fallback' ? youtubeResolve.error : null,
  );

  type FramePushPipelineState =
    | { readonly kind: 'idle' }
    | { readonly kind: 'encoding' | 'uploading'; readonly token: number };

  let disposed = false;
  let streamRafId: number | null = null;
  let lastStreamFrameAt = 0;
  let nextPushToken = 0;
  let streamPushState: FramePushPipelineState = { kind: 'idle' };
  let offscreenStreamCanvas: HTMLCanvasElement | null = null;
  let programMirrorChannel: BroadcastChannel | null = null;
  let programMirrorRafId: number | null = null;
  let lastMirrorPostAt = 0;

  function stopProgramMirrorLoop(): void {
    if (programMirrorRafId !== null && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(programMirrorRafId);
    }
    programMirrorRafId = null;
  }

  function startProgramMirrorLoop(): void {
    stopProgramMirrorLoop();
    if (typeof requestAnimationFrame !== 'function' || typeof BroadcastChannel === 'undefined') {
      return;
    }
    const step = (now: number): void => {
      if (disposed) {
        stopProgramMirrorLoop();
        return;
      }
      // When live-streaming, startStreamCaptureLoop already calls compositeStageToCanvas.
      // A native stage output shows these frames, so it gets the full 30 fps.
      const mirrorEveryMs = nativeOutputLive ? 33 : 50;
      if (!liveBroadcastStore.isLive && now - lastMirrorPostAt >= mirrorEveryMs) {
        compositeStageToCanvas(DEFAULT_BROADCAST_WIDTH, DEFAULT_BROADCAST_HEIGHT);
      }
      programMirrorRafId = requestAnimationFrame(step);
    };
    programMirrorRafId = requestAnimationFrame(step);
  }

  function ensureProgramMirrorChannel(): BroadcastChannel | null {
    if (programMirrorChannel !== null) return programMirrorChannel;
    if (typeof BroadcastChannel === 'undefined') return null;
    try {
      programMirrorChannel = new BroadcastChannel('chromaticity-stage-program');
    } catch {
      programMirrorChannel = null;
    }
    return programMirrorChannel;
  }

  const localRecordingActive = $derived(stageOutputStatusStore.isRecording);
  let recorderPushState: FramePushPipelineState = { kind: 'idle' };
  let lastReplayRingPushAt = 0;

  /** Shared 1 Hz wall-clock tick for the Mix Live Stats Strip (paused when idle). */
  let liveStatsNowMs = $state(Date.now());

  $effect(() => {
    if (!liveBroadcastStore.isLive && !localRecordingActive) return;
    untrack(() => {
      liveStatsNowMs = Date.now();
    });
    const timer = window.setInterval(() => {
      liveStatsNowMs = Date.now();
    }, 1000);
    return () => {
      window.clearInterval(timer);
    };
  });

  const streamElapsedDisplay = $derived.by(() => {
    const started = liveBroadcastStore.startedAtMs;
    if (!liveBroadcastStore.isLive || started === null) return '00:00:00';
    return formatElapsedHms(liveStatsNowMs - started);
  });

  const recElapsedDisplay = $derived.by(() => {
    if (!localRecordingActive) return '00:00:00';
    if (stageOutputStatusStore.isRecordingPaused) return 'PAUSED';
    return formatElapsedHms(stageOutputStatusStore.recordingElapsedMs(liveStatsNowMs));
  });

  const streamHasWarning = $derived(
    liveBroadcastStore.state.kind === 'failed' ||
      streamError !== null ||
      streamStatus.last_error !== null ||
      streamStatus.state === 'reconnecting',
  );

  $effect(() => {
    return stageOutputStatusStore.acquirePolling();
  });

  function postProgramMirrorFrame(canvas: HTMLCanvasElement): void {
    const ch = ensureProgramMirrorChannel();
    const now = typeof performance !== 'undefined' ? performance.now() : Date.now();
    if (now - lastMirrorPostAt < 33) return;
    lastMirrorPostAt = now;
    if (ch && typeof createImageBitmap === 'function') {
      void createImageBitmap(canvas)
        .then((bitmap) => {
          if (disposed || !programMirrorChannel) {
            bitmap.close();
            return;
          }
          programMirrorChannel.postMessage({ bitmap });
          bitmap.close();
        })
        .catch(() => {
          // Ignore transient bitmap capture errors on unmounted canvases.
        });
    }
    const shouldPushRecorder =
      !mixProgramStore.isActive && (localRecordingActive || now - lastReplayRingPushAt >= 100);
    const shouldPushProgram = nativeOutputLive && !mixProgramStore.isActive;
    if (
      (shouldPushRecorder || shouldPushProgram) &&
      recorderPushState.kind === 'idle' &&
      typeof canvas.toBlob === 'function'
    ) {
      if (shouldPushRecorder) lastReplayRingPushAt = now;
      const token = ++nextPushToken;
      recorderPushState = { kind: 'encoding', token };
      // One JPEG serves the recorder / replay ring and the native output.
      try {
        canvas.toBlob(
          (blob) => {
            if (
              !blob ||
              disposed ||
              recorderPushState.kind !== 'encoding' ||
              recorderPushState.token !== token
            ) {
              if (recorderPushState.kind !== 'idle' && recorderPushState.token === token) {
                recorderPushState = { kind: 'idle' };
              }
              return;
            }
            recorderPushState = { kind: 'uploading', token };
            void blob
              .arrayBuffer()
              .then((buf) => {
                if (
                  disposed ||
                  recorderPushState.kind !== 'uploading' ||
                  recorderPushState.token !== token
                ) {
                  return null;
                }
                const bytes = new Uint8Array(buf);
                return Promise.all([
                  shouldPushRecorder ? pushRecorderJpegFrame(bytes) : null,
                  shouldPushProgram ? pushProgramFrame(bytes) : null,
                ]);
              })
              .catch(() => {
                // Non-fatal: frame dropped cleanly; release pipeline below.
              })
              .finally(() => {
                if (recorderPushState.kind !== 'idle' && recorderPushState.token === token) {
                  recorderPushState = { kind: 'idle' };
                }
              });
          },
          'image/jpeg',
          0.82,
        );
      } catch {
        if (recorderPushState.token === token) {
          recorderPushState = { kind: 'idle' };
        }
      }
    }
  }

  /** The stage output window is open and drawn natively, so it shows the
   *  program frames Mix sends; followed once a second via stageOutputStatusStore. */
  const nativeOutputLive = $derived(stageOutputStatusStore.isNativeOutputLive);
  let programGpuCanvasEl = $state<HTMLCanvasElement | null>(null);
  let stagedLocalMediaPaths = $state<Record<string, string>>({});
  let bridgeScratchCanvas: HTMLCanvasElement | null = null;
  const bridgePushStates: Record<string, FramePushPipelineState> = {};

  function pruneBridgePushStates(activeLayers: readonly MixLayer[]): void {
    const activeIds: Record<string, true> = {};
    for (const layer of activeLayers) {
      activeIds[layer.id] = true;
    }
    for (const id of Object.keys(bridgePushStates)) {
      if (!activeIds[id]) {
        delete bridgePushStates[id];
      }
    }
  }

  function serializeMixProgramLayers(sourceLayers: readonly MixLayer[]): MixProgramLayerDto[] {
    const out: MixProgramLayerDto[] = [];
    for (const layer of sourceLayers) {
      if (!videoMixerStore.isLayerRendered(layer, sourceLayers)) continue;
      const ck = findFilter<ChromaKeyFilter>(layer, 'chromaKey');
      const lk = findFilter<LumaKeyFilter>(layer, 'lumaKey');
      const cg = findFilter<ColorGradeFilter>(layer, 'colorGrade');
      const st = findFilter<StylizeFilter>(layer, 'stylize');
      const al = findFilter<AudioLinkFilter>(layer, 'audioLink');
      out.push({
        id: layer.id,
        kind: layer.kind,
        scene_id: layer.kind === 'shader' ? (layer.sceneId ?? DEFAULT_SHADER_SCENE_ID) : null,
        opacity: layer.opacity,
        blend_mode: layer.blendMode,
        x: layer.transform.x,
        y: layer.transform.y,
        scale_x: layer.transform.scaleX,
        scale_y: layer.transform.scaleY,
        rotation_deg: layer.transform.rotationDeg,
        crop_top: layer.crop.top,
        crop_right: layer.crop.right,
        crop_bottom: layer.crop.bottom,
        crop_left: layer.crop.left,
        chroma_key: ck?.enabled
          ? {
              key_color: ck.keyColor,
              similarity: ck.similarity,
              smoothness: ck.smoothness,
              spill: ck.spill,
            }
          : null,
        luma_key: lk?.enabled
          ? {
              threshold: lk.threshold,
              feather: lk.feather,
              invert: lk.invert,
            }
          : null,
        color_grade: cg?.enabled
          ? {
              brightness: cg.brightness,
              contrast: cg.contrast,
              saturation: cg.saturation,
              hue: cg.hue,
              gamma: cg.gamma,
              invert: cg.invert,
              sepia: cg.sepia,
              grayscale: cg.grayscale,
            }
          : null,
        mirror: st?.enabled ? st.mirror : null,
        vignette: st?.enabled ? st.vignette : 0,
        chromatic_aberration: st?.enabled ? Math.min(1, st.chromaticAberration / 14) : 0,
        scanlines: st?.enabled ? st.scanlines : 0,
        blur: st?.enabled ? st.blur : 0,
        bloom: st?.enabled ? st.bloom : 0,
        audio_link: al?.enabled
          ? {
              target: al.target,
              source: al.source,
              amount: al.amount,
            }
          : null,
        text_content: layer.kind === 'text' ? (layer.textContent ?? 'CHROMATICITY') : null,
        text_color: layer.kind === 'text' ? (layer.textColor ?? '#ffffff') : null,
        media_path:
          layer.kind === 'media'
            ? (stagedLocalMediaPaths[layer.id] ?? stagedLocalMediaPaths.__default__ ?? null)
            : null,
        media_url: layer.kind === 'youtube' ? (youtubeNativeStream?.stream_url ?? null) : null,
        webcam_active: layer.kind === 'webcam' && webcamStream !== null,
        webcam_index: layer.kind === 'webcam' ? (layer.webcamIndex ?? 0) : 0,
        screen_active: layer.kind === 'screen' && screenStream !== null,
      });
    }
    return out;
  }

  function pushBridgeLayerFrame(
    layer: MixLayer,
    layerEl: HTMLElement | null,
    width: number,
    height: number,
  ): void {
    const existing = bridgePushStates[layer.id];
    if (disposed || (existing && existing.kind !== 'idle') || typeof document === 'undefined') {
      return;
    }
    if (bridgeScratchCanvas === null) {
      bridgeScratchCanvas = document.createElement('canvas');
    }
    const scratch = bridgeScratchCanvas;
    const isText = layer.kind === 'text';

    let srcW = width;
    let srcH = height;
    let rawMediaEl: HTMLCanvasElement | HTMLVideoElement | HTMLImageElement | null = null;
    if (!isText) {
      // Prefer raw <video> over `mix__keyed-canvas` so the GPU ProgramCompositor
      // performs full-resolution keying rather than double-keying.
      rawMediaEl =
        layerEl?.querySelector<HTMLVideoElement>('video') ??
        layerEl?.querySelector<HTMLCanvasElement>('canvas:not(.mix__keyed-canvas)') ??
        layerEl?.querySelector<HTMLCanvasElement>('canvas') ??
        layerEl?.querySelector<HTMLImageElement>('img') ??
        null;
      if (!rawMediaEl) return;
      if (rawMediaEl instanceof HTMLVideoElement) {
        if (rawMediaEl.readyState < 2 || rawMediaEl.videoWidth === 0) return;
        srcW = rawMediaEl.videoWidth;
        srcH = rawMediaEl.videoHeight;
      } else if (rawMediaEl instanceof HTMLImageElement) {
        if (!rawMediaEl.complete || rawMediaEl.naturalWidth === 0) return;
        srcW = rawMediaEl.naturalWidth;
        srcH = rawMediaEl.naturalHeight;
      } else {
        if (rawMediaEl.width === 0 || rawMediaEl.height === 0) return;
        srcW = rawMediaEl.width;
        srcH = rawMediaEl.height;
      }
      const scale = Math.min(1, width / srcW, height / srcH);
      srcW = Math.max(1, Math.round(srcW * scale));
      srcH = Math.max(1, Math.round(srcH * scale));
    }

    if (scratch.width !== srcW) scratch.width = srcW;
    if (scratch.height !== srcH) scratch.height = srcH;
    const sctx = scratch.getContext('2d', { willReadFrequently: isText });
    if (!sctx) return;

    sctx.clearRect(0, 0, srcW, srcH);
    if (isText) {
      const label = programLayerText(layer, layerEl?.textContent);
      sctx.save();
      sctx.font = `700 ${Math.round(srcH * 0.068)}px "Space Grotesk", system-ui, sans-serif`;
      sctx.textAlign = 'center';
      sctx.textBaseline = 'middle';
      sctx.fillStyle = layer.textColor ?? '#ffffff';
      sctx.shadowColor = 'rgba(0, 0, 0, 0.72)';
      sctx.shadowBlur = Math.round(srcH * 0.014);
      sctx.fillText(label, srcW / 2, srcH / 2);
      sctx.restore();
      const imageData = sctx.getImageData(0, 0, srcW, srcH);
      const payload = packRgbaBridgeFrame(srcW, srcH, imageData.data);
      const layerId = layer.id;
      const token = ++nextPushToken;
      bridgePushStates[layerId] = { kind: 'uploading', token };
      void pushMixLayerFrame(layerId, payload)
        .catch(() => {
          // Non-fatal: release bridge slot cleanly.
        })
        .finally(() => {
          const cur = bridgePushStates[layerId];
          if (cur && cur.kind !== 'idle' && cur.token === token) {
            delete bridgePushStates[layerId];
          }
        });
      return;
    }

    if (rawMediaEl === null || typeof scratch.toBlob !== 'function') return;
    const layerId = layer.id;
    const token = ++nextPushToken;
    bridgePushStates[layerId] = { kind: 'encoding', token };
    try {
      sctx.drawImage(rawMediaEl, 0, 0, srcW, srcH);
      scratch.toBlob(
        (blob) => {
          const cur = bridgePushStates[layerId];
          if (!blob || disposed || !cur || cur.kind !== 'encoding' || cur.token !== token) {
            if (cur && cur.kind !== 'idle' && cur.token === token) {
              delete bridgePushStates[layerId];
            }
            return;
          }
          bridgePushStates[layerId] = { kind: 'uploading', token };
          void blob
            .arrayBuffer()
            .then((buf) => {
              const latest = bridgePushStates[layerId];
              if (disposed || !latest || latest.kind !== 'uploading' || latest.token !== token) {
                return;
              }
              return pushMixLayerFrame(layerId, new Uint8Array(buf));
            })
            .catch(() => {
              // Non-fatal: release bridge slot cleanly.
            })
            .finally(() => {
              const latest = bridgePushStates[layerId];
              if (latest && latest.kind !== 'idle' && latest.token === token) {
                delete bridgePushStates[layerId];
              }
            });
        },
        'image/jpeg',
        0.82,
      );
    } catch {
      const cur = bridgePushStates[layerId];
      if (cur && cur.token === token) {
        delete bridgePushStates[layerId];
      }
    }
  }

  $effect(() => {
    const consumers = {
      nativeOutput: nativeOutputLive,
      recording: localRecordingActive,
      streaming: liveBroadcastStore.isLive,
      studioMonitor: isStudioMode,
    };
    const dissolveSpec = videoMixerStore.programDissolveSpec;
    pruneBridgePushStates(
      dissolveSpec.dissolveOutgoingLayers.length > 0
        ? [...dissolveSpec.layers, ...dissolveSpec.dissolveOutgoingLayers]
        : dissolveSpec.layers,
    );
    const dtos = serializeMixProgramLayers(dissolveSpec.layers);
    const transitionMode = studioTransitionMode;
    const dissolve: MixTransitionSpec | undefined =
      dissolveSpec.dissolveProgress > 0 && dissolveSpec.dissolveProgress < 1
        ? {
            dissolve_outgoing_layers: serializeMixProgramLayers(
              dissolveSpec.dissolveOutgoingLayers,
            ),
            dissolve_progress: dissolveSpec.dissolveProgress,
            transition_mode: transitionMode,
          }
        : undefined;
    mixProgramStore.sync(consumers, dtos, dissolve);
  });

  // Milestone 4c-3: when Studio Mode is active and the shell GPU program thread
  // is running, poll its JPEG frames and render them onto the Program monitor
  // canvas so the operator sees the exact Rust compositor output.
  $effect(() => {
    if (!isStudioMode || !mixProgramStore.isActive || typeof requestAnimationFrame !== 'function') {
      mixProgramStore.clearMonitorFrameReady();
      return;
    }
    let active = true;
    let rafId: number | null = null;
    let inFlight = false;
    let lastSeq: number | null = null;
    let lastPollAt = 0;

    const step = (now: number): void => {
      if (!active || disposed) return;
      if (!inFlight && now - lastPollAt >= 33) {
        lastPollAt = now;
        inFlight = true;
        void getMixProgramFrame(lastSeq)
          .then(async (frame) => {
            if (!active || disposed || frame === null) return;
            lastSeq = frame.seq;
            const canvas = programGpuCanvasEl;
            if (!canvas || typeof createImageBitmap !== 'function') return;
            const copy = new Uint8Array(frame.jpeg.byteLength);
            copy.set(frame.jpeg);
            const bitmap = await createImageBitmap(new Blob([copy], { type: 'image/jpeg' }));
            if (!active || disposed) {
              bitmap.close();
              return;
            }
            if (canvas.width !== frame.width) canvas.width = frame.width;
            if (canvas.height !== frame.height) canvas.height = frame.height;
            const ctx = canvas.getContext('2d');
            if (ctx) {
              ctx.drawImage(bitmap, 0, 0, frame.width, frame.height);
              mixProgramStore.markMonitorFramePainted(frame.seq);
            }
            bitmap.close();
          })
          .catch(() => {
            // Non-fatal: keep DOM monitor visible until next frame succeeds.
          })
          .finally(() => {
            inFlight = false;
          });
      }
      rafId = requestAnimationFrame(step);
    };

    rafId = requestAnimationFrame(step);
    return () => {
      active = false;
      if (rafId !== null && typeof cancelAnimationFrame === 'function') {
        cancelAnimationFrame(rafId);
      }
      mixProgramStore.clearMonitorFrameReady();
    };
  });

  /** Delay on all program audio (ms), lining it up with the picture in
   *  recordings and streams; loaded from the backend mixer on mount. */
  let audioDelayMs = $state(0);
  /** One-click DJ talk-over music ducking (-12 dB on MasterAudio). */
  let talkoverActive = $state(false);

  function handleTalkoverToggle(): void {
    const nextActive = !talkoverActive;
    talkoverActive = nextActive;
    devSessionLogStore.record('audio', 'audio.talkover', {
      active: nextActive,
      duckDb: -12,
    });
    void setBroadcastTalkover(nextActive, -12)
      .then((status) => {
        if (typeof status.talkover_active === 'boolean') {
          talkoverActive = status.talkover_active;
        }
      })
      .catch(() => {
        // Browser preview without Tauri backend.
      });
  }

  interface AudioBusDspState {
    readonly pan: number;
    readonly gateEnabled: boolean;
    readonly compressorEnabled: boolean;
  }

  const DEFAULT_BUS_DSP: AudioBusDspState = {
    pan: 0,
    gateEnabled: false,
    compressorEnabled: false,
  };

  let busDspState = $state<Record<string, AudioBusDspState>>({
    master: { ...DEFAULT_BUS_DSP },
    mic: { ...DEFAULT_BUS_DSP },
    media: { ...DEFAULT_BUS_DSP },
    alerts: { ...DEFAULT_BUS_DSP },
  });

  function getBusDsp(channelId: string): AudioBusDspState {
    return busDspState[channelId] ?? DEFAULT_BUS_DSP;
  }

  function isBusStandby(channelId: string): boolean {
    if (channelId !== 'media' && channelId !== 'alerts') return false;
    return (backendBusMeters?.[channelId] ?? 0) <= 0.0001;
  }

  function applyAudioDelay(raw: string): void {
    const parsed = Number.parseFloat(raw);
    audioDelayMs = Number.isFinite(parsed) ? Math.max(0, Math.min(500, Math.round(parsed))) : 0;
    void setBroadcastAudioDelay(audioDelayMs).catch(() => {
      // Browser preview without Tauri backend.
    });
  }

  function syncAudioBusToBackend(channelId: string): void {
    const ch = videoMixerStore.audioChannels.find((c) => c.id === channelId);
    if (!ch) return;
    const gainDb = ch.gain <= 0.0001 ? -60 : 20 * Math.log10(ch.gain);
    const dsp = getBusDsp(ch.id);
    void setBroadcastBusConfig(ch.id, gainDb, ch.muted, ch.solo, {
      pan: dsp.pan,
      gateEnabled: dsp.gateEnabled,
      compressorEnabled: dsp.compressorEnabled,
    }).catch(() => {
      // Browser preview without Tauri backend.
    });
  }

  function toggleBusGate(channelId: string): void {
    const current = getBusDsp(channelId);
    busDspState = {
      ...busDspState,
      [channelId]: { ...current, gateEnabled: !current.gateEnabled },
    };
    syncAudioBusToBackend(channelId);
  }

  function toggleBusCompressor(channelId: string): void {
    const current = getBusDsp(channelId);
    busDspState = {
      ...busDspState,
      [channelId]: { ...current, compressorEnabled: !current.compressorEnabled },
    };
    syncAudioBusToBackend(channelId);
  }

  function setBusPan(channelId: string, rawPan: number): void {
    const clamped = Number.isFinite(rawPan)
      ? Math.max(-1, Math.min(1, Math.round(rawPan * 100) / 100))
      : 0;
    const current = getBusDsp(channelId);
    busDspState = {
      ...busDspState,
      [channelId]: { ...current, pan: clamped },
    };
    syncAudioBusToBackend(channelId);
  }

  function stopWebcam(): void {
    liveMediaStore.stopWebcam();
  }

  async function startWebcam(): Promise<void> {
    await liveMediaStore.startWebcam();
    void liveMediaStore.refreshVideoDevices();
  }

  function stopScreenCapture(): void {
    liveMediaStore.stopScreenCapture();
  }

  async function startScreenCapture(): Promise<void> {
    await liveMediaStore.startScreenCapture();
  }

  function clearLocalMedia(): void {
    const key = selectedLayer?.kind === 'media' ? selectedLayer.id : '__default__';
    if (key in stagedLocalMediaPaths) {
      const next = { ...stagedLocalMediaPaths };
      delete next[key];
      stagedLocalMediaPaths = next;
    }
    liveMediaStore.clearLocalMedia();
  }

  function handleLocalMediaFile(event: Event): void {
    const input = event.currentTarget as HTMLInputElement;
    const file = input.files?.[0];
    if (!file) return;
    const targetLayerKey = selectedLayer?.kind === 'media' ? selectedLayer.id : '__default__';
    liveMediaStore.loadLocalMediaFile(file);
    void stageMixMediaFile(file).then((staged) => {
      if (!disposed && staged !== null) {
        stagedLocalMediaPaths = {
          ...stagedLocalMediaPaths,
          [targetLayerKey]: staged,
          __default__: staged,
        };
      }
    });
  }

  interface KeyedCanvasParams {
    readonly chromaKey: ChromaKeyFilter | null;
    readonly lumaKey: LumaKeyFilter | null;
    readonly quadMirror: boolean;
  }

  function keyedVideoCanvas(canvas: HTMLCanvasElement, initialParams: KeyedCanvasParams) {
    let params = initialParams;
    let rafId: number | null = null;
    let active = true;

    const isJsdom = typeof navigator !== 'undefined' && navigator.userAgent.includes('jsdom');
    const ctx = isJsdom ? null : canvas.getContext('2d', { willReadFrequently: true });

    const renderFrame = (): void => {
      if (!active || ctx === null) return;
      const video = canvas.parentElement?.querySelector('video');
      if (video && video.readyState >= 2 && video.videoWidth > 0 && video.videoHeight > 0) {
        const needsPixelKey = params.chromaKey !== null || params.lumaKey !== null;
        const maxW = needsPixelKey ? 640 : 1280;
        const scale = Math.min(1, maxW / video.videoWidth);
        const w = Math.max(1, Math.round(video.videoWidth * scale));
        const h = Math.max(1, Math.round(video.videoHeight * scale));
        if (canvas.width !== w) canvas.width = w;
        if (canvas.height !== h) canvas.height = h;
        try {
          if (params.quadMirror) {
            const hw = w / 2;
            const hh = h / 2;
            ctx.drawImage(video, 0, 0, hw, hh);
            ctx.save();
            ctx.translate(w, 0);
            ctx.scale(-1, 1);
            ctx.drawImage(video, 0, 0, hw, hh);
            ctx.restore();
            ctx.save();
            ctx.translate(0, h);
            ctx.scale(1, -1);
            ctx.drawImage(video, 0, 0, hw, hh);
            ctx.restore();
            ctx.save();
            ctx.translate(w, h);
            ctx.scale(-1, -1);
            ctx.drawImage(video, 0, 0, hw, hh);
            ctx.restore();
          } else {
            ctx.drawImage(video, 0, 0, w, h);
          }
          if (needsPixelKey) {
            const frame = ctx.getImageData(0, 0, w, h);
            applyPixelKeyingToImageData(frame.data, {
              chromaKey: params.chromaKey,
              lumaKey: params.lumaKey,
            });
            ctx.putImageData(frame, 0, 0);
          }
        } catch {
          // Cross-origin or transient video decode errors are skipped cleanly.
        }
      }
      if (active && typeof requestAnimationFrame === 'function') {
        rafId = requestAnimationFrame(renderFrame);
      }
    };

    if (ctx !== null && typeof requestAnimationFrame === 'function') {
      rafId = requestAnimationFrame(renderFrame);
    }

    return {
      update(nextParams: KeyedCanvasParams) {
        params = nextParams;
      },
      destroy() {
        active = false;
        if (rafId !== null && typeof cancelAnimationFrame === 'function') {
          cancelAnimationFrame(rafId);
        }
        rafId = null;
      },
    };
  }

  function attachStream(node: HTMLVideoElement, stream: MediaStream | null) {
    const apply = (next: MediaStream | null): void => {
      node.srcObject = next;
      const isJsdom = typeof navigator !== 'undefined' && navigator.userAgent.includes('jsdom');
      if (next !== null && !isJsdom && typeof node.play === 'function') {
        void Promise.resolve(node.play()).catch(() => {});
      }
    };
    apply(stream);
    return {
      update(next: MediaStream | null) {
        apply(next);
      },
      destroy() {
        node.srcObject = null;
      },
    };
  }

  function attachYouTubeMuted(node: HTMLVideoElement, muted: boolean) {
    const apply = (nextMuted: boolean): void => {
      node.muted = nextMuted;
      const isJsdom = typeof navigator !== 'undefined' && navigator.userAgent.includes('jsdom');
      if (!isJsdom && !youtubeUserPaused && node.paused && typeof node.play === 'function') {
        void Promise.resolve(node.play()).catch(() => {});
      }
    };
    apply(muted);
    return {
      update(nextMuted: boolean) {
        apply(nextMuted);
      },
    };
  }

  function triggerYouTubeNativeResolve(videoId: string): void {
    void liveMediaStore.resolveYouTube(videoId);
  }

  function handleLoadYouTube(event: SubmitEvent): void {
    event.preventDefault();
    const next = youtubeLayerStore.load(youtubeUrlInput);
    if (next.kind !== 'ready') {
      liveMediaStore.clearYouTubeResolve();
      return;
    }
    triggerYouTubeNativeResolve(next.videoId);
  }

  function formatMediaTime(seconds: number): string {
    if (!Number.isFinite(seconds) || seconds < 0) return '0:00';
    const whole = Math.floor(seconds);
    const hrs = Math.floor(whole / 3600);
    const mins = Math.floor((whole % 3600) / 60);
    const secs = whole % 60;
    const secStr = String(secs).padStart(2, '0');
    if (hrs > 0) {
      return `${hrs}:${String(mins).padStart(2, '0')}:${secStr}`;
    }
    return `${mins}:${secStr}`;
  }

  function toggleYouTubePlayPause(): void {
    const el = youtubeVideoEl;
    if (!el) return;
    if (el.paused) {
      youtubeLayerStore.setUserPaused(false);
      if (typeof el.play === 'function') {
        void Promise.resolve(el.play()).catch(() => {});
      }
    } else {
      youtubeLayerStore.setUserPaused(true);
      if (typeof el.pause === 'function') {
        el.pause();
      }
    }
  }

  function seekYouTubeTo(targetSeconds: number): void {
    const el = youtubeVideoEl;
    if (!el || !Number.isFinite(targetSeconds)) return;
    const maxSec = Number.isFinite(el.duration) && el.duration > 0 ? el.duration : youtubeDuration;
    const clamped = Math.max(0, maxSec > 0 ? Math.min(maxSec, targetSeconds) : targetSeconds);
    el.currentTime = clamped;
    youtubeLayerStore.setCurrentTime(clamped);
  }

  function jumpYouTubeBy(deltaSeconds: number): void {
    const el = youtubeVideoEl;
    const base = el ? el.currentTime : youtubeCurrentTime;
    seekYouTubeTo(base + deltaSeconds);
  }

  function setYouTubeSpeed(rate: number): void {
    if (!Number.isFinite(rate) || rate <= 0) return;
    youtubeLayerStore.setPlaybackRate(rate);
    if (youtubeVideoEl) {
      youtubeVideoEl.playbackRate = rate;
    }
  }

  function handleClearYouTube(): void {
    youtubeUrlInput = '';
    youtubeInteractive = false;
    liveMediaStore.clearYouTubeResolve();
    youtubeLayerStore.clear();
  }

  function resolveShaderScene(layer: MixLayer): MixShaderSceneOption {
    const id = layer.sceneId ?? loadedSceneStore.snapshot?.id ?? DEFAULT_SHADER_SCENE_ID;
    const match = MIX_SHADER_SCENES.find((item) => item.id === id);
    if (match) return match;
    return {
      id,
      label: loadedSceneStore.snapshot?.id === id ? loadedSceneStore.snapshot.name : id,
      kind: sceneKindFromMetadata({ id }),
      seed: sceneSeedFromMetadata({ id }),
    };
  }

  let mixSceneLoadSeq = 0;

  /**
   * Keep the primary Mix shader layer in lockstep with the main GPU scene
   * loaded in Perform/Library so Mix preview, Stage Output, and Twitch never
   * diverge onto different scenes.
   */
  $effect(() => {
    const activeId = loadedSceneStore.snapshot?.id;
    if (!activeId) return;
    untrack(() => {
      const mainShaderLayer = videoMixerStore.layers.find((l) => l.id === 'layer-shader-1');
      if (mainShaderLayer && mainShaderLayer.sceneId !== activeId) {
        videoMixerStore.setLayerScene(mainShaderLayer.id, activeId);
      }
    });
  });

  /**
   * Select a shader scene directly from Mix: updates the Mix layer AND loads
   * the matching bundled `.chroma` scene into the live Metal GPU runtime so
   * Mix, Perform, Stage Output, and Twitch stay 1:1 synchronized.
   */
  function handleSelectMixShaderScene(layerId: string, sceneId: string): void {
    videoMixerStore.setLayerScene(layerId, sceneId);
    if (loadedSceneStore.snapshot?.id === sceneId) return;
    const seq = ++mixSceneLoadSeq;
    void fetchBundledSceneCards()
      .then((cards) => {
        if (seq !== mixSceneLoadSeq) return;
        const match = cards.find((c) => c.id === sceneId);
        if (match) {
          void loadedSceneStore.load(match.path);
        }
      })
      .catch(() => {
        // Non-fatal in browser-only preview without Tauri IPC.
      });
  }

  function stopStreamCaptureLoop(): void {
    if (streamRafId !== null && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(streamRafId);
    }
    streamRafId = null;
    // Invalidate any in-flight stream frame token so late `toBlob` callbacks
    // drop their payload instead of interleaving frames into a new session.
    streamPushState = { kind: 'idle' };
  }

  function compositeStageToCanvas(width: number, height: number): HTMLCanvasElement | null {
    if (typeof document === 'undefined') return null;
    if (offscreenStreamCanvas === null) {
      offscreenStreamCanvas = document.createElement('canvas');
    }
    if (offscreenStreamCanvas.width !== width) offscreenStreamCanvas.width = width;
    if (offscreenStreamCanvas.height !== height) offscreenStreamCanvas.height = height;

    const ctx = offscreenStreamCanvas.getContext('2d');
    if (!ctx) return null;

    ctx.globalCompositeOperation = 'source-over';
    ctx.globalAlpha = 1;
    ctx.fillStyle = PROGRAM_BACKGROUND;
    ctx.fillRect(0, 0, width, height);

    const sourceHostEl = isStudioMode && programCanvasEl !== null ? programCanvasEl : stageCanvasEl;
    const sourceLayers = isStudioMode ? videoMixerStore.programLayers : videoMixerStore.layers;

    if (sourceHostEl !== null) {
      const layers = [...sourceLayers].reverse();
      for (const layer of layers) {
        if (!videoMixerStore.isLayerRendered(layer, sourceLayers)) continue;
        const layerEl = sourceHostEl.querySelector<HTMLElement>(
          `[data-stage-layer-id="${layer.id}"]`,
        );
        // Query in explicit priority order (DOM querySelector with commas
        // returns first match in document tree order, which would wrongly pick
        // raw unkeyed <video> ahead of <canvas class="mix__keyed-canvas">).
        const mediaEl =
          layerEl?.querySelector<HTMLCanvasElement>('canvas.mix__keyed-canvas') ??
          layerEl?.querySelector<HTMLCanvasElement>('canvas') ??
          layerEl?.querySelector<HTMLVideoElement>('video') ??
          layerEl?.querySelector<HTMLImageElement>('img') ??
          null;
        const isTextLayer = layer.kind === 'text';
        if (!mediaEl && !isTextLayer) continue;
        if (mediaEl instanceof HTMLVideoElement && mediaEl.readyState < 2) continue;

        const audio = findFilter<AudioLinkFilter>(layer, 'audioLink');
        const pulse = audio?.enabled ? liveAudioBand(audio.source) : 0;
        drawProgramLayer(
          ctx,
          width,
          height,
          layer,
          isTextLayer ? null : mediaEl,
          pulse,
          isTextLayer ? programLayerText(layer, layerEl?.textContent) : undefined,
        );
        if (mixProgramStore.isActive && !mixProgramStore.isLayerNative(layer.id)) {
          pushBridgeLayerFrame(layer, layerEl, width, height);
        }
      }
    }

    postProgramMirrorFrame(offscreenStreamCanvas);
    return offscreenStreamCanvas;
  }

  function startStreamCaptureLoop(): void {
    stopStreamCaptureLoop();
    if (typeof requestAnimationFrame !== 'function') return;
    lastStreamFrameAt = 0;

    const tick = (now: number): void => {
      const liveState = liveBroadcastStore.state;
      if (disposed || liveState.kind !== 'live') {
        stopStreamCaptureLoop();
        return;
      }
      const activeSession = liveState.sessionSeq;
      const frameIntervalMs = 1000 / Math.max(1, liveState.status.fps || DEFAULT_BROADCAST_FPS);
      if (streamPushState.kind === 'idle' && now - lastStreamFrameAt >= frameIntervalMs) {
        lastStreamFrameAt = now;
        const width = liveState.status.width || DEFAULT_BROADCAST_WIDTH;
        const height = liveState.status.height || DEFAULT_BROADCAST_HEIGHT;
        const canvas = compositeStageToCanvas(width, height);
        // Milestone 4c-3: when the shell GPU program thread is active, it feeds
        // `twitch_stream` directly at 30 fps even while the window is minimised.
        if (!mixProgramStore.isActive && canvas !== null && typeof canvas.toBlob === 'function') {
          const token = ++nextPushToken;
          streamPushState = { kind: 'encoding', token };
          try {
            canvas.toBlob(
              (blob) => {
                if (
                  disposed ||
                  liveBroadcastStore.sessionSeq !== activeSession ||
                  !liveBroadcastStore.isLive ||
                  blob === null ||
                  streamPushState.kind !== 'encoding' ||
                  streamPushState.token !== token
                ) {
                  if (streamPushState.kind !== 'idle' && streamPushState.token === token) {
                    streamPushState = { kind: 'idle' };
                  }
                  return;
                }
                streamPushState = { kind: 'uploading', token };
                void blob
                  .arrayBuffer()
                  .then((buf) => {
                    if (
                      disposed ||
                      liveBroadcastStore.sessionSeq !== activeSession ||
                      streamPushState.kind !== 'uploading' ||
                      streamPushState.token !== token
                    ) {
                      return null;
                    }
                    return pushStreamFrame(new Uint8Array(buf));
                  })
                  .then((pushedCount) => {
                    if (
                      disposed ||
                      liveBroadcastStore.sessionSeq !== activeSession ||
                      !liveBroadcastStore.isLive ||
                      streamPushState.kind !== 'uploading' ||
                      streamPushState.token !== token
                    ) {
                      return;
                    }
                    if (pushedCount === null) {
                      return getStreamStatus().then((latest) => {
                        if (disposed) return;
                        if (liveBroadcastStore.reportDisconnect(activeSession, latest)) {
                          stopStreamCaptureLoop();
                          twitchDrawerOpen = true;
                        }
                      });
                    }
                    liveBroadcastStore.recordFramePushed(activeSession, pushedCount);
                    return;
                  })
                  .catch(() => {
                    // Non-fatal: release frame-push slot cleanly below.
                  })
                  .finally(() => {
                    if (streamPushState.kind !== 'idle' && streamPushState.token === token) {
                      streamPushState = { kind: 'idle' };
                    }
                  });
              },
              'image/jpeg',
              0.8,
            );
          } catch {
            if (streamPushState.token === token) {
              streamPushState = { kind: 'idle' };
            }
          }
        }
      }
      streamRafId = requestAnimationFrame(tick);
    };

    streamRafId = requestAnimationFrame(tick);
  }

  async function handleStartTwitchStream(event?: SubmitEvent): Promise<void> {
    event?.preventDefault();
    if (liveBroadcastStore.isPending) return;
    if (liveBroadcastStore.isLive) {
      await handleStopTwitchStream();
      return;
    }

    const activeSimulcastTargets = simulcastTargets
      .map((target) => target.trim())
      .filter((target) => target.length > 0)
      .slice(0, 3);

    const next = await liveBroadcastStore.start({
      ingestUrl: twitchIngestUrl.trim() || DEFAULT_BROADCAST_INGEST_URL,
      streamKey: twitchStreamKey.trim(),
      bitrateKbps: twitchBitrateKbps,
      width: DEFAULT_BROADCAST_WIDTH,
      height: DEFAULT_BROADCAST_HEIGHT,
      fps: DEFAULT_BROADCAST_FPS,
      ...(twitchAudioDevice !== null ? { audioDevice: twitchAudioDevice } : {}),
      ...(activeSimulcastTargets.length > 0 ? { simulcastTargets: activeSimulcastTargets } : {}),
    });
    if (!disposed && next.kind === 'live') {
      startStreamCaptureLoop();
    }
  }

  async function handleStopTwitchStream(): Promise<void> {
    if (liveBroadcastStore.isPending) return;
    stopStreamCaptureLoop();
    await liveBroadcastStore.stop();
  }

  onMount(() => {
    // The backend mixer shapes recorded and streamed audio, so the faders
    // start from its state rather than the store's seed values (which stay
    // only in browser preview, with no backend).
    void getBroadcastMixerStatus()
      .then((status) => {
        audioDelayMs = status.audio_delay_ms;
        if (typeof status.talkover_active === 'boolean') {
          talkoverActive = status.talkover_active;
        }
        const nextDsp: Record<string, AudioBusDspState> = { ...busDspState };
        for (const bus of status.buses) {
          if (
            bus.id === 'master' ||
            bus.id === 'mic' ||
            bus.id === 'media' ||
            bus.id === 'alerts'
          ) {
            videoMixerStore.applyBackendBus(bus.id, bus.gain_db, bus.muted, bus.solo);
            nextDsp[bus.id] = {
              pan: Number.isFinite(bus.pan) ? bus.pan : 0,
              gateEnabled: Boolean(bus.gate_enabled),
              compressorEnabled: Boolean(bus.compressor_enabled),
            };
          }
        }
        busDspState = nextDsp;
      })
      .catch(() => {
        // Browser preview without Tauri backend.
      });
    (globalThis as { __chromaticityMixMounted?: boolean }).__chromaticityMixMounted = true;
    void audioSnapshotStore.subscribe();
    void liveMediaStore.refreshVideoDevices();
    startProgramMirrorLoop();
    void (async () => {
      const snapshot = await getGpuCostTelemetry();
      if (!disposed && snapshot !== null && !adaptivePending) {
        gpuTelemetry = snapshot;
      }
    })();
    void (async () => {
      const devices = await listStreamAudioDevices();
      if (!disposed && devices.length > 0) {
        twitchAudioDeviceOptions = [
          { value: '', label: 'Silent (Visuals Only)' },
          PROGRAM_MIX_AUDIO_OPTION,
          ...devices,
        ];
        if (twitchAudioDevice === null) {
          twitchAudioDevice = PROGRAM_MIX_AUDIO_OPTION.value;
        }
      }
    })();
    void liveBroadcastStore.syncFromBackend().then((next) => {
      if (!disposed && next.kind === 'live') {
        startStreamCaptureLoop();
      }
    });
    const existingYt = youtubeLayerStore.state;
    if (existingYt.kind === 'ready') {
      youtubeUrlInput = existingYt.sourceUrl;
      triggerYouTubeNativeResolve(existingYt.videoId);
    }
  });

  onDestroy(() => {
    disposed = true;
    (globalThis as { __chromaticityMixMounted?: boolean }).__chromaticityMixMounted = false;
    stopStreamCaptureLoop();
    stopProgramMirrorLoop();
    if (programMirrorChannel !== null) {
      try {
        programMirrorChannel.postMessage({ clear: true });
      } catch {
        // Ignore closed channel.
      }
      programMirrorChannel.close();
      programMirrorChannel = null;
    }
    // Closing Mix sends the native output back to the scene, even when it
    // is set to hold the last Mix frame.
    mixProgramStore.clear();
    void clearProgramFrame();
    if (bridgeScratchCanvas !== null) {
      bridgeScratchCanvas.width = 0;
      bridgeScratchCanvas.height = 0;
      bridgeScratchCanvas = null;
    }
    if (meterRafId !== null && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(meterRafId);
      meterRafId = null;
    }
    if (offscreenStreamCanvas !== null) {
      offscreenStreamCanvas.width = 0;
      offscreenStreamCanvas.height = 0;
      offscreenStreamCanvas = null;
    }
    twitchStreamKey = '';
    liveMediaStore.disposeAll();
    clearConfirmDeleteTimer();
    cancelStudioFade();
    cancelStageDrag();
    recorderPushState = { kind: 'idle' };
    for (const id of Object.keys(bridgePushStates)) {
      delete bridgePushStates[id];
    }
  });

  const selectedLayer = $derived(videoMixerStore.selectedLayer);
  const youtubeMachine = $derived(youtubeLayerStore.state);
  const youtubeEmbedUrl = $derived(youtubeLayerStore.embedUrl);
  const previewLayers = $derived(videoMixerStore.layers);
  const programLayers = $derived(videoMixerStore.programLayers);
  const topProgramLayerId = $derived(
    programLayers.find((layer) => videoMixerStore.isLayerRendered(layer, programLayers))?.id ??
      null,
  );
  const isStudioMode = $derived(videoMixerStore.mode === 'studio');

  const chromaFilter = $derived(
    selectedLayer ? findFilter<ChromaKeyFilter>(selectedLayer, 'chromaKey') : null,
  );
  const lumaFilter = $derived(
    selectedLayer ? findFilter<LumaKeyFilter>(selectedLayer, 'lumaKey') : null,
  );
  const colorFilter = $derived(
    selectedLayer ? findFilter<ColorGradeFilter>(selectedLayer, 'colorGrade') : null,
  );
  const stylizeFilter = $derived(
    selectedLayer ? findFilter<StylizeFilter>(selectedLayer, 'stylize') : null,
  );
  const audioFilter = $derived(
    selectedLayer ? findFilter<AudioLinkFilter>(selectedLayer, 'audioLink') : null,
  );

  function findFilter<T extends LayerFilter>(layer: MixLayer, kind: T['kind']): T | null {
    const match = layer.filters.find((item) => item.kind === kind);
    return match ? (match as T) : null;
  }

  function sourceBadge(kind: LayerSourceKind): string {
    return LAYER_SOURCE_CATALOG.find((item) => item.kind === kind)?.badge ?? 'SRC';
  }

  function sourceColorVar(kind: LayerSourceKind): string {
    switch (kind) {
      case 'shader':
        return 'var(--color-primary)';
      case 'youtube':
        return 'var(--color-signal-red)';
      case 'webcam':
        return 'var(--color-signal-cyan)';
      case 'screen':
        return 'var(--color-signal-violet)';
      case 'syphon':
        return 'var(--color-signal-amber)';
      case 'media':
        return 'var(--color-signal-orange)';
      case 'text':
        return 'var(--color-signal-magenta)';
    }
  }

  function formatSignedDisplay(value: number, suffix: string): string {
    const abs = Math.abs(value);
    const formatted = Number.isInteger(abs) ? String(abs) : abs.toFixed(1);
    if (value < 0) return `−${formatted}${suffix}`;
    if (value > 0) return `+${formatted}${suffix}`;
    return `0${suffix}`;
  }

  function formatPercentDisplay(ratio: number): string {
    return `${Math.round(ratio * 100)}%`;
  }

  function cssBlendMode(mode: BlendMode): string {
    switch (mode) {
      case 'screen':
        return 'screen';
      case 'add':
        return 'plus-lighter';
      case 'multiply':
        return 'multiply';
      case 'overlay':
        return 'overlay';
      case 'hard-light':
        return 'hard-light';
      case 'difference':
        return 'difference';
      case 'exclusion':
        return 'exclusion';
      case 'luma-key':
        return 'lighten';
      case 'normal':
      case 'chroma-key':
        return 'normal';
    }
  }

  const liveAudioSnap = $derived(audioSnapshotStore.snapshot);

  function liveAudioBand(source: AudioLinkSource): number {
    const snap = liveAudioSnap;
    if (!snap) return 0;
    const b = snap.fft_bands;
    switch (source) {
      case 'bass':
        return Math.min(1, (b[0] + b[1]) * 0.65);
      case 'mid':
        return Math.min(1, ((b[2] + b[3] + b[4]) / 3) * 1.2);
      case 'high':
        return Math.min(1, ((b[5] + b[6] + b[7]) / 3) * 1.3);
      case 'beat':
        return Math.min(1, snap.peak);
    }
  }

  // OBS-grade per-channel 60fps meter ballistics (fast attack, 24 dB/s release,
  // 800 ms peak hold) so meters snap on kicks and fall smoothly like a real mixer.
  const meterBallistics: Record<string, MeterBallisticsState> = {
    master: { level: 0, peak: 0, peakHoldUntilMs: 0 },
    mic: { level: 0, peak: 0, peakHoldUntilMs: 0 },
    media: { level: 0, peak: 0, peakHoldUntilMs: 0 },
    alerts: { level: 0, peak: 0, peakHoldUntilMs: 0 },
  };
  let smoothedMeterLevels = $state<Record<string, number>>({
    master: 0,
    mic: 0,
    media: 0,
    alerts: 0,
  });
  let smoothedMeterPeaks = $state<Record<string, number>>({
    master: 0,
    mic: 0,
    media: 0,
    alerts: 0,
  });
  let lastMeterTickMs = 0;
  let meterRafId: number | null = null;

  /** Real per-bus peak/RMS amplitudes polled from Rust `BroadcastMixer` (10 Hz). */
  let backendBusMeters = $state<Record<string, number> | null>(null);

  $effect(() => {
    let active = true;
    const pollMeters = (): void => {
      void getBroadcastMixerStatus()
        .then((status) => {
          if (!active) return;
          const next: Record<string, number> = {};
          for (const bus of status.buses) {
            const rms = Math.max(bus.rms_left, bus.rms_right);
            const peak = Math.max(bus.peak_left, bus.peak_right);
            next[bus.id] = Math.max(rms, peak * 0.85);
          }
          backendBusMeters = next;
        })
        .catch(() => {
          // Browser-only preview without Tauri backend.
        });
    };
    pollMeters();
    const timer = setInterval(pollMeters, 100);
    return () => {
      active = false;
      clearInterval(timer);
    };
  });

  function rawChannelMeterTarget(channel: {
    readonly id: string;
    readonly gain: number;
    readonly level: number;
    readonly muted: boolean;
    readonly solo: boolean;
  }): number {
    const anySolo = videoMixerStore.audioChannels.some((ch) => ch.solo);
    if (channel.muted || (anySolo && !channel.solo)) return 0;
    const backendLevel = backendBusMeters?.[channel.id];
    if (backendLevel !== undefined) {
      return linearToMeterRatio(backendLevel);
    }
    const snap = liveAudioSnap;
    if (snap && channel.id === 'master') {
      const amp = Math.max(snap.rms, snap.peak * 0.85) * channel.gain;
      return linearToMeterRatio(amp);
    }
    return 0;
  }

  function stepAllMeters(now: number): void {
    const channels = videoMixerStore.audioChannels;
    const dtSec =
      lastMeterTickMs > 0 ? Math.min(0.1, Math.max(0.001, (now - lastMeterTickMs) / 1000)) : 0.016;
    lastMeterTickMs = now;

    const nextLevels: Record<string, number> = {};
    const nextPeaks: Record<string, number> = {};
    for (const ch of channels) {
      const target = rawChannelMeterTarget(ch);
      const next = stepMeterBallistics(meterBallistics[ch.id], target, dtSec, now);
      meterBallistics[ch.id] = next;
      nextLevels[ch.id] = next.level;
      nextPeaks[ch.id] = next.peak;
    }
    smoothedMeterLevels = nextLevels;
    smoothedMeterPeaks = nextPeaks;
  }

  function ensureMeterDecayLoop(): void {
    if (disposed || meterRafId !== null || typeof requestAnimationFrame !== 'function') return;
    const decayTick = (now: number): void => {
      meterRafId = null;
      if (disposed) return;
      stepAllMeters(now);
      const anyActive = Object.values(meterBallistics).some(
        (st) => st.level > 0.0005 || st.peak > 0.0005,
      );
      if (anyActive) {
        meterRafId = requestAnimationFrame(decayTick);
      } else {
        lastMeterTickMs = 0;
      }
    };
    meterRafId = requestAnimationFrame(decayTick);
  }

  $effect(() => {
    const _snap = liveAudioSnap;
    const _channels = videoMixerStore.audioChannels;
    const _backend = backendBusMeters;
    void _snap;
    void _channels;
    void _backend;
    const now = typeof performance !== 'undefined' ? performance.now() : 0;
    if (meterRafId === null) {
      stepAllMeters(now);
      const anyActive = Object.values(meterBallistics).some(
        (st) => st.level > 0.0005 || st.peak > 0.0005,
      );
      if (anyActive) {
        ensureMeterDecayLoop();
      }
    }
  });

  function liveChannelMeterLevel(channel: {
    readonly id: string;
    readonly gain: number;
    readonly level: number;
    readonly muted: boolean;
    readonly solo: boolean;
  }): number {
    return smoothedMeterLevels[channel.id] ?? rawChannelMeterTarget(channel);
  }

  function liveChannelPeakLevel(channelId: string): number {
    return smoothedMeterPeaks[channelId] ?? 0;
  }

  $effect(() => {
    const mediaCh = videoMixerStore.audioChannels.find((ch) => ch.id === 'media');
    const el = youtubeVideoEl;
    if (!mediaCh || !el) return;
    el.volume = Math.max(0, Math.min(1, mediaCh.gain));
    const anySolo = videoMixerStore.audioChannels.some((ch) => ch.solo);
    const busMuted = mediaCh.muted || (anySolo && !mediaCh.solo);
    const ytMuted = youtubeMachine.kind === 'ready' ? youtubeMachine.muted : true;
    el.muted = ytMuted || busMuted;
  });

  function resolveEffectiveKeying(layer: MixLayer): {
    readonly chromaKey: ChromaKeyFilter | null;
    readonly lumaKey: LumaKeyFilter | null;
    readonly quadMirror: boolean;
    readonly active: boolean;
  } {
    const ck = findFilter<ChromaKeyFilter>(layer, 'chromaKey');
    const lk = findFilter<LumaKeyFilter>(layer, 'lumaKey');
    const stylize = findFilter<StylizeFilter>(layer, 'stylize');
    const quadMirror = Boolean(stylize?.enabled && stylize.mirror === 'quad');
    const effectiveCk = ck?.enabled
      ? ck
      : layer.blendMode === 'chroma-key' && ck
        ? { ...ck, enabled: true }
        : null;
    const effectiveLk = lk?.enabled
      ? lk
      : layer.blendMode === 'luma-key' && lk
        ? { ...lk, enabled: true }
        : null;
    return {
      chromaKey: effectiveCk,
      lumaKey: effectiveLk,
      quadMirror,
      active: effectiveCk !== null || effectiveLk !== null || quadMirror,
    };
  }

  function effectiveRgbSplit(layer: MixLayer): number {
    const stylize = findFilter<StylizeFilter>(layer, 'stylize');
    const audio = findFilter<AudioLinkFilter>(layer, 'audioLink');
    const base = stylize?.enabled ? stylize.chromaticAberration : 0;
    const pulse = audio?.enabled ? Math.max(0.15, liveAudioBand(audio.source)) : 0;
    const audioOffset =
      audio?.enabled && audio.target === 'rgb-split' ? audio.amount * 10 * pulse : 0;
    return Math.round((base + audioOffset) * 10) / 10;
  }

  function layerMediaStyle(layer: MixLayer): string {
    const audio = findFilter<AudioLinkFilter>(layer, 'audioLink');
    const pulse = audio?.enabled ? liveAudioBand(audio.source) : 0;
    const parts = [`filter: ${buildLayerCssFilter(layer, pulse)}`];
    const stylize = findFilter<StylizeFilter>(layer, 'stylize');
    if (stylize?.enabled) {
      if (stylize.mirror === 'horizontal') {
        parts.push('transform: scaleX(-1)');
      } else if (stylize.mirror === 'vertical') {
        parts.push('transform: scaleY(-1)');
      }
    }
    return parts.join('; ');
  }

  function handleApplyFxPreset(layerId: string, presetId: FxPresetId): void {
    videoMixerStore.applyFxPreset(layerId, presetId);
  }

  function layerStageStyle(layer: MixLayer, zIndex: number): string {
    const { x, y, scaleX, scaleY, rotationDeg } = layer.transform;
    const { top, right, bottom, left } = layer.crop;
    const blend = cssBlendMode(layer.blendMode);
    const audio = findFilter<AudioLinkFilter>(layer, 'audioLink');
    const pulse = audio?.enabled ? liveAudioBand(audio.source) : 0;
    const effOpacity =
      audio?.enabled && audio.target === 'opacity'
        ? Math.max(
            0.05,
            Math.min(1, layer.opacity * (1 - audio.amount * 0.65 + pulse * audio.amount)),
          )
        : layer.opacity;
    const scaleBoost =
      audio?.enabled && audio.target === 'scale' ? 1 + pulse * audio.amount * 0.25 : 1;
    const effScaleX = Math.round(scaleX * scaleBoost * 1000) / 1000;
    const effScaleY = Math.round(scaleY * scaleBoost * 1000) / 1000;
    return [
      `z-index: ${zIndex}`,
      `opacity: ${effOpacity}`,
      `mix-blend-mode: ${blend}`,
      `transform: translate(${x}%, ${y}%) scale(${effScaleX}, ${effScaleY}) rotate(${rotationDeg}deg)`,
      `clip-path: inset(${top}% ${right}% ${bottom}% ${left}%)`,
    ].join('; ');
  }

  function activeFilterCount(layer: MixLayer): number {
    return layer.filters.filter((item) => item.enabled).length;
  }

  function handleAddSource(kind: LayerSourceKind): void {
    videoMixerStore.addLayer(kind);
    addMenuOpen = false;
  }

  function cancelStageDrag(): void {
    dragState = { kind: 'idle' };
  }

  function startMoveDrag(event: PointerEvent, layer: MixLayer): void {
    if (event.button !== 0) return;
    videoMixerStore.selectLayer(layer.id);
    if (layer.locked) return;

    event.stopPropagation();
    const target = event.currentTarget as HTMLElement | null;
    target?.setPointerCapture?.(event.pointerId);

    dragState = {
      kind: 'move',
      pointerId: event.pointerId,
      layerId: layer.id,
      startClientX: event.clientX,
      startClientY: event.clientY,
      originX: layer.transform.x,
      originY: layer.transform.y,
      originScaleX: layer.transform.scaleX,
      originScaleY: layer.transform.scaleY,
      snapGuideX: Math.abs(layer.transform.x) <= 2,
      snapGuideY: Math.abs(layer.transform.y) <= 2,
    };
  }

  function startResizeDrag(event: PointerEvent, layer: MixLayer, corner: ResizeCorner): void {
    if (event.button !== 0 || layer.locked) return;
    event.stopPropagation();
    const target = event.currentTarget as HTMLElement | null;
    target?.setPointerCapture?.(event.pointerId);

    dragState = {
      kind: 'resize',
      pointerId: event.pointerId,
      layerId: layer.id,
      startClientX: event.clientX,
      startClientY: event.clientY,
      originX: layer.transform.x,
      originY: layer.transform.y,
      originScaleX: layer.transform.scaleX,
      originScaleY: layer.transform.scaleY,
      corner,
    };
  }

  function handleStagePointerMove(event: PointerEvent): void {
    const active = dragState;
    if (active.kind === 'idle' || active.pointerId !== event.pointerId) return;

    const rect = stageCanvasEl?.getBoundingClientRect();
    const width = rect && rect.width > 0 ? rect.width : 640;
    const height = rect && rect.height > 0 ? rect.height : 360;
    const dxPct = ((event.clientX - active.startClientX) / width) * 100;
    const dyPct = ((event.clientY - active.startClientY) / height) * 100;

    if (active.kind === 'move') {
      let nextX = active.originX + dxPct;
      let nextY = active.originY + dyPct;

      const nextSnapX = Math.abs(nextX) <= 2.2;
      if (nextSnapX) {
        nextX = 0;
      }

      const nextSnapY = Math.abs(nextY) <= 2.2;
      if (nextSnapY) {
        nextY = 0;
      }

      if (active.snapGuideX !== nextSnapX || active.snapGuideY !== nextSnapY) {
        dragState = { ...active, snapGuideX: nextSnapX, snapGuideY: nextSnapY };
      }

      videoMixerStore.updateTransform(active.layerId, { x: nextX, y: nextY });
    } else {
      const signX = active.corner === 'nw' || active.corner === 'sw' ? -1 : 1;
      const signY = active.corner === 'nw' || active.corner === 'ne' ? -1 : 1;
      const deltaX = (dxPct / 100) * signX * 1.4;
      const deltaY = (dyPct / 100) * signY * 1.4;
      videoMixerStore.updateTransform(active.layerId, {
        scaleX: active.originScaleX + deltaX,
        scaleY: active.originScaleY + deltaY,
      });
    }
  }

  function handleStagePointerUp(event: PointerEvent): void {
    if (dragState.kind !== 'idle' && dragState.pointerId === event.pointerId) {
      cancelStageDrag();
    }
  }

  function handleStagePointerCancel(event: PointerEvent): void {
    if (dragState.kind !== 'idle' && dragState.pointerId === event.pointerId) {
      cancelStageDrag();
    }
  }

  let fadeTransitionRafId: number | null = null;

  function cancelStudioFade(): void {
    if (fadeTransitionRafId !== null && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(fadeTransitionRafId);
    }
    fadeTransitionRafId = null;
  }

  function triggerStudioFade(durationMs = 600): void {
    if (!isStudioMode) return;
    cancelStudioFade();
    if (typeof requestAnimationFrame !== 'function') {
      videoMixerStore.cutToProgram();
      return;
    }
    const startAt = performance.now();
    const step = (now: number): void => {
      if (disposed || !isStudioMode) {
        fadeTransitionRafId = null;
        return;
      }
      const t = Math.min(1, (now - startAt) / durationMs);
      videoMixerStore.setTransitionProgress(t);
      if (t < 1) {
        fadeTransitionRafId = requestAnimationFrame(step);
      } else {
        fadeTransitionRafId = null;
      }
    };
    fadeTransitionRafId = requestAnimationFrame(step);
  }

  function parseNumericInput(event: Event): number {
    const input = event.currentTarget as HTMLInputElement;
    return Number(input.value);
  }

  async function handleToggleAdaptiveScale(): Promise<void> {
    if (stageOutputStatusStore.isAdaptivePending) return;
    const nextEnabled = !gpuTelemetry.adaptive_enabled;
    stageOutputStatusStore.setAdaptivePending(true);
    try {
      const updated = await setAdaptiveScaleEnabled(nextEnabled);
      if (disposed) return;
      if (updated !== null) {
        gpuTelemetry = updated;
      } else {
        gpuTelemetry = {
          ...gpuTelemetry,
          adaptive_enabled: nextEnabled,
          current_scale: nextEnabled ? gpuTelemetry.current_scale : 1,
        };
      }
    } finally {
      stageOutputStatusStore.setAdaptivePending(false);
    }
  }

  async function handleSaveReplay(): Promise<void> {
    if (stageOutputStatusStore.replay === 'saving') return;
    clearConfirmDeleteTimer();
    cancelStudioFade();
    cancelStageDrag();
    recorderPushState = { kind: 'idle' };
    for (const id of Object.keys(bridgePushStates)) {
      delete bridgePushStates[id];
    }
    await stageOutputStatusStore.saveReplay();
  }
</script>

<svelte:window
  onkeydown={(e) => {
    if (addMenuOpen && e.key === 'Escape') {
      addMenuOpen = false;
    }
  }}
/>

<div class="mix" data-testid="mix-view" data-mode={videoMixerStore.mode}>
  <div class="mix__workspace">
    <!-- LEFT PANE: LAYER STACK -->
    <aside class="mix__pane mix__layers" aria-label="Layer Stack">
      <div class="mix__pane-header">
        <div class="mix__pane-title-group">
          <h2 class="mix__pane-title">Layers</h2>
          <span class="mix__count-pill" aria-label="{previewLayers.length} layers">
            {previewLayers.length}
          </span>
        </div>

        <div class="mix__add-wrap">
          <button
            type="button"
            class="mix__btn mix__btn--primary"
            aria-expanded={addMenuOpen}
            aria-haspopup="menu"
            onclick={() => (addMenuOpen = !addMenuOpen)}
          >
            + Add Source
          </button>

          {#if addMenuOpen}
            <div class="mix__source-menu" role="menu" aria-label="Add video source">
              {#each LAYER_SOURCE_CATALOG as item (item.kind)}
                <button
                  type="button"
                  role="menuitem"
                  class="mix__source-option"
                  onclick={() => handleAddSource(item.kind)}
                >
                  <span
                    class="mix__kind-badge"
                    style={`--kind-color: ${sourceColorVar(item.kind)}`}
                  >
                    {item.badge}
                  </span>
                  <span class="mix__source-label">{item.label}</span>
                </button>
              {/each}
            </div>
          {/if}
        </div>
      </div>

      <div class="mix__layer-list" role="list" aria-label="Compositor layers">
        {#if previewLayers.length === 0}
          <div class="mix__empty-stack">
            <p>No layers on stage.</p>
            <p class="mix__empty-hint">Use + Add Source to add a shader, feed, or overlay.</p>
          </div>
        {:else}
          {#each previewLayers as layer, index (layer.id)}
            {@const isSelected = layer.id === videoMixerStore.selectedLayerId}
            {@const isRendered = videoMixerStore.isLayerRendered(layer, previewLayers)}
            {@const fxCount = activeFilterCount(layer)}
            <div
              role="listitem"
              class="mix__layer-row"
              class:mix__layer-row--selected={isSelected}
              class:mix__layer-row--dim={!isRendered}
              data-layer-id={layer.id}
            >
              <button
                type="button"
                class="mix__layer-select"
                aria-current={isSelected ? 'true' : undefined}
                onclick={() => videoMixerStore.selectLayer(layer.id)}
              >
                <span class="mix__z-tag">Z{previewLayers.length - index}</span>
                <span class="mix__kind-badge" style={`--kind-color: ${sourceColorVar(layer.kind)}`}>
                  {sourceBadge(layer.kind)}
                </span>
                <span class="mix__layer-meta">
                  <span class="mix__layer-name">{layer.name}</span>
                  <span class="mix__layer-sub">
                    {layer.blendMode} · {formatPercentDisplay(layer.opacity)}
                    {#if layer.kind === 'shader'}
                      · {resolveShaderScene(layer).label}
                    {/if}
                    {#if fxCount > 0}
                      · {fxCount} FX
                    {/if}
                  </span>
                </span>
              </button>

              <div class="mix__layer-actions">
                <button
                  type="button"
                  class="mix__icon-btn"
                  class:mix__icon-btn--on={layer.visible}
                  aria-label="{layer.visible ? 'Hide' : 'Show'} {layer.name}"
                  aria-pressed={layer.visible}
                  title={layer.visible ? 'Visible' : 'Hidden'}
                  onclick={() => videoMixerStore.toggleVisible(layer.id)}
                >
                  {layer.visible ? 'V' : '—'}
                </button>
                <button
                  type="button"
                  class="mix__icon-btn"
                  class:mix__icon-btn--warn={layer.locked}
                  aria-label="{layer.locked ? 'Unlock' : 'Lock'} {layer.name}"
                  aria-pressed={layer.locked}
                  title={layer.locked ? 'Locked' : 'Unlocked'}
                  onclick={() => videoMixerStore.toggleLocked(layer.id)}
                >
                  L
                </button>
                <button
                  type="button"
                  class="mix__icon-btn"
                  class:mix__icon-btn--solo={layer.solo}
                  aria-label="Solo {layer.name}"
                  aria-pressed={layer.solo}
                  title="Solo layer"
                  onclick={() => videoMixerStore.toggleSolo(layer.id)}
                >
                  S
                </button>
                <button
                  type="button"
                  class="mix__icon-btn"
                  aria-label="Move {layer.name} up"
                  disabled={index === 0}
                  title="Move layer up"
                  onclick={() => videoMixerStore.moveLayer(layer.id, 'up')}
                >
                  ↑
                </button>
                <button
                  type="button"
                  class="mix__icon-btn"
                  aria-label="Move {layer.name} down"
                  disabled={index === previewLayers.length - 1}
                  title="Move layer down"
                  onclick={() => videoMixerStore.moveLayer(layer.id, 'down')}
                >
                  ↓
                </button>
                <button
                  type="button"
                  class="mix__icon-btn mix__icon-btn--danger"
                  style="margin-left: auto;"
                  aria-label={confirmDeleteLayerId === layer.id
                    ? `Confirm remove ${layer.name}`
                    : `Remove ${layer.name}`}
                  disabled={layer.locked}
                  title={layer.locked
                    ? 'Unlock layer to delete'
                    : confirmDeleteLayerId === layer.id
                      ? 'Click again to confirm removing layer'
                      : 'Remove layer (click twice to confirm)'}
                  onclick={() => handleRemoveLayerClick(layer.id)}
                >
                  {confirmDeleteLayerId === layer.id ? 'Del?' : '×'}
                </button>
              </div>
            </div>
          {/each}
        {/if}
      </div>
    </aside>

    <!-- CENTER PANE: INTERACTIVE STAGE CANVAS -->
    <section
      class="mix__stage-pane"
      aria-label="Compositor Stage"
      onpointermove={handleStagePointerMove}
      onpointerup={handleStagePointerUp}
      onpointercancel={handleStagePointerCancel}
      onlostpointercapture={handleStagePointerCancel}
    >
      <header class="mix__stage-header">
        <div class="mix__mode-group" role="group" aria-label="Compositor output mode">
          <button
            type="button"
            class="mix__seg-btn"
            class:mix__seg-btn--active={!isStudioMode}
            aria-pressed={!isStudioMode}
            onclick={() => videoMixerStore.setMixMode('live')}
          >
            Live
          </button>
          <button
            type="button"
            class="mix__seg-btn"
            class:mix__seg-btn--active={isStudioMode}
            aria-pressed={isStudioMode}
            onclick={() => videoMixerStore.setMixMode('studio')}
          >
            Studio Mode
          </button>
        </div>

        <div class="mix__collections" aria-label="Scene Collections">
          <select
            class="mix__collection-select"
            aria-label="Scene Collection"
            data-testid="mix-collection-select"
            value={videoMixerStore.activeCollectionId}
            onchange={(e) => videoMixerStore.switchCollection(e.currentTarget.value)}
          >
            {#each videoMixerStore.collections as col (col.id)}
              <option value={col.id}>{col.name}</option>
            {/each}
          </select>
          <button
            type="button"
            class="mix__btn"
            data-testid="mix-collection-save"
            title="Save current layer stack as a new Mix Scene Collection"
            onclick={() =>
              videoMixerStore.createCollection(`Set ${videoMixerStore.collections.length + 1}`)}
          >
            + Save Set
          </button>
        </div>

        <div class="mix__stage-controls">
          {#if isStudioMode}
            <button
              type="button"
              class="mix__btn mix__btn--transition"
              onclick={() => videoMixerStore.cutToProgram()}
            >
              Transition → Program
            </button>
            <button
              type="button"
              class="mix__btn"
              data-testid="mix-fade-btn"
              title="Smoothly transition Preview into Program over 600 ms"
              onclick={() => triggerStudioFade(600)}
            >
              Fade → Program
            </button>
            <select
              class="mix__select mix__select--transition"
              aria-label="Transition mode"
              data-testid="mix-transition-mode"
              value={studioTransitionMode}
              onchange={(e) => {
                studioTransitionMode = parseTransitionMode(
                  (e.currentTarget as HTMLSelectElement).value,
                );
              }}
            >
              {#each STUDIO_TRANSITION_MODES as mode (mode.value)}
                <option value={mode.value}>{mode.label}</option>
              {/each}
            </select>
            <input
              type="range"
              min="0"
              max="1"
              step="0.01"
              class="mix__tbar"
              aria-label="Studio transition T-bar"
              data-testid="mix-tbar"
              value={String(videoMixerStore.transitionProgress)}
              oninput={(e) => {
                cancelStudioFade();
                videoMixerStore.setTransitionProgress(parseNumericInput(e));
              }}
            />
          {/if}

          <button
            type="button"
            class="mix__btn"
            disabled={!selectedLayer || selectedLayer.locked}
            onclick={() => selectedLayer && videoMixerStore.fitToCanvas(selectedLayer.id)}
          >
            Fit
          </button>
          <button
            type="button"
            class="mix__btn"
            disabled={!selectedLayer || selectedLayer.locked}
            onclick={() => selectedLayer && videoMixerStore.resetTransform(selectedLayer.id)}
          >
            Reset
          </button>
          <button
            type="button"
            class="mix__btn mix__btn--compact"
            class:mix__btn--webcam-live={webcamStream !== null}
            data-testid="mix-webcam-toggle"
            aria-pressed={webcamStream !== null}
            disabled={webcamPending}
            onclick={() => (webcamStream !== null ? stopWebcam() : void startWebcam())}
          >
            {webcamPending ? 'Starting…' : webcamStream !== null ? 'Stop Webcam' : 'Start Webcam'}
          </button>
          {#if liveMediaStore.videoDevices.length > 0}
            <select
              class="mix__select mix__select--camera"
              aria-label="Camera device"
              data-testid="mix-camera-select"
              value={liveMediaStore.selectedCameraId}
              onchange={(e) => {
                const selectEl = e.currentTarget as HTMLSelectElement;
                const nextId = selectEl.value;
                liveMediaStore.setSelectedCameraId(nextId);
                if (selectedLayer?.kind === 'webcam') {
                  const camIdx = Math.max(
                    0,
                    liveMediaStore.videoDevices.findIndex((cam) => cam.deviceId === nextId),
                  );
                  videoMixerStore.setLayerWebcamIndex(selectedLayer.id, camIdx);
                }
                if (webcamStream !== null) {
                  void liveMediaStore.startWebcam(nextId);
                }
              }}
            >
              <option value="">Default camera</option>
              {#each liveMediaStore.videoDevices as cam (cam.deviceId)}
                <option value={cam.deviceId}>{cam.label}</option>
              {/each}
            </select>
          {/if}
          {#if webcamError !== null}
            <span class="mix__webcam-error" role="alert" data-testid="mix-webcam-error">
              {webcamError}
            </span>
          {/if}
          <span
            class="mix__gpu-badge"
            class:mix__gpu-badge--light={gpuTelemetry.tier === 'Light'}
            class:mix__gpu-badge--medium={gpuTelemetry.tier === 'Medium'}
            class:mix__gpu-badge--heavy={gpuTelemetry.tier === 'Heavy'}
            data-testid="mix-gpu-tier"
            data-tier={gpuTelemetry.tier.toLowerCase()}
            aria-label="GPU cost tier {gpuTelemetry.tier}, render scale {formatPercentDisplay(
              gpuTelemetry.current_scale,
            )}"
            title="GPU EMA {gpuTelemetry.ema_ms.toFixed(
              1,
            )} ms · {gpuTelemetry.scaled_width}×{gpuTelemetry.scaled_height}"
          >
            GPU {gpuTelemetry.tier} · {formatPercentDisplay(gpuTelemetry.current_scale)}
          </span>
          <button
            type="button"
            class="mix__btn mix__btn--compact"
            class:mix__btn--active={gpuTelemetry.adaptive_enabled}
            data-testid="mix-adaptive-scale"
            aria-pressed={gpuTelemetry.adaptive_enabled}
            disabled={adaptivePending}
            title="Automatically scale render resolution on heavy scenes to lock 60 FPS"
            onclick={() => void handleToggleAdaptiveScale()}
          >
            Adaptive Scale
          </button>
          <button
            type="button"
            class="mix__btn mix__btn--compact"
            data-testid="mix-save-replay"
            disabled={replayStatus === 'saving'}
            title="Save rolling replay buffer to MP4 (Shift+R)"
            onclick={() => void handleSaveReplay()}
          >
            {replayStatus === 'saving' ? 'Saving…' : 'Save Replay'}
          </button>
          <select
            class="mix__select mix__select--replay-duration"
            aria-label="Replay buffer duration"
            data-testid="mix-replay-duration"
            title="Rolling replay buffer duration"
            value={String(replayDurationSecs)}
            onchange={(e) => {
              const nextSecs = Number((e.currentTarget as HTMLSelectElement).value);
              if (Number.isFinite(nextSecs) && nextSecs > 0) {
                void stageOutputStatusStore.setReplayDuration(nextSecs);
              }
            }}
          >
            {#if !REPLAY_DURATION_PRESETS.includes(replayDurationSecs)}
              <option value={String(replayDurationSecs)}>{replayDurationSecs}s</option>
            {/if}
            {#each REPLAY_DURATION_PRESETS as secs (secs)}
              <option value={String(secs)}>{secs}s</option>
            {/each}
          </select>
          {#if replayStatus === 'saved'}
            <span
              class="mix__replay-badge mix__replay-badge--saved"
              role="status"
              data-testid="mix-replay-status"
            >
              Replay Saved
            </span>
          {:else if replayStatus === 'preview'}
            <span
              class="mix__replay-badge mix__replay-badge--preview"
              role="status"
              data-testid="mix-replay-status"
            >
              Desktop Only
            </span>
          {/if}
          <button
            type="button"
            class="mix__btn mix__btn--compact"
            class:mix__btn--twitch-live={streamStatus.is_live}
            data-testid="mix-twitch-toggle"
            aria-expanded={twitchDrawerOpen}
            aria-controls="mix-twitch-drawer"
            onclick={() => (twitchDrawerOpen = !twitchDrawerOpen)}
          >
            {streamStatus.is_live ? 'Twitch Live' : 'Stream to Twitch'}
          </button>
          <button
            type="button"
            class="mix__btn mix__btn--compact"
            class:mix__btn--active={twitchChatStore.dockOpen}
            data-testid="mix-twitch-chat-toggle"
            aria-pressed={twitchChatStore.dockOpen ? 'true' : 'false'}
            onclick={() => twitchChatStore.toggleDock()}
          >
            Twitch Chat{#if twitchChatStore.unreadCount > 0}
              ({twitchChatStore.unreadCount > 99 ? '99+' : twitchChatStore.unreadCount}){/if}
          </button>
          {#if streamStatus.is_live}
            <span class="mix__twitch-live-badge" role="status" data-testid="mix-twitch-live-badge">
              <span class="mix__live-dot" aria-hidden="true"></span>
              <span>LIVE · TWITCH</span>
              <span class="mix__twitch-meta">
                {streamStatus.encoder} · {streamStatus.frames_pushed}f
              </span>
            </span>
          {/if}
          {#if liveBroadcastStore.isLive || localRecordingActive}
            <div
              class="mix__live-stats"
              data-testid="mix-live-stats"
              aria-live="off"
              aria-label="Live broadcast and recording stats"
            >
              {#if liveBroadcastStore.isLive}
                <span class="mix__live-stat" data-testid="mix-live-stats-stream">
                  <span class="mix__live-stat-label">STREAM</span>
                  <span class="mix__live-stat-value">{streamElapsedDisplay}</span>
                  <span class="mix__live-stat-sep" aria-hidden="true">·</span>
                  <span class="mix__live-stat-value">{liveBroadcastStore.framesSent}f</span>
                  {#if (streamStatus.simulcast_count ?? 0) > 0}
                    <span class="mix__live-stat-sep" aria-hidden="true">·</span>
                    <span class="mix__live-stat-simulcast" data-testid="mix-live-stats-simulcast">
                      +{streamStatus.simulcast_count} simulcast
                    </span>
                  {/if}
                </span>
              {/if}
              {#if streamHasWarning}
                <span
                  class="mix__live-stat-warn"
                  data-testid="mix-live-stats-warning"
                  title={streamError ?? streamStatus.last_error ?? 'Stream warning'}
                >
                  {streamStatus.state === 'reconnecting' ? 'RECONNECTING' : 'WARN'}
                </span>
              {/if}
              {#if localRecordingActive}
                <span class="mix__live-stat" data-testid="mix-live-stats-rec">
                  <span class="mix__live-stat-label mix__live-stat-label--rec">REC</span>
                  <span class="mix__live-stat-value">{recElapsedDisplay}</span>
                  <span class="mix__live-stat-sep" aria-hidden="true">·</span>
                  <span class="mix__live-stat-value">
                    {stageOutputStatusStore.fragmentsWritten} frag
                  </span>
                  <span class="mix__live-stat-sep" aria-hidden="true">·</span>
                  <span class="mix__live-stat-value">{replayDurationSecs}s replay</span>
                </span>
              {/if}
            </div>
          {/if}
          <span class="mix__res-badge" aria-label="Output resolution">
            {DEFAULT_BROADCAST_WIDTH}×{DEFAULT_BROADCAST_HEIGHT} · {DEFAULT_BROADCAST_FPS} FPS
          </span>
        </div>
      </header>

      {#if twitchDrawerOpen}
        <div
          id="mix-twitch-drawer"
          class="mix__twitch-drawer"
          role="region"
          aria-label="Twitch Live Broadcast"
          data-testid="mix-twitch-drawer"
        >
          <form
            class="mix__twitch-form"
            onsubmit={(e) => void handleStartTwitchStream(e)}
            novalidate
          >
            <div class="mix__twitch-fields">
              <div class="mix__field mix__twitch-field--url">
                <label class="mix__mini-label" for="mix-twitch-ingest-url">Ingest URL</label>
                <input
                  id="mix-twitch-ingest-url"
                  type="url"
                  class="mix__text-input"
                  bind:value={twitchIngestUrl}
                  placeholder="rtmp://live.twitch.tv/app or srt://host:9000"
                  title="Supports rtmps://, rtmp://, or srt:// ingest URLs"
                  autocomplete="off"
                  spellcheck={false}
                  disabled={streamStatus.is_live || streamPending}
                />
              </div>

              <div class="mix__field mix__twitch-field--key">
                <label class="mix__mini-label" for="mix-twitch-stream-key">Stream Key</label>
                <input
                  id="mix-twitch-stream-key"
                  type="password"
                  class="mix__text-input"
                  bind:value={twitchStreamKey}
                  placeholder="live_••••••••"
                  autocomplete="off"
                  spellcheck={false}
                  disabled={streamStatus.is_live || streamPending}
                />
              </div>

              <div class="mix__field mix__twitch-field--bitrate">
                <label class="mix__mini-label" for="mix-twitch-bitrate">Bitrate</label>
                <select
                  id="mix-twitch-bitrate"
                  class="mix__select"
                  value={String(twitchBitrateKbps)}
                  disabled={streamStatus.is_live || streamPending}
                  onchange={(e) => {
                    const next = Number((e.currentTarget as HTMLSelectElement).value);
                    if (Number.isFinite(next) && next > 0) twitchBitrateKbps = next;
                  }}
                >
                  {#each TWITCH_BITRATE_OPTIONS as kbps (kbps)}
                    <option value={String(kbps)}>{kbps} kbps</option>
                  {/each}
                </select>
              </div>

              <div class="mix__field mix__twitch-field--audio">
                <label class="mix__mini-label" for="mix-twitch-audio">Audio Source</label>
                <select
                  id="mix-twitch-audio"
                  data-testid="mix-twitch-audio"
                  class="mix__select"
                  value={twitchAudioDevice ?? ''}
                  disabled={streamStatus.is_live || streamPending}
                  onchange={(e) => {
                    const raw = (e.currentTarget as HTMLSelectElement).value;
                    twitchAudioDevice = raw.length > 0 ? raw : null;
                  }}
                >
                  {#each twitchAudioDeviceOptions as opt (opt.value)}
                    <option value={opt.value}>{opt.label}</option>
                  {/each}
                </select>
              </div>

              <div class="mix__twitch-submit">
                <button
                  type="submit"
                  class="mix__btn"
                  class:mix__btn--primary={!streamStatus.is_live}
                  class:mix__btn--danger={streamStatus.is_live}
                  data-testid="mix-twitch-start"
                  disabled={streamPending}
                >
                  {#if streamPending}
                    {streamStatus.is_live ? 'Stopping…' : 'Connecting…'}
                  {:else if streamStatus.is_live}
                    Stop Stream
                  {:else}
                    Start Twitch Stream
                  {/if}
                </button>
              </div>
            </div>

            <details class="mix__simulcast" data-testid="mix-simulcast-details">
              <summary class="mix__simulcast-summary">Simulcast (up to 3 extra targets)</summary>
              <div class="mix__simulcast-list">
                {#each simulcastTargets as target, index (index)}
                  <div class="mix__field mix__simulcast-field">
                    <label class="mix__mini-label" for={`mix-simulcast-target-${index}`}>
                      Target {index + 1}
                    </label>
                    <input
                      id={`mix-simulcast-target-${index}`}
                      type="password"
                      class="mix__text-input"
                      data-testid={`mix-simulcast-target-${index}`}
                      value={target}
                      placeholder="rtmps://... or srt://host:9000"
                      autocomplete="off"
                      spellcheck={false}
                      disabled={streamStatus.is_live || streamPending}
                      oninput={(e) => {
                        const next = [...simulcastTargets];
                        next[index] = (e.currentTarget as HTMLInputElement).value;
                        simulcastTargets = next;
                      }}
                    />
                  </div>
                {/each}
              </div>
              <p class="mix__simulcast-hint">
                Supports rtmps://, rtmp://, or srt:// destinations. Target URLs are never persisted
                or logged.
              </p>
            </details>

            {#if streamError !== null}
              <p class="mix__yt-error" role="alert" data-testid="mix-twitch-error">
                {streamError}
              </p>
            {/if}

            {#if streamStatus.is_live}
              <p class="mix__twitch-telemetry" data-testid="mix-twitch-telemetry">
                Encoder: <code>{streamStatus.encoder}</code> · Frames pushed:
                <code>{streamStatus.frames_pushed}</code> · {streamStatus.width}×{streamStatus.height}
                @ {streamStatus.fps} FPS · {streamStatus.bitrate_kbps} kbps
              </p>
            {/if}
          </form>
        </div>
      {/if}

      <div class="mix__monitors" class:mix__monitors--studio={isStudioMode}>
        <!-- Primary interactive monitor (Live Program OR Studio Preview) -->
        <div class="mix__monitor-frame">
          <div class="mix__monitor-bar">
            <span
              class="mix__tally"
              class:mix__tally--preview={isStudioMode || !streamStatus.is_live}
              class:mix__tally--program={!isStudioMode && streamStatus.is_live}
            >
              {isStudioMode
                ? 'PREVIEW'
                : streamStatus.is_live
                  ? 'PROGRAM · LIVE'
                  : 'PROGRAM · STANDBY'}
            </span>
            {#if selectedLayer}
              <span class="mix__monitor-readout">
                {selectedLayer.name} · X {formatSignedDisplay(selectedLayer.transform.x, '%')} · Y
                {formatSignedDisplay(selectedLayer.transform.y, '%')} ·
                {formatPercentDisplay(selectedLayer.transform.scaleX)}
              </span>
            {/if}
          </div>

          <div
            bind:this={stageCanvasEl}
            class="mix__canvas"
            data-testid="mix-stage-canvas"
            aria-label={isStudioMode ? 'Studio Preview Canvas' : 'Live Program Canvas'}
          >
            <!-- Subtle checkerboard / grid studio floor -->
            <div class="mix__canvas-grid" aria-hidden="true"></div>

            <!-- Render bottom-to-top so index 0 sits at highest z-index -->
            {#each [...previewLayers].reverse() as layer, revIndex (layer.id)}
              {#if videoMixerStore.isLayerRendered(layer, previewLayers)}
                {@const isSelected = layer.id === videoMixerStore.selectedLayerId}
                {@const hasChroma = findFilter<ChromaKeyFilter>(layer, 'chromaKey')?.enabled}
                {@const hasLuma = findFilter<LumaKeyFilter>(layer, 'lumaKey')?.enabled}
                {@const stylize = findFilter<StylizeFilter>(layer, 'stylize')}
                {@const activeAudio = findFilter<AudioLinkFilter>(layer, 'audioLink')}
                {@const keying = resolveEffectiveKeying(layer)}
                {@const mediaFilter = buildLayerCssFilter(layer)}
                {@const rgbSplitPx = effectiveRgbSplit(layer)}
                <div
                  role="presentation"
                  class="mix__stage-layer mix__stage-layer--{layer.kind}"
                  class:mix__stage-layer--selected={isSelected}
                  class:mix__stage-layer--locked={layer.locked}
                  style={layerStageStyle(layer, revIndex + 1)}
                  data-stage-layer-id={layer.id}
                  onpointerdown={(event) => startMoveDrag(event, layer)}
                >
                  <div class="mix__layer-visual">
                    <div
                      class="mix__layer-media"
                      class:mix__layer-media--mirror-quad={stylize?.enabled &&
                        stylize.mirror === 'quad'}
                      style={layerMediaStyle(layer)}
                      data-layer-filter={mediaFilter}
                      data-mirror={stylize?.enabled ? stylize.mirror : 'none'}
                      data-rgb-split={rgbSplitPx > 0 ? String(rgbSplitPx) : undefined}
                    >
                      {#if layer.kind === 'shader'}
                        {@const shaderMeta = resolveShaderScene(layer)}
                        <div
                          class="mix__visual-shader"
                          data-scene-id={shaderMeta.id}
                          aria-hidden="true"
                        >
                          <SceneCanvas
                            kind={shaderMeta.kind}
                            seed={shaderMeta.seed}
                            audio
                            gpuLive
                            scenePath={loadedSceneStore.snapshot?.path}
                            dpr={1}
                          />
                        </div>
                      {:else if layer.kind === 'youtube'}
                        {#if youtubeMachine.kind === 'ready' && youtubeNativeStream !== null && youtubeNativeStream.video_id === youtubeMachine.videoId}
                          <video
                            bind:this={youtubeVideoEl}
                            class="mix__live-video"
                            class:mix__live-video--key-source={!youtubeInteractive}
                            class:mix__live-youtube--passthrough={isDragging || !youtubeInteractive}
                            data-testid="mix-youtube-video"
                            src={youtubeNativeStream.stream_url}
                            crossorigin={youtubeNativeStream.stream_url.startsWith(
                              'http://127.0.0.1:',
                            )
                              ? 'anonymous'
                              : undefined}
                            autoplay
                            loop
                            playsinline
                            muted
                            controls={youtubeInteractive}
                            use:attachYouTubeMuted={youtubeMachine.muted}
                            onloadedmetadata={(e) => {
                              const el = e.currentTarget as HTMLVideoElement;
                              if (Number.isFinite(el.duration) && el.duration > 0) {
                                youtubeLayerStore.setDuration(el.duration);
                              }
                              el.playbackRate = youtubePlaybackRate;
                            }}
                            ontimeupdate={(e) => {
                              const el = e.currentTarget as HTMLVideoElement;
                              youtubeLayerStore.setCurrentTime(el.currentTime);
                              if (Number.isFinite(el.duration) && el.duration > 0) {
                                youtubeLayerStore.setDuration(el.duration);
                              }
                            }}
                            onplay={() => {
                              youtubeLayerStore.setUserPaused(false);
                            }}
                            onpause={(e) => {
                              if (!youtubeUserPaused && !youtubeInteractive) {
                                const el = e.currentTarget as HTMLVideoElement;
                                if (typeof el.play === 'function') {
                                  void Promise.resolve(el.play()).catch(() => {});
                                }
                              }
                            }}
                            onstalled={(e) => {
                              const el = e.currentTarget as HTMLVideoElement;
                              if (
                                el.paused &&
                                !youtubeUserPaused &&
                                !youtubeInteractive &&
                                typeof el.play === 'function'
                              ) {
                                void Promise.resolve(el.play()).catch(() => {});
                              }
                            }}
                            onerror={(e) => {
                              const el = e.currentTarget as HTMLVideoElement;
                              const code = el.error?.code ?? 0;
                              if (youtubeMachine.kind === 'ready') {
                                liveMediaStore.reportYouTubePlaybackError(
                                  youtubeMachine.videoId,
                                  code,
                                );
                              }
                            }}
                          ></video>
                          {#if !youtubeInteractive || keying.active}
                            <canvas
                              class="mix__keyed-canvas"
                              data-testid="mix-keyed-canvas-youtube"
                              aria-hidden="true"
                              use:keyedVideoCanvas={keying}
                            ></canvas>
                          {/if}
                        {:else if youtubeMachine.kind === 'ready' && youtubeEmbedUrl !== null}
                          <iframe
                            class="mix__live-youtube"
                            class:mix__live-youtube--passthrough={isDragging || !youtubeInteractive}
                            data-testid="mix-youtube-iframe"
                            src={youtubeEmbedUrl}
                            title={`YouTube visual layer (${youtubeMachine.videoId})`}
                            allow="accelerometer; autoplay; clipboard-write; encrypted-media; gyroscope; picture-in-picture"
                            referrerpolicy="origin"
                          ></iframe>
                        {:else}
                          <div class="mix__visual-youtube" aria-hidden="true">
                            <span class="mix__visual-chip">YOUTUBE STREAM · PASTE URL</span>
                            <div class="mix__visual-wave"></div>
                          </div>
                        {/if}
                      {:else if layer.kind === 'webcam'}
                        {#if webcamStream !== null}
                          <video
                            class="mix__live-video"
                            class:mix__live-video--key-source={keying.active}
                            data-testid="mix-webcam-video"
                            autoplay
                            playsinline
                            muted
                            use:attachStream={webcamStream}
                          ></video>
                          {#if keying.active}
                            <canvas
                              class="mix__keyed-canvas"
                              data-testid="mix-keyed-canvas-webcam"
                              aria-hidden="true"
                              use:keyedVideoCanvas={keying}
                            ></canvas>
                          {/if}
                        {:else}
                          <div class="mix__visual-webcam">
                            <div class="mix__webcam-silhouette" aria-hidden="true"></div>
                            <span class="mix__visual-chip">
                              {hasChroma ? 'CHROMA KEY READY' : 'CAMERA FEED'}
                            </span>
                            <button
                              type="button"
                              class="mix__btn mix__btn--compact mix__webcam-inline-btn"
                              disabled={webcamPending}
                              onpointerdown={(event) => event.stopPropagation()}
                              onclick={() => void startWebcam()}
                            >
                              {webcamPending ? 'Starting…' : 'Enable Camera'}
                            </button>
                          </div>
                        {/if}
                      {:else if layer.kind === 'syphon'}
                        <div class="mix__visual-syphon" aria-hidden="true">
                          <span class="mix__visual-chip">SYPHON · LIVE TEXTURE</span>
                        </div>
                      {:else if layer.kind === 'screen'}
                        {#if screenStream !== null}
                          <video
                            class="mix__live-video"
                            class:mix__live-video--key-source={keying.active}
                            data-testid="mix-screen-video"
                            autoplay
                            playsinline
                            muted
                            use:attachStream={screenStream}
                          ></video>
                          {#if keying.active}
                            <canvas
                              class="mix__keyed-canvas"
                              data-testid="mix-keyed-canvas-screen"
                              aria-hidden="true"
                              use:keyedVideoCanvas={keying}
                            ></canvas>
                          {/if}
                        {:else}
                          <div class="mix__visual-screen">
                            <span class="mix__visual-chip">WINDOW / DISPLAY CAPTURE</span>
                            <button
                              type="button"
                              class="mix__btn mix__btn--compact mix__webcam-inline-btn"
                              disabled={screenPending}
                              onpointerdown={(event) => event.stopPropagation()}
                              onclick={() => void startScreenCapture()}
                            >
                              {screenPending ? 'Capturing…' : 'Start Screen Capture'}
                            </button>
                          </div>
                        {/if}
                      {:else if layer.kind === 'text'}
                        <div
                          class="mix__visual-text"
                          style={`color: ${layer.textColor ?? '#ffffff'}`}
                        >
                          <span class="mix__text-heading">{layer.name}</span>
                          <span class="mix__text-sub"
                            >{layer.textContent ?? 'LIVE VISUAL PERFORMANCE'}</span
                          >
                        </div>
                      {:else if localMediaUrl !== null && localMediaKind === 'video'}
                        <video
                          class="mix__live-video"
                          class:mix__live-video--key-source={keying.active}
                          data-testid="mix-media-video"
                          src={localMediaUrl}
                          autoplay
                          loop
                          playsinline
                          muted
                        ></video>
                        {#if keying.active}
                          <canvas
                            class="mix__keyed-canvas"
                            data-testid="mix-keyed-canvas-media"
                            aria-hidden="true"
                            use:keyedVideoCanvas={keying}
                          ></canvas>
                        {/if}
                      {:else if localMediaUrl !== null && localMediaKind === 'image'}
                        <img
                          class="mix__live-video"
                          data-testid="mix-media-image"
                          src={localMediaUrl}
                          alt={localMediaName ?? 'Local media image'}
                        />
                      {:else}
                        <div class="mix__visual-media" aria-hidden="true">
                          <span class="mix__visual-chip">LOCAL MEDIA LOOP</span>
                        </div>
                      {/if}
                    </div>

                    {#if stylize?.enabled && stylize.vignette > 0}
                      <div
                        class="mix__fx-vignette"
                        data-testid="mix-fx-vignette"
                        style={`background: radial-gradient(ellipse at center, transparent ${Math.round(
                          (1 - stylize.vignette * 0.65) * 100,
                        )}%, rgba(0, 0, 0, ${(0.45 + stylize.vignette * 0.5).toFixed(2)}) 100%)`}
                        aria-hidden="true"
                      ></div>
                    {/if}

                    {#if stylize?.enabled && stylize.scanlines > 0}
                      <div
                        class="mix__fx-scanlines"
                        data-testid="mix-fx-scanlines"
                        style={`background: repeating-linear-gradient(to bottom, rgba(0, 0, 0, ${(
                          stylize.scanlines * 0.65
                        ).toFixed(2)}) 0 2px, transparent 2px 4px)`}
                        aria-hidden="true"
                      ></div>
                    {/if}

                    {#if rgbSplitPx > 0}
                      <div
                        class="mix__fx-rgb-split"
                        data-testid="mix-fx-rgb-split"
                        style={`box-shadow: inset ${rgbSplitPx}px 0 0 rgba(255, 45, 85, 0.35), inset -${rgbSplitPx}px 0 0 rgba(0, 229, 255, 0.35)`}
                        aria-hidden="true"
                      ></div>
                    {/if}

                    {#if isSelected}
                      <div class="mix__stage-tag">
                        <span>{layer.name}</span>
                        {#if hasChroma}
                          <span class="mix__fx-pill">CK</span>
                        {/if}
                        {#if hasLuma}
                          <span class="mix__fx-pill">LK</span>
                        {/if}
                        {#if stylize?.enabled}
                          <span class="mix__fx-pill">FX</span>
                        {/if}
                        {#if activeAudio?.enabled}
                          <span class="mix__fx-pill mix__fx-pill--audio">
                            {activeAudio.source.toUpperCase()}→{activeAudio.target.toUpperCase()}
                          </span>
                        {/if}
                      </div>
                    {/if}
                  </div>

                  {#if isSelected && !layer.locked}
                    <div class="mix__selection-box">
                      <button
                        type="button"
                        class="mix__handle mix__handle--nw"
                        tabindex="-1"
                        aria-label="Resize top-left"
                        onpointerdown={(e) => startResizeDrag(e, layer, 'nw')}
                      ></button>
                      <button
                        type="button"
                        class="mix__handle mix__handle--ne"
                        tabindex="-1"
                        aria-label="Resize top-right"
                        onpointerdown={(e) => startResizeDrag(e, layer, 'ne')}
                      ></button>
                      <button
                        type="button"
                        class="mix__handle mix__handle--sw"
                        tabindex="-1"
                        aria-label="Resize bottom-left"
                        onpointerdown={(e) => startResizeDrag(e, layer, 'sw')}
                      ></button>
                      <button
                        type="button"
                        class="mix__handle mix__handle--se"
                        tabindex="-1"
                        aria-label="Resize bottom-right"
                        onpointerdown={(e) => startResizeDrag(e, layer, 'se')}
                      ></button>
                    </div>
                  {/if}
                </div>
              {/if}
            {/each}

            <!-- Magnetic center crosshair guides -->
            {#if isDragging}
              <div
                class="mix__guide mix__guide--v"
                class:mix__guide--snapped={snapGuideX}
                aria-hidden="true"
              ></div>
              <div
                class="mix__guide mix__guide--h"
                class:mix__guide--snapped={snapGuideY}
                aria-hidden="true"
              ></div>
            {/if}
          </div>
        </div>

        <!-- Secondary Program Monitor when Studio Mode is active -->
        {#if isStudioMode}
          <div class="mix__monitor-frame" data-testid="mix-program-monitor">
            <div class="mix__monitor-bar">
              <span class="mix__tally mix__tally--program">PROGRAM · ON AIR</span>
              <span class="mix__monitor-readout" data-testid="mix-program-engine-badge">
                {mixProgramStore.hudBadgeLabel} · Cuts: {videoMixerStore.transitionCount} · {programLayers.length}
                layers
              </span>
            </div>

            <div
              class="mix__canvas mix__canvas--program"
              aria-label="Studio Program Output"
              bind:this={programCanvasEl}
            >
              <canvas
                class="mix__program-gpu-canvas"
                class:mix__program-gpu-canvas--ready={mixProgramStore.isMonitorFrameReady}
                bind:this={programGpuCanvasEl}
                data-testid="mix-program-gpu-canvas"
                aria-hidden="true"
              ></canvas>
              <div class="mix__canvas-grid" aria-hidden="true"></div>
              {#each [...programLayers].reverse() as layer, revIndex (layer.id)}
                {#if videoMixerStore.isLayerRendered(layer, programLayers)}
                  <div
                    class="mix__stage-layer mix__stage-layer--{layer.kind} mix__stage-layer--readonly"
                    data-stage-layer-id={layer.id}
                    style={layerStageStyle(layer, revIndex + 1)}
                  >
                    <div class="mix__layer-visual">
                      <div class="mix__layer-media" style={layerMediaStyle(layer)}>
                        {#if layer.kind === 'webcam' && webcamStream !== null}
                          {@const progKeying = resolveEffectiveKeying(layer)}
                          <video
                            class="mix__live-video"
                            class:mix__live-video--key-source={progKeying.active}
                            autoplay
                            playsinline
                            muted
                            use:attachStream={webcamStream}
                          ></video>
                          {#if progKeying.active}
                            <canvas class="mix__keyed-canvas" use:keyedVideoCanvas={progKeying}
                            ></canvas>
                          {/if}
                        {:else if layer.kind === 'screen' && screenStream !== null}
                          {@const progKeying = resolveEffectiveKeying(layer)}
                          <video
                            class="mix__live-video"
                            class:mix__live-video--key-source={progKeying.active}
                            autoplay
                            playsinline
                            muted
                            use:attachStream={screenStream}
                          ></video>
                          {#if progKeying.active}
                            <canvas class="mix__keyed-canvas" use:keyedVideoCanvas={progKeying}
                            ></canvas>
                          {/if}
                        {:else if layer.kind === 'media' && localMediaUrl !== null && localMediaKind === 'video'}
                          {@const progKeying = resolveEffectiveKeying(layer)}
                          <video
                            class="mix__live-video"
                            class:mix__live-video--key-source={progKeying.active}
                            src={localMediaUrl}
                            autoplay
                            loop
                            playsinline
                            muted
                          ></video>
                          {#if progKeying.active}
                            <canvas class="mix__keyed-canvas" use:keyedVideoCanvas={progKeying}
                            ></canvas>
                          {/if}
                        {:else if layer.kind === 'media' && localMediaUrl !== null && localMediaKind === 'image'}
                          <img
                            class="mix__live-video"
                            src={localMediaUrl}
                            alt={localMediaName ?? 'Program media'}
                          />
                        {:else if layer.kind === 'youtube' && youtubeMachine.kind === 'ready' && youtubeNativeStream !== null && youtubeNativeStream.video_id === youtubeMachine.videoId}
                          {@const progKeying = resolveEffectiveKeying(layer)}
                          <video
                            class="mix__live-video mix__live-video--key-source mix__live-youtube--passthrough"
                            src={youtubeNativeStream.stream_url}
                            crossorigin={youtubeNativeStream.stream_url.startsWith(
                              'http://127.0.0.1:',
                            )
                              ? 'anonymous'
                              : undefined}
                            autoplay
                            loop
                            playsinline
                            muted
                          ></video>
                          <canvas class="mix__keyed-canvas" use:keyedVideoCanvas={progKeying}
                          ></canvas>
                        {:else if layer.kind === 'text'}
                          <div
                            class="mix__visual-text"
                            style={`color: ${layer.textColor ?? '#ffffff'}`}
                          >
                            <span class="mix__text-heading">{layer.name}</span>
                            <span class="mix__text-sub"
                              >{layer.textContent ?? 'CHROMATICITY · LIVE'}</span
                            >
                          </div>
                        {:else if layer.kind === 'youtube' && youtubeMachine.kind === 'ready' && youtubeEmbedUrl !== null}
                          <iframe
                            class="mix__live-youtube mix__live-youtube--passthrough"
                            src={youtubeEmbedUrl}
                            title={`Program YouTube layer (${youtubeMachine.videoId})`}
                            allow="accelerometer; autoplay; clipboard-write; encrypted-media; gyroscope; picture-in-picture"
                            referrerpolicy="origin"
                          ></iframe>
                        {:else if layer.kind === 'shader'}
                          {@const shaderMeta = resolveShaderScene(layer)}
                          <div
                            class="mix__visual-shader"
                            data-scene-id={shaderMeta.id}
                            aria-hidden="true"
                          >
                            <SceneCanvas
                              kind={shaderMeta.kind}
                              seed={shaderMeta.seed}
                              audio
                              gpuLive
                              scenePath={loadedSceneStore.snapshot?.path}
                              dpr={1}
                            />
                          </div>
                        {/if}
                      </div>
                      {#if layer.id === topProgramLayerId}
                        <div class="mix__stage-tag">
                          <span>{layer.name}</span>
                        </div>
                      {/if}
                    </div>
                  </div>
                {/if}
              {/each}
            </div>
          </div>
        {/if}
      </div>
    </section>

    <!-- RIGHT PANE: LAYER INSPECTOR & EFFECTS / FILTERS RACK -->
    <aside class="mix__pane mix__inspector" aria-label="Layer Inspector">
      <div class="mix__pane-header">
        <div class="mix__pane-title-group">
          <h2 class="mix__pane-title">Inspector</h2>
          {#if selectedLayer}
            <span
              class="mix__kind-badge"
              style={`--kind-color: ${sourceColorVar(selectedLayer.kind)}`}
            >
              {sourceBadge(selectedLayer.kind)}
            </span>
          {/if}
        </div>
        {#if selectedLayer?.locked}
          <span class="mix__lock-badge">Locked</span>
        {/if}
      </div>

      {#if !selectedLayer}
        <div class="mix__empty-inspector">
          <p>Select a layer to inspect transform, compositing, and live effects.</p>
        </div>
      {:else}
        <div class="mix__inspector-scroll">
          <div class="mix__selected-banner">
            <span class="mix__selected-name">{selectedLayer.name}</span>
          </div>

          {#if selectedLayer.kind === 'shader'}
            <!-- CHROMATICITY SHADER SCENE PICKER -->
            <section class="mix__section" aria-label="Chromaticity Scene">
              <button
                type="button"
                class="mix__section-toggle"
                aria-expanded={sectionShaderOpen}
                onclick={() => (sectionShaderOpen = !sectionShaderOpen)}
              >
                <span>Chromaticity Scene</span>
                <span class="mix__chevron">{sectionShaderOpen ? '▾' : '▸'}</span>
              </button>

              {#if sectionShaderOpen}
                <div class="mix__section-body">
                  <div class="mix__field">
                    <label class="mix__label" for="mix-shader-scene-select">Main Scene</label>
                    <select
                      id="mix-shader-scene-select"
                      data-testid="mix-shader-scene-select"
                      class="mix__select"
                      value={selectedLayer.sceneId ?? DEFAULT_SHADER_SCENE_ID}
                      onchange={(e) =>
                        handleSelectMixShaderScene(
                          selectedLayer.id,
                          (e.currentTarget as HTMLSelectElement).value,
                        )}
                    >
                      {#each MIX_SHADER_SCENES as scene (scene.id)}
                        <option value={scene.id}>{scene.label}</option>
                      {/each}
                    </select>
                  </div>
                  <div class="mix__preset-strip" role="group" aria-label="Main scene controls">
                    <button
                      type="button"
                      class="mix__btn mix__btn--compact"
                      class:mix__btn--primary={selectedLayer.visible}
                      aria-pressed={selectedLayer.visible}
                      onclick={() => videoMixerStore.toggleVisible(selectedLayer.id)}
                    >
                      {selectedLayer.visible ? 'Scene Layer: ON' : 'Scene Layer: OFF'}
                    </button>
                    <button
                      type="button"
                      class="mix__btn mix__btn--compact"
                      onclick={() => routeStore.set('perform')}
                      title="Open Perform view to adjust scene sliders and presets"
                    >
                      Scene Controls →
                    </button>
                  </div>
                </div>
              {/if}
            </section>
          {/if}

          {#if selectedLayer.kind === 'youtube'}
            <!-- YOUTUBE STREAM-IN SECTION -->
            <section class="mix__section" aria-label="YouTube Stream">
              <button
                type="button"
                class="mix__section-toggle"
                aria-expanded={sectionYouTubeOpen}
                onclick={() => (sectionYouTubeOpen = !sectionYouTubeOpen)}
              >
                <span>YouTube Stream</span>
                <span class="mix__chevron">{sectionYouTubeOpen ? '▾' : '▸'}</span>
              </button>

              {#if sectionYouTubeOpen}
                <div class="mix__section-body">
                  <form class="mix__yt-form" onsubmit={handleLoadYouTube} novalidate>
                    <label class="mix__label" for="mix-youtube-url">YouTube URL or Video ID</label>
                    <div class="mix__yt-input-row">
                      <input
                        id="mix-youtube-url"
                        type="text"
                        class="mix__text-input"
                        bind:value={youtubeUrlInput}
                        placeholder="https://youtube.com/watch?v=… or ID"
                        autocomplete="off"
                        spellcheck={false}
                        aria-invalid={youtubeMachine.kind === 'error' ? 'true' : undefined}
                      />
                      <button type="submit" class="mix__btn mix__btn--primary mix__btn--compact">
                        Load
                      </button>
                      {#if youtubeMachine.kind !== 'empty' || youtubeUrlInput.trim().length > 0}
                        <button
                          type="button"
                          class="mix__btn mix__btn--compact"
                          onclick={handleClearYouTube}
                        >
                          Clear
                        </button>
                      {/if}
                    </div>
                  </form>

                  {#if youtubeMachine.kind === 'error'}
                    <p class="mix__yt-error" role="alert" data-testid="mix-youtube-error">
                      {youtubeMachine.message}
                    </p>
                  {/if}

                  <div class="mix__yt-actions">
                    <button
                      type="button"
                      class="mix__btn mix__btn--compact"
                      class:mix__btn--active={youtubeMachine.kind === 'ready'
                        ? youtubeMachine.muted
                        : true}
                      data-testid="mix-youtube-mute"
                      aria-pressed={youtubeMachine.kind === 'ready' ? youtubeMachine.muted : true}
                      disabled={youtubeMachine.kind !== 'ready'}
                      onclick={() => youtubeLayerStore.toggleMuted()}
                    >
                      {youtubeMachine.kind === 'ready' && !youtubeMachine.muted
                        ? 'Audio Live'
                        : 'Muted (DJ Safe)'}
                    </button>

                    {#if youtubeMachine.kind === 'ready'}
                      <button
                        type="button"
                        class="mix__btn mix__btn--compact"
                        class:mix__btn--active={youtubeInteractive}
                        data-testid="mix-youtube-interact"
                        aria-pressed={youtubeInteractive}
                        title="Allow clicking inside the YouTube player instead of dragging the layer"
                        onclick={() => (youtubeInteractive = !youtubeInteractive)}
                      >
                        {youtubeInteractive ? 'Player Controls: ON' : 'Drag Layer Mode'}
                      </button>
                    {/if}
                  </div>

                  {#if youtubeMachine.kind === 'ready' && youtubeNativeStream !== null && youtubeNativeStream.video_id === youtubeMachine.videoId}
                    <div
                      class="mix__yt-transport"
                      role="group"
                      aria-label="YouTube playback controls"
                      data-testid="mix-youtube-transport"
                    >
                      <div class="mix__yt-actions">
                        <button
                          type="button"
                          class="mix__btn mix__btn--compact mix__btn--primary"
                          data-testid="mix-youtube-playpause"
                          aria-pressed={!youtubeUserPaused}
                          onclick={toggleYouTubePlayPause}
                        >
                          {youtubeUserPaused ? '▶ Play' : '⏸ Pause'}
                        </button>
                        <button
                          type="button"
                          class="mix__btn mix__btn--compact"
                          title="Jump back 10 seconds"
                          onclick={() => jumpYouTubeBy(-10)}
                        >
                          −10s
                        </button>
                        <button
                          type="button"
                          class="mix__btn mix__btn--compact"
                          title="Jump forward 10 seconds"
                          onclick={() => jumpYouTubeBy(10)}
                        >
                          +10s
                        </button>
                        <button
                          type="button"
                          class="mix__btn mix__btn--compact"
                          title="Restart from 0:00"
                          onclick={() => seekYouTubeTo(0)}
                        >
                          ↺ 0:00
                        </button>
                        <select
                          aria-label="YouTube playback speed"
                          class="mix__select"
                          style="width: auto; min-width: 62px;"
                          value={String(youtubePlaybackRate)}
                          onchange={(e) =>
                            setYouTubeSpeed(Number((e.currentTarget as HTMLSelectElement).value))}
                        >
                          {#each YOUTUBE_SPEED_OPTIONS as rate (rate)}
                            <option value={String(rate)}>{rate}×</option>
                          {/each}
                        </select>
                      </div>

                      <div class="mix__field">
                        <div class="mix__field-row">
                          <label class="mix__label" for="mix-youtube-seek">Timeline</label>
                          <span class="mix__value-readout">
                            {formatMediaTime(youtubeCurrentTime)} / {formatMediaTime(
                              youtubeDuration,
                            )}
                          </span>
                        </div>
                        <input
                          id="mix-youtube-seek"
                          type="range"
                          class="mix__range"
                          min="0"
                          max={String(Math.max(1, Math.floor(youtubeDuration)))}
                          step="1"
                          value={String(Math.floor(youtubeCurrentTime))}
                          oninput={(e) => seekYouTubeTo(parseNumericInput(e))}
                        />
                      </div>
                    </div>
                  {/if}

                  {#if youtubeMachine.kind === 'ready'}
                    <p class="mix__yt-status" data-testid="mix-youtube-status">
                      {#if youtubeNativeStream !== null && youtubeNativeStream.video_id === youtubeMachine.videoId}
                        Native HD: <code>{youtubeNativeStream.title}</code> ·
                        {youtubeMachine.muted ? 'DJ Safe Muted' : 'Audio Active'}
                      {:else if youtubeResolving}
                        Resolving native stream for <code>{youtubeMachine.videoId}</code>…
                      {:else}
                        Live ID: <code>{youtubeMachine.videoId}</code> ·
                        {youtubeMachine.muted ? 'DJ Safe Muted' : 'Audio Active'}
                        {#if youtubeResolveError !== null}
                          · Native fallback: {youtubeResolveError}
                        {/if}
                      {/if}
                    </p>
                  {/if}
                </div>
              {/if}
            </section>
          {/if}

          {#if selectedLayer.kind === 'screen'}
            <!-- LIVE SCREEN CAPTURE SECTION -->
            <section class="mix__section" aria-label="Screen Capture">
              <button
                type="button"
                class="mix__section-toggle"
                aria-expanded={sectionScreenOpen}
                onclick={() => (sectionScreenOpen = !sectionScreenOpen)}
              >
                <span>Screen Capture</span>
                <span class="mix__chevron">{sectionScreenOpen ? '▾' : '▸'}</span>
              </button>

              {#if sectionScreenOpen}
                <div class="mix__section-body">
                  <div class="mix__yt-actions">
                    <button
                      type="button"
                      class="mix__btn mix__btn--compact"
                      class:mix__btn--primary={screenStream === null}
                      class:mix__btn--danger={screenStream !== null}
                      data-testid="mix-screen-toggle"
                      aria-pressed={screenStream !== null}
                      disabled={screenPending}
                      onclick={() =>
                        screenStream !== null ? stopScreenCapture() : void startScreenCapture()}
                    >
                      {screenPending
                        ? 'Capturing…'
                        : screenStream !== null
                          ? 'Stop Screen'
                          : 'Start Screen Capture'}
                    </button>
                  </div>
                  {#if screenError !== null}
                    <p class="mix__yt-error" role="alert" data-testid="mix-screen-error">
                      {screenError}
                    </p>
                  {/if}
                </div>
              {/if}
            </section>
          {/if}

          {#if selectedLayer.kind === 'media'}
            <!-- LOCAL MEDIA PICKER SECTION -->
            <section class="mix__section" aria-label="Local Media">
              <button
                type="button"
                class="mix__section-toggle"
                aria-expanded={sectionMediaOpen}
                onclick={() => (sectionMediaOpen = !sectionMediaOpen)}
              >
                <span>Local Media</span>
                <span class="mix__chevron">{sectionMediaOpen ? '▾' : '▸'}</span>
              </button>

              {#if sectionMediaOpen}
                <div class="mix__section-body">
                  <div class="mix__field">
                    <label class="mix__label" for="mix-media-file">Load Video / Image</label>
                    <input
                      id="mix-media-file"
                      data-testid="mix-media-input"
                      type="file"
                      class="mix__file-input"
                      accept="video/*,image/*"
                      onchange={handleLocalMediaFile}
                    />
                  </div>
                  {#if localMediaUrl !== null}
                    <div class="mix__yt-actions">
                      <span class="mix__yt-status" data-testid="mix-media-name">
                        {localMediaName ?? 'Loaded media'}
                      </span>
                      <button
                        type="button"
                        class="mix__btn mix__btn--compact"
                        onclick={clearLocalMedia}
                      >
                        Clear
                      </button>
                    </div>
                  {/if}
                </div>
              {/if}
            </section>
          {/if}

          {#if selectedLayer.kind === 'text'}
            <!-- TEXT OVERLAY INSPECTOR SECTION -->
            <section class="mix__section" aria-label="Text Overlay">
              <div class="mix__section-body">
                <div class="mix__field">
                  <label class="mix__label" for="mix-text-content">Overlay Text</label>
                  <input
                    id="mix-text-content"
                    data-testid="mix-text-content-input"
                    type="text"
                    class="mix__input"
                    value={selectedLayer.textContent ?? 'LIVE VISUAL PERFORMANCE'}
                    disabled={selectedLayer.locked}
                    oninput={(e) =>
                      videoMixerStore.setLayerText(selectedLayer.id, {
                        textContent: e.currentTarget.value,
                      })}
                  />
                </div>
                <div class="mix__field">
                  <label class="mix__label" for="mix-text-color">Text Color</label>
                  <input
                    id="mix-text-color"
                    data-testid="mix-text-color-input"
                    type="color"
                    value={selectedLayer.textColor ?? '#ffffff'}
                    disabled={selectedLayer.locked}
                    oninput={(e) =>
                      videoMixerStore.setLayerText(selectedLayer.id, {
                        textColor: e.currentTarget.value,
                      })}
                  />
                </div>
              </div>
            </section>
          {/if}

          <!-- COMPOSITING SECTION -->
          <section class="mix__section" aria-label="Compositing">
            <button
              type="button"
              class="mix__section-toggle"
              aria-expanded={sectionCompositingOpen}
              onclick={() => (sectionCompositingOpen = !sectionCompositingOpen)}
            >
              <span>Compositing</span>
              <span class="mix__chevron">{sectionCompositingOpen ? '▾' : '▸'}</span>
            </button>

            {#if sectionCompositingOpen}
              <div class="mix__section-body">
                <div class="mix__field">
                  <label class="mix__label" for="mix-blend-mode">Blend Mode</label>
                  <select
                    id="mix-blend-mode"
                    class="mix__select"
                    value={selectedLayer.blendMode}
                    onchange={(e) =>
                      videoMixerStore.setBlendMode(
                        selectedLayer.id,
                        (e.currentTarget as HTMLSelectElement).value as BlendMode,
                      )}
                  >
                    {#each BLEND_MODE_OPTIONS as opt (opt.value)}
                      <option value={opt.value}>{opt.label}</option>
                    {/each}
                  </select>
                </div>

                <div class="mix__field">
                  <div class="mix__field-row">
                    <label class="mix__label" for="mix-opacity">Opacity</label>
                    <span class="mix__value-readout">
                      {formatPercentDisplay(selectedLayer.opacity)}
                    </span>
                  </div>
                  <input
                    id="mix-opacity"
                    type="range"
                    class="mix__range"
                    min="0"
                    max="1"
                    step="0.01"
                    value={String(selectedLayer.opacity)}
                    aria-valuetext={formatPercentDisplay(selectedLayer.opacity)}
                    oninput={(e) =>
                      videoMixerStore.setOpacity(selectedLayer.id, parseNumericInput(e))}
                  />
                </div>
              </div>
            {/if}
          </section>

          <!-- TRANSFORM & CROP SECTION -->
          <section class="mix__section" aria-label="Transform and Crop">
            <button
              type="button"
              class="mix__section-toggle"
              aria-expanded={sectionTransformOpen}
              onclick={() => (sectionTransformOpen = !sectionTransformOpen)}
            >
              <span>Transform &amp; Crop</span>
              <span class="mix__chevron">{sectionTransformOpen ? '▾' : '▸'}</span>
            </button>

            {#if sectionTransformOpen}
              <div class="mix__section-body">
                <div class="mix__grid-2">
                  <div class="mix__field">
                    <div class="mix__field-row">
                      <label class="mix__label" for="mix-pos-x">Position X</label>
                      <span class="mix__value-readout">
                        {formatSignedDisplay(selectedLayer.transform.x, '%')}
                      </span>
                    </div>
                    <input
                      id="mix-pos-x"
                      type="range"
                      class="mix__range"
                      min="-100"
                      max="100"
                      step="1"
                      disabled={selectedLayer.locked}
                      value={String(selectedLayer.transform.x)}
                      oninput={(e) =>
                        videoMixerStore.updateTransform(selectedLayer.id, {
                          x: parseNumericInput(e),
                        })}
                    />
                  </div>

                  <div class="mix__field">
                    <div class="mix__field-row">
                      <label class="mix__label" for="mix-pos-y">Position Y</label>
                      <span class="mix__value-readout">
                        {formatSignedDisplay(selectedLayer.transform.y, '%')}
                      </span>
                    </div>
                    <input
                      id="mix-pos-y"
                      type="range"
                      class="mix__range"
                      min="-100"
                      max="100"
                      step="1"
                      disabled={selectedLayer.locked}
                      value={String(selectedLayer.transform.y)}
                      oninput={(e) =>
                        videoMixerStore.updateTransform(selectedLayer.id, {
                          y: parseNumericInput(e),
                        })}
                    />
                  </div>
                </div>

                <div class="mix__grid-2">
                  <div class="mix__field">
                    <div class="mix__field-row">
                      <label class="mix__label" for="mix-scale-x">Scale X</label>
                      <span class="mix__value-readout">
                        {formatPercentDisplay(selectedLayer.transform.scaleX)}
                      </span>
                    </div>
                    <input
                      id="mix-scale-x"
                      type="range"
                      class="mix__range"
                      min="0.1"
                      max="3"
                      step="0.05"
                      disabled={selectedLayer.locked}
                      value={String(selectedLayer.transform.scaleX)}
                      oninput={(e) =>
                        videoMixerStore.updateTransform(selectedLayer.id, {
                          scaleX: parseNumericInput(e),
                        })}
                    />
                  </div>

                  <div class="mix__field">
                    <div class="mix__field-row">
                      <label class="mix__label" for="mix-scale-y">Scale Y</label>
                      <span class="mix__value-readout">
                        {formatPercentDisplay(selectedLayer.transform.scaleY)}
                      </span>
                    </div>
                    <input
                      id="mix-scale-y"
                      type="range"
                      class="mix__range"
                      min="0.1"
                      max="3"
                      step="0.05"
                      disabled={selectedLayer.locked}
                      value={String(selectedLayer.transform.scaleY)}
                      oninput={(e) =>
                        videoMixerStore.updateTransform(selectedLayer.id, {
                          scaleY: parseNumericInput(e),
                        })}
                    />
                  </div>
                </div>

                <div class="mix__field">
                  <div class="mix__field-row">
                    <label class="mix__label" for="mix-rotation">Rotation</label>
                    <span class="mix__value-readout">
                      {formatSignedDisplay(selectedLayer.transform.rotationDeg, '°')}
                    </span>
                  </div>
                  <input
                    id="mix-rotation"
                    type="range"
                    class="mix__range"
                    min="-180"
                    max="180"
                    step="1"
                    disabled={selectedLayer.locked}
                    value={String(selectedLayer.transform.rotationDeg)}
                    oninput={(e) =>
                      videoMixerStore.updateTransform(selectedLayer.id, {
                        rotationDeg: parseNumericInput(e),
                      })}
                  />
                </div>

                <div class="mix__crop-grid" role="group" aria-label="Edge crop percentages">
                  <div class="mix__crop-cell">
                    <label class="mix__mini-label" for="mix-crop-top">Crop T</label>
                    <input
                      id="mix-crop-top"
                      type="number"
                      class="mix__num"
                      min="0"
                      max="45"
                      step="1"
                      disabled={selectedLayer.locked}
                      value={String(selectedLayer.crop.top)}
                      oninput={(e) =>
                        videoMixerStore.updateCrop(selectedLayer.id, {
                          top: parseNumericInput(e),
                        })}
                    />
                  </div>
                  <div class="mix__crop-cell">
                    <label class="mix__mini-label" for="mix-crop-right">Crop R</label>
                    <input
                      id="mix-crop-right"
                      type="number"
                      class="mix__num"
                      min="0"
                      max="45"
                      step="1"
                      disabled={selectedLayer.locked}
                      value={String(selectedLayer.crop.right)}
                      oninput={(e) =>
                        videoMixerStore.updateCrop(selectedLayer.id, {
                          right: parseNumericInput(e),
                        })}
                    />
                  </div>
                  <div class="mix__crop-cell">
                    <label class="mix__mini-label" for="mix-crop-bottom">Crop B</label>
                    <input
                      id="mix-crop-bottom"
                      type="number"
                      class="mix__num"
                      min="0"
                      max="45"
                      step="1"
                      disabled={selectedLayer.locked}
                      value={String(selectedLayer.crop.bottom)}
                      oninput={(e) =>
                        videoMixerStore.updateCrop(selectedLayer.id, {
                          bottom: parseNumericInput(e),
                        })}
                    />
                  </div>
                  <div class="mix__crop-cell">
                    <label class="mix__mini-label" for="mix-crop-left">Crop L</label>
                    <input
                      id="mix-crop-left"
                      type="number"
                      class="mix__num"
                      min="0"
                      max="45"
                      step="1"
                      disabled={selectedLayer.locked}
                      value={String(selectedLayer.crop.left)}
                      oninput={(e) =>
                        videoMixerStore.updateCrop(selectedLayer.id, {
                          left: parseNumericInput(e),
                        })}
                    />
                  </div>
                </div>
              </div>
            {/if}
          </section>

          <!-- EFFECTS & FILTERS RACK -->
          <section class="mix__section" aria-label="Effects and Filters">
            <button
              type="button"
              class="mix__section-toggle"
              aria-expanded={sectionFiltersOpen}
              onclick={() => (sectionFiltersOpen = !sectionFiltersOpen)}
            >
              <span>Effects &amp; Filters</span>
              <span class="mix__chevron">{sectionFiltersOpen ? '▾' : '▸'}</span>
            </button>

            {#if sectionFiltersOpen}
              <div class="mix__section-body mix__fx-rack">
                <!-- 1-Click FX Presets -->
                <div class="mix__preset-block">
                  <span class="mix__mini-label">1-Click FX Presets</span>
                  <div class="mix__preset-strip" role="group" aria-label="FX Presets">
                    {#each FX_PRESETS as preset (preset.id)}
                      <button
                        type="button"
                        class="mix__preset-pill"
                        class:mix__preset-pill--reset={preset.id === 'reset-all'}
                        data-testid={`mix-fx-preset-${preset.id}`}
                        title={preset.description}
                        onclick={() => handleApplyFxPreset(selectedLayer.id, preset.id)}
                      >
                        {preset.label}
                      </button>
                    {/each}
                  </div>
                </div>

                <!-- Chroma Key -->
                {#if chromaFilter}
                  <div class="mix__fx-card" class:mix__fx-card--active={chromaFilter.enabled}>
                    <div class="mix__fx-header">
                      <span class="mix__fx-title">Chroma Key</span>
                      <button
                        type="button"
                        class="mix__toggle-pill"
                        class:mix__toggle-pill--on={chromaFilter.enabled}
                        aria-label="Toggle Chroma Key"
                        aria-pressed={chromaFilter.enabled}
                        onclick={() => videoMixerStore.toggleFilter(selectedLayer.id, 'chromaKey')}
                      >
                        {chromaFilter.enabled ? 'ON' : 'OFF'}
                      </button>
                    </div>
                    {#if chromaFilter.enabled}
                      <div class="mix__fx-controls">
                        <div class="mix__field-row">
                          <label class="mix__mini-label" for="mix-ck-color">Key Color</label>
                          <input
                            id="mix-ck-color"
                            type="color"
                            class="mix__color"
                            value={chromaFilter.keyColor}
                            oninput={(e) =>
                              videoMixerStore.updateFilter(selectedLayer.id, 'chromaKey', {
                                keyColor: (e.currentTarget as HTMLInputElement).value,
                              })}
                          />
                        </div>
                        <div class="mix__field">
                          <div class="mix__field-row">
                            <label class="mix__mini-label" for="mix-ck-sim">Similarity</label>
                            <span class="mix__value-readout">
                              {formatPercentDisplay(chromaFilter.similarity)}
                            </span>
                          </div>
                          <input
                            id="mix-ck-sim"
                            type="range"
                            class="mix__range"
                            min="0"
                            max="1"
                            step="0.01"
                            value={String(chromaFilter.similarity)}
                            oninput={(e) =>
                              videoMixerStore.updateFilter(selectedLayer.id, 'chromaKey', {
                                similarity: parseNumericInput(e),
                              })}
                          />
                        </div>
                        <div class="mix__field">
                          <div class="mix__field-row">
                            <label class="mix__mini-label" for="mix-ck-smooth">Smoothness</label>
                            <span class="mix__value-readout">
                              {formatPercentDisplay(chromaFilter.smoothness)}
                            </span>
                          </div>
                          <input
                            id="mix-ck-smooth"
                            type="range"
                            class="mix__range"
                            min="0"
                            max="1"
                            step="0.01"
                            value={String(chromaFilter.smoothness)}
                            oninput={(e) =>
                              videoMixerStore.updateFilter(selectedLayer.id, 'chromaKey', {
                                smoothness: parseNumericInput(e),
                              })}
                          />
                        </div>
                        <div class="mix__field">
                          <div class="mix__field-row">
                            <label class="mix__mini-label" for="mix-ck-spill">Spill Reduction</label
                            >
                            <span class="mix__value-readout">
                              {formatPercentDisplay(chromaFilter.spill)}
                            </span>
                          </div>
                          <input
                            id="mix-ck-spill"
                            type="range"
                            class="mix__range"
                            min="0"
                            max="1"
                            step="0.01"
                            value={String(chromaFilter.spill)}
                            oninput={(e) =>
                              videoMixerStore.updateFilter(selectedLayer.id, 'chromaKey', {
                                spill: parseNumericInput(e),
                              })}
                          />
                        </div>
                      </div>
                    {/if}
                  </div>
                {/if}

                <!-- Luma Key -->
                {#if lumaFilter}
                  <div class="mix__fx-card" class:mix__fx-card--active={lumaFilter.enabled}>
                    <div class="mix__fx-header">
                      <span class="mix__fx-title">Luma Key</span>
                      <button
                        type="button"
                        class="mix__toggle-pill"
                        class:mix__toggle-pill--on={lumaFilter.enabled}
                        aria-label="Toggle Luma Key"
                        aria-pressed={lumaFilter.enabled}
                        onclick={() => videoMixerStore.toggleFilter(selectedLayer.id, 'lumaKey')}
                      >
                        {lumaFilter.enabled ? 'ON' : 'OFF'}
                      </button>
                    </div>
                    {#if lumaFilter.enabled}
                      <div class="mix__fx-controls">
                        <div class="mix__field">
                          <div class="mix__field-row">
                            <label class="mix__mini-label" for="mix-lk-thresh">Threshold</label>
                            <span class="mix__value-readout">
                              {formatPercentDisplay(lumaFilter.threshold)}
                            </span>
                          </div>
                          <input
                            id="mix-lk-thresh"
                            type="range"
                            class="mix__range"
                            min="0"
                            max="1"
                            step="0.01"
                            value={String(lumaFilter.threshold)}
                            oninput={(e) =>
                              videoMixerStore.updateFilter(selectedLayer.id, 'lumaKey', {
                                threshold: parseNumericInput(e),
                              })}
                          />
                        </div>
                        <div class="mix__field">
                          <div class="mix__field-row">
                            <label class="mix__mini-label" for="mix-lk-feather">Feather</label>
                            <span class="mix__value-readout">
                              {formatPercentDisplay(lumaFilter.feather)}
                            </span>
                          </div>
                          <input
                            id="mix-lk-feather"
                            type="range"
                            class="mix__range"
                            min="0"
                            max="1"
                            step="0.01"
                            value={String(lumaFilter.feather)}
                            oninput={(e) =>
                              videoMixerStore.updateFilter(selectedLayer.id, 'lumaKey', {
                                feather: parseNumericInput(e),
                              })}
                          />
                        </div>
                        <div class="mix__field-row">
                          <span class="mix__mini-label">Invert Key (Remove Bright)</span>
                          <button
                            type="button"
                            class="mix__toggle-pill"
                            class:mix__toggle-pill--on={lumaFilter.invert}
                            aria-label="Invert Luma Key"
                            aria-pressed={lumaFilter.invert}
                            onclick={() =>
                              videoMixerStore.updateFilter(selectedLayer.id, 'lumaKey', {
                                invert: !lumaFilter.invert,
                              })}
                          >
                            {lumaFilter.invert ? 'ON' : 'OFF'}
                          </button>
                        </div>
                      </div>
                    {/if}
                  </div>
                {/if}

                <!-- Color Grade -->
                {#if colorFilter}
                  <div class="mix__fx-card" class:mix__fx-card--active={colorFilter.enabled}>
                    <div class="mix__fx-header">
                      <span class="mix__fx-title">Color Grade</span>
                      <button
                        type="button"
                        class="mix__toggle-pill"
                        class:mix__toggle-pill--on={colorFilter.enabled}
                        aria-label="Toggle Color Grade"
                        aria-pressed={colorFilter.enabled}
                        onclick={() => videoMixerStore.toggleFilter(selectedLayer.id, 'colorGrade')}
                      >
                        {colorFilter.enabled ? 'ON' : 'OFF'}
                      </button>
                    </div>
                    {#if colorFilter.enabled}
                      <div class="mix__fx-controls">
                        <div class="mix__field">
                          <div class="mix__field-row">
                            <label class="mix__mini-label" for="mix-cg-bright">Brightness</label>
                            <span class="mix__value-readout">
                              {formatPercentDisplay(colorFilter.brightness)}
                            </span>
                          </div>
                          <input
                            id="mix-cg-bright"
                            type="range"
                            class="mix__range"
                            min="0.2"
                            max="2"
                            step="0.05"
                            value={String(colorFilter.brightness)}
                            oninput={(e) =>
                              videoMixerStore.updateFilter(selectedLayer.id, 'colorGrade', {
                                brightness: parseNumericInput(e),
                              })}
                          />
                        </div>
                        <div class="mix__field">
                          <div class="mix__field-row">
                            <label class="mix__mini-label" for="mix-cg-contrast">Contrast</label>
                            <span class="mix__value-readout">
                              {formatPercentDisplay(colorFilter.contrast)}
                            </span>
                          </div>
                          <input
                            id="mix-cg-contrast"
                            type="range"
                            class="mix__range"
                            min="0.2"
                            max="2"
                            step="0.05"
                            value={String(colorFilter.contrast)}
                            oninput={(e) =>
                              videoMixerStore.updateFilter(selectedLayer.id, 'colorGrade', {
                                contrast: parseNumericInput(e),
                              })}
                          />
                        </div>
                        <div class="mix__field">
                          <div class="mix__field-row">
                            <label class="mix__mini-label" for="mix-cg-sat">Saturation</label>
                            <span class="mix__value-readout">
                              {formatPercentDisplay(colorFilter.saturation)}
                            </span>
                          </div>
                          <input
                            id="mix-cg-sat"
                            type="range"
                            class="mix__range"
                            min="0"
                            max="2"
                            step="0.05"
                            value={String(colorFilter.saturation)}
                            oninput={(e) =>
                              videoMixerStore.updateFilter(selectedLayer.id, 'colorGrade', {
                                saturation: parseNumericInput(e),
                              })}
                          />
                        </div>
                        <div class="mix__field">
                          <div class="mix__field-row">
                            <label class="mix__mini-label" for="mix-cg-hue">Hue Shift</label>
                            <span class="mix__value-readout">
                              {formatSignedDisplay(colorFilter.hue, '°')}
                            </span>
                          </div>
                          <input
                            id="mix-cg-hue"
                            type="range"
                            class="mix__range"
                            min="-180"
                            max="180"
                            step="1"
                            value={String(colorFilter.hue)}
                            oninput={(e) =>
                              videoMixerStore.updateFilter(selectedLayer.id, 'colorGrade', {
                                hue: parseNumericInput(e),
                              })}
                          />
                        </div>
                        <div class="mix__field">
                          <div class="mix__field-row">
                            <label class="mix__mini-label" for="mix-cg-gamma">Gamma</label>
                            <span class="mix__value-readout">
                              {colorFilter.gamma.toFixed(2)}
                            </span>
                          </div>
                          <input
                            id="mix-cg-gamma"
                            type="range"
                            class="mix__range"
                            min="0.2"
                            max="3"
                            step="0.05"
                            value={String(colorFilter.gamma)}
                            oninput={(e) =>
                              videoMixerStore.updateFilter(selectedLayer.id, 'colorGrade', {
                                gamma: parseNumericInput(e),
                              })}
                          />
                        </div>
                        <div class="mix__field">
                          <div class="mix__field-row">
                            <label class="mix__mini-label" for="mix-cg-invert">Invert</label>
                            <span class="mix__value-readout">
                              {formatPercentDisplay(colorFilter.invert)}
                            </span>
                          </div>
                          <input
                            id="mix-cg-invert"
                            type="range"
                            class="mix__range"
                            min="0"
                            max="1"
                            step="0.05"
                            value={String(colorFilter.invert)}
                            oninput={(e) =>
                              videoMixerStore.updateFilter(selectedLayer.id, 'colorGrade', {
                                invert: parseNumericInput(e),
                              })}
                          />
                        </div>
                        <div class="mix__field">
                          <div class="mix__field-row">
                            <label class="mix__mini-label" for="mix-cg-sepia">Sepia</label>
                            <span class="mix__value-readout">
                              {formatPercentDisplay(colorFilter.sepia)}
                            </span>
                          </div>
                          <input
                            id="mix-cg-sepia"
                            type="range"
                            class="mix__range"
                            min="0"
                            max="1"
                            step="0.05"
                            value={String(colorFilter.sepia)}
                            oninput={(e) =>
                              videoMixerStore.updateFilter(selectedLayer.id, 'colorGrade', {
                                sepia: parseNumericInput(e),
                              })}
                          />
                        </div>
                        <div class="mix__field">
                          <div class="mix__field-row">
                            <label class="mix__mini-label" for="mix-cg-gray">Grayscale</label>
                            <span class="mix__value-readout">
                              {formatPercentDisplay(colorFilter.grayscale)}
                            </span>
                          </div>
                          <input
                            id="mix-cg-gray"
                            type="range"
                            class="mix__range"
                            min="0"
                            max="1"
                            step="0.05"
                            value={String(colorFilter.grayscale)}
                            oninput={(e) =>
                              videoMixerStore.updateFilter(selectedLayer.id, 'colorGrade', {
                                grayscale: parseNumericInput(e),
                              })}
                          />
                        </div>
                      </div>
                    {/if}
                  </div>
                {/if}

                <!-- Stylize & VJ FX -->
                {#if stylizeFilter}
                  <div class="mix__fx-card" class:mix__fx-card--active={stylizeFilter.enabled}>
                    <div class="mix__fx-header">
                      <span class="mix__fx-title">Stylize &amp; VJ FX</span>
                      <button
                        type="button"
                        class="mix__toggle-pill"
                        class:mix__toggle-pill--on={stylizeFilter.enabled}
                        aria-label="Toggle Stylize FX"
                        aria-pressed={stylizeFilter.enabled}
                        onclick={() => videoMixerStore.toggleFilter(selectedLayer.id, 'stylize')}
                      >
                        {stylizeFilter.enabled ? 'ON' : 'OFF'}
                      </button>
                    </div>
                    {#if stylizeFilter.enabled}
                      <div class="mix__fx-controls">
                        <div class="mix__field">
                          <div class="mix__field-row">
                            <label class="mix__mini-label" for="mix-st-blur">Blur</label>
                            <span class="mix__value-readout">{stylizeFilter.blur}px</span>
                          </div>
                          <input
                            id="mix-st-blur"
                            type="range"
                            class="mix__range"
                            min="0"
                            max="24"
                            step="0.5"
                            value={String(stylizeFilter.blur)}
                            oninput={(e) =>
                              videoMixerStore.updateFilter(selectedLayer.id, 'stylize', {
                                blur: parseNumericInput(e),
                              })}
                          />
                        </div>
                        <div class="mix__field">
                          <div class="mix__field-row">
                            <label class="mix__mini-label" for="mix-st-bloom">Bloom</label>
                            <span class="mix__value-readout">
                              {formatPercentDisplay(stylizeFilter.bloom)}
                            </span>
                          </div>
                          <input
                            id="mix-st-bloom"
                            type="range"
                            class="mix__range"
                            min="0"
                            max="1"
                            step="0.05"
                            value={String(stylizeFilter.bloom)}
                            oninput={(e) =>
                              videoMixerStore.updateFilter(selectedLayer.id, 'stylize', {
                                bloom: parseNumericInput(e),
                              })}
                          />
                        </div>
                        <div class="mix__field">
                          <div class="mix__field-row">
                            <label class="mix__mini-label" for="mix-st-vignette">Vignette</label>
                            <span class="mix__value-readout">
                              {formatPercentDisplay(stylizeFilter.vignette)}
                            </span>
                          </div>
                          <input
                            id="mix-st-vignette"
                            type="range"
                            class="mix__range"
                            min="0"
                            max="1"
                            step="0.05"
                            value={String(stylizeFilter.vignette)}
                            oninput={(e) =>
                              videoMixerStore.updateFilter(selectedLayer.id, 'stylize', {
                                vignette: parseNumericInput(e),
                              })}
                          />
                        </div>
                        <div class="mix__field">
                          <div class="mix__field-row">
                            <label class="mix__mini-label" for="mix-st-rgb">RGB Split</label>
                            <span class="mix__value-readout">
                              {stylizeFilter.chromaticAberration}px
                            </span>
                          </div>
                          <input
                            id="mix-st-rgb"
                            type="range"
                            class="mix__range"
                            min="0"
                            max="12"
                            step="0.5"
                            value={String(stylizeFilter.chromaticAberration)}
                            oninput={(e) =>
                              videoMixerStore.updateFilter(selectedLayer.id, 'stylize', {
                                chromaticAberration: parseNumericInput(e),
                              })}
                          />
                        </div>
                        <div class="mix__field">
                          <div class="mix__field-row">
                            <label class="mix__mini-label" for="mix-st-scan">Scanlines</label>
                            <span class="mix__value-readout">
                              {formatPercentDisplay(stylizeFilter.scanlines)}
                            </span>
                          </div>
                          <input
                            id="mix-st-scan"
                            type="range"
                            class="mix__range"
                            min="0"
                            max="1"
                            step="0.05"
                            value={String(stylizeFilter.scanlines)}
                            oninput={(e) =>
                              videoMixerStore.updateFilter(selectedLayer.id, 'stylize', {
                                scanlines: parseNumericInput(e),
                              })}
                          />
                        </div>
                        <div class="mix__field">
                          <label class="mix__mini-label" for="mix-st-mirror">Mirror Mode</label>
                          <select
                            id="mix-st-mirror"
                            class="mix__select"
                            value={stylizeFilter.mirror}
                            onchange={(e) =>
                              videoMixerStore.updateFilter(selectedLayer.id, 'stylize', {
                                mirror: (e.currentTarget as HTMLSelectElement).value as MirrorMode,
                              })}
                          >
                            <option value="none">None</option>
                            <option value="horizontal">Horizontal</option>
                            <option value="vertical">Vertical</option>
                            <option value="quad">Quad Kaleido</option>
                          </select>
                        </div>
                      </div>
                    {/if}
                  </div>
                {/if}

                <!-- Audio-Reactive Link -->
                {#if audioFilter}
                  <div
                    class="mix__fx-card mix__fx-card--audio"
                    class:mix__fx-card--active={audioFilter.enabled}
                  >
                    <div class="mix__fx-header">
                      <span class="mix__fx-title">Audio-Reactive Link</span>
                      <button
                        type="button"
                        class="mix__toggle-pill"
                        class:mix__toggle-pill--on={audioFilter.enabled}
                        aria-label="Toggle Audio-Reactive Link"
                        aria-pressed={audioFilter.enabled}
                        onclick={() => videoMixerStore.toggleFilter(selectedLayer.id, 'audioLink')}
                      >
                        {audioFilter.enabled ? 'ON' : 'OFF'}
                      </button>
                    </div>
                    {#if audioFilter.enabled}
                      <div class="mix__fx-controls">
                        <div class="mix__grid-2">
                          <div class="mix__field">
                            <label class="mix__mini-label" for="mix-al-source">Audio Band</label>
                            <select
                              id="mix-al-source"
                              class="mix__select"
                              value={audioFilter.source}
                              onchange={(e) =>
                                videoMixerStore.updateFilter(selectedLayer.id, 'audioLink', {
                                  source: (e.currentTarget as HTMLSelectElement)
                                    .value as AudioLinkSource,
                                })}
                            >
                              <option value="bass">Bass</option>
                              <option value="mid">Mid</option>
                              <option value="high">High</option>
                              <option value="beat">Beat Pulse</option>
                            </select>
                          </div>

                          <div class="mix__field">
                            <label class="mix__mini-label" for="mix-al-target">Target</label>
                            <select
                              id="mix-al-target"
                              class="mix__select"
                              value={audioFilter.target}
                              onchange={(e) =>
                                videoMixerStore.updateFilter(selectedLayer.id, 'audioLink', {
                                  target: (e.currentTarget as HTMLSelectElement)
                                    .value as AudioLinkTarget,
                                })}
                            >
                              <option value="opacity">Opacity</option>
                              <option value="scale">Scale</option>
                              <option value="glow">Glow</option>
                              <option value="hue">Hue Shift</option>
                              <option value="blur">Blur</option>
                              <option value="rgb-split">RGB Split</option>
                            </select>
                          </div>
                        </div>

                        <div class="mix__field">
                          <div class="mix__field-row">
                            <label class="mix__mini-label" for="mix-al-amount">Depth</label>
                            <span class="mix__value-readout">
                              {formatPercentDisplay(audioFilter.amount)}
                            </span>
                          </div>
                          <input
                            id="mix-al-amount"
                            type="range"
                            class="mix__range"
                            min="0"
                            max="1"
                            step="0.01"
                            value={String(audioFilter.amount)}
                            oninput={(e) =>
                              videoMixerStore.updateFilter(selectedLayer.id, 'audioLink', {
                                amount: parseNumericInput(e),
                              })}
                          />
                        </div>
                      </div>
                    {/if}
                  </div>
                {/if}
              </div>
            {/if}
          </section>
        </div>
      {/if}
    </aside>
  </div>

  <!-- BOTTOM STRIP: COMPACT BROADCAST AUDIO MIXER -->
  <section class="mix__audio-strip" aria-label="Broadcast Audio Mixer">
    <div class="mix__audio-title">
      <span>Audio Mixer</span>
      <span class="mix__audio-sub">4-Bus Mixer</span>
      <label
        class="mix__audio-delay"
        title="Delay program audio to line it up with the picture in recordings and streams (0–500 ms)"
      >
        <span class="mix__audio-sub">A/V delay</span>
        <input
          type="number"
          class="mix__audio-delay-input"
          data-testid="mix-audio-delay"
          min="0"
          max="500"
          step="5"
          value={String(audioDelayMs)}
          aria-label="Audio delay in milliseconds"
          onchange={(e) => applyAudioDelay((e.currentTarget as HTMLInputElement).value)}
        />
        <span class="mix__audio-sub">ms</span>
      </label>
      <button
        type="button"
        class="mix__btn mix__btn--compact mix__talkover-btn"
        class:mix__talkover-btn--active={talkoverActive}
        data-testid="mix-talkover-toggle"
        aria-pressed={talkoverActive}
        title="Duck Master music by 12 dB while speaking on the microphone"
        onclick={handleTalkoverToggle}
      >
        TALKOVER −12 dB
      </button>
    </div>

    <div class="mix__audio-channels">
      {#each videoMixerStore.audioChannels as channel (channel.id)}
        {@const meterPct = Math.round(liveChannelMeterLevel(channel) * 100)}
        {@const peakPct = Math.round(liveChannelPeakLevel(channel.id) * 100)}
        {@const dsp = getBusDsp(channel.id)}
        {@const standby = isBusStandby(channel.id)}
        <div
          class="mix__audio-ch"
          class:mix__audio-ch--muted={channel.muted}
          class:mix__audio-ch--standby={standby}
        >
          <div class="mix__audio-ch-head">
            <div class="mix__audio-label-group">
              <label class="mix__audio-label" for={`mix-audio-${channel.id}`}>
                {channel.label}
              </label>
              {#if standby}
                <span class="mix__audio-standby" data-testid={`mix-audio-standby-${channel.id}`}>
                  Standby
                </span>
              {/if}
            </div>
            <span class="mix__value-readout">{formatPercentDisplay(channel.gain)}</span>
          </div>

          <div
            class="mix__meter-track"
            role="meter"
            aria-label="{channel.label} level"
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={meterPct}
          >
            <div class="mix__meter-fill" style={`width: ${meterPct}%`}></div>
            {#if peakPct > 1}
              <div class="mix__meter-peak" style={`left: ${Math.min(99, peakPct)}%`}></div>
            {/if}
          </div>

          <div class="mix__audio-ch-controls">
            <input
              id={`mix-audio-${channel.id}`}
              type="range"
              class="mix__range mix__range--audio"
              min="0"
              max="1"
              step="0.01"
              value={String(channel.gain)}
              aria-label="{channel.label} gain"
              oninput={(e) => {
                videoMixerStore.setAudioGain(channel.id, parseNumericInput(e));
                syncAudioBusToBackend(channel.id);
              }}
            />
            <button
              type="button"
              class="mix__icon-btn"
              class:mix__icon-btn--danger-on={channel.muted}
              aria-label="Mute {channel.label}"
              aria-pressed={channel.muted}
              onclick={() => {
                videoMixerStore.toggleAudioMute(channel.id);
                syncAudioBusToBackend(channel.id);
              }}
            >
              M
            </button>
            <button
              type="button"
              class="mix__icon-btn"
              class:mix__icon-btn--solo={channel.solo}
              aria-label="Solo {channel.label}"
              aria-pressed={channel.solo}
              onclick={() => {
                videoMixerStore.toggleAudioSolo(channel.id);
                syncAudioBusToBackend(channel.id);
              }}
            >
              S
            </button>
          </div>

          <div class="mix__audio-ch-dsp">
            <button
              type="button"
              class="mix__dsp-btn"
              class:mix__dsp-btn--active={dsp.gateEnabled}
              data-testid={`mix-audio-gate-${channel.id}`}
              aria-label="Noise gate {channel.label}"
              aria-pressed={dsp.gateEnabled}
              title="Toggle noise gate dynamics on {channel.label}"
              onclick={() => toggleBusGate(channel.id)}
            >
              Gate
            </button>
            <button
              type="button"
              class="mix__dsp-btn"
              class:mix__dsp-btn--active={dsp.compressorEnabled}
              data-testid={`mix-audio-comp-${channel.id}`}
              aria-label="Compressor {channel.label}"
              aria-pressed={dsp.compressorEnabled}
              title="Toggle soft-knee compressor dynamics on {channel.label}"
              onclick={() => toggleBusCompressor(channel.id)}
            >
              Comp
            </button>
            <input
              type="range"
              class="mix__range mix__range--pan"
              data-testid={`mix-audio-pan-${channel.id}`}
              min="-1"
              max="1"
              step="0.05"
              value={String(dsp.pan)}
              aria-label="{channel.label} pan"
              title="Stereo balance / pan (-1 left to +1 right)"
              oninput={(e) => setBusPan(channel.id, parseNumericInput(e))}
            />
          </div>
        </div>
      {/each}
    </div>
  </section>
</div>

<style>
  .mix {
    display: grid;
    grid-template-rows: minmax(0, 1fr) auto;
    height: 100%;
    min-height: 0;
    width: 100%;
    overflow: hidden;
    background: var(--color-bg-0);
    color: var(--color-text-0);
    font-family: var(--font-family-sans);
    font-size: var(--font-size-body-sm);
  }

  .mix__workspace {
    display: grid;
    grid-template-columns: 276px minmax(0, 1fr) 316px;
    min-height: 0;
    overflow: hidden;
  }

  .mix__pane {
    display: flex;
    flex-direction: column;
    min-height: 0;
    background: var(--color-bg-1);
    overflow: hidden;
  }

  .mix__layers {
    border-right: 1px solid var(--color-line-1);
  }

  .mix__inspector {
    border-left: 1px solid var(--color-line-1);
  }

  .mix__pane-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-md);
    padding: var(--space-md) var(--space-lg);
    border-bottom: 1px solid var(--color-line-1);
    background: var(--color-bg-2);
    flex-shrink: 0;
  }

  .mix__pane-title-group {
    display: flex;
    align-items: center;
    gap: var(--space-sm);
    min-width: 0;
  }

  .mix__pane-title {
    margin: 0;
    font-size: var(--font-size-caps-md);
    font-weight: var(--font-weight-display);
    letter-spacing: var(--letter-spacing-caps-md);
    text-transform: uppercase;
    color: var(--color-text-1);
  }

  .mix__count-pill {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-width: 20px;
    height: 18px;
    padding: 0 6px;
    border-radius: var(--radius-full);
    background: var(--color-bg-4);
    color: var(--color-text-1);
    font-family: var(--font-family-mono);
    font-size: var(--font-size-mono-sm);
  }

  .mix__lock-badge {
    padding: 2px 7px;
    border-radius: var(--radius-sm);
    background: rgba(255, 182, 77, 0.16);
    border: 1px solid var(--color-warning);
    color: var(--color-warning);
    font-size: var(--font-size-caps-sm);
    text-transform: uppercase;
    letter-spacing: var(--letter-spacing-caps-sm);
  }

  .mix__add-wrap {
    position: relative;
  }

  .mix__source-menu {
    position: absolute;
    top: calc(100% + 4px);
    right: 0;
    z-index: 30;
    width: 224px;
    padding: var(--space-xs);
    border-radius: var(--radius-md);
    border: 1px solid var(--color-line-2);
    background: var(--color-bg-3);
    box-shadow: 0 12px 28px rgba(0, 0, 0, 0.55);
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .mix__source-option {
    display: flex;
    align-items: center;
    gap: var(--space-md);
    width: 100%;
    padding: 7px 8px;
    border: 0;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-0);
    text-align: left;
    cursor: pointer;
    font-size: var(--font-size-body-sm);
  }

  .mix__source-option:hover,
  .mix__source-option:focus-visible {
    background: var(--color-bg-5);
    outline: none;
  }

  .mix__source-label {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .mix__layer-list {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: var(--space-md);
    display: flex;
    flex-direction: column;
    gap: var(--space-sm);
  }

  .mix__layer-row {
    display: flex;
    flex-direction: column;
    gap: var(--space-xs);
    padding: var(--space-sm);
    border-radius: var(--radius-md);
    border: 1px solid var(--color-line-1);
    background: var(--color-bg-2);
    transition:
      border-color var(--duration-fast) var(--easing-out),
      background var(--duration-fast) var(--easing-out);
  }

  .mix__layer-row--selected {
    border-color: var(--color-primary);
    background: var(--color-bg-3);
  }

  .mix__layer-row--dim {
    opacity: 0.52;
  }

  .mix__layer-select {
    display: flex;
    align-items: center;
    gap: var(--space-sm);
    width: 100%;
    padding: 0;
    border: 0;
    background: transparent;
    color: inherit;
    text-align: left;
    cursor: pointer;
    min-width: 0;
  }

  .mix__layer-select:focus-visible {
    outline: 2px solid var(--color-primary);
    outline-offset: 2px;
    border-radius: var(--radius-xs);
  }

  .mix__z-tag {
    font-family: var(--font-family-mono);
    font-size: 10px;
    color: var(--color-text-2);
    width: 20px;
    flex-shrink: 0;
  }

  .mix__kind-badge {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    padding: 2px 5px;
    border-radius: var(--radius-xs);
    border: 1px solid color-mix(in srgb, var(--kind-color) 55%, transparent);
    background: color-mix(in srgb, var(--kind-color) 16%, transparent);
    color: var(--color-text-0);
    font-family: var(--font-family-mono);
    font-size: 10px;
    font-weight: 600;
    flex-shrink: 0;
  }

  .mix__layer-meta {
    display: flex;
    flex-direction: column;
    min-width: 0;
    flex: 1;
  }

  .mix__layer-name {
    font-weight: var(--font-weight-label);
    color: var(--color-text-0);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .mix__layer-sub {
    font-family: var(--font-family-mono);
    font-size: 10px;
    color: var(--color-text-2);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .mix__layer-actions {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: 4px;
    padding-top: 2px;
    border-top: 1px solid var(--color-line-1);
  }

  .mix__btn {
    padding: 5px 10px;
    border-radius: var(--radius-sm);
    border: 1px solid var(--color-line-2);
    background: var(--color-bg-3);
    color: var(--color-text-0);
    font-size: var(--font-size-body-sm);
    font-weight: var(--font-weight-label);
    cursor: pointer;
    white-space: nowrap;
  }

  .mix__btn:hover:not(:disabled) {
    background: var(--color-bg-4);
    border-color: var(--color-line-3);
  }

  .mix__btn:disabled {
    opacity: 0.4;
    cursor: not-allowed;
  }

  .mix__btn--primary {
    background: var(--color-primary);
    border-color: var(--color-primary);
    color: var(--color-on-primary);
    font-weight: 600;
  }

  .mix__btn--primary:hover:not(:disabled) {
    filter: brightness(1.06);
    background: var(--color-primary);
  }

  .mix__btn--transition {
    background: var(--color-danger);
    border-color: var(--color-danger);
    color: #090a10;
    font-weight: 600;
  }

  .mix__btn--transition:hover:not(:disabled) {
    filter: brightness(1.08);
    background: var(--color-danger);
  }

  .mix__icon-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-width: 28px;
    height: 26px;
    padding: 0 6px;
    border-radius: var(--radius-xs);
    border: 1px solid var(--color-line-2);
    background: var(--color-bg-4);
    color: var(--color-text-1);
    font-family: var(--font-family-mono);
    font-size: 11px;
    cursor: pointer;
  }

  .mix__audio-ch--muted .mix__range--audio {
    opacity: 0.4;
    filter: grayscale(1);
  }

  .mix__icon-btn:hover:not(:disabled) {
    background: var(--color-bg-5);
    color: var(--color-text-0);
  }

  .mix__icon-btn:disabled {
    opacity: 0.35;
    cursor: not-allowed;
  }

  .mix__icon-btn--on {
    border-color: var(--color-signal-cyan);
    color: var(--color-signal-cyan);
  }

  .mix__icon-btn--warn {
    border-color: var(--color-warning);
    background: rgba(255, 182, 77, 0.16);
    color: var(--color-warning);
  }

  .mix__icon-btn--solo {
    border-color: var(--color-primary);
    background: var(--color-primary);
    color: var(--color-on-primary);
    font-weight: 700;
  }

  .mix__icon-btn--danger:hover:not(:disabled) {
    border-color: var(--color-danger);
    color: var(--color-danger);
  }

  .mix__icon-btn--danger-on {
    border-color: var(--color-danger);
    background: var(--color-danger);
    color: #090a10;
    font-weight: 700;
  }

  /* STAGE PANE */
  .mix__stage-pane {
    display: flex;
    flex-direction: column;
    min-width: 0;
    min-height: 0;
    background: var(--color-bg-0);
    overflow: hidden;
  }

  .mix__stage-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: var(--space-md);
    padding: var(--space-md) var(--space-lg);
    border-bottom: 1px solid var(--color-line-1);
    background: var(--color-bg-1);
    flex-shrink: 0;
  }

  .mix__mode-group {
    display: inline-flex;
    padding: 2px;
    border-radius: var(--radius-sm);
    border: 1px solid var(--color-line-2);
    background: var(--color-bg-2);
  }

  .mix__seg-btn {
    padding: 4px 10px;
    border: 0;
    border-radius: var(--radius-xs);
    background: transparent;
    color: var(--color-text-1);
    font-size: var(--font-size-body-sm);
    font-weight: var(--font-weight-label);
    cursor: pointer;
  }

  .mix__seg-btn--active {
    background: var(--color-primary);
    color: var(--color-on-primary);
    font-weight: 600;
  }

  .mix__stage-controls {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--space-sm);
  }

  .mix__res-badge {
    padding: 4px 8px;
    border-radius: var(--radius-sm);
    border: 1px solid var(--color-line-2);
    background: var(--color-bg-2);
    color: var(--color-text-1);
    font-family: var(--font-family-mono);
    font-size: var(--font-size-mono-sm);
  }

  .mix__btn--compact {
    padding: 4px 8px;
    font-size: var(--font-size-mono-sm);
  }

  .mix__btn--active {
    border-color: var(--color-primary);
    background: color-mix(in oklab, var(--color-primary) 16%, var(--color-bg-3));
    color: var(--color-text-0);
  }

  .mix__btn--webcam-live {
    border-color: var(--color-signal-cyan);
    background: color-mix(in oklab, var(--color-signal-cyan) 18%, var(--color-bg-3));
    color: var(--color-text-0);
  }

  .mix__btn--twitch-live {
    border-color: var(--color-danger);
    background: color-mix(in oklab, var(--color-danger) 20%, var(--color-bg-3));
    color: var(--color-text-0);
  }

  .mix__btn--danger {
    border-color: var(--color-danger);
    background: var(--color-danger);
    color: #090a10;
    font-weight: 600;
  }

  .mix__twitch-live-badge {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 4px 8px;
    border-radius: var(--radius-sm);
    border: 1px solid var(--color-danger);
    background: color-mix(in oklab, var(--color-danger) 18%, var(--color-bg-2));
    color: var(--color-text-0);
    font-family: var(--font-family-mono);
    font-size: var(--font-size-mono-sm);
    font-weight: 700;
    white-space: nowrap;
  }

  .mix__live-dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--color-danger);
    box-shadow: 0 0 8px var(--color-danger);
    animation: mix-live-pulse 1.4s ease-in-out infinite;
  }

  .mix__twitch-meta {
    font-weight: 500;
    color: var(--color-text-1);
  }

  .mix__live-stats {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    padding: 3px 8px;
    border-radius: var(--radius-sm);
    border: 1px solid var(--color-line-2, var(--color-line-1));
    background: var(--color-bg-2);
    font-family: var(--font-family-mono);
    font-size: var(--font-size-mono-sm);
    font-variant-numeric: tabular-nums;
    color: var(--color-text-0);
    white-space: nowrap;
  }

  .mix__live-stat {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }

  .mix__live-stat-label {
    font-weight: 700;
    letter-spacing: 0.05em;
    color: var(--color-signal-cyan, var(--color-primary));
  }

  .mix__live-stat-label--rec {
    color: var(--color-signal-red, var(--color-danger));
  }

  .mix__live-stat-value {
    font-weight: 600;
    color: var(--color-text-0);
  }

  .mix__live-stat-sep {
    color: var(--color-text-3);
  }

  .mix__live-stat-warn {
    padding: 1px 5px;
    border-radius: var(--radius-xs);
    border: 1px solid var(--color-signal-amber);
    background: color-mix(in srgb, var(--color-signal-amber) 18%, var(--color-bg-2));
    color: var(--color-text-0);
    font-weight: 700;
    letter-spacing: 0.05em;
  }

  .mix__live-stat-simulcast {
    color: var(--color-signal-cyan);
    font-weight: 700;
  }

  .mix__twitch-drawer {
    padding: var(--space-md) var(--space-lg);
    border-bottom: 1px solid var(--color-line-1);
    background: var(--color-bg-2);
    flex-shrink: 0;
  }

  .mix__twitch-form {
    display: flex;
    flex-direction: column;
    gap: var(--space-sm);
  }

  .mix__twitch-fields {
    display: grid;
    grid-template-columns: minmax(160px, 1.3fr) minmax(140px, 1.1fr) 116px 168px auto;
    align-items: end;
    gap: var(--space-sm);
  }

  .mix__twitch-submit {
    display: flex;
    align-items: flex-end;
  }

  .mix__twitch-telemetry {
    margin: 0;
    font-family: var(--font-family-mono);
    font-size: var(--font-size-mono-sm);
    color: var(--color-text-1);
  }

  .mix__simulcast {
    border: 1px solid var(--color-line-1);
    border-radius: var(--radius-xs);
    background: var(--color-bg-1);
    padding: 6px var(--space-sm);
  }

  .mix__simulcast-summary {
    cursor: pointer;
    font-family: var(--font-family-mono);
    font-size: var(--font-size-body-xs);
    color: var(--color-text-1);
    letter-spacing: 0.04em;
    user-select: none;
  }

  .mix__simulcast-list {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: var(--space-sm);
    margin-top: var(--space-xs);
  }

  .mix__simulcast-hint {
    margin: 6px 0 0;
    font-size: var(--font-size-body-xs);
    color: var(--color-text-2);
  }

  @keyframes mix-live-pulse {
    0%,
    100% {
      opacity: 1;
      transform: scale(1);
    }
    50% {
      opacity: 0.45;
      transform: scale(0.85);
    }
  }

  .mix__webcam-error {
    display: inline-flex;
    align-items: center;
    max-width: 240px;
    padding: 4px 8px;
    border-radius: var(--radius-sm);
    border: 1px solid var(--color-danger);
    background: color-mix(in oklab, var(--color-danger) 14%, var(--color-bg-2));
    color: var(--color-danger);
    font-family: var(--font-family-mono);
    font-size: var(--font-size-mono-sm);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .mix__gpu-badge {
    display: inline-flex;
    align-items: center;
    padding: 4px 8px;
    border-radius: var(--radius-sm);
    border: 1px solid var(--color-line-2);
    background: var(--color-bg-2);
    font-family: var(--font-family-mono);
    font-size: var(--font-size-mono-sm);
    font-weight: 600;
    white-space: nowrap;
  }

  .mix__gpu-badge--light {
    border-color: var(--color-success);
    background: color-mix(in oklab, var(--color-success) 14%, var(--color-bg-2));
    color: var(--color-success);
  }

  .mix__gpu-badge--medium {
    border-color: var(--color-warning);
    background: color-mix(in oklab, var(--color-warning) 14%, var(--color-bg-2));
    color: var(--color-warning);
  }

  .mix__gpu-badge--heavy {
    border-color: var(--color-danger);
    background: color-mix(in oklab, var(--color-danger) 14%, var(--color-bg-2));
    color: var(--color-danger);
  }

  .mix__replay-badge {
    display: inline-flex;
    align-items: center;
    padding: 4px 8px;
    border-radius: var(--radius-sm);
    border: 1px solid var(--color-line-2);
    font-family: var(--font-family-mono);
    font-size: var(--font-size-mono-sm);
    font-weight: 600;
    white-space: nowrap;
  }

  .mix__replay-badge--saved {
    border-color: var(--color-success);
    background: color-mix(in oklab, var(--color-success) 14%, var(--color-bg-2));
    color: var(--color-success);
  }

  .mix__replay-badge--preview {
    border-color: var(--color-line-2);
    background: var(--color-bg-2);
    color: var(--color-text-1);
  }

  .mix__monitors {
    flex: 1;
    min-height: 0;
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    align-items: center;
    justify-items: center;
    gap: var(--space-lg);
    padding: var(--space-lg);
    overflow: auto;
  }

  .mix__monitors--studio {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }

  .mix__monitor-frame {
    width: 100%;
    max-width: 960px;
    display: flex;
    flex-direction: column;
    gap: var(--space-xs);
    min-width: 0;
  }

  .mix__monitor-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-md);
    min-width: 0;
  }

  .mix__tally {
    padding: 2px 8px;
    border-radius: var(--radius-xs);
    font-family: var(--font-family-mono);
    font-size: 10px;
    font-weight: 700;
    letter-spacing: 0.08em;
  }

  .mix__tally--preview {
    background: rgba(61, 229, 255, 0.16);
    border: 1px solid var(--color-signal-cyan);
    color: var(--color-signal-cyan);
  }

  .mix__tally--program {
    background: rgba(255, 77, 94, 0.18);
    border: 1px solid var(--color-danger);
    color: var(--color-danger);
  }

  .mix__monitor-readout {
    font-family: var(--font-family-mono);
    font-size: var(--font-size-mono-sm);
    color: var(--color-text-2);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .mix__canvas {
    position: relative;
    width: 100%;
    aspect-ratio: 16 / 9;
    border-radius: var(--radius-md);
    border: 1px solid var(--color-line-2);
    background: #06070d;
    overflow: hidden;
    isolation: isolate;
    user-select: none;
    touch-action: none;
    box-shadow: 0 12px 32px rgba(0, 0, 0, 0.45);
  }

  .mix__canvas--program {
    border-color: rgba(255, 77, 94, 0.55);
  }

  .mix__program-gpu-canvas {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    object-fit: contain;
    pointer-events: none;
    z-index: 50;
    opacity: 0;
    transition: opacity 120ms ease;
  }

  .mix__program-gpu-canvas--ready {
    opacity: 1;
  }

  .mix__collections {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }

  .mix__collection-select,
  .mix__select--transition,
  .mix__select--replay-duration {
    width: auto;
    height: 26px;
    padding: 0 8px;
    border-radius: var(--radius-sm);
    border: 1px solid var(--color-line-2);
    background: var(--color-surface-2);
    color: var(--color-text-1);
    font-size: 11px;
    font-weight: 500;
  }

  .mix__canvas-grid {
    position: absolute;
    inset: 0;
    background-image:
      linear-gradient(to right, rgba(255, 255, 255, 0.035) 1px, transparent 1px),
      linear-gradient(to bottom, rgba(255, 255, 255, 0.035) 1px, transparent 1px);
    background-size: 32px 32px;
    pointer-events: none;
  }

  .mix__stage-layer {
    position: absolute;
    inset: 0;
    transform-origin: center center;
    cursor: grab;
  }

  .mix__stage-layer:active {
    cursor: grabbing;
  }

  .mix__stage-layer--locked,
  .mix__stage-layer--readonly {
    cursor: default;
  }

  .mix__layer-visual {
    position: relative;
    width: 100%;
    height: 100%;
    display: flex;
    align-items: center;
    justify-content: center;
    overflow: hidden;
  }

  .mix__layer-media {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    display: flex;
    align-items: center;
    justify-content: center;
    overflow: hidden;
  }

  .mix__live-video {
    width: 100%;
    height: 100%;
    object-fit: cover;
    display: block;
    background: #000;
  }

  .mix__live-video--key-source {
    position: absolute;
    inset: 0;
    opacity: 0.001;
    pointer-events: none;
  }

  .mix__keyed-canvas {
    position: relative;
    width: 100%;
    height: 100%;
    object-fit: cover;
    display: block;
    pointer-events: none;
  }

  .mix__layer-media--mirror-quad {
    box-shadow: inset 0 0 0 1px rgba(196, 255, 61, 0.25);
  }

  .mix__fx-vignette,
  .mix__fx-scanlines,
  .mix__fx-rgb-split {
    position: absolute;
    inset: 0;
    pointer-events: none;
    z-index: 2;
  }

  .mix__fx-rgb-split {
    mix-blend-mode: screen;
  }

  .mix__preset-block {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .mix__preset-strip {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
  }

  .mix__preset-pill {
    padding: 3px 7px;
    border-radius: var(--radius-xs);
    border: 1px solid var(--color-line-2);
    background: var(--color-bg-4);
    color: var(--color-text-0);
    font-family: var(--font-family-mono);
    font-size: 10px;
    font-weight: 600;
    cursor: pointer;
  }

  .mix__preset-pill:hover,
  .mix__preset-pill:focus-visible {
    border-color: var(--color-primary);
    background: color-mix(in oklab, var(--color-primary) 16%, var(--color-bg-4));
    outline: none;
  }

  .mix__preset-pill--reset {
    border-color: var(--color-line-3);
    color: var(--color-text-1);
  }

  .mix__file-input {
    width: 100%;
    font-size: var(--font-size-mono-sm);
    color: var(--color-text-1);
  }

  .mix__live-youtube {
    width: 100%;
    height: 100%;
    border: 0;
    display: block;
    background: #000;
  }

  .mix__live-youtube--passthrough {
    pointer-events: none;
  }

  .mix__webcam-inline-btn {
    margin-top: 8px;
  }

  .mix__visual-shader {
    position: absolute;
    inset: 0;
    background: #070810;
  }

  .mix__visual-youtube {
    position: absolute;
    inset: 0;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 12px;
    background: linear-gradient(135deg, rgba(255, 77, 94, 0.22), rgba(61, 229, 255, 0.16));
  }

  .mix__visual-wave {
    width: 62%;
    height: 22%;
    border-radius: var(--radius-md);
    background: repeating-linear-gradient(
      90deg,
      rgba(61, 229, 255, 0.45) 0 6px,
      transparent 6px 12px
    );
    border: 1px solid rgba(61, 229, 255, 0.35);
  }

  .mix__visual-webcam {
    position: absolute;
    inset: 0;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: flex-end;
    padding-bottom: 14px;
    border: 2px solid rgba(61, 229, 255, 0.6);
    border-radius: var(--radius-md);
    background: radial-gradient(circle at 50% 35%, rgba(61, 229, 255, 0.22), rgba(7, 8, 16, 0.78));
  }

  .mix__webcam-silhouette {
    width: 34%;
    height: 54%;
    border-radius: 50% 50% 24% 24%;
    background: linear-gradient(180deg, rgba(244, 246, 251, 0.36), rgba(61, 229, 255, 0.18));
    margin-bottom: 8px;
  }

  .mix__visual-syphon {
    position: absolute;
    inset: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    background: linear-gradient(120deg, rgba(255, 182, 77, 0.25), rgba(155, 107, 255, 0.25));
  }

  .mix__visual-screen {
    position: absolute;
    inset: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    background: linear-gradient(145deg, rgba(155, 107, 255, 0.26), rgba(17, 20, 29, 0.85));
  }

  .mix__visual-media {
    position: absolute;
    inset: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    background: linear-gradient(145deg, rgba(255, 138, 61, 0.26), rgba(12, 14, 22, 0.85));
  }

  .mix__visual-text {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    padding: 12px 24px;
    border-radius: var(--radius-md);
    background: rgba(7, 8, 16, 0.72);
    border: 1px solid rgba(255, 61, 158, 0.55);
  }

  .mix__text-heading {
    font-size: var(--font-size-display-md);
    font-weight: var(--font-weight-display);
    color: var(--color-text-0);
  }

  .mix__text-sub {
    font-family: var(--font-family-mono);
    font-size: var(--font-size-mono-sm);
    color: var(--color-primary);
    letter-spacing: 0.12em;
  }

  .mix__visual-chip {
    padding: 3px 8px;
    border-radius: var(--radius-xs);
    background: rgba(7, 8, 16, 0.72);
    border: 1px solid rgba(244, 246, 251, 0.2);
    font-family: var(--font-family-mono);
    font-size: 10px;
    letter-spacing: 0.08em;
    color: var(--color-text-0);
  }

  .mix__stage-tag {
    position: absolute;
    top: 8px;
    left: 8px;
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 3px 7px;
    border-radius: var(--radius-xs);
    background: rgba(7, 8, 16, 0.78);
    border: 1px solid rgba(255, 255, 255, 0.14);
    font-family: var(--font-family-mono);
    font-size: 10px;
    color: var(--color-text-0);
    pointer-events: none;
  }

  .mix__fx-pill {
    padding: 1px 4px;
    border-radius: var(--radius-xs);
    background: rgba(61, 229, 255, 0.22);
    color: var(--color-signal-cyan);
    font-weight: 700;
  }

  .mix__fx-pill--audio {
    background: rgba(196, 255, 61, 0.22);
    color: var(--color-primary);
  }

  .mix__selection-box {
    position: absolute;
    inset: 0;
    border: 2px solid var(--color-primary);
    pointer-events: none;
  }

  .mix__handle {
    position: absolute;
    width: 12px;
    height: 12px;
    padding: 0;
    border-radius: 2px;
    border: 1px solid var(--color-on-primary);
    background: var(--color-primary);
    pointer-events: auto;
  }

  .mix__handle--nw {
    top: -6px;
    left: -6px;
    cursor: nwse-resize;
  }

  .mix__handle--ne {
    top: -6px;
    right: -6px;
    cursor: nesw-resize;
  }

  .mix__handle--sw {
    bottom: -6px;
    left: -6px;
    cursor: nesw-resize;
  }

  .mix__handle--se {
    bottom: -6px;
    right: -6px;
    cursor: nwse-resize;
  }

  .mix__guide {
    position: absolute;
    pointer-events: none;
    z-index: 99;
    background: rgba(61, 229, 255, 0.35);
  }

  .mix__guide--v {
    top: 0;
    bottom: 0;
    left: 50%;
    width: 1px;
  }

  .mix__guide--h {
    left: 0;
    right: 0;
    top: 50%;
    height: 1px;
  }

  .mix__guide--snapped {
    background: var(--color-primary);
    box-shadow: 0 0 8px var(--color-primary);
  }

  /* INSPECTOR PANE */
  .mix__inspector-scroll {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: var(--space-md);
    display: flex;
    flex-direction: column;
    gap: var(--space-md);
  }

  .mix__selected-banner {
    padding: var(--space-sm) var(--space-md);
    border-radius: var(--radius-sm);
    background: var(--color-bg-3);
    border: 1px solid var(--color-line-2);
    flex-shrink: 0;
  }

  .mix__selected-name {
    font-weight: 600;
    color: var(--color-text-0);
  }

  .mix__section {
    border: 1px solid var(--color-line-1);
    border-radius: var(--radius-md);
    background: var(--color-bg-2);
    overflow: hidden;
    flex-shrink: 0;
  }

  .mix__section-toggle {
    display: flex;
    align-items: center;
    justify-content: space-between;
    width: 100%;
    padding: var(--space-md) var(--space-lg);
    border: 0;
    background: var(--color-bg-3);
    color: var(--color-text-0);
    font-size: var(--font-size-caps-md);
    font-weight: 600;
    letter-spacing: var(--letter-spacing-caps-md);
    text-transform: uppercase;
    cursor: pointer;
  }

  .mix__section-body {
    padding: var(--space-md);
    display: flex;
    flex-direction: column;
    gap: var(--space-md);
    overflow: visible;
    height: auto;
  }

  .mix__field {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }

  .mix__field-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-sm);
  }

  .mix__label {
    font-size: var(--font-size-label);
    color: var(--color-text-1);
    font-weight: var(--font-weight-label);
  }

  .mix__mini-label {
    font-size: 11px;
    color: var(--color-text-1);
  }

  .mix__value-readout {
    font-family: var(--font-family-mono);
    font-size: var(--font-size-mono-sm);
    color: var(--color-text-1);
  }

  .mix__select,
  .mix__num,
  .mix__text-input {
    width: 100%;
    padding: 5px 8px;
    border-radius: var(--radius-sm);
    border: 1px solid var(--color-line-2);
    background: var(--color-bg-4);
    color: var(--color-text-0);
    font-family: var(--font-family-sans);
    font-size: var(--font-size-body-sm);
  }

  .mix__text-input {
    flex: 1;
    min-width: 0;
  }

  .mix__yt-form {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .mix__yt-input-row {
    display: flex;
    align-items: center;
    gap: var(--space-xs);
    min-width: 0;
  }

  .mix__yt-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-xs);
  }

  .mix__yt-error {
    margin: 0;
    padding: 6px 8px;
    border-radius: var(--radius-sm);
    border: 1px solid var(--color-danger);
    background: color-mix(in oklab, var(--color-danger) 14%, var(--color-bg-2));
    color: var(--color-danger);
    font-size: var(--font-size-mono-sm);
  }

  .mix__yt-status {
    margin: 0;
    font-family: var(--font-family-mono);
    font-size: var(--font-size-mono-sm);
    color: var(--color-text-1);
  }

  .mix__num {
    font-family: var(--font-family-mono);
  }

  .mix__range {
    width: 100%;
    accent-color: var(--color-primary);
    margin: 0;
  }

  .mix__color {
    width: 34px;
    height: 22px;
    padding: 0;
    border: 1px solid var(--color-line-2);
    border-radius: var(--radius-xs);
    background: transparent;
    cursor: pointer;
  }

  .mix__grid-2 {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: var(--space-md);
  }

  .mix__crop-grid {
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
    gap: var(--space-sm);
  }

  .mix__crop-cell {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }

  .mix__fx-rack {
    gap: var(--space-sm);
  }

  .mix__fx-card {
    border: 1px solid var(--color-line-2);
    border-radius: var(--radius-sm);
    background: var(--color-bg-3);
    padding: var(--space-sm) var(--space-md);
    display: flex;
    flex-direction: column;
    gap: var(--space-sm);
  }

  .mix__fx-card--active {
    border-color: var(--color-signal-cyan);
  }

  .mix__fx-card--audio.mix__fx-card--active {
    border-color: var(--color-primary);
  }

  .mix__fx-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-sm);
  }

  .mix__fx-title {
    font-weight: 600;
    color: var(--color-text-0);
  }

  .mix__toggle-pill {
    padding: 2px 8px;
    border-radius: var(--radius-full);
    border: 1px solid var(--color-line-3);
    background: var(--color-bg-4);
    color: var(--color-text-1);
    font-family: var(--font-family-mono);
    font-size: 10px;
    font-weight: 700;
    cursor: pointer;
  }

  .mix__toggle-pill--on {
    border-color: var(--color-primary);
    background: var(--color-primary);
    color: var(--color-on-primary);
  }

  .mix__fx-controls {
    display: flex;
    flex-direction: column;
    gap: var(--space-sm);
    padding-top: var(--space-xs);
    border-top: 1px solid var(--color-line-1);
  }

  .mix__empty-stack,
  .mix__empty-inspector {
    padding: var(--space-xl);
    text-align: center;
    color: var(--color-text-2);
  }

  .mix__empty-hint {
    margin-top: var(--space-xs);
    font-size: var(--font-size-mono-sm);
  }

  /* BOTTOM BROADCAST AUDIO MIXER */
  .mix__audio-strip {
    display: grid;
    grid-template-columns: 120px minmax(0, 1fr);
    align-items: center;
    gap: var(--space-lg);
    padding: var(--space-md) var(--space-lg);
    border-top: 1px solid var(--color-line-1);
    background: var(--color-bg-1);
    flex-shrink: 0;
  }

  .mix__audio-title {
    display: flex;
    flex-direction: column;
    gap: 2px;
    font-size: var(--font-size-caps-md);
    font-weight: 600;
    letter-spacing: var(--letter-spacing-caps-md);
    text-transform: uppercase;
    color: var(--color-text-1);
  }

  .mix__audio-sub {
    font-family: var(--font-family-mono);
    font-size: 10px;
    color: var(--color-text-2);
    letter-spacing: 0.04em;
  }

  .mix__audio-delay {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    white-space: nowrap;
    margin-top: var(--space-xs, 4px);
    text-transform: none;
  }

  .mix__audio-delay-input {
    width: 52px;
    padding: 2px 4px;
    background: var(--color-bg-2);
    color: var(--color-text-1);
    border: 1px solid var(--color-line-2);
    border-radius: var(--radius-xs);
    font-family: var(--font-family-mono);
    font-size: 11px;
  }

  .mix__talkover-btn {
    margin-top: 6px;
    font-family: var(--font-family-mono);
    font-size: 10px;
    letter-spacing: 0.05em;
    text-transform: uppercase;
  }

  .mix__talkover-btn--active {
    border-color: var(--color-signal-amber);
    color: var(--color-signal-amber);
    background: color-mix(in srgb, var(--color-signal-amber) 16%, transparent);
  }

  .mix__audio-channels {
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
    gap: var(--space-md);
    min-width: 0;
  }

  .mix__audio-ch {
    display: flex;
    flex-direction: column;
    gap: 5px;
    padding: var(--space-sm) var(--space-md);
    border-radius: var(--radius-sm);
    border: 1px solid var(--color-line-1);
    background: var(--color-bg-2);
    min-width: 0;
  }

  .mix__audio-ch--muted {
    opacity: 0.6;
  }

  .mix__audio-ch-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-sm);
  }

  .mix__audio-label-group {
    display: flex;
    align-items: center;
    gap: 5px;
    min-width: 0;
  }

  .mix__audio-standby {
    font-family: var(--font-family-mono);
    font-size: 9px;
    font-weight: 600;
    letter-spacing: 0.04em;
    text-transform: uppercase;
    padding: 1px 5px;
    border-radius: var(--radius-xs);
    border: 1px solid var(--color-line-2);
    background: var(--color-bg-3);
    color: var(--color-text-2);
    flex-shrink: 0;
  }

  .mix__audio-label {
    font-size: 11px;
    font-weight: var(--font-weight-label);
    color: var(--color-text-0);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .mix__meter-track {
    position: relative;
    width: 100%;
    height: 6px;
    border-radius: var(--radius-full);
    background: var(--color-bg-4);
    overflow: hidden;
  }

  .mix__meter-fill {
    height: 100%;
    border-radius: var(--radius-full);
    background: linear-gradient(
      90deg,
      var(--color-signal-cyan) 0%,
      var(--color-primary) 72%,
      var(--color-danger) 100%
    );
    transition: none;
  }

  .mix__meter-peak {
    position: absolute;
    top: 0;
    bottom: 0;
    width: 2px;
    background: #ffffff;
    opacity: 0.9;
    pointer-events: none;
  }

  .mix__audio-ch-controls {
    display: flex;
    align-items: center;
    gap: 4px;
    min-width: 0;
  }

  .mix__audio-ch-dsp {
    display: flex;
    align-items: center;
    gap: 4px;
    min-width: 0;
  }

  .mix__dsp-btn {
    padding: 1px 6px;
    border-radius: var(--radius-xs);
    border: 1px solid var(--color-line-2);
    background: var(--color-bg-3);
    color: var(--color-text-2);
    font-family: var(--font-family-mono);
    font-size: 10px;
    font-weight: 600;
    line-height: 1.4;
    cursor: pointer;
    flex-shrink: 0;
  }

  .mix__dsp-btn:hover {
    color: var(--color-text-0);
    border-color: var(--color-line-3, var(--color-line-2));
  }

  .mix__dsp-btn--active {
    background: var(--color-primary);
    border-color: var(--color-primary);
    color: var(--color-bg-0);
  }

  .mix__range--audio {
    flex: 1;
    min-width: 0;
  }

  .mix__range--pan {
    flex: 1;
    min-width: 44px;
  }

  @media (max-width: 1120px) {
    .mix__workspace {
      grid-template-columns: 236px minmax(0, 1fr) 268px;
    }

    .mix__audio-channels {
      grid-template-columns: repeat(2, minmax(0, 1fr));
    }
  }

  @media (max-width: 820px) {
    .mix {
      overflow-y: auto;
    }

    .mix__workspace {
      grid-template-columns: minmax(0, 1fr);
      overflow: visible;
    }

    .mix__monitors--studio {
      grid-template-columns: minmax(0, 1fr);
    }

    .mix__audio-strip {
      grid-template-columns: minmax(0, 1fr);
    }
  }
</style>
