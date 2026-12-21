// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Desktop L1 lock-screen contract: locked accounts offer unlock and linking
//! another account, never a 24-word recovery-phrase ceremony on desktop.

mod common;

use common::*;
use gpui_kit::{Entity, TestAppContext};
use ramflux_desktop_core::{
    Account, AccountId, AccountKind, DomainEvent, LockState, Networking, SecureSessions,
};
use ramflux_desktop_ui::Shell;
use ramflux_desktop_ui::route::Page;

fn mock<R>(
    cx: &mut TestAppContext,
    shell: &Entity<Shell>,
    f: impl FnOnce(&mut ramflux_desktop_test::MockSource) -> R,
) -> R {
    let handle = store_handle(cx, shell);
    cx.update(|cx| handle.update(cx, |handle, _| f(handle.mock_mut().expect("a mock"))))
}

#[gpui_kit::test]
fn locked_account_never_exposes_recovery_phrase_ceremony_on_desktop(cx: &mut TestAppContext) {
    let (handle, shell) = open(cx, "s13_born_v3");
    advance(cx, 2_500);
    mock(cx, &shell, |m| {
        m.inject(
            0,
            DomainEvent::AccountUpdated(Account {
                id: AccountId::new("acct-r"),
                label: "Alex".to_owned(),
                kind: AccountKind::HumanInteractive,
                account_anchor: None,
                custodian_account_id: None,
                node_id: None,
                device_id: None,
                lock_state: LockState::Locked,
                self_participant_id: None,
                secure_sessions: SecureSessions::Ready,
                networking_session: None,
                networking_custody: None,
                authority_blocked: false,
                networking_failure: None,
                networking_reason: None,
                networking: Networking::Live,
            }),
        );
    });
    advance(cx, 300);

    assert_eq!(page(cx, &shell), Page::Lock);
    assert!(exists(cx, handle, "unlock"));
    assert!(!exists(cx, handle, "account-recover-acct-r"));
    assert!(!exists(cx, handle, "entry-app-lock-recover"));
}
