// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! End-to-end GPUI + FakeBus integration tests for:
//! 1. Filtering zombie `setup_failed` / `setup_incomplete` accounts out of `account.list`
//!    and translating `CustodySetupFailed` across all 6 beta locales.
//! 2. Keeping `PairingJoinPanel` alive across `refresh_daemon()` so `Shell::sync_page`
//!    never snaps to `Page::Lock` or sends `device.pair.join_qr.cancel`.
//! 3. Instant-QR `delivered` -> automatic OS-keychain code generation -> automatic
//!    `device.pair.join_qr.accept` straight to `VerifySymbols` (zero manual code prompt)
//!    -> `Completed` into `Page::Workspace` while preserving the stored credential.
//! 4. Startup auto-unlock when a stored credential exists and App Lock is off ->
//!    enters `Page::Workspace` automatically without stopping at `Page::Lock`.
//! 5. App Lock enabled, explicit "Lock now", and Settings -> Account inline App Lock
//!    code setup (rotating from stored Keychain code, deleting Keychain entry, enabling
//!    App Lock).
//! 6. Auto-unlock failure (`wrong_passphrase`) -> falls back cleanly to `Page::Lock`
//!    with exactly 1 `account.unlock` attempt (zero retry loop) and clears the stale
//!    credential.
//! 7. Local account removal (`account.remove_local`) -> deletes the stored credential.

mod common;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use common::*;
use gpui_kit::TestAppContext;
use ramflux_desktop_core::{
    AccountId, Intent, IntentKind, SecretInput, check_account_code, methods,
};
use ramflux_desktop_sdk::SdkConfig;
use ramflux_desktop_sdk::local::{CredentialStore, scope_for_socket};
use ramflux_desktop_test::fake_bus::{FakeBus, Reply, socket_path};
use ramflux_desktop_ui::i18n;
use ramflux_desktop_ui::route::{EntryStep, Page};
use ramflux_desktop_ui::settings::SettingsSection;
use ramflux_desktop_ui::shell::{ShellOptions, SourceChoice};
use ramflux_desktop_ui::workspace::PrefsStore;
use serde_json::{Value, json};

const BETA_LOCALES: [&str; 6] = ["en", "zh-CN", "zh-TW", "ja", "ko", "es"];

static LOCALE_RW: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// Shared lock held by tests that render or click UI controls in English so
/// concurrent locale-sweep assertions never mutate the process-wide locale
/// mid-click and shift button bounds.
fn locale_read() -> std::sync::RwLockReadGuard<'static, ()> {
    LOCALE_RW.read().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Exclusive lock held only while sweeping `i18n::set_locale(...)` across the
/// shipped beta locales; unconditionally restores English on drop.
struct LocaleWriteGuard(Option<std::sync::RwLockWriteGuard<'static, ()>>);

impl Drop for LocaleWriteGuard {
    fn drop(&mut self) {
        i18n::set_locale("en");
        let _ = self.0.take();
    }
}

fn locale_write() -> LocaleWriteGuard {
    let guard = LOCALE_RW.write().unwrap_or_else(std::sync::PoisonError::into_inner);
    i18n::set_locale("en");
    LocaleWriteGuard(Some(guard))
}

/// Removes the per-test isolated desktop state directory on drop so concurrent
/// tests using the same `account_id` never contend on the host OS media folder.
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

fn open_live(
    cx: &mut TestAppContext,
    path: &std::path::Path,
    credentials: CredentialStore,
) -> (Opened, IsolatedStateDir) {
    let state_dir = path.with_extension("state");
    let _ = std::fs::remove_dir_all(&state_dir);
    std::fs::create_dir_all(&state_dir).expect("isolated test state dir");
    let mut config = SdkConfig::new(path);
    config.call_api = false;
    config.backup_api = false;
    config.settings_path = Some(state_dir.join("desktop-settings.json"));
    config.credentials = credentials;
    let options = ShellOptions {
        source: SourceChoice::Rfd(config),
        scenario: String::new(),
        start_clock: true,
        wall_clock: false,
        prefs: PrefsStore::in_memory(),
        launch: ramflux_desktop_ui::launch::LaunchOptions::in_memory(),
    };
    (open_sized(cx, options, 1600.), IsolatedStateDir(state_dir))
}

fn wait_daemon_connected(
    cx: &mut TestAppContext,
    shell: &gpui_kit::Entity<ramflux_desktop_ui::Shell>,
) {
    wait(cx, "daemon connected", |cx| {
        cx.update(|cx| shell.read(cx).store().read(cx).daemon_connected())
    });
}

fn settle(cx: &mut TestAppContext) {
    for _ in 0..10 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        advance(cx, 100);
    }
}

fn seen_count(fake: &FakeBus, method: &str) -> usize {
    fake.seen().into_iter().filter(|s| s.method == method).count()
}

fn open_settings(
    cx: &mut TestAppContext,
    handle: gpui_kit::WindowHandle<gpui_kit::base::Root>,
    shell: &gpui_kit::Entity<ramflux_desktop_ui::Shell>,
    section: SettingsSection,
) {
    cx.update(|cx| shell.update(cx, |shell, cx| shell.open_settings_at(section, cx)));
    cx.run_until_parked();
    in_window(cx, handle, |_, _| {});
}

#[gpui_kit::test]
fn zombie_setup_failed_and_incomplete_accounts_never_trap_in_lock_page(cx: &mut TestAppContext) {
    let locale_guard = locale_read();
    let path = socket_path("pair-zombie-filter");
    let frames = base_frames();
    let fake = FakeBus::start(&path, move |method, _account, _body| match method {
        "node.list" => Reply::Ok(confirmed_default_node()),
        "account.list" => Reply::Ok(json!({
            "accounts": [
                {"id": "acct-zombie-failed", "display_name": "Aborted", "locked": true},
                {"id": "acct-zombie-incomplete", "display_name": "Staging", "locked": true},
                {"id": "acct-zombie-reason", "display_name": "FailedAuthority", "locked": true},
            ],
            "account_details": [
                {
                    "id": "acct-zombie-failed",
                    "label": "Aborted",
                    "state": "locked",
                    "setup_failed": true,
                    "setup_incomplete": false,
                },
                {
                    "id": "acct-zombie-incomplete",
                    "label": "Staging",
                    "state": "locked",
                    "setup_failed": false,
                    "setup_incomplete": true,
                },
                {
                    "id": "acct-zombie-reason",
                    "label": "FailedAuthority",
                    "state": "locked",
                    "reason": "setup_failed_before_authority",
                },
            ],
        })),
        _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
    });
    fake.enable_stream();

    let ((handle, shell), _state) = open_live(cx, &path, CredentialStore::in_memory());
    wait_daemon_connected(cx, &shell);
    wait(cx, "entry account step with zombies filtered out", |cx| {
        cx.update(|cx| {
            let shell = shell.read(cx);
            let entry = shell.store().read(cx).entry_store();
            shell.page() == Page::Entry(EntryStep::Account)
                && entry.is_listed(ramflux_desktop_core::Listing::Accounts)
                && entry.is_listed(ramflux_desktop_core::Listing::Nodes)
        })
    });
    settle(cx);

    assert_eq!(page(cx, &shell), Page::Entry(EntryStep::Account));
    assert!(!exists(cx, handle, "lock-page"), "zombie staging rows must never open Page::Lock");
    assert_eq!(
        cx.update(|cx| shell.read(cx).store().read(cx).entry_store().accounts().count()),
        0,
        "all zombie setup_failed/setup_incomplete rows must be filtered"
    );
    assert_eq!(
        cx.update(|cx| shell.read(cx).store().read(cx).entry_store().failures_total()),
        0,
        "connecting with zero unlocked accounts must not record ownerless agent failures"
    );

    drop(locale_guard);
    // CustodySetupFailed maps cleanly in all 6 shipped beta locales.
    let _locale_mut = locale_write();
    for locale in BETA_LOCALES {
        i18n::set_locale(locale);
        let expected = i18n::tr("backend.failure.custody_setup_failed");
        assert!(!expected.is_empty());
        assert_eq!(i18n::backend_text("CustodySetupFailed"), expected);
        assert_eq!(i18n::backend_text("account did not finish setup"), expected);
        assert_eq!(i18n::backend_text("reservation is latched"), expected);
    }

    fake.shutdown();
}

#[gpui_kit::test]
fn pairing_join_panel_survives_refresh_daemon_without_cancelling_qr(cx: &mut TestAppContext) {
    let _locale = locale_read();
    let path = socket_path("pair-survives-refresh");
    let frames = base_frames();
    let inject_locked_account = Arc::new(AtomicBool::new(false));
    let inject_flag = inject_locked_account.clone();
    let fake = FakeBus::start(&path, move |method, _account, _body| match method {
        "node.list" => Reply::Ok(confirmed_default_node()),
        "account.list" => {
            if inject_flag.load(Ordering::SeqCst) {
                Reply::Ok(json!({
                    "accounts": [
                        {"id": "acct-existing", "display_name": "Existing", "locked": true},
                        {"id": "acct-staging", "display_name": "Staging", "locked": true},
                    ],
                    "account_details": [
                        {
                            "id": "acct-existing",
                            "label": "Existing",
                            "state": "locked",
                            "setup_failed": false,
                            "setup_incomplete": false,
                        },
                        {
                            "id": "acct-staging",
                            "label": "Staging",
                            "state": "locked",
                            "setup_incomplete": true,
                        },
                    ],
                }))
            } else {
                Reply::Ok(json!({ "accounts": [], "account_details": [] }))
            }
        }
        "device.pair.join_qr" => Reply::Ok(json!({
            "schema": "ramflux.pairing.LocalResult.v2",
            "version": 2,
            "outcome": {
                "tag": "rendezvous",
                "value": {
                    "schema": "ramflux.pairing.RendezvousReady.v2",
                    "version": 2,
                    "rendezvous_id": "rid-stay-alive",
                    "qr_payload": "ramflux-pair-qr-v2:eyJ2IjoyLCJyaWQiOiJyaWQtc3RheS1hbGl2ZSJ9",
                    "node_origin": "https://node.ramflux.org:8443",
                    "expires_at": 4_102_444_800_u64,
                }
            }
        })),
        "device.pair.join_qr.status" => Reply::Ok(json!({
            "schema": "ramflux.pairing.LocalResult.v2",
            "version": 2,
            "outcome": {
                "tag": "rendezvous_status",
                "value": {
                    "schema": "ramflux.pairing.RendezvousStatus.v2",
                    "version": 2,
                    "rendezvous_id": "rid-stay-alive",
                    "state": "waiting",
                    "expires_at": 4_102_444_800_u64,
                }
            }
        })),
        _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
    });
    fake.enable_stream();

    let ((handle, shell), _state) = open_live(cx, &path, CredentialStore::in_memory());
    wait_daemon_connected(cx, &shell);
    wait(cx, "entry account step ready", |cx| {
        page(cx, &shell) == Page::Entry(EntryStep::Account)
            && exists(cx, handle, "account-link-device")
    });

    // Click "Link this device" -> QR waiting screen opens.
    click(cx, handle, "account-link-device");
    wait(cx, "QR waiting visible", |cx| exists(cx, handle, "pairing-join-qr-waiting"));
    assert!(exists(cx, handle, "pairing-join-qr-code"));
    assert_eq!(seen_count(&fake, "device.pair.join_qr"), 1);

    // Now simulate a background `refresh_daemon()` returning a pre-existing locked
    // account AND a zombie staging row while the QR panel is open.
    inject_locked_account.store(true, Ordering::SeqCst);
    for _ in 0..3 {
        cx.update(|cx| shell.read(cx).store().read(cx).refresh_daemon());
        wait(cx, "locked account visible in daemon store", |cx| {
            cx.update(|cx| {
                shell
                    .read(cx)
                    .store()
                    .read(cx)
                    .entry_store()
                    .account(&AccountId::new("acct-existing"))
                    .is_some()
            })
        });
        settle(cx);
    }

    assert_eq!(
        page(cx, &shell),
        Page::Entry(EntryStep::Account),
        "Shell::sync_page must hold Entry(Account) while PairingJoinPanel is open"
    );
    assert!(
        exists(cx, handle, "pairing-join-qr-waiting"),
        "PairingJoinPanel must keep rendering even when locked accounts exist"
    );
    assert_eq!(
        seen_count(&fake, "device.pair.join_qr.cancel"),
        0,
        "refresh_daemon must NEVER cancel the active QR slot"
    );

    fake.shutdown();
}

#[gpui_kit::test]
fn instant_qr_delivered_auto_accepts_straight_to_verify_symbols_and_stores_keychain_code(
    cx: &mut TestAppContext,
) {
    let _locale = locale_read();
    let path = socket_path("pair-qr-auto-accept");
    let scope = scope_for_socket(&path);
    let credentials = CredentialStore::in_memory();
    let frames = base_frames();

    // 0 = waiting, 1 = delivered, 2 = completed (account open)
    let stage = Arc::new(AtomicU8::new(0));
    let stage_h = stage.clone();
    let joined_account = Arc::new(Mutex::new(None::<String>));
    let joined_account_h = joined_account.clone();

    let fake = FakeBus::start(&path, move |method, account, _body| match method {
        "node.list" => Reply::Ok(confirmed_default_node()),
        "account.list" => {
            if stage_h.load(Ordering::SeqCst) >= 2
                && let Some(id) = joined_account_h.lock().expect("joined").clone()
            {
                return Reply::Ok(json!({
                    "accounts": [{"id": id, "display_name": "Linked Account", "locked": false}],
                    "account_details": [{
                        "id": id,
                        "label": "Linked Account",
                        "state": "unlocked",
                        "networking": "live",
                    }],
                }));
            }
            Reply::Ok(json!({ "accounts": [], "account_details": [] }))
        }
        "device.pair.join_qr" => {
            if let Some(acct) = account {
                *joined_account_h.lock().expect("joined") = Some(acct.to_owned());
            }
            Reply::Ok(json!({
                "schema": "ramflux.pairing.LocalResult.v2",
                "version": 2,
                "outcome": {
                    "tag": "rendezvous",
                    "value": {
                        "schema": "ramflux.pairing.RendezvousReady.v2",
                        "version": 2,
                        "rendezvous_id": "rid-instant-1",
                        "qr_payload": "ramflux-pair-qr-v2:eyJ2IjoyLCJyaWQiOiJyaWQtaW5zdGFudC0xIn0",
                        "node_origin": "https://node.ramflux.org:8443",
                        "expires_at": 4_102_444_800_u64,
                    }
                }
            }))
        }
        "device.pair.join_qr.status" => {
            let state = if stage_h.load(Ordering::SeqCst) >= 1 { "delivered" } else { "waiting" };
            Reply::Ok(json!({
                "schema": "ramflux.pairing.LocalResult.v2",
                "version": 2,
                "outcome": {
                    "tag": "rendezvous_status",
                    "value": {
                        "schema": "ramflux.pairing.RendezvousStatus.v2",
                        "version": 2,
                        "rendezvous_id": "rid-instant-1",
                        "state": state,
                        "expires_at": 4_102_444_800_u64,
                    }
                }
            }))
        }
        "device.pair.join_qr.accept" => Reply::Ok(json!({
            "schema": "ramflux.pairing.LocalResult.v2",
            "version": 2,
            "outcome": {
                "tag": "update",
                "value": {
                    "operation_id": "op-instant-1",
                    "generation": 1,
                    "phase": "sas_pending",
                    "peer_name": "Phone",
                    "emoji_indices": [0, 7, 14, 21, 28, 35, 42],
                    "transcript_hash": "th-instant-1",
                }
            }
        })),
        "device.pair.status" => Reply::Ok(json!({
            "schema": "ramflux.pairing.LocalResult.v2",
            "version": 2,
            "outcome": {
                "tag": "full_status",
                "value": {
                    "operation_id": "op-instant-1",
                    "generation": 1,
                    "phase": "sas_pending",
                    "peer_name": "Phone",
                    "emoji_indices": [0, 7, 14, 21, 28, 35, 42],
                    "transcript_hash": "th-instant-1",
                }
            }
        })),
        "device.pair.confirm" => {
            stage_h.store(2, Ordering::SeqCst);
            Reply::Ok(json!({
                "schema": "ramflux.pairing.LocalResult.v2",
                "version": 2,
                "outcome": {
                    "tag": "update",
                    "value": {
                        "operation_id": "op-instant-1",
                        "generation": 2,
                        "phase": "completed",
                        "peer_name": "Phone",
                        "transcript_hash": "th-instant-1",
                    }
                }
            }))
        }
        "account.status" => Reply::Ok(json!({ "open": true })),
        _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
    });
    fake.enable_stream();

    let ((handle, shell), _state) = open_live(cx, &path, credentials.clone());
    wait_daemon_connected(cx, &shell);
    wait(cx, "entry link button", |cx| exists(cx, handle, "account-link-device"));

    click(cx, handle, "account-link-device");
    wait(cx, "QR waiting screen", |cx| exists(cx, handle, "pairing-join-qr-waiting"));

    // Phone scans QR -> rendezvous transitions to `delivered`.
    stage.store(1, Ordering::SeqCst);

    // Advance test clock past STATUS_POLL so qr_poll_loop picks up `delivered`,
    // auto-generates a code, stores it in CredentialStore, submits
    // `device.pair.join_qr.accept`, and lands STRAIGHT on VerifySymbols!
    wait(cx, "VerifySymbols after auto-accept", |cx| {
        advance(cx, 500);
        exists(cx, handle, "pairing-join-verify-symbols")
    });

    assert!(
        !exists(cx, handle, "pairing-join-qr-delivered-setup"),
        "delivered must never prompt for a manual 6-digit account code"
    );
    assert!(!exists(cx, handle, "pairing-join-passphrase-input"));
    assert!(exists(cx, handle, "pairing-join-confirm-sas"));
    assert_eq!(seen_count(&fake, "device.pair.join_qr.accept"), 1);

    let linked_id = joined_account
        .lock()
        .expect("joined")
        .clone()
        .expect("join_qr captured generated account id");
    let stored = credentials
        .load(&scope, &linked_id)
        .expect("load credential")
        .expect("auto-generated code must be stored in CredentialStore");
    assert!(
        check_account_code(stored.expose()).is_ok(),
        "auto-generated code must pass account code policy"
    );

    // User confirms SAS symbols -> pairing completes -> Workspace opens unlocked!
    click(cx, handle, "pairing-join-confirm-sas");
    wait(cx, "workspace opens after pairing completion", |cx| {
        advance(cx, 200);
        page(cx, &shell) == Page::Workspace
    });

    // Stored credential remains intact after completion for future auto-unlocks.
    let kept = credentials
        .load(&scope, &linked_id)
        .expect("load credential after completion")
        .expect("credential must remain stored after pairing completes");
    assert_eq!(kept.expose(), stored.expose());

    fake.shutdown();
}

#[gpui_kit::test]
fn startup_auto_unlock_opens_workspace_when_credential_exists_and_app_lock_off(
    cx: &mut TestAppContext,
) {
    let _locale = locale_read();
    let path = socket_path("pair-autounlock-happy");
    let scope = scope_for_socket(&path);
    let credentials = CredentialStore::in_memory();
    credentials
        .store(&scope, "acct-main", &SecretInput::new("839274".to_owned()))
        .expect("seed credential");

    let frames = base_frames();
    let unlocked = Arc::new(AtomicBool::new(false));
    let unlocked_h = unlocked.clone();
    let seen_passphrase = Arc::new(Mutex::new(None::<String>));
    let seen_pass_h = seen_passphrase.clone();

    let fake = FakeBus::start(&path, move |method, _account, body| match method {
        "node.list" => Reply::Ok(confirmed_default_node()),
        "account.list" => {
            let is_open = unlocked_h.load(Ordering::SeqCst);
            Reply::Ok(json!({
                "accounts": [{"id": "acct-main", "display_name": "Main", "locked": !is_open}],
                "account_details": [{
                    "id": "acct-main",
                    "label": "Main",
                    "state": if is_open { "unlocked" } else { "locked" },
                    "networking": if is_open { "live" } else { "offline" },
                }],
            }))
        }
        "account.app_lock.state" => Reply::Ok(json!({
            "enabled": false,
            "timeout_ms": 0,
            "state": "unlocked",
            "reason": "authenticated",
            "remaining_ms": 0,
            "presence_available": false,
            "generation": 1,
        })),
        "account.unlock" => {
            *seen_pass_h.lock().expect("pass") = body["passphrase"].as_str().map(str::to_owned);
            unlocked_h.store(true, Ordering::SeqCst);
            Reply::Ok(json!({ "account_id": "acct-main", "unlocked": true }))
        }
        _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
    });
    fake.enable_stream();

    let ((_handle, shell), _state) = open_live(cx, &path, credentials);
    let mut ever_saw_lock_page = false;
    wait(cx, "auto-unlock into workspace", |cx| {
        if page(cx, &shell) == Page::Lock {
            ever_saw_lock_page = true;
        }
        page(cx, &shell) == Page::Workspace
    });

    assert!(
        !ever_saw_lock_page,
        "startup auto-unlock must hold loading state and never flash Page::Lock"
    );
    assert_eq!(seen_count(&fake, "account.unlock"), 1);
    assert_eq!(seen_passphrase.lock().expect("pass").as_deref(), Some("839274"));

    fake.shutdown();
}

#[gpui_kit::test]
fn app_lock_enabled_and_manual_lock_now_show_lock_page_without_auto_unlock(
    cx: &mut TestAppContext,
) {
    let _locale = locale_read();
    // Part A: App Lock enabled on startup must show Page::Lock and never auto-unlock.
    {
        let path = socket_path("pair-applock-enabled");
        let scope = scope_for_socket(&path);
        let credentials = CredentialStore::in_memory();
        credentials
            .store(&scope, "acct-main", &SecretInput::new("839274".to_owned()))
            .expect("seed credential");
        let frames = base_frames();
        let fake = FakeBus::start(&path, move |method, _account, _body| match method {
            "node.list" => Reply::Ok(confirmed_default_node()),
            "account.list" => Reply::Ok(json!({
                "accounts": [{"id": "acct-main", "display_name": "Main", "locked": true}],
                "account_details": [{
                    "id": "acct-main",
                    "label": "Main",
                    "state": "locked",
                }],
            })),
            "account.app_lock.state" => Reply::Ok(json!({
                "enabled": true,
                "timeout_ms": 300_000,
                "state": "locked",
                "reason": "timeout",
                "engaged": true,
                "remaining_ms": 0,
                "presence_available": false,
                "generation": 2,
            })),
            _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
        });
        fake.enable_stream();

        let ((_handle, shell), _state) = open_live(cx, &path, credentials);
        wait(cx, "Page::Lock when App Lock is enabled", |cx| page(cx, &shell) == Page::Lock);
        settle(cx);

        assert_eq!(page(cx, &shell), Page::Lock);
        assert_eq!(
            seen_count(&fake, "account.unlock"),
            0,
            "App Lock enabled must never auto-unlock"
        );
        fake.shutdown();
    }

    // Part B: Settings -> Account enabling App Lock with stored Keychain code prompts
    // for a custom 6-digit code, rotates from stored code, deletes Keychain entry,
    // enables App Lock, and clicking "Lock now" stays on Page::Lock without auto-unlocking.
    {
        let path = socket_path("pair-applock-settings-and-lock-now");
        let scope = scope_for_socket(&path);
        let credentials = CredentialStore::in_memory();
        credentials
            .store(&scope, "acct-main", &SecretInput::new("839274".to_owned()))
            .expect("seed credential");
        let frames = base_frames();
        let app_lock_enabled = Arc::new(AtomicBool::new(false));
        let locked_now = Arc::new(AtomicBool::new(false));
        let rotated_payload = Arc::new(Mutex::new(None::<(String, String)>));

        let enabled_h = app_lock_enabled.clone();
        let locked_h = locked_now.clone();
        let rotated_h = rotated_payload.clone();

        let fake = FakeBus::start(&path, move |method, _account, body| match method {
            "node.list" => Reply::Ok(confirmed_default_node()),
            "account.list" => {
                let locked = locked_h.load(Ordering::SeqCst);
                Reply::Ok(json!({
                    "accounts": [{"id": "acct-main", "display_name": "Main", "locked": locked}],
                    "account_details": [{
                        "id": "acct-main",
                        "label": "Main",
                        "state": if locked { "locked" } else { "unlocked" },
                        "networking": if locked { "offline" } else { "live" },
                    }],
                }))
            }
            "account.app_lock.state" => {
                let enabled = enabled_h.load(Ordering::SeqCst);
                let locked = locked_h.load(Ordering::SeqCst);
                Reply::Ok(json!({
                    "enabled": enabled,
                    "timeout_ms": if enabled { 300_000 } else { 0 },
                    "state": if locked { "locked" } else { "unlocked" },
                    "engaged": locked,
                    "reason": if locked { "manual" } else { "authenticated" },
                    "remaining_ms": 0,
                    "presence_available": false,
                    "generation": 1,
                }))
            }
            "account.passphrase.rotate" => {
                *rotated_h.lock().expect("rot") = Some((
                    body["old_passphrase"].as_str().unwrap_or_default().to_owned(),
                    body["new_passphrase"].as_str().unwrap_or_default().to_owned(),
                ));
                Reply::Ok(json!({ "rotated": true }))
            }
            "account.app_lock.configure" => {
                let on = body["enabled"].as_bool().unwrap_or(false);
                enabled_h.store(on, Ordering::SeqCst);
                Reply::Ok(json!({
                    "enabled": on,
                    "timeout_ms": body["timeout_ms"].as_u64().unwrap_or(300_000),
                    "state": "unlocked",
                    "engaged": false,
                    "remaining_ms": 0,
                    "presence_available": false,
                    "generation": 2,
                }))
            }
            "account.app_lock.lock" => {
                locked_h.store(true, Ordering::SeqCst);
                Reply::Ok(json!({
                    "enabled": true,
                    "timeout_ms": 300_000,
                    "state": "locked",
                    "engaged": true,
                    "reason": "manual",
                    "remaining_ms": 0,
                    "presence_available": false,
                    "generation": 3,
                }))
            }
            _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
        });
        fake.enable_stream();

        let ((handle, shell), _state) = open_live(cx, &path, credentials.clone());
        wait_for_workspace(cx, &shell);
        wait_daemon_connected(cx, &shell);
        settle(cx);

        open_settings(cx, handle, &shell, SettingsSection::Account);
        wait(cx, "app lock switch visible", |cx| exists(cx, handle, "app-lock-switch"));

        // Toggling App Lock ON while a stored Keychain code exists opens the inline setup card.
        click(cx, handle, "app-lock-switch");
        wait(cx, "inline app lock setup card opens", |cx| {
            exists(cx, handle, "account-app-lock-setup")
        });
        type_into(cx, handle, "app-lock-setup-next", "492718");
        type_into(cx, handle, "app-lock-setup-repeat", "492718");
        click(cx, handle, "app-lock-setup-confirm");

        wait(cx, "rotate + configure app lock enabled", |cx| {
            let enabled = cx.update(|cx| {
                shell
                    .read(cx)
                    .store()
                    .read(cx)
                    .entry_store()
                    .app_lock(&AccountId::new("acct-main"))
                    .is_some_and(|l| l.enabled)
            });
            enabled && credentials.load(&scope, "acct-main").expect("load").is_none()
        });

        assert_eq!(
            rotated_payload.lock().expect("rot").as_ref(),
            Some(&("839274".to_owned(), "492718".to_owned())),
            "enabling App Lock rotates from stored Keychain code to chosen code"
        );
        assert!(
            credentials.load(&scope, "acct-main").expect("load").is_none(),
            "enabling App Lock deletes stored Keychain code"
        );

        // Clicking "Lock now" engages Page::Lock and never triggers auto-unlock.
        click(cx, handle, "app-lock-now");
        wait(cx, "Page::Lock after Lock now", |cx| page(cx, &shell) == Page::Lock);
        settle(cx);
        assert_eq!(page(cx, &shell), Page::Lock);
        assert_eq!(seen_count(&fake, "account.unlock"), 0);

        fake.shutdown();
    }
}

#[gpui_kit::test]
fn auto_unlock_wrong_code_falls_back_to_lock_page_once_and_clears_stale_credential(
    cx: &mut TestAppContext,
) {
    let _locale = locale_read();
    let path = socket_path("pair-autounlock-wrong");
    let scope = scope_for_socket(&path);
    let credentials = CredentialStore::in_memory();
    credentials
        .store(&scope, "acct-main", &SecretInput::new("839274".to_owned()))
        .expect("seed stale credential");

    let frames = base_frames();
    let fake = FakeBus::start(&path, move |method, _account, _body| match method {
        "node.list" => Reply::Ok(confirmed_default_node()),
        "account.list" => Reply::Ok(json!({
            "accounts": [{"id": "acct-main", "display_name": "Main", "locked": true}],
            "account_details": [{
                "id": "acct-main",
                "label": "Main",
                "state": "locked",
            }],
        })),
        "account.app_lock.state" => Reply::Ok(json!({
            "enabled": false,
            "timeout_ms": 0,
            "state": "unlocked",
            "reason": "authenticated",
            "remaining_ms": 0,
            "presence_available": false,
            "generation": 1,
        })),
        "account.unlock" => Reply::ErrorWithBody(
            json!({
                "code": "wrong_passphrase",
                "reason_code": "wrong_passphrase",
                "message": "wrong account code",
                "retry_after_ms": null,
            }),
            json!({
                "attempts_remaining": 4,
                "attempts_before_exhausted": 9,
            }),
        ),
        _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
    });
    fake.enable_stream();

    let ((_handle, shell), _state) = open_live(cx, &path, credentials.clone());
    wait(cx, "fallback to Page::Lock after wrong code", |cx| page(cx, &shell) == Page::Lock);

    // Advance generously to guarantee zero retry loop.
    for _ in 0..15 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        advance(cx, 250);
    }

    assert_eq!(page(cx, &shell), Page::Lock);
    assert_eq!(seen_count(&fake, "account.unlock"), 1, "auto-unlock failure must never loop");
    assert!(
        credentials.load(&scope, "acct-main").expect("load").is_none(),
        "stale credential must be deleted on Wrong refusal"
    );

    fake.shutdown();
}

#[gpui_kit::test]
fn removing_local_account_deletes_stored_keychain_credential(cx: &mut TestAppContext) {
    let _locale = locale_read();
    let path = socket_path("pair-remove-deletes-cred");
    let scope = scope_for_socket(&path);
    let credentials = CredentialStore::in_memory();
    credentials
        .store(&scope, "acct-main", &SecretInput::new("839274".to_owned()))
        .expect("seed credential");

    let frames = base_frames();
    let removed = Arc::new(AtomicBool::new(false));
    let removed_h = removed.clone();

    let fake = FakeBus::start(&path, move |method, _account, _body| match method {
        "node.list" => Reply::Ok(confirmed_default_node()),
        "account.list" => {
            if removed_h.load(Ordering::SeqCst) {
                Reply::Ok(json!({ "accounts": [], "account_details": [] }))
            } else {
                Reply::Ok(json!({
                    "accounts": [{"id": "acct-main", "display_name": "Main", "locked": true}],
                    "account_details": [{
                        "id": "acct-main",
                        "label": "Main",
                        "state": "locked",
                    }],
                }))
            }
        }
        "account.app_lock.state" => Reply::Ok(json!({
            "enabled": true,
            "timeout_ms": 300_000,
            "state": "locked",
            "engaged": true,
            "reason": "exhausted",
            "code_attempts_exhausted": true,
            "code_attempts_before_exhausted": 0,
            "remaining_ms": 0,
            "presence_available": false,
            "generation": 2,
        })),
        "account.remove_local" => {
            removed_h.store(true, Ordering::SeqCst);
            Reply::Ok(json!({ "removed": true }))
        }
        _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
    });
    fake.enable_stream();

    let ((_handle, shell), _state) = open_live(cx, &path, credentials.clone());
    wait_daemon_connected(cx, &shell);
    wait(cx, "app-locked exhausted account ready on Page::Lock", |cx| {
        cx.update(|cx| {
            let shell = shell.read(cx);
            let entry = shell.store().read(cx).entry_store();
            shell.page() == Page::Lock
                && entry
                    .app_lock(&AccountId::new("acct-main"))
                    .is_some_and(|lock| lock.code_attempts_exhausted)
        })
    });

    assert!(credentials.load(&scope, "acct-main").expect("load").is_some());

    let store = store_handle(cx, &shell);
    cx.update(|cx| {
        store.update(cx, |handle, cx| {
            let _ = handle.dispatch(
                Intent::human(IntentKind::RemoveLocalAccount {
                    account: AccountId::new("acct-main"),
                }),
                cx,
            );
        });
    });

    wait(cx, "stored credential deleted on local removal", |cx| {
        advance(cx, 50);
        credentials.load(&scope, "acct-main").expect("load").is_none()
            && seen_count(&fake, methods::ACCOUNT_REMOVE_LOCAL) == 1
    });

    fake.shutdown();
}

#[gpui_kit::test]
fn manual_unlock_with_app_lock_off_saves_credential_for_future_auto_unlock(
    cx: &mut TestAppContext,
) {
    let _locale = locale_read();
    let path = socket_path("pair-legacy-unlock-saves");
    let scope = scope_for_socket(&path);
    let credentials = CredentialStore::in_memory();
    let frames = base_frames();
    let unlocked = Arc::new(AtomicBool::new(false));
    let unlocked_h = unlocked.clone();

    let fake = FakeBus::start(&path, move |method, _account, _body| match method {
        "node.list" => Reply::Ok(confirmed_default_node()),
        "account.list" => {
            let is_open = unlocked_h.load(Ordering::SeqCst);
            Reply::Ok(json!({
                "accounts": [{"id": "acct-legacy", "display_name": "Legacy", "locked": !is_open}],
                "account_details": [{
                    "id": "acct-legacy",
                    "label": "Legacy",
                    "state": if is_open { "unlocked" } else { "locked" },
                    "networking": if is_open { "live" } else { "offline" },
                }],
            }))
        }
        "account.app_lock.state" => Reply::Ok(json!({
            "enabled": false,
            "timeout_ms": 0,
            "state": "unlocked",
            "reason": "authenticated",
            "remaining_ms": 0,
            "presence_available": false,
            "generation": 1,
        })),
        "account.unlock" => {
            unlocked_h.store(true, Ordering::SeqCst);
            Reply::Ok(json!({ "account_id": "acct-legacy", "unlocked": true }))
        }
        _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
    });
    fake.enable_stream();

    let ((handle, shell), _state) = open_live(cx, &path, credentials.clone());
    wait(cx, "legacy locked account shows Page::Lock with app lock state loaded", |cx| {
        cx.update(|cx| {
            let shell = shell.read(cx);
            let entry = shell.store().read(cx).entry_store();
            shell.page() == Page::Lock
                && entry.app_lock(&AccountId::new("acct-legacy")).is_some_and(|l| !l.enabled)
        })
    });
    assert!(credentials.load(&scope, "acct-legacy").expect("load").is_none());

    type_into(cx, handle, "passphrase", "719402");
    in_window(cx, handle, |window, cx| {
        use gpui_kit::test::TestWindowExt as _;
        window.press("enter", cx);
    });

    wait(cx, "workspace opens and credential is saved", |cx| {
        advance(cx, 50);
        page(cx, &shell) == Page::Workspace
    });
    let saved = credentials
        .load(&scope, "acct-legacy")
        .expect("load saved")
        .expect("manual unlock with App Lock off saves verified code");
    assert_eq!(saved.expose(), "719402");

    fake.shutdown();
}

#[gpui_kit::test]
fn manual_lock_with_wrong_code_attempt_never_triggers_auto_unlock(cx: &mut TestAppContext) {
    let _locale = locale_read();
    let path = socket_path("pair-manual-lock-wrong-code");
    let scope = scope_for_socket(&path);
    let credentials = CredentialStore::in_memory();
    credentials
        .store(&scope, "acct-main", &SecretInput::new("839274".to_owned()))
        .expect("seed credential");

    let frames = base_frames();
    let locked = Arc::new(AtomicBool::new(false));
    let locked_h = locked.clone();

    let fake = FakeBus::start(&path, move |method, _account, body| match method {
        "node.list" => Reply::Ok(confirmed_default_node()),
        "account.list" => {
            let is_locked = locked_h.load(Ordering::SeqCst);
            Reply::Ok(json!({
                "accounts": [{"id": "acct-main", "display_name": "Main", "locked": is_locked}],
                "account_details": [{
                    "id": "acct-main",
                    "label": "Main",
                    "state": if is_locked { "locked" } else { "unlocked" },
                    "networking": if is_locked { "offline" } else { "live" },
                }],
            }))
        }
        "account.app_lock.state" => Reply::Ok(json!({
            "enabled": false,
            "timeout_ms": 0,
            "state": "unlocked",
            "reason": "authenticated",
            "remaining_ms": 0,
            "presence_available": false,
            "generation": 1,
        })),
        "account.lock" => {
            locked_h.store(true, Ordering::SeqCst);
            Reply::Ok(json!({ "local_account_id": "acct-main", "locked": true }))
        }
        "account.unlock" => {
            if body["passphrase"].as_str() == Some("839274") {
                locked_h.store(false, Ordering::SeqCst);
                Reply::Ok(json!({ "account_id": "acct-main", "unlocked": true }))
            } else {
                Reply::Error("unauthorized", "wrong passphrase".to_owned())
            }
        }
        _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
    });
    fake.enable_stream();

    let ((handle, shell), _state) = open_live(cx, &path, credentials);
    wait_for_workspace(cx, &shell);
    wait_daemon_connected(cx, &shell);

    // Explicitly lock the account even though a Keychain credential exists.
    lock_active_account(cx, handle, &shell);
    wait(cx, "Page::Lock after manual lock", |cx| page(cx, &shell) == Page::Lock);
    settle(cx);
    assert_eq!(seen_count(&fake, "account.unlock"), 0);

    // Typing a wrong code must NOT clear `manual_locked` or allow background auto-unlock!
    type_into(cx, handle, "passphrase", "192837");
    in_window(cx, handle, |window, cx| {
        use gpui_kit::test::TestWindowExt as _;
        window.press("enter", cx);
    });
    wait(cx, "one failed manual unlock recorded", |_| seen_count(&fake, "account.unlock") == 1);
    settle(cx);

    assert_eq!(page(cx, &shell), Page::Lock, "account must remain locked after wrong code");
    assert_eq!(
        seen_count(&fake, "account.unlock"),
        1,
        "failed manual unlock must never trigger background auto-unlock"
    );

    fake.shutdown();
}

fn resume_required_reply() -> Reply {
    Reply::Refused {
        code: "ResumeRequired",
        message: "pairing ResumeRequired".to_owned(),
        reason_code: "ResumeRequired",
        details: Some(json!({ "pairing": "ResumeRequired" })),
    }
}

fn rendezvous_ready_reply(rid: &str) -> Reply {
    Reply::Ok(json!({
        "schema": "ramflux.pairing.LocalResult.v2",
        "version": 2,
        "outcome": {
            "tag": "rendezvous",
            "value": {
                "schema": "ramflux.pairing.RendezvousReady.v2",
                "version": 2,
                "rendezvous_id": rid,
                "qr_payload": "ramflux-pair-qr-v2:eyJ2IjoyLCJyaWQiOiJyaWQtcmV0cnktb2sifQ",
                "node_origin": "https://node.ramflux.org:8443",
                "expires_at": 4_102_444_800_u64,
            }
        }
    }))
}

fn rendezvous_waiting_status_reply(rid: &str) -> Reply {
    Reply::Ok(json!({
        "schema": "ramflux.pairing.LocalResult.v2",
        "version": 2,
        "outcome": {
            "tag": "rendezvous_status",
            "value": {
                "schema": "ramflux.pairing.RendezvousStatus.v2",
                "version": 2,
                "rendezvous_id": rid,
                "state": "waiting",
                "expires_at": 4_102_444_800_u64,
            }
        }
    }))
}

#[gpui_kit::test]
fn join_qr_resume_required_auto_retries_once_and_shows_qr_without_error_flash(
    cx: &mut TestAppContext,
) {
    let _locale = locale_read();
    let path = socket_path("pair-qr-retry-once-ok");
    let frames = base_frames();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_h = attempts.clone();

    let fake = FakeBus::start(&path, move |method, _account, _body| match method {
        "node.list" => Reply::Ok(confirmed_default_node()),
        "account.list" => Reply::Ok(json!({ "accounts": [], "account_details": [] })),
        "device.pair.join_qr" => {
            if attempts_h.fetch_add(1, Ordering::SeqCst) == 0 {
                resume_required_reply()
            } else {
                rendezvous_ready_reply("rid-retry-ok")
            }
        }
        "device.pair.join_qr.status" => rendezvous_waiting_status_reply("rid-retry-ok"),
        _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
    });
    fake.enable_stream();

    let ((handle, shell), _state) = open_live(cx, &path, CredentialStore::in_memory());
    wait_daemon_connected(cx, &shell);
    wait(cx, "entry link button", |cx| exists(cx, handle, "account-link-device"));

    click(cx, handle, "account-link-device");

    let mut ever_saw_qr_error = false;
    let limit = std::time::Instant::now() + WAIT_LIMIT;
    while !exists(cx, handle, "pairing-join-qr-waiting") {
        assert!(
            std::time::Instant::now() < limit,
            "timed out waiting for QR waiting after automatic retry"
        );
        if exists(cx, handle, "pairing-join-qr-error") {
            ever_saw_qr_error = true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        advance(cx, 50);
    }

    assert!(
        !ever_saw_qr_error,
        "transient ResumeRequired recovery must hold QrLoading and never flash QrError"
    );
    assert!(exists(cx, handle, "pairing-join-qr-code"));
    let join_calls: Vec<_> =
        fake.seen().into_iter().filter(|s| s.method == "device.pair.join_qr").collect();
    assert_eq!(join_calls.len(), 2, "must perform initial open plus exactly 1 automatic retry");
    assert_eq!(
        join_calls[0].account, join_calls[1].account,
        "automatic retry must reuse the same joiner account_id so Core cancels any late slot"
    );

    fake.shutdown();
}

#[gpui_kit::test]
fn join_qr_two_consecutive_resume_required_failures_show_friendly_network_error_without_loop(
    cx: &mut TestAppContext,
) {
    let locale_guard = locale_read();

    let path = socket_path("pair-qr-retry-twice-fails");
    let frames = base_frames();

    let fake = FakeBus::start(&path, move |method, _account, _body| match method {
        "node.list" => Reply::Ok(confirmed_default_node()),
        "account.list" => Reply::Ok(json!({ "accounts": [], "account_details": [] })),
        "device.pair.join_qr" => resume_required_reply(),
        _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
    });
    fake.enable_stream();

    let ((handle, shell), _state) = open_live(cx, &path, CredentialStore::in_memory());
    wait_daemon_connected(cx, &shell);
    wait(cx, "entry link button", |cx| exists(cx, handle, "account-link-device"));

    click(cx, handle, "account-link-device");
    wait(cx, "QR error after 2 ResumeRequired failures", |cx| {
        exists(cx, handle, "pairing-join-qr-error")
    });

    // Advance generously to confirm there is no infinite retry loop.
    for _ in 0..12 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        advance(cx, 250);
    }

    assert_eq!(
        seen_count(&fake, "device.pair.join_qr"),
        2,
        "two consecutive ResumeRequired failures must stop after 1 automatic retry"
    );
    assert!(exists(cx, handle, "pairing-join-qr-refresh"));
    let expected = i18n::tr("backend.failure.network");
    assert!(
        has_label(cx, handle, &expected),
        "QrError must display localized network failure copy, not generic/raw error"
    );
    assert!(!has_label(cx, handle, "ResumeRequired"));

    drop(locale_guard);
    let _locale_mut = locale_write();
    for locale in BETA_LOCALES {
        i18n::set_locale(locale);
        let localized = i18n::tr("backend.failure.network");
        assert!(!localized.is_empty(), "backend.failure.network missing for {locale}");
        assert_ne!(localized.as_ref(), "backend.failure.network");
    }

    fake.shutdown();
}

#[gpui_kit::test]
fn join_qr_non_retryable_errors_fail_immediately_without_retrying(cx: &mut TestAppContext) {
    let _locale = locale_read();

    for (tag, reply, expected_key) in [
        (
            "pair-qr-no-retry-mismatch",
            Reply::Error("LocalBus", "pairing NodeMismatch".to_owned()),
            "pairing.error.node_mismatch",
        ),
        (
            "pair-qr-no-retry-disabled",
            Reply::Error("PairingDisabled", "pairing disabled".to_owned()),
            "pairing.error.generic",
        ),
    ] {
        let path = socket_path(tag);
        let frames = base_frames();
        let fake = FakeBus::start(&path, move |method, _account, _body| match method {
            "node.list" => Reply::Ok(confirmed_default_node()),
            "account.list" => Reply::Ok(json!({ "accounts": [], "account_details": [] })),
            "device.pair.join_qr" => reply.clone(),
            _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
        });
        fake.enable_stream();

        let ((handle, shell), _state) = open_live(cx, &path, CredentialStore::in_memory());
        wait_daemon_connected(cx, &shell);
        wait(cx, "entry link button", |cx| exists(cx, handle, "account-link-device"));

        click(cx, handle, "account-link-device");
        wait(cx, "immediate QrError for permanent refusal", |cx| {
            exists(cx, handle, "pairing-join-qr-error")
        });

        // Advance well past the 500 ms backoff to guarantee zero retry.
        for _ in 0..10 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            advance(cx, 250);
        }

        assert_eq!(
            seen_count(&fake, "device.pair.join_qr"),
            1,
            "permanent error ({tag}) must fail immediately without retrying"
        );
        let expected = i18n::tr(expected_key);
        assert!(has_label(cx, handle, &expected), "expected copy for {tag}");

        fake.shutdown();
    }
}

#[gpui_kit::test]
fn join_qr_cancel_and_mode_switch_during_retry_backoff_never_triggers_second_open(
    cx: &mut TestAppContext,
) {
    let _locale = locale_read();
    // Part A: Clicking Back during the 500 ms retry backoff cancels cleanly without
    // sending a second `device.pair.join_qr` or overwriting UI state.
    {
        let path = socket_path("pair-qr-cancel-during-backoff");
        let frames = base_frames();
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_h = attempts.clone();

        let fake = FakeBus::start(&path, move |method, _account, _body| match method {
            "node.list" => Reply::Ok(confirmed_default_node()),
            "account.list" => Reply::Ok(json!({ "accounts": [], "account_details": [] })),
            "device.pair.join_qr" => {
                if attempts_h.fetch_add(1, Ordering::SeqCst) == 0 {
                    resume_required_reply()
                } else {
                    rendezvous_ready_reply("rid-should-never-open")
                }
            }
            _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
        });
        fake.enable_stream();

        let ((handle, shell), _state) = open_live(cx, &path, CredentialStore::in_memory());
        wait_daemon_connected(cx, &shell);
        wait(cx, "entry link button", |cx| exists(cx, handle, "account-link-device"));

        click(cx, handle, "account-link-device");

        // Wait for the first attempt to reach the daemon, then advance past the 40 ms
        // call poll so the task enters its 500 ms backoff without firing it yet.
        let limit = std::time::Instant::now() + WAIT_LIMIT;
        while seen_count(&fake, "device.pair.join_qr") < 1 {
            assert!(std::time::Instant::now() < limit, "timed out waiting for first join_qr");
            std::thread::sleep(std::time::Duration::from_millis(10));
            advance(cx, 10);
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
        advance(cx, 80);

        assert!(exists(cx, handle, "pairing-join-qr-loading"));
        assert_eq!(seen_count(&fake, "device.pair.join_qr"), 1);

        // Navigate away while sitting inside the 500 ms backoff window.
        click(cx, handle, "pairing-join-back");
        wait(cx, "returned to entry path selection", |cx| {
            exists(cx, handle, "account-link-device")
        });

        // Advance well past the 500 ms backoff window and verify no stale retry fired.
        for _ in 0..10 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            advance(cx, 250);
        }

        assert_eq!(
            seen_count(&fake, "device.pair.join_qr"),
            1,
            "cancelling during retry backoff must never issue a second device.pair.join_qr"
        );
        assert!(exists(cx, handle, "account-link-device"));
        assert!(!exists(cx, handle, "pairing-join-qr-waiting"));
        assert!(!exists(cx, handle, "pairing-join-qr-error"));

        fake.shutdown();
    }

    // Part B: Switching to manual link-code entry during the 500 ms backoff cancels cleanly.
    {
        let path = socket_path("pair-qr-manual-switch-during-backoff");
        let frames = base_frames();
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_h = attempts.clone();

        let fake = FakeBus::start(&path, move |method, _account, _body| match method {
            "node.list" => Reply::Ok(confirmed_default_node()),
            "account.list" => Reply::Ok(json!({ "accounts": [], "account_details": [] })),
            "device.pair.join_qr" => {
                if attempts_h.fetch_add(1, Ordering::SeqCst) == 0 {
                    resume_required_reply()
                } else {
                    rendezvous_ready_reply("rid-should-never-open-2")
                }
            }
            _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
        });
        fake.enable_stream();

        let ((handle, shell), _state) = open_live(cx, &path, CredentialStore::in_memory());
        wait_daemon_connected(cx, &shell);
        wait(cx, "entry link button", |cx| exists(cx, handle, "account-link-device"));

        click(cx, handle, "account-link-device");

        let limit = std::time::Instant::now() + WAIT_LIMIT;
        while seen_count(&fake, "device.pair.join_qr") < 1 {
            assert!(std::time::Instant::now() < limit, "timed out waiting for first join_qr");
            std::thread::sleep(std::time::Duration::from_millis(10));
            advance(cx, 10);
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
        advance(cx, 80);

        assert!(exists(cx, handle, "pairing-join-qr-loading"));
        assert_eq!(seen_count(&fake, "device.pair.join_qr"), 1);

        click(cx, handle, "pairing-join-switch-manual");
        wait(cx, "manual invitation step open", |cx| {
            exists(cx, handle, "pairing-join-step-invitation")
        });

        for _ in 0..10 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            advance(cx, 250);
        }

        assert_eq!(
            seen_count(&fake, "device.pair.join_qr"),
            1,
            "switching to manual mode during retry backoff must never issue a second join_qr"
        );
        assert!(exists(cx, handle, "pairing-join-step-invitation"));
        assert!(!exists(cx, handle, "pairing-join-qr-waiting"));
        assert!(!exists(cx, handle, "pairing-join-qr-error"));

        fake.shutdown();
    }
}
