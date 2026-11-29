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
        let spec = MixLayerSpec {
            color_grade: Some(mix_grade(&case["grade"])),
            ..MixLayerSpec::default()
        };
        let layer = ProgramLayer {
            source: &source,
            params: spec.params(0.0),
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
