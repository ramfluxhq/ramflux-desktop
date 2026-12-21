// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! End-to-end GPUI + FakeBus integration tests for the MLS Group Agents drawer
//! (`bans.rs`) and Composer `/new` reset (`composer/mod.rs`):
//! - `agent.group.join` and `agent.group.leave` send the hosted agent's local
//!   `account_id` resolved from `account.list` `account_details`, never `agent_anchor`;
//! - `AgentGroupResult::{Failed, Joined(pending), Joined, Left}` render visible
//!   feedback in `#mls-agents-feedback` instead of being dropped;
//! - opening Group Agents automatically fetches `group.invite.list` and
//!   `group.members`, skipping revoked and expired invites even when listed first;
//! - a non-owner group admin removes an AI agent via `group.member.remove`
//!   (`ConfirmRemove`), whereas the hosted-agent owner removes via
//!   `agent.group.leave` with local `account_id`;
//! - members whose `ai_flag` is false on the roster row but remembered in
//!   `store.mls_is_ai(group_id, anchor)` still appear in Group Agents and match
//!   `@<agent> /new` in Composer.

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{TestAppContext, WindowHandle};
use ramflux_desktop_core::mls_group::{self as mls, context_id};
use ramflux_desktop_sdk::SdkConfig;
use ramflux_desktop_test::fake_bus::{FakeBus, Reply, socket_path};
use ramflux_desktop_ui::shell::{ShellOptions, SourceChoice};
use ramflux_desktop_ui::workspace::{PrefsStore, WorkspaceRoute};
use serde_json::{Value, json};

const OWNER_ID: &str = "acct-owner";
const OWNER_ANCHOR: &str = "anchor-owner";
const HOSTED_AGENT_LOCAL_ID: &str = "acct-agent-local-1";
const HOSTED_AGENT_ANCHOR: &str = "anchor-agent-hosted-1";
const JOINED_OWNED_LOCAL_ID: &str = "acct-agent-local-2";
const JOINED_OWNED_ANCHOR: &str = "anchor-agent-owned-2";
const FOREIGN_AI_ANCHOR: &str = "anchor-agent-foreign-3";
const GROUP_ID: &str = "g-agents";
const REVOKED_LINK: &str = "ramflux://group-invite/v1/revoked-link-must-not-be-used";
const EXPIRED_LINK: &str = "ramflux://group-invite/v1/expired-link-must-not-be-used";
const ACTIVE_LINK: &str = "ramflux://group-invite/v1/active-link-valid-12345";

fn offered(
    cx: &mut TestAppContext,
    handle: WindowHandle<gpui_kit::base::Root>,
    id: &str,
) -> Option<bool> {
    let id = id.to_owned();
    in_window(cx, handle, move |w, _| w.try_find(id).map(|e| e.disabled() != Some(true)))
}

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

type CallLog = Arc<Mutex<Vec<(String, Value)>>>;

fn live_mls_agents_fixture(
    cx: &mut TestAppContext,
    fail_join_code: Option<&'static str>,
    join_pending: bool,
) -> (FakeBus, CallLog, common::Opened) {
    let path = socket_path("mls-agents-ui");
    let frames: BTreeMap<String, Value> = serde_json::from_str(include_str!(
        "../../ramflux-desktop-sdk/tests/fixtures/rfd_frames.json"
    ))
    .expect("rfd_frames fixture");
    let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
    let calls_h = calls.clone();

    let fake = FakeBus::start(&path, move |method, _account, body| {
        calls_h.lock().expect("calls").push((method.to_owned(), body.clone()));
        match method {
            "account.list" => Reply::Ok(json!({
                "active_account_id": OWNER_ID,
                "accounts": [
                    { "id": OWNER_ID, "display_name": "Owner", "locked": false },
                    { "id": HOSTED_AGENT_LOCAL_ID, "display_name": "HelperOne", "locked": false },
                    { "id": JOINED_OWNED_LOCAL_ID, "display_name": "OwnedBot", "locked": false }
                ],
                "account_details": [
                    {
                        "id": OWNER_ID,
                        "local_account_id": OWNER_ID,
                        "account_anchor": OWNER_ANCHOR,
                        "kind": "human",
                        "display_name": "Owner",
                        "state": "unlocked",
                        "networking": "live",
                        "locked": false
                    },
                    {
                        "id": HOSTED_AGENT_LOCAL_ID,
                        "local_account_id": HOSTED_AGENT_LOCAL_ID,
                        "account_anchor": HOSTED_AGENT_ANCHOR,
                        "custodian_account_id": OWNER_ID,
                        "kind": "headless_ai",
                        "display_name": "HelperOne",
                        "state": "unlocked",
                        "networking": "live",
                        "locked": false
                    },
                    {
                        "id": JOINED_OWNED_LOCAL_ID,
                        "local_account_id": JOINED_OWNED_LOCAL_ID,
                        "account_anchor": JOINED_OWNED_ANCHOR,
                        "custodian_account_id": OWNER_ID,
                        "kind": "headless_ai",
                        "display_name": "OwnedBot",
                        "state": "unlocked",
                        "networking": "live",
                        "locked": false
                    }
                ]
            })),
            "account.status" => {
                let mut s = frames.get(method).cloned().unwrap_or(json!({}));
                s["networking"] = json!("live");
                s["authority_blocked"] = json!(false);
                Reply::Ok(s)
            }
            "account.app_lock.state" => Reply::Ok(json!({
                "enabled": false,
                "timeout_ms": 0,
                "state": "unlocked",
                "generation": 1
            })),
            "agent.list" => Reply::Ok(json!({
                "page": {
                    "records": [
                        {
                            "agent_anchor": HOSTED_AGENT_ANCHOR,
                            "custodian_anchor": OWNER_ANCHOR,
                            "persona": {
                                "name": "HelperOne",
                                "avatar": "preset:spark:teal",
                                "responsibility": "Helps"
                            },
                            "lifecycle": "active",
                            "access": { "dm": "owner", "group_inviters": "owner", "allowed_humans": [] },
                            "role": "named",
                            "base": { "id": "base-1" }
                        },
                        {
                            "agent_anchor": JOINED_OWNED_ANCHOR,
                            "custodian_anchor": OWNER_ANCHOR,
                            "persona": {
                                "name": "OwnedBot",
                                "avatar": "preset:spark:teal",
                                "responsibility": "Joined"
                            },
                            "lifecycle": "active",
                            "access": { "dm": "owner", "group_inviters": "owner", "allowed_humans": [] },
                            "role": "named",
                            "base": { "id": "base-2" }
                        }
                    ],
                    "journal_cursor": "c-1"
                }
            })),
            "group.list" => Reply::Ok(json!({
                "groups": [{
                    "group_id": GROUP_ID,
                    "name": "Agents Room",
                    "my_role": "admin",
                    "members": 3,
                    "agents": 2,
                    "approval": false,
                    "last_log_seq": 2,
                    "read_log_seq": 2,
                    "ready": true
                }],
                "cursor": null
            })),
            "group.info" => Reply::Ok(json!({
                "group_id": GROUP_ID,
                "name": "Agents Room",
                "my_role": "admin",
                "members": 3,
                "agents": 2,
                "approval": false,
                "last_log_seq": 2,
                "read_log_seq": 2,
                "ready": true
            })),
            "group.members" => Reply::Ok(json!({
                "rows": [
                    {
                        "anchor": OWNER_ANCHOR,
                        "display": "Owner",
                        "role": "admin",
                        "ai_flag": false,
                        "devices": 1,
                        "is_me": true
                    },
                    {
                        "anchor": JOINED_OWNED_ANCHOR,
                        "display": "OwnedBot",
                        "role": "member",
                        "ai_flag": true,
                        "devices": 1,
                        "is_me": false
                    },
                    {
                        "anchor": FOREIGN_AI_ANCHOR,
                        "display": "ForeignBot",
                        "role": "member",
                        // Intentionally false here to verify store.mls_is_ai fallback.
                        "ai_flag": false,
                        "devices": 1,
                        "is_me": false
                    }
                ],
                "cursor": null
            })),
            "group.history" => Reply::Ok(json!({
                "posts": [{
                    "log_seq": 1,
                    "post_id": "p-ai-1",
                    "kind": "text",
                    "state": "sent",
                    "body": { "text": "Hello from foreign bot" },
                    "author": {
                        "anchor": FOREIGN_AI_ANCHOR,
                        "display": "ForeignBot",
                        "ai_flag": true,
                        "is_me": false
                    }
                }],
                "floor_log_seq": 1,
                "last_log_seq": 2,
                "more": false
            })),
            "group.invite.list" => Reply::Ok(json!({
                "invites": [
                    {
                        "invite_id": "inv-revoked",
                        "link": REVOKED_LINK,
                        "expires_at": 9_999_999_999_000_i64,
                        "max_uses": 10,
                        "uses": 0,
                        "revoked": true
                    },
                    {
                        "invite_id": "inv-expired",
                        "link": EXPIRED_LINK,
                        "expires_at": 1_i64,
                        "max_uses": 10,
                        "uses": 0,
                        "revoked": false
                    },
                    {
                        "invite_id": "inv-active",
                        "link": ACTIVE_LINK,
                        "expires_at": 9_999_999_999_000_i64,
                        "max_uses": 10,
                        "uses": 0,
                        "revoked": false
                    }
                ]
            })),
            "agent.group.join" => {
                if let Some(code) = fail_join_code {
                    Reply::Refused {
                        code: "ValidationFailed",
                        message: code.to_owned(),
                        reason_code: code,
                        details: None,
                    }
                } else if join_pending {
                    Reply::Ok(json!({
                        "group_id": GROUP_ID,
                        "state": "pending",
                        "request_id": "req-join-1"
                    }))
                } else {
                    Reply::Ok(json!({
                        "group_id": GROUP_ID,
                        "state": "joined"
                    }))
                }
            }
            "agent.group.leave" => Reply::Ok(json!({ "group_id": GROUP_ID })),
            _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
        }
    });
    fake.enable_stream();

    let mut cfg = SdkConfig::new(&path);
    cfg.call_api = false;
    cfg.backup_api = false;
    let options = ShellOptions {
        source: SourceChoice::Rfd(cfg),
        scenario: String::new(),
        start_clock: true,
        wall_clock: false,
        prefs: PrefsStore::in_memory(),
        launch: ramflux_desktop_ui::launch::LaunchOptions::in_memory(),
    };
    let opened = open_at(cx, options, 1280., 960.);
    (fake, calls, opened)
}

#[gpui_kit::test]
fn group_agents_drawer_resolves_local_account_id_filters_invites_routes_non_owner_remove_and_renders_outcomes(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let (fake, calls, (handle, shell)) = live_mls_agents_fixture(cx, None, true);

    // Wait for account + group + agents + history (which records mls_is_ai for FOREIGN_AI_ANCHOR).
    wait_for(cx, "group loaded", |cx| {
        with_store(cx, &shell, |s| {
            s.mls_group(GROUP_ID).is_some()
                && s.agents().count() == 2
                && s.bound_account().is_some()
        })
    });

    let ws = workspace(cx, &shell);
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| {
            w.navigate(WorkspaceRoute::Groups, window, cx);
            w.show_mls_group(context_id(GROUP_ID), window, cx);
        });
    });
    wait_for(cx, "history loaded with ai author", |cx| {
        with_store(cx, &shell, |s| s.mls_is_ai(GROUP_ID, FOREIGN_AI_ANCHOR))
    });

    // Opening Group Agents drawer via Info -> Group agents must automatically fetch invites
    // and member roster even if the user never opened Members first.
    let invites_before =
        calls.lock().expect("calls").iter().filter(|(m, _)| m == "group.invite.list").count();
    let members_before =
        calls.lock().expect("calls").iter().filter(|(m, _)| m == "group.members").count();
    click(cx, handle, "mls-header-info");
    wait_for(cx, "mls-info-agents button", |cx| exists(cx, handle, "mls-info-agents"));
    click(cx, handle, "mls-info-agents");
    wait_for(cx, "auto-fetched invites and members on open_agents", |cx| {
        let _ = cx;
        let recorded = calls.lock().expect("calls");
        recorded.iter().filter(|(m, _)| m == "group.invite.list").count() > invites_before
            && recorded.iter().filter(|(m, _)| m == "group.members").count() > members_before
    });
    wait_for(cx, "add hosted agent button enabled", |cx| {
        offered(cx, handle, "mls-agent-add-0") == Some(true)
            && exists(cx, handle, "mls-group-agent-1")
    });

    // Both OwnedBot (ai_flag=true) and ForeignBot (ai_flag=false, mls_is_ai=true)
    // must appear in Group Agents drawer.
    assert!(exists(cx, handle, "mls-group-agent-0"));
    assert!(exists(cx, handle, "mls-group-agent-1"));

    // Clicking Add sends local `account_id` (never `agent_anchor`) and the
    // active non-revoked/non-expired invite link (never the revoked/expired first invite).
    click(cx, handle, "mls-agent-add-0");
    wait_for(cx, "agent.group.join sent", |cx| {
        let _ = cx;
        calls.lock().expect("calls").iter().any(|(m, _)| m == "agent.group.join")
    });
    {
        let recorded = calls.lock().expect("calls");
        let join_body = recorded
            .iter()
            .find(|(m, _)| m == "agent.group.join")
            .map(|(_, b)| b)
            .expect("agent.group.join call");
        assert_eq!(
            join_body["agent_id"], HOSTED_AGENT_LOCAL_ID,
            "agent.group.join must send hosted agent local account_id, never agent_anchor"
        );
        assert_ne!(join_body["agent_id"], HOSTED_AGENT_ANCHOR);
        assert_eq!(
            join_body["invite"], ACTIVE_LINK,
            "agent.group.join must skip revoked/expired invites and use active invite"
        );
    }

    // Pending join outcome must render visible feedback in #mls-agents-feedback.
    wait_for(cx, "pending join feedback", |cx| exists(cx, handle, "mls-agents-feedback"));

    // Inspect which row is OwnedBot vs ForeignBot by checking which button opens
    // ConfirmRemove (`group.member.remove`) vs calls `agent.group.leave` with local account_id.
    // BTreeMap ordering puts `anchor-agent-foreign-3` before `anchor-agent-owned-2`:
    // row 0 = ForeignBot (non-owner admin -> must open ConfirmRemove, NEVER agent.group.leave);
    // row 1 = OwnedBot (hosted owner -> calls agent.group.leave with JOINED_OWNED_LOCAL_ID).
    click(cx, handle, "mls-agent-remove-0");
    wait_for(cx, "non-owner admin remove opens ConfirmRemove", |cx| {
        exists(cx, handle, "mls-confirm-cancel")
    });
    assert!(
        !calls.lock().expect("calls").iter().any(|(m, _)| m == "agent.group.leave"),
        "non-owner admin must remove via group.member.remove confirmation, never agent.group.leave"
    );
    click(cx, handle, "mls-confirm-cancel");

    click(cx, handle, "mls-agent-remove-1");
    wait_for(cx, "owned agent leave sent", |cx| {
        let _ = cx;
        calls.lock().expect("calls").iter().any(|(m, _)| m == "agent.group.leave")
    });
    {
        let recorded = calls.lock().expect("calls");
        let leave_body = recorded
            .iter()
            .find(|(m, _)| m == "agent.group.leave")
            .map(|(_, b)| b)
            .expect("agent.group.leave call");
        assert_eq!(
            leave_body["agent_id"], JOINED_OWNED_LOCAL_ID,
            "agent.group.leave must send hosted agent local account_id, never agent_anchor"
        );
        assert_ne!(leave_body["agent_id"], JOINED_OWNED_ANCHOR);
        assert_eq!(leave_body["group_id"], GROUP_ID);
    }
    wait_for(cx, "left feedback visible", |cx| exists(cx, handle, "mls-agents-feedback"));

    // In Composer, `@ForeignBot /new` must match even though the member row had `ai_flag: false`,
    // because `store.mls_is_ai(GROUP_ID, FOREIGN_AI_ANCHOR)` is true.
    type_into(cx, handle, "composer-input", "@ForeignBot /new");
    click(cx, handle, "composer-send");
    wait_for(cx, "composer reset confirm", |cx| exists(cx, handle, "mls-confirm-cancel"));
    click(cx, handle, "mls-confirm-cancel");

    fake.shutdown();
}

#[gpui_kit::test]
fn group_agents_drawer_renders_error_banner_when_agent_group_join_fails(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let (fake, calls, (handle, shell)) =
        live_mls_agents_fixture(cx, Some("group_invite_forbidden"), false);

    wait_for(cx, "group loaded", |cx| {
        with_store(cx, &shell, |s| s.mls_group(GROUP_ID).is_some() && s.agents().count() == 2)
    });
    let ws = workspace(cx, &shell);
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| {
            w.navigate(WorkspaceRoute::Groups, window, cx);
            w.show_mls_group(context_id(GROUP_ID), window, cx);
        });
    });

    click(cx, handle, "mls-header-info");
    wait_for(cx, "mls-info-agents", |cx| exists(cx, handle, "mls-info-agents"));
    click(cx, handle, "mls-info-agents");
    wait_for(cx, "add button enabled", |cx| offered(cx, handle, "mls-agent-add-0") == Some(true));

    click(cx, handle, "mls-agent-add-0");
    wait_for(cx, "join call sent", |cx| {
        let _ = cx;
        calls.lock().expect("calls").iter().any(|(m, _)| m == "agent.group.join")
    });
    wait_for(cx, "failure feedback rendered", |cx| {
        exists(cx, handle, "mls-agents-feedback")
            && with_store(cx, &shell, |s| {
                matches!(
                    s.mls_agent_group_outcome().map(|r| &r.result),
                    Some(mls::AgentGroupResult::Failed { code }) if code == "group_invite_forbidden"
                )
            })
    });

    fake.shutdown();
}

#[gpui_kit::test]
fn in_flight_failed_join_with_no_group_id_does_not_bleed_into_another_groups_drawer(
    cx: &mut TestAppContext,
) {
    use std::sync::atomic::{AtomicBool, Ordering};

    const OTHER_GROUP_ID: &str = "g-other";
    const OTHER_ACTIVE_LINK: &str = "ramflux://group-invite/v1/other-active-link-67890";

    let _locale = locale_guard();
    let path = socket_path("mls-agents-cross-drawer");
    let frames: BTreeMap<String, Value> = serde_json::from_str(include_str!(
        "../../ramflux-desktop-sdk/tests/fixtures/rfd_frames.json"
    ))
    .expect("rfd_frames fixture");
    let join_started = Arc::new(AtomicBool::new(false));
    let join_release = Arc::new(AtomicBool::new(false));
    let join_started_h = join_started.clone();
    let join_release_h = join_release.clone();

    let fake = FakeBus::start(&path, move |method, _account, body| match method {
        "account.list" => Reply::Ok(json!({
            "active_account_id": OWNER_ID,
            "accounts": [
                { "id": OWNER_ID, "display_name": "Owner", "locked": false },
                { "id": HOSTED_AGENT_LOCAL_ID, "display_name": "HelperOne", "locked": false }
            ],
            "account_details": [
                {
                    "id": OWNER_ID,
                    "local_account_id": OWNER_ID,
                    "account_anchor": OWNER_ANCHOR,
                    "kind": "human",
                    "display_name": "Owner",
                    "state": "unlocked",
                    "networking": "live",
                    "locked": false
                },
                {
                    "id": HOSTED_AGENT_LOCAL_ID,
                    "local_account_id": HOSTED_AGENT_LOCAL_ID,
                    "account_anchor": HOSTED_AGENT_ANCHOR,
                    "custodian_account_id": OWNER_ID,
                    "kind": "headless_ai",
                    "display_name": "HelperOne",
                    "state": "unlocked",
                    "networking": "live",
                    "locked": false
                }
            ]
        })),
        "account.status" => {
            let mut s = frames.get(method).cloned().unwrap_or(json!({}));
            s["networking"] = json!("live");
            s["authority_blocked"] = json!(false);
            Reply::Ok(s)
        }
        "account.app_lock.state" => Reply::Ok(json!({
            "enabled": false,
            "timeout_ms": 0,
            "state": "unlocked",
            "generation": 1
        })),
        "agent.list" => Reply::Ok(json!({
            "page": {
                "records": [{
                    "agent_anchor": HOSTED_AGENT_ANCHOR,
                    "custodian_anchor": OWNER_ANCHOR,
                    "persona": {
                        "name": "HelperOne",
                        "avatar": "preset:spark:teal",
                        "responsibility": "Helps"
                    },
                    "lifecycle": "active",
                    "access": { "dm": "owner", "group_inviters": "owner", "allowed_humans": [] },
                    "role": "named",
                    "base": { "id": "base-1" }
                }],
                "journal_cursor": "c-1"
            }
        })),
        "group.list" => Reply::Ok(json!({
            "groups": [
                {
                    "group_id": GROUP_ID,
                    "name": "Group Alpha",
                    "my_role": "admin",
                    "members": 1,
                    "agents": 0,
                    "approval": false,
                    "last_log_seq": 1,
                    "read_log_seq": 1,
                    "ready": true
                },
                {
                    "group_id": OTHER_GROUP_ID,
                    "name": "Group Beta",
                    "my_role": "admin",
                    "members": 1,
                    "agents": 0,
                    "approval": false,
                    "last_log_seq": 1,
                    "read_log_seq": 1,
                    "ready": true
                }
            ],
            "cursor": null
        })),
        "group.info" => {
            let gid = body["group_id"].as_str().unwrap_or(GROUP_ID);
            Reply::Ok(json!({
                "group_id": gid,
                "name": if gid == OTHER_GROUP_ID { "Group Beta" } else { "Group Alpha" },
                "my_role": "admin",
                "members": 1,
                "agents": 0,
                "approval": false,
                "last_log_seq": 1,
                "read_log_seq": 1,
                "ready": true
            }))
        }
        "group.members" => Reply::Ok(json!({
            "rows": [{
                "anchor": OWNER_ANCHOR,
                "display": "Owner",
                "role": "admin",
                "ai_flag": false,
                "devices": 1,
                "is_me": true
            }],
            "cursor": null
        })),
        "group.history" => Reply::Ok(json!({
            "posts": [],
            "floor_log_seq": 1,
            "last_log_seq": 1,
            "more": false
        })),
        "group.invite.list" => {
            let link = if body["group_id"].as_str() == Some(OTHER_GROUP_ID) {
                OTHER_ACTIVE_LINK
            } else {
                ACTIVE_LINK
            };
            Reply::Ok(json!({
                "invites": [{
                    "invite_id": "inv-active",
                    "link": link,
                    "expires_at": 9_999_999_999_000_i64,
                    "max_uses": 10,
                    "uses": 0,
                    "revoked": false
                }]
            }))
        }
        "agent.group.join" => {
            join_started_h.store(true, Ordering::SeqCst);
            let limit = std::time::Instant::now() + WAIT_LIMIT;
            while !join_release_h.load(Ordering::SeqCst) && std::time::Instant::now() < limit {
                std::thread::sleep(Duration::from_millis(10));
            }
            Reply::Refused {
                code: "ValidationFailed",
                message: "group_invite_forbidden".to_owned(),
                reason_code: "group_invite_forbidden",
                details: None,
            }
        }
        _ => Reply::Ok(frames.get(method).cloned().unwrap_or(json!({}))),
    });
    fake.enable_stream();

    let mut cfg = SdkConfig::new(&path);
    cfg.call_api = false;
    cfg.backup_api = false;
    let options = ShellOptions {
        source: SourceChoice::Rfd(cfg),
        scenario: String::new(),
        start_clock: true,
        wall_clock: false,
        prefs: PrefsStore::in_memory(),
        launch: ramflux_desktop_ui::launch::LaunchOptions::in_memory(),
    };
    let (handle, shell) = open_at(cx, options, 1280., 960.);

    wait_for(cx, "both groups and hosted agent loaded", |cx| {
        with_store(cx, &shell, |s| {
            s.mls_group(GROUP_ID).is_some()
                && s.mls_group(OTHER_GROUP_ID).is_some()
                && s.agents().count() == 1
        })
    });

    // Open Group A's Agents drawer and start a join that stays in flight.
    let ws = workspace(cx, &shell);
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| {
            w.navigate(WorkspaceRoute::Groups, window, cx);
            w.show_mls_group(context_id(GROUP_ID), window, cx);
        });
    });
    click(cx, handle, "mls-header-info");
    wait_for(cx, "Group A info-agents button", |cx| exists(cx, handle, "mls-info-agents"));
    click(cx, handle, "mls-info-agents");
    wait_for(cx, "Group A add button enabled", |cx| {
        offered(cx, handle, "mls-agent-add-0") == Some(true)
    });

    click(cx, handle, "mls-agent-add-0");
    wait_for(cx, "Group A join request in flight", |cx| {
        join_started.load(Ordering::SeqCst) && exists(cx, handle, "mls-agents-pending")
    });

    // Switch to Group B and open Group B's Agents drawer while Group A's join
    // is still in flight.
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| {
            w.show_mls_group(context_id(OTHER_GROUP_ID), window, cx);
        });
    });
    click(cx, handle, "mls-header-info");
    wait_for(cx, "Group B info-agents button", |cx| exists(cx, handle, "mls-info-agents"));
    click(cx, handle, "mls-info-agents");
    wait_for(cx, "Group B add button enabled", |cx| {
        offered(cx, handle, "mls-agent-add-0") == Some(true)
    });
    assert!(
        !exists(cx, handle, "mls-agents-pending"),
        "Group A's in-flight pending indicator must not appear in Group B's drawer"
    );

    // Release Group A's failing join (produces AgentGroupOutcome with group_id: None).
    join_release.store(true, Ordering::SeqCst);
    wait_for(cx, "store records failed join with group_id: None", |cx| {
        with_store(cx, &shell, |s| {
            matches!(
                s.mls_agent_group_outcome(),
                Some(record)
                    if record.group_id.is_none()
                        && matches!(
                            &record.result,
                            mls::AgentGroupResult::Failed { code } if code == "group_invite_forbidden"
                        )
            )
        })
    });
    for _ in 0..4 {
        std::thread::sleep(Duration::from_millis(15));
        advance(cx, 50);
    }
    assert!(
        !exists(cx, handle, "mls-agents-feedback"),
        "in-flight failure with group_id: None from Group A must not bleed into Group B's drawer"
    );

    fake.shutdown();
}
