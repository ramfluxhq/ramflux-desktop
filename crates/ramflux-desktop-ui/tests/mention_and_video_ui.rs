// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! End-to-end GPUI + FakeBus integration tests for inline `@` mention
//! autocomplete in MLS groups and end-to-end video opening across DM and MLS
//! group conversations:
//! 1. Inline `@` autocomplete in MLS groups (keyboard & mouse, live filtering,
//!    inline insertion, mention anchor sync on `group.send`,
//!    email/space/backspace/no-match/group-switch negative controls, zero
//!    redundant `@` button or modal sheet).
//! 2. Video opening end-to-end across DM + MLS group, Inbound + Outbound
//!    (click-to-pull-and-auto-open on single inbound video, outbound playable
//!    video open, MLS group attachment video import via `group_id`+`post_id`
//!    and auto-open, plus corrupt/non-video fail-closed negative control).
//! 3. Non-positive `last_activity_at: 0` on empty MLS groups maps to `None` and
//!    never renders `"Jan 1, 1970"` in the sidebar.
//! 4. MLS `MlsServiceLine::Floor` (`Timestamp(0)`) never emits a `"Jan 1, 1970"`
//!    day header pill while real posts emit and collapse calendar day headers
//!    across live append and full rebuild.

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{TestAppContext, WindowHandle};
use ramflux_desktop_core::mls_group::{self as mls, context_id};
use ramflux_desktop_core::{
    ContextId, Direction, DomainEvent, IntentKind, Lifecycle, MediaFacts, MediaState, MediaView,
    MessagePayload, Moment, MomentId, MomentKind, Object, ObjectId, ParticipantId, Receipt,
    Timestamp, TransferState, methods,
};
use ramflux_desktop_sdk::SdkConfig;
use ramflux_desktop_test::fake_bus::{FakeBus, Reply, socket_path};
use ramflux_desktop_ui::shell::{ShellOptions, SourceChoice};
use ramflux_desktop_ui::workspace::PrefsStore;
use serde_json::{Value, json};

const OWNER_ID: &str = "acct-owner";
const OWNER_ANCHOR: &str = "anchor-owner";
const ALICE_ANCHOR: &str = "anchor-alice";
const ORBIT_ANCHOR: &str = "anchor-orbit";
const FOREIGN_AI_ANCHOR: &str = "anchor-foreign-ai";
const GROUP_MENTION: &str = "g-mention";
const GROUP_EMPTY: &str = "g-empty-zero-ts";
const GROUP_VIDEO: &str = "g-video";

type CallLog = Arc<Mutex<Vec<(String, Value)>>>;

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

fn press_key(cx: &mut TestAppContext, handle: WindowHandle<gpui_kit::base::Root>, key: &str) {
    let key = key.to_owned();
    in_window(cx, handle, move |window, cx| {
        window.press(&key, cx);
    });
}

fn minimal_valid_mp4() -> Vec<u8> {
    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = u32::try_from(body.len() + 8).expect("small").to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }
    let mut file = boxed(b"ftyp", b"isom\0\0\x02\0isomiso2");
    file.extend(boxed(b"mdat", &[0xAB; 128]));
    let mut mvhd = vec![0_u8; 100];
    mvhd[12..16].copy_from_slice(&600_u32.to_be_bytes());
    mvhd[16..20].copy_from_slice(&1_800_u32.to_be_bytes());
    let mut tkhd = vec![0_u8; 84];
    tkhd[76..80].copy_from_slice(&(640_u32 << 16).to_be_bytes());
    tkhd[80..84].copy_from_slice(&(360_u32 << 16).to_be_bytes());
    let mut hdlr = vec![0_u8; 24];
    hdlr[8..12].copy_from_slice(b"vide");
    let mdia = boxed(b"mdia", &boxed(b"hdlr", &hdlr));
    let mut trak_body = boxed(b"tkhd", &tkhd);
    trak_body.extend(mdia);
    let mut moov = boxed(b"mvhd", &mvhd);
    moov.extend(boxed(b"trak", &trak_body));
    file.extend(boxed(b"moov", &moov));
    file
}

fn live_mls_mention_fixture(cx: &mut TestAppContext) -> (FakeBus, CallLog, common::Opened) {
    let path = socket_path("mls-mention-ui");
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
                "accounts": [{ "id": OWNER_ID, "display_name": "Owner", "locked": false }],
                "account_details": [{
                    "id": OWNER_ID,
                    "local_account_id": OWNER_ID,
                    "account_anchor": OWNER_ANCHOR,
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
                "groups": [
                    {
                        "group_id": GROUP_MENTION,
                        "name": "Mention Room",
                        "my_role": "owner",
                        "members": 4,
                        "agents": 2,
                        "approval": false,
                        "last_log_seq": 2,
                        "read_log_seq": 2,
                        "last_activity_at": 1_766_500_000_000_i64,
                        "ready": true
                    },
                    {
                        "group_id": GROUP_EMPTY,
                        "name": "Empty Group",
                        "my_role": "member",
                        "members": 1,
                        "agents": 0,
                        "approval": false,
                        "last_log_seq": 0,
                        "read_log_seq": 0,
                        "last_activity_at": 0,
                        "owner": null,
                        "roster_ready": false,
                        "readiness": { "ready": false, "reasons": ["owner_unknown"] }
                    }
                ],
                "cursor": null
            })),
            "group.info" => {
                let gid = body["group_id"].as_str().unwrap_or(GROUP_MENTION);
                if gid == GROUP_EMPTY {
                    Reply::Ok(json!({
                        "group_id": GROUP_EMPTY,
                        "name": "Empty Group",
                        "my_role": "member",
                        "members": 1,
                        "agents": 0,
                        "approval": false,
                        "last_log_seq": 0,
                        "read_log_seq": 0,
                        "last_activity_at": 0,
                        "owner": null,
                        "roster_ready": false,
                        "readiness": { "ready": false, "reasons": ["owner_unknown"] }
                    }))
                } else {
                    Reply::Ok(json!({
                        "group_id": GROUP_MENTION,
                        "name": "Mention Room",
                        "my_role": "owner",
                        "members": 4,
                        "agents": 2,
                        "approval": false,
                        "last_log_seq": 2,
                        "read_log_seq": 2,
                        "last_activity_at": 1_766_500_000_000_i64,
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
                        "anchor": ALICE_ANCHOR,
                        "display": "Alice",
                        "role": "admin",
                        "ai_flag": false,
                        "devices": 1,
                        "is_me": false
                    },
                    {
                        "anchor": ORBIT_ANCHOR,
                        "display": "Orbit",
                        "role": "member",
                        "ai_flag": true,
                        "devices": 1,
                        "is_me": false
                    },
                    {
                        "anchor": FOREIGN_AI_ANCHOR,
                        "display": "ForeignAI",
                        "role": "member",
                        // False on roster, true in history -> verifies store.mls_is_ai fallback.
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
                    "state": "visible",
                    "body": "Hello from ForeignAI",
                    "author": {
                        "anchor": FOREIGN_AI_ANCHOR,
                        "display": "ForeignAI",
                        "ai_flag": true,
                        "is_me": false
                    },
                    "mentions": []
                }],
                "floor_log_seq": 1,
                "last_log_seq": 2,
                "more": false
            })),
            "group.send" => Reply::Ok(json!({
                "post_id": "p-sent-1",
                "state": "sent",
                "params": { "log_seq": 3 }
            })),
            "conversation.list" => Reply::Ok(json!({ "conversations": [], "cursor": null })),
            other => Reply::Ok(frames.get(other).cloned().unwrap_or(json!({}))),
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
    let opened = open_with(cx, options);
    let (handle, shell) = opened.clone();
    wait_for(cx, "MLS groups loaded", |cx| {
        cx.read(|cx| {
            let store = shell.read(cx).store().read(cx).store();
            store.mls_group(GROUP_MENTION).is_some() && store.mls_group(GROUP_EMPTY).is_some()
        })
    });
    let ctx = context_id(GROUP_MENTION);
    in_window(cx, handle, |window, cx| {
        shell.update(cx, |s, cx| {
            s.workspace().update(cx, |ws, cx| ws.select_context(Some(ctx.clone()), window, cx));
        });
    });
    wait_for(cx, "MLS group history loaded", |cx| {
        cx.read(|cx| {
            shell
                .read(cx)
                .store()
                .read(cx)
                .store()
                .mls_timeline(GROUP_MENTION)
                .is_some_and(|tl| tl.loaded)
        })
    });
    (fake, calls, opened)
}

#[gpui_kit::test]
fn mls_inline_mention_autocomplete_keyboard_mouse_filtering_and_negative_controls(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let (_fake, calls, (handle, shell)) = live_mls_mention_fixture(cx);

    // Negative control: no redundant `@` composer button or mention strip exists.
    assert!(!exists(cx, handle, "mls-mention-open"), "redundant @ button must be removed");
    assert!(!exists(cx, handle, "mls-mention-strip"), "redundant mention strip must be removed");

    // Non-positive `last_activity_at: 0` on empty groups has `None` timestamp
    // (never shows "Jan 1, 1970").
    let empty_activity = cx.read(|cx| {
        shell
            .read(cx)
            .store()
            .read(cx)
            .store()
            .mls_group(GROUP_EMPTY)
            .and_then(|g| g.last_activity_at)
    });
    assert_eq!(empty_activity, None, "0 timestamp on empty group must map to None");
    assert!(!has_label(cx, handle, "1970"), "sidebar must never show Jan 1, 1970");

    // Floor line (`Timestamp(0)`) in the open MLS group must omit any day
    // header pill while the first real post still carries its calendar day.
    let mention_headers =
        cx.read(|cx| shell.read(cx).workspace().read(cx).conversation().read(cx).day_headers());
    assert_eq!(mention_headers.len(), 2, "Floor + ForeignAI post: {mention_headers:?}");
    assert_eq!(mention_headers[0], None, "Floor row must never emit a day header");
    assert!(
        mention_headers[1].as_deref().is_some_and(|h| !h.is_empty() && !h.contains("1970")),
        "first real post after Floor must emit a real calendar day header: {mention_headers:?}"
    );

    // Negative control: typing an email `user@example.com` MUST NOT trigger popover.
    type_into(cx, handle, "composer-input", "user@example.com");
    assert!(
        !exists(cx, handle, "composer-mention-popover"),
        "email address must never trigger @ autocomplete"
    );

    // Clear input and type `@` -> triggers inline floating popover and loads members.
    let composer = cx.read(|cx| shell.read(cx).workspace().read(cx).composer().clone());
    in_window(cx, handle, |window, cx| {
        composer.update(cx, |c, cx| c.clear(window, cx));
    });
    type_into(cx, handle, "composer-input", "@");
    wait_for(cx, "mention popover opens after members load", |cx| {
        exists(cx, handle, "composer-mention-popover")
    });
    assert!(exists(cx, handle, &format!("composer-mention-item-{ALICE_ANCHOR}")));
    assert!(exists(cx, handle, &format!("composer-mention-item-{FOREIGN_AI_ANCHOR}")));
    assert!(exists(cx, handle, &format!("composer-mention-item-{ORBIT_ANCHOR}")));
    assert!(
        !exists(cx, handle, &format!("composer-mention-item-{OWNER_ANCHOR}")),
        "self must be excluded from mention candidates"
    );
    // Both Orbit (ai_flag: true) and ForeignAI (remembered via store.mls_is_ai) render AI marks.
    assert!(exists(cx, handle, "composer-mention-ai-1"), "ForeignAI shows AI badge");
    assert!(exists(cx, handle, "composer-mention-ai-2"), "Orbit shows AI badge");

    // Live case-insensitive filtering: `@OR` narrows to Orbit only; `@ORzzz` hides popover.
    in_window(cx, handle, |window, cx| window.input("OR", cx));
    assert!(exists(cx, handle, "composer-mention-popover"));
    assert!(exists(cx, handle, &format!("composer-mention-item-{ORBIT_ANCHOR}")));
    assert!(!exists(cx, handle, &format!("composer-mention-item-{ALICE_ANCHOR}")));

    in_window(cx, handle, |window, cx| window.input("zzz", cx));
    assert!(
        !exists(cx, handle, "composer-mention-popover"),
        "zero-match query must hide popover cleanly"
    );

    // Delete `ORzzz` back to `@`, navigate Down (Alice -> ForeignAI), press Enter to select.
    for _ in 0..5 {
        press_key(cx, handle, "backspace");
    }
    assert!(exists(cx, handle, "composer-mention-popover"));
    press_key(cx, handle, "down");
    let sel_ix = cx.read(|cx| {
        shell.read(cx).workspace().read(cx).composer().read(cx).mention_selected_index()
    });
    assert_eq!(sel_ix, 1, "Down arrow moves highlight to second candidate (ForeignAI)");

    let sends_before =
        calls.lock().expect("calls").iter().filter(|(m, _)| m == "group.send").count();
    press_key(cx, handle, "enter");
    assert!(!exists(cx, handle, "composer-mention-popover"), "Enter accepts and dismisses popover");
    let sends_after =
        calls.lock().expect("calls").iter().filter(|(m, _)| m == "group.send").count();
    assert_eq!(sends_after, sends_before, "Enter while popover open MUST NOT send the message");
    let draft = cx.read(|cx| {
        shell.read(cx).workspace().read(cx).composer().read(cx).input().read(cx).value().to_string()
    });
    assert_eq!(draft, "@ForeignAI ", "inline mention inserted with trailing space");

    // Type `check @or`, press Tab -> replaces ONLY `@or` with `@Orbit `.
    in_window(cx, handle, |window, cx| window.input("check @or", cx));
    assert!(exists(cx, handle, "composer-mention-popover"));
    press_key(cx, handle, "tab");
    assert!(!exists(cx, handle, "composer-mention-popover"), "Tab accepts and dismisses popover");
    let draft = cx.read(|cx| {
        shell.read(cx).workspace().read(cx).composer().read(cx).input().read(cx).value().to_string()
    });
    assert_eq!(draft, "@ForeignAI check @Orbit ");

    // Type `@` and press Escape -> dismisses popover without modifying text.
    in_window(cx, handle, |window, cx| window.input("@", cx));
    assert!(exists(cx, handle, "composer-mention-popover"));
    press_key(cx, handle, "escape");
    assert!(!exists(cx, handle, "composer-mention-popover"), "Escape dismisses popover");
    press_key(cx, handle, "backspace");

    // Mouse click selection: type `@al` and click Alice row.
    in_window(cx, handle, |window, cx| window.input("@al", cx));
    assert!(exists(cx, handle, "composer-mention-popover"));
    let alice_item = format!("composer-mention-item-{ALICE_ANCHOR}");
    in_window(cx, handle, move |window, cx| window.click(alice_item, cx));
    assert!(!exists(cx, handle, "composer-mention-popover"));
    let draft = cx.read(|cx| {
        shell.read(cx).workspace().read(cx).composer().read(cx).input().read(cx).value().to_string()
    });
    assert_eq!(draft, "@ForeignAI check @Orbit @Alice ");

    // Now press Enter with popover closed -> sends `group.send` with all 3 mention anchors!
    press_key(cx, handle, "enter");
    wait_for(cx, "group.send with mentions", |cx| {
        let _ = cx;
        calls.lock().expect("calls").iter().any(|(m, _)| m == "group.send")
    });
    let send_body = calls
        .lock()
        .expect("calls")
        .iter()
        .rev()
        .find(|(m, _)| m == "group.send")
        .expect("group.send call")
        .1
        .clone();
    assert_eq!(send_body["text"], "@ForeignAI check @Orbit @Alice");
    let sent_mentions: Vec<&str> = send_body["mentions"]
        .as_array()
        .expect("mentions array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(sent_mentions, vec![FOREIGN_AI_ANCHOR, ORBIT_ANCHOR, ALICE_ANCHOR]);

    // Negative control: typing space after `@` dismisses popover; deleting a selected
    // mention before send omits its anchor from `group.send`.
    type_into(cx, handle, "composer-input", "@or");
    assert!(exists(cx, handle, "composer-mention-popover"));
    press_key(cx, handle, "enter");
    in_window(cx, handle, |window, cx| {
        composer.update(cx, |c, cx| {
            c.input().update(cx, |input, cx| input.set_value("plain message", window, cx));
        });
    });
    press_key(cx, handle, "enter");
    wait_for(cx, "second group.send", |_| {
        calls.lock().expect("calls").iter().filter(|(m, _)| m == "group.send").count() >= 2
    });
    let second_body = calls
        .lock()
        .expect("calls")
        .iter()
        .rev()
        .find(|(m, _)| m == "group.send")
        .expect("second group.send")
        .1
        .clone();
    assert_eq!(second_body["text"], "plain message");
    assert!(
        second_body.get("mentions").and_then(Value::as_array).is_none_or(Vec::is_empty),
        "deleted @Orbit mention must not be transmitted on send: {second_body}"
    );

    // Negative control: typing space dismisses active `@`, and switching conversations
    // dismisses popover + clears recorded mentions.
    type_into(cx, handle, "composer-input", "@");
    assert!(exists(cx, handle, "composer-mention-popover"));
    in_window(cx, handle, |window, cx| window.input(" ", cx));
    assert!(!exists(cx, handle, "composer-mention-popover"), "space dismisses @ popover");

    in_window(cx, handle, |window, cx| window.input("@al", cx));
    assert!(exists(cx, handle, "composer-mention-popover"));
    let other_ctx = context_id(GROUP_EMPTY);
    in_window(cx, handle, |window, cx| {
        shell.update(cx, |s, cx| {
            s.workspace().update(cx, |ws, cx| ws.select_context(Some(other_ctx), window, cx));
        });
    });
    assert!(
        !exists(cx, handle, "composer-mention-popover"),
        "switching conversations dismisses @ popover"
    );
    let remaining_mentions =
        cx.read(|cx| shell.read(cx).store().read(cx).store().mls_mentions(GROUP_MENTION));
    assert!(remaining_mentions.is_empty(), "switching conversations clears recorded mentions");
}

#[gpui_kit::test]
fn dm_video_click_pulls_then_auto_opens_outbound_opens_and_corrupt_fails_closed(
    cx: &mut TestAppContext,
) {
    let (handle, shell) = open(cx, "s02_daily");
    advance(cx, 3_000);
    let store = store_handle(cx, &shell);

    // 1. Inject single undownloaded inbound video -> clicking poster emits PullObject
    // and auto-opens once download completes.
    let inbound_id = ObjectId::new("m-vid-in#0");
    cx.update(|cx| {
        store.update(cx, |h, _| {
            let mock = h.mock_mut().expect("mock");
            mock.inject(
                0,
                DomainEvent::ObjectUpserted(Object {
                    id: inbound_id.clone(),
                    name: Some("incoming.mp4".to_owned()),
                    size: Some(4_096),
                    direction: Direction::Inbound,
                    transfer: TransferState::Queued,
                    saved_to: None,
                    preview: None,
                    mime: Some("video/mp4".to_owned()),
                    local_path: None,
                    playable: false,
                    safe_open: false,
                }),
            );
            mock.inject(
                0,
                DomainEvent::MomentAdded(Box::new(Moment {
                    id: MomentId::new("m-vid-in"),
                    context_id: ContextId::new("c-team"),
                    origin: ParticipantId::new("p-ana"),
                    at: Timestamp(9_100_000),
                    lifecycle: Lifecycle::Done,
                    order: None,
                    journal: None,
                    kind: MomentKind::Message(MessagePayload {
                        text: String::new(),
                        receipt: Receipt::default(),
                        media: vec![MediaView {
                            object_id: inbound_id.clone(),
                            name: "incoming.mp4".to_owned(),
                            mime: "video/mp4".to_owned(),
                            size: 4_096,
                            state: MediaState::Available,
                            thumbnail: None,
                            facts: MediaFacts {
                                width: Some(640),
                                height: Some(360),
                                duration_ms: Some(3_000),
                                animated: Some(false),
                            },
                        }],
                        ..MessagePayload::default()
                    }),
                })),
            );
        });
    });
    advance(cx, 100);

    // Click the undownloaded video poster -> PullObject is sent.
    click_in(cx, handle, "moment-m-vid-in", "message-media-image-0");
    let pull_body = last_body(cx, &shell, methods::OBJECT_PULL);
    assert_eq!(
        pull_body["object_id"], "m-vid-in#0",
        "clicking queued single video triggers PullObject"
    );
    assert!(!exists(cx, handle, "confirm-accept"), "confirm strip waits until download completes");

    // Simulate download completion into verified local video -> auto-opens ConfirmStrip for OpenObject!
    cx.update(|cx| {
        store.update(cx, |h, _| {
            let mock = h.mock_mut().expect("mock");
            mock.inject(
                0,
                DomainEvent::ObjectUpserted(Object {
                    id: inbound_id.clone(),
                    name: Some("incoming.mp4".to_owned()),
                    size: Some(4_096),
                    direction: Direction::Inbound,
                    transfer: TransferState::Complete,
                    saved_to: None,
                    preview: None,
                    mime: Some("video/mp4".to_owned()),
                    local_path: Some("/private/media/m-vid-in_0".to_owned()),
                    playable: true,
                    safe_open: false,
                }),
            );
        });
    });
    advance(cx, 100);
    in_window(cx, handle, |_, _| {});
    advance(cx, 50);
    assert!(
        exists(cx, handle, "confirm-accept"),
        "completed download auto-opens OpenObject confirmation"
    );
    assert!(
        cx.read(|cx| matches!(
            shell.read(cx).root().read(cx).pending_intent().map(|i| &i.kind),
            Some(IntentKind::OpenObject { object_id }) if object_id == &inbound_id
        )),
        "pending intent must open the downloaded inbound video"
    );
    click(cx, handle, "confirm-cancel");

    // 2. Outbound complete playable video IS openable and opens on poster click.
    let outbound_id = ObjectId::new("m-vid-out#0");
    let corrupt_id = ObjectId::new("m-vid-bad#0");
    cx.update(|cx| {
        store.update(cx, |h, _| {
            let mock = h.mock_mut().expect("mock");
            mock.inject(
                0,
                DomainEvent::ObjectUpserted(Object {
                    id: outbound_id.clone(),
                    name: Some("sent_phone.mov".to_owned()),
                    size: Some(8_192),
                    direction: Direction::Outbound,
                    transfer: TransferState::Complete,
                    saved_to: None,
                    preview: None,
                    mime: Some("video/quicktime".to_owned()),
                    local_path: Some("/local/media/sent_phone.mov".to_owned()),
                    playable: true,
                    safe_open: false,
                }),
            );
            mock.inject(
                0,
                DomainEvent::MomentAdded(Box::new(Moment {
                    id: MomentId::new("m-vid-out"),
                    context_id: ContextId::new("c-team"),
                    origin: ParticipantId::new("p-me"),
                    at: Timestamp(9_100_100),
                    lifecycle: Lifecycle::Done,
                    order: None,
                    journal: None,
                    kind: MomentKind::Message(MessagePayload {
                        text: String::new(),
                        receipt: Receipt::Sent,
                        media: vec![MediaView {
                            object_id: outbound_id.clone(),
                            name: "sent_phone.mov".to_owned(),
                            mime: "video/quicktime".to_owned(),
                            size: 8_192,
                            state: MediaState::Available,
                            thumbnail: None,
                            facts: MediaFacts::default(),
                        }],
                        ..MessagePayload::default()
                    }),
                })),
            );
            // Negative control: corrupt/non-video bytes (`playable: false`) despite `video/mp4` MIME.
            mock.inject(
                0,
                DomainEvent::ObjectUpserted(Object {
                    id: corrupt_id.clone(),
                    name: Some("evil.mp4".to_owned()),
                    size: Some(64),
                    direction: Direction::Inbound,
                    transfer: TransferState::Complete,
                    saved_to: None,
                    preview: None,
                    mime: Some("video/mp4".to_owned()),
                    local_path: Some("/private/media/m-vid-bad_0".to_owned()),
                    playable: false,
                    safe_open: false,
                }),
            );
            mock.inject(
                0,
                DomainEvent::MomentAdded(Box::new(Moment {
                    id: MomentId::new("m-vid-bad"),
                    context_id: ContextId::new("c-team"),
                    origin: ParticipantId::new("p-ana"),
                    at: Timestamp(9_100_200),
                    lifecycle: Lifecycle::Done,
                    order: None,
                    journal: None,
                    kind: MomentKind::Message(MessagePayload {
                        text: String::new(),
                        receipt: Receipt::default(),
                        media: vec![MediaView {
                            object_id: corrupt_id.clone(),
                            name: "evil.mp4".to_owned(),
                            mime: "video/mp4".to_owned(),
                            size: 64,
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

    click_in(cx, handle, "moment-m-vid-out", "message-media-image-0");
    assert!(exists(cx, handle, "confirm-accept"), "outbound playable video opens on click");
    assert!(
        cx.read(|cx| matches!(
            shell.read(cx).root().read(cx).pending_intent().map(|i| &i.kind),
            Some(IntentKind::OpenObject { object_id }) if object_id == &outbound_id
        )),
        "pending intent must open the outbound playable video"
    );
    click(cx, handle, "confirm-cancel");

    // Negative control: corrupt video never shows Open button and never opens on click.
    let bad_has_open = in_window(cx, handle, |w, _| {
        w.within("moment-m-vid-bad").try_find("message-media-open-0").is_some()
    });
    assert!(!bad_has_open, "corrupt/non-video bytes must never expose Open button");
    click_in(cx, handle, "moment-m-vid-bad", "message-media-image-0");
    assert!(!exists(cx, handle, "confirm-accept"), "corrupt/non-video bytes must fail closed");
}

#[gpui_kit::test]
fn mls_group_video_attachment_imports_via_group_post_and_auto_opens_while_corrupt_fails_closed(
    cx: &mut TestAppContext,
) {
    let path = socket_path("mls-video-ui");
    let media_root = std::env::temp_dir().join(format!("rf-mls-video-ui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&media_root);
    std::fs::create_dir_all(&media_root).expect("media root");
    let settings_path = media_root.join("settings.json");

    let frames: BTreeMap<String, Value> = serde_json::from_str(include_str!(
        "../../ramflux-desktop-sdk/tests/fixtures/rfd_frames.json"
    ))
    .expect("rfd_frames fixture");
    let valid_mp4 = minimal_valid_mp4();
    let corrupt_bytes = b"<!doctype html><script>alert(1)</script>".to_vec();
    let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
    let calls_h = calls.clone();

    let fake = FakeBus::start(&path, move |method, _account, body| {
        calls_h.lock().expect("calls").push((method.to_owned(), body.clone()));
        match method {
            "account.list" => Reply::Ok(json!({
                "active_account_id": OWNER_ID,
                "accounts": [{ "id": OWNER_ID, "display_name": "Owner", "locked": false }],
                "account_details": [{
                    "id": OWNER_ID,
                    "local_account_id": OWNER_ID,
                    "account_anchor": OWNER_ANCHOR,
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
                "groups": [{
                    "group_id": GROUP_VIDEO,
                    "name": "Video Group",
                    "my_role": "member",
                    "members": 2,
                    "agents": 0,
                    "approval": false,
                    "last_log_seq": 2,
                    "read_log_seq": 2,
                    "last_activity_at": 1_766_500_000_000_i64,
                    "ready": true
                }],
                "cursor": null
            })),
            "group.info" => Reply::Ok(json!({
                "group_id": GROUP_VIDEO,
                "name": "Video Group",
                "my_role": "member",
                "members": 2,
                "agents": 0,
                "approval": false,
                "last_log_seq": 2,
                "read_log_seq": 2,
                "last_activity_at": 1_766_500_000_000_i64,
                "ready": true
            })),
            "group.history" => Reply::Ok(json!({
                "posts": [
                    {
                        "log_seq": 1,
                        "post_id": "p-mls-vid-good",
                        "kind": "attachment",
                        "state": "visible",
                        "body": "good video",
                        "author": {
                            "anchor": ALICE_ANCHOR,
                            "display": "Alice",
                            "ai_flag": false,
                            "is_me": false
                        },
                        "attachments": [{
                            "attachment_id": "att-good",
                            "name": "good.mp4",
                            "mime": "video/mp4",
                            "size": valid_mp4.len(),
                            "state": "available"
                        }],
                        "mentions": []
                    },
                    {
                        "log_seq": 2,
                        "post_id": "p-mls-vid-corrupt",
                        "kind": "attachment",
                        "state": "visible",
                        "body": "corrupt video",
                        "author": {
                            "anchor": ALICE_ANCHOR,
                            "display": "Alice",
                            "ai_flag": false,
                            "is_me": false
                        },
                        "attachments": [{
                            "attachment_id": "att-corrupt",
                            "name": "evil.mp4",
                            "mime": "video/mp4",
                            "size": corrupt_bytes.len(),
                            "state": "available"
                        }],
                        "mentions": []
                    }
                ],
                "floor_log_seq": 1,
                "last_log_seq": 2,
                "more": false
            })),
            "attachment.enable" => Reply::Ok(json!({})),
            "attachment.import.begin" => {
                let post_id = body["post_id"].as_str().unwrap_or_default();
                let (imp_id, len) = if post_id == "p-mls-vid-good" {
                    ("imp-good", valid_mp4.len())
                } else {
                    ("imp-corrupt", corrupt_bytes.len())
                };
                Reply::Ok(json!({
                    "import_id": imp_id,
                    "generation": 1,
                    "state": "ready",
                    "plaintext_length": len
                }))
            }
            "attachment.import.read" => {
                let imp_id = body["import_id"].as_str().unwrap_or_default();
                let bytes = if imp_id == "imp-good" { &valid_mp4 } else { &corrupt_bytes };
                Reply::Ok(json!({
                    "bytes": ramflux_desktop_core::encode_base64url(bytes),
                    "eof": true
                }))
            }
            "attachment.import.finish" => Reply::Ok(json!({})),
            "conversation.list" => Reply::Ok(json!({ "conversations": [], "cursor": null })),
            other => Reply::Ok(frames.get(other).cloned().unwrap_or(json!({}))),
        }
    });

    fake.enable_stream();
    let mut cfg = SdkConfig::new(&path);
    cfg.settings_path = Some(settings_path);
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
    let (handle, shell) = open_with(cx, options);
    wait_for(cx, "MLS video group loaded", |cx| {
        cx.read(|cx| shell.read(cx).store().read(cx).store().mls_group(GROUP_VIDEO).is_some())
    });
    let ctx = context_id(GROUP_VIDEO);
    in_window(cx, handle, |window, cx| {
        shell.update(cx, |s, cx| {
            s.workspace().update(cx, |ws, cx| ws.select_context(Some(ctx), window, cx));
        });
    });
    let good_obj = mls::attachment_object_id(GROUP_VIDEO, "p-mls-vid-good", 0);
    let corrupt_obj = mls::attachment_object_id(GROUP_VIDEO, "p-mls-vid-corrupt", 0);
    wait_for(cx, "MLS attachment objects registered", |cx| {
        cx.read(|cx| {
            let store = shell.read(cx).store().read(cx).store();
            store.object(&good_obj).is_some() && store.object(&corrupt_obj).is_some()
        })
    });

    // Click the undownloaded MLS group video poster -> sends group-scoped import begin,
    // writes extensionless cache file, verifies MP4 bytes, and auto-opens confirmation!
    click_in(cx, handle, &format!("moment-mls:{GROUP_VIDEO}:1"), "message-media-image-0");
    wait_for(cx, "MLS good video downloads and auto-opens", |cx| {
        exists(cx, handle, "confirm-accept")
    });
    let import_begin = calls
        .lock()
        .expect("calls")
        .iter()
        .find(|(m, b)| m == "attachment.import.begin" && b["post_id"] == "p-mls-vid-good")
        .expect("group import begin call")
        .1
        .clone();
    assert_eq!(import_begin["group_id"], GROUP_VIDEO);
    assert_eq!(import_begin["post_id"], "p-mls-vid-good");
    assert_eq!(import_begin["index"], 0);
    assert!(
        import_begin.get("message_id").is_none(),
        "MLS group import must send group_id+post_id without message_id"
    );
    assert!(
        cx.read(|cx| matches!(
            shell.read(cx).root().read(cx).pending_intent().map(|i| &i.kind),
            Some(IntentKind::OpenObject { object_id }) if object_id == &good_obj
        )),
        "pending intent must open the downloaded MLS group video"
    );
    click(cx, handle, "confirm-cancel");

    // Negative control: click corrupt MLS group video -> downloads, fails content verification,
    // stays `playable: false` / `!openable()`, and NEVER triggers OpenObject!
    click_in(cx, handle, &format!("moment-mls:{GROUP_VIDEO}:2"), "message-media-image-0");
    wait_for(cx, "MLS corrupt attachment finishes downloading", |cx| {
        cx.read(|cx| {
            shell
                .read(cx)
                .store()
                .read(cx)
                .store()
                .object(&corrupt_obj)
                .is_some_and(|o| matches!(o.transfer, TransferState::Complete))
        })
    });
    in_window(cx, handle, |_, _| {});
    advance(cx, 50);
    assert!(
        cx.read(|cx| {
            shell
                .read(cx)
                .store()
                .read(cx)
                .store()
                .object(&corrupt_obj)
                .is_some_and(|o| !o.playable && !o.openable())
        }),
        "corrupt MLS video must fail content verification"
    );
    assert!(
        !exists(cx, handle, "confirm-accept"),
        "corrupt MLS video must never auto-open OpenObject"
    );

    drop(fake);
    let _ = std::fs::remove_dir_all(&media_root);
}

#[gpui_kit::test]
fn mls_floor_line_omits_epoch_day_header_across_rebuild_and_patch_append(cx: &mut TestAppContext) {
    use chrono::{Duration as ChronoDuration, Local, TimeZone as _};

    let _locale = locale_guard();

    const GROUP_FLOOR: &str = "g-floor-day";
    let path = socket_path("mls-floor-day-ui");
    let frames: BTreeMap<String, Value> = serde_json::from_str(include_str!(
        "../../ramflux-desktop-sdk/tests/fixtures/rfd_frames.json"
    ))
    .expect("rfd_frames fixture");

    let fake = FakeBus::start(&path, move |method, _account, _body| match method {
        "account.list" => Reply::Ok(json!({
            "active_account_id": OWNER_ID,
            "accounts": [{ "id": OWNER_ID, "display_name": "Owner", "locked": false }],
            "account_details": [{
                "id": OWNER_ID,
                "local_account_id": OWNER_ID,
                "account_anchor": OWNER_ANCHOR,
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
            "groups": [{
                "group_id": GROUP_FLOOR,
                "name": "Floor Day Room",
                "my_role": "owner",
                "members": 2,
                "agents": 0,
                "approval": false,
                "last_log_seq": 0,
                "read_log_seq": 0,
                "last_activity_at": 0,
                "ready": true
            }],
            "cursor": null
        })),
        "group.info" => Reply::Ok(json!({
            "group_id": GROUP_FLOOR,
            "name": "Floor Day Room",
            "my_role": "owner",
            "members": 2,
            "agents": 0,
            "approval": false,
            "last_log_seq": 0,
            "read_log_seq": 0,
            "last_activity_at": 0,
            "ready": true
        })),
        "group.history" => Reply::Ok(json!({
            "posts": [],
            "floor_log_seq": 1,
            "last_log_seq": 0,
            "more": false
        })),
        "conversation.list" => Reply::Ok(json!({ "conversations": [], "cursor": null })),
        other => Reply::Ok(frames.get(other).cloned().unwrap_or(json!({}))),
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
    let (handle, shell) = open_with(cx, options);
    wait_for(cx, "floor MLS group listed", |cx| {
        cx.read(|cx| shell.read(cx).store().read(cx).store().mls_group(GROUP_FLOOR).is_some())
    });

    let ctx = context_id(GROUP_FLOOR);
    in_window(cx, handle, |window, cx| {
        shell.update(cx, |s, cx| {
            s.workspace().update(cx, |ws, cx| ws.select_context(Some(ctx.clone()), window, cx));
        });
    });
    wait_for(cx, "floor line loaded and rendered", |cx| {
        cx.read(|cx| {
            shell
                .read(cx)
                .store()
                .read(cx)
                .store()
                .mls_timeline(GROUP_FLOOR)
                .is_some_and(|tl| tl.loaded)
        }) && exists(cx, handle, "mls-service-line")
    });

    let headers = |cx: &mut TestAppContext| -> Vec<Option<String>> {
        cx.read(|cx| shell.read(cx).workspace().read(cx).conversation().read(cx).day_headers())
    };
    let row_count = |cx: &mut TestAppContext| -> usize {
        cx.read(|cx| shell.read(cx).workspace().read(cx).conversation().read(cx).row_count())
    };

    // Positive: Floor-only timeline emits no day header pill (never Jan 1, 1970)
    // and does not leak synthetic Timestamp(0) into the sidebar row activity.
    assert_eq!(headers(cx), vec![None], "Floor-only timeline must never show Jan 1, 1970");
    let floor_sidebar_at = cx.read(|cx| {
        let store = shell.read(cx).store().read(cx).store();
        ramflux_desktop_core::projection::conversations::conversations(store, "", 0, 50)
            .expect("conversations")
            .rows
            .into_iter()
            .find(|r| r.context.id == ctx)
            .and_then(|r| r.at)
    });
    assert_eq!(floor_sidebar_at, None, "Floor Timestamp(0) must not populate sidebar row time");

    // Pick local-noon timestamps for yesterday and today relative to session `now`
    // so day boundaries never flake near midnight or across timezones.
    let now = cx
        .read(|cx| shell.read(cx).store().read(cx).session().map(|s| s.now()).unwrap_or_default());
    let local_now = Local.timestamp_millis_opt(now.millis()).single().expect("valid local now");
    let today = local_now.date_naive();
    let yesterday = today - ChronoDuration::days(1);
    let local_noon_ms = |day: chrono::NaiveDate| -> i64 {
        let naive = day.and_hms_opt(12, 0, 0).expect("noon");
        Local.from_local_datetime(&naive).earliest().expect("valid local noon").timestamp_millis()
    };
    let day1_ms = local_noon_ms(yesterday);
    let day1_later_ms = day1_ms + 60_000;
    let day2_ms = local_noon_ms(today);

    let publish_post = |seq: u64, log_seq: u64, post_id: &str, text: &str, at_ms: i64| {
        fake.publish(
            OWNER_ID,
            "group.event",
            json!({
                "seq": seq,
                "group_id": GROUP_FLOOR,
                "kind": "post",
                "log_seq": log_seq,
                "post": {
                    "log_seq": log_seq,
                    "post_id": post_id,
                    "author": {
                        "anchor": ALICE_ANCHOR,
                        "display": "Alice",
                        "ai_flag": false,
                        "is_me": false
                    },
                    "appended_at": at_ms,
                    "kind": "text",
                    "body": text,
                    "mentions": [],
                    "state": "visible"
                }
            }),
        );
    };

    // Positive: live append of first real post after Floor emits its real day header.
    publish_post(10, 1, "p-day1-a", "First real post", day1_ms);
    wait_for(cx, "first real post appended", |cx| row_count(cx) == 2);
    let h1 = headers(cx);
    let yesterday_word = ramflux_desktop_ui::i18n::tr("clock.yesterday");
    let today_word = ramflux_desktop_ui::i18n::tr("clock.today");
    let expected_day1 = ramflux_desktop_ui::i18n::day_label(Timestamp(day1_ms), now).to_string();
    assert!(
        expected_day1.starts_with(yesterday_word.as_ref()) && !expected_day1.contains("1970"),
        "unexpected yesterday label: {expected_day1}"
    );
    assert_eq!(h1, vec![None, Some(expected_day1.clone())]);

    // Negative control 1: second real post on the SAME calendar day collapses.
    publish_post(11, 2, "p-day1-b", "Second same-day post", day1_later_ms);
    wait_for(cx, "same-day post appended", |cx| row_count(cx) == 3);
    assert_eq!(
        headers(cx),
        vec![None, Some(expected_day1.clone()), None],
        "same-day posts must collapse to a single day header"
    );

    // Negative control 2: real post on a DISTINCT calendar day emits a distinct header.
    publish_post(12, 3, "p-day2-a", "Next day post", day2_ms);
    wait_for(cx, "next-day post appended", |cx| row_count(cx) == 4);
    let expected_day2 = ramflux_desktop_ui::i18n::day_label(Timestamp(day2_ms), now).to_string();
    assert!(
        expected_day2.starts_with(today_word.as_ref()) && !expected_day2.contains("1970"),
        "unexpected today label: {expected_day2}"
    );
    assert_ne!(expected_day1, expected_day2);
    let expected_all = vec![None, Some(expected_day1), None, Some(expected_day2)];
    assert_eq!(headers(cx), expected_all);

    // Full rebuild parity: deselect and re-select the MLS group to force `Rows::rebuild`.
    in_window(cx, handle, |window, cx| {
        shell.update(cx, |s, cx| {
            s.workspace().update(cx, |ws, cx| ws.select_context(None, window, cx));
        });
    });
    in_window(cx, handle, |window, cx| {
        shell.update(cx, |s, cx| {
            s.workspace().update(cx, |ws, cx| ws.select_context(Some(ctx.clone()), window, cx));
        });
    });
    wait_for(cx, "rebuilt floor group rows", |cx| row_count(cx) == 4);
    assert_eq!(
        headers(cx),
        expected_all,
        "full rebuild must match incremental append day headers with zero 1970 pill"
    );

    drop(fake);
}
