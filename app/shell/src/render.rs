// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Shell-side live GPU preview renderer backed by `chromaticity-render`
//! (`wgpu 26` + `naga 26` GLSL 4.50 → SPIR-V).
//!
//! Uses an explicit [`GpuRenderState`] discriminated enum (`Idle` |
//! `Active` | `Error`) and lazily acquires a long-lived
//! [`MultipassRenderer`] on first frame render so unit tests without a
//! GPU or scenes without `main.glsl` incur zero GPU startup cost.

use chromaticity_audio::{AudioUniformSnapshot, SynAudioEnvelopeBank, SynAudioEnvelopes};
use chromaticity_render::{
    CachedMultipass, CachedSinglePass, CrossfadePass, MediaKind, MetaColorConfig, MetaPostPass,
    MultipassRenderer, MultipassSpec, PassDef, PassInputBinding, TargetFormat,
    TransitionOrchestrator, UniformInput, UniformValue, read_texture_rgba8, resolve_includes_multi,
};
use chromaticity_scene::loader::parse_scene_json;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Clean-room GLSL 4.50 implementations of standard SSF helper functions
/// injected automatically when a fragment shader references them without
/// defining its own.
const SSF_GLSL_HELPER_PRELUDE: &str = r#"
// --- Chromaticity SSF GLSL Helper Prelude ---
float _map(float v, float inMin, float inMax, float outMin, float outMax) {
    float denom = max(abs(inMax - inMin), 1e-6);
    float t = (v - inMin) / (inMax >= inMin ? denom : -denom);
    return outMin + t * (outMax - outMin);
}
float _smin(float a, float b, float k) {
    float h = max(k - abs(a - b), 0.0) / max(k, 1e-6);
    return min(a, b) - h * h * k * 0.25;
}
vec2 _rotate(vec2 p, float a) {
    float c = cos(a);
    float s = sin(a);
    return vec2(c * p.x - s * p.y, s * p.x + c * p.y);
}
vec2 _toPolar(vec2 xy) {
    return vec2(length(xy), atan(xy.y, xy.x));
}
vec2 _fromPolar(vec2 rt) {
    return vec2(cos(rt.y), sin(rt.y)) * rt.x;
}
vec2 _toRect(vec2 rt) {
    return _fromPolar(rt);
}
vec3 _rgb2hsv(vec3 c) {
    vec4 K = vec4(0.0, -1.0 / 3.0, 2.0 / 3.0, -1.0);
    vec4 p = mix(vec4(c.bg, K.wz), vec4(c.gb, K.xy), step(c.b, c.g));
    vec4 q = mix(vec4(p.xyw, c.r), vec4(c.r, p.yzx), step(p.x, c.r));
    float d = q.x - min(q.w, q.y);
    float e = 1.0e-10;
    return vec3(abs(q.z + (q.w - q.y) / (6.0 * d + e)), d / (q.x + e), q.x);
}
vec3 _hsv2rgb(vec3 c) {
    vec3 p = abs(fract(c.xxx + vec3(1.0, 2.0 / 3.0, 1.0 / 3.0)) * 6.0 - 3.0);
    return c.z * mix(vec3(1.0), clamp(p - 1.0, 0.0, 1.0), c.y);
}
float _hash21(vec2 p) {
    p = fract(p * vec2(123.34, 456.21));
    p += dot(p, p + 45.32);
    return fract(p.x * p.y);
}
float _noise(vec2 p) {
    vec2 i = floor(p);
    vec2 f = fract(p);
    f = f * f * (3.0 - 2.0 * f);
    float a = _hash21(i);
    float b = _hash21(i + vec2(1.0, 0.0));
    float c = _hash21(i + vec2(0.0, 1.0));
    float d = _hash21(i + vec2(1.0, 1.0));
    return mix(mix(a, b, f.x), mix(c, d, f.x), f.y);
}
float _fbm(vec2 p) {
    float v = 0.0;
    float amp = 0.5;
    for (int i = 0; i < 4; i++) {
        v += amp * _noise(p);
        p *= 2.02;
        amp *= 0.5;
    }
    return v;
}
// --- End SSF GLSL Helper Prelude ---
"#;

/// One scene media frame pushed from the webview (`push_scene_media_frame`):
/// tightly packed RGBA8, row 0 = top.
#[derive(Debug)]
pub struct SceneMediaFrame {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Source category (`chroma_MediaType`).
    pub kind: MediaKind,
    /// `width * height * 4` RGBA8 bytes.
    pub rgba: Vec<u8>,
}

/// Native `chroma_Media` declarations and catalog media helpers
/// (`docs/architecture/36-reactive-symbol-catalog.md` §1.5 and §4.5),
/// injected when a native shader references them. Binds the renderer's
/// group-1 media input (`chromaticity_render::MediaInput`).
const MEDIA_GLSL_PRELUDE: &str = r#"
// --- Chromaticity media prelude (chroma_Media, bind group 1) ---
layout(set = 1, binding = 0) uniform texture2D _chroma_media_tex;
layout(set = 1, binding = 1) uniform sampler _chroma_media_samp;
layout(set = 1, binding = 2, std140) uniform _ChromaMediaInfo {
    vec4 _chroma_media_info;
    vec4 _chroma_media_target;
};
#define chroma_Media sampler2D(_chroma_media_tex, _chroma_media_samp)
#define chroma_MediaType (_chroma_media_info.y)
bool _isMediaActive() { return _chroma_media_info.x > 0.5; }
vec4 _textureMedia(vec2 uv) { return texture(chroma_Media, uv); }
vec4 _textureMedia(vec2 uv, float lod) { return textureLod(chroma_Media, uv, lod); }
vec4 _chroma_media_mask(vec4 c) {
    float lum = dot(c.rgb, vec3(0.299, 0.587, 0.114));
    return vec4(vec3(lum), c.a);
}
vec4 _textureMediaAsMask(vec2 uv) { return _chroma_media_mask(_textureMedia(uv)); }
vec4 _textureMediaAsMask(vec2 uv, float lod) { return _chroma_media_mask(_textureMedia(uv, lod)); }
vec2 _chroma_media_frag_uv() { return gl_FragCoord.xy / max(_chroma_media_target.xy, vec2(1.0)); }
vec4 _loadMedia() { return _textureMedia(_chroma_media_frag_uv()); }
vec4 _loadMedia(vec2 offset) { return _textureMedia(_chroma_media_frag_uv() + offset); }
vec4 _loadMedia(float lod) { return _textureMedia(_chroma_media_frag_uv(), lod); }
vec4 _loadMedia(vec2 offset, float lod) { return _textureMedia(_chroma_media_frag_uv() + offset, lod); }
vec4 _loadMediaAsMask() { return _chroma_media_mask(_loadMedia()); }
vec4 _loadMediaAsMask(vec2 offset) { return _chroma_media_mask(_loadMedia(offset)); }
vec4 _loadMediaAsMask(float lod) { return _chroma_media_mask(_loadMedia(lod)); }
vec4 _loadMediaAsMask(vec2 offset, float lod) { return _chroma_media_mask(_loadMedia(offset, lod)); }
"#;

/// `true` when `source` declares or defines a function called `name`
/// (the identifier is preceded by a GLSL return type such as `vec4`), as
/// opposed to merely calling it.
fn defines_glsl_function(source: &str, name: &str) -> bool {
    const RETURN_TYPES: &[&str] = &["void", "bool", "float", "int", "vec2", "vec3", "vec4"];
    let pattern = format!("{name}(");
    let bytes = source.as_bytes();
    let mut from = 0usize;
    while let Some(rel) = source[from..].find(&pattern) {
        let at = from + rel;
        from = at + pattern.len();
        if at > 0 && (bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'_') {
            continue;
        }
        let before = source[..at].trim_end();
        if RETURN_TYPES.iter().any(|t| {
            before.ends_with(t) && {
                let cut = before.len() - t.len();
                cut == 0 || !before.as_bytes()[cut - 1].is_ascii_alphanumeric()
            }
        }) {
            return true;
        }
    }
    false
}

/// Inject [`MEDIA_GLSL_PRELUDE`] after `#version ...` when a native shader
/// references `chroma_Media` or a media helper and does not already bind
/// the media input itself (imported shaders get it from the import bridge).
fn inject_media_prelude_if_needed(source: &str) -> String {
    const MARKERS: &[&str] = &[
        "chroma_Media",
        "_textureMedia",
        "_loadMedia",
        "_isMediaActive",
    ];
    const HELPERS: &[&str] = &[
        "_isMediaActive",
        "_textureMedia",
        "_textureMediaAsMask",
        "_loadMedia",
        "_loadMediaAsMask",
    ];
    if source.contains("_chroma_media_tex")
        || !MARKERS.iter().any(|m| source.contains(m))
        || HELPERS.iter().any(|h| defines_glsl_function(source, h))
    {
        return source.to_string();
    }
    if let Some(ver_pos) = source.find("#version") {
        if let Some(nl_rel) = source[ver_pos..].find('\n') {
            let split = ver_pos + nl_rel + 1;
            let mut out = String::with_capacity(source.len() + MEDIA_GLSL_PRELUDE.len());
            out.push_str(&source[..split]);
            out.push_str(MEDIA_GLSL_PRELUDE);
            out.push_str(&source[split..]);
            return out;
        }
    }
    format!("{MEDIA_GLSL_PRELUDE}\n{source}")
}

/// Inject [`SSF_GLSL_HELPER_PRELUDE`] after `#version ...` when a shader calls
/// standard SSF helper functions without declaring them locally.
fn inject_ssf_helpers_if_needed(source: &str) -> String {
    const MARKERS: &[&str] = &[
        "_map(",
        "_smin(",
        "_rotate(",
        "_toPolar(",
        "_fromPolar(",
        "_toRect(",
        "_rgb2hsv(",
        "_hsv2rgb(",
        "_noise(",
        "_fbm(",
    ];
    let needs_prelude = MARKERS.iter().any(|m| source.contains(m))
        && !source.contains("Chromaticity SSF GLSL Helper Prelude")
        && !source.contains("_chroma_safe_pow");
    if !needs_prelude {
        return source.to_string();
    }
    if let Some(ver_pos) = source.find("#version") {
        if let Some(nl_rel) = source[ver_pos..].find('\n') {
            let split = ver_pos + nl_rel + 1;
            let mut out = String::with_capacity(source.len() + SSF_GLSL_HELPER_PRELUDE.len());
            out.push_str(&source[..split]);
            out.push_str(SSF_GLSL_HELPER_PRELUDE);
            out.push_str(&source[split..]);
            return out;
        }
    }
    format!("{SSF_GLSL_HELPER_PRELUDE}\n{source}")
}

/// Native 64-band `chroma_Spectrum` declarations (bind group 1, bindings 3..4),
/// injected when a native shader references `chroma_Spectrum` without binding
/// `_chroma_spectrum_tex` itself.
const SPECTRUM_GLSL_PRELUDE: &str = r#"
// --- Chromaticity 64-band spectrum prelude (chroma_Spectrum, bind group 1) ---
layout(set = 1, binding = 3) uniform texture2D _chroma_spectrum_tex;
layout(set = 1, binding = 4) uniform sampler _chroma_spectrum_samp;
#define chroma_Spectrum sampler2D(_chroma_spectrum_tex, _chroma_spectrum_samp)
"#;

/// Custom `script.js` uniform block declaration (`chroma_ScriptUniform0..3`,
/// bind group 1, binding 5).
const SCRIPT_UNIFORMS_GLSL_BLOCK: &str = r#"
// --- Chromaticity custom script.js uniforms (bind group 1, binding 5) ---
layout(set = 1, binding = 5, std140) uniform _ChromaScriptUniforms {
    vec4 chroma_ScriptUniform0;
    vec4 chroma_ScriptUniform1;
    vec4 chroma_ScriptUniform2;
    vec4 chroma_ScriptUniform3;
};
"#;

/// Number of custom scalar `script.js` uniform slots exposed across
/// `chroma_ScriptUniform0..3` (4 `vec4` uniforms = 16 independent float channels).
pub const MAX_SCRIPT_UNIFORMS: usize = 16;

/// Fixed-size array of custom `script.js` scalar uniform values.
pub type ScriptUniformValues = [f32; MAX_SCRIPT_UNIFORMS];

/// Deterministic mapping of up to [`MAX_SCRIPT_UNIFORMS`] custom `script.js`
/// `setUniform('name', value)` keys to `chroma_ScriptUniform0..3` std140 slots.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ScriptUniformTable {
    /// Lexicographically sorted, deduplicated GLSL-valid uniform names assigned
    /// to slots `0..names.len()`.
    pub names: Vec<String>,
    /// Current per-frame float values for each slot (`0.0` for unused slots).
    pub values: ScriptUniformValues,
}

fn is_valid_glsl_ident(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    if name.starts_with("gl_") || name.starts_with("__") {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_indexed_ctrl_key(name: &str) -> bool {
    name.strip_prefix("ctrl_")
        .and_then(|rest| rest.parse::<usize>().ok())
        .is_some_and(|idx| idx < MAX_SHADER_CONTROLS)
}

/// Deterministically pack arbitrary non-`ctrl_*` `script.js` emitted scalar
/// uniforms into the 16-slot [`ScriptUniformTable`].
#[must_use]
pub fn pack_script_uniforms(emitted: &HashMap<String, f32>) -> ScriptUniformTable {
    let mut keys: Vec<&String> = emitted
        .keys()
        .filter(|k| is_valid_glsl_ident(k) && !is_indexed_ctrl_key(k))
        .collect();
    keys.sort();
    keys.truncate(MAX_SCRIPT_UNIFORMS);

    let mut names = Vec::with_capacity(keys.len());
    let mut values = [0.0_f32; MAX_SCRIPT_UNIFORMS];
    for (slot, key) in keys.into_iter().enumerate() {
        names.push(key.clone());
        let raw = emitted.get(key).copied().unwrap_or(0.0);
        values[slot] = if raw.is_finite() { raw } else { 0.0 };
    }
    ScriptUniformTable { names, values }
}

/// Expand 8 log-spaced FFT bands into a smooth 64-bin spectrum array for the
/// `64 × 1` `chroma_Spectrum` GPU texture when no explicit 64-band array is set.
#[must_use]
pub fn expand_fft8_to_spectrum64(bands: &[f32; 8]) -> [f32; 64] {
    let mut out = [0.0_f32; 64];
    for (i, dst) in out.iter_mut().enumerate() {
        let t = (i as f32 / 63.0) * 7.0;
        let lo = (t.floor() as usize).min(7);
        let hi = (lo + 1).min(7);
        let frac = t - lo as f32;
        let a = if bands[lo].is_finite() {
            bands[lo].clamp(0.0, 1.0)
        } else {
            0.0
        };
        let b = if bands[hi].is_finite() {
            bands[hi].clamp(0.0, 1.0)
        } else {
            0.0
        };
        *dst = a + (b - a) * frac;
    }
    out
}

fn script_uniform_channel_expr(slot: usize) -> Option<&'static str> {
    const SLOTS: [&str; MAX_SCRIPT_UNIFORMS] = [
        "chroma_ScriptUniform0.x",
        "chroma_ScriptUniform0.y",
        "chroma_ScriptUniform0.z",
        "chroma_ScriptUniform0.w",
        "chroma_ScriptUniform1.x",
        "chroma_ScriptUniform1.y",
        "chroma_ScriptUniform1.z",
        "chroma_ScriptUniform1.w",
        "chroma_ScriptUniform2.x",
        "chroma_ScriptUniform2.y",
        "chroma_ScriptUniform2.z",
        "chroma_ScriptUniform2.w",
        "chroma_ScriptUniform3.x",
        "chroma_ScriptUniform3.y",
        "chroma_ScriptUniform3.z",
        "chroma_ScriptUniform3.w",
    ];
    SLOTS.get(slot).copied()
}

fn inject_after_version(source: &str, prelude: &str) -> String {
    if let Some(ver_pos) = source.find("#version") {
        if let Some(nl_rel) = source[ver_pos..].find('\n') {
            let split = ver_pos + nl_rel + 1;
            let mut out = String::with_capacity(source.len() + prelude.len());
            out.push_str(&source[..split]);
            out.push_str(prelude);
            out.push_str(&source[split..]);
            return out;
        }
    }
    format!("{prelude}\n{source}")
}

/// Inject [`SPECTRUM_GLSL_PRELUDE`] after `#version ...` when a native shader
/// references `chroma_Spectrum` and does not already bind `_chroma_spectrum_tex`.
fn inject_spectrum_prelude_if_needed(source: &str) -> String {
    if source.contains("_chroma_spectrum_tex") || !source.contains("chroma_Spectrum") {
        return source.to_string();
    }
    inject_after_version(source, SPECTRUM_GLSL_PRELUDE)
}

/// Strip standalone `uniform float <name>;` declarations that would collide
/// with `#define <name> (chroma_ScriptUniform<k>.<comp>)`.
fn strip_standalone_uniform_float_decl(source: &str, name: &str) -> String {
    let mut out = String::with_capacity(source.len());
    for line in source.split_inclusive('\n') {
        let trimmed = line.trim();
        let is_decl = trimmed
            .strip_prefix("uniform")
            .and_then(|rest| rest.trim_start().strip_prefix("float"))
            .and_then(|rest| rest.trim_start().strip_prefix(name))
            .is_some_and(|rest| rest.trim_start() == ";");
        if is_decl {
            out.push_str("// bound via chroma_ScriptUniform\n");
        } else {
            out.push_str(line);
        }
    }
    out
}

/// Inject `_ChromaScriptUniforms` (set 1, binding 5) and `#define <name>`
/// aliases for custom `script.js` `setUniform` bindings.
fn inject_script_uniforms_prelude_if_needed(source: &str, names: &[String]) -> String {
    let references_block = source.contains("chroma_ScriptUniform");
    if names.is_empty() && !references_block {
        return source.to_string();
    }
    let mut working = source.to_string();
    let mut prelude = String::new();
    if !working.contains("_ChromaScriptUniforms") {
        prelude.push_str(SCRIPT_UNIFORMS_GLSL_BLOCK);
    }
    for (slot, name) in names.iter().take(MAX_SCRIPT_UNIFORMS).enumerate() {
        if working.contains(&format!("#define {name} "))
            || working.contains(&format!("#define {name}("))
        {
            continue;
        }
        if let Some(expr) = script_uniform_channel_expr(slot) {
            working = strip_standalone_uniform_float_decl(&working, name);
            prelude.push_str(&format!("#define {name} ({expr})\n"));
        }
    }
    if prelude.is_empty() {
        return working;
    }
    inject_after_version(&working, &prelude)
}

/// Resolve `#include "lygia/..."` and `#include "hg_sdf/..."` directives
/// and inject SSF helper functions when referenced.
fn preprocess_shader_with_helpers(
    source: &str,
    resource_dir: Option<&Path>,
    pass_index: u32,
    script_uniform_names: &[String],
) -> Result<String, String> {
    let adapted = crate::syn_compat::adapt_syn_imported_shader(source, pass_index);
    let with_media = inject_media_prelude_if_needed(&adapted);
    let with_spectrum = inject_spectrum_prelude_if_needed(&with_media);
    let with_script_uniforms =
        inject_script_uniforms_prelude_if_needed(&with_spectrum, script_uniform_names);
    let with_helpers = inject_ssf_helpers_if_needed(&with_script_uniforms);
    if !with_helpers.contains("#include") {
        return Ok(with_helpers);
    }
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let lygia_root = resource_dir
        .map(|d| d.join("third_party/lygia"))
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| repo_root.join("third_party/lygia"));
    let hg_sdf_root = resource_dir
        .map(|d| d.join("third_party/hg_sdf"))
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| repo_root.join("third_party/hg_sdf"));
    let mut namespaces: Vec<(&str, &Path)> = Vec::new();
    if lygia_root.is_dir() {
        namespaces.push(("lygia", lygia_root.as_path()));
    }
    if hg_sdf_root.is_dir() {
        namespaces.push(("hg_sdf", hg_sdf_root.as_path()));
    }
    if namespaces.is_empty() {
        return Err(
            "shader contains #include directives, but neither third_party/lygia nor third_party/hg_sdf could be located"
                .into(),
        );
    }
    resolve_includes_multi(&with_helpers, &namespaces)
        .map_err(|err| format!("shader #include resolution failed: {err}"))
}

/// Load optional intermediate pass fragment shaders declared in `scene.json` `PASSES`.
///
/// For each pass entry, resolves either an explicit `SHADER`/`FRAGMENT` filename
/// under `scene_dir` or `<TARGET>.glsl` (ignoring `main.glsl` which is always the
/// final pass). Passes without an on-disk `.glsl` file are skipped so single-pass
/// scenes with metadata-only `PASSES` stay on the fast `CachedSinglePass` path.
fn load_scene_extra_passes(scene_dir: &Path) -> Vec<ScenePassSource> {
    let scene_json_path = scene_dir.join("scene.json");
    let Ok(raw_json) = std::fs::read_to_string(&scene_json_path) else {
        return Vec::new();
    };
    let Ok(scene) = parse_scene_json(&raw_json) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for pass in &scene.passes {
        let target = pass.node.0.trim();
        let rel_file = pass
            .extensions
            .get("SHADER")
            .or_else(|| pass.extensions.get("FRAGMENT"))
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| format!("{target}.glsl"));
        if rel_file.is_empty() || rel_file == "main.glsl" || rel_file.contains("..") {
            continue;
        }
        let pass_path = scene_dir.join(&rel_file);
        let Ok(fragment_glsl) = std::fs::read_to_string(&pass_path) else {
            continue;
        };
        let is_float = pass
            .extensions
            .get("FLOAT")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let feedback_self = pass
            .extensions
            .get("PERSISTENT")
            .or_else(|| pass.extensions.get("FEEDBACK"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let label = if target.is_empty() {
            rel_file.trim_end_matches(".glsl").to_string()
        } else {
            target.to_string()
        };
        out.push(ScenePassSource {
            label,
            fragment_glsl,
            target_format: if is_float {
                TargetFormat::Rgba16Float
            } else {
                TargetFormat::Rgba8Unorm
            },
            feedback_self,
        });
    }
    out
}

/// Minimum preview dimension (pixels) accepted by [`GpuPreviewEngine::render_frame`].
const MIN_PREVIEW_DIM: u32 = 16;

/// Maximum preview width (pixels) accepted by [`GpuPreviewEngine::render_frame`].
const MAX_PREVIEW_WIDTH: u32 = 1920;

/// Maximum preview height (pixels) accepted by [`GpuPreviewEngine::render_frame`].
const MAX_PREVIEW_HEIGHT: u32 = 1080;

/// Minimum allowed manual BPM override (beats per minute).
pub const MIN_MANUAL_BPM: f32 = 20.0;

/// Maximum allowed manual BPM override (beats per minute).
pub const MAX_MANUAL_BPM: f32 = 300.0;

/// Default manual BPM fallback when an invalid/non-finite value is supplied.
pub const DEFAULT_MANUAL_BPM: f32 = 120.0;

/// Exponential decay factor for `on_beat` pulse within a single beat (`phase ∈ [0, 1)`).
const ON_BEAT_DECAY_RATE: f32 = 6.0;

/// Explicit live BPM synchronization mode for GPU shader uniforms.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum BpmOverrideMode {
    /// Use live audio-detected BPM with optional phase scrub offset.
    Auto,
    /// Lock shader BPM to an explicit manual tempo.
    Manual { bpm: f32 },
    /// Disable BPM sync (`bpm = 0.0`, `beat_time = 0.0`, `on_beat = 0.0`, `bpm_sin = 0.0`).
    Off,
}

/// Live BPM override and beatmatch phase-scrub state applied to GPU frame uniforms.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BpmOverrideState {
    #[serde(flatten)]
    pub mode: BpmOverrideMode,
    /// Beatmatch phase scrub offset in beats (positive advances, negative delays).
    #[serde(default)]
    pub phase_offset_beats: f32,
    /// Monotonic shell-elapsed epoch (milliseconds) anchoring beat 0 after a resync/tap.
    #[serde(default)]
    pub resync_epoch_ms: u64,
}

impl Default for BpmOverrideState {
    fn default() -> Self {
        Self {
            mode: BpmOverrideMode::Auto,
            phase_offset_beats: 0.0,
            resync_epoch_ms: 0,
        }
    }
}

impl BpmOverrideState {
    /// Return a sanitized copy with finite phase offset and clamped manual BPM.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let mode = match self.mode {
            BpmOverrideMode::Auto => BpmOverrideMode::Auto,
            BpmOverrideMode::Manual { bpm } => BpmOverrideMode::Manual {
                bpm: sanitize_manual_bpm(bpm),
            },
            BpmOverrideMode::Off => BpmOverrideMode::Off,
        };
        let phase_offset_beats = if self.phase_offset_beats.is_finite() {
            self.phase_offset_beats
        } else {
            0.0
        };
        Self {
            mode,
            phase_offset_beats,
            resync_epoch_ms: self.resync_epoch_ms,
        }
    }

    /// Short mode label for state-machine diagnostics.
    #[must_use]
    pub const fn mode_name(&self) -> &'static str {
        match self.mode {
            BpmOverrideMode::Auto => "auto",
            BpmOverrideMode::Manual { .. } => "manual",
            BpmOverrideMode::Off => "off",
        }
    }
}

/// Active external clock reading (e.g. locked 24 PPQN MIDI Clock) injected
/// into BPM uniform resolution when [`BpmOverrideMode::Auto`] is active.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExternalClockSample {
    pub bpm: f32,
    pub beat_phase: f32,
}

/// Resolved per-frame BPM and beat-phase uniform values packed into `chroma_BPM` (`vec4`).
///
/// Layout in `chroma_BPM`:
/// - `.x` = `bpm` (effective BPM; `0.0` in `Off` mode)
/// - `.y` = `beat_time` (continuous beat counter with phase scrub and resync applied)
/// - `.z` = `on_beat` (exponentially decaying beat pulse in `[0.0, 1.0]`; `0.0` in `Off` mode)
/// - `.w` = `bpm_sin` (beat-locked sine oscillator in `[0.0, 1.0]`; `0.0` in `Off` mode)
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedBpmUniforms {
    pub bpm: f32,
    pub beat_time: f32,
    pub on_beat: f32,
    pub bpm_sin: f32,
}

/// Clamp and sanitize a manual BPM value into `[MIN_MANUAL_BPM, MAX_MANUAL_BPM]`.
#[must_use]
pub fn sanitize_manual_bpm(bpm: f32) -> f32 {
    if bpm.is_finite() && bpm > 0.0 {
        bpm.clamp(MIN_MANUAL_BPM, MAX_MANUAL_BPM)
    } else {
        DEFAULT_MANUAL_BPM
    }
}

/// Compute the effective per-frame BPM, beat-time, beat-pulse, and beat-sine
/// uniforms from elapsed shell time, live audio-detected BPM, and the active
/// [`BpmOverrideState`].
#[must_use]
pub fn resolve_bpm_uniforms(
    elapsed_secs: f32,
    audio_bpm: f32,
    override_state: &BpmOverrideState,
) -> ResolvedBpmUniforms {
    resolve_bpm_uniforms_with_clock(elapsed_secs, audio_bpm, override_state, None)
}

/// Compute the effective per-frame BPM, beat-time, beat-pulse, and beat-sine
/// uniforms from elapsed shell time, live audio-detected BPM, the active
/// [`BpmOverrideState`], and an optional locked external clock sample (such as
/// 24 PPQN MIDI Clock from [`chromaticity_runtime::clock_sync::ClockSyncCoordinator`]).
///
/// Precedence:
/// - [`BpmOverrideMode::Off`]: always zeroes all BPM uniforms.
/// - [`BpmOverrideMode::Manual`]: always locks to the manual BPM and ignores external clock.
/// - [`BpmOverrideMode::Auto`]: uses `external_clock` (BPM + beat phase) when present and valid,
///   otherwise falls back to `audio_bpm`.
#[must_use]
pub fn resolve_bpm_uniforms_with_clock(
    elapsed_secs: f32,
    audio_bpm: f32,
    override_state: &BpmOverrideState,
    external_clock: Option<ExternalClockSample>,
) -> ResolvedBpmUniforms {
    let sanitized = override_state.sanitized();
    let (effective_bpm, external_phase) = match sanitized.mode {
        BpmOverrideMode::Off => {
            return ResolvedBpmUniforms {
                bpm: 0.0,
                beat_time: 0.0,
                on_beat: 0.0,
                bpm_sin: 0.0,
            };
        }
        BpmOverrideMode::Auto => {
            if let Some(ext) = external_clock.filter(|c| c.bpm.is_finite() && c.bpm > 0.0) {
                (ext.bpm, Some(ext.beat_phase))
            } else if audio_bpm.is_finite() && audio_bpm > 0.0 {
                (audio_bpm, None)
            } else {
                (0.0, None)
            }
        }
        BpmOverrideMode::Manual { bpm } => (bpm, None),
    };

    if effective_bpm <= 0.0 {
        return ResolvedBpmUniforms {
            bpm: 0.0,
            beat_time: 0.0,
            on_beat: 0.0,
            bpm_sin: 0.0,
        };
    }

    let elapsed_s = if elapsed_secs.is_finite() {
        f64::from(elapsed_secs.max(0.0))
    } else {
        0.0
    };
    let resync_secs = (sanitized.resync_epoch_ms as f64) / 1000.0;
    let dt_secs = (elapsed_s - resync_secs).max(0.0);
    let beats_per_sec = f64::from(effective_bpm) / 60.0;
    let (beat_time, phase) = if let Some(ext_phase_raw) = external_phase {
        let ext_phase = if ext_phase_raw.is_finite() {
            ext_phase_raw
        } else {
            0.0
        };
        let phase = (ext_phase + sanitized.phase_offset_beats).rem_euclid(1.0);
        let whole_beats = (dt_secs * beats_per_sec).floor() as f32;
        (whole_beats + phase, phase)
    } else {
        let beat_time = (dt_secs * beats_per_sec) as f32 + sanitized.phase_offset_beats;
        (beat_time, beat_time.rem_euclid(1.0))
    };
    let on_beat = (-phase * ON_BEAT_DECAY_RATE).exp().clamp(0.0, 1.0);
    let bpm_sin = (0.5 + 0.5 * (phase * std::f32::consts::TAU).sin()).clamp(0.0, 1.0);

    ResolvedBpmUniforms {
        bpm: effective_bpm,
        beat_time,
        on_beat,
        bpm_sin,
    }
}

/// Pre-loaded intermediate render pass declared in `scene.json` `PASSES`.
#[derive(Debug, Clone)]
pub struct ScenePassSource {
    pub label: String,
    pub fragment_glsl: String,
    pub target_format: TargetFormat,
    pub feedback_self: bool,
}

/// Explicit lifecycle state of the shell GPU preview engine.
#[derive(Debug, Clone)]
pub enum GpuRenderState {
    /// No scene loaded, or the loaded scene carries no `main.glsl` shader.
    Idle,
    /// A `.chroma` scene's `main.glsl` (plus optional `PASSES`) is armed and ready to render on GPU.
    Active {
        scene_id: String,
        shader_path: PathBuf,
        fragment_source: String,
        extra_passes: Vec<ScenePassSource>,
        frames_rendered: u64,
        last_frame_ms: f32,
    },
    /// The armed shader failed to load, compile, or render on the GPU.
    Error { scene_id: String, message: String },
}

/// Serializable status snapshot surfaced to the UI HUD and
/// `inspect_state_machines`.
#[derive(Debug, Clone, Serialize)]
pub struct GpuRenderStatus {
    pub state: &'static str,
    pub scene_id: Option<String>,
    pub frames_rendered: u64,
    /// Render time of the last frame that waited for the GPU (readback
    /// paths only), in ms.
    pub last_frame_ms: f32,
    pub error: Option<String>,
    /// Frames the webview preview received in the last second.
    pub preview_fps: f32,
    /// Frames the stage output showed in the last second (native present
    /// or canvas-path requests from the output window); 0 when closed.
    pub output_fps: f32,
}

/// Preprocessed multi-pass shader sources cached across frames so `#include`
/// resolution and `.synScene` ABI adaptation run once per scene load rather
/// than re-reading disk every frame.
#[derive(Debug, Clone)]
struct CachedMultipassSources {
    passes: Vec<ScenePassSource>,
    final_fragment_glsl: String,
}

/// Build the [`MultipassSpec`] for a scene's cached `PASSES` chain: every
/// intermediate pass may sample all earlier passes, and the scene's
/// `main.glsl` runs last sampling all of them. `uniforms` fixes each
/// pass's uniform-block layout for [`MultipassRenderer::compile_cached_multipass`].
fn build_multipass_spec(
    sources: &CachedMultipassSources,
    scene_id: &str,
    uniforms: &[UniformInput],
    target_size: (u32, u32),
) -> MultipassSpec {
    let bindings_before = |count: usize| -> Vec<PassInputBinding> {
        (0..count)
            .map(|prev| PassInputBinding {
                source_pass_index: prev,
                sampler_uniform_name: sources.passes[prev].label.clone(),
            })
            .collect()
    };
    let mut passes: Vec<PassDef> = Vec::with_capacity(sources.passes.len() + 1);
    for (idx, p) in sources.passes.iter().enumerate() {
        passes.push(PassDef {
            label: Some(p.label.clone()),
            fragment_glsl: p.fragment_glsl.clone(),
            uniforms: uniforms.to_vec(),
            input_textures: bindings_before(idx),
            target_format: p.target_format,
            feedback_self: p.feedback_self,
        });
    }
    passes.push(PassDef {
        label: Some(scene_id.to_string()),
        fragment_glsl: sources.final_fragment_glsl.clone(),
        uniforms: uniforms.to_vec(),
        input_textures: bindings_before(sources.passes.len()),
        target_format: TargetFormat::Rgba8Unorm,
        feedback_self: false,
    });
    MultipassSpec {
        passes,
        target_size,
        frame_count: 1,
    }
}

/// Maximum number of per-resolution persistent multipass pipelines kept
/// alive at once. Several consumers (Perform hero, stage dock, separate
/// output window) can request frames at different sizes from the same
/// engine; keying the persistent pipeline by size keeps each consumer's
/// feedback history intact instead of resetting it on every alternation.
const MAX_CACHED_MULTIPASS_SIZES: usize = 3;

/// One armed scene: its source, compiled pipelines and feedback history.
/// The engine holds the live scene in [`GpuPreviewEngine::current`] and,
/// during a crossfade only, the outgoing one in [`Fade::outgoing`].
/// Number of scalar shader control slots exposed across `chroma_Ctrl0..7`
/// (8 `vec4` uniforms = 32 independent float channels).
pub const MAX_SHADER_CONTROLS: usize = 32;

/// Fixed-size array of shader control values passed to every GPU frame render.
pub type ShaderControls = [f32; MAX_SHADER_CONTROLS];

/// The Mix program thread also owns up to four independent slots.
pub(crate) struct SceneSlot {
    state: GpuRenderState,
    cached_pass: Option<CachedSinglePass>,
    cached_multipass_sources: Option<CachedMultipassSources>,
    /// Compiled multipass pipelines with persistent feedback history,
    /// most-recently-used last, at most [`MAX_CACHED_MULTIPASS_SIZES`].
    cached_multipass: Vec<CachedMultipass>,
    multipass_frame_index: u32,
    /// Controls of the last frame this slot rendered (frozen into the
    /// outgoing scene when a crossfade starts).
    last_controls: ShaderControls,
    /// Sorted custom `script.js` uniform names baked into the currently
    /// cached shader pipeline(s); a change triggers a clean recompile.
    compiled_script_uniform_names: Vec<String>,
}

impl SceneSlot {
    fn with_state(state: GpuRenderState) -> Self {
        Self {
            state,
            cached_pass: None,
            cached_multipass_sources: None,
            cached_multipass: Vec::new(),
            multipass_frame_index: 0,
            last_controls: [0.5; MAX_SHADER_CONTROLS],
            compiled_script_uniform_names: Vec::new(),
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        matches!(self.state, GpuRenderState::Active { .. })
    }

    /// Read `<scene_dir>/main.glsl` (and its `PASSES`) into a fresh slot:
    /// active, idle when there is no `main.glsl`, or an error.
    pub(crate) fn load(scene_id: String, scene_dir: &Path) -> Self {
        let shader_path = scene_dir.join("main.glsl");
        if !shader_path.is_file() {
            return Self::with_state(GpuRenderState::Idle);
        }
        match std::fs::read_to_string(&shader_path) {
            Ok(fragment_source) => Self::with_state(GpuRenderState::Active {
                scene_id,
                shader_path,
                fragment_source,
                extra_passes: load_scene_extra_passes(scene_dir),
                frames_rendered: 0,
                last_frame_ms: 0.0,
            }),
            Err(err) => Self::with_state(GpuRenderState::Error {
                scene_id,
                message: format!("failed to read {}: {err}", shader_path.display()),
            }),
        }
    }
}

/// A crossfade in progress (milestone 4a). Progress is a function of the
/// clock (`elapsed_secs` from the callers), not of render calls, so the
/// preview and the native output see the same fade whatever their rates.
struct Fade {
    outgoing: SceneSlot,
    duration_secs: f32,
    /// Clock time of the incoming scene's first successful frame; the fade
    /// runs from there (a first compile under the engine lock would
    /// otherwise eat into it).
    start_secs: Option<f32>,
    /// The outgoing scene keeps the controls it last rendered with: the
    /// global controls and the script host now belong to the new scene.
    frozen_controls: ShaderControls,
    /// Frozen custom `script.js` uniforms for the outgoing scene.
    frozen_script_uniforms: ScriptUniformTable,
}

/// Long-lived GPU preview engine owned by [`crate::state::AppState`].
pub struct GpuPreviewEngine {
    /// The live (or, during a fade, incoming) scene.
    current: SceneSlot,
    /// The outgoing scene while a crossfade runs.
    fade: Option<Fade>,
    /// Cached crossfade pass, built on the first fade.
    crossfade: Option<CrossfadePass>,
    renderer: Option<MultipassRenderer>,
    /// Scene-media slot sequence last applied to the renderer's media input.
    media_seq_applied: u64,
    /// Optional explicit 64-band FFT spectrum override uploaded to the
    /// `64 × 1` `chroma_Spectrum` GPU texture (falls back to smooth 8→64
    /// expansion of `AudioUniformSnapshot::fft_bands`).
    spectrum_64_override: Option<[f32; 64]>,
    /// Optional explicit 64-sample time-domain waveform (`[-1.0, 1.0]`)
    /// uploaded to the G channel of the `64 × 1` `chroma_Spectrum` GPU
    /// texture (defaults to silence `[0.0; 64]` → `128`).
    waveform_64_override: Option<[f32; 64]>,
    /// Current scene's custom `script.js` `setUniform` bindings and values.
    script_uniforms: ScriptUniformTable,
    envelopes: SynAudioEnvelopeBank,
    last_elapsed_secs: f32,
    transition_orchestrator: TransitionOrchestrator,
    resource_dir: Option<PathBuf>,
    /// GPU Meta Controls post-pass, built on the first non-identity frame.
    meta_pass: Option<MetaPostPass>,
}

impl Default for GpuPreviewEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl GpuPreviewEngine {
    /// Construct an idle GPU preview engine (zero GPU allocation until first render).
    #[must_use]
    pub fn new() -> Self {
        let idle_spec = MultipassSpec {
            passes: vec![PassDef {
                label: Some("idle".into()),
                fragment_glsl: String::new(),
                uniforms: Vec::new(),
                input_textures: Vec::new(),
                target_format: TargetFormat::Rgba8Unorm,
                feedback_self: false,
            }],
            target_size: (640, 360),
            frame_count: 1,
        };
        Self {
            current: SceneSlot::with_state(GpuRenderState::Idle),
            fade: None,
            crossfade: None,
            renderer: None,
            media_seq_applied: 0,
            spectrum_64_override: None,
            waveform_64_override: None,
            script_uniforms: ScriptUniformTable::default(),
            envelopes: SynAudioEnvelopeBank::new(),
            last_elapsed_secs: 0.0,
            transition_orchestrator: TransitionOrchestrator::new(idle_spec),
            resource_dir: None,
            meta_pass: None,
        }
    }

    /// The shared renderer, created on first use. Surfaces must be made
    /// from its instance so they share its device.
    ///
    /// # Errors
    ///
    /// Returns a message when `wgpu` cannot initialise.
    pub fn renderer(&mut self) -> Result<&MultipassRenderer, String> {
        if self.renderer.is_none() {
            self.renderer =
                Some(MultipassRenderer::new().map_err(|err| format!("wgpu init failed: {err}"))?);
        }
        self.renderer
            .as_ref()
            .ok_or_else(|| "wgpu renderer unavailable".to_string())
    }

    /// Install the packaged Tauri `resource_dir` for resolving bundled shader includes.
    pub fn set_resource_dir(&mut self, dir: PathBuf) {
        self.resource_dir = Some(dir);
        self.fade = None;
        self.current.cached_multipass_sources = None;
        self.current.cached_multipass.clear();
    }

    /// Packaged Tauri `resource_dir`, if installed.
    #[must_use]
    pub fn resource_dir(&self) -> Option<&Path> {
        self.resource_dir.as_deref()
    }

    /// Apply the scene-media slot to the renderer's `chroma_Media` input.
    ///
    /// `seq` is the slot's monotonically increasing version; the upload (or
    /// clear when `frame` is `None`) runs only when it differs from the last
    /// applied version, so repeated renders of one frame cost nothing.
    ///
    /// # Errors
    ///
    /// Renderer creation failure or a rejected frame (bad dimensions).
    pub fn sync_media(&mut self, seq: u64, frame: Option<&SceneMediaFrame>) -> Result<(), String> {
        if seq == self.media_seq_applied {
            return Ok(());
        }
        if self.renderer.is_none() {
            self.renderer =
                Some(MultipassRenderer::new().map_err(|err| format!("wgpu init failed: {err}"))?);
        }
        let Some(renderer) = self.renderer.as_mut() else {
            return Err("wgpu renderer unavailable".into());
        };
        match frame {
            Some(f) => renderer
                .upload_media(f.width, f.height, &f.rgba, f.kind)
                .map_err(|err| format!("media upload rejected: {err}"))?,
            None => renderer.clear_media(),
        }
        self.media_seq_applied = seq;
        Ok(())
    }

    /// Install an explicit 64-band FFT spectrum (`[0.0, 1.0]`) to be uploaded
    /// to the `64 × 1` `chroma_Spectrum` GPU texture on subsequent frames.
    pub fn set_spectrum_64(&mut self, bins: [f32; 64]) {
        self.spectrum_64_override = Some(bins);
    }

    /// Clear any explicit 64-band FFT spectrum override and return to deriving
    /// the 64-texel texture from `AudioUniformSnapshot::fft_bands`.
    pub fn clear_spectrum_64(&mut self) {
        self.spectrum_64_override = None;
    }

    /// Install an explicit 64-sample time-domain waveform (`[-1.0, 1.0]`) to
    /// be packed into the G channel of the `64 × 1` `chroma_Spectrum` GPU
    /// texture (`0.0` encodes as `128`).
    pub fn set_waveform_64(&mut self, samples: &[f32; 64]) {
        self.waveform_64_override = Some(*samples);
    }

    /// Clear any explicit 64-sample waveform override and return to silence
    /// (`[0.0; 64]` → G channel `128`).
    pub fn clear_waveform_64(&mut self) {
        self.waveform_64_override = None;
    }

    /// Update the active scene's custom `script.js` `setUniform` bindings and
    /// values (`chroma_ScriptUniform0..3`).
    pub fn set_script_uniforms(&mut self, table: ScriptUniformTable) {
        self.script_uniforms = table;
    }

    /// Current transition-orchestrator phase label for diagnostics.
    #[must_use]
    pub fn transition_phase_name(&self) -> &'static str {
        self.transition_orchestrator.current_state().label()
    }

    /// Arm the GPU preview engine from a loaded `.chroma` scene directory
    /// with a hard cut.
    ///
    /// If `<scene_dir>/main.glsl` exists, reads it, cues the ADR-007
    /// [`TransitionOrchestrator`], and transitions to [`GpuRenderState::Active`].
    /// If no `main.glsl` exists, transitions cleanly to [`GpuRenderState::Idle`].
    pub fn set_scene(&mut self, scene_id: String, scene_dir: &Path) {
        self.fade = None;
        self.script_uniforms = ScriptUniformTable::default();
        let slot = SceneSlot::load(scene_id.clone(), scene_dir);
        if let GpuRenderState::Active {
            fragment_source, ..
        } = &slot.state
        {
            if self
                .transition_orchestrator
                .cue_next(orchestrator_spec(&scene_id, fragment_source))
                .is_ok()
            {
                let _ = self.transition_orchestrator.mark_primed();
                let _ = self.transition_orchestrator.commit_hard_cut();
            }
        }
        self.current = slot;
    }

    /// Switch to the scene in `scene_dir` with a GPU crossfade of
    /// `fade_secs` (milestone 4a, ADR-007 `CrossfadeOrHardCut`). With no
    /// fade, or nothing live to fade from, this is [`Self::set_scene`].
    ///
    /// The live scene keeps rendering (frozen controls) while the new one
    /// primes; the fade starts at the new scene's first successful frame
    /// and both render until it ends. A fade already running is finished
    /// first, so at most two scenes are ever held. If the new scene cannot
    /// be read, the switch is aborted and the live scene stays on screen
    /// (ADR-007); a compile failure on its first frame does the same.
    ///
    /// # Errors
    ///
    /// The reason the new scene could not be armed (the live one is kept).
    pub fn set_scene_with_fade(
        &mut self,
        scene_id: String,
        scene_dir: &Path,
        fade_secs: f32,
    ) -> Result<(), String> {
        if !(fade_secs.is_finite() && fade_secs > 0.0 && self.current.is_active()) {
            self.set_scene(scene_id, scene_dir);
            return Ok(());
        }
        // Never three scenes: a running fade completes now.
        if self.fade.take().is_some() {
            let _ = self.transition_orchestrator.commit_hard_cut();
        }
        let incoming = SceneSlot::load(scene_id.clone(), scene_dir);
        let fragment_source = match &incoming.state {
            GpuRenderState::Active {
                fragment_source, ..
            } => fragment_source.clone(),
            GpuRenderState::Idle => {
                return Err(format!(
                    "scene {scene_id} has no main.glsl; kept the live scene"
                ));
            }
            GpuRenderState::Error { message, .. } => {
                return Err(format!("{message}; kept the live scene"));
            }
        };
        let _ = self
            .transition_orchestrator
            .cue_next(orchestrator_spec(&scene_id, &fragment_source));
        let outgoing = std::mem::replace(&mut self.current, incoming);
        let frozen_script_uniforms = std::mem::take(&mut self.script_uniforms);
        self.fade = Some(Fade {
            frozen_controls: outgoing.last_controls,
            frozen_script_uniforms,
            outgoing,
            duration_secs: fade_secs,
            start_secs: None,
        });
        Ok(())
    }

    /// Whether a crossfade is running.
    #[must_use]
    pub fn is_fading(&self) -> bool {
        self.fade.is_some()
    }

    /// Arm an in-memory GLSL 4.50 fragment shader directly (used by live
    /// Author preview and unit tests). Always a hard cut.
    pub fn set_inline_shader(&mut self, scene_id: String, fragment_source: String) {
        self.fade = None;
        self.script_uniforms = ScriptUniformTable::default();
        self.current = SceneSlot::with_state(GpuRenderState::Active {
            scene_id,
            shader_path: PathBuf::from("<inline>"),
            fragment_source,
            extra_passes: Vec::new(),
            frames_rendered: 0,
            last_frame_ms: 0.0,
        });
    }

    /// Disarm the GPU preview engine back to [`GpuRenderState::Idle`].
    pub fn clear_scene(&mut self) {
        self.fade = None;
        self.script_uniforms = ScriptUniformTable::default();
        self.current = SceneSlot::with_state(GpuRenderState::Idle);
    }

    /// Read-only status snapshot for the UI HUD and state-machine diagnostics.
    #[must_use]
    pub fn status(&self) -> GpuRenderStatus {
        match &self.current.state {
            GpuRenderState::Idle => GpuRenderStatus {
                state: "idle",
                scene_id: None,
                frames_rendered: 0,
                last_frame_ms: 0.0,
                error: None,
                preview_fps: 0.0,
                output_fps: 0.0,
            },
            GpuRenderState::Active {
                scene_id,
                frames_rendered,
                last_frame_ms,
                ..
            } => GpuRenderStatus {
                state: "active",
                scene_id: Some(scene_id.clone()),
                frames_rendered: *frames_rendered,
                last_frame_ms: *last_frame_ms,
                error: None,
                preview_fps: 0.0,
                output_fps: 0.0,
            },
            GpuRenderState::Error { scene_id, message } => GpuRenderStatus {
                state: "error",
                scene_id: Some(scene_id.clone()),
                frames_rendered: 0,
                last_frame_ms: 0.0,
                error: Some(message.clone()),
                preview_fps: 0.0,
                output_fps: 0.0,
            },
        }
    }

    /// Short state tag for `inspect_state_machines`.
    #[must_use]
    pub fn state_name(&self) -> &'static str {
        match &self.current.state {
            GpuRenderState::Idle => "idle",
            GpuRenderState::Active { .. } => "active",
            GpuRenderState::Error { .. } => "error",
        }
    }

    /// Render a single RGBA8 frame of the active shader at `(width, height)`
    /// using default (`Auto`, zero phase-scrub) BPM synchronization.
    pub fn render_frame(
        &mut self,
        width: u32,
        height: u32,
        elapsed_secs: f32,
        frame: u64,
        audio: &AudioUniformSnapshot,
        controls: ShaderControls,
    ) -> Result<Vec<u8>, String> {
        self.render_frame_with_bpm(
            width,
            height,
            elapsed_secs,
            frame,
            audio,
            controls,
            &BpmOverrideState::default(),
        )
    }

    /// Render a single RGBA8 frame of the active shader at `(width, height)`
    /// applying an explicit [`BpmOverrideState`] (`Auto`, `Manual`, or `Off`
    /// plus beatmatch phase scrub and resync epoch).
    ///
    /// Packs the standard Chromaticity std140 uniform block:
    /// - `chroma_Time` (`vec4`: elapsed_s, dt, frame, aspect)
    /// - `chroma_Resolution` (`vec4`: w, h, 1/w, 1/h)
    /// - `chroma_BPM` (`vec4`: bpm, beat_time, on_beat, bpm_sin)
    /// - `chroma_AudioRMS` (`vec4`: rms, 0, 0, 0)
    /// - `chroma_AudioPeak` (`vec4`: peak, 0, 0, 0)
    /// - `chroma_AudioFFT` (`float[8]`: 8 log-spaced FFT bands)
    /// - `chroma_Ctrl0` (`vec4`: controls 0..3)
    /// - `chroma_Ctrl1` (`vec4`: controls 4..7)
    /// - `chroma_Ctrl2` (`vec4`: controls 8..11)
    /// - `chroma_Ctrl3` (`vec4`: controls 12..15, including XY.y & script.js envelopes)
    #[allow(clippy::too_many_arguments)]
    pub fn render_frame_with_bpm(
        &mut self,
        width: u32,
        height: u32,
        elapsed_secs: f32,
        frame: u64,
        audio: &AudioUniformSnapshot,
        controls: ShaderControls,
        bpm_override: &BpmOverrideState,
    ) -> Result<Vec<u8>, String> {
        self.render_frame_with_meta(
            width,
            height,
            elapsed_secs,
            frame,
            audio,
            controls,
            bpm_override,
            &MetaColorConfig::default(),
        )
    }

    /// [`Self::render_frame_with_bpm`] plus the Meta Controls post-pass,
    /// run on the GPU before the single readback. An identity `meta` takes
    /// exactly the plain readback path.
    #[allow(clippy::too_many_arguments)]
    pub fn render_frame_with_meta(
        &mut self,
        width: u32,
        height: u32,
        elapsed_secs: f32,
        frame: u64,
        audio: &AudioUniformSnapshot,
        controls: ShaderControls,
        bpm_override: &BpmOverrideState,
        meta: &MetaColorConfig,
    ) -> Result<Vec<u8>, String> {
        self.render_frame_with_meta_and_clock(
            width,
            height,
            elapsed_secs,
            frame,
            audio,
            controls,
            bpm_override,
            None,
            meta,
        )
    }

    /// [`Self::render_frame_with_meta`] with an optional active external clock
    /// reading (e.g. locked 24 PPQN MIDI Clock) applied in [`BpmOverrideMode::Auto`].
    #[allow(clippy::too_many_arguments)]
    pub fn render_frame_with_meta_and_clock(
        &mut self,
        width: u32,
        height: u32,
        elapsed_secs: f32,
        frame: u64,
        audio: &AudioUniformSnapshot,
        controls: ShaderControls,
        bpm_override: &BpmOverrideState,
        external_clock: Option<ExternalClockSample>,
        meta: &MetaColorConfig,
    ) -> Result<Vec<u8>, String> {
        self.render_inner(
            width,
            height,
            elapsed_secs,
            frame,
            audio,
            controls,
            bpm_override,
            external_clock,
            true,
            |target, renderer, meta_pass| {
                if meta.is_identity() {
                    target.bytes(renderer)
                } else {
                    let tex = target.texture(renderer)?;
                    MetaPostPass::read_through(meta_pass, renderer, tex, meta)
                }
            },
        )
    }

    /// Render one frame and hand the finished scene texture (no readback,
    /// no Meta pass) to `visit` together with the renderer, e.g. to present
    /// it to a window surface. The texture is only valid inside `visit`.
    #[allow(clippy::too_many_arguments)]
    pub fn render_frame_visit<R>(
        &mut self,
        width: u32,
        height: u32,
        elapsed_secs: f32,
        frame: u64,
        audio: &AudioUniformSnapshot,
        controls: ShaderControls,
        bpm_override: &BpmOverrideState,
        visit: impl FnOnce(&MultipassRenderer, &chromaticity_render::wgpu::Texture) -> R,
    ) -> Result<R, String> {
        self.render_frame_visit_with_clock(
            width,
            height,
            elapsed_secs,
            frame,
            audio,
            controls,
            bpm_override,
            None,
            visit,
        )
    }

    /// [`Self::render_frame_visit`] with an optional active external clock
    /// reading (e.g. locked 24 PPQN MIDI Clock) applied in [`BpmOverrideMode::Auto`].
    #[allow(clippy::too_many_arguments)]
    pub fn render_frame_visit_with_clock<R>(
        &mut self,
        width: u32,
        height: u32,
        elapsed_secs: f32,
        frame: u64,
        audio: &AudioUniformSnapshot,
        controls: ShaderControls,
        bpm_override: &BpmOverrideState,
        external_clock: Option<ExternalClockSample>,
        visit: impl FnOnce(&MultipassRenderer, &chromaticity_render::wgpu::Texture) -> R,
    ) -> Result<R, String> {
        self.render_inner(
            width,
            height,
            elapsed_secs,
            frame,
            audio,
            controls,
            bpm_override,
            external_clock,
            false,
            |target, renderer, _| {
                let tex = target.texture(renderer)?;
                Ok(visit(renderer, tex))
            },
        )
    }

    /// Shared body of every render entry point: resolves the scene, keeps
    /// the cached pipelines, and lets `finish` choose what happens to the
    /// rendered frame (readback, Meta pass, or a texture visit).
    /// `records_frame_time` is set only when `finish` waits for the GPU
    /// (a readback): a texture visit returns after encoding, so its
    /// elapsed time is CPU-only and would make `last_frame_ms` (and every
    /// GPU-load readout built on it) far too small.
    #[allow(clippy::too_many_arguments)]
    fn render_inner<R>(
        &mut self,
        width: u32,
        height: u32,
        elapsed_secs: f32,
        frame: u64,
        audio: &AudioUniformSnapshot,
        controls: ShaderControls,
        bpm_override: &BpmOverrideState,
        external_clock: Option<ExternalClockSample>,
        records_frame_time: bool,
        finish: impl FnOnce(
            RenderTarget<'_>,
            &MultipassRenderer,
            &mut Option<MetaPostPass>,
        ) -> Result<R, chromaticity_render::RenderError>,
    ) -> Result<R, String> {
        let w = width.clamp(MIN_PREVIEW_DIM, MAX_PREVIEW_WIDTH);
        let h = height.clamp(MIN_PREVIEW_DIM, MAX_PREVIEW_HEIGHT);

        if self.renderer.is_none() {
            match MultipassRenderer::new() {
                Ok(r) => self.renderer = Some(r),
                Err(err) => {
                    let msg = format!("wgpu init failed: {err}");
                    let scene_id = match &self.current.state {
                        GpuRenderState::Active { scene_id, .. }
                        | GpuRenderState::Error { scene_id, .. } => scene_id.clone(),
                        GpuRenderState::Idle => String::new(),
                    };
                    self.current.state = GpuRenderState::Error {
                        scene_id,
                        message: msg.clone(),
                    };
                    return Err(msg);
                }
            }
        }

        // Clock-derived, floor 0: the preview and the native output both
        // render through here, so a per-call minimum would run the audio
        // envelopes faster whenever two requests land close together.
        let dt = (elapsed_secs - self.last_elapsed_secs).clamp(0.0, 0.1);
        self.last_elapsed_secs = elapsed_secs;
        let resolved_bpm =
            resolve_bpm_uniforms_with_clock(elapsed_secs, audio.bpm, bpm_override, external_clock);
        let envelopes = self.envelopes.advance(audio, dt, resolved_bpm.beat_time);

        // A fade that has run its course commits (time-based, so whichever
        // consumer renders first after the end does it, once).
        if self.fade.as_ref().is_some_and(|f| {
            f.start_secs
                .is_some_and(|start| elapsed_secs - start >= f.duration_secs)
        }) {
            self.fade = None;
            let _ = self.transition_orchestrator.commit_next();
        }

        let Self {
            current,
            fade,
            crossfade,
            renderer,
            spectrum_64_override,
            waveform_64_override,
            script_uniforms,
            resource_dir,
            meta_pass,
            transition_orchestrator,
            ..
        } = self;
        let Some(renderer) = renderer.as_ref() else {
            return Err("wgpu renderer unavailable".into());
        };
        let resource_dir = resource_dir.as_deref();

        let spectrum_bins =
            spectrum_64_override.unwrap_or_else(|| expand_fft8_to_spectrum64(&audio.fft_bands));
        let waveform_samples = waveform_64_override.unwrap_or([0.0; 64]);
        renderer.upload_spectrum_and_waveform(&spectrum_bins, &waveform_samples);
        renderer.upload_script_uniforms(&script_uniforms.values);

        let Some(active_fade) = fade.as_mut() else {
            return render_slot(
                current,
                renderer,
                resource_dir,
                meta_pass,
                (w, h),
                elapsed_secs,
                frame,
                audio,
                controls,
                &script_uniforms.names,
                bpm_override,
                external_clock,
                &envelopes,
                records_frame_time,
                finish,
            );
        };

        // Crossfade: render the incoming scene, then the outgoing one with
        // its frozen controls, blend, and hand the blend to `finish`.
        let progress = active_fade.start_secs.map_or(0.0, |start| {
            ((elapsed_secs - start) / active_fade.duration_secs).clamp(0.0, 1.0)
        });
        let frozen = active_fade.frozen_controls;
        let frozen_script_uniforms = &active_fade.frozen_script_uniforms;
        let outgoing = &mut active_fade.outgoing;
        let blend = crossfade.get_or_insert_with(|| CrossfadePass::new(renderer.device()));
        let mut finish_cell = Some(finish);
        let mut outgoing_failed = None;
        let outcome = render_slot(
            current,
            renderer,
            resource_dir,
            meta_pass,
            (w, h),
            elapsed_secs,
            frame,
            audio,
            controls,
            &script_uniforms.names,
            bpm_override,
            external_clock,
            &envelopes,
            false,
            |incoming_target, r, meta| {
                let incoming_tex = incoming_target.texture(r)?;
                let mut no_meta = None;
                r.upload_script_uniforms(&frozen_script_uniforms.values);
                let mixed = render_slot(
                    outgoing,
                    r,
                    resource_dir,
                    &mut no_meta,
                    (w, h),
                    elapsed_secs,
                    frame,
                    audio,
                    frozen,
                    &frozen_script_uniforms.names,
                    bpm_override,
                    external_clock,
                    &envelopes,
                    false,
                    |outgoing_target, r2, _| {
                        let outgoing_tex = outgoing_target.texture(r2)?;
                        let blended = blend.blend(r2, outgoing_tex, incoming_tex, progress)?;
                        let f = finish_cell.take().ok_or_else(|| {
                            chromaticity_render::RenderError::Transition("finish used twice".into())
                        })?;
                        f(RenderTarget::Ready { texture: blended }, r2, meta)
                    },
                );
                match mixed {
                    Ok(out) => Ok(out),
                    Err(err) => {
                        // The outgoing scene broke: show the incoming alone
                        // and end the fade.
                        outgoing_failed = Some(err.clone());
                        match finish_cell.take() {
                            Some(f) => f(
                                RenderTarget::Ready {
                                    texture: incoming_tex,
                                },
                                r,
                                meta,
                            ),
                            None => Err(chromaticity_render::RenderError::Transition(err)),
                        }
                    }
                }
            },
        );

        match outcome {
            Ok(out) => {
                if active_fade.start_secs.is_none() {
                    // First good incoming frame: ADR-007 PrimeNext → Crossfade.
                    // Priming past the warm-switch timeout degrades to a cut.
                    match transition_orchestrator.mark_primed() {
                        Ok(()) => {
                            let _ = transition_orchestrator.begin_crossfade();
                            active_fade.start_secs = Some(elapsed_secs);
                        }
                        Err(_) => {
                            let _ = transition_orchestrator.commit_hard_cut();
                            *fade = None;
                        }
                    }
                }
                if let Some(err) = outgoing_failed {
                    eprintln!(
                        "[chromaticity-shell] crossfade ended early, outgoing scene failed: {err}"
                    );
                    *fade = None;
                    let _ = transition_orchestrator.commit_hard_cut();
                }
                Ok(out)
            }
            Err(err) => {
                // The incoming scene failed (compile or render): abort the
                // switch and keep the live picture (ADR-007).
                eprintln!("[chromaticity-shell] scene switch aborted, kept the live scene: {err}");
                let _ = transition_orchestrator.abort();
                if let Some(f) = fade.take() {
                    *current = f.outgoing;
                    *script_uniforms = f.frozen_script_uniforms;
                    renderer.upload_script_uniforms(&script_uniforms.values);
                }
                match finish_cell.take() {
                    Some(finish) => render_slot(
                        current,
                        renderer,
                        resource_dir,
                        meta_pass,
                        (w, h),
                        elapsed_secs,
                        frame,
                        audio,
                        controls,
                        &script_uniforms.names,
                        bpm_override,
                        external_clock,
                        &envelopes,
                        records_frame_time,
                        finish,
                    ),
                    None => Err(err),
                }
            }
        }
    }
}

/// Render `slot` into its offscreen texture and hand `&wgpu::Texture` to
/// `visit` (zero readback, no Meta pass). Used by the Mix program thread to
/// drive up to four independent scene layers on a shared [`MultipassRenderer`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_slot_visit<R>(
    slot: &mut SceneSlot,
    renderer: &MultipassRenderer,
    resource_dir: Option<&Path>,
    size: (u32, u32),
    elapsed_secs: f32,
    frame: u64,
    audio: &AudioUniformSnapshot,
    spectrum_64: Option<[f32; 64]>,
    waveform_64: Option<[f32; 64]>,
    controls: ShaderControls,
    script_uniforms: &ScriptUniformTable,
    bpm_override: &BpmOverrideState,
    external_clock: Option<ExternalClockSample>,
    envelopes: &SynAudioEnvelopes,
    visit: impl FnOnce(&chromaticity_render::wgpu::Texture) -> R,
) -> Result<R, String> {
    let mut no_meta = None;
    let spectrum_bins = spectrum_64.unwrap_or_else(|| expand_fft8_to_spectrum64(&audio.fft_bands));
    let waveform_samples = waveform_64.unwrap_or([0.0; 64]);
    renderer.upload_spectrum_and_waveform(&spectrum_bins, &waveform_samples);
    renderer.upload_script_uniforms(&script_uniforms.values);
    render_slot(
        slot,
        renderer,
        resource_dir,
        &mut no_meta,
        size,
        elapsed_secs,
        frame,
        audio,
        controls,
        &script_uniforms.names,
        bpm_override,
        external_clock,
        envelopes,
        false,
        |target, r, _| {
            let tex = target.texture(r)?;
            Ok(visit(tex))
        },
    )
}

/// Render one frame of `slot` (the body every render entry point shares):
/// resolve the scene, keep its cached pipelines, and let `finish` choose
/// what happens to the frame (readback, Meta pass, a texture visit, or the
/// crossfade). `records_frame_time` is set only when `finish` waits for
/// the GPU (a readback): a texture visit returns after encoding, so its
/// elapsed time is CPU-only and would make `last_frame_ms` (and every
/// GPU-load readout built on it) far too small.
#[allow(clippy::too_many_arguments)]
fn render_slot<R>(
    slot: &mut SceneSlot,
    renderer: &MultipassRenderer,
    resource_dir: Option<&Path>,
    meta_pass: &mut Option<MetaPostPass>,
    (w, h): (u32, u32),
    elapsed_secs: f32,
    frame: u64,
    audio: &AudioUniformSnapshot,
    controls: ShaderControls,
    script_uniform_names: &[String],
    bpm_override: &BpmOverrideState,
    external_clock: Option<ExternalClockSample>,
    envelopes: &SynAudioEnvelopes,
    records_frame_time: bool,
    finish: impl FnOnce(
        RenderTarget<'_>,
        &MultipassRenderer,
        &mut Option<MetaPostPass>,
    ) -> Result<R, chromaticity_render::RenderError>,
) -> Result<R, String> {
    if slot.compiled_script_uniform_names.as_slice() != script_uniform_names {
        slot.cached_pass = None;
        slot.cached_multipass_sources = None;
        slot.cached_multipass.clear();
        slot.compiled_script_uniform_names = script_uniform_names.to_vec();
    }

    let (scene_id, fragment_source, extra_passes) = match &slot.state {
        GpuRenderState::Idle => return Err("gpu renderer is idle (no active main.glsl)".into()),
        GpuRenderState::Error { message, .. } => return Err(message.clone()),
        GpuRenderState::Active {
            scene_id,
            fragment_source,
            extra_passes,
            ..
        } => (
            scene_id.clone(),
            fragment_source.clone(),
            extra_passes.clone(),
        ),
    };

    let mut uniforms = build_standard_uniforms_with_clock(
        (w, h),
        elapsed_secs,
        frame,
        audio,
        controls,
        bpm_override,
        external_clock,
    );
    let needs_envelopes = fragment_source.contains("chroma_AudioEnv0")
        || fragment_source.contains("uniform _ChromaSynBuiltins")
        || extra_passes.iter().any(|p| {
            p.fragment_glsl.contains("chroma_AudioEnv0")
                || p.fragment_glsl.contains("uniform _ChromaSynBuiltins")
        });
    if needs_envelopes {
        append_audio_envelope_uniforms(&mut uniforms, envelopes);
    }

    let started = Instant::now();

    // Multi-pass execution path when `scene.json` declares intermediate `PASSES` shaders.
    if !extra_passes.is_empty() {
        if slot.cached_multipass_sources.is_none() {
            let mut resolved_passes: Vec<ScenePassSource> = Vec::with_capacity(extra_passes.len());
            for (idx, p) in extra_passes.iter().enumerate() {
                let resolved_pass = match preprocess_shader_with_helpers(
                    &p.fragment_glsl,
                    resource_dir,
                    idx as u32,
                    script_uniform_names,
                ) {
                    Ok(src) => src,
                    Err(msg) => {
                        slot.state = GpuRenderState::Error {
                            scene_id,
                            message: msg.clone(),
                        };
                        return Err(msg);
                    }
                };
                resolved_passes.push(ScenePassSource {
                    label: p.label.clone(),
                    fragment_glsl: resolved_pass,
                    target_format: p.target_format,
                    feedback_self: p.feedback_self,
                });
            }
            let resolved_main = match preprocess_shader_with_helpers(
                &fragment_source,
                resource_dir,
                extra_passes.len() as u32,
                script_uniform_names,
            ) {
                Ok(src) => src,
                Err(msg) => {
                    slot.state = GpuRenderState::Error {
                        scene_id,
                        message: msg.clone(),
                    };
                    return Err(msg);
                }
            };
            slot.cached_multipass_sources = Some(CachedMultipassSources {
                passes: resolved_passes,
                final_fragment_glsl: resolved_main,
            });
        }

        let Some(cached_sources) = slot.cached_multipass_sources.as_ref() else {
            return Err("cached multipass sources unavailable".into());
        };

        let cache_pos = slot
            .cached_multipass
            .iter()
            .position(|c| c.target_size() == (w, h));
        let freshly_compiled = cache_pos.is_none();
        let mut cache = match cache_pos {
            Some(pos) => slot.cached_multipass.remove(pos),
            None => {
                let spec = build_multipass_spec(cached_sources, &scene_id, &uniforms, (w, h));
                match renderer.compile_cached_multipass(&spec) {
                    Ok(cache) => cache,
                    Err(err) => {
                        let msg = format!("multipass compile failed: {err}");
                        slot.cached_multipass_sources = None;
                        slot.cached_multipass.clear();
                        slot.state = GpuRenderState::Error {
                            scene_id,
                            message: msg.clone(),
                        };
                        return Err(msg);
                    }
                }
            }
        };
        // A freshly compiled feedback pipeline records two frames on
        // its first call so the first visible frame already samples
        // real prior-frame output rather than the black cold-start
        // buffer (single-call consumers such as thumbnails rely on
        // this). Every later call advances exactly one frame, so
        // feedback history accumulates across calls without a cap.
        let frames = if freshly_compiled && cache.has_feedback() {
            2
        } else {
            1
        };
        let result = finish(
            RenderTarget::Multi {
                cache: &mut cache,
                uniforms: &uniforms,
                frames,
            },
            renderer,
            meta_pass,
        )
        .map_err(|err| format!("multipass render failed: {err}"));
        if result.is_ok() {
            if slot.cached_multipass.len() >= MAX_CACHED_MULTIPASS_SIZES {
                slot.cached_multipass.remove(0);
            }
            slot.cached_multipass.push(cache);
        }
        match result {
            Ok(bytes) => {
                let elapsed_ms = started.elapsed().as_secs_f32() * 1000.0;
                slot.multipass_frame_index = slot.multipass_frame_index.saturating_add(1);
                if let GpuRenderState::Active {
                    frames_rendered,
                    last_frame_ms,
                    ..
                } = &mut slot.state
                {
                    *frames_rendered = frames_rendered.saturating_add(1);
                    if records_frame_time {
                        *last_frame_ms = elapsed_ms;
                    }
                }
                slot.last_controls = controls;
                return Ok(bytes);
            }
            Err(msg) => {
                slot.cached_multipass_sources = None;
                slot.cached_multipass.clear();
                slot.state = GpuRenderState::Error {
                    scene_id,
                    message: msg.clone(),
                };
                return Err(msg);
            }
        }
    }

    if slot.cached_pass.is_none() {
        let resolved_source = match preprocess_shader_with_helpers(
            &fragment_source,
            resource_dir,
            0,
            script_uniform_names,
        ) {
            Ok(src) => src,
            Err(msg) => {
                slot.state = GpuRenderState::Error {
                    scene_id,
                    message: msg.clone(),
                };
                return Err(msg);
            }
        };
        match renderer.compile_cached_single_pass(&scene_id, &resolved_source, &uniforms, (w, h)) {
            Ok(pass) => slot.cached_pass = Some(pass),
            Err(err) => {
                let msg = format!("shader compile failed: {err}");
                slot.state = GpuRenderState::Error {
                    scene_id,
                    message: msg.clone(),
                };
                return Err(msg);
            }
        }
    }

    let Some(cached) = slot.cached_pass.as_mut() else {
        return Err("cached GPU pipeline unavailable".into());
    };

    let rendered = finish(
        RenderTarget::Single {
            pass: cached,
            size: (w, h),
            uniforms: &uniforms,
        },
        renderer,
        meta_pass,
    );
    match rendered {
        Ok(bytes) => {
            let elapsed_ms = started.elapsed().as_secs_f32() * 1000.0;
            if let GpuRenderState::Active {
                frames_rendered,
                last_frame_ms,
                ..
            } = &mut slot.state
            {
                *frames_rendered = frames_rendered.saturating_add(1);
                if records_frame_time {
                    *last_frame_ms = elapsed_ms;
                }
            }
            slot.last_controls = controls;
            Ok(bytes)
        }
        Err(err) => {
            slot.cached_pass = None;
            let msg = format!("shader render failed: {err}");
            slot.state = GpuRenderState::Error {
                scene_id,
                message: msg.clone(),
            };
            Err(msg)
        }
    }
}

/// The data-only spec the ADR-007 [`TransitionOrchestrator`] is cued with
/// (it tracks the lifecycle; rendering uses the scene slots).
fn orchestrator_spec(scene_id: &str, fragment_source: &str) -> MultipassSpec {
    MultipassSpec {
        passes: vec![PassDef {
            label: Some(scene_id.to_owned()),
            fragment_glsl: fragment_source.to_owned(),
            uniforms: Vec::new(),
            input_textures: Vec::new(),
            target_format: TargetFormat::Rgba8Unorm,
            feedback_self: false,
        }],
        target_size: (640, 360),
        frame_count: 1,
    }
}

/// A compiled scene pipeline ready to render one frame, handed to the
/// `finish` step of [`GpuPreviewEngine::render_inner`].
enum RenderTarget<'a> {
    Single {
        pass: &'a mut CachedSinglePass,
        size: (u32, u32),
        uniforms: &'a [UniformInput],
    },
    Multi {
        cache: &'a mut CachedMultipass,
        uniforms: &'a [UniformInput],
        frames: u32,
    },
    /// An already rendered frame (a crossfade blend, or the incoming scene
    /// alone when the outgoing one failed).
    Ready {
        texture: &'a chromaticity_render::wgpu::Texture,
    },
}

impl<'a> RenderTarget<'a> {
    /// Render and read back tightly packed RGBA8 bytes (the pre-1a path).
    fn bytes(
        self,
        renderer: &MultipassRenderer,
    ) -> Result<Vec<u8>, chromaticity_render::RenderError> {
        match self {
            Self::Single {
                pass,
                size,
                uniforms,
            } => pass.render(renderer, size, uniforms),
            Self::Multi {
                cache,
                uniforms,
                frames,
            } => cache.render_frames(renderer, uniforms, frames),
            Self::Ready { texture } => read_texture_rgba8(renderer, texture),
        }
    }

    /// Render and leave the frame on the GPU.
    fn texture(
        self,
        renderer: &MultipassRenderer,
    ) -> Result<&'a chromaticity_render::wgpu::Texture, chromaticity_render::RenderError> {
        match self {
            Self::Single {
                pass,
                size,
                uniforms,
            } => pass.render_to_texture(renderer, size, uniforms),
            Self::Multi {
                cache,
                uniforms,
                frames,
            } => cache.render_frames_to_texture(renderer, uniforms, frames),
            Self::Ready { texture } => Ok(texture),
        }
    }
}

/// Construct the standard Chromaticity std140 uniform vector for a frame
/// using default (`Auto`, zero phase-scrub) BPM synchronization.
#[must_use]
pub fn build_standard_uniforms(
    target_size: (u32, u32),
    elapsed_secs: f32,
    frame: u64,
    audio: &AudioUniformSnapshot,
    controls: ShaderControls,
) -> Vec<UniformInput> {
    build_standard_uniforms_with_bpm(
        target_size,
        elapsed_secs,
        frame,
        audio,
        controls,
        &BpmOverrideState::default(),
    )
}

/// Construct the standard Chromaticity std140 uniform vector for a frame
/// applying an explicit [`BpmOverrideState`] to `chroma_BPM`
/// (`[bpm, beat_time, on_beat, bpm_sin]`).
#[must_use]
pub fn build_standard_uniforms_with_bpm(
    target_size: (u32, u32),
    elapsed_secs: f32,
    frame: u64,
    audio: &AudioUniformSnapshot,
    controls: ShaderControls,
    bpm_override: &BpmOverrideState,
) -> Vec<UniformInput> {
    build_standard_uniforms_with_clock(
        target_size,
        elapsed_secs,
        frame,
        audio,
        controls,
        bpm_override,
        None,
    )
}

/// Construct the standard Chromaticity std140 uniform vector for a frame
/// applying an explicit [`BpmOverrideState`] and optional [`ExternalClockSample`]
/// (e.g. locked 24 PPQN MIDI Clock) to `chroma_BPM`
/// (`[bpm, beat_time, on_beat, bpm_sin]`).
#[must_use]
pub fn build_standard_uniforms_with_clock(
    target_size: (u32, u32),
    elapsed_secs: f32,
    frame: u64,
    audio: &AudioUniformSnapshot,
    controls: ShaderControls,
    bpm_override: &BpmOverrideState,
    external_clock: Option<ExternalClockSample>,
) -> Vec<UniformInput> {
    let w = target_size.0 as f32;
    let h = target_size.1 as f32;
    let aspect = if h > 0.0 { w / h } else { 1.0 };
    let resolved_bpm =
        resolve_bpm_uniforms_with_clock(elapsed_secs, audio.bpm, bpm_override, external_clock);

    vec![
        UniformInput {
            name: "chroma_Time".to_string(),
            value: UniformValue::Vec4([elapsed_secs, 1.0 / 60.0, frame as f32, aspect]),
        },
        UniformInput {
            name: "chroma_Resolution".to_string(),
            value: UniformValue::Vec4([w, h, 1.0 / w.max(1.0), 1.0 / h.max(1.0)]),
        },
        UniformInput {
            name: "chroma_BPM".to_string(),
            value: UniformValue::Vec4([
                resolved_bpm.bpm,
                resolved_bpm.beat_time,
                resolved_bpm.on_beat,
                resolved_bpm.bpm_sin,
            ]),
        },
        UniformInput {
            name: "chroma_AudioRMS".to_string(),
            value: UniformValue::Vec4([audio.rms, 0.0, 0.0, 0.0]),
        },
        UniformInput {
            name: "chroma_AudioPeak".to_string(),
            value: UniformValue::Vec4([audio.peak, 0.0, 0.0, 0.0]),
        },
        UniformInput {
            name: "chroma_AudioFFT".to_string(),
            value: UniformValue::FloatArray(audio.fft_bands.to_vec()),
        },
        UniformInput {
            name: "chroma_Ctrl0".to_string(),
            value: UniformValue::Vec4([controls[0], controls[1], controls[2], controls[3]]),
        },
        UniformInput {
            name: "chroma_Ctrl1".to_string(),
            value: UniformValue::Vec4([controls[4], controls[5], controls[6], controls[7]]),
        },
        UniformInput {
            name: "chroma_Ctrl2".to_string(),
            value: UniformValue::Vec4([controls[8], controls[9], controls[10], controls[11]]),
        },
        UniformInput {
            name: "chroma_Ctrl3".to_string(),
            value: UniformValue::Vec4([controls[12], controls[13], controls[14], controls[15]]),
        },
        UniformInput {
            name: "chroma_Ctrl4".to_string(),
            value: UniformValue::Vec4([controls[16], controls[17], controls[18], controls[19]]),
        },
        UniformInput {
            name: "chroma_Ctrl5".to_string(),
            value: UniformValue::Vec4([controls[20], controls[21], controls[22], controls[23]]),
        },
        UniformInput {
            name: "chroma_Ctrl6".to_string(),
            value: UniformValue::Vec4([controls[24], controls[25], controls[26], controls[27]]),
        },
        UniformInput {
            name: "chroma_Ctrl7".to_string(),
            value: UniformValue::Vec4([controls[28], controls[29], controls[30], controls[31]]),
        },
    ]
}

/// Append the full [`SynAudioEnvelopes`] std140 uniform vectors (`chroma_AudioEnv0..3`
/// and `chroma_AudioMeta`) for shaders declaring extended reactive envelopes.
pub fn append_audio_envelope_uniforms(
    uniforms: &mut Vec<UniformInput>,
    envelopes: &SynAudioEnvelopes,
) {
    uniforms.push(UniformInput {
        name: "chroma_AudioEnv0".to_string(),
        value: UniformValue::Vec4([
            envelopes.level,
            envelopes.hits,
            envelopes.presence,
            envelopes.time,
        ]),
    });
    uniforms.push(UniformInput {
        name: "chroma_AudioEnv1".to_string(),
        value: UniformValue::Vec4([
            envelopes.bass_level,
            envelopes.bass_hits,
            envelopes.bass_presence,
            envelopes.bass_time,
        ]),
    });
    uniforms.push(UniformInput {
        name: "chroma_AudioEnv2".to_string(),
        value: UniformValue::Vec4([
            envelopes.mid_level,
            envelopes.mid_hits,
            envelopes.mid_presence,
            envelopes.mid_time,
        ]),
    });
    uniforms.push(UniformInput {
        name: "chroma_AudioEnv3".to_string(),
        value: UniformValue::Vec4([
            envelopes.high_level,
            envelopes.high_hits,
            envelopes.high_presence,
            envelopes.high_time,
        ]),
    });
    uniforms.push(UniformInput {
        name: "chroma_AudioMeta".to_string(),
        value: UniformValue::Vec4([
            envelopes.fade_in_out,
            envelopes.intensity,
            envelopes.bpm_confidence,
            envelopes.random_on_beat,
        ]),
    });
}

/// Construct the standard single-pass [`MultipassSpec`] carrying the
/// Chromaticity std140 uniform block.
#[must_use]
pub fn build_standard_spec(
    label: &str,
    fragment_glsl: String,
    target_size: (u32, u32),
    elapsed_secs: f32,
    frame: u64,
    audio: &AudioUniformSnapshot,
    controls: ShaderControls,
) -> MultipassSpec {
    let uniforms = build_standard_uniforms(target_size, elapsed_secs, frame, audio, controls);

    MultipassSpec {
        passes: vec![PassDef {
            label: Some(label.to_string()),
            fragment_glsl,
            uniforms,
            input_textures: Vec::new(),
            target_format: TargetFormat::Rgba8Unorm,
            feedback_self: false,
        }],
        target_size,
        frame_count: 1,
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod gpu_render_pins {
    //! Evidence: EV-RENDER-CONFORMANCE (T1) — shell GPU preview engine
    //! state-machine and uniform-packing pins.

    use super::*;

    const SAMPLE_SHADER: &str = r#"
#version 450
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 fragColor;

layout(set = 0, binding = 0) uniform Uniforms {
    vec4 chroma_Time;
    vec4 chroma_Resolution;
    vec4 chroma_BPM;
    vec4 chroma_AudioRMS;
    vec4 chroma_AudioPeak;
    float chroma_AudioFFT[8];
    vec4 chroma_Ctrl0;
    vec4 chroma_Ctrl1;
};

void main() {
    float r = clamp(uv.x * 0.5 + chroma_AudioRMS.x * 0.5, 0.0, 1.0);
    float g = clamp(uv.y * 0.5 + chroma_Ctrl0.x * 0.5, 0.0, 1.0);
    float b = clamp(0.25 + chroma_AudioFFT[0] * 0.5, 0.0, 1.0);
    fragColor = vec4(r, g, b, 1.0);
}
"#;

    #[test]
    fn gpu_preview_engine_starts_idle_and_renders_inline_shader() {
        let mut engine = GpuPreviewEngine::new();
        assert_eq!(engine.state_name(), "idle");
        assert!(
            engine
                .render_frame(
                    32,
                    32,
                    0.0,
                    1,
                    &AudioUniformSnapshot::default(),
                    [0.5; MAX_SHADER_CONTROLS]
                )
                .is_err()
        );

        engine.set_inline_shader("test-scene".into(), SAMPLE_SHADER.into());
        assert_eq!(engine.state_name(), "active");

        let bytes = engine
            .render_frame(
                32,
                32,
                1.25,
                10,
                &AudioUniformSnapshot::default(),
                [0.5; MAX_SHADER_CONTROLS],
            )
            .expect("inline shader should render via wgpu");
        assert_eq!(bytes.len(), 32 * 32 * 4);
        assert_eq!(engine.status().frames_rendered, 1);
        // Verify alpha channel is opaque and non-zero RGB was written.
        assert_eq!(bytes[3], 255);
        assert!(bytes.iter().step_by(4).any(|&r| r > 0));

        // Second frame reuses cached pipeline and handles dynamic resize.
        let bytes2 = engine
            .render_frame(
                64,
                36,
                1.26,
                11,
                &AudioUniformSnapshot::default(),
                [0.75; MAX_SHADER_CONTROLS],
            )
            .expect("cached pipeline should handle resize and uniform update");
        assert_eq!(bytes2.len(), 64 * 36 * 4);
        assert_eq!(engine.status().frames_rendered, 2);

        // Byte-identity pin: cached single-pass output equals MultipassRenderer::render.
        let renderer = MultipassRenderer::new().expect("wgpu renderer");
        let spec = build_standard_spec(
            "test-scene",
            SAMPLE_SHADER.into(),
            (64, 36),
            1.26,
            11,
            &AudioUniformSnapshot::default(),
            [0.75; MAX_SHADER_CONTROLS],
        );
        let reference = renderer.render(&spec).expect("reference multipass render");
        assert_eq!(
            bytes2, reference,
            "CachedSinglePass must produce bit-identical bytes to MultipassRenderer::render"
        );
    }

    #[test]
    fn invalid_shader_transitions_to_error_state_without_panicking() {
        let mut engine = GpuPreviewEngine::new();
        engine.set_inline_shader("broken".into(), "not valid glsl".into());
        let err = engine.render_frame(
            16,
            16,
            0.0,
            1,
            &AudioUniformSnapshot::default(),
            [0.5; MAX_SHADER_CONTROLS],
        );
        assert!(err.is_err());
        assert_eq!(engine.state_name(), "error");
        assert!(engine.status().error.is_some());
    }

    #[test]
    fn all_scenes_local_shaders_compile_and_render_on_gpu() {
        let scenes_root = std::env::var_os("CHROMATICITY_LOCAL_SCENES_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("..")
                    .join("..")
                    .join(".local")
                    .join("scenes")
            });
        if !scenes_root.is_dir() {
            return;
        }
        let mut entries: Vec<_> = std::fs::read_dir(&scenes_root)
            .expect("read .local/scenes")
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("chroma"))
            .collect();
        entries.sort();

        let mut engine = GpuPreviewEngine::new();
        let audio = AudioUniformSnapshot {
            bpm: 128.0,
            rms: 0.45,
            peak: 0.72,
            fft_bands: [0.6, 0.5, 0.4, 0.35, 0.3, 0.25, 0.2, 0.15],
            ..AudioUniformSnapshot::default()
        };

        let export_dir = std::env::var_os("CHROMATICITY_EXPORT_GALLERY_DIR").map(PathBuf::from);
        let bench_mode = std::env::var_os("CHROMATICITY_BENCH_SHADERS").is_some();
        let (w, h) = if bench_mode {
            (640u32, 360u32)
        } else if export_dir.is_some() {
            (320u32, 180u32)
        } else {
            (32u32, 32u32)
        };

        let mut rendered_count = 0usize;
        for dir in entries {
            if !dir.join("main.glsl").is_file() {
                continue;
            }
            let id = dir
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("scene")
                .to_string();
            engine.set_scene(id.clone(), &dir);
            assert_eq!(engine.state_name(), "active", "scene {id} should arm");
            let bytes = engine
                .render_frame(w, h, 2.5, 150, &audio, [0.5; MAX_SHADER_CONTROLS])
                .unwrap_or_else(|e| panic!("shader {id} failed to compile/render: {e}"));
            assert_eq!(bytes.len(), (w * h * 4) as usize);
            assert!(
                bytes
                    .chunks_exact(4)
                    .any(|px| px[0] > 0 || px[1] > 0 || px[2] > 0),
                "shader {id} rendered all-black output"
            );
            if bench_mode {
                let mut total_ms = 0.0_f64;
                let samples = 10u64;
                for i in 0..samples {
                    let t0 = Instant::now();
                    let _ = engine
                        .render_frame(
                            w,
                            h,
                            2.5 + (i as f32) * 0.016,
                            151 + i,
                            &audio,
                            [0.5; MAX_SHADER_CONTROLS],
                        )
                        .unwrap_or_else(|e| panic!("bench frame failed for {id}: {e}"));
                    total_ms += t0.elapsed().as_secs_f64() * 1000.0;
                }
                let avg_ms = total_ms / (samples as f64);
                let fps = 1000.0 / avg_ms.max(0.001);
                println!("BENCH {id}: {avg_ms:.2} ms/frame ({fps:.0} FPS) @ {w}x{h}");
            }
            if let Some(ref out_dir) = export_dir {
                let _ = std::fs::create_dir_all(out_dir);
                let _ = std::fs::write(out_dir.join(format!("{id}.rgba")), &bytes);
            }
            rendered_count += 1;
        }
        assert!(
            rendered_count >= 20,
            "expected at least 20 live shaders in scenes-local, rendered {rendered_count}"
        );
    }

    #[test]
    fn bpm_override_auto_uses_audio_bpm_and_applies_phase_scrub() {
        let base = BpmOverrideState::default();
        // At 120 BPM (2 beats/sec), elapsed = 1.0s => beat_time = 2.0, phase = 0.0 => on_beat = 1.0.
        let r0 = resolve_bpm_uniforms(1.0, 120.0, &base);
        assert_eq!(r0.bpm, 120.0);
        assert!((r0.beat_time - 2.0).abs() < 1e-5);
        assert!((r0.on_beat - 1.0).abs() < 1e-5);
        assert!((r0.bpm_sin - 0.5).abs() < 1e-5);

        // Apply +0.25 beat phase scrub => beat_time = 2.25, phase = 0.25 => sin(pi/2) = 1.0 => bpm_sin = 1.0.
        let scrubbed = BpmOverrideState {
            mode: BpmOverrideMode::Auto,
            phase_offset_beats: 0.25,
            resync_epoch_ms: 0,
        };
        let r1 = resolve_bpm_uniforms(1.0, 120.0, &scrubbed);
        assert_eq!(r1.bpm, 120.0);
        assert!((r1.beat_time - 2.25).abs() < 1e-5);
        assert!(r1.on_beat < 0.3 && r1.on_beat > 0.1);
        assert!((r1.bpm_sin - 1.0).abs() < 1e-5);

        // Negative phase scrub wraps cleanly into [0, 1) without NaN/negative phase.
        let neg = BpmOverrideState {
            mode: BpmOverrideMode::Auto,
            phase_offset_beats: -0.25,
            resync_epoch_ms: 0,
        };
        let r2 = resolve_bpm_uniforms(0.0, 120.0, &neg);
        assert!((r2.beat_time - (-0.25)).abs() < 1e-5);
        assert!(r2.on_beat >= 0.0 && r2.on_beat <= 1.0);
        assert!(r2.bpm_sin.abs() < 1e-5);
    }

    #[test]
    fn bpm_override_manual_locks_tempo_and_honors_resync_epoch() {
        let manual = BpmOverrideState {
            mode: BpmOverrideMode::Manual { bpm: 128.0 },
            phase_offset_beats: 0.5,
            resync_epoch_ms: 2000,
        };
        // Audio reports 95 BPM, but Manual locks to 128 BPM; resynced at t=2.0s.
        // At elapsed = 2.0s => dt = 0.0s => beat_time = 0.5, phase = 0.5 => bpm_sin = 0.5.
        let r_at_resync = resolve_bpm_uniforms(2.0, 95.0, &manual);
        assert_eq!(r_at_resync.bpm, 128.0);
        assert!((r_at_resync.beat_time - 0.5).abs() < 1e-5);
        assert!((r_at_resync.bpm_sin - 0.5).abs() < 1e-5);

        // 0.46875s later (= 1 beat at 128 BPM): beat_time advances by exactly 1.0 beat.
        let r_next_beat = resolve_bpm_uniforms(2.468_75, 95.0, &manual);
        assert_eq!(r_next_beat.bpm, 128.0);
        assert!((r_next_beat.beat_time - 1.5).abs() < 1e-4);

        // Verify packing into `chroma_BPM` uniform vec4.
        let audio = AudioUniformSnapshot {
            bpm: 95.0,
            ..AudioUniformSnapshot::default()
        };
        let uniforms = build_standard_uniforms_with_bpm(
            (64, 36),
            2.0,
            120,
            &audio,
            [0.5; MAX_SHADER_CONTROLS],
            &manual,
        );
        let bpm_vec = uniforms
            .iter()
            .find(|u| u.name == "chroma_BPM")
            .expect("chroma_BPM uniform present");
        match bpm_vec.value {
            UniformValue::Vec4([bpm, beat_time, on_beat, bpm_sin]) => {
                assert_eq!(bpm, 128.0);
                assert!((beat_time - 0.5).abs() < 1e-5);
                assert!(on_beat > 0.0 && on_beat < 0.1);
                assert!((bpm_sin - 0.5).abs() < 1e-5);
            }
            ref other => panic!("expected Vec4 for chroma_BPM, got {other:?}"),
        }
    }

    #[test]
    fn bpm_override_off_zeroes_bpm_and_disables_beat_pulses() {
        let off = BpmOverrideState {
            mode: BpmOverrideMode::Off,
            phase_offset_beats: 0.75,
            resync_epoch_ms: 500,
        };
        let resolved = resolve_bpm_uniforms(4.0, 140.0, &off);
        assert_eq!(resolved.bpm, 0.0);
        assert_eq!(resolved.beat_time, 0.0);
        assert_eq!(resolved.on_beat, 0.0);
        assert_eq!(resolved.bpm_sin, 0.0);

        let audio = AudioUniformSnapshot {
            bpm: 140.0,
            ..AudioUniformSnapshot::default()
        };
        let uniforms = build_standard_uniforms_with_bpm(
            (64, 36),
            4.0,
            240,
            &audio,
            [0.5; MAX_SHADER_CONTROLS],
            &off,
        );
        let bpm_vec = uniforms
            .iter()
            .find(|u| u.name == "chroma_BPM")
            .expect("chroma_BPM uniform present");
        match bpm_vec.value {
            UniformValue::Vec4(v) => assert_eq!(v, [0.0, 0.0, 0.0, 0.0]),
            ref other => panic!("expected Vec4 for chroma_BPM, got {other:?}"),
        }
    }

    #[test]
    fn grandmaster_flagship_scenes_validate_script_and_render_on_metal() {
        use crate::script_host::ScriptHost;
        use chromaticity_scene::loader::load_chroma_dir;
        use chromaticity_scene::validator::{ValidationMode, validate};
        use std::collections::BTreeSet;

        let scenes_root = std::env::var_os("CHROMATICITY_LOCAL_SCENES_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("..")
                    .join("..")
                    .join(".local")
                    .join("scenes")
            });
        if !scenes_root.is_dir() {
            return;
        }
        let flagships = [
            "gm-kerr-hologram-orrery.chroma",
            "gm-dyson-prismatic-lotus.chroma",
            "gm-hyperbolic-opal-cathedral.chroma",
            "gm-quantum-ferro-nebula.chroma",
        ];

        let mut engine = GpuPreviewEngine::new();
        let mut script_host = ScriptHost::new();

        for folder in flagships {
            let dir = scenes_root.join(folder);
            assert!(
                dir.is_dir(),
                "missing flagship scene dir: {}",
                dir.display()
            );

            // 1. Strict schema validation via chromaticity-scene
            let scene =
                load_chroma_dir(&dir).unwrap_or_else(|e| panic!("failed to load {folder}: {e}"));
            let warnings = validate(&scene, ValidationMode::Strict)
                .unwrap_or_else(|e| panic!("strict validation failed for {folder}: {e:?}"));
            assert!(
                warnings.is_empty(),
                "{folder} produced strict warnings: {warnings:?}"
            );
            assert_eq!(
                scene.controls.len(),
                12,
                "{folder} should declare 12 controls"
            );

            let groups: BTreeSet<String> = scene
                .controls
                .iter()
                .map(|c| c.ui_group.clone().unwrap_or_default())
                .collect();
            assert_eq!(
                groups,
                ["Geometry", "Motion", "Optics", "Performance"]
                    .into_iter()
                    .map(String::from)
                    .collect::<BTreeSet<_>>(),
                "{folder} must organize controls into the 4 canonical UI_GROUPs"
            );
            for c in &scene.controls {
                assert!(
                    c.description
                        .as_deref()
                        .is_some_and(|d| !d.trim().is_empty()),
                    "{folder} control {} missing DESCRIPTION",
                    c.name
                );
            }
            let presets = scene
                .extensions
                .get("PRESETS")
                .and_then(|v| v.as_array())
                .unwrap_or_else(|| panic!("{folder} missing PRESETS array"));
            assert_eq!(presets.len(), 5, "{folder} should ship 5 factory presets");

            // 2. QuickJS script.js lifecycle + deterministic drift & transient decay
            script_host.set_scene(folder.to_string(), &dir);
            assert_eq!(
                script_host.state_name(),
                "active",
                "{folder} script.js failed to arm: {:?}",
                script_host.status().error
            );
            let mut controls = [0.5_f32; MAX_SHADER_CONTROLS];
            for step in 0..30u64 {
                let peak = if step == 10 { 0.92 } else { 0.25 };
                let audio = AudioUniformSnapshot {
                    bpm: 126.0,
                    rms: if step == 10 { 0.78 } else { 0.35 },
                    peak,
                    fft_bands: [0.6, 0.5, 0.4, 0.35, 0.3, 0.25, 0.2, 0.15],
                    ..AudioUniformSnapshot::default()
                };
                let emitted =
                    script_host.tick(step as f32 * (1.0 / 60.0), 1.0 / 60.0, step, &audio);
                assert_eq!(
                    script_host.state_name(),
                    "active",
                    "{folder} script.js errored on tick {step}"
                );
                for (i, slot) in controls.iter_mut().enumerate().skip(13) {
                    let key = format!("ctrl_{i}");
                    if let Some(&val) = emitted.get(&key) {
                        assert!(val.is_finite(), "{folder} emitted non-finite {key}");
                        *slot = val;
                    }
                }
            }
            assert!(
                (controls[13] - 0.5).abs() > 1e-4 || (controls[14] - 0.5).abs() > 1e-4,
                "{folder} script.js should emit non-zero beat drift"
            );
            assert!(
                controls[15] > 0.5,
                "{folder} script.js should emit positive transient decay envelope after peak"
            );

            // 3. Live Metal wgpu compilation & render with all 16 control floats
            engine.set_scene(folder.to_string(), &dir);
            let audio = AudioUniformSnapshot {
                bpm: 126.0,
                rms: 0.48,
                peak: 0.75,
                fft_bands: [0.65, 0.55, 0.45, 0.38, 0.32, 0.28, 0.22, 0.18],
                ..AudioUniformSnapshot::default()
            };
            let bytes = engine
                .render_frame(640, 360, 2.5, 150, &audio, controls)
                .unwrap_or_else(|e| panic!("{folder} Metal compile/render failed: {e}"));
            assert_eq!(bytes.len(), 640 * 360 * 4);
            assert!(
                bytes
                    .chunks_exact(4)
                    .any(|px| px[0] > 0 || px[1] > 0 || px[2] > 0),
                "{folder} rendered all-black frame"
            );
        }
    }

    #[test]
    fn all_31_bundled_scenes_compile_and_render_on_gpu() {
        let bundled_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../resources/scenes");
        let mut scene_dirs = Vec::new();
        for sub in ["library", "welcome", "examples"] {
            let dir = bundled_root.join(sub);
            for entry in std::fs::read_dir(&dir).expect("read bundled subdir") {
                let p = entry.expect("dir entry").path();
                if p.extension().and_then(|s| s.to_str()) == Some("chroma") {
                    scene_dirs.push(p);
                }
            }
        }
        scene_dirs.sort();
        assert_eq!(
            scene_dirs.len(),
            31,
            "expected all 31 bundled .chroma scenes"
        );

        let mut engine = GpuPreviewEngine::new();
        let audio = AudioUniformSnapshot {
            bpm: 124.0,
            rms: 0.45,
            peak: 0.72,
            fft_bands: [0.6, 0.5, 0.4, 0.35, 0.3, 0.25, 0.2, 0.15],
            ..AudioUniformSnapshot::default()
        };
        for scene_dir in &scene_dirs {
            let id = scene_dir
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("scene")
                .to_string();
            assert!(
                scene_dir.join("main.glsl").is_file(),
                "bundled scene missing main.glsl: {}",
                scene_dir.display()
            );
            engine.set_scene(id.clone(), scene_dir);
            let bytes = engine
                .render_frame(160, 90, 1.5, 90, &audio, [0.5; MAX_SHADER_CONTROLS])
                .unwrap_or_else(|e| panic!("bundled scene {id} failed Metal compile/render: {e}"));
            assert_eq!(bytes.len(), 160 * 90 * 4);
            assert!(
                bytes
                    .chunks_exact(4)
                    .any(|px| px[0] > 0 || px[1] > 0 || px[2] > 0),
                "bundled scene {id} rendered all-black frame"
            );
        }
    }

    #[test]
    #[ignore = "generates docs/reference/scenes/images/*.png and public/scene-thumbs/*.jpg on Metal"]
    fn render_all_bundled_scene_catalog_images() {
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let bundled_root = repo_root.join("resources/scenes");
        let docs_img_dir = repo_root.join("docs/reference/scenes/images");
        let thumbs_dir = repo_root.join("public/scene-thumbs");
        std::fs::create_dir_all(&docs_img_dir).expect("create docs/reference/scenes/images");
        std::fs::create_dir_all(&thumbs_dir).expect("create public/scene-thumbs");

        let mut engine = GpuPreviewEngine::new();
        let audio = AudioUniformSnapshot {
            bpm: 124.0,
            rms: 0.48,
            peak: 0.76,
            fft_bands: [0.68, 0.56, 0.44, 0.38, 0.34, 0.28, 0.22, 0.18],
            ..AudioUniformSnapshot::default()
        };

        let (w, h) = (640u32, 360u32);
        for sub in ["library", "welcome", "examples"] {
            let dir = bundled_root.join(sub);
            let mut entries: Vec<_> = std::fs::read_dir(&dir)
                .expect("read bundled subdir")
                .map(|e| e.expect("dir entry").path())
                .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("chroma"))
                .collect();
            entries.sort();

            for scene_dir in entries {
                let id = scene_dir
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .expect("scene stem")
                    .to_string();
                engine.set_scene(id.clone(), &scene_dir);
                let rgba = engine
                    .render_frame(w, h, 2.4, 144, &audio, [0.5; MAX_SHADER_CONTROLS])
                    .unwrap_or_else(|e| panic!("render {id} failed: {e}"));
                let img = image::RgbaImage::from_raw(w, h, rgba).expect("rgba image");
                let png_path = docs_img_dir.join(format!("{id}.png"));
                img.save(&png_path).expect("save scene catalog png");
                if sub == "library" {
                    let rgb = image::DynamicImage::ImageRgba8(img).to_rgb8();
                    let jpg_path = thumbs_dir.join(format!("{id}.jpg"));
                    let mut out = Vec::new();
                    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 86);
                    enc.encode(rgb.as_raw(), w, h, image::ExtendedColorType::Rgb8)
                        .expect("encode scene thumb jpg");
                    std::fs::write(&jpg_path, out).expect("write scene thumb jpg");
                }
                eprintln!(
                    "[scene-catalog] rendered {sub}/{id} -> {}",
                    png_path.display()
                );
            }
        }
    }

    #[test]
    fn ssf_helper_prelude_and_audio_envelope_uniforms_render_on_gpu() {
        let mut engine = GpuPreviewEngine::new();
        let shader = r#"
#version 450
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 fragColor;

layout(set = 0, binding = 0) uniform Uniforms {
    vec4 chroma_Time;
    vec4 chroma_Resolution;
    vec4 chroma_BPM;
    vec4 chroma_AudioRMS;
    vec4 chroma_AudioPeak;
    vec4 chroma_AudioFFT[2];
    vec4 chroma_Ctrl0;
    vec4 chroma_Ctrl1;
    vec4 chroma_Ctrl2;
    vec4 chroma_Ctrl3;
    vec4 chroma_AudioEnv0;
    vec4 chroma_AudioEnv1;
    vec4 chroma_AudioEnv2;
    vec4 chroma_AudioEnv3;
    vec4 chroma_AudioMeta;
};

void main() {
    vec2 p = _rotate(uv - 0.5, chroma_Time.x + chroma_AudioEnv1.w);
    float n = _fbm(p * 4.0);
    float h = _map(n + chroma_AudioEnv0.y, 0.0, 2.0, 0.0, 1.0);
    vec3 col = _hsv2rgb(vec3(h, 0.85, 0.6 + 0.4 * chroma_AudioMeta.y));
    fragColor = vec4(clamp(col, 0.0, 1.0), 1.0);
}
"#;
        engine.set_inline_shader("ssf-env-test".into(), shader.into());
        let audio = AudioUniformSnapshot {
            bpm: 128.0,
            rms: 0.65,
            peak: 0.9,
            fft_bands: [0.85, 0.75, 0.55, 0.45, 0.35, 0.25, 0.2, 0.15],
            ..AudioUniformSnapshot::default()
        };
        let bytes = engine
            .render_frame(160, 90, 1.0, 60, &audio, [0.5; MAX_SHADER_CONTROLS])
            .expect("SSF helper prelude + AudioEnv shader must compile and render on Metal");
        assert_eq!(bytes.len(), 160 * 90 * 4);
        assert!(
            bytes
                .chunks_exact(4)
                .any(|px| px[0] > 0 || px[1] > 0 || px[2] > 0),
            "SSF helper + AudioEnv shader rendered all-black"
        );
    }

    #[test]
    fn multipass_scene_passes_compile_and_render_on_gpu() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "chromaticity-multipass-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let scene_json = r#"{
            "TITLE": "Multipass Test",
            "CREDIT": "Chromaticity",
            "DESCRIPTION": "Two-pass GPU test",
            "PASSES": [
                { "TARGET": "pass0", "FLOAT": true }
            ]
        }"#;
        let pass0_glsl = r#"#version 450
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 fragColor;
layout(set = 0, binding = 0, std140) uniform Uniforms {
    vec4 chroma_Time;
    vec4 chroma_Resolution;
    vec4 chroma_BPM;
    vec4 chroma_AudioRMS;
    vec4 chroma_AudioPeak;
    float chroma_AudioFFT[8];
    vec4 chroma_Ctrl0;
    vec4 chroma_Ctrl1;
    vec4 chroma_Ctrl2;
    vec4 chroma_Ctrl3;
};
void main() {
    fragColor = vec4(0.2 + 0.6 * uv.x, 0.3 + 0.5 * uv.y, 0.8, 1.0);
}
"#;
        let main_glsl = r#"#version 450
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 fragColor;
layout(set = 0, binding = 0, std140) uniform Uniforms {
    vec4 chroma_Time;
    vec4 chroma_Resolution;
    vec4 chroma_BPM;
    vec4 chroma_AudioRMS;
    vec4 chroma_AudioPeak;
    float chroma_AudioFFT[8];
    vec4 chroma_Ctrl0;
    vec4 chroma_Ctrl1;
    vec4 chroma_Ctrl2;
    vec4 chroma_Ctrl3;
};
layout(set = 0, binding = 1) uniform texture2D pass0_tex;
layout(set = 0, binding = 2) uniform sampler pass0_samp;
void main() {
    vec4 prev = texture(sampler2D(pass0_tex, pass0_samp), uv);
    fragColor = vec4(prev.rgb * (0.8 + 0.2 * sin(chroma_Time.x)), 1.0);
}
"#;
        std::fs::write(tmp_dir.join("scene.json"), scene_json).unwrap();
        std::fs::write(tmp_dir.join("pass0.glsl"), pass0_glsl).unwrap();
        std::fs::write(tmp_dir.join("main.glsl"), main_glsl).unwrap();

        let mut engine = GpuPreviewEngine::new();
        engine.set_scene("multipass-test".into(), &tmp_dir);
        let bytes = engine
            .render_frame(
                160,
                90,
                1.0,
                1,
                &AudioUniformSnapshot::default(),
                [0.5; MAX_SHADER_CONTROLS],
            )
            .expect("multipass scene must compile and render on Metal");
        assert_eq!(bytes.len(), 160 * 90 * 4);
        assert!(
            bytes
                .chunks_exact(4)
                .any(|px| px[0] > 20 && px[1] > 20 && px[2] > 20),
            "multipass scene rendered all-black"
        );
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    /// Render the same frame plain and with a non-identity Meta config, and
    /// check the GPU post-pass equals the CPU reference applied to the
    /// plain frame (1 LSB tolerance; alpha exact).
    /// A scene directory whose `main.glsl` writes `rgb` (GLSL expressions).
    fn colour_scene(name: &str, rgb: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("chromaticity-fade-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("main.glsl"),
            format!(
                "#version 450\nlayout(location = 0) in vec2 uv;\nlayout(location = 0) out vec4 fragColor;\n\
                 layout(set = 0, binding = 0) uniform Uniforms {{ vec4 chroma_Time; vec4 chroma_Resolution; \
                 vec4 chroma_BPM; vec4 chroma_AudioRMS; vec4 chroma_AudioPeak; float chroma_AudioFFT[8]; \
                 vec4 chroma_Ctrl0; vec4 chroma_Ctrl1; }};\n\
                 void main() {{ fragColor = vec4({rgb}, 1.0); }}\n"
            ),
        )
        .unwrap();
        dir
    }

    fn frame_at(engine: &mut GpuPreviewEngine, size: (u32, u32), t: f32, ctrl0: f32) -> [u8; 4] {
        let mut controls = [0.5_f32; MAX_SHADER_CONTROLS];
        controls[0] = ctrl0;
        let bytes = engine
            .render_frame_with_bpm(
                size.0,
                size.1,
                t,
                1,
                &AudioUniformSnapshot::default(),
                controls,
                &BpmOverrideState::default(),
            )
            .unwrap();
        [bytes[0], bytes[1], bytes[2], bytes[3]]
    }

    #[test]
    fn crossfade_runs_on_the_clock_and_commits_to_the_new_scene() {
        let mut engine = GpuPreviewEngine::new();
        engine.set_scene("red".into(), &colour_scene("red", "1.0, 0.0, 0.0"));
        assert_eq!(frame_at(&mut engine, (32, 18), 9.0, 0.5), [255, 0, 0, 255]);
        engine
            .set_scene_with_fade("blue".into(), &colour_scene("blue", "0.0, 0.0, 1.0"), 1.0)
            .unwrap();
        assert!(engine.is_fading());
        // First incoming frame starts the clock: still all outgoing.
        assert_eq!(frame_at(&mut engine, (32, 18), 10.0, 0.5), [255, 0, 0, 255]);
        // Another consumer, another size, same clock: same progress.
        let mid_a = frame_at(&mut engine, (32, 18), 10.5, 0.5);
        let mid_b = frame_at(&mut engine, (64, 36), 10.5, 0.5);
        assert_eq!(mid_a, mid_b, "two consumers see the same fade");
        assert!(
            mid_a[0].abs_diff(128) <= 1 && mid_a[2].abs_diff(128) <= 1,
            "{mid_a:?}"
        );
        assert!(engine.is_fading());
        assert_eq!(frame_at(&mut engine, (32, 18), 11.0, 0.5), [0, 0, 255, 255]);
        assert!(
            !engine.is_fading(),
            "the outgoing scene is dropped at the end"
        );
        assert_eq!(engine.status().scene_id.as_deref(), Some("blue"));
    }

    /// Manual visual check of a real crossfade: demo-kaleido to the lotus
    /// over one second, six frames written as PPMs to
    /// `CHROMA_FADE_DUMP_DIR`. Run with `CHROMA_FADE_DUMP_DIR=<dir> cargo
    /// test -p chromaticity-app --lib crossfade_visual_dump -- --ignored`.
    #[test]
    #[ignore = "manual visual check; writes files"]
    fn crossfade_visual_dump() {
        let Ok(out) = std::env::var("CHROMA_FADE_DUMP_DIR") else {
            eprintln!("CHROMA_FADE_DUMP_DIR unset; nothing written");
            return;
        };
        let out = PathBuf::from(out);
        std::fs::create_dir_all(&out).unwrap();
        let lib = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../resources/scenes/library");
        let mut engine = GpuPreviewEngine::new();
        engine.set_resource_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../resources"));
        engine.set_scene("kaleido".into(), &lib.join("demo-kaleido.chroma"));
        let (w, h) = (320_u32, 180_u32);
        let audio = AudioUniformSnapshot::default();
        let bpm = BpmOverrideState::default();
        engine
            .render_frame_with_bpm(w, h, 2.0, 1, &audio, [0.5; MAX_SHADER_CONTROLS], &bpm)
            .unwrap();
        engine
            .set_scene_with_fade(
                "lotus".into(),
                &lib.join("gm-dyson-prismatic-lotus.chroma"),
                1.0,
            )
            .unwrap();
        for (i, t) in [3.0_f32, 3.2, 3.4, 3.6, 3.8, 4.0].iter().enumerate() {
            let bytes = engine
                .render_frame_with_bpm(
                    w,
                    h,
                    *t,
                    2 + i as u64,
                    &audio,
                    [0.5; MAX_SHADER_CONTROLS],
                    &bpm,
                )
                .unwrap();
            let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
            ppm.extend(bytes.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]));
            std::fs::write(out.join(format!("fade-{i}.ppm")), ppm).unwrap();
        }
        assert!(!engine.is_fading(), "the fade completes at t = 4.0");
    }

    #[test]
    fn the_outgoing_scene_keeps_its_last_controls() {
        let mut engine = GpuPreviewEngine::new();
        engine.set_scene(
            "ctrl".into(),
            &colour_scene("ctrl", "chroma_Ctrl0.x, 0.0, 0.0"),
        );
        assert_eq!(frame_at(&mut engine, (16, 16), 1.0, 1.0)[0], 255);
        engine
            .set_scene_with_fade("black".into(), &colour_scene("black", "0.0, 0.0, 0.0"), 2.0)
            .unwrap();
        // The new scene's controls are 0; the outgoing scene still shows
        // its frozen 1.0 at the start of the fade.
        assert_eq!(frame_at(&mut engine, (16, 16), 2.0, 0.0)[0], 255);
    }

    #[test]
    fn a_cue_during_a_fade_finishes_it_first_and_holds_two_scenes() {
        let mut engine = GpuPreviewEngine::new();
        engine.set_scene("red".into(), &colour_scene("red2", "1.0, 0.0, 0.0"));
        frame_at(&mut engine, (16, 16), 1.0, 0.5);
        engine
            .set_scene_with_fade("green".into(), &colour_scene("green", "0.0, 1.0, 0.0"), 4.0)
            .unwrap();
        frame_at(&mut engine, (16, 16), 2.0, 0.5);
        engine
            .set_scene_with_fade("blue".into(), &colour_scene("blue2", "0.0, 0.0, 1.0"), 1.0)
            .unwrap();
        // Red is gone: the fade runs green → blue.
        assert_eq!(frame_at(&mut engine, (16, 16), 3.0, 0.5), [0, 255, 0, 255]);
        assert_eq!(frame_at(&mut engine, (16, 16), 4.0, 0.5), [0, 0, 255, 255]);
    }

    #[test]
    fn a_broken_incoming_scene_aborts_and_keeps_the_live_one() {
        let mut engine = GpuPreviewEngine::new();
        engine.set_scene("red".into(), &colour_scene("red3", "1.0, 0.0, 0.0"));
        frame_at(&mut engine, (16, 16), 1.0, 0.5);
        engine
            .set_scene_with_fade(
                "broken".into(),
                &colour_scene("broken", "not_a_function()"),
                1.0,
            )
            .unwrap();
        assert_eq!(frame_at(&mut engine, (16, 16), 2.0, 0.5), [255, 0, 0, 255]);
        assert!(!engine.is_fading());
        assert_eq!(engine.state_name(), "active");
        assert_eq!(engine.status().scene_id.as_deref(), Some("red"));
        // A missing scene is refused up front, also keeping red.
        let empty =
            std::env::temp_dir().join(format!("chromaticity-fade-{}-none", std::process::id()));
        std::fs::create_dir_all(&empty).unwrap();
        assert!(
            engine
                .set_scene_with_fade("none".into(), &empty, 1.0)
                .is_err()
        );
        assert_eq!(frame_at(&mut engine, (16, 16), 3.0, 0.5), [255, 0, 0, 255]);
    }

    #[test]
    fn a_zero_fade_is_the_old_hard_cut() {
        let mut engine = GpuPreviewEngine::new();
        engine.set_scene("red".into(), &colour_scene("red4", "1.0, 0.0, 0.0"));
        frame_at(&mut engine, (16, 16), 1.0, 0.5);
        engine
            .set_scene_with_fade("blue".into(), &colour_scene("blue4", "0.0, 0.0, 1.0"), 0.0)
            .unwrap();
        assert!(!engine.is_fading());
        assert_eq!(frame_at(&mut engine, (16, 16), 1.1, 0.5), [0, 0, 255, 255]);
    }

    fn assert_gpu_meta_matches_cpu(engine: &mut GpuPreviewEngine, w: u32, h: u32) {
        let audio = AudioUniformSnapshot::default();
        let bpm = BpmOverrideState::default();
        let meta = MetaColorConfig {
            invert: true,
            gamma: 1.7,
            hue_offset: 0.3,
            saturation: 1.5,
            hor_mirror: true,
            vert_mirror: true,
            ..MetaColorConfig::default()
        };
        let plain = engine
            .render_frame_with_meta(
                w,
                h,
                1.0,
                1,
                &audio,
                [0.5; MAX_SHADER_CONTROLS],
                &bpm,
                &MetaColorConfig::default(),
            )
            .expect("plain frame");
        let gpu = engine
            .render_frame_with_meta(
                w,
                h,
                1.0,
                1,
                &audio,
                [0.5; MAX_SHADER_CONTROLS],
                &bpm,
                &meta,
            )
            .expect("meta frame");
        let mut cpu = plain.clone();
        chromaticity_render::apply_meta_color_pass(&mut cpu, w, h, &meta);
        assert_eq!(gpu.len(), cpu.len());
        assert_ne!(gpu, plain, "meta pass must change the frame");
        for (i, (g, c)) in gpu.iter().zip(&cpu).enumerate() {
            let tol = if i % 4 == 3 { 0 } else { 1 };
            assert!(g.abs_diff(*c) <= tol, "byte {i}: gpu {g} cpu {c}");
        }
    }

    #[test]
    fn single_pass_meta_runs_on_gpu_and_matches_cpu_reference() {
        let mut engine = GpuPreviewEngine::new();
        engine.set_inline_shader("meta-single".into(), SAMPLE_SHADER.into());
        assert_gpu_meta_matches_cpu(&mut engine, 61, 35);
    }

    #[test]
    fn multipass_meta_runs_on_gpu_and_matches_cpu_reference() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "chromaticity-meta-multipass-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let header = "#version 450\nlayout(location = 0) in vec2 uv;\nlayout(location = 0) out vec4 fragColor;\n";
        std::fs::write(
            tmp_dir.join("scene.json"),
            r#"{ "TITLE": "Meta Multipass", "CREDIT": "Chromaticity", "DESCRIPTION": "t",
                 "PASSES": [ { "TARGET": "pass0" } ] }"#,
        )
        .unwrap();
        std::fs::write(
            tmp_dir.join("pass0.glsl"),
            format!(
                "{header}void main() {{ fragColor = vec4(uv.x, uv.y * uv.y, 1.0 - uv.x, 1.0); }}\n"
            ),
        )
        .unwrap();
        std::fs::write(
            tmp_dir.join("main.glsl"),
            format!(
                "{header}layout(set = 0, binding = 1) uniform texture2D pass0_tex;\n\
                 layout(set = 0, binding = 2) uniform sampler pass0_samp;\n\
                 void main() {{ fragColor = texture(sampler2D(pass0_tex, pass0_samp), uv); }}\n"
            ),
        )
        .unwrap();
        let mut engine = GpuPreviewEngine::new();
        engine.set_scene("meta-multipass".into(), &tmp_dir);
        assert_gpu_meta_matches_cpu(&mut engine, 61, 35);
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    /// Manual visual check for the GPU Meta post-pass: renders a bundled
    /// scene plain and once per Meta control, writing binary PPMs to
    /// `CHROMA_META_DUMP_DIR`. Run with
    /// `CHROMA_META_DUMP_DIR=<dir> cargo test -p chromaticity-app --lib
    /// meta_pass_visual_dump -- --ignored`.
    #[test]
    #[ignore = "manual visual check; writes files"]
    fn meta_pass_visual_dump() {
        let Ok(out) = std::env::var("CHROMA_META_DUMP_DIR") else {
            eprintln!("CHROMA_META_DUMP_DIR unset; nothing written");
            return;
        };
        let out = PathBuf::from(out);
        std::fs::create_dir_all(&out).unwrap();
        let scene_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../resources/scenes/library/gm-dyson-prismatic-lotus.chroma");
        let mut engine = GpuPreviewEngine::new();
        engine.set_resource_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../resources"));
        engine.set_scene("lotus".into(), &scene_dir);
        let (w, h) = (480u32, 270u32);
        let d = MetaColorConfig::default();
        let configs = [
            ("00-plain", d),
            ("01-invert", MetaColorConfig { invert: true, ..d }),
            (
                "02-brightness",
                MetaColorConfig {
                    brightness: 0.25,
                    ..d
                },
            ),
            ("03-gamma", MetaColorConfig { gamma: 2.2, ..d }),
            ("04-contrast", MetaColorConfig { contrast: 1.8, ..d }),
            (
                "05-hue",
                MetaColorConfig {
                    hue_offset: 0.33,
                    ..d
                },
            ),
            (
                "06-saturation",
                MetaColorConfig {
                    saturation: 0.0,
                    ..d
                },
            ),
            (
                "07-vert-mirror",
                MetaColorConfig {
                    vert_mirror: true,
                    ..d
                },
            ),
            (
                "08-hor-mirror",
                MetaColorConfig {
                    hor_mirror: true,
                    ..d
                },
            ),
            (
                "09-limit-colors",
                MetaColorConfig {
                    limit_colors: true,
                    ..d
                },
            ),
        ];
        let audio = AudioUniformSnapshot::default();
        let bpm = BpmOverrideState::default();
        for (name, meta) in configs {
            let gpu = engine
                .render_frame_with_meta(
                    w,
                    h,
                    2.5,
                    150,
                    &audio,
                    [0.5; MAX_SHADER_CONTROLS],
                    &bpm,
                    &meta,
                )
                .expect("render");
            let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
            ppm.extend(gpu.chunks_exact(4).flat_map(|px| [px[0], px[1], px[2]]));
            std::fs::write(out.join(format!("{name}.ppm")), ppm).unwrap();
        }
    }

    /// GPU cost of one scene frame at several sizes: render to texture,
    /// then wait for the device to go idle, so the time covers GPU
    /// execution (no readback, no Meta pass). Release build, scene from
    /// `CHROMA_COST_SCENE` (default: the bundled lotus). Run with
    /// `cargo test --release -p chromaticity-app --lib scene_gpu_cost --
    /// --ignored --nocapture`.
    #[test]
    #[ignore = "manual timing; prints medians"]
    fn scene_gpu_cost() {
        let scene_dir = std::env::var("CHROMA_COST_SCENE").map_or_else(
            |_| {
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../resources/scenes/library/gm-dyson-prismatic-lotus.chroma")
            },
            PathBuf::from,
        );
        let mut engine = GpuPreviewEngine::new();
        engine.set_resource_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../resources"));
        engine.set_scene("cost".into(), &scene_dir);
        let audio = AudioUniformSnapshot::default();
        let bpm = BpmOverrideState::default();
        for (w, h) in [(1920u32, 1080u32), (1280, 720), (960, 540), (640, 360)] {
            let mut samples = Vec::new();
            for i in 0..80u64 {
                let start = Instant::now();
                engine
                    .render_frame_visit(
                        w,
                        h,
                        i as f32 / 60.0,
                        i,
                        &audio,
                        [0.5; MAX_SHADER_CONTROLS],
                        &bpm,
                        |r, _| {
                            let _ = r.device().poll(chromaticity_render::wgpu::PollType::Wait);
                        },
                    )
                    .expect("render");
                if i >= 20 {
                    samples.push(start.elapsed().as_secs_f64() * 1000.0);
                }
            }
            samples.sort_by(f64::total_cmp);
            eprintln!(
                "{}: {w}x{h} median {:.2} ms, p90 {:.2} ms",
                scene_dir.display(),
                samples[samples.len() / 2],
                samples[samples.len() * 9 / 10]
            );
        }
    }

    /// Captures real-audio-driven 3x2 Metal GPU filmstrips (`1440x540` PNG) and
    /// objective visual/performance telemetry for bundled library scenes.
    ///
    /// Env vars:
    /// - `CHROMA_FILMSTRIP_WAV`: path to 48 kHz mono 16-bit PCM WAV.
    /// - `CHROMA_FILMSTRIP_OUT`: output directory for `<slug>.png` filmstrips.
    /// - `CHROMA_FILMSTRIP_SCENE`: `"all"` (default) or comma-separated slugs.
    /// - `CHROMA_FILMSTRIP_THUMBS`: if `"1"`, also writes `public/scene-thumbs/<slug>.jpg`.
    #[test]
    #[ignore = "manual audio-driven Metal filmstrip capture"]
    fn capture_scene_filmstrips() {
        let wav_path = PathBuf::from(
            std::env::var("CHROMA_FILMSTRIP_WAV")
                .expect("set CHROMA_FILMSTRIP_WAV to a 48 kHz mono s16le WAV"),
        );
        let out_dir = PathBuf::from(
            std::env::var("CHROMA_FILMSTRIP_OUT")
                .expect("set CHROMA_FILMSTRIP_OUT to an output directory"),
        );
        std::fs::create_dir_all(&out_dir).expect("create filmstrip out_dir");
        let filter = std::env::var("CHROMA_FILMSTRIP_SCENE").unwrap_or_else(|_| "all".into());
        let write_thumbs = std::env::var("CHROMA_FILMSTRIP_THUMBS").as_deref() == Ok("1");

        // Parse standard 16-bit PCM WAV data chunk (48 kHz mono).
        let wav_bytes = std::fs::read(&wav_path).expect("read WAV");
        let mut data_offset = 44usize;
        let mut pos = 12usize;
        while pos + 8 <= wav_bytes.len() {
            let chunk_id = &wav_bytes[pos..pos + 4];
            let chunk_len = u32::from_le_bytes([
                wav_bytes[pos + 4],
                wav_bytes[pos + 5],
                wav_bytes[pos + 6],
                wav_bytes[pos + 7],
            ]) as usize;
            if chunk_id == b"data" {
                data_offset = pos + 8;
                break;
            }
            pos = pos.saturating_add(8 + chunk_len + (chunk_len % 2));
        }
        let pcm: Vec<f32> = wav_bytes[data_offset..]
            .chunks_exact(2)
            .map(|c| f32::from(i16::from_le_bytes([c[0], c[1]])) / 32768.0)
            .collect();

        // Precompute 60 FPS real AudioMeterEngine frames across the track.
        let samples_per_frame = 800usize; // 48000 / 60
        let total_frames = (pcm.len() / samples_per_frame).min(1080);
        let mut meter = chromaticity_audio::AudioMeterEngine::new();
        let mut audio_timeline: Vec<(AudioUniformSnapshot, [f32; 64], [f32; 64])> =
            Vec::with_capacity(total_frames);
        for f in 0..total_frames {
            let slice = &pcm[f * samples_per_frame..(f + 1) * samples_per_frame];
            let frame = chromaticity_audio::frame::AudioFrame::new(48_000, 1, slice.to_vec());
            let ext = meter.process_frame(&frame);
            audio_timeline.push((ext.uniform_snapshot, ext.spectrum_64, ext.waveform_64));
        }

        let lib_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../resources/scenes/library");
        let thumbs_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../public/scene-thumbs");
        let mut scenes: Vec<PathBuf> = std::fs::read_dir(&lib_dir)
            .expect("read library dir")
            .filter_map(|e| e.ok().map(|d| d.path()))
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("chroma"))
            .collect();
        scenes.sort();

        let wanted: Vec<String> = filter
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let tile_w = 480u32;
        let tile_h = 270u32;
        let capture_frames: [usize; 6] = [90, 270, 450, 630, 810, 990];
        let bpm_override = BpmOverrideState::default();
        let resource_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../resources");

        for scene_dir in scenes {
            let slug = scene_dir
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("unknown")
                .to_string();
            if filter != "all" && !wanted.iter().any(|w| w == &slug) {
                continue;
            }

            // Read authored control defaults and preset count from scene.json.
            let mut controls = [0.5_f32; MAX_SHADER_CONTROLS];
            let mut preset_count = 0usize;
            if let Ok(json_str) = std::fs::read_to_string(scene_dir.join("scene.json")) {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&json_str) {
                    if let Some(arr) = val
                        .get("PRESETS")
                        .or_else(|| val.get("presets"))
                        .and_then(|v| v.as_array())
                    {
                        preset_count = arr.len();
                    }
                    if let Some(ctls) = val
                        .get("CONTROLS")
                        .or_else(|| val.get("controls"))
                        .and_then(|v| v.as_array())
                    {
                        for (idx, c) in ctls.iter().take(MAX_SHADER_CONTROLS).enumerate() {
                            let min = c.get("MIN").and_then(|v| v.as_f64()).unwrap_or(0.0);
                            let max = c.get("MAX").and_then(|v| v.as_f64()).unwrap_or(1.0);
                            if let Some(d) = c.get("DEFAULT") {
                                if let Some(n) = d.as_f64() {
                                    let norm = if max > min {
                                        ((n - min) / (max - min)).clamp(0.0, 1.0)
                                    } else {
                                        n.clamp(0.0, 1.0)
                                    };
                                    controls[idx] = norm as f32;
                                } else if let Some(b) = d.as_bool() {
                                    controls[idx] = if b { 1.0 } else { 0.0 };
                                }
                            }
                        }
                    }
                }
            }

            let mut engine = GpuPreviewEngine::new();
            engine.set_resource_dir(resource_dir.clone());
            engine.set_scene(slug.clone(), &scene_dir);

            let mut script_host = crate::script_host::ScriptHost::new();
            script_host.set_scene(slug.clone(), &scene_dir);

            let mut sheet = image::RgbaImage::new(tile_w * 3, tile_h * 2);
            let mut tiles_rgba: Vec<Vec<u8>> = Vec::with_capacity(6);
            let mut gpu_times_ms: Vec<f64> = Vec::new();
            let mut frame_idx_out = 0u64;

            for (slot_i, &target_f) in capture_frames.iter().enumerate() {
                let start_f = target_f.saturating_sub(14);
                let end_f = target_f.min(audio_timeline.len().saturating_sub(1));
                let mut last_rgba = Vec::new();
                for (f, (snap, spec64, wave64)) in audio_timeline
                    .iter()
                    .enumerate()
                    .take(end_f + 1)
                    .skip(start_f)
                {
                    engine.set_spectrum_64(*spec64);
                    engine.set_waveform_64(wave64);
                    let elapsed = f as f32 / 60.0;
                    let emitted = script_host.tick_at(elapsed, frame_idx_out, snap);
                    let table = pack_script_uniforms(&emitted);
                    engine.set_script_uniforms(table);
                    let t0 = Instant::now();
                    if f == end_f {
                        last_rgba = engine
                            .render_frame(tile_w, tile_h, elapsed, frame_idx_out, snap, controls)
                            .unwrap_or_else(|e| panic!("render failed for {slug}: {e}"));
                    } else {
                        let _ = engine.render_frame_visit(
                            tile_w,
                            tile_h,
                            elapsed,
                            frame_idx_out,
                            snap,
                            controls,
                            &bpm_override,
                            |r, _| {
                                let _ = r.device().poll(chromaticity_render::wgpu::PollType::Wait);
                            },
                        );
                        gpu_times_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
                    }
                    frame_idx_out += 1;
                }

                let col = (slot_i % 3) as u32;
                let row = (slot_i / 3) as u32;
                for y in 0..tile_h {
                    for x in 0..tile_w {
                        let o = ((y * tile_w + x) * 4) as usize;
                        sheet.put_pixel(
                            col * tile_w + x,
                            row * tile_h + y,
                            image::Rgba([last_rgba[o], last_rgba[o + 1], last_rgba[o + 2], 255]),
                        );
                    }
                }
                tiles_rgba.push(last_rgba);
            }

            sheet
                .save(out_dir.join(format!("{slug}.png")))
                .expect("save filmstrip png");

            if write_thumbs {
                if let Some(hero) = tiles_rgba.get(2) {
                    let mut thumb = image::RgbImage::new(tile_w, tile_h);
                    for y in 0..tile_h {
                        for x in 0..tile_w {
                            let o = ((y * tile_w + x) * 4) as usize;
                            thumb.put_pixel(x, y, image::Rgb([hero[o], hero[o + 1], hero[o + 2]]));
                        }
                    }
                    let _ = std::fs::create_dir_all(&thumbs_dir);
                    let _ = thumb.save(thumbs_dir.join(format!("{slug}.jpg")));
                }
            }

            // Compute objective metrics across all 6 tiles.
            let mut lumas: Vec<f32> = Vec::new();
            let mut sat_sum = 0.0_f64;
            let mut dark_px = 0usize;
            let mut clip_px = 0usize;
            for tile in &tiles_rgba {
                for px in tile.chunks_exact(4) {
                    let r = f32::from(px[0]) / 255.0;
                    let g = f32::from(px[1]) / 255.0;
                    let b = f32::from(px[2]) / 255.0;
                    let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                    let max_c = r.max(g).max(b);
                    let min_c = r.min(g).min(b);
                    let sat = if max_c > 0.001 {
                        (max_c - min_c) / max_c
                    } else {
                        0.0
                    };
                    lumas.push(luma);
                    sat_sum += f64::from(sat);
                    if luma < 0.04 {
                        dark_px += 1;
                    }
                    if max_c > 0.98 {
                        clip_px += 1;
                    }
                }
            }
            lumas.sort_by(f32::total_cmp);
            let total_px = lumas.len().max(1);
            let mean_luma = lumas.iter().copied().sum::<f32>() / total_px as f32;
            let p95_luma = lumas[(total_px * 95) / 100];
            let mean_sat = sat_sum / total_px as f64;
            let dark_pct = (dark_px as f64 / total_px as f64) * 100.0;
            let clip_pct = (clip_px as f64 / total_px as f64) * 100.0;

            let mut motion_sum = 0.0_f64;
            let mut motion_pairs = 0usize;
            for pair in tiles_rgba.windows(2) {
                let diff: f64 = pair[0]
                    .chunks_exact(4)
                    .zip(pair[1].chunks_exact(4))
                    .map(|(a, b)| {
                        (f64::from(a[0]) - f64::from(b[0])).abs()
                            + (f64::from(a[1]) - f64::from(b[1])).abs()
                            + (f64::from(a[2]) - f64::from(b[2])).abs()
                    })
                    .sum::<f64>()
                    / (f64::from(tile_w * tile_h) * 3.0 * 255.0);
                motion_sum += diff;
                motion_pairs += 1;
            }
            let mean_motion = motion_sum / motion_pairs.max(1) as f64;
            gpu_times_ms.sort_by(f64::total_cmp);
            let med_ms = gpu_times_ms
                .get(gpu_times_ms.len() / 2)
                .copied()
                .unwrap_or(0.0);

            eprintln!(
                "FILMSTRIP {slug:<30} | gpu={med_ms:5.2}ms | luma={mean_luma:.2} p95={p95_luma:.2} | dark={dark_pct:4.1}% clip={clip_pct:4.1}% | sat={mean_sat:.2} | motion={mean_motion:.3} | presets={preset_count}"
            );
        }
    }

    #[test]
    fn multipass_include_error_transitions_engine_to_error_state() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "chromaticity-multipass-inc-err-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let scene_json = r#"{
            "TITLE": "Multipass Include Error",
            "CREDIT": "Chromaticity",
            "DESCRIPTION": "Missing include in pass0",
            "PASSES": [
                { "TARGET": "pass0" }
            ]
        }"#;
        let pass0_glsl =
            "#version 450\n#include \"lygia/nonexistent_file_xyz.glsl\"\nvoid main() {}\n";
        let main_glsl = SAMPLE_SHADER;
        std::fs::write(tmp_dir.join("scene.json"), scene_json).unwrap();
        std::fs::write(tmp_dir.join("pass0.glsl"), pass0_glsl).unwrap();
        std::fs::write(tmp_dir.join("main.glsl"), main_glsl).unwrap();

        let mut engine = GpuPreviewEngine::new();
        engine.set_scene("multipass-inc-err".into(), &tmp_dir);
        let err = engine.render_frame(
            32,
            32,
            0.0,
            1,
            &AudioUniformSnapshot::default(),
            [0.5; MAX_SHADER_CONTROLS],
        );
        assert!(err.is_err());
        assert_eq!(engine.state_name(), "error");
        assert!(engine.status().error.is_some());
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn multipass_feedback_self_accumulates_and_caches_preprocessed_sources() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "chromaticity-multipass-feedback-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let scene_json = r#"{
            "TITLE": "Multipass Feedback Test",
            "CREDIT": "Chromaticity",
            "DESCRIPTION": "Ping-pong feedback accumulation test",
            "PASSES": [
                { "TARGET": "trail", "PERSISTENT": true }
            ]
        }"#;
        // Pass 0 adds 0.25 to its previous-frame self-feedback texture on each iteration.
        // With frame_count >= 2, iteration 0 writes 0.25 and iteration 1 reads 0.25 -> writes 0.50.
        let trail_glsl = r#"#version 450
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 fragColor;
layout(set = 0, binding = 0, std140) uniform Uniforms {
    vec4 chroma_Time;
    vec4 chroma_Resolution;
    vec4 chroma_BPM;
    vec4 chroma_AudioRMS;
    vec4 chroma_AudioPeak;
    float chroma_AudioFFT[8];
    vec4 chroma_Ctrl0;
    vec4 chroma_Ctrl1;
    vec4 chroma_Ctrl2;
    vec4 chroma_Ctrl3;
};
layout(set = 0, binding = 1) uniform texture2D prev_tex;
layout(set = 0, binding = 2) uniform sampler prev_samp;
void main() {
    vec4 prev = texture(sampler2D(prev_tex, prev_samp), uv);
    fragColor = vec4(clamp(prev.rgb + vec3(0.25), 0.0, 1.0), 1.0);
}
"#;
        let main_glsl = r#"#version 450
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 fragColor;
layout(set = 0, binding = 0, std140) uniform Uniforms {
    vec4 chroma_Time;
    vec4 chroma_Resolution;
    vec4 chroma_BPM;
    vec4 chroma_AudioRMS;
    vec4 chroma_AudioPeak;
    float chroma_AudioFFT[8];
    vec4 chroma_Ctrl0;
    vec4 chroma_Ctrl1;
    vec4 chroma_Ctrl2;
    vec4 chroma_Ctrl3;
};
layout(set = 0, binding = 1) uniform texture2D trail_tex;
layout(set = 0, binding = 2) uniform sampler trail_samp;
void main() {
    fragColor = vec4(texture(sampler2D(trail_tex, trail_samp), uv).rgb, 1.0);
}
"#;
        std::fs::write(tmp_dir.join("scene.json"), scene_json).unwrap();
        std::fs::write(tmp_dir.join("trail.glsl"), trail_glsl).unwrap();
        std::fs::write(tmp_dir.join("main.glsl"), main_glsl).unwrap();

        let mut engine = GpuPreviewEngine::new();
        engine.set_scene("multipass-feedback".into(), &tmp_dir);
        let bytes1 = engine
            .render_frame(
                32,
                32,
                0.0,
                1,
                &AudioUniformSnapshot::default(),
                [0.5; MAX_SHADER_CONTROLS],
            )
            .expect("feedback multipass frame 1 must render");
        assert!(engine.current.cached_multipass_sources.is_some());
        assert_eq!(engine.current.multipass_frame_index, 1);
        // Frame 1 runs 2 ping-pong iterations => 0.50 (~128), strictly above single-pass 0.25 (~64).
        assert!(
            bytes1[0] >= 115,
            "expected feedback accumulation >= 115 (2 passes), got {}",
            bytes1[0]
        );

        let bytes2 = engine
            .render_frame(
                32,
                32,
                0.016,
                2,
                &AudioUniformSnapshot::default(),
                [0.5; MAX_SHADER_CONTROLS],
            )
            .expect("feedback multipass frame 2 must reuse cached sources");
        assert_eq!(engine.current.multipass_frame_index, 2);
        assert!(bytes2[0] >= 115);
        // Persistent history: call 1 recorded 2 frames (0.50), call 2 one
        // more (0.75). The pre-cache path re-simulated from black every
        // call and could never exceed 4 iterations.
        assert!(
            (191..=193).contains(&bytes2[0]),
            "call 2 must continue feedback history to ~0.75 (192), got {}",
            bytes2[0]
        );

        // A consumer at another size gets its own pipeline (cold start,
        // 2 warm frames => 0.50) without disturbing the 32x32 history.
        let other = engine
            .render_frame(
                48,
                24,
                0.032,
                3,
                &AudioUniformSnapshot::default(),
                [0.5; MAX_SHADER_CONTROLS],
            )
            .expect("second-size multipass frame must render");
        assert!(
            (127..=129).contains(&other[0]),
            "fresh 48x24 pipeline must cold-start at ~0.50 (128), got {}",
            other[0]
        );
        assert_eq!(engine.current.cached_multipass.len(), 2);
        let bytes3 = engine
            .render_frame(
                32,
                32,
                0.048,
                4,
                &AudioUniformSnapshot::default(),
                [0.5; MAX_SHADER_CONTROLS],
            )
            .expect("feedback multipass frame 3 must render");
        assert_eq!(
            bytes3[0], 255,
            "32x32 history must survive the interleaved size and reach 1.0"
        );

        // Re-arming the scene drops every persistent pipeline (cold start).
        engine.set_scene("multipass-feedback".into(), &tmp_dir);
        assert!(engine.current.cached_multipass.is_empty());
        let restarted = engine
            .render_frame(
                32,
                32,
                0.064,
                5,
                &AudioUniformSnapshot::default(),
                [0.5; MAX_SHADER_CONTROLS],
            )
            .expect("re-armed scene must render");
        assert_eq!(
            restarted[0], bytes1[0],
            "set_scene must restore the cold start"
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    /// 2x2 quadrants: TL red, TR green, BL blue, BR white.
    const MEDIA_QUAD: [u8; 16] = [
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
    ];

    fn media_frame() -> SceneMediaFrame {
        SceneMediaFrame {
            width: 2,
            height: 2,
            kind: MediaKind::Webcam,
            rgba: MEDIA_QUAD.to_vec(),
        }
    }

    fn native_media_shader(body: &str) -> String {
        format!(
            "#version 450
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 fragColor;
layout(set = 0, binding = 0, std140) uniform ChromaUniforms {{
    vec4 chroma_Time; vec4 chroma_Resolution; vec4 chroma_BPM; vec4 chroma_AudioRMS;
    vec4 chroma_AudioPeak; float chroma_AudioFFT[8];
    vec4 chroma_Ctrl0; vec4 chroma_Ctrl1; vec4 chroma_Ctrl2; vec4 chroma_Ctrl3;
}};
void main() {{ {body} }}
"
        )
    }

    #[test]
    fn native_chroma_media_helpers_sample_the_synced_frame() {
        for body in [
            "fragColor = _textureMedia(uv);",
            "fragColor = texture(chroma_Media, uv);",
            "fragColor = _loadMedia();",
        ] {
            let mut engine = GpuPreviewEngine::new();
            engine.set_inline_shader("media".into(), native_media_shader(body));
            engine.sync_media(1, Some(&media_frame())).expect("sync");
            let bytes = engine
                .render_frame(
                    2,
                    2,
                    0.0,
                    1,
                    &AudioUniformSnapshot::default(),
                    [0.5; MAX_SHADER_CONTROLS],
                )
                .expect("native media shader renders");
            // MIN_PREVIEW_DIM clamps 2x2 up to 16x16: sample the quadrant
            // centres instead of exact texels.
            let px = |x: usize, y: usize| &bytes[(y * 16 + x) * 4..(y * 16 + x) * 4 + 4];
            assert_eq!(px(2, 2), &[255, 0, 0, 255], "{body}: top-left red");
            assert_eq!(px(13, 2), &[0, 255, 0, 255], "{body}: top-right green");
            assert_eq!(px(2, 13), &[0, 0, 255, 255], "{body}: bottom-left blue");
            assert_eq!(
                px(13, 13),
                &[255, 255, 255, 255],
                "{body}: bottom-right white"
            );
        }
    }

    #[test]
    fn native_media_activity_and_type_follow_sync_and_clear() {
        let mut engine = GpuPreviewEngine::new();
        engine.set_inline_shader(
            "media-info".into(),
            native_media_shader(
                "fragColor = vec4(_isMediaActive() ? 1.0 : 0.0, chroma_MediaType / 4.0, 0.0, 1.0);",
            ),
        );
        let render = |engine: &mut GpuPreviewEngine| {
            engine
                .render_frame(
                    16,
                    16,
                    0.0,
                    1,
                    &AudioUniformSnapshot::default(),
                    [0.5; MAX_SHADER_CONTROLS],
                )
                .expect("renders")
        };
        assert_eq!(
            &render(&mut engine)[0..2],
            &[0, 0],
            "no media before any sync"
        );
        engine.sync_media(1, Some(&media_frame())).expect("sync");
        assert_eq!(
            &render(&mut engine)[0..2],
            &[255, 191],
            "active webcam (type 3)"
        );
        engine.sync_media(2, None).expect("clear");
        assert_eq!(&render(&mut engine)[0..2], &[0, 0], "cleared");
        // Same seq again is a no-op (no re-upload, no error).
        engine.sync_media(2, None).expect("idempotent");
    }

    #[test]
    fn shader_defining_its_own_media_helpers_gets_no_media_prelude() {
        let own = native_media_shader("fragColor = _loadMedia() + vec4(0.0, 0.0, 0.0, 1.0);")
            .replace(
                "void main()",
                "vec4 _loadMedia() { return vec4(0.25, 0.5, 0.75, 0.0); }\nvoid main()",
            );
        assert_eq!(
            inject_media_prelude_if_needed(&own),
            own,
            "no prelude injected"
        );
        let mut engine = GpuPreviewEngine::new();
        engine.set_inline_shader("own-helper".into(), own);
        engine.sync_media(1, Some(&media_frame())).expect("sync");
        let bytes = engine
            .render_frame(
                16,
                16,
                0.0,
                1,
                &AudioUniformSnapshot::default(),
                [0.5; MAX_SHADER_CONTROLS],
            )
            .expect("shader with its own _loadMedia still compiles");
        assert_eq!(&bytes[0..4], &[64, 128, 191, 255]);
        // Calls alone are not definitions.
        assert!(!defines_glsl_function("x = _loadMedia();", "_loadMedia"));
        assert!(defines_glsl_function(
            "bool  _isMediaActive() {}",
            "_isMediaActive"
        ));
        assert!(!defines_glsl_function(
            "vec4 my_loadMedia() {}",
            "_loadMedia"
        ));
    }

    #[test]
    fn chroma_spectrum_64_band_texture_reports_size_64_and_separates_bins() {
        let shader = r#"
#version 450
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 fragColor;

layout(set = 0, binding = 0) uniform Uniforms {
    vec4 chroma_Time;
    vec4 chroma_Resolution;
    vec4 chroma_BPM;
    vec4 chroma_AudioRMS;
    vec4 chroma_AudioPeak;
    float chroma_AudioFFT[8];
    vec4 chroma_Ctrl0;
    vec4 chroma_Ctrl1;
    vec4 chroma_Ctrl2;
    vec4 chroma_Ctrl3;
    vec4 chroma_Ctrl4;
    vec4 chroma_Ctrl5;
    vec4 chroma_Ctrl6;
    vec4 chroma_Ctrl7;
};

void main() {
    ivec2 sz = textureSize(chroma_Spectrum, 0);
    float size_ok = (sz.x == 64 && sz.y == 1) ? 1.0 : 0.0;
    float bin48 = texture(chroma_Spectrum, vec2((48.0 + 0.5) / 64.0, 0.5)).r;
    float bin4 = texture(chroma_Spectrum, vec2((4.0 + 0.5) / 64.0, 0.5)).r;
    fragColor = vec4(size_ok, bin48, bin4, 1.0) + 0.0 * chroma_Time;
}
"#;
        let mut engine = GpuPreviewEngine::new();
        engine.set_inline_shader("spectrum-64-test".into(), shader.to_string());
        let mut bins = [0.0_f32; 64];
        bins[48] = 1.0;
        bins[4] = 0.0;
        engine.set_spectrum_64(bins);

        let bytes = engine
            .render_frame(
                16,
                16,
                0.5,
                1,
                &AudioUniformSnapshot::default(),
                [0.5; MAX_SHADER_CONTROLS],
            )
            .expect("64-band chroma_Spectrum shader must compile and render on Metal");
        assert_eq!(bytes.len(), 16 * 16 * 4);
        assert_eq!(
            bytes[0], 255,
            "textureSize(chroma_Spectrum, 0) must equal ivec2(64, 1)"
        );
        assert!(
            bytes[1] >= 250,
            "bin 48 must sample bright (~255), got {}",
            bytes[1]
        );
        assert!(
            bytes[2] <= 5,
            "bin 4 must sample dark (~0), got {}",
            bytes[2]
        );
    }

    #[test]
    fn custom_script_set_uniform_drives_shader_brightness_on_gpu() {
        let mut host = crate::script_host::ScriptHost::new();
        host.set_inline_script(
            "custom-uniform-gpu".into(),
            r#"
            function update(dt) {
                setUniform('ctrl_0', 0.25);
                setUniform('custom_glow', 0.8);
            }
            "#
            .into(),
        );
        assert_eq!(
            host.state_name(),
            "active",
            "script host status: {:?}",
            host.status()
        );
        let audio = AudioUniformSnapshot::default();
        let _ = host.tick(0.016, 0.016, 1, &audio);
        let table = pack_script_uniforms(host.last_emitted());
        assert_eq!(table.names, vec!["custom_glow".to_string()]);
        assert!((table.values[0] - 0.8).abs() < 1e-4);

        let shader = r#"
#version 450
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 fragColor;

layout(set = 0, binding = 0) uniform Uniforms {
    vec4 chroma_Time;
    vec4 chroma_Resolution;
    vec4 chroma_BPM;
    vec4 chroma_AudioRMS;
    vec4 chroma_AudioPeak;
    float chroma_AudioFFT[8];
    vec4 chroma_Ctrl0;
    vec4 chroma_Ctrl1;
    vec4 chroma_Ctrl2;
    vec4 chroma_Ctrl3;
};

uniform float custom_glow;

void main() {
    fragColor = vec4(custom_glow, custom_glow * 0.5, 0.0, 1.0) + 0.0 * chroma_Time;
}
"#;
        let mut engine = GpuPreviewEngine::new();
        engine.set_inline_shader("custom-uniform-gpu".into(), shader.to_string());
        engine.set_script_uniforms(table);

        let bytes = engine
            .render_frame(16, 16, 0.016, 1, &audio, [0.5; MAX_SHADER_CONTROLS])
            .expect("custom script uniform shader must compile and render on Metal");
        assert_eq!(bytes.len(), 16 * 16 * 4);
        assert!(
            (200..=208).contains(&bytes[0]),
            "custom_glow=0.8 must render ~204 red channel (not 0), got {}",
            bytes[0]
        );
        assert!(
            (98..=106).contains(&bytes[1]),
            "custom_glow*0.5=0.4 must render ~102 green channel, got {}",
            bytes[1]
        );
    }

    #[test]
    fn gpu_preview_engine_prefers_live_spectrum_64_over_fft8_upsampling_and_falls_back_on_clear() {
        let shader = r#"
#version 450
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 fragColor;

layout(set = 0, binding = 0) uniform Uniforms {
    vec4 chroma_Time;
    vec4 chroma_Resolution;
    vec4 chroma_BPM;
    vec4 chroma_AudioRMS;
    vec4 chroma_AudioPeak;
    float chroma_AudioFFT[8];
    vec4 chroma_Ctrl0;
    vec4 chroma_Ctrl1;
    vec4 chroma_Ctrl2;
    vec4 chroma_Ctrl3;
};

void main() {
    float bin48 = texture(chroma_Spectrum, vec2((48.0 + 0.5) / 64.0, 0.5)).r;
    float bin4 = texture(chroma_Spectrum, vec2((4.0 + 0.5) / 64.0, 0.5)).r;
    fragColor = vec4(bin48, bin4, 0.0, 1.0) + 0.0 * chroma_Time;
}
"#;
        let mut engine = GpuPreviewEngine::new();
        engine.set_inline_shader("spectrum-64-override-test".into(), shader.to_string());

        // Non-zero 8-band FFT whose upsampled fallback would light up bin 4 (~1.0)
        // and leave bin 48 dark (0.0).
        let audio = AudioUniformSnapshot {
            fft_bands: [1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            ..AudioUniformSnapshot::default()
        };

        // Live 64-band spectrum has the opposite signature: bin 48 = 1.0, bin 4 = 0.0.
        let mut live_bins = [0.0_f32; 64];
        live_bins[48] = 1.0;
        live_bins[4] = 0.0;
        engine.set_spectrum_64(live_bins);

        let with_live = engine
            .render_frame(16, 16, 0.5, 1, &audio, [0.5; MAX_SHADER_CONTROLS])
            .expect("live 64-band override must render on Metal");
        assert!(
            with_live[0] >= 250,
            "live spectrum_64 bin 48 must win over fft_bands upsampling (expected ~255, got {})",
            with_live[0]
        );
        assert!(
            with_live[1] <= 5,
            "live spectrum_64 bin 4 must stay dark despite fft_bands[0]=1.0 (expected ~0, got {})",
            with_live[1]
        );

        // Clearing the live override restores fallback to expand_fft8_to_spectrum64(&audio.fft_bands).
        engine.clear_spectrum_64();
        let with_fallback = engine
            .render_frame(16, 16, 0.6, 2, &audio, [0.5; MAX_SHADER_CONTROLS])
            .expect("fft_bands fallback must render on Metal");
        assert!(
            with_fallback[0] <= 5,
            "fallback bin 48 must be dark when fft_bands[6]=0 (got {})",
            with_fallback[0]
        );
        assert!(
            with_fallback[1] >= 250,
            "fallback bin 4 must be bright when fft_bands[0..2]=1.0 (got {})",
            with_fallback[1]
        );
    }

    #[test]
    fn render_slot_visit_uploads_live_spectrum_64_and_script_uniforms() {
        let Ok(renderer) = MultipassRenderer::new() else {
            return;
        };
        let shader = r#"
#version 450
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 fragColor;

layout(set = 0, binding = 0) uniform Uniforms {
    vec4 chroma_Time;
    vec4 chroma_Resolution;
    vec4 chroma_BPM;
    vec4 chroma_AudioRMS;
    vec4 chroma_AudioPeak;
    float chroma_AudioFFT[8];
    vec4 chroma_Ctrl0;
    vec4 chroma_Ctrl1;
    vec4 chroma_Ctrl2;
    vec4 chroma_Ctrl3;
};

uniform float layer_boost;

void main() {
    float bin52 = texture(chroma_Spectrum, vec2((52.0 + 0.5) / 64.0, 0.5)).r;
    fragColor = vec4(layer_boost, bin52, 0.0, 1.0) + 0.0 * chroma_Time;
}
"#;
        let mut slot = SceneSlot::with_state(GpuRenderState::Active {
            scene_id: "slot-visit-script-spectrum".into(),
            shader_path: PathBuf::from("<inline>"),
            fragment_source: shader.to_string(),
            extra_passes: Vec::new(),
            frames_rendered: 0,
            last_frame_ms: 0.0,
        });
        let mut emitted = HashMap::new();
        emitted.insert("layer_boost".to_string(), 0.75);
        let script_uniforms = pack_script_uniforms(&emitted);

        let mut live_bins = [0.0_f32; 64];
        live_bins[52] = 0.5;

        let audio = AudioUniformSnapshot::default();
        let bpm = BpmOverrideState::default();
        let envelopes = SynAudioEnvelopes::default();

        let rgba = render_slot_visit(
            &mut slot,
            &renderer,
            None,
            (16, 16),
            0.25,
            1,
            &audio,
            Some(live_bins),
            None,
            [0.5; MAX_SHADER_CONTROLS],
            &script_uniforms,
            &bpm,
            None,
            &envelopes,
            |tex| read_texture_rgba8(&renderer, tex),
        )
        .expect("render_slot_visit must render with script uniforms and live spectrum_64")
        .expect("readback must succeed");

        assert!(
            (187..=195).contains(&rgba[0]),
            "layer_boost=0.75 must render ~191 red channel, got {}",
            rgba[0]
        );
        assert!(
            (123..=132).contains(&rgba[1]),
            "live spectrum_64 bin 52=0.5 must render ~128 green channel, got {}",
            rgba[1]
        );
    }

    #[test]
    fn chroma_spectrum_g_channel_packs_live_waveform_64_and_resets_to_mid_on_clear() {
        let shader = r#"
#version 450
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 fragColor;

layout(set = 0, binding = 0) uniform Uniforms {
    vec4 chroma_Time;
    vec4 chroma_Resolution;
    vec4 chroma_BPM;
    vec4 chroma_AudioRMS;
    vec4 chroma_AudioPeak;
    float chroma_AudioFFT[8];
    vec4 chroma_Ctrl0;
    vec4 chroma_Ctrl1;
    vec4 chroma_Ctrl2;
    vec4 chroma_Ctrl3;
};

void main() {
    float g0 = texture(chroma_Spectrum, vec2((0.0 + 0.5) / 64.0, 0.5)).g;
    float g1 = texture(chroma_Spectrum, vec2((1.0 + 0.5) / 64.0, 0.5)).g;
    float g2 = texture(chroma_Spectrum, vec2((2.0 + 0.5) / 64.0, 0.5)).g;
    fragColor = vec4(g0, g1, g2, 1.0) + 0.0 * chroma_Time;
}
"#;
        let mut engine = GpuPreviewEngine::new();
        engine.set_inline_shader("waveform-g-channel-test".into(), shader.to_string());

        let mut wave = [0.0_f32; 64];
        wave[0] = 0.0; // silence -> ~128
        wave[1] = 1.0; // +1.0 -> ~255
        wave[2] = -1.0; // -1.0 -> ~0
        engine.set_waveform_64(&wave);

        let bytes = engine
            .render_frame(
                16,
                16,
                0.5,
                1,
                &AudioUniformSnapshot::default(),
                [0.5; MAX_SHADER_CONTROLS],
            )
            .expect("waveform G-channel shader must render on Metal");
        assert!(
            (124..=132).contains(&bytes[0]),
            "waveform 0.0 must sample ~128, got {}",
            bytes[0]
        );
        assert!(
            bytes[1] >= 250,
            "waveform +1.0 must sample ~255, got {}",
            bytes[1]
        );
        assert!(
            bytes[2] <= 5,
            "waveform -1.0 must sample ~0, got {}",
            bytes[2]
        );

        engine.clear_waveform_64();
        let cleared = engine
            .render_frame(
                16,
                16,
                0.6,
                2,
                &AudioUniformSnapshot::default(),
                [0.5; MAX_SHADER_CONTROLS],
            )
            .expect("cleared waveform shader must render on Metal");
        assert!(
            (124..=132).contains(&cleared[1]),
            "cleared waveform must return to silence (~128), got {}",
            cleared[1]
        );
    }
}
