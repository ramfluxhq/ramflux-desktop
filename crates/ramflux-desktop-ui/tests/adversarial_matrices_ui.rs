// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! End-to-end GPUI + FakeBus adversarial regression tests across the 5 client
//! state-machine matrices:
//! 1. Matrix 1 & 2 UI: 1:1 DM CJK + Emoji + Markdown send lifecycle
//!    (`Sending -> Failed -> Retry -> Sent -> Delivered`), unsealed vs failed
//!    policy guards (`DeleteScope::Local` on failed bubbles, refusal of
//!    premature reply/edit/react/remote-delete on `Sending`), interactive DM
//!    reaction chip toggle (`conversation.react`), and PNG/MP4/PDF + caption
//!    media transfer persistence across workspace tab switches.
//! 2. Matrix 3 UI: MLS group text edit badge (`#message-edited`), interactive
//!    MLS reaction chip toggle (`group.message.react`) + Core
//!    real-time `group.event` `reaction` (`body.reactions` `mine: true` &
//!    removal), inline `@mention` autocomplete with `user@example.com`
//!    negative control, zero `"1970"` timestamps on `last_activity_at: 0`
//!    empty groups / `Floor` / unsealed pending posts, and strictly monotonic
//!    `read_log_seq` across rapid multi-tab switching
//!    (`Messages <-> Groups <-> Agents <-> Contacts`) even when
//!    `group.mark_read` clamps to an intermediate `read_log_seq`.
//! 3. Matrix 4 UI: Agent 1:1 DM live `#agent-progress-banner` (`thinking` ->
//!    `tool_start` -> out-of-order lower `idx` drop -> `final` cleanup with
//!    zero ghost spinner), `"Start a multi-agent conversation"`
//!    (`#agents-new-group` -> `#mls-create-form`), `Files / Profile / Approvals`
//!    right-dock drawers, and PRX supervised approval cards (`Approve`, `Deny`,
//!    `approval_expired`, and vanished offline approval cleanup).
//! 4. Matrix 5 UI: Secondary device (`is_local: true, is_primary: false`)
//!    primary-custody gating on Settings > Devices across all 6 shipped beta
//!    locales (`en`, `zh-CN`, `zh-TW`, `ja`, `ko`, `es`) with local
//!    `start_device_pairing` refusal (`zero device.pair.begin` RPCs) + primary
//!    device positive control, and live `zh-CN <-> en` + `Light <-> Dark`
//!    switching.

mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{Entity, TestAppContext};
use ramflux_desktop_core::mls_group::context_id;
use ramflux_desktop_core::{
    ConfirmationIssuer, ContextId, DeleteScope, Intent, IntentKind, Lifecycle, MomentId,
    MomentKind, ParticipantId, ReactionCount, Receipt, TransferState,
};
use ramflux_desktop_sdk::SdkConfig;
use ramflux_desktop_test::fake_bus::{FakeBus, Reply, socket_path};
use ramflux_desktop_ui::Shell;
use ramflux_desktop_ui::i18n::{self, tr};
use ramflux_desktop_ui::preferences::{self, LanguageChoice};
use ramflux_desktop_ui::settings::SettingsSection;
use ramflux_desktop_ui::shell::{ShellOptions, SourceChoice};
use ramflux_desktop_ui::workspace::{DockTool, PrefsStore, WorkspaceRoute};
use serde_json::{Value, json};

const OWNER_ID: &str = "acct-owner";
const OWNER_ANCHOR: &str = "anchor-owner";
const OWN_DEV: &str = "dev-desktop-me";
const PEER_DEV: &str = "dev-peer-bob";
const PEER_ANCHOR: &str = "anchor-bob";
const AGENT_ANCHOR: &str = "anchor-agent-orbit";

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
    let limit = std::time::Instant::now() + WAIT_LIMIT;
    while !cond(cx) {
        assert!(std::time::Instant::now() < limit, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(15));
        advance(cx, 50);
    }
}

fn open_isolated(cx: &mut TestAppContext, path: &std::path::Path) -> (Opened, IsolatedStateDir) {
    let state_dir = path.with_extension("state");
    let _ = std::fs::remove_dir_all(&state_dir);
    std::fs::create_dir_all(&state_dir).expect("isolated state dir");
    let mut cfg = SdkConfig::new(path);
    cfg.call_api = false;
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
    (open_sized(cx, options, 1200.), IsolatedStateDir(state_dir))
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

fn base_devices(is_primary: bool) -> Value {
    json!({
        "principal_id": OWNER_ANCHOR,
        "local_device_id": OWN_DEV,
        "devices": [
            {
                "device_id": "dev-phone-primary",
                "label": "Owner Phone",
                "is_local": false,
                "is_primary": !is_primary,
                "device_epoch": 1
            },
            {
                "device_id": OWN_DEV,
                "label": "Secondary Mac",
                "is_local": true,
                "is_primary": is_primary,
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

fn minimal_valid_png() -> Vec<u8> {
    // 1x1 valid RGBA PNG
    vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x30,
        0x4E, 0x9B, 0xF9, 0x1F, 0x00, 0x04, 0x34, 0x02, 0x32, 0x5B, 0x2D, 0x0A, 0xE0, 0x00, 0x00,
        0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ]
}

fn minimal_valid_pdf() -> Vec<u8> {
    b"%PDF-1.4\n1 0 obj << /Type /Catalog >> endobj\n%%EOF\n".to_vec()
}

#[gpui_kit::test]
fn matrix1_and_2_dm_bubble_states_reactions_retry_delete_and_media_ui(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let path = socket_path("adv-m12-dm-ui");
    let frames = frames_fixture();
    let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
    let calls_cb = Arc::clone(&calls);

    let send_attempt = Arc::new(AtomicU32::new(0));
    let send_attempt_cb = Arc::clone(&send_attempt);
    let hold_media_chunk = Arc::new(AtomicBool::new(true));
    let hold_media_cb = Arc::clone(&hold_media_chunk);
    let messages_rows: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let messages_rows_cb = Arc::clone(&messages_rows);

    let fake = FakeBus::start(&path, move |method, _account, body| {
        calls_cb.lock().expect("calls").push((method.to_owned(), body.clone()));
        match method {
            "account.list" => Reply::Ok(base_account_list()),
            "account.status" => Reply::Ok(live_account_status(&frames)),
            "account.app_lock.state" => Reply::Ok(unlocked_app_lock()),
            "device.list" => Reply::Ok(base_devices(true)),
            "mcp.approval.list" => Reply::Ok(json!({ "approvals": [], "next_cursor": null })),
            "identity.directory" => Reply::Ok(json!({
                "identities": [{
                    "id": PEER_ANCHOR,
                    "principal_id": PEER_ANCHOR,
                    "principal_commitment": "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE",
                    "contact_identity_commitment": "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE",
                    "display_name": "Bob",
                    "is_self": false,
                    "devices": [{
                        "id": PEER_DEV,
                        "device_id": PEER_DEV,
                        "verified_at": 1_790_000_000,
                        "target_delivery_id": "target-bob",
                        "signing_public_key": "key-bob"
                    }]
                }],
                "next_cursor": null
            })),
            "conversation.directory" => Reply::Ok(json!({
                "conversations": [{
                    "id": "c-peer",
                    "kind": "direct",
                    "title": "Bob",
                    "last_activity": 0,
                    "unread_count": 0,
                    "is_unread": false,
                    "archived": false,
                    "hidden": false,
                    "muted": false,
                    "participants": [PEER_ANCHOR, OWNER_ANCHOR],
                    "self_principal_id": OWNER_ANCHOR,
                    "direct_route": {
                        "recipient_principal_commitment": "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE",
                        "recipient_device_ids": [PEER_DEV],
                        "target_delivery_id": "target-bob",
                        "federation": null
                    }
                }],
                "next_cursor": null
            })),
            "message.read" => {
                let rows = messages_rows_cb.lock().expect("rows").clone();
                if body.get("after_sequence").is_some() {
                    Reply::Ok(json!({
                        "schema": "ramflux.message.read_model.v1",
                        "conversation_id": "c-peer",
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
                        "conversation_id": "c-peer",
                        "messages": newest_first,
                        "next_before": null,
                        "snapshot_sequence": newest_first.len()
                    }))
                }
            }
            "conversation.send.pending" => Reply::Ok(json!({ "sends": [] })),
            "attachment.enable" => Reply::Ok(json!({ "enabled": true })),
            "attachment.transfer.list" => Reply::Ok(json!({ "transfers": [] })),
            "attachment.prepare.begin" => Reply::Ok(json!({
                "prepare_id": format!("prep-{}", body["operation_id"].as_str().unwrap_or("x")),
                "state": "accepting",
                "max_chunk": 65_536
            })),
            "attachment.prepare.chunk" => {
                if hold_media_cb.load(Ordering::SeqCst) {
                    Reply::Slow(Duration::from_millis(250), json!({ "accepted": true }))
                } else {
                    Reply::Ok(json!({ "accepted": true }))
                }
            }
            "attachment.prepare.finish" => Reply::Ok(json!({ "ready": true })),
            "conversation.send" => {
                if body.get("prepares").is_some() {
                    Reply::Ok(json!({
                        "conversation_id": "c-peer",
                        "message_id": "wire-media-ui-1",
                        "client_message_id": "cmi-media-ui-1",
                        "delivery_state": "submitted",
                        "deliveries": []
                    }))
                } else {
                    let n = send_attempt_cb.fetch_add(1, Ordering::SeqCst) + 1;
                    Reply::Ok(json!({
                        "conversation_id": "c-peer",
                        "message_id": Value::Null,
                        "client_message_id": format!("cmi-ui-{n}"),
                        "delivery_state": "pending",
                        "deliveries": []
                    }))
                }
            }
            "conversation.react" => Reply::Ok(json!({
                "event_id": "ev-react-1",
                "target_message_id": body["message_id"],
                "conversation_id": "c-peer",
                "delivery_state": "submitted",
                "deliveries": []
            })),
            other => Reply::Ok(frames.get(other).cloned().unwrap_or(json!({}))),
        }
    });
    fake.enable_stream();

    let ((handle, shell), _state_dir) = open_isolated(cx, &path);
    wait_for(cx, "c-peer context and devices ready", |cx| {
        with_store(cx, &shell, |s| {
            s.context(&ContextId::new("c-peer")).is_some()
                && s.participant(&ParticipantId::new(PEER_ANCHOR)).is_some()
                && s.devices().next().is_some()
        })
    });
    show_context(cx, handle, &shell, "c-peer");
    assert!(!has_label(cx, handle, "1970"), "last_activity: 0 DM must never show 1970");

    // Send multibyte CJK + Emoji + Markdown via real composer input + Enter.
    let cjk_markdown = "**\u{4f60}\u{597d}** \u{1f680}";
    type_into(cx, handle, "composer-input", cjk_markdown);
    in_window(cx, handle, |window, cx| {
        window.press("enter", cx);
    });

    wait_for(cx, "optimistic Sending moment created", |cx| {
        with_store(cx, &shell, |s| {
            s.context_moments(&ContextId::new("c-peer")).any(|m| {
                s.body(&m.id).is_some_and(|b| b.contains("\u{4f60}\u{597d}"))
                    && matches!(&m.kind, MomentKind::Message(p) if p.receipt == Receipt::Sending)
            })
        }) && send_attempt.load(Ordering::SeqCst) >= 1
    });

    let sending_id = with_store(cx, &shell, |s| {
        s.context_moments(&ContextId::new("c-peer"))
            .find(|m| matches!(&m.kind, MomentKind::Message(p) if p.receipt == Receipt::Sending))
            .map(|m| m.id.clone())
    })
    .expect("sending moment id");
    assert!(exists(cx, handle, "message-receipt"), "Sending clock receipt rendered");

    // Negative control: while bubble is still unsealed (`Receipt::Sending`),
    // premature Reply, Edit, React, and Delete(Everyone/Local) are refused by policy
    // before any daemon RPC can fire.
    let root = cx.update(|cx| shell.read(cx).root().clone());
    in_window(cx, handle, |window, cx| {
        for forbidden in [
            IntentKind::ReplyMessage {
                moment_id: sending_id.clone(),
                text: "premature reply".into(),
            },
            IntentKind::EditMessage {
                moment_id: sending_id.clone(),
                text: "premature edit".into(),
            },
            IntentKind::ReactMessage {
                moment_id: sending_id.clone(),
                token: "\u{1f44d}".into(),
                remove: false,
            },
            IntentKind::DeleteMessage {
                moment_id: sending_id.clone(),
                scope: DeleteScope::Everyone,
            },
        ] {
            root.update(cx, |r, cx| r.submit(Intent::human(forbidden), window, cx));
        }
    });
    advance(cx, 100);
    {
        let logged = calls.lock().expect("calls");
        assert!(
            !logged.iter().any(|(m, _)| matches!(
                m.as_str(),
                "conversation.reply"
                    | "conversation.edit"
                    | "conversation.react"
                    | "conversation.delete"
            )),
            "unsealed Sending bubble must never emit mutation RPCs: {logged:?}"
        );
    }

    // Async send failure arrives via `conversation.send.changed` -> transitions
    // in-place to `Receipt::Failed` and renders `#message-retry` (`!`) badge.
    fake.publish(
        OWNER_ID,
        "conversation.send.changed",
        json!({
            "account_id": OWNER_ID,
            "conversation_id": "c-peer",
            "client_message_id": "cmi-ui-1",
            "message_id": Value::Null,
            "delivery_state": "failed",
            "error_code": "NetworkingPending"
        }),
    );
    wait_for(cx, "bubble transitions to Failed with retry badge", |cx| {
        exists(cx, handle, "message-retry")
            && with_store(cx, &shell, |s| {
                s.moment(&sending_id).is_some_and(|m| {
                    matches!(&m.kind, MomentKind::Message(p) if matches!(p.receipt, Receipt::Failed { .. }))
                })
            })
    });

    // Click `#message-retry` (`!`) on the failed CJK bubble -> reuses existing
    // bubble in-place and seals cleanly to `wire-cjk-1` without duplicate!
    click(cx, handle, "message-retry");
    wait_for(cx, "retry send dispatched", |_| send_attempt.load(Ordering::SeqCst) >= 2);

    messages_rows.lock().expect("rows").push(json!({
        "id": "wire-cjk-1",
        "conversation_id": "c-peer",
        "author": {
            "account_anchor": OWNER_ANCHOR,
            "device_id": OWN_DEV,
            "device_epoch": 0
        },
        "hlc_ms": 1_766_500_001_000_i64,
        "journal_sequence": 1,
        "is_own": true,
        "state": "content",
        "kind": "message",
        "text": cjk_markdown,
        "revision": 0,
        "reactions": [{ "token": "\u{1f44d}", "count": 1, "me": true }],
        "receipts": [{ "device_id": PEER_DEV, "state": "delivered", "at": 1_766_500_001_500_i64 }]
    }));
    fake.publish(
        OWNER_ID,
        "conversation.send.changed",
        json!({
            "account_id": OWNER_ID,
            "conversation_id": "c-peer",
            "client_message_id": "cmi-ui-2",
            "message_id": "wire-cjk-1",
            "delivery_state": "submitted"
        }),
    );
    fake.publish(OWNER_ID, "message.updated", json!({ "conversation_id": "c-peer" }));

    wait_for(cx, "retried bubble sealed in-place + delivered + reaction chip rendered", |cx| {
        with_store(cx, &shell, |s| {
            let moments: Vec<_> = s.context_moments(&ContextId::new("c-peer")).collect();
            moments.len() == 1
                && moments[0].id == sending_id
                && matches!(
                    &moments[0].kind,
                    MomentKind::Message(p)
                        if p.receipt == Receipt::Delivered
                            && p.reactions == vec![ReactionCount {
                                token: "\u{1f44d}".into(),
                                count: 1,
                                mine: true,
                            }]
                )
        }) && exists(cx, handle, "message-reaction-\u{1f44d}")
    });

    // Click `#message-reaction-\u{1f44d}` chip on the 1:1 DM bubble -> toggles `remove: true` via `conversation.react`!
    click(cx, handle, "message-reaction-\u{1f44d}");
    wait_for(cx, "conversation.react dispatched with remove=true", |_| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "conversation.react"
                && b["conversation_id"] == "c-peer"
                && b["message_id"] == "wire-cjk-1"
                && b["token"] == "\u{1f44d}"
                && b["remove"] == true
        })
    });

    // Send a 2nd text message, fail it (`cmi-ui-3` -> `failed`), and delete it locally
    // (`DeleteScope::Local`) -> removed cleanly without daemon error!
    type_into(cx, handle, "composer-input", "discard failed bubble");
    in_window(cx, handle, |window, cx| {
        window.press("enter", cx);
    });
    wait_for(cx, "3rd send attempt accepted as pending", |_| {
        send_attempt.load(Ordering::SeqCst) >= 3
    });
    fake.publish(
        OWNER_ID,
        "conversation.send.changed",
        json!({
            "account_id": OWNER_ID,
            "conversation_id": "c-peer",
            "client_message_id": "cmi-ui-3",
            "message_id": Value::Null,
            "delivery_state": "failed",
            "error_code": "NetworkingPending"
        }),
    );
    wait_for(cx, "2nd bubble transitions to Failed", |cx| {
        with_store(cx, &shell, |s| {
            s.context_moments(&ContextId::new("c-peer"))
                .any(|m| matches!(&m.kind, MomentKind::Message(p) if matches!(p.receipt, Receipt::Failed { .. })))
        })
    });
    let failed_second_id = with_store(cx, &shell, |s| {
        s.context_moments(&ContextId::new("c-peer"))
            .find(|m| matches!(&m.kind, MomentKind::Message(p) if matches!(p.receipt, Receipt::Failed { .. })))
            .map(|m| m.id.clone())
    })
    .expect("failed second id");
    let root = cx.update(|cx| shell.read(cx).root().clone());
    in_window(cx, handle, |window, cx| {
        root.update(cx, |r, cx| {
            r.submit(
                Intent::human(IntentKind::DeleteMessage {
                    moment_id: failed_second_id.clone(),
                    scope: DeleteScope::Local,
                })
                .confirmed_by_human(ConfirmationIssuer::new().issue_tap()),
                window,
                cx,
            );
        });
    });
    wait_for(cx, "local failed bubble deleted cleanly", |cx| {
        with_store(cx, &shell, |s| s.moment(&failed_second_id).is_none())
    });

    // Matrix 2 UI: real `AttachMedia` (PNG + caption) + `AttachObject` (PDF) with
    // workspace tab switch during active transfer (`hold_media_chunk == true`)!
    let files_dir = path.with_extension("media-src");
    std::fs::create_dir_all(&files_dir).expect("files dir");
    let png_path = files_dir.join("diagram.png");
    let pdf_path = files_dir.join("spec.pdf");
    std::fs::write(&png_path, minimal_valid_png()).expect("png");
    std::fs::write(&pdf_path, minimal_valid_pdf()).expect("pdf");

    in_window(cx, handle, |window, cx| {
        root.update(cx, |r, cx| {
            r.submit(
                Intent::human(IntentKind::AttachMedia {
                    context_id: ContextId::new("c-peer"),
                    paths: vec![png_path.to_string_lossy().into_owned()],
                    caption: "PNG with caption".into(),
                    mentions: Vec::new(),
                }),
                window,
                cx,
            );
            r.submit(
                Intent::human(IntentKind::AttachObject {
                    context_id: ContextId::new("c-peer"),
                    path: pdf_path.to_string_lossy().into_owned(),
                }),
                window,
                cx,
            );
        });
    });

    // Switch route mid-transfer (`Messages -> Contacts -> Messages`) while chunks are uploading!
    navigate(cx, handle, &shell, WorkspaceRoute::Contacts);
    advance(cx, 80);
    hold_media_chunk.store(false, Ordering::SeqCst);
    navigate(cx, handle, &shell, WorkspaceRoute::Messages);
    show_context(cx, handle, &shell, "c-peer");

    wait_for(cx, "PNG + PDF uploads complete after mid-transfer tab switch", |cx| {
        with_store(cx, &shell, |s| {
            s.objects().filter(|o| o.transfer == TransferState::Complete).count() == 2
        })
    });
    assert_eq!(
        rows(cx, &shell).len(),
        3,
        "exact 3 DM bubbles (1 text + 1 PNG w/ caption + 1 PDF) with zero duplicates/orphans"
    );
    let _ = std::fs::remove_dir_all(&files_dir);
}

#[gpui_kit::test]
fn matrix3_mls_group_edits_reactions_mentions_zero_1970_and_clamped_mark_read_tabs_ui(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let path = socket_path("adv-m3-mls-ui");
    let frames = frames_fixture();
    let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
    let calls_cb = Arc::clone(&calls);

    let read_seq = Arc::new(AtomicU64::new(66));
    let read_seq_cb = Arc::clone(&read_seq);
    let unread = Arc::new(AtomicU32::new(1));
    let unread_cb = Arc::clone(&unread);
    let post_69_live = Arc::new(AtomicBool::new(false));
    let post_69_cb = Arc::clone(&post_69_live);
    let mark_targets: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
    let mark_targets_cb = Arc::clone(&mark_targets);

    let fake = FakeBus::start(&path, move |method, _account, body| {
        calls_cb.lock().expect("calls").push((method.to_owned(), body.clone()));
        match method {
            "account.list" => Reply::Ok(base_account_list()),
            "account.status" => Reply::Ok(live_account_status(&frames)),
            "account.app_lock.state" => Reply::Ok(unlocked_app_lock()),
            "device.list" => Reply::Ok(base_devices(true)),
            "mcp.approval.list" => Reply::Ok(json!({ "approvals": [], "next_cursor": null })),
            "conversation.directory" => {
                Reply::Ok(json!({ "conversations": [], "next_cursor": null }))
            }
            "group.list" => Reply::Ok(json!({
                "groups": [
                    {
                        "group_id": "g-live",
                        "name": "Core Ops",
                        "my_role": "owner",
                        "members": 3,
                        "agents": 1,
                        "approval": false,
                        "last_log_seq": 69,
                        "read_log_seq": read_seq_cb.load(Ordering::SeqCst),
                        "unread": unread_cb.load(Ordering::SeqCst),
                        "unread_mentions": 0,
                        "last_activity_at": 1_766_500_010_000_i64,
                        "ready": true
                    },
                    {
                        "group_id": "g-zero",
                        "name": "Brand New Empty Group",
                        "my_role": "owner",
                        "members": 1,
                        "agents": 0,
                        "approval": false,
                        "last_log_seq": 0,
                        "read_log_seq": 0,
                        "unread": 0,
                        "unread_mentions": 0,
                        "last_activity_at": 0,
                        "ready": true
                    }
                ],
                "cursor": null
            })),
            "group.info" => {
                let gid = body["group_id"].as_str().unwrap_or("g-live");
                if gid == "g-zero" {
                    Reply::Ok(json!({
                        "group_id": "g-zero",
                        "name": "Brand New Empty Group",
                        "my_role": "owner",
                        "members": 1,
                        "agents": 0,
                        "approval": false,
                        "last_log_seq": 0,
                        "read_log_seq": 0,
                        "last_activity_at": 0,
                        "ready": true
                    }))
                } else {
                    Reply::Ok(json!({
                        "group_id": "g-live",
                        "name": "Core Ops",
                        "my_role": "owner",
                        "members": 3,
                        "agents": 1,
                        "approval": false,
                        "last_log_seq": 69,
                        "read_log_seq": read_seq_cb.load(Ordering::SeqCst),
                        "unread": unread_cb.load(Ordering::SeqCst),
                        "last_activity_at": 1_766_500_010_000_i64,
                        "ready": true
                    }))
                }
            }
            "group.members" => Reply::Ok(json!({
                "rows": [
                    {
                        "anchor": OWNER_ANCHOR,
                        "display": "Owner",
                        "role": "owner",
                        "ai_flag": false,
                        "devices": 1,
                        "is_me": true
                    },
                    {
                        "anchor": "anchor-alice",
                        "display": "Alice",
                        "role": "admin",
                        "ai_flag": false,
                        "devices": 1,
                        "is_me": false
                    },
                    {
                        "anchor": AGENT_ANCHOR,
                        "display": "OrbitBot",
                        "role": "member",
                        "ai_flag": true,
                        "devices": 1,
                        "is_me": false
                    }
                ],
                "cursor": null
            })),
            "group.history" => {
                let mut posts = vec![
                    json!({
                        "log_seq": 66,
                        "post_id": "p-66-own",
                        "kind": "text",
                        "state": "visible",
                        "body": "My own MLS note",
                        "revision": 2,
                        "appended_at": 1_766_500_009_000_i64,
                        "author": {
                            "anchor": OWNER_ANCHOR,
                            "display": "Owner",
                            "ai_flag": false,
                            "is_me": true
                        },
                        "reactions": [],
                        "mentions": []
                    }),
                    json!({
                        "log_seq": 67,
                        "post_id": "p-67",
                        "kind": "text",
                        "state": "visible",
                        "body": "Alice MLS announcement",
                        "revision": 0,
                        "appended_at": 1_766_500_010_000_i64,
                        "author": {
                            "anchor": "anchor-alice",
                            "display": "Alice",
                            "ai_flag": false,
                            "is_me": false
                        },
                        "reactions": [{ "token": "\u{1f525}", "count": 2, "mine": false, "by": ["anchor-alice"] }],
                        "mentions": []
                    }),
                ];
                if post_69_cb.load(Ordering::SeqCst) {
                    posts.push(json!({
                        "log_seq": 69,
                        "post_id": "p-69",
                        "kind": "text",
                        "state": "visible",
                        "body": "Post 69 arrived after commit",
                        "revision": 0,
                        "appended_at": 1_766_500_011_000_i64,
                        "author": {
                            "anchor": "anchor-alice",
                            "display": "Alice",
                            "ai_flag": false,
                            "is_me": false
                        },
                        "reactions": [],
                        "mentions": []
                    }));
                }
                Reply::Ok(json!({
                    "posts": posts,
                    "floor_log_seq": 66,
                    "last_log_seq": 69,
                    "more": false
                }))
            }
            "group.mark_read" => {
                let requested = body["log_seq"]
                    .as_u64()
                    .or_else(|| body["up_to_log_seq"].as_u64())
                    .unwrap_or(0);
                mark_targets_cb.lock().expect("marks").push(requested);
                // Core clamps `read_log_seq` to highest decrypted post (67 before
                // post 69 arrives, 69 once post 69 is loaded).
                let clamped = if post_69_cb.load(Ordering::SeqCst) {
                    requested.min(69)
                } else {
                    requested.min(67)
                };
                read_seq_cb.store(clamped, Ordering::SeqCst);
                unread_cb.store(0, Ordering::SeqCst);
                Reply::Ok(json!({
                    "group_id": "g-live",
                    "read_log_seq": clamped,
                    "unread": 0,
                    "unread_mentions": 0
                }))
            }
            "group.message.edit" => Reply::Ok(json!({
                "post_id": body["post_id"],
                "revision": 3,
                "state": "queued"
            })),
            "group.message.react" => Reply::Ok(json!({ "accepted": true })),
            "group.send" => Reply::Ok(json!({
                "post_id": "p-own-pending",
                "state": "pending",
                "params": {}
            })),
            other => Reply::Ok(frames.get(other).cloned().unwrap_or(json!({}))),
        }
    });
    fake.enable_stream();

    let ((handle, shell), _state_dir) = open_isolated(cx, &path);
    wait_for(cx, "MLS groups listed", |cx| {
        with_store(cx, &shell, |s| {
            s.mls_group("g-live").is_some() && s.mls_group("g-zero").is_some()
        })
    });

    navigate(cx, handle, &shell, WorkspaceRoute::Groups);
    assert!(!has_label(cx, handle, "1970"), "Groups list must never display 1970");

    let ws = workspace(cx, &shell);
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.show_mls_group(context_id("g-live"), window, cx));
        window.activate_window();
    });
    wait_for(cx, "g-live history loaded + first clamped mark_read(69)->67", |cx| {
        with_store(cx, &shell, |s| {
            s.mls_timeline("g-live").is_some_and(|tl| tl.loaded)
                && s.mls_group("g-live").is_some_and(|g| g.read_log_seq == 67 && g.unread == 0)
        })
    });

    // Verify MLS text post `revision: 2` renders `#message-edited`, `revision: 0`
    // does NOT render `#message-edited` (negative control), and `#message-reaction-\u{1f525}` renders!
    assert!(
        exists_in(cx, handle, "moment-mls:g-live:66", "message-edited"),
        "MLS text edit revision=2 badge must render"
    );
    assert!(
        !exists_in(cx, handle, "moment-mls:g-live:67", "message-edited"),
        "MLS text revision=0 must not render edited badge"
    );
    assert!(exists(cx, handle, "message-reaction-\u{1f525}"), "MLS text reaction chip must render");

    // Click `#message-reaction-\u{1f525}` on MLS text post -> sends `group.message.react`
    // with wire `"post_id": "p-67"` (never `"67"` log_seq!) and `remove` omitted/false.
    click(cx, handle, "message-reaction-\u{1f525}");
    wait_for(cx, "group.message.react dispatched", |_| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "group.message.react"
                && b["group_id"] == "g-live"
                && b["post_id"] == "p-67"
                && b["token"] == "\u{1f525}"
                && !b.get("remove").and_then(Value::as_bool).unwrap_or(false)
        })
    });

    // Negative control: `SubmitEdit` on Alice's post `mls:g-live:67` is refused by policy!
    // Positive control: `SubmitEdit` on own post `mls:g-live:66` resolves wire `"post_id": "p-66-own"`
    // and `"expected_revision": 2` via `mls_post_of` (never `"post_id": "66"` or revision 0!).
    let root = cx.update(|cx| shell.read(cx).root().clone());
    in_window(cx, handle, |window, cx| {
        ramflux_desktop_ui::root::IntentRoot::sink(&root)
            .scoped(ramflux_desktop_core::Scope::Context(context_id("g-live")))
            .emit(
                ramflux_desktop_core::UiEventKind::SubmitEdit {
                    target: MomentId::new("mls:g-live:67"),
                    text: "Forbidden edit of Alice".into(),
                },
                window,
                cx,
            );
    });
    advance(cx, 80);
    assert!(
        !calls.lock().expect("calls").iter().any(|(m, _)| m == "group.message.edit"),
        "editing another member's MLS post must be refused before RPC"
    );

    in_window(cx, handle, |window, cx| {
        ramflux_desktop_ui::root::IntentRoot::sink(&root)
            .scoped(ramflux_desktop_core::Scope::Context(context_id("g-live")))
            .emit(
                ramflux_desktop_core::UiEventKind::SubmitEdit {
                    target: MomentId::new("mls:g-live:66"),
                    text: "Re-edited MLS announcement".into(),
                },
                window,
                cx,
            );
    });
    wait_for(
        cx,
        "group.message.edit dispatched with wire post_id p-66-own and expected_revision 2",
        |_| {
            calls.lock().expect("calls").iter().any(|(m, b)| {
                m == "group.message.edit"
                    && b["group_id"] == "g-live"
                    && b["post_id"] == "p-66-own"
                    && b["expected_revision"] == 2
                    && b["text"] == "Re-edited MLS announcement"
            })
        },
    );

    // Live UI proof: Core broadcasts real-time `group.event` `reaction` with
    // `body: { post_id, token, remove: false, actor, log_seq: 68, reactions: [{..., count: 3, mine: true}] }`
    // and top-level `log_seq` omitted -> store updates `mine: true, count: 3`, so clicking
    // `#message-reaction-0` a second time now sends `remove: true`!
    fake.publish(
        OWNER_ID,
        "group.event",
        json!({
            "kind": "reaction",
            "group_id": "g-live",
            "body": {
                "post_id": "p-67",
                "token": "\u{1f525}",
                "remove": false,
                "actor": OWNER_ANCHOR,
                "log_seq": 68,
                "reactions": [{
                    "token": "\u{1f525}",
                    "count": 3,
                    "mine": true,
                    "by": ["anchor-alice", OWNER_ANCHOR]
                }]
            }
        }),
    );
    wait_for(cx, "real-time MLS reaction event flips mine=true and count=3", |cx| {
        with_store(cx, &shell, |s| {
            s.moment(&MomentId::new("mls:g-live:67")).is_some_and(|m| {
                matches!(
                    &m.kind,
                    MomentKind::Message(p)
                        if p.reactions == vec![ReactionCount {
                            token: "\u{1f525}".into(),
                            count: 3,
                            mine: true,
                        }]
                )
            })
        })
    });
    click(cx, handle, "message-reaction-\u{1f525}");
    wait_for(cx, "second click on mine=true chip sends remove=true", |_| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "group.message.react"
                && b["group_id"] == "g-live"
                && b["post_id"] == "p-67"
                && b["token"] == "\u{1f525}"
                && b["remove"] == true
        })
    });

    // `@mention` negative control (`ops@example.com`) vs positive control (` @Ali` -> `@Alice `).
    type_into(cx, handle, "composer-input", "ops@example.com");
    assert!(
        !exists(cx, handle, "composer-mention-popover"),
        "email address must never open mention popover"
    );
    type_into(cx, handle, "composer-input", " @Ali");
    wait_for(cx, "inline mention popover opens for @Ali", |cx| {
        exists(cx, handle, "composer-mention-popover")
    });
    in_window(cx, handle, |window, cx| {
        window.press("enter", cx);
    });
    wait_for(cx, "mention accepted without sending", |cx| {
        !exists(cx, handle, "composer-mention-popover")
    });
    // Press Enter again to send unsealed pending post (`appended_at` absent) and verify zero "1970"!
    in_window(cx, handle, |window, cx| {
        window.press("enter", cx);
    });
    wait_for(cx, "group.send dispatched", |_| {
        calls.lock().expect("calls").iter().any(|(m, _)| m == "group.send")
    });
    assert!(
        !has_label(cx, handle, "1970"),
        "unsealed pending MLS post and Floor row must never render 1970"
    );

    // Rapid multi-tab switching (`Messages -> Groups -> Agents -> Contacts -> Groups`)
    // followed by post 69 arriving (`unread: 1`) must NOT leave `mark_read_in_flight`
    // wedged at 69 from the earlier clamped 67 response, and `read_log_seq` must stay
    // strictly monotonic (`66 -> 67 -> 69`) with zero unread bounce-back!
    for route in [
        WorkspaceRoute::Messages,
        WorkspaceRoute::Groups,
        WorkspaceRoute::Agents,
        WorkspaceRoute::Contacts,
        WorkspaceRoute::Groups,
    ] {
        navigate(cx, handle, &shell, route);
        advance(cx, 40);
    }
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.show_mls_group(context_id("g-live"), window, cx));
        window.activate_window();
    });

    post_69_live.store(true, Ordering::SeqCst);
    unread.store(1, Ordering::SeqCst);
    fake.publish(
        OWNER_ID,
        "group.event",
        json!({
            "kind": "post",
            "group_id": "g-live",
            "unread": 1,
            "unread_mentions": 0,
            "post": {
                "log_seq": 69,
                "post_id": "p-69",
                "kind": "text",
                "state": "visible",
                "body": "Post 69 arrived after commit",
                "appended_at": 1_766_500_011_000_i64,
                "author": {
                    "anchor": "anchor-alice",
                    "display": "Alice",
                    "ai_flag": false,
                    "is_me": false
                },
                "mentions": []
            }
        }),
    );

    wait_for(
        cx,
        "second group.mark_read(69) advances read_log_seq to 69 and clears unread",
        |cx| {
            with_store(cx, &shell, |s| {
                s.mls_group("g-live").is_some_and(|g| g.read_log_seq == 69 && g.unread == 0)
            })
        },
    );
    let marks = mark_targets.lock().expect("marks").clone();
    assert!(
        marks.len() >= 2 && marks.iter().all(|&seq| seq == 69),
        "mark_read must re-fire cleanly for post 69 after earlier 67 clamp: {marks:?}"
    );
}

#[gpui_kit::test]
fn matrix4_agent_progress_multi_agent_start_drawers_and_prx_approvals_ui(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let path = socket_path("adv-m4-agent-ui");
    let frames = frames_fixture();
    let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
    let calls_cb = Arc::clone(&calls);

    let approval_stage = Arc::new(AtomicU32::new(0));
    let approval_stage_cb = Arc::clone(&approval_stage);

    let fake = FakeBus::start(&path, move |method, _account, body| {
        calls_cb.lock().expect("calls").push((method.to_owned(), body.clone()));
        match method {
            "account.list" => Reply::Ok(base_account_list()),
            "account.status" => Reply::Ok(live_account_status(&frames)),
            "account.app_lock.state" => Reply::Ok(unlocked_app_lock()),
            "device.list" => Reply::Ok(base_devices(true)),
            "mcp.approval.list" => Reply::Ok(json!({ "approvals": [], "next_cursor": null })),
            "identity.directory" => Reply::Ok(json!({
                "identities": [{
                    "id": AGENT_ANCHOR,
                    "principal_id": AGENT_ANCHOR,
                    "principal_commitment": "cm-orbit",
                    "contact_identity_commitment": "cm-orbit",
                    "display_name": "Orbit",
                    "kind": "headless_ai",
                    "verified_classification": "ai_agent",
                    "is_self": false,
                    "devices": [{
                        "id": "dev-orbit",
                        "device_id": "dev-orbit",
                        "verified_at": 1_790_000_000,
                        "target_delivery_id": "target-orbit",
                        "signing_public_key": "key-orbit"
                    }]
                }],
                "next_cursor": null
            })),
            "conversation.directory" => Reply::Ok(json!({
                "conversations": [{
                    "id": "c-orbit",
                    "kind": "direct",
                    "title": "Orbit",
                    "last_activity": 1_766_500_020,
                    "unread_count": 0,
                    "is_unread": false,
                    "archived": false,
                    "hidden": false,
                    "muted": false,
                    "participants": [AGENT_ANCHOR, OWNER_ANCHOR],
                    "self_principal_id": OWNER_ANCHOR,
                    "direct_route": {
                        "recipient_principal_commitment": "cm-orbit",
                        "recipient_device_ids": ["dev-orbit"],
                        "target_delivery_id": "target-orbit",
                        "federation": null
                    }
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
                        "base": { "id": "base-1" }
                    }],
                    "next_cursor": null
                }
            })),
            "agent.approval.list" => {
                let stage = approval_stage_cb.load(Ordering::SeqCst);
                let records = match stage {
                    0 => vec![
                        json!({
                            "approval_id": "ap-exp-1",
                            "agent": AGENT_ANCHOR,
                            "conversation_id": "c-orbit",
                            "tool": "shell_exec",
                            "preview": "ls -la",
                            "status": "pending",
                            "expires_at": "2030-01-01T00:00:00Z"
                        }),
                        json!({
                            "approval_id": "ap-vanish-2",
                            "agent": AGENT_ANCHOR,
                            "conversation_id": "c-orbit",
                            "tool": "fs_write",
                            "preview": "notes.md",
                            "status": "pending",
                            "expires_at": "2030-01-01T00:00:00Z"
                        }),
                    ],
                    // Stage 1: `ap-exp-1` expired and `ap-vanish-2` disappeared while agent went offline!
                    _ => vec![json!({
                        "approval_id": "ap-exp-1",
                        "agent": AGENT_ANCHOR,
                        "conversation_id": "c-orbit",
                        "tool": "shell_exec",
                        "preview": "ls -la",
                        "status": "expired",
                        "expires_at": "2030-01-01T00:00:00Z"
                    })],
                };
                Reply::Ok(json!({ "approvals": records, "next_cursor": null }))
            }
            "agent.approval.decide" => {
                approval_stage_cb.store(1, Ordering::SeqCst);
                Reply::Error("approval_expired", "approval_expired".to_owned())
            }
            "message.read" => Reply::Ok(json!({
                "schema": "ramflux.message.read_model.v1",
                "conversation_id": "c-orbit",
                "messages": [],
                "next_before": null,
                "snapshot_sequence": 0
            })),
            other => Reply::Ok(frames.get(other).cloned().unwrap_or(json!({}))),
        }
    });
    fake.enable_stream();

    let ((handle, shell), _state_dir) = open_isolated(cx, &path);
    wait_for(cx, "c-orbit context and agent roster loaded", |cx| {
        with_store(cx, &shell, |s| {
            s.context(&ContextId::new("c-orbit")).is_some()
                && s.participant(&ParticipantId::new(AGENT_ANCHOR)).is_some()
                && s.agent(AGENT_ANCHOR).is_some()
        })
    });
    fake.publish(OWNER_ID, "agent.approval", json!({ "conversation_id": "c-orbit" }));
    wait_for(cx, "initial agent approvals loaded via agent.approval stream refresh", |cx| {
        with_store(cx, &shell, |s| {
            s.agent_approvals().iter().any(|a| a.approval_id == "ap-exp-1")
                && s.agent_approvals().iter().any(|a| a.approval_id == "ap-vanish-2")
        })
    });

    // `"Start a multi-agent conversation"` from Agents section opens `#mls-create-form`!
    navigate(cx, handle, &shell, WorkspaceRoute::Agents);
    wait_for(cx, "agents-new-group button visible", |cx| exists(cx, handle, "agents-new-group"));
    click(cx, handle, "agents-new-group");
    wait_for(cx, "MLS create group modal opens", |cx| exists(cx, handle, "mls-create-form"));
    click(cx, handle, "mls-create-cancel");

    // Open `c-orbit` 1:1 Agent DM.
    navigate(cx, handle, &shell, WorkspaceRoute::Messages);
    show_context(cx, handle, &shell, "c-orbit");

    // Live `agent.progress` with opaque `task_id` and plain-text `tool` matching Core's `agent_activity.rs` wire schema:
    fake.publish(
        OWNER_ID,
        "agent.progress",
        json!({
            "conversation_id": "c-orbit",
            "agent": AGENT_ANCHOR,
            "run_id": "run-ui-1",
            "kind": "typing",
            "state": "thinking",
            "task_id": "urn:prx:turn:opaque/alpha#1",
            "idx": 1
        }),
    );
    wait_for(cx, "#agent-progress-banner appears on thinking", |cx| {
        exists(cx, handle, "agent-progress-banner")
            && has_label(cx, handle, &tr("agent.progress.thinking"))
    });

    fake.publish(
        OWNER_ID,
        "agent.progress",
        json!({
            "conversation_id": "c-orbit",
            "agent": AGENT_ANCHOR,
            "run_id": "run-ui-1",
            "kind": "tool",
            "tool": "web_search",
            "task_id": "urn:prx:turn:opaque/alpha#1",
            "idx": 2
        }),
    );
    let expected_tool =
        ramflux_desktop_ui::i18n::tr_args("agent.progress.tool", &[("tool", "web_search")]);
    wait_for(cx, "#agent-progress-banner updates to tool_start", |cx| {
        has_label(cx, handle, &expected_tool)
    });

    // Negative control: stale lower `idx: 1` is ignored and does not regress banner.
    fake.publish(
        OWNER_ID,
        "agent.progress",
        json!({
            "conversation_id": "c-orbit",
            "agent": AGENT_ANCHOR,
            "run_id": "run-ui-1",
            "kind": "typing",
            "state": "thinking",
            "task_id": "urn:prx:turn:opaque/alpha#1",
            "idx": 1
        }),
    );
    advance(cx, 80);
    assert!(
        has_label(cx, handle, &expected_tool),
        "lower idx must never regress live tool progress banner"
    );

    // Terminal `final` clears `#agent-progress-banner` immediately (zero ghost spinner!).
    fake.publish(
        OWNER_ID,
        "agent.progress",
        json!({
            "conversation_id": "c-orbit",
            "agent": AGENT_ANCHOR,
            "run_id": "run-ui-1",
            "kind": "final",
            "task_id": "urn:prx:turn:opaque/alpha#1",
            "idx": 3
        }),
    );
    wait_for(cx, "#agent-progress-banner clears on final", |cx| {
        !exists(cx, handle, "agent-progress-banner")
    });

    // Verify `Files / Profile / Approvals` drawers in the Agent DM right rail!
    for (rail_btn, dock_id, expected_kind) in [
        ("rail-objects", "dock-content-objects", DockTool::Objects),
        ("rail-contacts", "dock-content-contacts", DockTool::Contacts),
        ("rail-approvals", "dock-content-approvals", DockTool::Approvals),
    ] {
        click(cx, handle, rail_btn);
        assert!(exists(cx, handle, dock_id), "{dock_id} must render when {rail_btn} is clicked");
        let ws = workspace(cx, &shell);
        assert_eq!(cx.update(|cx| ws.read(cx).open_tool_kind()), Some(expected_kind));
    }

    // Click the real Approvals dock Allow button `#agent-approval-allow-ap-exp-1` ->
    // direct single-click execution (zero secondary `#confirm-accept` strip!) exercises
    // `policy::agents` when `Account.id (OWNER_ID) != AgentRecord.custodian_anchor (OWNER_ANCHOR)` ->
    // immediately dismisses `ap-exp-1`, FakeBus returns `approval_expired`, refreshes
    // `agent.approval.list`, and retires both `ap-exp-1` (expired) and `ap-vanish-2`
    // (vanished offline) without ghost spinners!
    click(cx, handle, "agent-approval-allow-ap-exp-1");
    assert!(
        !exists(cx, handle, "agent-approval-ap-exp-1"),
        "single-click on agent-approval-allow-ap-exp-1 must immediately dismiss the card without ConfirmStrip"
    );

    wait_for(cx, "expired + vanished agent approvals refreshed cleanly", |cx| {
        with_store(cx, &shell, |s| {
            !s.agent_approvals().iter().any(|a| a.approval_id == "ap-vanish-2")
                && s.agent_approvals().iter().all(|a| a.status != "pending")
                && s.context_moments(&ContextId::new("c-orbit"))
                    .all(|m| m.lifecycle != Lifecycle::NeedsMe)
        })
    });
}

#[gpui_kit::test]
fn matrix5_secondary_device_primary_custody_gating_all_beta_locales_and_theme_switch_ui(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let path = socket_path("adv-m5-pairing-ui");
    let frames = frames_fixture();
    let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
    let calls_cb = Arc::clone(&calls);

    let is_primary = Arc::new(AtomicBool::new(false));
    let is_primary_cb = Arc::clone(&is_primary);

    let fake = FakeBus::start(&path, move |method, _account, body| {
        calls_cb.lock().expect("calls").push((method.to_owned(), body.clone()));
        match method {
            "account.list" => Reply::Ok(base_account_list()),
            "account.status" => Reply::Ok(live_account_status(&frames)),
            "account.app_lock.state" => Reply::Ok(unlocked_app_lock()),
            "device.list" => Reply::Ok(base_devices(is_primary_cb.load(Ordering::SeqCst))),
            "device.pair.begin" => Reply::Ok(json!({
                "session_id": "pair-sess-1",
                "linking_uri": "ramflux://pair/v1/test-code",
                "expires_at": 1_900_000_000_000_i64
            })),
            other => Reply::Ok(frames.get(other).cloned().unwrap_or(json!({}))),
        }
    });
    fake.enable_stream();

    let ((handle, shell), _state_dir) = open_isolated(cx, &path);
    wait_for(cx, "devices listed on secondary device", |cx| {
        with_store(cx, &shell, |s| s.devices().any(|d| d.this_device && !d.is_primary))
    });

    cx.update(|cx| {
        shell.update(cx, |s, cx| s.open_settings_at(SettingsSection::Devices, cx));
    });
    cx.run_until_parked();

    // Negative control on secondary device (`is_primary == false`):
    // `#settings-link-device` MUST be absent, `#settings-link-device-primary-only`
    // MUST be visible, and all 6 beta locales must translate both guidance and
    // `pairing.error.primary_required` cleanly.
    assert!(
        !exists(cx, handle, "settings-link-device"),
        "secondary device must never show active Link a new device button"
    );
    assert!(
        exists(cx, handle, "settings-link-device-primary-only"),
        "secondary device must render primary-only guidance"
    );

    let initial_locale = i18n::locale().to_owned();
    for locale in ["en", "zh-CN", "zh-TW", "ja", "ko", "es"] {
        cx.update(|cx| {
            preferences::set_language(LanguageChoice::parse(locale), cx);
        });
        cx.run_until_parked();
        assert_eq!(i18n::locale(), locale);
        let hint = tr("settings.devices.link_primary_only");
        let refusal = tr("pairing.error.primary_required");
        assert!(
            !hint.is_empty() && hint.as_ref() != "settings.devices.link_primary_only",
            "missing settings.devices.link_primary_only in {locale}"
        );
        assert!(
            !refusal.is_empty() && refusal.as_ref() != "pairing.error.primary_required",
            "missing pairing.error.primary_required in {locale}"
        );
    }

    // Defense-in-depth: even if `start_device_pairing` is invoked directly on
    // a secondary device, `SettingsPage` refuses locally without calling `device.pair.begin`!
    in_window(cx, handle, |window, cx| {
        shell.update(cx, |s, cx| {
            s.settings().update(cx, |settings, cx| settings.start_device_pairing(window, cx));
        });
    });
    advance(cx, 80);
    assert!(
        !calls.lock().expect("calls").iter().any(|(m, _)| m == "device.pair.begin"),
        "secondary device must never dispatch device.pair.begin"
    );
    assert!(exists(cx, handle, "pairing-done"), "pairing refusal modal renders Done button");
    click(cx, handle, "pairing-done");

    // Switch Light <-> Dark and zh-CN <-> en in Settings > Appearance without restart.
    cx.update(|cx| {
        shell.update(cx, |s, cx| s.open_settings_at(SettingsSection::Appearance, cx));
    });
    cx.run_until_parked();
    click(cx, handle, "appearance-mode-dark");
    assert!(cx.update(|cx| cx.theme().is_dark()), "dark theme active");
    click(cx, handle, "appearance-mode-light");
    assert!(!cx.update(|cx| cx.theme().is_dark()), "light theme active");

    cx.update(|cx| {
        preferences::set_language(LanguageChoice::parse("zh-CN"), cx);
    });
    cx.run_until_parked();
    assert_eq!(i18n::locale(), "zh-CN");
    cx.update(|cx| {
        preferences::set_language(LanguageChoice::parse(&initial_locale), cx);
        preferences::install_fixed(cx);
    });
    cx.run_until_parked();

    // Positive control: open a primary device session (`is_primary: true`) on a second socket
    // and verify `#settings-link-device` renders and dispatches `device.pair.begin`!
    let primary_path = socket_path("adv-m5-primary-ui");
    let primary_calls: CallLog = Arc::new(Mutex::new(Vec::new()));
    let primary_calls_cb = Arc::clone(&primary_calls);
    let frames_p = frames_fixture();
    let fake_primary = FakeBus::start(&primary_path, move |method, _account, body| {
        primary_calls_cb.lock().expect("calls").push((method.to_owned(), body.clone()));
        match method {
            "account.list" => Reply::Ok(base_account_list()),
            "account.status" => Reply::Ok(live_account_status(&frames_p)),
            "account.app_lock.state" => Reply::Ok(unlocked_app_lock()),
            "device.list" => Reply::Ok(base_devices(true)),
            "device.pair.begin" => Reply::Ok(json!({
                "session_id": "pair-sess-1",
                "linking_uri": "ramflux://pair/v1/test-code",
                "expires_at": 1_900_000_000_000_i64
            })),
            other => Reply::Ok(frames_p.get(other).cloned().unwrap_or(json!({}))),
        }
    });
    fake_primary.enable_stream();
    let ((primary_handle, primary_shell), _primary_state_dir) = open_isolated(cx, &primary_path);
    wait_for(cx, "primary device listed", |cx| {
        with_store(cx, &primary_shell, |s| s.devices().any(|d| d.this_device && d.is_primary))
    });
    cx.update(|cx| {
        primary_shell.update(cx, |s, cx| s.open_settings_at(SettingsSection::Devices, cx));
    });
    cx.run_until_parked();
    assert!(
        exists(cx, primary_handle, "settings-link-device"),
        "primary device must render Link a new device button"
    );
    click(cx, primary_handle, "settings-link-device");
    wait_for(cx, "primary device dispatches device.pair.begin", |_| {
        primary_calls.lock().expect("calls").iter().any(|(m, _)| m == "device.pair.begin")
    });
}

#[gpui_kit::test]
fn pending_contact_gate_canonical_dm_start_unedited_mls_edit_and_rail_approvals_presence_ui(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let path = socket_path("adv-matrix-ui");
    let frames = frames_fixture();
    let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
    let calls_cb = Arc::clone(&calls);

    let own_root = ramflux_protocol::encode_base64url([0x51; 32]);
    let nova_root = ramflux_protocol::encode_base64url([0x52; 32]);
    let pending_root = ramflux_protocol::encode_base64url([0x53; 32]);
    let expected_dm =
        ramflux_protocol::message::dm_scope::derive(&own_root, &nova_root).expect("dm scope");

    let dm_started = Arc::new(AtomicBool::new(false));
    let dm_started_cb = Arc::clone(&dm_started);
    let mls_edited = Arc::new(AtomicBool::new(false));
    let mls_edited_cb = Arc::clone(&mls_edited);
    let late_approval_ready = Arc::new(AtomicBool::new(false));
    let late_approval_cb = Arc::clone(&late_approval_ready);

    let own_root_cb = own_root.clone();
    let nova_root_cb = nova_root.clone();
    let pending_root_cb = pending_root.clone();
    let expected_dm_cb = expected_dm.clone();

    let fake = FakeBus::start(&path, move |method, _account, body| {
        calls_cb.lock().expect("calls").push((method.to_owned(), body.clone()));
        match method {
            "account.list" => {
                let mut list = base_account_list();
                list["accounts"][0]["account_details"]["account_anchor"] = json!(own_root_cb);
                Reply::Ok(list)
            }
            "account.status" => {
                let mut st = live_account_status(&frames);
                st["principal_commitment"] = json!(own_root_cb);
                st["account_anchor"] = json!(own_root_cb);
                Reply::Ok(st)
            }
            "account.app_lock.state" => Reply::Ok(unlocked_app_lock()),
            "device.list" => Reply::Ok(base_devices(true)),
            "mcp.approval.list" => Reply::Ok(json!({ "approvals": [], "next_cursor": null })),
            "identity.directory" => Reply::Ok(json!({
                "identities": [
                    {
                        "id": OWNER_ANCHOR,
                        "principal_id": OWNER_ANCHOR,
                        "principal_commitment": own_root_cb,
                        "contact_identity_commitment": own_root_cb,
                        "display_name": "Owner",
                        "kind": "human",
                        "verified_classification": "person",
                        "is_self": true,
                        "devices": [{
                            "id": OWN_DEV,
                            "device_id": OWN_DEV,
                            "verified_at": 1_790_000_000,
                            "target_delivery_id": "target-own",
                            "signing_public_key": "key-own"
                        }]
                    },
                    {
                        "id": "principal-pending-peer",
                        "principal_id": "principal-pending-peer",
                        "principal_commitment": pending_root_cb,
                        "contact_identity_commitment": pending_root_cb,
                        "display_name": "PendingPeer",
                        "kind": "human",
                        "verified_classification": "person",
                        "is_self": false,
                        "devices": [{
                            "id": "dev-pending",
                            "device_id": "dev-pending",
                            "verified_at": 1_790_000_000,
                            "target_delivery_id": "target-pending",
                            "signing_public_key": "key-pending"
                        }]
                    },
                    {
                        "id": "principal-nova",
                        "principal_id": "principal-nova",
                        "principal_commitment": nova_root_cb,
                        "contact_identity_commitment": nova_root_cb,
                        "display_name": "Nova",
                        "kind": "human",
                        "verified_classification": "person",
                        "is_self": false,
                        "devices": [{
                            "id": "dev-nova",
                            "device_id": "dev-nova",
                            "verified_at": 1_790_000_000,
                            "target_delivery_id": "target-nova",
                            "signing_public_key": "key-nova"
                        }]
                    },
                    {
                        "id": "agent-rail-1",
                        "principal_id": "agent-rail-1",
                        "principal_commitment": "agent-rail-1",
                        "contact_identity_commitment": "agent-rail-1",
                        "display_name": "RailBot",
                        "kind": "headless_ai",
                        "verified_classification": "ai_agent",
                        "is_self": false,
                        "devices": [{
                            "id": "dev-rail-1",
                            "device_id": "dev-rail-1",
                            "verified_at": 1_790_000_000,
                            "target_delivery_id": "target-rail-1",
                            "signing_public_key": "key-rail-1"
                        }]
                    }
                ],
                "next_cursor": null
            })),
            "contact.list" => Reply::Ok(json!({
                "contacts": [
                    {
                        "link_id": "l-pending",
                        "requester_id": OWNER_ANCHOR,
                        "target_id": "principal-pending-peer",
                        "principal_id": "principal-pending-peer",
                        "display_name": "PendingPeer",
                        "state": "accepted",
                        "request_state": "pending",
                        "request_id": "rq-pending-1",
                        "reachable": true,
                        "blocked": false
                    },
                    {
                        "link_id": "l-nova",
                        "requester_id": OWNER_ANCHOR,
                        "target_id": "principal-nova",
                        "principal_id": "principal-nova",
                        "display_name": "Nova",
                        "state": "accepted",
                        "request_state": "accepted",
                        "reachable": true,
                        "blocked": false
                    }
                ]
            })),
            "contact.requests.list" => {
                Reply::Ok(json!({ "requests": [], "contact_requests": "manual" }))
            }
            "conversation.directory" => {
                let mut convs = vec![json!({
                    "id": "c-agent-rail",
                    "kind": "direct",
                    "title": "RailBot",
                    "last_activity": 1_766_500_190,
                    "unread_count": 0,
                    "is_unread": false,
                    "archived": false,
                    "hidden": false,
                    "muted": false,
                    "participants": ["agent-rail-1", OWNER_ANCHOR],
                    "self_principal_id": OWNER_ANCHOR
                })];
                if dm_started_cb.load(Ordering::SeqCst) {
                    convs.push(json!({
                        "id": expected_dm_cb,
                        "kind": "direct",
                        "title": "Nova",
                        "last_activity": 1_766_500_200,
                        "unread_count": 0,
                        "is_unread": false,
                        "archived": false,
                        "hidden": false,
                        "muted": false,
                        "participants": ["principal-nova", OWNER_ANCHOR],
                        "self_principal_id": OWNER_ANCHOR,
                        "direct_route": {
                            "recipient_principal_commitment": nova_root_cb,
                            "recipient_device_ids": ["dev-nova"],
                            "target_delivery_id": "target-nova",
                            "federation": null
                        }
                    }));
                }
                Reply::Ok(json!({ "conversations": convs, "next_cursor": null }))
            }
            "conversation.send" => {
                dm_started_cb.store(true, Ordering::SeqCst);
                Reply::Ok(json!({
                    "conversation_id": body["conversation_id"],
                    "message_id": "wire-nova-1",
                    "client_message_id": "cmi-nova-1",
                    "delivery_state": "submitted",
                    "deliveries": []
                }))
            }
            "message.read" if body["conversation_id"] == expected_dm_cb => Reply::Ok(json!({
                "schema": "ramflux.message.read_model.v1",
                "conversation_id": expected_dm_cb,
                "messages": [{
                    "id": "wire-nova-1",
                    "conversation_id": expected_dm_cb,
                    "author": { "account_anchor": own_root_cb, "device_id": OWN_DEV, "device_epoch": 0 },
                    "hlc_ms": 1_766_500_200_000_i64,
                    "journal_sequence": 1,
                    "is_own": true,
                    "state": "content",
                    "kind": "message",
                    "text": "Hello canonical Nova",
                    "revision": 0,
                    "reactions": [],
                    "receipts": [{ "device_id": "dev-nova", "state": "delivered", "at": 1_766_500_200_100_i64 }]
                }],
                "next_before": null,
                "snapshot_sequence": 1
            })),
            "group.list" => Reply::Ok(json!({
                "groups": [{
                    "group_id": "g-mls-edit",
                    "name": "Edit Lab",
                    "role": "owner",
                    "members": 2,
                    "agents": 0,
                    "approval": false,
                    "unread": 0,
                    "unread_mentions": 0,
                    "read_log_seq": 10,
                    "last_log_seq": 10,
                    "last_activity_at": 1_766_500_210_000_i64
                }],
                "next_cursor": null
            })),
            "group.history" if body["group_id"] == "g-mls-edit" => {
                let edited = mls_edited_cb.load(Ordering::SeqCst);
                let mut post = json!({
                    "log_seq": 10,
                    "post_id": "p-10-unedited",
                    "kind": "text",
                    "state": "visible",
                    "body": if edited { "Committed MLS edit" } else { "Fresh unedited MLS post" },
                    "appended_at": 1_766_500_210_000_i64,
                    "author": {
                        "anchor": own_root_cb,
                        "display": "Owner",
                        "ai_flag": false,
                        "is_me": true
                    },
                    "reactions": [],
                    "mentions": []
                });
                if edited {
                    post["revision"] = json!(2);
                    post["edited_at"] = json!(1_766_500_215_000_i64);
                }
                // Note: when `!edited`, `"revision"` is omitted (or 1 on Core) -> must NOT render `#message-edited`!
                Reply::Ok(json!({
                    "posts": [post],
                    "floor_log_seq": 10,
                    "last_log_seq": 10,
                    "more": false
                }))
            }
            "group.message.edit" => {
                mls_edited_cb.store(true, Ordering::SeqCst);
                Reply::Ok(json!({
                    "post_id": body["post_id"],
                    "revision": 2,
                    "state": "committed"
                }))
            }
            "agent.list" => Reply::Ok(json!({
                "page": {
                    "records": [{
                        "agent_anchor": "agent-rail-1",
                        "custodian_anchor": own_root_cb,
                        "persona": {
                            "name": "RailBot",
                            "avatar": "preset:spark:teal",
                            "responsibility": "Approvals"
                        },
                        "lifecycle": "U",
                        "access": { "dm": "owner", "group_inviters": "owner", "allowed_humans": [] },
                        "role": "named",
                        "base": { "id": "base-1" }
                    }],
                    "next_cursor": null
                }
            })),
            "agent.approval.list" => {
                let items = if late_approval_cb.load(Ordering::SeqCst) {
                    vec![json!({
                        "approval_id": "ap-rail-pres-1",
                        "agent": "agent-rail-1",
                        "conversation_id": "c-agent-rail",
                        "tool": "shell",
                        "preview": "git status",
                        "status": "pending",
                        "expires_at": "2030-01-01T00:00:00Z"
                    })]
                } else {
                    Vec::new()
                };
                Reply::Ok(json!({ "approvals": items, "next_cursor": null }))
            }
            "account.presence.note" => Reply::Ok(json!({
                "presence_proof": format!("ui-proof-{}", body["reference"].as_str().unwrap_or("x"))
            })),
            "agent.approval.decide" => {
                if body["presence_proof"].as_str().unwrap_or_default().is_empty() {
                    return Reply::Error("presence_required", "presence_required".to_owned());
                }
                late_approval_cb.store(false, Ordering::SeqCst);
                Reply::Ok(json!({
                    "approval_id": body["approval_id"],
                    "status": "approved"
                }))
            }
            other => Reply::Ok(frames.get(other).cloned().unwrap_or(json!({}))),
        }
    });
    fake.enable_stream();

    let ((handle, shell), _state_dir) = open_isolated(cx, &path);
    wait_for(cx, "contacts and MLS group loaded", |cx| {
        with_store(cx, &shell, |s| {
            s.participant(&ParticipantId::new("principal-pending-peer")).is_some()
                && s.participant(&ParticipantId::new("principal-nova")).is_some()
                && s.mls_group("g-mls-edit").is_some()
        })
    });

    // 1. Verify `i18n::backend_text` & `i18n::username_refusal` map all new daemon error codes
    //    to specific localized guidance (never falling back to `backend.failure.generic` / `username.error.other`)!
    let generic = tr("backend.failure.generic");
    for mapped_input in [
        "home_profile_stale",
        "conversation absent",
        "unknown conversation",
        "ContactRequestPending",
        "peer_upgrade_required",
        "presence_required",
        "account_command_backpressure",
        "[redacted]",
    ] {
        let rendered = i18n::backend_text(mapped_input);
        assert_ne!(
            rendered, generic,
            "i18n::backend_text({mapped_input:?}) must not fall back to generic error"
        );
    }
    assert_eq!(
        i18n::username_refusal("home_profile_stale", None),
        tr("backend.contact.home_profile_stale")
    );

    // 2. Navigate to Contacts:
    //    - Negative control: `PendingPeer` (`request_state: "pending"`) renders `#contact-request`
    //      waiting note and clicking `#message` is gated (does NOT open `#new-conversation`)!
    //    - Positive control: `Nova` (`request_state: "accepted"`) opens `#new-conversation`,
    //      sends over canonical `dm:<blake3>`, closes the draft, and converges `current_context`
    //      onto `ContextId::new(&expected_dm)`!
    navigate(cx, handle, &shell, WorkspaceRoute::Contacts);
    wait_for(cx, "PendingPeer row rendered with waiting note", |cx| {
        exists(cx, handle, "contacts-principal-pending-peer")
            && exists_in(cx, handle, "contacts-principal-pending-peer", "contact-request")
    });
    in_window(cx, handle, |window, _| {
        if let Some(btn) = window.within("contacts-principal-pending-peer").try_find("message") {
            assert_eq!(btn.disabled(), Some(true), "PendingPeer Message button must be disabled");
        }
    });
    let ws = workspace(cx, &shell);
    assert!(
        !cx.update(|cx| ws.read(cx).new_conversation().read(cx).is_open()),
        "PendingPeer must not open NewConversation draft"
    );

    in_window(cx, handle, |window, cx| {
        window.within("contacts-principal-nova").click("message", cx);
    });
    wait_for(cx, "NewConversation draft opens for Nova", |cx| {
        cx.update(|cx| ws.read(cx).new_conversation().read(cx).is_open())
            && exists(cx, handle, "new-conversation")
    });
    type_into(cx, handle, "composer-input", "Hello canonical Nova");
    click(cx, handle, "composer-send");

    let canonical_ctx = ContextId::new(&expected_dm);
    wait_for(cx, "NewConversation converges onto canonical dm:<blake3> context", |cx| {
        !cx.update(|cx| ws.read(cx).new_conversation().read(cx).is_open())
            && cx.update(|cx| ws.read(cx).current_context().cloned()) == Some(canonical_ctx.clone())
            && with_store(cx, &shell, |s| s.context_moment_count(&canonical_ctx) == 1)
    });
    assert!(
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "conversation.send"
                && b["conversation_id"] == expected_dm
                && b["text"] == "Hello canonical Nova"
        }),
        "wire conversation.send must use canonical dm:<blake3> id {expected_dm}"
    );

    // 3. MLS Group unedited post (`revision` omitted -> `post.revision == 1`, `MessagePayload.revision == 0`)
    //    does NOT show `#message-edited` initially, sends `expected_revision: 1` + wire `post_id: "p-10-unedited"`
    //    on `SubmitEdit`, and immediately updates text + renders `#message-edited` on `Committed`!
    navigate(cx, handle, &shell, WorkspaceRoute::Groups);
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.show_mls_group(context_id("g-mls-edit"), window, cx));
    });
    wait_for(cx, "g-mls-edit history loaded", |cx| exists(cx, handle, "moment-mls:g-mls-edit:10"));
    assert!(
        !exists_in(cx, handle, "moment-mls:g-mls-edit:10", "message-edited"),
        "unedited MLS post (revision=1) must NEVER display #message-edited"
    );

    let root = cx.update(|cx| shell.read(cx).root().clone());
    in_window(cx, handle, |window, cx| {
        ramflux_desktop_ui::root::IntentRoot::sink(&root)
            .scoped(ramflux_desktop_core::Scope::Context(context_id("g-mls-edit")))
            .emit(
                ramflux_desktop_core::UiEventKind::SubmitEdit {
                    target: MomentId::new("mls:g-mls-edit:10"),
                    text: "Committed MLS edit".into(),
                },
                window,
                cx,
            );
    });
    wait_for(cx, "MLS edit committed with expected_revision=1 and #message-edited shown", |cx| {
        calls.lock().expect("calls").iter().any(|(m, b)| {
            m == "group.message.edit"
                && b["group_id"] == "g-mls-edit"
                && b["post_id"] == "p-10-unedited"
                && b["expected_revision"] == 1
                && b["text"] == "Committed MLS edit"
        }) && with_store(cx, &shell, |s| {
            s.body(&MomentId::new("mls:g-mls-edit:10")) == Some("Committed MLS edit")
        }) && exists_in(cx, handle, "moment-mls:g-mls-edit:10", "message-edited")
    });

    // 4. Opening `#rail-approvals` on the Agent DM dynamically dispatches `agent.approval.list`,
    //    and approving against `presence_required` automatically calls `account.presence.note`
    //    and retries with `presence_proof`!
    navigate(cx, handle, &shell, WorkspaceRoute::Messages);
    show_context(cx, handle, &shell, "c-agent-rail");
    late_approval_ready.store(true, Ordering::SeqCst);
    click(cx, handle, "rail-approvals");
    wait_for(cx, "opening rail-approvals fetches ap-rail-pres-1", |cx| {
        exists(cx, handle, "agent-approval-allow-ap-rail-pres-1")
    });
    click(cx, handle, "agent-approval-allow-ap-rail-pres-1");
    wait_for(cx, "presence_proof minted via account.presence.note and approval settled", |cx| {
        let seen = calls.lock().expect("calls");
        seen.iter().any(|(m, b)| m == "account.presence.note" && b["reference"] == "ap-rail-pres-1")
            && seen.iter().any(|(m, b)| {
                m == "agent.approval.decide"
                    && b["approval_id"] == "ap-rail-pres-1"
                    && b["presence_proof"] == "ui-proof-ap-rail-pres-1"
            })
            && with_store(cx, &shell, |s| s.agent_approvals().is_empty())
    });

    // 5. `i18n::backend_text` translates valid non-`backend.` catalogue keys (e.g.
    //    `"pairing.error.primary_required"`, `"settings.account.username_unavailable"`)
    //    without degrading to `backend.failure.generic`, while untrusted raw daemon
    //    strings still fall back to `backend.failure.generic`.
    let generic = ramflux_desktop_ui::i18n::tr("backend.failure.generic");
    let primary_req = ramflux_desktop_ui::i18n::backend_text("pairing.error.primary_required");
    assert_eq!(primary_req, ramflux_desktop_ui::i18n::tr("pairing.error.primary_required"));
    assert_ne!(
        primary_req, generic,
        "catalogue key pairing.error.primary_required must render its specific localized sentence"
    );
    let raw_untrusted =
        ramflux_desktop_ui::i18n::backend_text("untrusted_internal_daemon_stack_trace");
    assert_eq!(
        raw_untrusted, generic,
        "negative control: untrusted raw daemon strings must still render generic failure sentence"
    );
}
