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

/// Explicit lifecycle state machine for the native GPU stage-output loop.
///
/// Replaces `Option<NativeOutputHandle>` so `Drop` guarantees thread cleanup,
/// `WindowEvent::Destroyed` and `presenter.acquire()` errors transition out of
/// `Running`, and `open_output_window` exposes `Starting` while the main-thread
/// surface attachment is queued.
#[derive(Default)]
pub enum NativeOutputState {
    /// No native stage output is active.
    #[default]
    Idle,
    /// Native output startup has been queued on the main thread (awaiting surface creation).
    Starting,
    /// Native output render loop is actively running on its dedicated thread.
    Running {
        stop: Arc<AtomicBool>,
        render_thread: Option<JoinHandle<()>>,
    },
    /// Native output terminated due to a fatal surface/presenter error.
    Faulted { reason: String },
}

impl core::fmt::Debug for NativeOutputState {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Idle => f.write_str("NativeOutputState::Idle"),
            Self::Starting => f.write_str("NativeOutputState::Starting"),
            Self::Running {
                stop,
                render_thread,
            } => f
                .debug_struct("NativeOutputState::Running")
                .field("stop_signalled", &stop.load(Ordering::Acquire))
                .field("render_thread_active", &render_thread.is_some())
                .finish(),
            Self::Faulted { reason } => f
                .debug_struct("NativeOutputState::Faulted")
                .field("reason", reason)
                .finish(),
        }
    }
}

impl NativeOutputState {
    /// Deterministic lowercase lifecycle state label for diagnostics (`inspect_state_machines`).
    #[must_use]
    pub fn state_name(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Starting => "starting",
            Self::Running { stop, .. } => {
                if stop.load(Ordering::Acquire) {
                    "stopping"
                } else {
                    "running"
                }
            }
            Self::Faulted { .. } => "faulted",
        }
    }

    /// Returns `true` while native output is either starting or actively running.
    #[must_use]
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Starting | Self::Running { .. })
    }

    /// Signal any running loop to stop and transition to [`Self::Idle`].
    ///
    /// Safe and idempotent in every state; joining happens off the calling
    /// thread (inside [`Drop`]) so main-thread callers never stall on vsync.
    pub fn stop(&mut self) {
        let prev = std::mem::replace(self, Self::Idle);
        drop(prev);
    }

    /// Transition to [`Self::Idle`] or [`Self::Faulted`] only if `self` is
    /// still [`Self::Running`] for the exact same `stop` handle.
    ///
    /// When `from_render_thread` is `true`, detaches `render_thread` without
    /// spawning a self-joiner because the render thread itself is exiting now.
    fn finish_running_if_same(
        &mut self,
        expected_stop: &Arc<AtomicBool>,
        fault_reason: Option<String>,
        from_render_thread: bool,
    ) -> bool {
        let is_same = match self {
            Self::Running { stop, .. } => Arc::ptr_eq(stop, expected_stop),
            _ => false,
        };
        if !is_same {
            return false;
        }
        let next = match fault_reason {
            Some(reason) => Self::Faulted { reason },
            None => Self::Idle,
        };
        let mut prev = std::mem::replace(self, next);
        if from_render_thread {
            if let Self::Running { render_thread, .. } = &mut prev {
                let _ = render_thread.take();
            }
        }
        drop(prev);
        true
    }
}

impl Drop for NativeOutputState {
    fn drop(&mut self) {
        if let Self::Running {
            stop,
            render_thread,
        } = self
        {
            stop.store(true, Ordering::Release);
            if let Some(thread) = render_thread.take() {
                std::thread::spawn(move || {
                    let _ = thread.join();
                });
            }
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

/// Mark native output as [`NativeOutputState::Starting`] while main-thread
/// surface attachment is queued by `open_output_window`.
pub fn mark_starting(app: &AppHandle) {
    let state = app.state::<AppState>();
    let mut guard = match state.native_output.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    guard.stop();
    *guard = NativeOutputState::Starting;
}

/// Record a startup/queueing failure by transitioning to [`NativeOutputState::Faulted`].
pub fn mark_faulted(app: &AppHandle, reason: String) {
    let state = app.state::<AppState>();
    let mut guard = match state.native_output.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    guard.stop();
    *guard = NativeOutputState::Faulted { reason };
}

/// Stop the running native output loop, if any.
pub fn stop(app: &AppHandle) {
    let state = app.state::<AppState>();
    let mut guard = match state.native_output.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    guard.stop();
}

/// Create the surface on `window` and start the loop. Must run on the main
/// thread (macOS attaches the Metal layer there).
///
/// # Errors
///
/// Returns a message when the renderer or the surface cannot be created.
pub fn start(app: &AppHandle, window: &WebviewWindow) -> Result<(), String> {
    stop(app);
    let size = match window.inner_size() {
        Ok(s) => (s.width.max(1), s.height.max(1)),
        Err(e) => {
            let reason = format!("output window size: {e}");
            mark_faulted(app, reason.clone());
            return Err(reason);
        }
    };
    let state = app.state::<AppState>();
    let presenter = {
        let mut gpu = match state.gpu_renderer.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let renderer = match gpu.renderer() {
            Ok(r) => r,
            Err(reason) => {
                drop(gpu);
                mark_faulted(app, reason.clone());
                return Err(reason);
            }
        };
        match SurfacePresenter::new(renderer, window.clone(), size) {
            Ok(p) => p,
            Err(e) => {
                drop(gpu);
                let reason = format!("native output surface: {e}");
                mark_faulted(app, reason.clone());
                return Err(reason);
            }
        }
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
        let app_for_events = app.clone();
        let stop = Arc::clone(&stop);
        let latest_size = Arc::clone(&latest_size);
        window.on_window_event(move |event| match event {
            WindowEvent::Resized(s) => {
                latest_size.store(pack((s.width, s.height)), Ordering::Release);
            }
            WindowEvent::Destroyed => {
                stop.store(true, Ordering::Release);
                let state = app_for_events.state::<AppState>();
                let mut guard = match state.native_output.lock() {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
                let _ = guard.finish_running_if_same(&stop, None, false);
            }
            _ => {}
        });
    }

    // The webview (and its CSS `cursor: none`) is hidden in native mode.
    crate::output_cursor::start(app, window, Arc::clone(&stop));

    let thread = {
        let app_thread = app.clone();
        let stop_for_thread = Arc::clone(&stop);
        match std::thread::Builder::new()
            .name("chromaticity-native-output".into())
            .spawn(move || {
                crate::app_nap::with_app_nap_disabled(
                    "Chromaticity native stage output",
                    move || {
                        run(&app_thread, presenter, &stop_for_thread, &latest_size);
                    },
                );
            }) {
            Ok(t) => t,
            Err(e) => {
                stop.store(true, Ordering::Release);
                let reason = format!("native output thread: {e}");
                mark_faulted(app, reason.clone());
                return Err(reason);
            }
        }
    };
    let next_state = NativeOutputState::Running {
        stop,
        render_thread: Some(thread),
    };
    match state.native_output.lock() {
        Ok(mut g) => *g = next_state,
        Err(p) => *p.into_inner() = next_state,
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
    stop: &Arc<AtomicBool>,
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
    let mut fault_reason: Option<String> = None;
    while !stop.load(Ordering::Acquire) {
        presenter.resize(unpack(latest_size.load(Ordering::Acquire)));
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
                stop.store(true, Ordering::Release);
                fault_reason = Some(err.to_string());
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
                match inputs.spectrum_64 {
                    Some(bins) => gpu.set_spectrum_64(bins),
                    None => gpu.clear_spectrum_64(),
                }
                match inputs.waveform_64 {
                    Some(samples) => gpu.set_waveform_64(&samples),
                    None => gpu.clear_waveform_64(),
                }
                gpu.set_script_uniforms(inputs.script_uniforms.clone());
                gpu.sync_media(media_seq, media_frame.as_deref())
                    .and_then(|()| {
                        gpu.render_frame_visit_with_clock(
                            rw,
                            rh,
                            inputs.elapsed_secs,
                            inputs.frame,
                            &inputs.audio,
                            inputs.controls,
                            &inputs.bpm_override,
                            inputs.external_clock,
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
    // Guarantee the cursor thread stops and `AppState::native_output` never
    // permanently reports `"running"` or `"stopping"` after the thread exits.
    stop.store(true, Ordering::Release);
    let mut guard = match state.native_output.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let _ = guard.finish_running_if_same(stop, fault_reason, true);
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
    //! Evidence: EV-RENDER-CONFORMANCE (T1) — validates native stage output
    //! scaling, Mix hold/fallback policy, and `NativeOutputState` lifecycle
    //! transitions (`Idle`, `Starting`, `Running`, `Faulted`) with `Drop` cleanup.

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

    #[test]
    fn native_output_state_transitions_and_drop_signals_stop() {
        let mut state = NativeOutputState::default();
        assert_eq!(state.state_name(), "idle");
        assert!(!state.is_active());

        state = NativeOutputState::Starting;
        assert_eq!(state.state_name(), "starting");
        assert!(state.is_active());

        let stop = Arc::new(AtomicBool::new(false));
        let stop_for_thread = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            while !stop_for_thread.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        state = NativeOutputState::Running {
            stop: Arc::clone(&stop),
            render_thread: Some(thread),
        };
        assert_eq!(state.state_name(), "running");
        assert!(state.is_active());

        // Presenter acquire error transitions Running -> Faulted and sets stop.
        assert!(state.finish_running_if_same(&stop, Some("surface lost".into()), false));
        assert_eq!(state.state_name(), "faulted");
        assert!(!state.is_active());
        assert!(stop.load(Ordering::Acquire));

        // Dropping a Running state guarantees the thread is signaled to stop.
        let drop_stop = Arc::new(AtomicBool::new(false));
        let drop_stop_bg = Arc::clone(&drop_stop);
        let drop_thread = std::thread::spawn(move || {
            while !drop_stop_bg.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        let running = NativeOutputState::Running {
            stop: Arc::clone(&drop_stop),
            render_thread: Some(drop_thread),
        };
        assert!(!drop_stop.load(Ordering::Acquire));
        drop(running);
        assert!(drop_stop.load(Ordering::Acquire));
    }
}
