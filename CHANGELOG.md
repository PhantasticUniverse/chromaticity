<!--
SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
SPDX-FileCopyrightText: 2026 Chromaticity
-->

# Changelog

All notable changes to Chromaticity are documented here in reverse
chronological order. The format is based on
[Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/);
versioning follows the compatibility-profile matrix in
`docs/architecture/22-compatibility-versioning-policy.md`, not SemVer-as-such.

Release automation (`release-please` per
`docs/governance/43-development-standards.md` §11.1) populates per-release
sections from Conventional Commits on merges to `main`. Manual
edits above `## [Unreleased]` are bot-driven.

## [Unreleased]

Pre-alpha desktop application and Rust engine workspace under active
development. Highlights since initial scaffolding:

### Added
- **Wave 8 broadcast & MIDI hardware pack:** One-click **DJ Talk-Over (`-12 dB` Music Duck)** (`set_broadcast_talkover` in `BroadcastMixer` + Mix toggle), **Recording Pause / Resume** (`pause_recording` / `resume_recording`, frozen `REC` timer & `PAUSED` TopBar badge) and **Multi-Track Audio Stems** (`separate_audio_tracks` streaming Master/Mic WAV sidecars + Settings toggle), **SRT (`srt://`, `-f mpegts`) & single-encode `-f tee` Simulcast** (up to 3 masked secondary destinations with passphrase/streamid redaction), and **MIDI Out LED Feedback** (`list_midi_output_devices`, `send_midi_feedback` via `midir::MidiOutput`, port selector + `Test LED` in `MIDI.svelte`) (**119** registered IPC commands, **38** frontend state machines, **1,472** Vitest tests).
- **Wave 7 parity & operator pack:** QuickJS helpers (`setControl`, range-scaled
  deterministic `randomizeControl`, `BPMCounter`, `Timer`, `Vec2`, `Vec3`),
  `chroma_Spectrum` G-channel 64-sample time-domain waveform, Studio Mode GPU
  `Wipe` (L/R/U/D) & `Slide` (L/R) transitions, global `Shift+R` Replay Buffer +
  `15s/30s/60s` selector (`set_replay_buffer_duration`), user-named presets
  (`rename_preset`, `list_saved_preset_slots`, right-click inline rename in
  Perform, named labels in Playlist), collapsible **Twitch Chat Dock** (zero-OAuth
  IRCv3 + optional session-only OAuth reply, registered `twitchChat` state
  machine), **Live Stream & REC Stats HUD** (`HH:MM:SS` timers + frames/fragments
  strip), **Dev Mode Session Diagnostics Logger** (`Settings → Diagnostics` toggle
  + secret-redacted `.json` export, registered `devSessionLog` state machine),
  Perform `Shift+R` guard, off-Mix `SceneCanvas` Twitch frame forwarding, and
  `DESIGN.md` root symlink (**114** registered IPC commands, **38** frontend state
  machines).
- Rust workspace crates under `engine/` (audio, authoring, core, entitlement,
  library, media, observability, runtime, scene), `integrations/` (MIDI, OSC,
  NDI, Syphon), and `app/` (Tauri 2 `shell`, `ui-bridge`).
- Svelte 5 desktop UI covering Perform, Mix, Library, Author, Playlist,
  Sources, MIDI, OSC, Import, Patch, Settings, Audio Uniforms, License, and
  embedded Help.
- 16-page Diátaxis in-app user documentation corpus (`docs/user/`) built via
  MkDocs Material into `resources/help/`.
- Bundled production scenes (`resources/scenes/`), root `justfile`, and
  unified `docs/{adr,user,architecture,governance,research,archive}/` layout.
- Live scene media (`chroma_Media`): the media selected in Perform's Media
  strip (webcam, display, media file or test card) is uploaded to the GPU and
  sampled by native scenes through `chroma_Media`, `_isMediaActive()`,
  `_textureMedia()` and `_loadMedia()`; imported `.synScene` media helpers now
  read it too. New `examples/media-mirror.chroma` scene. The media-strip
  default changed from webcam to none so opening Perform never prompts for
  camera access.
- Bang and dropdown scene controls work in Perform (trigger button; option
  row sending the declared `VALUES`), untyped controls get their CP-01 kind,
  the audio noise-gate threshold actually gates live audio (Shift+T sets it to
  the current level), Settings lists real output monitors and each input's real
  channel pairs, and the Sources camera list shows the cameras live capture uses.

- Experimental native output (Settings → Graphics → Native output, off by
  default): the stage output window is drawn straight from the GPU, with no
  frame readback or IPC copy, at the display's refresh rate and Retina size.
  The output window has no controls of its own in this mode: a fullscreen
  toggle next to OUTPUT in the top bar (or Ctrl-Cmd-F on the focused output)
  handles fullscreen. The pointer is hidden over the output while it is
  fullscreen.
- Local recordings (REC) carry audio: the program mix from the broadcast
  mixer, recorded with the video on one clock (H.264 + AAC in fragmented
  MP4). The mixer is now fed the live input's real audio, resampled to
  48 kHz, instead of a level value; its meters show real signal.
- Save Replay includes the program audio for the saved replay window (15s / 30s /
  60s presets, configurable 5–120 s), placed against the frames on the same clock.
- Twitch streaming gains a **Program Mix** audio source on every platform:
  the mixer's output, written with the video from one clock. Silent and
  device options are unchanged. Real-app audio/video offset is not yet
  measured (tests: within one frame, audio slightly early).
- Scene controls and FFT bands now reach shaders correctly on macOS: a
  uniform layout mismatch in the Metal shader translation made every scene
  read its controls and most spectrum bands from the wrong place.
- OSC scene loads now change the picture; they used to update only the
  app's record of the loaded scene.
- Recordings started without the REC button (hotkeys, OSC, scripts) now
  record at the full 30 fps; the frame producers used to keep pushing at
  10 fps because only the button told them.
- The Mix view's audio faders start from the broadcast mixer's actual state
  (0 dB by default), so what they show is what recordings and the
  program-mix stream carry.
- Native output now shows the **Mix program** while the Mix view is open,
  and the active scene otherwise. A Settings → Graphics option, **When Mix
  pauses**, chooses whether the output falls back to the scene (default) or
  holds the last Mix frame when Mix stops sending frames.
- Playlist cues set to **fade** crossfade to the next scene on the GPU over
  their crossfade time instead of cutting; if the next scene fails to load
  or compile, the current one stays on screen.
- Long sessions no longer drift: the capture resampler is nudged (tens of
  ppm) so the device's clock and the mixer's never drift into dropped or
  padded audio.
- An **A/V delay** field in the Mix audio panel delays all program audio
  (0–500 ms) to line it up with the picture in recordings and streams.
  Measured on a light scene, the picture reacts about 11 ms after the
  sound, so the default is 0.
- Frame-pacing logs: the native output logs present-interval, vsync-wait,
  lock-wait and inputs-to-present percentiles every 5 s; the webview preview
  does the same with `CHROMA_FRAME_STATS=1`.
- Meta Controls run on the GPU: the colour / mirror post-pass is a WGSL pass
  before the single frame readback instead of a CPU loop after it (13.5 ms →
  under 0.1 ms extra at 1280×720 on the dev Mac). Output matches the previous
  CPU pass within one 8-bit step per channel.
- Native Rust GPU Mix compositor (`ProgramCompositor` + 30 Hz `ProgramWorker`
  with macOS App Nap guard, zero `unsafe`): composites up to 16 layers
  (up to 4 concurrent `.chroma` shaders, `cosmic-text` overlays, `image`
  PNG/JPEG/WebP/GIF, `ffmpeg` local video & YouTube streams, `nokhwa` webcam,
  and macOS `avfoundation` screen capture) directly on the GPU, handing off
  zero-copy textures to native stage output and fanning out a single on-demand
  JPEG readback to REC, 15 s rolling replay, Twitch RTMP stream, and Studio
  Mode's Program monitor even when the main window is minimised.
- GPU Quad Mirror & Stylize FX (`vignette`, `chromatic_aberration`,
  `scanlines`, and audio-linked RGB split) in `ProgramCompositor`, plus
  `localStorage`-persisted Mix Scene Collections with JSON import/export.
- 31 Metal-verified bundled `.chroma` scenes (replacing all 5 Mix procedural
  stand-ins with original audio-reactive shaders) and a complete visual catalog
  in `docs/reference/scenes-and-shaders.md`.
- Explicit state machines & diagnostics upgrades: registered `mixProgramStore`,
  `stageOutputStatusStore`, and `authorWorkspaceStore` (31 frontend state
  machines total), widened `inspect_state_machines` to 26 shell telemetry
  fields, backed `list_camera_devices` with `nokhwa::query`, wired live
  Visualizer Window controls and redacted JSON Support Bundle export in
  Settings, wired real preview pause and PNG screenshot download in Author, and
  honestly badged planned Spout/NDI and playlist automation controls.
- Milestone 5b live-show & broadcast parity: scene-scoped disk preset banks
  (`PresetStoreV2` with legacy v1 migration) hydrated on scene load, 32 shader
  control channels (`chroma_Ctrl0..7`), stereo pan and noise-gate/compressor
  flags on broadcast mixer buses, 10 Hz live backend `BroadcastMixer` meters
  in Mix, per-layer webcam index sync, and Studio Mode GPU dissolve (`Fade ->
  Program` + manual T-bar).
- Milestone 5c engine & UX hardening: GPU 9-tap Gaussian `blur`, 8-tap
  bright-highlight `bloom`, and audio-link `Blur`/`Glow` in `ProgramCompositor`,
  `clear_preset` IPC for scene-scoped preset banks, live 24 PPQN MIDI Clock
  (`0xF8`/`0xFA`/`0xFB`/`0xFC`) routed into `ClockSyncCoordinator`, verified
  `.synScene` `PERSISTENT` multipass import preservation, and full P0/P1/P2
  UI/UX/IA audit remediations (WCAG AA contrast lift, TopBar stability, Perform
  media-strip unclipping, 2-step Mix layer delete confirmation, unobstructed
  Library artwork, and 2-column OSC route table).
- High-severity implicit state-machine hardening across Rust shell and Svelte 5
  frontend: explicit `StreamLifecycle`/`StreamTransport`, single-mutex
  `RecorderSession`, `NativeOutputState` with `Drop` & `Release`/`Acquire`,
  generation-gated `ProgramThreadState` + `WebcamLayerState`, dead-worker
  recovery in `ScriptHost`, unified `StageOutputMachine`/`RecorderMachine` in
  `stageOutputStatusStore` (retiring `chromaticity:recording-change`),
  coalesced `MidiListenerMachine`, unified `MIDI.svelte` Learn state,
  token-tagged Mix frame-push pipelines + timer/auto-fade cleanup, and
  sequenced/registered `libraryCatalog`, `snap`, and `preset` stores (35
  registered frontend state machines).
- Medium-severity implicit state-machine hardening across Rust shell and
  Svelte 5 frontend: `Drop`-guarded `BroadcastAudioHandle` in `ShellRuntime`,
  `PacedEncoder` thread join + `AudioAcceptOutcome`, `MediaStreamState` and
  child-leak protection in `native_media`, `AppState`-owned `YouTubeProxyState`,
  unified `OscSubsystemState`/`OscSenderState`/`AdaptiveScaleState`,
  `youtubeLayerStore` transport state, `StageDragState` with pointercancel/unmount
  cleanup in Mix, `Osc.svelte` `oscHealthStore` unification and scoped bind
  editor, `Settings.svelte` `ResetModalState` and `TapTempoState`,
  `Import.svelte` `ImportJobState` and sequenced license inspection,
  `SceneCanvas.svelte` generation-guarded GPU fetches, and `syphonStore`
  `SyphonOutputState`.
- Round 8 follow-up closures:
  - Live `spectrum_64` forwarding from `engine/audio` (`AudioRuntime`) into
    `GpuPreviewEngine::set_spectrum_64` across preview, `native_output.rs`, and
    `program_thread.rs`, plus `set_script_uniforms` forwarded into
    `native_output.rs` and `program_thread.rs`.
  - Working `StreamLifecycle::Reconnecting` `ffmpeg` respawn loop in
    `commands/stream.rs`, macOS `h264_videotoolbox` `-q:v` quality mapping in
    `commands/recorder.rs`, and `set_broadcast_mic_device` secondary `cpal` mic
    capture IPC (**111** registered IPC commands) in `broadcast_audio.rs` /
    `commands/subsystems.rs`.
  - Playlist `Slot 1`–`Slot 12` preset options, Settings Recording Quality UI
    (CRF/FPS/audio bitrate wired to `stageOutputStatusStore`) and `Planned`
    Ableton Link Diagnostics, MIDI working BPM priority `↑`/`↓` reorder and
    `Planned` Link detail, Perform `CYCLE` scene transport rename + dynamic set
    duration + live `Edit`/`Add` routing, Patch Live Mod bar `flex-wrap`, and
    `settings` excluded from duplicate `MONITOR` dock + `MONITOR` Command Palette
    meta tag.
- TopBar & Output Information Architecture pass: locked zero-collision taxonomy
  across **Monitor** (in-app dock, hidden on Perform/Mix), **Output** (1-click
  open `OUTPUT` -> `OUTPUT · ON` -> 2-click safety `CLOSE OUTPUT?`, synced with
  `Settings -> Stage Output Window`), **REC** (local fMP4), and **Stream**
  (read-only `● TWITCH` pill when broadcasting); removed TopBar `DJ`, `OUT`,
  and duplicate `GPU` pills (−40% Perform chrome); promoted `AUTO` (`8B/16B/32B`)
  into Perform's scene transport wired to real `playlistStore.advanceActiveCue`
  crossfading and auto-pausing on manual scene clicks or Edit mode; updated
  Perform's canvas HUD to `PREVIEW` vs `ON OUTPUT`.
- Recording quality & webcam hot-plug closures: optional `RecordingQualityOptions`
  (CRF, video/audio bitrate, scale, FPS) on `start_recording`, explicit
  `WebcamLayerState::Reconnecting` exponential backoff (1s–8s, 5 attempts),
  real 31-scene bundled catalog in Perform's scene rail + `META CONTROLS`
  vertical scroll fix, and Playlist `+ New`, `+ Add Cue`, and `↑`/`↓` reorder.
- Round 7 P0 & P1 audit closures:
  - In-memory `PresetStoreV2` clear & scene-switch isolation + `list_saved_presets`
    IPC (**110** registered IPC commands) + Perform occupied-slot dots & Alt-click
    clear status.
  - Wired `AppState::clock_sync` (`0xF8` MIDI Clock BPM & beat phase) directly into
    `render.rs` GPU shader uniforms in `Auto` mode and auto-started MIDI listening
    in `AppShell` without requiring pre-existing CC/Note bindings.
  - Fixed `SetupWizard` Step 6 recording probe to require `fragments_written > 0`
    and modeled hardware probes as explicit discriminated unions with `runSeq`
    teardown guards.
  - Upgraded `playlistStore` beat quantization to real `clockSyncStore.beatPhase`,
    mapped all 10 default cues to bundled `.chroma` scenes, and wired cue preset
    recall; purged fake Ableton Link peers in Settings, `Math.random()` MIDI
    injection & false MTC claim in MIDI, and disabled dead `+ route` in Patch.
  - Dual-tap simultaneous `MasterAudio` + `Microphone` mixing in
    `broadcast_audio.rs`, `ReconnectWatchdog` wired into `StreamLifecycle`
    (`Reconnecting` variant), Mix Gate/Comp/Pan DSP controls + `Standby` bus
    badges + `Shift+R` Replay Buffer hotkey.
  - True GPU A/B render-target crossfade dissolve (`ProgramCompositor::composite_dissolve`)
    wired end-to-end from `Mix.svelte` T-bar through `ProgramWorker` (zero dark
    background dip, zero ID mangling), real `64×1` `chroma_Spectrum` GPU texture
    (`textureSize == ivec2(64, 1)`), and 16-slot custom `script.js` `setUniform`
    table (`chroma_ScriptUniform0..3`).
- Milestone 5d operator workflows: live `auto advance`, beat-quantized cueing
  (`quantize to beat` aligned to `audioSnapshotStore` BPM), and `loop` toggles
  wired from `Playlist.svelte` to `playlistStore` (retiring `(planned)` stubs),
  Alt-click `clear_preset` on Perform's preset rail (`presetStore.clear()`),
  and registered `clockSyncStore` (36 frontend state machines) surfacing live
  24 PPQN MIDI Clock (`0xF8`) lock status in `MIDI.svelte` and `TopBar.svelte`.
- Connection & Rig Setup Wizard (`setupWizardStore` + `SetupWizard.svelte`):
  goal-driven 6-profile onboarding modal registered in `overlayStack` and
  `diagnostics.ts`, with live empirical self-tests across Audio/DJ isolation,
  Stage Output, Camera/Media, MIDI/Clock, OSC/DMX/Footswitch, and
  Recording/Broadcast, honest planned-transport disclosures, entry points in
  Welcome/Settings/Help, corrected `Welcome.svelte` Link copy, and 0-violation
  WCAG 2.2 AA corpus coverage.
- OSC sender allowlist and rate limits (ADR-013 §2–3): **Allowed senders** in
  the OSC view takes addresses or CIDR blocks and drops datagrams from anyone
  else; each OSC address is limited to 100 msg/s and the adapter to 1000 msg/s.
  The Adapter panel shows rejected-sender and rate-limited counts and the most
  recent rejections. A malformed allowlist entry is refused at save.

### Changed
- The top bar's FPS shows frames actually delivered per second (the stage
  output's while it is live, otherwise the preview's). It used to show
  1000 ÷ render time, capped at 240, which read 240 with native output on.
- Blackout and Strobe now reach the stage output window; before, they only
  changed the main window's monitor.
- `script.js` `update(dt)` and script audio envelopes run at clock speed
  however many windows render; before, each render request advanced them by
  a fixed 1/60 s, so they sped up with the output window open.
- Fixed after the 2026-11-28 parity-matrix audit: inbound OSC drains every
  queued packet per tick (no ~60 packets/s cap); Save Replay keeps a true 15 s
  window and plays back in real time; the shell metrics buffer is bounded; the
  hotkey overlay and reference mark the 41 shortcuts that are not wired yet as
  planned; the YouTube "route audio" chip is disabled until an audio path exists.
- Standardized audio-reactive uniform naming to native `chroma_*` identifiers
  across UI, docs, and engine surfaces.
- Decoupled bundled help and scene resources under `resources/` from Vite's
  `dist/` build output and engine unit-test fixtures.
- **Breaking (native-chroma-v1 major):** the reactive vocabulary is now
  `chroma_*` everywhere — shader uniform block (`chroma_BPM`), script globals,
  symbol catalog, scene `UNIFORMS` `SYMBOL` bindings, Author autocomplete and
  user docs (ADR-024). `syn_Time` became `chroma_AudioTime`. Imported
  `.synScene` packages are translated automatically at the import boundary,
  including packages imported earlier; `scripts/syn-prefix-lint.sh` keeps
  reference-format names out of native code.
- Live multi-pass scenes now run on a persistent GPU pipeline
  (`CachedMultipass`): passes compile once per scene and resolution, and
  `PERSISTENT`/`FEEDBACK` pass history accumulates across live frames instead
  of being re-simulated from black (capped at 4 iterations) on every frame.
