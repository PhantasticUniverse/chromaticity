<!-- SPDX-License-Identifier: CC-BY-4.0 -->
<!-- SPDX-FileCopyrightText: 2026 Chromaticity -->

# Synesthesia parity comparison sweep

Match-or-exceed quality benchmarking of Chromaticity against the public
[Synesthesia documentation](https://app.synesthesia.live/docs/), commissioned
2026-05-22. Living document — revisited as Synesthesia ships updates and
Chromaticity advances through Phase-4d / Phase-5.

## Posture (clean-room)

Per `docs/governance/29-cleanroom-legal-policy-baseline.md` this sweep is **observation
for quality benchmarking only**. No Synesthesia source is read; no UI / API
shapes are copied. The aim is to ensure Chromaticity matches or exceeds the
**public-documentation surface** on the user-visible features that surface
documents. Native namespace (`chroma_*`) implementations remain clean-room;
compat namespace (`syn_*`) is the documented Synesthesia-compat API surface.

## Scoring rubric

Each Synesthesia feature / pathway / topic is scored on a 5-point axis with
a status tag.

| Score | Tag        | Meaning                                                                                                          |
| :---: | :--------- | :--------------------------------------------------------------------------------------------------------------- |
|   5   | EXCEEDS+   | Chromaticity ships a meaningfully more capable / safer / more deterministic implementation than documented.      |
|   4   | EXCEEDS    | Chromaticity meets the requirement and adds quality on at least one axis (correctness, ergonomics, safety, etc). |
|   3   | MATCH      | Functional parity in the relevant scope. Same capability surface, comparable polish.                             |
|   2   | PARTIAL    | Chromaticity has scaffolding, partial coverage, or AO-deferred work; functional gap remains.                     |
|   1   | GAP        | Chromaticity does not yet cover this; needs scoping decision (a future wave or AO-deferred indefinitely).        |
|  N/A  | OUT-OF-SCOPE | Out of scope for Chromaticity by deliberate design (e.g., a compat-only surface, ISF native import, etc).      |

Per-item template:

```markdown
### <Synesthesia feature name>

- **Score:** <N> / <TAG>
- **Chromaticity equivalent:** <code surface, file path, ADR / EV-ID reference>
- **Match notes:** <what we cover at parity>
- **Exceed notes:** <where we are stronger; cite ADR / EV-ID / Phase tag>
- **Gap notes:** <where we fall short, with the planning trail or future wave reference>
```

## Two layers — overview and features

The sweep ships in two granularities so the AO can read it at either depth:

- **Overview layer** (this directory's flat `.md` files): one scored row per
  documented topic (e.g., "Audio uniforms" as a single item). ~73 items total.
  Lands the headline at-a-glance picture per Synesthesia documentation group.
- **Feature-level deep-dive layer** (`features/`): one scored row per
  individual symbol / function / setting / workflow step / capability. ~857
  items total. Used to surface clustered gaps that the overview layer
  aggregates away (e.g., 64 hg_sdf functions blocked on one vendor PR).

The two layers share the same scoring rubric and clean-room posture. They
are complementary — overview for headline, features for precision.

## Section index

| Topic        | Overview                          | Feature-level deep dive                          | Synesthesia surface                                                                                            |
| :----------- | :-------------------------------- | :----------------------------------------------- | :------------------------------------------------------------------------------------------------------------- |
| SSF format   | [ssf-format.md](ssf-format.md)    | [features/ssf-format.md](features/ssf-format.md) | Synesthesia Shader Format — audio uniforms, standard uniforms, functions, external libs, JSON, JS, best practices |
| FAQ          | [faq.md](faq.md)                  | [features/faq.md](features/faq.md)               | FAQ — general, troubleshooting, license, audio, video, settings, MIDI & OSC                                    |
| Manual       | [manual.md](manual.md)            | [features/manual.md](features/manual.md)         | Manual — Control Hotkeys, OSC                                                                                  |
| Tutorials    | [tutorials.md](tutorials.md)      | [features/tutorials.md](features/tutorials.md)   | Tutorials — quickstart, first scene, presets/favslots/playlists, hotkeys, OBS, Shadertoy convert, JS handlers, v1.16 walkthrough |
| Resources    | [resources.md](resources.md)      | [features/resources.md](features/resources.md)   | Resources — installers, changelogs, scene resources, GLSL resources                                            |

## Closure log

The sweep is followed by per-wave closure PRs that close clusters of PARTIAL /
GAP rows. Score deltas roll up here; per-row scores in the individual docs
stay frozen at the snapshot date until the next full re-sweep.

### Parity-closure wave 1 (2026-05-22, ~95 rows lifted)

- **Lane A** (`#495` / `31e798c`): release.yml macOS Intel matrix arm + tauri.conf.json `bundle.resources` widening to all 16 `.chroma` packages. Closes the Mac Intel installer GAP toward PARTIAL, moves `EV-LIBRARY-CORPUS-MIN` from InProgress to Pass.
- **Lane B** (`#496` / `d915d98`): 5 new docs-corpus pages (quickstart / livestream / best-practices / system-requirements / supported-codecs) wired into `mkdocs.yml` + `bundle.resources`. Closes ~28-30 docs-cluster PARTIAL/GAP rows across SSF / FAQ / Tutorials / Resources.
- **Lane C** (`#497` / `f93e841`): vendored Mercury Demogroup's hg_sdf under `third_party/hg_sdf/` electing MIT (upstream dual MIT OR CC-BY-NC-4.0; MIT track permanent). Closes 64 SSF external-library PARTIAL rows — the largest single-PR closure.

Lane D (optional polish) deferred: XY 2D control widget, OSC playlist bind enum widening, `BindTarget::Scene` two-arg form, `/audio/threshold` direction `Both`, OSC compat dual-emit window. Each is small but low-leverage relative to wave-1 work; revisit if AO smoke surfaces fresh issues.

### Parity-closure wave 2 — Lane D (2026-05-22)

Closed the wave-1 deferred Lane D cluster across 11 PRs (`#499`–`#509`). The five Lane D items:

- **Interactive XY 2D control pad** — additive runtime `vec2` control values (a new `ControlSet2D` command + `ControlChanged2D` event riding a V2 migration-envelope extension), preset save/recall capture, the `set_control_2d` / `get_control_2d` IPC bridge with the `ControlValue2` ts-rs type, and the interactive `Xy.svelte` widget wired into Perform.
- **OSC playlist `position` bind** — a Tier-1 absolute `Command::PlaylistSetPosition` plus the `/playlists/position {i}` OSC bind. (`play` / `pause` / `select` stay Phase-4+ per the `EV-PRESET-PLAYLIST` narrowing — they need a playlist-entry model.)
- **`BindTarget::Scene` two-arg form** — `scene:<id>:<preset>` so a single OSC route loads a scene and recalls one of its presets.
- **`/audio/threshold` bidirectional** — the route is now `OscDirection::Both`, with an announce-on-change outbound emit.
- **OSC compat dual-emit window** — an opt-in, deadline-bounded window that emits outbound OSC on both the canonical and the singular compat-alias address, built on a new outbound OSC sender (ADR-013 §1/§6 loopback-default, operator-configurable).

Optional wave-1 Lane D items beyond these five remain deferred per AO call.

### Parity-closure wave 3 (2026-11-27)

Major parity closures and Synesthesia/OBS leapfrogs shipped since Wave 2:

- **Live Metal GPU preview & 44 Metal-verified shaders** — real-time 214–704 FPS `wgpu`/Metal rendering pipeline with live Metal GPU thumbnails (`8aafd52`), QuickJS `script.js` host (`30ca792`), and `.synScene` / Shadertoy / V1-ISF-reject import IPC (`30ca792`, `7216984`).
- **Zero-install macOS Core Audio Process Tap & 64-band FFT + fused BPM** — patched `cpal 0.17.1` Core Audio Process Tap (`f2187da`, `ADR-022`) eliminates BlackHole/virtual-driver installs, paired with `AudioMeterEngine` 64-band FFT and fused BPM tracking (`ca0df53`).
- **Author IDE live preview + auto-repair & Patch visual modulation matrix** — live `naga`/`wgpu` shader preview with auto-repair diagnostics and `.chroma` save in `Author.svelte`, alongside interactive modulation patching and MIDI/playlist stores (`7216984`).
- **Real-time external data ingestion, Scene Rating + Agent Feedback loop & Offline 4K Time-Machine Replay** — `ADR-017` external data-source ingestion, structured scene feedback & agent-digest export, and deterministic offline 4K replay rendering.
- **Phase 7 OBS-killer engine primitives** — native `wgpu` multi-layer compositor (`engine/render/src/compositor.rs`), GPU BGRA→NV12 compute conversion pass (`engine/render/src/nv12_convert.rs`, `ca0df53`), and Twitch EventSub/Chat/Channel Points bridge (`engine/runtime/src/twitch_bridge.rs`).
- **Phase 8 Rekordbox 7 / `DDJ-FLX10` & Beatmatch sync** — multi-channel Master vs. Cue stereo pair extractor with Pioneer/AlphaTheta profiles (`engine/runtime/src/rekordbox_bridge.rs`, `10769c0`), zero-install Rekordbox 7 `PC MASTER OUT` capture (`f2187da`), and live DJ BPM `AUTO / LOCK / OFF` + `-0.5..+0.5` beatmatch phase scrub wired to Metal GPU uniforms (`ad343cb`, `257ab95`, `10769c0`).

### Parity-closure wave 4 (2026-11-28)

Closed the deep-audit shell-wiring and parity gaps across Synesthesia, OBS, and end-to-end truthfulness:

- **All 26 bundled `.chroma` scenes ship real Metal-verified `main.glsl` shaders** in `resources/scenes/{library,welcome,examples}/` (including 4 clean-room Grandmaster flagships with `script.js`: `gm-kerr-hologram-orrery`, `gm-dyson-prismatic-lotus`, `gm-hyperbolic-opal-cathedral`, and `gm-quantum-ferro-nebula`, plus 5 promoted showdown/shader standouts: `psy-liquid-opal-flow`, `showdown-biolum-reef`, `showdown-cyber-torus-knot`, `showdown-prism-refraction`, and `wind-carved-dunes`), registered in `tauri.conf.json` and verified by `all_25_bundled_scenes_compile_and_render_on_gpu`.
- **Full `SynAudioEnvelopeBank` + JS event handlers + GLSL `#include` preprocessing** — real onset transients (`*_hits`), slow-EMA `*_presence`, energy-integrated `*_time`, `syn_RandomOnBeat`, `onChange`/`onOffToOn`/`onOnToOff`/`whileOn`/`whileOff`/`randomizeControl`/`defaultControl` in `script_host.rs`, and `resolve_includes_multi` (`lygia/` + `hg_sdf/`) wired into `app/shell/src/render.rs`.
- **Mix & Stage Output closures** — `Mix.svelte` renders editable `'text'` overlays into `compositeStageToCanvas`, `liveMediaStore` supports multi-camera `enumerateDevices()` + `deviceId` selection, `OutputStage.svelte` mirrors Mix Program via `BroadcastChannel`, and `recorder.rs` validates strict H.264 packets (`Fmp4Muxer` + `ReplayBuffer`) alongside a live raw-binary `push_recorder_jpeg_frame` + `ffmpeg` video-only H.264 fragmented-MP4 local recording & 15 s rolling replay ring (`replay_jpeg_ring`) path when `ffmpeg` is available on the host.
- **Full engine-to-shell IPC wiring (`commands/subsystems.rs` + `src/lib/ipc/subsystems.ts`)** — wired `BroadcastMixer`, `ClockSyncCoordinator`, `AutoTransitionPlanner`, `DmxUniverse` (with Art-Net UDP transmission), `SetlistCueRunner`, `DataIngestEngine`, `TransitionOrchestrator`, and `engine/observability` into `AppState` and `generate_handler![]`, plus real `tauri-plugin-dialog` folder picking in `commands/picker.rs`.

### Parity-closure wave 5 (2026-12-02)

Round 6 primary-source comparison audit across Milestones 1, 2a/2b, 3a–3e, 4a–4c-5, and 5a lifted weighted Synesthesia parity from **66.7%** (Wave 4) to **82.8%** (`+16.1 pp`) and established a **68.1%** OBS Studio / Broadcast parity baseline:

- **Native Rust GPU Mix compositor & background `ProgramWorker` (Milestones 4c-1..4c-5, 5a)** — `ProgramCompositor` (`engine/render/src/program_compositor.rs`) verified against 24 WKWebView program goldens + 14 CSS grade goldens (`p50=2.65 ms` at 720p on Metal), extended with GPU quad mirror, vignette, chromatic aberration (including audio-link RGB split), and scanlines; 30 Hz `ProgramWorker` with zero-`unsafe` macOS App Nap guard, zero-copy `Arc<wgpu::Texture>` handoff to `native_output`, single-readback JPEG fan-out to REC/replay/Twitch/Studio monitor, and native Rust media (`cosmic-text`, `image`, `ffmpeg` local video & YouTube, `nokhwa` webcam, macOS `avfoundation` screen).
- **31 Metal-verified `.chroma` scenes & GPU pipeline upgrades** — all 5 procedural Mix stand-ins replaced with original audio-reactive `.chroma` shaders (`docs/reference/scenes-and-shaders.md` + 31/31 Metal GPU test pass), GPU `MetaPostPass` (13 configs vs CPU oracle), dual-slot GPU `CrossfadePass`, live `chroma_Media` GPU texture upload, and Mix Scene Collections with JSON import/export.
- **Paced A/V sync & 4-bus broadcast audio** — steerable 48 kHz `rubato` `PcmTap` + `DriftController` (±2000 ppm) feeding `BroadcastMixer` and `PacedEncoder` (0.0 ms synthetic A/V sync, ~11 ms light-scene real-app video lag) for fMP4 REC, 15 s rolling A/V replay, and `program-mix` Twitch streaming.
- **Explicit state machines, diagnostics & UI truthfulness** — 31 registered frontend state machines (`mixProgramStore`, `stageOutputStatusStore`, `authorWorkspaceStore`), 26-field shell `inspect_state_machines` snapshot, `nokhwa`-backed `list_camera_devices`, live Settings Visualizer Window controls & Support Bundle export, live Author preview pause & PNG screenshot capture, and honest `Planned` posture on Spout/NDI (M4e) and unimplemented playlist automation toggles.
- **Remaining primary parity gaps (honestly tracked):** Syphon publish/IOSurface (M4d) and Spout/NDI (M4e); Milestone 5 `>16` shader controls, scene-scoped disk presets, and live `Patch.svelte` modulation IPC; live Ableton Link network peer daemon; zero-copy hardware video encoding (replacing CPU readback + MJPEG pipe); simultaneous multi-source audio capture; and Windows/Linux/Vulkan/DX12 verification.

### Parity-closure wave 6 (2026-12-05)

Closes the Milestone 5b, 5c, and 5d parity clusters plus full UI/UX/IA, onboarding, and implicit state-machine hardening on `feat/phase0-phase1-state-machines`:

- **Milestone 5b — Live-show & broadcast parity:** Scene-scoped disk preset banks (`PresetStoreV2` with legacy v1 migration, hydrated on `load_scene`), 32 shader control channels (`MAX_SHADER_CONTROLS = 32`, `chroma_Ctrl0..7`), stereo pan and noise-gate/compressor flags on `BroadcastMixer` buses with 10 Hz live backend meters in Mix, per-layer webcam index sync, and Studio Mode GPU dissolve (`Fade -> Program` + manual T-bar).
- **Milestone 5c — Engine, MIDI Clock & UI/UX/IA hardening:** GPU 9-tap Gaussian `blur`, 8-tap bright-highlight `bloom`, and audio-link `Blur`/`Glow` in `ProgramCompositor` (9/9 Metal tests + 24 program + 14 grade goldens); `clear_preset` IPC (**109** active Tauri IPC commands); live 24 PPQN MIDI Clock (`0xF8`/`0xFA`/`0xFB`/`0xFC`) routed into `ClockSyncCoordinator`; `.synScene` `PERSISTENT`/`FLOAT` multipass import pin; and full P0/P1/P2 UI/UX/IA audit remediations (WCAG AA contrast across all 3 themes, TopBar stability, Perform unclipping + `[S]`/`[B]` booth pads, 2-step Mix layer delete confirmation, unobstructed Library artwork, and 2-column OSC route table).
- **Milestone 5d — Playlist automation, preset clear & MIDI Clock UI:** Connected `Playlist.svelte` `auto advance`, `quantize to beat` (live BPM beat-boundary alignment), and `loop` toggles directly to `playlistStore` (retiring `(planned)` stubs), wired Alt-click `clear_preset` on Perform's preset rail, and added registered `clockSyncStore` surfacing live `0xF8` MIDI Clock lock status in `MIDI.svelte` and `TopBar.svelte`.
- **Connection & Rig Setup Wizard + state-machine hardening:** Shipped `setupWizardStore` + `SetupWizard.svelte` (6 operator profiles, live IPC probes, deterministic hardware teardown, Desktop Preview Mode fallback, and 0-violation WCAG 2.2 AA corpus coverage) and converted all High- and Medium-severity implicit state machines across Rust (`StreamLifecycle`, `RecorderSession`, `NativeOutputState`, `ProgramThreadState`, `ScriptHost`, `BroadcastAudioHandle`, `PacedEncoder`/`AudioAcceptOutcome`, `MediaStreamState`, `YouTubeProxyState`, `OscSubsystemState`/`OscSenderState`/`AdaptiveScaleState`) and Svelte 5 (**36** registered frontend state machines, **1,395** Vitest tests across 124 files).
- **Remaining primary parity gaps (honestly tracked):** Syphon publish/IOSurface (M4d — blocked on full Xcode + `Syphon.framework` host install); Spout/NDI (M4e); live `Patch.svelte` modulation IPC; live Ableton Link network peer daemon; zero-copy hardware video encoding; simultaneous multi-source audio capture; and Windows/Linux/Vulkan/DX12 verification (deferred until Windows test hardware is active).

### Round 7 harsh audit & Round 8 post-remediation re-score (2026-12-05)

A harsh 3-auditor primary-source recalibration at `82dd7f9` (`67.0%` Synesthesia / `43.0%` OBS Studio / `7.3/10` B− truthfulness) surfaced half-wired seams that were immediately closed in verified P0/P1 waves and re-scored in **Round 8 (`9218b1d`)** with refreshed 17-view `1440×900` 2× Retina screenshots:

- **Round 8 verified scores:** **Synesthesia `77.0%`** (`3.85 / 5.00`, **`+10.0 pp`** vs. Round 7), **OBS Studio / Broadcast `49.5%`** (`247.5 / 500`, **`+6.5 pp`** vs. Round 7), **Feature Truthfulness `8.7 / 10`** (B+ / A−, **`+1.4`**), **UX `8.3` / DX `9.1` / AX `9.0`** — **MERGE-READY (Green, 0 Critical/P0 defects, 0 new implicit state machines)** across 110 IPC commands, 36 registered frontend state machines, 26 shell telemetry fields, and 1,417 passing Vitest tests.

- **P0 truthfulness & core wiring:** Enforced in-memory `PresetStoreV2` clear & scene-switch isolation + `list_saved_presets` IPC (**110** IPC commands) + Perform occupied-slot dots; wired `AppState::clock_sync` (`0xF8` MIDI Clock) directly into `render.rs` GPU shader uniforms and auto-started MIDI listening in `AppShell`; gated `SetupWizard` Step 6 recording pass on `fragments_written > 0` with explicit probe unions; aligned `playlistStore` beat quantization to `clockSyncStore.beatPhase` and mapped all 10 default cues to bundled `.chroma` scenes; purged fake Ableton Link peers (`Settings`), `Math.random()` MIDI events & false MTC claim (`MIDI`), and disabled unwired `+ route` (`Patch`).
- **P1 structural broadcast & shader-engine closures:** Added dual-tap simultaneous `MasterAudio` + `Microphone` mixing in `broadcast_audio.rs`; wired `ReconnectWatchdog` into `StreamLifecycle::Reconnecting`; added Mix Gate/Comp/Pan DSP controls, `Standby` badges, and `Shift+R` Replay Buffer hotkey; shipped true GPU A/B render-target crossfade dissolve (`ProgramCompositor::composite_dissolve`) wired end-to-end from Studio Mode T-bar; upgraded `chroma_Spectrum` / `syn_Spectrum` to a real `64×1` GPU texture (`textureSize == ivec2(64, 1)`); added a 16-slot custom `script.js` `setUniform` UBO table (`chroma_ScriptUniform0..3`); added configurable `RecordingQualityOptions` (CRF, bitrate, scale, FPS) and `WebcamLayerState::Reconnecting` hot-plug backoff; replaced Perform's hardcoded `SETLIST_FIXTURE` with the real 31-scene catalog + `META CONTROLS` scroll fix; added Playlist `+ New`, `+ Add Cue`, and `↑`/`↓` reorder; and completed the Monitor / Output / `AUTO` / TopBar IA pass (cutting Perform TopBar chrome by 40%).
- **Post-Round-8 follow-up closures (`f1faf75`..`abff972`):** Wired live `spectrum_64` from `AudioRuntime` and `set_script_uniforms` into `GpuPreviewEngine` across preview, `native_output`, and `program_thread`; completed the working `StreamLifecycle::Reconnecting` `ffmpeg` respawn loop; added `set_broadcast_mic_device` secondary `cpal` mic capture IPC (**111** registered IPC commands); mapped macOS `h264_videotoolbox` `-q:v` quality alongside Settings Recording Quality UI and `Planned` Link Diagnostics; added Playlist `Slot 1`–`Slot 12`, working MIDI BPM priority `↑`/`↓`, Perform `CYCLE` rename + dynamic duration + live `Edit`/`Add` routing, wrapped Patch Live Mod bar, and pixel-centered MIDI `BANG` glyphs and Perform `SNAP` label (**1,425** passing Vitest tests across 124 files); and synced `docs/architecture/design-system.md` with a root `DESIGN.md` symlink.
- **Wave 7 parity-closure pack (2026-12-05):** Added QuickJS `setControl(name, val)`, range-scaled deterministic `randomizeControl`, `BPMCounter`, `Timer`, `Vec2`, and `Vec3` in `script_host.rs` wired to runtime control dispatch; packed live 64-sample time-domain `waveform_64` into the green channel of `chroma_Spectrum` across preview, `native_output`, and `program_thread`; extended `ProgramCompositor` + `Mix.svelte` Studio Mode with GPU `Wipe` (L/R/U/D) and `Slide` (L/R) transitions; promoted `Shift+R` Replay Buffer save to global `AppShell` with configurable `15s / 30s / 60s` ring duration (`set_replay_buffer_duration`); shipped user-named presets (`PresetStoreV2`, `rename_preset`, `list_saved_preset_slots`, right-click inline rename in Perform, and named labels in Playlist dropdown) (**114** registered IPC commands, **38** registered frontend state machines, **1,463** passing Vitest tests across 128 files); fixed undefined `--space-xxs` spacing in `AudioReactivity.svelte` and `MIDI.svelte`; guarded Perform `Shift+R` vs `R` randomization and forwarded live `SceneCanvas` frames to Twitch when leaving `Mix`; and shipped the collapsible **Twitch Chat Dock** (zero-OAuth IRCv3 + optional session-only OAuth reply, registered `twitchChat` state machine), **Live Stream & REC Stats HUD** (`HH:MM:SS` timers + frames/fragments strip), and **Dev Mode Session Diagnostics Logger** (`Settings → Diagnostics` toggle + secret-redacted `.json` session export, registered `devSessionLog` state machine).
- **Wave 8 broadcast & MIDI hardware pack (2026-12-05):** Shipped one-click **DJ Talk-Over (`-12 dB` Music Duck)** (`set_broadcast_talkover`, non-destructive `MasterAudio` attenuation in `BroadcastMixer` + Mix toggle); **Recording Pause / Resume** (`pause_recording` / `resume_recording`, frozen `REC` timer & `PAUSED` TopBar badge, clean `PacedEncoder` clock rebase) and **Multi-Track Audio Stems** (`separate_audio_tracks` streaming constant-memory 48 kHz stereo Master/Mic WAV sidecars + Settings toggle); **SRT (`srt://`, `-f mpegts`) & single-encode `-f tee` Simulcast** (up to 3 secondary targets with strict URL/passphrase redaction + masked Mix Simulcast panel); and **MIDI Out LED Feedback** (`list_midi_output_devices`, `send_midi_feedback` via `midir::MidiOutput`, port selector + `Test LED` in `MIDI.svelte`) (**119** registered IPC commands, **38** registered frontend state machines, **1,472** passing Vitest tests across 128 files).
- **Remaining structural gaps (honestly tracked):** Syphon M4d (requires `Syphon.framework` Xcode build), Spout/NDI/Virtual Camera (M4e), zero-copy hardware video encoding (replacing CPU readback + MJPEG pipe), live `Patch.svelte` visual node-graph routing, Ableton Link peer daemon (GPL-2.0+ / commercial SDK licensing), and Windows/Linux/Vulkan/DX12 verification.

## Revisiting cadence

The sweep is intended to be re-run when:

- Synesthesia ships a major version (v1.17+) that meaningfully changes the documented surface.
- Chromaticity crosses a Phase boundary (Phase-4 EXIT, Phase-5 entry, Phase-5 EXIT).
- AO commissions a follow-on smoke after a multi-wave feature cluster (precedent: 2026-05-18 mega-review).

Per-section docs carry a `_Last refreshed:_` marker at their head — bump it
when revising. Scores can change in either direction over time (a Synesthesia
release may add a feature, advancing Chromaticity from MATCH to PARTIAL; a
Chromaticity wave may close a GAP). The closure log above tracks completed
gap-closure work between full re-sweeps.
