// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Golden-frame tests for the Mix program compositor (milestone 4c-1).
//!
//! Evidence: EV-RENDER-CONFORMANCE (T2) — the GPU program compositor
//! reproduces Mix's Canvas2D program frames captured in WKWebView
//! (geometry, crop, mirror, keys, blends, opacity, audio link, stacking,
//! minification) and the Mix stage's CSS colour grade, within the stated
//! tolerances.
//!
//! Fixtures: `tests/fixtures/program_compositor/`, regenerated with
//! `bash scripts/golden/program-compositor/run.sh` (macOS). Set
//! `CHROMA_PROGRAM_DUMP_DIR` to write the GPU frames there as PNG.
//!
//! Tolerances, fixed before the first run: per case, at least 99 % of
//! pixels within 3 levels (max over RGB), at least 99.9 % within 24
//! (anti-aliased edges), mean absolute difference at most 1.0; grade
//! patches within 3 levels per channel.
//!
//! One deliberate departure: WebKit aliases when it shrinks an image (its
//! `minify` frame is up to 28 levels from the exact area average), so
//! inside the minified layer of that case the reference is the exact
//! area average of the source over each pixel, under the same
//! tolerances.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use chromaticity_render::multipass::MultipassRenderer;
use chromaticity_render::{
    ChromaKey, LumaKey, MixAudioLink, MixAudioTarget, MixBlendMode, MixColorGrade, MixLayerSpec,
    MixMirror, ProgramCompositor, ProgramLayer, read_texture_rgba8,
};
use serde_json::Value;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/program_compositor")
}

fn read_png(path: &Path) -> ((u32, u32), Vec<u8>) {
    let decoder = png::Decoder::new(std::io::BufReader::new(
        std::fs::File::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display())),
    ));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).unwrap();
    buf.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf
            .chunks_exact(3)
            .flat_map(|c| [c[0], c[1], c[2], 255])
            .collect(),
        other => panic!("{}: unsupported PNG colour type {other:?}", path.display()),
    };
    assert_eq!(info.bit_depth, png::BitDepth::Eight);
    ((info.width, info.height), rgba)
}

fn write_png(path: &Path, size: (u32, u32), rgba: &[u8]) {
    let file = std::fs::File::create(path).unwrap();
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), size.0, size.1);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().unwrap().write_image_data(rgba).unwrap();
}

fn upload(renderer: &MultipassRenderer, size: (u32, u32), rgba: &[u8]) -> wgpu::Texture {
    let tex = renderer.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("program compositor test source"),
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

fn f(v: &Value, key: &str) -> f32 {
    v[key]
        .as_f64()
        .unwrap_or_else(|| panic!("missing number {key}")) as f32
}

fn hex_rgb(hex: &str) -> [u8; 3] {
    let h = hex.trim_start_matches('#');
    let n = u32::from_str_radix(h, 16).unwrap();
    [(n >> 16) as u8, (n >> 8) as u8, n as u8]
}

/// A Mix layer (as `cases.json` records it) as a [`MixLayerSpec`].
fn mix_layer(v: &Value) -> MixLayerSpec {
    let t = &v["transform"];
    let c = &v["crop"];
    let mut spec = MixLayerSpec {
        offset_pct: [f(t, "x"), f(t, "y")],
        scale: [f(t, "scaleX"), f(t, "scaleY")],
        rotation_deg: f(t, "rotationDeg"),
        crop_pct: [f(c, "top"), f(c, "right"), f(c, "bottom"), f(c, "left")],
        opacity: f(v, "opacity"),
        blend: MixBlendMode::from_name(v["blendMode"].as_str().unwrap()).unwrap(),
        ..MixLayerSpec::default()
    };
    for filter in v["filters"].as_array().unwrap() {
        if filter["enabled"].as_bool() != Some(true) {
            continue;
        }
        match filter["kind"].as_str().unwrap() {
            "chromaKey" => {
                spec.chroma_key = Some(ChromaKey {
                    key_rgb: hex_rgb(filter["keyColor"].as_str().unwrap()),
                    similarity: f(filter, "similarity"),
                    smoothness: f(filter, "smoothness"),
                    spill: f(filter, "spill"),
                });
            }
            "lumaKey" => {
                spec.luma_key = Some(LumaKey {
                    threshold: f(filter, "threshold"),
                    feather: f(filter, "feather"),
                    invert: filter["invert"].as_bool().unwrap(),
                });
            }
            "colorGrade" => spec.color_grade = Some(mix_grade(filter)),
            "stylize" => {
                spec.mirror = match filter["mirror"].as_str().unwrap() {
                    "horizontal" => MixMirror::Horizontal,
                    "vertical" => MixMirror::Vertical,
                    "quad" => MixMirror::Quad,
                    _ => MixMirror::None,
                };
            }
            "audioLink" => {
                spec.audio_link = Some(MixAudioLink {
                    target: match filter["target"].as_str().unwrap() {
                        "opacity" => MixAudioTarget::Opacity,
                        "scale" => MixAudioTarget::Scale,
                        "hue" => MixAudioTarget::Hue,
                        "glow" => MixAudioTarget::Glow,
                        "blur" => MixAudioTarget::Blur,
                        _ => MixAudioTarget::RgbSplit,
                    },
                    amount: f(filter, "amount"),
                });
            }
            other => panic!("unknown filter {other}"),
        }
    }
    spec
}

fn mix_grade(g: &Value) -> MixColorGrade {
    MixColorGrade {
        brightness: f(g, "brightness"),
        contrast: f(g, "contrast"),
        saturation: f(g, "saturation"),
        hue: f(g, "hue"),
        gamma: f(g, "gamma"),
        invert: f(g, "invert"),
        sepia: f(g, "sepia"),
        grayscale: f(g, "grayscale"),
    }
}

struct Diff {
    within_3: f64,
    within_24: f64,
    mean: f64,
    max: u8,
}

fn diff(a: &[u8], b: &[u8]) -> Diff {
    assert_eq!(a.len(), b.len());
    let n = a.len() / 4;
    let (mut w3, mut w24, mut sum, mut max) = (0usize, 0usize, 0u64, 0u8);
    for (pa, pb) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
        let d = (0..3).map(|i| pa[i].abs_diff(pb[i])).max().unwrap_or(0);
        if d <= 3 {
            w3 += 1;
        }
        if d <= 24 {
            w24 += 1;
        }
        sum += (0..3)
            .map(|i| u64::from(pa[i].abs_diff(pb[i])))
            .sum::<u64>();
        max = max.max(d);
    }
    Diff {
        within_3: w3 as f64 / n as f64,
        within_24: w24 as f64 / n as f64,
        mean: sum as f64 / (n * 3) as f64,
        max,
    }
}

/// Replace the pixels lying wholly inside an unrotated, unmirrored layer
/// with the exact area average of its (opaque) source over each pixel.
fn area_average_inside(
    frame: &mut [u8],
    size: (u32, u32),
    layer: &MixLayerSpec,
    src_size: (u32, u32),
    src: &[u8],
) {
    assert_eq!(layer.rotation_deg, 0.0);
    let (w, h) = (size.0 as f64, size.1 as f64);
    let lw = w * f64::from(layer.scale[0]);
    let lh = h * f64::from(layer.scale[1]);
    let x0 = w / 2.0 + f64::from(layer.offset_pct[0]) / 100.0 * w - lw / 2.0;
    let y0 = h / 2.0 + f64::from(layer.offset_pct[1]) / 100.0 * h - lh / 2.0;
    let (sw, sh) = (f64::from(src_size.0), f64::from(src_size.1));
    for py in (y0.ceil() as u32)..((y0 + lh).floor() as u32) {
        for px in (x0.ceil() as u32)..((x0 + lw).floor() as u32) {
            // The pixel's footprint in source texels (overlap-weighted).
            let sx0 = (f64::from(px) - x0) / lw * sw;
            let sx1 = (f64::from(px) + 1.0 - x0) / lw * sw;
            let sy0 = (f64::from(py) - y0) / lh * sh;
            let sy1 = (f64::from(py) + 1.0 - y0) / lh * sh;
            let mut acc = [0.0_f64; 3];
            let mut area = 0.0;
            for ty in (sy0.floor() as u32)..(sy1.ceil() as u32).min(src_size.1) {
                let oy = (f64::from(ty + 1).min(sy1) - f64::from(ty).max(sy0)).max(0.0);
                for tx in (sx0.floor() as u32)..(sx1.ceil() as u32).min(src_size.0) {
                    let ox = (f64::from(tx + 1).min(sx1) - f64::from(tx).max(sx0)).max(0.0);
                    let i = ((ty * src_size.0 + tx) * 4) as usize;
                    for c in 0..3 {
                        acc[c] += f64::from(src[i + c]) * ox * oy;
                    }
                    area += ox * oy;
                }
            }
            let i = ((py * size.0 + px) * 4) as usize;
            for c in 0..3 {
                frame[i + c] = (acc[c] / area).round() as u8;
            }
        }
    }
}

#[test]
fn program_frames_match_the_webkit_goldens() {
    let Ok(renderer) = MultipassRenderer::new() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let dir = fixtures();
    let manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("cases.json")).unwrap()).unwrap();
    let size = (
        manifest["program"]["width"].as_u64().unwrap() as u32,
        manifest["program"]["height"].as_u64().unwrap() as u32,
    );
    let dump = std::env::var_os("CHROMA_PROGRAM_DUMP_DIR").map(PathBuf::from);
    if let Some(d) = &dump {
        std::fs::create_dir_all(d).unwrap();
    }

    let mut sources = std::collections::HashMap::new();
    for name in ["grad", "green", "luma", "alpha", "fine"] {
        let (s, rgba) = read_png(&dir.join(format!("sources/{name}.png")));
        sources.insert(name, upload(&renderer, s, &rgba));
    }

    let mut compositor = ProgramCompositor::new(&renderer);
    let mut failures = Vec::new();
    let cases = manifest["cases"].as_array().unwrap();
    assert!(cases.len() >= 20, "expected the full golden set");
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let layers: Vec<ProgramLayer<'_>> = case["layers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| ProgramLayer {
                source: &sources[l["source"].as_str().unwrap()],
                params: mix_layer(&l["layer"]).params(f(l, "pulse")),
            })
            .collect();
        let out = compositor.composite(&renderer, size, &layers).unwrap();
        let gpu = read_texture_rgba8(&renderer, out).unwrap();
        let (gsize, mut golden) = read_png(&dir.join(case["png"].as_str().unwrap()));
        assert_eq!(gsize, size);
        if name == "minify" {
            let top = &case["layers"][1];
            assert_eq!(top["source"], "fine");
            let (fsize, fine) = read_png(&dir.join("sources/fine.png"));
            area_average_inside(&mut golden, size, &mix_layer(&top["layer"]), fsize, &fine);
        }
        if let Some(d) = &dump {
            write_png(&d.join(format!("{name}.png")), size, &gpu);
        }
        let d = diff(&gpu, &golden);
        eprintln!(
            "{name:24} within3 {:.4} within24 {:.4} mean {:.3} max {}",
            d.within_3, d.within_24, d.mean, d.max
        );
        if d.within_3 < 0.99 || d.within_24 < 0.999 || d.mean > 1.0 {
            failures.push(name.to_owned());
        }
    }
    assert!(failures.is_empty(), "cases outside tolerance: {failures:?}");
}

#[test]
fn colour_grade_matches_the_stage_css_filter() {
    let Ok(renderer) = MultipassRenderer::new() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let grade: Value =
        serde_json::from_str(&std::fs::read_to_string(fixtures().join("grade.json")).unwrap())
            .unwrap();
    let colors: Vec<[u8; 3]> = grade["colors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            let c = c.as_array().unwrap();
            [0, 1, 2].map(|i| c[i].as_u64().unwrap() as u8)
        })
        .collect();
    let w = colors.len() as u32;
    let src: Vec<u8> = colors
        .iter()
        .flat_map(|c| [c[0], c[1], c[2], 255])
        .collect();
    let source = upload(&renderer, (w, 1), &src);
    let mut compositor = ProgramCompositor::new(&renderer);
    let mut worst = 0u8;
    let mut failures = Vec::new();
    for case in grade["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let audio_link = case.get("audioLink").and_then(|al| {
            let amount = al.get("amount")?.as_f64()? as f32;
            Some(MixAudioLink {
                target: MixAudioTarget::Hue,
                amount,
            })
        });
        let pulse = case.get("pulse").and_then(Value::as_f64).unwrap_or(0.0) as f32;
        let spec = MixLayerSpec {
            color_grade: Some(mix_grade(&case["grade"])),
            audio_link,
            ..MixLayerSpec::default()
        };
        let layer = ProgramLayer {
            source: &source,
            params: spec.params(pulse),
        };
        let out = compositor.composite(&renderer, (w, 1), &[layer]).unwrap();
        let gpu = read_texture_rgba8(&renderer, out).unwrap();
        for (i, want) in case["out"].as_array().unwrap().iter().enumerate() {
            let want = want.as_array().unwrap();
            for ch in 0..3 {
                let d = gpu[i * 4 + ch].abs_diff(want[ch].as_u64().unwrap() as u8);
                worst = worst.max(d);
                if d > 3 {
                    failures.push(format!(
                        "{name} patch {i} channel {ch}: gpu {} css {}",
                        gpu[i * 4 + ch],
                        want[ch]
                    ));
                }
            }
        }
    }
    eprintln!("worst grade difference: {worst}");
    assert!(failures.is_empty(), "{failures:#?}");
}

/// Scene outputs can be `Rgba32Float`, which cannot be filtered; the
/// compositor samples with `textureLoad`, so a float layer must draw the
/// same as its 8-bit twin.
#[test]
fn float_sources_draw_like_8_bit_sources() {
    let Ok(renderer) = MultipassRenderer::new() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let (size, rgba) = read_png(&fixtures().join("sources/grad.png"));
    let floats: Vec<f32> = rgba.iter().map(|&b| f32::from(b) / 255.0).collect();
    let float_tex = renderer.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("program compositor float source"),
        size: wgpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba32Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    renderer.queue().write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &float_tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &floats
            .iter()
            .flat_map(|f| f.to_ne_bytes())
            .collect::<Vec<u8>>(),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(size.0 * 16),
            rows_per_image: Some(size.1),
        },
        wgpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
    );
    let byte_tex = upload(&renderer, size, &rgba);
    let spec = MixLayerSpec {
        rotation_deg: 25.0,
        scale: [0.6, 0.7],
        ..MixLayerSpec::default()
    };
    let mut compositor = ProgramCompositor::new(&renderer);
    let mut frames = Vec::new();
    for tex in [&float_tex, &byte_tex] {
        let layer = ProgramLayer {
            source: tex,
            params: spec.params(0.0),
        };
        let out = compositor
            .composite(&renderer, (320, 180), &[layer])
            .unwrap();
        frames.push(read_texture_rgba8(&renderer, out).unwrap());
    }
    let d = diff(&frames[0], &frames[1]);
    assert!(d.max <= 1, "float vs 8-bit max difference {}", d.max);
}

/// A layer with zero scale or zero opacity draws nothing (Canvas2D treats
/// a zero scale as a degenerate transform), leaving the frame untouched.
#[test]
fn zero_scale_and_zero_opacity_layers_draw_nothing() {
    let Ok(renderer) = MultipassRenderer::new() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let (size, rgba) = read_png(&fixtures().join("sources/grad.png"));
    let tex = upload(&renderer, size, &rgba);
    let mut compositor = ProgramCompositor::new(&renderer);
    let empty = read_texture_rgba8(
        &renderer,
        compositor.composite(&renderer, (64, 36), &[]).unwrap(),
    )
    .unwrap();
    for spec in [
        MixLayerSpec {
            scale: [0.0, 1.0],
            ..MixLayerSpec::default()
        },
        MixLayerSpec {
            scale: [1.0, 0.0],
            ..MixLayerSpec::default()
        },
        MixLayerSpec {
            opacity: 0.0,
            ..MixLayerSpec::default()
        },
    ] {
        let layer = ProgramLayer {
            source: &tex,
            params: spec.params(0.0),
        };
        let out = compositor.composite(&renderer, (64, 36), &[layer]).unwrap();
        let frame = read_texture_rgba8(&renderer, out).unwrap();
        assert_eq!(frame, empty, "{spec:?} drew something");
    }
}

/// Sources with `alpha = 0` vanish under straight alpha unless `opaque` is set;
/// with `opaque: true` (used for scene layers and opaque JPEG bridge frames),
/// the RGB channels draw at full opacity.
#[test]
fn opaque_flag_forces_zero_alpha_source_opaque() {
    let Ok(renderer) = MultipassRenderer::new() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let rgba: Vec<u8> = [220u8, 80, 40, 0].repeat(32 * 18);
    let tex = upload(&renderer, (32, 18), &rgba);
    let mut compositor = ProgramCompositor::new(&renderer);

    let transparent_spec = MixLayerSpec {
        opaque: false,
        ..MixLayerSpec::default()
    };
    let out_trans = compositor
        .composite(
            &renderer,
            (32, 18),
            &[ProgramLayer {
                source: &tex,
                params: transparent_spec.params(0.0),
            }],
        )
        .unwrap();
    let px_trans = read_texture_rgba8(&renderer, out_trans).unwrap();
    assert_eq!(&px_trans[0..4], &[6, 7, 13, 255]);

    let opaque_spec = MixLayerSpec {
        opaque: true,
        ..MixLayerSpec::default()
    };
    let out_opaque = compositor
        .composite(
            &renderer,
            (32, 18),
            &[ProgramLayer {
                source: &tex,
                params: opaque_spec.params(0.0),
            }],
        )
        .unwrap();
    let px_opaque = read_texture_rgba8(&renderer, out_opaque).unwrap();
    assert_eq!(&px_opaque[0..4], &[220, 80, 40, 255]);
}

/// Passing an sRGB-format texture would cause `textureLoad` to linearise RGB
/// and break the sRGB-encoded blending and CSS filter math; the compositor
/// must reject it explicitly.
#[test]
fn srgb_source_format_is_rejected() {
    let Ok(renderer) = MultipassRenderer::new() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let srgb_tex = renderer.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("srgb reject test"),
        size: wgpu::Extent3d {
            width: 16,
            height: 16,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let mut compositor = ProgramCompositor::new(&renderer);
    let err = compositor
        .composite(
            &renderer,
            (16, 16),
            &[ProgramLayer {
                source: &srgb_tex,
                params: MixLayerSpec::default().params(0.0),
            }],
        )
        .expect_err("sRGB-format source texture must be rejected");
    let msg = err.to_string();
    assert!(
        msg.contains("sRGB-format"),
        "expected sRGB-format error message, got: {msg}"
    );
}

/// Mutation check for keying: disabling chroma key on a green-screen source
/// must diverge dramatically from the keyed golden frame.
#[test]
fn keying_mutation_breaks_golden_parity() {
    let Ok(renderer) = MultipassRenderer::new() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let (bg_size, bg_rgba) = read_png(&fixtures().join("sources/grad.png"));
    let (gs_size, gs_rgba) = read_png(&fixtures().join("sources/green.png"));
    let bg = upload(&renderer, bg_size, &bg_rgba);
    let gs = upload(&renderer, gs_size, &gs_rgba);
    let mut compositor = ProgramCompositor::new(&renderer);

    let keyed_spec = MixLayerSpec {
        blend: MixBlendMode::ChromaKey,
        chroma_key: Some(ChromaKey {
            key_rgb: [0, 210, 106],
            similarity: 0.42,
            smoothness: 0.14,
            spill: 0.25,
        }),
        ..MixLayerSpec::default()
    };
    let unkeyed_spec = MixLayerSpec {
        blend: MixBlendMode::Normal,
        ..MixLayerSpec::default()
    };

    let keyed_out = compositor
        .composite(
            &renderer,
            (320, 180),
            &[
                ProgramLayer {
                    source: &bg,
                    params: MixLayerSpec::default().params(0.0),
                },
                ProgramLayer {
                    source: &gs,
                    params: keyed_spec.params(0.0),
                },
            ],
        )
        .unwrap();
    let keyed_px = read_texture_rgba8(&renderer, keyed_out).unwrap();

    let unkeyed_out = compositor
        .composite(
            &renderer,
            (320, 180),
            &[
                ProgramLayer {
                    source: &bg,
                    params: MixLayerSpec::default().params(0.0),
                },
                ProgramLayer {
                    source: &gs,
                    params: unkeyed_spec.params(0.0),
                },
            ],
        )
        .unwrap();
    let unkeyed_px = read_texture_rgba8(&renderer, unkeyed_out).unwrap();

    let d = diff(&keyed_px, &unkeyed_px);
    assert!(
        d.mean > 15.0 && d.max > 100,
        "keying mutation check expected large divergence, got mean={} max={}",
        d.mean,
        d.max
    );
}

/// Ignored GPU cost benchmark at 1280x720 with a keyed 1080p layer and a
/// heavily minified 4K layer (worst-case 16x16 bilinear tap footprint).
/// Run with: `cargo test --release -p chromaticity-render --test program_compositor program_compositor_cost_1080p_keyed_and_4k_minified -- --ignored --nocapture`
#[test]
#[ignore]
fn program_compositor_cost_1080p_keyed_and_4k_minified() {
    let renderer = MultipassRenderer::new().expect("GPU adapter required for cost benchmark");
    let make_pattern = |w: u32, h: u32| -> Vec<u8> {
        let mut buf = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                buf[idx] = ((x * 255) / w) as u8;
                buf[idx + 1] = if (x + y) % 3 == 0 {
                    210
                } else {
                    ((y * 255) / h) as u8
                };
                buf[idx + 2] = 106;
                buf[idx + 3] = 255;
            }
        }
        buf
    };
    let tex_1080 = upload(&renderer, (1920, 1080), &make_pattern(1920, 1080));
    let tex_4k = upload(&renderer, (3840, 2160), &make_pattern(3840, 2160));
    let mut compositor = ProgramCompositor::new(&renderer);

    let keyed_1080 = ProgramLayer {
        source: &tex_1080,
        params: MixLayerSpec {
            blend: MixBlendMode::ChromaKey,
            chroma_key: Some(ChromaKey {
                key_rgb: [0, 210, 106],
                similarity: 0.42,
                smoothness: 0.14,
                spill: 0.25,
            }),
            opaque: true,
            ..MixLayerSpec::default()
        }
        .params(0.0),
    };
    let minified_4k = ProgramLayer {
        source: &tex_4k,
        params: MixLayerSpec {
            scale: [0.15, 0.15],
            offset_pct: [25.0, -20.0],
            opaque: true,
            ..MixLayerSpec::default()
        }
        .params(0.0),
    };

    // Warm up pipeline and targets.
    for _ in 0..5 {
        let _ = compositor
            .composite(&renderer, (1280, 720), &[keyed_1080, minified_4k])
            .unwrap();
        let _ = renderer.device().poll(wgpu::PollType::Wait);
    }

    let mut samples_ms = Vec::with_capacity(60);
    for _ in 0..60 {
        let t0 = std::time::Instant::now();
        let _ = compositor
            .composite(&renderer, (1280, 720), &[keyed_1080, minified_4k])
            .unwrap();
        let _ = renderer.device().poll(wgpu::PollType::Wait);
        samples_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    samples_ms.sort_by(f64::total_cmp);
    let p50 = samples_ms[samples_ms.len() / 2];
    let p95 = samples_ms[(samples_ms.len() * 95) / 100];
    eprintln!(
        "ProgramCompositor 1280x720 (keyed 1080p + minified 4K @ 0.15x): p50={p50:.2} ms, p95={p95:.2} ms"
    );
}

#[test]
fn quad_mirror_and_stylize_fx_render_accurately_on_gpu() {
    let Ok(renderer) = MultipassRenderer::new() else {
        return;
    };
    let mut compositor = ProgramCompositor::new(&renderer);
    let (w, h) = (64u32, 64u32);

    // 1. Quad mirror: asymmetric source (top-left red, rest blue) must appear red in all 4 corners.
    let mut quad_src = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let px = if x < w / 2 && y < h / 2 {
                [240, 20, 20, 255]
            } else {
                [20, 40, 220, 255]
            };
            quad_src[idx..idx + 4].copy_from_slice(&px);
        }
    }
    let quad_tex = upload(&renderer, (w, h), &quad_src);
    let quad_out = compositor
        .composite(
            &renderer,
            (w, h),
            &[ProgramLayer {
                source: &quad_tex,
                params: MixLayerSpec {
                    mirror: MixMirror::Quad,
                    ..MixLayerSpec::default()
                }
                .params(0.0),
            }],
        )
        .unwrap();
    let quad_px = read_texture_rgba8(&renderer, quad_out).unwrap();
    for (cx, cy) in [(2, 2), (w - 3, 2), (2, h - 3), (w - 3, h - 3)] {
        let idx = ((cy * w + cx) * 4) as usize;
        assert!(
            quad_px[idx] > 210 && quad_px[idx + 2] < 60,
            "corner ({cx},{cy}) should be red under quad mirror, got {:?}",
            &quad_px[idx..idx + 4]
        );
    }

    // 2. Vignette: white source darkens at corners while staying bright at center.
    let white_src = vec![240u8; (w * h * 4) as usize];
    let white_tex = upload(&renderer, (w, h), &white_src);
    let vig_out = compositor
        .composite(
            &renderer,
            (w, h),
            &[ProgramLayer {
                source: &white_tex,
                params: MixLayerSpec {
                    vignette: 0.9,
                    ..MixLayerSpec::default()
                }
                .params(0.0),
            }],
        )
        .unwrap();
    let vig_px = read_texture_rgba8(&renderer, vig_out).unwrap();
    let center_r = vig_px[(((h / 2) * w + (w / 2)) * 4) as usize];
    let corner_r = vig_px[0];
    assert!(
        center_r > 220 && corner_r < 80,
        "vignette center={center_r}, corner={corner_r}"
    );

    // 3. Scanlines: white source alternates row brightness.
    let scan_out = compositor
        .composite(
            &renderer,
            (w, h),
            &[ProgramLayer {
                source: &white_tex,
                params: MixLayerSpec {
                    scanlines: 1.0,
                    ..MixLayerSpec::default()
                }
                .params(0.0),
            }],
        )
        .unwrap();
    let scan_px = read_texture_rgba8(&renderer, scan_out).unwrap();
    let row0 = scan_px[((10 * w + 32) * 4) as usize];
    let row1 = scan_px[((11 * w + 32) * 4) as usize];
    assert!(
        row0.abs_diff(row1) > 40,
        "scanlines should modulate adjacent rows: row0={row0}, row1={row1}"
    );

    // 4. Chromatic aberration (via audio_link RgbSplit): vertical white stripe splits R and B.
    let mut stripe_src = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let v = if (28..36).contains(&x) { 255 } else { 0 };
            stripe_src[idx..idx + 4].copy_from_slice(&[v, v, v, 255]);
        }
    }
    let stripe_tex = upload(&renderer, (w, h), &stripe_src);
    let ca_out = compositor
        .composite(
            &renderer,
            (w, h),
            &[ProgramLayer {
                source: &stripe_tex,
                params: MixLayerSpec {
                    audio_link: Some(MixAudioLink {
                        target: MixAudioTarget::RgbSplit,
                        amount: 1.0,
                    }),
                    ..MixLayerSpec::default()
                }
                .params(0.8),
            }],
        )
        .unwrap();
    let ca_px = read_texture_rgba8(&renderer, ca_out).unwrap();
    let left_edge = &ca_px[((32 * w + 24) * 4) as usize..((32 * w + 24) * 4 + 4) as usize];
    let right_edge = &ca_px[((32 * w + 40) * 4) as usize..((32 * w + 40) * 4 + 4) as usize];
    assert!(
        left_edge[0] > 180 && left_edge[2] < 40 && right_edge[2] > 180 && right_edge[0] < 40,
        "expected R shifted left and B shifted right: left={left_edge:?}, right={right_edge:?}"
    );
}

#[test]
fn blur_and_bloom_render_accurately_on_gpu() {
    let Ok(renderer) = MultipassRenderer::new() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let (w, h) = (64u32, 64u32);
    // Bright white 12x12 core in the center on a black background.
    let mut src = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let v = if (26..38).contains(&x) && (26..38).contains(&y) {
                255
            } else {
                0
            };
            src[idx..idx + 4].copy_from_slice(&[v, v, v, 255]);
        }
    }
    let tex = upload(&renderer, (w, h), &src);
    let mut compositor = ProgramCompositor::new(&renderer);

    // 1. Gaussian blur via audio_link Blur spreads light onto previously dark border pixels.
    let blur_out = compositor
        .composite(
            &renderer,
            (w, h),
            &[ProgramLayer {
                source: &tex,
                params: MixLayerSpec {
                    audio_link: Some(MixAudioLink {
                        target: MixAudioTarget::Blur,
                        amount: 0.5,
                    }),
                    ..MixLayerSpec::default()
                }
                .params(1.0),
            }],
        )
        .unwrap();
    let blur_px = read_texture_rgba8(&renderer, blur_out).unwrap();
    let border_blur = blur_px[((32 * w + 22) * 4) as usize];
    assert!(
        border_blur > 15,
        "blur should soften bright core into adjacent dark pixels: border={border_blur}"
    );

    // 2. Bloom halo via audio_link Glow radiates bright glow beyond the core without dimming center.
    let bloom_out = compositor
        .composite(
            &renderer,
            (w, h),
            &[ProgramLayer {
                source: &tex,
                params: MixLayerSpec {
                    audio_link: Some(MixAudioLink {
                        target: MixAudioTarget::Glow,
                        amount: 1.0,
                    }),
                    ..MixLayerSpec::default()
                }
                .params(1.0),
            }],
        )
        .unwrap();
    let bloom_px = read_texture_rgba8(&renderer, bloom_out).unwrap();
    let center_bloom = bloom_px[((32 * w + 32) * 4) as usize];
    let halo_bloom = bloom_px[((32 * w + 18) * 4) as usize];
    assert!(
        center_bloom >= 250 && halo_bloom > 10,
        "bloom should keep core bright and add halo: center={center_bloom}, halo={halo_bloom}"
    );
}
