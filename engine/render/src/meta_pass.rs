// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Meta Controls colour and mirror post-pass (milestone 1a).
//!
//! The Perform view's Meta Controls (invert, brightness, gamma, contrast,
//! hue, saturation, vertical / horizontal mirror, limit colours) apply to
//! the finished scene frame. They used to run on the CPU over the read-back
//! RGBA8 bytes. [`MetaPostPass`] runs the same maths as a fullscreen
//! fragment pass on the GPU, so the shell reads back once (and a future
//! swapchain path can encode straight into the presented view).
//!
//! [`apply_meta_color_pass`] keeps the CPU implementation as the reference
//! oracle. Both paths consume one [`ResolvedMeta`], so clamps, the `1e-3`
//! skip thresholds, inverse gamma and the hue rotation's sin / cos are
//! computed once and cannot drift between them. The GPU output may differ
//! from the oracle by at most one 8-bit step per channel (float-to-unorm
//! rounding and transcendental precision).
//!
//! Pixel addressing: the pass indexes the source with the fragment's pixel
//! coordinate (`textureLoad`), not a UV, so there is no filtering and no
//! Y-flip; texture row 0 is read-back row 0, matching the CPU byte order.

use std::borrow::Cow;

use bytemuck::{Pod, Zeroable};

use crate::multipass::{MultipassRenderer, readback_texture_to_bytes};
use crate::single_pass::RenderError;

/// Live Meta Controls colour and mirror state (`ControlId(1000+)` in the
/// shell; `META_CONTROL_ID_BASE` in `src/lib/data/perform-fixtures.ts`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MetaColorConfig {
    /// Invert RGB.
    pub invert: bool,
    /// Additive brightness offset (`-1..=1`).
    pub brightness: f32,
    /// Display gamma (clamped to `0.1..=4`); `1` is identity.
    pub gamma: f32,
    /// Contrast around mid-grey (clamped to `0..=3`); `1` is identity.
    pub contrast: f32,
    /// Hue rotation in turns; `0` is identity.
    pub hue_offset: f32,
    /// Saturation (clamped to `0..=2.5`); `1` is identity.
    pub saturation: f32,
    /// Copy the top half onto the bottom half, mirrored.
    pub vert_mirror: bool,
    /// Copy the left half onto the right half, mirrored.
    pub hor_mirror: bool,
    /// Map luma onto a two-colour palette.
    pub limit_colors: bool,
}

impl Default for MetaColorConfig {
    fn default() -> Self {
        Self {
            invert: false,
            brightness: 0.0,
            gamma: 1.0,
            contrast: 1.0,
            hue_offset: 0.0,
            saturation: 1.0,
            vert_mirror: false,
            hor_mirror: false,
            limit_colors: false,
        }
    }
}

impl MetaColorConfig {
    /// `true` when every control is at (or within `1e-3` of) identity, so
    /// the pass can be skipped and the frame bytes stay untouched.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        !self.invert
            && !self.vert_mirror
            && !self.hor_mirror
            && !self.limit_colors
            && self.brightness.abs() < 1e-3
            && (self.gamma - 1.0).abs() < 1e-3
            && (self.contrast - 1.0).abs() < 1e-3
            && self.hue_offset.abs() < 1e-3
            && (self.saturation - 1.0).abs() < 1e-3
    }

    /// Clamp, threshold and precompute everything both passes need.
    #[must_use]
    pub fn resolve(&self) -> ResolvedMeta {
        let inv_gamma = 1.0 / self.gamma.clamp(0.1, 4.0);
        let saturation = self.saturation.clamp(0.0, 2.5);
        let hue_rad = self.hue_offset * std::f32::consts::TAU;
        ResolvedMeta {
            contrast: self.contrast.clamp(0.0, 3.0),
            brightness: self.brightness,
            inv_gamma,
            apply_gamma: (inv_gamma - 1.0).abs() >= 1e-3,
            saturation,
            apply_saturation: (saturation - 1.0).abs() >= 1e-3,
            cos_h: hue_rad.cos(),
            sin_h: hue_rad.sin(),
            apply_hue: self.hue_offset.abs() >= 1e-3,
            limit_colors: self.limit_colors,
            invert: self.invert,
            hor_mirror: self.hor_mirror,
            vert_mirror: self.vert_mirror,
        }
    }
}

/// [`MetaColorConfig`] after clamping and precomputation; the single input
/// of both [`apply_meta_color_pass`] and [`MetaPostPass`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedMeta {
    /// Clamped contrast.
    pub contrast: f32,
    /// Brightness offset.
    pub brightness: f32,
    /// `1 / clamped gamma`.
    pub inv_gamma: f32,
    /// Whether the gamma curve is applied.
    pub apply_gamma: bool,
    /// Clamped saturation.
    pub saturation: f32,
    /// Whether saturation is applied.
    pub apply_saturation: bool,
    /// `cos` of the hue rotation angle.
    pub cos_h: f32,
    /// `sin` of the hue rotation angle.
    pub sin_h: f32,
    /// Whether hue rotation is applied.
    pub apply_hue: bool,
    /// Whether the two-colour palette is applied.
    pub limit_colors: bool,
    /// Whether RGB is inverted.
    pub invert: bool,
    /// Whether the left half is mirrored onto the right.
    pub hor_mirror: bool,
    /// Whether the top half is mirrored onto the bottom.
    pub vert_mirror: bool,
}

/// Source column for output column `x` of a `w`-wide frame under the
/// horizontal mirror (the left half is copied, reversed, onto the right;
/// an odd middle column is untouched).
const fn mirror_index(x: usize, len: usize, enabled: bool) -> usize {
    if enabled && x >= len - len / 2 {
        len - 1 - x
    } else {
        x
    }
}

/// Apply the resolved colour maths to one normalised RGB triple.
fn shade(meta: &ResolvedMeta, rgb: [f32; 3]) -> [f32; 3] {
    let [mut r, mut g, mut b] =
        rgb.map(|c| ((c - 0.5) * meta.contrast + 0.5 + meta.brightness).clamp(0.0, 1.0));
    if meta.apply_gamma {
        r = r.powf(meta.inv_gamma);
        g = g.powf(meta.inv_gamma);
        b = b.powf(meta.inv_gamma);
    }
    if meta.apply_saturation {
        let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        r = (luma + (r - luma) * meta.saturation).clamp(0.0, 1.0);
        g = (luma + (g - luma) * meta.saturation).clamp(0.0, 1.0);
        b = (luma + (b - luma) * meta.saturation).clamp(0.0, 1.0);
    }
    if meta.apply_hue {
        let (c, s) = (meta.cos_h, meta.sin_h);
        let k = 1.0 / 3.0_f32;
        let s3 = (1.0 / 3.0_f32).sqrt();
        let nr =
            r * (c + (1.0 - c) * k) + g * (k * (1.0 - c) - s3 * s) + b * (k * (1.0 - c) + s3 * s);
        let ng =
            r * (k * (1.0 - c) + s3 * s) + g * (c + k * (1.0 - c)) + b * (k * (1.0 - c) - s3 * s);
        let nb =
            r * (k * (1.0 - c) - s3 * s) + g * (k * (1.0 - c) + s3 * s) + b * (c + k * (1.0 - c));
        r = nr.clamp(0.0, 1.0);
        g = ng.clamp(0.0, 1.0);
        b = nb.clamp(0.0, 1.0);
    }
    if meta.limit_colors {
        let luma = (0.2126 * r + 0.7152 * g + 0.0722 * b).clamp(0.0, 1.0);
        // Duotone gradient between the low (hex ff4d5e) and high (hex ffb64d)
        // palette anchors.
        r = 1.0;
        g = 0.302 + luma * (0.714 - 0.302);
        b = 0.369 + luma * (0.302 - 0.369);
    }
    if meta.invert {
        r = 1.0 - r;
        g = 1.0 - g;
        b = 1.0 - b;
    }
    [r, g, b]
}

/// CPU reference: apply the Meta Controls in place on a tightly packed
/// RGBA8 frame. Alpha passes through (mirrored with its pixel). Does
/// nothing for an identity config or a buffer shorter than the frame.
pub fn apply_meta_color_pass(pixels: &mut [u8], width: u32, height: u32, meta: &MetaColorConfig) {
    if meta.is_identity() {
        return;
    }
    let (w, h) = (width as usize, height as usize);
    let len = w.saturating_mul(h).saturating_mul(4);
    if w == 0 || h == 0 || pixels.len() < len {
        return;
    }
    let resolved = meta.resolve();
    let source = if resolved.hor_mirror || resolved.vert_mirror {
        Some(pixels[..len].to_vec())
    } else {
        None
    };
    for y in 0..h {
        let sy = mirror_index(y, h, resolved.vert_mirror);
        for x in 0..w {
            let sx = mirror_index(x, w, resolved.hor_mirror);
            let dst = (y * w + x) * 4;
            let src = (sy * w + sx) * 4;
            let texel: [u8; 4] = match &source {
                Some(s) => [s[src], s[src + 1], s[src + 2], s[src + 3]],
                None => [
                    pixels[dst],
                    pixels[dst + 1],
                    pixels[dst + 2],
                    pixels[dst + 3],
                ],
            };
            let rgb = shade(
                &resolved,
                [texel[0], texel[1], texel[2]].map(|c| f32::from(c) / 255.0),
            );
            for (i, c) in rgb.iter().enumerate() {
                pixels[dst + i] = (c.clamp(0.0, 1.0) * 255.0).round() as u8;
            }
            pixels[dst + 3] = texel[3];
        }
    }
}

/// Largest rectangle with `src`'s aspect ratio that fits in `dst`,
/// centred, as `[x, y, width, height]` in destination pixels. Equal sizes
/// give the whole destination.
#[must_use]
pub fn fit_rect(src: (u32, u32), dst: (u32, u32)) -> [u32; 4] {
    if src.0 == 0 || src.1 == 0 || dst.0 == 0 || dst.1 == 0 {
        return [0, 0, dst.0, dst.1];
    }
    // Compare src.w / src.h with dst.w / dst.h without floats.
    let (sw, sh, dw, dh) = (
        u64::from(src.0),
        u64::from(src.1),
        u64::from(dst.0),
        u64::from(dst.1),
    );
    let (w, h) = if sw * dh >= dw * sh {
        (dw, (dw * sh / sw).max(1))
    } else {
        ((dh * sw / sh).max(1), dh)
    };
    let x = (dw - w) / 2;
    let y = (dh - h) / 2;
    [x as u32, y as u32, w as u32, h as u32]
}

/// Uniform block for [`META_PASS_WGSL`]; field order matches the shader.
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
#[repr(C)]
struct MetaParams {
    /// contrast, brightness, inv_gamma, saturation
    tone: [f32; 4],
    /// cos_h, sin_h, 0, 0
    hue: [f32; 4],
    /// apply_gamma, apply_saturation, apply_hue, limit_colors
    flags: [u32; 4],
    /// invert, hor_mirror, vert_mirror, 0
    flags2: [u32; 4],
    /// Destination rectangle the source fills: x, y, width, height in
    /// destination pixels. Outside it the pass writes opaque black.
    dst_rect: [u32; 4],
}

impl MetaParams {
    fn from_resolved(m: &ResolvedMeta, dst_rect: [u32; 4]) -> Self {
        Self {
            tone: [m.contrast, m.brightness, m.inv_gamma, m.saturation],
            hue: [m.cos_h, m.sin_h, 0.0, 0.0],
            flags: [
                u32::from(m.apply_gamma),
                u32::from(m.apply_saturation),
                u32::from(m.apply_hue),
                u32::from(m.limit_colors),
            ],
            flags2: [
                u32::from(m.invert),
                u32::from(m.hor_mirror),
                u32::from(m.vert_mirror),
                0,
            ],
            dst_rect,
        }
    }
}

/// WGSL for the meta post-pass. Mirrors [`shade`] and [`mirror_index`]
/// line for line.
pub const META_PASS_WGSL: &str = r"
struct MetaParams {
    tone: vec4<f32>,
    hue: vec4<f32>,
    flags: vec4<u32>,
    flags2: vec4<u32>,
    dst_rect: vec4<u32>,
};

@group(0) @binding(0) var<uniform> params: MetaParams;
@group(0) @binding(1) var src: texture_2d<f32>;

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let x = f32((i << 1u) & 2u);
    let y = f32(i & 2u);
    return vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
}

fn mirror_index(x: u32, len: u32, enabled: bool) -> u32 {
    if (enabled && x >= len - len / 2u) {
        return len - 1u - x;
    }
    return x;
}

@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let size = textureDimensions(src);
    // Map the destination pixel into the source (nearest; exact 1:1 when
    // the rectangle is the source size at the origin), then mirror in
    // source pixels.
    let rect = params.dst_rect;
    let rel = pos.xy - vec2<f32>(f32(rect.x), f32(rect.y));
    if (rel.x < 0.0 || rel.y < 0.0 || rel.x >= f32(rect.z) || rel.y >= f32(rect.w)) {
        return vec4<f32>(0.0, 0.0, 0.0, 1.0);
    }
    let scaled = rel * vec2<f32>(f32(size.x), f32(size.y)) / vec2<f32>(f32(rect.z), f32(rect.w));
    let sx = min(u32(scaled.x), size.x - 1u);
    let sy = min(u32(scaled.y), size.y - 1u);
    let x = mirror_index(sx, size.x, params.flags2.y != 0u);
    let y = mirror_index(sy, size.y, params.flags2.z != 0u);
    let texel = textureLoad(src, vec2<u32>(x, y), 0);

    let contrast = params.tone.x;
    let brightness = params.tone.y;
    var c = clamp((texel.rgb - vec3<f32>(0.5)) * contrast + vec3<f32>(0.5 + brightness),
                  vec3<f32>(0.0), vec3<f32>(1.0));

    if (params.flags.x != 0u) {
        // pow(0, g) is 0 on the CPU; WGSL leaves pow(0, g) undefined.
        let p = pow(max(c, vec3<f32>(1e-30)), vec3<f32>(params.tone.z));
        c = select(p, vec3<f32>(0.0), c <= vec3<f32>(0.0));
    }
    if (params.flags.y != 0u) {
        let luma = dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
        c = clamp(vec3<f32>(luma) + (c - vec3<f32>(luma)) * params.tone.w,
                  vec3<f32>(0.0), vec3<f32>(1.0));
    }
    if (params.flags.z != 0u) {
        let ch = params.hue.x;
        let sh = params.hue.y;
        let k = 1.0 / 3.0;
        let s3 = sqrt(1.0 / 3.0);
        let a = ch + (1.0 - ch) * k;
        let b = k * (1.0 - ch) - s3 * sh;
        let d = k * (1.0 - ch) + s3 * sh;
        let n = vec3<f32>(
            c.r * a + c.g * b + c.b * d,
            c.r * d + c.g * a + c.b * b,
            c.r * b + c.g * d + c.b * a,
        );
        c = clamp(n, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    if (params.flags.w != 0u) {
        let luma = clamp(dot(c, vec3<f32>(0.2126, 0.7152, 0.0722)), 0.0, 1.0);
        c = vec3<f32>(1.0, 0.302 + luma * (0.714 - 0.302), 0.369 + luma * (0.302 - 0.369));
    }
    if (params.flags2.x != 0u) {
        c = vec3<f32>(1.0) - c;
    }
    return vec4<f32>(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), texel.a);
}
";

/// GPU Meta Controls post-pass: source texture → destination view.
///
/// The pipeline is built for one destination format (the readback path
/// uses `Rgba8Unorm`; a swapchain would pass its surface format). The
/// source may be any float-sampled 2D texture with `TEXTURE_BINDING`.
#[derive(Debug)]
pub struct MetaPostPass {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    uniform: wgpu::Buffer,
    target_format: wgpu::TextureFormat,
    /// Cached `Rgba8Unorm` destination for [`MetaPostPass::apply_and_read`].
    readback_target: Option<wgpu::Texture>,
}

impl MetaPostPass {
    /// Compile the pass for destination `target_format`.
    #[must_use]
    pub fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("chromaticity-render meta_pass wgsl"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(META_PASS_WGSL)),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("chromaticity-render meta_pass bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("chromaticity-render meta_pass pipeline layout"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("chromaticity-render meta_pass pipeline"),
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
                    format: target_format,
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
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("chromaticity-render meta_pass uniforms"),
            size: std::mem::size_of::<MetaParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            pipeline,
            layout,
            uniform,
            target_format,
            readback_target: None,
        }
    }

    /// Destination format the pipeline was built for.
    #[must_use]
    pub fn target_format(&self) -> wgpu::TextureFormat {
        self.target_format
    }

    /// Record the pass into `encoder`: read `src` (`src_size` pixels) and
    /// write `dst` (`dst_size` pixels, this pass's target format). The
    /// source is scaled to fit inside the destination, keeping its aspect
    /// ratio and centring it; the bars are opaque black. Equal sizes give
    /// an exact 1:1 copy through the colour maths.
    #[allow(clippy::too_many_arguments)]
    pub fn encode(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        src: &wgpu::TextureView,
        src_size: (u32, u32),
        dst: &wgpu::TextureView,
        dst_size: (u32, u32),
        meta: &MetaColorConfig,
    ) {
        let params = MetaParams::from_resolved(&meta.resolve(), fit_rect(src_size, dst_size));
        queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&params));
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("chromaticity-render meta_pass bind group"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(src),
                },
            ],
        });
        let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("chromaticity-render meta_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: dst,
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
        rpass.set_pipeline(&self.pipeline);
        rpass.set_bind_group(0, &bind_group, &[]);
        rpass.draw(0..3, 0..1);
    }

    /// [`MetaPostPass::apply_and_read`] on the pass held in `slot`, building
    /// an `Rgba8Unorm` pass there on first use. Lets callers keep the pass
    /// lazily without naming `wgpu` types.
    ///
    /// # Errors
    ///
    /// Same as [`MetaPostPass::apply_and_read`].
    pub fn read_through(
        slot: &mut Option<Self>,
        renderer: &MultipassRenderer,
        src: &wgpu::Texture,
        meta: &MetaColorConfig,
    ) -> Result<Vec<u8>, RenderError> {
        let pass = slot
            .get_or_insert_with(|| Self::new(renderer.device(), wgpu::TextureFormat::Rgba8Unorm));
        pass.apply_and_read(renderer, src, meta)
    }

    /// Run the pass from `src` into a cached `Rgba8Unorm` texture of the
    /// same size and read it back as tightly packed RGBA8 bytes.
    ///
    /// # Errors
    ///
    /// - [`RenderError::TargetSizeInvalid`] — the pass was not built for
    ///   `Rgba8Unorm`, or `src` has a zero dimension.
    /// - [`RenderError::DeviceLoss`] / [`RenderError::BufferMap`] — readback.
    pub fn apply_and_read(
        &mut self,
        renderer: &MultipassRenderer,
        src: &wgpu::Texture,
        meta: &MetaColorConfig,
    ) -> Result<Vec<u8>, RenderError> {
        let size = (src.width(), src.height());
        if size.0 == 0 || size.1 == 0 || self.target_format != wgpu::TextureFormat::Rgba8Unorm {
            return Err(RenderError::TargetSizeInvalid(size));
        }
        let device = renderer.device();
        let queue = renderer.queue();
        let reuse = self
            .readback_target
            .as_ref()
            .is_some_and(|t| (t.width(), t.height()) == size);
        if !reuse {
            self.readback_target = Some(device.create_texture(&wgpu::TextureDescriptor {
                label: Some("chromaticity-render meta_pass readback target"),
                size: wgpu::Extent3d {
                    width: size.0,
                    height: size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            }));
        }
        let Some(dst) = self.readback_target.as_ref() else {
            return Err(RenderError::TargetSizeInvalid(size));
        };
        let src_view = src.create_view(&wgpu::TextureViewDescriptor::default());
        let dst_view = dst.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("chromaticity-render meta_pass encoder"),
        });
        self.encode(
            device,
            queue,
            &mut encoder,
            &src_view,
            size,
            &dst_view,
            size,
            meta,
        );
        queue.submit(Some(encoder.finish()));
        readback_texture_to_bytes(device, queue, dst)
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod meta_pass_tests {
    //! Evidence: EV-RENDER-CONFORMANCE (T1) — milestone 1a GPU Meta Controls
    //! post-pass against the CPU oracle (max 1 LSB per channel), mirror
    //! addressing on odd, asymmetric frames, alpha pass-through.

    use super::*;

    fn try_renderer() -> Option<MultipassRenderer> {
        MultipassRenderer::new().ok()
    }

    /// Odd-sized, asymmetric on both axes, full-range gradient with a
    /// varying alpha, so a Y-flip, an off-by-one mirror or a channel swap
    /// all show.
    fn test_frame(w: u32, h: u32) -> Vec<u8> {
        let mut px = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                px.push(((x * 255) / (w - 1)) as u8);
                px.push(((y * 255) / (h - 1)) as u8);
                px.push(((x * 7 + y * 13) % 256) as u8);
                px.push(((x + 3 * y) % 256) as u8);
            }
        }
        px
    }

    fn upload(renderer: &MultipassRenderer, w: u32, h: u32, bytes: &[u8]) -> wgpu::Texture {
        use wgpu::util::DeviceExt;
        renderer.device().create_texture_with_data(
            renderer.queue(),
            &wgpu::TextureDescriptor {
                label: Some("meta_pass test source"),
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            bytes,
        )
    }

    fn configs() -> Vec<(&'static str, MetaColorConfig)> {
        let d = MetaColorConfig::default();
        vec![
            ("invert", MetaColorConfig { invert: true, ..d }),
            (
                "brightness",
                MetaColorConfig {
                    brightness: 0.2,
                    ..d
                },
            ),
            (
                "brightness_neg",
                MetaColorConfig {
                    brightness: -0.3,
                    ..d
                },
            ),
            ("gamma", MetaColorConfig { gamma: 2.2, ..d }),
            ("gamma_low", MetaColorConfig { gamma: 0.45, ..d }),
            ("contrast", MetaColorConfig { contrast: 1.8, ..d }),
            (
                "hue",
                MetaColorConfig {
                    hue_offset: 0.37,
                    ..d
                },
            ),
            (
                "saturation",
                MetaColorConfig {
                    saturation: 2.0,
                    ..d
                },
            ),
            (
                "desaturate",
                MetaColorConfig {
                    saturation: 0.0,
                    ..d
                },
            ),
            (
                "vert_mirror",
                MetaColorConfig {
                    vert_mirror: true,
                    ..d
                },
            ),
            (
                "hor_mirror",
                MetaColorConfig {
                    hor_mirror: true,
                    ..d
                },
            ),
            (
                "limit_colors",
                MetaColorConfig {
                    limit_colors: true,
                    ..d
                },
            ),
            (
                "everything",
                MetaColorConfig {
                    invert: true,
                    brightness: 0.1,
                    gamma: 1.6,
                    contrast: 1.3,
                    hue_offset: -0.21,
                    saturation: 1.4,
                    vert_mirror: true,
                    hor_mirror: true,
                    limit_colors: false,
                },
            ),
        ]
    }

    /// The shell's pre-milestone-1a CPU pass, copied verbatim, so the
    /// oracle refactor is pinned to change no output byte.
    #[allow(clippy::many_single_char_names)]
    fn legacy_apply(pixels: &mut [u8], width: u32, height: u32, meta: &MetaColorConfig) {
        if meta.is_identity() {
            return;
        }
        let w = width as usize;
        let h = height as usize;
        if w == 0 || h == 0 || pixels.len() < w.saturating_mul(h).saturating_mul(4) {
            return;
        }
        if meta.hor_mirror {
            let half_w = w / 2;
            for y in 0..h {
                let row = y * w * 4;
                for x in 0..half_w {
                    let src = row + x * 4;
                    let dst = row + (w - 1 - x) * 4;
                    pixels[dst] = pixels[src];
                    pixels[dst + 1] = pixels[src + 1];
                    pixels[dst + 2] = pixels[src + 2];
                    pixels[dst + 3] = pixels[src + 3];
                }
            }
        }
        if meta.vert_mirror {
            let half_h = h / 2;
            let row_bytes = w * 4;
            for y in 0..half_h {
                let src_start = y * row_bytes;
                let dst_start = (h - 1 - y) * row_bytes;
                for i in 0..row_bytes {
                    pixels[dst_start + i] = pixels[src_start + i];
                }
            }
        }
        let inv_gamma = 1.0 / meta.gamma.clamp(0.1, 4.0);
        let contrast = meta.contrast.clamp(0.0, 3.0);
        let sat = meta.saturation.clamp(0.0, 2.5);
        let hue_rad = meta.hue_offset * std::f32::consts::TAU;
        let cos_h = hue_rad.cos();
        let sin_h = hue_rad.sin();
        let do_hue = meta.hue_offset.abs() >= 1e-3;

        for px in pixels.chunks_exact_mut(4) {
            let mut r = f32::from(px[0]) / 255.0;
            let mut g = f32::from(px[1]) / 255.0;
            let mut b = f32::from(px[2]) / 255.0;

            r = ((r - 0.5) * contrast + 0.5 + meta.brightness).clamp(0.0, 1.0);
            g = ((g - 0.5) * contrast + 0.5 + meta.brightness).clamp(0.0, 1.0);
            b = ((b - 0.5) * contrast + 0.5 + meta.brightness).clamp(0.0, 1.0);

            if (inv_gamma - 1.0).abs() >= 1e-3 {
                r = r.powf(inv_gamma);
                g = g.powf(inv_gamma);
                b = b.powf(inv_gamma);
            }

            if (sat - 1.0).abs() >= 1e-3 {
                let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                r = (luma + (r - luma) * sat).clamp(0.0, 1.0);
                g = (luma + (g - luma) * sat).clamp(0.0, 1.0);
                b = (luma + (b - luma) * sat).clamp(0.0, 1.0);
            }

            if do_hue {
                let k = 1.0 / 3.0_f32;
                let s3 = (1.0 / 3.0_f32).sqrt();
                let nr = r * (cos_h + (1.0 - cos_h) * k)
                    + g * (k * (1.0 - cos_h) - s3 * sin_h)
                    + b * (k * (1.0 - cos_h) + s3 * sin_h);
                let ng = r * (k * (1.0 - cos_h) + s3 * sin_h)
                    + g * (cos_h + k * (1.0 - cos_h))
                    + b * (k * (1.0 - cos_h) - s3 * sin_h);
                let nb = r * (k * (1.0 - cos_h) - s3 * sin_h)
                    + g * (k * (1.0 - cos_h) + s3 * sin_h)
                    + b * (cos_h + k * (1.0 - cos_h));
                r = nr.clamp(0.0, 1.0);
                g = ng.clamp(0.0, 1.0);
                b = nb.clamp(0.0, 1.0);
            }

            if meta.limit_colors {
                let luma = (0.2126 * r + 0.7152 * g + 0.0722 * b).clamp(0.0, 1.0);
                // Duotone gradient between low (#ff4d5e) and high (#ffb64d) palette anchors.
                r = 1.0;
                g = 0.302 + luma * (0.714 - 0.302);
                b = 0.369 + luma * (0.302 - 0.369);
            }

            if meta.invert {
                r = 1.0 - r;
                g = 1.0 - g;
                b = 1.0 - b;
            }

            px[0] = (r.clamp(0.0, 1.0) * 255.0).round() as u8;
            px[1] = (g.clamp(0.0, 1.0) * 255.0).round() as u8;
            px[2] = (b.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }

    #[test]
    fn oracle_matches_the_previous_cpu_pass_byte_for_byte() {
        for (w, h) in [(37u32, 23u32), (8, 6), (1, 1), (2, 3)] {
            let src = if w > 1 && h > 1 {
                test_frame(w, h)
            } else {
                [200u8, 100, 50, 255].repeat((w * h) as usize)
            };
            for (name, cfg) in configs() {
                let mut new = src.clone();
                let mut old = src.clone();
                apply_meta_color_pass(&mut new, w, h, &cfg);
                legacy_apply(&mut old, w, h, &cfg);
                assert_eq!(new, old, "{name} at {w}x{h}");
            }
        }
    }

    #[test]
    fn identity_config_leaves_cpu_bytes_untouched() {
        let mut px = test_frame(7, 5);
        let before = px.clone();
        apply_meta_color_pass(&mut px, 7, 5, &MetaColorConfig::default());
        assert_eq!(px, before);
    }

    #[test]
    fn cpu_mirrors_copy_left_and_top_halves_keeping_odd_middle() {
        let (w, h) = (5u32, 3u32);
        let src = test_frame(w, h);
        let mut px = src.clone();
        let cfg = MetaColorConfig {
            hor_mirror: true,
            vert_mirror: true,
            ..MetaColorConfig::default()
        };
        apply_meta_color_pass(&mut px, w, h, &cfg);
        let at = |buf: &[u8], x: u32, y: u32| {
            let i = ((y * w + x) * 4) as usize;
            buf[i..i + 4].to_vec()
        };
        // Right half reads the mirrored left half; middle column and top
        // rows read themselves; bottom row reads the top row.
        assert_eq!(at(&px, 4, 0), at(&src, 0, 0));
        assert_eq!(at(&px, 3, 0), at(&src, 1, 0));
        assert_eq!(at(&px, 2, 0), at(&src, 2, 0));
        assert_eq!(at(&px, 0, 1), at(&src, 0, 1));
        assert_eq!(at(&px, 0, 2), at(&src, 0, 0));
        assert_eq!(at(&px, 4, 2), at(&src, 0, 0));
    }

    #[test]
    fn gpu_pass_matches_cpu_oracle_within_one_lsb() {
        let Some(renderer) = try_renderer() else {
            eprintln!("skipping meta_pass gpu/cpu pin: no wgpu adapter");
            return;
        };
        let (w, h) = (37u32, 23u32);
        let src = test_frame(w, h);
        let texture = upload(&renderer, w, h, &src);
        let mut pass = MetaPostPass::new(renderer.device(), wgpu::TextureFormat::Rgba8Unorm);
        for (name, cfg) in configs() {
            let gpu = pass.apply_and_read(&renderer, &texture, &cfg).unwrap();
            let mut cpu = src.clone();
            apply_meta_color_pass(&mut cpu, w, h, &cfg);
            assert_eq!(gpu.len(), cpu.len(), "{name}");
            let mut max_diff = 0u8;
            let mut differing = 0usize;
            for (g, c) in gpu.iter().zip(&cpu) {
                let d = g.abs_diff(*c);
                max_diff = max_diff.max(d);
                differing += usize::from(d > 0);
            }
            eprintln!("meta_pass {name}: max diff {max_diff}, {differing} channel values differ");
            assert!(max_diff <= 1, "{name}: max diff {max_diff} exceeds 1 LSB");
            // Alpha is never shaded, so it must match exactly.
            for (i, (g, c)) in gpu.iter().zip(&cpu).enumerate() {
                if i % 4 == 3 {
                    assert_eq!(g, c, "{name}: alpha differs at byte {i}");
                }
            }
        }
    }

    /// Release-mode cost comparison at 1280x720 with a non-identity config:
    /// old path (readback + CPU pass) against new path (GPU pass + readback).
    /// Run with `cargo test --release -p chromaticity-render --lib
    /// meta_pass_cost -- --ignored --nocapture`.
    #[test]
    #[ignore = "timing measurement; run in release"]
    fn meta_pass_cost() {
        let Some(renderer) = try_renderer() else {
            eprintln!("skipping meta_pass_cost: no wgpu adapter");
            return;
        };
        let (w, h) = (1280u32, 720u32);
        let texture = upload(&renderer, w, h, &test_frame(w, h));
        let cfg = MetaColorConfig {
            gamma: 1.8,
            hue_offset: 0.2,
            saturation: 1.3,
            hor_mirror: true,
            ..MetaColorConfig::default()
        };
        let mut pass = MetaPostPass::new(renderer.device(), wgpu::TextureFormat::Rgba8Unorm);
        let median = |mut v: Vec<f64>| {
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        };
        let time = |f: &mut dyn FnMut()| {
            for _ in 0..5 {
                f();
            }
            median(
                (0..60)
                    .map(|_| {
                        let t = std::time::Instant::now();
                        f();
                        t.elapsed().as_secs_f64() * 1000.0
                    })
                    .collect(),
            )
        };
        let readback_only = time(&mut || {
            readback_texture_to_bytes(renderer.device(), renderer.queue(), &texture).unwrap();
        });
        let old = time(&mut || {
            let mut px =
                readback_texture_to_bytes(renderer.device(), renderer.queue(), &texture).unwrap();
            apply_meta_color_pass(&mut px, w, h, &cfg);
        });
        let new = time(&mut || {
            pass.apply_and_read(&renderer, &texture, &cfg).unwrap();
        });
        let legacy = time(&mut || {
            let mut px =
                readback_texture_to_bytes(renderer.device(), renderer.queue(), &texture).unwrap();
            legacy_apply(&mut px, w, h, &cfg);
        });
        eprintln!(
            "meta_pass_cost 1280x720 median ms: readback only {readback_only:.3}, \
             readback + CPU oracle {old:.3}, readback + previous shell CPU pass {legacy:.3}, \
             GPU meta + readback {new:.3}"
        );
    }
}
