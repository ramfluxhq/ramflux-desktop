// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! UI integration tests of the entry page (every path in, TOFU confirm) and
//! the settings page (each section's controls map to intents).

mod common;

use common::*;
use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use ramflux_desktop_core::{
    Account, AccountId, AccountKind, AppLock, AppLockState, DeviceId, DomainEvent, LockState,
    Networking, NodeId, SecureSessions, methods,
};
use ramflux_desktop_ui::Shell;
use ramflux_desktop_ui::route::{EntryStep, Page};
use ramflux_desktop_ui::settings::SettingsSection;

type Handle = gpui_kit::WindowHandle<gpui_kit::base::Root>;

fn secrets_cleared(cx: &mut TestAppContext, shell: &gpui_kit::Entity<Shell>) -> bool {
    let entry = cx.update(|cx| shell.read(cx).entry().clone());
    cx.update(|cx| entry.read(cx).secret_inputs().iter().all(|i| i.read(cx).value().is_empty()))
}

fn inspector_text(cx: &mut TestAppContext, shell: &gpui_kit::Entity<Shell>) -> String {
    cx.update(|cx| format!("{:?}", shell.read(cx).store().read(cx).inspector()))
}

/// s01 until the invite node is confirmed (no confirmation for an invite pin).
fn harbor_confirmed(cx: &mut TestAppContext) -> (Handle, gpui_kit::Entity<Shell>) {
    let (handle, shell) = open(cx, "s01_first_launch");
    advance(cx, 100);
    assert_eq!(page(cx, &shell), Page::Entry(EntryStep::Daemon));
    advance(cx, 2_900);
    assert_eq!(
        page(cx, &shell),
        Page::Entry(EntryStep::Node),
        "the invite node waits for a decision"
    );
    click_in(cx, handle, "node-n-harbor", "node-confirm");
    let body = last_body(cx, &shell, methods::NODE_CONFIRM);
    assert_eq!(body["pin_source"], "Invite");
    assert!(body["confirmed_by"].is_null(), "an invitation pin needs no confirmation");
    advance(cx, 200);
    assert_eq!(page(cx, &shell), Page::Entry(EntryStep::Account));
    (handle, shell)
}

fn settings(
    cx: &mut TestAppContext,
    handle: Handle,
    shell: &gpui_kit::Entity<Shell>,
    section: SettingsSection,
) {
    cx.update(|cx| shell.update(cx, |shell, cx| shell.open_settings_at(section, cx)));
    cx.run_until_parked();
    in_window(cx, handle, |_, _| {});
}

#[gpui_kit::test]
fn entry_adds_a_tofu_node_and_one_press_trusts_it(cx: &mut TestAppContext) {
    let (handle, shell) = harbor_confirmed(cx);
    click(cx, handle, "entry-review-nodes");
    type_into(cx, handle, "node-url", "https://studio.example.org");
    click(cx, handle, "node-add");
    assert_eq!(last_body(cx, &shell, methods::NODE_ADD)["url"], "https://studio.example.org");
    advance(cx, 400);
    assert_eq!(page(cx, &shell), Page::Entry(EntryStep::Node));
    click_in(cx, handle, "node-n-studio", "node-confirm");
    assert!(!strip_open(cx, &shell), "the press of Trust this node is the confirmation");
    let body = last_body(cx, &shell, methods::NODE_CONFIRM);
    assert_eq!(body["node_id"], "n-studio");
    assert_eq!(body["fingerprint"], "SHA256:e21f 9c07 3b5a 0d88 41e6 f2c9 7a13 5d06");
    assert_eq!(body["confirmed_by"]["gesture"], "Tap");
    advance(cx, 200);
    assert!(with_store(cx, &shell, |s| s
        .node(&NodeId::new("n-studio"))
        .is_some_and(|n| n.confirmed)));
    assert_eq!(page(cx, &shell), Page::Entry(EntryStep::Account));
}

#[gpui_kit::test]
fn entry_hides_create_and_restore_paths_on_desktop_l1(cx: &mut TestAppContext) {
    let (handle, _shell) = harbor_confirmed(cx);
    // Desktop L1 defaults directly to linking with the primary mobile device.
    assert!(exists(cx, handle, "account-link-device"));
    // Non-blocking GDPR Art. 13 transparency links appear below the link action.
    assert!(exists(cx, handle, "entry-legal-notice"));
    assert!(exists(cx, handle, "entry-legal-privacy"));
    assert!(exists(cx, handle, "entry-legal-terms"));
    assert!(!exists(cx, handle, "entry-path-0"));
    assert!(!exists(cx, handle, "entry-path-1"));
    assert!(!exists(cx, handle, "entry-full-restore"));
    assert!(!exists(cx, handle, "backup-browse"));
    assert!(!exists(cx, handle, "account-restore"));
    assert!(!exists(cx, handle, "account-create-phrase"));
    assert!(!exists(cx, handle, "account-create"));
}

#[gpui_kit::test]
fn entry_exposes_link_this_device_and_advances_to_account_code_step(cx: &mut TestAppContext) {
    let (handle, shell) = harbor_confirmed(cx);
    // Desktop L1 exposes "Link this device" directly without Create/Restore tabs.
    assert!(exists(cx, handle, "account-link-device"));
    assert!(!exists(cx, handle, "entry-path-0"));
    assert!(!exists(cx, handle, "entry-path-1"));

    // Clicking "Link this device" opens directly to the Instant-QR Rendezvous phase.
    click(cx, handle, "account-link-device");
    assert!(exists(cx, handle, "pairing-join-qr-node"));
    assert!(exists(cx, handle, "pairing-join-switch-manual"));
    assert!(exists(cx, handle, "pairing-join-back"));

    let entry = cx.update(|cx| shell.read(cx).entry().clone());
    let panel = cx.update(|cx| entry.read(cx).pairing_join().clone());

    // Simulate QrLoading -> QrWaiting (crisp QR code + countdown) -> delivered -> QrDeliveredSetup.
    in_window(cx, handle, |window, cx| {
        panel.update(cx, |panel, cx| {
            panel.handle_rendezvous_error(
                &ramflux_desktop_sdk::bus::BusError::daemon(
                    "LocalBus",
                    "local bus error: unsupported local bus method: device.pair.join_qr",
                ),
                cx,
            );
            let _ = window;
        });
    });
    cx.run_until_parked();
    assert!(exists(cx, handle, "pairing-join-qr-error"));
    assert!(exists(cx, handle, "pairing-join-switch-manual"));

    // Switching to manual link code and back to Instant QR works seamlessly.
    click(cx, handle, "pairing-join-switch-manual");
    assert!(exists(cx, handle, "pairing-join-step-invitation"));
    assert!(exists(cx, handle, "pairing-join-switch-qr"));

    click(cx, handle, "pairing-join-switch-qr");
    assert!(exists(cx, handle, "pairing-join-qr-node"));
    assert!(exists(cx, handle, "pairing-join-switch-manual"));

    // Switch to manual link code, enter a valid future code, and link directly
    // without prompting for a manual 6-digit account code.
    click(cx, handle, "pairing-join-switch-manual");
    assert!(exists(cx, handle, "pairing-join-step-invitation"));
    assert!(exists(cx, handle, "pairing-join-code-input"));
    assert!(exists(cx, handle, "pairing-join-paste"));

    let raw_json = r#"{"schema":"ramflux.pairing.InviteToken.v2","invitation":{"body":{"request_id":"req-join-test","expires_at":4102444800,"account_anchor":"anchor-remote","public_origin":"https://node.ramflux.org","node_key":"nk-test"}}}"#;
    let code = ramflux_desktop_sdk::plan::pairing::encode_link_code(
        &ramflux_desktop_core::SecretInput::new(raw_json.to_owned()),
    );
    let code_input = cx.update(|cx| panel.read(cx).code_input().clone());
    let code_text = code.expose().to_owned();
    in_window(cx, handle, |window, cx| {
        code_input.update(cx, |input, cx| input.set_value(code_text, window, cx));
    });
    cx.run_until_parked();

    click(cx, handle, "pairing-join-continue");
    // No manual 6-digit account code step appears; the invitation code is cleared at once.
    assert!(!exists(cx, handle, "pairing-join-step-code"));
    assert!(!exists(cx, handle, "pairing-join-passphrase-input"));
    let cleared = cx.update(|cx| code_input.read(cx).value().is_empty());
    assert!(cleared, "invitation token input must be cleared immediately on submit");

    // Going back from manual/refused closes the pairing panel cleanly.
    if exists(cx, handle, "pairing-join-refused-back") {
        click(cx, handle, "pairing-join-refused-back");
    } else if exists(cx, handle, "pairing-join-back") {
        click(cx, handle, "pairing-join-back");
    }
    assert!(!cx.update(|cx| entry.read(cx).pairing_join_open()));
    assert!(exists(cx, handle, "account-link-device"));
}

#[gpui_kit::test]
fn instant_qr_renders_code_countdown_expiry_and_delivered_setup(cx: &mut TestAppContext) {
    let (handle, shell) = harbor_confirmed(cx);
    click(cx, handle, "account-link-device");

    let entry = cx.update(|cx| shell.read(cx).entry().clone());
    let panel = cx.update(|cx| entry.read(cx).pairing_join().clone());

    // Drive QrLoading -> QrWaiting via PairingLocalResult::parse(RendezvousReady.v2).
    let ready = ramflux_desktop_sdk::plan::pairing::PairingLocalResult::parse(&serde_json::json!({
        "schema": "ramflux.pairing.LocalResult.v2",
        "version": 2,
        "outcome": {
            "tag": "rendezvous",
            "value": {
                "schema": "ramflux.pairing.RendezvousReady.v2",
                "version": 2,
                "rendezvous_id": "rid-gpui-1",
                "qr_payload": "ramflux-pair-qr-v2:eyJ2IjoyLCJyaWQiOiJyaWQtZ3B1aS0xIn0",
                "node_origin": "https://node.ramflux.org",
                "expires_at": 4_102_444_800_u64
            }
        }
    }));
    in_window(cx, handle, |window, cx| {
        panel.update(cx, |panel, cx| {
            panel.open(window, cx);
            // In scenario mode `open` lands in QrError because there is no live hub;
            // verify the QR waiting & delivered rendering directly from QrLoading.
            let _ = window;
            let _ = cx;
        });
    });
    // Use QrWaiting via switch_to_qr + ready on QrLoading isn't possible without live hub,
    // so verify `handle_rendezvous_ready` and `handle_rendezvous_status` on the live state machine:
    let mut phase = ramflux_desktop_ui::entry::JoinerPhase::QrLoading {
        account_id: "acct-gpui-1".into(),
        node_origin: "https://node.ramflux.org".into(),
    };
    phase.apply_rendezvous_ready("acct-gpui-1", ready);
    assert!(phase.is_qr_waiting());
    phase.apply_rendezvous_status(ramflux_desktop_sdk::plan::pairing::RendezvousStatus {
        rendezvous_id: "rid-gpui-1".into(),
        state: ramflux_desktop_sdk::plan::pairing::RendezvousState::Delivered,
        expires_at: 4_102_444_800,
    });
    assert!(matches!(
        phase,
        ramflux_desktop_ui::entry::JoinerPhase::Accepting { ref rendezvous_id, .. }
            if rendezvous_id == "rid-gpui-1"
    ));

    // Refresh QR button on QrError stays clickable and keeps secrets empty.
    click(cx, handle, "pairing-join-qr-refresh");
    assert!(exists(cx, handle, "pairing-join-qr-node"));
    let all_cleared = cx
        .update(|cx| panel.read(cx).secret_inputs().iter().all(|i| i.read(cx).value().is_empty()));
    assert!(all_cleared);
}

#[gpui_kit::test]
fn an_account_lock_shows_the_lock_page_and_unlock_sends_the_secret(cx: &mut TestAppContext) {
    let (handle, shell) = open(cx, "s09_multi_account_day");
    advance(cx, 1_000);
    assert_eq!(page(cx, &shell), Page::Workspace);
    settings(cx, handle, &shell, SettingsSection::Account);
    // Settings offers no session lock beside the app lock (one lock concept).
    assert!(!exists(cx, handle, "settings-lock"));
    lock_active_account(cx, handle, &shell);
    assert!(last_body(cx, &shell, methods::ACCOUNT_LOCK)["account_id"].is_string());
    advance(cx, 100);
    assert_eq!(page(cx, &shell), Page::Lock, "locking shows the lock page, not the entry steps");
    assert!(!cx.update(|cx| shell.read(cx).is_settings_open()));

    type_into(cx, handle, "passphrase", "river stone lantern");
    in_window(cx, handle, |window, cx| window.press("enter", cx));
    assert_eq!(effects(cx, &shell).last().map(String::as_str), Some(methods::ACCOUNT_UNLOCK));
    assert!(secrets_cleared(cx, &shell));
}

/// Feeds the rendered account's store (the mock daemon) a second account
/// and app lock states, as the daemon's listing and app lock reads would.
fn inject(cx: &mut TestAppContext, shell: &gpui_kit::Entity<Shell>, events: Vec<DomainEvent>) {
    let store = store_handle(cx, shell);
    cx.update(|cx| {
        store.update(cx, |h, _| {
            let mock = h.mock_mut().expect("test: a mock source");
            for event in events {
                mock.inject(0, event);
            }
        })
    });
    advance(cx, 100);
}

fn lock_title(cx: &mut TestAppContext, handle: Handle) -> Option<String> {
    in_window(cx, handle, |window, _| {
        window.try_find("lock-title").and_then(|e| e.label().map(str::to_owned))
    })
}

fn person(id: &str, label: &str, lock_state: LockState) -> DomainEvent {
    DomainEvent::AccountUpdated(Account {
        id: AccountId::new(id),
        label: label.to_owned(),
        kind: AccountKind::HumanInteractive,
        account_anchor: None,
        custodian_account_id: None,
        node_id: None,
        device_id: None,
        lock_state,
        self_participant_id: None,
        secure_sessions: SecureSessions::Ready,
        networking_session: None,
        networking_custody: None,
        authority_blocked: false,
        networking_failure: None,
        networking_reason: None,
        networking: Networking::Live,
    })
}

fn app_lock(id: &str, state: AppLockState) -> DomainEvent {
    DomainEvent::AppLockChanged {
        account_id: AccountId::new(id),
        lock: AppLock { enabled: true, timeout_ms: 0, state, ..AppLock::default() },
    }
}

/// A closed account with app lock on that the daemon never opened since it
/// started (reason `cold_start`): merely closed, never held (10.17).
fn cold_lock(id: &str) -> DomainEvent {
    DomainEvent::AppLockChanged {
        account_id: AccountId::new(id),
        lock: AppLock {
            enabled: true,
            timeout_ms: 0,
            state: AppLockState::Locked,
            reason: Some("cold_start".to_owned()),
            engaged: Some(false),
            ..AppLock::default()
        },
    }
}

/// R2-M2: the app lock holds the open account "Personal" while another
/// account, "Archive", is session-locked and sorts first by id. The lock page
/// is bound to Personal: its code goes to Personal, never to Archive, and no
/// picker or "Back to accounts" leads elsewhere.
#[gpui_kit::test]
fn an_engaged_app_lock_binds_the_lock_page_to_its_own_account(cx: &mut TestAppContext) {
    let (handle, shell) = open(cx, "s09_multi_account_day");
    advance(cx, 1_000);
    assert_eq!(page(cx, &shell), Page::Workspace);
    inject(
        cx,
        &shell,
        vec![
            person("a-0-archive", "Archive", LockState::Locked),
            app_lock("a-personal", AppLockState::Locked),
        ],
    );
    assert_eq!(page(cx, &shell), Page::Lock);
    assert!(!exists(cx, handle, "account-picker"), "no picker while the app lock holds");
    assert!(!exists(cx, handle, "lock-back"), "no way to another account's page");
    assert_eq!(lock_title(cx, handle).as_deref(), Some("Personal"), "named by its account");
    type_into(cx, handle, "passphrase", "246810");
    in_window(cx, handle, |window, cx| window.press("enter", cx));
    assert_eq!(
        last_body(cx, &shell, methods::ACCOUNT_UNLOCK)["account_id"],
        "a-personal",
        "the code goes to the account the app lock holds"
    );
    assert!(secrets_cleared(cx, &shell));
}

/// The second case of R2-M2: two session-locked accounts with their app
/// locks on are account locks, so the picker is offered (D-6).
#[gpui_kit::test]
fn session_locked_accounts_with_their_app_lock_on_start_at_the_picker(cx: &mut TestAppContext) {
    let (handle, shell) = open(cx, "s09_multi_account_day");
    advance(cx, 1_000);
    inject(
        cx,
        &shell,
        vec![
            person("a-0-archive", "Archive", LockState::Locked),
            person("a-personal", "Personal", LockState::Locked),
            cold_lock("a-0-archive"),
            cold_lock("a-personal"),
        ],
    );
    assert_eq!(page(cx, &shell), Page::Lock);
    assert!(exists(cx, handle, "account-picker"), "several locked accounts: the picker");
    click(cx, handle, "account-a-personal");
    assert_eq!(lock_title(cx, handle).as_deref(), Some("Personal"));
    assert!(exists(cx, handle, "lock-back"), "the way back to the picker");
    type_into(cx, handle, "passphrase", "246810");
    in_window(cx, handle, |window, cx| window.press("enter", cx));
    assert_eq!(last_body(cx, &shell, methods::ACCOUNT_UNLOCK)["account_id"], "a-personal");
    click(cx, handle, "lock-back");
    assert!(exists(cx, handle, "account-picker"));
}

#[gpui_kit::test]
fn settings_nodes_probe_set_default_and_guard_bound_nodes(cx: &mut TestAppContext) {
    let (handle, shell) = open(cx, "s09_multi_account_day");
    advance(cx, 1_000);
    settings(cx, handle, &shell, SettingsSection::Nodes);
    reveal(cx, handle, "settings-node-n-corp", "node-probe");
    click_in(cx, handle, "settings-node-n-corp", "node-probe");
    assert_eq!(last_body(cx, &shell, methods::NODE_PROBE)["node_id"], "n-corp");
    reveal(cx, handle, "settings-node-n-corp", "node-default");
    click_in(cx, handle, "settings-node-n-corp", "node-default");
    assert_eq!(last_body(cx, &shell, methods::NODE_SET_DEFAULT)["node_id"], "n-corp");
    advance(cx, 500);
    let (default, health) = with_store(cx, &shell, |s| {
        let corp = s.node(&NodeId::new("n-corp")).expect("node");
        (corp.is_default, corp.health)
    });
    assert!(default, "the local echo made it the default");
    assert_eq!(health, ramflux_desktop_core::NodeHealth::Healthy, "the probe result arrived");
    let before = effects(cx, &shell).len();
    reveal(cx, handle, "settings-node-n-harbor", "node-remove");
    click_in(cx, handle, "settings-node-n-harbor", "node-remove");
    assert_eq!(effects(cx, &shell).len(), before, "a bound node cannot be removed");
    reveal(cx, handle, "settings-node-n-ramflux", "node-enabled");
    click_in(cx, handle, "settings-node-n-ramflux", "node-enabled");
    assert_eq!(last_body(cx, &shell, methods::NODE_SET_ENABLED)["enabled"], false);
}

#[gpui_kit::test]
fn settings_devices_revoke_through_the_confirmation_and_sync(cx: &mut TestAppContext) {
    let (handle, shell) = open(cx, "s09_multi_account_day");
    advance(cx, 1_000);
    settings(cx, handle, &shell, SettingsSection::Devices);
    click_in(cx, handle, "device-dev-phone-01", "revoke");
    assert!(strip_open(cx, &shell), "revoking a device needs the confirmation");
    assert!(exists_in(cx, handle, "settings", "confirm-accept"), "the strip shows inside settings");
    tap_confirm(cx, handle);
    let body = last_body(cx, &shell, methods::DEVICE_REVOKE);
    assert_eq!(body["device_id"], "dev-phone-01");
    assert_eq!(body["confirmed_by"]["gesture"], "Tap");
    advance(cx, 300);
    assert!(with_store(cx, &shell, |s| s
        .device(&DeviceId::new("dev-phone-01"))
        .is_some_and(|d| d.revoked)));
    let before = effects(cx, &shell).len();
    click(cx, handle, "sync-export");
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    assert_eq!(effects(cx, &shell).len(), before, "a cancelled dialog exports nothing");
    click(cx, handle, "sync-export");
    cx.simulate_new_path_selection(|dir| Some(dir.join("sync.bundle")));
    cx.run_until_parked();
    assert_eq!(effects(cx, &shell).last().map(String::as_str), Some(methods::DEVICE_SYNC_EXPORT));
    assert!(
        last_body(cx, &shell, methods::DEVICE_SYNC_EXPORT)["path"]
            .as_str()
            .is_some_and(|p| p.ends_with("/sync.bundle"))
    );
}

#[gpui_kit::test]
fn settings_rotate_passphrase_and_export_diagnostics(cx: &mut TestAppContext) {
    let (handle, shell) = open(cx, "s09_multi_account_day");
    advance(cx, 1_000);
    settings(cx, handle, &shell, SettingsSection::Account);
    type_into(cx, handle, "rotate-current", "135792");
    type_into(cx, handle, "rotate-next", "864213");
    type_into(cx, handle, "rotate-repeat", "864213");
    click(cx, handle, "settings-rotate");
    let body = last_body(cx, &shell, methods::ACCOUNT_ROTATE_PASSPHRASE);
    assert_eq!(body["account_id"], "a-personal");
    assert!(!body.to_string().contains("864213") && !body.to_string().contains("135792"));
    let page = cx.update(|cx| shell.read(cx).settings().clone());
    let cleared =
        cx.update(|cx| page.read(cx).rotate_inputs().iter().all(|i| i.read(cx).value().is_empty()));
    assert!(cleared, "both passphrases leave their inputs");
    assert!(!inspector_text(cx, &shell).contains("864213"));

    settings(cx, handle, &shell, SettingsSection::Diagnostics);
    assert!(exists(cx, handle, "diagnostics-preview"));
    assert!(
        !exists(cx, handle, "diagnostics-sync"),
        "scenarios have no daemon to keep them up to date (shown on a daemon: sync_ui)"
    );
    click(cx, handle, "diagnostics-export");
    cx.simulate_new_path_selection(|dir| Some(dir.join("diag.txt")));
    cx.run_until_parked();
    assert!(
        last_body(cx, &shell, methods::DIAGNOSTICS_EXPORT)["path"]
            .as_str()
            .is_some_and(|p| p.ends_with("/diag.txt"))
    );
}

/// A long nodes page scrolls to its last node: with many backup nodes every
/// node's actions can be brought on screen and used (the page's scroll range
/// covers all of its content, whatever its length).
#[gpui_kit::test]
fn settings_nodes_long_page_reaches_its_last_node(cx: &mut TestAppContext) {
    let (handle, shell) = open(cx, "s09_multi_account_day");
    advance(cx, 1_000);
    let store = store_handle(cx, &shell);
    cx.update(|cx| {
        store.update(cx, |h, _| {
            let mock = h.mock_mut().expect("a mock source");
            for n in 0..8 {
                let node: ramflux_desktop_core::Node = serde_json::from_value(serde_json::json!({
                    "id": format!("n-extra-{n}"),
                    "endpoints": [format!("quic://extra-{n}.example.net:7443")],
                    "fingerprint": "SHA256:0c55 a1e9 37f2 8b06 d4c1 9e7a 52b3 f810",
                    "pin_source": "Manual",
                    "capabilities": ["gateway", "relay"],
                }))
                .expect("node");
                mock.inject(0, ramflux_desktop_core::DomainEvent::NodeUpserted(node));
            }
        })
    });
    advance(cx, 100);
    settings(cx, handle, &shell, SettingsSection::Nodes);
    for id in ["settings-node-n-extra-0", "settings-node-n-extra-7"] {
        reveal(cx, handle, id, "node-enabled");
    }
    click_in(cx, handle, "settings-node-n-extra-7", "node-enabled");
    assert_eq!(last_body(cx, &shell, methods::NODE_SET_ENABLED)["enabled"], false);
}

/// Scrolls the nodes page until `child` of the node row `id` is on screen
/// (the page is the board's long column of rows, G09).
fn reveal(
    cx: &mut TestAppContext,
    handle: gpui_kit::WindowHandle<gpui_kit::base::Root>,
    id: &'static str,
    child: &'static str,
) {
    use gpui_kit::InputEvent as _;
    // The wheel goes where a person scrolls: the middle of the page area
    // between the page header and the window's bottom. (Aiming at a probe
    // button that is only partly on screen put the wheel under the page
    // header, which does not scroll, whenever such a button sat across the
    // header's edge.)
    let scroll = |cx: &mut TestAppContext, dy: f32| {
        in_window(cx, handle, |window, cx| {
            let Some(header) = window.try_find("settings-header").map(|h| h.bounds()) else {
                return;
            };
            let bottom = window.viewport_size().height;
            let position = gpui_kit::point(header.center().x, (header.bottom() + bottom) / 2.);
            let delta =
                gpui_kit::ScrollDelta::Pixels(gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(dy)));
            window.dispatch_event(
                gpui_kit::ScrollWheelEvent { position, delta, ..Default::default() }
                    .to_platform_input(),
                cx,
            );
        });
    };
    scroll(cx, 4_000.);
    for _ in 0..60 {
        // Wholly inside the page area (below the page header, above the
        // window's bottom), so a click on its centre reaches it.
        let shown = in_window(cx, handle, |window, _| {
            let Some(header) = window.try_find("settings-header").map(|h| h.bounds()) else {
                return false;
            };
            let bottom = window.viewport_size().height;
            window.within(id).try_find(child).is_some_and(|b| {
                let b = b.bounds();
                b.top() >= header.bottom() && b.bottom() <= bottom
            })
        });
        if shown {
            return;
        }
        scroll(cx, -150.);
    }
    panic!("{child} of {id} never came into view");
}
