// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Native repaint wake for occluded windows.
//!
//! On macOS, GPUI pauses a window's `CVDisplayLink` whenever the window is
//! occluded (for example when launched in the background via `open -g` behind
//! another app or on another Space) and does not implement
//! `PlatformWindow::schedule_frame`. When the live daemon connects and the
//! window root changes page or loads data while occluded, GPUI marks the
//! window dirty without ever invoking `displayLayer:`, leaving the
//! WindowServer backing store frozen on the initial frame. Requesting a
//! single `CALayer` display commit on the main thread outside any GPUI borrow
//! refreshes the backing store cleanly without activating the app, stealing
//! focus, or restarting `CVDisplayLink`.

/// Flushes a pending redraw on occluded on-screen macOS windows without
/// activating the application or stealing focus.
///
/// Must be called on the main thread when no GPUI `App` / `Window` borrow is
/// active on the stack.
#[cfg(target_os = "macos")]
pub(crate) fn request_occluded_window_repaint() -> bool {
    use objc2_app_kit::{NSApplication, NSWindowOcclusionState};
    use objc2_foundation::MainThreadMarker;

    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let app = NSApplication::sharedApplication(mtm);
    // Avoid touching AppKit windows in headless test processes that never
    // started an NSApplication run loop.
    if !app.isRunning() {
        return false;
    }
    let mut requested = false;
    for window in app.windows().iter() {
        if !window.isVisible() {
            continue;
        }
        let occluded = !window.occlusionState().contains(NSWindowOcclusionState::Visible);
        if !occluded {
            continue;
        }
        if let Some(content) = window.contentView() {
            for subview in content.subviews().iter() {
                subview.setNeedsDisplay(true);
                if let Some(layer) = subview.layer() {
                    layer.setNeedsDisplay();
                    layer.displayIfNeeded();
                }
                requested = true;
            }
        }
    }
    requested
}

/// Non-macOS platforms drive redraws through their own compositor scheduling.
#[cfg(not(target_os = "macos"))]
pub(crate) fn request_occluded_window_repaint() -> bool {
    false
}
