// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! End-to-end GPUI + FakeBus verification for Conversation & Message Controls:
//! 1. Anytime bidirectional `Delete for everyone` (`conversation.delete`
//!    `scope: "everyone"`) on peer-authored, agent-authored, and own 1:1 DM
//!    messages & cards (`en` and `zh-CN`), plus MLS group author & admin/owner
//!    `Delete for everyone` (`group.message.delete`) with ordinary non-admin
//!    member negative control (menu omits `Delete for everyone` on peer posts).
//! 2. Universal `👍` quick-like hover action button (`#message-like`,
//!    `#card-like-*`) + 6-emoji reactions (`["👍", "❤️", "😂", "🎉", "👀", "🔥"]`)
//!    and tap-to-toggle across text, image/media, voice note, file, sticker, and
//!    `AgentSurface` cards in 1:1 DMs and MLS groups (human & agent reactions).
//! 3. Removal of `"Unread"` (`#stack-filters`) filter pill bar in `en`
//!    and `zh-CN` while preserving per-row unread badges and left-rail unread
//!    badge totals (`#nav-messages-badge`, `#nav-groups-badge`).
//! 4. Conversation `Archive` / `Unarchive` (`conversation.archive`,
//!    `group.archive`), `Archived` view & empty state, zero
//!    auto-unarchive on inbound messages/`@mention`, zero main-rail unread
//!    leakage, 100% notification suppression (`notify::incoming::describe` /
//!    `notices` emit `0` notifications) as negative control, and mandatory 1:1
//!    incoming voice/video call ringing exception (`describe_call` +
//!    `IncomingCall::shown` + `#incoming-call` UI) for archived & hidden peers
//!    as positive control.
//! 5. `Hide conversation` (`conversation.hide`, `group.hide`) with auto-close &
//!    re-open / new-message unhide preserving 100% prior messages, contrasted
//!    against destructive `Delete conversation` (`conversation.purge`,
//!    `group.purge`) erasing the timeline and closing the active pane.

mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::*;
use gpui_kit::test::{TestEventExt as _, TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{Entity, MouseButton, TestAppContext};
use ramflux_desktop_core::mls_group::context_id as mls_context_id;
use ramflux_desktop_core::{
    CallId, ContextId, DomainEvent, EventEnvelope, MomentId, MomentKind, ParticipantId, SurfaceId,
    Timestamp,
};
use ramflux_desktop_sdk::SdkConfig;
use ramflux_desktop_test::fake_bus::{FakeBus, Reply, socket_path};
use ramflux_desktop_test::fake_calls::FakeCalls;
use ramflux_desktop_ui::Shell;
use ramflux_desktop_ui::i18n::{self, tr};
use ramflux_desktop_ui::notify::NoticeKind;
use ramflux_desktop_ui::notify::incoming::{
    Arrivals, Seen, describe as describe_message_notice, describe_call as describe_call_notice,
    notices as incoming_notices,
};
use ramflux_desktop_ui::shell::{ShellOptions, SourceChoice};
use ramflux_desktop_ui::workspace::{Conversation, IncomingCall, PrefsStore, WorkspaceRoute};
use serde_json::{Value, json};

const OWNER_ID: &str = "acct-owner";
const OWNER_ANCHOR: &str = "anchor-owner";
const OWN_DEV: &str = "dev-desktop-me";
const BOB_ANCHOR: &str = "anchor-bob";
const BOB_DEV: &str = "dev-bob";
const AGENT_ANCHOR: &str = "anchor-orbit";
const AGENT_DEV: &str = "dev-orbit";

type Handle = gpui_kit::WindowHandle<gpui_kit::base::Root>;
type CallLog = Arc<Mutex<Vec<(String, Value)>>>;

struct IsolatedStateDir(PathBuf);

impl Drop for IsolatedStateDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn wait_for(
    cx: &mut TestAppContext,
    what: &str,
    mut cond: impl FnMut(&mut TestAppContext) -> bool,
) {
    let limit = Instant::now() + WAIT_LIMIT;
    while !cond(cx) {
        assert!(Instant::now() < limit, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(15));
        advance(cx, 50);
    }
}

fn open_isolated_with_call_api(
    cx: &mut TestAppContext,
    path: &std::path::Path,
    call_api: bool,
) -> (Opened, IsolatedStateDir) {
    let state_dir = path.with_extension("state");
    let _ = std::fs::remove_dir_all(&state_dir);
    std::fs::create_dir_all(&state_dir).expect("isolated state dir");
    let mut cfg = SdkConfig::new(path);
    cfg.call_api = call_api;
    cfg.backup_api = false;
    cfg.settings_path = Some(state_dir.join("desktop-settings.json"));
    let options = ShellOptions {
        source: SourceChoice::Rfd(cfg),
        scenario: String::new(),
        start_clock: true,
        wall_clock: false,
        prefs: PrefsStore::in_memory(),
        launch: ramflux_desktop_ui::launch::LaunchOptions::in_memory(),
    };
    let opened = open_sized(cx, options, 1100.);
    cx.update(|cx| i18n::select_locale("en", cx));
    cx.run_until_parked();
    (opened, IsolatedStateDir(state_dir))
}

fn frames_fixture() -> BTreeMap<String, Value> {
    serde_json::from_str(include_str!("../../ramflux-desktop-sdk/tests/fixtures/rfd_frames.json"))
        .expect("rfd_frames fixture")
}

fn base_account_list() -> Value {
    json!({
        "active_account_id": OWNER_ID,
        "accounts": [{ "id": OWNER_ID, "display_name": "Owner", "locked": false }],
        "account_details": [{
            "id": OWNER_ID,
            "local_account_id": OWNER_ID,
            "principal_id": OWNER_ANCHOR,
            "account_anchor": OWNER_ANCHOR,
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
    s["local_account_id"] = json!(OWNER_ID);
    s["principal_id"] = json!(OWNER_ANCHOR);
    s["principal_commitment"] = json!(OWNER_ANCHOR);
    s["device_id"] = json!(OWN_DEV);
    s["networking"] = json!("live");
    s["authority_blocked"] = json!(false);
    s["local_device_is_primary"] = json!(false);
    s
}

fn base_devices() -> Value {
    json!({
        "principal_id": OWNER_ANCHOR,
        "local_device_id": OWN_DEV,
        "devices": [
            {
                "device_id": "dev-phone-primary",
                "label": "Owner Phone",
                "is_local": false,
                "is_primary": true,
                "device_epoch": 1
            },
            {
                "device_id": OWN_DEV,
                "label": "Desktop Mac",
                "is_local": true,
                "is_primary": false,
                "device_epoch": 2
            }
        ]
    })
}

fn unlocked_app_lock() -> Value {
    json!({
        "enabled": false,
        "timeout_ms": 0,
        "state": "unlocked",
        "generation": 1
    })
}

fn navigate(cx: &mut TestAppContext, handle: Handle, shell: &Entity<Shell>, route: WorkspaceRoute) {
    let ws = workspace(cx, shell);
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.navigate(route, window, cx));
    });
}

fn field(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<Conversation> {
    let ws = workspace(cx, shell);
    cx.update(|cx| ws.read(cx).conversation().clone())
}

fn focus_row(cx: &mut TestAppContext, handle: Handle, field: &Entity<Conversation>, id: &str) {
    let id = MomentId::new(id);
    cx.update(|cx| field.update(cx, |f, cx| f.focus_moment(&id, cx)));
    cx.run_until_parked();
    in_window(cx, handle, |_, _| {});
}

fn click_menu_label(cx: &mut TestAppContext, handle: Handle, label: &str) {
    let label = label.to_owned();
    in_window(cx, handle, move |w, cx| {
        let center = w.find_by_label(&label).bounds().center();
        w.pointer_move(center, None, cx);
        w.pointer_down(center, MouseButton::Left, cx);
        w.pointer_up(center, MouseButton::Left, cx);
    });
}

fn right_click_id(cx: &mut TestAppContext, handle: Handle, id: &str) {
    let id = id.to_owned();
    in_window(cx, handle, move |w, cx| {
        w.right_click(id, cx);
    });
}

fn confirm_summary_and_detail(
    cx: &mut TestAppContext,
    shell: &Entity<Shell>,
) -> Option<(String, Option<String>, String, bool)> {
    cx.update(|cx| {
        let strip = shell.read(cx).root().read(cx).confirm_strip().read(cx);
        let req = strip.request()?;
        Some((
            req.summary().to_string(),
            req.detail().map(ToString::to_string),
            req.accept_label().to_string(),
            req.is_destructive(),
        ))
    })
}

#[gpui_kit::test]
fn dm_and_mls_everyone_delete_and_universal_reactions_across_all_message_kinds_ui(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    i18n::set_locale("en");

    assert_eq!(
        ramflux_desktop_ui::emoji::QUICK_REACTIONS,
        &[
            "\u{1f44d}",
            "\u{2764}\u{fe0f}",
            "\u{1f602}",
            "\u{1f62e}",
            "\u{1f622}",
            "\u{1f64f}",
            "\u{1f389}",
        ],
        "QUICK_REACTIONS must equal the canonical 7-emoji WA/TG reaction bar"
    );

    let path = socket_path("cmc-delete-react-ui");
    let frames = frames_fixture();
    let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
    let calls_cb = Arc::clone(&calls);

    let dm_rows = vec![
        json!({
            "id": "w-peer-text",
            "state": "content",
            "kind": "message",
            "is_own": false,
            "author": { "device_id": BOB_DEV },
            "text": "Bob peer text message",
            "hlc_ms": 1_766_500_001_000_u64,
            "journal_sequence": 1,
            "delivery_state": "delivered",
            "reactions": []
        }),
        json!({
            "id": "w-own-text",
            "state": "content",
            "kind": "message",
            "is_own": true,
            "author": { "device_id": OWN_DEV },
            "text": "My own DM message",
            "hlc_ms": 1_766_500_002_000_u64,
            "journal_sequence": 2,
            "delivery_state": "delivered",
            "reactions": []
        }),
        json!({
            "id": "w-peer-image",
            "state": "content",
            "kind": "message",
            "is_own": false,
            "author": { "device_id": BOB_DEV },
            "text": "",
            "content": {
                "message": {
                    "media": [{
                        "file_name": "photo.png",
                        "mime_type": "image/png",
                        "size": 2048
                    }]
                }
            },
            "hlc_ms": 1_766_500_003_000_u64,
            "journal_sequence": 3,
            "delivery_state": "delivered",
            "reactions": []
        }),
        json!({
            "id": "w-peer-voice",
            "state": "content",
            "kind": "message",
            "is_own": false,
            "author": { "device_id": BOB_DEV },
            "text": "",
            "voice_note": {
                "duration_ms": 4_200,
                "waveform": [18, 42, 65, 31],
                "mime_type": "audio/ogg",
                "size": 4096
            },
            "content": {
                "message": {
                    "media": [{
                        "file_name": "voice.ogg",
                        "mime_type": "audio/ogg",
                        "size": 4096,
                        "voice_note": true
                    }]
                }
            },
            "hlc_ms": 1_766_500_004_000_u64,
            "journal_sequence": 4,
            "delivery_state": "delivered",
            "reactions": []
        }),
        json!({
            "id": "w-peer-file",
            "state": "content",
            "kind": "message",
            "is_own": false,
            "author": { "device_id": BOB_DEV },
            "text": "",
            "content": {
                "message": {
                    "media": [{
                        "file_name": "spec.pdf",
                        "mime_type": "application/pdf",
                        "size": 8192
                    }]
                }
            },
            "hlc_ms": 1_766_500_005_000_u64,
            "journal_sequence": 5,
            "delivery_state": "delivered",
            "reactions": []
        }),
        json!({
            "id": "w-peer-sticker",
            "state": "content",
            "kind": "message",
            "is_own": false,
            "author": { "device_id": BOB_DEV },
            "text": "",
            "content": {
                "message": {
                    "media": [{
                        "file_name": "party.webp",
                        "mime_type": "image/webp",
                        "size": 1024,
                        "sticker": true,
                        "emoji_alt": "\u{1f389}"
                    }]
                }
            },
            "hlc_ms": 1_766_500_006_000_u64,
            "journal_sequence": 6,
            "delivery_state": "delivered",
            "reactions": [
                { "token": "\u{1f389}", "count": 2, "mine": false, "by": [BOB_ANCHOR, AGENT_ANCHOR] }
            ]
        }),
        json!({
            "id": "w-agent-card",
            "state": "content",
            "kind": "surface",
            "surface_ref": "surf-bob-1",
            "surface_id": "surf-bob-1",
            "is_own": false,
            "author": { "device_id": AGENT_DEV },
            "hlc_ms": 1_766_500_007_000_u64,
            "journal_sequence": 7,
            "delivery_state": "delivered",
            "reactions": [
                { "token": "\u{1f440}", "count": 1, "mine": false, "by": [AGENT_ANCHOR] }
            ]
        }),
    ];
    let dm_rows_cb = Arc::new(Mutex::new(dm_rows));
    let dm_rows_read = Arc::clone(&dm_rows_cb);

    let fake = FakeBus::start(&path, move |method, _account, body| {
        calls_cb.lock().expect("calls").push((method.to_owned(), body.clone()));
        match method {
            "account.list" => Reply::Ok(base_account_list()),
            "account.status" => Reply::Ok(live_account_status(&frames)),
            "account.app_lock.state" => Reply::Ok(unlocked_app_lock()),
            "device.list" => Reply::Ok(base_devices()),
            "mcp.approval.list" | "agent.approval.list" => {
                Reply::Ok(json!({ "approvals": [], "next_cursor": null }))
            }
            "identity.directory" => Reply::Ok(json!({
                "identities": [
                    {
                        "id": BOB_ANCHOR,
                        "principal_id": BOB_ANCHOR,
                        "principal_commitment": "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE",
                        "contact_identity_commitment": "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE",
                        "display_name": "Bob",
                        "kind": "human",
                        "is_self": false,
                        "devices": [{
                            "id": BOB_DEV,
                            "device_id": BOB_DEV,
                            "verified_at": 1_790_000_000,
                            "target_delivery_id": "target-bob",
                            "signing_public_key": "key-bob"
                        }]
                    },
                    {
                        "id": AGENT_ANCHOR,
                        "principal_id": AGENT_ANCHOR,
                        "principal_commitment": "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI",
                        "contact_identity_commitment": "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI",
                        "display_name": "Orbit",
                        "kind": "agent",
                        "ai_flag": true,
                        "is_self": false,
                        "devices": [{
                            "id": AGENT_DEV,
                            "device_id": AGENT_DEV,
                            "verified_at": 1_790_000_000,
                            "target_delivery_id": "target-orbit",
                            "signing_public_key": "key-orbit"
                        }]
                    }
                ],
                "next_cursor": null
            })),
            "contact.list" => Reply::Ok(json!({
                "contacts": [
                    {
                        "link_id": "l-bob",
                        "requester_id": OWNER_ANCHOR,
                        "target_id": BOB_ANCHOR,
                        "state": "accepted",
                        "blocked": false
                    },
                    {
                        "link_id": "l-orbit",
                        "requester_id": OWNER_ANCHOR,
                        "target_id": AGENT_ANCHOR,
                        "state": "accepted",
                        "blocked": false
                    }
                ]
            })),
            "conversation.directory" => Reply::Ok(json!({
                "conversations": [{
                    "id": "c-bob",
                    "kind": "direct",
                    "title": "Bob",
                    "last_activity": 1_766_500_007,
                    "unread_count": 0,
                    "is_unread": false,
                    "archived": false,
                    "hidden": false,
                    "muted": false,
                    "participants": [BOB_ANCHOR, OWNER_ANCHOR],
                    "self_principal_id": OWNER_ANCHOR,
                    "direct_route": {
                        "recipient_principal_commitment": "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE",
                        "recipient_device_ids": [BOB_DEV],
                        "target_delivery_id": "target-bob",
                        "federation": null
                    }
                }],
                "next_cursor": null
            })),
            "surface.list" => {
                if body["conversation_id"] == "c-bob" {
                    Reply::Ok(json!({
                        "surfaces": [{
                            "surface_ref": "surf-bob-1",
                            "version": 1,
                            "surface_hash": "hash-surf-bob-1",
                            "closed": false,
                            "out_of_sync": false
                        }],
                        "next_cursor": null
                    }))
                } else {
                    Reply::Ok(json!({ "surfaces": [], "next_cursor": null }))
                }
            }
            "surface.get" => Reply::Ok(json!({
                "surface_ref": "surf-bob-1",
                "conversation_id": "c-bob",
                "author_principal_id": AGENT_ANCHOR,
                "surface_id": "surf-bob-1",
                "version": 1,
                "surface_hash": "hash-surf-bob-1",
                "closed": false,
                "out_of_sync": false,
                "posted_at": 1_766_500_007,
                "updated_at": 1_766_500_007,
                "snapshot": {
                    "fallbackText": "Agent status card",
                    "actions": []
                }
            })),
            "message.read" => {
                let rows = dm_rows_read.lock().expect("rows").clone();
                if body.get("after_sequence").is_some() {
                    Reply::Ok(json!({
                        "schema": "ramflux.message.read_model.v1",
                        "conversation_id": "c-bob",
                        "changes": [],
                        "next_after": rows.len(),
                        "more": false,
                        "snapshot_sequence": rows.len()
                    }))
                } else {
                    let mut newest_first = rows;
                    newest_first.reverse();
                    Reply::Ok(json!({
                        "schema": "ramflux.message.read_model.v1",
                        "conversation_id": "c-bob",
                        "messages": newest_first,
                        "next_before": null,
                        "snapshot_sequence": newest_first.len()
                    }))
                }
            }
            "conversation.send.pending" => Reply::Ok(json!({ "sends": [] })),
            "attachment.transfer.list" => Reply::Ok(json!({ "transfers": [] })),
            "conversation.react" => Reply::Ok(json!({ "accepted": true })),
            "conversation.delete" => Reply::Ok(json!({ "deleted": true })),
            "group.list" => Reply::Ok(json!({
                "groups": [
                    {
                        "group_id": "g-admin",
                        "name": "Admin Council",
                        "tier": 1000,
                        "members": 3,
                        "agents": 1,
                        "approval": false,
                        "my_role": "admin",
                        "host_node": "vd2-rf.sylvode.org:8443",
                        "push": "all",
                        "last_log_seq": 12,
                        "read_log_seq": 12,
                        "unread": 0,
                        "unread_mentions": 0,
                        "last_activity_at": 1_766_500_010_000_i64,
                        "roster_ready": true,
                        "archived": false,
                        "hidden": false
                    },
                    {
                        "group_id": "g-member",
                        "name": "Town Square",
                        "tier": 1000,
                        "members": 3,
                        "agents": 1,
                        "approval": false,
                        "my_role": "member",
                        "host_node": "vd2-rf.sylvode.org:8443",
                        "push": "all",
                        "last_log_seq": 22,
                        "read_log_seq": 22,
                        "unread": 0,
                        "unread_mentions": 0,
                        "last_activity_at": 1_766_500_020_000_i64,
                        "roster_ready": true,
                        "archived": false,
                        "hidden": false
                    }
                ],
                "next_cursor": null
            })),
            "group.info" => {
                let gid = body["group_id"].as_str().unwrap_or("g-admin");
                let role = if gid == "g-admin" { "admin" } else { "member" };
                let name = if gid == "g-admin" { "Admin Council" } else { "Town Square" };
                Reply::Ok(json!({
                    "group_id": gid,
                    "name": name,
                    "tier": 1000,
                    "members": 3,
                    "agents": 1,
                    "approval": false,
                    "my_role": role,
                    "host_node": "vd2-rf.sylvode.org:8443",
                    "push": "all",
                    "last_log_seq": 22,
                    "read_log_seq": 22,
                    "unread": 0,
                    "unread_mentions": 0,
                    "roster_ready": true,
                    "archived": false,
                    "hidden": false
                }))
            }
            "group.members" => Reply::Ok(json!({
                "rows": [
                    { "anchor": OWNER_ANCHOR, "display": "Owner", "role": "member", "ai_flag": false, "devices": 1, "is_me": true },
                    { "anchor": BOB_ANCHOR, "display": "Bob", "role": "owner", "ai_flag": false, "devices": 1, "is_me": false },
                    { "anchor": AGENT_ANCHOR, "display": "Orbit", "role": "member", "ai_flag": true, "devices": 1, "is_me": false }
                ],
                "cursor": null
            })),
            "group.history" => {
                let gid = body["group_id"].as_str().unwrap_or("g-admin");
                let base = if gid == "g-admin" { 10_u64 } else { 20_u64 };
                Reply::Ok(json!({
                    "posts": [
                        {
                            "log_seq": base,
                            "post_id": format!("{gid}-own"),
                            "kind": "text",
                            "state": "visible",
                            "body": "My own group post",
                            "revision": 0,
                            "appended_at": 1_766_500_010_000_i64,
                            "author": { "anchor": OWNER_ANCHOR, "display": "Owner", "ai_flag": false, "is_me": true },
                            "reactions": [],
                            "mentions": []
                        },
                        {
                            "log_seq": base + 1,
                            "post_id": format!("{gid}-peer"),
                            "kind": "text",
                            "state": "visible",
                            "body": "Bob's group post",
                            "revision": 0,
                            "appended_at": 1_766_500_011_000_i64,
                            "author": { "anchor": BOB_ANCHOR, "display": "Bob", "ai_flag": false, "is_me": false },
                            "reactions": [
                                { "token": "\u{2764}\u{fe0f}", "count": 1, "mine": false, "by": [AGENT_ANCHOR] }
                            ],
                            "mentions": []
                        },
                        {
                            "log_seq": base + 2,
                            "post_id": format!("{gid}-agent"),
                            "kind": "text",
                            "state": "visible",
                            "body": "Orbit agent group summary",
                            "revision": 0,
                            "appended_at": 1_766_500_012_000_i64,
                            "author": { "anchor": AGENT_ANCHOR, "display": "Orbit", "ai_flag": true, "is_me": false },
                            "reactions": [],
                            "mentions": []
                        }
                    ],
                    "floor_log_seq": base,
                    "last_log_seq": base + 2,
                    "more": false
                }))
            }
            "group.mark_read" => Reply::Ok(json!({
                "group_id": body["group_id"],
                "read_log_seq": body["log_seq"],
                "unread": 0,
                "unread_mentions": 0
            })),
            "group.message.react" => Reply::Ok(json!({ "accepted": true })),
            "group.message.delete" => Reply::Ok(json!({ "deleted": true })),
            other => Reply::Ok(frames.get(other).cloned().unwrap_or(json!({}))),
        }
    });
    fake.enable_stream();

    let ((handle, shell), _state_dir) = open_isolated_with_call_api(cx, &path, false);
    wait_for(cx, "c-bob context hydrated in directory", |cx| {
        with_store(cx, &shell, |s| s.context(&ContextId::new("c-bob")).is_some())
    });
    show_context(cx, handle, &shell, "c-bob");
    wait_for(cx, "c-bob messages and surface card hydrated via real SDK pipeline", |cx| {
        with_store(cx, &shell, |s| {
            s.context_moments(&ContextId::new("c-bob")).count() >= 7
                && s.surface_moment(&SurfaceId::new("surf-bob-1")).is_some()
        })
    });

    let conv = field(cx, &shell);

    // 1. WA/TG floating reaction pill (`#message-react-trigger` -> `#reaction-quick-pill`)
    //    across ALL 1:1 DM message kinds: text, image/media, voice note, file, sticker,
    //    AND `#card-react-trigger-*` on `AgentSurface`!
    for wire_id in ["w-peer-text", "w-peer-image", "w-peer-voice", "w-peer-file", "w-peer-sticker"]
    {
        let moment_key = format!("msg:c-bob:{wire_id}");
        let row_scope = format!("moment-{moment_key}");
        focus_row(cx, handle, &conv, &moment_key);
        assert!(
            exists_in(cx, handle, &row_scope, "message-react-trigger"),
            "#message-react-trigger must render on {wire_id}"
        );
        click_in(cx, handle, &row_scope, "message-react-trigger");
        assert!(
            exists(cx, handle, "reaction-quick-pill") && exists(cx, handle, "reaction-quick-more"),
            "floating stadium pill + [+] button must open on {wire_id}"
        );
        click(cx, handle, "reaction-quick-\u{1f44d}");
        wait_for(cx, &format!("quick-react add on {wire_id}"), |_| {
            calls.lock().expect("calls").iter().any(|(m, b)| {
                m == "conversation.react"
                    && b["conversation_id"] == "c-bob"
                    && b["message_id"] == wire_id
                    && b["token"] == "\u{1f44d}"
                    && b["remove"] == false
            })
        });
    }

    // Second selection of `👍` in the reaction pill toggles removal (`remove: true`).
    focus_row(cx, handle, &conv, "msg:c-bob:w-peer-text");
    click_in(cx, handle, "moment-msg:c-bob:w-peer-text", "message-react-trigger");
    click(cx, handle, "reaction-quick-\u{1f44d}");
    wait_for(cx, "quick-react toggle remove on w-peer-text", |_| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "conversation.react"
                && b["conversation_id"] == "c-bob"
                && b["message_id"] == "w-peer-text"
                && b["token"] == "\u{1f44d}"
                && b["remove"] == true
        })
    });

    // Tap rendered sticker reaction chip (`🎉` from human + agent) -> adds local reaction.
    focus_row(cx, handle, &conv, "msg:c-bob:w-peer-sticker");
    click_in(cx, handle, "moment-msg:c-bob:w-peer-sticker", "message-reaction-\u{1f389}");
    wait_for(cx, "sticker reaction pill toggle", |_| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "conversation.react"
                && b["message_id"] == "w-peer-sticker"
                && b["token"] == "\u{1f389}"
                && b["remove"] == false
        })
    });

    // Floating reaction trigger (`#card-react-trigger-*`) and rendered reaction pill (`#surface-reaction-*`)
    // on the agent-authored `AgentSurface` card!
    let surf_moment = with_store(cx, &shell, |s| {
        s.surface_moment(&SurfaceId::new("surf-bob-1")).expect("surf moment").clone()
    });
    let card_react_static: &'static str =
        Box::leak(format!("card-react-trigger-{}", surf_moment.as_str()).into_boxed_str());
    focus_row(cx, handle, &conv, surf_moment.as_str());
    click(cx, handle, card_react_static);
    click(cx, handle, "reaction-quick-\u{1f44d}");
    wait_for(cx, "surface card quick-react dispatched", |_| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "conversation.react"
                && b["conversation_id"] == "c-bob"
                && b["message_id"] == "w-agent-card"
                && b["token"] == "\u{1f44d}"
                && b["remove"] == false
        })
    });

    let surf_row_scope = format!("moment-{}", surf_moment.as_str());
    click_in(cx, handle, &surf_row_scope, "surface-reaction-\u{1f440}");
    wait_for(cx, "surface card reaction pill toggle dispatched", |_| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "conversation.react"
                && b["message_id"] == "w-agent-card"
                && b["token"] == "\u{1f440}"
                && b["remove"] == false
        })
    });

    // 2. Anytime Bidirectional 1:1 DM `Delete for everyone` on PEER-authored message
    //    (verify in `zh-CN` too: `scope: "everyone"`),
    //    plus `Delete for me` (`scope: "local"`).
    cx.update(|cx| i18n::select_locale("zh-CN", cx));
    cx.run_until_parked();
    assert_eq!(tr("message_ui.delete_everyone").as_ref(), "\u{53cc}\u{5411}\u{5220}\u{9664}");
    assert_eq!(
        tr("confirm.message.delete_everyone").as_ref(),
        "\u{53cc}\u{5411}\u{5220}\u{9664}\u{6b64}\u{6d88}\u{606f}\u{ff1f}"
    );

    focus_row(cx, handle, &conv, "msg:c-bob:w-peer-text");
    click_in(cx, handle, "moment-msg:c-bob:w-peer-text", "message-menu");
    assert!(
        has_label(cx, handle, "\u{53cc}\u{5411}\u{5220}\u{9664}")
            && has_label(cx, handle, "\u{4ec5}\u{4e3a}\u{6211}\u{5220}\u{9664}"),
        "peer-authored 1:1 DM menu in zh-CN must offer both Everyone and Local delete"
    );
    click_menu_label(cx, handle, "\u{53cc}\u{5411}\u{5220}\u{9664}");
    wait_for(cx, "confirm strip opens for peer DM everyone delete", |cx| {
        exists(cx, handle, "confirm-accept")
            && confirm_summary_and_detail(cx, &shell).is_some_and(
                |(summary, detail, accept, destructive)| {
                    summary == "\u{53cc}\u{5411}\u{5220}\u{9664}\u{6b64}\u{6d88}\u{606f}\u{ff1f}"
                        && detail.is_some()
                        && accept == "\u{53cc}\u{5411}\u{5220}\u{9664}"
                        && destructive
                },
            )
    });
    tap_confirm(cx, handle);
    wait_for(cx, "conversation.delete scope=everyone dispatched on peer message", |_| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "conversation.delete"
                && b["conversation_id"] == "c-bob"
                && b["message_id"] == "w-peer-text"
                && b["scope"] == "everyone"
        })
    });

    // Switch back to `en` and test `Delete for me` (`scope: "local"`) on peer voice note
    // and `Delete for everyone` on own DM message and agent surface card.
    cx.update(|cx| i18n::select_locale("en", cx));
    cx.run_until_parked();

    focus_row(cx, handle, &conv, "msg:c-bob:w-peer-voice");
    click_in(cx, handle, "moment-msg:c-bob:w-peer-voice", "message-menu");
    click_menu_label(cx, handle, "Delete for me");
    wait_for(cx, "confirm strip opens for local delete", |cx| exists(cx, handle, "confirm-accept"));
    tap_confirm(cx, handle);
    wait_for(cx, "conversation.delete scope=local dispatched on peer voice note", |_| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "conversation.delete"
                && b["conversation_id"] == "c-bob"
                && b["message_id"] == "w-peer-voice"
                && b["scope"] == "local"
        })
    });

    focus_row(cx, handle, &conv, "msg:c-bob:w-own-text");
    click_in(cx, handle, "moment-msg:c-bob:w-own-text", "message-menu");
    click_menu_label(cx, handle, "Delete for everyone");
    wait_for(cx, "English confirm strip opens for own DM everyone delete", |cx| {
        exists(cx, handle, "confirm-accept")
            && confirm_summary_and_detail(cx, &shell).is_some_and(
                |(summary, detail, accept, destructive)| {
                    summary == "Delete message for everyone?"
                        && detail.as_deref()
                            == Some(
                                "This permanently removes the message and any attachments for both sides.",
                            )
                        && accept == "Delete for everyone"
                        && destructive
                },
            )
    });
    tap_confirm(cx, handle);
    wait_for(cx, "conversation.delete scope=everyone dispatched on own message", |_| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "conversation.delete"
                && b["conversation_id"] == "c-bob"
                && b["message_id"] == "w-own-text"
                && b["scope"] == "everyone"
        })
    });

    let dm_card_menu_static: &'static str =
        Box::leak(format!("dm-card-menu-{}", surf_moment.as_str()).into_boxed_str());
    focus_row(cx, handle, &conv, surf_moment.as_str());
    click(cx, handle, dm_card_menu_static);
    click_menu_label(cx, handle, "Delete for everyone");
    wait_for(cx, "confirm strip opens for agent DM surface card everyone delete", |cx| {
        exists(cx, handle, "confirm-accept")
    });
    tap_confirm(cx, handle);
    wait_for(cx, "conversation.delete scope=everyone dispatched on agent surface card", |_| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "conversation.delete"
                && b["conversation_id"] == "c-bob"
                && b["message_id"] == "w-agent-card"
                && b["scope"] == "everyone"
        })
    });

    // 3. MLS Group Admin vs Non-Admin Member Delete & Decoupled Reactions:
    navigate(cx, handle, &shell, WorkspaceRoute::Groups);
    let ws = workspace(cx, &shell);

    // 3a. Open `g-admin` (`my_role == "admin"`): admin CAN delete peer's post & agent's post!
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.show_mls_group(mls_context_id("g-admin"), window, cx));
    });
    wait_for(cx, "g-admin history loaded", |cx| {
        with_store(cx, &shell, |s| s.mls_timeline("g-admin").is_some_and(|tl| tl.loaded))
    });

    focus_row(cx, handle, &conv, "mls:g-admin:11");
    click_in(cx, handle, "moment-mls:g-admin:11", "message-menu");
    assert!(
        has_label(cx, handle, "Delete for everyone"),
        "MLS group admin must see 'Delete for everyone' on another member's post"
    );
    click_menu_label(cx, handle, "Delete for everyone");
    wait_for(cx, "MLS delete confirm dialog opens", |cx| exists(cx, handle, "mls-confirm-ok"));
    click(cx, handle, "mls-confirm-ok");
    wait_for(cx, "group.message.delete dispatched by admin for peer post", |_| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "group.message.delete"
                && b["group_id"] == "g-admin"
                && b["post_id"] == "g-admin-peer"
        })
    });

    focus_row(cx, handle, &conv, "mls:g-admin:12");
    click_in(cx, handle, "moment-mls:g-admin:12", "message-menu");
    click_menu_label(cx, handle, "Delete for everyone");
    wait_for(cx, "MLS delete confirm dialog opens for agent post", |cx| {
        exists(cx, handle, "mls-confirm-ok")
    });
    click(cx, handle, "mls-confirm-ok");
    wait_for(cx, "group.message.delete dispatched by admin for agent post", |_| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "group.message.delete"
                && b["group_id"] == "g-admin"
                && b["post_id"] == "g-admin-agent"
        })
    });

    // 3b. Negative control + decoupled reactions in `g-member` (`my_role == "member"`):
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.show_mls_group(mls_context_id("g-member"), window, cx));
    });
    wait_for(cx, "g-member history loaded", |cx| {
        with_store(cx, &shell, |s| s.mls_timeline("g-member").is_some_and(|tl| tl.loaded))
    });

    // Non-admin member viewing Bob's post (`mls:g-member:21`):
    // - `#message-react-trigger` -> `#reaction-quick-👍` works (`group.message.react` with `"👍"`)!
    // - Rendered `❤️` reaction chip (authored by agent Orbit) toggles (`group.message.react`)!
    // - `#message-menu` offers `#menu-reaction-pill` at the top, while `"Delete for everyone"` is COMPLETELY ABSENT!
    focus_row(cx, handle, &conv, "mls:g-member:21");
    click_in(cx, handle, "moment-mls:g-member:21", "message-react-trigger");
    click(cx, handle, "reaction-quick-\u{1f44d}");
    wait_for(cx, "non-admin quick-react on peer MLS post", |_| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "group.message.react"
                && b["group_id"] == "g-member"
                && b["post_id"] == "g-member-peer"
                && b["token"] == "\u{1f44d}"
                && !b.get("remove").and_then(Value::as_bool).unwrap_or(false)
        })
    });

    click_in(cx, handle, "moment-mls:g-member:21", "message-reaction-\u{2764}\u{fe0f}");
    wait_for(cx, "non-admin reaction pill toggle on peer MLS post", |_| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "group.message.react"
                && b["group_id"] == "g-member"
                && b["post_id"] == "g-member-peer"
                && b["token"] == "\u{2764}\u{fe0f}"
        })
    });

    click_in(cx, handle, "moment-mls:g-member:21", "message-menu");
    assert!(
        exists(cx, handle, "menu-reaction-pill") && exists(cx, handle, "menu-reaction-more"),
        "non-admin MLS member must see top-of-menu WA/TG reaction pill on peer post"
    );
    assert!(
        !has_label(cx, handle, "Delete for everyone"),
        "NEGATIVE CONTROL: non-admin MLS member must NOT see 'Delete for everyone' on peer post"
    );
    in_window(cx, handle, |w, cx| w.press("escape", cx));

    // Positive control in `g-member`: non-admin member viewing their OWN post (`mls:g-member:20`)
    // DOES see `"Delete for everyone"`!
    focus_row(cx, handle, &conv, "mls:g-member:20");
    click_in(cx, handle, "moment-mls:g-member:20", "message-menu");
    assert!(
        has_label(cx, handle, "Delete for everyone"),
        "non-admin MLS member must still see 'Delete for everyone' on their own post"
    );
    in_window(cx, handle, |w, cx| w.press("escape", cx));
}

#[gpui_kit::test]
fn unread_filter_removed_and_archive_suppresses_messages_while_1to1_calls_still_ring_ui(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    i18n::set_locale("en");

    let path = socket_path("cmc-archive-call-ui");
    let frames = frames_fixture();
    let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
    let calls_cb = Arc::clone(&calls);

    let fake_calls = Arc::new(FakeCalls::new("127.0.0.1:1"));
    fake_calls.conversation("c-ana", BOB_ANCHOR);
    let fake_calls_cb = Arc::clone(&fake_calls);

    let dm_archived = Arc::new(AtomicBool::new(false));
    let dm_archived_cb = Arc::clone(&dm_archived);
    let group_archived = Arc::new(AtomicBool::new(false));
    let group_archived_cb = Arc::clone(&group_archived);

    let dm_messages = Arc::new(Mutex::new(vec![json!({
        "id": "m-ana-1",
        "state": "content",
        "kind": "message",
        "is_own": false,
        "author": { "device_id": BOB_DEV },
        "text": "Initial unread from Ana",
        "hlc_ms": 1_766_600_001_000_u64,
        "journal_sequence": 1,
        "delivery_state": "delivered",
        "reactions": []
    })]));
    let dm_messages_cb = Arc::clone(&dm_messages);

    let fake = FakeBus::start(&path, move |method, account, body| {
        calls_cb.lock().expect("calls").push((method.to_owned(), body.clone()));
        if let Some(reply) = fake_calls_cb.handle(method, account, body) {
            return reply;
        }
        match method {
            "account.list" => Reply::Ok(base_account_list()),
            "account.status" => Reply::Ok(live_account_status(&frames)),
            "account.app_lock.state" => Reply::Ok(unlocked_app_lock()),
            "device.list" => Reply::Ok(base_devices()),
            "mcp.approval.list" | "agent.approval.list" => {
                Reply::Ok(json!({ "approvals": [], "next_cursor": null }))
            }
            "identity.directory" => Reply::Ok(json!({
                "identities": [{
                    "id": BOB_ANCHOR,
                    "principal_id": BOB_ANCHOR,
                    "principal_commitment": "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE",
                    "contact_identity_commitment": "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE",
                    "display_name": "Ana",
                    "kind": "human",
                    "is_self": false,
                    "devices": [{
                        "id": BOB_DEV,
                        "device_id": BOB_DEV,
                        "verified_at": 1_790_000_000,
                        "target_delivery_id": "target-ana",
                        "signing_public_key": "key-ana"
                    }]
                }],
                "next_cursor": null
            })),
            "contact.list" => Reply::Ok(json!({
                "contacts": [{
                    "link_id": "l-ana",
                    "requester_id": OWNER_ANCHOR,
                    "target_id": BOB_ANCHOR,
                    "state": "accepted",
                    "blocked": false
                }]
            })),
            "conversation.directory" => Reply::Ok(json!({
                "conversations": [
                    {
                        "id": "c-ana",
                        "kind": "direct",
                        "title": "Ana",
                        "last_activity": 1_766_600_001,
                        "unread_count": 3,
                        "is_unread": true,
                        "archived": dm_archived_cb.load(Ordering::SeqCst),
                        "hidden": false,
                        "muted": false,
                        "participants": [BOB_ANCHOR, OWNER_ANCHOR],
                        "self_principal_id": OWNER_ANCHOR
                    },
                    {
                        "id": "c-quiet",
                        "kind": "direct",
                        "title": "Quiet Chat",
                        "last_activity": 1_766_600_000,
                        "unread_count": 0,
                        "is_unread": false,
                        "archived": false,
                        "hidden": false,
                        "muted": false,
                        "participants": [OWNER_ANCHOR],
                        "self_principal_id": OWNER_ANCHOR
                    }
                ],
                "next_cursor": null
            })),
            "message.read" => {
                let cid = body["conversation_id"].as_str().unwrap_or("c-ana");
                let rows = if cid == "c-ana" {
                    dm_messages_cb.lock().expect("dm_messages").clone()
                } else {
                    vec![]
                };
                if body.get("after_sequence").is_some() {
                    Reply::Ok(json!({
                        "schema": "ramflux.message.read_model.v1",
                        "conversation_id": cid,
                        "changes": rows,
                        "next_after": rows.len(),
                        "more": false,
                        "snapshot_sequence": rows.len()
                    }))
                } else {
                    let mut newest_first = rows;
                    newest_first.reverse();
                    Reply::Ok(json!({
                        "schema": "ramflux.message.read_model.v1",
                        "conversation_id": cid,
                        "messages": newest_first,
                        "next_before": null,
                        "snapshot_sequence": newest_first.len()
                    }))
                }
            }
            "conversation.archive" => {
                let arch = body["archived"].as_bool().unwrap_or(false);
                dm_archived_cb.store(arch, Ordering::SeqCst);
                Reply::Ok(json!({ "conversation_id": body["conversation_id"], "archived": arch }))
            }
            "group.list" => Reply::Ok(json!({
                "groups": [{
                    "group_id": "g-team",
                    "name": "Core Team",
                    "tier": 1000,
                    "members": 4,
                    "agents": 0,
                    "approval": false,
                    "my_role": "member",
                    "host_node": "vd2-rf.sylvode.org:8443",
                    "push": "all",
                    "last_log_seq": 5,
                    "read_log_seq": 3,
                    "unread": 2,
                    "unread_mentions": 1,
                    "last_activity_at": 1_766_600_005_000_i64,
                    "roster_ready": true,
                    "archived": group_archived_cb.load(Ordering::SeqCst),
                    "hidden": false
                }],
                "next_cursor": null
            })),
            "group.archive" => {
                let arch = body["archived"].as_bool().unwrap_or(false);
                group_archived_cb.store(arch, Ordering::SeqCst);
                Reply::Ok(json!({ "group_id": body["group_id"], "archived": arch }))
            }
            "group.history" => Reply::Ok(json!({
                "posts": [{
                    "log_seq": 5,
                    "post_id": "p-team-5",
                    "kind": "text",
                    "state": "visible",
                    "body": "Initial team post",
                    "revision": 0,
                    "appended_at": 1_766_600_005_000_i64,
                    "author": { "anchor": BOB_ANCHOR, "display": "Ana", "ai_flag": false, "is_me": false },
                    "reactions": [],
                    "mentions": []
                }],
                "floor_log_seq": 5,
                "last_log_seq": 5,
                "more": false
            })),
            "conversation.send.pending" => Reply::Ok(json!({ "sends": [] })),
            "attachment.transfer.list" => Reply::Ok(json!({ "transfers": [] })),
            other => Reply::Ok(frames.get(other).cloned().unwrap_or(json!({}))),
        }
    });
    fake.enable_stream();

    let ((handle, shell), _state_dir) = open_isolated_with_call_api(cx, &path, true);
    wait_for(cx, "c-ana and g-team hydrated with unread counts", |cx| {
        with_store(cx, &shell, |s| {
            s.context(&ContextId::new("c-ana")).is_some_and(|c| c.unread == 3)
                && s.mls_group("g-team").is_some_and(|g| g.unread == 2)
        })
    });

    // Switch active focus to `c-quiet` so `c-ana` keeps its unread count of 3.
    show_context(cx, handle, &shell, "c-quiet");

    // 1. Verify `#stack-filters` / `"Unread"` filter pills are completely
    //    absent in both `en` and `zh-CN`, while per-row unread badges and left-rail
    //    unread badge totals (`#nav-messages-badge`, `#nav-groups-badge`) work!
    for locale in ["en", "zh-CN"] {
        cx.update(|cx| i18n::select_locale(locale, cx));
        cx.run_until_parked();
        assert!(!exists(cx, handle, "stack-filters"), "stack-filters must be removed ({locale})");
        assert!(
            !exists(cx, handle, "stack-filter-all") && !exists(cx, handle, "stack-filter-unread"),
            "filter chips must be removed ({locale})"
        );
        assert!(
            !has_label(cx, handle, "Unread") && !has_label(cx, handle, "\u{672a}\u{8bfb}"),
            "Unread filter pill caption must be absent ({locale})"
        );
        assert!(
            exists(cx, handle, "nav-messages-badge") && exists(cx, handle, "nav-groups-badge"),
            "left-rail unread badges must remain rendered ({locale})"
        );
    }
    cx.update(|cx| i18n::select_locale("en", cx));
    cx.run_until_parked();

    // 2. Empty Archived view state before archiving any conversation:
    assert!(
        !exists(cx, handle, "archived-entry"),
        "no archived-entry row when archived_count == 0"
    );
    click(cx, handle, "stack-archived-toggle");
    wait_for(cx, "archived empty state shown", |cx| {
        exists(cx, handle, "archived-empty-state")
            && has_label(cx, handle, "No archived conversations")
    });
    click(cx, handle, "archived-back");
    wait_for(cx, "returned to primary Messages stack", |cx| {
        !exists(cx, handle, "archived-empty-state") && exists(cx, handle, "stack-row-c-ana")
    });

    // 3. Right-click `c-ana` -> `Archive` (`conversation.archive`), and switch to Groups
    //    -> right-click `mls:g-team` -> `Archive` (`group.archive`).
    right_click_id(cx, handle, "stack-row-c-ana");
    click_menu_label(cx, handle, "Archive");
    wait_for(cx, "conversation.archive dispatched and c-ana moved out of primary stack", |cx| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "conversation.archive" && b["conversation_id"] == "c-ana" && b["archived"] == true
        }) && !exists(cx, handle, "stack-row-c-ana")
            && exists(cx, handle, "archived-entry")
    });

    navigate(cx, handle, &shell, WorkspaceRoute::Groups);
    wait_for(cx, "g-team row visible in Groups list", |cx| {
        exists(cx, handle, "mls-group-row-mls:g-team")
    });
    // Open `g-team` briefly so its MLS timeline is active in Store (preserving unread=2 on FakeBus).
    let ws = workspace(cx, &shell);
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.show_mls_group(mls_context_id("g-team"), window, cx));
    });
    wait_for(cx, "g-team timeline loaded", |cx| {
        with_store(cx, &shell, |s| s.mls_timeline("g-team").is_some_and(|tl| tl.loaded))
    });
    right_click_id(cx, handle, "mls-group-row-mls:g-team");
    click_menu_label(cx, handle, "Archive");
    wait_for(cx, "group.archive dispatched and g-team moved out of primary Groups list", |cx| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "group.archive" && b["group_id"] == "g-team" && b["archived"] == true
        }) && !exists(cx, handle, "mls-group-row-mls:g-team")
    });

    // Both unread threads are now archived -> left-rail unread badges MUST drop to 0!
    navigate(cx, handle, &shell, WorkspaceRoute::Messages);
    wait_for(cx, "main rail unread badges cleared to 0 for archived threads", |cx| {
        !exists(cx, handle, "nav-messages-badge") && !exists(cx, handle, "nav-groups-badge")
    });

    // Open `Archived` (in `zh-CN`) via `#archived-entry` -> both `c-ana` and `mls:g-team`
    // appear inside the unified Archived list!
    cx.update(|cx| i18n::select_locale("zh-CN", cx));
    cx.run_until_parked();
    click(cx, handle, "archived-entry");
    wait_for(cx, "Archived view lists both archived DM and archived MLS group", |cx| {
        has_label(cx, handle, "\u{5df2}\u{5f52}\u{6863}")
            && exists(cx, handle, "stack-row-c-ana")
            && exists(cx, handle, "stack-row-mls:g-team")
    });
    click(cx, handle, "archived-back");
    cx.update(|cx| i18n::select_locale("en", cx));
    cx.run_until_parked();

    // 4. Inbound message on archived 1:1 DM AND inbound `@mention` post on archived MLS group:
    //    - Thread MUST stay archived (`!exists("stack-row-c-ana")`).
    //    - Main rail unread badges MUST stay `0` (`!exists("nav-messages-badge")`).
    //    - `notify::incoming::describe` and `notices` MUST emit `0` notifications!
    dm_messages.lock().expect("dm_messages").push(json!({
        "id": "m-ana-while-archived",
        "state": "content",
        "kind": "message",
        "is_own": false,
        "author": { "device_id": BOB_DEV },
        "text": "Ping while archived!",
        "hlc_ms": 1_766_600_050_000_u64,
        "journal_sequence": 2,
        "delivery_state": "delivered",
        "reactions": []
    }));
    fake.publish(
        OWNER_ID,
        "message.received",
        json!({
            "message": {
                "id": "m-ana-while-archived",
                "conversation_id": "c-ana",
                "deleted": false
            }
        }),
    );
    fake.publish(
        OWNER_ID,
        "group.event",
        json!({
            "kind": "post",
            "group_id": "g-team",
            "unread": 3,
            "unread_mentions": 2,
            "post": {
                "log_seq": 6,
                "post_id": "p-team-6",
                "kind": "text",
                "state": "visible",
                "body": "@Owner urgent mention while archived",
                "appended_at": 1_766_600_060_000_i64,
                "author": {
                    "anchor": BOB_ANCHOR,
                    "display": "Ana",
                    "ai_flag": false,
                    "is_me": false
                },
                "mentions": [OWNER_ANCHOR]
            }
        }),
    );
    wait_for(cx, "archived DM message and archived MLS mention post applied", |cx| {
        with_store(cx, &shell, |s| {
            s.moment(&MomentId::new("msg:c-ana:m-ana-while-archived")).is_some()
                && s.moment(&MomentId::new("mls:g-team:6")).is_some()
        })
    });

    assert!(
        !exists(cx, handle, "stack-row-c-ana")
            && !exists(cx, handle, "nav-messages-badge")
            && !exists(cx, handle, "nav-groups-badge"),
        "inbound messages and @mentions must NEVER auto-unarchive or increment main rail badges"
    );

    // Negative control + sensitivity proof on `notify::incoming`:
    with_store(cx, &shell, |s| {
        assert!(
            s.context(&ContextId::new("c-ana")).expect("c-ana").archived
                && s.mls_group("g-team").expect("g-team").archived,
            "both threads remain archived"
        );
        assert_eq!(
            describe_message_notice(s, &MomentId::new("msg:c-ana:m-ana-while-archived")),
            None,
            "NEGATIVE CONTROL: archived 1:1 DM message must emit 0 notifications"
        );
        assert_eq!(
            describe_message_notice(s, &MomentId::new("mls:g-team:6")),
            None,
            "NEGATIVE CONTROL: archived MLS @mention post must emit 0 notifications"
        );

        let mut seen = Seen::default();
        let _ = incoming_notices(s, &mut seen, true, &Arrivals::default(), Instant::now());
        let mut arrived = Arrivals::default();
        arrived.announced.insert(MomentId::new("msg:c-ana:m-ana-while-archived"), 999);
        arrived.announced.insert(MomentId::new("mls:g-team:6"), 1000);
        assert!(
            incoming_notices(s, &mut seen, true, &arrived, Instant::now()).is_empty(),
            "incoming_notices batch must offer 0 candidates for archived threads"
        );

        // Sensitivity counterexample: unarchiving a cloned store immediately allows
        // `describe_message_notice` to return `Some(NoticeKind::Message)`!
        let mut unarchived_clone = s.clone();
        unarchived_clone
            .apply(&EventEnvelope::new(
                90_001,
                Timestamp(1_766_600_070),
                DomainEvent::ContextSettingsChanged {
                    context_id: ContextId::new("c-ana"),
                    pinned: None,
                    muted: None,
                    disappearing: None,
                    archived: Some(false),
                    hidden: None,
                },
            ))
            .expect("unarchive clone");
        assert!(
            matches!(
                describe_message_notice(
                    &unarchived_clone,
                    &MomentId::new("msg:c-ana:m-ana-while-archived")
                ),
                Some(ref n) if n.kind == NoticeKind::Message
            ),
            "sensitivity proof: unarchiving the exact same message immediately produces a Notice"
        );
    });

    // 5. MANDATORY 1:1 PRIVATE CALL EXCEPTION (POSITIVE CONTROL):
    //    Incoming 1:1 video/voice call via real `FakeCalls::incoming_video` + `call.changed`
    //    from the archived (and also hidden!) peer `c-ana` MUST NOT be suppressed:
    //    `describe_call` returns `Some(NoticeKind::Call)`, `IncomingCall::shown(store)`
    //    returns `Some`, and GPUI renders `#incoming-call` with `#incoming-call-name`!
    let call_id = fake_calls.incoming_video(OWNER_ID, "c-ana", true);
    fake.publish(OWNER_ID, "call.changed", fake_calls.row(&call_id).expect("incoming call row"));
    wait_for(cx, "incoming call from archived 1:1 peer c-ana projected via SDK", |cx| {
        with_store(cx, &shell, |s| s.call(&CallId::new(&call_id)).is_some())
    });

    with_store(cx, &shell, |s| {
        assert!(s.context(&ContextId::new("c-ana")).expect("c-ana").archived);
        let call_moment_id = s
            .context_moments(&ContextId::new("c-ana"))
            .find(|m| matches!(&m.kind, MomentKind::Call(p) if p.call_id.as_str() == call_id))
            .expect("call moment projected in c-ana")
            .id
            .clone();
        let notice = describe_call_notice(s, &call_moment_id)
            .expect("archived 1:1 incoming call MUST notify");
        assert_eq!(notice.kind, NoticeKind::Call);
        assert_eq!(notice.sender.as_deref(), Some("Ana"));
        assert_eq!(
            IncomingCall::shown(s).map(|c| c.id.as_str()),
            Some(call_id.as_str()),
            "IncomingCall::shown must surface incoming 1:1 call from archived peer"
        );

        // Also verify when the 1:1 conversation is `hidden == true`: call STILL rings!
        let mut hidden_clone = s.clone();
        hidden_clone
            .apply(&EventEnvelope::new(
                90_002,
                Timestamp(1_766_600_081),
                DomainEvent::ContextSettingsChanged {
                    context_id: ContextId::new("c-ana"),
                    pinned: None,
                    muted: None,
                    disappearing: None,
                    archived: Some(false),
                    hidden: Some(true),
                },
            ))
            .expect("hide clone");
        assert!(
            describe_call_notice(&hidden_clone, &call_moment_id).is_some()
                && IncomingCall::shown(&hidden_clone).is_some(),
            "hidden 1:1 peer incoming call MUST ALSO ring"
        );
    });

    wait_for(cx, "live GPUI incoming call banner rendered for archived 1:1 peer", |cx| {
        exists(cx, handle, "incoming-call-name") && exists(cx, handle, "incoming-decline")
    });

    // End the call cleanly, then unarchive `c-ana` from the Archived view -> returns
    // to primary list and restores rail badge!
    fake_calls.peer_hangs_up(&call_id);
    fake.publish(OWNER_ID, "call.changed", fake_calls.row(&call_id).expect("ended call row"));

    click(cx, handle, "archived-entry");
    wait_for(cx, "c-ana visible in Archived view", |cx| exists(cx, handle, "stack-row-c-ana"));
    right_click_id(cx, handle, "stack-row-c-ana");
    click_menu_label(cx, handle, "Unarchive");
    wait_for(cx, "conversation.archive(false) restores c-ana and rail badge", |cx| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "conversation.archive" && b["conversation_id"] == "c-ana" && b["archived"] == false
        }) && exists(cx, handle, "nav-messages-badge")
    });
}

#[gpui_kit::test]
fn hide_conversation_preserves_history_while_delete_conversation_purges_timeline_ui(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    i18n::set_locale("en");

    let path = socket_path("cmc-hide-purge-ui");
    let frames = frames_fixture();
    let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
    let calls_cb = Arc::clone(&calls);

    let dm_hidden = Arc::new(AtomicBool::new(false));
    let dm_hidden_cb = Arc::clone(&dm_hidden);
    let dm_purged = Arc::new(AtomicBool::new(false));
    let dm_purged_cb = Arc::clone(&dm_purged);
    let group_hidden = Arc::new(AtomicBool::new(false));
    let group_hidden_cb = Arc::clone(&group_hidden);
    let group_purged = Arc::new(AtomicBool::new(false));
    let group_purged_cb = Arc::clone(&group_purged);

    let fake = FakeBus::start(&path, move |method, _account, body| {
        calls_cb.lock().expect("calls").push((method.to_owned(), body.clone()));
        match method {
            "account.list" => Reply::Ok(base_account_list()),
            "account.status" => Reply::Ok(live_account_status(&frames)),
            "account.app_lock.state" => Reply::Ok(unlocked_app_lock()),
            "device.list" => Reply::Ok(base_devices()),
            "mcp.approval.list" | "agent.approval.list" => {
                Reply::Ok(json!({ "approvals": [], "next_cursor": null }))
            }
            "identity.directory" => Reply::Ok(json!({
                "identities": [{
                    "id": BOB_ANCHOR,
                    "principal_id": BOB_ANCHOR,
                    "principal_commitment": "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE",
                    "contact_identity_commitment": "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE",
                    "display_name": "Bob",
                    "kind": "human",
                    "is_self": false,
                    "devices": [{
                        "id": BOB_DEV,
                        "device_id": BOB_DEV,
                        "verified_at": 1_790_000_000,
                        "target_delivery_id": "target-bob",
                        "signing_public_key": "key-bob"
                    }]
                }],
                "next_cursor": null
            })),
            "contact.list" => Reply::Ok(json!({
                "contacts": [{
                    "link_id": "l-bob",
                    "requester_id": OWNER_ANCHOR,
                    "target_id": BOB_ANCHOR,
                    "state": "accepted",
                    "blocked": false
                }]
            })),
            "conversation.directory" => Reply::Ok(json!({
                "conversations": [{
                    "id": "c-bob",
                    "kind": "direct",
                    "title": "Bob",
                    "last_activity": 1_766_700_002,
                    "unread_count": 0,
                    "is_unread": false,
                    "archived": false,
                    "hidden": dm_hidden_cb.load(Ordering::SeqCst) || dm_purged_cb.load(Ordering::SeqCst),
                    "muted": false,
                    "participants": [BOB_ANCHOR, OWNER_ANCHOR],
                    "self_principal_id": OWNER_ANCHOR
                }],
                "next_cursor": null
            })),
            "message.read" => {
                let rows = if dm_purged_cb.load(Ordering::SeqCst) {
                    vec![]
                } else {
                    vec![
                        json!({
                            "id": "m-keep-2",
                            "state": "content",
                            "kind": "message",
                            "is_own": true,
                            "author": { "device_id": OWN_DEV },
                            "text": "Second preserved message",
                            "hlc_ms": 1_766_700_002_000_u64,
                            "journal_sequence": 2,
                            "delivery_state": "delivered",
                            "reactions": []
                        }),
                        json!({
                            "id": "m-keep-1",
                            "state": "content",
                            "kind": "message",
                            "is_own": false,
                            "author": { "device_id": BOB_DEV },
                            "text": "First preserved message",
                            "hlc_ms": 1_766_700_001_000_u64,
                            "journal_sequence": 1,
                            "delivery_state": "delivered",
                            "reactions": []
                        }),
                    ]
                };
                if body.get("after_sequence").is_some() {
                    Reply::Ok(json!({
                        "schema": "ramflux.message.read_model.v1",
                        "conversation_id": "c-bob",
                        "changes": [],
                        "next_after": rows.len(),
                        "more": false,
                        "snapshot_sequence": rows.len()
                    }))
                } else {
                    Reply::Ok(json!({
                        "schema": "ramflux.message.read_model.v1",
                        "conversation_id": "c-bob",
                        "messages": rows,
                        "next_before": null,
                        "snapshot_sequence": rows.len()
                    }))
                }
            }
            "conversation.hide" => {
                let h = body["hidden"].as_bool().unwrap_or(true);
                dm_hidden_cb.store(h, Ordering::SeqCst);
                Reply::Ok(json!({ "conversation_id": body["conversation_id"], "hidden": h }))
            }
            "conversation.purge" => {
                dm_purged_cb.store(true, Ordering::SeqCst);
                Reply::Ok(json!({
                    "conversation_id": body["conversation_id"],
                    "purged": true,
                    "deleted_messages": 2
                }))
            }
            "group.list" => Reply::Ok(json!({
                "groups": [{
                    "group_id": "g-ops",
                    "name": "Ops Room",
                    "tier": 1000,
                    "members": 2,
                    "agents": 0,
                    "approval": false,
                    "my_role": "owner",
                    "host_node": "vd2-rf.sylvode.org:8443",
                    "push": "all",
                    "last_log_seq": 2,
                    "read_log_seq": 2,
                    "unread": 0,
                    "unread_mentions": 0,
                    "last_activity_at": 1_766_700_005_000_i64,
                    "roster_ready": true,
                    "archived": false,
                    "hidden": group_hidden_cb.load(Ordering::SeqCst) || group_purged_cb.load(Ordering::SeqCst)
                }],
                "next_cursor": null
            })),
            "group.history" => {
                let posts = if group_purged_cb.load(Ordering::SeqCst) {
                    vec![]
                } else {
                    vec![json!({
                        "log_seq": 2,
                        "post_id": "p-ops-2",
                        "kind": "text",
                        "state": "visible",
                        "body": "Ops deployment checklist",
                        "revision": 0,
                        "appended_at": 1_766_700_005_000_i64,
                        "author": { "anchor": OWNER_ANCHOR, "display": "Owner", "ai_flag": false, "is_me": true },
                        "reactions": [],
                        "mentions": []
                    })]
                };
                Reply::Ok(json!({
                    "posts": posts,
                    "floor_log_seq": 2,
                    "last_log_seq": 2,
                    "more": false
                }))
            }
            "group.hide" => {
                let h = body["hidden"].as_bool().unwrap_or(true);
                group_hidden_cb.store(h, Ordering::SeqCst);
                Reply::Ok(json!({ "group_id": body["group_id"], "hidden": h }))
            }
            "group.purge" => {
                group_purged_cb.store(true, Ordering::SeqCst);
                Reply::Ok(json!({ "group_id": body["group_id"], "purged": true }))
            }
            "conversation.send.pending" => Reply::Ok(json!({ "sends": [] })),
            "attachment.transfer.list" => Reply::Ok(json!({ "transfers": [] })),
            other => Reply::Ok(frames.get(other).cloned().unwrap_or(json!({}))),
        }
    });
    fake.enable_stream();

    let ((handle, shell), _state_dir) = open_isolated_with_call_api(cx, &path, false);
    wait_for(cx, "c-bob context hydrated in directory", |cx| {
        with_store(cx, &shell, |s| s.context(&ContextId::new("c-bob")).is_some())
    });
    show_context(cx, handle, &shell, "c-bob");
    wait_for(cx, "c-bob hydrated with 2 messages", |cx| {
        with_store(cx, &shell, |s| s.context_moments(&ContextId::new("c-bob")).count() == 2)
    });

    // 1. Right-click `c-bob` -> `Hide conversation` (`conversation.hide` `hidden: true`):
    //    - Immediate action (no confirm dialog)
    //    - Row disappears from list AND active pane deselects (`conversation.context_id == None`)
    //    - 100% of historical messages remain intact in `Store`!
    right_click_id(cx, handle, "stack-row-c-bob");
    click_menu_label(cx, handle, "Hide conversation");
    wait_for(cx, "conversation.hide(true) hides row and closes active pane", |cx| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "conversation.hide" && b["conversation_id"] == "c-bob" && b["hidden"] == true
        }) && !exists(cx, handle, "stack-row-c-bob")
            && !exists(cx, handle, "moment-msg:c-bob:m-keep-1")
    });
    with_store(cx, &shell, |s| {
        assert!(s.context(&ContextId::new("c-bob")).expect("c-bob").hidden);
        assert_eq!(
            s.context_moments(&ContextId::new("c-bob")).count(),
            2,
            "Hide conversation must keep 100% of cached messages intact"
        );
    });

    // 2. Re-open conversation with Bob (`open_conversation_with` / Contacts `StartConversation`):
    //    - Dispatches `conversation.hide` with `hidden: false`
    //    - Row `stack-row-c-bob` reappears in `ContextStack`
    //    - Both historical messages render intact in the timeline!
    let ws = workspace(cx, &shell);
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.open_conversation_with(ParticipantId::new(BOB_ANCHOR), window, cx));
    });
    wait_for(
        cx,
        "re-opening hidden contact sends hidden:false and restores row + messages",
        |cx| {
            calls.lock().expect("calls").iter().any(|(m, b)| {
                m == "conversation.hide" && b["conversation_id"] == "c-bob" && b["hidden"] == false
            }) && exists(cx, handle, "stack-row-c-bob")
                && exists(cx, handle, "moment-msg:c-bob:m-keep-1")
                && exists(cx, handle, "moment-msg:c-bob:m-keep-2")
        },
    );

    // 3. Destructive `Delete conversation` (`conversation.purge`) in `zh-CN` & `en`:
    //    - First cancel confirmation (negative control: `0` `conversation.purge` calls, messages intact).
    //    - Then confirm -> dispatches `conversation.purge`, closes active pane, removes row, and
    //      erases 100% of cached moments & bodies!
    cx.update(|cx| i18n::select_locale("zh-CN", cx));
    cx.run_until_parked();
    right_click_id(cx, handle, "stack-row-c-bob");
    click_menu_label(cx, handle, "\u{5220}\u{9664}\u{4f1a}\u{8bdd}");
    wait_for(cx, "Delete conversation confirm strip opens in zh-CN", |cx| {
        exists(cx, handle, "confirm-accept")
            && confirm_summary_and_detail(cx, &shell).is_some_and(
                |(summary, detail, accept, destructive)| {
                    summary == "\u{5220}\u{9664}\u{6b64}\u{4f1a}\u{8bdd}\u{ff1f}"
                        && detail.is_some()
                        && accept == "\u{5220}\u{9664}\u{4f1a}\u{8bdd}"
                        && destructive
                },
            )
    });
    click(cx, handle, "confirm-cancel");
    wait_for(cx, "confirm strip dismissed on cancel", |cx| !exists(cx, handle, "confirm-accept"));
    assert!(
        !calls.lock().expect("calls").iter().any(|(m, _)| m == "conversation.purge"),
        "NEGATIVE CONTROL: cancelling Delete conversation must send 0 conversation.purge RPCs"
    );
    assert_eq!(
        with_store(cx, &shell, |s| s.context_moments(&ContextId::new("c-bob")).count()),
        2,
        "cancelling Delete conversation must leave all messages intact"
    );

    cx.update(|cx| i18n::select_locale("en", cx));
    cx.run_until_parked();
    right_click_id(cx, handle, "stack-row-c-bob");
    click_menu_label(cx, handle, "Delete conversation");
    wait_for(cx, "Delete conversation confirm strip opens in English", |cx| {
        exists(cx, handle, "confirm-accept")
            && confirm_summary_and_detail(cx, &shell).is_some_and(
                |(summary, detail, accept, destructive)| {
                    summary == "Delete conversation?"
                        && detail.as_deref()
                            == Some(
                                "All messages and downloaded media in this conversation will be permanently erased on this device.",
                            )
                        && accept == "Delete conversation"
                        && destructive
                },
            )
    });
    tap_confirm(cx, handle);
    wait_for(cx, "conversation.purge dispatched, row removed, timeline cleared", |cx| {
        calls
            .lock()
            .expect("calls")
            .iter()
            .any(|(m, b)| m == "conversation.purge" && b["conversation_id"] == "c-bob")
            && !exists(cx, handle, "stack-row-c-bob")
            && with_store(cx, &shell, |s| s.context_moments(&ContextId::new("c-bob")).count() == 0)
    });
    with_store(cx, &shell, |s| {
        assert_eq!(s.body(&MomentId::new("msg:c-bob:m-keep-1")), None);
        assert_eq!(s.body(&MomentId::new("msg:c-bob:m-keep-2")), None);
    });

    // 4. MLS Group `Hide conversation` -> re-open -> `Delete conversation` (`group.purge`):
    navigate(cx, handle, &shell, WorkspaceRoute::Groups);
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.show_mls_group(mls_context_id("g-ops"), window, cx));
    });
    wait_for(cx, "g-ops history loaded", |cx| {
        with_store(cx, &shell, |s| s.mls_timeline("g-ops").is_some_and(|tl| tl.loaded))
    });

    right_click_id(cx, handle, "mls-group-row-mls:g-ops");
    click_menu_label(cx, handle, "Hide conversation");
    wait_for(cx, "group.hide(true) hides MLS group row", |cx| {
        calls
            .lock()
            .expect("calls")
            .iter()
            .any(|(m, b)| m == "group.hide" && b["group_id"] == "g-ops" && b["hidden"] == true)
            && !exists(cx, handle, "mls-group-row-mls:g-ops")
    });
    assert!(
        with_store(cx, &shell, |s| s.mls_timeline("g-ops").is_some_and(|tl| tl.loaded)),
        "hiding MLS group must preserve cached MLS timeline"
    );

    // Re-opening `g-ops` sends `group.hide` (`hidden: false`) and restores the row with history!
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.show_mls_group(mls_context_id("g-ops"), window, cx));
    });
    wait_for(cx, "re-opening MLS group sends group.hide(false) and restores row", |cx| {
        calls
            .lock()
            .expect("calls")
            .iter()
            .any(|(m, b)| m == "group.hide" && b["group_id"] == "g-ops" && b["hidden"] == false)
            && exists(cx, handle, "mls-group-row-mls:g-ops")
    });

    // Delete conversation on `g-ops` -> confirm -> `group.purge` -> row removed & timeline purged!
    right_click_id(cx, handle, "mls-group-row-mls:g-ops");
    click_menu_label(cx, handle, "Delete conversation");
    wait_for(cx, "MLS group Delete conversation confirm strip opens", |cx| {
        exists(cx, handle, "confirm-accept")
            && confirm_summary_and_detail(cx, &shell).is_some_and(
                |(summary, _, accept, destructive)| {
                    summary == "Delete conversation?"
                        && accept == "Delete conversation"
                        && destructive
                },
            )
    });
    tap_confirm(cx, handle);
    wait_for(cx, "group.purge dispatched and MLS timeline purged", |cx| {
        calls
            .lock()
            .expect("calls")
            .iter()
            .any(|(m, b)| m == "group.purge" && b["group_id"] == "g-ops")
            && !exists(cx, handle, "mls-group-row-mls:g-ops")
            && with_store(cx, &shell, |s| s.mls_timeline("g-ops").is_none())
    });
}
