// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Native GPU surface for the stage output window (milestone 1b).
//!
//! With `graphics.native_output` on, the output window keeps its webview
//! (keyboard shortcuts, fullscreen, hidden cursor) but the picture comes
//! from a `wgpu` surface on the same window: wgpu-hal's `CAMetalLayer` sits
//! above the webview, so no frame is read back or sent over IPC.
//!
//! A dedicated thread runs the loop, in this order each frame:
//! 1. take the latest window size (from window events; no calls into the
//!    main thread), then acquire a swapchain image, waiting for vsync
//!    *without* holding any shared lock;
//! 2. blackout → black, strobe → white (from [`crate::live_fx`]);
//!    otherwise gather the same frame inputs as the webview preview,
//!    lock the shared GPU engine, render the scene to a texture and draw
//!    it through the Meta pass into the image, unlock;
//! 3. present.
//!
//! Every five seconds the thread logs the presented frame rate, size and
//! swapchain format to stderr. Known limits: the Mix program feed is not
//! shown (milestone 4); when the webview preview renders at a different
//! size, the single-pass scene target is reallocated as the two
//! alternate, and `script.js` ticks once per consumer per frame.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use chromaticity_render::SurfacePresenter;
use tauri::{AppHandle, Manager, WebviewWindow, WindowEvent};

use crate::commands::render::gather_frame_inputs;
use crate::state::AppState;

/// Largest scene render size; the surface may be larger (scaled up).
const MAX_RENDER: (u32, u32) = (1920, 1080);

/// How often the loop logs its presented frame rate.
const REPORT_EVERY: Duration = Duration::from_secs(5);

/// A running native output loop.
pub struct NativeOutputHandle {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl NativeOutputHandle {
    /// Ask the loop to stop; the thread is joined off the calling thread so
    /// a caller on the main thread never waits on a vsync.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            std::thread::spawn(move || {
                let _ = thread.join();
            });
        }
    }
}

fn pack(size: (u32, u32)) -> u64 {
    (u64::from(size.0) << 32) | u64::from(size.1)
}

fn unpack(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, v as u32)
}

/// Scene render size for a surface of `surface` pixels: the same aspect,
/// scaled down to fit [`MAX_RENDER`], never zero.
#[must_use]
pub fn render_size(surface: (u32, u32)) -> (u32, u32) {
    let (w, h) = (surface.0.max(1), surface.1.max(1));
    let scale = (f64::from(MAX_RENDER.0) / f64::from(w))
        .min(f64::from(MAX_RENDER.1) / f64::from(h))
        .min(1.0);
    (
        ((f64::from(w) * scale).round() as u32).max(1),
        ((f64::from(h) * scale).round() as u32).max(1),
    )
}

/// Stop the running native output loop, if any.
pub fn stop(app: &AppHandle) {
    let state = app.state::<AppState>();
    let handle = match state.native_output.lock() {
        Ok(mut g) => g.take(),
        Err(p) => p.into_inner().take(),
    };
    if let Some(handle) = handle {
        handle.stop();
    }
}

/// Create the surface on `window` and start the loop. Must run on the main
/// thread (macOS attaches the Metal layer there).
///
/// # Errors
///
/// Returns a message when the renderer or the surface cannot be created.
pub fn start(app: &AppHandle, window: &WebviewWindow) -> Result<(), String> {
    stop(app);
    let size = window
        .inner_size()
        .map_err(|e| format!("output window size: {e}"))?;
    let size = (size.width.max(1), size.height.max(1));
    let state = app.state::<AppState>();
    let presenter = {
        let mut gpu = match state.gpu_renderer.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let renderer = gpu.renderer()?;
        SurfacePresenter::new(renderer, window.clone(), size)
            .map_err(|e| format!("native output surface: {e}"))?
    };
    eprintln!(
        "[chromaticity-shell] native output: surface {}x{}, formats {:?}",
        size.0,
        size.1,
        presenter.formats()
    );

    let stop = Arc::new(AtomicBool::new(false));
    let latest_size = Arc::new(AtomicU64::new(pack(size)));
    {
        let stop = Arc::clone(&stop);
        let latest_size = Arc::clone(&latest_size);
        window.on_window_event(move |event| match event {
            WindowEvent::Resized(s) => {
                latest_size.store(pack((s.width, s.height)), Ordering::Relaxed)
            }
            WindowEvent::Destroyed => stop.store(true, Ordering::Relaxed),
            _ => {}
        });
    }

    let thread = {
        let app = app.clone();
        let stop = Arc::clone(&stop);
        std::thread::Builder::new()
            .name("chromaticity-native-output".into())
            .spawn(move || run(&app, presenter, &stop, &latest_size))
            .map_err(|e| format!("native output thread: {e}"))?
    };
    let handle = NativeOutputHandle {
        stop,
        thread: Some(thread),
    };
    match state.native_output.lock() {
        Ok(mut g) => *g = Some(handle),
        Err(p) => *p.into_inner() = Some(handle),
    }
    Ok(())
}

const BLACK: [f64; 4] = [0.0, 0.0, 0.0, 1.0];
const WHITE: [f64; 4] = [1.0, 1.0, 1.0, 1.0];

fn run(
    app: &AppHandle,
    mut presenter: SurfacePresenter,
    stop: &AtomicBool,
    latest_size: &AtomicU64,
) {
    let state = app.state::<AppState>();
    let mut window_start = Instant::now();
    let mut presented = 0u32;
    let mut skipped = 0u32;
    let mut scene_frames = 0u32;
    let mut lock_wait = Duration::ZERO;
    let mut render_time = Duration::ZERO;
    while !stop.load(Ordering::Relaxed) {
        presenter.resize(unpack(latest_size.load(Ordering::Relaxed)));
        let frame = match presenter.acquire() {
            Ok(Some(frame)) => frame,
            Ok(None) => {
                skipped += 1;
                std::thread::sleep(Duration::from_millis(4));
                continue;
            }
            Err(err) => {
                eprintln!("[chromaticity-shell] native output stopped: {err}");
                break;
            }
        };

        let fx = {
            let guard = match state.state.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            crate::live_fx::live_fx(&guard)
        };
        if fx.blackout {
            presenter.draw_solid(&frame, BLACK);
        } else if fx.strobe {
            presenter.draw_solid(&frame, WHITE);
        } else {
            let inputs = gather_frame_inputs(&state);
            let (rw, rh) = render_size(frame.size());
            let (media_seq, media_frame) = crate::commands::media::scene_media_snapshot(&state);
            let drawn = {
                let wait_start = Instant::now();
                let mut gpu = match state.gpu_renderer.lock() {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
                let render_start = Instant::now();
                lock_wait += render_start - wait_start;
                let result = gpu
                    .sync_media(media_seq, media_frame.as_deref())
                    .and_then(|()| {
                        gpu.render_frame_visit(
                            rw,
                            rh,
                            inputs.elapsed_secs,
                            inputs.frame,
                            &inputs.audio,
                            inputs.controls,
                            &inputs.bpm_override,
                            |_, texture| presenter.draw_scene(&frame, texture, &inputs.meta),
                        )
                    });
                render_time += render_start.elapsed();
                result
            };
            match drawn {
                Ok(()) => scene_frames += 1,
                // No active scene (or it failed): show black, like the canvas.
                Err(_) => presenter.draw_solid(&frame, BLACK),
            }
        }
        let size = frame.size();
        frame.present();
        presented += 1;

        let elapsed = window_start.elapsed();
        if elapsed >= REPORT_EVERY {
            eprintln!(
                "[chromaticity-shell] native output: {:.1} fps presented ({} with a scene, mean lock wait {:.2} ms, mean render {:.2} ms), {} skipped, surface {}x{}, render {}x{}",
                f64::from(presented) / elapsed.as_secs_f64(),
                scene_frames,
                lock_wait.as_secs_f64() * 1000.0 / f64::from(scene_frames.max(1)),
                render_time.as_secs_f64() * 1000.0 / f64::from(scene_frames.max(1)),
                skipped,
                size.0,
                size.1,
                render_size(size).0,
                render_size(size).1,
            );
            window_start = Instant::now();
            presented = 0;
            skipped = 0;
            scene_frames = 0;
            lock_wait = Duration::ZERO;
            render_time = Duration::ZERO;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_size_keeps_aspect_and_caps_at_1080p() {
        assert_eq!(render_size((1280, 720)), (1280, 720));
        assert_eq!(render_size((2880, 1800)), (1728, 1080));
        assert_eq!(render_size((3840, 2160)), (1920, 1080));
        assert_eq!(render_size((0, 0)), (1, 1));
    }

    #[test]
    fn size_packing_round_trips() {
        assert_eq!(unpack(pack((2880, 1800))), (2880, 1800));
    }
}
