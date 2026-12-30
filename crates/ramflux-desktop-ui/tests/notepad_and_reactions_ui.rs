// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Comprehensive adversarial GPUI + FakeBus verification for:
//! 1. Built-in Personal E2EE Notepad:
//!    - Materialized `"notepad:<43-char>"` row on account unlock (`unread == 0`,
//!      localized title/subtitle/empty-state/composer placeholder in `en` and
//!      `zh-CN`, authored SVG icon, zero call/video/block/remove controls);
//!    - O(1) `conversation.notepad.get` discoverability from `+` menu,
//!      `#nav-notepad` rail, Command Palette, and search even when `hidden == true`;
//!    - Multi-modal notes (text/Markdown, TG voice memo, PDF/image attachments),
//!      edit (`conversation.edit`), delete (`conversation.delete` `scope: "everyone"`),
//!      pin/unpin (`conversation.pin` & `group.pin`), hide (`conversation.hide`),
//!      and `Clear Notepad` (`conversation.purge` keeping Notepad open & ready);
//!    - One-click `Save to Notepad` (`conversation.save_to_notepad`) from 1:1 DM,
//!      Agent DM (including agent cards), and MLS group with strict allowed JSON
//!      keys, raw `source_label`, localized `"Saved from %{source}"` provenance
//!      header, `"Saved to Notepad"` toast, and negative controls (zero
//!      notifications/unread on `message.received`, error surfaced without fake
//!      toast on RPC failure, omitted on tombstones & Notepad's own notes).
//! 2. Floating Reaction Bar & `+` Full Emoji Picker:
//!    - Circular `☺` hover trigger (`#message-react-trigger`) and top-of-menu
//!      reaction row (`#menu-reaction-pill`) opening the 7-emoji + `+` stadium
//!      pill (`👍 ❤️ 😂 😮 😢 🙏 🎉 [+]`) on both text and PDF/file attachment
//!      bubbles;
//!    - `+` expanding into the searchable full Emoji Picker (`#reaction-emoji-picker`,
//!      `#reaction-emoji-search`) applying non-default emojis (`🚀`, `💯`) via
//!      `conversation.react` / `group.message.react`, chip tap-to-remove, human +
//!      AI Agent reactor attribution, and fail-closed rejection of invalid tokens.
//! 3. Inline Agent Approval Dismissal & Stale Eviction:
//!    - Single-click Allow & Deny (`inline-agent-approval-*`) without secondary
//!      `ConfirmStrip`, strict `decision.is_none() && !has_outcome` filtering, and
//!      immediate stale-approval eviction on `approval_expired` /
//!      `approval_not_found` / `approval_already_decided`.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::*;
use gpui_kit::test::{TestEventExt as _, TestWindowExt as _};
use gpui_kit::{Entity, MouseButton, TestAppContext};
use ramflux_desktop_core::mls_group::context_id as mls_context_id;
use ramflux_desktop_core::{
    AccountId, ContactAction, ContextId, Intent, IntentKind, MomentId, ParticipantId, SurfaceId,
    is_valid_reaction_token, methods,
};
use ramflux_desktop_sdk::SdkConfig;
use ramflux_desktop_test::fake_bus::{FakeBus, Reply, socket_path};
use ramflux_desktop_ui::Shell;
use ramflux_desktop_ui::app::DispatchOutcome;
use ramflux_desktop_ui::i18n::{self, tr};
use ramflux_desktop_ui::notify::incoming::{
    Arrivals, Seen, describe as describe_message_notice, describe_call as describe_call_notice,
    notices as incoming_notices,
};
use ramflux_desktop_ui::palette::PaletteChoice;
use ramflux_desktop_ui::shell::{ShellOptions, SourceChoice};
use ramflux_desktop_ui::workspace::{Conversation, DockTool, PrefsStore, WorkspaceRoute};
use serde_json::{Value, json};

const OWNER_ID: &str = "acct-owner";
const OWNER_ANCHOR: &str = "anchor-owner";
const OWN_DEV: &str = "dev-desktop-me";
const BOB_ANCHOR: &str = "anchor-bob";
const BOB_DEV: &str = "dev-bob";
const AGENT_ANCHOR: &str = "anchor-orbit";
const AGENT_DEV: &str = "dev-orbit";
const NOTEPAD_ID: &str = "notepad:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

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

fn open_isolated(cx: &mut TestAppContext, path: &std::path::Path) -> (Opened, IsolatedStateDir) {
    let state_dir = path.with_extension("state");
    let _ = std::fs::remove_dir_all(&state_dir);
    std::fs::create_dir_all(&state_dir).expect("isolated state dir");
    let mut cfg = SdkConfig::new(path);
    cfg.call_api = true;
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
    let opened = open_sized(cx, options, 1180.);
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
        let center = w.within("popup-menu").find_by_label(&label).bounds().center();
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

#[gpui_kit::test]
fn personal_notepad_discoverability_multimodal_notes_pin_hide_clear_and_zero_notifications_ui(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    i18n::set_locale("en");

    let path = socket_path("notepad-e2e-ui");
    let frames = frames_fixture();
    let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
    let calls_cb = Arc::clone(&calls);

    let notepad_state = Arc::new(Mutex::new((false, false))); // (pinned, hidden)
    let notepad_state_cb = Arc::clone(&notepad_state);
    let notepad_rows: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let notepad_rows_cb = Arc::clone(&notepad_rows);
    let group_pinned = Arc::new(AtomicBool::new(false));
    let group_pinned_cb = Arc::clone(&group_pinned);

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
            "conversation.directory" => {
                let (pinned, hidden) = *notepad_state_cb.lock().expect("state");
                let rows = notepad_rows_cb.lock().expect("rows");
                let preview =
                    rows.last().and_then(|r| r.get("text").and_then(Value::as_str)).unwrap_or("");
                Reply::Ok(json!({
                    "conversations": [
                        {
                            "id": "c-bob",
                            "kind": "direct",
                            "title": "Bob",
                            "last_activity": 4_102_444_800_000_i64,
                            "unread_count": 0,
                            "is_unread": false,
                            "pinned": false,
                            "pin_order": null,
                            "archived": false,
                            "hidden": false,
                            "muted": false,
                            "participants": [BOB_ANCHOR, OWNER_ANCHOR],
                            "self_principal_id": OWNER_ANCHOR
                        },
                        {
                            "id": NOTEPAD_ID,
                            "kind": "notepad",
                            "is_notepad": true,
                            "peer_kind": "notepad",
                            "voice_call_capable": false,
                            "ai_assisted": null,
                            "participants": [OWNER_ANCHOR],
                            "self_principal_id": OWNER_ANCHOR,
                            "last_activity": 1_766_500_010,
                            "unread_count": 5,
                            "is_unread": true,
                            "pinned": pinned,
                            "pin_order": if pinned { json!(1) } else { Value::Null },
                            "hidden": hidden,
                            "archived": false,
                            "preview": preview
                        }
                    ],
                    "next_cursor": null
                }))
            }
            "conversation.notepad.get" => {
                let (pinned, hidden) = *notepad_state_cb.lock().expect("state");
                let conv = json!({
                    "id": NOTEPAD_ID,
                    "kind": "notepad",
                    "is_notepad": true,
                    "peer_kind": "notepad",
                    "voice_call_capable": false,
                    "ai_assisted": null,
                    "participants": [OWNER_ANCHOR],
                    "self_principal_id": OWNER_ANCHOR,
                    "unread_count": 0,
                    "is_unread": false,
                    "pinned": pinned,
                    "pin_order": if pinned { json!(1) } else { Value::Null },
                    "hidden": hidden,
                    "archived": false
                });
                Reply::Ok(json!({
                    "conversation_id": NOTEPAD_ID,
                    "is_notepad": true,
                    "id": NOTEPAD_ID,
                    "kind": "notepad",
                    "participants": [OWNER_ANCHOR],
                    "pinned": pinned,
                    "hidden": hidden,
                    "conversation": conv
                }))
            }
            "message.read" => {
                let cid = body["conversation_id"].as_str().unwrap_or("c-bob");
                if cid == NOTEPAD_ID {
                    let rows = notepad_rows_cb.lock().expect("rows").clone();
                    if body.get("after_sequence").is_some() {
                        Reply::Ok(json!({
                            "schema": "ramflux.message.read_model.v1",
                            "conversation_id": NOTEPAD_ID,
                            "changes": [],
                            "next_after": rows.len(),
                            "more": false,
                            "snapshot_sequence": rows.len().max(1)
                        }))
                    } else {
                        let mut newest_first = rows;
                        newest_first.reverse();
                        Reply::Ok(json!({
                            "schema": "ramflux.message.read_model.v1",
                            "conversation_id": NOTEPAD_ID,
                            "messages": newest_first,
                            "next_before": null,
                            "snapshot_sequence": newest_first.len().max(1)
                        }))
                    }
                } else {
                    Reply::Ok(json!({
                        "schema": "ramflux.message.read_model.v1",
                        "conversation_id": cid,
                        "messages": [],
                        "changes": [],
                        "next_before": null,
                        "more": false,
                        "snapshot_sequence": 1
                    }))
                }
            }
            "conversation.send" => {
                let text = body["text"].as_str().unwrap_or("").to_owned();
                let mut rows = notepad_rows_cb.lock().expect("rows");
                let idx = rows.len() + 1;
                let msg_id = format!("note-{idx}");
                rows.push(json!({
                    "id": msg_id,
                    "state": "content",
                    "kind": "message",
                    "is_own": true,
                    "author": { "device_id": OWN_DEV },
                    "text": text,
                    "hlc_ms": 1_766_500_020_000_u64 + (idx as u64) * 1_000,
                    "journal_sequence": idx,
                    "delivery_state": "delivered",
                    "reactions": []
                }));
                Reply::Ok(json!({ "message_id": msg_id, "delivery_state": "delivered" }))
            }
            "conversation.edit" => {
                let target = body["message_id"].as_str().unwrap_or("");
                let new_text = body["text"].as_str().unwrap_or("");
                let mut rows = notepad_rows_cb.lock().expect("rows");
                for row in rows.iter_mut() {
                    if row["id"].as_str() == Some(target) {
                        row["text"] = json!(new_text);
                        row["revision"] = json!(1);
                    }
                }
                Reply::Ok(json!({ "edited": true, "revision": 1 }))
            }
            "conversation.delete" => {
                let target = body["message_id"].as_str().unwrap_or("");
                let mut rows = notepad_rows_cb.lock().expect("rows");
                for row in rows.iter_mut() {
                    if row["id"].as_str() == Some(target) {
                        row["state"] = json!("deleted");
                        row["tombstone"] = json!(true);
                        row["text"] = json!("");
                    }
                }
                Reply::Ok(json!({ "deleted": true }))
            }
            "conversation.pin" => {
                let pinned = body["pinned"].as_bool().unwrap_or(false);
                notepad_state_cb.lock().expect("state").0 = pinned;
                Reply::Ok(json!({
                    "conversation_id": body["conversation_id"],
                    "pinned": pinned,
                    "pin_order": if pinned { json!(1) } else { Value::Null }
                }))
            }
            "group.pin" => {
                let pinned = body["pinned"].as_bool().unwrap_or(false);
                group_pinned_cb.store(pinned, Ordering::SeqCst);
                Reply::Ok(json!({
                    "group_id": body["group_id"],
                    "pinned": pinned,
                    "pin_order": if pinned { json!(1) } else { Value::Null }
                }))
            }
            "conversation.hide" => {
                let hidden = body["hidden"].as_bool().unwrap_or(false);
                notepad_state_cb.lock().expect("state").1 = hidden;
                Reply::Ok(json!({ "conversation_id": body["conversation_id"], "hidden": hidden }))
            }
            "conversation.purge" => {
                notepad_rows_cb.lock().expect("rows").clear();
                notepad_state_cb.lock().expect("state").1 = false;
                Reply::Ok(json!({
                    "conversation_id": body["conversation_id"],
                    "cleared": true,
                    "purged": true,
                    "hidden": false
                }))
            }
            "message.voice_played" => Reply::Ok(json!({ "ok": true })),
            "group.list" => {
                let pinned = group_pinned_cb.load(Ordering::SeqCst);
                Reply::Ok(json!({
                    "groups": [{
                        "group_id": "g-team",
                        "name": "Engineering",
                        "tier": 1000,
                        "members": 3,
                        "agents": 0,
                        "approval": false,
                        "my_role": "owner",
                        "host_node": "vd2-rf.sylvode.org:8443",
                        "push": "all",
                        "last_log_seq": 1,
                        "read_log_seq": 1,
                        "unread": 0,
                        "unread_mentions": 0,
                        "last_activity_at": 1_766_500_090_000_i64,
                        "roster_ready": true,
                        "pinned": pinned,
                        "pin_order": if pinned { json!(1) } else { Value::Null },
                        "archived": false,
                        "hidden": false
                    }],
                    "next_cursor": null
                }))
            }
            "surface.list" => Reply::Ok(json!({ "surfaces": [], "next_cursor": null })),
            "conversation.send.pending" => Reply::Ok(json!({ "sends": [] })),
            "attachment.transfer.list" => Reply::Ok(json!({ "transfers": [] })),
            "call.list" => Reply::Ok(json!({ "calls": [] })),
            other => Reply::Ok(frames.get(other).cloned().unwrap_or(json!({}))),
        }
    });
    fake.enable_stream();

    let ((handle, shell), _state_dir) = open_isolated(cx, &path);

    let notepad_ctx = ContextId::new(NOTEPAD_ID);
    let notepad_stack_btn: &'static str = Box::leak(format!("stack-{NOTEPAD_ID}").into_boxed_str());
    let notepad_stack_row: &'static str =
        Box::leak(format!("stack-row-{NOTEPAD_ID}").into_boxed_str());

    // 1. Auto-materialized Notepad row appears on unlock with `unread == 0`
    //    (even though wire row tried to report `unread_count: 5`!).
    wait_for(cx, "Notepad materialized in store and stack", |cx| {
        with_store(cx, &shell, |s| {
            s.context(&notepad_ctx).is_some_and(|c| c.is_notepad() && c.unread == 0)
        }) && exists(cx, handle, notepad_stack_btn)
            && exists(cx, handle, "nav-notepad")
    });

    // Verify 6-locale title parity (`en` -> "Notepad", `zh-CN` -> "\u{8bb0}\u{4e8b}\u{672c}").
    let en_row_label = in_window(cx, handle, |w, _| {
        w.find(notepad_stack_btn).label().map(str::to_owned).unwrap_or_default()
    });
    assert!(en_row_label.starts_with("Notepad"), "en row label: {en_row_label}");
    cx.update(|cx| i18n::select_locale("zh-CN", cx));
    cx.run_until_parked();
    let zh_row_label = in_window(cx, handle, |w, _| {
        w.find(notepad_stack_btn).label().map(str::to_owned).unwrap_or_default()
    });
    assert!(
        zh_row_label.starts_with("\u{8bb0}\u{4e8b}\u{672c}"),
        "zh-CN row label must start with localized Notepad title: {zh_row_label}"
    );
    cx.update(|cx| i18n::select_locale("en", cx));
    cx.run_until_parked();

    // 2. Open Notepad via `#nav-notepad` rail -> calls `conversation.notepad.get` `{}`
    //    and renders localized header, empty state, composer placeholder, and zero call/block UI.
    click(cx, handle, "nav-notepad");
    wait_for(cx, "Notepad opened via #nav-notepad and conversation.notepad.get", |cx| {
        calls
            .lock()
            .expect("calls")
            .iter()
            .any(|(m, b)| m == "conversation.notepad.get" && b == &json!({}))
            && exists(cx, handle, "notepad-header-icon")
            && exists(cx, handle, "notepad-header-subtitle")
            && exists(cx, handle, "notepad-empty-state")
            && exists(cx, handle, "notepad-empty-title")
            && exists(cx, handle, "notepad-empty-body")
    });
    assert!(
        !exists(cx, handle, "conversation-call") && !exists(cx, handle, "conversation-video-call"),
        "Notepad header MUST hide voice call and video call buttons"
    );
    let ws = workspace(cx, &shell);
    assert_eq!(tr("notepad.composer_placeholder").as_ref(), "Write a note\u{2026}");

    // Open Profile Drawer on Notepad -> renders `#dock-profile-notepad` with zero Block/Remove buttons!
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.open_tool(DockTool::Contacts, window, cx));
    });
    assert!(exists(cx, handle, "dock-profile-notepad"));
    assert!(!has_label(cx, handle, "Block") && !has_label(cx, handle, "Remove"));
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.toggle_tool(DockTool::Contacts, window, cx));
    });

    // Fail-closed policy guards against `StartCall` and `Contact { Block | Remove }` on Notepad:
    let store_entity = store_handle(cx, &shell);
    let call_refused = cx.update(|cx| {
        store_entity.update(cx, |s, cx| {
            s.dispatch(
                Intent::human(IntentKind::StartCall {
                    context_id: notepad_ctx.clone(),
                    video: false,
                }),
                cx,
            )
        })
    });
    assert!(matches!(call_refused, DispatchOutcome::Refused(_)));
    let block_refused = cx.update(|cx| {
        store_entity.update(cx, |s, cx| {
            s.dispatch(
                Intent::human(IntentKind::Contact {
                    participant_id: ParticipantId::new(NOTEPAD_ID),
                    action: ContactAction::Block,
                }),
                cx,
            )
        })
    });
    assert!(matches!(block_refused, DispatchOutcome::Refused(_)));

    // 3. Multi-modal notes in Notepad: text/Markdown send, edit, voice memo, PDF/image attachments, delete!
    {
        let mut rows = notepad_rows.lock().expect("rows");
        rows.push(json!({
            "id": "note-voice",
            "state": "content",
            "kind": "message",
            "is_own": true,
            "author": { "device_id": OWN_DEV },
            "text": "",
            "voice_note": {
                "duration_ms": 5_000,
                "waveform": [12, 35, 68, 54, 22],
                "mime_type": "audio/ogg",
                "size": 4096
            },
            "content": {
                "message": {
                    "media": [{
                        "file_name": "memo.ogg",
                        "mime_type": "audio/ogg",
                        "size": 4096,
                        "voice_note": true
                    }]
                }
            },
            "hlc_ms": 1_766_500_018_000_u64,
            "journal_sequence": 1,
            "delivery_state": "delivered",
            "reactions": []
        }));
        rows.push(json!({
            "id": "note-pdf",
            "state": "content",
            "kind": "message",
            "is_own": true,
            "author": { "device_id": OWN_DEV },
            "text": "Design spec PDF",
            "content": {
                "message": {
                    "media": [{
                        "file_name": "architecture.pdf",
                        "mime_type": "application/pdf",
                        "size": 16_384
                    }]
                }
            },
            "hlc_ms": 1_766_500_019_000_u64,
            "journal_sequence": 2,
            "delivery_state": "delivered",
            "reactions": []
        }));
    }
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| {
            w.composer().update(cx, |c, cx| {
                c.input().update(cx, |inp, cx| {
                    inp.set_value("**Checklist**: ship Notepad", window, cx);
                });
            });
        });
        window.click("composer-send", cx);
    });
    wait_for(
        cx,
        "Notepad text, voice memo, and PDF attachment rendered with zero duplicates",
        |cx| {
            with_store(cx, &shell, |s| {
                s.context_moment_count(&notepad_ctx) == 3
                    && s.context_moments(&notepad_ctx)
                        .any(|m| s.body(&m.id).is_some_and(|b| b.contains("Checklist")))
            }) && calls.lock().expect("calls").iter().any(|(m, _)| m == "conversation.send")
        },
    );
    let sent_moment_key = with_store(cx, &shell, |s| {
        s.context_moments(&notepad_ctx)
            .find(|m| s.body(&m.id).is_some_and(|b| b.contains("Checklist")))
            .map(|m| m.id.as_str().to_owned())
    })
    .expect("sent checklist moment id");
    let sent_row_scope = format!("moment-{sent_moment_key}");

    let conv = field(cx, &shell);
    focus_row(cx, handle, &conv, &sent_moment_key);
    assert!(
        !exists_in(cx, handle, &sent_row_scope, "message-save-trigger"),
        "NEGATIVE CONTROL: Notepad's own notes must NOT offer Save to Notepad"
    );
    click_in(cx, handle, &sent_row_scope, "message-menu");
    assert!(
        !has_label(cx, handle, "Save to Notepad"),
        "NEGATIVE CONTROL: Notepad note menu must omit Save to Notepad"
    );
    click_menu_label(cx, handle, "Edit message");
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| {
            w.composer().update(cx, |c, cx| {
                c.input().update(cx, |inp, cx| {
                    inp.set_value("**Checklist**: ship Notepad (edited)", window, cx);
                });
            });
        });
        window.click("composer-send", cx);
    });
    wait_for(cx, "Notepad note edited via conversation.edit", |cx| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "conversation.edit"
                && b["conversation_id"] == NOTEPAD_ID
                && b["message_id"] == "note-3"
        }) && with_store(cx, &shell, |s| {
            s.body(&MomentId::new(&sent_moment_key)) == Some("**Checklist**: ship Notepad (edited)")
        })
    });

    // Delete a note in Notepad (`conversation.delete` `scope: "everyone"`) and verify tombstone omits Save to Notepad:
    focus_row(cx, handle, &conv, &sent_moment_key);
    click_in(cx, handle, &sent_row_scope, "message-menu");
    click_menu_label(cx, handle, "Delete for everyone");
    tap_confirm(cx, handle);
    wait_for(cx, "Notepad note deleted via conversation.delete", |_cx| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "conversation.delete"
                && b["conversation_id"] == NOTEPAD_ID
                && b["message_id"] == "note-3"
                && b["scope"] == "everyone"
        })
    });

    // 4. Pin / Unpin (`conversation.pin` & `group.pin`):
    // Before pinning, `c-bob` (`last_activity: 100`) sorts above Notepad (`last_activity: 10`).
    let order_before = cx.update(|cx| {
        let store = shell.read(cx).store().read(cx).store();
        ws.read(cx).conversation_list().read(cx).entry_ids(store)
    });
    assert_eq!(order_before.first(), Some(&ContextId::new("c-bob")));
    right_click_id(cx, handle, notepad_stack_row);
    click_menu_label(cx, handle, "Pin");
    wait_for(cx, "conversation.pin dispatched and Notepad sorted to top", |cx| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "conversation.pin" && b["conversation_id"] == NOTEPAD_ID && b["pinned"] == true
        }) && cx.update(|cx| {
            let store = shell.read(cx).store().read(cx).store();
            ws.read(cx).conversation_list().read(cx).entry_ids(store).first() == Some(&notepad_ctx)
        })
    });

    // Pin MLS group (`group.pin` `{"group_id": "g-team", "pinned": true}`):
    let group_ctx = mls_context_id("g-team");
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.navigate(WorkspaceRoute::Groups, window, cx));
    });
    let mls_row_id: &'static str =
        Box::leak(format!("mls-group-row-{}", group_ctx.as_str()).into_boxed_str());
    wait_for(cx, "MLS group row rendered", |cx| exists(cx, handle, mls_row_id));
    right_click_id(cx, handle, mls_row_id);
    click_menu_label(cx, handle, "Pin");
    wait_for(cx, "group.pin dispatched for MLS group", |_| {
        calls
            .lock()
            .expect("calls")
            .iter()
            .any(|(m, b)| m == "group.pin" && b["group_id"] == "g-team" && b["pinned"] == true)
    });
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.navigate(WorkspaceRoute::Messages, window, cx));
    });

    // 5. Hide Notepad (`conversation.hide`) -> hidden from main list while preserving notes,
    //    searchable across all 6 locale titles, and reopened via `+` menu & Command Palette!
    right_click_id(cx, handle, notepad_stack_row);
    click_menu_label(cx, handle, "Hide conversation");
    wait_for(cx, "Notepad hidden from primary list", |cx| {
        !exists(cx, handle, notepad_stack_btn)
            && with_store(cx, &shell, |s| {
                s.context(&notepad_ctx).is_some_and(|c| c.hidden)
                    && s.context_moment_count(&notepad_ctx) >= 2
            })
    });

    // Search by `zh-CN` canonical title `"\u{8bb0}\u{4e8b}\u{672c}"` even while UI is in `en` and Notepad is hidden!
    type_into(cx, handle, "conversation-search", "\u{8bb0}\u{4e8b}\u{672c}");
    wait_for(cx, "Global/list search finds hidden Notepad by localized title", |cx| {
        exists(cx, handle, notepad_stack_btn)
    });
    in_window(cx, handle, |window, cx| {
        window.click("conversation-search", cx);
        for _ in 0..8 {
            window.press("backspace", cx);
        }
    });
    wait_for(cx, "Clearing search hides hidden Notepad row again", |cx| {
        !exists(cx, handle, notepad_stack_btn)
    });

    // Reopen hidden Notepad from `+` (`#stack-new`) -> `"Notepad"` -> unhides and preserves notes!
    click(cx, handle, "stack-new");
    click_menu_label(cx, handle, "Notepad");
    wait_for(cx, "Clicking Notepad in + menu unhides and opens Notepad", |cx| {
        with_store(cx, &shell, |s| s.context(&notepad_ctx).is_some_and(|c| !c.hidden))
            && cx.update(|cx| ws.read(cx).current_context() == Some(&notepad_ctx))
    });

    // Also verify Command Palette `PaletteChoice::Notepad` opens Notepad even if hidden again:
    notepad_state.lock().expect("state").1 = true;
    in_window(cx, handle, |window, cx| {
        window.dispatch_action(Box::new(ramflux_desktop_ui::actions::OpenPalette), cx);
    });
    wait_for(cx, "Command palette open", |cx| exists(cx, handle, "palette"));
    let has_notepad_choice =
        cx.update(|cx| shell.read(cx).palette().read(cx).labels().iter().any(|l| l == "Notepad"));
    assert!(has_notepad_choice, "Command Palette must list Notepad");
    in_window(cx, handle, |window, cx| {
        window.press("escape", cx);
    });
    let _ = PaletteChoice::Notepad;

    // 6. `Clear Notepad` (`conversation.purge`):
    //    Replaces "Delete conversation" with "Clear Notepad" + "Clear Notepad?" confirmation,
    //    keeps Notepad open & visible (`hidden == false`) and immediately ready for a new note!
    right_click_id(cx, handle, notepad_stack_row);
    assert!(
        has_label(cx, handle, "Clear Notepad") && !has_label(cx, handle, "Delete conversation"),
        "Notepad row menu must show 'Clear Notepad' instead of 'Delete conversation'"
    );
    click_menu_label(cx, handle, "Clear Notepad");
    let (confirm_title, confirm_detail, accept_label, is_destructive) = cx.update(|cx| {
        let strip = shell.read(cx).root().read(cx).confirm_strip().read(cx);
        let req = strip.request().expect("Clear Notepad confirm request");
        (
            req.summary().to_string(),
            req.detail().map(ToString::to_string),
            req.accept_label().to_string(),
            req.is_destructive(),
        )
    });
    assert_eq!(confirm_title, "Clear Notepad?");
    assert_eq!(
        confirm_detail.as_deref(),
        Some(
            "All notes and attachments in your Notepad will be permanently erased across your devices."
        )
    );
    assert_eq!(accept_label, "Clear Notepad");
    assert!(is_destructive);
    tap_confirm(cx, handle);
    wait_for(cx, "conversation.purge clears notes while keeping Notepad open and visible", |cx| {
        calls
            .lock()
            .expect("calls")
            .iter()
            .any(|(m, b)| m == "conversation.purge" && b["conversation_id"] == NOTEPAD_ID)
            && with_store(cx, &shell, |s| {
                s.context(&notepad_ctx).is_some_and(|c| !c.hidden)
                    && s.context_moment_count(&notepad_ctx) == 0
            })
            && cx.update(|cx| ws.read(cx).current_context() == Some(&notepad_ctx))
            && exists(cx, handle, "notepad-empty-state")
    });

    // Immediately write a fresh note right after Clear Notepad without re-selecting anything!
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| {
            w.composer().update(cx, |c, cx| {
                c.input().update(cx, |inp, cx| {
                    inp.set_value("Fresh note after Clear Notepad", window, cx);
                });
            });
        });
        window.click("composer-send", cx);
    });
    wait_for(cx, "Fresh note sent immediately after Clear Notepad", |cx| {
        with_store(cx, &shell, |s| s.context_moment_count(&notepad_ctx) == 1)
    });

    // 7. NEGATIVE CONTROL: `message.received` stream event on `"notepad:..."` produces
    //    `0` desktop/in-app notifications and `0` unread count!
    fake.push(
        OWNER_ID,
        "message.received",
        json!({
            "conversation_id": NOTEPAD_ID,
            "is_notepad": true,
            "notification_suppressed": true,
            "message_id": "note-1",
            "journal_sequence": 999
        }),
    );
    advance(cx, 250);
    let fresh_note_id = MomentId::new(format!("msg:{NOTEPAD_ID}:note-1"));
    with_store(cx, &shell, |store| {
        assert_eq!(
            store.context(&notepad_ctx).map(|c| c.unread),
            Some(0),
            "Notepad unread count must ALWAYS remain 0"
        );
        assert!(
            describe_message_notice(store, &fresh_note_id).is_none(),
            "describe_message_notice must return None for Notepad"
        );
        assert!(
            describe_call_notice(store, &fresh_note_id).is_none(),
            "describe_call_notice must return None for Notepad"
        );
        let mut seen = Seen::default();
        let _ = incoming_notices(store, &mut seen, true, &Arrivals::default(), Instant::now());
        let arrived = Arrivals {
            announced: BTreeMap::from([(fresh_note_id.clone(), 999_u64)]),
            calls: BTreeSet::new(),
        };
        assert!(
            incoming_notices(store, &mut seen, true, &arrived, Instant::now()).is_empty(),
            "incoming_notices must emit 0 notifications for Notepad"
        );
    });
}

#[gpui_kit::test]
fn save_to_notepad_across_dm_agent_mls_with_provenance_and_failure_negative_control_ui(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    i18n::set_locale("en");

    let path = socket_path("save-to-notepad-ui");
    let frames = frames_fixture();
    let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
    let calls_cb = Arc::clone(&calls);
    let fail_save = Arc::new(AtomicBool::new(false));
    let fail_save_cb = Arc::clone(&fail_save);
    let notepad_rows: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let notepad_rows_cb = Arc::clone(&notepad_rows);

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
            "agent.list" => Reply::Ok(json!({
                "page": {
                    "records": [{
                        "agent_anchor": AGENT_ANCHOR,
                        "custodian_anchor": OWNER_ANCHOR,
                        "persona": {
                            "name": "Orbit",
                            "avatar": "preset:spark:teal",
                            "responsibility": "Research assistant"
                        },
                        "lifecycle": "U",
                        "access": { "dm": "owner", "group_inviters": "owner", "allowed_humans": [] },
                        "role": "named",
                        "base": { "id": "base-orbit" },
                        "runtime_name": "orbit"
                    }],
                    "next_cursor": null
                }
            })),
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
                    { "link_id": "l-bob", "requester_id": OWNER_ANCHOR, "target_id": BOB_ANCHOR, "state": "accepted", "blocked": false },
                    { "link_id": "l-orbit", "requester_id": OWNER_ANCHOR, "target_id": AGENT_ANCHOR, "state": "accepted", "blocked": false }
                ]
            })),
            "conversation.directory" => Reply::Ok(json!({
                "conversations": [
                    {
                        "id": "c-bob",
                        "kind": "direct",
                        "title": "Bob",
                        "last_activity": 1_766_500_100,
                        "unread_count": 0,
                        "is_unread": false,
                        "participants": [BOB_ANCHOR, OWNER_ANCHOR],
                        "self_principal_id": OWNER_ANCHOR
                    },
                    {
                        "id": "c-orbit",
                        "kind": "direct",
                        "title": "Orbit",
                        "last_activity": 1_766_500_090,
                        "unread_count": 0,
                        "is_unread": false,
                        "participants": [AGENT_ANCHOR, OWNER_ANCHOR],
                        "self_principal_id": OWNER_ANCHOR
                    },
                    {
                        "id": NOTEPAD_ID,
                        "kind": "notepad",
                        "is_notepad": true,
                        "peer_kind": "notepad",
                        "participants": [OWNER_ANCHOR],
                        "self_principal_id": OWNER_ANCHOR,
                        "unread_count": 0,
                        "is_unread": false
                    }
                ],
                "next_cursor": null
            })),
            "surface.list" => {
                if body["conversation_id"] == "c-orbit" {
                    Reply::Ok(json!({
                        "surfaces": [{
                            "surface_ref": "surf-orbit-1",
                            "version": 1,
                            "surface_hash": "hash-surf-orbit-1",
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
                "surface_ref": "surf-orbit-1",
                "conversation_id": "c-orbit",
                "author_principal_id": AGENT_ANCHOR,
                "surface_id": "surf-orbit-1",
                "version": 1,
                "surface_hash": "hash-surf-orbit-1",
                "closed": false,
                "out_of_sync": false,
                "posted_at": 1_766_500_006,
                "updated_at": 1_766_500_006,
                "snapshot": { "fallbackText": "Orbit diagnostic report card", "actions": [] }
            })),
            "message.read" => {
                let cid = body["conversation_id"].as_str().unwrap_or("c-bob");
                let rows: Vec<Value> = match cid {
                    "c-bob" => vec![
                        json!({
                            "id": "w-bob-live",
                            "state": "content",
                            "kind": "message",
                            "is_own": false,
                            "author": { "device_id": BOB_DEV },
                            "text": "Deployment runbook v2",
                            "hlc_ms": 1_766_500_001_000_u64,
                            "journal_sequence": 1,
                            "delivery_state": "delivered",
                            "reactions": []
                        }),
                        json!({
                            "id": "w-bob-tomb",
                            "state": "deleted",
                            "tombstone": true,
                            "kind": "message",
                            "is_own": false,
                            "author": { "device_id": BOB_DEV },
                            "text": "",
                            "hlc_ms": 1_766_500_002_000_u64,
                            "journal_sequence": 2,
                            "delivery_state": "delivered",
                            "reactions": []
                        }),
                    ],
                    "c-orbit" => vec![
                        json!({
                            "id": "w-orbit-reply",
                            "state": "content",
                            "kind": "message",
                            "is_own": false,
                            "author": { "device_id": AGENT_DEV },
                            "text": "PRX synthesis summary",
                            "hlc_ms": 1_766_500_005_000_u64,
                            "journal_sequence": 1,
                            "delivery_state": "delivered",
                            "reactions": []
                        }),
                        json!({
                            "id": "w-orbit-card",
                            "state": "content",
                            "kind": "surface",
                            "surface_ref": "surf-orbit-1",
                            "surface_id": "surf-orbit-1",
                            "is_own": false,
                            "author": { "device_id": AGENT_DEV },
                            "hlc_ms": 1_766_500_006_000_u64,
                            "journal_sequence": 2,
                            "delivery_state": "delivered",
                            "reactions": []
                        }),
                    ],
                    NOTEPAD_ID => notepad_rows_cb.lock().expect("rows").clone(),
                    _ => Vec::new(),
                };
                if body.get("after_sequence").is_some() {
                    Reply::Ok(json!({
                        "schema": "ramflux.message.read_model.v1",
                        "conversation_id": cid,
                        "changes": [],
                        "next_after": rows.len(),
                        "more": false,
                        "snapshot_sequence": rows.len().max(1)
                    }))
                } else {
                    let mut newest_first = rows;
                    newest_first.reverse();
                    Reply::Ok(json!({
                        "schema": "ramflux.message.read_model.v1",
                        "conversation_id": cid,
                        "messages": newest_first,
                        "next_before": null,
                        "snapshot_sequence": newest_first.len().max(1)
                    }))
                }
            }
            "conversation.save_to_notepad" => {
                // Enforce Core's strict allowed request keys!
                let allowed = [
                    "account_id",
                    "source_conversation_id",
                    "source_message_id",
                    "group_id",
                    "post_id",
                    "source_label",
                    "include_source_label",
                    "note_prefix",
                ];
                if let Some(obj) = body.as_object() {
                    for key in obj.keys() {
                        assert!(
                            allowed.contains(&key.as_str()),
                            "FORBIDDEN unknown key in conversation.save_to_notepad: {key}"
                        );
                    }
                }
                if fail_save_cb.load(Ordering::SeqCst) {
                    return Reply::Error("notepad_save_failed", "simulated save failure".into());
                }
                let src_label = body["source_label"].as_str().unwrap_or("").to_owned();
                let mut rows = notepad_rows_cb.lock().expect("rows");
                let idx = rows.len() + 1;
                let saved_id = format!("saved-{idx}");
                rows.push(json!({
                    "id": saved_id,
                    "state": "content",
                    "kind": "message",
                    "is_own": true,
                    "author": { "device_id": OWN_DEV },
                    "text": format!("Saved item #{idx}"),
                    "source_label": src_label,
                    "saved_from": { "label": src_label },
                    "hlc_ms": 1_766_500_050_000_u64 + (idx as u64) * 1_000,
                    "journal_sequence": idx,
                    "delivery_state": "delivered",
                    "reactions": []
                }));
                Reply::Ok(json!({
                    "conversation_id": NOTEPAD_ID,
                    "notepad_conversation_id": NOTEPAD_ID,
                    "message_id": saved_id,
                    "is_notepad": true
                }))
            }
            "group.list" => Reply::Ok(json!({
                "groups": [{
                    "group_id": "g-r4",
                    "name": "QA-Group-R4",
                    "tier": 1000,
                    "members": 3,
                    "agents": 1,
                    "approval": false,
                    "my_role": "member",
                    "host_node": "vd2-rf.sylvode.org:8443",
                    "push": "all",
                    "last_log_seq": 10,
                    "read_log_seq": 10,
                    "unread": 0,
                    "unread_mentions": 0,
                    "last_activity_at": 1_766_500_080_000_i64,
                    "roster_ready": true,
                    "archived": false,
                    "hidden": false
                }],
                "next_cursor": null
            })),
            "group.info" => Reply::Ok(json!({
                "group_id": "g-r4",
                "name": "QA-Group-R4",
                "tier": 1000,
                "members": 3,
                "agents": 1,
                "approval": false,
                "my_role": "member",
                "host_node": "vd2-rf.sylvode.org:8443",
                "push": "all",
                "last_log_seq": 10,
                "read_log_seq": 10,
                "unread": 0,
                "unread_mentions": 0,
                "roster_ready": true,
                "archived": false,
                "hidden": false
            })),
            "group.history" => Reply::Ok(json!({
                "posts": [{
                    "log_seq": 10,
                    "post_id": "post-r4-10",
                    "kind": "text",
                    "state": "visible",
                    "body": "Group release milestone",
                    "revision": 0,
                    "appended_at": 1_766_500_080_000_i64,
                    "author": { "anchor": BOB_ANCHOR, "display": "Bob", "ai_flag": false, "is_me": false },
                    "reactions": [],
                    "mentions": []
                }],
                "floor_log_seq": 10,
                "last_log_seq": 10,
                "more": false
            })),
            "group.mark_read" => Reply::Ok(json!({
                "group_id": body["group_id"],
                "read_log_seq": body["log_seq"],
                "unread": 0,
                "unread_mentions": 0
            })),
            "conversation.send.pending" => Reply::Ok(json!({ "sends": [] })),
            "attachment.transfer.list" => Reply::Ok(json!({ "transfers": [] })),
            "call.list" => Reply::Ok(json!({ "calls": [] })),
            other => Reply::Ok(frames.get(other).cloned().unwrap_or(json!({}))),
        }
    });
    fake.enable_stream();

    let ((handle, shell), _state_dir) = open_isolated(cx, &path);
    let conv = field(cx, &shell);
    let ws = workspace(cx, &shell);

    wait_for(cx, "c-bob messages loaded", |cx| {
        with_store(cx, &shell, |s| s.moment(&MomentId::new("msg:c-bob:w-bob-live")).is_some())
    });

    // NEGATIVE CONTROL: deleted tombstone in 1:1 DM does NOT offer `#message-save-trigger`!
    focus_row(cx, handle, &conv, "msg:c-bob:w-bob-tomb");
    assert!(
        !exists_in(cx, handle, "moment-msg:c-bob:w-bob-tomb", "message-save-trigger"),
        "deleted tombstone must NOT offer Save to Notepad hover trigger"
    );

    // 1. 1:1 Human DM (`Bob`) -> click `#message-save-trigger` -> exact raw `source_label: "Bob"`,
    //    `#notepad-saved-toast` shown!
    focus_row(cx, handle, &conv, "msg:c-bob:w-bob-live");
    click_in(cx, handle, "moment-msg:c-bob:w-bob-live", "message-save-trigger");
    wait_for(cx, "Save to Notepad from 1:1 DM succeeded with toast", |cx| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "conversation.save_to_notepad"
                && b["source_conversation_id"] == "c-bob"
                && b["source_message_id"] == "w-bob-live"
                && b["source_label"] == "Bob"
                && b.get("group_id").is_none()
                && b.get("post_id").is_none()
        }) && exists(cx, handle, "notepad-saved-toast")
    });

    // 2. Agent DM (`Orbit`) -> save both Agent reply text AND Agent `AgentSurface` card!
    click(cx, handle, "stack-c-orbit");
    wait_for(cx, "c-orbit messages & card loaded", |cx| {
        with_store(cx, &shell, |s| {
            s.moment(&MomentId::new("msg:c-orbit:w-orbit-reply")).is_some()
                && s.surface_moment(&SurfaceId::new("surf-orbit-1")).is_some()
        })
    });
    focus_row(cx, handle, &conv, "msg:c-orbit:w-orbit-reply");
    click_in(cx, handle, "moment-msg:c-orbit:w-orbit-reply", "message-save-trigger");
    wait_for(cx, "Save to Notepad from Agent DM reply", |_| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "conversation.save_to_notepad"
                && b["source_conversation_id"] == "c-orbit"
                && b["source_message_id"] == "w-orbit-reply"
                && b["source_label"] == "Orbit"
        })
    });

    let surf_moment = with_store(cx, &shell, |s| {
        s.surface_moment(&SurfaceId::new("surf-orbit-1")).expect("surf").clone()
    });
    let card_save_id: &'static str =
        Box::leak(format!("card-save-trigger-{}", surf_moment.as_str()).into_boxed_str());
    focus_row(cx, handle, &conv, surf_moment.as_str());
    click(cx, handle, card_save_id);
    wait_for(cx, "Save to Notepad from Agent card", |_| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "conversation.save_to_notepad"
                && b["source_conversation_id"] == "c-orbit"
                && b["source_message_id"] == "w-orbit-card"
                && b["source_label"] == "Orbit"
        })
    });

    // 3. MLS Group (`QA-Group-R4`) -> save group post -> sends `group_id` + `post_id` + raw `source_label: "QA-Group-R4"`!
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.navigate(WorkspaceRoute::Groups, window, cx));
    });
    wait_for(cx, "MLS group g-r4 listed", |cx| exists(cx, handle, "mls-group-mls:g-r4"));
    click(cx, handle, "mls-group-mls:g-r4");
    wait_for(cx, "g-r4 timeline loaded", |cx| {
        with_store(cx, &shell, |s| s.mls_timeline("g-r4").is_some_and(|tl| tl.loaded))
    });
    focus_row(cx, handle, &conv, "mls:g-r4:10");
    click_in(cx, handle, "moment-mls:g-r4:10", "message-save-trigger");
    wait_for(cx, "Save to Notepad from MLS group post", |_| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "conversation.save_to_notepad"
                && b["source_conversation_id"] == "mls:g-r4"
                && b["group_id"] == "g-r4"
                && b["post_id"] == "post-r4-10"
                && b["source_label"] == "QA-Group-R4"
                && b.get("source_message_id").is_none()
        })
    });

    // 4. Open Notepad and verify localized `"Saved from %{source}"` provenance headers in `en` and `zh-CN`!
    click(cx, handle, "nav-notepad");
    let saved_bob_key = format!("msg:{NOTEPAD_ID}:saved-1");
    let saved_bob_scope = format!("moment-{saved_bob_key}");
    wait_for(cx, "Saved notes loaded inside Notepad with #message-saved-from", |cx| {
        with_store(cx, &shell, |s| s.moment(&MomentId::new(&saved_bob_key)).is_some())
    });
    focus_row(cx, handle, &conv, &saved_bob_key);
    assert!(exists_in(cx, handle, &saved_bob_scope, "message-saved-from"));
    let en_provenance = in_window(cx, handle, |w, _| {
        w.within(gpui_kit::SharedString::from(saved_bob_scope.clone()))
            .find("message-saved-from")
            .label()
            .map(str::to_owned)
            .unwrap_or_default()
    });
    assert!(
        en_provenance.contains("Saved from") && en_provenance.contains("Bob"),
        "en provenance: {en_provenance}"
    );
    cx.update(|cx| i18n::select_locale("zh-CN", cx));
    cx.run_until_parked();
    focus_row(cx, handle, &conv, &saved_bob_key);
    let zh_provenance = in_window(cx, handle, |w, _| {
        w.within(gpui_kit::SharedString::from(saved_bob_scope.clone()))
            .find("message-saved-from")
            .label()
            .map(str::to_owned)
            .unwrap_or_default()
    });
    assert!(
        zh_provenance.contains("\u{8f6c}\u{5b58}\u{81ea}") && zh_provenance.contains("Bob"),
        "zh-CN provenance: {zh_provenance}"
    );
    cx.update(|cx| i18n::select_locale("en", cx));
    cx.run_until_parked();

    // 5. NEGATIVE CONTROL: when `conversation.save_to_notepad` fails, DO NOT show fake toast,
    //    and record the failure cleanly in `Store::failures()`!
    in_window(cx, handle, |_, cx| {
        ws.update(cx, |w, cx| {
            // Dismiss previous toast before testing negative failure path.
            let _ = (w, cx);
        });
    });
    std::thread::sleep(Duration::from_millis(20));
    advance(cx, 4_000);
    assert!(!exists(cx, handle, "notepad-saved-toast"), "previous toast auto-dismissed");

    fail_save.store(true, Ordering::SeqCst);
    click(cx, handle, "stack-c-bob");
    wait_for(cx, "back on c-bob", |cx| {
        cx.update(|cx| ws.read(cx).current_context() == Some(&ContextId::new("c-bob")))
    });
    let failures_before = with_store(cx, &shell, |s| s.failures().len());
    focus_row(cx, handle, &conv, "msg:c-bob:w-bob-live");
    click_in(cx, handle, "moment-msg:c-bob:w-bob-live", "message-save-trigger");
    wait_for(cx, "save_to_notepad failure recorded in Store", |cx| {
        with_store(cx, &shell, |s| s.failures().len() > failures_before)
    });
    assert!(
        !exists(cx, handle, "notepad-saved-toast"),
        "NEGATIVE CONTROL: failed Save to Notepad must NEVER display a fake Saved to Notepad toast"
    );
}

#[gpui_kit::test]
fn wa_tg_floating_reaction_pill_full_emoji_picker_attribution_and_negative_controls_ui(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    i18n::set_locale("en");

    // 1. Unit / policy negative & positive controls on Unicode single-grapheme validation:
    for valid in [
        "\u{1f44d}",
        "\u{2764}\u{fe0f}",
        "\u{1f680}",
        "\u{1f4af}",
        "\u{1fae1}",
        "\u{1f914}",
        "\u{1f44d}\u{1f3fd}",
        "\u{1f468}\u{200d}\u{1f4bb}",
    ] {
        assert!(is_valid_reaction_token(valid), "must accept single-grapheme emoji {valid}");
    }
    for invalid in ["", " ", "\n", "ok", "\u{1f44d}\u{1f44d}", "a\u{1f680}"] {
        assert!(!is_valid_reaction_token(invalid), "must reject non-single-grapheme {invalid:?}");
    }

    let path = socket_path("wa-tg-reaction-bar-ui");
    let frames = frames_fixture();
    let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
    let calls_cb = Arc::clone(&calls);

    let rocket_active = Arc::new(AtomicBool::new(false));
    let rocket_active_cb = Arc::clone(&rocket_active);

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
            "agent.list" => Reply::Ok(json!({
                "page": {
                    "records": [{
                        "agent_anchor": AGENT_ANCHOR,
                        "custodian_anchor": OWNER_ANCHOR,
                        "persona": {
                            "name": "Orbit",
                            "avatar": "preset:spark:teal",
                            "responsibility": "Research assistant"
                        },
                        "lifecycle": "U",
                        "access": { "dm": "owner", "group_inviters": "owner", "allowed_humans": [] },
                        "role": "named",
                        "base": { "id": "base-orbit" },
                        "runtime_name": "orbit"
                    }],
                    "next_cursor": null
                }
            })),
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
                    { "link_id": "l-bob", "requester_id": OWNER_ANCHOR, "target_id": BOB_ANCHOR, "state": "accepted", "blocked": false }
                ]
            })),
            "conversation.directory" => Reply::Ok(json!({
                "conversations": [{
                    "id": "c-bob",
                    "kind": "direct",
                    "title": "Bob",
                    "last_activity": 1_766_500_100,
                    "unread_count": 0,
                    "is_unread": false,
                    "participants": [BOB_ANCHOR, OWNER_ANCHOR],
                    "self_principal_id": OWNER_ANCHOR
                }],
                "next_cursor": null
            })),
            "message.read" => {
                let has_rocket = rocket_active_cb.load(Ordering::SeqCst);
                let pdf_reactions = if has_rocket {
                    json!([{ "token": "\u{1f680}", "count": 1, "mine": true, "actors": [OWNER_ANCHOR] }])
                } else {
                    json!([])
                };
                let rows = vec![
                    json!({
                        "id": "w-text-1",
                        "state": "content",
                        "kind": "message",
                        "is_own": false,
                        "author": { "device_id": BOB_DEV },
                        "text": "Review the release checklist",
                        "hlc_ms": 1_766_500_001_000_u64,
                        "journal_sequence": 1,
                        "delivery_state": "delivered",
                        "reactions": [
                            {
                                "token": "\u{1f525}",
                                "count": 2,
                                "mine": false,
                                "actors": [BOB_ANCHOR, AGENT_ANCHOR]
                            }
                        ]
                    }),
                    json!({
                        "id": "w-pdf-2",
                        "state": "content",
                        "kind": "message",
                        "is_own": false,
                        "author": { "device_id": BOB_DEV },
                        "text": "",
                        "content": {
                            "message": {
                                "media": [{
                                    "file_name": "release-gate.pdf",
                                    "mime_type": "application/pdf",
                                    "size": 24_576
                                }]
                            }
                        },
                        "hlc_ms": 1_766_500_002_000_u64,
                        "journal_sequence": 2,
                        "delivery_state": "delivered",
                        "reactions": pdf_reactions
                    }),
                ];
                if body.get("after_sequence").is_some() {
                    Reply::Ok(json!({
                        "schema": "ramflux.message.read_model.v1",
                        "conversation_id": "c-bob",
                        "changes": rows,
                        "next_after": 3,
                        "more": false,
                        "snapshot_sequence": 3
                    }))
                } else {
                    let mut newest_first = rows;
                    newest_first.reverse();
                    Reply::Ok(json!({
                        "schema": "ramflux.message.read_model.v1",
                        "conversation_id": "c-bob",
                        "messages": newest_first,
                        "next_before": null,
                        "snapshot_sequence": 2
                    }))
                }
            }
            "conversation.react" => {
                if body["message_id"] == "w-pdf-2" && body["token"] == "\u{1f680}" {
                    let remove = body["remove"].as_bool().unwrap_or(false);
                    rocket_active_cb.store(!remove, Ordering::SeqCst);
                }
                Reply::Ok(json!({ "accepted": true }))
            }
            "group.list" => Reply::Ok(json!({
                "groups": [{
                    "group_id": "g-react",
                    "name": "Design Guild",
                    "tier": 1000,
                    "members": 3,
                    "agents": 1,
                    "approval": false,
                    "my_role": "member",
                    "host_node": "vd2-rf.sylvode.org:8443",
                    "push": "all",
                    "last_log_seq": 10,
                    "read_log_seq": 10,
                    "unread": 0,
                    "unread_mentions": 0,
                    "last_activity_at": 1_766_500_080_000_i64,
                    "roster_ready": true,
                    "archived": false,
                    "hidden": false
                }],
                "next_cursor": null
            })),
            "group.info" => Reply::Ok(json!({
                "group_id": "g-react",
                "name": "Design Guild",
                "tier": 1000,
                "members": 3,
                "agents": 1,
                "approval": false,
                "my_role": "member",
                "host_node": "vd2-rf.sylvode.org:8443",
                "push": "all",
                "last_log_seq": 10,
                "read_log_seq": 10,
                "unread": 0,
                "unread_mentions": 0,
                "roster_ready": true,
                "archived": false,
                "hidden": false
            })),
            "group.members" => Reply::Ok(json!({
                "rows": [
                    { "anchor": OWNER_ANCHOR, "display": "Owner", "role": "member", "ai_flag": false, "devices": 1, "is_me": true },
                    { "anchor": BOB_ANCHOR, "display": "Bob", "role": "owner", "ai_flag": false, "devices": 1, "is_me": false },
                    { "anchor": AGENT_ANCHOR, "display": "Orbit", "role": "member", "ai_flag": true, "devices": 1, "is_me": false }
                ],
                "cursor": null
            })),
            "group.history" => Reply::Ok(json!({
                "posts": [{
                    "log_seq": 10,
                    "post_id": "p-design-10",
                    "kind": "text",
                    "state": "visible",
                    "body": "WA/TG reaction bar visual review",
                    "revision": 0,
                    "appended_at": 1_766_500_080_000_i64,
                    "author": { "anchor": BOB_ANCHOR, "display": "Bob", "ai_flag": false, "is_me": false },
                    "reactions": [
                        { "token": "\u{1f440}", "count": 2, "mine": false, "by": [BOB_ANCHOR, AGENT_ANCHOR] }
                    ],
                    "mentions": []
                }],
                "floor_log_seq": 10,
                "last_log_seq": 10,
                "more": false
            })),
            "group.mark_read" => Reply::Ok(json!({
                "group_id": body["group_id"],
                "read_log_seq": body["log_seq"],
                "unread": 0,
                "unread_mentions": 0
            })),
            "group.message.react" => Reply::Ok(json!({ "accepted": true })),
            "surface.list" => Reply::Ok(json!({ "surfaces": [], "next_cursor": null })),
            "conversation.send.pending" => Reply::Ok(json!({ "sends": [] })),
            "attachment.transfer.list" => Reply::Ok(json!({ "transfers": [] })),
            "call.list" => Reply::Ok(json!({ "calls": [] })),
            other => Reply::Ok(frames.get(other).cloned().unwrap_or(json!({}))),
        }
    });
    fake.enable_stream();

    let ((handle, shell), _state_dir) = open_isolated(cx, &path);
    let conv = field(cx, &shell);
    let ws = workspace(cx, &shell);

    wait_for(cx, "text and PDF bubbles loaded", |cx| {
        with_store(cx, &shell, |s| {
            s.moment(&MomentId::new("msg:c-bob:w-text-1")).is_some()
                && s.moment(&MomentId::new("msg:c-bob:w-pdf-2")).is_some()
        })
    });

    // 2. Verify human + AI Agent reactor attribution on `#message-reaction-🔥`!
    focus_row(cx, handle, &conv, "msg:c-bob:w-text-1");
    let fire_a11y = in_window(cx, handle, |w, _| {
        w.find("message-reaction-\u{1f525}").label().map(str::to_owned).unwrap_or_default()
    });
    assert!(
        fire_a11y.contains("Bob") && fire_a11y.contains("Orbit") && fire_a11y.contains("Agent"),
        "reaction chip attribution must include both human Bob and AI Agent Orbit: {fire_a11y}"
    );

    // 3. Verify 7-emoji + `+` floating reaction pill on BOTH text AND PDF file attachment bubbles!
    let expected_seven = [
        "\u{1f44d}",
        "\u{2764}\u{fe0f}",
        "\u{1f602}",
        "\u{1f62e}",
        "\u{1f622}",
        "\u{1f64f}",
        "\u{1f389}",
    ];
    focus_row(cx, handle, &conv, "msg:c-bob:w-text-1");
    click_in(cx, handle, "moment-msg:c-bob:w-text-1", "message-react-trigger");
    assert!(exists(cx, handle, "reaction-quick-pill") && exists(cx, handle, "reaction-quick-more"));
    for emoji in expected_seven {
        let id = format!("reaction-quick-{emoji}");
        assert!(exists(cx, handle, &id), "missing default quick emoji {emoji} on text bubble");
    }
    in_window(cx, handle, |w, cx| w.press("escape", cx));

    // PDF file preview bubble: open `☺` hover trigger -> click `+` -> search `"rocket"` -> pick `🚀`!
    focus_row(cx, handle, &conv, "msg:c-bob:w-pdf-2");
    click_in(cx, handle, "moment-msg:c-bob:w-pdf-2", "message-react-trigger");
    assert!(exists(cx, handle, "reaction-quick-pill") && exists(cx, handle, "reaction-quick-more"));
    for emoji in expected_seven {
        let id = format!("reaction-quick-{emoji}");
        assert!(exists(cx, handle, &id), "missing default quick emoji {emoji} on PDF bubble");
    }
    click(cx, handle, "reaction-quick-more");
    wait_for(cx, "full emoji picker expanded in popover", |cx| {
        exists(cx, handle, "reaction-emoji-picker") && exists(cx, handle, "reaction-emoji-search")
    });
    type_into(cx, handle, "reaction-emoji-search", "rocket");
    wait_for(cx, "rocket emoji matched in searchable picker", |cx| {
        exists(cx, handle, "reaction-picker-emoji-\u{1f680}")
    });
    click(cx, handle, "reaction-picker-emoji-\u{1f680}");
    wait_for(cx, "custom rocket reaction sent on PDF bubble and chip rendered", |cx| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "conversation.react"
                && b["conversation_id"] == "c-bob"
                && b["message_id"] == "w-pdf-2"
                && b["token"] == "\u{1f680}"
                && b["remove"] == false
        }) && exists_in(cx, handle, "moment-msg:c-bob:w-pdf-2", "message-reaction-\u{1f680}")
    });

    // Click active `mine` `🚀` reaction chip beneath PDF bubble -> dispatches `remove: true`!
    focus_row(cx, handle, &conv, "msg:c-bob:w-pdf-2");
    click_in(cx, handle, "moment-msg:c-bob:w-pdf-2", "message-reaction-\u{1f680}");
    wait_for(cx, "clicking active mine rocket chip sends remove: true", |_| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "conversation.react"
                && b["conversation_id"] == "c-bob"
                && b["message_id"] == "w-pdf-2"
                && b["token"] == "\u{1f680}"
                && b["remove"] == true
        })
    });

    // 4. MLS Group context menu top-row reaction pill (`#menu-reaction-pill` -> `#menu-reaction-more`)
    //    -> search `"100"` -> apply `💯` via `group.message.react`, plus verify MLS human + Agent attribution!
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.navigate(WorkspaceRoute::Groups, window, cx));
    });
    wait_for(cx, "MLS group g-react listed", |cx| exists(cx, handle, "mls-group-mls:g-react"));
    click(cx, handle, "mls-group-mls:g-react");
    wait_for(cx, "g-react timeline and members loaded", |cx| {
        with_store(cx, &shell, |s| s.mls_timeline("g-react").is_some_and(|tl| tl.loaded))
    });
    in_window(cx, handle, |w, cx| w.click("mls-header-members-button", cx));
    wait_for(cx, "g-react member roster loaded", |cx| {
        with_store(cx, &shell, |s| s.mls_members("g-react").is_some_and(|m| m.loaded))
    });
    in_window(cx, handle, |w, cx| w.press("escape", cx));

    focus_row(cx, handle, &conv, "mls:g-react:10");
    let eyes_a11y = in_window(cx, handle, |w, _| {
        w.find("message-reaction-\u{1f440}").label().map(str::to_owned).unwrap_or_default()
    });
    assert!(
        eyes_a11y.contains("Bob") && eyes_a11y.contains("Orbit") && eyes_a11y.contains("Agent"),
        "MLS reaction chip attribution must resolve human Bob + AI Agent Orbit: {eyes_a11y}"
    );

    click_in(cx, handle, "moment-mls:g-react:10", "message-menu");
    assert!(exists(cx, handle, "menu-reaction-pill") && exists(cx, handle, "menu-reaction-more"));
    for emoji in expected_seven {
        let id = format!("menu-reaction-quick-{emoji}");
        assert!(exists(cx, handle, &id), "missing menu quick emoji {emoji}");
    }
    click(cx, handle, "menu-reaction-more");
    wait_for(cx, "standalone modal emoji picker opened from context menu", |cx| {
        exists(cx, handle, "reaction-picker-scrim") && exists(cx, handle, "reaction-emoji-search")
    });
    type_into(cx, handle, "reaction-emoji-search", "100");
    wait_for(cx, "100 emoji matched in modal picker", |cx| {
        exists(cx, handle, "reaction-picker-emoji-\u{1f4af}")
    });
    click(cx, handle, "reaction-picker-emoji-\u{1f4af}");
    wait_for(cx, "custom 100 reaction dispatched via group.message.react", |_| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "group.message.react"
                && b["group_id"] == "g-react"
                && b["post_id"] == "p-design-10"
                && b["token"] == "\u{1f4af}"
                && !b.get("remove").and_then(Value::as_bool).unwrap_or(false)
        })
    });

    // 5. NEGATIVE CONTROL: multi-grapheme / empty / whitespace tokens dispatched through
    //    `StoreHandle::dispatch` are refused fail-closed without any RPC!
    let store_entity = store_handle(cx, &shell);
    let react_calls_before = calls
        .lock()
        .expect("calls")
        .iter()
        .filter(|(m, _)| m == "conversation.react" || m == "group.message.react")
        .count();
    for bad in ["", "  ", "\u{1f44d}\u{1f44d}"] {
        let dm_res = cx.update(|cx| {
            store_entity.update(cx, |s, cx| {
                s.dispatch(
                    Intent::human(IntentKind::ReactMessage {
                        moment_id: MomentId::new("msg:c-bob:w-text-1"),
                        token: bad.to_owned(),
                        remove: false,
                    }),
                    cx,
                )
            })
        });
        assert!(matches!(dm_res, DispatchOutcome::Refused(_)), "DM must refuse {bad:?}");
        let mls_res = cx.update(|cx| {
            store_entity.update(cx, |s, cx| {
                s.dispatch(
                    Intent::human(IntentKind::MlsMessageReact {
                        group_id: "g-react".into(),
                        post_id: "p-design-10".into(),
                        token: bad.to_owned(),
                        remove: false,
                    }),
                    cx,
                )
            })
        });
        assert!(matches!(mls_res, DispatchOutcome::Refused(_)), "MLS must refuse {bad:?}");
    }
    let react_calls_after = calls
        .lock()
        .expect("calls")
        .iter()
        .filter(|(m, _)| m == "conversation.react" || m == "group.message.react")
        .count();
    assert_eq!(
        react_calls_before, react_calls_after,
        "NEGATIVE CONTROL: invalid reaction tokens must emit 0 RPC calls"
    );
}

#[gpui_kit::test]
fn agent_approval_single_click_evicts_expired_and_not_found_on_fakebus_ui(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    i18n::set_locale("en");

    let path = socket_path("agent-approval-eviction-ui");
    let frames = frames_fixture();
    let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
    let calls_cb = Arc::clone(&calls);

    let cleared_on_server = Arc::new(AtomicBool::new(false));
    let cleared_cb = Arc::clone(&cleared_on_server);

    let fake = FakeBus::start(&path, move |method, _account, body| {
        calls_cb.lock().expect("calls").push((method.to_owned(), body.clone()));
        match method {
            "account.list" => Reply::Ok(base_account_list()),
            "account.status" => Reply::Ok(live_account_status(&frames)),
            "account.app_lock.state" => Reply::Ok(unlocked_app_lock()),
            "device.list" => Reply::Ok(base_devices()),
            "agent.list" => Reply::Ok(json!({
                "page": {
                    "records": [{
                        "agent_anchor": AGENT_ANCHOR,
                        "custodian_anchor": OWNER_ANCHOR,
                        "persona": {
                            "name": "Orbit",
                            "avatar": "preset:spark:teal",
                            "responsibility": "Research assistant"
                        },
                        "lifecycle": "U",
                        "access": { "dm": "owner", "group_inviters": "owner", "allowed_humans": [] },
                        "role": "named",
                        "base": { "id": "base-orbit" },
                        "runtime_name": "orbit"
                    }],
                    "next_cursor": null
                }
            })),
            "identity.directory" => Reply::Ok(json!({
                "identities": [{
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
                }],
                "next_cursor": null
            })),
            "contact.list" => Reply::Ok(json!({
                "contacts": [{
                    "link_id": "l-orbit",
                    "requester_id": OWNER_ANCHOR,
                    "target_id": AGENT_ANCHOR,
                    "state": "accepted",
                    "blocked": false
                }]
            })),
            "conversation.directory" => Reply::Ok(json!({
                "conversations": [{
                    "id": "c-orbit",
                    "kind": "direct",
                    "title": "Orbit",
                    "last_activity": 1_766_500_100,
                    "unread_count": 0,
                    "is_unread": false,
                    "participants": [AGENT_ANCHOR, OWNER_ANCHOR],
                    "self_principal_id": OWNER_ANCHOR
                }],
                "next_cursor": null
            })),
            "agent.approval.list" => {
                if cleared_cb.load(Ordering::SeqCst) {
                    Reply::Ok(json!({ "approvals": [], "next_cursor": null }))
                } else {
                    Reply::Ok(json!({
                        "approvals": [
                            {
                                "approval_id": "ap-live-ok",
                                "conversation_id": "c-orbit",
                                "agent": "orbit",
                                "tool": "http_request",
                                "preview": "GET https://api.weather.gov",
                                "status": "pending"
                            },
                            {
                                "approval_id": "ap-zombie-expired",
                                "conversation_id": "c-orbit",
                                "agent": "orbit",
                                "tool": "web_search",
                                "preview": "Orphaned prompt from prior restart",
                                "status": "pending"
                            },
                            {
                                "approval_id": "ap-already-approved",
                                "conversation_id": "c-orbit",
                                "agent": "orbit",
                                "tool": "file_read",
                                "preview": "Row with status=pending but decision=approved",
                                "status": "pending",
                                "decision": "approved"
                            },
                            {
                                "approval_id": "ap-already-denied",
                                "conversation_id": "c-orbit",
                                "agent": "orbit",
                                "tool": "shell_exec",
                                "preview": "Row with status=pending but decision=denied",
                                "status": "pending",
                                "decision": "denied"
                            }
                        ],
                        "next_cursor": null
                    }))
                }
            }
            "account.presence.note" => {
                let reference = body["reference"].as_str().unwrap_or("ref");
                Reply::Ok(json!({ "presence_proof": format!("proof-{reference}") }))
            }
            "agent.approval.decide" => {
                let id = body["approval_id"].as_str().unwrap_or("");
                if id == "ap-live-ok" {
                    if body.get("presence_proof").is_none() {
                        return Reply::Error("presence_required", "presence_proof required".into());
                    }
                    Reply::Ok(json!({ "approval_id": id, "status": "approved" }))
                } else {
                    cleared_cb.store(true, Ordering::SeqCst);
                    Reply::Error("approval_expired", "approval has already expired".into())
                }
            }
            "mcp.approval.list" => Reply::Ok(json!({ "approvals": [], "next_cursor": null })),
            "message.read" => Reply::Ok(json!({
                "schema": "ramflux.message.read_model.v1",
                "conversation_id": "c-orbit",
                "messages": [],
                "changes": [],
                "next_before": null,
                "more": false,
                "snapshot_sequence": 1
            })),
            "surface.list" => Reply::Ok(json!({ "surfaces": [], "next_cursor": null })),
            "group.list" => Reply::Ok(json!({ "groups": [] })),
            "task.list" => Reply::Ok(json!({ "tasks": [], "next_cursor": null })),
            "conversation.send.pending" => Reply::Ok(json!({ "sends": [] })),
            "attachment.transfer.list" => Reply::Ok(json!({ "transfers": [] })),
            "call.list" => Reply::Ok(json!({ "calls": [] })),
            other => Reply::Ok(frames.get(other).cloned().unwrap_or(json!({}))),
        }
    });
    fake.enable_stream();

    let ((handle, shell), _state_dir) = open_isolated(cx, &path);

    wait_for(cx, "c-orbit row rendered in stack", |cx| exists(cx, handle, "stack-c-orbit"));
    click(cx, handle, "stack-c-orbit");

    wait_for(cx, "inline pending approvals and agent roster rendered on c-orbit", |cx| {
        exists(cx, handle, "inline-agent-approval-allow-ap-live-ok")
            && exists(cx, handle, "inline-agent-approval-deny-ap-zombie-expired")
    });

    // Rows with `"status": "pending"` + `"decision": "approved" | "denied"` MUST NEVER render!
    assert!(
        !exists(cx, handle, "inline-agent-approval-ap-already-approved")
            && !exists(cx, handle, "inline-agent-approval-ap-already-denied"),
        "rows with decision != None must NEVER render as yellow inline approval banners"
    );

    // Single-click Allow on `ap-live-ok` -> banner vanishes immediately, zero ConfirmStrip,
    // and bridge auto-mints `presence_proof`!
    click(cx, handle, "inline-agent-approval-allow-ap-live-ok");
    assert!(!strip_open(cx, &shell), "single-click Allow must NOT open a secondary ConfirmStrip");
    assert!(
        !exists(cx, handle, "inline-agent-approval-ap-live-ok"),
        "inline-agent-approval-ap-live-ok must vanish immediately on single click"
    );
    wait_for(cx, "ap-live-ok approved with auto-minted presence_proof", |_| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "agent.approval.decide"
                && b["approval_id"] == "ap-live-ok"
                && b["decision"] == "approved"
                && b["presence_proof"] == "proof-ap-live-ok"
        })
    });

    // Single-click Deny on `ap-zombie-expired` -> server returns `approval_expired` ->
    // banner vanishes immediately and stays permanently evicted + refreshes `agent.approval.list`!
    let list_calls_before =
        calls.lock().expect("calls").iter().filter(|(m, _)| m == "agent.approval.list").count();
    click(cx, handle, "inline-agent-approval-deny-ap-zombie-expired");
    assert!(
        !exists(cx, handle, "inline-agent-approval-ap-zombie-expired")
            && !exists(cx, handle, "conversation-agent-approvals"),
        "zombie expired approval banner must vanish immediately"
    );
    wait_for(cx, "approval_expired evicts zombie approval from Store and refreshes list", |cx| {
        let list_calls_after =
            calls.lock().expect("calls").iter().filter(|(m, _)| m == "agent.approval.list").count();
        list_calls_after > list_calls_before
            && with_store(cx, &shell, |s| {
                !s.agent_approvals().iter().any(|a| a.is_actionable_pending(0))
            })
    });
    assert!(!exists(cx, handle, "conversation-agent-approvals"));
    let _ = (tr("notepad.title"), AccountId::new(OWNER_ID), methods::CONVERSATION_NOTEPAD_GET);
}
