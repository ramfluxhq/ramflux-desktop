// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! A confirmation on a live daemon is bound to the account session it was
//! raised on: the daemon moving the window to another account declines it,
//! and a confirmed intent bound to a replaced session is never sent.

mod common;
mod sdk_fake;

use common::*;
use gpui_kit::TestAppContext;
use ramflux_desktop_core::{AccountId, ConfirmationIssuer, ContextId, Intent, IntentKind, methods};
use ramflux_desktop_ui::app::{DispatchOutcome, InspectorEntry};
use ramflux_desktop_ui::confirm::ConfirmEvent;
use ramflux_desktop_ui::route::Page;
use serde_json::{Value, json};

/// The daemon's account listing: two person accounts, `main` and `work`,
/// each unlocked or locked.
fn two_accounts(main_open: bool) -> Value {
    let state = |open: bool| if open { "unlocked" } else { "locked" };
    json!({
        "accounts": [
            { "id": "acct-main", "display_name": "Me", "locked": !main_open },
            { "id": "acct-work", "display_name": "Work", "locked": false },
        ],
        "account_details": [
            { "id": "acct-main", "label": "Me", "kind": "human",
              "principal_id": "principal-me", "state": state(main_open) },
            { "id": "acct-work", "label": "Work", "kind": "human",
              "principal_id": "principal-work", "state": "unlocked" },
        ],
    })
}

/// The result the inspector recorded for the last intent.
fn last_intent_result(
    cx: &mut TestAppContext,
    shell: &gpui_kit::Entity<ramflux_desktop_ui::Shell>,
) -> Option<String> {
    let store = store_handle(cx, shell);
    cx.update(|cx| {
        store.read(cx).inspector().entries().rev().find_map(|entry| match entry {
            InspectorEntry::Intent { result, .. } => Some(result.clone()),
            _ => None,
        })
    })
}

#[gpui_kit::test]
fn a_pending_confirmation_is_declined_when_the_daemon_moves_to_another_account(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let (fake, state, path) = sdk_fake::start("confirm-binding-move");
    state.lock().expect("state").accounts = Some(two_accounts(true));
    let (handle, shell) = open_with(cx, sdk_fake::options(&path));
    let store = store_handle(cx, &shell);
    let main = AccountId::new("acct-main");
    let work = AccountId::new("acct-work");
    let group = ContextId::new(sdk_fake::GROUP);
    wait(cx, "both accounts open", |cx| {
        page(cx, &shell) == Page::Workspace
            && cx.update(|cx| store.read(cx).accounts().count()) == 2
    });
    if cx.update(|cx| store.read(cx).active_account().cloned()) != Some(main.clone()) {
        cx.update(|cx| store.update(cx, |s, cx| s.set_active_account(&main, cx)));
    }
    wait(cx, "the group in both accounts", |cx| {
        cx.update(|cx| {
            let handle = store.read(cx);
            [&main, &work]
                .into_iter()
                .all(|id| handle.account_store(id).is_some_and(|s| s.context(&group).is_some()))
        })
    });
    show_context(cx, handle, &shell, sdk_fake::GROUP);
    // Block a contact present on both accounts, which asks for confirmation.
    let root = cx.update(|cx| shell.read(cx).root().clone());
    in_window(cx, handle, move |window, cx| {
        let kind = IntentKind::Contact {
            participant_id: ramflux_desktop_core::ParticipantId::new("principal-ana"),
            action: ramflux_desktop_core::ContactAction::Block,
        };
        root.update(cx, |root, cx| root.submit(Intent::human(kind), window, cx));
    });
    assert!(strip_open(cx, &shell), "blocking a contact asks for a confirmation");
    // The daemon reports the first account locked: its session closes and
    // the window moves to the other account, which is in the same group.
    state.lock().expect("state").accounts = Some(two_accounts(false));
    let lock = Intent::human(IntentKind::LockAccount { account_id: main.clone() });
    cx.update(|cx| store.update(cx, |s, cx| s.dispatch(lock, cx)));
    wait(cx, "the window moves to the other account", |cx| {
        cx.update(|cx| store.read(cx).active_account().cloned()) == Some(work.clone())
    });
    let root = cx.update(|cx| shell.read(cx).root().clone());
    assert!(cx.update(|cx| root.read(cx).pending_intent().is_none()), "the move declined it");
    assert!(!strip_open(cx, &shell));
    let result = last_intent_result(cx, &shell);
    assert!(
        matches!(
            result.as_deref(),
            Some(
                "confirmation cancelled: account changed"
                    | "confirmation cancelled: account closed"
            )
        ),
        "{result:?}"
    );
    // A stray Confirm sends nothing either.
    let strip = cx.update(|cx| root.read(cx).confirm_strip().clone());
    cx.update(|cx| {
        strip.update(cx, |strip, cx| {
            strip.close(cx);
            cx.emit(ConfirmEvent::Confirmed);
        })
    });
    advance(cx, 500);
    assert!(
        !fake.seen().iter().any(|sent| sent.method == methods::CONTACT_BLOCK),
        "no account blocked the contact"
    );
    fake.shutdown();
}

#[gpui_kit::test]
fn a_binding_to_a_replaced_session_dispatches_nothing(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (fake, _state, path) = sdk_fake::start("confirm-binding-reload");
    let (_handle, shell) = open_with(cx, sdk_fake::options(&path));
    let store = store_handle(cx, &shell);
    wait(cx, "the account open", |cx| {
        page(cx, &shell) == Page::Workspace
            && cx.update(|cx| store.read(cx).active_account().is_some())
    });
    let binding = cx.update(|cx| store.read(cx).binding()).expect("test: a session");
    cx.update(|cx| store.update(cx, |s, cx| s.reload_active_session(cx)));
    assert!(cx.update(|cx| store.read(cx).binding_lost(&binding)).is_some(), "replaced");
    let intent = Intent::human(IntentKind::RevokeDevice { device_id: "device-me".into() })
        .confirmed_by_human(ConfirmationIssuer::new().issue_tap());
    let outcome = cx.update(|cx| store.update(cx, |s, cx| s.dispatch_bound(intent, &binding, cx)));
    assert!(matches!(outcome, DispatchOutcome::SessionChanged), "{outcome:?}");
    advance(cx, 500);
    assert!(
        !fake.seen().iter().any(|sent| sent.method == methods::DEVICE_REVOKE),
        "nothing was sent on the new session"
    );
    fake.shutdown();
}

#[gpui_kit::test]
fn the_way_out_of_a_session_that_never_loads_declines_the_confirmation(cx: &mut TestAppContext) {
    use ramflux_desktop_core::{AgentRuntimeAction, SecretInput};
    let _locale = locale_guard();
    let (fake, state, path) = sdk_fake::start("confirm-binding-way-out");
    state.lock().expect("state").accounts = Some(two_accounts(true));
    let (handle, shell) = open_with(cx, sdk_fake::options(&path));
    let store = store_handle(cx, &shell);
    let main = AccountId::new("acct-main");
    let work = AccountId::new("acct-work");
    wait(cx, "both accounts open", |cx| {
        page(cx, &shell) == Page::Workspace
            && cx.update(|cx| store.read(cx).accounts().count()) == 2
    });
    // The first account locks, and opens again with a session that never
    // receives anything.
    state.lock().expect("state").accounts = Some(two_accounts(false));
    let lock = Intent::human(IntentKind::LockAccount { account_id: main.clone() });
    cx.update(|cx| store.update(cx, |s, cx| s.dispatch(lock, cx)));
    wait(cx, "the first account closed", |cx| {
        cx.update(|cx| store.read(cx).accounts().all(|id| *id != main))
    });
    let reads = state.lock().expect("state").account_reads.clone();
    reads.close();
    state.lock().expect("state").accounts = Some(two_accounts(true));
    let root = cx.update(|cx| shell.read(cx).root().clone());
    let unlock = IntentKind::Unlock {
        account_id: main.clone(),
        secret: SecretInput::new("fixture passphrase"),
    };
    in_window(cx, handle, |window, cx| {
        root.update(cx, |root, cx| root.submit_secret(unlock, window, cx))
    });
    wait(cx, "the first account's session", |cx| {
        cx.update(|cx| store.read(cx).accounts().any(|id| *id == main))
    });
    if cx.update(|cx| store.read(cx).active_account().cloned()) != Some(main.clone()) {
        cx.update(|cx| store.update(cx, |s, cx| s.set_active_account(&main, cx)));
    }
    // The entry page bounds the wait on the test clock (five seconds). Cross
    // the bound in one step: stepping it 50 ms at a time lets the real-time
    // timeouts of the SDK's own held reads (an unreadable app lock closes the
    // account on the lock page, a daemon status answer marks the session
    // connected) fire first on a slow runner, and the page then leaves the
    // loading state for good.
    advance(cx, 6_000);
    assert!(
        cx.update(|cx| shell.read(cx).entry().read(cx).session_failed(cx)),
        "the bound passed with the session still empty"
    );
    wait(cx, "the way to the other account", |cx| exists(cx, handle, "entry-session-accounts"));
    // A confirmation raised on the first account's session.
    let uninstall = IntentKind::AgentRuntime {
        action: AgentRuntimeAction::Uninstall,
        provider: String::new(),
        model: String::new(),
        key: None,
        nonce: 1,
        confirmed_path: None,
    };
    in_window(cx, handle, |window, cx| {
        root.update(cx, |root, cx| root.submit_secret(uninstall, window, cx))
    });
    assert!(cx.update(|cx| root.read(cx).pending_intent().is_some()), "it waits");
    // The page's way out shows the other account.
    click(cx, handle, "entry-session-accounts");
    assert_eq!(cx.update(|cx| store.read(cx).active_account().cloned()), Some(work));
    assert!(cx.update(|cx| root.read(cx).pending_intent().is_none()), "the way out declined it");
    assert!(!strip_open(cx, &shell));
    // The way out also leaves the entry page, which cancels a confirmation
    // on its own; whichever of the two reacts first closes it.
    let result = last_intent_result(cx, &shell);
    assert!(
        matches!(
            result.as_deref(),
            Some(
                "confirmation cancelled: account changed" | "confirmation cancelled: page changed"
            )
        ),
        "{result:?}"
    );
    // A stray Confirm decides nothing on the other account.
    let strip = cx.update(|cx| root.read(cx).confirm_strip().clone());
    cx.update(|cx| {
        strip.update(cx, |strip, cx| {
            strip.close(cx);
            cx.emit(ConfirmEvent::Confirmed);
        })
    });
    advance(cx, 200);
    assert_eq!(last_intent_result(cx, &shell), result, "nothing was decided after it");
    reads.open();
    fake.shutdown();
}
