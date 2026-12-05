---
doc-type: tutorial
---

<!--
SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
SPDX-FileCopyrightText: 2026 Chromaticity
-->

# Quickstart — first-launch recipe

This page walks a brand-new operator from "I just installed Chromaticity"
to "I have an audio-reactive scene running and I'm dragging a control to
confirm it reacts." Allow ten to fifteen minutes end-to-end.

The recipe is honest about which surfaces are live in production today
and which are scheduled follow-ups. Where an integration or feature is
still partial or planned, the page calls that out plainly rather than
pretending the final surface is in place. The companion Pre-Alpha Smoke
Checklist (`docs/governance/pre-alpha-smoke-checklist.md`) carries the
verification matrix; this page is the operator-facing narrative.

## 1. First launch — the Welcome view

When Chromaticity opens for the first time it routes to **Welcome**.
You see a centred hero with three quick-start cards plus a **Run Setup
Wizard** button to walk through audio, display, and MIDI bring-up:

- **Quick Start** — routes to the Library view so you can pick from the
  31 bundled scenes.
- **Import Setlist** — opens the Import workflow to bring in existing
  setlists or scenes.
- **Empty Project** — routes to the Perform view with a blank scene
  loaded.

Underneath the cards is a hint row: "Audio input required · MIDI
optional · Ableton Link supported." The first two are accurate today;
the Link tagline is reserved for future work.

The sidebar rail along the left edge surfaces the rest of the app —
Perform, Library, Author, Playlist, Media, MIDI, OSC, Audio, Patch,
Onboard, Settings, Help. Each rail icon shows a tooltip on hover. The
status bar across the bottom carries the active tier badge, adapter
state pills, and the theme name.

!!! note "31 bundled `.chroma` scenes included"

    Chromaticity ships with **31 bundled `.chroma` scenes** right out of
    the box — ready to launch immediately from the Library with no extra
    setup. You can also add your own custom scene folders under
    **Settings → Storage** to merge them alongside the bundled catalog.

## 2. Audio setup

Chromaticity is an audio-reactive runtime. The audio path is live in
production via the Wave 1c-α-2 cross-seam wiring: the producer thread
in `engine/audio` publishes a per-tick analysis snapshot; the scheduler
emits the snapshot over IPC to the UI at sixty hertz; the four named
band tiles and BPM strip in the AudioReactivity widget read the live
snapshot end-to-end.

### Pick the input device

Open **Settings → Audio Device**. The Input Device dropdown enumerates
host audio devices through the audio adapter's input picker. Pick the
device you want the analysis pipeline to read from. The picker
persists across restarts through the TOML-backed Settings store
under Tauri's `app_data_dir`.

The dropdown's selection **hot-swaps live** without restarting
Chromaticity or interrupting stage output. You can switch between a
microphone, System Audio loopback, or a DJ controller interface mid-show
and watch the analysis meters respond immediately.

### macOS — capturing system audio

macOS ships with zero-install **Core Audio Process Tap** System Audio
loopback built directly into Chromaticity — no BlackHole or third-party
virtual audio driver is required. The operator has three paths:

**Recommended path — built-in System Audio (Process Tap).** Open
**Settings → Audio Device** and select **System Audio** in the Input
Device dropdown. Chromaticity taps macOS system audio output directly
(including DJ software such as Rekordbox `PC MASTER OUT`) with no extra
driver installation.

**Alternative path — microphone, DJ interface, or virtual loopback.**
You can also pick your built-in microphone, a class-compliant USB DJ
interface (with multi-channel Master-vs-Cue stereo-pair isolation), or
an optional virtual loopback such as BlackHole or Loopback if you are
already routing audio to other apps.

**No-mic path — silent fallback.** If the machine has no input
device at all, the producer falls back to a silent source and emits
all-zero snapshots. The visualizer widgets stay on synthetic fallback;
that is expected behaviour, not a bug.

### Windows — capturing system audio

Windows operators use **VB-Cable** (free) or VoiceMeeter (free,
heavier GUI). Install VB-Cable, set your default playback device to
"CABLE Input", set Chromaticity's input device in Settings to
"CABLE Output", and audio routed to system playback is captured by
the analysis pipeline.

### Confirm the device is producing signal

Open the **Audio** view. The live monitoring meter at the top of the
view shows the input level in real time; if you see motion when
audio is playing, the device is producing signal and the analysis
pipeline is reading it.

The first ~1.2 seconds after the audio pipeline starts is a
documented **warming window** — the BpmRing, BeatDots, and band tiles
render in a dimmed placeholder state while the FFT and BPM
accumulators fill. Once the analysis window is full, the widgets
transition to live values. The new top-bar **AUDIO** pill reflects
the transition: yellow during warming, green when ready, red on a
producer-thread fault.

## 3. Load your first scene

Open the **Library** view from the sidebar (or click Quick Start on
the Welcome card). The library merges three sources: bundled scenes
shipped inside the app bundle, user scenes under your registered
storage folders, and the active Author workspace. See
[Library Workflow](library-workflow.md) for the full source taxonomy.

Scenes are arranged as a card grid. Each card shows a live GPU-rendered
thumbnail, a title, a source pill, and a few tag chips. Single-click any
card to surface its detail in the right-pane sidebar with a live
`<SceneCanvas>` preview, the description, credit, and the controls-count
badge. Double-click — or hit Enter on a focused card — to load the scene
into the runtime.

The four bundled welcome scenes you'll see first:

- **welcome.chroma** — gradient-drift backdrop with three controls
  (`intro_scale`, `drift_speed`, `accent`). The first-launch onboarding
  scene per the scene library spec.
- **quick-start.chroma** — minimal four-control scene combining a
  brightness slider, a contrast knob, a saturation slider, and a tint
  color. Sweep every primary widget kind in one place.
- **controls-tour.chroma** — comprehensive widget showcase exercising
  every input kind the Inspector can render (slider, knob, toggle,
  color, xy, dropdown).
- **first-cue.chroma** — single-cue starter scene illustrating a
  fade-driven transition from calm baseline to emphasis. Useful when
  you want to feel how cues drive control values.

After loading, the app routes to **Perform**. The Scene Controls
header binds to the loaded scene's NAME and the Scene Controls plus
Meta Controls panels render against the loaded control schema.

!!! tip "Live `wgpu` / Metal GPU rendering"

    The Perform preview pane, stage output, and Library thumbnails render
    live on your GPU via `wgpu` (Metal on macOS, DX12/Vulkan on Windows
    and Linux) across all 31 bundled `.chroma` scenes as well as your
    custom shaders. Dragging any scene control dispatches straight to the
    engine and updates the live shader uniforms on the next frame.

## 4. Drag a control

In Perform, look at the **Scene Controls** panel along the left
column. Each control row is a typed widget — sliders for numeric
parameters, knobs for tighter-range numerics, toggles for booleans,
swatches for colours. Each row carries a per-control hotkey-hint
badge along its trailing edge.

Drag a Fader. Three things happen in order:

1. The widget's local drag position moves under your pointer.
2. The dispatch through `set_control` IPC fires.
3. The engine commits the value through its command bus and updates the
   live GPU shader uniforms; the widget snaps to the engine-committed
   value (which, for un-clamped controls, equals what you dragged to).

### Quick action buttons

Above each control panel sit three action buttons that operate
on the whole panel at once:

- **Default** — resets every control in the panel to its declared
  default.
- **Random** — randomises every control to a value in its declared
  range. Locked rows are skipped.
- **Lock-all** — toggles a per-row lock on every control in the
  panel. Locked rows dim and short-circuit the dispatch so the
  engine never sees suppressed values.

Per-row locks also expose the **`L`** hotkey while the row has
focus; **`D`** sets the focused control to default; **`R`**
randomises it; **`P`** sets it to its value in the active preset.
See [Hotkey Reference](hotkeys-reference.md) for the full
vocabulary.

## 5. Try Perform mode

You're already in Perform after loading the scene. A few things
to exercise.

### STANDARD versus CONSOLE variant

The top bar carries a **STANDARD / CONSOLE** toggle. STANDARD is the
classic two-column layout — Scene Controls and Meta Controls on the
left, Preview hero and Audio Reactivity panel in the middle, scene
rail on the right. CONSOLE collapses to a denser three-column layout
intended for operators who want more density at the cost of breathing
room. The choice persists per launch.

### Snap recall

The **Snap bar** runs across the bottom of Perform with eight
quick-recall slots. Slots are addressed by the number keys `1` through
`8` in operator focus, plus a "gold preset" recallable through
`Cmd+0` or `Ctrl+0` as the guaranteed safe state.

- **Click slot N** — recalls the saved state.
- **Cmd+click slot N** (macOS) / **Ctrl+click slot N** (Windows) —
  saves the current control state into slot N.
- **Alt+click slot N** — clears the slot.
- **Right-click slot N** — opens an inline rename input for a custom
  label ("Intro" / "Drop" / "Outro"). Labels persist across restarts
  through localStorage.

Try it: drag a Fader, Cmd-click slot 1 to save, drag the Fader
elsewhere, click slot 1 to ping back to the saved state.

### Preset and playlist transport

The right-column scene rail carries a Prev / Next / Shuffle row plus a
**`CYCLE` (`8B` / `16B` / `32B`)** auto-advance transport that steps
through the active playlist every 8, 16, or 32 beats automatically.
Click **Next** to advance one slot; click **Previous** to step back.

The preset rail above it uses scene-scoped disk persistence
(`PresetStoreV2`, stored in `presets.json` under `app_data_dir`):

- **Click a preset** — recalls the saved control state.
- **Cmd+click** (macOS) / **Ctrl+click** (Windows) — saves the current
  control state to that slot on disk so it persists across restarts.
- **Right-click a preset** — opens an inline rename input for a custom
  name.
- **Alt+click a preset** — clears the slot.

## 6. Confirm audio reactivity

Make sure your audio source is playing (macOS System Audio Process Tap,
music near the mic, or system-output routed through VB-Cable on Windows).
Watch the top-bar HUD and the Audio Reactivity panel below the preview hero.

- The **VU meter** in the top bar pulses with the live RMS.
- The **BpmRing** rotates phase-locked to the estimated tempo.
- The **BeatDots** strip flashes on each beat boundary.
- The **Audio Reactivity** panel's four named band tiles
  ("bass" / "low-mid" / "mid" / "high") move in proportion to the
  spectrum energy in each band. The BPM strip beneath them tracks
  the live BPM.

The four named tiles are derived from the engine's eight log-spaced
FFT bands via a documented pairwise average — see
[Audio Reactivity](audio-reactivity.md) for the reduction formula
and the full uniform catalog.

!!! tip "Live 64-band spectrum and 64-sample waveform"

    The Audio Reactivity spectrum and the Audio Uniforms 64-bar Spectrum
    surface are driven live by the audio runtime's 64-band `spectrum_64`
    FFT and 64-sample `waveform_64` time-domain waveform — matching the
    `chroma_Spectrum` sampler exposed to shaders. When no audio input is
    active, the visualizers gracefully fall back to a quiet baseline.

### Set the noise-floor threshold

If you're in a noisy room and the band tiles are jittering on HVAC
or crowd murmur, set the noise-floor gate. With audio playing,
press **`Shift+T`** to set the threshold to the current input
level. Audio hops below the threshold publish zeroed level
and hit uniforms — the band tiles go silent under the floor.

The threshold also exposes through OSC at `/audio/threshold` (see
[OSC Routes](osc-routes.md)) for show-control automation.

## 7. Where to go next

The rest of the help corpus expands on each surface:

- **[Audio Reactivity](audio-reactivity.md)** — the full uniform
  catalog, the eight-to-four band reduction, and a worked radial-pulse
  shader example.
- **[Scene Workflow](scene-workflow.md)** — the `.chroma` package
  format, the load lifecycle, and the live-reload policy authors rely
  on while iterating.
- **[Library Workflow](library-workflow.md)** — scene sources, the
  four-subdirectory bundled taxonomy, thumbnails, and the indexer.
- **[Perform Mode](perform-mode.md)** — the five panels, the Snap
  bar, the scene rail, and the adapter-pill status surface.
- **[Hotkey Reference](hotkeys-reference.md)** — the canonical
  fifty-seven row hotkey vocabulary.
- **[OSC Routes](osc-routes.md)** — wire-level routing and the
  network-conservative defaults.
- **[Settings Reference](settings-reference.md)** — every setting in
  the Settings view, with the audio / graphics / storage / network /
  entitlement sections enumerated.

For an exhaustive verification checklist of acceptance gates, see the
pre-alpha smoke checklist in the repository at
`docs/governance/pre-alpha-smoke-checklist.md`. This quickstart is the
operator-facing narrative; the smoke checklist is the test matrix.

---

<!-- Clean-room authored from src/lib/views/Welcome.svelte,
src/lib/views/Settings.svelte, src/lib/views/Library.svelte,
src/lib/views/Perform.svelte, src/lib/widgets/SceneCanvas.svelte,
docs/governance/pre-alpha-smoke-checklist.md, and
docs/governance/29-cleanroom-legal-policy-baseline.md (clean-room SOP);
never derived from Contents/ or chromaticity-planning/ per docs/governance/29. -->
