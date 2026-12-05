// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Native Rust media sources for the Mix GPU program thread (milestone 4c-4).
//!
//! Replaces webview-bridged frames for:
//! - **Text overlays** via [`TextRenderer`] (`cosmic-text`, pure Rust, re-rasterized
//!   only when text, color, or target size changes).
//! - **Static images** (PNG, JPEG, WebP, GIF) via [`decode_image_file`] (`image`
//!   crate, decoded once on load, preserving straight alpha).
//! - **Local video files & resolved YouTube streams** via [`FfmpegVideoDecoder`]
//!   spawning `ffmpeg` to emit aspect-preserved, transparent-letterboxed `rgba`
//!   `rawvideo` frames on `pipe:1` into a latest-frame mailbox.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use cosmic_text::{
    Align, Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping, SwashCache, Weight,
};

/// Maximum edge length for decoded static image layers.
const MAX_IMAGE_WIDTH: u32 = 1920;
const MAX_IMAGE_HEIGHT: u32 = 1080;

/// Cached `cosmic-text` font system + glyph rasterizer owned by the Mix program
/// worker thread.
pub struct TextRenderer {
    font_system: FontSystem,
    swash_cache: SwashCache,
}

impl Default for TextRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl TextRenderer {
    /// Initialize a font system (loading system fonts once) and glyph cache.
    #[must_use]
    pub fn new() -> Self {
        Self {
            font_system: FontSystem::new(),
            swash_cache: SwashCache::new(),
        }
    }

    /// Rasterize `text` centered horizontally and vertically into a transparent
    /// straight-alpha `RGBA8` buffer of `size` (`width * height * 4` bytes).
    #[must_use]
    pub fn render_rgba(&mut self, text: &str, color_rgb: [u8; 3], size: (u32, u32)) -> Vec<u8> {
        let (w, h) = (size.0.max(1), size.1.max(1));
        let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return rgba;
        }

        let font_size = (h as f32 * 0.068).max(12.0);
        let line_height = font_size * 1.25;
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(font_size, line_height));
        buffer.set_size(
            &mut self.font_system,
            Some(w as f32 * 0.9),
            Some(h as f32 * 0.9),
        );

        let attrs = Attrs::new().family(Family::SansSerif).weight(Weight::BOLD);
        buffer.set_text(&mut self.font_system, trimmed, &attrs, Shaping::Advanced);
        for line in &mut buffer.lines {
            line.set_align(Some(Align::Center));
        }
        buffer.shape_until_scroll(&mut self.font_system, false);

        // Compute total vertical height of laid-out runs so we can vertically center.
        let mut run_count = 0usize;
        let mut max_y = 0.0f32;
        for run in buffer.layout_runs() {
            run_count += 1;
            max_y = max_y.max(run.line_top + run.line_height);
        }
        if run_count == 0 {
            return rgba;
        }
        let x_offset = (w as f32 * 0.05).round() as i32;
        let y_offset = (((h as f32) - max_y) * 0.5).round() as i32;

        // First pass: soft dark drop shadow (+2, +3 px) matching Mix.svelte.
        let shadow_color = Color::rgba(0, 0, 0, 184);
        buffer.draw(
            &mut self.font_system,
            &mut self.swash_cache,
            shadow_color,
            |x, y, _w, _h, color| {
                let px = x + x_offset + 2;
                let py = y + y_offset + 3;
                blend_pixel(&mut rgba, w, h, px, py, color.as_rgba());
            },
        );

        // Second pass: foreground text in requested RGB color.
        let fg_color = Color::rgb(color_rgb[0], color_rgb[1], color_rgb[2]);
        buffer.draw(
            &mut self.font_system,
            &mut self.swash_cache,
            fg_color,
            |x, y, _w, _h, color| {
                let px = x + x_offset;
                let py = y + y_offset;
                blend_pixel(&mut rgba, w, h, px, py, color.as_rgba());
            },
        );

        rgba
    }
}

/// Porter-Duff `source-over` blend of a straight-alpha pixel onto a
/// straight-alpha RGBA8 buffer.
fn blend_pixel(buf: &mut [u8], width: u32, height: u32, x: i32, y: i32, src: [u8; 4]) {
    if x < 0 || y < 0 || x >= width as i32 || y >= height as i32 || src[3] == 0 {
        return;
    }
    let idx = ((y as u32 * width + x as u32) as usize) * 4;
    let sa = f32::from(src[3]) / 255.0;
    let da = f32::from(buf[idx + 3]) / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 1e-6 {
        return;
    }
    for c in 0..3 {
        let sc = f32::from(src[c]) / 255.0;
        let dc = f32::from(buf[idx + c]) / 255.0;
        let out_c = (sc * sa + dc * da * (1.0 - sa)) / out_a;
        buf[idx + c] = (out_c.clamp(0.0, 1.0) * 255.0).round() as u8;
    }
    buf[idx + 3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
}

/// Return `true` when `path` has a static image extension handled by [`decode_image_file`].
#[must_use]
pub fn is_supported_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "gif"
            )
        })
}

/// Decode a local static image file (PNG, JPEG, WebP, GIF) into straight-alpha
/// `RGBA8` pixels, downscaling if larger than 1920x1080.
///
/// # Errors
///
/// Returns an error if the file cannot be read or decoded as an image.
pub fn decode_image_file(path: &Path) -> Result<((u32, u32), Vec<u8>), String> {
    let reader = image::ImageReader::open(path)
        .map_err(|err| format!("open image {}: {err}", path.display()))?
        .with_guessed_format()
        .map_err(|err| format!("probe image {}: {err}", path.display()))?;
    let mut img = reader
        .decode()
        .map_err(|err| format!("decode image {}: {err}", path.display()))?;
    if img.width() > MAX_IMAGE_WIDTH || img.height() > MAX_IMAGE_HEIGHT {
        img = img.resize(
            MAX_IMAGE_WIDTH,
            MAX_IMAGE_HEIGHT,
            image::imageops::FilterType::Triangle,
        );
    }
    let rgba = img.to_rgba8();
    let dims = rgba.dimensions();
    Ok((dims, rgba.into_raw()))
}

/// Source descriptor for [`FfmpegVideoDecoder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoSource {
    /// Local video file on disk (looped continuously with `-stream_loop -1`).
    LocalFile(PathBuf),
    /// Resolved HTTP(S) stream URL (e.g. YouTube local proxy or HLS manifest).
    StreamUrl(String),
    /// Native macOS display capture via `ffmpeg` `avfoundation` (milestone 4c-5).
    Screen { display_index: u32 },
}

/// Validate that a stream URL is safe to hand to `ffmpeg` (local YouTube proxy
/// on `127.0.0.1` or an `https://` URL).
fn validate_stream_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if trimmed.starts_with("http://127.0.0.1:") || trimmed.starts_with("https://") {
        Ok(())
    } else {
        Err("native video stream URL must be https:// or local 127.0.0.1 proxy".into())
    }
}

/// Sequence number and tightly-packed RGBA8 bytes of one decoded video frame.
type DecodedVideoFrame = (u64, Arc<Vec<u8>>);

/// Explicit lifecycle state of a background native media stream
/// ([`FfmpegVideoDecoder`] or [`NativeWebcamCapture`]) (R-M7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaStreamState {
    /// Stream worker is actively decoding or capturing frames.
    Running,
    /// Stream reached end-of-file cleanly without an explicit stop request.
    Eof,
    /// Stream terminated due to an I/O, decoder, or device error.
    Faulted(String),
    /// Stream was explicitly stopped by its owner.
    Stopped,
}

impl MediaStreamState {
    /// Deterministic state label for diagnostics.
    #[must_use]
    pub fn state_name(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Eof => "eof",
            Self::Faulted(_) => "faulted",
            Self::Stopped => "stopped",
        }
    }
}

fn set_stream_state(slot: &Mutex<MediaStreamState>, next: MediaStreamState) {
    let mut guard = match slot.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    *guard = next;
}

/// Background `ffmpeg` rawvideo (`rgba`) decoder for a single Mix video or
/// YouTube layer.
pub struct FfmpegVideoDecoder {
    source: VideoSource,
    size: (u32, u32),
    latest: Arc<Mutex<Option<DecodedVideoFrame>>>,
    state: Arc<Mutex<MediaStreamState>>,
    stop: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    thread: Option<JoinHandle<()>>,
}

impl FfmpegVideoDecoder {
    /// Spawn an `ffmpeg` decoder writing `size` RGBA8 frames at `fps` into a
    /// latest-frame mailbox.
    ///
    /// # Errors
    ///
    /// Returns an error if `ffmpeg` is unavailable, the source is invalid, or
    /// the child process fails to spawn.
    pub fn start(source: VideoSource, size: (u32, u32), fps: u32) -> Result<Self, String> {
        let ffmpeg = crate::commands::stream::resolve_ffmpeg_binary().ok_or_else(|| {
            "native video decoding requires ffmpeg (checked /opt/homebrew/bin/ffmpeg, /usr/local/bin/ffmpeg, and PATH)".to_string()
        })?;
        let (w, h) = (size.0.max(2), size.1.max(2));
        let fps = fps.clamp(1, 60);
        let vf = format!(
            "format=rgba,scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black@0,fps={fps}"
        );

        let mut cmd = Command::new(&ffmpeg);
        cmd.arg("-loglevel").arg("error");
        match &source {
            VideoSource::LocalFile(path) => {
                if !path.is_file() {
                    return Err(format!("video file does not exist: {}", path.display()));
                }
                cmd.args(["-re", "-stream_loop", "-1", "-i"]).arg(path);
            }
            VideoSource::StreamUrl(url) => {
                validate_stream_url(url)?;
                cmd.args([
                    "-re",
                    "-reconnect",
                    "1",
                    "-reconnect_streamed",
                    "1",
                    "-reconnect_delay_max",
                    "2",
                    "-i",
                    url,
                ]);
            }
            VideoSource::Screen { display_index } => {
                #[cfg(target_os = "macos")]
                {
                    let input = format!("Capture screen {display_index}:none");
                    cmd.args([
                        "-f",
                        "avfoundation",
                        "-framerate",
                        &fps.to_string(),
                        "-capture_cursor",
                        "0",
                        "-i",
                        &input,
                    ]);
                }
                #[cfg(not(target_os = "macos"))]
                {
                    let _ = display_index;
                    return Err(
                        "native screen capture via avfoundation is only supported on macOS".into(),
                    );
                }
            }
        }
        cmd.args([
            "-an", "-vf", &vf, "-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

        let mut spawned = cmd
            .spawn()
            .map_err(|err| format!("failed to spawn ffmpeg rawvideo decoder: {err}"))?;
        let Some(stdout) = spawned.stdout.take() else {
            let _ = spawned.kill();
            let _ = spawned.wait();
            return Err("ffmpeg rawvideo stdout pipe unavailable".to_string());
        };

        let latest = Arc::new(Mutex::new(None));
        let state = Arc::new(Mutex::new(MediaStreamState::Running));
        let stop = Arc::new(AtomicBool::new(false));
        let child = Arc::new(Mutex::new(Some(spawned)));

        let thread = {
            let latest = Arc::clone(&latest);
            let state = Arc::clone(&state);
            let stop_for_thread = Arc::clone(&stop);
            let child_for_thread = Arc::clone(&child);
            let frame_len = (w as usize) * (h as usize) * 4;
            match std::thread::Builder::new()
                .name("chromaticity-ffmpeg-video".into())
                .spawn(move || {
                    read_rawvideo_loop(stdout, frame_len, &latest, &state, &stop_for_thread);
                    kill_and_reap(&child_for_thread);
                }) {
                Ok(t) => t,
                Err(err) => {
                    stop.store(true, Ordering::Release);
                    kill_and_reap(&child);
                    return Err(format!("failed to spawn ffmpeg reader thread: {err}"));
                }
            }
        };

        Ok(Self {
            source,
            size: (w, h),
            latest,
            state,
            stop,
            child,
            thread: Some(thread),
        })
    }

    /// Source currently decoded by this instance.
    #[must_use]
    pub fn source(&self) -> &VideoSource {
        &self.source
    }

    /// Output pixel dimensions of decoded RGBA8 frames.
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Current lifecycle state of the background decoder stream.
    #[must_use]
    pub fn state(&self) -> MediaStreamState {
        match self.state.lock() {
            Ok(g) => g.clone(),
            Err(p) => p.into_inner().clone(),
        }
    }

    /// Clone the newest decoded `(seq, Arc<Vec<u8>>)` RGBA8 frame, if any.
    #[must_use]
    pub fn latest(&self) -> Option<(u64, Arc<Vec<u8>>)> {
        let guard = match self.latest.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.as_ref().map(|(seq, bytes)| (*seq, Arc::clone(bytes)))
    }
}

impl Drop for FfmpegVideoDecoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        set_stream_state(&self.state, MediaStreamState::Stopped);
        kill_and_reap(&self.child);
        if let Some(thread) = self.thread.take() {
            std::thread::spawn(move || {
                let _ = thread.join();
            });
        }
    }
}

fn kill_and_reap(child_slot: &Mutex<Option<Child>>) {
    let mut guard = match child_slot.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    if let Some(mut child) = guard.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn read_rawvideo_loop<R: Read>(
    mut stdout: R,
    frame_len: usize,
    latest: &Mutex<Option<DecodedVideoFrame>>,
    state: &Mutex<MediaStreamState>,
    stop: &AtomicBool,
) {
    let mut seq = 0u64;
    while !stop.load(Ordering::Acquire) {
        let mut buf = vec![0u8; frame_len];
        match stdout.read_exact(&mut buf) {
            Ok(()) => {
                seq = seq.saturating_add(1);
                let mut guard = match latest.lock() {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
                *guard = Some((seq, Arc::new(buf)));
            }
            Err(err) => {
                let next = if stop.load(Ordering::Acquire) {
                    MediaStreamState::Stopped
                } else if err.kind() == std::io::ErrorKind::UnexpectedEof {
                    MediaStreamState::Eof
                } else {
                    MediaStreamState::Faulted(err.to_string())
                };
                set_stream_state(state, next);
                return;
            }
        }
    }
    set_stream_state(state, MediaStreamState::Stopped);
}

/// Sequence number, pixel dimensions, and RGBA8 bytes of one webcam frame.
type DecodedWebcamFrame = (u64, (u32, u32), Arc<Vec<u8>>);

/// Consecutive webcam frame capture errors before transitioning to
/// [`MediaStreamState::Faulted`].
const MAX_CONSECUTIVE_WEBCAM_ERRORS: u32 = 30;

/// Background native webcam capture powered by `nokhwa` (`input-native`:
/// CoreMediaIO/AVFoundation on macOS, Media Foundation on Windows, V4L2 on
/// Linux; milestone 4c-5).
pub struct NativeWebcamCapture {
    device_index: u32,
    latest: Arc<Mutex<Option<DecodedWebcamFrame>>>,
    state: Arc<Mutex<MediaStreamState>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl NativeWebcamCapture {
    /// Open camera `device_index` on a dedicated capture thread and publish
    /// decoded RGBA8 frames into a latest-frame mailbox.
    ///
    /// # Errors
    ///
    /// Returns an error if no camera is available, OS camera permission is
    /// denied, or stream open fails (allowing the program thread to fall back
    /// to the webview bridge mailbox).
    pub fn start(device_index: u32) -> Result<Self, String> {
        let latest = Arc::new(Mutex::new(None));
        let state = Arc::new(Mutex::new(MediaStreamState::Running));
        let stop = Arc::new(AtomicBool::new(false));
        let (init_tx, init_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);

        let thread = {
            let latest = Arc::clone(&latest);
            let state = Arc::clone(&state);
            let stop = Arc::clone(&stop);
            std::thread::Builder::new()
                .name("chromaticity-nokhwa-webcam".into())
                .spawn(move || {
                    use nokhwa::pixel_format::RgbAFormat;
                    use nokhwa::utils::{CameraIndex, RequestedFormat, RequestedFormatType};

                    let requested = RequestedFormat::new::<RgbAFormat>(
                        RequestedFormatType::AbsoluteHighestFrameRate,
                    );
                    let mut camera =
                        match nokhwa::Camera::new(CameraIndex::Index(device_index), requested) {
                            Ok(cam) => cam,
                            Err(err) => {
                                let msg = format!("nokhwa open camera {device_index}: {err}");
                                set_stream_state(&state, MediaStreamState::Faulted(msg.clone()));
                                let _ = init_tx.send(Err(msg));
                                return;
                            }
                        };
                    if let Err(err) = camera.open_stream() {
                        let msg = format!("nokhwa start stream {device_index}: {err}");
                        set_stream_state(&state, MediaStreamState::Faulted(msg.clone()));
                        let _ = init_tx.send(Err(msg));
                        return;
                    }
                    let _ = init_tx.send(Ok(()));

                    let mut seq = 0u64;
                    let mut consecutive_errors = 0u32;
                    while !stop.load(Ordering::Acquire) {
                        let frame = match camera.frame() {
                            Ok(f) => {
                                consecutive_errors = 0;
                                f
                            }
                            Err(err) => {
                                consecutive_errors = consecutive_errors.saturating_add(1);
                                if consecutive_errors >= MAX_CONSECUTIVE_WEBCAM_ERRORS {
                                    set_stream_state(
                                        &state,
                                        MediaStreamState::Faulted(format!(
                                            "nokhwa frame capture failed ({consecutive_errors} consecutive errors): {err}"
                                        )),
                                    );
                                    let _ = camera.stop_stream();
                                    return;
                                }
                                std::thread::sleep(std::time::Duration::from_millis(16));
                                continue;
                            }
                        };
                        if let Ok(img) = frame.decode_image::<RgbAFormat>() {
                            let dims = img.dimensions();
                            let bytes = Arc::new(img.into_raw());
                            seq = seq.saturating_add(1);
                            let mut guard = match latest.lock() {
                                Ok(g) => g,
                                Err(p) => p.into_inner(),
                            };
                            *guard = Some((seq, dims, bytes));
                        }
                    }
                    set_stream_state(&state, MediaStreamState::Stopped);
                    let _ = camera.stop_stream();
                })
                .map_err(|err| format!("spawn nokhwa webcam thread: {err}"))?
        };

        match init_rx.recv_timeout(std::time::Duration::from_secs(3)) {
            Ok(Ok(())) => Ok(Self {
                device_index,
                latest,
                state,
                stop,
                thread: Some(thread),
            }),
            Ok(Err(err)) => {
                let _ = thread.join();
                Err(err)
            }
            Err(_) => {
                stop.store(true, Ordering::Release);
                set_stream_state(
                    &state,
                    MediaStreamState::Faulted("nokhwa camera initialization timed out".into()),
                );
                Err("nokhwa camera initialization timed out".into())
            }
        }
    }

    /// Camera device index opened by this capture handle.
    #[must_use]
    pub fn device_index(&self) -> u32 {
        self.device_index
    }

    /// Current lifecycle state of the webcam capture stream.
    #[must_use]
    pub fn state(&self) -> MediaStreamState {
        match self.state.lock() {
            Ok(g) => g.clone(),
            Err(p) => p.into_inner().clone(),
        }
    }

    /// Clone the newest decoded `(seq, (w, h), Arc<Vec<u8>>)` RGBA8 frame, if any.
    #[must_use]
    pub fn latest(&self) -> Option<DecodedWebcamFrame> {
        let guard = match self.latest.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard
            .as_ref()
            .map(|(seq, size, bytes)| (*seq, *size, Arc::clone(bytes)))
    }

    /// Construct a deterministic test double in `initial_state` without opening hardware.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn mock_with_state(device_index: u32, initial_state: MediaStreamState) -> Self {
        Self {
            device_index,
            latest: Arc::new(Mutex::new(None)),
            state: Arc::new(Mutex::new(initial_state)),
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
        }
    }
}

impl Drop for NativeWebcamCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        set_stream_state(&self.state, MediaStreamState::Stopped);
        if let Some(thread) = self.thread.take() {
            std::thread::spawn(move || {
                let _ = thread.join();
            });
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    //! Evidence: EV-RENDER-CONFORMANCE (T2) — native Rust text (cosmic-text),
    //! static image (PNG/RGBA), and ffmpeg rawvideo decoders produce valid
    //! straight-alpha RGBA8 frames for the Mix program compositor.

    use std::io;
    use std::process::Command;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    use super::{
        FfmpegVideoDecoder, MediaStreamState, TextRenderer, VideoSource, decode_image_file,
        is_supported_image_path, read_rawvideo_loop, validate_stream_url,
    };

    #[test]
    fn text_renderer_draws_visible_centered_pixels_in_requested_color() {
        let mut renderer = TextRenderer::new();
        let size = (320, 180);
        let rgba = renderer.render_rgba("CHROMATICITY", [255, 64, 32], size);
        assert_eq!(rgba.len(), (size.0 * size.1 * 4) as usize);

        // Corners must stay transparent.
        assert_eq!(rgba[3], 0, "top-left corner should be transparent");

        // At least some pixels near the center band must be painted in the red-dominant fg color.
        let mut red_fg_pixels = 0usize;
        for y in 40..140 {
            for x in 20..300 {
                let idx = ((y * size.0 + x) as usize) * 4;
                if rgba[idx + 3] > 180 && rgba[idx] > 200 && rgba[idx + 1] < 100 {
                    red_fg_pixels += 1;
                }
            }
        }
        assert!(
            red_fg_pixels > 20,
            "expected visible foreground text pixels, got {red_fg_pixels}"
        );
    }

    #[test]
    fn decode_image_file_loads_rgba_png_and_preserves_alpha() {
        let dir = std::env::temp_dir().join("chromaticity-native-media-test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("sample.png");
        let mut img = image::RgbaImage::new(4, 4);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = if x == 0 && y == 0 {
                image::Rgba([0, 0, 0, 0])
            } else {
                image::Rgba([40, 180, 240, 200])
            };
        }
        img.save(&path).expect("save sample png");
        assert!(is_supported_image_path(&path));

        let (dims, rgba) = decode_image_file(&path).expect("decode png");
        let _ = std::fs::remove_file(&path);
        assert_eq!(dims, (4, 4));
        assert_eq!(&rgba[0..4], &[0, 0, 0, 0]);
        assert_eq!(&rgba[4..8], &[40, 180, 240, 200]);
    }

    #[test]
    fn validate_stream_url_allows_only_https_or_local_proxy() {
        assert!(validate_stream_url("https://rr1---sn.googlevideo.com/videoplayback").is_ok());
        assert!(validate_stream_url("http://127.0.0.1:49152/stream/abc").is_ok());
        assert!(validate_stream_url("file:///etc/passwd").is_err());
        assert!(validate_stream_url("http://example.com/bad.mp4").is_err());
    }

    #[test]
    fn ffmpeg_video_decoder_decodes_real_video_frames_when_ffmpeg_installed() {
        let Some(ffmpeg) = crate::commands::stream::resolve_ffmpeg_binary() else {
            return;
        };
        let dir = std::env::temp_dir().join("chromaticity-native-media-test");
        let _ = std::fs::create_dir_all(&dir);
        let mp4 = dir.join("blue-test.mp4");
        let generated = Command::new(&ffmpeg)
            .args([
                "-y",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=64x64:d=0.5",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&mp4)
            .status();
        let Ok(status) = generated else {
            return;
        };
        if !status.success() {
            return;
        }

        let decoder = FfmpegVideoDecoder::start(VideoSource::LocalFile(mp4.clone()), (64, 64), 30)
            .expect("start ffmpeg decoder");
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut frame = None;
        while Instant::now() < deadline {
            if let Some(f) = decoder.latest() {
                frame = Some(f);
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(decoder);
        let _ = std::fs::remove_file(&mp4);

        let (seq, bytes) = frame.expect("expected at least one decoded RGBA frame from ffmpeg");
        assert!(seq >= 1);
        assert_eq!(bytes.len(), 64 * 64 * 4);
        let center = (32 * 64 + 32) * 4;
        assert!(
            bytes[center + 2] > 200 && bytes[center] < 40 && bytes[center + 3] == 255,
            "center pixel should be opaque blue, got {:?}",
            &bytes[center..center + 4]
        );
    }

    #[test]
    fn read_rawvideo_loop_reports_eof_after_clean_stream_end() {
        let data = vec![42u8; 16]; // 1 frame of 16 bytes, then EOF.
        let latest = Mutex::new(None);
        let state = Mutex::new(MediaStreamState::Running);
        let stop = AtomicBool::new(false);

        read_rawvideo_loop(io::Cursor::new(data), 16, &latest, &state, &stop);

        assert_eq!(*state.lock().unwrap(), MediaStreamState::Eof);
        assert_eq!(state.lock().unwrap().state_name(), "eof");
        let (seq, frame) = latest.lock().unwrap().clone().expect("one frame decoded");
        assert_eq!(seq, 1);
        assert_eq!(frame.len(), 16);
    }

    #[test]
    fn read_rawvideo_loop_reports_faulted_on_io_error() {
        struct BrokenPipeReader;
        impl io::Read for BrokenPipeReader {
            fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "decoder pipe broken",
                ))
            }
        }

        let latest = Mutex::new(None);
        let state = Mutex::new(MediaStreamState::Running);
        let stop = AtomicBool::new(false);

        read_rawvideo_loop(BrokenPipeReader, 16, &latest, &state, &stop);

        let final_state = state.lock().unwrap().clone();
        assert_eq!(final_state.state_name(), "faulted");
        assert!(
            matches!(final_state, MediaStreamState::Faulted(msg) if msg.contains("decoder pipe broken")),
            "expected Faulted with error detail"
        );
    }

    #[test]
    fn read_rawvideo_loop_reports_stopped_when_stop_flag_is_set() {
        let data = vec![0u8; 32];
        let latest = Mutex::new(None);
        let state = Mutex::new(MediaStreamState::Running);
        let stop = AtomicBool::new(true);

        read_rawvideo_loop(io::Cursor::new(data), 16, &latest, &state, &stop);

        assert_eq!(*state.lock().unwrap(), MediaStreamState::Stopped);
        assert!(latest.lock().unwrap().is_none());
    }
}
