// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Adversarial FakeBus contract tests for Voice Note send, inbound translation,
//! single-bubble convergence, localized preview projection, and monotonic played
//! markers across 1:1 Human DM, Agent DM, and MLS Group.

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use common::*;
use parking_lot::Mutex;
use ramflux_desktop_core::mls_group as mls;
use ramflux_desktop_core::{
    AccountId, ContextId, ContextPreview, Intent, IntentKind, MomentId, MomentKind, ParticipantId,
    Source as _, Timestamp, TransferState, format_voice_duration, handle_intent,
};
use serde_json::{Value, json};

fn temp_voice_dir(tag: &str) -> PathBuf {
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("ramflux-sdk-vn-{tag}-{pid}-{nanos}"));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn sample_ogg_voice_note(
    dir: &std::path::Path,
    stem: &str,
    _duration_ms: u64,
) -> (PathBuf, Vec<u8>) {
    // Valid Ogg Opus BOS page (`OggS` + `OpusHead` magic) so `importer::sniff_bytes`
    // deterministically classifies the clip as `audio/ogg` without synthetic fallbacks.
    let mut ogg_bytes = Vec::from(
        &b"OggS\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x01\x13OpusHead\x01\x01\x38\x01\x80\xbb\x00\x00\x00\x00\x00"[..],
    );
    ogg_bytes.resize(1024, 0x5a);
    let waveform: Vec<u8> = (0_u16..64).map(|i| (15 + ((i * 13) % 85)) as u8).collect();
    let path = dir.join(format!("{stem}.ogg"));
    std::fs::write(&path, &ogg_bytes).expect("write ogg opus fixture");
    (path, waveform)
}

#[test]
fn dm_agent_and_mls_voice_note_send_contract_negative_control_and_single_bubble_convergence() {
    let scratch = temp_voice_dir("send-contract");
    let (dm_ogg, waveform) = sample_ogg_voice_note(&scratch, "vn-dm", 1_200);
    let (agent_ogg, _) = sample_ogg_voice_note(&scratch, "vn-agent", 1_200);
    let (mls_ogg, _) = sample_ogg_voice_note(&scratch, "vn-mls", 1_200);

    // Negative control regular document attachment: MUST NOT emit `voice_note` in finish.
    let pdf_path = scratch.join("report.pdf");
    std::fs::write(&pdf_path, b"%PDF-1.4\nregular attachment negative control\n")
        .expect("write pdf");

    assert_eq!(waveform.len(), 64);
    assert!(waveform.iter().any(|&b| b > 20), "non-silent 64-bar waveform");

    let committed_dm_rows: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let dm_rows_bus = Arc::clone(&committed_dm_rows);

    let bus_path = socket_path("vn-send-3way");
    let fake = FakeBus::start(&bus_path, move |method, _, body| match method {
        "attachment.enable" => Reply::Ok(json!({ "enabled": true })),
        "attachment.transfer.list" => Reply::Ok(json!({ "transfers": [] })),
        "attachment.prepare.begin" => Reply::Ok(json!({
            "prepare_id": format!(
                "prep-{}-{}",
                body["operation_id"].as_str().unwrap_or("op"),
                body["file_name"].as_str().unwrap_or("f")
            ),
            "generation": 1,
            "state": "accepting",
            "accepted_through": 0,
            "max_chunk": 65_536
        })),
        "attachment.prepare.chunk" => Reply::Ok(json!({ "accepted": true })),
        "attachment.prepare.finish" => Reply::Ok(json!({ "ready": true, "state": "finished" })),
        "attachment.prepare.cancel" => Reply::Ok(json!({ "cancelled": true })),
        "mcp.approval.list" => Reply::Ok(json!({ "approvals": [], "next_cursor": null })),
        "conversation.directory" => {
            let mut dir = frames()["conversation.directory"].clone();
            dir["conversations"].as_array_mut().expect("conversations").push(json!({
                "id": "dm-agent",
                "kind": "direct",
                "title": "PRX Helper",
                "participants": ["principal-agent", "principal-me"],
                "self_principal_id": "principal-me",
                "archived": false,
                "hidden": false,
                "unread_count": 0,
                "is_unread": false,
                "muted": false,
                "disappearing": null,
                "direct_route": {
                    "recipient_principal_commitment": "AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwM",
                    "recipient_device_ids": ["device-agent"],
                    "target_delivery_id": "target-agent",
                    "federation": null
                }
            }));
            Reply::Ok(dir)
        }
        "identity.directory" => {
            let mut idents = frames()["identity.directory"].clone();
            idents["identities"].as_array_mut().expect("identities").push(json!({
                "principal_id": "principal-agent",
                "display_name": "PRX Helper",
                "peer_kind": "agent",
                "ai_flag": true,
                "trust_state": "verified",
                "devices": [{
                    "device_id": "device-agent",
                    "target_delivery_id": "target-agent",
                    "federation": null
                }]
            }));
            Reply::Ok(idents)
        }
        "group.list" => Reply::Ok(json!({
            "groups": [{
                "group_id": "g-design",
                "name": "Design Guild",
                "tier": 1000,
                "members": 4,
                "leaves": 0,
                "agents": 1,
                "approval": false,
                "my_role": "owner",
                "host_node": "vd2-rf.sylvode.org:8443",
                "push": "all",
                "catch_up": null,
                "privacy_delay": { "send_after": null },
                "quota": null,
                "last_log_seq": 5,
                "warnings": [],
                "last_activity_at": 1_790_000_100_000_u64,
                "unread": 0,
                "unread_mentions": 0,
                "read_log_seq": 5,
                "last_post": null
            }],
            "next_cursor": null
        })),
        "group.history" => Reply::Ok(json!({
            "group_id": "g-design",
            "posts": [],
            "has_more": false,
            "floor_log_seq": 0
        })),
        "conversation.send" => {
            let conv = body["conversation_id"].as_str().unwrap_or_default().to_owned();
            let op_id = body["operation_id"]
                .as_str()
                .or_else(|| body["client_message_id"].as_str())
                .unwrap_or("cmi-1")
                .to_owned();
            let is_vn = body["prepares"]
                .as_array()
                .and_then(|a| a.first())
                .and_then(|p| p["prepare_id"].as_str())
                .is_some_and(|id| id.contains(".ogg"));
            let wire_id = format!("wire-{conv}-{}", if is_vn { "vn" } else { "doc" });
            if conv == "dm-ana" && is_vn {
                let mut row = frames()["message.read"]["messages"][0].clone();
                row["id"] = json!(wire_id);
                row["client_message_id"] = json!(op_id);
                row["operation_id"] = json!(op_id);
                row["conversation_id"] = json!("dm-ana");
                row["is_own"] = json!(true);
                row["state"] = json!("content");
                row["kind"] = json!("message");
                row["text"] = json!("");
                row["hlc_ms"] = json!(1_790_000_900_000_u64);
                row["voice_played"] = json!(true);
                row["voice_note"] = json!({
                    "object_id": "obj-vn-dm-1",
                    "mime_type": "audio/ogg",
                    "size": 2048,
                    "duration_ms": 1200,
                    "duration_text": "0:01",
                    "waveform": [30, 60, 90, 45]
                });
                dm_rows_bus.lock().push(row);
            }
            Reply::Ok(json!({
                "message_id": wire_id,
                "client_message_id": op_id,
                "conversation_id": conv,
                "delivery_state": "submitted",
                "deliveries": []
            }))
        }
        "group.send" => Reply::Ok(json!({
            "group_id": body["group_id"],
            "post_id": "post-vn-mls-1",
            "state": "sent",
            "log_seq": 6
        })),
        "message.read" if body["conversation_id"] == "dm-ana" => {
            let mut page = frames()["message.read"].clone();
            let extra = dm_rows_bus.lock().clone();
            if body.get("after_sequence").is_some() {
                Reply::Ok(json!({
                    "schema": page["schema"],
                    "conversation_id": "dm-ana",
                    "changes": extra,
                    "next_after": 10,
                    "more": false,
                    "snapshot_sequence": 10
                }))
            } else {
                let arr = page["messages"].as_array_mut().expect("messages");
                for row in extra {
                    arr.insert(0, row);
                }
                page["snapshot_sequence"] = json!(10);
                Reply::Ok(page)
            }
        }
        "message.read" if body["conversation_id"] == "dm-agent" => {
            let mut page = frames()["message.read"].clone();
            page["conversation_id"] = json!("dm-agent");
            page["messages"] = json!([]);
            Reply::Ok(page)
        }
        _ => fixture(method),
    });
    fake.enable_stream();

    let hub = hub(&bus_path);
    let mut account = Fed::new(hub.account_source(AccountId::new("acct-main")));
    let dm_ctx = ContextId::new("dm-ana");
    let agent_ctx = ContextId::new("dm-agent");
    let mls_ctx = mls::context_id("g-design");

    account.until("dm and agent contexts ready", |s, _| {
        s.context(&dm_ctx).is_some()
            && s.context(&agent_ctx).is_some()
            && s.participant(&ParticipantId::new("principal-ana")).is_some()
            && s.devices().next().is_some()
    });
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::MlsGroupList { cursor: None }),
        Timestamp(900),
    )
    .expect("list mls groups")
    {
        account.source.submit(effect);
    }
    account.until("mls context ready", |s, _| s.context(&mls_ctx).is_some());
    account.source.focus(Some(&dm_ctx));
    account.until("stream ready", |_, _| fake.streaming("acct-main"));

    // 1. Send Voice Note in 1:1 Human DM (`dm-ana`) with reply_to.
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::SendVoiceNote {
            context_id: dm_ctx.clone(),
            path: dm_ogg.to_string_lossy().into_owned(),
            mime_type: "audio/ogg".to_owned(),
            duration_ms: 1_200,
            waveform: waveform.clone(),
            caption: String::new(),
            reply_to: Some(MomentId::new("msg:dm-ana:m1")),
            mentions: Vec::new(),
        }),
        Timestamp(1_000),
    )
    .expect("plan dm voice note")
    {
        account.source.submit(effect);
    }

    // 2. Send Voice Note in 1:1 Agent DM (`dm-agent`).
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::SendVoiceNote {
            context_id: agent_ctx.clone(),
            path: agent_ogg.to_string_lossy().into_owned(),
            mime_type: "audio/ogg".to_owned(),
            duration_ms: 1_200,
            waveform: waveform.clone(),
            caption: String::new(),
            reply_to: None,
            mentions: Vec::new(),
        }),
        Timestamp(1_100),
    )
    .expect("plan agent voice note")
    {
        account.source.submit(effect);
    }

    // 3. Send Voice Note in MLS Group (`mls:g-design`).
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::SendVoiceNote {
            context_id: mls_ctx.clone(),
            path: mls_ogg.to_string_lossy().into_owned(),
            mime_type: "audio/ogg".to_owned(),
            duration_ms: 1_200,
            waveform: waveform.clone(),
            caption: String::new(),
            reply_to: None,
            mentions: Vec::new(),
        }),
        Timestamp(1_200),
    )
    .expect("plan mls voice note")
    {
        account.source.submit(effect);
    }

    // 4. Negative control: send regular non-voice file attachment (`report.pdf`).
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::AttachObject {
            context_id: dm_ctx.clone(),
            path: pdf_path.to_string_lossy().into_owned(),
        }),
        Timestamp(1_300),
    )
    .expect("plan regular file")
    {
        account.source.submit(effect);
    }

    account.until("all 4 prepares finished and sent", |_, _| {
        let seen = fake.seen();
        seen.iter().filter(|s| s.method == "attachment.prepare.finish").count() == 4
            && seen.iter().filter(|s| s.method == "conversation.send").count() == 3
            && seen.iter().filter(|s| s.method == "group.send").count() == 1
    });

    // Trigger message.received so `dm-ana` reconciles daemon wire message with optimistic outbox row.
    fake.publish("acct-main", "message.received", json!({ "conversation_id": "dm-ana" }));
    account.until("wire voice note converged in dm-ana", |s, _| {
        fake.seen()
            .iter()
            .filter(|r| r.method == "message.read" && r.body["conversation_id"] == "dm-ana")
            .count()
            >= 2
            && s.context_moments(&dm_ctx).any(|m| {
                matches!(
                    &m.kind,
                    MomentKind::Message(p)
                        if p.voice_note.is_some()
                            && !matches!(p.receipt, ramflux_desktop_core::Receipt::Sending)
                )
            })
    });
    account.settle(60);

    let seen = fake.seen();
    let finishes: Vec<&ramflux_desktop_test::fake_bus::Seen> =
        seen.iter().filter(|s| s.method == "attachment.prepare.finish").collect();
    assert_eq!(finishes.len(), 4);

    let mut voice_finish_count = 0;
    let mut doc_finish_count = 0;
    for req in finishes {
        let prep_id = req.body["prepare_id"].as_str().unwrap_or_default();
        if prep_id.contains(".ogg") {
            voice_finish_count += 1;
            assert_eq!(req.body["voice_note"], json!(true), "voice_note flag must be true");
            assert_eq!(req.body["duration_ms"], json!(1200), "duration_ms must be JSON integer");
            let wf = req.body["waveform"].as_array().expect("waveform array");
            assert_eq!(wf.len(), 64);
            assert!(wf.iter().all(|v| v.as_u64().is_some_and(|n| n <= 100)));
            assert!(req.body.get("width").is_none(), "width must be omitted on voice note");
            assert!(req.body.get("height").is_none(), "height must be omitted on voice note");
            assert!(req.body.get("animated").is_none(), "animated must be omitted on voice note");
            assert!(req.body.get("thumbnail").is_none(), "thumbnail must be omitted on voice note");
        } else {
            doc_finish_count += 1;
            assert!(
                req.body.get("voice_note").is_none(),
                "NEGATIVE CONTROL: regular attachment MUST NOT emit voice_note field: {}",
                req.body
            );
        }
    }
    assert_eq!(voice_finish_count, 3, "DM + Agent DM + MLS Group voice finishes");
    assert_eq!(doc_finish_count, 1, "regular PDF negative control finish");

    // Verify DM conversation.send carries strictly Core's `#[serde(deny_unknown_fields)]` schema
    // (`conversation_id`, `text`, `prepares` — zero `reply_to` or unknown fields on DM wire)
    // while MLS `group.send` carries `group_id` + `prepares`.
    let dm_vn_send = seen
        .iter()
        .find(|s| {
            s.method == "conversation.send"
                && s.body["conversation_id"] == "dm-ana"
                && s.body["prepares"]
                    .as_array()
                    .and_then(|a| a.first())
                    .and_then(|p| p["prepare_id"].as_str())
                    .is_some_and(|id| id.contains(".ogg"))
        })
        .expect("dm voice conversation.send");
    assert!(
        dm_vn_send.body.get("reply_to").is_none()
            && dm_vn_send.body.get("participant_id").is_none(),
        "DM conversation.send must respect Core #[serde(deny_unknown_fields)]: {}",
        dm_vn_send.body
    );

    let mls_send = seen.iter().find(|s| s.method == "group.send").expect("mls group.send");
    assert_eq!(mls_send.body["group_id"], json!("g-design"));
    assert_eq!(mls_send.body["prepares"].as_array().map(Vec::len), Some(1));

    // Verify temp staging voice files were unlinked once copied into the private outbox,
    // while the user's regular PDF file was NOT deleted!
    assert!(!dm_ogg.exists(), "staging voice note file unlinked after outbox copy");
    assert!(!agent_ogg.exists(), "staging agent voice note file unlinked after outbox copy");
    assert!(!mls_ogg.exists(), "staging mls voice note file unlinked after outbox copy");
    assert!(pdf_path.exists(), "user document path untouched");

    // Single-bubble convergence in `dm-ana`: strictly 1 voice note moment (zero optimistic+wire duplicate!).
    let dm_voice_moments: Vec<&ramflux_desktop_core::Moment> = account
        .store
        .context_moments(&dm_ctx)
        .filter(|m| matches!(&m.kind, MomentKind::Message(p) if p.voice_note.is_some()))
        .collect();
    assert_eq!(
        dm_voice_moments.len(),
        1,
        "SINGLE-BUBBLE CONVERGENCE: optimistic voice bubble must converge into wire bubble without duplicates: {:?}",
        dm_voice_moments.iter().map(|m| m.id.as_str()).collect::<Vec<_>>()
    );

    let _ = std::fs::remove_dir_all(&scratch);
    fake.shutdown();
}

#[test]
fn inbound_dm_fallback_mls_attachments_played_markers_and_legacy_unknown_method_tolerance() {
    let older_daemon_mode = Arc::new(AtomicBool::new(false));
    let older_daemon_bus = Arc::clone(&older_daemon_mode);

    let bus_path = socket_path("vn-inbound-played");
    let fake = FakeBus::start(&bus_path, move |method, _, body| match method {
        "mcp.approval.list" => Reply::Ok(json!({ "approvals": [], "next_cursor": null })),
        "conversation.directory" => {
            let mut dir = frames()["conversation.directory"].clone();
            if let Some(ana) = dir["conversations"]
                .as_array_mut()
                .and_then(|a| a.iter_mut().find(|c| c["id"] == "dm-ana"))
            {
                ana["preview"] = json!({
                    "kind": "voice_note",
                    "duration_ms": 12_340
                });
            }
            Reply::Ok(dir)
        }
        "message.read" if body["conversation_id"] == "dm-ana" => {
            let mut page = frames()["message.read"].clone();
            let base = page["messages"][1].clone();
            let mut fallback = base.clone();
            fallback["id"] = json!("m-vn-fallback");
            fallback["text"] = json!("");
            fallback["hlc_ms"] = json!(1_790_000_600_000_u64);
            fallback["voice_played"] = json!(false);
            fallback["content"] = json!({
                "kind": "message",
                "message": {
                    "media": [{
                        "object_id": "obj-vn-fallback",
                        "mime_type": "audio/ogg",
                        "file_name": "voice.ogg",
                        "size": 1536,
                        "duration_ms": 420,
                        "voice_note": true,
                        "waveform": [15, 45, 75, 30]
                    }]
                }
            });

            let mut primary = base;
            primary["id"] = json!("m-vn-primary");
            primary["text"] = json!("");
            primary["hlc_ms"] = json!(1_790_000_500_000_u64);
            primary["voice_played"] = json!(false);
            primary["voice_note"] = json!({
                "object_id": "obj-vn-primary",
                "mime_type": "audio/mp4",
                "size": 4096,
                "duration_ms": 12_340,
                "duration_text": "0:12",
                "waveform": [10, 50, 90, 20]
            });

            page["messages"] = json!([fallback, primary]);
            page["snapshot_sequence"] = json!(5);
            Reply::Ok(page)
        }
        "group.list" => Reply::Ok(json!({
            "groups": [{
                "group_id": "g-voice",
                "name": "Voice Room",
                "tier": 1000,
                "members": 3,
                "leaves": 0,
                "agents": 0,
                "approval": false,
                "my_role": "member",
                "host_node": "vd2-rf.sylvode.org:8443",
                "push": "all",
                "catch_up": null,
                "privacy_delay": { "send_after": null },
                "quota": null,
                "last_log_seq": 2,
                "warnings": [],
                "last_activity_at": 1_790_000_700_000_u64,
                "unread": 1,
                "unread_mentions": 0,
                "read_log_seq": 1,
                "last_post": {
                    "log_seq": 2,
                    "kind": "voice_note",
                    "voice_note": true,
                    "duration_ms": 750,
                    "author": { "anchor": "a-bo", "display": "Bo", "ai_flag": false, "is_me": false },
                    "snippet": "",
                    "appended_at": 1_790_000_700_000_u64
                }
            }],
            "next_cursor": null
        })),
        "group.history" => Reply::Ok(json!({
            "group_id": "g-voice",
            "posts": [{
                "log_seq": 2,
                "post_id": "p-mls-vn-1",
                "author": { "anchor": "a-bo", "display": "Bo", "ai_flag": false, "is_me": false },
                "kind": "text",
                "body": "",
                "mentions": [],
                "state": "sent",
                "appended_at": 1_790_000_700_000_u64,
                "attachments": [{
                    "attachment_id": "att-mls-vn-1",
                    "name": "voice-mls.ogg",
                    "mime": "audio/ogg",
                    "size": 3072,
                    "duration_ms": 750,
                    "duration_text": "0:01",
                    "voice_note": true,
                    "voice_played": false,
                    "waveform": [25, 80, 40]
                }]
            }],
            "floor_log_seq": 1,
            "last_log_seq": 2,
            "more": false
        })),
        "message.voice_played" => {
            if older_daemon_bus.load(Ordering::SeqCst) {
                Reply::Error("UnknownMethod", "unknown method: message.voice_played".to_owned())
            } else {
                Reply::Ok(json!({ "updated": true }))
            }
        }
        "group.voice_played" => Reply::Ok(json!({ "updated": true })),
        _ => fixture(method),
    });
    fake.enable_stream();

    let hub = hub(&bus_path);
    let mut account = Fed::new(hub.account_source(AccountId::new("acct-main")));
    let dm_ctx = ContextId::new("dm-ana");
    let mls_ctx = mls::context_id("g-voice");

    account.source.focus(Some(&dm_ctx));
    account.until("dm voice notes loaded", |s, _| {
        s.moment(&MomentId::new("msg:dm-ana:m-vn-primary")).is_some()
            && s.moment(&MomentId::new("msg:dm-ana:m-vn-fallback")).is_some()
    });
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::MlsGroupList { cursor: None }),
        Timestamp(1_950),
    )
    .expect("list mls groups")
    {
        account.source.submit(effect);
    }
    account.until("mls voice group listed", |s, _| s.context(&mls_ctx).is_some());

    // Verify sub-second rounding (`1..=999 ms` -> `"0:01"`) and standard formatting (`12_340 ms` -> `"0:12"`).
    assert_eq!(format_voice_duration(0), "0:00");
    assert_eq!(format_voice_duration(420), "0:01");
    assert_eq!(format_voice_duration(999), "0:01");
    assert_eq!(format_voice_duration(12_340), "0:12");

    // Verify primary `row["voice_note"]` (with empty `media: []`) synthesized a pullable `Object`!
    let primary_moment =
        account.store.moment(&MomentId::new("msg:dm-ana:m-vn-primary")).expect("primary moment");
    let MomentKind::Message(primary_payload) = &primary_moment.kind else {
        panic!("expected Message");
    };
    let primary_vn = primary_payload.voice_note.as_ref().expect("primary voice_note");
    assert_eq!(primary_vn.mime_type, "audio/mp4");
    assert_eq!(primary_vn.duration_ms, 12_340);
    assert!(!primary_payload.voice_played);
    let synth_obj =
        account.store.object(&primary_vn.object_id).expect("synthesized pullable Object");
    assert!(matches!(synth_obj.transfer, TransferState::Queued));

    // Verify fallback `media[0]["voice_note"] == true` parsed into `MessagePayload.voice_note`
    // and projected as `ContextPreview::VoiceNote { duration_ms: Some(420) }`!
    let fallback_moment =
        account.store.moment(&MomentId::new("msg:dm-ana:m-vn-fallback")).expect("fallback moment");
    let MomentKind::Message(fallback_payload) = &fallback_moment.kind else {
        panic!("expected Message");
    };
    let fallback_vn = fallback_payload.voice_note.as_ref().expect("fallback voice_note");
    assert_eq!(fallback_vn.duration_ms, 420);
    assert_eq!(fallback_vn.waveform.len(), 64);

    let dm_preview = &account.store.context(&dm_ctx).expect("dm-ana").preview;
    assert_eq!(
        dm_preview,
        &Some(ContextPreview::VoiceNote { duration_ms: Some(12_340) }),
        "conversation.directory voice_note preview parsed into ContextPreview::VoiceNote"
    );
    let projected_page =
        ramflux_desktop_core::projection::conversations::conversations(&account.store, "", 0, 20)
            .expect("conversations page");
    let projected_row = projected_page
        .rows
        .into_iter()
        .find(|r| r.context.id == dm_ctx)
        .expect("dm-ana projected row");
    assert_eq!(
        projected_row.preview,
        ramflux_desktop_core::projection::conversations::Preview::VoiceNote {
            duration_ms: Some(420),
        },
        "newest loaded voice note moment drives live ConversationRow::preview"
    );

    // Load MLS group timeline and verify MLS voice attachment + last_post preview.
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::MlsGroupHistory {
            group_id: "g-voice".to_owned(),
            direction: mls::HistoryDirection::Newest,
        }),
        Timestamp(2_000),
    )
    .expect("open mls timeline")
    {
        account.source.submit(effect);
    }
    let mls_moment_id = MomentId::new("mls:g-voice:2");
    account.until("mls voice post loaded", |s, _| s.moment(&mls_moment_id).is_some());

    let mls_summary = account.store.mls_group("g-voice").expect("mls summary");
    let last_post = mls_summary.last_post.as_ref().expect("mls last_post");
    assert!(last_post.voice_note);
    assert_eq!(last_post.duration_ms, Some(750));

    let mls_moment = account.store.moment(&mls_moment_id).expect("mls moment");
    let MomentKind::Message(mls_payload) = &mls_moment.kind else {
        panic!("expected MLS Message");
    };
    assert_eq!(mls_payload.voice_note.as_ref().map(|v| v.duration_ms), Some(750));
    assert!(!mls_payload.voice_played);

    // 1. Dispatch `MarkVoiceNotePlayed` on DM (`m-vn-primary`) -> sends `message.voice_played`.
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::MarkVoiceNotePlayed {
            context: dm_ctx.clone(),
            message_id: MomentId::new("msg:dm-ana:m-vn-primary"),
        }),
        Timestamp(2_100),
    )
    .expect("mark dm voice played")
    {
        account.source.submit(effect);
    }

    // 2. Dispatch `MarkVoiceNotePlayed` on MLS (`mls:g-voice:post:p-mls-vn-1`) -> sends `group.voice_played`.
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::MarkVoiceNotePlayed {
            context: mls_ctx,
            message_id: mls_moment_id.clone(),
        }),
        Timestamp(2_200),
    )
    .expect("mark mls voice played")
    {
        account.source.submit(effect);
    }

    account.until("both dm and mls voice_played sent and store updated", |s, _| {
        let dm_played = s
            .moment(&MomentId::new("msg:dm-ana:m-vn-primary"))
            .is_some_and(|m| matches!(&m.kind, MomentKind::Message(p) if p.voice_played));
        let mls_played = s
            .moment(&mls_moment_id)
            .is_some_and(|m| matches!(&m.kind, MomentKind::Message(p) if p.voice_played));
        let seen = fake.seen();
        dm_played
            && mls_played
            && seen.iter().any(|r| r.method == "message.voice_played")
            && seen.iter().any(|r| r.method == "group.voice_played")
    });

    let seen = fake.seen();
    let dm_vp = seen.iter().find(|r| r.method == "message.voice_played").expect("dm voice_played");
    assert_eq!(
        dm_vp.body,
        json!({
            "conversation_id": "dm-ana",
            "message_id": "m-vn-primary",
        })
    );
    let mls_vp = seen.iter().find(|r| r.method == "group.voice_played").expect("mls voice_played");
    assert_eq!(
        mls_vp.body,
        json!({
            "group_id": "g-voice",
            "post_id": "p-mls-vn-1",
        })
    );

    // 3. Older daemon compatibility negative control: `UnknownMethod` on `message.voice_played`
    // MUST still flip local optimistic `voice_played = true` and emit ZERO failure toasts!
    older_daemon_mode.store(true, Ordering::SeqCst);
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::MarkVoiceNotePlayed {
            context: dm_ctx,
            message_id: MomentId::new("msg:dm-ana:m-vn-fallback"),
        }),
        Timestamp(2_300),
    )
    .expect("mark fallback voice played on older daemon")
    {
        account.source.submit(effect);
    }
    account.until("legacy voice_played request observed", |s, _| {
        fake.seen().iter().filter(|r| r.method == "message.voice_played").count() == 2
            && s.moment(&MomentId::new("msg:dm-ana:m-vn-fallback"))
                .is_some_and(|m| matches!(&m.kind, MomentKind::Message(p) if p.voice_played))
    });
    account.settle(40);
    assert!(
        account.store.failures().is_empty(),
        "unknown_method on voice_played must degrade gracefully without error toast: {:?}",
        account.store.failures()
    );

    fake.shutdown();
}

#[test]
fn unstarted_dm_voice_note_first_message_positive_and_refusal_negative_controls() {
    let scratch = temp_voice_dir("unstarted-dm");
    let (vn_first_ogg, waveform) = sample_ogg_voice_note(&scratch, "vn-first-dm", 1_400);
    let (vn_pending_ogg, _) = sample_ogg_voice_note(&scratch, "vn-pending-dm", 1_400);
    let (vn_absent_ogg, _) = sample_ogg_voice_note(&scratch, "vn-absent-dm", 1_400);

    let own_root = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    let cy_root = "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI";
    let canonical_cy_dm =
        ramflux_protocol::message::dm_scope::derive(own_root, cy_root).expect("canonical dm scope");
    let canonical_cy_ctx = ContextId::new(&canonical_cy_dm);
    let expected_cy_dm = canonical_cy_dm.clone();

    let created_cy: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
    let created_cy_bus = Arc::clone(&created_cy);

    let bus_path = socket_path("vn-unstarted-dm");
    let fake = FakeBus::start(&bus_path, move |method, _, body| match method {
        "mcp.approval.list" => Reply::Ok(json!({ "approvals": [], "next_cursor": null })),
        "attachment.enable" => Reply::Ok(json!({ "enabled": true })),
        "attachment.transfer.list" => Reply::Ok(json!({ "transfers": [] })),
        "attachment.prepare.begin" => Reply::Ok(json!({
            "prepare_id": format!(
                "prep-{}-{}",
                body["operation_id"].as_str().unwrap_or("op"),
                body["file_name"].as_str().unwrap_or("f")
            ),
            "generation": 1,
            "state": "accepting",
            "accepted_through": 0,
            "max_chunk": 65_536
        })),
        "attachment.prepare.chunk" => Reply::Ok(json!({ "accepted": true })),
        "attachment.prepare.finish" => Reply::Ok(json!({ "ready": true, "state": "finished" })),
        "attachment.prepare.cancel" => Reply::Ok(json!({ "cancelled": true })),
        "account.status" => {
            let mut st = frames()["account.status"].clone();
            st["principal_commitment"] = json!(own_root);
            Reply::Ok(st)
        }
        "identity.directory" => {
            let mut idents = frames()["identity.directory"].clone();
            for row in idents["identities"].as_array_mut().expect("identities") {
                if row["principal_id"] == "principal-me" {
                    row["principal_commitment"] = json!(own_root);
                    row["contact_identity_commitment"] = json!(own_root);
                } else if row["principal_id"] == "principal-cy" {
                    row["principal_commitment"] = json!(cy_root);
                    row["contact_identity_commitment"] = json!(cy_root);
                    row["display_name"] = json!("Cy");
                }
            }
            Reply::Ok(idents)
        }
        "conversation.directory" => {
            let mut dir = frames()["conversation.directory"].clone();
            let arr = dir["conversations"].as_array_mut().expect("conversations");
            // Pending-contact / unstarted placeholder rows (`preview: null`).
            arr.push(json!({
                "id": "dm:pending-contact-peer",
                "kind": "direct",
                "title": null,
                "participants": ["principal-pending", "principal-me"],
                "self_principal_id": "principal-me",
                "archived": false,
                "hidden": false,
                "unread_count": 0,
                "is_unread": false,
                "muted": false,
                "disappearing": null,
                "preview": null,
                "direct_route": null
            }));
            arr.push(json!({
                "id": "dm:absent-conv-peer",
                "kind": "direct",
                "title": null,
                "participants": ["principal-absent", "principal-me"],
                "self_principal_id": "principal-me",
                "archived": false,
                "hidden": false,
                "unread_count": 0,
                "is_unread": false,
                "muted": false,
                "disappearing": null,
                "preview": null,
                "direct_route": null
            }));
            if created_cy_bus.load(Ordering::SeqCst) {
                arr.push(json!({
                    "id": expected_cy_dm,
                    "kind": "direct",
                    "title": "Cy",
                    "participants": ["principal-cy", "principal-me"],
                    "self_principal_id": "principal-me",
                    "archived": false,
                    "hidden": false,
                    "unread_count": 0,
                    "is_unread": false,
                    "muted": false,
                    "disappearing": null,
                    "preview": {
                        "kind": "voice_note",
                        "duration_ms": 1400
                    },
                    "direct_route": {
                        "recipient_principal_commitment": cy_root,
                        "recipient_device_ids": ["device-cy-1"],
                        "target_delivery_id": "target-cy-1",
                        "federation": null
                    }
                }));
            }
            Reply::Ok(dir)
        }
        "conversation.send" => {
            let cid = body["conversation_id"].as_str().unwrap_or_default();
            // Enforce Core `4445079` `#[serde(deny_unknown_fields)]` on `conversation.send`!
            if let Some(obj) = body.as_object() {
                for key in obj.keys() {
                    assert!(
                        matches!(
                            key.as_str(),
                            "conversation_id" | "text" | "attachments" | "media" | "prepares"
                        ),
                        "unexpected field `{key}` in conversation.send body: {body}"
                    );
                }
            }
            if cid == expected_cy_dm {
                created_cy_bus.store(true, Ordering::SeqCst);
                Reply::Ok(json!({
                    "message_id": "wire-cy-vn-1",
                    "client_message_id": "cmi-cy-vn-1",
                    "conversation_id": cid,
                    "delivery_state": "submitted",
                    "deliveries": []
                }))
            } else if cid == "dm:pending-contact-peer" {
                Reply::Error("ValidationFailed", "contact_request_pending".to_owned())
            } else if cid == "dm:absent-conv-peer" {
                Reply::Error("InvalidArgument", "conversation absent".to_owned())
            } else {
                Reply::Error("InvalidArgument", format!("unexpected conversation_id {cid}"))
            }
        }
        "message.read" if body["conversation_id"].as_str() == Some(expected_cy_dm.as_str()) => {
            let mut page = frames()["message.read"].clone();
            page["conversation_id"] = json!(expected_cy_dm);
            if created_cy_bus.load(Ordering::SeqCst) {
                let mut row = page["messages"][0].clone();
                row["id"] = json!("wire-cy-vn-1");
                row["conversation_id"] = json!(expected_cy_dm);
                row["is_own"] = json!(true);
                row["state"] = json!("content");
                row["kind"] = json!("message");
                row["text"] = json!("");
                row["hlc_ms"] = json!(1_790_001_000_000_u64);
                row["voice_played"] = json!(true);
                row["voice_note"] = json!({
                    "object_id": "obj-cy-vn-1",
                    "mime_type": "audio/ogg",
                    "size": 1024,
                    "duration_ms": 1400,
                    "duration_text": "0:01",
                    "waveform": [25, 65, 90, 40]
                });
                page["messages"] = json!([row]);
            } else {
                page["messages"] = json!([]);
            }
            Reply::Ok(page)
        }
        "message.read" => {
            let mut page = frames()["message.read"].clone();
            page["conversation_id"] = body["conversation_id"].clone();
            page["messages"] = json!([]);
            Reply::Ok(page)
        }
        _ => fixture(method),
    });
    fake.enable_stream();

    let hub = hub(&bus_path);
    let mut account = Fed::new(hub.account_source(AccountId::new("acct-main")));
    account.until("identities & pending contexts ready", |s, _| {
        s.participant(&ParticipantId::new("principal-cy")).is_some()
            && s.context(&ContextId::new("dm:pending-contact-peer")).is_some()
            && s.context(&ContextId::new("dm:absent-conv-peer")).is_some()
            && s.devices().next().is_some()
    });

    // =========================================================================
    // 1. POSITIVE CONTROL: First-ever message in unstarted `dm:principal-cy`
    // (NOT in `store.contexts()` or `conversation.directory` yet!) is a Voice Note.
    // =========================================================================
    let unstarted_alias = ContextId::new("dm:principal-cy");
    assert!(
        account.store.context(&unstarted_alias).is_none()
            && account.store.context(&canonical_cy_ctx).is_none(),
        "dm with principal-cy has not been started yet"
    );

    let planned_effects = handle_intent(
        &account.store,
        Intent::human(IntentKind::SendVoiceNote {
            context_id: unstarted_alias,
            path: vn_first_ogg.to_string_lossy().into_owned(),
            mime_type: "audio/ogg".to_owned(),
            duration_ms: 1_400,
            waveform: waveform.clone(),
            caption: String::new(),
            reply_to: None,
            mentions: Vec::new(),
        }),
        Timestamp(3_000),
    )
    .expect("policy accepts SendVoiceNote on unstarted dm:principal-cy");
    assert_eq!(
        planned_effects[0].body().and_then(|b| b["participant_id"].as_str()),
        Some("principal-cy"),
        "policy attaches participant_id for unstarted 1:1 DM"
    );
    for effect in planned_effects {
        account.source.submit(effect);
    }

    account.until("unstarted DM created and voice bubble settled to Sent", |s, _| {
        s.context(&canonical_cy_ctx).is_some()
            && s.context_moments(&canonical_cy_ctx).any(|m| {
                matches!(
                    &m.kind,
                    MomentKind::Message(p)
                        if p.voice_note.is_some()
                            && matches!(
                                p.receipt,
                                ramflux_desktop_core::Receipt::Sent
                                    | ramflux_desktop_core::Receipt::Delivered
                            )
                )
            })
    });
    account.settle(60);

    let cy_voice_moments: Vec<&ramflux_desktop_core::Moment> = account
        .store
        .context_moments(&canonical_cy_ctx)
        .filter(|m| matches!(&m.kind, MomentKind::Message(p) if p.voice_note.is_some()))
        .collect();
    assert_eq!(
        cy_voice_moments.len(),
        1,
        "strictly 1 converged Sent voice bubble in newly started canonical 1:1 DM"
    );
    assert!(
        account.store.failures().is_empty(),
        "positive unstarted DM voice note send produced zero failures: {:?}",
        account.store.failures()
    );

    // =========================================================================
    // 2. NEGATIVE CONTROL A:
    // Sending a voice note on a pending-contact DM (`preview = None`) where
    // `conversation.send` refuses with `contact_request_pending` MUST transition
    // the optimistic bubble from `Receipt::Sending` -> `Receipt::Failed` AND
    // surface the mapped failure in `store.failures()`!
    // =========================================================================
    let pending_ctx = ContextId::new("dm:pending-contact-peer");
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::SendVoiceNote {
            context_id: pending_ctx.clone(),
            path: vn_pending_ogg.to_string_lossy().into_owned(),
            mime_type: "audio/ogg".to_owned(),
            duration_ms: 1_400,
            waveform: waveform.clone(),
            caption: String::new(),
            reply_to: None,
            mentions: Vec::new(),
        }),
        Timestamp(3_100),
    )
    .expect("plan voice note on pending-contact DM")
    {
        account.source.submit(effect);
    }

    account.until(
        "pending-contact voice bubble transitions to Failed + surfaces failure",
        |s, _| {
            s.context_moments(&pending_ctx).any(|m| {
                matches!(
                    &m.kind,
                    MomentKind::Message(p)
                        if p.voice_note.is_some()
                            && matches!(p.receipt, ramflux_desktop_core::Receipt::Failed { .. })
                )
            }) && !s.failures().is_empty()
        },
    );
    assert!(
        !account.store.context_moments(&pending_ctx).any(|m| {
            matches!(
                &m.kind,
                MomentKind::Message(p)
                    if p.voice_note.is_some()
                        && matches!(p.receipt, ramflux_desktop_core::Receipt::Sending)
            )
        }),
        "NEGATIVE CONTROL A: zero voice bubbles stuck in Receipt::Sending on contact_request_pending"
    );
    assert!(
        account
            .store
            .failures()
            .iter()
            .any(|f| f.context_id.as_deref() == Some("dm:pending-contact-peer")
                && f.message == ramflux_desktop_sdk::translate::reason::key::OPEN_REACH_CLOSED),
        "mapped reach_closed/contact_request_pending failure surfaced: {:?}",
        account.store.failures()
    );

    // =========================================================================
    // 3. NEGATIVE CONTROL B (`conversation absent` refusal):
    // Optimistic voice bubble MUST transition to `Receipt::Failed` and surface
    // `backend.failure.no_route`!
    // =========================================================================
    let prev_fails = account.store.failures().len();
    let absent_ctx = ContextId::new("dm:absent-conv-peer");
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::SendVoiceNote {
            context_id: absent_ctx.clone(),
            path: vn_absent_ogg.to_string_lossy().into_owned(),
            mime_type: "audio/ogg".to_owned(),
            duration_ms: 1_400,
            waveform,
            caption: String::new(),
            reply_to: None,
            mentions: Vec::new(),
        }),
        Timestamp(3_200),
    )
    .expect("plan voice note on absent conversation DM")
    {
        account.source.submit(effect);
    }

    account.until("absent-conversation voice bubble transitions to Failed", |s, _| {
        s.context_moments(&absent_ctx).any(|m| {
            matches!(
                &m.kind,
                MomentKind::Message(p)
                    if p.voice_note.is_some()
                        && matches!(p.receipt, ramflux_desktop_core::Receipt::Failed { .. })
            )
        }) && s.failures().len() > prev_fails
    });
    assert!(
        account
            .store
            .failures()
            .iter()
            .skip(prev_fails)
            .any(|f| f.context_id.as_deref() == Some("dm:absent-conv-peer")
                && f.message == ramflux_desktop_sdk::translate::reason::key::NO_ROUTE),
        "mapped conversation_absent failure surfaced: {:?}",
        account.store.failures()
    );

    let _ = std::fs::remove_dir_all(&scratch);
    fake.shutdown();
}

#[test]
fn initial_hydration_live_networking_without_stream_delta_settles_prepare_authority_and_pending_refusals()
 {
    let scratch = temp_voice_dir("initial-hydration-authority");
    let (vn_unaccepted_ogg, waveform) =
        sample_ogg_voice_note(&scratch, "vn-unaccepted-auth", 1_300);
    let (vn_accepted_auth_ogg, _) = sample_ogg_voice_note(&scratch, "vn-accepted-auth", 1_300);
    let (vn_prepare_pending_ogg, _) = sample_ogg_voice_note(&scratch, "vn-prepare-pending", 1_300);
    let (vn_list_only_ogg, _) = sample_ogg_voice_note(&scratch, "vn-list-only-auth", 1_300);

    let enable_refuse = Arc::new(AtomicBool::new(false));
    let enable_refuse_bus = Arc::clone(&enable_refuse);

    // Scenario 1: `account.list` AND `account.status` report `"networking": "live"`,
    // and ZERO `account.networking.changed` stream delta is ever published!
    let bus_path = socket_path("vn-hydration-auth");
    let fake = FakeBus::start(&bus_path, move |method, _, body| match method {
        "mcp.approval.list" => Reply::Ok(json!({ "approvals": [], "next_cursor": null })),
        "account.list" => {
            let mut list = frames()["account.list"].clone();
            if let Some(details) = list["account_details"].as_array_mut() {
                for row in details {
                    if row["id"] == "acct-main" {
                        row["networking"] = json!("live");
                    }
                }
            }
            Reply::Ok(list)
        }
        "account.status" => {
            let mut st = frames()["account.status"].clone();
            st["state"] = json!("unlocked");
            st["networking"] = json!("live");
            Reply::Ok(st)
        }
        "contact.list" => {
            let mut cl = frames()["contact.list"].clone();
            if let Some(arr) = cl["contacts"].as_array_mut() {
                arr.push(json!({
                    "link_id": "link-unaccepted-mv2",
                    "requester_id": "principal-me",
                    "target_id": "principal-mv2",
                    "principal_id": "principal-mv2",
                    "display_name": "MV2 Peer",
                    "state": "pending",
                    "request_state": "pending",
                    "reachable": false
                }));
            }
            Reply::Ok(cl)
        }
        "conversation.directory" => {
            let mut dir = frames()["conversation.directory"].clone();
            let arr = dir["conversations"].as_array_mut().expect("conversations");
            arr.push(json!({
                "id": "dm:principal-mv2",
                "kind": "direct",
                "title": "MV2 Peer",
                "participants": ["principal-mv2", "principal-me"],
                "self_principal_id": "principal-me",
                "archived": false,
                "hidden": false,
                "unread_count": 0,
                "is_unread": false,
                "muted": false,
                "disappearing": null,
                "preview": null,
                "direct_route": null
            }));
            arr.push(json!({
                "id": "dm:prepare-pending-peer",
                "kind": "direct",
                "title": "Pending Prepare",
                "participants": ["principal-prep-pend", "principal-me"],
                "self_principal_id": "principal-me",
                "archived": false,
                "hidden": false,
                "unread_count": 0,
                "is_unread": false,
                "muted": false,
                "disappearing": null,
                "preview": null,
                "direct_route": null
            }));
            Reply::Ok(dir)
        }
        "attachment.transfer.list" => Reply::Ok(json!({ "transfers": [] })),
        "attachment.enable" => {
            if enable_refuse_bus.load(Ordering::SeqCst) {
                Reply::Error(
                    "ValidationFailed",
                    "authority_unavailable: attachment home authority missing".to_owned(),
                )
            } else {
                Reply::Ok(json!({ "enabled": true }))
            }
        }
        "attachment.prepare.begin" => {
            let peer = body["peer"].as_str().unwrap_or_default();
            if peer == "dm:prepare-pending-peer" {
                Reply::Error("ValidationFailed", "contact_request_pending".to_owned())
            } else {
                Reply::Error(
                    "ValidationFailed",
                    "authority_unavailable: peer has no home authority".to_owned(),
                )
            }
        }
        _ => fixture(method),
    });
    fake.enable_stream();

    let hub = hub(&bus_path);
    let _daemon = Fed::new(hub.daemon_source());
    let mut account = Fed::new(hub.account_source(AccountId::new("acct-main")));
    let unaccepted_ctx = ContextId::new("dm:principal-mv2");
    let accepted_ctx = ContextId::new("dm-ana");
    let prepare_pending_ctx = ContextId::new("dm:prepare-pending-peer");

    account.until("initial hydration complete without networking stream delta", |s, _| {
        s.context(&unaccepted_ctx).is_some()
            && s.context(&accepted_ctx).is_some()
            && s.context(&prepare_pending_ctx).is_some()
            && s.participant(&ParticipantId::new("principal-mv2")).is_some()
            && fake.streaming("acct-main")
    });

    // Sub-case A: Unaccepted / pending contact (`dm:principal-mv2`) hitting
    // `authority_unavailable` at `attachment.prepare.begin` fails fast on the
    // first refusal -> `Receipt::Failed` + `key::MEDIA_NO_HOME`.
    let started_a = std::time::Instant::now();
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::SendVoiceNote {
            context_id: unaccepted_ctx.clone(),
            path: vn_unaccepted_ogg.to_string_lossy().into_owned(),
            mime_type: "audio/ogg".to_owned(),
            duration_ms: 1_300,
            waveform: waveform.clone(),
            caption: String::new(),
            reply_to: None,
            mentions: Vec::new(),
        }),
        Timestamp(4_000),
    )
    .expect("plan voice note to unaccepted peer")
    {
        account.source.submit(effect);
    }

    account.until("unaccepted peer authority_unavailable settled to Failed", |s, _| {
        s.context_moments(&unaccepted_ctx).any(|m| {
            matches!(
                &m.kind,
                MomentKind::Message(p)
                    if p.voice_note.is_some()
                        && matches!(p.receipt, ramflux_desktop_core::Receipt::Failed { .. })
            )
        }) && s.failures().iter().any(|f| {
            f.context_id.as_deref() == Some("dm:principal-mv2")
                && f.message == ramflux_desktop_sdk::translate::reason::key::MEDIA_NO_HOME
        })
    });
    assert!(
        started_a.elapsed() < std::time::Duration::from_secs(3),
        "unaccepted peer refusal settled promptly ({:?})",
        started_a.elapsed()
    );
    assert_eq!(
        fake.seen()
            .iter()
            .filter(
                |r| r.method == "attachment.prepare.begin" && r.body["peer"] == "dm:principal-mv2"
            )
            .count(),
        1,
        "unaccepted contact fails fast on first authority_unavailable without pointless retry"
    );

    // Sub-case B: Accepted contact (`dm-ana`) hitting `authority_unavailable` at
    // `attachment.enable` / `attachment.prepare.begin` with ZERO `account.networking`
    // stream delta retries once (because initial hydration seeded `node_live = true`!)
    // and deterministically settles to `Receipt::Failed` + `key::MEDIA_NO_HOME`!
    enable_refuse.store(true, Ordering::SeqCst);
    let prev_fails = account.store.failures().len();
    let started_b = std::time::Instant::now();
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::SendVoiceNote {
            context_id: accepted_ctx.clone(),
            path: vn_accepted_auth_ogg.to_string_lossy().into_owned(),
            mime_type: "audio/ogg".to_owned(),
            duration_ms: 1_300,
            waveform: waveform.clone(),
            caption: String::new(),
            reply_to: None,
            mentions: Vec::new(),
        }),
        Timestamp(4_100),
    )
    .expect("plan voice note to accepted peer with authority_unavailable at enable")
    {
        account.source.submit(effect);
    }

    account.until(
        "accepted peer authority_unavailable retried once and settled to Failed",
        |s, _| {
            s.context_moments(&accepted_ctx).any(|m| {
                matches!(
                    &m.kind,
                    MomentKind::Message(p)
                        if p.voice_note.is_some()
                            && matches!(p.receipt, ramflux_desktop_core::Receipt::Failed { .. })
                )
            }) && s.failures().len() > prev_fails
        },
    );
    assert!(
        started_b.elapsed() < std::time::Duration::from_secs(3),
        "accepted peer 1-retry refusal settled within a couple seconds ({:?})",
        started_b.elapsed()
    );
    assert!(
        account
            .store
            .failures()
            .iter()
            .skip(prev_fails)
            .any(|f| f.context_id.as_deref() == Some("dm-ana")
                && f.message == ramflux_desktop_sdk::translate::reason::key::MEDIA_NO_HOME),
        "MEDIA_NO_HOME surfaced after 1-shot retry: {:?}",
        account.store.failures()
    );
    assert!(
        !account.store.context_moments(&accepted_ctx).any(|m| {
            matches!(
                &m.kind,
                MomentKind::Message(p)
                    if p.voice_note.is_some()
                        && matches!(p.receipt, ramflux_desktop_core::Receipt::Sending)
            )
        }),
        "zero voice bubbles stuck in Receipt::Sending on dm-ana"
    );

    // Sub-case C: `contact_request_pending` at `attachment.prepare.begin`!
    enable_refuse.store(false, Ordering::SeqCst);
    let prev_fails_c = account.store.failures().len();
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::SendVoiceNote {
            context_id: prepare_pending_ctx.clone(),
            path: vn_prepare_pending_ogg.to_string_lossy().into_owned(),
            mime_type: "audio/ogg".to_owned(),
            duration_ms: 1_300,
            waveform: waveform.clone(),
            caption: String::new(),
            reply_to: None,
            mentions: Vec::new(),
        }),
        Timestamp(4_200),
    )
    .expect("plan voice note hitting contact_request_pending at prepare.begin")
    {
        account.source.submit(effect);
    }

    account.until("prepare.begin contact_request_pending settled to Failed", |s, _| {
        s.context_moments(&prepare_pending_ctx).any(|m| {
            matches!(
                &m.kind,
                MomentKind::Message(p)
                    if p.voice_note.is_some()
                        && matches!(p.receipt, ramflux_desktop_core::Receipt::Failed { .. })
            )
        }) && s.failures().len() > prev_fails_c
    });
    assert!(
        account
            .store
            .failures()
            .iter()
            .skip(prev_fails_c)
            .any(|f| f.context_id.as_deref() == Some("dm:prepare-pending-peer")
                && f.message == ramflux_desktop_sdk::translate::reason::key::OPEN_REACH_CLOSED),
        "OPEN_REACH_CLOSED surfaced on prepare.begin contact_request_pending: {:?}",
        account.store.failures()
    );
    fake.shutdown();

    // Scenario 2: ONLY `account.list` (`account_details[*].networking == "live"`)
    // reports `"live"` while `account.status` omits `"networking"` (and no
    // `Scope::Daemon` is attached), proving `Scope::Account` seeds `node_live`
    // from `account.list` too without hanging!
    let bus_path_list = socket_path("vn-hydration-list-only");
    let fake_list = FakeBus::start(&bus_path_list, move |method, _, _| match method {
        "mcp.approval.list" => Reply::Ok(json!({ "approvals": [], "next_cursor": null })),
        "account.list" => {
            let mut list = frames()["account.list"].clone();
            if let Some(details) = list["account_details"].as_array_mut() {
                for row in details {
                    if row["id"] == "acct-main" {
                        row["networking"] = json!("live");
                    }
                }
            }
            Reply::Ok(list)
        }
        "attachment.transfer.list" => Reply::Ok(json!({ "transfers": [] })),
        "attachment.enable" => Reply::Ok(json!({ "enabled": true })),
        "attachment.prepare.begin" => Reply::Error(
            "ValidationFailed",
            "authority_unavailable: peer has no home authority".to_owned(),
        ),
        _ => fixture(method),
    });
    fake_list.enable_stream();

    let hub_list = common::hub(&bus_path_list);
    let mut acct_list = Fed::new(hub_list.account_source(AccountId::new("acct-main")));
    let dm_ana = ContextId::new("dm-ana");
    acct_list.until("dm-ana hydrated from account.list-only live networking", |s, _| {
        s.context(&dm_ana).is_some()
            && fake_list.streaming("acct-main")
            && fake_list.seen().iter().any(|r| r.method == "account.list")
    });

    for effect in handle_intent(
        &acct_list.store,
        Intent::human(IntentKind::SendVoiceNote {
            context_id: dm_ana.clone(),
            path: vn_list_only_ogg.to_string_lossy().into_owned(),
            mime_type: "audio/ogg".to_owned(),
            duration_ms: 1_300,
            waveform: waveform.clone(),
            caption: String::new(),
            reply_to: None,
            mentions: Vec::new(),
        }),
        Timestamp(4_300),
    )
    .expect("plan voice note on account.list-only live networking")
    {
        acct_list.source.submit(effect);
    }

    acct_list.until(
        "account.list-only authority_unavailable retried and settled to Failed",
        |s, _| {
            s.context_moments(&dm_ana).any(|m| {
                matches!(
                    &m.kind,
                    MomentKind::Message(p)
                        if p.voice_note.is_some()
                            && matches!(p.receipt, ramflux_desktop_core::Receipt::Failed { .. })
                )
            }) && !s.failures().is_empty()
        },
    );
    assert_eq!(
        fake_list.seen().iter().filter(|r| r.method == "attachment.prepare.begin").count(),
        2,
        "account.list seeded node_live=true -> 1 automatic retry -> deterministic Failed"
    );
    fake_list.shutdown();

    // Scenario 3: Accepted contact on an empty DM with `direct_route: null` and
    // provisional `root_source: "lookup"` (matching secondary-device unrouted DMs)
    // where `account.list` / `account.status` only report top-level `"networking": "live"`
    // (omitting `networking_snapshot` / `session`) and `attachment.prepare.begin`
    // refuses with `authority_unavailable` -> fails closed IMMEDIATELY on the
    // first refusal without hanging in `Receipt::Sending`!
    let (vn_unrouted_ogg, _) = sample_ogg_voice_note(&scratch, "vn-unrouted-accepted", 1_450);
    let unrouted_ctx_str = "dm:dCPtHVGay--uRowi-rObDfG5Gej4muDErAKMdW215P4";
    let unrouted_peer = "principal-8vcCLb-VPX46DAD0eHRO_yyRvqISHPH_EN2gjj3cKBE";
    let bus_path_unrouted = socket_path("vn-accepted-unrouted-dm");
    let fake_unrouted = FakeBus::start(&bus_path_unrouted, move |method, _, _| match method {
        "mcp.approval.list" => Reply::Ok(json!({ "approvals": [], "next_cursor": null })),
        "account.list" => {
            let mut list = frames()["account.list"].clone();
            if let Some(details) = list["account_details"].as_array_mut() {
                for row in details {
                    if row["id"] == "acct-main" {
                        row["networking"] = json!("live");
                    }
                }
            }
            Reply::Ok(list)
        }
        "account.status" => {
            let mut st = frames()["account.status"].clone();
            if let Some(obj) = st.as_object_mut() {
                obj.remove("networking_snapshot");
                obj.remove("session");
            }
            st["state"] = json!("unlocked");
            st["networking"] = json!("live");
            Reply::Ok(st)
        }
        "conversation.directory" => {
            let mut dir = frames()["conversation.directory"].clone();
            dir["conversations"].as_array_mut().expect("conversations").push(json!({
                "id": unrouted_ctx_str,
                "kind": "direct",
                "title": "QA-Peer-MV2",
                "participants": [unrouted_peer, "principal-me"],
                "self_principal_id": "principal-me",
                "archived": false,
                "hidden": false,
                "unread_count": 0,
                "is_unread": false,
                "muted": false,
                "disappearing": null,
                "preview": null,
                "direct_route": null
            }));
            Reply::Ok(dir)
        }
        "contact.list" => {
            let mut cl = frames()["contact.list"].clone();
            cl["contacts"].as_array_mut().expect("contacts").push(json!({
                "link_id": "lnk-mv2",
                "requester_id": "principal-me",
                "target_id": unrouted_peer,
                "principal_id": unrouted_peer,
                "state": "accepted",
                "display_name": "QA-Peer-MV2",
                "reachable": true,
                "kind_asserted": "human",
                "kind_verified": true,
                "root_source": "lookup"
            }));
            Reply::Ok(cl)
        }
        "message.read" => Reply::Ok(json!({
            "messages": [],
            "has_more": false,
            "snapshot_sequence": 1
        })),
        "attachment.transfer.list" => Reply::Ok(json!({ "transfers": [] })),
        "attachment.enable" => Reply::Ok(json!({ "enabled": true })),
        "attachment.prepare.begin" => Reply::Error(
            "ValidationFailed",
            "authority_unavailable: missing verified record".to_owned(),
        ),
        _ => fixture(method),
    });
    fake_unrouted.enable_stream();

    let hub_unrouted = common::hub(&bus_path_unrouted);
    let mut acct_unrouted = Fed::new(hub_unrouted.account_source(AccountId::new("acct-main")));
    let unrouted_ctx = ContextId::new(unrouted_ctx_str);
    acct_unrouted.until("accepted unrouted DM hydrated", |s, _| {
        s.context(&unrouted_ctx).is_some()
            && s.participant(&ramflux_desktop_core::ParticipantId::new(unrouted_peer)).is_some()
            && fake_unrouted.streaming("acct-main")
    });

    for effect in handle_intent(
        &acct_unrouted.store,
        Intent::human(IntentKind::SendVoiceNote {
            context_id: unrouted_ctx.clone(),
            path: vn_unrouted_ogg.to_string_lossy().into_owned(),
            mime_type: "audio/ogg".to_owned(),
            duration_ms: 1_450,
            waveform,
            caption: String::new(),
            reply_to: None,
            mentions: Vec::new(),
        }),
        Timestamp(4_400),
    )
    .expect("plan voice note on accepted unrouted DM")
    {
        acct_unrouted.source.submit(effect);
    }

    acct_unrouted.until("accepted unrouted DM settled immediately to Failed", |s, _| {
        s.context_moments(&unrouted_ctx).any(|m| {
            matches!(
                &m.kind,
                MomentKind::Message(p)
                    if p.voice_note.is_some()
                        && matches!(p.receipt, ramflux_desktop_core::Receipt::Failed { .. })
            )
        }) && !s.failures().is_empty()
    });
    assert_eq!(
        fake_unrouted.seen().iter().filter(|r| r.method == "attachment.prepare.begin").count(),
        1,
        "accepted unrouted/lookup DM must fail closed on first authority_unavailable without hanging"
    );
    assert!(
        !acct_unrouted.store.context_moments(&unrouted_ctx).any(|m| {
            matches!(
                &m.kind,
                MomentKind::Message(p)
                    if p.voice_note.is_some()
                        && matches!(p.receipt, ramflux_desktop_core::Receipt::Sending)
            )
        }),
        "zero stuck Receipt::Sending bubbles on accepted unrouted DM"
    );

    let _ = std::fs::remove_dir_all(&scratch);
    fake_unrouted.shutdown();
}

#[test]
fn voice_transcribe_hydration_dm_notepad_mls_stream_progress_toggle_and_negative_controls() {
    use ramflux_desktop_core::{VoiceTranscriptPhase, VoiceTranscriptView};
    use std::sync::atomic::AtomicUsize;

    const NOTEPAD_CID: &str = "notepad:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    let dm_mode = Arc::new(AtomicUsize::new(0));
    let dm_mode_bus = Arc::clone(&dm_mode);
    let metadata_hydrated = Arc::new(AtomicBool::new(false));
    let metadata_hydrated_bus = Arc::clone(&metadata_hydrated);
    let hold_dm_rpc = Arc::new(AtomicBool::new(true));
    let hold_dm_rpc_bus = Arc::clone(&hold_dm_rpc);

    let bus_path = socket_path("vn-transcribe-e2e");
    let fake = FakeBus::start(&bus_path, move |method, _, body| match method {
        "mcp.approval.list" => Reply::Ok(json!({ "approvals": [], "next_cursor": null })),
        "conversation.directory" => {
            let mut dir = frames()["conversation.directory"].clone();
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
            let mut page = frames()["message.read"].clone();
            let base = page["messages"][1].clone();

            let mut hydrated = base.clone();
            hydrated["id"] = json!("m-vn-hydrated");
            hydrated["text"] = json!("");
            hydrated["hlc_ms"] = json!(1_790_000_500_000_u64);
            hydrated["voice_played"] = json!(true);
            hydrated["voice_note"] = json!({
                "object_id": "obj-vn-hydrated",
                "mime_type": "audio/ogg",
                "size": 2048,
                "duration_ms": 3400,
                "waveform": [20, 60, 80, 35]
            });
            hydrated["voice_transcript"] = json!({
                "status": "ready",
                "text": "Hydrated offline DM transcript.",
                "language": "en",
                "model_pack": "en-ru-uk",
                "transcribed_at_ms": 1_798_700_000_100_i64
            });

            let mut live = base.clone();
            live["id"] = json!("m-vn-live");
            live["text"] = json!("");
            live["hlc_ms"] = json!(1_790_000_600_000_u64);
            live["voice_played"] = json!(false);
            live["voice_note"] = json!({
                "object_id": "obj-vn-live",
                "mime_type": "audio/mp4",
                "size": 4096,
                "duration_ms": 4200,
                "waveform": [10, 40, 90, 25]
            });

            let mut meta_only = base;
            meta_only["id"] = json!("m-vn-meta");
            meta_only["text"] = json!("");
            meta_only["hlc_ms"] = json!(1_790_000_700_000_u64);
            meta_only["voice_played"] = json!(false);
            meta_only["voice_note"] = json!({
                "object_id": "obj-vn-meta",
                "mime_type": "audio/ogg",
                "size": 2048,
                "duration_ms": 2100,
                "waveform": [15, 55, 70, 30]
            });
            if metadata_hydrated_bus.load(Ordering::SeqCst) {
                meta_only["voice_transcript"] = json!({
                    "status": "ready",
                    "text": "Hydrated after metadata-only stream frame.",
                    "language": "en",
                    "model_pack": "en-ru-uk",
                    "transcribed_at_ms": 1_798_700_000_999_i64
                });
            }

            page["messages"] = json!([meta_only, live, hydrated]);
            page["snapshot_sequence"] = json!(8);
            Reply::Ok(page)
        }
        "message.read" if body["conversation_id"] == NOTEPAD_CID => {
            let mut page = frames()["message.read"].clone();
            let mut note = page["messages"][0].clone();
            note["id"] = json!("m-note-vn-1");
            note["conversation_id"] = json!(NOTEPAD_CID);
            note["is_own"] = json!(true);
            note["text"] = json!("");
            note["hlc_ms"] = json!(1_790_000_800_000_u64);
            note["voice_note"] = json!({
                "object_id": "obj-note-vn-1",
                "mime_type": "audio/ogg",
                "size": 2048,
                "duration_ms": 1900,
                "waveform": [25, 65, 85, 40]
            });
            page["conversation_id"] = json!(NOTEPAD_CID);
            page["messages"] = json!([note]);
            page["snapshot_sequence"] = json!(9);
            Reply::Ok(page)
        }
        "group.list" => Reply::Ok(json!({
            "groups": [{
                "group_id": "g-asr",
                "name": "ASR Room",
                "tier": 1000,
                "members": 3,
                "leaves": 0,
                "agents": 0,
                "approval": false,
                "my_role": "member",
                "host_node": "vd2-rf.sylvode.org:8443",
                "push": "all",
                "catch_up": null,
                "privacy_delay": { "send_after": null },
                "quota": null,
                "last_log_seq": 11,
                "warnings": [],
                "last_activity_at": 1_790_000_900_000_u64,
                "unread": 0,
                "unread_mentions": 0,
                "read_log_seq": 11,
                "last_post": null
            }],
            "next_cursor": null
        })),
        "group.history" => Reply::Ok(json!({
            "group_id": "g-asr",
            "posts": [
                {
                    "log_seq": 10,
                    "post_id": "post-mls-hydrated",
                    "author": { "anchor": "a-bo", "display": "Bo", "ai_flag": false, "is_me": false },
                    "kind": "attachment",
                    "body": "",
                    "mentions": [],
                    "state": "sent",
                    "appended_at": 1_790_000_850_000_u64,
                    "voice_transcript": {
                        "status": "ready",
                        "text": "Hydrated MLS voice post.",
                        "language": "zh",
                        "model_pack": "zh",
                        "transcribed_at_ms": 1_798_700_000_200_i64
                    },
                    "attachments": [{
                        "attachment_id": "att-mls-h",
                        "name": "voice-h.ogg",
                        "mime": "audio/ogg",
                        "size": 2048,
                        "duration_ms": 2600,
                        "voice_note": true,
                        "voice_played": true,
                        "waveform": [30, 70, 50]
                    }]
                },
                {
                    "log_seq": 11,
                    "post_id": "post-mls-live",
                    "author": { "anchor": "a-bo", "display": "Bo", "ai_flag": false, "is_me": false },
                    "kind": "attachment",
                    "body": "",
                    "mentions": [],
                    "state": "sent",
                    "appended_at": 1_790_000_900_000_u64,
                    "attachments": [{
                        "attachment_id": "att-mls-l",
                        "name": "voice-l.m4a",
                        "mime": "audio/mp4",
                        "size": 3072,
                        "duration_ms": 3800,
                        "voice_note": true,
                        "voice_played": false,
                        "waveform": [40, 85, 60]
                    }]
                }
            ],
            "floor_log_seq": 1,
            "last_log_seq": 11,
            "more": false
        })),
        "conversation.transcribe_voice" => {
            let cid = body["conversation_id"].as_str().unwrap_or_default();
            let mid = body["message_id"].as_str().unwrap_or_default();
            if cid == "dm-ana" && mid == "m-vn-live" {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while hold_dm_rpc_bus.load(Ordering::SeqCst) && std::time::Instant::now() < deadline
                {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                match dm_mode_bus.load(Ordering::SeqCst) {
                    // 0 -> ready
                    0 => Reply::Ok(json!({
                        "conversation_id": "dm-ana",
                        "group_id": null,
                        "message_id": "m-vn-live",
                        "status": "ready",
                        "text": "Offline E2EE speech transcription works.",
                        "language": "en",
                        "model_pack": "en-ru-uk",
                        "duration_ms": 4200,
                        "transcribed_at_ms": 1_798_700_000_500_i64,
                        "cached": false
                    })),
                    // 1 -> no_speech negative control
                    1 => Reply::Ok(json!({
                        "conversation_id": "dm-ana",
                        "group_id": null,
                        "message_id": "m-vn-live",
                        "status": "no_speech",
                        "text": "",
                        "language": null,
                        "model_pack": null
                    })),
                    // 2 -> typed RPC refusal negative control
                    _ => Reply::Error(
                        "voice_audio_invalid",
                        "voice_audio_invalid: malformed container".to_owned(),
                    ),
                }
            } else if cid == NOTEPAD_CID && mid == "m-note-vn-1" {
                Reply::Ok(json!({
                    "conversation_id": NOTEPAD_CID,
                    "message_id": "m-note-vn-1",
                    "status": "ready",
                    "text": "Personal notepad voice memo transcript.",
                    "language": "en",
                    "model_pack": "en-ru-uk",
                    "transcribed_at_ms": 1_798_700_000_600_i64
                }))
            } else if cid == "mls:g-asr" && mid == "post-mls-live" {
                Reply::Ok(json!({
                    "conversation_id": "mls:g-asr",
                    "group_id": "g-asr",
                    "message_id": "post-mls-live",
                    "status": "ready",
                    "text": "MLS group voice post transcript.",
                    "language": "en",
                    "model_pack": "en-ru-uk",
                    "transcribed_at_ms": 1_798_700_000_700_i64
                }))
            } else {
                Reply::Error("InvalidArgument", format!("unexpected target {cid} / {mid}"))
            }
        }
        _ => fixture(method),
    });
    fake.enable_stream();

    let hub = hub(&bus_path);
    let mut account = Fed::new(hub.account_source(AccountId::new("acct-main")));
    let dm_ctx = ContextId::new("dm-ana");
    let notepad_ctx = ContextId::new(NOTEPAD_CID);
    let mls_ctx = mls::context_id("g-asr");

    account.source.focus(Some(&dm_ctx));
    account.until("dm moments and stream ready", |s, _| {
        s.moment(&MomentId::new("msg:dm-ana:m-vn-hydrated")).is_some()
            && s.moment(&MomentId::new("msg:dm-ana:m-vn-live")).is_some()
            && s.moment(&MomentId::new("msg:dm-ana:m-vn-meta")).is_some()
            && s.context(&notepad_ctx).is_some()
            && fake.streaming("acct-main")
    });

    // Load Notepad and MLS Group timelines.
    account.source.focus(Some(&notepad_ctx));
    account.until("notepad voice note loaded", |s, _| {
        s.moment(&MomentId::new(format!("msg:{NOTEPAD_CID}:m-note-vn-1"))).is_some()
    });
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::MlsGroupList { cursor: None }),
        Timestamp(1_000),
    )
    .expect("list groups")
    {
        account.source.submit(effect);
    }
    account.until("mls group listed", |s, _| s.context(&mls_ctx).is_some());
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::MlsGroupHistory {
            group_id: "g-asr".to_owned(),
            direction: mls::HistoryDirection::Newest,
        }),
        Timestamp(1_100),
    )
    .expect("load mls history")
    {
        account.source.submit(effect);
    }
    account.until("mls voice posts loaded", |s, _| {
        s.moment(&MomentId::new("mls:g-asr:10")).is_some()
            && s.moment(&MomentId::new("mls:g-asr:11")).is_some()
    });

    // 1. HYDRATION CONTROL: both DM and MLS hydrated voice transcripts are Ready with 0 RPC calls!
    assert_eq!(
        fake.seen().iter().filter(|r| r.method == "conversation.transcribe_voice").count(),
        0,
        "hydration must trigger ZERO conversation.transcribe_voice RPCs"
    );
    assert!(
        fake.seen()
            .iter()
            .find(|r| r.method == "bus.subscribe" && r.account.as_deref() == Some("acct-main"))
            .and_then(|r| r.body["topics"].as_array())
            .is_some_and(|t| t.contains(&json!("voice.transcript.updated"))),
        "bus.subscribe must subscribe to voice.transcript.updated"
    );
    let dm_hydrated =
        account.store.moment(&MomentId::new("msg:dm-ana:m-vn-hydrated")).expect("dm hydrated");
    let MomentKind::Message(dm_h_payload) = &dm_hydrated.kind else { panic!("Message") };
    assert_eq!(
        dm_h_payload.voice_transcript.as_deref().and_then(VoiceTranscriptView::ready_text),
        Some("Hydrated offline DM transcript.")
    );
    let mls_hydrated = account.store.moment(&MomentId::new("mls:g-asr:10")).expect("mls hydrated");
    let MomentKind::Message(mls_h_payload) = &mls_hydrated.kind else { panic!("Message") };
    assert_eq!(
        mls_h_payload.voice_transcript.as_deref().and_then(VoiceTranscriptView::ready_text),
        Some("Hydrated MLS voice post.")
    );

    // 2. POSITIVE CONTROL (1:1 DM): optimistic Loading -> stream `downloading_model` -> Ready + Toggle with 0 RPCs!
    let live_dm_mid = MomentId::new("msg:dm-ana:m-vn-live");
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::TranscribeVoice {
            context_id: dm_ctx.clone(),
            moment_id: live_dm_mid.clone(),
            message_id_or_post_id: None,
            ui_locale: "zh-CN".to_owned(),
            force: false,
        }),
        Timestamp(1_200),
    )
    .expect("transcribe dm voice")
    {
        account.source.submit(effect);
    }

    account.until("optimistic loading emitted and request received", |s, _| {
        fake.seen().iter().any(|r| r.method == "conversation.transcribe_voice")
            && s.moment(&live_dm_mid).is_some_and(|m| {
                matches!(
                    &m.kind,
                    MomentKind::Message(p)
                        if matches!(
                            p.voice_transcript.as_deref(),
                            Some(VoiceTranscriptView::Loading { .. })
                        )
                )
            })
    });

    // Stream progress frame `downloading_model` updates Loading phase to DownloadingModel!
    fake.publish(
        "acct-main",
        "voice.transcript.updated",
        json!({
            "conversation_id": "dm-ana",
            "message_id": "m-vn-live",
            "status": "downloading_model",
            "phase": "downloading_model",
            "progress_pct": 42
        }),
    );
    account.until("downloading_model phase reflected in Store", |s, _| {
        s.moment(&live_dm_mid).is_some_and(|m| {
            matches!(
                &m.kind,
                MomentKind::Message(p)
                    if p.voice_transcript.as_deref()
                        == Some(&VoiceTranscriptView::Loading {
                            phase: VoiceTranscriptPhase::DownloadingModel,
                            progress_pct: Some(42),
                        })
            )
        })
    });

    // Release RPC to return Ready!
    hold_dm_rpc.store(false, Ordering::SeqCst);
    account.until("dm transcript Ready", |s, _| {
        s.moment(&live_dm_mid).is_some_and(|m| {
            matches!(
                &m.kind,
                MomentKind::Message(p)
                    if p.voice_transcript.as_deref().and_then(VoiceTranscriptView::ready_text)
                        == Some("Offline E2EE speech transcription works.")
            )
        })
    });

    let dm_req = fake
        .seen()
        .into_iter()
        .find(|r| r.method == "conversation.transcribe_voice")
        .expect("dm transcribe request");
    assert_eq!(
        dm_req.body,
        json!({
            "conversation_id": "dm-ana",
            "message_id": "m-vn-live",
            "language_hint": "auto",
            "ui_locale": "zh-CN",
            "force": false
        })
    );

    // Collapse & re-expand locally -> strictly 0 extra RPC calls!
    let rpcs_before_toggle =
        fake.seen().iter().filter(|r| r.method == "conversation.transcribe_voice").count();
    assert!(!account.store.is_voice_transcript_collapsed(&dm_ctx, &live_dm_mid));
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::ToggleVoiceTranscript {
            context_id: dm_ctx.clone(),
            moment_id: live_dm_mid.clone(),
        }),
        Timestamp(1_300),
    )
    .expect("collapse dm transcript")
    {
        account.source.submit(effect);
    }
    account.until("dm transcript collapsed", |s, _| {
        s.is_voice_transcript_collapsed(&dm_ctx, &live_dm_mid)
    });
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::ToggleVoiceTranscript {
            context_id: dm_ctx.clone(),
            moment_id: live_dm_mid.clone(),
        }),
        Timestamp(1_350),
    )
    .expect("expand dm transcript")
    {
        account.source.submit(effect);
    }
    account.until("dm transcript re-expanded", |s, _| {
        !s.is_voice_transcript_collapsed(&dm_ctx, &live_dm_mid)
    });
    assert_eq!(
        fake.seen().iter().filter(|r| r.method == "conversation.transcribe_voice").count(),
        rpcs_before_toggle,
        "collapsing and expanding Ready transcript must issue ZERO RPCs"
    );

    // 3. POSITIVE CONTROL (Notepad + MLS Group): verify MLS resolves `post_id` (NOT `log_seq` 11!).
    let note_mid = MomentId::new(format!("msg:{NOTEPAD_CID}:m-note-vn-1"));
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::TranscribeVoice {
            context_id: notepad_ctx.clone(),
            moment_id: note_mid.clone(),
            message_id_or_post_id: None,
            ui_locale: "en".to_owned(),
            force: false,
        }),
        Timestamp(1_400),
    )
    .expect("transcribe notepad voice")
    {
        account.source.submit(effect);
    }
    let mls_live_mid = MomentId::new("mls:g-asr:11");
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::TranscribeVoice {
            context_id: mls_ctx.clone(),
            moment_id: mls_live_mid.clone(),
            message_id_or_post_id: None,
            ui_locale: "en".to_owned(),
            force: false,
        }),
        Timestamp(1_450),
    )
    .expect("transcribe mls voice")
    {
        account.source.submit(effect);
    }
    account.until("notepad and mls transcripts Ready", |s, _| {
        let note_ok = s.moment(&note_mid).is_some_and(|m| {
            matches!(
                &m.kind,
                MomentKind::Message(p)
                    if p.voice_transcript.as_deref().and_then(VoiceTranscriptView::ready_text)
                        == Some("Personal notepad voice memo transcript.")
            )
        });
        let mls_ok = s.moment(&mls_live_mid).is_some_and(|m| {
            matches!(
                &m.kind,
                MomentKind::Message(p)
                    if p.voice_transcript.as_deref().and_then(VoiceTranscriptView::ready_text)
                        == Some("MLS group voice post transcript.")
            )
        });
        note_ok && mls_ok
    });

    let mls_req = fake
        .seen()
        .into_iter()
        .find(|r| {
            r.method == "conversation.transcribe_voice" && r.body["conversation_id"] == "mls:g-asr"
        })
        .expect("mls transcribe request");
    assert_eq!(
        mls_req.body,
        json!({
            "conversation_id": "mls:g-asr",
            "group_id": "g-asr",
            "message_id": "post-mls-live",
            "post_id": "post-mls-live",
            "language_hint": "auto",
            "ui_locale": "en",
            "force": false
        }),
        "MLS transcribe must send resolved post_id ('post-mls-live'), never numeric log_seq"
    );

    // 4. METADATA-ONLY JOURNAL FRAME (`status: "ready"` without `"text"`): triggers targeted `message.read` hydration!
    metadata_hydrated.store(true, Ordering::SeqCst);
    fake.publish(
        "acct-main",
        "voice.transcript.updated",
        json!({
            "conversation_id": "dm-ana",
            "message_id": "m-vn-meta",
            "status": "ready",
            "language": "en",
            "model_pack": "en-ru-uk"
        }),
    );
    account.until("metadata-only ready frame hydrated full text via message.read", |s, _| {
        s.moment(&MomentId::new("msg:dm-ana:m-vn-meta")).is_some_and(|m| {
            matches!(
                &m.kind,
                MomentKind::Message(p)
                    if p.voice_transcript.as_deref().and_then(VoiceTranscriptView::ready_text)
                        == Some("Hydrated after metadata-only stream frame.")
            )
        })
    });

    // 5. NEGATIVE CONTROLS: `no_speech` (zero hallucinated text) + `voice_audio_invalid` RPC refusal (`force: true` retries).
    dm_mode.store(1, Ordering::SeqCst);
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::TranscribeVoice {
            context_id: dm_ctx.clone(),
            moment_id: live_dm_mid.clone(),
            message_id_or_post_id: None,
            ui_locale: "en".to_owned(),
            force: true,
        }),
        Timestamp(1_600),
    )
    .expect("force re-transcribe for no_speech negative control")
    {
        account.source.submit(effect);
    }
    account.until("dm transcript transitions to NoSpeech", |s, _| {
        s.moment(&live_dm_mid).is_some_and(|m| {
            matches!(
                &m.kind,
                MomentKind::Message(p)
                    if p.voice_transcript.as_deref() == Some(&VoiceTranscriptView::NoSpeech)
            )
        })
    });

    dm_mode.store(2, Ordering::SeqCst);
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::TranscribeVoice {
            context_id: dm_ctx,
            moment_id: live_dm_mid.clone(),
            message_id_or_post_id: None,
            ui_locale: "en".to_owned(),
            force: true,
        }),
        Timestamp(1_700),
    )
    .expect("force re-transcribe for voice_audio_invalid negative control")
    {
        account.source.submit(effect);
    }
    account.until("dm transcript transitions to Failed(voice_audio_invalid)", |s, _| {
        s.moment(&live_dm_mid).is_some_and(|m| {
            matches!(
                &m.kind,
                MomentKind::Message(p)
                    if p.voice_transcript.as_deref()
                        == Some(&VoiceTranscriptView::Failed {
                            error_code: Some("voice_audio_invalid".to_owned()),
                        })
            )
        })
    });

    let retry_reqs: Vec<_> = fake
        .seen()
        .into_iter()
        .filter(|r| {
            r.method == "conversation.transcribe_voice"
                && r.body["conversation_id"] == "dm-ana"
                && r.body["force"] == json!(true)
        })
        .collect();
    assert_eq!(retry_reqs.len(), 2, "both retry attempts must send force: true on wire");

    fake.shutdown();
}

#[test]
fn voice_offline_cache_restart_recovery_blake3_tamper_precache_and_offline_enable_fallthrough() {
    use std::collections::BTreeMap;
    use std::sync::atomic::AtomicUsize;

    let scratch = temp_voice_dir("offline-cache");
    let (dm_out_ogg, waveform) = sample_ogg_voice_note(&scratch, "vn-out-dm", 1_500);
    let (note_out_ogg, _) = sample_ogg_voice_note(&scratch, "vn-out-note", 1_800);
    let (mls_out_ogg, _) = sample_ogg_voice_note(&scratch, "vn-out-mls", 1_300);
    let (dm_in_ogg, _) = sample_ogg_voice_note(&scratch, "vn-in-dm", 2_100);
    let (mls_in_ogg, _) = sample_ogg_voice_note(&scratch, "vn-in-mls", 1_700);

    let dm_out_bytes = std::fs::read(&dm_out_ogg).expect("dm out bytes");
    let note_out_bytes = std::fs::read(&note_out_ogg).expect("note out bytes");
    let mls_out_bytes = std::fs::read(&mls_out_ogg).expect("mls out bytes");
    let dm_in_bytes = std::fs::read(&dm_in_ogg).expect("dm in bytes");
    let mls_in_bytes = std::fs::read(&mls_in_ogg).expect("mls in bytes");

    const NOTEPAD_CID: &str = "notepad:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
    let dm_ctx = ContextId::new("dm-ana");
    let note_ctx = ContextId::new(NOTEPAD_CID);
    let mls_ctx = mls::context_id("g-voice-cache");

    // 0 = online; 1 = 100% offline (all enable & import RPCs fail NetworkingPending);
    // 2 = offline enable (NetworkingPending) with local daemon Owned store serving `w-out-dm-1`.
    let net_mode = Arc::new(AtomicUsize::new(0));
    let net_mode_bus = Arc::clone(&net_mode);
    let import_begins = Arc::new(AtomicUsize::new(0));
    let import_begins_bus = Arc::clone(&import_begins);
    let enable_calls = Arc::new(AtomicUsize::new(0));
    let enable_calls_bus = Arc::clone(&enable_calls);

    let dm_rows: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(vec![
        {
            let mut r = frames()["message.read"]["messages"][1].clone();
            r["id"] = json!("m-in-dm-1");
            r["is_own"] = json!(false);
            r["text"] = json!("");
            r["hlc_ms"] = json!(1_790_100_100_000_u64);
            r["voice_played"] = json!(false);
            // Primary `row["voice_note"]` without `content.message.media` exercises
            // `extract_dm_voice_note` disk verification & auto-precache!
            r["voice_note"] = json!({
                "mime_type": "audio/ogg",
                "size": dm_in_bytes.len(),
                "duration_ms": 2_100,
                "waveform": waveform
            });
            r
        },
        {
            let mut oversize = frames()["message.read"]["messages"][1].clone();
            oversize["id"] = json!("m-in-oversize");
            oversize["is_own"] = json!(false);
            oversize["text"] = json!("");
            oversize["hlc_ms"] = json!(1_790_100_110_000_u64);
            oversize["voice_played"] = json!(false);
            oversize["voice_note"] = json!({
                "mime_type": "audio/ogg",
                "size": 20 * 1024 * 1024,
                "duration_ms": 60_000,
                "waveform": waveform
            });
            oversize
        },
    ]));
    let dm_rows_bus = Arc::clone(&dm_rows);

    let note_rows: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let note_rows_bus = Arc::clone(&note_rows);

    let mls_posts: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(vec![json!({
        "log_seq": 1,
        "post_id": "post-in-mls-1",
        "author": { "anchor": "a-bo", "display": "Bo", "ai_flag": false, "is_me": false },
        "kind": "attachment",
        "body": "",
        "mentions": [],
        "state": "sent",
        "appended_at": 1_790_100_120_000_u64,
        "attachments": [{
            "attachment_id": "att-in-mls-1",
            "name": "voice-in.ogg",
            "mime": "audio/ogg",
            "size": mls_in_bytes.len(),
            "duration_ms": 1_700,
            "voice_note": true,
            "voice_played": false,
            "waveform": waveform
        }]
    })]));
    let mls_posts_bus = Arc::clone(&mls_posts);

    let import_blobs: Arc<Mutex<BTreeMap<String, Vec<u8>>>> =
        Arc::new(Mutex::new(BTreeMap::from([
            ("m-in-dm-1".to_owned(), dm_in_bytes.clone()),
            ("post-in-mls-1".to_owned(), mls_in_bytes.clone()),
            ("w-out-dm-1".to_owned(), dm_out_bytes.clone()),
            ("w-out-note-1".to_owned(), note_out_bytes.clone()),
            ("post-out-mls-1".to_owned(), mls_out_bytes.clone()),
        ])));
    let import_blobs_bus = Arc::clone(&import_blobs);
    let active_imports: Arc<Mutex<BTreeMap<String, Vec<u8>>>> =
        Arc::new(Mutex::new(BTreeMap::new()));
    let active_imports_bus = Arc::clone(&active_imports);

    let wf_for_bus = waveform.clone();
    let dm_out_len = dm_out_bytes.len();
    let note_out_len = note_out_bytes.len();
    let mls_out_len = mls_out_bytes.len();

    let bus_path = socket_path("vn-offline-cache");
    let bus_path_cb = bus_path.clone();
    let fake = FakeBus::start(&bus_path, move |method, _, body| {
        let mode = net_mode_bus.load(Ordering::SeqCst);
        match method {
            "mcp.approval.list" => Reply::Ok(json!({ "approvals": [], "next_cursor": null })),
            "account.list" => {
                let mut list = frames()["account.list"].clone();
                let net_str = if mode == 0 { "live" } else { "pending" };
                if let Some(details) = list["account_details"].as_array_mut() {
                    for row in details {
                        row["networking"] = json!(net_str);
                    }
                }
                Reply::Ok(list)
            }
            "account.status" => {
                let mut st = frames()["account.status"].clone();
                st["state"] = json!("unlocked");
                st["networking"] = json!(if mode == 0 { "live" } else { "pending" });
                Reply::Ok(st)
            }
            "conversation.directory" => {
                let mut dir = frames()["conversation.directory"].clone();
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
                let mut page = frames()["message.read"].clone();
                let mut rows = dm_rows_bus.lock().clone();
                rows.reverse();
                page["messages"] = Value::Array(rows);
                page["snapshot_sequence"] = json!(20);
                Reply::Ok(page)
            }
            "message.read" if body["conversation_id"] == NOTEPAD_CID => {
                let mut page = frames()["message.read"].clone();
                let mut rows = note_rows_bus.lock().clone();
                rows.reverse();
                page["conversation_id"] = json!(NOTEPAD_CID);
                page["messages"] = Value::Array(rows);
                page["snapshot_sequence"] = json!(21);
                Reply::Ok(page)
            }
            "group.list" => Reply::Ok(json!({
                "groups": [{
                    "group_id": "g-voice-cache",
                    "name": "Offline Voice Guild",
                    "tier": 1000,
                    "members": 3,
                    "leaves": 0,
                    "agents": 0,
                    "approval": false,
                    "my_role": "owner",
                    "host_node": "vd2-rf.sylvode.org:8443",
                    "push": "all",
                    "catch_up": null,
                    "privacy_delay": { "send_after": null },
                    "quota": null,
                    "last_log_seq": mls_posts_bus.lock().len(),
                    "warnings": [],
                    "last_activity_at": 1_790_100_200_000_u64,
                    "unread": 0,
                    "unread_mentions": 0,
                    "read_log_seq": 1,
                    "last_post": null
                }],
                "next_cursor": null
            })),
            "group.history" => {
                let posts = mls_posts_bus.lock().clone();
                let last_seq = posts.len() as u64;
                Reply::Ok(json!({
                    "group_id": "g-voice-cache",
                    "posts": posts,
                    "floor_log_seq": 1,
                    "last_log_seq": last_seq.max(1),
                    "more": false
                }))
            }
            "attachment.enable" => {
                enable_calls_bus.fetch_add(1, Ordering::SeqCst);
                if mode == 0 {
                    Reply::Ok(json!({ "enabled": true }))
                } else {
                    Reply::Error(
                        "NetworkingPending",
                        "networking_pending: home node offline".to_owned(),
                    )
                }
            }
            "attachment.transfer.list" => Reply::Ok(json!({ "transfers": [] })),
            "attachment.prepare.begin" => Reply::Ok(json!({
                "prepare_id": format!(
                    "prep-{}",
                    body["operation_id"].as_str().unwrap_or("op")
                ),
                "generation": 1,
                "state": "accepting",
                "accepted_through": 0,
                "max_chunk": 65_536
            })),
            "attachment.prepare.chunk" => Reply::Ok(json!({ "accepted": true })),
            "attachment.prepare.finish" => Reply::Ok(json!({ "ready": true, "state": "finished" })),
            "conversation.send" => {
                let cid = body["conversation_id"].as_str().unwrap_or_default();
                if cid == "dm-ana" {
                    let mut row = frames()["message.read"]["messages"][0].clone();
                    row["id"] = json!("w-out-dm-1");
                    row["is_own"] = json!(true);
                    row["text"] = json!("");
                    row["hlc_ms"] = json!(1_790_100_300_000_u64);
                    row["voice_note"] = json!({
                        "mime_type": "audio/ogg",
                        "size": dm_out_len,
                        "duration_ms": 1_500,
                        "waveform": wf_for_bus
                    });
                    dm_rows_bus.lock().push(row);
                    Reply::Ok(json!({
                        "client_message_id": "cmi-out-dm-1",
                        "conversation_id": "dm-ana",
                        "delivery_state": "submitted",
                        "message_id": "w-out-dm-1",
                        "deliveries": []
                    }))
                } else {
                    let mut row = frames()["message.read"]["messages"][0].clone();
                    row["id"] = json!("w-out-note-1");
                    row["conversation_id"] = json!(NOTEPAD_CID);
                    row["is_own"] = json!(true);
                    row["text"] = json!("");
                    row["hlc_ms"] = json!(1_790_100_310_000_u64);
                    row["voice_note"] = json!({
                        "mime_type": "audio/ogg",
                        "size": note_out_len,
                        "duration_ms": 1_800,
                        "waveform": wf_for_bus
                    });
                    note_rows_bus.lock().push(row);
                    Reply::Ok(json!({
                        "client_message_id": "cmi-out-note-1",
                        "conversation_id": NOTEPAD_CID,
                        "delivery_state": "submitted",
                        "message_id": "w-out-note-1",
                        "deliveries": []
                    }))
                }
            }
            "group.send" => {
                let mut posts = mls_posts_bus.lock();
                let seq = (posts.len() + 1) as u64;
                posts.push(json!({
                    "log_seq": seq,
                    "post_id": "post-out-mls-1",
                    "author": { "anchor": "a-me", "display": "Me", "ai_flag": false, "is_me": true },
                    "kind": "attachment",
                    "body": "",
                    "mentions": [],
                    "state": "sent",
                    "appended_at": 1_790_100_320_000_u64,
                    "attachments": [{
                        "attachment_id": "att-out-mls-1",
                        "name": "voice-out.ogg",
                        "mime": "audio/ogg",
                        "size": mls_out_len,
                        "duration_ms": 1_300,
                        "voice_note": true,
                        "voice_played": true,
                        "waveform": wf_for_bus
                    }]
                }));
                Reply::Ok(json!({
                    "group_id": "g-voice-cache",
                    "post_id": "post-out-mls-1",
                    "state": "sent",
                    "log_seq": seq
                }))
            }
            "attachment.import.begin" => {
                import_begins_bus.fetch_add(1, Ordering::SeqCst);
                let key = body["message_id"]
                    .as_str()
                    .or_else(|| body["post_id"].as_str())
                    .unwrap_or_default()
                    .to_owned();
                if mode == 1 || (mode == 2 && key != "w-out-dm-1") {
                    return Reply::Error(
                        "NetworkingPending",
                        "networking_pending: attachment not in local store while offline"
                            .to_owned(),
                    );
                }
                let Some(bytes) = import_blobs_bus.lock().get(&key).cloned() else {
                    return Reply::Error("NotFound", format!("missing blob for {key}"));
                };
                let imp_id = format!("imp-{key}-{}", import_begins_bus.load(Ordering::SeqCst));
                let len = bytes.len();
                active_imports_bus.lock().insert(imp_id.clone(), bytes);
                Reply::Ok(json!({
                    "import_id": imp_id,
                    "generation": 1,
                    "state": "ready",
                    "plaintext_length": len
                }))
            }
            "attachment.import.read" => {
                let imp_id = body["import_id"].as_str().unwrap_or_default();
                let offset = usize::try_from(body["offset"].as_u64().unwrap_or(0)).unwrap_or(0);
                let bytes = active_imports_bus
                    .lock()
                    .get(imp_id)
                    .and_then(|b| b.get(offset..))
                    .map(<[u8]>::to_vec)
                    .unwrap_or_default();
                Reply::Ok(json!({
                    "bytes": ramflux_protocol::encode_base64url(&bytes),
                    "eof": true
                }))
            }
            "attachment.import.finish" => Reply::Ok(json!({ "finished": true })),
            _ => {
                let _ = &bus_path_cb;
                fixture(method)
            }
        }
    });
    fake.enable_stream();

    let state_dir = bus_path.with_extension("state");
    let media_folder = state_dir.join("media").join("acct-main");

    // === RUN 1 (Online): Auto-precache inbound DM & MLS voice notes + send outbound DM, Notepad & MLS voice notes ===
    {
        let hub1 = hub(&bus_path);
        let mut acct1 = Fed::new(hub1.account_source(AccountId::new("acct-main")));
        acct1.until("stream live", |_, _| fake.streaming("acct-main"));

        acct1.source.focus(Some(&dm_ctx));
        for effect in handle_intent(
            &acct1.store,
            Intent::human(IntentKind::MlsGroupList { cursor: None }),
            Timestamp(100),
        )
        .expect("list mls")
        {
            acct1.source.submit(effect);
        }
        acct1.until("mls listed", |s, _| s.context(&mls_ctx).is_some());
        for effect in handle_intent(
            &acct1.store,
            Intent::human(IntentKind::MlsGroupHistory {
                group_id: "g-voice-cache".to_owned(),
                direction: mls::HistoryDirection::Newest,
            }),
            Timestamp(150),
        )
        .expect("mls history")
        {
            acct1.source.submit(effect);
        }

        // Verify R2 automatic background precaching completes for `m-in-dm-1` and `post-in-mls-1`
        // WITHOUT marking `voice_played` and WITHOUT precaching oversized 20 MiB `m-in-oversize`!
        let in_dm_oid = ramflux_desktop_core::ObjectId::new("m-in-dm-1#0");
        let in_mls_oid = mls::attachment_object_id("g-voice-cache", "post-in-mls-1", 0);
        let oversize_oid = ramflux_desktop_core::ObjectId::new("m-in-oversize#0");
        acct1.until("inbound DM & MLS voice notes auto-precached to Complete", |s, _| {
            s.object(&in_dm_oid)
                .is_some_and(|o| o.transfer == TransferState::Complete && o.local_path.is_some())
                && s.object(&in_mls_oid).is_some_and(|o| {
                    o.transfer == TransferState::Complete && o.local_path.is_some()
                })
        });
        assert_eq!(
            acct1.store.object(&oversize_oid).map(|o| &o.transfer),
            Some(&TransferState::Queued),
            "NEGATIVE CONTROL: > 16 MiB voice note must NOT auto-precache in background"
        );
        let in_dm_moment =
            acct1.store.moment(&MomentId::new("msg:dm-ana:m-in-dm-1")).expect("m-in-dm-1");
        assert!(
            matches!(&in_dm_moment.kind, MomentKind::Message(p) if !p.voice_played),
            "auto-precache MUST NOT mark incoming DM voice note as voice_played"
        );
        assert!(
            !fake.seen().iter().any(|r| matches!(
                r.method.as_str(),
                "message.voice_played" | "group.voice_played"
            )),
            "auto-precache MUST NOT emit any voice_played RPC"
        );

        // Send 3 outbound voice notes: 1:1 DM, Personal Notepad, and MLS Group!
        for (target_ctx, clip_path, ts) in [
            (dm_ctx.clone(), &dm_out_ogg, 200_i64),
            (note_ctx.clone(), &note_out_ogg, 250_i64),
            (mls_ctx.clone(), &mls_out_ogg, 300_i64),
        ] {
            for effect in handle_intent(
                &acct1.store,
                Intent::human(IntentKind::SendVoiceNote {
                    context_id: target_ctx,
                    path: clip_path.to_string_lossy().into_owned(),
                    mime_type: "audio/ogg".to_owned(),
                    duration_ms: 1_500,
                    waveform: waveform.clone(),
                    reply_to: None,
                    caption: String::new(),
                    mentions: Vec::new(),
                }),
                Timestamp(ts),
            )
            .expect("send voice note")
            {
                acct1.source.submit(effect);
            }
        }
        acct1.source.focus(Some(&note_ctx));
        let out_mls_oid = mls::attachment_object_id("g-voice-cache", "post-out-mls-1", 0);
        acct1.until("all 3 outbound voice notes settled and persisted into media index", |s, _| {
            let idx = ramflux_desktop_sdk::local::media_index::load_index(&media_folder);
            idx.contains_key("w-out-dm-1_0")
                && idx.contains_key("w-out-note-1_0")
                && idx.contains_key("mls_g-voice-cache_post-out-mls-1_0")
                && s.object(&out_mls_oid).is_some_and(|o| {
                    o.transfer == TransferState::Complete
                        && o.local_path
                            .as_deref()
                            .is_some_and(|p| std::path::Path::new(p).is_file())
                })
        });

        let index_v1 = ramflux_desktop_sdk::local::media_index::load_index(&media_folder);
        for (safe_key, expected_bytes) in [
            ("w-out-dm-1_0", &dm_out_bytes),
            ("w-out-note-1_0", &note_out_bytes),
            ("mls_g-voice-cache_post-out-mls-1_0", &mls_out_bytes),
            ("m-in-dm-1_0", &dm_in_bytes),
            ("mls_g-voice-cache_post-in-mls-1_0", &mls_in_bytes),
        ] {
            let entry = index_v1.get(safe_key).unwrap_or_else(|| panic!("missing {safe_key}"));
            assert_eq!(entry.byte_len, expected_bytes.len() as u64);
            assert_eq!(entry.blake3, blake3::hash(expected_bytes).to_hex().as_str());
            assert_eq!(entry.mime, "audio/ogg");
        }
    }

    // Wait briefly for Drop teardown of `hub1` to release the media folder lock.
    std::thread::sleep(std::time::Duration::from_millis(80));

    // === RUN 2 (100% OFFLINE Restart): All 5 voice notes hydrate from disk with ZERO `attachment.import.begin` calls! ===
    net_mode.store(1, Ordering::SeqCst);
    import_begins.store(0, Ordering::SeqCst);
    {
        let hub2 = hub(&bus_path);
        let mut acct2 = Fed::new(hub2.account_source(AccountId::new("acct-main")));
        acct2.until("stream live offline", |_, _| fake.streaming("acct-main"));
        acct2.source.focus(Some(&dm_ctx));
        acct2.until("dm messages loaded after restart", |s, _| {
            s.moment(&MomentId::new("msg:dm-ana:w-out-dm-1")).is_some()
                && s.moment(&MomentId::new("msg:dm-ana:m-in-dm-1")).is_some()
        });
        acct2.source.focus(Some(&note_ctx));
        acct2.until("notepad loaded after restart", |s, _| {
            s.moment(&MomentId::new(format!("msg:{NOTEPAD_CID}:w-out-note-1"))).is_some()
        });
        for effect in handle_intent(
            &acct2.store,
            Intent::human(IntentKind::MlsGroupList { cursor: None }),
            Timestamp(400),
        )
        .expect("list mls run 2")
        {
            acct2.source.submit(effect);
        }
        acct2.until("mls listed run 2", |s, _| s.context(&mls_ctx).is_some());
        for effect in handle_intent(
            &acct2.store,
            Intent::human(IntentKind::MlsGroupHistory {
                group_id: "g-voice-cache".to_owned(),
                direction: mls::HistoryDirection::Newest,
            }),
            Timestamp(450),
        )
        .expect("mls history run 2")
        {
            acct2.source.submit(effect);
        }
        let out_dm_oid = ramflux_desktop_core::ObjectId::new("w-out-dm-1#0");
        let out_note_oid = ramflux_desktop_core::ObjectId::new("w-out-note-1#0");
        let out_mls_oid = mls::attachment_object_id("g-voice-cache", "post-out-mls-1", 0);
        let in_dm_oid = ramflux_desktop_core::ObjectId::new("m-in-dm-1#0");
        let in_mls_oid = mls::attachment_object_id("g-voice-cache", "post-in-mls-1", 0);

        acct2.until("mls voice posts hydrated from disk after restart", |s, _| {
            s.object(&out_mls_oid).is_some() && s.object(&in_mls_oid).is_some()
        });

        for (label, oid, expected_bytes) in [
            ("outbound DM", &out_dm_oid, &dm_out_bytes),
            ("outbound Notepad", &out_note_oid, &note_out_bytes),
            ("outbound MLS", &out_mls_oid, &mls_out_bytes),
            ("inbound DM", &in_dm_oid, &dm_in_bytes),
            ("inbound MLS", &in_mls_oid, &mls_in_bytes),
        ] {
            let obj = acct2.store.object(oid).unwrap_or_else(|| panic!("missing {label}"));
            assert_eq!(
                obj.transfer,
                TransferState::Complete,
                "{label} must survive restart as Complete"
            );
            let path = obj.local_path.as_deref().unwrap_or_else(|| panic!("{label} local_path"));
            assert_eq!(
                &std::fs::read(path).expect("read cached bytes"),
                expected_bytes,
                "{label} cached bytes must match original audio bit-for-bit"
            );
        }
        assert_eq!(
            import_begins.load(Ordering::SeqCst),
            0,
            "restarted client with verified BLAKE3 disk cache MUST issue ZERO attachment.import.begin RPCs"
        );
    }

    std::thread::sleep(std::time::Duration::from_millis(80));

    // === RUN 3 (NEGATIVE CONTROL: 1-byte BLAKE3 tamper + 0-byte truncation + R3 Offline `attachment.enable` fall-through + R2 Reconnect Re-Arm) ===
    let tampered_out_dm_file = media_folder.join("w-out-dm-1_0");
    let mut mutated = std::fs::read(&tampered_out_dm_file).expect("read out dm file");
    let mid_byte = mutated.len() / 2;
    mutated[mid_byte] ^= 0x01;
    std::fs::write(&tampered_out_dm_file, &mutated).expect("write 1-byte tampered file");

    let truncated_in_dm_file = media_folder.join("m-in-dm-1_0");
    std::fs::write(&truncated_in_dm_file, b"").expect("truncate in dm file to 0 bytes");

    // Mode 1 (offline): auto-precache attempts `w-out-dm-1#0` & `m-in-dm-1#0` once and fails
    // quietly without tight-looping, leaving both corrupted files deleted and `Queued` (`local_path == None`).
    net_mode.store(1, Ordering::SeqCst);
    {
        let hub3 = hub(&bus_path);
        let mut acct3 = Fed::new(hub3.account_source(AccountId::new("acct-main")));
        acct3.until("stream live run 3", |_, _| fake.streaming("acct-main"));
        acct3.source.focus(Some(&dm_ctx));
        acct3.source.focus(Some(&note_ctx));
        acct3.until("dm and notepad loaded run 3", |s, _| {
            s.moment(&MomentId::new("msg:dm-ana:w-out-dm-1")).is_some()
                && s.moment(&MomentId::new("msg:dm-ana:m-in-dm-1")).is_some()
                && s.moment(&MomentId::new(format!("msg:{NOTEPAD_CID}:w-out-note-1"))).is_some()
        });

        let out_dm_oid = ramflux_desktop_core::ObjectId::new("w-out-dm-1#0");
        let in_dm_oid = ramflux_desktop_core::ObjectId::new("m-in-dm-1#0");
        let out_note_oid = ramflux_desktop_core::ObjectId::new("w-out-note-1#0");

        assert!(
            !tampered_out_dm_file.exists(),
            "NEGATIVE CONTROL: 1-byte mutated BLAKE3 cached file must be deleted on restart"
        );
        assert!(
            !truncated_in_dm_file.exists(),
            "NEGATIVE CONTROL: 0-byte truncated cached file must be deleted on restart"
        );
        let out_dm_obj = acct3.store.object(&out_dm_oid).expect("out dm obj");
        assert_eq!(out_dm_obj.local_path, None);
        assert_eq!(
            out_dm_obj.transfer,
            TransferState::Queued,
            "own voice note without a valid local file must NEVER report Complete"
        );
        let in_dm_obj = acct3.store.object(&in_dm_oid).expect("in dm obj");
        assert_eq!(in_dm_obj.local_path, None);
        assert_eq!(in_dm_obj.transfer, TransferState::Queued);

        // Positive control beside tampered files: untouched Notepad file remained Complete!
        let note_obj = acct3.store.object(&out_note_oid).expect("note obj");
        assert_eq!(note_obj.transfer, TransferState::Complete);
        assert!(note_obj.local_path.is_some());

        // Verify zero tight-loop retry while offline!
        acct3.settle(150);
        let offline_imports_before = import_begins.load(Ordering::SeqCst);
        acct3.settle(150);
        assert_eq!(
            import_begins.load(Ordering::SeqCst),
            offline_imports_before,
            "auto-precache MUST NOT tight-loop retry while disconnected"
        );

        // R3 POSITIVE CONTROL: Switch FakeBus to Mode 2 (`attachment.enable` returns `NetworkingPending`,
        // while `attachment.import.begin` succeeds from local daemon `Owned` store for `w-out-dm-1`)!
        net_mode.store(2, Ordering::SeqCst);
        let enables_before = enable_calls.load(Ordering::SeqCst);
        for effect in handle_intent(
            &acct3.store,
            Intent::human(IntentKind::PullObject { object_id: out_dm_oid.clone() }),
            Timestamp(600),
        )
        .expect("pull own voice note offline from local daemon store")
        {
            acct3.source.submit(effect);
        }
        acct3.until("offline attachment.enable fall-through restores w-out-dm-1#0", |s, _| {
            s.object(&out_dm_oid).is_some_and(|o| {
                o.transfer == TransferState::Complete
                    && o.local_path.as_deref().is_some_and(|p| std::path::Path::new(p).is_file())
            })
        });
        assert!(
            enable_calls.load(Ordering::SeqCst) > enables_before,
            "attachment.enable was invoked and refused with NetworkingPending before falling through"
        );

        // R2 RECONNECT RE-ARM CONTROL: Transition networking back to `"live"` ->
        // `m-in-dm-1#0` automatically re-arms and pre-caches without user intervention!
        net_mode.store(0, Ordering::SeqCst);
        fake.publish(
            "acct-main",
            "account.networking.changed",
            json!({
                "account_id": "acct-main",
                "networking": "live",
                "session": "live"
            }),
        );
        acct3.until("reconnected auto-precache re-arms and caches m-in-dm-1#0", |s, _| {
            s.object(&in_dm_oid).is_some_and(|o| {
                o.transfer == TransferState::Complete
                    && o.local_path.as_deref().is_some_and(|p| std::path::Path::new(p).is_file())
            })
        });
    }

    fake.shutdown();
    let _ = std::fs::remove_dir_all(&scratch);
    let _ = std::fs::remove_dir_all(&state_dir);
}
