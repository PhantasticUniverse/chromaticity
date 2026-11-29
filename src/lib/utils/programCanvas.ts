// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

/**
 * Canvas2D drawing of one Mix layer into the program frame.
 *
 * This is the reference behaviour for the native program compositor
 * (milestone 4c): Mix's program frame (`compositeStageToCanvas`) draws
 * every layer through {@link drawProgramLayer}, and the golden frames
 * the engine compositor is tested against are captured by running this
 * same function in WebKit (`scripts/golden/`).
 */

import { buildLayerCssFilter } from './liveVideoFx';
import type {
  AudioLinkFilter,
  BlendMode,
  LayerFilter,
  MixLayer,
  StylizeFilter,
} from '../stores/videoMixer.svelte';

/** The program frame's background, drawn before any layer. */
export const PROGRAM_BACKGROUND = '#06070d';

export type ProgramCompositeOp =
  | 'source-over'
  | 'screen'
  | 'lighter'
  | 'multiply'
  | 'overlay'
  | 'hard-light'
  | 'difference'
  | 'exclusion'
  | 'lighten';

/** Canvas composite operation for a Mix blend mode. Keyed layers are
 * keyed before drawing; a luma key then draws with `lighten`. */
export function canvasCompositeOp(mode: BlendMode): ProgramCompositeOp {
  switch (mode) {
    case 'screen':
      return 'screen';
    case 'add':
      return 'lighter';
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
      return 'source-over';
  }
}

function findFilter<T extends LayerFilter>(layer: MixLayer, kind: T['kind']): T | null {
  const match = layer.filters.find((item) => item.kind === kind);
  return match ? (match as T) : null;
}

/** Text drawn for a text layer, given the layer and its on-stage text. */
export function programLayerText(layer: MixLayer, stageText?: string | null): string {
  return layer.textContent?.trim() || stageText?.trim() || layer.name || 'LIVE VISUAL PERFORMANCE';
}

/**
 * Draw one layer into a `width` x `height` program canvas: crop (in
 * program space), opacity, composite op, CSS filter, then translate,
 * scale (with mirror and the audio link's scale boost) and rotate about
 * the layer centre, with the source stretched to the full frame.
 *
 * `source` is the layer's media (already keyed when it is a keyed
 * layer); text layers pass `null` and `text`. `pulse` is the live audio
 * band for the layer's audio link (0 when it has none).
 */
export function drawProgramLayer(
  ctx: CanvasRenderingContext2D,
  width: number,
  height: number,
  layer: MixLayer,
  source: CanvasImageSource | null,
  pulse: number,
  text?: string,
): void {
  const isTextLayer = layer.kind === 'text';
  if (source === null && !isTextLayer) return;

  const audio = findFilter<AudioLinkFilter>(layer, 'audioLink');
  const effPulse = audio?.enabled ? pulse : 0;
  const effOpacity =
    audio?.enabled && audio.target === 'opacity'
      ? Math.max(0, Math.min(1, layer.opacity * (0.45 + 0.55 * audio.amount * effPulse)))
      : layer.opacity;
  const scaleBoost =
    audio?.enabled && audio.target === 'scale' ? 1 + 0.14 * audio.amount * effPulse : 1;

  ctx.save();
  // Crop inset clip matching CSS clip-path: inset(top right bottom left).
  const cropL = (layer.crop.left / 100) * width;
  const cropT = (layer.crop.top / 100) * height;
  const cropW = Math.max(0, width - cropL - (layer.crop.right / 100) * width);
  const cropH = Math.max(0, height - cropT - (layer.crop.bottom / 100) * height);
  if (cropL > 0 || cropT > 0 || cropW < width || cropH < height) {
    ctx.beginPath();
    ctx.rect(cropL, cropT, cropW, cropH);
    ctx.clip();
  }
  ctx.globalAlpha = effOpacity;
  ctx.globalCompositeOperation = canvasCompositeOp(layer.blendMode);
  const cssFilter = buildLayerCssFilter(layer, effPulse);
  if ('filter' in ctx) {
    ctx.filter = cssFilter;
  }
  const cx = width / 2 + (layer.transform.x / 100) * width;
  const cy = height / 2 + (layer.transform.y / 100) * height;
  ctx.translate(cx, cy);
  const stylize = findFilter<StylizeFilter>(layer, 'stylize');
  const flipX = stylize?.enabled && stylize.mirror === 'horizontal' ? -1 : 1;
  const flipY = stylize?.enabled && stylize.mirror === 'vertical' ? -1 : 1;
  // Scale before rotate to match CSS `translate() scale() rotate()` order.
  ctx.scale(
    layer.transform.scaleX * scaleBoost * flipX,
    layer.transform.scaleY * scaleBoost * flipY,
  );
  ctx.rotate((layer.transform.rotationDeg * Math.PI) / 180);
  try {
    if (isTextLayer) {
      const labelText = text ?? programLayerText(layer);
      const fontSize = Math.max(24, Math.round(height * 0.065));
      ctx.font = `700 ${fontSize}px system-ui, -apple-system, sans-serif`;
      ctx.textAlign = 'center';
      ctx.textBaseline = 'middle';
      ctx.fillStyle = layer.textColor || '#ffffff';
      ctx.shadowColor = 'rgba(0, 0, 0, 0.75)';
      ctx.shadowBlur = Math.round(fontSize * 0.25);
      ctx.fillText(labelText, 0, 0, width * 0.9);
    } else if (source !== null) {
      ctx.drawImage(source, -width / 2, -height / 2, width, height);
    }
  } catch {
    // Skip tainted or not-yet-ready media sources cleanly.
  }
  ctx.restore();
}
