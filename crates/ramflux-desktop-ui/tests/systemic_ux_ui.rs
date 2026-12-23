// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! GPUI + FakeBus integration tests for the systemic UX & lifecycle fix bundle:
//! - R-1: MLS unread mark-read fires on open/re-open of loaded groups up to
//!   `max(timeline.last_log_seq, group.last_log_seq)`, rolls back on RPC
//!   failure so retry succeeds, and does not spam duplicates after confirmation.
//! - A-2: Approval cards unwrap `ramflux-prx-bridge/prx_pending_approval` to
//!   the real `pending_tool` (while keeping non-bridge `server/tool` intact),
//!   constrain long tool names inside card bounds without horizontal clipping,
//!   translate expired/not-found/already-decided errors to clear localized
//!   messages (not generic fallback), and retire stale Allow/Deny buttons plus
//!   trigger an approval refresh.
//! - E-1: `StatusStrip` scopes `EffectFailure` by `context_id` so errors from
//!   one conversation never leak to another, clears context errors on switch
//!   and on subsequent same-family success, keeps the dismiss button inside
//!   strip bounds (`.flex_none()`), and preserves global (`context_id: None`)
//!   account/network errors across switches.
//! - W-2: `membership_unconfirmed` warning renders clear localized copy and is
//!   hideable, while genuinely unknown warning codes stay generic and unhideable.
//! - M-1: Safe non-video attachments (`safe_open: true`, e.g. PDF) offer Open
//!   and route into confirmation, while dangerous/unverified attachments
//!   (`safe_open: false`, e.g. `.sh`) do not offer Open.
//! - U-1 & U-2: Blank MLS group titles fall back to localized "Unnamed group",
//!   attachment/activity-only MLS groups never render "Latest message not
//!   loaded", and the left navigation rail "Messages" label fits within rail
//!   bounds without edge clipping.

mod common;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use ramflux_desktop_core::mls_group::context_id;
use ramflux_desktop_core::{
    ContextId, Direction, DomainEvent, EffectFailure, FailureCode, GrantId, IntentKind, Lifecycle,
    MediaFacts, MediaState, MediaView, MessagePayload, Moment, MomentId, MomentKind, Object,
    ObjectId, ParticipantId, Receipt, Timestamp, TransferState, methods,
};
use ramflux_desktop_sdk::SdkConfig;
use ramflux_desktop_test::fake_bus::{FakeBus, Reply, socket_path};
use ramflux_desktop_ui::i18n::{self, tr};
use ramflux_desktop_ui::shell::{ShellOptions, SourceChoice};
use ramflux_desktop_ui::workspace::{PrefsStore, WorkspaceRoute};
use serde_json::{Value, json};

const ACCOUNT_ID: &str = "acct-main";
const ACCOUNT_ANCHOR: &str = "anchor-main";

fn wait_for(
    cx: &mut TestAppContext,
    what: &str,
    mut cond: impl FnMut(&mut TestAppContext) -> bool,
) {
    let limit = std::time::Instant::now() + WAIT_LIMIT;
    while !cond(cx) {
        assert!(std::time::Instant::now() < limit, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(15));
        advance(cx, 50);
    }
}

fn rfd_options(path: &std::path::Path) -> ShellOptions {
    let mut cfg = SdkConfig::new(path);
    cfg.call_api = false;
    cfg.backup_api = false;
    ShellOptions {
        source: SourceChoice::Rfd(cfg),
        scenario: String::new(),
        start_clock: true,
        wall_clock: false,
        prefs: PrefsStore::in_memory(),
        launch: ramflux_desktop_ui::launch::LaunchOptions::in_memory(),
    }
}

fn frames_fixture() -> BTreeMap<String, Value> {
    serde_json::from_str(include_str!("../../ramflux-desktop-sdk/tests/fixtures/rfd_frames.json"))
        .expect("rfd_frames fixture")
}

fn base_account_list() -> Value {
    json!({
        "active_account_id": ACCOUNT_ID,
        "accounts": [{ "id": ACCOUNT_ID, "display_name": "Owner", "locked": false }],
        "account_details": [{
            "id": ACCOUNT_ID,
            "local_account_id": ACCOUNT_ID,
            "account_anchor": ACCOUNT_ANCHOR,
            "kind": "human",
            "display_name": "Owner",
            "state": "unlocked",
            "networking": "live",
            "locked": false
        }]
    })
}

fn live_account_status(frames: &BTreeMap<String, Value>) -> Value {
    let mut s = frames.get("account.status").cloned().unwrap_or(json!({}));
    s["networking"] = json!("live");
    s["authority_blocked"] = json!(false);
    s
}

fn unlocked_app_lock() -> Value {
    json!({
        "enabled": false,
        "timeout_ms": 0,
        "state": "unlocked",
        "generation": 1
    })
}

#[gpui_kit::test]
fn mls_unread_mark_read_triggers_on_open_and_recovers_after_rpc_failure(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let path = socket_path("systemic-r1-mls-unread");
    let frames = frames_fixture();

    let fail_next_mark = Arc::new(AtomicBool::new(true));
    let fail_cb = Arc::clone(&fail_next_mark);
    let unread = Arc::new(AtomicU32::new(4));
    let unread_cb = Arc::clone(&unread);
    let read_seq = Arc::new(AtomicU64::new(1));
    let read_seq_cb = Arc::clone(&read_seq);
    let mark_calls = Arc::new(Mutex::new(Vec::<(String, u64)>::new()));
    let mark_calls_cb = Arc::clone(&mark_calls);

    let fake = FakeBus::start(&path, move |method, _account, body| match method {
        "account.list" => Reply::Ok(base_account_list()),
        "account.status" => Reply::Ok(live_account_status(&frames)),
        "account.app_lock.state" => Reply::Ok(unlocked_app_lock()),
        "group.list" => Reply::Ok(json!({
            "groups": [{
                "group_id": "g-unread",
                "name": "Ops Room",
                "tier": 1000,
                "members": 2,
                "leaves": 0,
                "agents": 0,
                "approval": false,
                "my_role": "owner",
                "host_node": "node.example",
                "push": "mentions_replies",
                "privacy_delay": null,
                "last_log_seq": 5,
                "warnings": [],
                "unread": unread_cb.load(Ordering::SeqCst),
                "unread_mentions": 0,
                "read_log_seq": read_seq_cb.load(Ordering::SeqCst)
            }],
            "cursor": null
        })),
        "group.info" => Reply::Ok(json!({
            "group_id": "g-unread",
            "name": "Ops Room",
            "tier": 1000,
            "members": 2,
            "leaves": 0,
            "agents": 0,
            "approval": false,
            "my_role": "owner",
            "host_node": "node.example",
            "push": "mentions_replies",
            "privacy_delay": null,
            "last_log_seq": 5,
            "warnings": [],
            "unread": unread_cb.load(Ordering::SeqCst),
            "unread_mentions": 0,
            "read_log_seq": read_seq_cb.load(Ordering::SeqCst)
        })),
        "group.history" => Reply::Ok(json!({
            "posts": [{
                "log_seq": 4,
                "post_id": "p-4",
                "author": {
                    "anchor": ACCOUNT_ANCHOR,
                    "display": "Owner",
                    "ai_flag": false,
                    "is_me": true
                },
                "appended_at": 1_735_000_000_000_i64,
                "kind": "text",
                "body": "Status check",
                "mentions": [],
                "state": "sent"
            }],
            "floor_log_seq": 1,
            "last_log_seq": 4,
            "more": false
        })),
        "group.mark_read" => {
            let gid = body["group_id"].as_str().unwrap_or_default().to_owned();
            let seq = body["log_seq"].as_u64().unwrap_or(0);
            mark_calls_cb.lock().expect("lock").push((gid.clone(), seq));
            if fail_cb.swap(false, Ordering::SeqCst) {
                Reply::Error("InternalError", "simulated mark_read failure".to_owned())
            } else {
                unread_cb.store(0, Ordering::SeqCst);
                read_seq_cb.store(seq, Ordering::SeqCst);
                Reply::Ok(json!({
                    "group_id": gid,
                    "read_log_seq": seq,
                    "unread": 0,
                    "unread_mentions": 0
                }))
            }
        }
        _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
    });
    fake.enable_stream();

    let (handle, shell) = open_at(cx, rfd_options(&path), 1280., 860.);
    wait_for(cx, "group listed with unread 4", |cx| {
        with_store(cx, &shell, |s| s.mls_group("g-unread").is_some_and(|g| g.unread == 4))
    });

    // Open the already-loaded group while window is inactive first -> negative control:
    // inactive window must NOT prematurely mark unread posts read.
    let ws = workspace(cx, &shell);
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| {
            w.navigate(WorkspaceRoute::Groups, window, cx);
            w.show_mls_group(context_id("g-unread"), window, cx);
        });
    });
    wait_for(cx, "group timeline loaded", |cx| {
        with_store(cx, &shell, |s| s.mls_timeline("g-unread").is_some_and(|tl| tl.loaded))
    });
    assert_eq!(
        mark_calls.lock().expect("lock").len(),
        0,
        "inactive window must not mark read before activation"
    );

    // Activate window -> observe_window_activation fires mark_read with
    // target = max(tl.last_log_seq=4, group.last_log_seq=5) = 5. Attempt 1 fails.
    in_window(cx, handle, |window, _| window.activate_window());

    wait_for(cx, "first mark_read attempt fails and rolls back", |cx| {
        mark_calls.lock().expect("lock").len() == 1
            && with_store(cx, &shell, |s| {
                s.mls_failure(methods::MLS_GROUP_MARK_READ, Some("g-unread")).is_some()
            })
    });
    assert_eq!(
        mark_calls.lock().expect("lock")[0],
        ("g-unread".to_owned(), 5),
        "mark_read must target max(timeline.last_log_seq, group.last_log_seq)"
    );
    assert_eq!(
        with_store(cx, &shell, |s| s.mls_group("g-unread").map(|g| g.unread)),
        Some(4),
        "negative control: failed mark_read must leave unread at 4 and roll back latch"
    );

    // Re-selecting the already-loaded group retries (proving the failed attempt did not latch).
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| {
            w.select_context(None, window, cx);
            w.show_mls_group(context_id("g-unread"), window, cx);
        });
    });

    wait_for(cx, "retry mark_read succeeds and clears unread badge", |cx| {
        let calls = mark_calls.lock().expect("lock").len();
        calls >= 2
            && with_store(cx, &shell, |s| {
                s.mls_group("g-unread").is_some_and(|g| g.unread == 0 && g.read_log_seq == 5)
            })
    });
    assert_eq!(mark_calls.lock().expect("lock").len(), 2);
    assert_eq!(mark_calls.lock().expect("lock")[1], ("g-unread".to_owned(), 5));

    // Negative control: once confirmed at seq 5 and unread 0, re-selecting does not spam mark_read.
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| {
            w.select_context(None, window, cx);
            w.show_mls_group(context_id("g-unread"), window, cx);
        });
    });
    advance(cx, 250);
    assert_eq!(
        mark_calls.lock().expect("lock").len(),
        2,
        "confirmed read sequence must not spam redundant mark_read calls"
    );

    drop(fake);
}

#[gpui_kit::test]
fn approval_card_unwraps_prx_tool_clamps_layout_and_retires_expired_decision(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let path = socket_path("systemic-a2-approval");
    let frames = frames_fixture();

    let approval_list_calls = Arc::new(AtomicU32::new(0));
    let approval_list_cb = Arc::clone(&approval_list_calls);
    let approve_calls = Arc::new(AtomicU32::new(0));
    let approve_cb = Arc::clone(&approve_calls);
    let long_tool = "calendar.create_event_with_an_extremely_long_tool_name_for_overflow_check";

    let fake = FakeBus::start(&path, move |method, _account, _body| match method {
        "account.list" => Reply::Ok(base_account_list()),
        "account.status" => Reply::Ok(live_account_status(&frames)),
        "account.app_lock.state" => Reply::Ok(unlocked_app_lock()),
        "conversation.directory" => Reply::Ok(json!({
            "conversations": [{
                "id": "c-ops",
                "archived": false,
                "hidden": false,
                "last_activity": 1_790_000_060,
                "unread_count": 0,
                "is_unread": false,
                "muted": false,
                "mute_until": null,
                "disappearing": null,
                "kind": "direct",
                "title": "Ops Bot",
                "participants": ["principal-bot", "principal-me"],
                "group_id": null,
                "direct_route": null,
                "self_principal_id": "principal-me"
            }],
            "next_cursor": null
        })),
        "mcp.approval.list" => {
            let n = approval_list_cb.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                Reply::Ok(json!({
                    "approvals": [
                        {
                            "approval_id": "ap-prx",
                            "server_id": "ramflux-prx-bridge",
                            "tool_name": "prx_pending_approval",
                            "tool_scope": "prx_pending_approval",
                            "risk_level": "medium",
                            "status": "pending",
                            "conversation_id": "c-ops",
                            "details": {
                                "arguments_hash": "hash-prx",
                                "single_use": true,
                                "arguments": {
                                    "pending_tool": long_tool
                                }
                            }
                        },
                        {
                            "approval_id": "ap-mcp",
                            "server_id": "qa-local-audit",
                            "tool_name": "conversation.list",
                            "risk_level": "low",
                            "status": "pending",
                            "conversation_id": "c-ops",
                            "details": {
                                "arguments_hash": "hash-mcp",
                                "single_use": true
                            }
                        }
                    ]
                }))
            } else {
                Reply::Ok(json!({ "approvals": [] }))
            }
        }
        "grant.approve" => {
            approve_cb.fetch_add(1, Ordering::SeqCst);
            Reply::Error("approval_expired", "approval_expired".to_owned())
        }
        _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
    });
    fake.enable_stream();

    let (handle, shell) = open_at(cx, rfd_options(&path), 1024., 860.);
    wait_for(cx, "both approvals translated into store", |cx| {
        with_store(cx, &shell, |s| {
            s.grant(&GrantId::new("ap-prx")).is_some() && s.grant(&GrantId::new("ap-mcp")).is_some()
        })
    });

    // Positive control: PRX bridge pending approval unwraps pending_tool and drops raw wrapper.
    let prx_scope =
        with_store(cx, &shell, |s| s.grant(&GrantId::new("ap-prx")).map(|g| g.scope.clone()))
            .expect("ap-prx");
    assert!(
        !prx_scope.contains("ramflux-prx-bridge") && !prx_scope.contains("prx_pending_approval"),
        "raw PRX bridge wrapper must not leak into grant scope: {prx_scope}"
    );
    assert!(
        prx_scope.starts_with("calendar.create_event_with_an_extremely_long_tool_name"),
        "real pending_tool must be surfaced: {prx_scope}"
    );

    // Negative control: non-bridge MCP server preserves standard `server/tool` formatting.
    let mcp_scope =
        with_store(cx, &shell, |s| s.grant(&GrantId::new("ap-mcp")).map(|g| g.scope.clone()))
            .expect("ap-mcp");
    assert_eq!(mcp_scope, "qa-local-audit/conversation.list");

    // Open conversation and verify the rendered intervention card fits within the window without
    // overflowing horizontally past the right edge.
    let moment_id = with_store(cx, &shell, |s| {
        s.moments()
            .find(|m| {
                m.context_id == ContextId::new("c-ops")
                    && matches!(&m.kind, MomentKind::Intervention(i) if i.grant_id == GrantId::new("ap-prx"))
            })
            .map(|m| format!("moment-{}", m.id.as_str()))
    })
    .expect("ap-prx intervention moment");
    show_context(cx, handle, &shell, "c-ops");
    wait_for(cx, "approval controls painted", |cx| {
        exists_in(cx, handle, &moment_id, "approval-controls")
    });
    let (controls_bounds, viewport_w) = in_window(cx, handle, |window, _| {
        (
            window.within(moment_id.clone()).find("approval-controls").bounds(),
            window.viewport_size().width,
        )
    });
    assert!(
        controls_bounds.right() <= viewport_w,
        "approval controls must stay within viewport: {controls_bounds:?} <= {viewport_w:?}"
    );

    // Clicking Allow on `ap-prx` triggers `grant.approve` which returns `approval_expired`.
    // Verify: clear localized expired message (not generic), grant retired (no live buttons),
    // and `mcp.approval.list` refresh fired.
    click_in(cx, handle, &moment_id, "approve");
    if exists(cx, handle, "confirm-accept") {
        tap_confirm(cx, handle);
    }

    wait_for(cx, "expired approval retired and refreshed", |cx| {
        approve_calls.load(Ordering::SeqCst) >= 1
            && approval_list_calls.load(Ordering::SeqCst) >= 2
            && with_store(cx, &shell, |s| {
                s.grant(&GrantId::new("ap-prx"))
                    .is_some_and(|g| g.failure == Some(ramflux_desktop_core::GrantFailure::Expired))
            })
    });

    assert!(
        !exists_in(cx, handle, &moment_id, "approval-controls"),
        "expired approval must retire Allow/Deny buttons instead of leaving them live"
    );

    let failure_text = with_store(cx, &shell, |s| {
        s.failures()
            .iter()
            .rev()
            .find(|f| f.method == methods::GRANT_APPROVE)
            .map(|f| i18n::failure(f).to_string())
    })
    .expect("grant.approve failure recorded");
    assert!(
        failure_text.contains(tr("backend.failure.approval_expired").as_ref()),
        "expired error must map to localized approval_expired copy, got: {failure_text}"
    );
    assert!(
        !failure_text.contains(tr("backend.failure.generic").as_ref()),
        "expired error must NOT fall into generic fallback: {failure_text}"
    );

    drop(fake);
}

#[gpui_kit::test]
fn status_strip_scopes_errors_to_active_context_clears_on_switch_and_keeps_global(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s02_daily", 1100.);
    advance(cx, 1000);
    show_context(cx, handle, &shell, "c-lena");

    let store = store_handle(cx, &shell);

    // 1. Positive control: error scoped to `c-lena` renders while viewing `c-lena` and keeps
    //    the dismiss button strictly inside `status-strip` bounds (`.flex_none()`).
    cx.update(|cx| {
        store.update(cx, |h, _| {
            h.mock_mut().expect("mock").inject(
                0,
                DomainEvent::EffectFailed(EffectFailure {
                    method: methods::SEND_MESSAGE.to_owned(),
                    code: FailureCode::Timeout,
                    message: "backend.failure.timeout".to_owned(),
                    context_id: Some("c-lena".to_owned()),
                }),
            );
        });
    });
    advance(cx, 100);
    assert!(exists(cx, handle, "status-failure"), "context error shows on owning conversation");
    let (strip_bounds, dismiss_bounds) = in_window(cx, handle, |window, _| {
        (window.find("status-strip").bounds(), window.find("status-failure-dismiss").bounds())
    });
    assert!(
        dismiss_bounds.right() <= strip_bounds.right()
            && dismiss_bounds.size.width > gpui_kit::px(0.),
        "dismiss button must stay inside status strip without clipping: {dismiss_bounds:?} in {strip_bounds:?}"
    );

    // 2. Switching to `c-team` hides `c-lena`'s error; returning to `c-lena` keeps it cleared.
    show_context(cx, handle, &shell, "c-team");
    assert!(!exists(cx, handle, "status-failure"), "c-lena failure must not leak onto c-team");
    show_context(cx, handle, &shell, "c-lena");
    assert!(
        !exists(cx, handle, "status-failure"),
        "switching away clears prior context failure permanently"
    );

    // 3. Subsequent same-family success (`grant.approve`) auto-clears prior grant failure.
    cx.update(|cx| {
        store.update(cx, |h, _| {
            h.mock_mut().expect("mock").inject(
                0,
                DomainEvent::EffectFailed(EffectFailure {
                    method: methods::GRANT_APPROVE.to_owned(),
                    code: FailureCode::Daemon("approval_expired".to_owned()),
                    message: "approval_expired".to_owned(),
                    context_id: Some("c-lena".to_owned()),
                }),
            );
        });
    });
    advance(cx, 100);
    assert!(exists(cx, handle, "status-failure"));
    cx.update(|cx| {
        store.update(cx, |h, _| {
            h.mock_mut().expect("mock").inject(
                0,
                DomainEvent::EffectSucceeded { method: methods::GRANT_APPROVE.to_owned() },
            );
        });
    });
    advance(cx, 100);
    assert!(
        !exists(cx, handle, "status-failure"),
        "subsequent same-family success must clear prior failure"
    );

    // 4. Negative control: global failure (`context_id: None`) still renders across switches.
    cx.update(|cx| {
        store.update(cx, |h, _| {
            h.mock_mut().expect("mock").inject(
                0,
                DomainEvent::EffectFailed(EffectFailure {
                    method: "account.list".to_owned(),
                    code: FailureCode::Daemon("NetworkUnreachable".to_owned()),
                    message: "backend.failure.network".to_owned(),
                    context_id: None,
                }),
            );
        });
    });
    advance(cx, 100);
    assert!(exists(cx, handle, "status-failure"), "global failure renders on c-lena");
    show_context(cx, handle, &shell, "c-team");
    assert!(
        exists(cx, handle, "status-failure"),
        "negative control: global failure must remain visible after switching conversations"
    );
}

#[gpui_kit::test]
fn mls_membership_unconfirmed_warning_is_localized_and_hideable_while_unknown_is_not(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let path = socket_path("systemic-w2-warning");
    let frames = frames_fixture();

    let fake = FakeBus::start(&path, move |method, _account, body| match method {
        "account.list" => Reply::Ok(base_account_list()),
        "account.status" => Reply::Ok(live_account_status(&frames)),
        "account.app_lock.state" => Reply::Ok(unlocked_app_lock()),
        "group.list" => Reply::Ok(json!({
            "groups": [
                {
                    "group_id": "g-unconfirmed",
                    "name": "Syncing Group",
                    "tier": 1000,
                    "members": 2,
                    "leaves": 0,
                    "agents": 0,
                    "approval": false,
                    "my_role": "owner",
                    "host_node": "node.example",
                    "push": "mentions_replies",
                    "privacy_delay": null,
                    "last_log_seq": 1,
                    "warnings": [{ "code": "membership_unconfirmed", "params": null, "cleared": false }],
                    "unread": 0,
                    "unread_mentions": 0,
                    "read_log_seq": 1
                },
                {
                    "group_id": "g-unknown",
                    "name": "Unknown Warning Group",
                    "tier": 1000,
                    "members": 2,
                    "leaves": 0,
                    "agents": 0,
                    "approval": false,
                    "my_role": "owner",
                    "host_node": "node.example",
                    "push": "mentions_replies",
                    "privacy_delay": null,
                    "last_log_seq": 1,
                    "warnings": [{ "code": "brand_new_warning_code", "params": null, "cleared": false }],
                    "unread": 0,
                    "unread_mentions": 0,
                    "read_log_seq": 1
                }
            ],
            "cursor": null
        })),
        "group.info" => {
            let gid = body["group_id"].as_str().unwrap_or("g-unconfirmed");
            let code = if gid == "g-unknown" {
                "brand_new_warning_code"
            } else {
                "membership_unconfirmed"
            };
            Reply::Ok(json!({
                "group_id": gid,
                "name": if gid == "g-unknown" { "Unknown Warning Group" } else { "Syncing Group" },
                "tier": 1000,
                "members": 2,
                "leaves": 0,
                "agents": 0,
                "approval": false,
                "my_role": "owner",
                "host_node": "node.example",
                "push": "mentions_replies",
                "privacy_delay": null,
                "last_log_seq": 1,
                "warnings": [{ "code": code, "params": null, "cleared": false }],
                "unread": 0,
                "unread_mentions": 0,
                "read_log_seq": 1
            }))
        }
        "group.history" => Reply::Ok(json!({
            "posts": [],
            "floor_log_seq": 0,
            "last_log_seq": 1,
            "more": false
        })),
        _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
    });
    fake.enable_stream();

    let (handle, shell) = open_at(cx, rfd_options(&path), 1280., 860.);
    wait_for(cx, "both warning groups loaded", |cx| {
        with_store(cx, &shell, |s| {
            s.mls_group("g-unconfirmed").is_some() && s.mls_group("g-unknown").is_some()
        })
    });

    // Positive control: `membership_unconfirmed` uses dedicated localized copy and can be hidden.
    let ws = workspace(cx, &shell);
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| {
            w.navigate(WorkspaceRoute::Groups, window, cx);
            w.show_mls_group(context_id("g-unconfirmed"), window, cx);
        });
    });
    wait_for(cx, "membership_unconfirmed banner", |cx| exists(cx, handle, "mls-banner-0"));
    let banner_label =
        in_window(cx, handle, |w, _| w.find("mls-banner-0").label().map(str::to_owned));
    assert_eq!(
        banner_label.as_deref(),
        Some(tr("group.warning.membership_unconfirmed").as_ref()),
        "membership_unconfirmed must render its dedicated localized copy"
    );
    assert!(
        exists(cx, handle, "mls-banner-hide-0"),
        "membership_unconfirmed banner must offer Hide"
    );
    click(cx, handle, "mls-banner-hide-0");
    assert!(
        !exists(cx, handle, "mls-banner-0"),
        "clicking Hide must dismiss membership_unconfirmed banner"
    );

    // Negative control: genuinely unknown warning code parses as Unknown, is unhideable,
    // stays off the hideable banner surface, and maps to generic fallback copy.
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| {
            w.show_mls_group(context_id("g-unknown"), window, cx);
        });
    });
    advance(cx, 150);
    let unknown_codes: Vec<_> =
        with_store(cx, &shell, |s| s.mls_warnings("g-unknown").into_iter().cloned().collect());
    assert_eq!(
        unknown_codes,
        vec![ramflux_desktop_core::mls_group::WarningCode::Unknown(
            "brand_new_warning_code".to_owned()
        )],
        "unknown server code must parse as WarningCode::Unknown"
    );
    assert!(
        !unknown_codes[0].hideable(),
        "negative control: genuinely unknown warning code must remain unhideable"
    );
    assert!(
        !exists(cx, handle, "mls-banner-hide-0"),
        "negative control: unknown warning must never offer a Hide button"
    );

    drop(fake);
}

#[gpui_kit::test]
fn safe_non_video_attachment_offers_open_while_dangerous_attachment_stays_closed(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let (handle, shell) = open(cx, "s02_daily");
    advance(cx, 1000);
    show_context(cx, handle, &shell, "c-team");

    let store = store_handle(cx, &shell);
    let pdf_id = ObjectId::new("m-safe-pdf#0");
    let script_id = ObjectId::new("m-evil-sh#0");
    cx.update(|cx| {
        store.update(cx, |h, _| {
            let mock = h.mock_mut().expect("mock");
            mock.inject(
                0,
                DomainEvent::ObjectUpserted(Object {
                    id: pdf_id.clone(),
                    name: Some("report.pdf".to_owned()),
                    size: Some(2_048),
                    direction: Direction::Inbound,
                    transfer: TransferState::Complete,
                    saved_to: None,
                    preview: None,
                    mime: Some("application/pdf".to_owned()),
                    local_path: Some("/private/media/report.pdf".to_owned()),
                    playable: false,
                    safe_open: true,
                }),
            );
            mock.inject(
                0,
                DomainEvent::MomentAdded(Box::new(Moment {
                    id: MomentId::new("m-safe-pdf"),
                    context_id: ContextId::new("c-team"),
                    origin: ParticipantId::new("p-ana"),
                    at: Timestamp(9_200_000),
                    lifecycle: Lifecycle::Done,
                    order: None,
                    journal: None,
                    kind: MomentKind::Message(MessagePayload {
                        text: String::new(),
                        receipt: Receipt::default(),
                        media: vec![MediaView {
                            object_id: pdf_id.clone(),
                            name: "report.pdf".to_owned(),
                            mime: "application/pdf".to_owned(),
                            size: 2_048,
                            state: MediaState::Available,
                            thumbnail: None,
                            facts: MediaFacts::default(),
                        }],
                        ..MessagePayload::default()
                    }),
                })),
            );
            mock.inject(
                0,
                DomainEvent::ObjectUpserted(Object {
                    id: script_id.clone(),
                    name: Some("install.sh".to_owned()),
                    size: Some(128),
                    direction: Direction::Inbound,
                    transfer: TransferState::Complete,
                    saved_to: None,
                    preview: None,
                    mime: Some("application/x-sh".to_owned()),
                    local_path: Some("/private/media/install.sh".to_owned()),
                    playable: false,
                    safe_open: false,
                }),
            );
            mock.inject(
                0,
                DomainEvent::MomentAdded(Box::new(Moment {
                    id: MomentId::new("m-evil-sh"),
                    context_id: ContextId::new("c-team"),
                    origin: ParticipantId::new("p-ana"),
                    at: Timestamp(9_200_100),
                    lifecycle: Lifecycle::Done,
                    order: None,
                    journal: None,
                    kind: MomentKind::Message(MessagePayload {
                        text: String::new(),
                        receipt: Receipt::default(),
                        media: vec![MediaView {
                            object_id: script_id.clone(),
                            name: "install.sh".to_owned(),
                            mime: "application/x-sh".to_owned(),
                            size: 128,
                            state: MediaState::Available,
                            thumbnail: None,
                            facts: MediaFacts::default(),
                        }],
                        ..MessagePayload::default()
                    }),
                })),
            );
        });
    });
    advance(cx, 100);

    // Positive control: safe PDF offers Open and launches OpenObject confirmation.
    assert!(
        exists_in(cx, handle, "moment-m-safe-pdf", "message-media-open-0"),
        "safe non-video PDF must offer Open button"
    );
    click_in(cx, handle, "moment-m-safe-pdf", "message-media-open-0");
    assert!(exists(cx, handle, "confirm-accept"));
    assert!(
        cx.read(|cx| matches!(
            shell.read(cx).root().read(cx).pending_intent().map(|i| &i.kind),
            Some(IntentKind::OpenObject { object_id }) if object_id == &pdf_id
        )),
        "Open button on safe PDF must queue OpenObject intent"
    );
    click(cx, handle, "confirm-cancel");

    // Negative control: dangerous shell script must NOT offer Open button.
    assert!(
        !exists_in(cx, handle, "moment-m-evil-sh", "message-media-open-0"),
        "negative control: dangerous shell script must NOT offer Open button"
    );
}

#[gpui_kit::test]
fn blank_group_title_fallback_no_stale_preview_and_rail_messages_fits(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let path = socket_path("systemic-u1-u2-group-rail");
    let frames = frames_fixture();

    let fake = FakeBus::start(&path, move |method, _account, body| match method {
        "account.list" => Reply::Ok(base_account_list()),
        "account.status" => Reply::Ok(live_account_status(&frames)),
        "account.app_lock.state" => Reply::Ok(unlocked_app_lock()),
        "group.list" => Reply::Ok(json!({
            "groups": [
                {
                    "group_id": "g-blank-att",
                    "name": "   ",
                    "tier": 1000,
                    "members": 2,
                    "leaves": 0,
                    "agents": 0,
                    "approval": false,
                    "my_role": "owner",
                    "host_node": "node.example",
                    "push": "mentions_replies",
                    "privacy_delay": null,
                    "last_log_seq": 2,
                    "last_activity_at": 1_735_000_050_000_i64,
                    "last_post": {
                        "log_seq": 2,
                        "kind": "attachment",
                        "snippet": ""
                    },
                    "warnings": [],
                    "unread": 0,
                    "unread_mentions": 0,
                    "read_log_seq": 2
                },
                {
                    "group_id": "g-activity-only",
                    "name": "Quiet Group",
                    "tier": 1000,
                    "members": 2,
                    "leaves": 0,
                    "agents": 0,
                    "approval": false,
                    "my_role": "owner",
                    "host_node": "node.example",
                    "push": "mentions_replies",
                    "privacy_delay": null,
                    "last_log_seq": 1,
                    "last_activity_at": 1_735_000_040_000_i64,
                    "last_post": null,
                    "warnings": [],
                    "unread": 0,
                    "unread_mentions": 0,
                    "read_log_seq": 1
                }
            ],
            "cursor": null
        })),
        "group.info" => {
            let gid = body["group_id"].as_str().unwrap_or("g-blank-att");
            Reply::Ok(json!({
                "group_id": gid,
                "name": if gid == "g-blank-att" { "   " } else { "Quiet Group" },
                "tier": 1000,
                "members": 2,
                "leaves": 0,
                "agents": 0,
                "approval": false,
                "my_role": "owner",
                "host_node": "node.example",
                "push": "mentions_replies",
                "privacy_delay": null,
                "last_log_seq": 2,
                "last_activity_at": 1_735_000_050_000_i64,
                "warnings": [],
                "unread": 0,
                "unread_mentions": 0,
                "read_log_seq": 2
            }))
        }
        "group.history" => Reply::Ok(json!({
            "posts": [],
            "floor_log_seq": 0,
            "last_log_seq": 2,
            "more": false
        })),
        _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
    });
    fake.enable_stream();

    let (handle, shell) = open_at(cx, rfd_options(&path), 1280., 860.);
    wait_for(cx, "both groups listed", |cx| {
        with_store(cx, &shell, |s| {
            s.mls_group("g-blank-att").is_some() && s.mls_group("g-activity-only").is_some()
        })
    });

    // U-2: Check left rail Messages label fits cleanly inside button and rail bounds.
    let (rail, nav_btn, nav_label) = in_window(cx, handle, |window, _| {
        (
            window.find("navigation-rail").bounds(),
            window.find("nav-messages").bounds(),
            window.find("nav-messages-label").bounds(),
        )
    });
    assert!(
        nav_label.left() >= nav_btn.left() && nav_label.right() <= nav_btn.right(),
        "nav-messages-label must fit inside nav-messages button: {nav_label:?} in {nav_btn:?}"
    );
    assert!(
        nav_btn.left() >= rail.left() && nav_btn.right() <= rail.right(),
        "nav-messages button must fit inside navigation-rail: {nav_btn:?} in {rail:?}"
    );

    // U-1: In Messages list and Groups list, blank title falls back to "Unnamed group"
    // and neither attachment-only nor activity-only group renders "Latest message not loaded".
    let not_loaded = tr("conversations.preview_unavailable");
    let unnamed = tr("group.unnamed");
    assert!(
        !has_label(cx, handle, not_loaded.as_ref()),
        "MLS group with activity must never render 'Latest message not loaded'"
    );
    let projected_blank_unavailable = with_store(cx, &shell, |s| {
        let row = ramflux_desktop_core::projection::conversations::conversations(s, "", 0, 50)
            .expect("conversations page")
            .rows
            .into_iter()
            .find(|r| r.context.id == context_id("g-blank-att"))
            .expect("g-blank-att projected in Messages list");
        matches!(row.preview, ramflux_desktop_core::projection::conversations::Preview::Unavailable)
    });
    assert!(
        !projected_blank_unavailable,
        "attachment-only MLS group must not project Preview::Unavailable"
    );

    let ws = workspace(cx, &shell);
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| {
            w.navigate(WorkspaceRoute::Groups, window, cx);
            w.show_mls_group(context_id("g-blank-att"), window, cx);
        });
    });
    wait_for(cx, "unnamed group header rendered", |cx| has_label(cx, handle, unnamed.as_ref()));
    assert!(
        !has_label(cx, handle, not_loaded.as_ref()),
        "Groups route must never show 'Latest message not loaded'"
    );

    drop(fake);
}
