// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Tauri `#[command]` handlers exposed to the frontend.
//!
//! Phase-1 D2 ships the control round-trip in [`control`]; D3 layers
//! the Snap{Recall, Save, Clear} round-trip in [`snap`]; D4 adds the
//! preset-recall round-trip in [`preset`] and the playlist-advance
//! round-trip in [`playlist`]. Subsequent slices grow this surface
//! with observability bridges.

pub mod audio;
pub mod author;
#[cfg(test)]
mod av_sync_harness;
pub mod camera;
pub mod control;
pub mod feedback;
pub mod import;
pub mod library;
pub mod library_index;
pub mod library_search;
pub mod license;
pub mod media;
pub mod midi;
pub mod mix;
pub mod osc;
pub mod output;
pub mod picker;
pub mod playlist;
pub mod preset;
pub mod recorder;
pub mod render;
pub mod scene;
pub mod settings;
pub mod snap;
pub mod stream;
pub mod subsystems;
pub mod syphon;
pub mod thumbnail;

/// Return a deterministic JSON snapshot of every shell state machine.
#[tauri::command]
pub fn inspect_state_machines(
    app_state: tauri::State<'_, crate::state::AppState>,
) -> Result<serde_json::Value, String> {
    Ok(app_state.inspect_state_machines_snapshot())
}
