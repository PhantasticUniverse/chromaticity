<!-- SPDX-License-Identifier: CC-BY-4.0 -->
<!-- SPDX-FileCopyrightText: 2026 Chromaticity -->

# Chromaticity — Complete Scenes & Shaders Catalog

Visual reference and technical catalog of all **31 bundled `.chroma` scenes** plus Chromaticity's internal GPU shader pipelines. Every scene image below is a real `640×360` Metal GPU frame rendered directly from each package's `main.glsl` via `GpuPreviewEngine` (`t = 2.4 s`, `124 BPM`, active 8-band FFT spectrum, controls at `0.5`).

To regenerate all scene renders on macOS Metal:

```bash
cargo test -p chromaticity-app --lib render_all_bundled_scene_catalog_images -- --ignored --nocapture
```

## Summary Index

| Collection | Count | Location |
| --- | ---: | --- |
| Library Scenes (17 Bundled Performance Shaders) | 17 | `resources/scenes/library/` |
| Welcome & Onboarding Scenes (4 Guided Tutorials) | 4 | `resources/scenes/welcome/` |
| Example & Reference Scenes (10 Technical Demos) | 10 | `resources/scenes/examples/` |
| **Total bundled `.chroma` scenes** | **31** | `resources/scenes/` |

## Library Scenes (17 Bundled Performance Shaders)

Core bundled visualizers, Grandmaster showcase scenes, Showdown standouts, and Mix-ready shaders.

### Demo Kaleido (`demo-kaleido`)

![Demo Kaleido](scenes/images/demo-kaleido.png)

Six-fold radial mirror with drifting hue and a soft warp envelope.

- **Package:** `resources/scenes/library/demo-kaleido.chroma` · **Credit:** chromaticity demo · **Shader:** `main.glsl` (40 lines) · **Controls:** 6
- **Tags:** `abstract`, `geometric`
- **Control parameters:** `segments`, `rotation_speed`, `warp_amount`, `invert`, `tint`, `focus`

### Demo Spectrum (`demo-spectrum`)

![Demo Spectrum](scenes/images/demo-spectrum.png)

Three-band spectrum bars with a palette selector and gain trim.

- **Package:** `resources/scenes/library/demo-spectrum.chroma` · **Credit:** chromaticity demo · **Shader:** `main.glsl` (38 lines) · **Controls:** 4
- **Tags:** `audio`, `reactive`
- **Control parameters:** `low_band`, `mid_band`, `high_band`, `palette`

### Demo Text (`demo-text`)

![Demo Text](scenes/images/demo-text.png)

Centered glyph plate with adjustable color and scale.

- **Package:** `resources/scenes/library/demo-text.chroma` · **Credit:** chromaticity demo · **Shader:** `main.glsl` (33 lines) · **Controls:** 2
- **Tags:** `text`
- **Control parameters:** `glyph_color`, `scale`

### Cyber Filament Loom (`gm-cyber-filament-loom`)

![Cyber Filament Loom](scenes/images/gm-cyber-filament-loom.png)

Interwoven neon plasma filaments and harmonic laser threads pulsing across a deep perspective synth grid with FFT band coupling.

- **Package:** `resources/scenes/library/gm-cyber-filament-loom.chroma` · **Credit:** Chromaticity Original Library · **Shader:** `main.glsl` (65 lines) · **Controls:** 4
- **Tags:** `filaments`, `cyber`, `neon`, `synthwave`, `audio-reactive`
- **Control parameters:** `speed`, `weaveDensity`, `hueShift`, `intensity`

### Dyson Prismatic Lotus (`gm-dyson-prismatic-lotus`)

![Dyson Prismatic Lotus](scenes/images/gm-dyson-prismatic-lotus.png)

Raymarched 3D sacred-geometry crystal lotus floating above a rippling black-mirror mercury pool with a true 1-bounce planar reflection, Snell's-law RGB dispersion, Beer-Lambert jewel absorption, and caustic shafts. Features 12 live-wired controls across 4 UI groups, 5 factory presets, and a deterministic beat-synced QuickJS script.

- **Package:** `resources/scenes/library/gm-dyson-prismatic-lotus.chroma` · **Credit:** Chromaticity Grandmaster Showcase · **Shader:** `main.glsl` (276 lines) · **Controls:** 12 · **Script:** `script.js` (QuickJS) · **Presets:** 5
- **Tags:** `grandmaster`, `refraction`, `crystal`, `lotus`, `caustics`, `mirror`, `3d`
- **Control parameters:** `speed`, `audioDrive`, `bloomFold`, `poolRipple`, `kaleidoMirror`, `dispersion`, `causticGlow`, `accentTint`, `intensity`, `invertFlash`, `energyFlash`, `orbit`

### Hyperbolic Liquid-Opal Cathedral (`gm-hyperbolic-opal-cathedral`)

![Hyperbolic Liquid-Opal Cathedral](scenes/images/gm-hyperbolic-opal-cathedral.png)

Glides down an infinite 3D Kleinian-inspired vaulted fractal cathedral whose obsidian and burnished-gold ribs are draped in curl-rippled liquid-opal mercury, bathed in volumetric prismatic stained-glass god-rays and 4-tap ambient occlusion. Features 12 live-wired controls across 4 UI groups, 5 factory presets, and a deterministic beat-synced QuickJS script.

- **Package:** `resources/scenes/library/gm-hyperbolic-opal-cathedral.chroma` · **Credit:** Chromaticity Grandmaster Showcase · **Shader:** `main.glsl` (235 lines) · **Controls:** 12 · **Script:** `script.js` (QuickJS) · **Presets:** 5
- **Tags:** `grandmaster`, `cathedral`, `fractal`, `opal`, `liquid`, `godrays`, `3d`
- **Control parameters:** `speed`, `audioDrive`, `foldMorph`, `ribScale`, `mirrorNave`, `opalSheen`, `godRays`, `accentTint`, `intensity`, `strobeGate`, `vaultPulse`, `look`

### Kerr Holographic Orrery (`gm-kerr-hologram-orrery`)

![Kerr Holographic Orrery](scenes/images/gm-kerr-hologram-orrery.png)

Physical Denisyuk/Benton beveled optical-glass hologram plate framing a recessed 3D celestial orrery orbiting a gravitationally lensing Kerr singularity. Features 12 live-wired performance controls across Geometry, Motion, Optics, and Performance, 5 factory presets, and a deterministic beat-synced QuickJS drift/shockwave script.

- **Package:** `resources/scenes/library/gm-kerr-hologram-orrery.chroma` · **Credit:** Chromaticity Grandmaster Showcase · **Shader:** `main.glsl` (297 lines) · **Controls:** 12 · **Script:** `script.js` (QuickJS) · **Presets:** 5
- **Tags:** `grandmaster`, `hologram`, `black-hole`, `orrery`, `diffraction`, `3d`
- **Control parameters:** `speed`, `audioDrive`, `lensing`, `ringScale`, `mirrorFold`, `dispersion`, `glassGlare`, `accentTint`, `intensity`, `strobeGate`, `dropShockwave`, `tilt`

### Quantum Ferro-Chromatic Singularity (`gm-quantum-ferro-nebula`)

![Quantum Ferro-Chromatic Singularity](scenes/images/gm-quantum-ferro-nebula.png)

Transcendent 3D psychedelic flow uniting a gyroid-sculpted liquid-chrome and black-opal ferrofluid sculpture with a volumetric 3D quantum-orbital interference cloud (|psi1 + psi2 + psi3|^2). Features 12 live-wired controls across 4 UI groups, 5 factory presets, and a deterministic beat-synced QuickJS script.

- **Package:** `resources/scenes/library/gm-quantum-ferro-nebula.chroma` · **Credit:** Chromaticity Grandmaster Showcase · **Shader:** `main.glsl` (213 lines) · **Controls:** 12 · **Script:** `script.js` (QuickJS) · **Presets:** 5
- **Tags:** `grandmaster`, `psychedelic`, `quantum`, `liquid-chrome`, `volumetric`, `milkdrop`, `3d`
- **Control parameters:** `speed`, `audioDrive`, `warp`, `ribbonMix`, `mirrorAxis`, `quantumGlow`, `chromeSheen`, `accentTint`, `intensity`, `invertSolar`, `quantumSurge`, `focus`

### Voronoi Crystal Bloom (`gm-voronoi-crystal-bloom`)

![Voronoi Crystal Bloom](scenes/images/gm-voronoi-crystal-bloom.png)

Faceted luminous Voronoi crystal cells with internal caustic ridges, pearlescent shading, and beat-synchronized crystalline bloom.

- **Package:** `resources/scenes/library/gm-voronoi-crystal-bloom.chroma` · **Credit:** Chromaticity Original Library · **Shader:** `main.glsl` (83 lines) · **Controls:** 4
- **Tags:** `voronoi`, `crystal`, `cells`, `caustics`, `audio-reactive`
- **Control parameters:** `speed`, `cellScale`, `hueShift`, `intensity`

### Dichroic Monolith (`holo-dichroic-monolith`)

![Dichroic Monolith](scenes/images/holo-dichroic-monolith.png)

Floating beveled dichroic crystal monolith suspended inside an iridescent holographic prism tunnel with bass-driven facet refraction and chromatic rim glow.

- **Package:** `resources/scenes/library/holo-dichroic-monolith.chroma` · **Credit:** Chromaticity Original Library · **Shader:** `main.glsl` (105 lines) · **Controls:** 4
- **Tags:** `hologram`, `monolith`, `dichroic`, `tunnel`, `3d`, `audio-reactive`
- **Control parameters:** `speed`, `audioDrive`, `dispersion`, `intensity`

### Alien Ferrofluid Crown (`psy-alien-ferrofluid-crown`)

![Alien Ferrofluid Crown](scenes/images/psy-alien-ferrofluid-crown.png)

Audio-reactive 3D magnetic ferrofluid crown with harmonic Rosensweig spikes, thin-film iridescence, and liquid chrome reflections.

- **Package:** `resources/scenes/library/psy-alien-ferrofluid-crown.chroma` · **Credit:** Chromaticity Original Library · **Shader:** `main.glsl` (100 lines) · **Controls:** 4
- **Tags:** `ferrofluid`, `fluid`, `metallic`, `3d`, `psychedelic`, `audio-reactive`
- **Control parameters:** `speed`, `spikeGain`, `iridescence`, `intensity`

### Psy Liquid Opal Flow (`psy-liquid-opal-flow`)

![Psy Liquid Opal Flow](scenes/images/psy-liquid-opal-flow.png)

4-octave curl-advected 3D fluid heightfield with central-difference surface normals, thin-film spectral interference, and procedural studio-chrome reflections. Delivers hyper-glossy liquid mercury waves gleaming with deep indigo, electric cyan, molten gold, and magenta opal oil-slicks. Tweak speed (flow velocity), intensity (exposure), turbulence (curl warp relief), iridescence (thin-film phase), chrome (mirror sheen), and focus (camera drift).

- **Package:** `resources/scenes/library/psy-liquid-opal-flow.chroma` · **Credit:** Chromaticity Showcase · **Shader:** `main.glsl` (208 lines) · **Controls:** 6
- **Tags:** `psychedelic`, `liquid`, `opal`, `chrome`, `iridescent`, `milkdrop`
- **Control parameters:** `speed`, `intensity`, `turbulence`, `iridescence`, `chrome`, `focus`

### Bioluminescent Alien Reef (`showdown-biolum-reef`)

![Bioluminescent Alien Reef](scenes/images/showdown-biolum-reef.png)

Raymarches an underwater alien seabed with smooth-blended swaying coral spires, pulsing hollow-bell jellyfish with undulating SDF tendrils, volumetric caustic light shafts from above, and sparkling plankton. Visually special for its translucent cyan-violet-amber subsurface jellyfish glow and deep abyssal atmospheric depth. Controls: speed (swim & drift pace), intensity (bioluminescent gain), current (tentacle & coral sway strength), invert (negative mode), hue_shift (bioluminescent palette), drift XY (camera aim).

- **Package:** `resources/scenes/library/showdown-biolum-reef.chroma` · **Credit:** Chromaticity Showdown · **Shader:** `main.glsl` (275 lines) · **Controls:** 6
- **Tags:** `3d`, `raymarching`, `underwater`, `bioluminescent`, `organic`
- **Control parameters:** `speed`, `intensity`, `current`, `invert`, `hue_shift`, `drift`

### Showdown Black Hole (`showdown-black-hole`)

![Showdown Black Hole](scenes/images/showdown-black-hole.png)

Relativistic gravitational-lensing singularity with Doppler-shifted accretion disk, warped starfield, and beat-reactive photon ring.

- **Package:** `resources/scenes/library/showdown-black-hole.chroma` · **Credit:** Chromaticity Original Library · **Shader:** `main.glsl` (83 lines) · **Controls:** 4
- **Tags:** `black-hole`, `space`, `rings`, `lensing`, `audio-reactive`
- **Control parameters:** `spin`, `lensing`, `temperature`, `intensity`

### Cyber Torus Knot (`showdown-cyber-torus-knot`)

![Cyber Torus Knot](scenes/images/showdown-cyber-torus-knot.png)

Evaluates a seamless 3-branch modular (3,5) torus knot SDF with FFT-modulated helical fluted ribs, analytical tetrahedral normals, and a 1-bounce raymarched reflection on an obsidian mirror floor. Visually special for its liquid-chrome thin-film iridescent Fresnel sheen, studio softbox reflections, and subsurface neon halo. Controls: speed (knot rotation & flow), intensity (HDR exposure), rib_twist (helical rib relief depth), invert (negative mode), hue_shift (thin-film spectrum shift), orbit XY (camera azimuth & elevation).

- **Package:** `resources/scenes/library/showdown-cyber-torus-knot.chroma` · **Credit:** Chromaticity Showdown · **Shader:** `main.glsl` (224 lines) · **Controls:** 6
- **Tags:** `3d`, `raymarching`, `torus-knot`, `iridescent`, `chrome`
- **Control parameters:** `speed`, `intensity`, `rib_twist`, `invert`, `hue_shift`, `orbit`

### Spectral Prism Refraction (`showdown-prism-refraction`)

![Spectral Prism Refraction](scenes/images/showdown-prism-refraction.png)

Raymarches a faceted floating crystal octahedron over a dark obsidian mirror plane, splitting a sweeping white-cyan laser beam into a 7-band volumetric RGB dispersion fan with anisotropic floor caustics and planar crystal reflections. Visually special for its per-channel RGB internal refraction sparkle and crisp Pink-Floyd-meets-optics caustic projections. Controls: speed (crystal & laser sweep speed), intensity (HDR bloom), dispersion (spectral fan spread & IOR separation), invert (negative mode), hue_shift (spectrum offset), beam_angle XY (camera orbit & elevation).

- **Package:** `resources/scenes/library/showdown-prism-refraction.chroma` · **Credit:** Chromaticity Showdown · **Shader:** `main.glsl` (266 lines) · **Controls:** 6
- **Tags:** `3d`, `raymarching`, `prism`, `optics`, `refraction`
- **Control parameters:** `speed`, `intensity`, `dispersion`, `invert`, `hue_shift`, `beam_angle`

### Wind-Carved Dunes (`wind-carved-dunes`)

![Wind-Carved Dunes](scenes/images/wind-carved-dunes.png)

Slow sand dunes shifting under desert wind

- **Package:** `resources/scenes/library/wind-carved-dunes.chroma` · **Credit:** operator demo · **Shader:** `main.glsl` (117 lines) · **Controls:** 6
- **Tags:** `dune`, `sand`, `wave`
- **Control parameters:** `speed`, `intensity`, `warp`, `invert`, `tint`, `focus`

## Welcome & Onboarding Scenes (4 Guided Tutorials)

Interactive starter scenes shipped for first-run orientation, control tours, and quick-start workflows.

### Controls Tour (`controls-tour`)

![Controls Tour](scenes/images/controls-tour.png)

Comprehensive control widget showcase covering every CP-01 input kind: slider, knob, toggle, color, xy, and dropdown. The tour scene helps onboarding flows surface every Inspector widget the runtime can render.

- **Package:** `resources/scenes/welcome/controls-tour.chroma` · **Credit:** chromaticity · **Shader:** `main.glsl` (33 lines) · **Controls:** 6
- **Tags:** `onboarding`, `welcome`, `controls`, `showcase`
- **Control parameters:** `amplitude`, `phase`, `invert`, `highlight`, `anchor`, `preset`

### First Cue (`first-cue`)

![First Cue](scenes/images/first-cue.png)

Single-cue starter scene illustrating a transition from a calm baseline to an emphasis state via a fade ratio and an emphasis color, paired with three cue-pacing controls newcomers can drive from a hotkey or playlist transition.

- **Package:** `resources/scenes/welcome/first-cue.chroma` · **Credit:** chromaticity · **Shader:** `main.glsl` (31 lines) · **Controls:** 5
- **Tags:** `onboarding`, `welcome`, `transition`
- **Control parameters:** `fade_ratio`, `emphasis`, `hold_seconds`, `calm_color`, `emphasis_color`

### Quick Start (`quick-start`)

![Quick Start](scenes/images/quick-start.png)

Minimal four-control onboarding scene combining a brightness slider, a contrast knob, a saturation slider, and a tint color so newcomers can sweep every primary widget kind in one place.

- **Package:** `resources/scenes/welcome/quick-start.chroma` · **Credit:** chromaticity · **Shader:** `main.glsl` (30 lines) · **Controls:** 4
- **Tags:** `onboarding`, `welcome`, `controls`
- **Control parameters:** `brightness`, `contrast`, `saturation`, `tint`

### Welcome to Chromaticity (`welcome`)

![Welcome to Chromaticity](scenes/images/welcome.png)

First-launch onboarding scene with a slow centered gradient, an adjustable accent tint, and an introduction-message scale.

- **Package:** `resources/scenes/welcome/welcome.chroma` · **Credit:** chromaticity · **Shader:** `main.glsl` (34 lines) · **Controls:** 3
- **Tags:** `onboarding`, `welcome`
- **Control parameters:** `intro_scale`, `drift_speed`, `accent`

## Example & Reference Scenes (10 Technical Demos)

Focused single-concept scenes demonstrating audio reactivity, OSC binding, media mirroring, hotkeys, and transitions.

### Audio-Reactive Demo (`audio-reactive-demo`)

![Audio-Reactive Demo](scenes/images/audio-reactive-demo.png)

Minimal radial demonstration scene exercising bass, low-mid, high-mid, and treble bands with per-band size, brightness, hue, and pulse trims.

- **Package:** `resources/scenes/examples/audio-reactive-demo.chroma` · **Credit:** chromaticity · **Shader:** `main.glsl` (32 lines) · **Controls:** 6
- **Tags:** `audio`, `reactive`, `example`
- **Control parameters:** `bass_gain`, `low_mid_gain`, `high_mid_gain`, `treble_gain`, `pulse`, `tint`

### Bass Pulse (`bass-pulse`)

![Bass Pulse](scenes/images/bass-pulse.png)

Single-band bass-driven pulse demo. A bass-gain slider controls the inbound audio sensitivity; a pulse-curve knob shapes the response envelope; an attack and a release slider govern the post-strike settle. Demonstrates the chromaticity-native audio-reactivity surface at its narrowest single-band cross-section.

- **Package:** `resources/scenes/examples/bass-pulse.chroma` · **Credit:** chromaticity · **Shader:** `main.glsl` (32 lines) · **Controls:** 5
- **Tags:** `audio`, `reactive`, `example`, `bass`
- **Control parameters:** `bass_gain`, `pulse_curve`, `attack`, `release`, `pulse_color`

### Four-Band Reactive (`four-band-reactive`)

![Four-Band Reactive](scenes/images/four-band-reactive.png)

Four-band audio split (low, low-mid, high-mid, high) feeding distinct color tiles, demonstrating the chromaticity-native 8 -> 4 reduction the AudioReactivity widget consumes. Per-band saturation and per-band lift controls let authors trim each band independently.

- **Package:** `resources/scenes/examples/four-band-reactive.chroma` · **Credit:** chromaticity · **Shader:** `main.glsl` (32 lines) · **Controls:** 8
- **Tags:** `audio`, `reactive`, `example`, `spectrum`
- **Control parameters:** `low_band_gain`, `low_mid_gain`, `high_mid_gain`, `high_band_gain`, `band_lift`, `saturation`, `low_color`, `high_color`

### Hotkey Cycle (`hotkey-cycle`)

![Hotkey Cycle](scenes/images/hotkey-cycle.png)

Preset cycling scene driven by hotkey-bound bang controls. Four named bang triggers (next, previous, reset, randomize) advance a four-step preset selector dropdown that downstream cues can read. Author-facing fixture demonstrating the hotkey -> bang -> selector pattern.

- **Package:** `resources/scenes/examples/hotkey-cycle.chroma` · **Credit:** chromaticity · **Shader:** `main.glsl` (34 lines) · **Controls:** 7
- **Tags:** `hotkeys`, `example`, `presets`
- **Control parameters:** `preset_index`, `next_preset`, `previous_preset`, `reset_preset`, `randomize`, `intensity`, `accent`

### Media Mirror (`media-mirror`)

![Media Mirror](scenes/images/media-mirror.png)

Minimal scene-media example: folds the selected media source (webcam, display, media file, or test card) into a rotating kaleidoscope with beat-synced ring accents. With no media selected it falls back to a soft animated gradient. Demonstrates chroma_Media, _isMediaActive and _textureMedia.

- **Package:** `resources/scenes/examples/media-mirror.chroma` · **Credit:** chromaticity · **Shader:** `main.glsl` (48 lines) · **Controls:** 3
- **Tags:** `media`, `example`, `kaleidoscope`, `webcam`
- **Control parameters:** `segments`, `zoom`, `spin`

### OSC Grid (`osc-grid`)

![OSC Grid](scenes/images/osc-grid.png)

Multi-cell OSC grid example. Sixteen scalar cells expressed as four routed group sliders plus four toggle gates form a coarse 4x4 mapping surface remote OSC senders can drive simultaneously. Author-facing fixture for grid-routing chrome and OSC route-prefix collision exercises.

- **Package:** `resources/scenes/examples/osc-grid.chroma` · **Credit:** chromaticity · **Shader:** `main.glsl` (31 lines) · **Controls:** 9
- **Tags:** `osc`, `example`, `grid`, `remote`
- **Control parameters:** `row_a`, `row_b`, `row_c`, `row_d`, `gate_a`, `gate_b`, `gate_c`, `gate_d`, `grid_tint`

### OSC Listener (`osc-listener`)

![OSC Listener](scenes/images/osc-listener.png)

Single-channel OSC listener example. A scalar slider and a 2D position xy control are routable from external OSC senders under the chromaticity-native /chroma/ route prefix. Author-facing fixture demonstrating how three OSC-bound controls compose into a minimal remote-driven scene.

- **Package:** `resources/scenes/examples/osc-listener.chroma` · **Credit:** chromaticity · **Shader:** `main.glsl` (31 lines) · **Controls:** 5
- **Tags:** `osc`, `example`, `remote`
- **Control parameters:** `intensity`, `active`, `position`, `trail`, `trail_color`

### Transition Cut (`transition-cut`)

![Transition Cut](scenes/images/transition-cut.png)

Hard-transition example with an instantaneous cut between an A-state and a B-state, gated by a state toggle. Pairs the cut surface with a guard delay slider and an emphasis slider for the post-cut hold. Author-facing fixture for the hard-transition CP-09 ingestion path.

- **Package:** `resources/scenes/examples/transition-cut.chroma` · **Credit:** chromaticity · **Shader:** `main.glsl` (30 lines) · **Controls:** 6
- **Tags:** `transition`, `example`, `cut`, `hard`
- **Control parameters:** `state`, `guard_delay`, `emphasis`, `trigger`, `a_color`, `b_color`

### Transition Fade (`transition-fade`)

![Transition Fade](scenes/images/transition-fade.png)

Smooth-transition example pairing a fade ratio slider with a duration knob and a cue-curve dropdown (linear, ease-in, ease-out, ease-in-out). Author-facing fixture exercising the smooth-transition cue-curve selection surface that the CueTransitionCurve widget renders.

- **Package:** `resources/scenes/examples/transition-fade.chroma` · **Credit:** chromaticity · **Shader:** `main.glsl` (30 lines) · **Controls:** 5
- **Tags:** `transition`, `example`, `fade`, `smooth`
- **Control parameters:** `fade_ratio`, `duration_seconds`, `cue_curve`, `from_color`, `to_color`

### Uniform Palette (`uniform-palette`)

![Uniform Palette](scenes/images/uniform-palette.png)

Authoring-side palette example exercising every Inspector widget kind in one scene: slider, knob, toggle, color, xy, and dropdown. Useful as a reference fixture when wiring new control types into the runtime or smoke-testing widget rendering.

- **Package:** `resources/scenes/examples/uniform-palette.chroma` · **Credit:** chromaticity · **Shader:** `main.glsl` (30 lines) · **Controls:** 7
- **Tags:** `controls`, `example`, `showcase`
- **Control parameters:** `primary_amount`, `fine_trim`, `active`, `primary_color`, `secondary_color`, `focal_point`, `blend_mode`

## Internal Engine GPU Shaders (WGSL)

In addition to the 31 `.chroma` GLSL 4.50 scene packages above, Chromaticity's `engine/render` crate ships five internal WGSL/GLSL GPU passes:

| Shader / Pass | File | Purpose |
| --- | --- | --- |
| Program Compositor | `engine/render/src/program_compositor.rs` | Up to 16-layer Mix GPU compositor with transforms, program-space crop, mirror, quad mirror, box-filtered minification, full-res YCbCr chroma key & Rec. 709 luma key, CSS-matched colour grade, W3C blend modes, 9-tap Gaussian blur, 8-tap bloom, stylize FX (vignette, chromatic aberration, scanlines), and Studio Mode GPU transitions (A/B dissolve, Wipe L/R/U/D, Slide L/R) (`p50 = 2.65 ms` at 720p with keyed 1080p + 4K minified layers on Metal). |
| Multi-Layer Compositor | `engine/render/src/compositor.rs` | Core wgpu blend/keying stack (`normal`, `screen`, `add`, `multiply`, `overlay`, `hard-light`, `difference`, `exclusion`, `luma-key`, `chroma-key`). |
| Meta Controls Post-Pass | `engine/render/src/meta_pass.rs` | Real-time GPU colour post-processing (hue shift, saturation, contrast, brightness, strobe/blackout). |
| Transition Crossfade Pass | `engine/render/src/composition.rs` | Zero-readback GPU crossfade pass for ADR-007 warm scene switching. |
| BGRA→NV12 Compute Pass | `engine/render/src/nv12_convert.rs` | BT.709 limited/full-range GPU compute shader converting RGBA/BGRA frames to NV12 planes for hardware encoders. |

## Shader & Script Runtime Surface

Native `.chroma` scenes share a deterministic GPU + QuickJS runtime contract across preview, native stage output, and Mix program rendering:

- **Shader controls (32 channels):** Packed into `chroma_Ctrl0..7` (`vec4` × 8) so scenes with up to 32 controls bind directly without truncation.
- **Custom script uniforms (16 slots):** `script.js` `setUniform` writes into a 16-float UBO table exposed to shaders as `chroma_ScriptUniform0..3`.
- **Audio spectrum & waveform (`64×1` `chroma_Spectrum`):** Two-channel live GPU texture (`R` = 64-band FFT magnitude, `G` = 64-sample time-domain waveform).
- **QuickJS runtime helpers:** `setControl`, range-scaled deterministic `randomizeControl`, `defaultControl`, `BPMCounter`, `Timer`, `Vec2`, and `Vec3`.
