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
| 3 | Real audio in local REC/replay + 4-bus `BroadcastMixer` | Done (slices 3a–3e) | Re-surveyed 2026-11-29; slices and deferred items below. |
| 4 | GPU crossfades, Syphon/Spout/NDI, native compositor in Mix | Done (4a, 4b, 4c-1..4c-5) | All 4c slices + quad mirror & stylize GPU FX complete; see below. |
| 5 | Mix production features + fixture cleanup | Done (5a–5d + Wave 7) | Scene collections, 32 shader controls (`chroma_Ctrl0..7`), scene-scoped user-named presets (`PresetStoreV2`), per-layer webcam index sync, GPU quad mirror/blur/bloom/stylize FX + Studio Mode A/B dissolve, Wipe (L/R/U/D) & Slide (L/R) transitions, 10 Hz backend `BroadcastMixer` meters + dual-tap mic capture (`set_broadcast_mic_device`), 24 PPQN MIDI Clock (`0xF8`), Playlist automation, `64×1` `chroma_Spectrum` (FFT + waveform), QuickJS helpers, global `Shift+R` 15s/30s/60s Replay Buffer, Twitch Chat Dock, Live Stream & REC Stats HUD, and Dev Mode diagnostics logger. |

## Platform verification policy (AO decision 2026-11-29)

Windows (and Linux) builds are not verified on this branch and are not
paid for in CI until the AO is ready to try the app on a Windows PC. CI
runs only on pull requests and `main`, so pushing the branch costs
nothing. When the Windows check happens, cover at least:

- the build itself, including the vendored cpal on `windows` 0.62.2;
- `#[cfg(not(unix))]` / `#[cfg(not(target_os = "macos"))]` paths written
  blind: the loopback-TCP audio socket in `paced_encoder.rs` and
  `set_cursor_visible` in `output_cursor.rs`;
- WASAPI loopback as the system-audio source, recording, Save Replay and
  the Program Mix stream audio;
- native output (`graphics.native_output`) on a Windows surface.

## Milestone 1 slices

| Slice | Scope | Status |
| ----- | ----- | ------ |
| 1a | Render-to-texture accessors on `CachedSinglePass` / `CachedMultipass` (readback becomes a wrapper); GPU meta colour/mirror post-pass in `engine/render` with the CPU pass kept as the test oracle; shell renders scene → meta pass → one readback. | Done — see below |
| 1b | Native surface for the stage output window: `wgpu::Surface` from the Tauri window, present loop on the shell side, meta pass encoding straight into the swapchain view; webview canvas path kept for the in-app preview. | Done, opt-in; AO-verified on screen 2026-11-29 — see below |
| 1c | Retire the IPC Canvas2D blit for the output window; latency + frame-pacing measurement against the canvas path. | Pacing instrumented (see below). The Mix program feed now reaches native mode (4b); making it the default awaits the AO's go-ahead and the Windows check. |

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

### 1b result

- Opt-in setting `graphics.native_output` (Settings → Graphics, default
  off; `CHROMA_NATIVE_OUTPUT=1` forces it for smoke tests). The output
  window keeps its webview for keys, double-click fullscreen and the
  hidden cursor; a `wgpu` surface on the same window draws the picture
  (wgpu-hal adds its `CAMetalLayer` above the webview's layer). No
  `unsafe`, no private macOS API, no Tauri `unstable` feature.
- `engine/render/src/surface.rs`: `SurfacePresenter` (created on the main
  thread, then owned by a render thread with its own device / queue
  handles); `acquire` (vsync wait, no shared lock), `draw_scene` (Meta
  pass, scale-to-fit letterbox), `draw_solid`, `PresentFrame::present`.
  Reconfigures on resize and Outdated / Lost.
- `app/shell/src/native_output.rs`: one thread per output window; stops
  on window close / destroy. Scenes render at the window's aspect, capped
  at 1920×1080. Frame inputs come from the same `gather_frame_inputs` as
  `render_gpu_frame`. Logs fps, scene frames, lock wait and render time
  every 5 s.
- Blackout / strobe were never reaching the output window (separate
  JavaScript state per window). Fixed for both paths: `app/shell/src/live_fx.rs`
  reads meta controls 1070 / 1071.
- Colour: the surface offers `Bgra8Unorm`, so frames are written without
  a second sRGB encode, matching the canvas path's byte values. The
  layer's colour space is left at wgpu's default; whether that looks the
  same as the webview canvas on this P3 display is the open visual check.

Evidence (release build, this MacBook, built-in display, output window
1280×720 points = 2560×1440 surface, render 1920×1080):

| Scene | Presented | Scene frames | Lock wait | Render (CPU) |
| ----- | --------- | ------------ | --------- | ------------ |
| `demo-kaleido` | 119.6 fps | all | 0.7 ms | 0.3 ms |
| `gm-dyson-prismatic-lotus` | 44–48 fps | all | 8.8–9.4 ms | 0.4 ms |

Correction (2026-11-29): the lotus figure is mainly GPU load, and the
earlier "lock contention" reading was wrong as the main cause. The
ignored `scene_gpu_cost` test (render to texture, wait for idle, release)
gives lotus 9.98 ms of GPU time per frame at 1920×1080, 5.13 ms at
1280×720 and 2.6 ms at 960×540; kaleido 1.3 ms at every size. At 1080p
lotus misses a 120 Hz budget (8.3 ms) on its own. Lock contention is
also present (see the 1c table): the preview holds the engine lock
through a blocking readback that queues behind the output's GPU work.
The "under 0.5 ms" figure was CPU encode time only. Headless tests cover
format choice, letterbox geometry, the scaled Meta pass into a BGRA
target against the CPU oracle, and solid clears.

On screen (AO, this MacBook, 2026-11-29): the first build showed an all
black window, because the webview is drawn above wgpu-hal's Metal
sublayer. Native mode now hides the output webview once the surface is
running (and falls back to the canvas page if the surface cannot start).
With it hidden the AO confirmed: the picture shows, colours match the
preview, and fullscreen works from the new top-bar toggle next to OUTPUT
and from Ctrl-Cmd-F (View → Enter Full Screen) on the focused output.
The output window's own F / Esc / double-click go with the webview.

Cursor: Tauri's `set_cursor_visible` has no effect here, because wry
replaces the window's content view, so tao's cursor rects are on a view
that is no longer in the window. `app/shell/src/output_cursor.rs` instead
polls (100 ms) whether the output is fullscreen with the pointer on it
and calls `NSCursor` hide / unhide through the safe `objc2-app-kit`
bindings (public API, no `unsafe` in the workspace). Fullscreen only:
windowed, tao reports equal outer and inner rects with the title bar
inside them (logged: frame top 78 px, pointer resting on the title bar
at 105 px read as inside) and Tauri has no title-bar height. AO-verified:
visible windowed, hidden fullscreen, back after leaving fullscreen.

Not verified: placement / fullscreen on a second display; Linux and Windows
(compile untested); the Mix program feed (not shown in native mode until
milestone 4).

### 1c progress: frame pacing (software timings, not glass-to-glass)

`app/shell/src/frame_stats.rs`; the native loop always logs, the
webview preview with `CHROMA_FRAME_STATS=1`. Release, this MacBook, final
binary (output webview hidden), 5 s windows, native output 2560×1440
surface / 1920×1080 render, preview 480×270 in the main window:

| Scene, consumers | Native fps | Present interval p50 / p99 | Acquire (vsync) wait p50 | Lock wait p50 / p99 | Preview calls/s | Preview call p50 / p99 |
| ---------------- | ---------- | -------------------------- | ------------------------ | ------------------- | --------------- | ---------------------- |
| `demo-kaleido`, both | 119.6 | 8.44 / 9.92 ms | 7.79 ms | 1.24 / 1.43 ms | 60.0 | 4.38 / 5.68 ms |
| lotus, both | 84–86 | — | — | — | 45–46 | 16.6–16.7 / 23–26 ms |
| lotus, output alone ¹ | 90.4 | 8.39 / 16.82 ms | 8.17 ms | 0.00 / 0.00 ms | 0 | — |

¹ A 5 s window in which the main-window preview stopped requesting
frames (not induced deliberately; probably the webview throttling while
covered by the output window, unverified). Present intervals then mix
8.3 ms and 16.7 ms vsyncs: GPU-bound at 1080p. The same scene's preview
call is 2.6 ms headless but 16.6 ms with the output running, which is
its readback waiting behind the output's GPU work while it holds the
engine lock. An earlier run (before this instrumentation, the script
clock fix and the hidden webview) gave 44–48 fps for lotus; nothing here
explains that difference, and it was not re-investigated.

The preview call is inputs + render + Meta pass + blocking readback; the
IPC transfer and the Canvas2D blit in the webview are not in it.

Canvas fallback, checked once with a temporary forced failure of
`native_output::start`: the window switches to the canvas page and
`render_gpu_frame` is called at the output's 1280×720 size.

Levers for GPU-bound scenes, not built: (a) drive the native render size
from `AdaptiveScaleController` (`engine/render/src/gpu_cost.rs`, a
six-step ladder with hysteresis, already used for the preview) using a
GPU-time signal (timestamp queries or submit-to-done); each ladder step is
a new pipeline size, so feedback scenes cold-start on a step; (b) one
shared render per frame feeding both the output and a downscaled preview,
which removes the second render but couples the preview's rate to the
output's.

Fixed on the way: `script.js` `update(dt)` and script envelopes got a
fixed 1/60 s per frame request, so they ran 3× fast with a 60 Hz preview
plus a 120 Hz output; `ScriptHost::tick_at` now takes `dt` from the clock.

Resolved 2026-11-29 (AO: colours match the preview on this display), kept for the record — the swapchain format question: Today the
pipeline writes `Rgba8Unorm` bytes that the webview canvas treats as sRGB
display values. A `*Srgb` swapchain format would encode them a second
time (washed-out output); presenting through a non-sRGB format, or
re-encoding in the meta pass, has to be chosen deliberately and checked
on hardware.

## Milestone 3 slices

Starting point (survey 2026-11-29): one capture source at a time (mic or
system audio, `engine/audio/src/cpal_source.rs`), whose PCM reaches only
the analysis thread (`AudioRuntime`); the `BroadcastMixer` (`engine/audio/src/mixer.rs`)
is fed a constant block of the scalar RMS at 60 Hz and its output is
discarded; REC and replay are video-only; the stream uses ffmpeg's own
`avfoundation` capture on macOS when a device is picked, otherwise silent
`anullsrc`, and its video is constant-rate (`-r fps`) so it drifts
against real-time audio. No resampler is in the tree.

Order: one vertical slice (capture → 48 kHz → mixer → REC file with
audio) with A/V sync proven before stream or replay.

| Slice | Scope | Status |
| ----- | ----- | ------ |
| 3a | Sync harness: a synthetic source (click + white frame at the same instant) through the real ffmpeg pipeline, offset measured with `silencedetect` / `blackdetect`; decides the timestamp design (ffmpeg wall-clock stamping vs app-side pacing with sample-counted audio). Ignored manual tests. | Done — paced design chosen, see below |
| 3b | PCM tap on the consumer side of the capture channel (pre analysis gain / gate), surviving `hot_swap_audio_input` and rate changes; 48 kHz resampler (crate licence + `cargo deny` checked); a clock-driven broadcast audio thread that pads silence on underrun, drops oldest on overrun and counts both, feeding the live source's bus; the fake 60 Hz feed removed in the same change. | Done — see below |
| 3c | REC with audio: mixer output into the recorder's ffmpeg; stderr captured; stop closes the audio sink and waits with a timeout then kills. | Done — see below |
| 3d | Replay with audio: a 15 s PCM ring aligned to the JPEG ring, muxed on save. | Done — see below |
| 3e | Stream: the program mix as an explicit audio choice beside the existing device / silent options (avfoundation kept until the new path is verified); video paced against the same clock. Tested against a local file output, never a live ingest. | Done — see below |

### 3a result

`app/shell/src/commands/av_sync_harness.rs` (ignored tests): MJPEG on
stdin plus raw `f32le` 48 kHz stereo on a localhost TCP socket (std-only
on every platform), a white frame and a 1 kHz burst starting together
once a second for six seconds, onsets found with `blackdetect` /
`silencedetect`. ffmpeg 9.0.2, VideoToolbox, AAC, fragmented MP4:

| Design | Audio − video, six events |
| ------ | ------------------------- |
| Paced: one JPEG + 1600 samples per 1/30 s tick, video `-framerate 30`, audio sample-counted | 0.0 ms on every event, both runs |
| Wall clock: today's recorder video input (`-use_wallclock_as_timestamps 1`, `-fps_mode vfr`), real-time feed | run 1: −33.3 ms constant; run 2: −34.3 → −38.3 ms, then −6.0 ms |

Decision: the paced design. One feeder thread owns both ffmpeg inputs and
ticks at the output frame rate from one clock, writing the latest frame
(sample-and-hold, as `replay_schedule` already does) and exactly one
frame's worth of mixed audio, padding silence on underrun. The IPC
handler only stores the latest JPEG, so it can no longer block on
ffmpeg. Video resolution of the measurement is one frame (33 ms); both
streams start at 0 and AAC priming shows as the same 21.35 ms on both.
What this does not cover: capture-path latency (audio device buffer vs
render → JPEG → IPC), which needs a real-pipeline measurement in 3c.
Resampler pitch and gap checks move to 3b, where the resampler lands.

### 3b result

- `engine/audio/src/pcm_tap.rs` `PcmTap`: fed by `AudioRuntime` after the
  channel-pair choice, before input gain and noise gate; stereo, 48 kHz
  via rubato 4 async sinc (MIT OR Apache-2.0, sinc length 128,
  Blackman-Harris²), bounded ring with counted overflow / underrun /
  trim. Same tap across startup and `hot_swap_audio_input`.
- `app/shell/src/broadcast_audio.rs`: 10 ms clock thread, 480-frame
  blocks into the `BroadcastMixer` on the live source's bus (system audio
  → `master`, other inputs → `mic`), output into a 1 s program ring for
  3c. Backlog over 50 ms trimmed to 20 ms. The scheduler's RMS feed is
  gone. `CHROMA_AUDIO_STATS=1` logs counters and meters every 5 s.
- Evidence: tap tests (pass-through, mono, NaN, 44.1 → 48 kHz pitch
  within 0.5 Hz and duration, overflow, underrun, trim, rate change);
  runtime hands the tap pre-gain audio; routing and mute tests. Live,
  MacBook mic at 44.1 kHz, about 155 s release run: 100 blocks/s, meters
  −29 to −46 dBFS peak (room), 13–30 ms buffered, no trims, underruns
  only during start-up; a 45 s run's frame counts reconcile exactly
  (input 1 984 512 vs 1 984 059 expected at 44.1 kHz, within log-timing
  jitter; ring in − buffered = blocks × 480 − underrun).
- Not verified: system-audio tap source (needs the signed app and the
  AO's consent), device-clock drift over long runs (no steering yet),
  Windows / Linux. Resolving rubato also moved the vendored cpal's
  `windows` dependency from 0.61.3 to 0.62.2 (inside cpal's declared
  `>=0.59, <=0.62`); no Windows toolchain here. CI runs only on pull
  requests and `main`, so that combination has not been compiled yet; it
  will be when this branch gets a pull request.

### 3c result

- `app/shell/src/paced_encoder.rs` `PacedEncoder`: one clock for both
  ffmpeg inputs. Video: latest JPEG every 1/30 s on stdin
  (sample-and-hold, `-framerate 30`). Audio: one 480-frame block of the
  program mix every 10 ms as `f32le` 48 kHz stereo, sample-counted, from
  its own `BroadcastAudio` sink, written by a separate thread behind a
  10 s queue. Jitter cushion: silence until the sink holds two blocks;
  no trimming while catching up after a stall. ffmpeg gets
  `-probesize 1M` and deep `-thread_queue_size`s. stderr tail kept;
  `finish` closes both inputs, waits up to 10 s, kills, then joins.
- Audio transport: Unix-domain socket in a fresh mode-0700 directory,
  removed with the listener on the first connection (security review
  finding: the first TCP version sent the mix to whoever connected
  first). Windows keeps loopback TCP, closed after one connection;
  residual risk documented in the module.
- Recorder: the IPC handler only swaps the latest frame in; output is
  H.264 + AAC 192k in fragmented MP4.
- Evidence (ignored harnesses, real ffmpeg): continuous tone through the
  broadcast clock and encoder, no gaps and no underruns; flash + burst
  within one frame, measured −23.3 and −13.3 ms in two runs (audio early;
  audio trails its source by the ~10 ms cushion, video by the 0–33 ms
  tick phase; capture-side video latency is not in the harness). Real
  app, MacBook mic, 20 s (`CHROMA_SMOKE_RECORD_SECS`): 600 frames, no
  underruns or trims, no gaps beyond the start and the stream end,
  frames checked by eye.
- Found on the way: with ffmpeg's default 5 MB probe the audio input
  opened only after about 50 real frames and the burst that followed
  left a 100 ms hole; and one thread writing both inputs deadlocked once
  the socket buffer was small. Both fixed above.
- Not verified: system-audio source (signed app + consent), long runs
  (device-clock drift is not steered), Windows / Linux, real-pipeline
  A/V offset including render → JPEG → IPC latency (the mixer's per-bus
  sync offset can compensate but is not exposed in the UI yet).

### 3d result

- `BroadcastAudio` keeps the last 16 s of mixed blocks, each stamped with
  its scheduled end time on the broadcast clock (so blocks mixed back to
  back after a stall keep their own times); `replay_window(from, frames)`
  places every block by its time and leaves anything uncovered silent.
- Save Replay: frame *k* of the 30 fps resample shows at *k* / 30 s from
  the first frame's arrival, so the matching audio is exactly
  `frames × 1600` samples from that instant. It is written to a temporary
  raw file (removed afterwards) and muxed with the video as AAC; ffmpeg's
  stderr is now reported on failure.
- Evidence: unit test of block placement and partial blocks; ignored
  harness through the real save path and ffmpeg with flash + burst on
  one synthetic clock: −7.0 ms on all six events, exactly the
  frame-arrival phase built into the harness (frames arrive 7 ms into
  each period). Real app (`CHROMA_SMOKE_REPLAY_AFTER_SECS`), MacBook mic:
  15.02 s H.264 + AAC, durations equal to 0.02 ms, room audio at
  −46.8 dBFS RMS, no gaps beyond AAC priming, frames checked by eye.

### 3e result

- The stream's Audio Source list gains **Program Mix** (`program-mix`,
  every platform, never the default). With it the stream runs through
  `PacedEncoder`: stream-fps sample-and-hold video plus the mixer output,
  shared H.264 settings (`video_codec_args`), AAC 160k at 44.1 kHz, FLV.
  The encoder starts on the first frame; errors and stderr go through the
  stream-key redaction; health polling covers it; stop finishes it within
  2 s. Silent and device options are unchanged (the device path still
  uses `-r fps` video and `aresample=async=1`).
- Dropping a `PacedEncoder` now kills its ffmpeg; sinks whose consumer
  has gone are pruned by the broadcast thread.
- Evidence: argument and detection unit tests (existing stream argument
  tests unchanged after the codec refactor); Mix dropdown test; ignored
  harness writing the exact stream arguments to a local FLV: H.264
  640×360 + AAC 44.1 kHz, no gaps.
- Control flow (ignored test, in-process, nothing published): start with
  `program-mix` against a closed loopback RTMP port, push a frame, ffmpeg
  fails to connect and exits, health polling surfaces ffmpeg's own error
  ("Connection refused") with the stream key absent, stop returns in well
  under its limit. The stderr tail now trims at a line boundary so a cut
  can never keep a key fragment (unit test fails on the old trim with
  `e_SECRETKEY`).
- Mix faders now load the backend mixer's bus state on mount; before,
  they showed seed values (0.86 / 0.72) while the mixer ran at 0 dB until
  a fader moved.
- Not verified: a real RTMP ingest (deliberately not attempted), the
  program-mix choice driven from the UI, the real-app A/V offset
  (render → JPEG → IPC latency on video, uncompensated; harness puts audio
  13–23 ms early before that), Linux / Windows builds (CI runs only on
  pull requests and `main`, so this branch has not been compiled for
  them; platform-gated items were fixed by inspection).

### After milestone 3 (2026-11-29)

- **Clock drift:** the capture tap is now steerable
  (`PcmTap::new_steerable`, always resampled) and a proportional
  `DriftController` in `BroadcastAudio` keeps its fill near 20 ms
  (±2000 ppm). Simulated ±500 ppm device clocks: no trims or underruns
  after 60 s when steered, both hit limits unsteered. Live mic, 195 s: no
  trims, correction within about 46 ppm.
- **Real A/V offset, measured:** clicks through the speakers into the
  mic, recording a scene that turns white on the audio peak, 30 fps
  frames. 15 of 16 flashes land on the frame about 5 ms before the
  recorded click (8) or about 28 ms after (7): the picture reacts about
  11 ms after the sound end to end, on a light scene. Default delay stays
  0. Found on the way: frame producers learned about recording only from
  the REC button, so recordings started elsewhere ran at 10 fps; the top
  bar now polls the recorder and announces changes.
- **A/V delay control:** `set_broadcast_audio_delay` (0–500 ms on all
  buses), shown in the Mix audio panel.

## Milestone 4 slices

Starting point (survey 2026-11-29):

- **Mix program:** Canvas2D in the webview, scraping on-screen DOM
  elements. Most layer sources exist only there: `getUserMedia` webcam
  and screen, blob-URL video, YouTube `<video>`, procedural Canvas2D
  "shader" layers (not the `.chroma` GLSL scenes), and text. Program
  frames leave as a `BroadcastChannel` bitmap to the output window and as
  JPEGs to the recorder and stream. The engine `compositor.rs`
  (`LayerStack`, 10 blend / key modes, CPU byte layers, readback) is
  filled by `set_mix_layer_stack` but never rendered and never called
  from the UI.
- **Scene switches:** all hard cuts. `TransitionOrchestrator` is a
  data-only state machine whose only caller cues, primes and hard-cuts in
  `set_scene`. `composition::compose_transition_frame_gpu` is a working
  one-shot GPU crossfade with readback, unused. `GpuPreviewEngine` holds
  one scene (one state, caches keyed by size, one script host).
  Playlist cue `transition` / `crossfade` fields and DJ Autopilot's
  `crossfadeMs` never reach Rust; OSC `SceneLoad` updates `loaded_scene`
  but not the renderer.
- **Syphon:** bindings, traits and commands exist; publish is a stub,
  `publishFrameTexture` is not declared, no IOSurface extraction exists,
  and `Syphon.framework` is not built on this Mac (ADR-021 keeps the
  binary out of the repo; the crate is allowed `unsafe` for FFI).
- **Spout / NDI:** no code. ADR-011's Spout plan assumes DX12, which the
  render crate disables; NDI has no licence decision.

| Slice | Scope | Status |
| ----- | ----- | ------ |
| 4a | GPU scene crossfade: keep the outgoing scene's pipelines through a transition, render both, mix with a cached crossfade pass; shared by the preview and the native output. Transition length from the caller (`load_scene` gains a fade duration; the UI's choice wired through). | Done — see below |
| 4b | Mix program on the native output: the composited program frame reaches the native surface (unblocks 1c, retiring the canvas output path). | Done — see below |
| 4c | Native compositor for Rust-sourced layers (scenes, media) built on `compositor.rs`, cached and texture-based. | Open |
| 4d | Syphon publish on macOS (framework build, IOSurface-backed output texture, `publishFrameTexture`). | Open |
| 4e | Spout / NDI. | Deferred: Spout with the Windows PC test (and a DX11 / DX12 decision); NDI needs a licence review. |

### 4a result

- `engine/render/src/crossfade.rs` `CrossfadePass`: cached WGSL blend of
  two same-size frames into its own `Rgba8Unorm` texture; within one
  8-bit step of `crossfade_cpu`, exact endpoints.
- `app/shell/src/render.rs`: per-scene state is a `SceneSlot`;
  `set_scene_with_fade` keeps the live slot as the outgoing one with its
  last controls frozen, starts the fade at the incoming scene's first
  good frame, takes progress from the callers' clock (preview and native
  output agree), blends both until the end, then drops the outgoing slot.
  A mid-fade cue finishes the running fade (never three scenes). A scene
  that cannot be read is refused and one that fails to compile aborts
  the switch, keeping the live picture (ADR-007); priming past 500 ms
  cuts. `set_scene`, inline shaders and the thumbnail engine still cut.
- Wiring: `load_scene` takes `fade_ms` (≤ 30 s); playlist cues with
  transition `fade` use their crossfade text. OSC scene loads now reach
  the renderer at all (they only updated the record before).
- Evidence: engine tests (exact outgoing at the start, the midpoint at
  half time for two consumers at different sizes, exact incoming at the
  end with the slot dropped, frozen outgoing controls, mid-fade cue,
  broken incoming, zero fade = cut); load and store tests; a six-frame
  demo-kaleido → lotus dump checked by eye (clean dissolve, outgoing
  still animating).
- Found on the way, fixed separately: on Metal, naga 26 writes uniform
  `float[N]` with a 4-byte stride although its IR says 16, so every
  scene read its controls and most FFT bands from the wrong offsets.
  `FloatArrayLayout` packs tightly on Metal; a GPU readback test pins it.
- Cost: both scenes render during a fade, so a lotus-class scene
  (about 10 ms of GPU per 1080p frame) roughly halves its frame rate for
  the fade's length.
- Not verified: a fade in the running app (the playlist path), the
  native output during a fade, Vulkan.

### 4b result

- While the output is open and native (`output_window_status.native`),
  Mix composites at 30 fps and sends the same JPEG it makes for the
  recorder to `push_program_frame`. `app/shell/src/program_feed.rs` keeps
  the newest frame; the native loop decodes it (zune-jpeg 0.4) only when
  new and draws it through `SurfacePresenter::draw_rgba`. Blackout and
  strobe still win; Meta controls are not applied (as on the canvas
  mirror).
- When frames stop while Mix is open (one screen, Mix fullscreen and out
  of sight, macOS pauses it), the output falls back to the scene after
  1.5 s by default; Settings → Graphics "When Mix pauses"
  (`graphics.native_output_hold_mix`) holds the last frame instead.
  Closing Mix clears the feed, so the output always returns to the scene.
- Evidence: decode and freshness tests; the fallback / hold decision
  test; AO-verified in the app (output switches to the Mix program in
  Mix and back to the scene in Perform); the native log counts frames
  shown from Mix (601 of 601 in steady windows).
- Limits: the program is still composited in the webview, so it pauses
  with it (4c would composite in Rust); JPEG at quality 0.82; Mix at
  1280×720.
- 1c (native output as the default, retiring the canvas path) is no
  longer blocked by the Mix feed; it still needs the AO's go-ahead and a
  Windows check.

### 4c design (2026-11-29, before building)

Why 4c: Mix composites in the webview, and macOS stops the webview when
its window is minimised or covered. Measured with the `CHROMA_SMOKE_VIEW`
/ `CHROMA_SMOKE_MINIMISE_MAIN_AFTER_SECS` smoke aid and the native log's
"from N new" count: about 20 new Mix frames a second while visible, 0
within 1 s of minimising. Tauri's `backgroundThrottling: "disabled"`
(WKWebView `inactiveSchedulingPolicy`, macOS 14+) does not help when the
window is minimised: with it on and a timer-driven loop, timers fall to
about 1 Hz and every layer's content freezes (0 changed frames). Only
minimising was tested; a covered or fullscreen-occluded window with the
setting on was not. In that run the visible phase also fell to 9 new
frames in 5 s, unexplained (most likely something covered the window on
the live desktop), so the 4c acceptance test needs a deterministic
covered state. Conclusion: the program has to be composited outside the
webview.

Decisions:

- **Every layer composites in Rust, so z-order holds.** Each layer becomes
  a texture in one Rust program compositor, whatever its source; layers
  are never split across two compositors.
- **Sources.** Rust-rendered (keep moving while the webview sleeps):
  shader layers whose scene is a library `.chroma` scene (4 of the 9 Mix
  shader choices today; the other 5 are procedural webview stand-ins),
  still images, text (rasterised by the webview once per change, with
  alpha). Webview-sourced, sent per layer (opaque JPEG, keys applied in
  Rust): webcam, screen, local video, YouTube, the procedural stand-ins.
  These hold their last frame while the webview sleeps instead of the
  whole program freezing. Later: native video decode (ffmpeg rawvideo)
  for local video and YouTube streams, native camera / screen capture.
- **All three consumers.** One program texture per tick: the native
  output draws it directly (no JPEG); the recorder and stream take its
  readback; the Mix program monitor shows it through a GPU frame
  consumer. The webview JPEG program path stays only as the fallback
  when the Rust compositor is unavailable.
- **Capacity.** The program renders at 1280x720 (as today) once per
  tick; scene layers render at that size (about 0.44 of the 1080p cost);
  at most 4 scene layers, and the per-layer GPU cost is logged.
- **GPU rewrite.** `compositor.rs` `render_layer_stack` rebuilds its
  pipelines and uploads CPU bytes on every call and reads back. 4c adds a
  cached, texture-in / texture-out compositor. Its parity target is the
  Canvas2D path that ships, not `render_layer_stack` (never rendered in
  the app): golden frames captured from `compositeStageToCanvas`. Check
  first: blending in encoded sRGB (a `Unorm` target), rotation direction
  and offset units, crop clipped in program space before the transform,
  luma key drawn as `lighten`.
- **Before 4c-2, measure:** what limits Mix to about 20 fps today (so
  per-layer frames have a budget); chroma-key edges after JPEG 4:2:0
  (key in the webview and send alpha, or send raw RGBA); and write down
  which thread renders the program, how the texture reaches the native
  loop, and that Mix scene layers get slots apart from the active scene.
- **"When Mix pauses" under 4c:** the program keeps going with stale
  webview layers held; the setting needs a per-layer meaning (decide in
  4c-2).

Reference per feature: geometry, crop, mirror, opacity, the audio link's
opacity / scale, keys and the blend modes follow Mix's Canvas2D program
frame (`drawProgramLayer`); the colour grade follows the Mix stage's CSS
filter, because WKWebView's Canvas2D has no `ctx.filter` (see 4c-1), so
the grade (and blur, bloom, audio-link hue / glow / blur) never reached
the program frame. Drawing the grade in the native program is therefore
a visible change to output, not parity with today's output. Not in the
first slices: stylize blur / bloom / vignette / aberration / scanlines,
audio-link glow / blur / RGB split, the quad mirror, text. Listed as gaps
until done; not claimed as a match.

### 4c prior art (2026-11-29 survey; design ideas only, no code copied)

- **OBS Studio** (GPL-2.0; read for ideas only): one native graphics
  thread (`obs_graphics_thread` in `libobs/obs-video.c`) ticks sources,
  composites the program and feeds outputs on an absolute-deadline
  clock; the preview window only redraws the finished program texture,
  so hiding the UI cannot stop output. Sources write GPU textures: camera
  (AVFoundation) and screen (ScreenCaptureKit) rebind an IOSurface each
  tick, media decodes with FFmpeg (VideoToolbox, then a CPU copy), text
  rasterises with FreeType. Async sources hold their last frame when
  nothing new arrives and go blank only on an explicit stop. Web content
  is CEF off-screen rendering, which has no OS window to throttle.
  Compositing is in linear light by default (blend modes Normal,
  Additive, Subtract, Screen, Multiply, Lighten, Darken).
- **VJ apps** (Resolume, VDMX, TouchDesigner, MadMapper, Millumin,
  Synesthesia): a GPU render engine at a fixed composition size and rate,
  separate from the UI. HAP / DXV (GPU-decoded BC textures) recommended
  for many layers and instant triggering; H.264 is CPU-heavy to decode
  and seek. Live inputs are the newest frame each tick (60–120 ms capture
  latency documented by Resolume). 8 / 16-bit compositing options are
  common, with the 16-bit cost stated. Resolume ships no web source;
  TouchDesigner and vMix render web pages in separate CEF processes. No
  vendor documents stall behaviour or output while the UI is hidden; old
  Resolume forum threads report background stalls on macOS (App Nap).
- **Rust building blocks** (licences checked on crates.io): webcam via
  `nokhwa` 0.10 (already in `integrations/camera-adapter`; CPU frames, no
  unsafe in our code); screen via `screencapturekit` 12 (MIT / Apache,
  IOSurface frames); video files via the ffmpeg subprocess to a rawvideo
  pipe (`-hwaccel videotoolbox`; ffmpeg also decodes HAP), with
  `ffmpeg-next` rejected (WTFPL, links libav in-process); text via
  `cosmic-text` (glyphon needs wgpu 28+, we pin 26). Zero-copy IOSurface
  import (`create_texture_from_hal`, `texture_from_raw`) is `unsafe` in
  our code, so it belongs in a crate with a module-level exemption like
  the Syphon adapter, under its own ADR. A hidden WKWebView cannot be
  kept rendering by supported means (tauri-apps/tauri issue 5250 is
  still open; the private occlusion switch is not App-Store-safe).

What changes in the design:

- **Everything Mix shows gets a native source,** so 4c can end the pause
  for every layer kind, not just scenes: webcam (nokhwa), screen
  (ScreenCaptureKit), video files and YouTube streams (ffmpeg rawvideo),
  images, text (cosmic-text). The five procedural shader stand-ins are
  replaced by original `.chroma` library scenes. Webview-sourced layer
  frames remain only as a bridge while a kind's native source is missing.
- **One program thread with its own clock** (absolute deadlines, missed
  ticks counted), ticking sources, compositing, and handing the texture
  to the native output, recorder, stream and the Mix monitor. The app
  takes a macOS activity assertion while output is live so App Nap does
  not slow it (to check: whether objc2-foundation's `beginActivity` is
  safe to call).
- **Each source is a latest-frame mailbox.** The compositor samples the
  newest frame per tick; a stalled source holds its last frame and
  reports a status; a stopped one goes transparent. "When Mix pauses"
  then only matters while a webview bridge layer is in use.
- **Colour:** 4c-1 matches today's Canvas2D blending (sRGB-encoded,
  8-bit) so nothing shifts; a linear 16-bit float option comes later.
  The grade is new in the program output (see the reference note above).
- **HAP** is the recommended codec for many video layers (ffmpeg decodes
  it now; a GPU BC upload path is a later optimisation).

| Slice | Scope | Status |
| ----- | ----- | ------ |
| 4c-1 | Engine: cached GPU program compositor (texture layers, transform, crop, mirror, opacity, blends / keys, colour grade), tested against golden Canvas2D frames. | Done — see below |
| 4c-2 | Shell: program thread and clock; Mix sends its layer spec; library scene layers render in Rust; other kinds bridge as webview layer frames; the native output draws the program texture. | Done — see below |
| 4c-3 | Recorder and stream take the Rust program; the Mix program monitor shows it. | Done — see below |
| 4c-4 | Native media: video files and YouTube via ffmpeg rawvideo, images, text (cosmic-text). | Done — see below |
| 4c-5 | Native live inputs: webcam (nokhwa), screen (macOS avfoundation capture with webview fallback); original scenes replace the five procedural stand-ins. | Done — see below |
| later | Zero-copy IOSurface import (exemption crate and ADR), HAP GPU upload, linear 16-bit compositing, stylize filters. | Open |

### 4c-1 result

- `engine/render/src/program_compositor.rs` `ProgramCompositor`: one
  cached WGSL pass per layer over two `Rgba8Unorm` targets (8-bit after
  each layer, as a canvas stores it), at most 16 layers. Sources are any
  float-sampleable texture, read with `textureLoad` (scene outputs may be
  unfilterable `Rgba32Float`): keyed per source texel, premultiplied,
  bilinear, box-filtered over the pixel footprint when minified. Edges
  and the crop are anti-aliased by coverage. `MixLayerSpec::params` maps
  a Mix layer the way `drawProgramLayer` and `buildLayerCssFilter` do
  (gamma through brightness / contrast, keys only with their blend mode,
  luma key drawn as `lighten`, audio-link opacity / scale / hue).
- References: `src/lib/utils/programCanvas.ts` now holds Mix's per-layer
  drawing (refactor, behaviour unchanged).
  `scripts/golden/program-compositor/run.sh` runs it in a WKWebView and
  writes 24 program frames, 5 sources and 13 colour-grade cases (DOM CSS
  filters on flat patches, sampled from a snapshot and converted to
  sRGB) to `engine/render/tests/fixtures/program_compositor/` (macOS
  26.5.2; the capture tool works around the Command Line Tools' duplicate
  SwiftBridging module map).
- Evidence (`engine/render/tests/program_compositor.rs`, tolerances fixed
  before the first run: 99 % of pixels within 3 levels, 99.9 % within 24,
  mean at most 1.0; grade within 3): all 24 frames pass, most with max
  differences of 1–4 and edge-band maxima up to 16; the grade is within
  1 level on all 13 cases; a float source draws within 1 level of its
  8-bit twin. Reversing the rotation, swapping scale / rotate order, or
  swapping overlay / hard-light each fails the test; removing the 8-bit
  filter steps alone does not (1–3 levels, inside the tolerance). Frames
  checked side by side by eye. Layers with zero scale or zero opacity
  draw nothing (a test that failed before the fix). `run.sh` regenerates
  every fixture byte for byte. After the `programCanvas.ts` refactor, Mix
  in the release app still composites (native output 104 new Mix frames
  in 5 s; a 6 s smoke recording has 179 frames showing the Mix layer).
- Findings:
  - WKWebView's Canvas2D has no `ctx.filter` (`present: false` in a bare
    WKWebView on macOS 26.5.2, the same system WebKit the app uses; not
    re-checked inside the app's own webview). So Mix's program frames,
    and with them the native output, recordings and streams, have never
    carried the colour grade, blur, bloom or audio-link hue / glow /
    blur; only the stage preview showed them.
  - WebKit's CSS colour filters run in fixed point: matrix coefficients
    floored to 1/256, brightness / contrast factors rounded to 1/256, the
    colour truncated to 8 bits after each step. The shader reproduces
    this (pure-float spec maths was 4–6 levels off on a 7-step chain).
  - WebKit aliases when it shrinks an image (up to 28 levels from the
    exact area average in the `minify` case). The compositor box-filters
    instead; inside that layer the test compares against the exact area
    average.
- Deliberate differences: keys run at the source's full resolution (Mix
  keys video at most 640 wide); the grade is drawn (see above).
- Not done here: wiring into the shell (4c-2), text, quad mirror, stylize
  filters. Vulkan / DX12 not run (Metal only).
- Pre-4c-2 hardening (`3be71fe`): audited all 26 bundled `.chroma` scenes
  (all write `1.0` to alpha) and added `opaque: bool` to `ProgramLayerParams`
  and `MixLayerSpec` to protect user/imported shaders that leave alpha at `0`;
  enforced non-sRGB source formats (`source.format().is_srgb()` returns
  `RenderError::Compositor`); added `audio_link_hue` to the WKWebView grade
  goldens (14 cases, worst diff 2, tolerance 3) and a keying mutation test;
  added ignored release benchmark `program_compositor_cost_1080p_keyed_and_4k_minified`
  (measured on Metal at `1280x720`: `p50=2.65 ms, p95=3.96 ms`).

### 4c-2 result

- **App Nap (`app/shell/src/app_nap.rs`):** wraps both the native output loop
  and the Mix program loop in Foundation's safe
  `NSProcessInfo::performActivityWithOptions_reason_usingBlock`
  (`UserInitiated | LatencyCritical`) via `objc2-foundation` + `block2`
  (already in `Cargo.lock`, zero `unsafe`, `cargo hakari verify` clean).
- **Shell program thread (`app/shell/src/program_thread.rs`):** absolute-deadline
  30 Hz loop (`PROGRAM_TICK = 33.33 ms`, missed ticks coalesced and logged every
  5 s) sharing the `GpuPreviewEngine` `wgpu::Device` / `wgpu::Queue` via
  `MultipassRenderer::share_device()`.
  - Up to 4 independent `SceneSlot`s render library `.chroma` scene layers
    directly on the GPU (`opaque: true`) without touching `GpuPreviewEngine`'s
    Perform scene and without pausing when the main window is minimised.
  - Non-scene layers (webcam, screen, YouTube, local media, text, procedural
    stand-ins) read from per-layer latest-frame mailboxes (`ProgramBridgeMailboxes`,
    accepting opaque JPEG decoded on seq change via `zune-jpeg` or `"RGBA"`-prefixed
    straight-alpha RGBA8).
  - Stale bridge policy (`> 1.5 s`): holds last frame when
    `graphics.native_output_hold_mix` is on, or drops to transparent when off,
    while Rust scene layers continue uninterrupted.
  - Finished frames copy on the GPU (`copy_texture_to_texture`) into a
    double-buffered `Arc<wgpu::Texture>` pair published via
    `AppState::program_output` for zero-copy `SurfacePresenter::draw_scene`
    presentation in `app/shell/src/native_output.rs` (Blackout/Strobe still win;
    4b JPEG path remains as fallback if the program thread is inactive).
- **IPC & Mix UI (`app/shell/src/commands/mix.rs`, `src/lib/ipc/mix.ts`,
  `src/lib/views/Mix.svelte`):** added `set_mix_program_spec`,
  `push_mix_layer_frame` (raw binary body + `x-layer-id` header), and
  `clear_mix_program`. `Mix.svelte` syncs the active layer stack when
  `nativeOutputLive` is true, pushes bridge frames only for non-native layers,
  skips redundant 4b full-program JPEGs while 4c-2 is active, and clears the
  program on unmount or when native output closes.
- **Verified locally (Metal):** `cargo test -p chromaticity-app --lib` (248
  passed, including `app_nap::tests` and 4 `program_thread::tests` covering
  bridge fresh/stale-hold/stale-drop, bundled `gm-kerr-hologram-orrery.chroma`
  rendering, and the 4-scene-layer cap), `cargo test -p chromaticity-render`,
  `cargo clippy --workspace --all-targets -- -D warnings`, `evidence-tag-lint`,
  `syn-prefix-lint`, `cargo hakari verify`, and the full frontend suite.
- **Unverified:** end-to-end minimised-window soak test in the packaged desktop
  app on macOS; Vulkan / DX12 paths.

### 4c-3 result

- **On-demand single GPU readback + JPEG fan-out (`app/shell/src/program_thread.rs`):**
  - Added reusable `MAP_READ` staging buffer on `ProgramWorker` and pure-Rust
    `jpeg-encoder = "0.6"` (`MIT OR Apache-2.0`, zero transitive deps,
    `ColorType::Rgba` direct encode at quality 82).
  - Each 30 Hz tick checks whether any CPU consumer is active (`recording_active`,
    `streaming_active`, `monitor_active` within a 1 s poll window, or 10 fps
    `replay_due`). When active, one readback + one JPEG encode fans out in-process
    to `commands::recorder::push_recorder_jpeg_frame_impl` (feeding both the
    paced MP4 recorder and the 15 s rolling replay ring),
    `commands::stream::push_stream_frame_impl` (feeding `TwitchStreamProcess`
    directly at 30 fps even when the main window is minimised), and
    `AppState::program_jpeg` (`ProgramJpegOutput`).
  - Zero GPU→CPU readback occurs when only native stage output is open and no
    replay/recording/stream/monitor tick is due.
- **Mix program monitor (`app/shell/src/commands/mix.rs`, `src/lib/ipc/mix.ts`,
  `src/lib/views/Mix.svelte`):**
  - Added raw-binary `get_mix_program_frame(since_seq)` IPC returning a 16-byte
    LE header `[seq u64][width u32][height u32]` + JPEG bytes (or empty when
    unchanged).
  - `Mix.svelte` activates the shell GPU program thread whenever any of
    `nativeOutputLive`, `localRecordingActive`, `liveBroadcastStore.isLive`, or
    `isStudioMode` is true; skips redundant webview JPEG pushes to recorder,
    stream, and native output while active; and renders the Rust GPU program
    onto `[data-testid="mix-program-gpu-canvas"]` inside Studio Mode's Program
    monitor.
- **Verified locally (Metal):** `cargo test -p chromaticity-app --lib` (includes
  `worker_encodes_valid_jpeg_and_program_jpeg_output_tracks_monitor_polls`
  verifying GPU readback → JPEG encode → `zune-jpeg` decode pixel parity and
  monitor poll-window tracking), `cargo clippy --workspace --all-targets -- -D warnings`,
  `evidence-tag-lint`, `syn-prefix-lint`, `cargo hakari verify`, and the full
  frontend suite.
- **Unverified:** live end-to-end minimised-window recording/Twitch stream soak
  in the packaged macOS desktop app; Vulkan / DX12 paths.

### 4c-4 result

- **License hygiene:** replaced `jpeg-encoder` (`(MIT OR Apache-2.0) AND IJG`,
  rejected by `cargo deny check licenses`) with `image::codecs::jpeg::JpegEncoder`
  from `image 0.25` (`MIT OR Apache-2.0`, already in `Cargo.lock`).
  `cargo deny check licenses` now passes (`licenses ok`) with `image` and
  `cosmic-text 0.14`.
- **Native Rust media module (`app/shell/src/native_media.rs`):**
  - **Text (`TextRenderer` via `cosmic-text`):** lazily initializes `FontSystem`
    and `SwashCache`, rasterizes centered bold sans-serif text with a drop shadow
    in the requested RGB color onto straight-alpha RGBA8, and re-rasterizes only
    when content or color changes.
  - **Static images (`decode_image_file` via `image`):** decodes PNG, JPEG,
    WebP, and GIF once on load into straight-alpha RGBA8 (downscaling above
    `1920x1080`).
  - **Local video & YouTube (`FfmpegVideoDecoder`):** spawns `ffmpeg` with
    `format=rgba,scale=1280:720:force_original_aspect_ratio=decrease,pad=1280:720:(ow-iw)/2:(oh-ih)/2:color=black@0,fps=30`
    (`-stream_loop -1` for local files; `-reconnect` + strict `https://` /
    `http://127.0.0.1:` allowlist for YouTube streams) reading exact RGBA8 frames
    on a background thread into a latest-frame mailbox and killing/reaping `ffmpeg`
    on drop.
- **Program thread & Mix wiring (`app/shell/src/program_thread.rs`,
  `app/shell/src/commands/mix.rs`, `src/lib/ipc/mix.ts`, `src/lib/views/Mix.svelte`):**
  - Extended `MixProgramLayerDto` / `ProgramLayerInput` with `text_content`,
    `text_color`, `media_path`, and `media_url`.
  - Added raw-binary `stage_mix_media_file` IPC so files chosen in `<input type="file">`
    stage to a local path for native Rust `image` / `ffmpeg` decoding without
    changing the UI.
  - `set_mix_program_spec` returns all natively handled layer IDs (`.chroma`
    scenes, text, images, and ffmpeg video/YouTube when `ffmpeg` is available),
    so `Mix.svelte` skips webview bridge pushes for all of them.
- **Verified locally (Metal):** `cargo test -p chromaticity-app --lib` (including
  4 new `native_media::tests`: `cosmic-text` pixel rendering, RGBA PNG alpha
  decoding, stream URL allowlist validation, and live `ffmpeg` MP4-to-RGBA
  decoding), `cargo deny check licenses`, `cargo hakari verify`, `clippy -D warnings`,
  `evidence-tag-lint`, `syn-prefix-lint`, and the full frontend suite.
- **Unverified:** live end-to-end YouTube stream playback in the packaged macOS
  desktop app; Vulkan / DX12 paths.

### 4c-5 result

- **Original `.chroma` scenes replacing all five procedural stand-ins
  (`resources/scenes/library/`):** authored five new audio-reactive GLSL 4.50
  `.chroma` packages — `holo-dichroic-monolith.chroma`,
  `psy-alien-ferrofluid-crown.chroma`, `showdown-black-hole.chroma`,
  `gm-cyber-filament-loom.chroma`, and `gm-voronoi-crystal-bloom.chroma` — so
  every entry in `MIX_SHADER_SCENES` resolves to a real GPU shader in Rust.
  Updated `all_31_bundled_scenes_compile_and_render_on_gpu` to verify all 31
  bundled `.chroma` scenes compile and render on Metal.
- **Native webcam capture (`app/shell/src/native_media.rs`, `nokhwa`):** added
  `NativeWebcamCapture` using `nokhwa = "0.10"` (`input-native`, `Apache-2.0`,
  already in `Cargo.lock`) on a dedicated capture thread publishing decoded
  RGBA8 frames into a latest-frame mailbox, wired as
  `NativeMediaSource::Webcam` in `ProgramWorker` with graceful fallback to the
  webview bridge mailbox if OS camera permission is denied or no camera is
  attached.
- **Native screen capture (`app/shell/src/native_media.rs`,
  `VideoSource::Screen`):** added macOS `ffmpeg` `avfoundation` display capture
  (`Capture screen N:none` → aspect-preserved transparent-letterboxed `1280x720`
  RGBA8 rawvideo at 30 fps) with graceful fallback to the webview bridge mailbox
  when TCC screen-recording permission is not granted or on non-macOS hosts.
  (Direct ScreenCaptureKit IOSurface import remains in the `later` slice per the
  exemption-crate / ADR policy.)
- **Verified locally (Metal):** `all_31_bundled_scenes_compile_and_render_on_gpu`
  (31/31 bundled scenes pass on Metal), `cargo test -p chromaticity-app --lib`,
  `cargo test -p chromaticity-render`, `cargo clippy --workspace --all-targets -- -D warnings`,
  `evidence-tag-lint`, `syn-prefix-lint`, `cargo hakari verify`,
  `cargo deny check licenses` (`licenses ok`), and the full frontend suite.
- **Unverified:** physical webcam hardware capture and macOS TCC screen-capture
  permission flow inside a packaged `.app` bundle; Vulkan / DX12 paths.

### Post-5a Wave 5 audit & state-machine hardening (`510e56b`, `4fd7397`, `a6ade59`)

- Replaced view-local async flags in `Mix.svelte` and `Author.svelte` with
  explicit registered Svelte 5 state machines (`mixProgramStore`,
  `stageOutputStatusStore`, `authorWorkspaceStore` — 31 frontend state machines
  total) and added a live `GPU NATIVE / GPU SYNC / WEBVIEW FALLBACK / STANDBY`
  badge to Mix Studio Mode's Program monitor.
- Widened `AppState::inspect_state_machines_snapshot()` to 26 deterministic
  fields covering every shell subsystem (`native_output`, `mix_program_*`,
  `adaptive_scale_*`, `scene_media`, `broadcast_mixer_hz`, `clock_sync_source`,
  `dmx_non_zero_channels`, `cue_runner`, `data_ingest_sources`,
  `observability_events`) and backed `list_camera_devices` with `nokhwa::query`
  plus safe adapter fallback.
- Wired live Visualizer Window buttons and redacted JSON Support Bundle export
  in `Settings.svelte`, wired preview `paused` + PNG screenshot capture in
  `Author.svelte`, moved Mix staged local media paths to a per-layer map with
  `webcamIndex`, and honestly badged planned Spout/NDI and playlist automation
  controls.

### Milestone 5b — Live-Show & Broadcast Parity (`f52d353`, `5cd0b52`, Studio Mode T-bar)

- **Scene-scoped disk presets (`f52d353`):** Upgraded `presets.json` in
  `app/shell/src/commands/preset.rs` to versioned `PresetStoreV2` with
  per-scene preset banks hydrated automatically on `load_scene` while
  preserving backward-compatible loading of legacy v1 global presets.
- **32 shader control channels (`f52d353`):** Lifted the hardcoded 16-control
  ceiling to `MAX_SHADER_CONTROLS = 32` (`chroma_Ctrl0..7`) across `render.rs`,
  `syn_compat.rs`, `commands/render.rs`, and `program_thread.rs`.
- **Live Mix audio meters, dynamics IPC & camera index (`5cd0b52`):** Exposed
  stereo `pan`, `gate_enabled`, and `compressor_enabled` on
  `BroadcastBusStatusDto` / `set_broadcast_bus_config`, wired 10 Hz real
  backend `BroadcastMixer` meters into `Mix.svelte`, and synced selected webcam
  device index to `MixLayer.webcamIndex` for native `nokhwa` capture.
- **Mix Studio Mode GPU dissolve & manual T-bar:** Added `transitionProgress` /
  `blendedProgramLayers` in `videoMixerStore` plus a 600 ms `Fade -> Program`
  button and manual T-bar slider in `Mix.svelte` feeding `ProgramCompositor`.
- **Track 2 (Syphon M4d) readiness note:** Confirmed empirically that this host
  uses `/Library/Developer/CommandLineTools` without full Xcode (`xcodebuild`),
  and `/Library/Frameworks/Syphon.framework` is not installed; building/linking
  `Syphon.framework` requires Xcode or a prebuilt framework at
  `SYPHON_FRAMEWORK_PATH`.

Deferred, recorded here: a separate Media bus (the macOS tap already captures
the app's own webview audio, so it would double). ~~Simultaneous mic + system
capture~~ (shipped via `set_broadcast_mic_device` dual-tap in
`broadcast_audio.rs`) and ~~Mix meters from the backend mixer~~ (shipped via
10 Hz `BroadcastMixer` meters in `Mix.svelte`).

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
- Feedback is verified with a synthetic trail scene; all 31 bundled scenes
  declare `"PASSES": []`. `import_syn_scene_to_chroma` is verified to preserve
  `PERSISTENT: true` and `FLOAT: true` pass flags verbatim in `scene.json`
  (`import_syn_scene_preserves_persistent_multipass_flag`).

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
