// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! GPUI + FakeBus regression tests for:
//! 1. Launching with `auto_start = false` against an already-listening external
//!    daemon socket while the window starts occluded (`WindowVisibility::Hidden`):
//!    - transitions cleanly off `EntryStep::Daemon` to `Page::Workspace` (or
//!      `EntryStep::Account` when 0 accounts are unlocked);
//!    - flushes a coalesced occluded-window repaint without spinning the render
//!      clock or looping when idle;
//!    - shows `"Connecting…"` rather than `"Not connected"` when an external
//!      socket is already present, while falling back to the offline offer when
//!      the socket is missing or stale.
//! 2. Connecting to a live daemon with zero unlocked accounts never dispatches
//!    owner-scoped agent requests (`agent.catalog`, `agent.watch`,
//!    `agent.operation.get`) and records zero `"an agent request names the
//!    owner's account"` failures, while still fetching `agent.catalog` once a
//!    human account unlocks.

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use common::*;
use gpui_kit::{AppContext as _, TestAppContext, WindowVisibility};
use ramflux_desktop_core::SourceStatus;
use ramflux_desktop_sdk::SdkConfig;
use ramflux_desktop_test::fake_bus::{FakeBus, Reply, socket_path};
use ramflux_desktop_ui::launch::LaunchOptions;
use ramflux_desktop_ui::route::{EntryStep, Page};
use ramflux_desktop_ui::settings::SettingsSection;
use ramflux_desktop_ui::shell::{ShellOptions, SourceChoice};
use ramflux_desktop_ui::workspace::PrefsStore;
use serde_json::{Value, json};

struct IsolatedStateDir(std::path::PathBuf);

impl Drop for IsolatedStateDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn base_frames() -> BTreeMap<String, Value> {
    serde_json::from_str(include_str!("../../ramflux-desktop-sdk/tests/fixtures/rfd_frames.json"))
        .expect("rfd_frames fixture")
}

fn confirmed_default_node() -> Value {
    json!({
        "nodes": [{
            "id": "n-default",
            "node_id": "n-default",
            "endpoints": ["https://node.ramflux.org:8443"],
            "discovery_url": "https://node.ramflux.org:8443",
            "fingerprint": "SHA256:aa11 bb22 cc33 dd44 ee55 ff66 7788 9900",
            "pin_source": "Manual",
            "confirmed": true,
            "enabled": true,
            "is_default": true,
            "capabilities": ["gateway", "relay"],
            "health": "Healthy",
        }]
    })
}

fn manual_rfd_options(path: &Path) -> (ShellOptions, IsolatedStateDir) {
    let state_dir = path.with_extension("bg-state");
    let _ = std::fs::remove_dir_all(&state_dir);
    std::fs::create_dir_all(&state_dir).expect("state dir");
    let mut config = SdkConfig::new(path);
    config.call_api = false;
    config.backup_api = false;
    config.settings_path = Some(state_dir.join("desktop-settings.json"));
    let options = ShellOptions {
        source: SourceChoice::Rfd(config),
        scenario: String::new(),
        start_clock: true,
        wall_clock: false,
        prefs: PrefsStore::in_memory(),
        launch: LaunchOptions { auto_start: false, ..LaunchOptions::in_memory() },
    };
    (options, IsolatedStateDir(state_dir))
}

#[gpui_kit::test]
fn occluded_background_launch_with_auto_start_off_transitions_and_flushes_repaint(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let path = socket_path("bg-occluded-external");
    let frames = base_frames();
    let release_accounts = Arc::new(AtomicBool::new(false));
    let release_h = release_accounts.clone();

    let fake = FakeBus::start(&path, move |method, _account, _body| {
        if method == "account.list" {
            let limit = std::time::Instant::now() + WAIT_LIMIT;
            while !release_h.load(Ordering::SeqCst) && std::time::Instant::now() < limit {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        match method {
            "node.list" => Reply::Ok(confirmed_default_node()),
            "account.list" => Reply::Ok(json!({
                "active_account_id": "acct-bg",
                "accounts": [{ "id": "acct-bg", "display_name": "Background", "locked": false }],
                "account_details": [{
                    "id": "acct-bg",
                    "local_account_id": "acct-bg",
                    "kind": "human",
                    "label": "Background",
                    "state": "unlocked",
                    "networking": "live",
                    "locked": false,
                }]
            })),
            "account.app_lock.state" => Reply::Ok(json!({
                "enabled": false,
                "timeout_ms": 0,
                "state": "unlocked",
                "generation": 1,
            })),
            _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
        }
    });
    fake.enable_stream();

    let (options, _state) = manual_rfd_options(&path);
    let (handle, shell) = open_with(cx, options);

    // External socket is already listening even though auto_start is off:
    // the daemon step must show the connecting state rather than flashing
    // "Not connected to the local service" + Start button.
    assert!(
        cx.update(|cx| shell.read(cx).launcher().read(cx).is_connecting_external()),
        "existing external daemon socket must enter connecting state when auto_start is false"
    );
    assert!(exists(cx, handle, "entry-daemon-starting"));
    assert!(!exists(cx, handle, "entry-daemon-start"));

    // Simulate a background macOS launch (`open -g -n`) where the window is
    // occluded before the daemon snapshot completes.
    cx.simulate_window_visibility_change(handle.into(), WindowVisibility::Hidden);
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| shell.read(cx).occluded_repaint_schedules()), 0);

    // Release the daemon's account snapshot while the window remains occluded,
    // and wait for the unlocked account scope's initial directory listings and
    // follow-up startup RPCs over the Unix socket to finish draining before
    // sampling the idle repaint baseline (prevents false positives on 2-vCPU CI
    // runners without masking any non-RPC repaint loop).
    release_accounts.store(true, Ordering::SeqCst);
    wait(cx, "occluded window reaches Workspace and loads initial account listings", |cx| {
        page(cx, &shell) == Page::Workspace
            && cx.update(|cx| {
                let handle = shell.read(cx).store().read(cx);
                let active = handle.store();
                [
                    ramflux_desktop_core::Listing::Devices,
                    ramflux_desktop_core::Listing::Contexts,
                    ramflux_desktop_core::Listing::Contacts,
                    ramflux_desktop_core::Listing::Approvals,
                ]
                .into_iter()
                .all(|listing| active.is_listed(listing))
            })
    });
    let mut last_rpc_count = fake.seen().len();
    let mut quiet_ticks = 0usize;
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(20));
        advance(cx, 100);
        let now_rpc_count = fake.seen().len();
        if now_rpc_count == last_rpc_count {
            quiet_ticks += 1;
            if quiet_ticks >= 3 {
                break;
            }
        } else {
            last_rpc_count = now_rpc_count;
            quiet_ticks = 0;
        }
    }
    assert!(
        quiet_ticks >= 3,
        "startup Unix-socket RPCs did not quiesce after reaching Workspace (seen={last_rpc_count})"
    );
    cx.run_until_parked();

    let visible_now =
        cx.update_window(handle.into(), |_, window, _| window.is_visible()).expect("window");
    assert!(!visible_now, "window must remain hidden after simulate_window_visibility_change");
    advance(cx, 200);
    assert!(
        cx.update(|cx| shell.read(cx).occluded_repaint_schedules()) >= 1,
        "transitioning while occluded must schedule an occluded-window repaint"
    );

    // While occluded and idle, the render clock stays stopped and no extra
    // occluded repaints fire on a loop.
    let schedules_after_settle = cx.update(|cx| shell.read(cx).occluded_repaint_schedules());
    assert!(!cx.update(|cx| shell.read(cx).store().read(cx).render_clock_running()));
    for _ in 0..5 {
        std::thread::sleep(Duration::from_millis(15));
        advance(cx, 1_000);
    }
    assert_eq!(
        cx.update(|cx| shell.read(cx).occluded_repaint_schedules()),
        schedules_after_settle,
        "idle occluded window must not spin repaint flushes"
    );
    assert!(!cx.update(|cx| shell.read(cx).store().read(cx).render_clock_running()));

    fake.shutdown();
}

#[gpui_kit::test]
fn visible_window_never_triggers_occluded_repaint_and_stale_socket_falls_back_to_offline(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();

    // Negative control 1: a visible window connecting to an external daemon
    // relies on its normal frame loop and performs 0 occluded repaint flushes.
    {
        let path = socket_path("bg-visible-control");
        let frames = base_frames();
        let fake = FakeBus::start(&path, move |method, _account, _body| match method {
            "node.list" => Reply::Ok(confirmed_default_node()),
            "account.list" => Reply::Ok(json!({
                "active_account_id": "acct-vis",
                "accounts": [{ "id": "acct-vis", "display_name": "Visible", "locked": false }],
                "account_details": [{
                    "id": "acct-vis",
                    "local_account_id": "acct-vis",
                    "kind": "human",
                    "label": "Visible",
                    "state": "unlocked",
                    "networking": "live",
                    "locked": false,
                }]
            })),
            "account.app_lock.state" => Reply::Ok(json!({
                "enabled": false,
                "timeout_ms": 0,
                "state": "unlocked",
                "generation": 1,
            })),
            _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
        });
        fake.enable_stream();

        let (options, _state) = manual_rfd_options(&path);
        let (_handle, shell) = open_with(cx, options);
        wait(cx, "visible window reaches Workspace", |cx| page(cx, &shell) == Page::Workspace);
        advance(cx, 250);
        assert_eq!(
            cx.update(|cx| shell.read(cx).occluded_repaint_schedules()),
            0,
            "visible windows must not schedule occluded repaint flushes"
        );
        assert_eq!(
            cx.update(|cx| shell.read(cx).occluded_repaint_flushes()),
            0,
            "visible windows must not execute occluded repaint flushes"
        );
        fake.shutdown();
    }

    // Negative control 2: when auto_start is off and a stale non-listening
    // socket file sits on disk, the probe clears connecting_external and shows
    // the offline Start button without spawning a daemon.
    {
        let path = socket_path("bg-stale-socket");
        std::fs::write(&path, b"").expect("stale socket placeholder");
        let (options, _state) = manual_rfd_options(&path);
        let (handle, shell) = open_with(cx, options);
        wait(cx, "stale socket falls back to offline daemon offer", |cx| {
            !cx.update(|cx| shell.read(cx).launcher().read(cx).is_connecting_external())
                && exists(cx, handle, "entry-daemon-start")
        });
        assert_eq!(page(cx, &shell), Page::Entry(EntryStep::Daemon));
        assert!(!cx.update(|cx| shell.read(cx).launcher().read(cx).owns_daemon()));
        let _ = std::fs::remove_file(&path);
    }
}

#[gpui_kit::test]
fn startup_with_zero_unlocked_accounts_sends_no_owner_agent_requests_until_unlock(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let path = socket_path("bg-no-owner-agents");
    let frames = base_frames();
    let unlocked = Arc::new(AtomicBool::new(false));
    let unlocked_h = unlocked.clone();

    let fake = FakeBus::start(&path, move |method, _account, _body| match method {
        "node.list" => Reply::Ok(confirmed_default_node()),
        "account.list" => {
            if unlocked_h.load(Ordering::SeqCst) {
                Reply::Ok(json!({
                    "active_account_id": "acct-later",
                    "accounts": [{ "id": "acct-later", "display_name": "Later", "locked": false }],
                    "account_details": [{
                        "id": "acct-later",
                        "local_account_id": "acct-later",
                        "kind": "human",
                        "label": "Later",
                        "state": "unlocked",
                        "networking": "live",
                        "locked": false,
                    }]
                }))
            } else {
                Reply::Ok(json!({ "accounts": [], "account_details": [] }))
            }
        }
        "account.app_lock.state" => Reply::Ok(json!({
            "enabled": false,
            "timeout_ms": 0,
            "state": "unlocked",
            "generation": 1,
        })),
        "agent.catalog" => Reply::Ok(json!({
            "prx_version": "0.9.27",
            "revision": "rev-1",
            "models": [],
            "tools": [],
            "default_autonomy": "full",
            "reserved_names": [],
        })),
        "agent.list" => Reply::Ok(json!({
            "page": { "records": [], "journal_cursor": "c-0" }
        })),
        _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
    });
    fake.enable_stream();

    let (options, _state) = manual_rfd_options(&path);
    let (handle, shell) = open_with(cx, options);

    wait(cx, "daemon connected with 0 accounts", |cx| {
        cx.update(|cx| {
            let shell = shell.read(cx);
            let entry = shell.store().read(cx).entry_store();
            shell.page() == Page::Entry(EntryStep::Account)
                && entry.source_status() == SourceStatus::Connected
                && entry.is_listed(ramflux_desktop_core::Listing::Accounts)
        })
    });

    // Even opening Settings -> Agents with 0 unlocked accounts must not send
    // owner-scoped `agent.catalog`, `agent.watch`, or `agent.operation.get`.
    cx.update(|cx| shell.update(cx, |s, cx| s.open_settings_at(SettingsSection::Agents, cx)));
    cx.run_until_parked();
    in_window(cx, handle, |_, _| {});
    for _ in 0..8 {
        std::thread::sleep(Duration::from_millis(15));
        advance(cx, 500);
    }

    let owner_agent_calls_before: Vec<_> = fake
        .seen()
        .into_iter()
        .filter(|s| {
            matches!(s.method.as_str(), "agent.catalog" | "agent.watch" | "agent.operation.get")
        })
        .collect();
    assert!(
        owner_agent_calls_before.is_empty(),
        "must not dispatch owner-scoped agent requests with 0 unlocked accounts: {owner_agent_calls_before:?}"
    );
    let daemon_failures =
        cx.update(|cx| shell.read(cx).store().read(cx).entry_store().failures().to_vec());
    assert_eq!(
        cx.update(|cx| shell.read(cx).store().read(cx).entry_store().failures_total()),
        0,
        "no ownerless agent failure may be recorded in daemon store: {daemon_failures:?}"
    );
    assert!(
        cx.update(|cx| shell.read(cx).store().read(cx).entry_store().agent_host().is_none()),
        "must not dispatch local PRX host status probe onto daemon store with 0 unlocked accounts: {:?}",
        cx.update(|cx| shell.read(cx).store().read(cx).entry_store().agent_host().cloned())
    );

    // Positive control: once a human account unlocks on the daemon, the panel
    // fetches `agent.catalog` scoped to that owner account.
    unlocked.store(true, Ordering::SeqCst);
    cx.update(|cx| shell.read(cx).store().read(cx).refresh_daemon());
    wait(cx, "agent.catalog dispatched with unlocked owner account", |cx| {
        let _ = cx;
        fake.seen()
            .into_iter()
            .any(|s| s.method == "agent.catalog" && s.account.as_deref() == Some("acct-later"))
    });

    fake.shutdown();
}
