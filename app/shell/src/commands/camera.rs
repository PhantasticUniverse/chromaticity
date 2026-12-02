// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Camera device-enumeration IPC handler — Wave 1c-β Phase 4 Lane A.
//!
//! Surfaces the [`chromaticity_camera_adapter::CameraAdapter::enumerate`]
//! result across the Tauri command boundary so the operator-facing
//! camera device-picker in `src/lib/views/Sources.svelte` can render a
//! real device list (rather than the W17 PR1 fixture-only collection
//! row that read `cap: "io.camera"` and was visually disabled).
//!
//! ## Phase 4 Lane A scope narrowing — empty-vec stub posture
//!
//! Phase 2 PR 1 of Wave 1c-β scaffolded
//! [`chromaticity_camera_adapter::NokhwaInputAdapter`] with
//! [`CameraAdapter::enumerate`] returning [`Ok(Vec::new())`] until the
//! per-platform nokhwa enumeration arms wire end-to-end:
//!
//!   * macOS: Phase 2 PR 2 shipped the `AuthorizationProbe` /
//!     `InUsePrecheck` trait surfaces but the concrete
//!     `AVCaptureDevice` Objective-C binding (which requires a
//!     policy-scoped widening of the workspace `unsafe_code = "forbid"`
//!     floor per `docs/43` §12.6) lands in a follow-up PR.
//!   * Windows: Phase 2 PR 3 shipped the `WindowsCameraProbe` trait
//!     surface + canonical HRESULT → fault-reason mapping but the real
//!     consent-store registry read + Media Foundation HRESULT
//!     propagation lands in a follow-up policy-scoped PR.
//!
//! Until those land, [`list_camera_devices`] returns an empty vec — the
//! frontend store renders the "No cameras found" empty state with the
//! permission-grant guidance copy. The IPC surface itself is in place
//! so the per-platform follow-up PRs only need to flip the underlying
//! adapter implementation; no command-handler / store / view churn.
//!
//! T1 evidence: `EV-INTEGRATION-MATRIX` (camera arm, Phase-4a Wave 1c-β
//! Phase 4 Lane A — operator-facing UI surface in place; live
//! enumeration follows the per-platform unsafe-binding follow-up PRs).

use chromaticity_camera_adapter::{CameraAdapter, NokhwaInputAdapter};
use chromaticity_ui_bridge::{CameraDeviceKindPayload, CameraDevicePayload};

fn classify_camera_kind(display_name: &str) -> CameraDeviceKindPayload {
    let lower = display_name.to_ascii_lowercase();
    if lower.contains("continuity") || lower.contains("iphone") || lower.contains("ipad") {
        CameraDeviceKindPayload::Continuity
    } else if lower.contains("virtual")
        || lower.contains("obs")
        || lower.contains("ndi")
        || lower.contains("snap")
        || lower.contains("epoccam")
    {
        CameraDeviceKindPayload::Virtual
    } else if lower.contains("facetime")
        || lower.contains("built-in")
        || lower.contains("integrated")
        || lower.contains("macbook")
    {
        CameraDeviceKindPayload::BuiltIn
    } else {
        CameraDeviceKindPayload::External
    }
}

/// Enumerate available camera devices.
///
/// Queries the platform camera backend via `nokhwa::query(ApiBackend::Auto)`
/// so Mix and Sources see real connected cameras (matching Milestone 4c-5's
/// `NativeWebcamCapture`). Falls back cleanly to [`NokhwaInputAdapter::enumerate`]
/// if the platform backend cannot be queried (e.g. headless CI or denied
/// camera permissions) so the frontend can render its empty/permission state
/// without crashing.
#[tauri::command]
pub fn list_camera_devices() -> Result<Vec<CameraDevicePayload>, String> {
    if let Ok(cameras) = nokhwa::query(nokhwa::utils::ApiBackend::Auto) {
        let payloads: Vec<CameraDevicePayload> = cameras
            .into_iter()
            .map(|info| {
                let display_name = info.human_name();
                let kind = classify_camera_kind(&display_name);
                CameraDevicePayload {
                    device_id: info.index().to_string(),
                    display_name,
                    kind,
                }
            })
            .collect();
        return Ok(payloads);
    }

    let adapter = NokhwaInputAdapter::new();
    let summaries = adapter
        .enumerate()
        .map_err(|e| format!("camera enumeration failed: {e:?}"))?;
    Ok(summaries
        .into_iter()
        .map(CameraDevicePayload::from)
        .collect())
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod tests {
    //! Evidence: EV-INTEGRATION-MATRIX (T1) — verifies camera enumeration via
    //! nokhwa with safe fallback and deterministic device-kind classification.

    use super::*;

    #[test]
    fn list_camera_devices_succeeds_without_panicking() {
        let result = list_camera_devices().expect("camera enumeration must not error");
        for dev in &result {
            assert!(!dev.device_id.is_empty(), "device_id must be non-empty");
            assert!(
                !dev.display_name.is_empty(),
                "display_name must be non-empty"
            );
        }
    }

    #[test]
    fn classify_camera_kind_maps_common_camera_names() {
        assert_eq!(
            classify_camera_kind("FaceTime HD Camera"),
            CameraDeviceKindPayload::BuiltIn
        );
        assert_eq!(
            classify_camera_kind("OBS Virtual Camera"),
            CameraDeviceKindPayload::Virtual
        );
        assert_eq!(
            classify_camera_kind("iPhone Continuity Camera"),
            CameraDeviceKindPayload::Continuity
        );
        assert_eq!(
            classify_camera_kind("Logitech C920"),
            CameraDeviceKindPayload::External
        );
    }
}
