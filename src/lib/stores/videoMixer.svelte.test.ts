// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

import { beforeEach, describe, expect, it } from 'vitest';

import {
  BLEND_MODE_OPTIONS,
  FX_PRESETS,
  videoMixerStore,
  type AudioLinkFilter,
  type ChromaKeyFilter,
  type ColorGradeFilter,
  type LumaKeyFilter,
  type StylizeFilter,
} from './videoMixer.svelte';
import { inspectAllStateMachines, registeredStateMachineNames } from '../state/diagnostics';

describe('videoMixerStore', () => {
  beforeEach(() => {
    videoMixerStore.reset();
  });

  it('seeds a 3-layer studio stack and registers with the diagnostics registry', () => {
    expect(videoMixerStore.mode).toBe('live');
    expect(videoMixerStore.layers.map((l) => l.name)).toEqual([
      'Webcam / Camera',
      'YouTube Visual Loop (Muted)',
      'Chromaticity Shader',
    ]);
    expect(videoMixerStore.selectedLayerId).toBe('layer-webcam-1');
    expect(registeredStateMachineNames()).toContain('videoMixer');
    expect(inspectAllStateMachines().videoMixer).toEqual({
      mode: 'live',
      layerCount: 3,
      selectedLayerId: 'layer-webcam-1',
      soloActive: false,
      programLayerCount: 3,
      transitionCount: 0,
      collectionCount: 1,
      activeCollectionId: 'col-main-stage',
    });
  });

  it('adds, selects, and removes layers with deterministic selection fallback', () => {
    const added = videoMixerStore.addLayer('syphon', 'Synesthesia Main');
    expect(videoMixerStore.layers[0]?.id).toBe(added.id);
    expect(videoMixerStore.layers[0]?.name).toBe('Synesthesia Main');
    expect(videoMixerStore.selectedLayerId).toBe(added.id);
    expect(videoMixerStore.layers).toHaveLength(4);

    videoMixerStore.removeLayer(added.id);
    expect(videoMixerStore.layers).toHaveLength(3);
    expect(videoMixerStore.selectedLayerId).toBe('layer-webcam-1');

    videoMixerStore.selectLayer('layer-shader-1');
    expect(videoMixerStore.selectedLayer?.kind).toBe('shader');

    videoMixerStore.selectLayer(null);
    expect(videoMixerStore.selectedLayer).toBeNull();
  });

  it('reorders layers up and down while ignoring out-of-bounds moves', () => {
    videoMixerStore.moveLayer('layer-webcam-1', 'up');
    expect(videoMixerStore.layers.map((l) => l.id)).toEqual([
      'layer-webcam-1',
      'layer-youtube-1',
      'layer-shader-1',
    ]);

    videoMixerStore.moveLayer('layer-shader-1', 'up');
    expect(videoMixerStore.layers.map((l) => l.id)).toEqual([
      'layer-webcam-1',
      'layer-shader-1',
      'layer-youtube-1',
    ]);

    videoMixerStore.moveLayer('layer-webcam-1', 'down');
    expect(videoMixerStore.layers.map((l) => l.id)).toEqual([
      'layer-shader-1',
      'layer-webcam-1',
      'layer-youtube-1',
    ]);
  });

  it('handles visibility, solo isolation, and lock protection', () => {
    const webcam = videoMixerStore.layers[0];
    const youtube = videoMixerStore.layers[1];
    const shader = videoMixerStore.layers[2];
    if (!webcam || !youtube || !shader) {
      throw new Error('Expected 3 seeded layers');
    }

    expect(videoMixerStore.isLayerRendered(webcam)).toBe(true);
    expect(videoMixerStore.isLayerRendered(youtube)).toBe(true);
    expect(videoMixerStore.isLayerRendered(shader)).toBe(false);

    // Enable the shader layer (off by default) before testing solo isolation.
    videoMixerStore.toggleVisible(shader.id);
    videoMixerStore.toggleVisible(youtube.id);
    const updatedYoutube = videoMixerStore.layers[1];
    expect(updatedYoutube && videoMixerStore.isLayerRendered(updatedYoutube)).toBe(false);

    videoMixerStore.toggleSolo(shader.id);
    expect(videoMixerStore.hasSoloLayer).toBe(true);
    const updatedWebcam = videoMixerStore.layers[0];
    const updatedShader = videoMixerStore.layers[2];
    expect(updatedWebcam && videoMixerStore.isLayerRendered(updatedWebcam)).toBe(false);
    expect(updatedShader && videoMixerStore.isLayerRendered(updatedShader)).toBe(true);
    expect(inspectAllStateMachines().videoMixer?.soloActive).toBe(true);

    videoMixerStore.toggleLocked(webcam.id);
    videoMixerStore.updateTransform(webcam.id, { x: -40, rotationDeg: 45 });
    videoMixerStore.updateCrop(webcam.id, { top: 15 });
    videoMixerStore.fitToCanvas(webcam.id);
    videoMixerStore.resetTransform(webcam.id);
    videoMixerStore.removeLayer(webcam.id);

    const stillLocked = videoMixerStore.layers.find((l) => l.id === webcam.id);
    expect(stillLocked).toBeDefined();
    expect(stillLocked?.transform.x).toBe(31);
    expect(stillLocked?.crop.top).toBe(0);

    videoMixerStore.toggleLocked(webcam.id);
    videoMixerStore.fitToCanvas(webcam.id);
    expect(videoMixerStore.layers[0]?.transform).toEqual({
      x: 0,
      y: 0,
      scaleX: 1,
      scaleY: 1,
      rotationDeg: 0,
    });
  });

  it('updates transform, crop, blend mode, opacity, and resets cleanly', () => {
    const id = 'layer-youtube-1';
    videoMixerStore.updateTransform(id, {
      x: -25,
      y: 120,
      scaleX: 5,
      scaleY: 0.02,
      rotationDeg: -240,
    });
    videoMixerStore.updateCrop(id, { top: 10, right: 60, bottom: -5, left: 12 });
    videoMixerStore.setBlendMode(id, 'add');
    videoMixerStore.setOpacity(id, 1.5);

    const updated = videoMixerStore.layers.find((l) => l.id === id);
    expect(updated?.transform).toEqual({
      x: -25,
      y: 100,
      scaleX: 3,
      scaleY: 0.1,
      rotationDeg: -180,
    });
    expect(updated?.crop).toEqual({ top: 10, right: 45, bottom: 0, left: 12 });
    expect(updated?.blendMode).toBe('add');
    expect(updated?.opacity).toBe(1);

    videoMixerStore.setOpacity(id, -0.4);
    expect(videoMixerStore.layers.find((l) => l.id === id)?.opacity).toBe(0);

    videoMixerStore.resetTransform(id);
    const resetLayer = videoMixerStore.layers.find((l) => l.id === id);
    expect(resetLayer?.transform).toEqual({ x: 0, y: 0, scaleX: 1, scaleY: 1, rotationDeg: 0 });
    expect(resetLayer?.crop).toEqual({ top: 0, right: 0, bottom: 0, left: 0 });
  });

  it('toggles and updates all layer filters with clamped values', () => {
    const id = 'layer-shader-1';

    videoMixerStore.toggleFilter(id, 'chromaKey');
    videoMixerStore.updateFilter(id, 'chromaKey', {
      keyColor: '#00AAFF',
      similarity: 0.65,
      smoothness: 1.4,
      spill: -0.2,
    });

    videoMixerStore.toggleFilter(id, 'lumaKey');
    videoMixerStore.updateFilter(id, 'lumaKey', { threshold: 0.35, feather: 0.22 });

    videoMixerStore.toggleFilter(id, 'colorGrade');
    videoMixerStore.updateFilter(id, 'colorGrade', {
      brightness: 1.25,
      contrast: 1.15,
      saturation: 1.4,
      hue: -35,
    });

    videoMixerStore.toggleFilter(id, 'audioLink');
    videoMixerStore.updateFilter(id, 'audioLink', {
      source: 'beat',
      target: 'scale',
      amount: 0.85,
    });

    const layer = videoMixerStore.layers.find((l) => l.id === id);
    const ck = layer?.filters.find((f) => f.kind === 'chromaKey') as ChromaKeyFilter;
    const lk = layer?.filters.find((f) => f.kind === 'lumaKey') as LumaKeyFilter;
    const cg = layer?.filters.find((f) => f.kind === 'colorGrade') as ColorGradeFilter;
    const al = layer?.filters.find((f) => f.kind === 'audioLink') as AudioLinkFilter;

    expect(ck).toEqual({
      kind: 'chromaKey',
      enabled: true,
      keyColor: '#00aaff',
      similarity: 0.65,
      smoothness: 1,
      spill: 0,
    });
    expect(lk).toEqual({
      kind: 'lumaKey',
      enabled: true,
      threshold: 0.35,
      feather: 0.22,
      invert: false,
    });
    expect(cg).toEqual({
      kind: 'colorGrade',
      enabled: true,
      brightness: 1.25,
      contrast: 1.15,
      saturation: 1.4,
      hue: -35,
      gamma: 1,
      invert: 0,
      sepia: 0,
      grayscale: 0,
    });
    expect(al).toEqual({
      kind: 'audioLink',
      enabled: true,
      source: 'beat',
      target: 'scale',
      amount: 0.85,
    });
  });

  it('supports all 10 blend modes, StylizeFilter clamping, LumaKey invert, ColorGrade extensions, and FX presets', () => {
    expect(BLEND_MODE_OPTIONS).toHaveLength(10);
    expect(FX_PRESETS).toHaveLength(7);

    const id = 'layer-shader-1';
    videoMixerStore.setBlendMode(id, 'hard-light');
    expect(videoMixerStore.layers.find((l) => l.id === id)?.blendMode).toBe('hard-light');

    videoMixerStore.toggleFilter(id, 'stylize');
    videoMixerStore.updateFilter(id, 'stylize', {
      blur: 30,
      bloom: 0.75,
      vignette: 0.5,
      chromaticAberration: 16,
      scanlines: 0.4,
      mirror: 'quad',
    });

    const st = videoMixerStore.layers
      .find((l) => l.id === id)
      ?.filters.find((f) => f.kind === 'stylize') as StylizeFilter;
    expect(st).toEqual({
      kind: 'stylize',
      enabled: true,
      blur: 24,
      bloom: 0.75,
      vignette: 0.5,
      chromaticAberration: 12,
      scanlines: 0.4,
      mirror: 'quad',
    });

    videoMixerStore.applyFxPreset(id, 'vhs-glitch');
    const vhsLayer = videoMixerStore.layers.find((l) => l.id === id);
    const vhsStylize = vhsLayer?.filters.find((f) => f.kind === 'stylize') as StylizeFilter;
    const vhsGrade = vhsLayer?.filters.find((f) => f.kind === 'colorGrade') as ColorGradeFilter;
    expect(vhsStylize.enabled).toBe(true);
    expect(vhsStylize.chromaticAberration).toBe(5);
    expect(vhsStylize.scanlines).toBe(0.55);
    expect(vhsGrade.sepia).toBe(0.22);

    videoMixerStore.applyFxPreset(id, 'reset-all');
    const resetLayer = videoMixerStore.layers.find((l) => l.id === id);
    expect(resetLayer?.filters.every((f) => !f.enabled)).toBe(true);
  });

  it('isolates Preview from Program in Studio Mode until cutToProgram is called', () => {
    videoMixerStore.setMixMode('studio');
    expect(videoMixerStore.mode).toBe('studio');
    expect(videoMixerStore.programLayers).toHaveLength(3);

    videoMixerStore.addLayer('text', 'DJ Set Live');
    expect(videoMixerStore.layers).toHaveLength(4);
    expect(videoMixerStore.programLayers).toHaveLength(3);

    videoMixerStore.cutToProgram();
    expect(videoMixerStore.programLayers).toHaveLength(4);
    expect(videoMixerStore.programLayers[0]?.name).toBe('DJ Set Live');
    expect(videoMixerStore.transitionCount).toBe(1);
    expect(inspectAllStateMachines().videoMixer).toMatchObject({
      mode: 'studio',
      layerCount: 4,
      programLayerCount: 4,
      transitionCount: 1,
    });
  });

  it('updates compact broadcast audio mixer channels and resets back to factory defaults', () => {
    videoMixerStore.setAudioGain('mic', 0.9);
    videoMixerStore.toggleAudioMute('mic');
    videoMixerStore.toggleAudioSolo('master');

    const mic = videoMixerStore.audioChannels.find((c) => c.id === 'mic');
    const master = videoMixerStore.audioChannels.find((c) => c.id === 'master');
    expect(mic?.gain).toBe(0.9);
    expect(mic?.muted).toBe(true);
    expect(mic?.level).toBe(0);
    expect(master?.solo).toBe(true);

    videoMixerStore.reset();
    expect(videoMixerStore.mode).toBe('live');
    expect(videoMixerStore.layers).toHaveLength(3);
    expect(videoMixerStore.transitionCount).toBe(0);
    expect(videoMixerStore.audioChannels.find((c) => c.id === 'mic')?.muted).toBe(false);
  });

  it('creates, switches, deletes, and exports/imports Mix Scene Collections cleanly', () => {
    expect(videoMixerStore.collections).toHaveLength(1);
    const mainId = videoMixerStore.activeCollectionId;

    const clubSet = videoMixerStore.createCollection('Club Night');
    expect(videoMixerStore.collections).toHaveLength(2);
    expect(videoMixerStore.activeCollectionId).toBe(clubSet.id);

    // Add a layer only to Club Night; switching back to Main Stage isolates stacks.
    videoMixerStore.addLayer('text', 'CLUB LIVE');
    expect(videoMixerStore.layers).toHaveLength(4);

    expect(videoMixerStore.switchCollection(mainId)).toBe(true);
    expect(videoMixerStore.layers).toHaveLength(3);

    expect(videoMixerStore.switchCollection(clubSet.id)).toBe(true);
    expect(videoMixerStore.layers).toHaveLength(4);
    expect(videoMixerStore.layers[0]?.name).toBe('CLUB LIVE');

    // JSON export/import round-trip & malformed payload rejection.
    const exported = videoMixerStore.exportCollectionJson(clubSet.id);
    const imported = videoMixerStore.importCollectionJson(exported);
    expect(imported).not.toBeNull();
    expect(imported?.layers).toHaveLength(4);
    expect(videoMixerStore.importCollectionJson('{invalid')).toBeNull();
    expect(videoMixerStore.importCollectionJson('{"name":"Empty","layers":[]}')).toBeNull();

    // Delete works until 1 collection remains.
    expect(videoMixerStore.deleteCollection(clubSet.id)).toBe(true);
    if (imported) {
      expect(videoMixerStore.deleteCollection(imported.id)).toBe(true);
    }
    expect(videoMixerStore.collections).toHaveLength(1);
    expect(videoMixerStore.deleteCollection(mainId)).toBe(false);
  });

  it('blends outgoing Program and incoming Preview stacks across Studio Mode T-bar dissolve', () => {
    videoMixerStore.setMixMode('studio');
    const initialTransitions = videoMixerStore.transitionCount;
    videoMixerStore.addLayer('text', 'INCOMING');
    expect(videoMixerStore.programLayers).toHaveLength(3);
    expect(videoMixerStore.layers).toHaveLength(4);

    // Mid-dissolve at t = 0.5 composites outgoing (0.5x) underneath incoming (0.5x).
    videoMixerStore.setTransitionProgress(0.5);
    expect(videoMixerStore.transitionProgress).toBe(0.5);
    const blended = videoMixerStore.blendedProgramLayers;
    expect(blended).toHaveLength(7);
    expect(blended[0]?.id.startsWith('out:')).toBe(true);
    expect(blended[3]?.id.startsWith('in:')).toBe(true);

    // Reaching 1.0 commits Preview -> Program and resets T-bar to 0.
    videoMixerStore.setTransitionProgress(1);
    expect(videoMixerStore.transitionProgress).toBe(0);
    expect(videoMixerStore.transitionCount).toBe(initialTransitions + 1);
    expect(videoMixerStore.programLayers).toHaveLength(4);
  });

  it('exposes unmangled outgoing/incoming layers and progress for true GPU A/B dissolve', () => {
    videoMixerStore.setMixMode('studio');
    videoMixerStore.addLayer('text', 'INCOMING');

    // Idle (t = 0): not dissolving, outgoing empty, incoming equals Program.
    expect(videoMixerStore.isDissolving).toBe(false);
    expect(videoMixerStore.dissolveOutgoingLayers).toEqual([]);
    expect(videoMixerStore.dissolveIncomingLayers).toHaveLength(3);
    expect(videoMixerStore.programDissolveSpec.dissolveProgress).toBe(0);

    // Mid-dissolve (t = 0.5): real unmangled IDs and original opacities preserved.
    videoMixerStore.setTransitionProgress(0.5);
    expect(videoMixerStore.isDissolving).toBe(true);
    const spec = videoMixerStore.programDissolveSpec;
    expect(spec.dissolveProgress).toBe(0.5);
    expect(spec.dissolveOutgoingLayers).toHaveLength(3);
    expect(spec.layers).toHaveLength(4);
    for (const layer of [...spec.dissolveOutgoingLayers, ...spec.layers]) {
      expect(layer.id.startsWith('out:')).toBe(false);
      expect(layer.id.startsWith('in:')).toBe(false);
    }
    expect(spec.dissolveOutgoingLayers.map((l) => l.id)).toEqual(
      videoMixerStore.programLayers.map((l) => l.id),
    );
    expect(spec.layers.map((l) => l.id)).toEqual(videoMixerStore.layers.map((l) => l.id));
    // Original opacities are not pre-multiplied by (1 - t) or t.
    expect(spec.dissolveOutgoingLayers[0]?.opacity).toBe(1);
    expect(spec.layers[0]?.opacity).toBe(1);

    // Completing transition resets dissolve state cleanly.
    videoMixerStore.setTransitionProgress(1);
    expect(videoMixerStore.isDissolving).toBe(false);
    expect(videoMixerStore.dissolveOutgoingLayers).toEqual([]);
    expect(videoMixerStore.programDissolveSpec.dissolveProgress).toBe(0);
  });
});
