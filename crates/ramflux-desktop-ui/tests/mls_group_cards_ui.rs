// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! GPUI + FakeBus integration tests for native MLS group `rf-card:1.0` card
//! surface rendering (`surface_ref` + `surface_id` -> `card.session.open`).
//!
//! Covers both positive controls (Interactive Form from `group.history`, Chart
//! from live `group.event`, author + AI badge, reply-to, reactions, clean
//! group `card.session.submit` refusal handling) and negative controls
//! (`surface_ref: null` failing closed to the unsupported fallback without
//! reading raw `card_json`, refused `card.session.open` showing safe fallback
//! text without retry looping, and `post_deleted` cleaning up the surface).

mod common;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use ramflux_desktop_core::mls_group::context_id;
use ramflux_desktop_core::{CardStatus, MomentId, SurfaceId};
use ramflux_desktop_sdk::SdkConfig;
use ramflux_desktop_test::fake_bus::{FakeBus, Reply, socket_path};
use ramflux_desktop_ui::shell::{ShellOptions, SourceChoice};
use ramflux_desktop_ui::workspace::{PrefsStore, WorkspaceRoute};
use serde_json::{Value, json};

const ACCOUNT_ID: &str = "acct-main";
const ACCOUNT_ANCHOR: &str = "anchor-main";
const AGENT_ANCHOR: &str = "anchor-agent";
const GROUP_ID: &str = "g-mls-cards";

const FORM_REF: &str = "ref-group-form-1";
const REFUSED_REF: &str = "ref-group-refused-3";
const CHART_REF: &str = "ref-group-chart-4";

const FORM_FIELD_KEY: &str = "[\"input\",[],[{\"slot\":\"root\"},{\"slot\":\"child\"},{\"position\":0,\"slot\":\"children\"}]]";
const FORM_BUTTON_KEY: &str = "[\"button\",[],[{\"slot\":\"root\"},{\"slot\":\"child\"},{\"position\":1,\"slot\":\"children\"}]]";
const CHART_ROOT_KEY: &str = "[\"root\",[],[{\"slot\":\"root\"}]]";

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

fn rewrite_session(value: &mut Value, session: u64) {
    match value {
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if k == "session" {
                    *v = json!(session);
                } else {
                    rewrite_session(v, session);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|v| rewrite_session(v, session)),
        _ => {}
    }
}

fn open_batch_from_fixture(fixture: &str, session: u64) -> Value {
    let mut tree: Value = serde_json::from_str(fixture).expect("fixture json");
    rewrite_session(&mut tree, session);
    let nodes = tree["nodes"].as_array().expect("nodes array");
    let mut mutations = Vec::with_capacity(nodes.len());
    for node in nodes {
        let parent = node["parent_key"].as_str();
        let index = parent
            .and_then(|p| nodes.iter().find(|row| row["key"].as_str() == Some(p)))
            .and_then(|row| row["children"].as_array())
            .and_then(|children| children.iter().position(|child| child == &node["key"]))
            .unwrap_or(0);
        mutations.push(json!({
            "op": "upsert",
            "parent": parent,
            "index": index,
            "node": node,
        }));
    }
    json!({
        "schema": ramflux_desktop_core::MUTATIONS_SCHEMA,
        "session": session,
        "previous_version": 0,
        "version": tree["tree_version"],
        "signed_version": tree["signed_version"],
        "signed_hash": tree["signed_hash"],
        "edit_seq": tree["edit_seq"],
        "mutations": mutations,
        "host_slots": tree["host_slots"],
        "locale": tree["locale"],
        "format_locale": tree["format_locale"],
        "direction": tree["direction"],
    })
}

fn empty_edit_batch(session: u64, version: u64, edit_seq: u64, signed_hash: &str) -> Value {
    json!({
        "schema": ramflux_desktop_core::MUTATIONS_SCHEMA,
        "session": session,
        "previous_version": version.saturating_sub(1),
        "version": version,
        "signed_version": 1,
        "signed_hash": signed_hash,
        "edit_seq": edit_seq,
        "mutations": [],
        "host_slots": [],
        "locale": "en",
        "format_locale": "en",
        "direction": "ltr",
    })
}

fn group_summary() -> Value {
    json!({
        "group_id": GROUP_ID,
        "name": "Cards Group",
        "tier": 1000,
        "members": 2,
        "leaves": 0,
        "agents": 1,
        "approval": false,
        "my_role": "owner",
        "host_node": "node.example",
        "push": "mentions_replies",
        "privacy_delay": null,
        "last_log_seq": 4,
        "warnings": [],
        "unread": 0,
        "unread_mentions": 0,
        "read_log_seq": 4
    })
}

#[derive(Default)]
struct CardCallsLog {
    opened_refs: Vec<String>,
    submit_sessions: Vec<u64>,
    event_kinds: Vec<String>,
}

#[gpui_kit::test]
fn mls_group_cards_open_render_refuse_submit_and_fallback_cleanly(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let path = socket_path("mls-group-cards-ui");
    let frames: BTreeMap<String, Value> = serde_json::from_str(include_str!(
        "../../ramflux-desktop-sdk/tests/fixtures/rfd_frames.json"
    ))
    .expect("rfd_frames fixture");

    let calls = Arc::new(Mutex::new(CardCallsLog::default()));
    let calls_cb = Arc::clone(&calls);
    let next_session = Arc::new(AtomicU64::new(10));
    let form_version = Arc::new(AtomicU64::new(1));
    let form_edit_seq = Arc::new(AtomicU64::new(0));
    let form_signed_hash = {
        let v: Value =
            serde_json::from_str(include_str!("../../../card-fixtures/fixtures/form.tree.json"))
                .expect("form fixture");
        v["signed_hash"].as_str().expect("signed_hash").to_owned()
    };

    let fake = FakeBus::start(&path, move |method, _account, body| match method {
        "account.list" => Reply::Ok(json!({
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
        "group.list" => Reply::Ok(json!({
            "groups": [group_summary()],
            "cursor": null
        })),
        "group.info" => Reply::Ok(group_summary()),
        "group.members" => Reply::Ok(json!({
            "rows": [
                {
                    "anchor": ACCOUNT_ANCHOR,
                    "display": "Owner",
                    "role": "owner",
                    "ai_flag": false,
                    "devices": 1,
                    "is_me": true
                },
                {
                    "anchor": AGENT_ANCHOR,
                    "display": "Ops Bot",
                    "role": "member",
                    "ai_flag": true,
                    "devices": 1,
                    "is_me": false
                }
            ],
            "cursor": null
        })),
        "group.history" => Reply::Ok(json!({
            "posts": [
                {
                    "log_seq": 1,
                    "post_id": "p-text-1",
                    "author": {
                        "anchor": ACCOUNT_ANCHOR,
                        "display": "Owner",
                        "ai_flag": false,
                        "is_me": true
                    },
                    "appended_at": 1_735_000_000_000_i64,
                    "kind": "text",
                    "body": "Share the incident form",
                    "mentions": [],
                    "state": "sent"
                },
                {
                    "log_seq": 2,
                    "post_id": "p-card-form",
                    "author": {
                        "anchor": AGENT_ANCHOR,
                        "display": "Ops Bot",
                        "ai_flag": true,
                        "is_me": false
                    },
                    "appended_at": 1_735_000_010_000_i64,
                    "kind": "card",
                    "body": "{\"raw\":\"NEVER_PARSE_FORM_JSON\"}",
                    "surface_ref": FORM_REF,
                    "surface_id": "qa_form_1",
                    "reply_to": "p-text-1",
                    "mentions": [],
                    "reactions": [
                        { "token": "👍", "count": 1, "mine": true, "by": [ACCOUNT_ANCHOR] }
                    ],
                    "state": "sent"
                },
                {
                    "log_seq": 3,
                    "post_id": "p-card-null",
                    "author": {
                        "anchor": AGENT_ANCHOR,
                        "display": "Ops Bot",
                        "ai_flag": true,
                        "is_me": false
                    },
                    "appended_at": 1_735_000_020_000_i64,
                    "kind": "card",
                    "body": "{\"raw\":\"SHOULD_NEVER_BE_PARSED_RAW_CARD_JSON\"}",
                    "surface_ref": null,
                    "surface_id": null,
                    "mentions": [],
                    "state": "sent"
                },
                {
                    "log_seq": 4,
                    "post_id": "p-card-refused",
                    "author": {
                        "anchor": AGENT_ANCHOR,
                        "display": "Ops Bot",
                        "ai_flag": true,
                        "is_me": false
                    },
                    "appended_at": 1_735_000_030_000_i64,
                    "kind": "card",
                    "body": "{\"raw\":\"ignored\"}",
                    "surface_ref": REFUSED_REF,
                    "surface_id": "qa_refused_3",
                    "mentions": [],
                    "state": "sent"
                }
            ],
            "floor_log_seq": 1,
            "last_log_seq": 4,
            "more": false
        })),
        "card.session.open" => {
            let surface_ref = body["surface_ref"].as_str().unwrap_or_default().to_owned();
            calls_cb.lock().expect("lock").opened_refs.push(surface_ref.clone());
            match surface_ref.as_str() {
                FORM_REF => {
                    let session = next_session.fetch_add(1, Ordering::SeqCst);
                    form_version.store(1, Ordering::SeqCst);
                    form_edit_seq.store(0, Ordering::SeqCst);
                    let batch = open_batch_from_fixture(
                        include_str!("../../../card-fixtures/fixtures/form.tree.json"),
                        session,
                    );
                    Reply::Ok(json!({
                        "result": "opened",
                        "render_allowed": true,
                        "session": session,
                        "fallback_text": "Incident Form Fallback",
                        "batch": batch,
                    }))
                }
                CHART_REF => {
                    let session = next_session.fetch_add(1, Ordering::SeqCst);
                    let mut batch = open_batch_from_fixture(
                        include_str!("../../../card-fixtures/fixtures/chart.tree.json"),
                        session,
                    );
                    if let Some(mutations) = batch["mutations"].as_array_mut() {
                        for m in mutations {
                            if m["node"]["kind"] == "Chart" {
                                m["node"]["attrs"]["kind"] = json!("bar");
                            }
                        }
                    }
                    Reply::Ok(json!({
                        "result": "opened",
                        "render_allowed": true,
                        "session": session,
                        "fallback_text": "Latency Bar Chart Fallback",
                        "batch": batch,
                    }))
                }
                REFUSED_REF => Reply::Ok(json!({
                    "result": "refused",
                    "reason": "card_session_refused",
                    "render_allowed": false,
                    "fallback_text": "Safe card fallback",
                })),
                _ => Reply::Ok(json!({
                    "result": "refused",
                    "reason": "card_session_refused",
                    "render_allowed": false,
                    "fallback_text": "",
                })),
            }
        }
        "card.session.event" => {
            let session = body["session"].as_u64().unwrap_or(0);
            let kind = body["event"]["kind"].as_str().unwrap_or_default().to_owned();
            calls_cb.lock().expect("lock").event_kinds.push(kind.clone());
            let ver = form_version.fetch_add(1, Ordering::SeqCst) + 1;
            let edit_seq = form_edit_seq.fetch_add(1, Ordering::SeqCst) + 1;
            let result = if kind == "activate" { "pending_submit" } else { "edited" };
            Reply::Ok(json!({
                "result": result,
                "render_allowed": true,
                "session": session,
                "fallback_text": "Incident Form Fallback",
                "batch": empty_edit_batch(session, ver, edit_seq, &form_signed_hash),
            }))
        }
        "card.session.submit" => {
            let session = body["session"].as_u64().unwrap_or(0);
            calls_cb.lock().expect("lock").submit_sessions.push(session);
            // Exact Core 80655922cf1a MLS group refusal response.
            Reply::Ok(json!({
                "result": "refused",
                "reason": "card_session_refused",
                "render_allowed": true,
                "session": session,
                "fallback_text": "Incident Form Fallback",
            }))
        }
        "card.session.present" => Reply::Ok(json!({
            "result": "presented",
            "render_allowed": true,
            "session": body["session"],
            "fallback_text": "",
        })),
        "card.session.suspend" => Reply::Ok(json!({
            "result": "suspended",
            "render_allowed": true,
            "session": body["session"],
            "fallback_text": "",
        })),
        "card.session.dispose" => Reply::Ok(json!({
            "result": "disposed",
            "render_allowed": true,
            "session": body["session"],
            "fallback_text": "",
        })),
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

    wait_for(cx, "group listed", |cx| with_store(cx, &shell, |s| s.mls_group(GROUP_ID).is_some()));

    let ws = workspace(cx, &shell);
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| {
            w.navigate(WorkspaceRoute::Groups, window, cx);
            w.show_mls_group(context_id(GROUP_ID), window, cx);
        });
    });

    let form_moment_id = MomentId::new(format!("mls:{GROUP_ID}:2"));
    let null_moment_id = MomentId::new(format!("mls:{GROUP_ID}:3"));
    let refused_moment_id = MomentId::new(format!("mls:{GROUP_ID}:4"));
    let form_scope = format!("moment-{form_moment_id}");
    let null_scope = format!("moment-{null_moment_id}");
    let refused_scope = format!("moment-{refused_moment_id}");

    // 1. Positive control: Interactive Form card opens via card.session.open and renders natively.
    wait_for(cx, "form card opened and rendered", |cx| {
        with_store(cx, &shell, |s| {
            s.card(&SurfaceId::new(FORM_REF))
                .is_some_and(|r| r.status == CardStatus::Live && r.tree.is_some())
        }) && exists_in(cx, handle, &form_scope, "agent-card-surface")
    });
    assert!(exists_in(cx, handle, &form_scope, "moment-sender"));
    assert!(exists_in(cx, handle, &form_scope, "moment-sender-ai"));
    assert!(exists_in(cx, handle, &form_scope, "surface-reactions"));
    assert!(exists_in(cx, handle, &form_scope, &format!("card-field-{FORM_FIELD_KEY}")));
    assert!(exists_in(cx, handle, &form_scope, &format!("card-button-{FORM_BUTTON_KEY}")));

    // 2. Negative control: surface_ref == null renders safe opaque fallback and NEVER calls card.session.open.
    assert!(exists_in(cx, handle, &null_scope, "fallback-notice"));
    assert!(!exists_in(cx, handle, &null_scope, "agent-card-surface"));

    // 3. Negative control: refused card.session.open renders runtime fallback text without retry-looping.
    wait_for(cx, "refused card marked open_failed", |cx| {
        with_store(cx, &shell, |s| {
            s.surface(&refused_moment_id).is_some_and(|r| {
                r.open_failed && r.fallback_text.as_deref() == Some("Safe card fallback")
            })
        })
    });
    assert!(exists_in(cx, handle, &refused_scope, "card-fallback"));
    {
        let log = calls.lock().expect("lock");
        assert!(log.opened_refs.iter().any(|r| r == FORM_REF));
        assert_eq!(
            log.opened_refs.iter().filter(|r| r.as_str() == REFUSED_REF).count(),
            1,
            "refused open must not retry-loop"
        );
        assert!(
            !log.opened_refs.iter().any(|r| r.contains("SHOULD_NEVER_BE_PARSED") || r.is_empty()),
            "null surface_ref must never invoke card.session.open"
        );
    }

    // 4. Positive control: live group.event post with Chart card opens and renders natively.
    fake.publish(
        ACCOUNT_ID,
        "group.event",
        json!({
            "seq": 100,
            "group_id": GROUP_ID,
            "kind": "post",
            "log_seq": 5,
            "post": {
                "log_seq": 5,
                "post_id": "p-card-chart",
                "author": {
                    "anchor": AGENT_ANCHOR,
                    "display": "Ops Bot",
                    "ai_flag": true,
                    "is_me": false
                },
                "appended_at": 1_735_000_040_000_i64,
                "kind": "card",
                "body": "{\"raw\":\"NEVER_PARSE_CHART_JSON\"}",
                "surface_ref": CHART_REF,
                "surface_id": "qa_chart_4",
                "mentions": [],
                "state": "sent"
            }
        }),
    );
    let chart_moment_id = MomentId::new(format!("mls:{GROUP_ID}:5"));
    let chart_scope = format!("moment-{chart_moment_id}");
    wait_for(cx, "bar chart card opened from live group.event", |cx| {
        with_store(cx, &shell, |s| {
            s.card(&SurfaceId::new(CHART_REF)).is_some_and(|r| {
                r.status == CardStatus::Live
                    && r.tree.as_ref().and_then(|t| t.node(CHART_ROOT_KEY)).is_some_and(|n| {
                        n.kind == "Chart"
                            && n.attrs.get("kind").and_then(Value::as_str) == Some("bar")
                    })
            })
        }) && exists_in(cx, handle, &chart_scope, "agent-card-surface")
    });
    assert!(exists_in(cx, handle, &chart_scope, &format!("card-chart-toggle-{CHART_ROOT_KEY}")));

    // 5. Positive control: clicking Submit on an MLS group form surfaces Core's clean refusal
    //    without crashing or getting stuck in PendingSubmit.
    let button_id = format!("card-button-{FORM_BUTTON_KEY}");
    let click_scope = form_scope.clone();
    in_window(cx, handle, move |window, cx| {
        window.within(click_scope).click(button_id, cx);
    });
    wait_for(cx, "group card submit refused cleanly", |cx| {
        !calls.lock().expect("lock").submit_sessions.is_empty()
            && with_store(cx, &shell, |s| {
                s.card(&SurfaceId::new(FORM_REF)).is_some_and(|r| {
                    r.status == CardStatus::Live
                        && r.refusal.as_deref() == Some("card_session_refused")
                })
            })
    });
    assert!(calls.lock().expect("lock").event_kinds.iter().any(|k| k == "activate"));
    assert!(exists_in(cx, handle, &form_scope, "card-refusal"));

    // 6. Negative control: deleting a rendered card post tombstones it and drops its surface.
    fake.publish(
        ACCOUNT_ID,
        "group.event",
        json!({
            "seq": 101,
            "group_id": GROUP_ID,
            "kind": "post_deleted",
            "post_id": "p-card-chart",
            "post_log_seq": 5,
            "log_seq": 6
        }),
    );
    wait_for(cx, "deleted chart card tombstoned", |cx| {
        with_store(cx, &shell, |s| s.surface_moment(&SurfaceId::new(CHART_REF)).is_none())
            && exists_in(cx, handle, &chart_scope, "mls-service-line")
    });

    fake.shutdown();
}
