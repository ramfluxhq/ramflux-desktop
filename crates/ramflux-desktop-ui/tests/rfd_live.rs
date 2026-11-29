// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! The production window root, headless, on a real `rf daemon` from the
//! pinned product revision (source = rfd), without a node: the entry page
//! shows the daemon's status and the explicit empty node list, a stopped
//! daemon sends it back to the daemon step, and a restarted one is picked
//! up again; a daemon started from the app's own button is stopped
//! gracefully (`daemon.stop`, no signal).
//!
//! On a prepared data root, the app lock pages follow the daemon, and with
//! two person accounts the multi-account lock rule (lead decision 10.17)
//! holds on a real daemon: the cover stays bound to the presented account
//! while another account is session-locked, a closed account never covers
//! an open one after a restart, a non-presented account's timeout leaves the
//! presented one usable, and a stale unlock preference never moves the
//! window off a held presented account (UX-FIX-01 audit round 4, checks
//! 1-4).
//!
//! Ignored by default. Run with a pinned `rf`:
//!
//! ```sh
//! RAMFLUX_LIVE_DAEMON=1 RAMFLUX_RF_BIN=/path/to/bin/rf \
//!   cargo test -p ramflux-desktop-ui --test rfd_live -- --ignored --test-threads=1
//! ```
//!
//! The lock scenarios also need `RAMFLUX_LIVE_APP_LOCK_TEMPLATE` (a prepared
//! data root whose person accounts the daemon opens by itself, app lock
//! off); the four multi-account scenarios need two person accounts in it
//! and their shared account code in `RAMFLUX_LIVE_APP_LOCK_CODE`, and skip
//! visibly otherwise.

mod common;

use std::time::Duration;

use common::*;
use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use ramflux_desktop_core::{Listing, SourceStatus};
use ramflux_desktop_sdk::SdkConfig;
use ramflux_desktop_test::live_daemon::{self, LiveDaemon};
use ramflux_desktop_ui::i18n::tr;
use ramflux_desktop_ui::route::{EntryStep, Page};
use ramflux_desktop_ui::shell::{ShellOptions, SourceChoice};
use ramflux_desktop_ui::workspace::PrefsStore;

fn options(daemon: &LiveDaemon) -> ShellOptions {
    options_at(&daemon.socket())
}

fn options_at(socket: &std::path::Path) -> ShellOptions {
    let config =
        SdkConfig { reconnect_backoff: Duration::from_millis(200), ..SdkConfig::new(socket) };
    ShellOptions {
        source: SourceChoice::Rfd(config),
        scenario: String::new(),
        start_clock: true,
        wall_clock: false,
        prefs: PrefsStore::in_memory(),
        launch: ramflux_desktop_ui::launch::LaunchOptions::in_memory(),
    }
}

/// Lets the bridge thread talk to the daemon while the GPUI clock ticks.
fn wait(cx: &mut TestAppContext, what: &str, mut done: impl FnMut(&mut TestAppContext) -> bool) {
    for _ in 0..600 {
        if done(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
        advance(cx, 50);
    }
    panic!("timed out waiting for: {what}");
}

#[gpui_kit::test]
#[ignore = "needs a real rf daemon: RAMFLUX_LIVE_DAEMON=1 RAMFLUX_RF_BIN=..."]
fn the_window_on_a_real_daemon_shows_the_empty_node_list_and_follows_a_restart(
    cx: &mut TestAppContext,
) {
    if !live_daemon::enabled() {
        live_daemon::report_skip(
            "rfd_live::the_window_on_a_real_daemon_shows_the_empty_node_list_and_follows_a_restart",
            &format!("set {}=1 to run against a real daemon", live_daemon::ENABLE_ENV),
        );
        return;
    }
    let mut daemon = LiveDaemon::start("ui").unwrap_or_else(|e| panic!("daemon: {e}"));
    let (handle, shell) = open_with(cx, options(&daemon));
    wait(cx, "nodes listed", |cx| {
        with_store(cx, &shell, |s| {
            s.source_status() == SourceStatus::Connected && s.is_listed(Listing::Nodes)
        })
    });
    assert_eq!(page(cx, &shell), Page::Entry(EntryStep::Node));
    // The socket is a technical detail: one click on "Technical details" away.
    assert!(!exists(cx, handle, "entry-daemon-info"), "the details are collapsed");
    click(cx, handle, "entry-node-details-toggle");
    assert!(exists(cx, handle, "entry-daemon-info"), "the daemon's socket and accounts show");
    let empty = in_window(cx, handle, |window, _| {
        window.try_find("entry-node-empty").and_then(|e| e.label().map(str::to_owned))
    });
    assert_eq!(empty.as_deref(), Some(tr("entry.node.none").as_ref()), "explicit empty state");
    assert!(!exists(cx, handle, "entry-node-loading"), "no perpetual spinner");

    daemon.stop();
    wait(cx, "disconnected", |cx| {
        with_store(cx, &shell, |s| s.source_status() == SourceStatus::Disconnected)
    });
    daemon.restart().unwrap_or_else(|e| panic!("restart: {e}"));
    wait(cx, "reconnected", |cx| {
        with_store(cx, &shell, |s| s.source_status() == SourceStatus::Connected)
    });
    assert_eq!(page(cx, &shell), Page::Entry(EntryStep::Node), "back on the node step");
    assert!(exists(cx, handle, "entry-node-empty"));
}

/// A short temporary directory for a daemon the app starts; removed on drop.
struct AppDaemonDir(std::path::PathBuf);

impl Drop for AppDaemonDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[gpui_kit::test]
#[ignore = "needs a real rf daemon: RAMFLUX_LIVE_DAEMON=1 RAMFLUX_RF_BIN=..."]
fn a_daemon_started_from_the_app_is_stopped_gracefully(cx: &mut TestAppContext) {
    use ramflux_desktop_sdk::local::{LaunchSettings, LaunchStore, OwnedDaemonFile};
    use ramflux_desktop_ui::launch::{LaunchOptions, LaunchState};
    if !live_daemon::enabled() {
        live_daemon::report_skip(
            "rfd_live::a_daemon_started_from_the_app_is_stopped_gracefully",
            &format!("set {}=1 to run against a real daemon", live_daemon::ENABLE_ENV),
        );
        return;
    }
    let rf = live_daemon::rf_binary().unwrap_or_else(|e| panic!("rf: {e}"));
    let dir = AppDaemonDir(std::path::PathBuf::from(format!("/tmp/rf-f7-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&dir.0);
    std::fs::create_dir_all(&dir.0).expect("dir");
    let store = LaunchStore::at(dir.0.join("desktop-settings.json"));
    let settings = LaunchSettings {
        daemon_binary: Some(rf),
        data_dir: Some(dir.0.join("data")),
        ..LaunchSettings::default()
    };
    store.save(&settings).expect("settings");
    let owned = OwnedDaemonFile::at(dir.0.join("owned-daemon.json"));
    let socket = dir.0.join("rfd.sock");
    let mut options = options_at(&socket);
    options.launch = LaunchOptions {
        store,
        bundled: None,
        log_dir: Some(dir.0.join("logs")),
        owned: owned.clone(),
        ..LaunchOptions::default()
    };
    let (handle, shell) = open_with(cx, options);
    let launcher = cx.update(|cx| shell.read(cx).launcher().clone());
    click(cx, handle, "entry-daemon-start");
    wait(cx, "running", |cx| {
        cx.update(|cx| matches!(launcher.read(cx).state(), LaunchState::Running { .. }))
    });
    assert!(owned.load().is_some(), "the started daemon is recorded");
    cx.update(|cx| launcher.update(cx, |launcher, cx| launcher.stop(cx)));
    wait(cx, "stopped", |cx| cx.update(|cx| *launcher.read(cx).state() == LaunchState::Idle));
    assert_eq!(
        cx.update(|cx| launcher.read(cx).last_stop_graceful()),
        Some(true),
        "ended by daemon.stop, not by a signal"
    );
    assert!(!socket.exists(), "the daemon removed its socket");
    assert_eq!(owned.load(), None, "the record is cleared");
    wait(cx, "disconnected", |cx| {
        with_store(cx, &shell, |s| s.source_status() == SourceStatus::Disconnected)
    });
}

/// A daemon on a copy of the prepared data root (an account the daemon opens
/// by itself); `None` when live tests or the template are not switched on.
fn prepared_daemon(tag: &str) -> Option<LiveDaemon> {
    let test = format!("rfd_live::{tag}");
    if !live_daemon::enabled() {
        live_daemon::report_skip(
            &test,
            &format!("set {}=1 to run against a real daemon", live_daemon::ENABLE_ENV),
        );
        return None;
    }
    let Some(template) = std::env::var_os(live_daemon::TEMPLATE_ENV) else {
        live_daemon::report_skip(
            &test,
            &format!(
                "set {} to a prepared data root (one person account the daemon opens by itself, app lock off)",
                live_daemon::TEMPLATE_ENV
            ),
        );
        return None;
    };
    let daemon = LiveDaemon::start_from(tag, std::path::Path::new(&template))
        .unwrap_or_else(|e| panic!("daemon: {e}"));
    // The daemon opens the account by itself a moment after it answers; the
    // window lists accounts once when it connects.
    for _ in 0..200 {
        let listed = daemon.call(None, "account", "account.list", &serde_json::json!({}));
        if listed.is_ok_and(|l| l["account_details"][0]["state"] == "unlocked") {
            return Some(daemon);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("the daemon did not open the prepared account");
}

/// The id of the one account the prepared daemon has open.
fn open_account(daemon: &LiveDaemon) -> ramflux_desktop_core::AccountId {
    let listed = daemon
        .call(None, "account", "account.list", &serde_json::json!({}))
        .unwrap_or_else(|e| panic!("{e}"));
    let id = listed["accounts"][0]["id"].as_str().expect("an open account").to_owned();
    ramflux_desktop_core::AccountId::new(id)
}

/// Submits `kind` as the window's human would.
fn submit(
    cx: &mut TestAppContext,
    handle: gpui_kit::WindowHandle<gpui_kit::base::Root>,
    shell: &gpui_kit::Entity<ramflux_desktop_ui::shell::Shell>,
    kind: ramflux_desktop_core::IntentKind,
) -> String {
    let root = cx.update(|cx| shell.read(cx).root().clone());
    in_window(cx, handle, move |window, cx| {
        root.update(cx, |root, cx| {
            root.submit(ramflux_desktop_core::Intent::human(kind), window, cx)
        })
    })
}

/// The app lock the daemon session's store holds for `account`.
fn lock_state(
    cx: &mut TestAppContext,
    shell: &gpui_kit::Entity<ramflux_desktop_ui::shell::Shell>,
    account: &ramflux_desktop_core::AccountId,
) -> Option<ramflux_desktop_core::AppLock> {
    cx.update(|cx| shell.read(cx).store().read(cx).entry_store().app_lock(account).cloned())
}

fn configure_app_lock(
    cx: &mut TestAppContext,
    handle: gpui_kit::WindowHandle<gpui_kit::base::Root>,
    shell: &gpui_kit::Entity<ramflux_desktop_ui::shell::Shell>,
    account: &ramflux_desktop_core::AccountId,
    timeout_ms: u64,
) {
    let result = submit(
        cx,
        handle,
        shell,
        ramflux_desktop_core::IntentKind::ConfigureAppLock {
            account_id: account.clone(),
            enabled: true,
            timeout_ms,
        },
    );
    assert!(result.starts_with("submitted"), "{result}");
    wait(cx, "the lock is on", |cx| {
        lock_state(cx, shell, account)
            .is_some_and(|lock| lock.enabled && lock.timeout_ms == timeout_ms)
    });
}

/// The window goes to the background (the report the root sends) and then
/// nothing changes: no focus change, no input. The daemon's own timer locks
/// the account, and the window must show the lock page.
#[gpui_kit::test]
#[ignore = "needs a real rf daemon and a prepared account: RAMFLUX_LIVE_DAEMON=1 RAMFLUX_RF_BIN=... RAMFLUX_LIVE_APP_LOCK_TEMPLATE=..."]
fn the_daemons_timeout_locks_an_unfocused_window_without_a_focus_change(cx: &mut TestAppContext) {
    let Some(daemon) = prepared_daemon("lock-timeout") else { return };
    let account = open_account(&daemon);
    let (handle, shell) = open_with(cx, options(&daemon));
    wait(cx, "the workspace", |cx| page(cx, &shell) == Page::Workspace);
    configure_app_lock(cx, handle, &shell, &account, 1_500);
    assert_eq!(page(cx, &shell), Page::Workspace);
    let result = submit(
        cx,
        handle,
        &shell,
        ramflux_desktop_core::IntentKind::AppLockLifecycle {
            account_id: account.clone(),
            phase: ramflux_desktop_core::AppLockPhase::Background,
        },
    );
    assert!(result.starts_with("submitted"), "{result}");
    let started = std::time::Instant::now();
    wait(cx, "the lock page", |cx| page(cx, &shell) == Page::Lock);
    println!("the lock page showed {:?} after the background report", started.elapsed());
    assert_no_error(cx, handle, "the lock page after the timeout");
    assert!(
        started.elapsed() >= Duration::from_millis(1_000),
        "the page cannot show before the daemon's deadline"
    );
    assert!(
        lock_state(cx, &shell, &account)
            .is_some_and(|lock| lock.reason.as_deref() == Some("timeout"))
    );
}

/// A second control client (as `rf account app-lock lock` is) locks the
/// account while the window stays in the foreground and untouched.
#[gpui_kit::test]
#[ignore = "needs a real rf daemon and a prepared account: RAMFLUX_LIVE_DAEMON=1 RAMFLUX_RF_BIN=... RAMFLUX_LIVE_APP_LOCK_TEMPLATE=..."]
fn a_lock_sent_by_another_control_client_shows_the_lock_page(cx: &mut TestAppContext) {
    let Some(daemon) = prepared_daemon("lock-cli") else { return };
    let account = open_account(&daemon);
    let (handle, shell) = open_with(cx, options(&daemon));
    wait(cx, "the workspace", |cx| page(cx, &shell) == Page::Workspace);
    configure_app_lock(cx, handle, &shell, &account, 600_000);
    assert_eq!(page(cx, &shell), Page::Workspace);
    // Quiet: no request is in flight any more, so only the daemon's
    // `account.app_lock.changed` event (or a refusal of a later request) can
    // tell the idle window. About three seconds of real time.
    for _ in 0..300 {
        std::thread::sleep(Duration::from_millis(10));
        advance(cx, 10);
    }
    assert_eq!(page(cx, &shell), Page::Workspace, "nothing locked it yet");
    let locked = daemon
        .call(Some(account.as_str()), "account", "account.app_lock.lock", &serde_json::json!({}))
        .unwrap_or_else(|e| panic!("{e}"));
    println!("account.app_lock.lock answered: {locked}");
    let started = std::time::Instant::now();
    wait(cx, "the lock page", |cx| page(cx, &shell) == Page::Lock);
    println!("the lock page showed {:?} after the control client's lock", started.elapsed());
    assert_no_error(cx, handle, "the lock page after the control client's lock");
    assert!(
        lock_state(cx, &shell, &account)
            .is_some_and(|lock| lock.state == ramflux_desktop_core::AppLockState::Locked)
    );
}

/// The account code both accounts of a two-account template share (read
/// from the environment, never printed).
const CODE_ENV: &str = "RAMFLUX_LIVE_APP_LOCK_CODE";

/// A prepared two-account daemon for the multi-account lock checks.
struct Pair {
    daemon: LiveDaemon,
    code: String,
    /// The person account first by id.
    first: ramflux_desktop_core::AccountId,
    /// The other one.
    second: ramflux_desktop_core::AccountId,
}

/// A daemon on a copy of a prepared data root with two person accounts the
/// daemon opens by itself; `None` (reported as a skip) when live tests, the
/// template or the code are not switched on, or the template holds fewer
/// than two accounts.
fn prepared_pair(tag: &str) -> Option<Pair> {
    let test = format!("rfd_live::{tag}");
    let Ok(code) = std::env::var(CODE_ENV) else {
        live_daemon::report_skip(
            &test,
            &format!("set {CODE_ENV} to the account code of the prepared accounts"),
        );
        return None;
    };
    let daemon = prepared_daemon(tag)?;
    for _ in 0..200 {
        let listed = daemon
            .call(None, "account", "account.list", &serde_json::json!({}))
            .unwrap_or_else(|e| panic!("{e}"));
        let mut open: Vec<String> = listed["accounts"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .filter(|row| row["locked"] == false)
                    .filter_map(|row| row["id"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let listed_people = listed["account_details"]
            .as_array()
            .map_or(0, |rows| rows.iter().filter(|row| row["kind"] != "headless_ai").count());
        if listed_people < 2 {
            live_daemon::report_skip(
                &test,
                &format!(
                    "{} holds {listed_people} person account(s); this check needs two",
                    live_daemon::TEMPLATE_ENV
                ),
            );
            return None;
        }
        if open.len() >= 2 {
            open.sort();
            let first = ramflux_desktop_core::AccountId::new(open[0].clone());
            let second = ramflux_desktop_core::AccountId::new(open[1].clone());
            return Some(Pair { daemon, code, first, second });
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("the daemon did not open both prepared accounts");
}

/// The short id line the lock page shows for `id` (decision 13).
fn short_id(id: &ramflux_desktop_core::AccountId) -> String {
    let tail = id.as_str().split_once('-').map_or(id.as_str(), |(_, rest)| rest);
    let head: Vec<char> = tail.chars().filter(|c| !c.is_whitespace()).take(8).collect();
    let (first, second) = head.split_at(head.len().min(4));
    let first: String = first.iter().collect();
    let second: String = second.iter().collect();
    if second.is_empty() { first } else { format!("{first} {second}") }
}

/// The account the lock page is bound to, read from its short id line.
fn lock_page_names(
    cx: &mut TestAppContext,
    handle: gpui_kit::WindowHandle<gpui_kit::base::Root>,
    account: &ramflux_desktop_core::AccountId,
) -> bool {
    let shown = in_window(cx, handle, |window, _| {
        window.try_find("lock-short-id").and_then(|e| e.label().map(str::to_owned))
    });
    shown.as_deref() == Some(short_id(account).as_str())
}

fn presented(
    cx: &mut TestAppContext,
    shell: &gpui_kit::Entity<ramflux_desktop_ui::shell::Shell>,
) -> Option<ramflux_desktop_core::AccountId> {
    cx.update(|cx| shell.read(cx).store().read(cx).presented_account().cloned())
}

/// Switches the window to `account` as the switcher's "Switch" does.
fn switch_to(
    cx: &mut TestAppContext,
    shell: &gpui_kit::Entity<ramflux_desktop_ui::shell::Shell>,
    account: &ramflux_desktop_core::AccountId,
) {
    let store = cx.update(|cx| shell.read(cx).store().clone());
    let target = account.clone();
    cx.update(|cx| store.update(cx, |store, cx| store.set_active_account(&target, cx)));
    advance(cx, 100);
}

/// Clicks an element whose id is built at run time.
fn click_id(
    cx: &mut TestAppContext,
    handle: gpui_kit::WindowHandle<gpui_kit::base::Root>,
    id: String,
) {
    in_window(cx, handle, move |window, cx| window.click(id, cx));
}

/// Whether the daemon lists `account` open.
fn daemon_open(daemon: &LiveDaemon, account: &ramflux_desktop_core::AccountId) -> bool {
    daemon.call(None, "account", "account.list", &serde_json::json!({})).is_ok_and(|listed| {
        listed["accounts"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|row| row["id"].as_str() == Some(account.as_str()) && row["locked"] == false)
        })
    })
}

/// Whether the window's store holds `account` session-locked.
fn store_locked(
    cx: &mut TestAppContext,
    shell: &gpui_kit::Entity<ramflux_desktop_ui::shell::Shell>,
    account: &ramflux_desktop_core::AccountId,
) -> bool {
    with_store(cx, shell, |s| {
        s.account(account).is_some_and(|a| a.lock_state == ramflux_desktop_core::LockState::Locked)
    })
}

/// Lets real time pass while the window stays untouched (list refreshes and
/// app lock events arrive on their own).
fn idle(cx: &mut TestAppContext, ms: u64) {
    for _ in 0..ms / 10 {
        std::thread::sleep(Duration::from_millis(10));
        advance(cx, 10);
    }
}

/// The lock family's error elements (the list the no-error check reads).
/// Add a new error element of the lock family here in the same change.
const ERROR_ELEMENTS: [&str; 4] =
    ["lock-refused", "lock-wrong-code", "lock-recovery-wrong-code", "lock-code-wait"];

/// A page that is not in an error state shows none of the lock family's
/// error elements, nor the generic failure sentence, once it has settled
/// (1.5 s after it appeared). The failure names the page and the element.
fn assert_no_error(
    cx: &mut TestAppContext,
    handle: gpui_kit::WindowHandle<gpui_kit::base::Root>,
    page: &str,
) {
    idle(cx, 1_500);
    for id in ERROR_ELEMENTS {
        assert!(
            !exists(cx, handle, id),
            "{page}: the error element {id} is on a page that is not in an error state"
        );
    }
    let generic = tr("backend.failure.generic");
    assert!(
        !has_label(cx, handle, generic.as_ref()),
        "{page}: the failure sentence {generic:?} is on a page that is not in an error state"
    );
}

/// Types `code` on the lock page and presses Unlock.
fn type_code(
    cx: &mut TestAppContext,
    handle: gpui_kit::WindowHandle<gpui_kit::base::Root>,
    code: &str,
) {
    type_into(cx, handle, "passphrase", code);
    click(cx, handle, "unlock");
}

/// Check 1 (R2-M2 event order): A presented with app lock on, B
/// session-locked (as `rf account lock` does) and first by id. "Lock now"
/// on A: the cover is bound to A before and after the account list is
/// refreshed, and the code typed on it opens A.
///
/// Known failure at "B locked" on core 089f1165: B's app lock is off, and the
/// daemon tells no other connection when `account.lock` closes such an
/// account (no `account.app_lock.changed`, no other event; only B's own
/// journal gets an `account.state` entry, and the window streams the
/// presented account's journal only). The window has no signal to list the
/// accounts again. Requested from core (UX-FIX-01-CLOSE desktop round 2);
/// the desktop adds no polling for it.
#[gpui_kit::test]
#[ignore = "needs a real rf daemon and a prepared two-account root: RAMFLUX_LIVE_DAEMON=1 RAMFLUX_RF_BIN=... RAMFLUX_LIVE_APP_LOCK_TEMPLATE=... RAMFLUX_LIVE_APP_LOCK_CODE=..."]
fn the_cover_stays_bound_to_the_presented_account_beside_a_session_locked_one(
    cx: &mut TestAppContext,
) {
    let Some(Pair { daemon, code, first: b, second: a }) = prepared_pair("lock-binding") else {
        return;
    };
    let (handle, shell) = open_with(cx, options(&daemon));
    wait(cx, "the workspace", |cx| page(cx, &shell) == Page::Workspace);
    switch_to(cx, &shell, &a);
    wait(cx, "A presented", |cx| presented(cx, &shell).as_ref() == Some(&a));
    configure_app_lock(cx, handle, &shell, &a, 600_000);
    daemon
        .call(Some(b.as_str()), "account", "account.lock", &serde_json::json!({}))
        .unwrap_or_else(|e| panic!("{e}"));
    wait(cx, "B locked", |cx| store_locked(cx, &shell, &b));
    assert_eq!(page(cx, &shell), Page::Workspace, "a closed B never covers A");
    assert_eq!(presented(cx, &shell).as_ref(), Some(&a));

    let result = submit(
        cx,
        handle,
        &shell,
        ramflux_desktop_core::IntentKind::LockAppNow { account_id: a.clone() },
    );
    assert!(result.starts_with("submitted"), "{result}");
    wait(cx, "the cover", |cx| page(cx, &shell) == Page::Lock);
    assert!(lock_page_names(cx, handle, &a), "the cover is bound to A");
    assert_no_error(cx, handle, "the cover");
    assert!(!exists(cx, handle, "lock-back") && !exists(cx, handle, "account-picker"));
    // The account list refreshes on its own; the cover stays A's.
    idle(cx, 3_000);
    assert_eq!(page(cx, &shell), Page::Lock);
    assert!(lock_page_names(cx, handle, &a), "still bound to A after the refresh");
    assert_eq!(presented(cx, &shell).as_ref(), Some(&a));

    type_code(cx, handle, &code);
    wait(cx, "A's workspace", |cx| page(cx, &shell) == Page::Workspace);
    assert_eq!(presented(cx, &shell).as_ref(), Some(&a));
    assert!(daemon_open(&daemon, &a), "the code opened A");
    assert!(!daemon_open(&daemon, &b), "and nothing else");
}

/// Check 2 (R3-M1): both accounts with app lock on, the daemon restarts, so
/// both are closed with `cold_start`. The picker shows; B is unlocked from
/// it. B's workspace shows, A is "Locked" in the switcher, A's lock page
/// opens from there, and Back returns to B.
#[gpui_kit::test]
#[ignore = "needs a real rf daemon and a prepared two-account root: RAMFLUX_LIVE_DAEMON=1 RAMFLUX_RF_BIN=... RAMFLUX_LIVE_APP_LOCK_TEMPLATE=... RAMFLUX_LIVE_APP_LOCK_CODE=..."]
fn after_a_restart_a_cold_account_never_covers_the_one_opened_from_the_picker(
    cx: &mut TestAppContext,
) {
    let Some(Pair { mut daemon, code, first: a, second: b }) = prepared_pair("lock-cold") else {
        return;
    };
    let (handle, shell) = open_with(cx, options(&daemon));
    wait(cx, "the workspace", |cx| page(cx, &shell) == Page::Workspace);
    configure_app_lock(cx, handle, &shell, &a, 600_000);
    configure_app_lock(cx, handle, &shell, &b, 600_000);

    daemon.stop();
    wait(cx, "disconnected", |cx| {
        with_store(cx, &shell, |s| s.source_status() == SourceStatus::Disconnected)
    });
    daemon.restart().unwrap_or_else(|e| panic!("restart: {e}"));
    wait(cx, "the picker", |cx| {
        with_store(cx, &shell, |s| s.source_status() == SourceStatus::Connected)
            && exists(cx, handle, "account-picker")
    });
    let cold = lock_state(cx, &shell, &a);
    println!(
        "A after the restart: state {:?}, reason {:?}",
        cold.as_ref().map(|lock| lock.state),
        cold.as_ref().and_then(|lock| lock.reason.clone())
    );
    click_id(cx, handle, format!("account-{b}"));
    assert!(lock_page_names(cx, handle, &b), "the picked row's lock page");
    assert_no_error(cx, handle, "the picked row's lock page");
    assert!(exists(cx, handle, "lock-back"), "Back to accounts");
    type_code(cx, handle, &code);
    wait(cx, "B's workspace", |cx| page(cx, &shell) == Page::Workspace);
    assert_eq!(presented(cx, &shell).as_ref(), Some(&b));

    // A is listed "Locked" and opens only on its own lock page.
    click(cx, handle, "nav-account");
    assert!(exists(cx, handle, &format!("identity-unlock-{a}")), "A is Locked in the switcher");
    click_id(cx, handle, format!("identity-unlock-{a}"));
    wait(cx, "A's lock page", |cx| page(cx, &shell) == Page::Lock);
    assert!(lock_page_names(cx, handle, &a));
    assert_no_error(cx, handle, "A's lock page");
    click(cx, handle, "lock-back");
    wait(cx, "back to B", |cx| page(cx, &shell) == Page::Workspace);
    assert_eq!(presented(cx, &shell).as_ref(), Some(&b));
    assert!(!daemon_open(&daemon, &a), "A stayed closed");
}

/// Check 3: B (not presented) times out in the background. A stays usable,
/// switching to B is refused, and B opens only on its own lock page.
#[gpui_kit::test]
#[ignore = "needs a real rf daemon and a prepared two-account root: RAMFLUX_LIVE_DAEMON=1 RAMFLUX_RF_BIN=... RAMFLUX_LIVE_APP_LOCK_TEMPLATE=... RAMFLUX_LIVE_APP_LOCK_CODE=..."]
fn a_background_timeout_of_another_account_leaves_the_presented_one_usable(
    cx: &mut TestAppContext,
) {
    let Some(Pair { daemon, code: _, first: a, second: b }) = prepared_pair("lock-other-timeout")
    else {
        return;
    };
    let (handle, shell) = open_with(cx, options(&daemon));
    wait(cx, "the workspace", |cx| page(cx, &shell) == Page::Workspace);
    switch_to(cx, &shell, &a);
    wait(cx, "A presented", |cx| presented(cx, &shell).as_ref() == Some(&a));
    configure_app_lock(cx, handle, &shell, &b, 1_500);
    let result = submit(
        cx,
        handle,
        &shell,
        ramflux_desktop_core::IntentKind::AppLockLifecycle {
            account_id: b.clone(),
            phase: ramflux_desktop_core::AppLockPhase::Background,
        },
    );
    assert!(result.starts_with("submitted"), "{result}");
    wait(cx, "B held", |cx| {
        lock_state(cx, &shell, &b)
            .is_some_and(|lock| lock.state == ramflux_desktop_core::AppLockState::Locked)
    });
    idle(cx, 1_000);
    assert_eq!(page(cx, &shell), Page::Workspace, "A stays usable");
    assert_eq!(presented(cx, &shell).as_ref(), Some(&a));

    // A switch to the held B is refused.
    switch_to(cx, &shell, &b);
    assert_eq!(presented(cx, &shell).as_ref(), Some(&a), "no switch to a held account");
    assert_eq!(page(cx, &shell), Page::Workspace);

    // B opens only on its own lock page, and Back returns to A.
    click(cx, handle, "nav-account");
    assert!(exists(cx, handle, &format!("identity-unlock-{b}")), "B is Locked in the switcher");
    click_id(cx, handle, format!("identity-unlock-{b}"));
    wait(cx, "B's lock page", |cx| page(cx, &shell) == Page::Lock);
    assert!(lock_page_names(cx, handle, &b));
    assert_no_error(cx, handle, "B's lock page");
    click(cx, handle, "lock-back");
    wait(cx, "back to A", |cx| page(cx, &shell) == Page::Workspace);
    assert_eq!(presented(cx, &shell).as_ref(), Some(&a));
}

/// Check 4 (R4-M1): a wrong code on B's lock page opened from the switcher,
/// Back, then A (presented) times out and B is opened from a terminal
/// (`rf account unlock`). The window stays on A's cover.
///
/// Known failure at "B locked" on core 089f1165, for the reason given on
/// the first check: the daemon tells no other connection when `account.lock`
/// closes an account whose app lock is off. The later wait for "B open in
/// the window's store" after `rf account unlock` depends on the same missing
/// notice (an unlock of such an account is not announced either).
#[gpui_kit::test]
#[ignore = "needs a real rf daemon and a prepared two-account root: RAMFLUX_LIVE_DAEMON=1 RAMFLUX_RF_BIN=... RAMFLUX_LIVE_APP_LOCK_TEMPLATE=... RAMFLUX_LIVE_APP_LOCK_CODE=..."]
fn a_stale_unlock_preference_never_moves_the_window_off_a_held_presented_account(
    cx: &mut TestAppContext,
) {
    let Some(Pair { daemon, code, first: a, second: b }) = prepared_pair("lock-stale-prefer")
    else {
        return;
    };
    let (handle, shell) = open_with(cx, options(&daemon));
    wait(cx, "the workspace", |cx| page(cx, &shell) == Page::Workspace);
    switch_to(cx, &shell, &a);
    wait(cx, "A presented", |cx| presented(cx, &shell).as_ref() == Some(&a));
    configure_app_lock(cx, handle, &shell, &a, 1_500);
    daemon
        .call(Some(b.as_str()), "account", "account.lock", &serde_json::json!({}))
        .unwrap_or_else(|e| panic!("{e}"));
    wait(cx, "B locked", |cx| store_locked(cx, &shell, &b));

    // A wrong code on B's lock page, then Back.
    click(cx, handle, "nav-account");
    click_id(cx, handle, format!("identity-unlock-{b}"));
    wait(cx, "B's lock page", |cx| page(cx, &shell) == Page::Lock);
    assert!(lock_page_names(cx, handle, &b));
    assert_no_error(cx, handle, "B's lock page before a code is typed");
    let wrong: String = code.chars().map(|c| if c == '0' { '1' } else { '0' }).collect::<String>();
    type_code(cx, handle, &wrong);
    wait(cx, "the refusal", |cx| {
        with_store(cx, &shell, |s| {
            s.failures().iter().any(|f| f.method == ramflux_desktop_core::methods::ACCOUNT_UNLOCK)
        })
    });
    click(cx, handle, "lock-back");
    wait(cx, "back to A", |cx| page(cx, &shell) == Page::Workspace);

    // A times out: its cover.
    let result = submit(
        cx,
        handle,
        &shell,
        ramflux_desktop_core::IntentKind::AppLockLifecycle {
            account_id: a.clone(),
            phase: ramflux_desktop_core::AppLockPhase::Background,
        },
    );
    assert!(result.starts_with("submitted"), "{result}");
    wait(cx, "A's cover", |cx| page(cx, &shell) == Page::Lock);
    assert!(lock_page_names(cx, handle, &a));
    assert_no_error(cx, handle, "A's cover");

    // B is opened by another process; the code travels in the child's
    // environment only.
    let rf = live_daemon::rf_binary().unwrap_or_else(|e| panic!("rf: {e}"));
    let mut socket = std::ffi::OsString::from("--socket=");
    socket.push(daemon.socket());
    let output = std::process::Command::new(rf)
        .arg(socket)
        .args([
            "account",
            "unlock",
            &format!("--account={b}"),
            "--passphrase-env=RAMFLUX_LIVE_UNLOCK_CODE",
        ])
        .env("RAMFLUX_LIVE_UNLOCK_CODE", &code)
        .output()
        .unwrap_or_else(|e| panic!("rf account unlock: {e}"));
    assert!(
        output.status.success(),
        "rf account unlock: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    wait(cx, "B open in the window's store", |cx| !store_locked(cx, &shell, &b));
    idle(cx, 3_000);
    assert_eq!(page(cx, &shell), Page::Lock, "the cover stays");
    assert!(lock_page_names(cx, handle, &a), "bound to A");
    assert_eq!(presented(cx, &shell).as_ref(), Some(&a), "P stays A");
}
