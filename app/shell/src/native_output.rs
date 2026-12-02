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
//! Every five seconds the thread logs the presented frame rate and the
//! p50 / p99 / max of the present interval, the vsync wait in `acquire`,
//! the GPU-engine lock wait and the inputs-to-present time
//! ([`crate::frame_stats`]). While Mix sends program frames
//! ([`crate::program_feed`], milestone 4b) the output shows those instead
//! of the active scene. Known limits: when the webview preview renders at
//! a different size, the single-pass scene target is reallocated as the
//! two alternate, and `script.js` ticks once per consumer per frame.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use chromaticity_render::SurfacePresenter;
use tauri::{AppHandle, Manager, WebviewWindow, WindowEvent};

use crate::commands::render::{MetaColorConfig, gather_frame_inputs};
use crate::frame_stats::{Durations, FramePacing, REPORT_EVERY};
use crate::state::AppState;

/// Largest scene render size; the surface may be larger (scaled up).
const MAX_RENDER: (u32, u32) = (1920, 1080);

/// A running native output loop.
pub struct NativeOutputHandle {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl NativeOutputHandle {
    /// Deterministic lowercase lifecycle state label for diagnostics (`inspect_state_machines`).
    #[must_use]
    pub fn state_name(&self) -> &'static str {
        if self.stop.load(Ordering::Relaxed) {
            "stopping"
        } else {
            "running"
        }
    }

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

    // The webview (and its CSS `cursor: none`) is hidden in native mode.
    crate::output_cursor::start(app, window, Arc::clone(&stop));

    let thread = {
        let app = app.clone();
        let stop = Arc::clone(&stop);
        std::thread::Builder::new()
            .name("chromaticity-native-output".into())
            .spawn(move || {
                crate::app_nap::with_app_nap_disabled(
                    "Chromaticity native stage output",
                    move || {
                        run(&app, presenter, &stop, &latest_size);
                    },
                );
            })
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

/// The Mix program frame to show, if any: the newest one while frames
/// keep arriving; after they stop (Mix's window hidden), the last one when
/// `graphics.native_output_hold_mix` is on, else none (the scene). Closing
/// Mix clears the feed, so it always returns to the scene.
fn mix_program_frame(state: &AppState, now: Instant) -> Option<(u64, Arc<Vec<u8>>)> {
    if let Some(frame) = state.program_feed.fresh(now) {
        return Some(frame);
    }
    let hold = match state.settings.lock() {
        Ok(g) => g.graphics.native_output_hold_mix,
        Err(p) => p.into_inner().graphics.native_output_hold_mix,
    };
    if hold {
        state.program_feed.latest()
    } else {
        None
    }
}

fn run(
    app: &AppHandle,
    mut presenter: SurfacePresenter,
    stop: &AtomicBool,
    latest_size: &AtomicU64,
) {
    let state = app.state::<AppState>();
    let mut window_start = Instant::now();
    let mut skipped = 0u32;
    let mut scene_frames = 0u32;
    // Last decoded Mix program frame (4b JPEG fallback): (seq, size, rgba).
    let mut program: Option<(u64, (u32, u32), Vec<u8>)> = None;
    // Last zero-copy GPU program frame seq (4c-2 shell program thread).
    let mut last_gpu_program_seq: Option<u64> = None;
    let mut program_frames = 0u32;
    // New Mix program frames decoded (how fast Mix is actually sending).
    let mut program_new = 0u32;
    let mut program_errors = 0u32;
    // Time blocked waiting for a swapchain image (vsync back-pressure).
    let mut acquire_wait = Durations::default();
    // Time waiting for the shared GPU engine lock.
    let mut lock_wait = Durations::default();
    // From the acquired image to the `present` call: inputs, render, Meta
    // pass (CPU-side encode and submit; GPU execution is not included).
    let mut pipeline = Durations::default();
    // Interval between successive `present` calls.
    let mut pacing = FramePacing::default();
    while !stop.load(Ordering::Relaxed) {
        presenter.resize(unpack(latest_size.load(Ordering::Relaxed)));
        let acquire_start = Instant::now();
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
        let acquired = Instant::now();
        acquire_wait.push(acquired - acquire_start);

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
        } else if let Some((seq, tex)) = state.program_output.latest() {
            // Mix is live on the shell GPU program thread (milestone 4c-2):
            // present its composited texture zero-copy, without Meta controls.
            program = None;
            if last_gpu_program_seq != Some(seq) {
                last_gpu_program_seq = Some(seq);
                program_new += 1;
            }
            presenter.draw_scene(&frame, &tex, &MetaColorConfig::default());
            program_frames += 1;
        } else if let Some((seq, jpeg)) = mix_program_frame(&state, Instant::now()) {
            // Legacy 4b JPEG fallback when the shell program thread is inactive.
            last_gpu_program_seq = None;
            // Mix is live: show its composited program (milestone 4b),
            // decoding only when a new frame has arrived. Like the canvas
            // output's mirror, the Meta controls are not applied to it.
            if program.as_ref().map(|p| p.0) != Some(seq) {
                match crate::program_feed::decode_rgba(&jpeg) {
                    Ok((size, rgba)) => {
                        program = Some((seq, size, rgba));
                        program_new += 1;
                    }
                    Err(err) => {
                        if program_errors == 0 {
                            eprintln!("[chromaticity-shell] native output: {err}");
                        }
                        program_errors += 1;
                    }
                }
            }
            match program.as_ref() {
                Some((_, size, rgba)) => {
                    if presenter
                        .draw_rgba(&frame, *size, rgba, &MetaColorConfig::default())
                        .is_ok()
                    {
                        program_frames += 1;
                    } else {
                        presenter.draw_solid(&frame, BLACK);
                    }
                }
                None => presenter.draw_solid(&frame, BLACK),
            }
        } else {
            program = None;
            last_gpu_program_seq = None;
            let inputs = gather_frame_inputs(&state);
            let (rw, rh) = render_size(frame.size());
            let (media_seq, media_frame) = crate::commands::media::scene_media_snapshot(&state);
            let drawn = {
                let wait_start = Instant::now();
                let mut gpu = match state.gpu_renderer.lock() {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
                lock_wait.push(wait_start.elapsed());
                gpu.sync_media(media_seq, media_frame.as_deref())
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
                    })
            };
            match drawn {
                Ok(()) => scene_frames += 1,
                // No active scene (or it failed): show black, like the canvas.
                Err(_) => presenter.draw_solid(&frame, BLACK),
            }
        }
        let size = frame.size();
        pipeline.push(acquired.elapsed());
        frame.present();
        let presented_at = Instant::now();
        pacing.mark(presented_at);
        match state.output_rate.lock() {
            Ok(mut m) => m.record(presented_at),
            Err(p) => p.into_inner().record(presented_at),
        }

        let elapsed = window_start.elapsed();
        if elapsed >= REPORT_EVERY {
            report(
                elapsed,
                size,
                scene_frames,
                program_frames,
                program_new,
                skipped,
                &mut pacing,
                &mut acquire_wait,
                &mut lock_wait,
                &mut pipeline,
            );
            window_start = Instant::now();
            skipped = 0;
            scene_frames = 0;
            program_frames = 0;
            program_new = 0;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn report(
    elapsed: Duration,
    size: (u32, u32),
    scene_frames: u32,
    program_frames: u32,
    program_new: u32,
    skipped: u32,
    pacing: &mut FramePacing,
    acquire_wait: &mut Durations,
    lock_wait: &mut Durations,
    pipeline: &mut Durations,
) {
    let fmt = |s: Option<crate::frame_stats::Summary>| {
        s.map_or_else(|| "n/a".to_owned(), |s| s.to_string())
    };
    let interval = pacing.drain();
    let presented = interval.map_or(0, |s| s.count);
    let (rw, rh) = render_size(size);
    eprintln!(
        "[chromaticity-shell] native output: {:.1} fps presented ({scene_frames} with a scene, {program_frames} with the Mix program from {program_new} new, {skipped} skipped), surface {}x{}, render {rw}x{rh}\n  present interval {}\n  acquire wait {}\n  lock wait {}\n  inputs to present {}",
        presented as f64 / elapsed.as_secs_f64(),
        size.0,
        size.1,
        fmt(interval),
        fmt(acquire_wait.drain()),
        fmt(lock_wait.drain()),
        fmt(pipeline.drain()),
    );
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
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
    fn a_paused_mix_falls_back_to_the_scene_unless_set_to_hold() {
        let state = AppState::new();
        let later = Instant::now() + crate::program_feed::FRESH_FOR * 2;
        assert!(mix_program_frame(&state, Instant::now()).is_none());
        let seq = state.program_feed.push(&[0xFF, 0xD8, 1]).unwrap();
        assert_eq!(
            mix_program_frame(&state, Instant::now()).map(|f| f.0),
            Some(seq)
        );
        // Frames stopped: default is the scene.
        assert!(mix_program_frame(&state, later).is_none());
        // Set to hold: the last frame stays...
        state
            .settings
            .lock()
            .unwrap()
            .graphics
            .native_output_hold_mix = true;
        assert_eq!(mix_program_frame(&state, later).map(|f| f.0), Some(seq));
        // ...until Mix closes.
        state.program_feed.clear();
        assert!(mix_program_frame(&state, later).is_none());
    }

    #[test]
    fn size_packing_round_trips() {
        assert_eq!(unpack(pack((2880, 1800))), (2880, 1800));
    }
}
