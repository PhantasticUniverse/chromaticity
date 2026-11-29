// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Window-surface presenter for the stage output (milestone 1b).
//!
//! [`SurfacePresenter`] owns a `wgpu::Surface` created from the shared
//! [`MultipassRenderer`]'s instance and device, so a rendered scene texture
//! goes to the window without a CPU readback or an IPC copy. Each frame:
//!
//! 1. [`SurfacePresenter::acquire`] waits for the next swapchain image
//!    (vsync). The presenter holds its own device / queue handles, so call
//!    it *before* taking the lock around the shared renderer; the wait then
//!    never blocks other renders.
//! 2. [`SurfacePresenter::draw_scene`] (Meta Controls + scale-to-fit via
//!    [`MetaPostPass`]) or [`SurfacePresenter::draw_solid`] (blackout,
//!    strobe) records into that image.
//! 3. [`PresentFrame::present`] queues it for display.
//!
//! ## Colour
//!
//! Frames are `Rgba8Unorm` bytes that the webview canvas path shows as
//! sRGB-encoded values. To match it, the pass writes through a *non-sRGB*
//! view of the swapchain image: if the surface only offers an `*Srgb`
//! format, it is configured with that format plus its non-sRGB view
//! format, so the encoded values are not encoded a second time. The
//! CAMetalLayer's colour space is left at wgpu's default; on a wide-gamut
//! (P3) display that may render saturated colours slightly differently
//! from the webview, which colour-manages its canvas. Not yet compared on
//! hardware.
//!
//! ## Threading
//!
//! On macOS the surface must be *created* on the main thread (wgpu-hal
//! attaches a `CAMetalLayer` to the window's view). After creation the
//! presenter is `Send` and can be driven from a render thread.

use crate::meta_pass::{MetaColorConfig, MetaPostPass};
use crate::multipass::MultipassRenderer;
use crate::single_pass::RenderError;

/// A swapchain image acquired for one frame.
#[derive(Debug)]
pub struct PresentFrame {
    texture: wgpu::SurfaceTexture,
    view: wgpu::TextureView,
    size: (u32, u32),
}

impl PresentFrame {
    /// Queue the image for display.
    pub fn present(self) {
        drop(self.view);
        self.texture.present();
    }

    /// Size of the swapchain image in physical pixels.
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        self.size
    }
}

/// Window surface plus the Meta / blit pass that draws into it.
#[derive(Debug)]
pub struct SurfacePresenter {
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    view_format: wgpu::TextureFormat,
    pass: MetaPostPass,
    /// Cached `Rgba8Unorm` texture for [`SurfacePresenter::draw_rgba`].
    upload: Option<wgpu::Texture>,
}

/// Pick the swapchain format and the (non-sRGB) format we render through.
///
/// Prefers a non-sRGB 8-bit format; otherwise an sRGB one viewed as its
/// non-sRGB twin; otherwise the first offered format as-is.
#[must_use]
pub fn choose_formats(
    offered: &[wgpu::TextureFormat],
) -> Option<(wgpu::TextureFormat, wgpu::TextureFormat)> {
    use wgpu::TextureFormat as F;
    for preferred in [F::Bgra8Unorm, F::Rgba8Unorm] {
        if offered.contains(&preferred) {
            return Some((preferred, preferred));
        }
    }
    for srgb in [F::Bgra8UnormSrgb, F::Rgba8UnormSrgb] {
        if offered.contains(&srgb) {
            return Some((srgb, srgb.remove_srgb_suffix()));
        }
    }
    offered.first().map(|f| (*f, *f))
}

impl SurfacePresenter {
    /// Create and configure a surface for `target` at `size` physical
    /// pixels. On macOS call this on the main thread.
    ///
    /// # Errors
    ///
    /// [`RenderError::Surface`] when the surface cannot be created, the
    /// adapter cannot present to it, or `size` is zero.
    pub fn new(
        renderer: &MultipassRenderer,
        target: impl Into<wgpu::SurfaceTarget<'static>>,
        size: (u32, u32),
    ) -> Result<Self, RenderError> {
        if size.0 == 0 || size.1 == 0 {
            return Err(RenderError::Surface(format!("zero surface size {size:?}")));
        }
        let surface = renderer
            .instance()
            .create_surface(target)
            .map_err(|e| RenderError::Surface(format!("create_surface: {e}")))?;
        let caps = surface.get_capabilities(renderer.adapter());
        let (format, view_format) = choose_formats(&caps.formats).ok_or_else(|| {
            RenderError::Surface("the GPU adapter cannot present to this window".into())
        })?;
        let alpha_mode = if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::Opaque) {
            wgpu::CompositeAlphaMode::Opaque
        } else {
            caps.alpha_modes
                .first()
                .copied()
                .unwrap_or(wgpu::CompositeAlphaMode::Auto)
        };
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.0,
            height: size.1,
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: if view_format == format {
                Vec::new()
            } else {
                vec![view_format]
            },
        };
        surface.configure(renderer.device(), &config);
        let pass = MetaPostPass::new(renderer.device(), view_format);
        Ok(Self {
            device: renderer.device().as_ref().clone(),
            queue: renderer.queue().clone(),
            surface,
            config,
            view_format,
            pass,
            upload: None,
        })
    }

    /// Swapchain format and the format frames are written through.
    #[must_use]
    pub fn formats(&self) -> (wgpu::TextureFormat, wgpu::TextureFormat) {
        (self.config.format, self.view_format)
    }

    /// Current configured size in physical pixels.
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    /// Reconfigure for a new window size; a zero size (minimised) is
    /// ignored. Needs no renderer lock.
    pub fn resize(&mut self, size: (u32, u32)) {
        if size.0 == 0 || size.1 == 0 || size == self.size() {
            return;
        }
        self.config.width = size.0;
        self.config.height = size.1;
        self.surface.configure(&self.device, &self.config);
    }

    /// Wait for the next swapchain image. Returns `Ok(None)` when this frame
    /// should be skipped (timeout, occluded, or the surface was outdated /
    /// lost and has been reconfigured).
    ///
    /// # Errors
    ///
    /// [`RenderError::Surface`] when the device is out of memory or the
    /// failure is not recoverable by reconfiguring.
    pub fn acquire(&mut self) -> Result<Option<PresentFrame>, RenderError> {
        match self.surface.get_current_texture() {
            Ok(texture) => {
                if texture.suboptimal {
                    // Still presentable; reconfigure for the next frame.
                    self.surface.configure(&self.device, &self.config);
                }
                let view = texture.texture.create_view(&wgpu::TextureViewDescriptor {
                    format: Some(self.view_format),
                    ..wgpu::TextureViewDescriptor::default()
                });
                let size = (texture.texture.width(), texture.texture.height());
                Ok(Some(PresentFrame {
                    texture,
                    view,
                    size,
                }))
            }
            Err(wgpu::SurfaceError::Timeout | wgpu::SurfaceError::Other) => Ok(None),
            Err(wgpu::SurfaceError::Outdated | wgpu::SurfaceError::Lost) => {
                self.surface.configure(&self.device, &self.config);
                Ok(None)
            }
            Err(wgpu::SurfaceError::OutOfMemory) => Err(RenderError::Surface(
                "out of memory acquiring a frame".into(),
            )),
        }
    }

    /// Draw `src` into `frame` through the Meta Controls, scaled to fit.
    /// `src` must come from the device the presenter was created with.
    pub fn draw_scene(&self, frame: &PresentFrame, src: &wgpu::Texture, meta: &MetaColorConfig) {
        let src_view = src.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("chromaticity-render surface present encoder"),
            });
        self.pass.encode(
            &self.device,
            &self.queue,
            &mut encoder,
            &src_view,
            (src.width(), src.height()),
            &frame.view,
            frame.size,
            meta,
        );
        self.queue.submit(Some(encoder.finish()));
    }

    /// Upload `rgba` (tightly packed RGBA8, `size` pixels, row 0 at the top)
    /// and draw it into `frame` like [`SurfacePresenter::draw_scene`]:
    /// scaled to fit, through `meta`. The upload texture is kept and
    /// reused while the size stays the same. Used for frames made outside
    /// the engine (the Mix program composite, milestone 4b).
    ///
    /// # Errors
    ///
    /// [`RenderError::TargetSizeInvalid`] when `size` is zero or `rgba` is
    /// not `width * height * 4` bytes.
    pub fn draw_rgba(
        &mut self,
        frame: &PresentFrame,
        size: (u32, u32),
        rgba: &[u8],
        meta: &MetaColorConfig,
    ) -> Result<(), RenderError> {
        let (w, h) = size;
        if w == 0 || h == 0 || rgba.len() != (w as usize) * (h as usize) * 4 {
            return Err(RenderError::TargetSizeInvalid(size));
        }
        let texture = match self.upload.take() {
            Some(t) if (t.width(), t.height()) == size => t,
            _ => self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("chromaticity-render surface upload"),
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            }),
        };
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        self.draw_scene(frame, &texture, meta);
        self.upload = Some(texture);
        Ok(())
    }

    /// Fill `frame` with a solid colour (blackout, strobe, no scene).
    pub fn draw_solid(&self, frame: &PresentFrame, rgba: [f64; 4]) {
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("chromaticity-render surface clear encoder"),
            });
        encode_clear(&mut encoder, &frame.view, rgba);
        self.queue.submit(Some(encoder.finish()));
    }
}

/// Record a clear of `view` to `rgba`.
pub fn encode_clear(encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, rgba: [f64; 4]) {
    let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("chromaticity-render solid clear"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color {
                    r: rgba[0],
                    g: rgba[1],
                    b: rgba[2],
                    a: rgba[3],
                }),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
    });
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod surface_tests {
    //! Evidence: EV-RENDER-CONFORMANCE (T1) — milestone 1b present step:
    //! format choice, letterbox geometry, and the scaled Meta pass drawn
    //! into an offscreen target in the swapchain view format at a size
    //! different from the source, checked against the CPU oracle.

    use super::*;
    use crate::meta_pass::{apply_meta_color_pass, fit_rect};
    use crate::multipass::readback_texture_to_bytes;
    use wgpu::TextureFormat as F;

    #[test]
    fn prefers_non_srgb_and_views_srgb_as_unorm() {
        assert_eq!(
            choose_formats(&[F::Bgra8UnormSrgb, F::Bgra8Unorm]),
            Some((F::Bgra8Unorm, F::Bgra8Unorm))
        );
        assert_eq!(
            choose_formats(&[F::Bgra8UnormSrgb, F::Rgba16Float]),
            Some((F::Bgra8UnormSrgb, F::Bgra8Unorm))
        );
        assert_eq!(choose_formats(&[]), None);
    }

    #[test]
    fn fit_rect_letterboxes_and_pillarboxes() {
        assert_eq!(fit_rect((1920, 1080), (1920, 1080)), [0, 0, 1920, 1080]);
        // 16:9 into 16:10 → bars top and bottom.
        assert_eq!(fit_rect((1280, 720), (2880, 1800)), [0, 90, 2880, 1620]);
        // 16:9 into 4:3 → bars top and bottom.
        assert_eq!(fit_rect((1600, 900), (1024, 768)), [0, 96, 1024, 576]);
        // 4:3 into 16:9 → bars left and right.
        assert_eq!(fit_rect((800, 600), (1920, 1080)), [240, 0, 1440, 1080]);
    }

    fn try_renderer() -> Option<MultipassRenderer> {
        MultipassRenderer::new().ok()
    }

    fn texture(
        renderer: &MultipassRenderer,
        size: (u32, u32),
        format: F,
        usage: wgpu::TextureUsages,
        data: Option<&[u8]>,
    ) -> wgpu::Texture {
        use wgpu::util::DeviceExt;
        let desc = wgpu::TextureDescriptor {
            label: Some("surface test texture"),
            size: wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        };
        match data {
            Some(bytes) => renderer.device().create_texture_with_data(
                renderer.queue(),
                &desc,
                wgpu::util::TextureDataOrder::LayerMajor,
                bytes,
            ),
            None => renderer.device().create_texture(&desc),
        }
    }

    /// Draw a 9×5 asymmetric source into an 18×14 `Bgra8Unorm` target (the
    /// macOS swapchain view format): letterboxed 2× nearest upscale, bars
    /// black, every covered pixel equal (±1) to the CPU oracle's pixel at
    /// the mapped source coordinate, channels swizzled back from BGRA.
    #[test]
    fn scaled_pass_into_bgra_target_matches_oracle_and_letterboxes() {
        let Some(renderer) = try_renderer() else {
            eprintln!("skipping surface scaled-pass pin: no wgpu adapter");
            return;
        };
        let (sw, sh) = (9u32, 5u32);
        let (dw, dh) = (18u32, 14u32);
        let mut src = Vec::new();
        for y in 0..sh {
            for x in 0..sw {
                src.extend_from_slice(&[
                    (x * 28) as u8,
                    (y * 60) as u8,
                    ((x * 7 + y * 31) % 256) as u8,
                    255,
                ]);
            }
        }
        let src_tex = texture(
            &renderer,
            (sw, sh),
            F::Rgba8Unorm,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            Some(&src),
        );
        let dst_tex = texture(
            &renderer,
            (dw, dh),
            F::Bgra8Unorm,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            None,
        );
        let meta = MetaColorConfig {
            hue_offset: 0.25,
            hor_mirror: true,
            ..MetaColorConfig::default()
        };
        let pass = MetaPostPass::new(renderer.device(), F::Bgra8Unorm);
        let mut encoder = renderer
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        pass.encode(
            renderer.device(),
            renderer.queue(),
            &mut encoder,
            &src_tex.create_view(&wgpu::TextureViewDescriptor::default()),
            (sw, sh),
            &dst_tex.create_view(&wgpu::TextureViewDescriptor::default()),
            (dw, dh),
            &meta,
        );
        renderer.queue().submit(Some(encoder.finish()));
        let out = readback_texture_to_bytes(renderer.device(), renderer.queue(), &dst_tex).unwrap();

        let mut oracle = src.clone();
        apply_meta_color_pass(&mut oracle, sw, sh, &meta);
        let [rx, ry, rw, rh] = fit_rect((sw, sh), (dw, dh));
        assert_eq!([rx, ry, rw, rh], [0, 2, 18, 10]);
        for y in 0..dh {
            for x in 0..dw {
                let o = ((y * dw + x) * 4) as usize;
                let bgra = &out[o..o + 4];
                let inside = x >= rx && x < rx + rw && y >= ry && y < ry + rh;
                if !inside {
                    assert_eq!(bgra, [0, 0, 0, 255], "bar pixel ({x},{y})");
                    continue;
                }
                let sx = ((x - rx) * sw / rw).min(sw - 1);
                let sy = ((y - ry) * sh / rh).min(sh - 1);
                let s = ((sy * sw + sx) * 4) as usize;
                let want = [oracle[s + 2], oracle[s + 1], oracle[s], oracle[s + 3]];
                for c in 0..4 {
                    assert!(
                        bgra[c].abs_diff(want[c]) <= 1,
                        "pixel ({x},{y}) channel {c}: got {bgra:?} want {want:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn solid_clear_fills_the_target() {
        let Some(renderer) = try_renderer() else {
            eprintln!("skipping surface clear pin: no wgpu adapter");
            return;
        };
        let tex = texture(
            &renderer,
            (4, 3),
            F::Bgra8Unorm,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            None,
        );
        let mut encoder = renderer
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encode_clear(
            &mut encoder,
            &tex.create_view(&wgpu::TextureViewDescriptor::default()),
            [1.0, 1.0, 1.0, 1.0],
        );
        renderer.queue().submit(Some(encoder.finish()));
        let out = readback_texture_to_bytes(renderer.device(), renderer.queue(), &tex).unwrap();
        assert!(out.iter().all(|&b| b == 255));
    }
}
