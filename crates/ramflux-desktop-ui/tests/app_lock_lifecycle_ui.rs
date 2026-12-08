// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The app lock's countdown starts only from the client's lifecycle report
//! (`account.app_lock.lifecycle`): a hidden window reports `background`, a
//! shown one `foreground`, the system going to sleep `device_locked`, each to
//! every open account. A window that only lost the focus is still in use and
//! reports nothing. Production root over the fake daemon.

mod common;

use common::*;
use gpui_kit::{AppContext as _, TestAppContext, VisualTestContext, WindowVisibility};
use ramflux_desktop_sdk::SdkConfig;
use ramflux_desktop_test::fake_bus::{FakeBus, Reply, socket_path};
use ramflux_desktop_ui::{
    shell::{ShellOptions, SourceChoice},
    workspace::PrefsStore,
};
use serde_json::{Value, json};

type Handle = gpui_kit::WindowHandle<gpui_kit::base::Root>;

const ACCOUNTS: [&str; 2] = ["acct-main", "acct-side"];

/// Two open accounts, both with the app lock on (one minute) and unlocked.
fn fixture(cx: &mut TestAppContext, name: &str) -> (FakeBus, Opened) {
    let path = socket_path(name);
    let frames: std::collections::BTreeMap<String, Value> = serde_json::from_str(include_str!(
        "../../ramflux-desktop-sdk/tests/fixtures/rfd_frames.json"
    ))
    .expect("fixture");
    // The daemon's countdown per account, as `account.app_lock.state` reads
    // it back: armed by `background` and `device_locked`, stopped by
    // `foreground`.
    let armed = std::sync::Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
    let fake = FakeBus::start(&path, move |method, account, body| match method {
        "account.list" => Reply::Ok(json!({
            "accounts": ACCOUNTS.map(|id| json!({"id": id, "display_name": id, "locked": false})),
            "account_details": ACCOUNTS.map(|id| json!({"id": id, "label": id, "state": "unlocked", "networking": "live"})),
        })),
        "account.app_lock.state" | "account.app_lock.lifecycle" => {
            let account = account.unwrap_or_default().to_owned();
            let mut armed = armed.lock().expect("armed");
            match body["state"].as_str() {
                Some("background" | "device_locked") => {
                    armed.insert(account.clone());
                }
                Some("foreground") => {
                    armed.remove(&account);
                }
                _ => {}
            }
            let on = armed.contains(&account);
            Reply::Ok(json!({
                "enabled": true, "timeout_ms": 60_000,
                "state": if on { "armed" } else { "unlocked" },
                "remaining_ms": if on { json!(60_000) } else { Value::Null },
            }))
        }
        _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
    });
    fake.enable_stream();
    let mut config = SdkConfig::new(&path);
    config.call_api = false;
    config.backup_api = false;
    let options = ShellOptions {
        source: SourceChoice::Rfd(config),
        scenario: String::new(),
        start_clock: true,
        wall_clock: false,
        prefs: PrefsStore::in_memory(),
        launch: ramflux_desktop_ui::launch::LaunchOptions::in_memory(),
    };
    (fake, open_with(cx, options))
}

/// The lifecycle reports the fake daemon received, as `(account, state)`.
fn reports(fake: &FakeBus) -> Vec<(String, String)> {
    fake.seen()
        .into_iter()
        .filter(|seen| seen.method == "account.app_lock.lifecycle")
        .map(|seen| {
            (
                seen.account.unwrap_or_default(),
                seen.body["state"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

/// `state` reached each open account exactly once since `mark`, and nothing
/// else was reported.
fn each_once(fake: &FakeBus, mark: usize, state: &str) -> bool {
    let since = reports(fake).split_off(mark);
    let mut accounts: Vec<&str> = since.iter().map(|(account, _)| account.as_str()).collect();
    accounts.sort_unstable();
    since.iter().all(|(_, s)| s == state) && accounts == ACCOUNTS
}

fn visibility(cx: &mut TestAppContext, handle: Handle, visibility: WindowVisibility) {
    VisualTestContext::from_window(handle.into(), cx).simulate_visibility_change(visibility);
    cx.run_until_parked();
}

/// Lets the bridge threads answer what is in flight.
fn settle(cx: &mut TestAppContext) {
    for _ in 0..10 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        advance(cx, 200);
    }
}

/// The workspace with both accounts known and nothing in flight.
fn ready(
    cx: &mut TestAppContext,
    name: &str,
) -> (FakeBus, Handle, gpui_kit::Entity<ramflux_desktop_ui::Shell>) {
    let (fake, (handle, shell)) = fixture(cx, name);
    wait_for_workspace(cx, &shell);
    wait(cx, "the daemon", |cx| cx.update(|cx| shell.read(cx).store().read(cx).daemon_connected()));
    wait(cx, "both accounts open", |cx| {
        cx.update(|cx| {
            let handle = shell.read(cx).store().read(cx);
            let store = handle.entry_store();
            ACCOUNTS.iter().all(|id| {
                store
                    .account(&ramflux_desktop_core::AccountId::new(*id))
                    .is_some_and(|a| a.lock_state == ramflux_desktop_core::LockState::Unlocked)
            })
        })
    });
    settle(cx);
    (fake, handle, shell)
}

#[gpui_kit::test]
fn focus_changes_alone_report_nothing(cx: &mut TestAppContext) {
    let (fake, handle, _shell) = ready(cx, "lifecycle-focus");
    let before = reports(&fake).len();
    VisualTestContext::from_window(handle.into(), cx).deactivate_window();
    cx.run_until_parked();
    settle(cx);
    cx.update_window(handle.into(), |_, window, _| window.activate_window()).expect("window");
    cx.run_until_parked();
    settle(cx);
    assert_eq!(reports(&fake).len(), before, "a window that lost the focus is still in use");
    fake.shutdown();
}

#[gpui_kit::test]
fn a_hidden_window_reports_background_and_a_shown_one_foreground_to_every_account(
    cx: &mut TestAppContext,
) {
    let (fake, handle, _shell) = ready(cx, "lifecycle-hidden");
    let mark = reports(&fake).len();
    visibility(cx, handle, WindowVisibility::Hidden);
    wait(cx, "background to both accounts", |_| each_once(&fake, mark, "background"));
    settle(cx);

    let mark = reports(&fake).len();
    visibility(cx, handle, WindowVisibility::Visible);
    wait(cx, "foreground to both accounts", |_| each_once(&fake, mark, "foreground"));
    settle(cx);

    // A quick hide and show settles into the phase the daemon already has:
    // nothing is sent.
    let mark = reports(&fake).len();
    visibility(cx, handle, WindowVisibility::Hidden);
    visibility(cx, handle, WindowVisibility::Visible);
    settle(cx);
    assert_eq!(reports(&fake).len(), mark);
    fake.shutdown();
}

#[gpui_kit::test]
fn the_system_going_to_sleep_reports_device_locked_and_the_wake_foreground(
    cx: &mut TestAppContext,
) {
    let (fake, handle, shell) = ready(cx, "lifecycle-sleep");
    let root = cx.update(|cx| shell.read(cx).root().clone());
    let mark = reports(&fake).len();
    cx.update(|cx| root.update(cx, |root, cx| root.device_locked(cx)));
    wait(cx, "device_locked to both accounts", |_| each_once(&fake, mark, "device_locked"));
    settle(cx);
    // The countdown runs already: another sleep, and the window hidden
    // behind the lock screen, report nothing new.
    let mark = reports(&fake).len();
    cx.update(|cx| root.update(cx, |root, cx| root.device_locked(cx)));
    visibility(cx, handle, WindowVisibility::Hidden);
    settle(cx);
    assert_eq!(reports(&fake).len(), mark);
    // Shown again after the wake: the foreground stops the countdown.
    visibility(cx, handle, WindowVisibility::Visible);
    wait(cx, "foreground to both accounts", |_| each_once(&fake, mark, "foreground"));
    fake.shutdown();
}
