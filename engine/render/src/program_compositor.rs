// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! GPU compositor for the Mix program (milestone 4c-1).
//!
//! Mix composites its program in the webview with Canvas2D
//! (`src/lib/utils/programCanvas.ts`), which macOS stops when the window is
//! hidden. [`ProgramCompositor`] does the same compositing on the GPU so a
//! native program thread can run it on its own clock (4c-2).
//!
//! The reference behaviour is Mix's own drawing, captured in WebKit as
//! golden frames (`scripts/golden/program-compositor/`): geometry, keying
//! and blending follow the Canvas2D path; the colour grade follows the CSS
//! filter the Mix stage applies, because WKWebView's Canvas2D has no
//! `filter` and Mix's program frames never carried the grade.
//!
//! Per layer, one full-screen pass reads the accumulated program and the
//! layer's source and writes the other of two `Rgba8Unorm` targets
//! (8-bit after every layer, as a canvas stores it):
//!
//! - **Geometry** as Canvas2D `translate(c) scale(s) rotate(θ)` with the
//!   source stretched over the whole frame; mirror is a negative scale.
//!   Edges are anti-aliased by coverage; the crop is a clip rectangle in
//!   program space.
//! - **Sampling** with `textureLoad` (scene outputs may be float formats
//!   that cannot be filtered): bilinear, clamp-to-edge, on premultiplied
//!   texels, keyed per source texel first (as Mix keys the source before
//!   drawing it). Minified layers are box-filtered over the pixel
//!   footprint (WebKit area-averages when it shrinks an image).
//! - **Colour grade** with the CSS Filter Effects matrices in sRGB-encoded
//!   values, reproducing WebKit's fixed-point filter path (measured from
//!   the stage goldens, all 13 cases within 1 level): matrix coefficients
//!   floored to 1/256, brightness and contrast factors rounded to 1/256,
//!   and the colour clamped and truncated to 8 bits after every step.
//! - **Blending** with the W3C compositing formulas over an opaque
//!   destination, in sRGB-encoded values.

use std::borrow::Cow;

use crate::multipass::MultipassRenderer;
use crate::single_pass::RenderError;

/// Most layers one program can composite (matches the shell's Mix limit).
pub const MAX_PROGRAM_LAYERS: usize = 16;

/// The program background Mix fills before drawing layers (`06070d`).
pub const PROGRAM_BACKGROUND_RGB: [u8; 3] = [6, 7, 13];

/// Most box-filter taps per axis for a minified layer.
const MAX_TAPS: u32 = 16;

/// Uniform block stride (wgpu's minimum dynamic-offset alignment).
const UNIFORM_STRIDE: u64 = 256;

/// Studio Mode A/B transition shader mode for [`ProgramCompositor::composite_transition`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TransitionMode {
    /// Linear alpha crossfade between outgoing A and incoming B.
    #[default]
    Dissolve,
    /// Incoming B reveals left-to-right across `uv.x < progress` with a 2% soft edge.
    WipeLeft,
    /// Incoming B reveals right-to-left across `uv.x > 1.0 - progress` with a 2% soft edge.
    WipeRight,
    /// Incoming B reveals bottom-to-top across `uv.y > 1.0 - progress` with a 2% soft edge.
    WipeUp,
    /// Incoming B reveals top-to-bottom across `uv.y < progress` with a 2% soft edge.
    WipeDown,
    /// Incoming B slides in from the right, pushing outgoing A left.
    SlideLeft,
    /// Incoming B slides in from the left, pushing outgoing A right.
    SlideRight,
}

impl TransitionMode {
    /// Numeric WGSL shader discriminant for [`DISSOLVE_WGSL`].
    #[must_use]
    pub const fn code(self) -> u32 {
        match self {
            Self::Dissolve => 0,
            Self::WipeLeft => 1,
            Self::WipeRight => 2,
            Self::WipeUp => 3,
            Self::WipeDown => 4,
            Self::SlideLeft => 5,
            Self::SlideRight => 6,
        }
    }

    /// Parse a case-insensitive kebab-case, snake_case, or compact transition mode name.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        let normalized = name.trim().to_ascii_lowercase();
        Some(match normalized.as_str() {
            "dissolve" | "crossfade" | "fade" => Self::Dissolve,
            "wipe-left" | "wipe_left" | "wipeleft" => Self::WipeLeft,
            "wipe-right" | "wipe_right" | "wiperight" => Self::WipeRight,
            "wipe-up" | "wipe_up" | "wipeup" => Self::WipeUp,
            "wipe-down" | "wipe_down" | "wipedown" => Self::WipeDown,
            "slide-left" | "slide_left" | "slideleft" => Self::SlideLeft,
            "slide-right" | "slide_right" | "slideright" => Self::SlideRight,
            _ => return None,
        })
    }
}

/// How a layer combines with what is below it (Canvas2D composite
/// operations; Mix's chroma key draws `Normal`, its luma key `Lighten`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProgramBlend {
    /// `source-over`.
    #[default]
    Normal,
    /// `lighter` (additive, clamped).
    Add,
    /// `screen`.
    Screen,
    /// `multiply`.
    Multiply,
    /// `overlay`.
    Overlay,
    /// `hard-light`.
    HardLight,
    /// `difference`.
    Difference,
    /// `exclusion`.
    Exclusion,
    /// `lighten`.
    Lighten,
}

impl ProgramBlend {
    fn code(self) -> f32 {
        match self {
            Self::Normal => 0.0,
            Self::Add => 1.0,
            Self::Screen => 2.0,
            Self::Multiply => 3.0,
            Self::Overlay => 4.0,
            Self::HardLight => 5.0,
            Self::Difference => 6.0,
            Self::Exclusion => 7.0,
            Self::Lighten => 8.0,
        }
    }
}

/// YCbCr chroma key, as Mix's `applyPixelKeyingToImageData`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChromaKey {
    /// Key colour (sRGB bytes).
    pub key_rgb: [u8; 3],
    /// Similarity `0..=1`.
    pub similarity: f32,
    /// Smoothness `0..=1`.
    pub smoothness: f32,
    /// Spill suppression `0..=1`.
    pub spill: f32,
}

/// Rec. 709 luma key, as Mix's `applyPixelKeyingToImageData`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LumaKey {
    /// Threshold `0..=1`.
    pub threshold: f32,
    /// Feather `0..=1`.
    pub feather: f32,
    /// Key out the bright side instead of the dark side.
    pub invert: bool,
}

/// Colour grade in CSS `filter` terms, applied in this order:
/// `brightness contrast saturate hue-rotate invert sepia grayscale`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorGrade {
    /// `brightness()` factor.
    pub brightness: f32,
    /// `contrast()` factor.
    pub contrast: f32,
    /// `saturate()` factor.
    pub saturate: f32,
    /// `hue-rotate()` in degrees.
    pub hue_deg: f32,
    /// `invert()` amount `0..=1`.
    pub invert: f32,
    /// `sepia()` amount `0..=1`.
    pub sepia: f32,
    /// `grayscale()` amount `0..=1`.
    pub grayscale: f32,
}

impl Default for ColorGrade {
    fn default() -> Self {
        Self {
            brightness: 1.0,
            contrast: 1.0,
            saturate: 1.0,
            hue_deg: 0.0,
            invert: 0.0,
            sepia: 0.0,
            grayscale: 0.0,
        }
    }
}

/// Everything about one layer except its source texture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProgramLayerParams {
    /// Centre offset as a fraction of the program size (`0.1` = 10 %
    /// right / down of centre).
    pub offset: [f32; 2],
    /// Scale; negative mirrors that axis.
    pub scale: [f32; 2],
    /// Clockwise rotation in degrees (Canvas2D, y down).
    pub rotation_deg: f32,
    /// Crop inset as fractions of the program `[top, right, bottom, left]`,
    /// applied in program space (not moved by the transform).
    pub crop: [f32; 4],
    /// Opacity `0..=1`.
    pub opacity: f32,
    /// Composite operation.
    pub blend: ProgramBlend,
    /// Chroma key applied to the source before drawing.
    pub chroma_key: Option<ChromaKey>,
    /// Luma key applied to the source before drawing.
    pub luma_key: Option<LumaKey>,
    /// Colour grade.
    pub grade: Option<ColorGrade>,
    /// When `true`, treat the source texture as opaque (`alpha = 1.0`) before
    /// keying and premultiplication. Protects scene layers and opaque JPEG
    /// sources whose shaders may leave alpha at `0.0`.
    pub opaque: bool,
    /// Four-way symmetrical quadrant mirror (`MixMirror::Quad`).
    pub quad_mirror: bool,
    /// Radial corner darkening (`0.0..=1.0`).
    pub vignette: f32,
    /// Horizontal RGB channel split / chromatic aberration (`0.0..=1.0`).
    pub chromatic_aberration: f32,
    /// Horizontal CRT scanline modulation (`0.0..=1.0`).
    pub scanlines: f32,
    /// Gaussian blur radius in source pixels (`0.0..=24.0`).
    pub blur: f32,
    /// Bright-highlight bloom / glow intensity (`0.0..=1.0`).
    pub bloom: f32,
}

impl ProgramLayerParams {
    /// Whether the layer can put anything on screen: Canvas2D draws
    /// nothing for a zero scale (a degenerate transform) or zero opacity.
    #[must_use]
    pub fn draws(&self) -> bool {
        self.opacity > 0.0 && self.scale[0].abs() > 1e-6 && self.scale[1].abs() > 1e-6
    }
}

impl Default for ProgramLayerParams {
    fn default() -> Self {
        Self {
            offset: [0.0, 0.0],
            scale: [1.0, 1.0],
            rotation_deg: 0.0,
            crop: [0.0; 4],
            opacity: 1.0,
            blend: ProgramBlend::Normal,
            chroma_key: None,
            luma_key: None,
            grade: None,
            opaque: false,
            quad_mirror: false,
            vignette: 0.0,
            chromatic_aberration: 0.0,
            scanlines: 0.0,
            blur: 0.0,
            bloom: 0.0,
        }
    }
}

/// One layer to composite: a non-sRGB float-sampleable 2D texture (straight
/// alpha, sRGB-encoded RGB values) and its parameters.
#[derive(Debug, Clone, Copy)]
pub struct ProgramLayer<'a> {
    /// The layer's source. Any non-sRGB float-sampleable colour format with
    /// `TEXTURE_BINDING` (e.g. `Rgba8Unorm`, `Bgra8Unorm`, `Rgba16Float`,
    /// `Rgba32Float`). `*Srgb` formats are rejected because `textureLoad`
    /// linearises them, breaking the sRGB-encoded blending and CSS grade math.
    pub source: &'a wgpu::Texture,
    /// How to draw it.
    pub params: ProgramLayerParams,
}

/// A Mix layer as the Mix view describes it (`MixLayer` in
/// `src/lib/stores/videoMixer.svelte.ts`), reduced to what affects the
/// program frame. [`Self::params`] turns it into compositor parameters
/// the way Mix's `drawProgramLayer` and `buildLayerCssFilter` do.
#[derive(Debug, Clone, PartialEq)]
pub struct MixLayerSpec {
    /// Offset of the centre in percent of the frame (`transform.x / y`).
    pub offset_pct: [f32; 2],
    /// `transform.scaleX / scaleY`.
    pub scale: [f32; 2],
    /// `transform.rotationDeg` (clockwise).
    pub rotation_deg: f32,
    /// `crop` in percent: `[top, right, bottom, left]`.
    pub crop_pct: [f32; 4],
    /// `opacity`.
    pub opacity: f32,
    /// `blendMode`.
    pub blend: MixBlendMode,
    /// The enabled `chromaKey` filter, if any.
    pub chroma_key: Option<ChromaKey>,
    /// The enabled `lumaKey` filter, if any.
    pub luma_key: Option<LumaKey>,
    /// The enabled `colorGrade` filter, if any.
    pub color_grade: Option<MixColorGrade>,
    /// The enabled `stylize` filter's mirror.
    pub mirror: MixMirror,
    /// The enabled `audioLink` filter, if any.
    pub audio_link: Option<MixAudioLink>,
    /// Treat the source texture as opaque (`alpha = 1.0`) before keying.
    pub opaque: bool,
    /// Stylize radial vignette (`0.0..=1.0`).
    pub vignette: f32,
    /// Stylize chromatic aberration / RGB split (`0.0..=1.0`).
    pub chromatic_aberration: f32,
    /// Stylize horizontal scanlines (`0.0..=1.0`).
    pub scanlines: f32,
    /// Stylize Gaussian blur radius (`0.0..=24.0` px).
    pub blur: f32,
    /// Stylize bright-highlight bloom (`0.0..=1.0`).
    pub bloom: f32,
}

impl Default for MixLayerSpec {
    fn default() -> Self {
        Self {
            offset_pct: [0.0, 0.0],
            scale: [1.0, 1.0],
            rotation_deg: 0.0,
            crop_pct: [0.0; 4],
            opacity: 1.0,
            blend: MixBlendMode::Normal,
            chroma_key: None,
            luma_key: None,
            color_grade: None,
            mirror: MixMirror::None,
            audio_link: None,
            opaque: false,
            vignette: 0.0,
            chromatic_aberration: 0.0,
            scanlines: 0.0,
            blur: 0.0,
            bloom: 0.0,
        }
    }
}

/// Mix's `BlendMode`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MixBlendMode {
    /// `normal`.
    #[default]
    Normal,
    /// `screen`.
    Screen,
    /// `add`.
    Add,
    /// `multiply`.
    Multiply,
    /// `overlay`.
    Overlay,
    /// `hard-light`.
    HardLight,
    /// `difference`.
    Difference,
    /// `exclusion`.
    Exclusion,
    /// `luma-key`: keyed by the layer's luma key, drawn with `lighten`.
    LumaKey,
    /// `chroma-key`: keyed by the layer's chroma key, drawn normally.
    ChromaKey,
}

impl MixBlendMode {
    /// Parse Mix's blend-mode name.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "normal" => Self::Normal,
            "screen" => Self::Screen,
            "add" => Self::Add,
            "multiply" => Self::Multiply,
            "overlay" => Self::Overlay,
            "hard-light" => Self::HardLight,
            "difference" => Self::Difference,
            "exclusion" => Self::Exclusion,
            "luma-key" => Self::LumaKey,
            "chroma-key" => Self::ChromaKey,
            _ => return None,
        })
    }
}

/// Mix's `stylize.mirror`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MixMirror {
    /// No mirror.
    #[default]
    None,
    /// Flip left-right.
    Horizontal,
    /// Flip top-bottom.
    Vertical,
    /// Four-way symmetrical quadrant mirror.
    Quad,
}

/// Mix's `colorGrade` filter values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MixColorGrade {
    /// `brightness`.
    pub brightness: f32,
    /// `contrast`.
    pub contrast: f32,
    /// `saturation`.
    pub saturation: f32,
    /// `hue` in degrees.
    pub hue: f32,
    /// `gamma` (approximated through brightness and contrast, as Mix does).
    pub gamma: f32,
    /// `invert`.
    pub invert: f32,
    /// `sepia`.
    pub sepia: f32,
    /// `grayscale`.
    pub grayscale: f32,
}

/// What Mix's audio link drives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MixAudioTarget {
    /// Layer opacity.
    Opacity,
    /// Layer scale.
    Scale,
    /// Hue rotation.
    Hue,
    /// Glow / bloom highlight boost.
    Glow,
    /// Gaussian blur radius boost.
    Blur,
    /// RGB split / chromatic aberration boost.
    RgbSplit,
}

/// Mix's `audioLink` filter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MixAudioLink {
    /// What it drives.
    pub target: MixAudioTarget,
    /// `amount`.
    pub amount: f32,
}

fn round_to(v: f32, decimals: i32) -> f32 {
    let f = 10_f32.powi(decimals);
    (v * f).round() / f
}

impl MixLayerSpec {
    /// Compositor parameters for this layer at audio level `pulse` (the
    /// live band its audio link follows; ignored without one).
    #[must_use]
    pub fn params(&self, pulse: f32) -> ProgramLayerParams {
        let pulse = if self.audio_link.is_some() {
            pulse.clamp(0.0, 2.0)
        } else {
            0.0
        };
        let (opacity, boost, audio_hue, audio_rgb_split, audio_blur, audio_bloom) =
            match self.audio_link {
                Some(MixAudioLink {
                    target: MixAudioTarget::Opacity,
                    amount,
                }) => (
                    (self.opacity * (0.45 + 0.55 * amount * pulse)).clamp(0.0, 1.0),
                    1.0,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                ),
                Some(MixAudioLink {
                    target: MixAudioTarget::Scale,
                    amount,
                }) => (
                    self.opacity,
                    1.0 + 0.14 * amount * pulse,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                ),
                Some(MixAudioLink {
                    target: MixAudioTarget::Hue,
                    amount,
                }) => (
                    self.opacity,
                    1.0,
                    (amount * 180.0 * pulse).round(),
                    0.0,
                    0.0,
                    0.0,
                ),
                Some(MixAudioLink {
                    target: MixAudioTarget::RgbSplit,
                    amount,
                }) => (
                    self.opacity,
                    1.0,
                    0.0,
                    (amount * pulse).clamp(0.0, 1.0),
                    0.0,
                    0.0,
                ),
                Some(MixAudioLink {
                    target: MixAudioTarget::Blur,
                    amount,
                }) => (
                    self.opacity,
                    1.0,
                    0.0,
                    0.0,
                    (amount * 12.0 * pulse).clamp(0.0, 24.0),
                    0.0,
                ),
                Some(MixAudioLink {
                    target: MixAudioTarget::Glow,
                    amount,
                }) => (
                    self.opacity,
                    1.0,
                    0.0,
                    0.0,
                    0.0,
                    (amount * pulse).clamp(0.0, 1.0),
                ),
                None => (self.opacity, 1.0, 0.0, 0.0, 0.0, 0.0),
            };
        let flip_x = if self.mirror == MixMirror::Horizontal {
            -1.0
        } else {
            1.0
        };
        let flip_y = if self.mirror == MixMirror::Vertical {
            -1.0
        } else {
            1.0
        };
        let grade = match self.color_grade {
            Some(g) => {
                let (brightness, contrast) = if g.gamma == 1.0 {
                    (g.brightness, g.contrast)
                } else {
                    (
                        round_to(g.brightness * g.gamma.powf(0.45), 3),
                        round_to(g.contrast * g.gamma.powf(-0.2), 3),
                    )
                };
                Some(ColorGrade {
                    brightness,
                    contrast,
                    saturate: g.saturation,
                    hue_deg: g.hue + audio_hue,
                    invert: g.invert.max(0.0),
                    sepia: g.sepia.max(0.0),
                    grayscale: g.grayscale.max(0.0),
                })
            }
            None if audio_hue != 0.0 => Some(ColorGrade {
                hue_deg: audio_hue,
                ..ColorGrade::default()
            }),
            None => None,
        };
        let blend = match self.blend {
            MixBlendMode::Normal | MixBlendMode::ChromaKey => ProgramBlend::Normal,
            MixBlendMode::Screen => ProgramBlend::Screen,
            MixBlendMode::Add => ProgramBlend::Add,
            MixBlendMode::Multiply => ProgramBlend::Multiply,
            MixBlendMode::Overlay => ProgramBlend::Overlay,
            MixBlendMode::HardLight => ProgramBlend::HardLight,
            MixBlendMode::Difference => ProgramBlend::Difference,
            MixBlendMode::Exclusion => ProgramBlend::Exclusion,
            MixBlendMode::LumaKey => ProgramBlend::Lighten,
        };
        ProgramLayerParams {
            offset: [self.offset_pct[0] / 100.0, self.offset_pct[1] / 100.0],
            scale: [
                self.scale[0] * boost * flip_x,
                self.scale[1] * boost * flip_y,
            ],
            rotation_deg: self.rotation_deg,
            crop: self.crop_pct.map(|c| c / 100.0),
            opacity,
            blend,
            chroma_key: if self.blend == MixBlendMode::ChromaKey {
                self.chroma_key
            } else {
                None
            },
            luma_key: if self.blend == MixBlendMode::LumaKey {
                self.luma_key
            } else {
                None
            },
            grade,
            opaque: self.opaque,
            quad_mirror: self.mirror == MixMirror::Quad,
            vignette: self.vignette.clamp(0.0, 1.0),
            chromatic_aberration: (self.chromatic_aberration + audio_rgb_split).clamp(0.0, 1.0),
            scanlines: self.scanlines.clamp(0.0, 1.0),
            blur: (self.blur + audio_blur).clamp(0.0, 24.0),
            bloom: (self.bloom + audio_bloom).clamp(0.0, 1.0),
        }
    }
}

/// Composites Mix program layers on the GPU. See the module docs.
#[derive(Debug)]
pub struct ProgramCompositor {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    uniforms: wgpu::Buffer,
    targets: Option<[wgpu::Texture; 2]>,
    dissolve_pipeline: wgpu::RenderPipeline,
    dissolve_layout: wgpu::BindGroupLayout,
    dissolve_uniform: wgpu::Buffer,
    dissolve_targets: Option<[wgpu::Texture; 2]>,
}

impl ProgramCompositor {
    /// Compile the compositor on `renderer`'s device.
    #[must_use]
    pub fn new(renderer: &MultipassRenderer) -> Self {
        let device = renderer.device();
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("chromaticity-render program compositor wgsl"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(PROGRAM_WGSL)),
        });
        let texture_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("chromaticity-render program compositor bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(UNIFORM_BYTES as u64),
                    },
                    count: None,
                },
                texture_entry(1),
                texture_entry(2),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("chromaticity-render program compositor pipeline layout"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("chromaticity-render program compositor pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("chromaticity-render program compositor uniforms"),
            size: UNIFORM_STRIDE * MAX_PROGRAM_LAYERS as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let dissolve_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("chromaticity-render program dissolve wgsl"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(DISSOLVE_WGSL)),
        });
        let dissolve_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("chromaticity-render program dissolve bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(DISSOLVE_UNIFORM_BYTES as u64),
                    },
                    count: None,
                },
                texture_entry(1),
                texture_entry(2),
            ],
        });
        let dissolve_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("chromaticity-render program dissolve pipeline layout"),
                bind_group_layouts: &[&dissolve_layout],
                push_constant_ranges: &[],
            });
        let dissolve_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("chromaticity-render program dissolve pipeline"),
            layout: Some(&dissolve_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &dissolve_shader,
                entry_point: Some("vs_dissolve"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &dissolve_shader,
                entry_point: Some("fs_dissolve"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        let dissolve_uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("chromaticity-render program dissolve uniform"),
            size: DISSOLVE_UNIFORM_BYTES as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Self {
            pipeline,
            layout,
            uniforms,
            targets: None,
            dissolve_pipeline,
            dissolve_layout,
            dissolve_uniform,
            dissolve_targets: None,
        }
    }

    fn validate_layers(size: (u32, u32), layers: &[ProgramLayer<'_>]) -> Result<(), RenderError> {
        if size.0 == 0 || size.1 == 0 {
            return Err(RenderError::TargetSizeInvalid(size));
        }
        if layers.len() > MAX_PROGRAM_LAYERS {
            return Err(RenderError::Compositor(format!(
                "{} layers (at most {MAX_PROGRAM_LAYERS})",
                layers.len()
            )));
        }
        for (i, layer) in layers.iter().enumerate() {
            let format = layer.source.format();
            if format.is_srgb() {
                return Err(RenderError::Compositor(format!(
                    "layer {i} uses sRGB-format texture {format:?}; ProgramCompositor requires a non-sRGB format carrying sRGB-encoded values"
                )));
            }
        }
        Ok(())
    }

    fn ensure_targets(&mut self, device: &wgpu::Device, size: (u32, u32)) {
        let resized = self.targets.as_ref().is_none_or(|t| {
            let s = t[0].size();
            (s.width, s.height) != size
        });
        if resized {
            let make = |label| {
                device.create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width: size.0,
                        height: size.1,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING
                        | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                })
            };
            self.targets = Some([
                make("chromaticity-render program target a"),
                make("chromaticity-render program target b"),
            ]);
        }
    }

    fn ensure_dissolve_targets(&mut self, device: &wgpu::Device, size: (u32, u32)) {
        let resized = self.dissolve_targets.as_ref().is_none_or(|t| {
            let s = t[0].size();
            (s.width, s.height) != size
        });
        if resized {
            let make = |label| {
                device.create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width: size.0,
                        height: size.1,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
            };
            self.dissolve_targets = Some([
                make("chromaticity-render program dissolve outgoing a"),
                make("chromaticity-render program dissolve incoming b"),
            ]);
        }
    }

    /// Composite one layer stack into `self.targets`, optionally copying the
    /// final target into `copy_to` within the same command encoder. Returns
    /// the index (`0` or `1`) in `self.targets` holding the result.
    fn render_stack(
        &self,
        renderer: &MultipassRenderer,
        size: (u32, u32),
        layers: &[ProgramLayer<'_>],
        copy_to: Option<&wgpu::Texture>,
    ) -> Result<usize, RenderError> {
        let Some(targets) = self.targets.as_ref() else {
            return Err(RenderError::TargetSizeInvalid(size));
        };
        let device = renderer.device();
        let queue = renderer.queue();

        let mut bytes = vec![0_u8; UNIFORM_STRIDE as usize * layers.len().max(1)];
        for (i, layer) in layers.iter().enumerate() {
            let src = layer.source.size();
            let block = layer_uniforms(size, (src.width, src.height), &layer.params);
            let at = i * UNIFORM_STRIDE as usize;
            bytes[at..at + UNIFORM_BYTES].copy_from_slice(bytemuck::cast_slice(&block));
        }
        queue.write_buffer(&self.uniforms, 0, &bytes);

        let views = [
            targets[0].create_view(&wgpu::TextureViewDescriptor::default()),
            targets[1].create_view(&wgpu::TextureViewDescriptor::default()),
        ];
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("chromaticity-render program compositor"),
        });
        // Background: an exact clear of target 0.
        let [r, g, b] = PROGRAM_BACKGROUND_RGB.map(|c| f64::from(c) / 255.0);
        drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("chromaticity-render program background"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &views[0],
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color { r, g, b, a: 1.0 }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        }));
        let mut current = 0_usize;
        for (i, layer) in layers.iter().enumerate() {
            if !layer.params.draws() {
                continue;
            }
            let source_view = layer
                .source
                .create_view(&wgpu::TextureViewDescriptor::default());
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("chromaticity-render program layer bind group"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: &self.uniforms,
                            offset: 0,
                            size: wgpu::BufferSize::new(UNIFORM_BYTES as u64),
                        }),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&source_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&views[current]),
                    },
                ],
            });
            let next = 1 - current;
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("chromaticity-render program layer"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &views[next],
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.pipeline);
            let offset = u32::try_from(i as u64 * UNIFORM_STRIDE).unwrap_or(0);
            pass.set_bind_group(0, &bind, &[offset]);
            pass.draw(0..3, 0..1);
            drop(pass);
            current = next;
        }
        if let Some(dst) = copy_to {
            encoder.copy_texture_to_texture(
                targets[current].as_image_copy(),
                dst.as_image_copy(),
                wgpu::Extent3d {
                    width: size.0,
                    height: size.1,
                    depth_or_array_layers: 1,
                },
            );
        }
        queue.submit(Some(encoder.finish()));
        Ok(current)
    }

    /// Composite `layers` (bottom first) over the program background into
    /// a `size` frame and return it: an `Rgba8Unorm` texture with
    /// `TEXTURE_BINDING | COPY_SRC`, owned by the compositor and valid
    /// until the next call.
    ///
    /// # Errors
    ///
    /// [`RenderError::TargetSizeInvalid`] for a zero size;
    /// [`RenderError::Compositor`] for more than [`MAX_PROGRAM_LAYERS`]
    /// layers.
    pub fn composite(
        &mut self,
        renderer: &MultipassRenderer,
        size: (u32, u32),
        layers: &[ProgramLayer<'_>],
    ) -> Result<&wgpu::Texture, RenderError> {
        Self::validate_layers(size, layers)?;
        self.ensure_targets(renderer.device(), size);
        let current = self.render_stack(renderer, size, layers, None)?;
        let Some(targets) = self.targets.as_ref() else {
            return Err(RenderError::TargetSizeInvalid(size));
        };
        Ok(&targets[current])
    }

    /// True GPU A/B crossfade dissolve between `outgoing_layers` (scene A) and
    /// `incoming_layers` (scene B) at blend factor `mix_t` (`0.0` = A, `1.0` = B).
    ///
    /// Delegates to [`Self::composite_transition`] with [`TransitionMode::Dissolve`].
    ///
    /// # Errors
    ///
    /// [`RenderError::TargetSizeInvalid`] for a zero size;
    /// [`RenderError::Compositor`] if either stack exceeds
    /// [`MAX_PROGRAM_LAYERS`] or uses an sRGB-format texture.
    pub fn composite_dissolve(
        &mut self,
        renderer: &MultipassRenderer,
        size: (u32, u32),
        outgoing_layers: &[ProgramLayer<'_>],
        incoming_layers: &[ProgramLayer<'_>],
        mix_t: f32,
    ) -> Result<&wgpu::Texture, RenderError> {
        self.composite_transition(
            renderer,
            size,
            outgoing_layers,
            incoming_layers,
            mix_t,
            TransitionMode::Dissolve,
        )
    }

    /// True GPU A/B transition between `outgoing_layers` (scene A) and
    /// `incoming_layers` (scene B) at `progress` (`0.0` = A, `1.0` = B) using
    /// `mode` (dissolve, directional wipe, or horizontal slide).
    ///
    /// When `progress <= 0.0` (or non-finite), composites `outgoing_layers` directly.
    /// When `progress >= 1.0`, composites `incoming_layers` directly.
    /// When `0.0 < progress < 1.0`, renders `outgoing_layers` into cached offscreen
    /// texture A and `incoming_layers` into cached offscreen texture B, then
    /// runs a fullscreen WGSL transition pass into the returned `Rgba8Unorm` target.
    ///
    /// # Errors
    ///
    /// [`RenderError::TargetSizeInvalid`] for a zero size;
    /// [`RenderError::Compositor`] if either stack exceeds
    /// [`MAX_PROGRAM_LAYERS`] or uses an sRGB-format texture.
    pub fn composite_transition(
        &mut self,
        renderer: &MultipassRenderer,
        size: (u32, u32),
        outgoing_layers: &[ProgramLayer<'_>],
        incoming_layers: &[ProgramLayer<'_>],
        progress: f32,
        mode: TransitionMode,
    ) -> Result<&wgpu::Texture, RenderError> {
        if !progress.is_finite() || progress <= 0.0 {
            return self.composite(renderer, size, outgoing_layers);
        }
        if progress >= 1.0 {
            return self.composite(renderer, size, incoming_layers);
        }
        Self::validate_layers(size, outgoing_layers)?;
        Self::validate_layers(size, incoming_layers)?;
        let device = renderer.device();
        let queue = renderer.queue();
        self.ensure_targets(device, size);
        self.ensure_dissolve_targets(device, size);

        let Some(dissolve_targets) = self.dissolve_targets.as_ref() else {
            return Err(RenderError::TargetSizeInvalid(size));
        };
        self.render_stack(renderer, size, outgoing_layers, Some(&dissolve_targets[0]))?;
        self.render_stack(renderer, size, incoming_layers, Some(&dissolve_targets[1]))?;

        let Some(targets) = self.targets.as_ref() else {
            return Err(RenderError::TargetSizeInvalid(size));
        };
        let uniform_data = DissolveUniform {
            mix_t: progress,
            mode: mode.code(),
            _pad1: 0,
            _pad2: 0,
        };
        queue.write_buffer(&self.dissolve_uniform, 0, bytemuck::bytes_of(&uniform_data));

        let view_a = dissolve_targets[0].create_view(&wgpu::TextureViewDescriptor::default());
        let view_b = dissolve_targets[1].create_view(&wgpu::TextureViewDescriptor::default());
        let out_view = targets[0].create_view(&wgpu::TextureViewDescriptor::default());
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("chromaticity-render program dissolve bind group"),
            layout: &self.dissolve_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.dissolve_uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&view_a),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&view_b),
                },
            ],
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("chromaticity-render program dissolve"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("chromaticity-render program dissolve pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &out_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.dissolve_pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit(Some(encoder.finish()));
        Ok(&targets[0])
    }
}

/// Uniform payload for [`DISSOLVE_WGSL`] (16 bytes, std140-aligned).
#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct DissolveUniform {
    mix_t: f32,
    mode: u32,
    _pad1: u32,
    _pad2: u32,
}

/// Bytes of the A/B transition uniform block (`16` bytes).
const DISSOLVE_UNIFORM_BYTES: usize = std::mem::size_of::<DissolveUniform>();

/// Bytes of one layer's uniform block (12 `vec4<f32>`).
const UNIFORM_BYTES: usize = 12 * 16;

/// Pack one layer's uniforms (see `PROGRAM_WGSL`'s `Layer`).
fn layer_uniforms(program: (u32, u32), source: (u32, u32), p: &ProgramLayerParams) -> [f32; 48] {
    let (pw, ph) = (program.0 as f32, program.1 as f32);
    let (sw, sh) = (source.0.max(1) as f32, source.1.max(1) as f32);
    let cx = pw * 0.5 + p.offset[0] * pw;
    let cy = ph * 0.5 + p.offset[1] * ph;
    // Forward: q = c + S R p (R clockwise in y-down). Inverse:
    // p = R(-θ) S⁻¹ (q - c).
    let (sin, cos) = p.rotation_deg.to_radians().sin_cos();
    let safe = |v: f32| {
        if v.abs() < 1e-6 {
            1e-6_f32.copysign(v)
        } else {
            v
        }
    };
    let (isx, isy) = (1.0 / safe(p.scale[0]), 1.0 / safe(p.scale[1]));
    // R(-θ) = [[cos, sin], [-sin, cos]]; M = R(-θ) diag(isx, isy).
    let m00 = cos * isx;
    let m01 = sin * isy;
    let m10 = -sin * isx;
    let m11 = cos * isy;
    // Box-filter taps: source texels per program pixel along each axis.
    let texels_x = (sw / pw) * isx.abs();
    let texels_y = (sh / ph) * isy.abs();
    let footprint = texels_x.max(texels_y);
    // One bilinear tap averages 2 texels; space taps at most 2 apart.
    let taps = ((footprint / 2.0).ceil() as u32).clamp(1, MAX_TAPS) as f32;

    let crop = [
        p.crop[3] * pw,
        p.crop[0] * ph,
        pw - p.crop[1] * pw,
        ph - p.crop[2] * ph,
    ];

    let (ck, ck2) = match p.chroma_key {
        Some(k) => {
            let [kr, kg, kb] = k.key_rgb.map(|c| f32::from(c) / 255.0);
            let cb = -0.168_736 * kr - 0.331_264 * kg + 0.5 * kb;
            let cr = 0.5 * kr - 0.418_688 * kg - 0.081_312 * kb;
            let [r8, g8, b8] = k.key_rgb;
            let channel = if g8 >= b8 && g8 >= r8 {
                1.0
            } else if b8 >= r8 && b8 >= g8 {
                2.0
            } else {
                0.0
            };
            (
                [
                    cb,
                    cr,
                    k.similarity.clamp(0.0, 1.0) * 0.5,
                    (k.smoothness.clamp(0.0, 1.0) * 0.35).max(0.001),
                ],
                [k.spill.clamp(0.0, 1.0), channel, 1.0, 0.0],
            )
        }
        None => ([0.0; 4], [0.0; 4]),
    };
    let lk = match p.luma_key {
        Some(k) => [
            k.threshold.clamp(0.0, 1.0),
            k.feather.clamp(0.0, 1.0).max(0.001),
            if k.invert { 1.0 } else { 0.0 },
            1.0,
        ],
        None => [0.0; 4],
    };
    let (g0, g1) = match p.grade {
        Some(g) => (
            [1.0, g.brightness, g.contrast, g.saturate],
            [
                g.hue_deg.to_radians(),
                g.invert.clamp(0.0, 1.0),
                g.sepia.clamp(0.0, 1.0),
                g.grayscale.clamp(0.0, 1.0),
            ],
        ),
        None => ([0.0, 1.0, 1.0, 1.0], [0.0; 4]),
    };

    let fx = [
        if p.quad_mirror { 1.0 } else { 0.0 },
        p.vignette.clamp(0.0, 1.0),
        p.chromatic_aberration.clamp(0.0, 1.0),
        p.scanlines.clamp(0.0, 1.0),
    ];

    let rows: [[f32; 4]; 12] = [
        [pw, ph, sw, sh],
        [cx, cy, m00, m01],
        [m10, m11, pw * 0.5, ph * 0.5],
        crop,
        [
            p.opacity.clamp(0.0, 1.0),
            p.blend.code(),
            taps,
            if p.opaque { 1.0 } else { 0.0 },
        ],
        [
            p.scale[0].abs(),
            p.scale[1].abs(),
            p.blur.clamp(0.0, 24.0),
            p.bloom.clamp(0.0, 1.0),
        ],
        ck,
        ck2,
        lk,
        g0,
        g1,
        fx,
    ];
    let mut out = [0.0_f32; 48];
    for (i, row) in rows.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(row);
    }
    out
}

const PROGRAM_WGSL: &str = r"
struct Layer {
    dims: vec4<f32>,  // program w, h, source w, h
    xf0: vec4<f32>,   // centre x, y, m00, m01
    xf1: vec4<f32>,   // m10, m11, half w, half h
    crop: vec4<f32>,  // x0, y0, x1, y1 (program px)
    misc: vec4<f32>,  // opacity, blend, taps, opaque
    aa: vec4<f32>,    // |scale x|, |scale y|, blur px (0..24), bloom (0..1)
    ck: vec4<f32>,    // key cb, key cr, similarity, smoothness
    ck2: vec4<f32>,   // spill, spill channel, enabled, -
    lk: vec4<f32>,    // threshold, feather, invert, enabled
    g0: vec4<f32>,    // enabled, brightness, contrast, saturate
    g1: vec4<f32>,    // hue (rad), invert, sepia, grayscale
    fx: vec4<f32>,    // quad_mirror, vignette, chromatic_aberration, scanlines
};

@group(0) @binding(0) var<uniform> u: Layer;
@group(0) @binding(1) var source: texture_2d<f32>;
@group(0) @binding(2) var below: texture_2d<f32>;

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let x = f32(i32(i) / 2) * 4.0 - 1.0;
    let y = f32(i32(i) % 2) * 4.0 - 1.0;
    return vec4<f32>(x, y, 0.0, 1.0);
}

// One source texel: keyed (as Mix keys before drawing), premultiplied.
fn texel(ix: i32, iy: i32) -> vec4<f32> {
    let size = vec2<i32>(textureDimensions(source));
    let p = clamp(vec2<i32>(ix, iy), vec2<i32>(0), size - vec2<i32>(1));
    var c = clamp(textureLoad(source, p, 0), vec4<f32>(0.0), vec4<f32>(1.0));
    if (u.misc.w > 0.5) {
        c.a = 1.0;
    }
    if (c.a <= 0.0) {
        return vec4<f32>(0.0);
    }
    if (u.ck2.z > 0.5) {
        let cb = -0.168736 * c.r - 0.331264 * c.g + 0.5 * c.b;
        let cr = 0.5 * c.r - 0.418688 * c.g - 0.081312 * c.b;
        let dist = length(vec2<f32>(cb - u.ck.x, cr - u.ck.y));
        c.a = c.a * clamp((dist - u.ck.z) / u.ck.w, 0.0, 1.0);
        let spill = u.ck2.x;
        if (spill > 0.0 && c.a > 0.0) {
            if (u.ck2.y > 0.5 && u.ck2.y < 1.5) {
                let excess = c.g - (c.r + c.b) * 0.5;
                if (excess > 0.0) { c.g = c.g - excess * spill; }
            } else if (u.ck2.y > 1.5) {
                let excess = c.b - (c.r + c.g) * 0.5;
                if (excess > 0.0) { c.b = c.b - excess * spill; }
            } else {
                let excess = c.r - (c.g + c.b) * 0.5;
                if (excess > 0.0) { c.r = c.r - excess * spill; }
            }
        }
    }
    if (u.lk.w > 0.5 && c.a > 0.0) {
        let luma = 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b;
        var raw = (luma - u.lk.x) / u.lk.y;
        if (u.lk.z > 0.5) { raw = (u.lk.x - luma) / u.lk.y; }
        c.a = c.a * clamp(raw, 0.0, 1.0);
    }
    return vec4<f32>(c.rgb * c.a, c.a);
}

// Bilinear, clamp-to-edge, at source texel coordinates `s` (texel
// centres at +0.5), on premultiplied texels.
fn bilinear(s: vec2<f32>) -> vec4<f32> {
    let t = s - vec2<f32>(0.5);
    let f = floor(t);
    let w = t - f;
    let i = vec2<i32>(f);
    let a = texel(i.x, i.y);
    let b = texel(i.x + 1, i.y);
    let c = texel(i.x, i.y + 1);
    let d = texel(i.x + 1, i.y + 1);
    return mix(mix(a, b, w.x), mix(c, d, w.x), w.y);
}

// Program pixel position -> layer-local position (program px units,
// origin at the layer centre).
fn to_local(q: vec2<f32>) -> vec2<f32> {
    let d = q - u.xf0.xy;
    return vec2<f32>(u.xf0.z * d.x + u.xf0.w * d.y, u.xf1.x * d.x + u.xf1.y * d.y);
}

fn local_to_source(p: vec2<f32>) -> vec2<f32> {
    let half = u.xf1.zw;
    var uv = (p + half) / (2.0 * half);
    if (u.fx.x > 0.5) {
        // Quad mirror: fold all four quadrants symmetrically onto the full source.
        uv = vec2<f32>(1.0) - abs(uv * 2.0 - vec2<f32>(1.0));
    }
    return uv * u.dims.zw;
}

// WebKit's filter steps: clamp, then truncate to 8 bits (the tiny bias
// keeps exact byte values from flooring to the byte below in f32).
fn step8(c: vec3<f32>) -> vec3<f32> {
    return floor(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)) * 255.0 + vec3<f32>(0.001)) / 255.0;
}

// WebKit's matrix coefficients: 8.8 fixed point, floored.
fn fixed(m: mat3x3<f32>) -> mat3x3<f32> {
    return mat3x3<f32>(floor(m[0] * 256.0) / 256.0, floor(m[1] * 256.0) / 256.0, floor(m[2] * 256.0) / 256.0);
}

fn grade(c0: vec3<f32>) -> vec3<f32> {
    let bright = round(u.g0.y * 256.0) / 256.0;
    let contrast = round(u.g0.z * 256.0) / 256.0;
    var c = step8(c0 * bright);
    c = step8(c * contrast + vec3<f32>(0.5 - 0.5 * contrast));
    let s = u.g0.w;
    let sat = fixed(mat3x3<f32>(
        vec3<f32>(0.213 + 0.787 * s, 0.213 - 0.213 * s, 0.213 - 0.213 * s),
        vec3<f32>(0.715 - 0.715 * s, 0.715 + 0.285 * s, 0.715 - 0.715 * s),
        vec3<f32>(0.072 - 0.072 * s, 0.072 - 0.072 * s, 0.072 + 0.928 * s),
    ));
    c = step8(sat * c);
    let co = cos(u.g1.x);
    let si = sin(u.g1.x);
    let hue = fixed(mat3x3<f32>(
        vec3<f32>(0.213 + co * 0.787 - si * 0.213, 0.213 - co * 0.213 + si * 0.143, 0.213 - co * 0.213 - si * 0.787),
        vec3<f32>(0.715 - co * 0.715 - si * 0.715, 0.715 + co * 0.285 + si * 0.140, 0.715 - co * 0.715 + si * 0.715),
        vec3<f32>(0.072 - co * 0.072 + si * 0.928, 0.072 - co * 0.072 - si * 0.283, 0.072 + co * 0.928 + si * 0.072),
    ));
    c = step8(hue * c);
    let inv = u.g1.y;
    if (inv > 0.0) {
        c = step8(vec3<f32>(inv) + c * (1.0 - 2.0 * inv));
    }
    let sp = u.g1.z;
    if (sp > 0.0) {
        let k = 1.0 - sp;
        let sepia = fixed(mat3x3<f32>(
            vec3<f32>(0.393 + 0.607 * k, 0.349 - 0.349 * k, 0.272 - 0.272 * k),
            vec3<f32>(0.769 - 0.769 * k, 0.686 + 0.314 * k, 0.534 - 0.534 * k),
            vec3<f32>(0.189 - 0.189 * k, 0.168 - 0.168 * k, 0.131 + 0.869 * k),
        ));
        c = step8(sepia * c);
    }
    let gr = u.g1.w;
    if (gr > 0.0) {
        let k = 1.0 - gr;
        let gray = fixed(mat3x3<f32>(
            vec3<f32>(0.2126 + 0.7874 * k, 0.2126 - 0.2126 * k, 0.2126 - 0.2126 * k),
            vec3<f32>(0.7152 - 0.7152 * k, 0.7152 + 0.2848 * k, 0.7152 - 0.7152 * k),
            vec3<f32>(0.0722 - 0.0722 * k, 0.0722 - 0.0722 * k, 0.0722 + 0.9278 * k),
        ));
        c = step8(gray * c);
    }
    return c;
}

fn blend_rgb(mode: i32, cb: vec3<f32>, cs: vec3<f32>) -> vec3<f32> {
    switch mode {
        case 2: { return cb + cs - cb * cs; }
        case 3: { return cb * cs; }
        case 4: {
            // overlay = hard-light with the layers swapped
            return select(cs + (2.0 * cb - 1.0) - cs * (2.0 * cb - 1.0), cs * 2.0 * cb, cb <= vec3<f32>(0.5));
        }
        case 5: {
            return select(cb + (2.0 * cs - 1.0) - cb * (2.0 * cs - 1.0), cb * 2.0 * cs, cs <= vec3<f32>(0.5));
        }
        case 6: { return abs(cb - cs); }
        case 7: { return cb + cs - 2.0 * cb * cs; }
        case 8: { return max(cb, cs); }
        default: { return cs; }
    }
}

@fragment
fn fs_main(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<f32> {
    let pix = vec2<i32>(frag.xy);
    let cb = textureLoad(below, pix, 0).rgb;
    let q = frag.xy;

    // Coverage: crop clip (program space) and the layer's own edges.
    let cx = clamp(min(q.x - u.crop.x, u.crop.z - q.x) + 0.5, 0.0, 1.0);
    let cy = clamp(min(q.y - u.crop.y, u.crop.w - q.y) + 0.5, 0.0, 1.0);
    let p = to_local(q);
    let ex = clamp((u.xf1.z - abs(p.x)) * u.aa.x + 0.5, 0.0, 1.0);
    let ey = clamp((u.xf1.w - abs(p.y)) * u.aa.y + 0.5, 0.0, 1.0);
    let coverage = cx * cy * ex * ey;
    if (coverage <= 0.0) {
        return vec4<f32>(cb, 1.0);
    }

    // Box-filter the pixel footprint (n x n bilinear taps).
    let n = i32(u.misc.z);
    var acc = vec4<f32>(0.0);
    for (var j = 0; j < n; j = j + 1) {
        for (var i = 0; i < n; i = i + 1) {
            let o = (vec2<f32>(f32(i), f32(j)) + vec2<f32>(0.5)) / f32(n) - vec2<f32>(0.5);
            acc = acc + bilinear(local_to_source(to_local(q + o)));
        }
    }
    let src = acc / f32(n * n);
    if (src.a <= 0.0) {
        return vec4<f32>(cb, 1.0);
    }
    var cs = clamp(src.rgb / src.a, vec3<f32>(0.0), vec3<f32>(1.0));
    if (u.aa.z > 0.05) {
        // 9-tap circular Gaussian blur in source texel space.
        let r = u.aa.z;
        let sp = local_to_source(p);
        let d = r * 0.70710678;
        var bacc = src * 0.25;
        var wsum = 0.25;
        let offs = array<vec2<f32>, 8>(
            vec2<f32>(r, 0.0), vec2<f32>(-r, 0.0), vec2<f32>(0.0, r), vec2<f32>(0.0, -r),
            vec2<f32>(d, d), vec2<f32>(-d, d), vec2<f32>(d, -d), vec2<f32>(-d, -d)
        );
        for (var k = 0; k < 8; k = k + 1) {
            bacc = bacc + bilinear(sp + offs[k]) * 0.09375;
            wsum = wsum + 0.09375;
        }
        let bsrc = bacc / wsum;
        if (bsrc.a > 0.0) {
            cs = clamp(bsrc.rgb / bsrc.a, vec3<f32>(0.0), vec3<f32>(1.0));
        }
    }
    if (u.aa.w > 0.001) {
        // 8-tap bright-highlight bloom halo.
        let r = 6.0 + u.aa.w * 10.0;
        let sp = local_to_source(p);
        let d = r * 0.70710678;
        let offs = array<vec2<f32>, 8>(
            vec2<f32>(r, 0.0), vec2<f32>(-r, 0.0), vec2<f32>(0.0, r), vec2<f32>(0.0, -r),
            vec2<f32>(d, d), vec2<f32>(-d, d), vec2<f32>(d, -d), vec2<f32>(-d, -d)
        );
        var glow = vec3<f32>(0.0);
        for (var k = 0; k < 8; k = k + 1) {
            let s = bilinear(sp + offs[k]);
            if (s.a > 0.0) {
                let rgb = clamp(s.rgb / s.a, vec3<f32>(0.0), vec3<f32>(1.0));
                glow = glow + max(rgb - vec3<f32>(0.55), vec3<f32>(0.0));
            }
        }
        cs = clamp(cs + (glow / 8.0) * (u.aa.w * 1.4), vec3<f32>(0.0), vec3<f32>(1.0));
    }
    if (u.fx.z > 0.001) {
        // Chromatic aberration / RGB split: shift R right and B left in source px.
        let ca_px = u.fx.z * 14.0;
        let sp = local_to_source(p);
        let sr = bilinear(sp + vec2<f32>(ca_px, 0.0));
        let sb = bilinear(sp - vec2<f32>(ca_px, 0.0));
        if (sr.a > 0.0) { cs.r = clamp(sr.r / sr.a, 0.0, 1.0); }
        if (sb.a > 0.0) { cs.b = clamp(sb.b / sb.a, 0.0, 1.0); }
    }
    if (u.g0.x > 0.5) {
        cs = grade(cs);
    }
    if (u.fx.y > 0.001) {
        // Radial vignette darkening toward layer corners.
        let norm_p = p / max(u.xf1.zw, vec2<f32>(1.0));
        let radial = length(norm_p);
        let vig = 1.0 - u.fx.y * smoothstep(0.35, 1.35, radial);
        cs = clamp(cs * vig, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    if (u.fx.w > 0.001) {
        // Horizontal CRT scanline modulation.
        let line_dark = 1.0 - u.fx.w * 0.45 * (0.5 + 0.5 * sin(q.y * 3.14159265));
        cs = clamp(cs * line_dark, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    let alpha = src.a * u.misc.x * coverage;
    let mode = i32(u.misc.y + 0.5);
    var out: vec3<f32>;
    if (mode == 1) {
        out = min(cb + cs * alpha, vec3<f32>(1.0));
    } else {
        out = alpha * blend_rgb(mode, cb, cs) + (1.0 - alpha) * cb;
    }
    return vec4<f32>(out, 1.0);
}
";

const DISSOLVE_WGSL: &str = r"
struct DissolveParams {
    mix_t: f32,
    mode: u32,
    _pad1: u32,
    _pad2: u32,
};

@group(0) @binding(0) var<uniform> d: DissolveParams;
@group(0) @binding(1) var tex_a: texture_2d<f32>;
@group(0) @binding(2) var tex_b: texture_2d<f32>;

@vertex
fn vs_dissolve(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let x = f32(i32(i) / 2) * 4.0 - 1.0;
    let y = f32(i32(i) % 2) * 4.0 - 1.0;
    return vec4<f32>(x, y, 0.0, 1.0);
}

fn load_clamped(tex: texture_2d<f32>, pix: vec2<i32>, max_coord: vec2<i32>) -> vec4<f32> {
    return textureLoad(tex, clamp(pix, vec2<i32>(0), max_coord), 0);
}

@fragment
fn fs_dissolve(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<f32> {
    let size_i = vec2<i32>(textureDimensions(tex_a));
    let max_coord = max(size_i - vec2<i32>(1), vec2<i32>(0));
    let dims = max(vec2<f32>(size_i), vec2<f32>(1.0));
    let pix = clamp(vec2<i32>(frag.xy), vec2<i32>(0), max_coord);
    let uv = frag.xy / dims;
    let t = clamp(d.mix_t, 0.0, 1.0);
    let edge = 0.02;

    switch d.mode {
        // 1: WipeLeft — B reveals left-to-right across uv.x < t (2% soft edge).
        case 1u: {
            let ca = textureLoad(tex_a, pix, 0);
            let cb = textureLoad(tex_b, pix, 0);
            let f = 1.0 - smoothstep(t - edge, t + edge, uv.x);
            return vec4<f32>(mix(ca.rgb, cb.rgb, f), 1.0);
        }
        // 2: WipeRight — B reveals right-to-left across uv.x > 1.0 - t.
        case 2u: {
            let ca = textureLoad(tex_a, pix, 0);
            let cb = textureLoad(tex_b, pix, 0);
            let f = smoothstep((1.0 - t) - edge, (1.0 - t) + edge, uv.x);
            return vec4<f32>(mix(ca.rgb, cb.rgb, f), 1.0);
        }
        // 3: WipeUp — B reveals bottom-to-top across uv.y > 1.0 - t.
        case 3u: {
            let ca = textureLoad(tex_a, pix, 0);
            let cb = textureLoad(tex_b, pix, 0);
            let f = smoothstep((1.0 - t) - edge, (1.0 - t) + edge, uv.y);
            return vec4<f32>(mix(ca.rgb, cb.rgb, f), 1.0);
        }
        // 4: WipeDown — B reveals top-to-bottom across uv.y < t.
        case 4u: {
            let ca = textureLoad(tex_a, pix, 0);
            let cb = textureLoad(tex_b, pix, 0);
            let f = 1.0 - smoothstep(t - edge, t + edge, uv.y);
            return vec4<f32>(mix(ca.rgb, cb.rgb, f), 1.0);
        }
        // 5: SlideLeft — B slides in from right pushing A left.
        case 5u: {
            let split = 1.0 - t;
            if (uv.x < split) {
                let sx = i32(floor((uv.x + t) * dims.x));
                let ca = load_clamped(tex_a, vec2<i32>(sx, pix.y), max_coord);
                return vec4<f32>(ca.rgb, 1.0);
            }
            let sx = i32(floor((uv.x - split) * dims.x));
            let cb = load_clamped(tex_b, vec2<i32>(sx, pix.y), max_coord);
            return vec4<f32>(cb.rgb, 1.0);
        }
        // 6: SlideRight — B slides in from left pushing A right.
        case 6u: {
            let split = t;
            if (uv.x < split) {
                let sx = i32(floor((uv.x + (1.0 - t)) * dims.x));
                let cb = load_clamped(tex_b, vec2<i32>(sx, pix.y), max_coord);
                return vec4<f32>(cb.rgb, 1.0);
            }
            let sx = i32(floor((uv.x - t) * dims.x));
            let ca = load_clamped(tex_a, vec2<i32>(sx, pix.y), max_coord);
            return vec4<f32>(ca.rgb, 1.0);
        }
        // 0 (default): Dissolve — linear RGB crossfade.
        default: {
            let ca = textureLoad(tex_a, pix, 0);
            let cb = textureLoad(tex_b, pix, 0);
            return vec4<f32>(mix(ca.rgb, cb.rgb, t), 1.0);
        }
    }
}
";

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    //! Evidence: EV-RENDER-CONFORMANCE (T1) — true GPU A/B crossfade dissolve
    //! eliminates the 25% dark-background dip at t = 0.5 and blends RGB linearly.

    use super::{ProgramCompositor, ProgramLayer, ProgramLayerParams};
    use crate::multipass::MultipassRenderer;
    use crate::read_texture_rgba8;

    fn solid_texture(
        renderer: &MultipassRenderer,
        size: (u32, u32),
        rgba: [u8; 4],
    ) -> wgpu::Texture {
        let tex = renderer.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("program-compositor-dissolve-test-src"),
            size: wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let mut bytes = Vec::with_capacity((size.0 * size.1 * 4) as usize);
        for _ in 0..(size.0 * size.1) {
            bytes.extend_from_slice(&rgba);
        }
        renderer.queue().write_texture(
            tex.as_image_copy(),
            &bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(size.0 * 4),
                rows_per_image: Some(size.1),
            },
            wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
        );
        tex
    }

    #[test]
    fn composite_dissolve_mid_blend_preserves_white_brightness_and_mixes_red_blue_to_purple() {
        let Ok(renderer) = MultipassRenderer::new() else {
            return; // headless host without GPU
        };
        let size = (16, 16);
        let mut compositor = ProgramCompositor::new(&renderer);

        let white_a = solid_texture(&renderer, size, [255, 255, 255, 255]);
        let white_b = solid_texture(&renderer, size, [255, 255, 255, 255]);
        let out_white = compositor
            .composite_dissolve(
                &renderer,
                size,
                &[ProgramLayer {
                    source: &white_a,
                    params: ProgramLayerParams::default(),
                }],
                &[ProgramLayer {
                    source: &white_b,
                    params: ProgramLayerParams::default(),
                }],
                0.5,
            )
            .expect("white-to-white dissolve");
        let white_rgba = read_texture_rgba8(&renderer, out_white).expect("readback white dissolve");
        let center = ((size.1 / 2) * size.0 + (size.0 / 2)) as usize * 4;
        assert!(
            white_rgba[center] >= 250
                && white_rgba[center + 1] >= 250
                && white_rgba[center + 2] >= 250
                && white_rgba[center + 3] == 255,
            "white-to-white at t=0.5 must stay bright white (>= 250), got {:?}",
            &white_rgba[center..center + 4]
        );

        let red = solid_texture(&renderer, size, [255, 0, 0, 255]);
        let blue = solid_texture(&renderer, size, [0, 0, 255, 255]);
        let out_purple = compositor
            .composite_dissolve(
                &renderer,
                size,
                &[ProgramLayer {
                    source: &red,
                    params: ProgramLayerParams::default(),
                }],
                &[ProgramLayer {
                    source: &blue,
                    params: ProgramLayerParams::default(),
                }],
                0.5,
            )
            .expect("red-to-blue dissolve");
        let purple_rgba =
            read_texture_rgba8(&renderer, out_purple).expect("readback purple dissolve");
        let px = &purple_rgba[center..center + 4];
        assert!(
            (126..=129).contains(&px[0])
                && px[1] <= 1
                && (126..=129).contains(&px[2])
                && px[3] == 255,
            "red-to-blue at t=0.5 must be purple (~128, 0, 128), got {px:?}"
        );

        // Endpoints t <= 0.0 and t >= 1.0 composite outgoing / incoming directly.
        let out_zero = compositor
            .composite_dissolve(
                &renderer,
                size,
                &[ProgramLayer {
                    source: &red,
                    params: ProgramLayerParams::default(),
                }],
                &[ProgramLayer {
                    source: &blue,
                    params: ProgramLayerParams::default(),
                }],
                0.0,
            )
            .expect("t=0 dissolve");
        let zero_rgba = read_texture_rgba8(&renderer, out_zero).expect("readback t=0");
        assert_eq!(&zero_rgba[center..center + 4], &[255, 0, 0, 255]);

        let out_one = compositor
            .composite_dissolve(
                &renderer,
                size,
                &[ProgramLayer {
                    source: &red,
                    params: ProgramLayerParams::default(),
                }],
                &[ProgramLayer {
                    source: &blue,
                    params: ProgramLayerParams::default(),
                }],
                1.0,
            )
            .expect("t=1 dissolve");
        let one_rgba = read_texture_rgba8(&renderer, out_one).expect("readback t=1");
        assert_eq!(&one_rgba[center..center + 4], &[0, 0, 255, 255]);
    }

    #[test]
    fn transition_mode_from_name_parses_all_variants() {
        use super::TransitionMode;
        assert_eq!(
            TransitionMode::from_name("dissolve"),
            Some(TransitionMode::Dissolve)
        );
        assert_eq!(
            TransitionMode::from_name("wipe-left"),
            Some(TransitionMode::WipeLeft)
        );
        assert_eq!(
            TransitionMode::from_name("WIPE_RIGHT"),
            Some(TransitionMode::WipeRight)
        );
        assert_eq!(
            TransitionMode::from_name("wipe-up"),
            Some(TransitionMode::WipeUp)
        );
        assert_eq!(
            TransitionMode::from_name("wipe-down"),
            Some(TransitionMode::WipeDown)
        );
        assert_eq!(
            TransitionMode::from_name("slide-left"),
            Some(TransitionMode::SlideLeft)
        );
        assert_eq!(
            TransitionMode::from_name("slide_right"),
            Some(TransitionMode::SlideRight)
        );
        assert_eq!(TransitionMode::from_name("unknown-mode"), None);
    }

    #[test]
    fn composite_transition_wipe_and_slide_differ_from_dissolve_and_match_halves() {
        use super::TransitionMode;
        let Ok(renderer) = MultipassRenderer::new() else {
            return; // headless host without GPU
        };
        let size = (32, 32);
        let mut compositor = ProgramCompositor::new(&renderer);
        let red = solid_texture(&renderer, size, [255, 0, 0, 255]);
        let blue = solid_texture(&renderer, size, [0, 0, 255, 255]);
        let layer_a = [ProgramLayer {
            source: &red,
            params: ProgramLayerParams::default(),
        }];
        let layer_b = [ProgramLayer {
            source: &blue,
            params: ProgramLayerParams::default(),
        }];
        let px_at = |buf: &[u8], x: u32, y: u32| -> [u8; 4] {
            let idx = (y * size.0 + x) as usize * 4;
            [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]]
        };

        // Dissolve baseline at t = 0.5: both left and right halves are purple.
        let dissolve_out = compositor
            .composite_transition(
                &renderer,
                size,
                &layer_a,
                &layer_b,
                0.5,
                TransitionMode::Dissolve,
            )
            .expect("dissolve");
        let dissolve_rgba = read_texture_rgba8(&renderer, dissolve_out).expect("readback dissolve");

        // WipeLeft at t = 0.5: left quarter is B (blue), right quarter is A (red).
        let wipe_left_out = compositor
            .composite_transition(
                &renderer,
                size,
                &layer_a,
                &layer_b,
                0.5,
                TransitionMode::WipeLeft,
            )
            .expect("wipe-left");
        let wipe_left_rgba =
            read_texture_rgba8(&renderer, wipe_left_out).expect("readback wipe-left");
        assert_ne!(wipe_left_rgba, dissolve_rgba);
        assert_eq!(px_at(&wipe_left_rgba, 4, 16), [0, 0, 255, 255]);
        assert_eq!(px_at(&wipe_left_rgba, 27, 16), [255, 0, 0, 255]);

        // WipeRight at t = 0.5: left quarter is A (red), right quarter is B (blue).
        let wipe_right_out = compositor
            .composite_transition(
                &renderer,
                size,
                &layer_a,
                &layer_b,
                0.5,
                TransitionMode::WipeRight,
            )
            .expect("wipe-right");
        let wipe_right_rgba =
            read_texture_rgba8(&renderer, wipe_right_out).expect("readback wipe-right");
        assert_eq!(px_at(&wipe_right_rgba, 4, 16), [255, 0, 0, 255]);
        assert_eq!(px_at(&wipe_right_rgba, 27, 16), [0, 0, 255, 255]);

        // WipeUp at t = 0.5: bottom quarter is B (blue), top quarter is A (red).
        let wipe_up_out = compositor
            .composite_transition(
                &renderer,
                size,
                &layer_a,
                &layer_b,
                0.5,
                TransitionMode::WipeUp,
            )
            .expect("wipe-up");
        let wipe_up_rgba = read_texture_rgba8(&renderer, wipe_up_out).expect("readback wipe-up");
        assert_eq!(px_at(&wipe_up_rgba, 16, 4), [255, 0, 0, 255]);
        assert_eq!(px_at(&wipe_up_rgba, 16, 27), [0, 0, 255, 255]);

        // WipeDown at t = 0.5: top quarter is B (blue), bottom quarter is A (red).
        let wipe_down_out = compositor
            .composite_transition(
                &renderer,
                size,
                &layer_a,
                &layer_b,
                0.5,
                TransitionMode::WipeDown,
            )
            .expect("wipe-down");
        let wipe_down_rgba =
            read_texture_rgba8(&renderer, wipe_down_out).expect("readback wipe-down");
        assert_eq!(px_at(&wipe_down_rgba, 16, 4), [0, 0, 255, 255]);
        assert_eq!(px_at(&wipe_down_rgba, 16, 27), [255, 0, 0, 255]);

        // SlideLeft at t = 0.5: B slides in from right pushing A left ->
        // left quarter is A (red), right quarter is B (blue).
        let slide_left_out = compositor
            .composite_transition(
                &renderer,
                size,
                &layer_a,
                &layer_b,
                0.5,
                TransitionMode::SlideLeft,
            )
            .expect("slide-left");
        let slide_left_rgba =
            read_texture_rgba8(&renderer, slide_left_out).expect("readback slide-left");
        assert_ne!(slide_left_rgba, dissolve_rgba);
        assert_eq!(px_at(&slide_left_rgba, 4, 16), [255, 0, 0, 255]);
        assert_eq!(px_at(&slide_left_rgba, 27, 16), [0, 0, 255, 255]);

        // SlideRight at t = 0.5: B slides in from left pushing A right ->
        // left quarter is B (blue), right quarter is A (red).
        let slide_right_out = compositor
            .composite_transition(
                &renderer,
                size,
                &layer_a,
                &layer_b,
                0.5,
                TransitionMode::SlideRight,
            )
            .expect("slide-right");
        let slide_right_rgba =
            read_texture_rgba8(&renderer, slide_right_out).expect("readback slide-right");
        assert_eq!(px_at(&slide_right_rgba, 4, 16), [0, 0, 255, 255]);
        assert_eq!(px_at(&slide_right_rgba, 27, 16), [255, 0, 0, 255]);
    }
}
