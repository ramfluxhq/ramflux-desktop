// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The macOS sender: `UNUserNotificationCenter` through `mac-usernotifications`
//! (the backend of `notify-rust`'s `preview-macos-un` feature, used directly
//! for its asynchronous handles; this crate has no `unsafe` of its own).
//!
//! Nothing is shown unless the process runs from its app bundle and that
//! bundle is registered under the app's identifier: no other identity is
//! ever borrowed, so a bare `cargo run` binary shows no notification at all
//! ([`super::Permission::Unavailable`]). The user is asked for permission
//! once, at the first message that would be shown (the system shows its own
//! prompt; the window is not brought forward); a refusal is reported to
//! Settings › Notifications.
//!
//! Every notification is a request whose identifier is derived from its
//! [`Tag`]: showing the tag again replaces it in place, and taking it back
//! removes the identifier from the delivered and the pending requests. One
//! asynchronous task per live notification (on the app's background
//! executor, not a thread) waits for the click or the dismissal; replacing
//! or taking it back drops that task, which releases its response handle.
//! The [`super::Ledger`] bounds how many exist. All Objective-C calls run on
//! the crate's one worker thread.
//!
//! On start, what an earlier run left in Notification Center is removed:
//! which account it belonged to and whether that account's app lock is
//! engaged are not known any more. At quit ([`Notifier::finish`]) every
//! request with the app's prefix is removed, delivered or pending, also
//! those the ledger no longer knows (a banner macOS reported closed may
//! still be in Notification Center).
//!
//! A group message shows the sender as the title and the group as the
//! subtitle, so a long name does not cut the group off.
//!
//! A failed delivery is one warning in the log, never a name or a text.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, mpsc};

use gpui_kit::{BackgroundExecutor, Task};
use mac_usernotifications::{AuthorizationStatus, InterruptionLevel, Notification};
use parking_lot::Mutex;
use ramflux_desktop_sdk::local::app_log;
use ramflux_desktop_sdk::local::identity::APP_ID;

use super::{Admitted, EventSink, Finish, Notifier, Permission, PlatformEvent, Tag, Urgency};

/// The prefix of every request identifier this app gives.
fn prefix() -> String {
    format!("{APP_ID}.notice.")
}

/// The request identifier of `tag`.
fn identifier(tag: Tag) -> String {
    format!("{}{tag}", prefix())
}

/// Removes every delivered and pending request with the app's prefix; done
/// when the worker thread has run every removal.
async fn sweep() {
    let prefix = prefix();
    for id in mac_usernotifications::get_delivered_notification_ids().await {
        if id.starts_with(&prefix) {
            mac_usernotifications::close_delivered(&id).await;
        }
    }
    for id in mac_usernotifications::get_pending_notification_ids().await {
        if id.starts_with(&prefix) {
            mac_usernotifications::cancel_pending(&id).await;
        }
    }
}

/// Whether `exe` sits inside an application bundle (`X.app/Contents/MacOS`).
pub(crate) fn running_from_bundle(exe: Option<&Path>) -> bool {
    exe.and_then(Path::parent).is_some_and(|dir| {
        dir.ends_with("Contents/MacOS") && dir.to_string_lossy().contains(".app/")
    })
}

/// Whether notifications may be used at all: the executable is inside an
/// app bundle and the main bundle carries the app's identifier.
pub(crate) fn registered(exe: Option<&Path>, bundle_id: Option<&str>) -> bool {
    running_from_bundle(exe) && bundle_id == Some(APP_ID)
}

/// The main bundle's identifier, if it has one.
fn bundle_identifier() -> Option<String> {
    objc2_foundation::NSBundle::mainBundle().bundleIdentifier().map(|id| id.to_string())
}

/// What is known about the permission, shared with the delivery tasks.
#[derive(Debug, Default)]
struct Gate {
    status: Option<AuthorizationStatus>,
    asked: bool,
}

/// Sends through `UNUserNotificationCenter`.
pub struct MacNotifier {
    sink: EventSink,
    executor: BackgroundExecutor,
    gate: Arc<Mutex<Gate>>,
    /// The task waiting for each live notification's click or dismissal.
    live: RefCell<HashMap<Tag, Task<()>>>,
    /// Dedicated background worker channel so `withdraw` never blocks GPUI UI frames.
    withdraw_tx: mpsc::Sender<Vec<String>>,
}

impl MacNotifier {
    /// The sender for this process: a [`MacNotifier`] when the app runs from
    /// its registered bundle, else one that shows nothing (and says so).
    pub fn start(sink: EventSink, executor: &BackgroundExecutor) -> Box<dyn Notifier> {
        let exe = std::env::current_exe().ok();
        if !registered(exe.as_deref(), bundle_identifier().as_deref()) {
            sink.send(PlatformEvent::Permission(Permission::Unavailable));
            return Box::new(super::NoopNotifier);
        }
        let (withdraw_tx, withdraw_rx) = mpsc::channel::<Vec<String>>();
        let _ = std::thread::Builder::new().name("rf-macos-notify-withdraw".to_owned()).spawn(
            move || {
                while let Ok(ids) = withdraw_rx.recv() {
                    for id in ids {
                        mac_usernotifications::blocking::cancel_pending(&id);
                        mac_usernotifications::blocking::close_delivered(&id);
                    }
                }
            },
        );
        let notifier = Self {
            sink: sink.clone(),
            executor: executor.clone(),
            gate: Arc::default(),
            live: RefCell::default(),
            withdraw_tx,
        };
        let gate = notifier.gate.clone();
        executor
            .spawn(async move {
                // What an earlier run left behind goes first.
                sweep().await;
                if let Ok(settings) = mac_usernotifications::get_notification_settings().await {
                    let status = settings.authorization_status;
                    gate.lock().status = Some(status);
                    sink.send(PlatformEvent::Permission(permission_of(Some(status))));
                }
            })
            .detach();
        Box::new(notifier)
    }
}

fn permission_of(status: Option<AuthorizationStatus>) -> Permission {
    match status {
        Some(
            AuthorizationStatus::Authorized
            | AuthorizationStatus::Provisional
            | AuthorizationStatus::Ephemeral,
        ) => Permission::Granted,
        Some(AuthorizationStatus::Denied) => Permission::Denied,
        _ => Permission::Unknown,
    }
}

/// Whether notifications may be shown; asks once while undecided.
async fn allowed(gate: &Mutex<Gate>, sink: &EventSink) -> bool {
    let ask = {
        let mut gate = gate.lock();
        match gate.status {
            Some(AuthorizationStatus::NotDetermined) | None if !gate.asked => {
                gate.asked = true;
                true
            }
            _ => false,
        }
    };
    if ask {
        let status = match mac_usernotifications::request_auth().await {
            Ok(true) => AuthorizationStatus::Authorized,
            Ok(false) => AuthorizationStatus::Denied,
            Err(error) => {
                app_log::warn(&format!("cannot ask to show notifications: {error}"));
                AuthorizationStatus::Unknown
            }
        };
        gate.lock().status = Some(status);
        sink.send(PlatformEvent::Permission(permission_of(Some(status))));
    }
    permission_of(gate.lock().status) == Permission::Granted
}

impl Notifier for MacNotifier {
    fn show(&self, tag: Tag, admitted: &Admitted) {
        let shown = admitted.shown();
        let gate = self.gate.clone();
        let sink = self.sink.clone();
        let mut notification = Notification::new()
            .title(&shown.title)
            .maybe_subtitle(shown.subtitle.as_deref())
            .message(&shown.body)
            .id(&identifier(tag));
        if shown.urgency == Urgency::Critical {
            notification =
                notification.default_sound().interruption_level(InterruptionLevel::TimeSensitive);
        }
        let task = self.executor.spawn(async move {
            if !allowed(&gate, &sink).await {
                return;
            }
            let handle = match notification.send().await {
                Ok(handle) => handle,
                Err(error) => {
                    app_log::warn(&format!("cannot show a notification: {error}"));
                    return;
                }
            };
            // Without buttons macOS reports a click on the banner; a
            // dismissal is noticed when the request leaves the delivered
            // list.
            match handle.response().await {
                Ok(response) if response.is_default_action() => {
                    sink.send(PlatformEvent::Clicked(tag));
                }
                Ok(_) => sink.send(PlatformEvent::Closed(tag)),
                Err(_) => {}
            }
        });
        // Replacing drops the task of the notification it replaces.
        self.live.borrow_mut().insert(tag, task);
    }

    fn withdraw(&self, tags: &[Tag]) {
        if tags.is_empty() {
            return;
        }
        let mut live = self.live.borrow_mut();
        let mut ids = Vec::with_capacity(tags.len());
        for tag in tags {
            // Dropping the task stops waiting and releases its handle.
            live.remove(tag);
            ids.push(identifier(*tag));
        }
        // Dispatch Objective-C Notification Center removals off the UI thread.
        let _ = self.withdraw_tx.send(ids);
    }

    fn finish(&self) -> Finish {
        // No response is waited for any more.
        self.live.borrow_mut().clear();
        // The worker runs requests in order: once the sweep's last removal
        // ran, every earlier withdrawal did too.
        Box::pin(sweep())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn only_the_registered_bundle_may_notify() {
        let inside = Path::new("/Applications/Ramflux Desktop.app/Contents/MacOS/ramflux-desktop");
        assert!(running_from_bundle(Some(inside)));
        assert!(!running_from_bundle(Some(Path::new("/work/target/debug/ramflux-desktop"))));
        assert!(!running_from_bundle(Some(Path::new("/work/Contents/MacOS/ramflux-desktop"))));
        assert!(!running_from_bundle(None));
        assert!(registered(Some(inside), Some(APP_ID)));
        // Never under another identity: Finder, Terminal or none.
        assert!(!registered(Some(inside), Some("com.apple.finder")));
        assert!(!registered(Some(inside), Some("com.apple.Terminal")));
        assert!(!registered(Some(inside), None));
        let bare = Path::new("/work/target/debug/ramflux-desktop");
        assert!(!registered(Some(bare), Some(APP_ID)));
        // The test binary itself is not a registered bundle.
        let exe = std::env::current_exe().ok();
        assert!(!registered(exe.as_deref(), bundle_identifier().as_deref()));
    }

    #[test]
    fn identifiers_are_the_apps_own_and_stable_per_tag() {
        assert_eq!(identifier(7), format!("{APP_ID}.notice.7"));
        assert!(identifier(7).starts_with(&prefix()));
        assert_ne!(identifier(7), identifier(8));
        assert_eq!(permission_of(Some(AuthorizationStatus::Denied)), Permission::Denied);
        assert_eq!(permission_of(Some(AuthorizationStatus::Authorized)), Permission::Granted);
        assert_eq!(permission_of(Some(AuthorizationStatus::NotDetermined)), Permission::Unknown);
        assert_eq!(permission_of(None), Permission::Unknown);
    }
}
