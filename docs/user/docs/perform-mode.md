---
doc-type: howto
---

<!--
SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
SPDX-FileCopyrightText: 2026 Chromaticity
-->

# Perform Mode

Perform mode is the operator's main runtime surface during a show. It
arranges live scene controls, the meta colour pipeline, the media
strip, the preview hero, the audio-reactivity panel, and the scene
rail into a single dense layout that is reachable without opening
nested panels.

## The five panels

The Perform view is laid out across three columns:

| Column | Panels |
| --- | --- |
| Left | Scene Controls, Meta Controls, Media Strip |
| Middle | Preview hero, Audio Reactivity panel |
| Right | Scene rail with Perform / Edit toggle, Setlist selector, Prev / Next / Shuffle row, scrollable scene list |

Every interactive element on the surface is reachable through both
mouse and keyboard.

## Scene Controls

The Scene Controls panel surfaces every author-declared control for
the currently active scene as a typed widget — sliders for numeric
parameters, toggles for booleans, swatches for colours, and combo
selectors for enumerations. Each control row carries a per-control
hotkey-hint badge; while a control has keyboard focus, the
control-focused hotkeys take effect:

| Key | Action |
| --- | --- |
| `D` | Set the focused control to its default value |
| `R` | Set the focused control to a random value in its range |
| `P` | Set the focused control to its value in the active preset |
| `L` | Toggle the lock state (the locked control ignores randomisation) |

The full operator hotkey vocabulary lives at
[Hotkey Reference](hotkeys-reference.md).

## Meta Controls

The Meta Controls panel exposes the scene-agnostic colour and transform
pipeline. A GPU post-pass (`engine/render/src/meta_pass.rs`) applies the
nine active controls — `invert`, `brightness`, `gamma`, `contrast`,
`hue`, `saturation`, `vert mirror`, `hor mirror`, and `limit colors` —
to every frame `render_gpu_frame` produces, so the adjustments carry
through to both the Perform preview and stage output. When every control
is at its default the pass is skipped. Scene-side `_Meta*` shader
uniforms and custom duotone swatch anchors remain planned. The hotkeys `M` / `B` / `G` / `C` / `H` / `Y` enter modal
slider-adjust mode against the matching meta control; `Esc` exits.

## The Preview hero

The Preview hero shows the live render output. It mirrors the actual
output surface so the operator sees exactly what the audience sees.
Beneath the preview, the [Audio Reactivity](audio-reactivity.md)
panel surfaces the live audio uniforms — four named band tiles, the
BPM strip, and the FFT visualiser.

## The Scene rail

The right-column scene rail surfaces:

- A four-button rail to switch between Scenes / Presets / Edit /
  Add modes.
- A Perform / Edit toggle that gates the Author surface (Edit mode is
  capability-gated by `authoring.edit`).
- A Setlist selector pinning the active playlist.
- A Prev / Next / Shuffle row mirroring the playlist transport
  hotkeys (`<-` / `->` / `Space`), plus the **`CYCLE` (`8B` / `16B` /
  `32B`)** beat-synced auto-advance transport.
- User-named scene presets persisted to disk (`PresetStoreV2`): click
  to recall, `Cmd+click` / `Ctrl+click` to save, **right-click** for
  inline rename, and **`Alt+click`** to clear.
- A scrollable list of every scene in the active setlist, with the
  current scene highlighted.

## The Snap bar

A Snap bar persists across the bottom of Perform mode with **8**
quick-recall slots in the UI bar, addressed by `1` through `8` in
operator focus (the underlying engine supports 16 slots). Click a slot
to recall, `Cmd+click` / `Ctrl+click` to save the current control
state, `Alt+click` to clear, and right-click to rename inline.

The Snap surface is the chromaticity-native naming for what the
`compat-syn-v1` OSC routes still call `favslots` — see
[OSC Routes](osc-routes.md) for the wire-level mapping.

## TopBar adapter pills

The persistent TopBar HUD across the top of Chromaticity renders live
status pills and quick-action controls:

- Always-present runtime pills: **`AUDIO`**, **`MIDI`**, and **`OSC`**.
- Conditional session pills: **`MIDI CLK`** (when external MIDI Clock
  sync is active), **`● TWITCH`** and **`CHAT`** (during a live
  broadcast), and **`MONITOR`** (toggleable stage monitor dock on
  secondary views; hidden on Perform, Mix, Welcome, and Settings).
- Output & capture controls: **`REC`** (local fMP4 recording) and
  **`OUTPUT`** (`OUTPUT · ON` / `CLOSE OUTPUT?` for the stage output
  window).

Each adapter pill surfaces:

- A connectivity dot (online / degraded / offline).
- The active target, device, or port state.
- A click target opening the corresponding inspector or settings view.

When an adapter is degraded, a one-line banner appears at the top of
the view explaining the cause and pointing at Settings for the recovery
action.

## Why Perform mode is the default

Perform mode is the surface every operator hits first because it
balances density with safety: every common live action is reachable
without nesting, and the destructive actions (Snap clear, scene
delete) require either a confirmation prompt or a modifier.
The Author and Library views are routed under their own sidebar
entries for the iteration loops where density beats safety the other
way around.

---

<!-- Clean-room authored from src/lib/views/Perform.svelte, src/lib/data/hotkeys.ts (operator hotkey vocabulary), docs/architecture/42-operator-hotkey-map.md, and docs/governance/29-cleanroom-legal-policy-baseline.md; never derived from Contents/ or chromaticity-planning/ per docs/governance/29. -->
