// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! macOS App Nap suppression while live output or the Mix program compositor runs.
//!
//! When the main window is minimised or occluded on macOS, the OS can put the
//! process into App Nap and throttle timers and background GPU work. Running a
//! live render loop inside [`with_app_nap_disabled`] wraps it in Foundation's
//! safe `NSProcessInfo::performActivityWithOptions_reason_usingBlock` with
//! `UserInitiated | LatencyCritical`, which begins the activity assertion before
//! entering `body` and ends it automatically when `body` returns.
//!
//! Non-macOS targets run `body` directly with zero overhead.

/// Execute `body` synchronously with macOS App Nap disabled for `reason`.
pub fn with_app_nap_disabled<R: 'static>(reason: &str, body: impl FnOnce() -> R + 'static) -> R {
    #[cfg(target_os = "macos")]
    {
        use std::cell::RefCell;
        use std::rc::Rc;

        use block2::StackBlock;
        use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

        let body_cell = Rc::new(RefCell::new(Some(body)));
        let result_cell = Rc::new(RefCell::new(None));
        let block_body = Rc::clone(&body_cell);
        let block_result = Rc::clone(&result_cell);
        let block = StackBlock::new(move || {
            if let Some(f) = block_body.borrow_mut().take() {
                *block_result.borrow_mut() = Some(f());
            }
        });

        let info = NSProcessInfo::processInfo();
        let options = NSActivityOptions::UserInitiated | NSActivityOptions::LatencyCritical;
        let ns_reason = NSString::from_str(reason);
        info.performActivityWithOptions_reason_usingBlock(options, &ns_reason, &block);

        // `performActivityWithOptions:reason:usingBlock:` always runs `block`
        // synchronously before returning. If for any reason it did not, run
        // the remaining `FnOnce` directly so we never panic or unwrap.
        let taken_result = result_cell.borrow_mut().take();
        if let Some(res) = taken_result {
            res
        } else {
            let taken_body = body_cell.borrow_mut().take();
            if let Some(f) = taken_body {
                f()
            } else {
                unreachable!("AppNap block ran without writing result")
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = reason;
        body()
    }
}

#[cfg(test)]
mod tests {
    //! Evidence: EV-RENDER-CONFORMANCE (T1) — App Nap wrapper executes body synchronously and returns its value.

    use super::with_app_nap_disabled;

    #[test]
    fn with_app_nap_disabled_runs_body_and_returns_value() {
        let value = with_app_nap_disabled("chromaticity unit test", || 42u32);
        assert_eq!(value, 42);
    }
}
