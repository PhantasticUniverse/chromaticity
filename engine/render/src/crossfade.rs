// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

#![forbid(unsafe_code)]

//! GPU crossfade between two scene frames (milestone 4a).
//!
//! [`CrossfadePass`] blends an outgoing and an incoming frame of the same
//! size into its own `Rgba8Unorm` texture: `out = mix(from, to, t)` per
//! channel, reading both sources by pixel coordinate (`textureLoad`, no
//! sampling). Unlike [`crate::composition::compose_transition_frame_gpu`]
//! (a one-shot that compiles and reads back on every call) the pipeline,
//! uniform buffer and target are built once and reused, and the result
//! stays on the GPU for the Meta pass, a readback or a window surface.
//! [`crossfade_cpu`] is the reference the GPU pass is tested against.

use std::borrow::Cow;

use crate::multipass::MultipassRenderer;
use crate::single_pass::RenderError;

/// WGSL for the crossfade: two pixel-addressed sources, one blend factor.
pub const CROSSFADE_WGSL: &str = r"
struct Params { t: vec4<f32> };

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var from_tex: texture_2d<f32>;
@group(0) @binding(2) var to_tex: texture_2d<f32>;

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let x = f32((i << 1u) & 2u);
    let y = f32(i & 2u);
    return vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
}

@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let p = vec2<u32>(u32(pos.x), u32(pos.y));
    let a = textureLoad(from_tex, p, 0);
    let b = textureLoad(to_tex, p, 0);
    return mix(a, b, params.t.x);
}
";

/// CPU reference: `mix(from, to, t)` per 8-bit channel, rounded.
#[must_use]
pub fn crossfade_cpu(from: &[u8], to: &[u8], t: f32) -> Vec<u8> {
    let t = t.clamp(0.0, 1.0);
    from.iter()
        .zip(to)
        .map(|(&a, &b)| {
            let v = f32::from(a) + (f32::from(b) - f32::from(a)) * t;
            v.round().clamp(0.0, 255.0) as u8
        })
        .collect()
}

/// Cached GPU crossfade. See the module docs.
#[derive(Debug)]
pub struct CrossfadePass {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    uniform: wgpu::Buffer,
    target: Option<wgpu::Texture>,
}

impl CrossfadePass {
    /// Compile the pass on `device`.
    #[must_use]
    pub fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("chromaticity-render crossfade wgsl"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(CROSSFADE_WGSL)),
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
            label: Some("chromaticity-render crossfade bgl"),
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
                texture_entry(1),
                texture_entry(2),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("chromaticity-render crossfade pipeline layout"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("chromaticity-render crossfade pipeline"),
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
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("chromaticity-render crossfade uniforms"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            pipeline,
            layout,
            uniform,
            target: None,
        }
    }

    /// Blend `from` → `to` at `t` (0 = all `from`, 1 = all `to`) into this
    /// pass's `Rgba8Unorm` target and return it. Both sources must be the
    /// same size and float-sampled with `TEXTURE_BINDING`; the target is
    /// (re)allocated to that size and has `TEXTURE_BINDING | COPY_SRC`, so
    /// it can feed the Meta pass, a readback or a surface draw.
    ///
    /// # Errors
    ///
    /// [`RenderError::TargetSizeInvalid`] when the sources differ in size.
    pub fn blend(
        &mut self,
        renderer: &MultipassRenderer,
        from: &wgpu::Texture,
        to: &wgpu::Texture,
        t: f32,
    ) -> Result<&wgpu::Texture, RenderError> {
        let size = (from.width(), from.height());
        if (to.width(), to.height()) != size {
            return Err(RenderError::TargetSizeInvalid((to.width(), to.height())));
        }
        let device = renderer.device();
        let queue = renderer.queue();
        let target = match self.target.take() {
            Some(t) if (t.width(), t.height()) == size => t,
            _ => device.create_texture(&wgpu::TextureDescriptor {
                label: Some("chromaticity-render crossfade target"),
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
            }),
        };
        let t = if t.is_finite() {
            t.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let mut params = [0_u8; 16];
        params[..4].copy_from_slice(&t.to_le_bytes());
        queue.write_buffer(&self.uniform, 0, &params);
        let from_view = from.create_view(&wgpu::TextureViewDescriptor::default());
        let to_view = to.create_view(&wgpu::TextureViewDescriptor::default());
        let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("chromaticity-render crossfade bind group"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&from_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&to_view),
                },
            ],
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("chromaticity-render crossfade encoder"),
        });
        {
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("chromaticity-render crossfade pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target_view,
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
        queue.submit(Some(encoder.finish()));
        Ok(&*self.target.insert(target))
    }
}

/// Read an `Rgba8Unorm` texture back as tightly packed RGBA8 bytes.
///
/// # Errors
///
/// Readback / map failures from the renderer.
pub fn read_texture_rgba8(
    renderer: &MultipassRenderer,
    texture: &wgpu::Texture,
) -> Result<Vec<u8>, RenderError> {
    crate::multipass::readback_texture_to_bytes(renderer.device(), renderer.queue(), texture)
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod tests {
    //! Evidence: EV-RENDER-CONFORMANCE (T1) — milestone 4a GPU crossfade
    //! matches the CPU lerp within one 8-bit step at every tested blend
    //! factor, with exact endpoints.

    use super::*;

    fn upload(renderer: &MultipassRenderer, size: (u32, u32), rgba: &[u8]) -> wgpu::Texture {
        let device = renderer.device();
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("crossfade test source"),
            size: wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        renderer.queue().write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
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
    fn gpu_crossfade_matches_the_cpu_lerp() {
        let Ok(renderer) = MultipassRenderer::new() else {
            eprintln!("no GPU adapter; skipping");
            return;
        };
        let size = (37_u32, 23_u32);
        let n = (size.0 * size.1) as usize;
        let from: Vec<u8> = (0..n * 4).map(|i| ((i * 37) % 256) as u8).collect();
        let to: Vec<u8> = (0..n * 4).map(|i| ((i * 91 + 13) % 256) as u8).collect();
        let a = upload(&renderer, size, &from);
        let b = upload(&renderer, size, &to);
        let mut pass = CrossfadePass::new(renderer.device());
        for t in [0.0_f32, 0.25, 0.5, 0.731, 1.0] {
            let out = pass.blend(&renderer, &a, &b, t).unwrap();
            let gpu = read_texture_rgba8(&renderer, out).unwrap();
            let cpu = crossfade_cpu(&from, &to, t);
            let worst = gpu
                .iter()
                .zip(&cpu)
                .map(|(g, c)| g.abs_diff(*c))
                .max()
                .unwrap();
            assert!(worst <= 1, "t={t}: worst difference {worst}");
            if t == 0.0 {
                assert_eq!(gpu, from, "t=0 is exactly the outgoing frame");
            }
            if t == 1.0 {
                assert_eq!(gpu, to, "t=1 is exactly the incoming frame");
            }
        }
    }

    #[test]
    fn mismatched_sizes_are_rejected() {
        let Ok(renderer) = MultipassRenderer::new() else {
            return;
        };
        let a = upload(&renderer, (4, 4), &[0; 64]);
        let b = upload(&renderer, (4, 2), &[0; 32]);
        let mut pass = CrossfadePass::new(renderer.device());
        assert!(pass.blend(&renderer, &a, &b, 0.5).is_err());
    }
}
