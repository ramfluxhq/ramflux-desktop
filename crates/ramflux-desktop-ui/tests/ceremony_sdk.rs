// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Live SDK session teardown on `account.session.changed`: remote deletion,
//! unlink, and local removal tear down the active workspace, return cleanly to
//! Desktop L1 onboarding, and display the session-ended notice.

mod common;
mod sdk_fake;

use common::*;
use gpui_kit::TestAppContext;
use ramflux_desktop_core::SyncMode;
use ramflux_desktop_ui::route::{EntryStep, Page};

#[gpui_kit::test]
fn session_changed_remote_deleted_tears_down_workspace_and_shows_notice(cx: &mut TestAppContext) {
    let (fake, state, path) = sdk_fake::start("session-ended-remote-deleted");
    fake.enable_stream();
    let (handle, shell) = open_sized(cx, sdk_fake::options(&path), 900.);
    wait(cx, "workspace", |cx| page(cx, &shell) == Page::Workspace);
    wait(cx, "stream", |cx| {
        with_store(cx, &shell, |s| s.sync_status().is_some_and(|x| x.mode == SyncMode::Stream))
    });

    // Simulate the account disappearing from the daemon after remote deletion.
    state.lock().expect("state").accounts =
        Some(serde_json::json!({ "accounts": [], "account_details": [] }));
    fake.publish(
        "acct-main",
        "account.session.changed",
        serde_json::json!({
            "local_account_id": "acct-main",
            "state": "remote_deleted",
            "reason": "remote_account_deleted"
        }),
    );

    wait(cx, "returned to onboarding after remote delete", |cx| {
        matches!(page(cx, &shell), Page::Entry(EntryStep::Account | EntryStep::Node))
    });
    advance(cx, 100);
    assert!(exists(cx, handle, "entry-session-ended-notice"));
    assert!(exists(cx, handle, "account-link-device"));
    fake.shutdown();
}

#[gpui_kit::test]
fn session_changed_unlinked_tears_down_workspace_and_shows_notice(cx: &mut TestAppContext) {
    let (fake, state, path) = sdk_fake::start("session-ended-unlinked");
    fake.enable_stream();
    let (handle, shell) = open_sized(cx, sdk_fake::options(&path), 900.);
    wait(cx, "workspace", |cx| page(cx, &shell) == Page::Workspace);
    wait(cx, "stream", |cx| {
        with_store(cx, &shell, |s| s.sync_status().is_some_and(|x| x.mode == SyncMode::Stream))
    });

    state.lock().expect("state").accounts =
        Some(serde_json::json!({ "accounts": [], "account_details": [] }));
    fake.publish(
        "acct-main",
        "account.session.changed",
        serde_json::json!({
            "local_account_id": "acct-main",
            "state": "unlinked",
            "reason": "self_unlinked"
        }),
    );

    wait(cx, "returned to onboarding after unlink", |cx| {
        matches!(page(cx, &shell), Page::Entry(EntryStep::Account | EntryStep::Node))
    });
    advance(cx, 100);
    assert!(exists(cx, handle, "entry-session-ended-notice"));
    assert!(exists(cx, handle, "account-link-device"));
    fake.shutdown();
}
