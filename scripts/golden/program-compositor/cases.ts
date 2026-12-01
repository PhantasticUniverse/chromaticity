// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

/**
 * Golden frames for the native program compositor (milestone 4c-1).
 *
 * Runs Mix's own Canvas2D layer drawing (`drawProgramLayer`) and keying
 * (`applyPixelKeyingToImageData`) over synthetic sources, in WebKit, and
 * returns every source and every composited program frame as PNG data
 * URLs plus the layer specs. `capture.swift` loads the bundle in a
 * WKWebView and writes the files to
 * `engine/render/tests/fixtures/program_compositor/`.
 */

import type { BlendMode, LayerFilter, MixLayer } from '../../../src/lib/stores/videoMixer.svelte';
import {
  applyPixelKeyingToImageData,
  buildLayerCssFilter,
} from '../../../src/lib/utils/liveVideoFx';
import { drawProgramLayer, PROGRAM_BACKGROUND } from '../../../src/lib/utils/programCanvas';

const PROGRAM_W = 320;
const PROGRAM_H = 180;

type SourceName = 'grad' | 'green' | 'luma' | 'alpha' | 'fine';

function canvas(w: number, h: number): [HTMLCanvasElement, CanvasRenderingContext2D] {
  const c = document.createElement('canvas');
  c.width = w;
  c.height = h;
  const ctx = c.getContext('2d', { willReadFrequently: true });
  if (ctx === null) throw new Error('no 2d context');
  return [c, ctx];
}

/** Synthetic sources, drawn pixel by pixel so they are exact. */
function makeSources(): Record<SourceName, HTMLCanvasElement> {
  // grad: 160x90 opaque hue-ish gradient with an orientation mark (a
  // white block top-left, a red block bottom-right).
  const [grad, g] = canvas(160, 90);
  {
    const img = g.createImageData(160, 90);
    for (let y = 0; y < 90; y++) {
      for (let x = 0; x < 160; x++) {
        const i = (y * 160 + x) * 4;
        let r = Math.round((x / 159) * 255);
        let gg = Math.round((y / 89) * 255);
        let b = Math.round(255 - ((x + y) / 248) * 255);
        if (x < 24 && y < 18) [r, gg, b] = [255, 255, 255];
        if (x >= 136 && y >= 72) [r, gg, b] = [230, 20, 30];
        img.data[i] = r;
        img.data[i + 1] = gg;
        img.data[i + 2] = b;
        img.data[i + 3] = 255;
      }
    }
    g.putImageData(img, 0, 0);
  }
  // green: 200x120 green screen with a magenta disc and a soft edge.
  const [green, gr] = canvas(200, 120);
  {
    const img = gr.createImageData(200, 120);
    for (let y = 0; y < 120; y++) {
      for (let x = 0; x < 200; x++) {
        const i = (y * 200 + x) * 4;
        const d = Math.hypot(x - 100, y - 60);
        const t = Math.max(0, Math.min(1, (d - 30) / 12));
        img.data[i] = Math.round(210 * (1 - t) + 20 * t);
        img.data[i + 1] = Math.round(60 * (1 - t) + 200 * t);
        img.data[i + 2] = Math.round(190 * (1 - t) + 60 * t);
        img.data[i + 3] = 255;
      }
    }
    gr.putImageData(img, 0, 0);
  }
  // luma: 128x128 radial ramp, dark edge to bright centre, warm tint.
  const [luma, l] = canvas(128, 128);
  {
    const img = l.createImageData(128, 128);
    for (let y = 0; y < 128; y++) {
      for (let x = 0; x < 128; x++) {
        const i = (y * 128 + x) * 4;
        const v = Math.max(0, 1 - Math.hypot(x - 64, y - 64) / 64);
        img.data[i] = Math.round(255 * v);
        img.data[i + 1] = Math.round(200 * v * v);
        img.data[i + 2] = Math.round(120 * v * v * v);
        img.data[i + 3] = 255;
      }
    }
    l.putImageData(img, 0, 0);
  }
  // alpha: 96x64 stripes with an alpha ramp left to right.
  const [alpha, a] = canvas(96, 64);
  {
    const img = a.createImageData(96, 64);
    for (let y = 0; y < 64; y++) {
      for (let x = 0; x < 96; x++) {
        const i = (y * 96 + x) * 4;
        const stripe = Math.floor(x / 12) % 2 === 0;
        img.data[i] = stripe ? 40 : 250;
        img.data[i + 1] = stripe ? 220 : 240;
        img.data[i + 2] = stripe ? 250 : 60;
        img.data[i + 3] = Math.round((x / 95) * 255);
      }
    }
    a.putImageData(img, 0, 0);
  }
  // fine: 1280x720 fine stripes and a dot grid, for minification.
  const [fine, f] = canvas(1280, 720);
  {
    const img = f.createImageData(1280, 720);
    for (let y = 0; y < 720; y++) {
      for (let x = 0; x < 1280; x++) {
        const i = (y * 1280 + x) * 4;
        const stripe = (x >> 1) % 2 === 0;
        const dot = x % 40 < 8 && y % 40 < 8;
        img.data[i] = dot ? 255 : stripe ? 230 : 20;
        img.data[i + 1] = dot ? 40 : stripe ? 230 : 60;
        img.data[i + 2] = dot ? 40 : stripe ? 230 : 120;
        img.data[i + 3] = 255;
      }
    }
    f.putImageData(img, 0, 0);
  }
  return { grad, green, luma, alpha, fine };
}

interface LayerCase {
  readonly source: SourceName;
  readonly layer: MixLayer;
  readonly pulse: number;
}

interface ProgramCase {
  readonly name: string;
  readonly layers: readonly LayerCase[];
}

function layer(id: string, patch: Partial<MixLayer> = {}): MixLayer {
  return {
    id,
    name: id,
    kind: 'media',
    visible: true,
    locked: false,
    solo: false,
    opacity: 1,
    blendMode: 'normal',
    transform: { x: 0, y: 0, scaleX: 1, scaleY: 1, rotationDeg: 0 },
    crop: { top: 0, right: 0, bottom: 0, left: 0 },
    filters: [],
    ...patch,
  };
}

const base: LayerCase = { source: 'grad', layer: layer('base'), pulse: 0 };

function over(top: Partial<MixLayer>, source: SourceName = 'luma', pulse = 0): ProgramCase[] {
  return [
    {
      name: '',
      layers: [base, { source, layer: layer('top', top), pulse }],
    },
  ];
}

function named(name: string, cases: ProgramCase[]): ProgramCase {
  const c = cases[0];
  if (c === undefined) throw new Error('empty case');
  return { name, layers: c.layers };
}

const spun = { x: 8, y: -6, scaleX: 0.7, scaleY: 0.8, rotationDeg: 90 };

const blends: readonly BlendMode[] = [
  'screen',
  'add',
  'multiply',
  'overlay',
  'hard-light',
  'difference',
  'exclusion',
];

const grade = (patch: Partial<Extract<LayerFilter, { kind: 'colorGrade' }>>): LayerFilter => ({
  kind: 'colorGrade',
  enabled: true,
  brightness: 1,
  contrast: 1,
  saturation: 1,
  hue: 0,
  gamma: 1,
  invert: 0,
  sepia: 0,
  grayscale: 0,
  ...patch,
});

const stylize = (mirror: 'horizontal' | 'vertical'): LayerFilter => ({
  kind: 'stylize',
  enabled: true,
  blur: 0,
  bloom: 0,
  vignette: 0,
  chromaticAberration: 0,
  scanlines: 0,
  mirror,
});

const CASES: readonly ProgramCase[] = [
  { name: 'normal_full', layers: [base] },
  {
    name: 'transform',
    layers: [
      {
        source: 'grad',
        layer: layer('t', {
          transform: { x: 10, y: -15, scaleX: 0.6, scaleY: 0.4, rotationDeg: 30 },
        }),
        pulse: 0,
      },
    ],
  },
  {
    name: 'crop_after_transform',
    layers: [
      {
        source: 'grad',
        layer: layer('c', {
          transform: { x: 0, y: 0, scaleX: 0.8, scaleY: 0.8, rotationDeg: -20 },
          crop: { top: 10, right: 20, bottom: 5, left: 15 },
        }),
        pulse: 0,
      },
    ],
  },
  {
    name: 'mirror_horizontal',
    layers: [{ source: 'grad', layer: layer('m', { filters: [stylize('horizontal')] }), pulse: 0 }],
  },
  {
    name: 'mirror_vertical',
    layers: [{ source: 'grad', layer: layer('m', { filters: [stylize('vertical')] }), pulse: 0 }],
  },
  named('opacity_alpha_source', over({ opacity: 0.6, transform: spun }, 'alpha')),
  named('add_alpha', over({ blendMode: 'add', opacity: 0.5, transform: spun }, 'alpha')),
  named('multiply_alpha', over({ blendMode: 'multiply', opacity: 0.7, transform: spun }, 'alpha')),
  named('overlay_half', over({ blendMode: 'overlay', opacity: 0.5, transform: spun })),
  {
    name: 'mirror_rotated',
    layers: [
      {
        source: 'grad',
        layer: layer('mr', {
          transform: { x: -5, y: 5, scaleX: 0.7, scaleY: 0.5, rotationDeg: 30 },
          filters: [stylize('horizontal')],
        }),
        pulse: 0,
      },
    ],
  },
  {
    name: 'three_layers',
    layers: [
      base,
      { source: 'luma', layer: layer('l2', { blendMode: 'screen', transform: spun }), pulse: 0 },
      {
        source: 'alpha',
        layer: layer('l3', {
          transform: { x: 20, y: 10, scaleX: 0.5, scaleY: 0.6, rotationDeg: -15 },
        }),
        pulse: 0,
      },
    ],
  },
  {
    name: 'minify',
    layers: [
      base,
      {
        source: 'fine',
        layer: layer('mf', {
          transform: { x: -25, y: 20, scaleX: 0.25, scaleY: 0.25, rotationDeg: 0 },
        }),
        pulse: 0,
      },
    ],
  },
  named('normal_over', over({ transform: spun })),
  ...blends.map((mode) => named(`blend_${mode}`, over({ blendMode: mode, transform: spun }))),
  named(
    'chroma_key',
    over(
      {
        blendMode: 'chroma-key',
        transform: { x: 5, y: 0, scaleX: 0.9, scaleY: 0.9, rotationDeg: 0 },
        filters: [
          {
            kind: 'chromaKey',
            enabled: true,
            keyColor: '#14c83c',
            similarity: 0.4,
            smoothness: 0.3,
            spill: 0.5,
          },
        ],
      },
      'green',
    ),
  ),
  named(
    'luma_key',
    over({
      blendMode: 'luma-key',
      transform: spun,
      filters: [{ kind: 'lumaKey', enabled: true, threshold: 0.3, feather: 0.2, invert: false }],
    }),
  ),
  named(
    'audio_opacity',
    over(
      {
        transform: spun,
        filters: [
          { kind: 'audioLink', enabled: true, target: 'opacity', source: 'bass', amount: 0.8 },
        ],
      },
      'luma',
      0.5,
    ),
  ),
  named(
    'audio_scale',
    over(
      {
        transform: spun,
        filters: [{ kind: 'audioLink', enabled: true, target: 'scale', source: 'bass', amount: 1 }],
      },
      'luma',
      1,
    ),
  ),
];

/** The keyed copy Mix's keyed-canvas action would draw for this layer. */
function keyedSource(src: HTMLCanvasElement, l: MixLayer): HTMLCanvasElement {
  const ck = l.filters.find((f) => f.kind === 'chromaKey');
  const lk = l.filters.find((f) => f.kind === 'lumaKey');
  const chromaKey = l.blendMode === 'chroma-key' && ck?.kind === 'chromaKey' ? ck : null;
  const lumaKey = l.blendMode === 'luma-key' && lk?.kind === 'lumaKey' ? lk : null;
  if (chromaKey === null && lumaKey === null) return src;
  const [c, ctx] = canvas(src.width, src.height);
  ctx.drawImage(src, 0, 0, src.width, src.height);
  const frame = ctx.getImageData(0, 0, src.width, src.height);
  applyPixelKeyingToImageData(frame.data, { chromaKey, lumaKey });
  ctx.putImageData(frame, 0, 0);
  return c;
}

export interface GoldenOutput {
  readonly program: { readonly width: number; readonly height: number };
  readonly background: string;
  readonly userAgent: string;
  /** Whether this engine's Canvas2D has and honours `ctx.filter`.
   * WKWebView on macOS 26 has neither, so Mix's program frames carry no
   * colour grade; grade goldens come from DOM CSS filters instead. */
  readonly canvasFilter: { readonly present: boolean; readonly applied: boolean };
  readonly sources: Record<string, string>;
  readonly cases: ReadonlyArray<{
    readonly name: string;
    readonly layers: ReadonlyArray<{
      readonly source: string;
      readonly pulse: number;
      readonly layer: MixLayer;
    }>;
    readonly png: string;
  }>;
}

export function renderProgramGoldens(): GoldenOutput {
  const sources = makeSources();
  const [probe, pctx] = canvas(2, 2);
  const present = 'filter' in pctx;
  pctx.filter = 'invert(1)';
  pctx.fillStyle = '#000';
  pctx.fillRect(0, 0, 2, 2);
  const applied = (pctx.getImageData(0, 0, 1, 1).data[0] ?? 0) > 128;
  void probe;
  const cases = CASES.map((c) => {
    // A plain 2D context, as Mix's program canvas uses.
    const out = document.createElement('canvas');
    out.width = PROGRAM_W;
    out.height = PROGRAM_H;
    const ctx = out.getContext('2d');
    if (ctx === null) throw new Error('no 2d context');
    ctx.globalCompositeOperation = 'source-over';
    ctx.globalAlpha = 1;
    ctx.fillStyle = PROGRAM_BACKGROUND;
    ctx.fillRect(0, 0, PROGRAM_W, PROGRAM_H);
    for (const lc of c.layers) {
      const src = keyedSource(sources[lc.source], lc.layer);
      drawProgramLayer(ctx, PROGRAM_W, PROGRAM_H, lc.layer, src, lc.pulse);
    }
    return { name: c.name, layers: c.layers, png: out.toDataURL('image/png') };
  });
  const sourcePngs: Record<string, string> = {};
  for (const [name, c] of Object.entries(sources)) sourcePngs[name] = c.toDataURL('image/png');
  return {
    program: { width: PROGRAM_W, height: PROGRAM_H },
    background: PROGRAM_BACKGROUND,
    userAgent: navigator.userAgent,
    canvasFilter: { present, applied },
    sources: sourcePngs,
    cases,
  };
}

(
  globalThis as unknown as { renderProgramGoldens: typeof renderProgramGoldens }
).renderProgramGoldens = renderProgramGoldens;

/** Flat colour patches for the colour-grade goldens (sRGB bytes). */
const PATCH_COLORS: ReadonlyArray<readonly [number, number, number]> = [
  [0, 0, 0],
  [255, 255, 255],
  [128, 128, 128],
  [200, 40, 30],
  [30, 180, 60],
  [40, 70, 220],
  [240, 200, 40],
  [90, 30, 140],
  [20, 200, 210],
  [64, 32, 16],
];

const GRADE_CASES: ReadonlyArray<{
  readonly name: string;
  readonly grade: Partial<Extract<LayerFilter, { kind: 'colorGrade' }>>;
  readonly audioLink?: { readonly target: 'hue'; readonly amount: number };
  readonly pulse?: number;
}> = [
  { name: 'brightness', grade: { brightness: 1.3 } },
  { name: 'dim', grade: { brightness: 0.6 } },
  { name: 'contrast', grade: { contrast: 1.5 } },
  { name: 'low_contrast', grade: { contrast: 0.5 } },
  { name: 'saturate', grade: { saturation: 1.8 } },
  { name: 'desaturate', grade: { saturation: 0.3 } },
  { name: 'hue', grade: { hue: 90 } },
  { name: 'hue_neg', grade: { hue: -150 } },
  { name: 'invert', grade: { invert: 0.7 } },
  { name: 'sepia', grade: { sepia: 0.8 } },
  { name: 'grayscale', grade: { grayscale: 0.6 } },
  { name: 'gamma', grade: { gamma: 1.6 } },
  {
    name: 'combined',
    grade: {
      brightness: 1.2,
      contrast: 1.3,
      saturation: 0.5,
      hue: 40,
      invert: 0.2,
      sepia: 0.3,
      grayscale: 0.2,
      gamma: 0.8,
    },
  },
  {
    name: 'audio_link_hue',
    grade: {},
    audioLink: { target: 'hue', amount: 0.75 },
    pulse: 0.8,
  },
];

const PATCH_PX = 24;

export interface GradeLayout {
  readonly patch: number;
  readonly colors: ReadonlyArray<readonly [number, number, number]>;
  readonly cases: ReadonlyArray<{
    readonly name: string;
    readonly row: number;
    readonly filter: string;
    readonly grade: LayerFilter;
    readonly audioLink?: { readonly target: 'hue'; readonly amount: number };
    readonly pulse?: number;
  }>;
}

/**
 * Lay out one row of flat patches per grade case, each drawn by the DOM
 * with the CSS filter the Mix stage applies to the layer. The capture
 * script snapshots the page and samples each patch centre.
 */
export function layoutGradePatches(): GradeLayout {
  document.body.style.margin = '0';
  document.body.style.background = '#000';
  const root = document.createElement('div');
  root.style.position = 'relative';
  document.body.replaceChildren(root);
  const cases = GRADE_CASES.map((c, row) => {
    const g = grade(c.grade);
    const filters: LayerFilter[] = [g];
    if (c.audioLink) {
      filters.push({
        kind: 'audioLink',
        enabled: true,
        target: c.audioLink.target,
        source: 'bass',
        amount: c.audioLink.amount,
      });
    }
    const pulse = c.pulse ?? 0;
    const filter = buildLayerCssFilter(layer('g', { filters }), pulse);
    PATCH_COLORS.forEach(([r, gg, b], col) => {
      const cell = document.createElement('div');
      cell.style.cssText = `position:absolute;left:${col * PATCH_PX}px;top:${row * PATCH_PX}px;width:${PATCH_PX}px;height:${PATCH_PX}px;background:rgb(${r},${gg},${b});filter:${filter}`;
      root.appendChild(cell);
    });
    return {
      name: c.name,
      row,
      filter,
      grade: g,
      ...(c.audioLink ? { audioLink: c.audioLink, pulse } : {}),
    };
  });
  return { patch: PATCH_PX, colors: PATCH_COLORS, cases };
}

(globalThis as unknown as { layoutGradePatches: typeof layoutGradePatches }).layoutGradePatches =
  layoutGradePatches;
