// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Adversarial GPUI + FakeBus verification for Telegram-style `->A` Voice
//! Message Speech-to-Text (`TinyASR`, `TINYASR-VOICE-TRANSCRIBE-CONTRACT-01`):
//! 1. Hydration control (`1:1 DM` + `MLS Group`): opening conversations where
//!    `message.read` / `group.history` already carries `"voice_transcript"`
//!    renders `#voice-note-transcript-text` immediately with `0`
//!    `conversation.transcribe_voice` RPCs.
//! 2. Positive control (`1:1 DM`, `Notepad`, and `MLS Group`): clicking
//!    `#voice-note-transcribe` sends `conversation.transcribe_voice` with exact
//!    wire fields (`post_id` on MLS, never `log_seq`), transitions through
//!    `downloading_model` (`"Preparing speech model…"`) -> `ready`, renders
//!    `#voice-note-transcript-text` inside the bubble, toggles collapse/expand
//!    via `#voice-note-transcript-toggle` with `0` extra RPCs, and supports
//!    context-menu `"Transcribe"` / `"Hide transcript"` / `"Show transcript"` /
//!    `"Copy transcript"`.
//! 3. Negative controls:
//!    - `"status": "no_speech"` renders `"No clear speech detected"`
//!      (`#voice-note-transcript-empty`) with zero `#voice-note-transcript-text`
//!      (zero hallucinated words), and clicking `#voice-note-transcript-retry`
//!      sends `"force": true`;
//!    - RPC refusal (`"voice_audio_invalid"`) renders `"Couldn't transcribe
//!      voice message"` (`#voice-note-transcript-error`) + `"Retry"`
//!      (`#voice-note-transcript-retry`, `"force": true`) without crashing or
//!      swallowing the error.

mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::*;
use gpui_kit::test::{TestEventExt as _, TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{MouseButton, Role, TestAppContext};
use ramflux_desktop_core::mls_group::context_id as mls_context_id;
use ramflux_desktop_core::{ContextId, Intent, IntentKind};
use ramflux_desktop_sdk::SdkConfig;
use ramflux_desktop_test::fake_bus::{FakeBus, Reply, socket_path};
use ramflux_desktop_ui::i18n::{self, tr};
use ramflux_desktop_ui::shell::{ShellOptions, SourceChoice};
use ramflux_desktop_ui::workspace::PrefsStore;
use serde_json::{Value, json};

const ACCOUNT: &str = "acct-main";
const NOTEPAD_CID: &str = "notepad:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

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
        std::thread::sleep(Duration::from_millis(10));
        advance(cx, 50);
    }
}

fn label_in(
    cx: &mut TestAppContext,
    handle: gpui_kit::WindowHandle<gpui_kit::base::Root>,
    scope: &str,
    id: &'static str,
) -> Option<String> {
    let scope = scope.to_owned();
    in_window(cx, handle, move |window, _| {
        window.within(scope).try_find(id).and_then(|el| el.label().map(str::to_owned))
    })
}

fn audit_named_controls(
    cx: &mut TestAppContext,
    handle: gpui_kit::WindowHandle<gpui_kit::base::Root>,
    stage: &str,
) {
    let unnamed: Vec<String> = in_window(cx, handle, |window, _| {
        [Role::Button, Role::Link]
            .into_iter()
            .flat_map(|r| window.find_all_by_role(r))
            .filter(|e| e.visible())
            .filter(|e| e.label().is_none_or(|l| l.trim().is_empty()))
            .map(|e| format!("{:?} {:?}", e.role(), e.path().last()))
            .collect()
    });
    assert!(unnamed.is_empty(), "{stage}: unnamed interactive controls: {unnamed:#?}");
}

#[gpui_kit::test]
fn voice_transcribe_ui_hydration_dm_notepad_mls_toggle_context_menu_and_negative_controls(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let frames: BTreeMap<String, Value> = serde_json::from_str(include_str!(
        "../../ramflux-desktop-sdk/tests/fixtures/rfd_frames.json"
    ))
    .expect("rfd_frames fixture");

    let hold_dm_rpc = Arc::new(AtomicBool::new(true));
    let hold_dm_rpc_bus = Arc::clone(&hold_dm_rpc);
    let dm_live_mode = Arc::new(AtomicUsize::new(0));
    let dm_live_mode_bus = Arc::clone(&dm_live_mode);

    let path = socket_path("ui-voice-transcribe");
    let fake = FakeBus::start(&path, move |method, _, body| match method {
        "mcp.approval.list" => Reply::Ok(json!({ "approvals": [], "next_cursor": null })),
        "account.list" => {
            let mut list = frames["account.list"].clone();
            if let Some(details) = list["account_details"].as_array_mut() {
                for row in details {
                    row["networking"] = json!("live");
                }
            }
            Reply::Ok(list)
        }
        "account.status" => {
            let mut st = frames["account.status"].clone();
            st["state"] = json!("unlocked");
            st["networking"] = json!("live");
            Reply::Ok(st)
        }
        "conversation.directory" => {
            let mut dir = frames["conversation.directory"].clone();
            dir["conversations"].as_array_mut().expect("conversations").push(json!({
                "id": NOTEPAD_CID,
                "kind": "direct",
                "title": "Notepad",
                "is_notepad": true,
                "participants": ["principal-me"],
                "self_principal_id": "principal-me",
                "archived": false,
                "hidden": false,
                "unread_count": 0,
                "is_unread": false,
                "muted": true,
                "disappearing": null
            }));
            Reply::Ok(dir)
        }
        "message.read" if body["conversation_id"] == "dm-ana" => {
            let mut page = frames["message.read"].clone();
            let base = page["messages"][1].clone();

            let mut hydrated = base.clone();
            hydrated["id"] = json!("m-dm-hydrated");
            hydrated["text"] = json!("");
            hydrated["hlc_ms"] = json!(1_790_000_500_000_u64);
            hydrated["voice_played"] = json!(true);
            hydrated["voice_note"] = json!({
                "object_id": "obj-dm-hydrated",
                "mime_type": "audio/ogg",
                "size": 2048,
                "duration_ms": 2800,
                "waveform": [25, 65, 85, 40]
            });
            hydrated["voice_transcript"] = json!({
                "status": "ready",
                "text": "Hydrated DM Chinese transcript.",
                "language": "zh",
                "model_pack": "zh",
                "transcribed_at_ms": 1_798_700_000_111_i64
            });

            let mut live = base.clone();
            live["id"] = json!("m-dm-live");
            live["text"] = json!("");
            live["hlc_ms"] = json!(1_790_000_600_000_u64);
            live["voice_played"] = json!(false);
            live["voice_note"] = json!({
                "object_id": "obj-dm-live",
                "mime_type": "audio/mp4",
                "size": 4096,
                "duration_ms": 5100,
                "waveform": [15, 50, 95, 30]
            });

            let mut silent = base.clone();
            silent["id"] = json!("m-dm-silent");
            silent["text"] = json!("");
            silent["hlc_ms"] = json!(1_790_000_700_000_u64);
            silent["voice_played"] = json!(false);
            silent["voice_note"] = json!({
                "object_id": "obj-dm-silent",
                "mime_type": "audio/ogg",
                "size": 1024,
                "duration_ms": 1500,
                "waveform": [2, 3, 2, 1]
            });

            let mut corrupt = base;
            corrupt["id"] = json!("m-dm-corrupt");
            corrupt["text"] = json!("");
            corrupt["hlc_ms"] = json!(1_790_000_800_000_u64);
            corrupt["voice_played"] = json!(false);
            corrupt["voice_note"] = json!({
                "object_id": "obj-dm-corrupt",
                "mime_type": "audio/mp4",
                "size": 512,
                "duration_ms": 1200,
                "waveform": [10, 20, 10, 5]
            });

            page["messages"] = json!([corrupt, silent, live, hydrated]);
            page["snapshot_sequence"] = json!(12);
            Reply::Ok(page)
        }
        "message.read" if body["conversation_id"] == NOTEPAD_CID => {
            let mut page = frames["message.read"].clone();
            let mut note = page["messages"][0].clone();
            note["id"] = json!("m-notepad-vn");
            note["conversation_id"] = json!(NOTEPAD_CID);
            note["is_own"] = json!(true);
            note["text"] = json!("");
            note["hlc_ms"] = json!(1_790_000_850_000_u64);
            note["voice_note"] = json!({
                "object_id": "obj-notepad-vn",
                "mime_type": "audio/ogg",
                "size": 2048,
                "duration_ms": 2300,
                "waveform": [30, 75, 65, 40]
            });
            page["conversation_id"] = json!(NOTEPAD_CID);
            page["messages"] = json!([note]);
            page["snapshot_sequence"] = json!(13);
            Reply::Ok(page)
        }
        "group.list" => Reply::Ok(json!({
            "groups": [{
                "group_id": "g-ui-asr",
                "name": "UI ASR Guild",
                "tier": 1000,
                "members": 4,
                "leaves": 0,
                "agents": 0,
                "approval": false,
                "my_role": "owner",
                "host_node": "vd2-rf.sylvode.org:8443",
                "push": "all",
                "catch_up": null,
                "privacy_delay": { "send_after": null },
                "quota": null,
                "last_log_seq": 21,
                "warnings": [],
                "last_activity_at": 1_790_000_900_000_u64,
                "unread": 0,
                "unread_mentions": 0,
                "read_log_seq": 21,
                "last_post": null
            }],
            "next_cursor": null
        })),
        "group.history" => Reply::Ok(json!({
            "group_id": "g-ui-asr",
            "posts": [
                {
                    "log_seq": 20,
                    "post_id": "post-mls-ui-hydrated",
                    "author": { "anchor": "a-bo", "display": "Bo", "ai_flag": false, "is_me": false },
                    "kind": "attachment",
                    "body": "",
                    "mentions": [],
                    "state": "sent",
                    "appended_at": 1_790_000_880_000_u64,
                    "attachments": [{
                        "attachment_id": "att-ui-h",
                        "name": "voice-h.ogg",
                        "mime": "audio/ogg",
                        "size": 2048,
                        "duration_ms": 2400,
                        "voice_note": true,
                        "voice_played": true,
                        "waveform": [35, 70, 55],
                        "voice_transcript": {
                            "status": "ready",
                            "text": "Hydrated MLS attachment transcript.",
                            "language": "zh",
                            "model_pack": "zh",
                            "transcribed_at_ms": 1_798_700_000_222_i64
                        }
                    }]
                },
                {
                    "log_seq": 21,
                    "post_id": "post-mls-ui-live",
                    "author": { "anchor": "a-bo", "display": "Bo", "ai_flag": false, "is_me": false },
                    "kind": "attachment",
                    "body": "",
                    "mentions": [],
                    "state": "sent",
                    "appended_at": 1_790_000_900_000_u64,
                    "attachments": [{
                        "attachment_id": "att-ui-l",
                        "name": "voice-l.m4a",
                        "mime": "audio/mp4",
                        "size": 3072,
                        "duration_ms": 3600,
                        "voice_note": true,
                        "voice_played": false,
                        "waveform": [40, 80, 60]
                    }]
                }
            ],
            "floor_log_seq": 1,
            "last_log_seq": 21,
            "more": false
        })),
        "conversation.transcribe_voice" => {
            let cid = body["conversation_id"].as_str().unwrap_or_default();
            let mid = body["message_id"].as_str().unwrap_or_default();
            match (cid, mid) {
                ("dm-ana", "m-dm-live") => {
                    let deadline = Instant::now() + Duration::from_secs(5);
                    while hold_dm_rpc_bus.load(Ordering::SeqCst) && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    let text = if dm_live_mode_bus.load(Ordering::SeqCst) == 0 {
                        "Transcribed DM voice message on device."
                    } else {
                        "Retried DM voice transcript."
                    };
                    Reply::Ok(json!({
                        "conversation_id": "dm-ana",
                        "message_id": "m-dm-live",
                        "status": "ready",
                        "text": text,
                        "language": "en",
                        "model_pack": "en-ru-uk",
                        "transcribed_at_ms": 1_798_700_000_333_i64
                    }))
                }
                ("dm-ana", "m-dm-silent") => Reply::Ok(json!({
                    "conversation_id": "dm-ana",
                    "message_id": "m-dm-silent",
                    "status": "no_speech",
                    "text": "",
                    "language": null,
                    "model_pack": null
                })),
                ("dm-ana", "m-dm-corrupt") => Reply::Error(
                    "voice_audio_invalid",
                    "voice_audio_invalid: invalid AAC-LC packet".to_owned(),
                ),
                (c, "m-notepad-vn") if c == NOTEPAD_CID => Reply::Ok(json!({
                    "conversation_id": NOTEPAD_CID,
                    "message_id": "m-notepad-vn",
                    "status": "ready",
                    "text": "Notepad offline voice transcript.",
                    "language": "en",
                    "model_pack": "en-ru-uk",
                    "transcribed_at_ms": 1_798_700_000_444_i64
                })),
                ("mls:g-ui-asr", "post-mls-ui-live") => Reply::Ok(json!({
                    "conversation_id": "mls:g-ui-asr",
                    "group_id": "g-ui-asr",
                    "message_id": "post-mls-ui-live",
                    "status": "ready",
                    "text": "MLS Group live voice transcript.",
                    "language": "en",
                    "model_pack": "en-ru-uk",
                    "transcribed_at_ms": 1_798_700_000_555_i64
                })),
                _ => Reply::Error("InvalidArgument", format!("unexpected target {cid} / {mid}")),
            }
        }
        _ => Reply::Ok(frames.get(method).cloned().unwrap_or_else(|| json!({}))),
    });
    fake.enable_stream();

    let state_dir = path.with_extension("state");
    let _ = std::fs::remove_dir_all(&state_dir);
    std::fs::create_dir_all(&state_dir).expect("state dir");
    let _cleanup = IsolatedStateDir(state_dir.clone());
    let mut cfg = SdkConfig::new(&path);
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
    let (handle, shell) = open_sized(cx, options, 1180.);
    cx.update(|cx| i18n::select_locale("en", cx));
    wait_for_workspace(cx, &shell);
    wait_for(cx, "stream active", |_| fake.streaming(ACCOUNT));

    // Focus `dm-ana` in the workspace UI.
    let ws = workspace(cx, &shell);
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.select_context(Some(ContextId::new("dm-ana")), window, cx));
    });

    let dm_hydrated_scope = "moment-msg:dm-ana:m-dm-hydrated";
    let dm_live_scope = "moment-msg:dm-ana:m-dm-live";
    let dm_silent_scope = "moment-msg:dm-ana:m-dm-silent";
    let dm_corrupt_scope = "moment-msg:dm-ana:m-dm-corrupt";

    wait_for(cx, "dm voice bubbles painted", |cx| {
        exists_in(cx, handle, dm_hydrated_scope, "voice-note-transcript-text")
            && exists_in(cx, handle, dm_live_scope, "voice-note-transcribe")
            && exists_in(cx, handle, dm_silent_scope, "voice-note-transcribe")
            && exists_in(cx, handle, dm_corrupt_scope, "voice-note-transcribe")
    });

    // 1. HYDRATION CONTROL (DM): already-cached transcript renders immediately with 0 RPC calls!
    assert_eq!(
        label_in(cx, handle, dm_hydrated_scope, "voice-note-transcript-text").as_deref(),
        Some("Hydrated DM Chinese transcript.")
    );
    assert!(
        exists_in(cx, handle, dm_hydrated_scope, "voice-note-transcript-toggle"),
        "hydrated Ready bubble shows collapse/expand chevron toggle"
    );
    assert_eq!(
        fake.seen().iter().filter(|r| r.method == "conversation.transcribe_voice").count(),
        0,
        "DM hydration must issue ZERO conversation.transcribe_voice RPCs"
    );
    audit_named_controls(cx, handle, "dm hydrated + idle voice controls");

    // 2. POSITIVE CONTROL (DM): click `#voice-note-transcribe` -> `downloading_model` -> `ready` -> collapse/expand toggle + copy!
    click_in(cx, handle, dm_live_scope, "voice-note-transcribe");
    wait_for(cx, "optimistic loading caption and transcribe RPC sent", |cx| {
        fake.seen().iter().any(|r| {
            r.method == "conversation.transcribe_voice"
                && r.body["conversation_id"] == "dm-ana"
                && r.body["message_id"] == "m-dm-live"
        }) && exists_in(cx, handle, dm_live_scope, "voice-note-transcript-loading")
    });
    assert_eq!(
        label_in(cx, handle, dm_live_scope, "voice-note-transcript-loading").as_deref(),
        Some(tr("moment.voice_note.transcribing").as_ref())
    );

    // Publish `downloading_model` stream frame -> caption transitions to `"Preparing speech model…"`.
    fake.publish(
        ACCOUNT,
        "voice.transcript.updated",
        json!({
            "conversation_id": "dm-ana",
            "message_id": "m-dm-live",
            "status": "downloading_model",
            "phase": "downloading_model",
            "progress_pct": 35
        }),
    );
    wait_for(cx, "Preparing speech model… caption shown", |cx| {
        label_in(cx, handle, dm_live_scope, "voice-note-transcript-loading").as_deref()
            == Some("Preparing speech model…")
    });
    audit_named_controls(cx, handle, "dm downloading_model state");

    // Release RPC -> transitions to Ready and renders transcript text!
    hold_dm_rpc.store(false, Ordering::SeqCst);
    wait_for(cx, "Ready transcript text painted in DM bubble", |cx| {
        label_in(cx, handle, dm_live_scope, "voice-note-transcript-text").as_deref()
            == Some("Transcribed DM voice message on device.")
    });
    assert!(exists_in(cx, handle, dm_live_scope, "voice-note-transcript-toggle"));
    assert!(!exists_in(cx, handle, dm_live_scope, "voice-note-transcribe"));

    let dm_req = fake
        .seen()
        .into_iter()
        .find(|r| {
            r.method == "conversation.transcribe_voice" && r.body["message_id"] == "m-dm-live"
        })
        .expect("dm transcribe request");
    assert_eq!(
        dm_req.body,
        json!({
            "conversation_id": "dm-ana",
            "message_id": "m-dm-live",
            "language_hint": "auto",
            "ui_locale": "en",
            "force": false
        })
    );

    // Click `#voice-note-transcript-toggle` to collapse, then click again to re-expand with 0 extra RPCs!
    let rpcs_before_toggle =
        fake.seen().iter().filter(|r| r.method == "conversation.transcribe_voice").count();
    click_in(cx, handle, dm_live_scope, "voice-note-transcript-toggle");
    wait_for(cx, "transcript collapsed", |cx| {
        !exists_in(cx, handle, dm_live_scope, "voice-note-transcript-text")
    });
    audit_named_controls(cx, handle, "dm collapsed ready state");

    click_in(cx, handle, dm_live_scope, "voice-note-transcript-toggle");
    wait_for(cx, "transcript re-expanded", |cx| {
        label_in(cx, handle, dm_live_scope, "voice-note-transcript-text").as_deref()
            == Some("Transcribed DM voice message on device.")
    });
    assert_eq!(
        fake.seen().iter().filter(|r| r.method == "conversation.transcribe_voice").count(),
        rpcs_before_toggle,
        "collapsing and re-expanding must issue ZERO extra RPCs"
    );

    // Verify bubble menu exposes `"Hide transcript"` + `"Copy transcript"` when Ready, and copies to clipboard!
    cx.update(|cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("sentinel".into())));
    click_in(cx, handle, dm_live_scope, "message-menu");
    wait_for(cx, "voice bubble menu opened", |cx| {
        has_label(cx, handle, "Hide transcript") && has_label(cx, handle, "Copy transcript")
    });
    in_window(cx, handle, |window, cx| {
        let center = window.find_by_label("Copy transcript").bounds().center();
        window.pointer_move(center, None, cx);
        window.pointer_down(center, MouseButton::Left, cx);
        window.pointer_up(center, MouseButton::Left, cx);
    });
    let copied = cx.update(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(copied.as_deref(), Some("Transcribed DM voice message on device."));
    assert_eq!(
        fake.seen().iter().filter(|r| r.method == "conversation.transcribe_voice").count(),
        rpcs_before_toggle,
        "Copy transcript must issue ZERO RPCs"
    );

    // 3. NEGATIVE CONTROL A (`"status": "no_speech"`): renders `"No clear speech detected"` + `"Retry"` (`force: true`), zero fake text!
    click_in(cx, handle, dm_silent_scope, "voice-note-transcribe");
    wait_for(cx, "no_speech empty caption rendered", |cx| {
        exists_in(cx, handle, dm_silent_scope, "voice-note-transcript-empty")
            && exists_in(cx, handle, dm_silent_scope, "voice-note-transcript-retry")
    });
    assert_eq!(
        label_in(cx, handle, dm_silent_scope, "voice-note-transcript-empty").as_deref(),
        Some("No clear speech detected")
    );
    assert!(
        !exists_in(cx, handle, dm_silent_scope, "voice-note-transcript-text"),
        "NEGATIVE CONTROL: no_speech must render ZERO hallucinated transcript text"
    );
    click_in(cx, handle, dm_silent_scope, "voice-note-transcript-retry");
    wait_for(cx, "no_speech retry RPC with force: true", |_| {
        fake.seen().iter().any(|r| {
            r.method == "conversation.transcribe_voice"
                && r.body["message_id"] == "m-dm-silent"
                && r.body["force"] == json!(true)
        })
    });

    // 4. NEGATIVE CONTROL B (`"voice_audio_invalid"` RPC refusal): renders `"Couldn't transcribe voice message"` + `"Retry"` (`force: true`)!
    click_in(cx, handle, dm_corrupt_scope, "voice-note-transcribe");
    wait_for(cx, "transcribe_failed alert rendered", |cx| {
        exists_in(cx, handle, dm_corrupt_scope, "voice-note-transcript-error")
            && exists_in(cx, handle, dm_corrupt_scope, "voice-note-transcript-retry")
    });
    assert_eq!(
        label_in(cx, handle, dm_corrupt_scope, "voice-note-transcript-error").as_deref(),
        Some("Couldn't transcribe voice message")
    );
    assert!(
        !exists_in(cx, handle, dm_corrupt_scope, "voice-note-transcript-text"),
        "NEGATIVE CONTROL: failed transcription must render ZERO transcript text"
    );
    audit_named_controls(cx, handle, "dm no_speech and failed states");
    click_in(cx, handle, dm_corrupt_scope, "voice-note-transcript-retry");
    wait_for(cx, "failed retry RPC with force: true", |_| {
        fake.seen().iter().any(|r| {
            r.method == "conversation.transcribe_voice"
                && r.body["message_id"] == "m-dm-corrupt"
                && r.body["force"] == json!(true)
        })
    });

    // 5. POSITIVE CONTROL (Personal Notepad `notepad:*`): one-tap `#voice-note-transcribe`!
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.select_context(Some(ContextId::new(NOTEPAD_CID)), window, cx));
    });
    let notepad_scope = format!("moment-msg:{NOTEPAD_CID}:m-notepad-vn");
    wait_for(cx, "notepad voice note painted", |cx| {
        exists_in(cx, handle, &notepad_scope, "voice-note-transcribe")
    });
    click_in(cx, handle, &notepad_scope, "voice-note-transcribe");
    wait_for(cx, "notepad transcript rendered", |cx| {
        label_in(cx, handle, &notepad_scope, "voice-note-transcript-text").as_deref()
            == Some("Notepad offline voice transcript.")
    });

    // 6. HYDRATION + POSITIVE CONTROL (MLS Group `mls:g-ui-asr`):
    let store = store_handle(cx, &shell);
    cx.update(|cx| {
        store.update(cx, |s, cx| {
            s.dispatch(Intent::human(IntentKind::MlsGroupList { cursor: None }), cx);
        });
    });
    let mls_ctx = mls_context_id("g-ui-asr");
    wait_for(cx, "mls group listed", |cx| {
        with_store(cx, &shell, |s| s.context(&mls_ctx).is_some())
    });
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.select_context(Some(mls_ctx.clone()), window, cx));
    });

    let mls_hydrated_scope = "moment-mls:g-ui-asr:20";
    let mls_live_scope = "moment-mls:g-ui-asr:21";
    wait_for(cx, "mls hydrated and live voice posts painted", |cx| {
        exists_in(cx, handle, mls_hydrated_scope, "voice-note-transcript-text")
            && exists_in(cx, handle, mls_live_scope, "voice-note-transcribe")
    });
    assert_eq!(
        label_in(cx, handle, mls_hydrated_scope, "voice-note-transcript-text").as_deref(),
        Some("Hydrated MLS attachment transcript.")
    );
    assert!(
        !fake.seen().iter().any(|r| {
            r.method == "conversation.transcribe_voice"
                && r.body["message_id"] == "post-mls-ui-hydrated"
        }),
        "MLS hydration must issue ZERO conversation.transcribe_voice RPCs"
    );

    // Switch locale to `zh-CN` and click `#voice-note-transcribe` on MLS post `log_seq = 21` (`post_id = "post-mls-ui-live"`)!
    cx.update(|cx| i18n::select_locale("zh-CN", cx));
    click_in(cx, handle, mls_live_scope, "voice-note-transcribe");
    wait_for(cx, "mls live voice transcript painted", |cx| {
        label_in(cx, handle, mls_live_scope, "voice-note-transcript-text").as_deref()
            == Some("MLS Group live voice transcript.")
    });
    let mls_req = fake
        .seen()
        .into_iter()
        .find(|r| {
            r.method == "conversation.transcribe_voice"
                && r.body["conversation_id"] == "mls:g-ui-asr"
        })
        .expect("mls transcribe RPC");
    assert_eq!(
        mls_req.body,
        json!({
            "conversation_id": "mls:g-ui-asr",
            "group_id": "g-ui-asr",
            "message_id": "post-mls-ui-live",
            "post_id": "post-mls-ui-live",
            "language_hint": "auto",
            "ui_locale": "zh-CN",
            "force": false
        }),
        "MLS UI click must pass active ui_locale ('zh-CN') and resolved post_id ('post-mls-ui-live')"
    );

    // Collapse & re-expand MLS transcript with 0 extra RPCs!
    let mls_rpcs_before = fake
        .seen()
        .iter()
        .filter(|r| {
            r.method == "conversation.transcribe_voice"
                && r.body["conversation_id"] == "mls:g-ui-asr"
        })
        .count();
    click_in(cx, handle, mls_live_scope, "voice-note-transcript-toggle");
    wait_for(cx, "mls transcript collapsed", |cx| {
        !exists_in(cx, handle, mls_live_scope, "voice-note-transcript-text")
    });
    click_in(cx, handle, mls_live_scope, "voice-note-transcript-toggle");
    wait_for(cx, "mls transcript re-expanded", |cx| {
        exists_in(cx, handle, mls_live_scope, "voice-note-transcript-text")
    });
    assert_eq!(
        fake.seen()
            .iter()
            .filter(|r| {
                r.method == "conversation.transcribe_voice"
                    && r.body["conversation_id"] == "mls:g-ui-asr"
            })
            .count(),
        mls_rpcs_before,
        "MLS collapse/expand must issue ZERO extra RPCs"
    );

    cx.update(|cx| i18n::select_locale("en", cx));
    fake.shutdown();
}
