<!--
SPDX-License-Identifier: CC-BY-4.0
SPDX-FileCopyrightText: 2026 Chromaticity
-->

# Live GPU / Output Milestones — Progress Tracker

Resumable plan for the post-`3471e5b` milestone sequence (agent handoff of
2026-11-28). Update the status column as each slice lands so any session can
pick up the next item.

| # | Milestone | Status | Notes |
| - | --------- | ------ | ----- |
| 2b | Persistent multipass pipeline across live frames | Done | `CachedMultipass` in `engine/render/src/multipass/cached.rs`; shell keys up to 3 pipelines by resolution in `GpuPreviewEngine`. Byte-equivalence pins vs the one-shot scheduler in `multipass.rs` `cached_multipass_equivalence`. |
| 2a | Live `chroma_Media` GPU texture upload | Done | Engine `MediaInput` at bind group 1 (`engine/render/src/media_input.rs`); shell ingest `push_scene_media_frame` / `clear_scene_media` (`app/shell/src/commands/media.rs`) synced on the render path; native media prelude in `app/shell/src/render.rs`; import bridge samples it (`syn_compat.rs`); webview producer `src/lib/stores/sceneMedia.svelte.ts` driven by the Perform MediaStrip; example `examples/media-mirror.chroma`. |
| 1 | Native `wgpu` stage swapchain + GPU meta post-pass | In progress | Replaces readback + CPU `apply_meta_color_pass` + IPC Canvas2D blit. `MultipassRenderer::instance()` already exposed for surfaces. Split into slices below. |
| 3 | Real audio in local REC/replay + 4-bus `BroadcastMixer` | Open | Replace `anullsrc` on non-macOS. Scope copied from the handoff; not re-checked. |
| 4 | GPU crossfades, Syphon/Spout/NDI, native compositor in Mix | Open | `TransitionOrchestrator` still uses `commit_hard_cut()`. |
| 5 | Mix production features + fixture cleanup | Open | Scene collections, per-layer capture, scene-scoped presets, >16 controls. Scope copied from the handoff; not re-checked. |

## Milestone 1 slices

| Slice | Scope | Status |
| ----- | ----- | ------ |
| 1a | Render-to-texture accessors on `CachedSinglePass` / `CachedMultipass` (readback becomes a wrapper); GPU meta colour/mirror post-pass in `engine/render` with the CPU pass kept as the test oracle; shell renders scene → meta pass → one readback. | Done — see below |
| 1b | Native surface for the stage output window: `wgpu::Surface` from the Tauri window, present loop on the shell side, meta pass encoding straight into the swapchain view; webview canvas path kept for the in-app preview. | Open |
| 1c | Retire the IPC Canvas2D blit for the output window; latency + frame-pacing measurement against the canvas path. | Open |

### 1a result

- `engine/render/src/meta_pass.rs`: `MetaColorConfig` → `ResolvedMeta`
  feeds both the CPU oracle `apply_meta_color_pass` and the WGSL
  `MetaPostPass`. The pass reads its source by pixel coordinate
  (`textureLoad`), writes a pipeline-chosen format, and does no readback
  itself; `apply_and_read` / `read_through` wrap it for the readback path.
- `CachedSinglePass::render_to_texture` / `texture()` and
  `CachedMultipass::render_frames_to_texture`; `render` / `render_frames`
  are now wrappers, and the existing bit-identity pins still pass.
- Shell: `GpuPreviewEngine::render_frame_with_meta`; an identity config
  takes the unchanged readback path.
- Evidence: the oracle is byte-identical to the previous shell CPU pass
  (verbatim copy in the test module, 13 configs × 4 sizes); GPU vs oracle
  is within 1 LSB on a 37×23 asymmetric frame (11 of 13 configs
  byte-exact) and through both shell paths (single-pass, multipass);
  alpha exact. Release, 1280×720, median of 60: readback alone 1.56 ms,
  readback + previous CPU pass 13.47 ms, GPU pass + readback 1.59 ms.
  Real-scene dumps (`meta_pass_visual_dump`, ignored test) checked by eye
  for all nine controls.
- Not verified: the packaged app (vite dev cannot reach this path); GPUs
  other than this Mac's Metal adapter.

Open question for 1b (not decided): the swapchain format. Today the
pipeline writes `Rgba8Unorm` bytes that the webview canvas treats as sRGB
display values. A `*Srgb` swapchain format would encode them a second
time (washed-out output); presenting through a non-sRGB format, or
re-encoding in the meta pass, has to be chosen deliberately and checked
on hardware.

## Known gaps carried by 2b

- Two consumers at the SAME resolution share one pipeline, so each advances
  feedback once per request (history moves at the combined request rate).
- `CachedSinglePass` still reallocates its target when consumers at
  different sizes alternate (stateless, so only a perf cost).
- Any new resolution (window resize, DPR change) compiles a fresh pipeline
  and cold-starts its feedback; a fourth concurrent size evicts the least
  recently used consumer's history.
- `CachedMultipass` allocates a readback buffer per call and exposes no
  final-texture accessor yet; milestone 1 (native swapchain) needs one.
- Feedback is verified with a synthetic trail scene; all 26 bundled scenes
  declare `"PASSES": []`. Whether `import_syn_scene` carries `PERSISTENT`
  through to the imported `scene.json` has not been checked.

## Known gaps carried by 2a

- One untransformed `chroma_Media` (decision 2026-11-28): the catalog's
  media-transform Meta controls (`_Media_Contrast` etc.) are not applied, and
  there is no separate raw-media binding.
- Verified in layers, never end to end in the packaged app: the webview
  producer in a real browser (vite dev, invoke stubbed: image → 1 push with
  exact header and corner pixels; video → 30 pushes/s; file change restarts;
  clear → `clear_scene_media`), and the shell in-process (push → snapshot →
  sync → render). Tauri's raw-body transport for `push_scene_media_frame`,
  real webcam / display capture, and producer throttling when the main window
  is hidden are unverified. Manual check: load
  `examples/media-mirror.chroma`, then pick the test card in Perform.
- Imported `.synScene` `_uv` is top-origin (from `gl_FragCoord`), so imported
  media is upright in-engine; the reference format's `_uv` is y-up. Not
  changed here.
- Producer caps media at 640×360 / 30 fps; frames are raw RGBA over IPC
  (about 0.9 MB each). Release-build cost of a fresh upload every frame:
  +0.12 ms median at 1280×720.
- YouTube (cross-origin iframe) cannot feed scene media.
- The five `.local/scenes/imported-syn` packages come from an older importer
  whose preamble predates the duplicate-helper guard and fail to compile
  (pre-existing); re-importing them with the current importer is the fix.
- Media selection is a single global source; per-layer capture is milestone 5.
