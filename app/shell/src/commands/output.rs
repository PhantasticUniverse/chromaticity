// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Dedicated secondary-display / fullscreen stage output window commands.

use serde::Serialize;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

/// Stable Tauri window label for the Chromaticity stage output window.
pub const OUTPUT_WINDOW_LABEL: &str = "chromaticity-output";

/// Serializable status snapshot of the stage output window.
#[derive(Debug, Clone, Serialize)]
pub struct OutputWindowStatus {
    pub open: bool,
    pub fullscreen: bool,
    pub width: u32,
    pub height: u32,
    /// The output is drawn by the native GPU surface; Mix then sends its
    /// program frames with `push_program_frame`.
    pub native: bool,
}

/// Newest Mix program frame for the native stage output, as a raw JPEG
/// body (milestone 4b). Shown while frames keep arriving; the output falls
/// back to the active scene 1.5 s after the last one.
///
/// # Errors
///
/// A non-raw body, a non-JPEG payload or one larger than 8 MiB.
#[tauri::command]
pub fn push_program_frame(
    app_state: tauri::State<'_, crate::state::AppState>,
    request: tauri::ipc::Request<'_>,
) -> Result<u64, String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else {
        return Err("push_program_frame expects a raw JPEG body".into());
    };
    app_state.program_feed.push(bytes)
}

/// Mix has closed: forget its last program frame, so the native output
/// returns to the active scene even when it is set to hold the last Mix
/// frame.
#[tauri::command]
pub fn clear_program_frame(app_state: tauri::State<'_, crate::state::AppState>) {
    app_state.program_feed.clear();
}

/// Serializable monitor descriptor for output routing selectors.
#[derive(Debug, Clone, Serialize)]
pub struct MonitorSummary {
    pub index: usize,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f64,
    pub is_primary: bool,
}

/// Enumerate attached OS displays for stage output routing.
#[tauri::command]
pub fn list_output_monitors(app: AppHandle) -> Result<Vec<MonitorSummary>, String> {
    let monitors = app
        .available_monitors()
        .map_err(|err| format!("failed to query monitors: {err}"))?;
    let primary_name = app
        .primary_monitor()
        .ok()
        .flatten()
        .and_then(|m| m.name().cloned());

    Ok(monitors
        .into_iter()
        .enumerate()
        .map(|(index, m)| {
            let name = m
                .name()
                .cloned()
                .unwrap_or_else(|| format!("Display {}", index + 1));
            let is_primary = primary_name.as_deref() == Some(name.as_str()) || index == 0;
            MonitorSummary {
                index,
                name,
                width: m.size().width,
                height: m.size().height,
                scale_factor: m.scale_factor(),
                is_primary,
            }
        })
        .collect())
}

/// Open (or focus) the dedicated Chromaticity stage output window.
///
/// When `monitor_index` is omitted and a secondary display is connected,
/// automatically places the output window on the secondary display.
#[tauri::command]
pub fn open_output_window(
    app: AppHandle,
    fullscreen: Option<bool>,
    monitor_index: Option<usize>,
) -> Result<OutputWindowStatus, String> {
    let want_fullscreen = fullscreen.unwrap_or(false);
    if let Some(existing) = app.get_webview_window(OUTPUT_WINDOW_LABEL) {
        let _ = existing.set_fullscreen(want_fullscreen);
        let _ = existing.set_focus();
        return window_status(&existing);
    }

    let monitors = app.available_monitors().unwrap_or_default();
    let chosen_monitor = monitor_index
        .and_then(|idx| monitors.get(idx))
        .or_else(|| monitors.get(1))
        .or_else(|| monitors.first());

    // Milestone 1b: with `graphics.native_output` the picture comes from a
    // GPU surface on this window and the page only handles input.
    let native = {
        let state = app.state::<crate::state::AppState>();
        let guard = match state.settings.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        // `CHROMA_NATIVE_OUTPUT=1` forces it on for smoke tests without
        // touching the operator's settings file.
        guard.graphics.native_output || std::env::var("CHROMA_NATIVE_OUTPUT").as_deref() == Ok("1")
    };
    let url = if native {
        "index.html?mode=output&native=1"
    } else {
        "index.html?mode=output"
    };
    let mut builder =
        WebviewWindowBuilder::new(&app, OUTPUT_WINDOW_LABEL, WebviewUrl::App(url.into()))
            .title("Chromaticity Output")
            .decorations(!want_fullscreen)
            .fullscreen(want_fullscreen)
            .inner_size(1280.0, 720.0);

    if let Some(mon) = chosen_monitor {
        let pos = mon.position();
        builder = builder.position(f64::from(pos.x), f64::from(pos.y));
    }

    let window = builder
        .build()
        .map_err(|err| format!("failed to open output window: {err}"))?;
    if native {
        // Transition to `Starting` before queueing so `window_status` immediately
        // reports `native: true` instead of racing main-thread surface creation.
        crate::native_output::mark_starting(&app);
        // The surface must be created on the main thread; queue it there
        // rather than assume which thread this command runs on.
        let app_main = app.clone();
        let window_main = window.clone();
        let queued = app.run_on_main_thread(move || {
            match crate::native_output::start(&app_main, &window_main) {
                Ok(()) => native_output_chrome(&window_main),
                Err(err) => {
                    eprintln!(
                        "[chromaticity-shell] native output unavailable, using the canvas path: {err}"
                    );
                    let _ = window_main.eval("location.replace('index.html?mode=output')");
                }
            }
        });
        if let Err(err) = queued {
            eprintln!("[chromaticity-shell] native output not started: {err}");
            crate::native_output::mark_faulted(&app, format!("native output not started: {err}"));
        }
    }
    window_status(&window)
}

/// Window chrome for native output mode. The webview is drawn above the
/// surface's Metal layer, so it is hidden and the window shows only the
/// GPU picture, the way dedicated live-visuals apps treat their output:
/// no UI inside it, driven from the main window (the top bar's fullscreen
/// toggle) or the system's own fullscreen command (View → Enter Full
/// Screen, Ctrl-Cmd-F, which acts on whichever window is focused). The
/// webview's own F / Esc / double-click handling goes with it; the
/// pointer is hidden by [`crate::output_cursor`], started with the loop.
fn native_output_chrome(window: &tauri::WebviewWindow) {
    let webview: &tauri::Webview = window.as_ref();
    if let Err(err) = webview.hide() {
        eprintln!("[chromaticity-shell] could not hide the output webview: {err}");
    }
}

/// Close the stage output window if open.
#[tauri::command]
pub fn close_output_window(app: AppHandle) -> Result<OutputWindowStatus, String> {
    crate::native_output::stop(&app);
    if let Some(window) = app.get_webview_window(OUTPUT_WINDOW_LABEL) {
        window
            .close()
            .map_err(|err| format!("failed to close output window: {err}"))?;
    }
    Ok(OutputWindowStatus {
        open: false,
        fullscreen: false,
        width: 0,
        height: 0,
        native: false,
    })
}

/// Toggle fullscreen state on the open stage output window.
#[tauri::command]
pub fn toggle_output_fullscreen(app: AppHandle) -> Result<OutputWindowStatus, String> {
    let Some(window) = app.get_webview_window(OUTPUT_WINDOW_LABEL) else {
        return open_output_window(app, Some(true), None);
    };
    let current = window.is_fullscreen().unwrap_or(false);
    window
        .set_fullscreen(!current)
        .map_err(|err| format!("failed to toggle output fullscreen: {err}"))?;
    window_status(&window)
}

/// Query current stage output window status.
#[tauri::command]
pub fn output_window_status(app: AppHandle) -> Result<OutputWindowStatus, String> {
    match app.get_webview_window(OUTPUT_WINDOW_LABEL) {
        Some(window) => window_status(&window),
        None => Ok(OutputWindowStatus {
            open: false,
            fullscreen: false,
            width: 0,
            height: 0,
            native: false,
        }),
    }
}

fn window_status(window: &tauri::WebviewWindow) -> Result<OutputWindowStatus, String> {
    let fullscreen = window.is_fullscreen().unwrap_or(false);
    let size = window.inner_size().unwrap_or(tauri::PhysicalSize {
        width: 0,
        height: 0,
    });
    let native = {
        let state = window.state::<crate::state::AppState>();
        let guard = match state.native_output.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.is_active()
    };
    Ok(OutputWindowStatus {
        open: true,
        fullscreen,
        width: size.width,
        height: size.height,
        native,
    })
}
