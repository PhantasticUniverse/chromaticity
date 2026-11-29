// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Stage blackout / strobe state, read from the runtime's meta controls.
//!
//! The main window's Blackout (B) and Strobe (S) controls dispatch meta
//! controls 1071 and 1070 (`META_CONTROL_ID_BASE + 71 / + 70` in
//! `src/lib/views/Perform.svelte`). Before this module nothing read them,
//! so the stage output window never blacked out or strobed: the output
//! page kept its own copy of the frontend store, which only the main
//! window ever changed. Output paths now read the canonical runtime state
//! through [`live_fx`].

use chromaticity_runtime::ControlId;
use chromaticity_runtime::state::State;
use chromaticity_ui_bridge::LiveFxPayload;

/// Meta control carrying momentary strobe (`1` = held).
pub const META_STROBE_CONTROL_ID: u32 = 1070;
/// Meta control carrying latched blackout (`1` = active).
pub const META_BLACKOUT_CONTROL_ID: u32 = 1071;

/// Tauri event emitted to every window when blackout or strobe changes.
pub const LIVE_FX_EVENT: &str = "live-fx-changed";

/// `true` iff `id` is one of the live FX meta controls.
#[must_use]
pub fn is_live_fx_control(id: u32) -> bool {
    id == META_STROBE_CONTROL_ID || id == META_BLACKOUT_CONTROL_ID
}

/// Current stage FX. Blackout wins: while it is active the strobe flag is
/// reported as not visible.
#[must_use]
pub fn live_fx(state: &State) -> LiveFxPayload {
    let on = |id| {
        state
            .control_value(ControlId(id))
            .is_some_and(|v| v.0 >= 0.5)
    };
    let blackout = on(META_BLACKOUT_CONTROL_ID);
    LiveFxPayload {
        blackout,
        strobe: !blackout && on(META_STROBE_CONTROL_ID),
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod tests {
    use super::*;
    use chromaticity_runtime::{Command, CommandBus, ControlValue};

    use crate::state::AppState;

    fn set(app: &AppState, id: u32, v: f32) {
        let mut state = app.state.lock().unwrap();
        app.bus
            .dispatch_and_commit_into(
                Command::ControlSet {
                    id: ControlId(id),
                    value: ControlValue(v),
                },
                &mut state,
            )
            .unwrap();
    }

    #[test]
    fn defaults_to_no_fx() {
        let app = AppState::new();
        let fx = live_fx(&app.state.lock().unwrap());
        assert!(!fx.blackout && !fx.strobe);
    }

    #[test]
    fn strobe_shows_unless_blackout_is_active() {
        let app = AppState::new();
        set(&app, META_STROBE_CONTROL_ID, 1.0);
        let fx = live_fx(&app.state.lock().unwrap());
        assert!(fx.strobe && !fx.blackout);
        set(&app, META_BLACKOUT_CONTROL_ID, 1.0);
        let fx = live_fx(&app.state.lock().unwrap());
        assert!(fx.blackout && !fx.strobe);
        set(&app, META_BLACKOUT_CONTROL_ID, 0.0);
        set(&app, META_STROBE_CONTROL_ID, 0.0);
        let fx = live_fx(&app.state.lock().unwrap());
        assert!(!fx.blackout && !fx.strobe);
    }
}
