// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Hide the mouse pointer over the native stage output.
//!
//! Tauri's `set_cursor_visible` works through tao's cursor rects on tao's
//! own view, but wry replaces the window's content view with its webview
//! parent, so that view is no longer in the window and the call has no
//! effect. Instead a small thread checks about ten times a second whether
//! the output is fullscreen with the pointer on it and, when that changes,
//! calls AppKit's `NSCursor` `hide` / `unhide` on the main thread
//! (safe `objc2-app-kit` bindings, public API). AppKit counts hides, so the
//! thread keeps them paired and always unhides when it stops. Other
//! platforms keep using `set_cursor_visible`.
//!
//! Only fullscreen hides the pointer: windowed, the title bar overlaps
//! the frame tao reports (outer and inner rects are equal here, measured
//! 2026-11-29) and Tauri gives no title-bar height, and a visible pointer
//! is what an operator wants while dragging a rehearsal window anyway.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
#[cfg(target_os = "macos")]
use std::sync::atomic::Ordering;
#[cfg(target_os = "macos")]
use std::time::Duration;

use tauri::{AppHandle, WebviewWindow};

/// How often the pointer position is checked.
#[cfg(target_os = "macos")]
const POLL: Duration = Duration::from_millis(100);

/// Whether a pointer at `cursor` (screen pixels) is inside a content area
/// at `origin` of `size` (screen pixels). Edges: left / top inclusive,
/// right / bottom exclusive.
#[must_use]
pub fn pointer_inside(cursor: (f64, f64), origin: (i32, i32), size: (u32, u32)) -> bool {
    let (x0, y0) = (f64::from(origin.0), f64::from(origin.1));
    let (x1, y1) = (x0 + f64::from(size.0), y0 + f64::from(size.1));
    cursor.0 >= x0 && cursor.0 < x1 && cursor.1 >= y0 && cursor.1 < y1
}

/// Start hiding the pointer over fullscreen `window` until `stop` is set or the
/// window goes away.
pub fn start(app: &AppHandle, window: &WebviewWindow, stop: Arc<AtomicBool>) {
    #[cfg(target_os = "macos")]
    {
        let app = app.clone();
        let window = window.clone();
        let spawned = std::thread::Builder::new()
            .name("chromaticity-output-cursor".into())
            .spawn(move || run(&app, &window, &stop));
        if let Err(err) = spawned {
            eprintln!("[chromaticity-shell] output cursor thread: {err}");
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, stop);
        if let Err(err) = window.set_cursor_visible(false) {
            eprintln!("[chromaticity-shell] could not hide the cursor on the output: {err}");
        }
    }
}

#[cfg(target_os = "macos")]
fn run(app: &AppHandle, window: &WebviewWindow, stop: &AtomicBool) {
    let mut hidden = false;
    while !stop.load(Ordering::Relaxed) {
        let inside = match (
            window.is_fullscreen(),
            window.cursor_position(),
            window.outer_position(),
            window.outer_size(),
        ) {
            (Ok(fullscreen), Ok(c), Ok(p), Ok(o)) => {
                fullscreen && pointer_inside((c.x, c.y), (p.x, p.y), (o.width, o.height))
            }
            // The window is closing.
            _ => break,
        };
        if inside != hidden && set_hidden(app, inside) {
            hidden = inside;
        }
        std::thread::sleep(POLL);
    }
    if hidden {
        set_hidden(app, false);
    }
}

/// Queue `NSCursor` hide / unhide on the main thread; `false` if it could
/// not be queued (the app is shutting down).
#[cfg(target_os = "macos")]
fn set_hidden(app: &AppHandle, hide: bool) -> bool {
    use objc2_app_kit::NSCursor;
    app.run_on_main_thread(move || {
        if hide {
            NSCursor::hide();
        } else {
            NSCursor::unhide();
        }
    })
    .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_inside_uses_half_open_bounds() {
        let (origin, size) = ((100, 50), (1280, 720));
        assert!(pointer_inside((100.0, 50.0), origin, size));
        assert!(pointer_inside((1379.5, 769.5), origin, size));
        assert!(!pointer_inside((1380.0, 400.0), origin, size));
        assert!(!pointer_inside((500.0, 770.0), origin, size));
        assert!(!pointer_inside((99.9, 400.0), origin, size));
        // A second display to the left has negative coordinates.
        assert!(pointer_inside((-10.0, 10.0), (-1920, 0), (1920, 1080)));
    }
}
