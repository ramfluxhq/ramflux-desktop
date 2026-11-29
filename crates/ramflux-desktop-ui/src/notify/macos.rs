// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! The macOS sender: `NSUserNotificationCenter` through `notify-rust` (and
//! its `mac-notification-sys` bridge; this crate has no `unsafe` of its own).
//!
//! Each notification is delivered on a short-lived thread of its own. The
//! bridge returns only after the user acted on the banner (clicked it,
//! pressed its button or dismissed it) when the notification carries an
//! action, which is how a click is learned; the main run loop GPUI drives
//! delivers the callback. A banner that nobody touches would keep its thread
//! waiting, so at most [`MAX_WAITING`] threads wait at once: further
//! notifications are delivered without click-through.
//!
//! What this backend cannot do, because the bridge offers no call for it:
//! replace a live notification of the same conversation (they stack) and
//! take delivered notifications back ([`Notifier::withdraw_all`] does
//! nothing). Notifications are attributed to the application when it runs
//! from its bundle; a bare `cargo run` binary has none and macOS shows the
//! banner under a default sender.
//!
//! A failed delivery is one warning in the log, never a message text.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use notify_rust::Notification;
use ramflux_desktop_sdk::local::app_log;
use ramflux_desktop_sdk::local::identity::{APP_ID, APP_NAME};

use super::{Activation, ActivationSink, Notifier, Shown};

/// The action id the bridge reports for a click on the banner itself.
const DEFAULT_ACTION: &str = "default";

/// Delivery threads that may wait for a click at the same time.
pub(crate) const MAX_WAITING: usize = 16;

/// Sends through `NSUserNotificationCenter`.
pub struct MacNotifier {
    sink: ActivationSink,
    waiting: Arc<AtomicUsize>,
}

impl MacNotifier {
    /// A sender reporting clicks to `sink`.
    pub fn new(sink: ActivationSink) -> Self {
        if running_from_bundle(std::env::current_exe().ok().as_deref())
            && let Err(error) = notify_rust::set_application(APP_ID)
        {
            app_log::warn(&format!("cannot attribute notifications to the application: {error}"));
        }
        Self { sink, waiting: Arc::default() }
    }
}

/// Whether `exe` sits inside an application bundle (`X.app/Contents/MacOS`).
pub(crate) fn running_from_bundle(exe: Option<&Path>) -> bool {
    exe.and_then(Path::parent).is_some_and(|dir| {
        dir.ends_with("Contents/MacOS") && dir.to_string_lossy().contains(".app/")
    })
}

impl Notifier for MacNotifier {
    fn show(&self, shown: &Shown) {
        let shown = shown.clone();
        let sink = self.sink.clone();
        let waiting = self.waiting.clone();
        let spawned = std::thread::Builder::new()
            .name("notification".to_owned())
            .spawn(move || deliver(&shown, &sink, &waiting));
        if let Err(error) = spawned {
            app_log::warn(&format!("cannot start a notification thread: {error}"));
        }
    }
}

fn deliver(shown: &Shown, sink: &ActivationSink, waiting: &AtomicUsize) {
    let mut notification = Notification::new();
    notification.appname(APP_NAME).summary(&shown.summary).body(&shown.body);
    // Without an action the bridge does not wait and a click is not
    // reported: the action is what makes the banner clickable through.
    let may_wait = shown.conversation.is_some()
        && waiting
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < MAX_WAITING).then_some(n + 1))
            .is_ok();
    if may_wait {
        notification.action(DEFAULT_ACTION, &shown.open_label);
    }
    let handle = match notification.show() {
        Ok(handle) => handle,
        Err(error) => {
            if may_wait {
                waiting.fetch_sub(1, Ordering::AcqRel);
            }
            app_log::warn(&format!("cannot show a notification: {error}"));
            return;
        }
    };
    if !may_wait {
        // Dropping the handle sends it at once, without waiting.
        drop(handle);
        return;
    }
    handle.wait_for_action(|action| {
        if action == DEFAULT_ACTION {
            sink.activate(Activation { conversation: shown.conversation.clone() });
        }
    });
    waiting.fetch_sub(1, Ordering::AcqRel);
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::running_from_bundle;

    #[test]
    fn a_bundle_executable_is_recognised() {
        let inside = Path::new("/Applications/Ramflux Desktop.app/Contents/MacOS/ramflux-desktop");
        assert!(running_from_bundle(Some(inside)));
        assert!(!running_from_bundle(Some(Path::new("/work/target/debug/ramflux-desktop"))));
        assert!(!running_from_bundle(Some(Path::new("/work/Contents/MacOS/ramflux-desktop"))));
        assert!(!running_from_bundle(None));
    }
}
