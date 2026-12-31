// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Adversarial positive + negative regression suite across all 5 Desktop client
//! matrices (`Intent -> handle_intent -> Effect -> plan -> SdkHub/FakeBus ->
//! Translator -> DomainEvent -> Store`).
//!
//! Note: CJK test strings are constructed via `\u{...}` Unicode escapes so
//! `locales::no_rust_source_contains_cjk_text` remains green while exercising
//! real multibyte UTF-8 CJK + Emoji sequences.

mod common;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use common::*;
use ramflux_desktop_core::mls_group::{
    self as mls, Author, EditResult, GroupEventKind, HistoryDirection, MlsGroupSummary,
    MlsReaction, MlsRole, OpaqueId, Post, PostBody, PostKind, PostState, QueueReason, ReactResult,
    SendState,
};
use ramflux_desktop_core::{
    AGENT_PROGRESS_TTL_MS, AccountId, ConfirmationIssuer, ContextId, DeleteScope, Direction,
    DomainEvent, Effect, EventEnvelope, GrantFailure, GrantId, GrantState, Intent, IntentError,
    IntentKind, LockState, MomentId, MomentKind, ObjectId, ParticipantId, ParticipantKind, Receipt,
    Source as _, SourceStatus, Store, Timestamp, TransferState, handle_intent, methods, selectors,
};
use ramflux_desktop_sdk::directory::Conversation as DirectoryConversation;
use ramflux_desktop_sdk::plan::fetch::{Fetch, Paged};
use ramflux_desktop_sdk::plan::media::{SendItem, SendJob, object_id};
use ramflux_desktop_sdk::plan::{Plan, plan};
use ramflux_desktop_sdk::translate::reason::key;
use ramflux_desktop_sdk::translate::stream::Frame;
use ramflux_desktop_sdk::translate::{Scope, Translator};
use serde_json::{Value, json};

const DM_ANA: &str = "dm-ana";
const NEW_DM: &str = "4a8b7c12-9d0e-4f1a-8b2c-3d4e5f6a7b8c";

fn apply_all(store: &mut Store, seq: &mut u64, at: Timestamp, events: Vec<DomainEvent>) {
    for event in events {
        *seq += 1;
        store
            .apply(&EventEnvelope::new(*seq, at, event))
            .unwrap_or_else(|err| panic!("store apply failed at seq {}: {err}", *seq));
    }
}

fn minimal_valid_png() -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(16, 16, image::Rgba([30, 144, 255, 255]));
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("encode png");
    out
}

fn minimal_valid_jpeg() -> Vec<u8> {
    let img = image::RgbImage::from_pixel(16, 16, image::Rgb([220, 90, 40]));
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85)
        .encode_image(&img)
        .expect("encode jpeg");
    out
}

fn minimal_valid_mp4() -> Vec<u8> {
    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = u32::try_from(body.len() + 8).expect("small").to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }
    fn full(version: u8, rest: &[u8]) -> Vec<u8> {
        let mut body = vec![version, 0, 0, 0];
        body.extend_from_slice(rest);
        body
    }
    let ftyp = boxed(b"ftyp", b"isom\0\0\x02\0isomiso2");
    let mdat_offset = u32::try_from(ftyp.len() + 8).expect("offset");
    let mdat = boxed(b"mdat", &[0xAB; 128]);
    let mut file = ftyp;
    file.extend(&mdat);

    let mut mvhd = vec![0_u8; 100];
    mvhd[12..16].copy_from_slice(&600_u32.to_be_bytes());
    mvhd[16..20].copy_from_slice(&1_800_u32.to_be_bytes());

    let mut tkhd = vec![0_u8; 84];
    tkhd[68..72].copy_from_slice(&0x0001_0000_u32.to_be_bytes());
    tkhd[76..80].copy_from_slice(&(640_u32 << 16).to_be_bytes());
    tkhd[80..84].copy_from_slice(&(360_u32 << 16).to_be_bytes());

    let mut mdhd = vec![0_u8; 24];
    mdhd[12..16].copy_from_slice(&600_u32.to_be_bytes());
    mdhd[16..20].copy_from_slice(&1_800_u32.to_be_bytes());

    let mut hdlr = vec![0_u8; 24];
    hdlr[8..12].copy_from_slice(b"vide");
    hdlr.extend_from_slice(b"VideoHandler\0");

    let mut codec = vec![0x11_u8; 78];
    codec.extend(boxed(b"pasp", &[0, 0, 0, 1, 0, 0, 0, 1]));
    let mut stsd = full(0, &1_u32.to_be_bytes());
    stsd.extend(boxed(b"avc1", &codec));
    let mut stsc = full(0, &1_u32.to_be_bytes());
    stsc.extend([1_u32, 1, 1].iter().flat_map(|v| v.to_be_bytes()));
    let mut stsz = full(0, &0_u32.to_be_bytes());
    stsz.extend([1_u32, 128].iter().flat_map(|v| v.to_be_bytes()));
    let mut stco = full(0, &1_u32.to_be_bytes());
    stco.extend(mdat_offset.to_be_bytes());
    let mut stbl_body = boxed(b"stsd", &stsd);
    stbl_body.extend(boxed(b"stsc", &stsc));
    stbl_body.extend(boxed(b"stsz", &stsz));
    stbl_body.extend(boxed(b"stco", &stco));
    let mut minf = boxed(b"vmhd", &[0_u8; 12]);
    minf.extend(boxed(b"stbl", &stbl_body));

    let mut mdia_body = boxed(b"mdhd", &mdhd);
    mdia_body.extend(boxed(b"hdlr", &hdlr));
    mdia_body.extend(boxed(b"minf", &minf));
    let mut trak_body = boxed(b"tkhd", &tkhd);
    trak_body.extend(boxed(b"mdia", &mdia_body));
    let mut moov = boxed(b"mvhd", &mvhd);
    moov.extend(boxed(b"trak", &trak_body));
    file.extend(boxed(b"moov", &moov));
    file
}

fn minimal_valid_pdf() -> Vec<u8> {
    b"%PDF-1.4\n1 0 obj << /Type /Catalog >> endobj\n%%EOF\n".to_vec()
}

// ============================================================================
// MATRIX 1: 1:1 DM & Agent DM Full State Machine
// ============================================================================

#[test]
fn matrix1_burst_out_of_order_send_changed_cjk_markdown_and_sibling_device_guard() {
    let path = socket_path("m1-burst-ooo");
    let journal: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let cmi_seq = Arc::new(AtomicU64::new(0));
    let journal_bus = Arc::clone(&journal);
    let cmi_bus = Arc::clone(&cmi_seq);

    let fake = FakeBus::start(&path, move |method, _, body| match method {
        "mcp.approval.list" => Reply::Ok(json!({ "approvals": [], "next_cursor": null })),
        "conversation.send" => {
            let n = cmi_bus.fetch_add(1, Ordering::SeqCst) + 1;
            Reply::Ok(json!({
                "message_id": null,
                "client_message_id": format!("cmi_{n}"),
                "conversation_id": body["conversation_id"],
                "delivery_state": "pending",
                "reason": "submitting",
                "deliveries": []
            }))
        }
        "message.read" if body["conversation_id"] == DM_ANA => {
            let rows = journal_bus.lock().expect("journal").clone();
            let mut page = ramflux_desktop_test::fake_read_model::page(DM_ANA, &rows, "device-me");
            // Stamp explicit `author.device_id` when a test row carries `sender_id`.
            if let Some(msgs) = page["messages"].as_array_mut() {
                for msg in msgs {
                    if let Some(id) = msg["id"].as_str()
                        && let Some(orig) =
                            rows.iter().find(|r| r["message_id"].as_str() == Some(id))
                        && let Some(dev) = orig["sender_id"].as_str()
                    {
                        msg["author"]["device_id"] = json!(dev);
                        msg["is_own"] = json!(dev == "device-me" || dev == "device-phone-own");
                    }
                }
            }
            if body.get("after_sequence").is_some() {
                let mut changes = page["messages"].as_array().cloned().unwrap_or_default();
                changes.reverse();
                page["changes"] = json!(changes);
                page["next_after"] = page["snapshot_sequence"].clone();
                page["more"] = json!(false);
            }
            Reply::Ok(page)
        }
        _ => fixture(method),
    });
    fake.enable_stream();
    let hub = hub(&path);
    let mut account = Fed::new(hub.account_source(AccountId::new("acct-main")));
    let ctx = ContextId::new(DM_ANA);
    account.until("ready & streaming", |s, _| {
        s.context(&ctx).is_some()
            && s.participant(&ParticipantId::new("principal-ana")).is_some()
            && s.devices().next().is_some()
            && fake.streaming("acct-main")
    });
    common::task_world::quiet_mark(&fake, &mut account);
    account.source.focus(Some(&ctx));
    account.settle(50);

    // 5-message burst covering plain text, multiline Markdown, CJK + Emoji via `\u{...}` escapes.
    let cjk_emoji = "\u{4f60}\u{597d}\u{ff0c}\u{4e16}\u{754c} \u{1f680}\u{2728}";
    let markdown = "## Release Plan\n- step 1\n- **verified**\n```rust\nlet ok = true;\n```";
    let burst_texts = [
        "Burst #1 plain text",
        markdown,
        cjk_emoji,
        "Burst #4 sibling-collision-text",
        "Burst #5 final line \u{1f389}",
    ];

    for (i, body_text) in burst_texts.iter().enumerate() {
        let effects = handle_intent(
            &account.store,
            Intent::human(IntentKind::SendMessage {
                context_id: ctx.clone(),
                text: (*body_text).to_owned(),
            }),
            Timestamp(10_000 + (i as i64) * 10),
        )
        .expect("burst send intent");
        for effect in effects {
            account.source.submit(effect);
        }
    }

    // Wait until all 5 `conversation.send` calls hit the bus and 5 `Sending` bubbles exist.
    account.until("5 burst sends accepted as pending", |s, _| {
        fake.seen().iter().filter(|c| c.method == "conversation.send").count() == 5
            && s.context_moments(&ctx)
                .filter(
                    |m| matches!(&m.kind, MomentKind::Message(p) if p.receipt == Receipt::Sending),
                )
                .count()
                == 5
    });

    // Sibling-device check DURING local `Sending`:
    // User's linked phone (`device-phone-own != device-me`, `is_own: true`) sends a message
    // with the EXACT same text as Burst #4 while Desktop still has all 5 messages in `Sending`!
    // Negative control: also insert `wire_4` authored by `device-me` into the journal BEFORE
    // `cmi_4`'s `send.changed` arrives — `device-me`'s unmapped row MUST be held back until
    // `send.changed`, whereas `device-phone-own`'s row MUST appear immediately!
    {
        let mut rows = journal.lock().expect("journal");
        rows.push(json!({
            "conversation_id": DM_ANA,
            "message_id": "wire-sibling-phone-1",
            "sender_id": "device-phone-own",
            "encrypted_body": "Burst #4 sibling-collision-text".as_bytes().to_vec(),
            "deleted": false,
            "created_at": 1_790_000_250,
            "receipts": [{ "device_id": "device-ana", "state": "delivered" }],
        }));
        rows.push(json!({
            "conversation_id": DM_ANA,
            "message_id": "wire_4",
            "sender_id": "device-me",
            "encrypted_body": burst_texts[3].as_bytes().to_vec(),
            "deleted": false,
            "created_at": 1_790_000_304,
            "receipts": [{ "device_id": "device-ana", "state": "delivered" }],
        }));
    }
    fake.publish("acct-main", "message.updated", json!({ "conversation_id": DM_ANA }));
    let phone_moment = MomentId::new(format!("msg:{DM_ANA}:wire-sibling-phone-1"));
    account.until("sibling phone own-message appears during local Sending", |s, _| {
        s.moment(&phone_moment).is_some()
    });
    assert_eq!(account.store.body(&phone_moment), Some("Burst #4 sibling-collision-text"));
    assert!(
        account.store.moment(&MomentId::new(format!("msg:{DM_ANA}:wire_4"))).is_none(),
        "negative control: unmapped own row from THIS device must be held back while Sending"
    );
    assert_eq!(
        account.store.context_moments(&ctx).count(),
        6,
        "5 local Sending bubbles + 1 sibling phone bubble, zero duplicates"
    );

    // Capture the 5 `operation_id`s in send order (1..=5).
    let ops: Vec<String> = fake
        .seen()
        .into_iter()
        .filter(|c| c.method == "conversation.send")
        .map(|c| c.operation_id.expect("send op"))
        .collect();
    assert_eq!(ops.len(), 5);

    // Deliver `conversation.send.changed` OUT-OF-ORDER: cmi_3, cmi_1, cmi_5, cmi_2, cmi_4,
    // interleaved with `message.read` snapshots!
    for idx in [3_usize, 1, 5, 2, 4] {
        let wire_id = format!("wire_{idx}");
        let cmi = format!("cmi_{idx}");
        let op = &ops[idx - 1];
        let body_text = burst_texts[idx - 1];
        {
            let mut rows = journal.lock().expect("journal");
            if !rows.iter().any(|r| r["message_id"].as_str() == Some(wire_id.as_str())) {
                rows.push(json!({
                    "conversation_id": DM_ANA,
                    "message_id": wire_id,
                    "sender_id": "device-me",
                    "encrypted_body": body_text.as_bytes().to_vec(),
                    "deleted": false,
                    "created_at": 1_790_000_300 + (idx as u64),
                    "receipts": [{ "device_id": "device-ana", "state": "delivered" }],
                }));
            }
        }
        fake.publish(
            "acct-main",
            "conversation.send.changed",
            json!({
                "operation_id": op,
                "client_message_id": cmi,
                "message_id": wire_id,
                "conversation_id": DM_ANA,
                "delivery_state": "submitted",
                "deliveries": []
            }),
        );
        fake.publish("acct-main", "message.updated", json!({ "conversation_id": DM_ANA }));
    }

    account.until("all 5 burst sends + 1 phone message upgraded to Delivered", |s, _| {
        s.context_moments(&ctx)
            .filter(
                |m| matches!(&m.kind, MomentKind::Message(p) if p.receipt == Receipt::Delivered),
            )
            .count()
            == 6
    });
    account.settle(80);

    let timeline: Vec<_> = account.store.context_moments(&ctx).collect();
    assert_eq!(
        timeline.len(),
        6,
        "strictly 6 unique bubbles (5 burst + 1 sibling phone), zero duplicate bubbles"
    );
    // Verify exact preservation of plain text, Markdown, and multibyte CJK + Emoji,
    // and deterministic relative order of burst #1..#5!
    let desktop_bodies: Vec<&str> = timeline
        .iter()
        .filter(|m| m.id != phone_moment)
        .filter_map(|m| account.store.body(&m.id))
        .collect();
    assert_eq!(desktop_bodies, burst_texts, "burst #1..#5 order and UTF-8 bodies preserved");

    // Also test sibling-device guard against `failed_sends` hijacking directly on Translator:
    let mut tr = Translator::new(Scope::Account(AccountId::new("acct-main")), "s");
    for fetch in [
        Fetch::NodeList,
        Fetch::AccountStatus(AccountId::new("acct-main")),
        Fetch::DeviceList,
        Fetch::first(Paged::Identities),
        Fetch::first(Paged::Conversations),
    ] {
        let m = fetch.request(Some("acct-main")).method;
        let _ = tr.fetched(&fetch, &frames()[&m], Timestamp(100));
    }
    let _ = tr.fetched(
        &Fetch::Messages(ctx.clone()),
        &json!({
            "schema": "ramflux.message.read_model.v1",
            "conversation_id": DM_ANA,
            "messages": [
                {
                    "id": "local-fail-1",
                    "conversation_id": DM_ANA,
                    "author": { "account_anchor": "commit-me", "device_id": "device-me", "device_epoch": 0 },
                    "hlc_ms": 0,
                    "journal_sequence": 1,
                    "is_own": true,
                    "state": "content",
                    "kind": "message",
                    "delivery_state": "failed",
                    "text": "collision",
                    "revision": 0,
                    "reactions": [],
                    "receipts": []
                }
            ],
            "next_before": null,
            "snapshot_sequence": 1
        }),
        Timestamp(5_000),
    );
    let sibling_read = tr.fetched(
        &Fetch::Messages(ctx),
        &json!({
            "schema": "ramflux.message.read_model.v1",
            "conversation_id": DM_ANA,
            "messages": [
                {
                    "id": "phone-msg-99",
                    "conversation_id": DM_ANA,
                    "author": { "account_anchor": "commit-me", "device_id": "device-phone-2", "device_epoch": 0 },
                    "hlc_ms": 6_000,
                    "journal_sequence": 2,
                    "is_own": true,
                    "state": "content",
                    "kind": "message",
                    "text": "collision",
                    "revision": 0,
                    "reactions": [],
                    "receipts": []
                }
            ],
            "next_before": null,
            "snapshot_sequence": 2
        }),
        Timestamp(6_000),
    );
    assert!(
        sibling_read.events.iter().any(|e| matches!(
            e,
            DomainEvent::MomentAdded(m)
                if m.id == MomentId::new("msg:dm-ana:phone-msg-99") && m.at == Timestamp(6_000)
        )),
        "sibling phone message must not be hijacked onto local failed moment, and hlc_ms=0 fell back to now"
    );

    drop(account);
    fake.shutdown();
}

#[test]
fn matrix1_conversation_start_pending_with_immediate_second_message_and_failed_retry() {
    let path = socket_path("m1-start-immediate-2nd");
    let rows: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let cmi_seq = Arc::new(AtomicU64::new(0));
    let dir_listed = Arc::new(AtomicBool::new(false));
    let rows_bus = Arc::clone(&rows);
    let cmi_bus = Arc::clone(&cmi_seq);
    let dir_bus = Arc::clone(&dir_listed);

    let fake = FakeBus::start(&path, move |method, _, body| match method {
        "mcp.approval.list" => Reply::Ok(json!({ "approvals": [], "next_cursor": null })),
        "conversation.send" => {
            let n = cmi_bus.fetch_add(1, Ordering::SeqCst) + 1;
            Reply::Ok(json!({
                "message_id": null,
                "client_message_id": format!("cmi-start-{n}"),
                "conversation_id": body["conversation_id"],
                "delivery_state": "pending",
                "reason": "submitting",
                "deliveries": []
            }))
        }
        "conversation.directory" => {
            let template = frames()["conversation.directory"]["conversations"][0].clone();
            let mut frame = json!({ "conversations": [], "next_cursor": null });
            if dir_bus.load(Ordering::SeqCst) {
                let mut row = template;
                row["id"] = json!(NEW_DM);
                row["title"] = json!("Ana");
                row["last_activity"] = json!(0); // Also tests `last_activity: 0` -> `None`!
                frame["conversations"].as_array_mut().expect("rows").push(row);
            }
            Reply::Ok(frame)
        }
        "message.read" if body["conversation_id"] == NEW_DM => {
            let stored = rows_bus.lock().expect("rows").clone();
            Reply::Ok(ramflux_desktop_test::fake_read_model::page(NEW_DM, &stored, "device-me"))
        }
        _ => fixture(method),
    });
    fake.enable_stream();
    let hub = hub(&path);
    let mut account = Fed::new(hub.account_source(AccountId::new("acct-main")));
    account.until("ready & streaming", |s, _| {
        s.participant(&ParticipantId::new("principal-ana")).is_some() && fake.streaming("acct-main")
    });

    let new_ctx = ContextId::new(NEW_DM);
    // 1. StartConversation returns `message_id: null, delivery_state: "pending"`.
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::StartConversation {
            context_id: new_ctx.clone(),
            participant_id: ParticipantId::new("principal-ana"),
            text: "First in new DM".to_owned(),
        }),
        Timestamp(1_000),
    )
    .expect("start conversation")
    {
        account.source.submit(effect);
    }

    // Optimistic context AND optimistic `Sending` bubble appear immediately while `pending`!
    account.until("optimistic context and Sending bubble for #1", |s, _| {
        s.context(&new_ctx).is_some()
            && s.context_moments(&new_ctx).any(|m| {
                s.body(&m.id) == Some("First in new DM")
                    && matches!(&m.kind, MomentKind::Message(p) if p.receipt == Receipt::Sending)
            })
    });
    account.source.focus(Some(&new_ctx));

    // 2. User IMMEDIATELY sends a 2nd message BEFORE `send.changed` arrives for #1
    // AND BEFORE `conversation.directory` lists `NEW_DM`!
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::SendMessage {
            context_id: new_ctx.clone(),
            text: "Second right away before #1 seals".to_owned(),
        }),
        Timestamp(1_050),
    )
    .expect("immediate 2nd message")
    {
        account.source.submit(effect);
    }
    account.until("2nd message accepted as pending without NO_ROUTE failure", |s, _| {
        fake.seen().iter().filter(|c| c.method == "conversation.send").count() == 2
            && s.context_moments(&new_ctx).count() == 2
    });
    assert!(
        account.store.failures().is_empty(),
        "immediate 2nd message must NOT fail with NO_ROUTE: {:?}",
        account.store.failures()
    );

    // 3. `send.changed("submitted")` arrives for #1 WHILE #2 is STILL in `Sending`!
    dir_listed.store(true, Ordering::SeqCst);
    rows.lock().expect("rows").push(json!({
        "conversation_id": NEW_DM,
        "message_id": "wire-start-1",
        "sender_id": "device-me",
        "encrypted_body": b"First in new DM".to_vec(),
        "deleted": false,
        "created_at": 1_790_000_201,
        "receipts": [{ "device_id": "device-ana", "state": "delivered" }],
    }));
    let start_op = fake
        .seen()
        .into_iter()
        .find(|c| c.method == "conversation.send")
        .and_then(|c| c.operation_id)
        .expect("start op");
    fake.publish(
        "acct-main",
        "conversation.send.changed",
        json!({
            "operation_id": start_op,
            "client_message_id": "cmi-start-1",
            "message_id": "wire-start-1",
            "conversation_id": NEW_DM,
            "delivery_state": "submitted",
            "deliveries": []
        }),
    );

    let first_settled = MomentId::new(format!("msg:{NEW_DM}:wire-start-1"));
    account.until("#1 upgrades to Delivered while #2 stays Sending", |s, _| {
        s.moment(&first_settled).is_some_and(
            |m| matches!(&m.kind, MomentKind::Message(p) if p.receipt == Receipt::Delivered),
        )
    });
    assert_eq!(
        account.store.context(&new_ctx).and_then(|c| c.last_activity),
        None,
        "last_activity: 0 on conversation.directory must map to None, never 1970 Timestamp(0)"
    );
    assert_eq!(
        account.store.context_moments(&new_ctx).count(),
        2,
        "#1 replaced temp bubble cleanly without dropping or duplicating while #2 is Sending"
    );

    // 4. Now #2 fails asynchronously (`send.changed("failed")`) -> MUST be `Receipt::Failed`,
    // NEVER fake `✓` or `✓✓`, and manual `RetryMessage` reuses #2's bubble in-place!
    let second_op = fake
        .seen()
        .into_iter()
        .filter(|c| c.method == "conversation.send")
        .nth(1)
        .and_then(|c| c.operation_id)
        .expect("2nd op");
    fake.publish(
        "acct-main",
        "conversation.send.changed",
        json!({
            "operation_id": second_op,
            "client_message_id": "cmi-start-2",
            "message_id": null,
            "conversation_id": NEW_DM,
            "delivery_state": "failed",
            "error_code": "expired",
            "deliveries": []
        }),
    );
    account.until("#2 transitions to Receipt::Failed", |s, _| {
        s.context_moments(&new_ctx).any(|m| {
            s.body(&m.id) == Some("Second right away before #1 seals")
                && matches!(&m.kind, MomentKind::Message(p) if matches!(p.receipt, Receipt::Failed { .. }))
        })
    });
    let second_moment_id = account
        .store
        .context_moments(&new_ctx)
        .find(|m| account.store.body(&m.id) == Some("Second right away before #1 seals"))
        .map(|m| m.id.clone())
        .expect("2nd moment id");

    // Manual RetryMessage on #2 reuses `second_moment_id` in-place!
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::RetryMessage { moment_id: second_moment_id.clone() }),
        Timestamp(2_000),
    )
    .expect("retry #2")
    {
        account.source.submit(effect);
    }
    account.until("#2 retried back to Sending in-place", |s, _| {
        s.moment(&second_moment_id).is_some_and(
            |m| matches!(&m.kind, MomentKind::Message(p) if p.receipt == Receipt::Sending),
        ) && fake.seen().iter().filter(|c| c.method == "conversation.send").count() == 3
    });
    rows.lock().expect("rows").push(json!({
        "conversation_id": NEW_DM,
        "message_id": "wire-second-2",
        "sender_id": "device-me",
        "encrypted_body": b"Second right away before #1 seals".to_vec(),
        "deleted": false,
        "created_at": 1_790_000_202,
        "receipts": [{ "device_id": "device-ana", "state": "delivered" }],
    }));
    let retry_op = fake
        .seen()
        .into_iter()
        .rfind(|c| c.method == "conversation.send")
        .and_then(|c| c.operation_id)
        .expect("retry op");
    fake.publish(
        "acct-main",
        "conversation.send.changed",
        json!({
            "operation_id": retry_op,
            "client_message_id": "cmi-start-3",
            "message_id": "wire-second-2",
            "conversation_id": NEW_DM,
            "delivery_state": "submitted",
            "deliveries": []
        }),
    );
    account.until("#2 settles to Delivered in-place", |s, _| {
        s.moment(&second_moment_id).is_some_and(
            |m| matches!(&m.kind, MomentKind::Message(p) if p.receipt == Receipt::Delivered),
        )
    });
    let final_bodies: Vec<&str> =
        account.store.context_moments(&new_ctx).filter_map(|m| account.store.body(&m.id)).collect();
    assert_eq!(
        final_bodies,
        ["First in new DM", "Second right away before #1 seals"],
        "strictly 2 unique bubbles in chronological order after start + immediate 2nd + fail + retry"
    );

    drop(account);
    fake.shutdown();
}

#[test]
fn matrix1_mutations_across_unsealed_race_and_steady_state_plus_prx_erase_and_failed_local_delete()
{
    let path = socket_path("m1-mutations-race");
    let hold_reads = Arc::new(AtomicBool::new(false));
    let journal: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let hold_bus = Arc::clone(&hold_reads);
    let journal_bus = Arc::clone(&journal);

    let fake = FakeBus::start(&path, move |method, _, body| match method {
        "mcp.approval.list" => Reply::Ok(json!({ "approvals": [], "next_cursor": null })),
        "conversation.send" => Reply::Ok(json!({
            "message_id": null,
            "client_message_id": "cmi-mut-1",
            "conversation_id": body["conversation_id"],
            "delivery_state": "pending",
            "deliveries": []
        })),
        "conversation.reply" => {
            journal_bus.lock().expect("journal").push(json!({
                "conversation_id": DM_ANA,
                "message_id": "wire-reply-1",
                "sender_id": "device-me",
                "encrypted_body": body["text"].as_str().unwrap_or_default().as_bytes().to_vec(),
                "deleted": false,
                "created_at": 1_790_000_410,
                "receipts": [{ "device_id": "device-ana", "state": "delivered" }],
            }));
            Reply::Ok(json!({
                "event_id": "wire-reply-1",
                "target_message_id": body["message_id"],
                "conversation_id": DM_ANA,
                "delivery_state": "submitted",
                "deliveries": []
            }))
        }
        "conversation.edit" => {
            if let Some(row) = journal_bus
                .lock()
                .expect("journal")
                .iter_mut()
                .find(|r| r["message_id"] == body["message_id"])
            {
                row["encrypted_body"] =
                    json!(body["text"].as_str().unwrap_or_default().as_bytes().to_vec());
                row["revision"] = json!(1);
            }
            Reply::Ok(json!({
                "event_id": "ev-edit-1",
                "target_message_id": body["message_id"],
                "conversation_id": DM_ANA,
                "delivery_state": "submitted",
                "deliveries": []
            }))
        }
        "conversation.react" => {
            if let Some(row) = journal_bus
                .lock()
                .expect("journal")
                .iter_mut()
                .find(|r| r["message_id"] == body["message_id"])
            {
                let remove = body["remove"].as_bool().unwrap_or(false);
                row["reactions"] = if remove {
                    json!([])
                } else {
                    json!([{
                        "token": body["token"],
                        "count": 1,
                        "actors": [{ "anchor": "cm-me", "ai_flag": false }]
                    }])
                };
            }
            Reply::Ok(json!({
                "event_id": "ev-react-1",
                "target_message_id": body["message_id"],
                "conversation_id": DM_ANA,
                "delivery_state": "submitted",
                "deliveries": []
            }))
        }
        "conversation.delete" => {
            if body["scope"] == "everyone"
                && let Some(row) = journal_bus
                    .lock()
                    .expect("journal")
                    .iter_mut()
                    .find(|r| r["message_id"] == body["message_id"])
            {
                row["deleted"] = json!(true);
            }
            Reply::Ok(json!({
                "event_id": "ev-del-1",
                "message_id": body["message_id"],
                "conversation_id": DM_ANA,
                "delivery_state": if body["scope"] == "local" { "local" } else { "submitted" },
                "deliveries": []
            }))
        }
        "message.read" if body["conversation_id"] == DM_ANA => {
            if hold_bus.load(Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            let rows = journal_bus.lock().expect("journal").clone();
            let mut page = ramflux_desktop_test::fake_read_model::page(DM_ANA, &rows, "device-me");
            if let Some(msgs) = page["messages"].as_array_mut() {
                for msg in msgs {
                    if msg["id"] == "wire-mut-1"
                        && let Some(orig) = rows.iter().find(|r| r["message_id"] == "wire-mut-1")
                    {
                        if let Some(rev) = orig.get("revision").and_then(Value::as_u64) {
                            msg["revision"] = json!(rev);
                            msg["edited"] = json!(rev > 0);
                        }
                        if let Some(reactions) = orig.get("reactions") {
                            msg["reactions"] = reactions.clone();
                        }
                    }
                }
            }
            Reply::Ok(page)
        }
        _ => fixture(method),
    });
    fake.enable_stream();
    let hub = hub(&path);
    let mut account = Fed::new(hub.account_source(AccountId::new("acct-main")));
    let ctx = ContextId::new(DM_ANA);
    account.until("ready & streaming", |s, _| {
        s.context(&ctx).is_some()
            && s.participant(&ParticipantId::new("principal-ana")).is_some()
            && s.devices().next().is_some()
            && fake.streaming("acct-main")
    });
    common::task_world::quiet_mark(&fake, &mut account);
    account.source.focus(Some(&ctx));

    // 1. Send message -> stays in `Receipt::Sending` before `send.changed`.
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::SendMessage {
            context_id: ctx.clone(),
            text: "Mutable message".to_owned(),
        }),
        Timestamp(1_000),
    )
    .expect("send")
    {
        account.source.submit(effect);
    }
    account.until("optimistic Sending bubble", |s, _| {
        s.context_moments(&ctx)
            .any(|m| matches!(&m.kind, MomentKind::Message(p) if p.receipt == Receipt::Sending))
    });
    let sending_moment = account
        .store
        .context_moments(&ctx)
        .find(|m| matches!(&m.kind, MomentKind::Message(p) if p.receipt == Receipt::Sending))
        .map(|m| m.id.clone())
        .expect("sending moment");

    // Negative controls on unsealed `Receipt::Sending` bubble: ALL 5 mutations MUST be refused!
    for illegal in [
        IntentKind::ReplyMessage { moment_id: sending_moment.clone(), text: "reply".to_owned() },
        IntentKind::EditMessage { moment_id: sending_moment.clone(), text: "edit".to_owned() },
        IntentKind::ReactMessage {
            moment_id: sending_moment.clone(),
            token: "\u{1f44d}".to_owned(),
            remove: false,
        },
        IntentKind::DeleteMessage { moment_id: sending_moment.clone(), scope: DeleteScope::Local },
        IntentKind::DeleteMessage {
            moment_id: sending_moment.clone(),
            scope: DeleteScope::Everyone,
        },
    ] {
        let res = handle_intent(&account.store, Intent::human(illegal), Timestamp(1_010));
        assert_eq!(
            res.expect_err("unsealed Sending bubble must refuse mutation"),
            IntentError::NotActionable(sending_moment.clone()),
            "unsealed Sending bubble must refuse mutation"
        );
    }

    // Also verify planner refuses an unlisted moment with localized `key::MESSAGE_NOT_READY`
    // rather than raw untranslated English!
    let mut tr = Translator::new(Scope::Account(AccountId::new("acct-main")), "s");
    let _ = tr.fetched(
        &Fetch::first(Paged::Conversations),
        &frames()["conversation.directory"],
        Timestamp(1),
    );
    let unlisted_plan = plan(
        Some(&AccountId::new("acct-main")),
        Effect::Call {
            method: methods::MESSAGE_EDIT.to_owned(),
            body: json!({ "context_id": DM_ANA, "moment_id": "msg:dm-ana:unlisted", "text": "x" }),
        },
        &tr,
    );
    assert!(
        matches!(unlisted_plan.plan, Plan::Refuse { ref message, .. } if message == key::MESSAGE_NOT_READY),
        "unlisted target refusal must use localized key::MESSAGE_NOT_READY, got: {:?}",
        unlisted_plan.plan
    );

    // 2. Race window right after `send.changed("submitted")` BEFORE `Fetch::Messages` completes:
    hold_reads.store(true, Ordering::SeqCst);
    journal.lock().expect("journal").push(json!({
        "conversation_id": DM_ANA,
        "message_id": "wire-mut-1",
        "sender_id": "device-me",
        "encrypted_body": b"Mutable message".to_vec(),
        "deleted": false,
        "created_at": 1_790_000_400,
        "revision": 0,
        "reactions": [],
        "receipts": [{ "device_id": "device-ana", "state": "delivered" }],
    }));
    let send_op = fake
        .seen()
        .into_iter()
        .rfind(|c| c.method == "conversation.send")
        .and_then(|c| c.operation_id)
        .expect("send op");
    fake.publish(
        "acct-main",
        "conversation.send.changed",
        json!({
            "operation_id": send_op,
            "client_message_id": "cmi-mut-1",
            "message_id": "wire-mut-1",
            "conversation_id": DM_ANA,
            "delivery_state": "submitted",
            "deliveries": []
        }),
    );
    account.until("moment upgraded to Sent immediately on send.changed", |s, _| {
        s.moment(&sending_moment).is_some_and(|m| {
            matches!(&m.kind, MomentKind::Message(p) if matches!(p.receipt, Receipt::Sent | Receipt::Delivered))
        })
    });

    // Immediately trigger `ReactMessage`, `ReplyMessage`, and `EditMessage` in the race window!
    for kind in [
        IntentKind::ReactMessage {
            moment_id: sending_moment.clone(),
            token: "\u{1f44d}".to_owned(),
            remove: false,
        },
        IntentKind::ReplyMessage {
            moment_id: sending_moment.clone(),
            text: "Reply right after seal".to_owned(),
        },
        IntentKind::EditMessage {
            moment_id: sending_moment.clone(),
            text: "Mutable message (edited)".to_owned(),
        },
    ] {
        for effect in handle_intent(&account.store, Intent::human(kind), Timestamp(1_200))
            .expect("race-window mutation allowed")
        {
            account.source.submit(effect);
        }
    }
    hold_reads.store(false, Ordering::SeqCst);

    account.until("react, reply, and edit all succeed against wire-mut-1", |s, _| {
        let seen = fake.seen();
        seen.iter().any(|c| {
            c.method == "conversation.react"
                && c.body["message_id"] == "wire-mut-1"
                && c.body["token"] == "\u{1f44d}"
                && c.body["remove"] == false
        }) && seen
            .iter()
            .any(|c| c.method == "conversation.reply" && c.body["message_id"] == "wire-mut-1")
            && seen
                .iter()
                .any(|c| c.method == "conversation.edit" && c.body["message_id"] == "wire-mut-1")
            && s.moment(&sending_moment).is_some_and(|m| {
                s.body(&m.id) == Some("Mutable message (edited)")
                    && matches!(
                        &m.kind,
                        MomentKind::Message(p)
                            if p.revision == 1
                                && p.reactions.len() == 1
                                && p.reactions[0].token == "\u{1f44d}"
                                && p.reactions[0].count == 1
                                && p.reactions[0].mine
                    )
            })
            && s.moment(&MomentId::new(format!("msg:{DM_ANA}:wire-reply-1"))).is_some()
    });

    // 3. Delete for everyone + PRX history erase (`in_progress -> failed_final -> Retry -> completed`).
    let confirmed_delete = Intent::human(IntentKind::DeleteMessage {
        moment_id: sending_moment.clone(),
        scope: DeleteScope::Everyone,
    })
    .confirmed_by_human(ConfirmationIssuer::new().issue_tap());
    for effect in handle_intent(&account.store, confirmed_delete, Timestamp(1_500))
        .expect("confirmed delete for everyone")
    {
        account.source.submit(effect);
    }
    account.until("deleted for everyone becomes tombstone", |s, _| {
        s.moment(&sending_moment)
            .is_some_and(|m| matches!(&m.kind, MomentKind::Message(p) if p.tombstone))
    });
    let first_delete_op = fake
        .seen()
        .into_iter()
        .find(|c| c.method == "conversation.delete" && c.body["scope"] == "everyone")
        .and_then(|c| c.operation_id)
        .expect("delete op");

    fake.publish(
        "acct-main",
        "prx.history.erase.changed",
        json!({ "conversation_id": DM_ANA, "state": "failed_final" }),
    );
    let erase_moment = MomentId::new(format!("msg:{DM_ANA}:prx-erase:"));
    account.until("PRX history erase failed_final notice", |s, _| {
        s.moment(&erase_moment).is_some_and(|m| {
            matches!(&m.kind, MomentKind::System(n) if n.text == ramflux_desktop_core::history_erase::FAILED)
        })
    });
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::RetryHistoryErase { moment_id: erase_moment.clone() }),
        Timestamp(1_600),
    )
    .expect("retry history erase")
    {
        account.source.submit(effect);
    }
    account.until("PRX history erase retried with identical operation_id", |_, _| {
        fake.seen()
            .into_iter()
            .filter(|c| c.method == "conversation.delete" && c.body["scope"] == "everyone")
            .count()
            == 2
    });
    let delete_ops: Vec<_> = fake
        .seen()
        .into_iter()
        .filter(|c| c.method == "conversation.delete" && c.body["scope"] == "everyone")
        .map(|c| c.operation_id)
        .collect();
    assert_eq!(delete_ops[0], Some(first_delete_op.clone()));
    assert_eq!(delete_ops[1], Some(first_delete_op), "PRX erase retry MUST reuse identical key");

    // 4. Local-only failed text bubble (`Delete for me` / `DeleteScope::Local` on `Receipt::Failed`):
    // Send another message, fail it via `send.changed("failed")` (never stored in daemon journal),
    // verify `DeleteScope::Everyone` is refused (`NotActionable`), while `DeleteScope::Local`
    // succeeds cleanly via `Plan::Local` -> `MomentRemoved`!
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::SendMessage {
            context_id: ctx.clone(),
            text: "Will fail before journal".to_owned(),
        }),
        Timestamp(2_000),
    )
    .expect("send failing msg")
    {
        account.source.submit(effect);
    }
    account.until("2nd sending bubble", |s, _| {
        s.context_moments(&ctx).any(|m| {
            s.body(&m.id) == Some("Will fail before journal")
                && matches!(&m.kind, MomentKind::Message(p) if p.receipt == Receipt::Sending)
        })
    });
    let fail_op = fake
        .seen()
        .into_iter()
        .rfind(|c| c.method == "conversation.send")
        .and_then(|c| c.operation_id)
        .expect("fail op");
    fake.publish(
        "acct-main",
        "conversation.send.changed",
        json!({
            "operation_id": fail_op,
            "client_message_id": "cmi-mut-1",
            "message_id": null,
            "conversation_id": DM_ANA,
            "delivery_state": "failed",
            "error_code": "expired",
            "deliveries": []
        }),
    );
    account.until("bubble enters Receipt::Failed", |s, _| {
        s.context_moments(&ctx).any(|m| {
            s.body(&m.id) == Some("Will fail before journal")
                && matches!(&m.kind, MomentKind::Message(p) if matches!(p.receipt, Receipt::Failed { .. }))
        })
    });
    let failed_moment = account
        .store
        .context_moments(&ctx)
        .find(|m| account.store.body(&m.id) == Some("Will fail before journal"))
        .map(|m| m.id.clone())
        .expect("failed moment");

    // Negative control: `Delete for everyone` on `Receipt::Failed` MUST be refused!
    assert_eq!(
        handle_intent(
            &account.store,
            Intent::human(IntentKind::DeleteMessage {
                moment_id: failed_moment.clone(),
                scope: DeleteScope::Everyone,
            }),
            Timestamp(2_100),
        )
        .expect_err("DeleteScope::Everyone on Failed bubble must be refused"),
        IntentError::NotActionable(failed_moment.clone())
    );

    // Positive: `Delete for me` (`DeleteScope::Local`) on `Receipt::Failed` removes the bubble cleanly!
    let dismiss_failed = Intent::human(IntentKind::DeleteMessage {
        moment_id: failed_moment.clone(),
        scope: DeleteScope::Local,
    })
    .confirmed_by_human(ConfirmationIssuer::new().issue_tap());
    for effect in handle_intent(&account.store, dismiss_failed, Timestamp(2_110))
        .expect("local delete failed")
    {
        account.source.submit(effect);
    }
    account.until("failed local bubble removed cleanly", |s, _| s.moment(&failed_moment).is_none());

    drop(account);
    fake.shutdown();
}

// ============================================================================
// MATRIX 2: Attachments & Multimedia
// ============================================================================

#[test]
fn matrix2_media_sent_reconciles_out_of_order_wire_id_and_seeds_target_plus_multimedia_lifecycle() {
    // Part A: `Translator::media_sent` wire ID reconciliation (`MomentRemoved` deduplication
    // when `Fetch::Messages` arrived out-of-order ahead of `media_sent` + immediate
    // `message_targets` seeding so Reply/React/Delete work before the next `Fetch::Messages`!).
    let mut tr = Translator::new(Scope::Account(AccountId::new("acct-main")), "s");
    let ctx = ContextId::new(DM_ANA);
    let tmp_dir = socket_path("m2-files").with_extension("files");
    std::fs::create_dir_all(&tmp_dir).expect("files dir");
    let png_path = tmp_dir.join("shot.png");
    let jpg_path = tmp_dir.join("photo.jpg");
    let mp4_path = tmp_dir.join("clip.mp4");
    let pdf_path = tmp_dir.join("spec.pdf");
    std::fs::write(&png_path, minimal_valid_png()).expect("write png");
    std::fs::write(&jpg_path, minimal_valid_jpeg()).expect("write jpg");
    std::fs::write(&mp4_path, minimal_valid_mp4()).expect("write mp4");
    std::fs::write(&pdf_path, minimal_valid_pdf()).expect("write pdf");

    let job = SendJob {
        message: "desk-media-local-1".to_owned(),
        context: ctx.clone(),
        group: None,
        items: vec![SendItem {
            object: object_id("desk-media-local-1", 0),
            source: png_path.clone(),
            name: "shot.png".to_owned(),
            mime: "image/png".to_owned(),
            size: std::fs::metadata(&png_path).expect("meta").len(),
            kind: ramflux_desktop_core::MediaKind::Image,
            prebaked: None,
        }],
        caption: "Caption with \u{1f4f7}".to_owned(),
        mentions: Vec::new(),
        as_media: true,
        operation: "desk-media-op-1".to_owned(),
        voice_note: None,
        started_direct: None,
    };

    let mut store = Store::new();
    let mut seq = 0_u64;
    for fetch in [
        Fetch::NodeList,
        Fetch::AccountStatus(AccountId::new("acct-main")),
        Fetch::DeviceList,
        Fetch::first(Paged::Identities),
        Fetch::ContactList,
        Fetch::first(Paged::Groups),
        Fetch::first(Paged::Conversations),
    ] {
        let m = fetch.request(Some("acct-main")).method;
        let out = tr.fetched(&fetch, &frames()[&m], Timestamp(100));
        apply_all(&mut store, &mut seq, Timestamp(100), out.events);
    }

    // Simulate out-of-order `Fetch::Messages` arriving with `wire-media-9` BEFORE `media_sent`
    // bound `desk-media-local-1` (e.g. after reconnect when `sending` did not hold it yet),
    // alongside the local `msg:dm-ana:desk-media-local-1` moment from `media_sending`.
    let ooo_read = tr.fetched(
        &Fetch::Messages(ctx.clone()),
        &json!({
            "schema": "ramflux.message.read_model.v1",
            "conversation_id": DM_ANA,
            "messages": [{
                "id": "wire-media-9",
                "conversation_id": DM_ANA,
                "author": { "account_anchor": "commit-me", "device_id": "device-me", "device_epoch": 0 },
                "hlc_ms": 210_000,
                "journal_sequence": 9,
                "is_own": true,
                "state": "content",
                "kind": "message",
                "text": "Caption with \u{1f4f7}",
                "revision": 0,
                "reactions": [],
                "receipts": []
            }],
            "next_before": null,
            "snapshot_sequence": 9
        }),
        Timestamp(190),
    );
    apply_all(&mut store, &mut seq, Timestamp(190), ooo_read.events);
    let staged = tr.media_sending(&job, Timestamp(200));
    apply_all(&mut store, &mut seq, Timestamp(200), staged);
    assert!(
        store.moment(&MomentId::new("msg:dm-ana:wire-media-9")).is_some(),
        "pre-reconcile out-of-order wire moment existed"
    );

    // Now `media_sent` arrives with `message_id: "wire-media-9"`!
    let sent_events = tr.media_sent(
        &job,
        &json!({
            "client_message_id": "cmi-media-9",
            "message_id": "wire-media-9",
            "delivery_state": "submitted",
            "deliveries": []
        }),
        Timestamp(220),
    );
    assert!(
        sent_events.iter().any(|e| matches!(
            e,
            DomainEvent::MomentRemoved { moment_id }
                if *moment_id == MomentId::new("msg:dm-ana:wire-media-9")
        )),
        "media_sent MUST emit MomentRemoved for out-of-order wire duplicate: {sent_events:?}"
    );
    apply_all(&mut store, &mut seq, Timestamp(220), sent_events);

    let canonical_media_moment = MomentId::new("msg:dm-ana:desk-media-local-1");
    assert!(store.moment(&MomentId::new("msg:dm-ana:wire-media-9")).is_none());
    assert!(store.moment(&canonical_media_moment).is_some());

    // Immediately reply/react/delete BEFORE the next `Fetch::Messages` — `message_targets` MUST be seeded!
    for method in [methods::MESSAGE_REPLY, methods::MESSAGE_REACT, methods::MESSAGE_DELETE] {
        let planned = plan(
            Some(&AccountId::new("acct-main")),
            Effect::Call {
                method: method.to_owned(),
                body: json!({
                    "context_id": DM_ANA,
                    "moment_id": canonical_media_moment,
                    "text": "immediate reply",
                    "token": "\u{1f44d}",
                    "remove": false,
                    "scope": "everyone",
                }),
            },
            &tr,
        );
        match planned.plan {
            Plan::Call { request, .. } => {
                assert_eq!(
                    request.wire_body()["message_id"],
                    "wire-media-9",
                    "{method} on sent media bubble must immediately resolve wire-media-9"
                );
            }
            other => panic!("expected Plan::Call for {method}, got {other:?}"),
        }
    }

    // Part B: End-to-end PNG + JPEG + MP4 + PDF + caption + mid-upload cancel + failed retry +
    // focus switch during transfer + outbox persistence across SdkHub restart!
    let bus_path = socket_path("m2-e2e-multimedia");
    let fail_send = Arc::new(AtomicBool::new(true));
    let hold_chunk = Arc::new(AtomicBool::new(false));
    let fail_bus = Arc::clone(&fail_send);
    let hold_bus = Arc::clone(&hold_chunk);

    let fake = FakeBus::start(&bus_path, move |method, _, body| match method {
        "attachment.enable" => Reply::Ok(json!({ "enabled": true })),
        "attachment.transfer.list" => Reply::Ok(json!({ "transfers": [] })),
        "attachment.prepare.begin" => Reply::Ok(json!({
            "prepare_id": format!("prep-{}", body["operation_id"].as_str().unwrap_or("x")),
            "state": "accepting",
            "max_chunk": 65_536
        })),
        "attachment.prepare.chunk" => {
            if hold_bus.load(Ordering::SeqCst) {
                Reply::Slow(std::time::Duration::from_millis(500), json!({ "accepted": true }))
            } else {
                Reply::Ok(json!({ "accepted": true }))
            }
        }
        "attachment.prepare.finish" => Reply::Ok(json!({ "ready": true })),
        "attachment.prepare.cancel" => Reply::Ok(json!({ "cancelled": true })),
        "conversation.send" => {
            if fail_bus.load(Ordering::SeqCst) {
                Reply::Error("NetworkingPending", "relay unreachable".to_owned())
            } else {
                Reply::Ok(json!({
                    "message_id": "wire-media-ok",
                    "client_message_id": "cmi-media-ok",
                    "conversation_id": body["conversation_id"],
                    "delivery_state": "submitted",
                    "deliveries": []
                }))
            }
        }
        _ => fixture(method),
    });
    fake.enable_stream();
    let cfg = config(&bus_path);
    let hub1 = ramflux_desktop_sdk::SdkHub::start(cfg.clone()).expect("hub1");
    let mut account = Fed::new(hub1.account_source(AccountId::new("acct-main")));
    account.until("ready", |s, _| {
        s.context(&ctx).is_some()
            && s.participant(&ParticipantId::new("principal-ana")).is_some()
            && s.devices().next().is_some()
    });
    common::task_world::quiet_mark(&fake, &mut account);
    account.source.focus(Some(&ctx));

    // 1. Send album (PNG + JPEG + MP4) WITH text caption while `fail_send == true`:
    // switch focus mid-transfer (`None` -> `Some(&ctx)`), verify failed upload enters
    // `TransferState::Failed`, then retry (`RetryTransfer`) with `fail_send == false` ->
    // zero duplicate bubble, zero orphan row, MP4 is playable (`openable() == true`)!
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::AttachMedia {
            context_id: ctx.clone(),
            paths: vec![
                png_path.to_string_lossy().into_owned(),
                jpg_path.to_string_lossy().into_owned(),
                mp4_path.to_string_lossy().into_owned(),
            ],
            caption: "Album caption \u{1f3ac}".to_owned(),
            mentions: Vec::new(),
        }),
        Timestamp(300),
    )
    .expect("attach album")
    {
        account.source.submit(effect);
    }
    // Switch tab/focus away and back during transfer!
    account.source.focus(None);
    account.settle(20);
    account.source.focus(Some(&ctx));

    account.until("album upload fails first attempt", |s, _| {
        s.objects().filter(|o| matches!(o.transfer, TransferState::Failed { .. })).count() == 3
    });
    let album_moments_before_retry: Vec<MomentId> = account
        .store
        .context_moments(&ctx)
        .filter(|m| account.store.body(&m.id) == Some("Album caption \u{1f3ac}"))
        .map(|m| m.id.clone())
        .collect();
    assert_eq!(album_moments_before_retry.len(), 1, "strictly 1 album bubble on failed upload");

    let first_obj_id = account
        .store
        .objects()
        .find(|o| matches!(o.transfer, TransferState::Failed { .. }))
        .map(|o| o.id.clone())
        .expect("failed object");

    // Retry failed upload -> must reuse the same bubble & objects with zero duplicates!
    fail_send.store(false, Ordering::SeqCst);
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::RetryTransfer { object_id: first_obj_id }),
        Timestamp(400),
    )
    .expect("retry album transfer")
    {
        account.source.submit(effect);
    }
    account.until("album retry completes", |s, _| {
        s.objects().filter(|o| o.transfer == TransferState::Complete).count() == 3
    });
    let album_moments_after_retry: Vec<MomentId> = account
        .store
        .context_moments(&ctx)
        .filter(|m| account.store.body(&m.id) == Some("Album caption \u{1f3ac}"))
        .map(|m| m.id.clone())
        .collect();
    assert_eq!(
        album_moments_after_retry, album_moments_before_retry,
        "failed upload retry MUST reuse existing moment in-place with zero duplicate/orphan row"
    );
    let mp4_obj = account
        .store
        .objects()
        .find(|o| o.name.as_deref() == Some("clip.mp4"))
        .expect("mp4 object");
    assert!(mp4_obj.playable && mp4_obj.openable(), "MP4 must be verified playable & openable");

    // 2. PDF document send (`AttachObject`) -> `Complete` and `safe_open: true`!
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::AttachObject {
            context_id: ctx.clone(),
            path: pdf_path.to_string_lossy().into_owned(),
        }),
        Timestamp(500),
    )
    .expect("attach pdf")
    {
        account.source.submit(effect);
    }
    account.until("PDF send completes", |s, _| {
        s.objects()
            .any(|o| o.name.as_deref() == Some("spec.pdf") && o.transfer == TransferState::Complete)
    });
    let pdf_obj = account
        .store
        .objects()
        .find(|o| o.name.as_deref() == Some("spec.pdf"))
        .expect("pdf object");
    assert_eq!(pdf_obj.direction, Direction::Outbound);
    assert!(pdf_obj.openable(), "completed PDF document must be safe-openable");
    assert!(
        account.store.context_moments(&ctx).any(|m| {
            matches!(
                &m.kind,
                MomentKind::Message(p)
                    if p.attachment.as_ref() == Some(&pdf_obj.id)
                        && p.media.len() == 1
                        && p.media[0].object_id == pdf_obj.id
                        && p.media[0].name == "spec.pdf"
            )
        }),
        "single-file PDF attachment in DM must populate both MessagePayload.attachment and MessagePayload.media"
    );
    let cached_pdf_path = pdf_obj.local_path.clone().expect("local cached pdf copy");
    assert!(std::path::Path::new(&cached_pdf_path).exists(), "private media cache copy exists");

    // 3. Mid-upload cancel (`CancelTransfer`): hold chunk upload, cancel mid-flight ->
    // staging stops and moment is removed cleanly!
    hold_chunk.store(true, Ordering::SeqCst);
    let cancel_png = tmp_dir.join("cancel-me.png");
    std::fs::write(&cancel_png, minimal_valid_png()).expect("write cancel png");
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::AttachObject {
            context_id: ctx.clone(),
            path: cancel_png.to_string_lossy().into_owned(),
        }),
        Timestamp(600),
    )
    .expect("attach cancel png")
    {
        account.source.submit(effect);
    }
    account.until("cancel-me.png is under way", |s, _| {
        s.objects().any(|o| o.name.as_deref() == Some("cancel-me.png") && o.transfer.is_under_way())
    });
    let cancel_obj_id = account
        .store
        .objects()
        .find(|o| o.name.as_deref() == Some("cancel-me.png"))
        .map(|o| o.id.clone())
        .expect("cancel obj");
    let confirmed_cancel =
        Intent::human(IntentKind::CancelTransfer { object_id: cancel_obj_id.clone() })
            .confirmed_by_human(ConfirmationIssuer::new().issue_tap());
    for effect in
        handle_intent(&account.store, confirmed_cancel, Timestamp(610)).expect("cancel upload")
    {
        account.source.submit(effect);
    }
    account.until("mid-upload cancel settles cleanly", |s, _| {
        s.object(&cancel_obj_id).is_none_or(|o| {
            matches!(
                &o.transfer,
                TransferState::Removed
                    | TransferState::Deleting
                    | TransferState::NotDeleted { .. }
                    | TransferState::Failed { .. }
            ) && !o.transfer.is_under_way()
        })
    });
    hold_chunk.store(false, Ordering::SeqCst);

    // 4. Outbox / private cache persistence across restart:
    // Drop `account` + `hub1`, verify private cached file still persists on disk, and start `hub2`!
    drop(account);
    drop(hub1);
    assert!(
        std::path::Path::new(&cached_pdf_path).exists(),
        "downloaded/sent private media cache persists across hub restart"
    );
    let hub2 = ramflux_desktop_sdk::SdkHub::start(cfg).expect("hub2");
    let mut account2 = Fed::new(hub2.account_source(AccountId::new("acct-main")));
    account2.until("restarted hub attaches cleanly", |s, _| s.context(&ctx).is_some());
    drop(account2);
    drop(hub2);
    fake.shutdown();
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

// ============================================================================
// MATRIX 3: MLS Large Group Full Matrix (Store + Translator)
// ============================================================================

fn mls_summary(
    group_id: &str,
    last_log_seq: u64,
    read_log_seq: u64,
    unread: u32,
) -> MlsGroupSummary {
    MlsGroupSummary {
        group_id: group_id.to_owned(),
        name: "Core Eng".to_owned(),
        description: String::new(),
        tier: 1000,
        members: 3,
        leaves: 0,
        agents: 1,
        approval: false,
        my_role: MlsRole::Owner,
        host_node: "vd2-rf.sylvode.org:8443".to_owned(),
        push: mls::PushSetting::All,
        catch_up: None,
        privacy_delay: mls::PrivacyDelay::None,
        quota_post: None,
        quota_commit: None,
        last_log_seq,
        warnings: Vec::new(),
        last_activity_at: None,
        unread,
        unread_mentions: 0,
        read_log_seq,
        last_post: None,
        dissolved: false,
        dissolved_at_log_seq: None,
        owner: None,
        closer_unverified: false,
        avatar: None,
        pending_requests: None,
        head_commit_log_seq: None,
        roster_ready: true,
        readiness: None,
        archived: false,
        hidden: false,
        pinned: false,
        pin_order: None,
    }
}

fn mls_text_post(
    log_seq: Option<u64>,
    post_id: &str,
    text: &str,
    is_me: bool,
    at: Option<Timestamp>,
) -> Post {
    Post {
        log_seq,
        post_id: post_id.to_owned(),
        author: Some(Author {
            anchor: if is_me { "anchor-me".to_owned() } else { "anchor-bob".to_owned() },
            display: Some(if is_me { "Me".to_owned() } else { "Bob".to_owned() }),
            ai_flag: false,
            is_me,
        }),
        appended_at: at,
        kind: PostKind::Text,
        body: PostBody::Text(text.to_owned()),
        reply_to: None,
        mentions: Vec::new(),
        state: if log_seq.is_some() { PostState::Sent } else { PostState::Pending },
        send: if log_seq.is_some() {
            None
        } else {
            Some(SendState::Queued(QueueReason::FetchingTokens))
        },
        revision: 0,
        edited_at: None,
        reactions: Vec::new(),
        surface_ref: None,
        surface_id: None,
    }
}

#[test]
fn matrix3_mls_five_message_burst_mutations_zero_1970_and_monotonic_read_seq() {
    let mut store = Store::new();
    let mut seq = 0_u64;
    let gid = "g-matrix3";
    let gctx = mls::context_id(gid);
    let now = Timestamp(1_766_600_000_000);

    // 1. Newly created empty group (`last_activity_at: None`) -> zero 1970 timestamp!
    apply_all(
        &mut store,
        &mut seq,
        now,
        vec![
            DomainEvent::MlsGroupsListed {
                rows: vec![mls_summary(gid, 0, 0, 0)],
                cursor: None,
                first_page: true,
            },
            DomainEvent::MlsHistoryPage {
                group_id: gid.to_owned(),
                direction: HistoryDirection::Newest,
                posts: Vec::new(),
                floor_log_seq: Some(1),
                last_log_seq: 0,
                more: false,
            },
        ],
    );
    assert_eq!(store.context(&gctx).and_then(|c| c.last_activity), None);

    // 2. 5-message `group.send` burst (including identical text on #2 and #4!)
    // interleaved across `group.event` `Post`, `MlsSendOutcome(Queued)`, `MlsSendOutcome(Sent)`,
    // and `MlsHistoryPage(Newest)`!
    let burst = [
        ("loc-1", "post-1", 1_u64, "MLS burst #1"),
        ("loc-2", "post-2", 2_u64, "identical-burst-text"),
        ("loc-3", "post-3", 3_u64, "MLS burst #3 \u{4f60}\u{597d} \u{1f680}"),
        ("loc-4", "post-4", 4_u64, "identical-burst-text"),
        ("loc-5", "post-5", 5_u64, "MLS burst #5"),
    ];
    for (i, (loc, _, _, txt)) in burst.iter().enumerate() {
        let started = DomainEvent::mls_started(
            methods::MLS_GROUP_SEND,
            &json!({ "group_id": gid, "local_id": loc, "text": txt }),
        )
        .expect("mls_started");
        apply_all(&mut store, &mut seq, Timestamp(now.0 + (i as i64) * 10), vec![started]);
    }
    assert_eq!(
        store.context_moments(&gctx).filter(|m| matches!(m.kind, MomentKind::Message(_))).count(),
        5,
        "5 optimistic Submitting bubbles shown immediately"
    );

    // Interleave:
    // - `group.event` `Post` arrives FIRST for #3 and #2 (before `MlsSendOutcome`!)
    // - `MlsSendOutcome(Queued)` arrives for #2 AFTER #2 is already in `tl.posted` (must NOT leave duplicate in `tl.own`!)
    // - `MlsSendOutcome(Sent)` arrives for #1, #4, #5 out-of-order
    // - `MlsHistoryPage` arrives with all 5 posts + a pending unsealed post with `appended_at: Some(Timestamp(0))`!
    let mut p3 = mls_text_post(Some(3), "post-3", burst[2].3, true, Some(Timestamp(now.0 + 30)));
    p3.reactions.push(MlsReaction {
        token: "\u{1f525}".to_owned(),
        count: 1,
        mine: false,
        by: vec![OpaqueId::new("anchor-bob")],
    });
    let p2 = mls_text_post(Some(2), "post-2", burst[1].3, true, Some(Timestamp(now.0 + 20)));
    apply_all(
        &mut store,
        &mut seq,
        Timestamp(now.0 + 100),
        vec![
            DomainEvent::MlsGroupEvent {
                seq: 101,
                group_id: gid.to_owned(),
                log_seq: Some(3),
                kind: GroupEventKind::Post(Box::new(p3.clone())),
            },
            DomainEvent::MlsGroupEvent {
                seq: 102,
                group_id: gid.to_owned(),
                log_seq: Some(2),
                kind: GroupEventKind::Post(Box::new(p2.clone())),
            },
            // Late Queued outcome for already-posted #2 + late Sent outcome for already-posted #3
            // (must NOT spawn duplicate AND must NOT wipe #3's server reaction!).
            DomainEvent::MlsSendOutcome {
                group_id: gid.to_owned(),
                local_id: "loc-2".to_owned(),
                post_id: Some("post-2".to_owned()),
                state: SendState::Queued(QueueReason::FetchingTokens),
            },
            DomainEvent::MlsSendOutcome {
                group_id: gid.to_owned(),
                local_id: "loc-3".to_owned(),
                post_id: Some("post-3".to_owned()),
                state: SendState::Sent { log_seq: 3 },
            },
            DomainEvent::MlsSendOutcome {
                group_id: gid.to_owned(),
                local_id: "loc-5".to_owned(),
                post_id: Some("post-5".to_owned()),
                state: SendState::Sent { log_seq: 5 },
            },
            DomainEvent::MlsSendOutcome {
                group_id: gid.to_owned(),
                local_id: "loc-1".to_owned(),
                post_id: Some("post-1".to_owned()),
                state: SendState::Sent { log_seq: 1 },
            },
            DomainEvent::MlsSendOutcome {
                group_id: gid.to_owned(),
                local_id: "loc-4".to_owned(),
                post_id: Some("post-4".to_owned()),
                state: SendState::Sent { log_seq: 4 },
            },
        ],
    );

    let msg_moments: Vec<_> =
        store.context_moments(&gctx).filter(|m| matches!(m.kind, MomentKind::Message(_))).collect();
    assert_eq!(msg_moments.len(), 5, "zero duplicate bubbles across 5-message MLS burst");
    let bodies: Vec<&str> = msg_moments.iter().filter_map(|m| store.body(&m.id)).collect();
    assert_eq!(
        bodies,
        burst.iter().map(|b| b.3).collect::<Vec<_>>(),
        "deterministic log_seq 1..=5 ordering preserved across out-of-order burst settlement"
    );
    // Verify #3 kept its server reaction (not wiped by late `MlsSendOutcome(Sent)`!)
    let m3 = store.moment(&MomentId::new(format!("mls:{gid}:3"))).expect("m3");
    assert!(
        matches!(&m3.kind, MomentKind::Message(p) if p.reactions.len() == 1 && p.reactions[0].token == "\u{1f525}"),
        "late MlsSendOutcome must not overwrite server post reactions: {:?}",
        m3.kind
    );

    // 3. MLS Reply, Text Edit (`revision > 0`), Text React (idempotent across `MlsReactOutcome` +
    // `GroupEventKind::Reaction`), and Delete (`MlsServiceLine::Deleted`), PLUS pending post with
    // `appended_at: Some(Timestamp(0))` never getting `Timestamp(0)`!
    let mut reply_post = mls_text_post(
        Some(6),
        "post-6-reply",
        "Replying to #1",
        false,
        Some(Timestamp(now.0 + 200)),
    );
    reply_post.reply_to = Some("post-1".to_owned());
    let pending_unsealed =
        mls_text_post(None, "post-7-pending", "Unsealed queued post", true, Some(Timestamp(0)));

    apply_all(
        &mut store,
        &mut seq,
        Timestamp(now.0 + 200),
        vec![
            DomainEvent::MlsGroupEvent {
                seq: 103,
                group_id: gid.to_owned(),
                log_seq: Some(6),
                kind: GroupEventKind::Post(Box::new(reply_post)),
            },
            DomainEvent::MlsHistoryPage {
                group_id: gid.to_owned(),
                direction: HistoryDirection::After(5),
                posts: vec![pending_unsealed],
                floor_log_seq: Some(1),
                last_log_seq: 6,
                more: false,
            },
            // Edit post-1 via `MlsEditOutcome(Committed)` BEFORE `GroupEventKind::PostEdited`!
            DomainEvent::MlsEditOutcome {
                group_id: gid.to_owned(),
                post_id: "post-1".to_owned(),
                text: Some("MLS burst #1 (edited)".to_owned()),
                result: EditResult::Committed {
                    log_seq: 7,
                    revision: 1,
                    edited_at: Some(Timestamp(now.0 + 210)),
                },
            },
            // React to post-1 via BOTH `MlsReactOutcome(Committed)` AND `GroupEventKind::Reaction` ->
            // idempotent count MUST be 1, NOT 2!
            DomainEvent::MlsReactOutcome {
                group_id: gid.to_owned(),
                post_id: "post-1".to_owned(),
                token: "\u{1f44d}".to_owned(),
                remove: false,
                result: ReactResult::Committed { log_seq: 8 },
            },
            DomainEvent::MlsGroupEvent {
                seq: 104,
                group_id: gid.to_owned(),
                log_seq: Some(8),
                kind: GroupEventKind::Reaction {
                    post_id: "post-1".to_owned(),
                    token: "\u{1f44d}".to_owned(),
                    remove: false,
                    by: Some(OpaqueId::new("anchor-me")),
                    is_me: true,
                    log_seq: Some(8),
                    reactions: Some(vec![MlsReaction {
                        token: "\u{1f44d}".to_owned(),
                        count: 1,
                        mine: true,
                        by: vec![OpaqueId::new("anchor-me")],
                    }]),
                },
            },
        ],
    );

    let m6 = store.moment(&MomentId::new(format!("mls:{gid}:6"))).expect("m6 reply");
    assert!(
        matches!(&m6.kind, MomentKind::Message(p) if p.reply_to.as_ref().map(|r| r.message_id.as_str()) == Some(&format!("mls:{gid}:1"))),
        "MLS reply resolves target moment id"
    );
    let m1 = store.moment(&MomentId::new(format!("mls:{gid}:1"))).expect("m1 edited+reacted");
    assert_eq!(store.body(&m1.id), Some("MLS burst #1 (edited)"));
    match &m1.kind {
        MomentKind::Message(p) => {
            assert_eq!(p.revision, 1, "MLS text post projection MUST carry revision > 0");
            assert_eq!(p.reactions.len(), 1, "MLS text post projection MUST carry reactions");
            assert_eq!(p.reactions[0].token, "\u{1f44d}");
            assert_eq!(
                p.reactions[0].count, 1,
                "overlapping MlsReactOutcome + GroupEventKind::Reaction must stay idempotent at 1"
            );
            assert!(p.reactions[0].mine);
        }
        other => panic!("expected message: {other:?}"),
    }

    // Pending unsealed post with `appended_at: Some(Timestamp(0))` MUST use clock, never `Timestamp(0)`!
    let m7 =
        store.moment(&MomentId::new(format!("mls:{gid}:p:post-7-pending"))).expect("m7 pending");
    assert!(m7.at.0 > 0, "pending unsealed post must never carry 1970 Timestamp(0): {:?}", m7.at);

    // Toggle remove reaction on post-1, and delete post-5 -> tombstone service line!
    apply_all(
        &mut store,
        &mut seq,
        Timestamp(now.0 + 250),
        vec![
            DomainEvent::MlsGroupEvent {
                seq: 105,
                group_id: gid.to_owned(),
                log_seq: Some(9),
                kind: GroupEventKind::Reaction {
                    post_id: "post-1".to_owned(),
                    token: "\u{1f44d}".to_owned(),
                    remove: true,
                    by: Some(OpaqueId::new("anchor-me")),
                    is_me: true,
                    log_seq: Some(9),
                    reactions: Some(Vec::new()),
                },
            },
            DomainEvent::MlsGroupEvent {
                seq: 106,
                group_id: gid.to_owned(),
                log_seq: Some(10),
                kind: GroupEventKind::PostDeleted {
                    post_id: "post-5".to_owned(),
                    post_log_seq: Some(5),
                    log_seq: Some(10),
                },
            },
        ],
    );
    let m1_after_unreact = store.moment(&MomentId::new(format!("mls:{gid}:1"))).expect("m1");
    assert!(
        matches!(&m1_after_unreact.kind, MomentKind::Message(p) if p.reactions.is_empty()),
        "removing reaction clears chip"
    );
    let m5_deleted = store.moment(&MomentId::new(format!("mls:{gid}:5"))).expect("m5 tombstone");
    assert!(
        matches!(&m5_deleted.kind, MomentKind::MlsService(mls::MlsServiceLine::Deleted)),
        "deleted MLS post becomes Deleted service line"
    );

    // 4. Monotonic `read_log_seq` & zero unread bounce-back:
    // Confirm `read_log_seq = 10, unread = 0`, then feed a stale `group.list` row claiming
    // `read_log_seq: 2, last_log_seq: 10, unread: 8` AND another stale row claiming
    // `read_log_seq: 2, last_log_seq: 11, unread: 9`!
    apply_all(
        &mut store,
        &mut seq,
        Timestamp(now.0 + 300),
        vec![
            DomainEvent::MlsMarkedRead {
                group_id: gid.to_owned(),
                read_log_seq: 10,
                unread: 0,
                unread_mentions: 0,
            },
            DomainEvent::MlsGroupsListed {
                rows: vec![mls_summary(gid, 10, 2, 8)],
                cursor: None,
                first_page: true,
            },
        ],
    );
    let g_after_stale = store.mls_group(gid).expect("group");
    assert_eq!(g_after_stale.read_log_seq, 10, "read_log_seq must stay strictly monotonic");
    assert_eq!(g_after_stale.unread, 0, "stale group.list must NEVER bounce unread badge back");

    apply_all(
        &mut store,
        &mut seq,
        Timestamp(now.0 + 310),
        vec![DomainEvent::MlsGroupsListed {
            rows: vec![mls_summary(gid, 11, 2, 9)],
            cursor: None,
            first_page: true,
        }],
    );
    let g_after_new = store.mls_group(gid).expect("group");
    assert_eq!(g_after_new.read_log_seq, 10);
    assert_eq!(
        g_after_new.unread, 1,
        "when 1 post arrived after confirmed read_log_seq=10, stale unread=9 is capped to 1"
    );
}

// ============================================================================
// MATRIX 4: Agents, Multi-Agent & Supervised Tool Approval Cards
// ============================================================================

#[test]
fn matrix4_agent_progress_opaque_task_id_and_supervised_approvals_zero_ghost_cards() {
    let mut tr = Translator::new(Scope::Account(AccountId::new("acct-main")), "s");
    let mut store = Store::new();
    let mut seq = 0_u64;
    let now = Timestamp(1_790_000_000_000);

    for fetch in [
        Fetch::AccountStatus(AccountId::new("acct-main")),
        Fetch::ContactList,
        Fetch::first(Paged::Identities),
        Fetch::first(Paged::Conversations),
    ] {
        let m = fetch.request(Some("acct-main")).method;
        let out = tr.fetched(&fetch, &frames()[&m], now);
        apply_all(&mut store, &mut seq, now, out.events);
    }

    // Upsert an AI agent participant in `dm-ana` so we test 1:1 Agent DM progress & multi-turn!
    let agent_pid = ParticipantId::new("principal-ana");
    if let Some(mut p) = store.participant(&agent_pid).cloned() {
        p.kind = ParticipantKind::Agent;
        p.ai_flag = true;
        apply_all(&mut store, &mut seq, now, vec![DomainEvent::ParticipantUpserted(p)]);
    }
    let dm_ctx = ContextId::new(DM_ANA);

    // 1. Live `agent.progress` stream frames with opaque `task_id` (`"turn_9.web.search-2"`)
    // and format-char-contaminated `tool` (`"web.search\u{202e}\u{200b}"`)!
    let p1 = tr.streamed(
        "agent.progress",
        &json!({
            "conversation_id": DM_ANA,
            "agent": "principal-ana",
            "run_id": "run-77",
            "idx": 2,
            "kind": "tool",
            "tool": "web.search\u{202e}\u{200b}",
            "task_id": "turn_9.web.search-2",
            "turn_id": "turn_9"
        }),
        Frame { seq: Some(20), at: Some(1_790_000_000) },
        now,
    );
    apply_all(&mut store, &mut seq, now, p1.events);

    let live = store.live_agent_progress(&dm_ctx, now).expect("live agent progress");
    assert_eq!(
        live.task_id.as_deref(),
        Some("turn_9.web.search-2"),
        "opaque task_id (<turn_id>.<tool>-<n>) MUST be preserved verbatim without splitting"
    );
    assert_eq!(
        live.active_tool(),
        Some("web.search"),
        "bidi/zero-width format characters stripped from plain-text tool display name"
    );
    assert_eq!(
        selectors::active_agent_turn(&store, &dm_ctx),
        Some(("principal-ana".to_owned(), Some("turn_9".to_owned()))),
        "active_agent_turn enables inline Stop during live agent.progress"
    );

    // Negative control: out-of-order lower `idx: 1` for the same `run_id` MUST be ignored!
    let stale_p = tr.streamed(
        "agent.progress",
        &json!({
            "conversation_id": DM_ANA,
            "agent": "principal-ana",
            "run_id": "run-77",
            "idx": 1,
            "kind": "typing",
            "state": "thinking",
            "turn_id": "turn_9"
        }),
        Frame { seq: Some(21), at: Some(1_790_000_000) },
        now,
    );
    apply_all(&mut store, &mut seq, now, stale_p.events);
    assert_eq!(store.agent_progress(&dm_ctx).map(|p| p.idx), Some(2), "lower idx ignored");

    // Staleness TTL negative control: past `AGENT_PROGRESS_TTL_MS`, `live_agent_progress` is None!
    assert!(
        store.live_agent_progress(&dm_ctx, Timestamp(now.0 + AGENT_PROGRESS_TTL_MS + 1)).is_none(),
        "dropped terminal frame must never leave a ghost spinner past TTL"
    );

    // Incoming agent reply in `dm-ana` at `now + 500` immediately clears `agent.progress`!
    let agent_reply = tr.fetched(
        &Fetch::Messages(dm_ctx.clone()),
        &json!({
            "schema": "ramflux.message.read_model.v1",
            "conversation_id": DM_ANA,
            "messages": [{
                "id": "agent-reply-1",
                "conversation_id": DM_ANA,
                "author": { "account_anchor": "anchor-ana", "device_id": "device-ana", "device_epoch": 0 },
                "hlc_ms": (now.0 + 500) as u64,
                "journal_sequence": 30,
                "is_own": false,
                "state": "content",
                "kind": "message",
                "text": "Here are the search results.",
                "revision": 0,
                "reactions": [],
                "receipts": []
            }],
            "next_before": null,
            "snapshot_sequence": 30
        }),
        Timestamp(now.0 + 500),
    );
    apply_all(&mut store, &mut seq, Timestamp(now.0 + 500), agent_reply.events);
    assert!(
        store.agent_progress(&dm_ctx).is_none(),
        "incoming agent message clears active agent.progress immediately"
    );

    // Turn 2: `typing` -> cleared on `SourceStatus::Disconnected` (daemon drop)!
    let p2 = tr.streamed(
        "agent.progress",
        &json!({
            "conversation_id": DM_ANA,
            "agent": "principal-ana",
            "run_id": "run-78",
            "idx": 1,
            "kind": "typing",
            "state": "thinking",
            "turn_id": "turn_10"
        }),
        Frame { seq: Some(31), at: None },
        Timestamp(now.0 + 1_000),
    );
    apply_all(&mut store, &mut seq, Timestamp(now.0 + 1_000), p2.events);
    assert!(store.live_agent_progress(&dm_ctx, Timestamp(now.0 + 1_000)).is_some());
    apply_all(
        &mut store,
        &mut seq,
        Timestamp(now.0 + 1_100),
        vec![DomainEvent::SourceStatusChanged(SourceStatus::Disconnected)],
    );
    assert!(
        store.agent_progress(&dm_ctx).is_none(),
        "disconnect clears agent.progress with zero ghost spinner"
    );
    apply_all(
        &mut store,
        &mut seq,
        Timestamp(now.0 + 1_200),
        vec![DomainEvent::SourceStatusChanged(SourceStatus::Connected)],
    );

    // 2. Live `"agent.approval"` stream topic + `AGENT_APPROVAL_DECIDE` error mapping +
    // PRX supervised MCP approval cards (`Approve`, `Deny`, `approval_expired`, `approval_not_found`,
    // and offline/retired task cleanup with zero duplicate card & zero ghost `NeedsMe` card)!
    let approval_stream = tr.streamed(
        "agent.approval",
        &json!({ "approval_id": "ap-live-1", "conversation_id": DM_ANA }),
        Frame { seq: Some(40), at: None },
        Timestamp(now.0 + 1_300),
    );
    assert_eq!(
        approval_stream.follow,
        vec![Fetch::AgentApprovals],
        "agent.approval stream frame must schedule Fetch::AgentApprovals"
    );
    for (err_code, expected_key) in [
        ("approval_expired", "backend.failure.approval_expired"),
        ("approval_not_found", "backend.failure.approval_not_found"),
        ("approval_already_decided", "backend.failure.approval_already_decided"),
    ] {
        let bus_err = ramflux_desktop_sdk::bus::BusError::daemon(err_code, err_code);
        assert_eq!(
            tr.failure_message(methods::AGENT_APPROVAL_DECIDE, &bus_err),
            expected_key,
            "AGENT_APPROVAL_DECIDE {err_code} must map to localized {expected_key}"
        );
    }

    // List 3 pending PRX supervised approvals in `Paged::Approvals` (plus duplicate push of #1):
    let make_prx_approval = |id: &str, tool: &str, status: &str, exp_secs: i64| {
        json!({
            "approval_id": id,
            "status": status,
            "server_id": "ramflux-prx-bridge",
            "tool_name": "prx_pending_approval",
            "tool_scope": "prx_pending_approval",
            "risk_level": "high",
            "expires_at": exp_secs,
            "conversation_id": DM_ANA,
            "details": {
                "single_use": true,
                "arguments_hash": format!("hash-{id}"),
                "arguments": { "pending_tool": tool }
            }
        })
    };
    let page1 = tr.fetched(
        &Fetch::first(Paged::Approvals),
        &json!({
            "approvals": [
                make_prx_approval("ap-approve", "shell_exec", "pending", 1_900_000_000),
                make_prx_approval("ap-deny", "http_post", "pending", 1_900_000_000),
                make_prx_approval("ap-offline-retired", "fs_write", "pending", 1_780_000_000)
            ],
            "next_cursor": null
        }),
        Timestamp(now.0 + 2_000),
    );
    apply_all(&mut store, &mut seq, Timestamp(now.0 + 2_000), page1.events);
    // Duplicate push of `ap-approve` with identical hash -> zero duplicate card!
    let dup_push = tr.pushed(
        "mcp.approval.request",
        &make_prx_approval("ap-approve", "shell_exec", "pending", 1_900_000_000),
        Timestamp(now.0 + 2_010),
    );
    assert!(dup_push.is_empty(), "duplicate mcp.approval.request must emit zero duplicate card");
    assert_eq!(selectors::needs_me_count(&store, &dm_ctx), 3);

    // Approve `ap-approve`, Deny `ap-deny`, and simulate reconnect snapshot where
    // `ap-offline-retired` vanished while offline -> ALL 3 leave `NeedsMe` cleanly!
    let approved_ev = tr.effect_done(
        methods::GRANT_APPROVE,
        &json!({ "grant_id": "ap-approve", "args_hash": "hash-ap-approve" }),
        &json!({ "grant_id": "daemon-grant-1", "signing_body": { "arguments_hash": "hash-ap-approve" } }),
        Timestamp(now.0 + 2_100),
    );
    let denied_ev = tr.effect_done(
        methods::GRANT_DENY,
        &json!({ "grant_id": "ap-deny" }),
        &json!({}),
        Timestamp(now.0 + 2_110),
    );
    let page2_after_offline = tr.fetched(
        &Fetch::first(Paged::Approvals),
        &json!({ "approvals": [], "next_cursor": null }),
        Timestamp(now.0 + 2_200),
    );
    apply_all(&mut store, &mut seq, Timestamp(now.0 + 2_100), approved_ev);
    apply_all(&mut store, &mut seq, Timestamp(now.0 + 2_110), denied_ev);
    apply_all(&mut store, &mut seq, Timestamp(now.0 + 2_200), page2_after_offline.events);

    assert_eq!(
        store.grant(&GrantId::new("ap-approve")).map(|g| g.state),
        Some(GrantState::Approved)
    );
    assert_eq!(store.grant(&GrantId::new("ap-deny")).map(|g| g.state), Some(GrantState::Denied));
    assert_eq!(
        store.grant(&GrantId::new("ap-offline-retired")).and_then(|g| g.failure),
        Some(GrantFailure::Expired),
        "retired/expired offline approval omitted from Paged::Approvals must fail closed"
    );
    assert_eq!(
        selectors::needs_me_count(&store, &dm_ctx),
        0,
        "zero ghost NeedsMe approval cards remain after approve, deny, and offline retirement"
    );
}

// ============================================================================
// MATRIX 5: Multi-Device Sync & Daemon Reconnect Catch-Up
// ============================================================================

#[test]
fn matrix5_daemon_stream_drop_and_reconnect_reconciles_pending_sends_with_zero_duplicates() {
    let path = socket_path("m5-reconnect-catchup");
    let settled_on_daemon = Arc::new(AtomicBool::new(false));
    let settled_bus = Arc::clone(&settled_on_daemon);
    let pending_op: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let pending_op_bus = Arc::clone(&pending_op);

    let fake = FakeBus::start(&path, move |method, _, body| match method {
        "mcp.approval.list" => Reply::Ok(json!({ "approvals": [], "next_cursor": null })),
        "conversation.send" => Reply::Ok(json!({
            "message_id": null,
            "client_message_id": "cmi-reconn-1",
            "conversation_id": body["conversation_id"],
            "delivery_state": "pending",
            "deliveries": []
        })),
        "conversation.send.pending" => {
            let op = pending_op_bus.lock().expect("op").clone();
            if let Some(op) = op {
                if settled_bus.load(Ordering::SeqCst) {
                    // Send completed while stream was dropped: no longer live in pending list!
                    Reply::Ok(json!({ "sends": [] }))
                } else {
                    Reply::Ok(json!({
                        "sends": [{
                            "operation_id": op,
                            "client_message_id": "cmi-reconn-1",
                            "intent": { "conversation_id": DM_ANA },
                            "phase": "submitting",
                            "drain_paused": false,
                            "live": true,
                            "expires_at": 1_900_000_000
                        }]
                    }))
                }
            } else {
                Reply::Ok(json!({ "sends": [] }))
            }
        }
        "conversation.send.status" => Reply::Ok(json!({
            "phase": "completed",
            "delivered": true,
            "cancelled": false,
            "client_message_id": "cmi-reconn-1",
            "message_id": "wire-reconn-1",
            "deliveries": [{ "target": "device-ana", "state": "submitted", "message_id": "wire-reconn-1" }]
        })),
        "message.read" if body["conversation_id"] == DM_ANA => {
            let mut rows = Vec::new();
            if settled_bus.load(Ordering::SeqCst) {
                rows.push(json!({
                    "conversation_id": DM_ANA,
                    "message_id": "wire-reconn-1",
                    "sender_id": "device-me",
                    "encrypted_body": b"Sent right before stream drop".to_vec(),
                    "deleted": false,
                    "created_at": 1_790_000_500,
                    "receipts": [{ "device_id": "device-ana", "state": "delivered" }],
                }));
            }
            let mut page = ramflux_desktop_test::fake_read_model::page(DM_ANA, &rows, "device-me");
            if body.get("after_sequence").is_some() {
                let mut changes = page["messages"].as_array().cloned().unwrap_or_default();
                changes.reverse();
                page["changes"] = json!(changes);
                page["next_after"] = page["snapshot_sequence"].clone();
                page["more"] = json!(false);
            }
            Reply::Ok(page)
        }
        _ => fixture(method),
    });
    fake.enable_stream();
    let mut cfg = config(&path);
    cfg.backup_api = false;
    cfg.call_api = false;
    let hub = ramflux_desktop_sdk::SdkHub::start(cfg).expect("hub");
    let mut account = Fed::new(hub.account_source(AccountId::new("acct-main")));
    let ctx = ContextId::new(DM_ANA);
    account.until("ready & streaming", |s, _| {
        s.context(&ctx).is_some()
            && s.participant(&ParticipantId::new("principal-ana")).is_some()
            && s.devices().next().is_some()
            && fake.streaming("acct-main")
    });
    common::task_world::quiet_mark(&fake, &mut account);
    account.source.focus(Some(&ctx));

    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::SendMessage {
            context_id: ctx.clone(),
            text: "Sent right before stream drop".to_owned(),
        }),
        Timestamp(1_000),
    )
    .expect("send before drop")
    {
        account.source.submit(effect);
    }
    account.until("send accepted as pending", |s, _| {
        fake.seen().iter().any(|c| c.method == "conversation.send")
            && s.context_moments(&ctx).any(|m| {
                s.body(&m.id) == Some("Sent right before stream drop")
                    && matches!(&m.kind, MomentKind::Message(p) if p.receipt == Receipt::Sending)
            })
    });
    let op_id = fake
        .seen()
        .into_iter()
        .rfind(|c| c.method == "conversation.send")
        .and_then(|c| c.operation_id)
        .expect("send op");
    *pending_op.lock().expect("op") = Some(op_id);

    // Daemon seals the message WHILE the event stream drops (`conversation.send.changed` missed!).
    settled_on_daemon.store(true, Ordering::SeqCst);
    fake.end_streams("acct-main", false);

    // Automatic stream reconnect runs `PendingSends` -> `SendStatus` -> `reconcile_wire_message_id`
    // + `message.read`, upgrading the single bubble in-place to `Delivered` with ZERO duplicates!
    account.until("reconnect catch-up upgrades bubble to Delivered", |s, _| {
        fake.streaming("acct-main")
            && s.context_moments(&ctx).any(|m| {
                s.body(&m.id) == Some("Sent right before stream drop")
                    && matches!(&m.kind, MomentKind::Message(p) if p.receipt == Receipt::Delivered)
            })
    });
    account.settle(80);
    let matching: Vec<_> = account
        .store
        .context_moments(&ctx)
        .filter(|m| account.store.body(&m.id) == Some("Sent right before stream drop"))
        .collect();
    assert_eq!(
        matching.len(),
        1,
        "reconnect catch-up must leave strictly 1 bubble, got {matching:?}"
    );

    // Confirm `DirectoryConversation::from_row` filters `last_activity: 0` cleanly too.
    let zero_conv = DirectoryConversation::from_row(
        &json!({ "id": "c-zero", "kind": "direct", "last_activity": 0 }),
    );
    assert_eq!(zero_conv.last_activity, None);
    let _ = ObjectId::new("unused-guard");
    let _ = LockState::Unlocked;

    drop(account);
    fake.shutdown();
}

#[test]
fn dm_scope_pending_contact_mls_media_presence_proof_task_grants_and_read_marks() {
    use ramflux_desktop_core::{ContactLink, ContextKind, RequestState};
    use ramflux_desktop_sdk::bus::BusError;
    use ramflux_desktop_sdk::plan::Known as _;
    use ramflux_desktop_sdk::plan::media::Job as MediaJob;

    // 1. MLS Group Media/File/Sticker planning (`Translator::context_kind`) +
    //    `"task.changed"` grant fetch + MLS initial `revision = 1` vs `MessagePayload.revision` +
    //    `EditConflict` `details.expected` + failure code mappings.
    let mut tr = Translator::new(Scope::Account(AccountId::new("acct-main")), "s");
    let mut store = Store::new();
    let mut seq = 0_u64;
    for fetch in [
        Fetch::NodeList,
        Fetch::AccountStatus(AccountId::new("acct-main")),
        Fetch::DeviceList,
        Fetch::first(Paged::Identities),
        Fetch::ContactList,
        Fetch::first(Paged::Conversations),
    ] {
        let m = fetch.request(Some("acct-main")).method;
        let out = tr.fetched(&fetch, &frames()[&m], Timestamp(100));
        apply_all(&mut store, &mut seq, Timestamp(100), out.events);
    }

    let tmp_dir = socket_path("mls-media-gate").with_extension("files");
    std::fs::create_dir_all(&tmp_dir).expect("files dir");
    let png_path = tmp_dir.join("group-shot.png");
    std::fs::write(&png_path, minimal_valid_png()).expect("write png");

    // Negative control: unlisted MLS group `mls:ghost-group` MUST fail closed (`None` / `Plan::Refuse`)!
    let ghost_ctx = ContextId::new("mls:ghost-group");
    assert_eq!(tr.context_kind(&ghost_ctx), None);
    let ghost_plan = plan(
        Some(&AccountId::new("acct-main")),
        Effect::Call {
            method: methods::ATTACH_OBJECT.to_owned(),
            body: json!({
                "context_id": "mls:ghost-group",
                "paths": [png_path.to_string_lossy()],
                "caption": "ghost",
                "mentions": []
            }),
        },
        &tr,
    );
    assert!(
        matches!(ghost_plan.plan, Plan::Refuse { .. }),
        "unknown MLS group must fail closed on media planning: {:?}",
        ghost_plan.plan
    );

    // Positive control: `group.list` registers `"g-media-live"`, `context_kind` returns
    // `Some(ContextKind::MlsGroup)`, and `ATTACH_OBJECT` plans `Plan::Media` with `group: Some("g-media-live")`!
    let mls_listed = tr.fetched(
        &Fetch::first(Paged::Groups),
        &json!({
            "groups": [{
                "group_id": "g-media-live",
                "name": "Media Team",
                "role": "owner",
                "members": 3,
                "agents": 1,
                "approval": false,
                "unread": 0,
                "unread_mentions": 0,
                "read_log_seq": 5,
                "last_log_seq": 5,
                "last_activity_at": 1_766_500_100_000_i64
            }],
            "next_cursor": null
        }),
        Timestamp(110),
    );
    apply_all(&mut store, &mut seq, Timestamp(110), mls_listed.events);
    let live_mls_ctx = ContextId::new("mls:g-media-live");
    assert_eq!(tr.context_kind(&live_mls_ctx), Some(ContextKind::MlsGroup));
    let mls_media_plan = plan(
        Some(&AccountId::new("acct-main")),
        Effect::Call {
            method: methods::ATTACH_OBJECT.to_owned(),
            body: json!({
                "context_id": "mls:g-media-live",
                "paths": [png_path.to_string_lossy()],
                "text": "Group diagram",
                "mentions": []
            }),
        },
        &tr,
    );
    match mls_media_plan.plan {
        Plan::Media(MediaJob::Send(job)) => {
            assert_eq!(job.context, live_mls_ctx);
            assert_eq!(job.group.as_deref(), Some("g-media-live"));
            assert_eq!(job.caption, "Group diagram");
        }
        other => panic!("known MLS group must plan Plan::Media(Send), got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&tmp_dir);

    // 2. `"task.changed"` schedules `Fetch::Task` + `Fetch::first(Paged::Approvals)` + `Fetch::Grants`!
    let task_stream = tr.streamed(
        "task.changed",
        &json!({ "conversation_id": DM_ANA, "task_id": "task-live-9" }),
        Frame { seq: Some(50), at: None },
        Timestamp(120),
    );
    assert!(
        task_stream.follow.contains(&Fetch::Task(ContextId::new(DM_ANA), "task-live-9".to_owned()))
            && task_stream.follow.contains(&Fetch::first(Paged::Approvals))
            && task_stream.follow.contains(&Fetch::Grants),
        "task.changed must schedule Fetch::Task, Fetch::Approvals, and Fetch::Grants: {:?}",
        task_stream.follow
    );

    // 3. MLS initial `revision = 1` vs `MessagePayload.revision == 0` (unedited) / `>= 1` (edited)
    //    and Core's `edit_conflict` `details: { "expected": 5 }` (`current_revision = 4`)!
    let hist_events = ramflux_desktop_sdk::translate::mls_group::outcome(
        methods::MLS_GROUP_HISTORY,
        &json!({ "group_id": "g-media-live" }),
        &Ok(json!({
            "posts": [{
                "log_seq": 5,
                "post_id": "p-unedited-5",
                "kind": "text",
                "state": "visible",
                "body": "Initial unedited post",
                "appended_at": 1_766_500_100_000_i64,
                "author": {
                    "anchor": "commit-me",
                    "display": "Me",
                    "ai_flag": false,
                    "is_me": true
                },
                "reactions": [],
                "mentions": []
            }],
            "floor_log_seq": 1,
            "last_log_seq": 5,
            "more": false
        })),
    );
    apply_all(&mut store, &mut seq, Timestamp(130), hist_events);
    let stored_post = store
        .mls_timeline("g-media-live")
        .and_then(|tl| tl.posted.get(&5))
        .expect("post 5 in timeline");
    assert_eq!(stored_post.revision, 1, "unedited MLS post must initialize revision=1");
    let projected_unedited =
        store.moment(&MomentId::new("mls:g-media-live:5")).expect("projected moment 5");
    assert!(
        matches!(&projected_unedited.kind, MomentKind::Message(p) if p.revision == 0),
        "unedited MLS post (revision=1) must project MessagePayload.revision=0 (no Edited badge)"
    );

    // Commit an edit via `translate::mls_group::outcome` -> updates body text in place,
    // bumps `post.revision` to 2, projects `MessagePayload.revision == 1`, and flags `gap_pending`!
    let edit_done = ramflux_desktop_sdk::translate::mls_group::outcome(
        methods::MLS_GROUP_MESSAGE_EDIT,
        &json!({
            "group_id": "g-media-live",
            "post_id": "p-unedited-5",
            "expected_revision": 1,
            "text": "Edited MLS post text"
        }),
        &Ok(json!({
            "post_id": "p-unedited-5",
            "revision": 2,
            "state": "committed"
        })),
    );
    apply_all(&mut store, &mut seq, Timestamp(140), edit_done);
    assert_eq!(store.body(&MomentId::new("mls:g-media-live:5")), Some("Edited MLS post text"));
    assert!(
        matches!(
            &store.moment(&MomentId::new("mls:g-media-live:5")).expect("m5").kind,
            MomentKind::Message(p) if p.revision == 1
        ),
        "edited MLS post (revision=2) must project MessagePayload.revision=1 (Edited badge)"
    );
    assert!(
        store.mls_timeline("g-media-live").is_some_and(|tl| tl.gap_pending),
        "EditResult::Committed must flag gap_pending for group.history refresh"
    );

    // Core `edit_conflict` carrying `details: { "expected": 5, "received": 2 }` -> `current_revision = 4`!
    let conflict_err = BusError::Daemon {
        retry_after_ms: None,
        code: "edit_conflict".to_owned(),
        message: "group message edit conflict: expected revision 5, received 2".to_owned(),
        reason_code: Some("edit_conflict".to_owned()),
        details: Some(Box::new(json!({ "expected": 5, "received": 2 }))),
        cause: None,
        code_attempts: None,
    };
    let conflict_evs = ramflux_desktop_sdk::translate::mls_group::outcome(
        methods::MLS_GROUP_MESSAGE_EDIT,
        &json!({ "group_id": "g-media-live", "post_id": "p-unedited-5", "expected_revision": 2 }),
        &Err(conflict_err),
    );
    assert!(!conflict_evs.is_empty(), "mls edit conflict event");
    apply_all(&mut store, &mut seq, Timestamp(150), conflict_evs);
    assert_eq!(
        store.mls_timeline("g-media-live").and_then(|tl| tl.posted.get(&5)).map(|p| p.revision),
        Some(4),
        "Core edit_conflict expected=5 means row.revision=4"
    );

    // 4. Typed failure mappings (`home_profile_stale`, `conversation absent`, `unknown conversation`,
    //    `ContactRequestPending`, `peer_upgrade_required`, `account_command_backpressure`, `[redacted]`).
    for (method, code, reason, msg, expected) in [
        (
            methods::USERNAME_CONTACT_ADD,
            "ValidationFailed",
            Some("home_profile_stale"),
            "home profile expired",
            key::CONTACT_HOME_STALE,
        ),
        (methods::SEND_MESSAGE, "InvalidArgument", None, "conversation absent", key::NO_ROUTE),
        (methods::ATTACH_OBJECT, "InvalidArgument", None, "unknown conversation", key::NO_ROUTE),
        (
            methods::SEND_MESSAGE,
            "ContactRequestPending",
            Some("contact_request_pending"),
            "contact request pending",
            key::OPEN_REACH_CLOSED,
        ),
        (
            methods::ATTACH_OBJECT,
            "peer_upgrade_required",
            Some("peer_upgrade_required"),
            "peer upgrade required",
            key::MEDIA_PEER_UPGRADE,
        ),
        (
            methods::SEND_MESSAGE,
            "[redacted]",
            Some("account_command_backpressure"),
            "account_command_backpressure",
            key::CONTACT_UNAVAILABLE,
        ),
        (
            methods::AGENT_CATALOG,
            "[redacted]",
            Some("account_command_backpressure"),
            "account_command_backpressure",
            "backend.agent.other",
        ),
    ] {
        let err = BusError::Daemon {
            retry_after_ms: None,
            code: code.to_owned(),
            message: msg.to_owned(),
            reason_code: reason.map(str::to_owned),
            details: None,
            cause: None,
            code_attempts: None,
        };
        assert_eq!(
            tr.failure_message(method, &err),
            expected,
            "method={method} code={code} reason={reason:?} msg={msg}"
        );
    }

    // 5. Live `FakeBus` end-to-end verification of:
    //    - Pending outgoing contact request (`state: "accepted", request_state: "pending"`) preserved
    //      even when `contact.requests.list` returns `requests: []`, blocking `StartConversation`!
    //    - Canonical `dm_scope::derive(own_root, peer_root)` `"dm:<blake3>"` derivation + convergence!
    //    - Trailing peer `kind: "task"` and `kind: "surface"` rows advancing `message.receipt.read`!
    //    - `presence_required` auto-minting `"account.presence.note"` + one-shot retry with `"presence_proof"`
    //      (plus negative control when retry still fails -> no infinite loop)!
    //    - `home_profile_stale` automatically dispatching background `"node.probe"`!
    let own_root = ramflux_protocol::encode_base64url([0x41; 32]);
    let peer_root = ramflux_protocol::encode_base64url([0x42; 32]);
    let expected_dm =
        ramflux_protocol::message::dm_scope::derive(&own_root, &peer_root).expect("dm scope");
    let peer_accepted = Arc::new(AtomicBool::new(false));
    let peer_accepted_bus = Arc::clone(&peer_accepted);
    let dm_listed = Arc::new(AtomicBool::new(false));
    let dm_listed_bus = Arc::clone(&dm_listed);
    let presence_notes = Arc::new(AtomicU64::new(0));
    let presence_notes_bus = Arc::clone(&presence_notes);
    let node_probes = Arc::new(AtomicU64::new(0));
    let node_probes_bus = Arc::clone(&node_probes);

    let own_root_bus = own_root.clone();
    let peer_root_bus = peer_root.clone();
    let expected_dm_bus = expected_dm.clone();
    let path = socket_path("live-matrix-gate");
    let fake = FakeBus::start(&path, move |method, _, body| match method {
        "account.status" => {
            let mut st = frames()["account.status"].clone();
            st["principal_id"] = json!("principal-me");
            st["principal_commitment"] = json!(own_root_bus);
            st["account_anchor"] = json!(own_root_bus);
            st["node_id"] = json!("node-alpha");
            Reply::Ok(st)
        }
        "identity.directory" => {
            let mut dir = frames()["identity.directory"].clone();
            let list = dir["identities"].as_array_mut().expect("identities");
            for item in list.iter_mut() {
                if item["is_self"].as_bool() == Some(true) {
                    item["principal_commitment"] = json!(own_root_bus);
                    item["contact_identity_commitment"] = json!(own_root_bus);
                }
            }
            list.push(json!({
                "id": "principal-nova",
                "principal_id": "principal-nova",
                "principal_commitment": peer_root_bus,
                "contact_identity_commitment": peer_root_bus,
                "display_name": "Nova",
                "kind": "human",
                "verified_classification": "person",
                "is_self": false,
                "devices": [{
                    "id": "device-nova",
                    "device_id": "device-nova",
                    "verified_at": 1_790_000_000,
                    "target_delivery_id": "target-nova",
                    "signing_public_key": "key-nova"
                }]
            }));
            Reply::Ok(dir)
        }
        "contact.list" => {
            let mut contacts = frames()["contact.list"].clone();
            let req_state =
                if peer_accepted_bus.load(Ordering::SeqCst) { "accepted" } else { "pending" };
            contacts["contacts"].as_array_mut().expect("contacts").push(json!({
                "link_id": "link-nova",
                "requester_id": "principal-me",
                "target_id": "principal-nova",
                "principal_id": "principal-nova",
                "display_name": "Nova",
                "state": "accepted",
                "request_state": req_state,
                "request_id": "req-nova-1",
                "reachable": true,
                "blocked": false
            }));
            Reply::Ok(contacts)
        }
        "contact.requests.list" => {
            Reply::Ok(json!({ "requests": [], "contact_requests": "manual" }))
        }
        "conversation.directory" => {
            let mut convs = frames()["conversation.directory"].clone();
            if let Some(first) = convs["conversations"].as_array_mut().and_then(|v| v.first_mut()) {
                first["unread_count"] = json!(2);
                first["is_unread"] = json!(true);
            }
            if dm_listed_bus.load(Ordering::SeqCst) {
                convs["conversations"].as_array_mut().expect("convs").push(json!({
                    "id": expected_dm_bus,
                    "kind": "direct",
                    "title": "Nova",
                    "archived": false,
                    "hidden": false,
                    "muted": false,
                    "unread_count": 0,
                    "is_unread": false,
                    "participants": ["principal-nova", "principal-me"],
                    "self_principal_id": "principal-me",
                    "direct_route": {
                        "recipient_principal_commitment": peer_root_bus,
                        "recipient_device_ids": ["device-nova"],
                        "target_delivery_id": "target-nova",
                        "federation": null
                    }
                }));
            }
            Reply::Ok(convs)
        }
        "message.read" if body["conversation_id"] == DM_ANA => Reply::Ok(json!({
            "schema": "ramflux.message.read_model.v1",
            "conversation_id": DM_ANA,
            "messages": [
                {
                    "id": "own-surface-ignored",
                    "conversation_id": DM_ANA,
                    "author": { "account_anchor": own_root_bus, "device_id": "device-me", "device_epoch": 0 },
                    "hlc_ms": 950_000,
                    "journal_sequence": 4,
                    "is_own": true,
                    "state": "content",
                    "kind": "surface",
                    "text": ""
                },
                {
                    "id": "peer-surface-tail-2",
                    "conversation_id": DM_ANA,
                    "author": { "account_anchor": "anchor-ana", "device_id": "device-ana", "device_epoch": 0 },
                    "hlc_ms": 920_000,
                    "journal_sequence": 3,
                    "is_own": false,
                    "state": "content",
                    "kind": "surface",
                    "text": ""
                },
                {
                    "id": "peer-task-tail-1",
                    "conversation_id": DM_ANA,
                    "author": { "account_anchor": "anchor-ana", "device_id": "device-ana", "device_epoch": 0 },
                    "hlc_ms": 910_000,
                    "journal_sequence": 2,
                    "is_own": false,
                    "state": "content",
                    "kind": "task",
                    "text": ""
                }
            ],
            "next_before": null,
            "snapshot_sequence": 4
        })),
        "message.read" if body["conversation_id"] == expected_dm_bus => Reply::Ok(json!({
            "schema": "ramflux.message.read_model.v1",
            "conversation_id": expected_dm_bus,
            "messages": [],
            "next_before": null,
            "snapshot_sequence": 0
        })),
        "conversation.send" => {
            dm_listed_bus.store(true, Ordering::SeqCst);
            Reply::Ok(json!({
                "message_id": null,
                "client_message_id": "cmi-nova-1",
                "conversation_id": body["conversation_id"],
                "delivery_state": "pending",
                "deliveries": []
            }))
        }
        "agent.list" => Reply::Ok(json!({
            "page": {
                "records": [{
                    "agent_anchor": "agent-r9",
                    "custodian_anchor": own_root_bus,
                    "persona": {
                        "name": " Helper",
                        "avatar": "preset:spark:teal",
                        "responsibility": "Ops"
                    },
                    "lifecycle": "U",
                    "access": { "dm": "owner", "group_inviters": "owner", "allowed_humans": [] },
                    "role": "named",
                    "base": { "id": "base-1" }
                }],
                "next_cursor": null
            }
        })),
        "agent.approval.list" => Reply::Ok(json!({
            "approvals": [
                {
                    "approval_id": "ap-pres-ok",
                    "agent": "agent-r9",
                    "conversation_id": DM_ANA,
                    "tool": "shell",
                    "preview": "uname -a",
                    "status": "pending",
                    "expires_at": "2030-01-01T00:00:00Z"
                },
                {
                    "approval_id": "ap-pres-fail",
                    "agent": "agent-r9",
                    "conversation_id": DM_ANA,
                    "tool": "shell",
                    "preview": "rm -rf",
                    "status": "pending",
                    "expires_at": "2030-01-01T00:00:00Z"
                }
            ],
            "next_cursor": null
        })),
        "mcp.approval.list" => Reply::Ok(json!({
            "approvals": [{
                "approval_id": "ap-grant-pres",
                "status": "pending",
                "server_id": "ramflux-prx-bridge",
                "tool_name": "prx_pending_approval",
                "tool_scope": "prx_pending_approval",
                "risk_level": "critical",
                "expires_at": 1_900_000_000,
                "conversation_id": DM_ANA,
                "details": {
                    "single_use": true,
                    "arguments_hash": "hash-pres",
                    "arguments": { "pending_tool": "shell" }
                }
            }],
            "next_cursor": null
        })),
        "account.presence.note" => {
            let n = presence_notes_bus.fetch_add(1, Ordering::SeqCst) + 1;
            let r = body["reference"].as_str().unwrap_or_default();
            Reply::Ok(json!({ "presence_proof": format!("proof-{r}-{n}") }))
        }
        "agent.approval.decide" => {
            if body["approval_id"] == "ap-pres-fail" {
                // Negative control: keeps returning `presence_required` even after proof -> must NOT loop!
                return Reply::Error("presence_required", "presence_required".to_owned());
            }
            if body["decision"] == "approved"
                && body["presence_proof"].as_str().unwrap_or_default().is_empty()
            {
                return Reply::Error("presence_required", "presence_required".to_owned());
            }
            Reply::Ok(json!({
                "approval_id": body["approval_id"],
                "status": "approved"
            }))
        }
        "grant.approve" => {
            if body["presence_proof"].as_str().unwrap_or_default().is_empty() {
                return Reply::Error("presence_required", "presence_required".to_owned());
            }
            Reply::Ok(json!({
                "grant_id": "grant-pres-1",
                "signing_body": { "arguments_hash": "hash-pres" }
            }))
        }
        "contact.card.export" => Reply::Refused {
            code: "ValidationFailed",
            reason_code: "home_profile_stale",
            message: "home profile stale".to_owned(),
            details: None,
        },
        "node.probe" => {
            node_probes_bus.fetch_add(1, Ordering::SeqCst);
            Reply::Ok(json!({
                "reachable": true,
                "latency_ms": 12,
                "checked_at": 1_790_000_999
            }))
        }
        _ => fixture(method),
    });
    fake.enable_stream();
    let hub = hub(&path);
    let mut account = Fed::new(hub.account_source(AccountId::new("acct-main")));

    // Notice: `reads_for_snapshot` must automatically populate `agent_approvals()` on open!
    account.until("Nova contact, pending request, and startup agent approvals loaded", |s, _| {
        s.participant(&ParticipantId::new("principal-nova")).is_some()
            && selectors::outgoing_contact_request(s, &ParticipantId::new("principal-nova"))
                .is_some_and(|r| r.state == RequestState::Pending)
            && s.agent_approvals().len() == 2
            && s.grant(&GrantId::new("ap-grant-pres")).is_some()
            && fake.streaming("acct-main")
    });

    // Negative control: `StartConversation` to `principal-nova` while `request_state == "pending"`
    // MUST be refused by policy before any `conversation.send` RPC is dispatched!
    let draft_uuid = ContextId::new("9b7a6c5d-4e3f-4a2b-8c1d-0e9f8a7b6c5d");
    assert_eq!(
        handle_intent(
            &account.store,
            Intent::human(IntentKind::StartConversation {
                context_id: draft_uuid.clone(),
                participant_id: ParticipantId::new("principal-nova"),
                text: "Premature DM".to_owned(),
            }),
            Timestamp(1_000),
        )
        .expect_err("pending outgoing contact request must block StartConversation"),
        IntentError::ContactLinkState {
            participant: ParticipantId::new("principal-nova"),
            link: ContactLink::Outgoing,
        }
    );

    // Focus `dm-ana` (which has trailing peer `"task"` and `"surface"` rows plus an own `"surface"` row
    // at higher `hlc_ms: 950_000`) -> `message.receipt.read` MUST fire for `"peer-surface-tail-2"`
    // (`hlc_ms: 920_000`), ignoring own `"own-surface-ignored"`!
    account.source.focus(Some(&ContextId::new(DM_ANA)));
    account.until("read receipt advances past trailing peer task & surface rows", |_, _| {
        fake.seen().iter().any(|c| {
            c.method == "message.receipt.read"
                && c.body["conversation_id"] == DM_ANA
                && c.body["message_id"] == "peer-surface-tail-2"
        })
    });

    // `presence_required` positive control on `AgentApprovalDecide(Approve)` AND `Approve` (`grant.approve`):
    for kind in [
        IntentKind::AgentApprovalDecide {
            owner_id: AccountId::new("acct-main"),
            approval_id: "ap-pres-ok".to_owned(),
            approved: true,
        },
        IntentKind::Approve { grant_id: GrantId::new("ap-grant-pres") },
    ] {
        let confirmed =
            Intent::human(kind).confirmed_by_human(ConfirmationIssuer::new().issue_tap());
        for effect in handle_intent(&account.store, confirmed, Timestamp(1_200)).expect("approve") {
            account.source.submit(effect);
        }
    }
    account.until("both approvals mint presence_proof and succeed on single retry", |s, _| {
        s.grant(&GrantId::new("ap-grant-pres")).map(|g| g.state) == Some(GrantState::Approved)
            && fake.seen().iter().any(|c| {
                c.method == "agent.approval.decide"
                    && c.body["approval_id"] == "ap-pres-ok"
                    && c.body["presence_proof"]
                        .as_str()
                        .is_some_and(|p| p.starts_with("proof-ap-pres-ok-"))
            })
            && fake.seen().iter().any(|c| {
                c.method == "grant.approve"
                    && c.body["approval_id"] == "ap-grant-pres"
                    && c.body["presence_proof"]
                        .as_str()
                        .is_some_and(|p| p.starts_with("proof-ap-grant-pres-"))
            })
    });

    // Negative control on `ap-pres-fail`: retries strictly ONCE (2 `agent.approval.decide` calls total)
    // and records failure without looping!
    let fail_decide = Intent::human(IntentKind::AgentApprovalDecide {
        owner_id: AccountId::new("acct-main"),
        approval_id: "ap-pres-fail".to_owned(),
        approved: true,
    })
    .confirmed_by_human(ConfirmationIssuer::new().issue_tap());
    for effect in
        handle_intent(&account.store, fail_decide, Timestamp(1_300)).expect("approve fail case")
    {
        account.source.submit(effect);
    }
    account.until("ap-pres-fail records EffectFailed after single retry", |s, _| {
        s.failures().iter().any(|f| f.method == methods::AGENT_APPROVAL_DECIDE)
    });
    assert_eq!(
        fake.seen()
            .into_iter()
            .filter(
                |c| c.method == "agent.approval.decide" && c.body["approval_id"] == "ap-pres-fail"
            )
            .count(),
        2,
        "presence_required retry must be strictly one-shot (initial + 1 retry)"
    );

    // `home_profile_stale` on `ExportContactCard` maps to `backend.contact.home_profile_stale`
    // AND automatically triggers background `node.probe` for `"node-alpha"`!
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::ExportContactCard),
        Timestamp(1_400),
    )
    .expect("export card")
    {
        account.source.submit(effect);
    }
    account.until("home_profile_stale mapped and auto node.probe dispatched", |s, _| {
        node_probes.load(Ordering::SeqCst) >= 1
            && s.failures().iter().any(|f| {
                f.method == methods::CONTACT_CARD_EXPORT && f.message == key::CONTACT_HOME_STALE
            })
    });

    // Now Nova accepts the contact request (`request_state: "accepted"`):
    // `StartConversation` with `draft_uuid` derives canonical `expected_dm` (`"dm:<blake3>"`)
    // and converges `Store` onto `ContextId::new(&expected_dm)` (never `draft_uuid`)!
    peer_accepted.store(true, Ordering::SeqCst);
    fake.publish("acct-main", "contact.changed", json!({}));
    account.until("Nova request_state flips to accepted", |s, _| {
        selectors::outgoing_contact_request(s, &ParticipantId::new("principal-nova")).is_none()
    });
    for effect in handle_intent(
        &account.store,
        Intent::human(IntentKind::StartConversation {
            context_id: draft_uuid.clone(),
            participant_id: ParticipantId::new("principal-nova"),
            text: "Hello Nova over canonical dm_scope".to_owned(),
        }),
        Timestamp(1_500),
    )
    .expect("start conversation after accept")
    {
        account.source.submit(effect);
    }
    let canonical_ctx = ContextId::new(&expected_dm);
    account.until("Store converges on canonical dm:<blake3> context", |s, _| {
        s.context(&canonical_ctx).is_some()
            && s.context_moments(&canonical_ctx).any(|m| {
                s.body(&m.id) == Some("Hello Nova over canonical dm_scope")
                    && matches!(&m.kind, MomentKind::Message(p) if p.receipt == Receipt::Sending)
            })
    });
    assert!(
        account.store.context(&draft_uuid).is_none(),
        "temporary random UUID draft context must never materialize alongside canonical dm:<blake3>"
    );
    let sent_calls: Vec<_> =
        fake.seen().into_iter().filter(|c| c.method == "conversation.send").collect();
    assert_eq!(sent_calls.len(), 1);
    assert_eq!(sent_calls[0].body["conversation_id"], expected_dm);

    drop(account);
    fake.shutdown();
}

#[test]
fn matrix_approval_conversation_agent_fallback_dm_reaction_hold_and_mls_fetch() {
    use ramflux_desktop_core::{
        AgentAccess, AgentApproval, AgentLifecycle, AgentPersona, AgentRecord, ConfirmationIssuer,
        Context, ContextKind, IntentError, ReactionCount,
        mls_group::{QueueReason, SendState},
    };
    use ramflux_desktop_sdk::plan::fetch::Fetch;
    use ramflux_desktop_sdk::translate::{Scope, Translator, agents, mls_group};

    // 1. Approval agent resolution: omitted `agent: ""` resolves via the conversation's
    //    `principal-<agent_anchor>` AI participant; `agent_anchor` field is accepted directly;
    //    foreign unowned AI conversation fails closed on `approved: true` while permitting `Deny`.
    let owner = AccountId::new("acct-owner");
    let owner_anchor = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    let owned_bot_anchor = "g_nnUTvSsM3bjVwrKvIjC_DiAa3Ue2vycKoZB86boyY";
    let foreign_bot_anchor = "fffffffffffffffffffffffffffffffffffffffffff";

    let mut tr = Translator::new(Scope::Account(owner.clone()), "/sock");
    let mut store = Store::new();
    let mut seq = 0_u64;

    let acct_out = tr.fetched(
        &Fetch::AccountStatus(owner.clone()),
        &json!({
            "lock_state": "unlocked",
            "account_anchor": owner_anchor,
            "principal_id": format!("principal-{owner_anchor}"),
            "device_id": "dev-desk"
        }),
        Timestamp(100),
    );
    apply_all(&mut store, &mut seq, Timestamp(100), acct_out.events);
    let dev_out = tr.fetched(
        &Fetch::DeviceList,
        &json!({
            "devices": [{
                "device_id": "dev-desk",
                "label": "Desktop",
                "is_primary": false,
                "this_device": true,
                "revoked": false
            }]
        }),
        Timestamp(100),
    );
    apply_all(&mut store, &mut seq, Timestamp(100), dev_out.events);
    let ident_out = tr.fetched(
        &Fetch::first(Paged::Identities),
        &json!({
            "identities": [
                {
                    "principal_id": format!("principal-{owned_bot_anchor}"),
                    "display_name": "Owned Bot",
                    "kind": "headless_ai",
                    "verified_classification": "ai_agent",
                    "ai_flag": true
                },
                {
                    "principal_id": format!("principal-{foreign_bot_anchor}"),
                    "display_name": "Foreign Bot",
                    "kind": "headless_ai",
                    "verified_classification": "ai_agent",
                    "ai_flag": true
                }
            ]
        }),
        Timestamp(100),
    );
    apply_all(&mut store, &mut seq, Timestamp(100), ident_out.events);

    let parsed_from_anchor = agents::read_events(
        &Fetch::AgentApprovals,
        &json!({
            "approvals": [
                {
                    "approval_id": "ap-empty-agent",
                    "conversation_id": "dm:owned-agent-conv",
                    "tool": "shell",
                    "preview": "echo ok",
                    "status": "pending"
                },
                {
                    "approval_id": "ap-explicit-anchor",
                    "conversation_id": "dm:other",
                    "agent_anchor": owned_bot_anchor,
                    "tool": "shell",
                    "preview": "pwd",
                    "status": "pending"
                },
                {
                    "approval_id": "ap-foreign-empty",
                    "conversation_id": "dm:foreign-agent-conv",
                    "tool": "shell",
                    "preview": "whoami",
                    "status": "pending"
                }
            ]
        }),
    );
    let mut setup_events = vec![
        DomainEvent::AgentRecordUpdated(Box::new(AgentRecord {
            agent_anchor: owned_bot_anchor.into(),
            custodian_anchor: owner_anchor.into(),
            persona: AgentPersona {
                name: "Owned Bot".into(),
                avatar: "preset:spark:teal".into(),
                responsibility: "Assistant".into(),
            },
            lifecycle: AgentLifecycle::Active,
            access: AgentAccess::owner_only(),
            role: "named".into(),
            base: json!({"id": "b1"}),
            runtime_name: String::new(),
            settings: None,
            voice_call_capable: false,
        })),
        DomainEvent::ContextUpserted(Context {
            id: ContextId::new("dm:owned-agent-conv"),
            kind: ContextKind::Direct,
            title: "Owned Bot".into(),
            participants: vec![
                ParticipantId::new(format!("principal-{owner_anchor}")),
                ParticipantId::new(format!("principal-{owned_bot_anchor}")),
            ],
            pinned: false,
            pin_order: None,
            muted: false,
            archived: false,
            hidden: false,
            disappearing_secs: None,
            unread: 0,
            last_activity: None,
            roles: Default::default(),
            epoch: None,
            preview: None,
        }),
        DomainEvent::ContextUpserted(Context {
            id: ContextId::new("dm:foreign-agent-conv"),
            kind: ContextKind::Direct,
            title: "Foreign Bot".into(),
            participants: vec![
                ParticipantId::new(format!("principal-{owner_anchor}")),
                ParticipantId::new(format!("principal-{foreign_bot_anchor}")),
            ],
            pinned: false,
            pin_order: None,
            muted: false,
            archived: false,
            hidden: false,
            disappearing_secs: None,
            unread: 0,
            last_activity: None,
            roles: Default::default(),
            epoch: None,
            preview: None,
        }),
    ];
    setup_events.extend(parsed_from_anchor);
    apply_all(&mut store, &mut seq, Timestamp(105), setup_events);

    let empty_owned: &AgentApproval = store
        .agent_approvals()
        .iter()
        .find(|a| a.approval_id == "ap-empty-agent")
        .expect("ap-empty-agent");
    assert_eq!(empty_owned.agent, "");
    assert_eq!(
        store.agent_of_approval(empty_owned).map(|r| r.agent_anchor.as_str()),
        Some(owned_bot_anchor),
        "approval with empty agent field must resolve owned AgentRecord from conversation participant"
    );
    let explicit_anchor = store
        .agent_approvals()
        .iter()
        .find(|a| a.approval_id == "ap-explicit-anchor")
        .expect("ap-explicit-anchor");
    assert_eq!(explicit_anchor.agent, owned_bot_anchor);
    assert_eq!(
        store.agent_of_approval(explicit_anchor).map(|r| r.agent_anchor.as_str()),
        Some(owned_bot_anchor)
    );
    let approve_owned = Intent::human(IntentKind::AgentApprovalDecide {
        owner_id: owner.clone(),
        approval_id: "ap-empty-agent".into(),
        approved: true,
    })
    .confirmed_by_human(ConfirmationIssuer::new().issue_tap());
    assert!(
        handle_intent(&store, approve_owned, Timestamp(200)).is_ok(),
        "owned agent approval with empty agent field must pass policy on Approve"
    );

    // Negative control: foreign unowned agent conversation with empty `agent` must still fail closed on Approve!
    let foreign_empty = store
        .agent_approvals()
        .iter()
        .find(|a| a.approval_id == "ap-foreign-empty")
        .expect("ap-foreign-empty");
    assert!(store.agent_of_approval(foreign_empty).is_none());
    let approve_foreign = Intent::human(IntentKind::AgentApprovalDecide {
        owner_id: owner.clone(),
        approval_id: "ap-foreign-empty".into(),
        approved: true,
    })
    .confirmed_by_human(ConfirmationIssuer::new().issue_tap());
    assert!(
        matches!(
            handle_intent(&store, approve_foreign, Timestamp(200)),
            Err(IntentError::AgentApprovalOwner(_))
        ),
        "foreign unowned agent approval must still be refused with AgentApprovalOwner"
    );
    let deny_foreign = Intent::human(IntentKind::AgentApprovalDecide {
        owner_id: owner.clone(),
        approval_id: "ap-foreign-empty".into(),
        approved: false,
    });
    assert!(
        handle_intent(&store, deny_foreign, Timestamp(200)).is_ok(),
        "denying an unowned pending approval must remain permitted"
    );

    // 2. Optimistic DM reaction hold across immediate pre-commit `message.read` (`reactions: []`),
    //    `mine`/`by`/`is_me` parsing, and clean removal hold across stale pre-remove `message.read`.
    let conv_out = tr.fetched(
        &Fetch::first(Paged::Conversations),
        &frames()["conversation.directory"],
        Timestamp(105),
    );
    let mut dm_store = Store::new();
    let mut dm_seq = 0_u64;
    apply_all(&mut dm_store, &mut dm_seq, Timestamp(105), conv_out.events);
    let dm_ctx = ContextId::new(DM_ANA);
    let initial_read = tr.fetched(
        &Fetch::Messages(dm_ctx.clone()),
        &json!({
            "schema": "ramflux.message.read_model.v1",
            "conversation_id": DM_ANA,
            "messages": [{
                "id": "m-react-1",
                "is_own": true,
                "author": {"device_id": "dev-desk", "account_anchor": owner_anchor},
                "state": "content",
                "kind": "message",
                "text": "Test DM reaction hold",
                "hlc_ms": 1_710_000_000_000_u64,
                "reactions": [{"token": "❤️", "count": 1, "mine": false, "by": ["peer-anchor"]}],
                "receipts": [{"state": "delivered"}]
            }]
        }),
        Timestamp(110),
    );
    apply_all(&mut dm_store, &mut dm_seq, Timestamp(110), initial_read.events);
    let mid = MomentId::new(format!("msg:{DM_ANA}:m-react-1"));
    // Negative control: peer-only reaction has `mine == false`.
    assert!(matches!(
        &dm_store.moment(&mid).expect("moment").kind,
        MomentKind::Message(p)
            if p.reactions == vec![ReactionCount { token: "❤️".into(), count: 1, mine: false }]
    ));

    // Optimistic `+👍` via `effect_done(MESSAGE_REACT)` followed IMMEDIATELY by stale `message.read`
    // where `"👍"` has not yet projected (`reactions` still only has `"❤️"`): `"👍"` MUST hold!
    let opt_add = tr.effect_done(
        methods::MESSAGE_REACT,
        &json!({"context_id": DM_ANA, "moment_id": mid.as_str(), "token": "👍", "remove": false}),
        &json!({"accepted": true}),
        Timestamp(120),
    );
    apply_all(&mut dm_store, &mut dm_seq, Timestamp(120), opt_add);
    let stale_after_add = tr.fetched(
        &Fetch::Messages(dm_ctx.clone()),
        &json!({
            "schema": "ramflux.message.read_model.v1",
            "conversation_id": DM_ANA,
            "messages": [{
                "id": "m-react-1",
                "is_own": true,
                "author": {"device_id": "dev-desk", "account_anchor": owner_anchor},
                "state": "content",
                "kind": "message",
                "text": "Test DM reaction hold",
                "hlc_ms": 1_710_000_000_000_u64,
                "reactions": [{"token": "❤️", "count": 1, "mine": false, "by": ["peer-anchor"]}],
                "receipts": [{"state": "delivered"}]
            }]
        }),
        Timestamp(125),
    );
    apply_all(&mut dm_store, &mut dm_seq, Timestamp(125), stale_after_add.events);
    assert!(
        matches!(
            &dm_store.moment(&mid).expect("moment").kind,
            MomentKind::Message(p)
                if p.reactions.contains(&ReactionCount { token: "👍".into(), count: 1, mine: true })
                    && p.reactions.contains(&ReactionCount { token: "❤️".into(), count: 1, mine: false })
        ),
        "immediate stale Fetch::Messages must NOT wipe optimistic +👍 reaction"
    );

    // Authoritative `message.read` commits `"👍"` with `by: [owner_anchor]` (testing `by` / `mine` recognition):
    let committed_add = tr.fetched(
        &Fetch::Messages(dm_ctx.clone()),
        &json!({
            "schema": "ramflux.message.read_model.v1",
            "conversation_id": DM_ANA,
            "messages": [{
                "id": "m-react-1",
                "is_own": true,
                "author": {"device_id": "dev-desk", "account_anchor": owner_anchor},
                "state": "content",
                "kind": "message",
                "text": "Test DM reaction hold",
                "hlc_ms": 1_710_000_000_000_u64,
                "reactions": [
                    {"token": "❤️", "count": 1, "mine": false, "by": ["peer-anchor"]},
                    {"token": "👍", "count": 1, "by": [owner_anchor]}
                ],
                "receipts": [{"state": "delivered"}]
            }]
        }),
        Timestamp(130),
    );
    apply_all(&mut dm_store, &mut dm_seq, Timestamp(130), committed_add.events);
    assert!(matches!(
        &dm_store.moment(&mid).expect("moment").kind,
        MomentKind::Message(p)
            if p.reactions.contains(&ReactionCount { token: "👍".into(), count: 1, mine: true })
    ));

    // Optimistic `-👍` followed IMMEDIATELY by stale `message.read` that still includes `"👍"` -> stays removed!
    let opt_rem = tr.effect_done(
        methods::MESSAGE_REACT,
        &json!({"context_id": DM_ANA, "moment_id": mid.as_str(), "token": "👍", "remove": true}),
        &json!({"accepted": true}),
        Timestamp(140),
    );
    apply_all(&mut dm_store, &mut dm_seq, Timestamp(140), opt_rem);
    let stale_after_rem = tr.fetched(
        &Fetch::Messages(dm_ctx.clone()),
        &json!({
            "schema": "ramflux.message.read_model.v1",
            "conversation_id": DM_ANA,
            "messages": [{
                "id": "m-react-1",
                "is_own": true,
                "author": {"device_id": "dev-desk", "account_anchor": owner_anchor},
                "state": "content",
                "kind": "message",
                "text": "Test DM reaction hold",
                "hlc_ms": 1_710_000_000_000_u64,
                "reactions": [
                    {"token": "❤️", "count": 1, "mine": false, "by": ["peer-anchor"]},
                    {"token": "👍", "count": 1, "mine": true}
                ],
                "receipts": [{"state": "delivered"}]
            }]
        }),
        Timestamp(145),
    );
    apply_all(&mut dm_store, &mut dm_seq, Timestamp(145), stale_after_rem.events);
    assert!(
        matches!(
            &dm_store.moment(&mid).expect("moment").kind,
            MomentKind::Message(p) if !p.reactions.iter().any(|r| r.token == "👍")
        ),
        "immediate stale Fetch::Messages must NOT resurrect removed 👍 reaction"
    );

    // 3. MLS `"uploading"` send state maps cleanly without warnings, and `Fetch::GroupHistory("mls:<gid>")`
    //    strips the `"mls:"` prefix on wire and translates `MlsHistoryPage`!
    assert_eq!(
        mls_group::send_state("uploading", &json!({}), None),
        SendState::Queued(QueueReason::Unknown)
    );
    let mls_fetch = Fetch::GroupHistory(ContextId::new("mls:g-upload-test"));
    let req = mls_fetch.request(Some("acct-owner"));
    assert_eq!(req.method, "group.history");
    assert_eq!(
        req.body["group_id"], "g-upload-test",
        "Fetch::GroupHistory must strip mls: prefix before calling group.history"
    );
    let mls_translated = tr.fetched(
        &mls_fetch,
        &json!({
            "posts": [{
                "post_id": "p-up-1",
                "log_seq": 1,
                "kind": "text",
                "state": "uploading",
                "body": "Uploading post"
            }],
            "last_log_seq": 1,
            "more": false
        }),
        Timestamp(150),
    );
    assert!(
        mls_translated.events.iter().any(
            |ev| matches!(ev, DomainEvent::MlsHistoryPage { group_id, .. } if group_id == "g-upload-test")
        ),
        "Fetch::GroupHistory on mls:<gid> must emit DomainEvent::MlsHistoryPage"
    );
}

#[test]
fn round11_mls_attachment_sender_deduplicates_staged_bubble_and_object_across_both_event_orders() {
    use ramflux_desktop_core::mls_group;

    let mut tr = Translator::new(Scope::Account(AccountId::new("acct-owner")), "s");
    let mut store = Store::new();
    let mut seq = 0_u64;
    let gid = "g-mls-attach-dedup";
    let ctx = mls_group::context_id(gid);

    let tmp_dir = socket_path("r11-mls-files").with_extension("files");
    std::fs::create_dir_all(&tmp_dir).expect("files dir");
    let png_path = tmp_dir.join("group-shot.png");
    let mp4_path = tmp_dir.join("group-clip.mp4");
    let pdf_path = tmp_dir.join("group-doc.pdf");
    std::fs::write(&png_path, minimal_valid_png()).expect("write png");
    std::fs::write(&mp4_path, minimal_valid_mp4()).expect("write mp4");
    std::fs::write(&pdf_path, minimal_valid_pdf()).expect("write pdf");

    // Seed the MLS group summary in Store so `MlsHistoryPage` and `MlsGroupEvent::Post` project moments.
    let list_out = tr.fetched(
        &Fetch::first(Paged::Groups),
        &json!({
            "groups": [{
                "group_id": gid,
                "name": "QA Attachment Group",
                "member_count": 3,
                "my_role": "owner",
                "epoch": 2,
                "unread_count": 0,
                "unread_mentions": 0,
                "dissolved": false
            }],
            "next_cursor": null
        }),
        Timestamp(100),
    );
    apply_all(&mut store, &mut seq, Timestamp(100), list_out.events);

    // 1. Normal order (`media_sending` -> `media_sent` -> `Fetch::GroupHistory`) for PNG + PDF,
    //    WITH an unrelated 3rd MP4 job still uploading concurrently (negative control: must NOT be removed!).
    let png_job = SendJob {
        message: "desk-mls-png-1".to_owned(),
        context: ctx.clone(),
        group: Some(gid.to_owned()),
        items: vec![SendItem {
            object: object_id("desk-mls-png-1", 0),
            source: png_path.clone(),
            name: "group-shot.png".to_owned(),
            mime: "image/png".to_owned(),
            size: std::fs::metadata(&png_path).expect("meta").len(),
            kind: ramflux_desktop_core::MediaKind::Image,
            prebaked: None,
        }],
        caption: "PNG in MLS".to_owned(),
        mentions: Vec::new(),
        as_media: true,
        operation: "op-mls-png-1".to_owned(),
        voice_note: None,
        started_direct: None,
    };
    let pdf_job = SendJob {
        message: "desk-mls-pdf-2".to_owned(),
        context: ctx.clone(),
        group: Some(gid.to_owned()),
        items: vec![SendItem {
            object: object_id("desk-mls-pdf-2", 0),
            source: pdf_path.clone(),
            name: "group-doc.pdf".to_owned(),
            mime: "application/pdf".to_owned(),
            size: std::fs::metadata(&pdf_path).expect("meta").len(),
            kind: ramflux_desktop_core::MediaKind::Image,
            prebaked: None,
        }],
        caption: String::new(),
        mentions: Vec::new(),
        as_media: false,
        operation: "op-mls-pdf-2".to_owned(),
        voice_note: None,
        started_direct: None,
    };
    let inflight_mp4_job = SendJob {
        message: "desk-mls-mp4-inflight".to_owned(),
        context: ctx.clone(),
        group: Some(gid.to_owned()),
        items: vec![SendItem {
            object: object_id("desk-mls-mp4-inflight", 0),
            source: mp4_path.clone(),
            name: "group-clip.mp4".to_owned(),
            mime: "video/mp4".to_owned(),
            size: std::fs::metadata(&mp4_path).expect("meta").len(),
            kind: ramflux_desktop_core::MediaKind::Video,
            prebaked: None,
        }],
        caption: "MP4 uploading".to_owned(),
        mentions: Vec::new(),
        as_media: true,
        operation: "op-mls-mp4-3".to_owned(),
        voice_note: None,
        started_direct: None,
    };

    for (ts, job) in [(110, &png_job), (120, &pdf_job), (130, &inflight_mp4_job)] {
        let evs = tr.media_sending(job, Timestamp(ts));
        apply_all(&mut store, &mut seq, Timestamp(ts), evs);
    }
    assert_eq!(store.context_moments(&ctx).count(), 3, "3 staged bubbles while uploading");

    let png_sent = tr.media_sent(
        &png_job,
        &json!({ "post_id": "p-mls-png-1", "state": "sent" }),
        Timestamp(140),
    );
    apply_all(&mut store, &mut seq, Timestamp(140), png_sent);
    let pdf_sent = tr.media_sent(
        &pdf_job,
        &json!({ "post_id": "p-mls-pdf-2", "state": "committed" }),
        Timestamp(145),
    );
    apply_all(&mut store, &mut seq, Timestamp(145), pdf_sent);

    // Now `Fetch::GroupHistory` arrives with canonical posts `p-mls-png-1` (seq 1) and `p-mls-pdf-2` (seq 2).
    let hist = tr.fetched(
        &Fetch::GroupHistory(ctx.clone()),
        &json!({
            "posts": [
                {
                    "post_id": "p-mls-png-1",
                    "log_seq": 1,
                    "kind": "attachment",
                    "state": "visible",
                    "body": "PNG in MLS",
                    "author": { "anchor": "acct-owner", "display": "Me", "ai_flag": false, "is_me": true },
                    "attachments": [{
                        "attachment_id": "att-png-1",
                        "name": "group-shot.png",
                        "mime": "image/png",
                        "size": std::fs::metadata(&png_path).expect("meta").len(),
                        "state": "available"
                    }]
                },
                {
                    "post_id": "p-mls-pdf-2",
                    "log_seq": 2,
                    "kind": "attachment",
                    "state": "visible",
                    "body": "",
                    "author": { "anchor": "acct-owner", "display": "Me", "ai_flag": false, "is_me": true },
                    "attachments": [{
                        "attachment_id": "att-pdf-2",
                        "name": "group-doc.pdf",
                        "mime": "application/pdf",
                        "size": std::fs::metadata(&pdf_path).expect("meta").len(),
                        "state": "available"
                    }]
                }
            ],
            "last_log_seq": 2,
            "more": false
        }),
        Timestamp(150),
    );
    apply_all(&mut store, &mut seq, Timestamp(150), hist.events);

    // Verify strictly 1 bubble for PNG, 1 bubble for PDF, and 1 untouched in-flight bubble for MP4 (total = 3, NOT 5!).
    let ids: Vec<String> = store.context_moments(&ctx).map(|m| m.id.as_str().to_owned()).collect();
    assert_eq!(
        ids.len(),
        3,
        "PNG + PDF must deduplicate staged desk-msg-* bubbles while keeping in-flight MP4 intact, got: {ids:?}"
    );
    assert!(store.moment(&MomentId::new(format!("msg:mls:{gid}:desk-mls-png-1"))).is_none());
    assert!(store.moment(&MomentId::new(format!("msg:mls:{gid}:desk-mls-pdf-2"))).is_none());
    assert!(
        store.moment(&MomentId::new(format!("msg:mls:{gid}:desk-mls-mp4-inflight"))).is_some(),
        "negative control: unrelated in-flight attachment bubble must NOT be retired"
    );
    // Verify Files drawer (`store.objects()`) also deduplicated temporary staged objects `desk-mls-png-1#0` & `desk-mls-pdf-2#0`!
    assert!(store.object(&object_id("desk-mls-png-1", 0)).is_none());
    assert!(store.object(&object_id("desk-mls-pdf-2", 0)).is_none());
    assert!(store.object(&object_id("desk-mls-mp4-inflight", 0)).is_some());
    let canonical_png_obj = store
        .object(&mls_group::attachment_object_id(gid, "p-mls-png-1", 0))
        .expect("canonical MLS PNG object");
    assert_eq!(canonical_png_obj.transfer, TransferState::Complete);
    assert_eq!(canonical_png_obj.local_path.as_deref(), Some(png_path.to_str().unwrap()));

    // 2. Out-of-order race (`MlsGroupEvent::Post` arrives BEFORE `media_sent` RPC reply for MP4!):
    let live_mp4_event = tr.streamed(
        "group.event",
        &json!({
            "group_id": gid,
            "seq": 3,
            "kind": "post",
            "post": {
                "post_id": "p-mls-mp4-3",
                "log_seq": 3,
                "kind": "attachment",
                "state": "visible",
                "body": "MP4 uploading",
                "author": { "anchor": "acct-owner", "display": "Me", "ai_flag": false, "is_me": true },
                "attachments": [{
                    "attachment_id": "att-mp4-3",
                    "name": "group-clip.mp4",
                    "mime": "video/mp4",
                    "size": std::fs::metadata(&mp4_path).expect("meta").len(),
                    "state": "available"
                }]
            }
        }),
        ramflux_desktop_sdk::translate::stream::Frame { seq: Some(3), at: Some(1_710_000_003) },
        Timestamp(160),
    );
    apply_all(&mut store, &mut seq, Timestamp(160), live_mp4_event.events);

    // Now `media_sent` arrives AFTER the live `group.event`!
    let mp4_sent = tr.media_sent(
        &inflight_mp4_job,
        &json!({ "post_id": "p-mls-mp4-3", "state": "sent" }),
        Timestamp(165),
    );
    apply_all(&mut store, &mut seq, Timestamp(165), mp4_sent);

    let final_ids: Vec<String> =
        store.context_moments(&ctx).map(|m| m.id.as_str().to_owned()).collect();
    assert_eq!(
        final_ids.len(),
        3,
        "after PNG + PDF + out-of-order MP4 all commit, timeline must contain strictly 3 bubbles (1 each), got: {final_ids:?}"
    );
    assert!(store.moment(&MomentId::new(format!("msg:mls:{gid}:desk-mls-mp4-inflight"))).is_none());
    assert!(store.object(&object_id("desk-mls-mp4-inflight", 0)).is_none());
    let canonical_mp4_obj = store
        .object(&mls_group::attachment_object_id(gid, "p-mls-mp4-3", 0))
        .expect("canonical MLS MP4 object");
    assert_eq!(canonical_mp4_obj.transfer, TransferState::Complete);
    assert_eq!(canonical_mp4_obj.local_path.as_deref(), Some(mp4_path.to_str().unwrap()));
    assert_eq!(store.objects().count(), 3, "Files drawer must also contain strictly 3 objects");
}

#[test]
fn round12_inline_task_approval_preserves_scoped_task_approval_decision_id_while_plain_mcp_uses_reply()
 {
    let mut tr = Translator::new(Scope::Account(AccountId::new("acct-main")), "s");
    for fetch in [
        Fetch::NodeList,
        Fetch::AccountStatus(AccountId::new("acct-main")),
        Fetch::DeviceList,
        Fetch::first(Paged::Identities),
        Fetch::ContactList,
        Fetch::first(Paged::Groups),
        Fetch::first(Paged::Conversations),
    ] {
        let m = fetch.request(Some("acct-main")).method;
        let _ = tr.fetched(&fetch, &frames()[&m], Timestamp(90));
    }
    let conv = ContextId::new(DM_ANA);

    // 1. Seed a human-requested task waiting at `NeedsMe` on `task_approval_req123`.
    let bridge_task = tr.fetched(
        &Fetch::Task(conv.clone(), "prx-task-bridge-1".to_owned()),
        &json!({
            "task_id": "prx-task-bridge-1",
            "conversation_id": conv.as_str(),
            "version": 3,
            "title": "shell",
            "state": "needs_me",
            "requester": null,
            "assignee": "principal-bot",
            "steps": [{
                "id": "step-1",
                "title": "Run shell command",
                "state": "needs_me",
                "needs_me": {
                    "kind": "approval",
                    "grant_id": "task_approval_req123"
                }
            }]
        }),
        Timestamp(100),
    );
    assert!(!bridge_task.events.is_empty());

    // Positive control: `grant.approve` returns unprefixed `"approval_ramflux-prx-bridge_..."` in `decision_id`,
    // and `task_resolution` MUST preserve `"task_approval_req123"` so `QA-Bot-R4` resolves the native receipt cleanly!
    let resolved_bridge = tr
        .task_resolution(
            &ramflux_desktop_core::GrantId::new("task_approval_req123"),
            true,
            Some("approval_ramflux-prx-bridge_prx_pending_approval_raw999"),
        )
        .expect("bridge task resolution");
    assert_eq!(
        resolved_bridge["decision_id"], "task_approval_req123",
        "scoped task_approval_* grants must preserve their task_approval_ prefix in task.resolve"
    );
    assert_eq!(resolved_bridge["decision"], "resume");

    // Negative control: ordinary local MCP grants (`grant_local_1`) MUST continue using the MCP `decision_id` returned by `grant.approve`!
    let _ = tr.fetched(
        &Fetch::Task(conv.clone(), "mcp-task-local-2".to_owned()),
        &json!({
            "task_id": "mcp-task-local-2",
            "conversation_id": conv.as_str(),
            "version": 2,
            "title": "local_fs",
            "state": "needs_me",
            "requester": null,
            "assignee": "principal-bot",
            "steps": [{
                "id": "step-local",
                "title": "Read file",
                "state": "needs_me",
                "needs_me": {
                    "kind": "approval",
                    "grant_id": "grant_local_1"
                }
            }]
        }),
        Timestamp(110),
    );
    let resolved_local = tr
        .task_resolution(
            &ramflux_desktop_core::GrantId::new("grant_local_1"),
            false,
            Some("mcp_decision_exact_77"),
        )
        .expect("local mcp task resolution");
    assert_eq!(resolved_local["decision_id"], "mcp_decision_exact_77");
    assert_eq!(resolved_local["decision"], "deny");
}

#[test]
fn orphan_prx_tasks_and_replayed_stale_progress_never_inflate_needs_me_or_idle_stop_button() {
    let mut tr = Translator::new(Scope::Account(AccountId::new("acct-main")), "s");
    let mut store = Store::new();
    let mut seq = 0_u64;
    let now = Timestamp(1_798_648_000_000);

    for fetch in [
        Fetch::AccountStatus(AccountId::new("acct-main")),
        Fetch::ContactList,
        Fetch::first(Paged::Identities),
        Fetch::first(Paged::Conversations),
    ] {
        let m = fetch.request(Some("acct-main")).method;
        let out = tr.fetched(&fetch, &frames()[&m], now);
        apply_all(&mut store, &mut seq, now, out.events);
    }

    let agent_pid = ParticipantId::new("principal-ana");
    if let Some(mut p) = store.participant(&agent_pid).cloned() {
        p.kind = ParticipantKind::Agent;
        p.ai_flag = true;
        apply_all(&mut store, &mut seq, now, vec![DomainEvent::ParticipantUpserted(p)]);
    }
    let dm_ctx = ContextId::new(DM_ANA);

    // 1. Seed 2 historical orphan PRX bridge tasks matching live `h5` QA-Bot-R4 history:
    //    - `prx-timeout-1` in `needs_me` with `pending_resolution.state == "executor_timeout"` and no pending grant;
    //    - `prx-orphan-prop-2` stuck at `version: 1, state: "proposed"` across a bridge restart.
    let stale_tasks = tr.fetched(
        &Fetch::Tasks(dm_ctx.clone(), None),
        &json!({
            "tasks": [
                {
                    "task_id": "prx-timeout-1",
                    "conversation_id": DM_ANA,
                    "version": 3,
                    "title": "shell",
                    "state": "needs_me",
                    "assignee": "principal-ana",
                    "pending_resolution": {
                        "state": "executor_timeout",
                        "step_id": "approval",
                        "message_id": "msg-res-1"
                    },
                    "steps": [{
                        "id": "approval",
                        "title": "shell",
                        "state": "needs_me",
                        "needs_me": {
                            "kind": "approval",
                            "grant_id": "grant_approval_ramflux-prx-bridge_prx_pending_approval_old1"
                        }
                    }]
                },
                {
                    "task_id": "prx-orphan-prop-2",
                    "conversation_id": DM_ANA,
                    "version": 1,
                    "title": "shell",
                    "state": "proposed",
                    "assignee": "principal-ana",
                    "steps": [{
                        "id": "approval",
                        "title": "shell",
                        "state": "proposed"
                    }]
                }
            ],
            "next_cursor": null
        }),
        now,
    );
    apply_all(&mut store, &mut seq, now, stale_tasks.events);

    // Negative control A: historical orphan PRX tasks MUST NOT inflate `! N` (`needs_me_count == 0`),
    // MUST NOT report `task_awaits_user == true`, and MUST NOT light up the red `Stop` button!
    assert_eq!(selectors::needs_me_count(&store, &dm_ctx), 0);
    assert!(selectors::attention(&store).is_empty());
    assert!(!store.tasks().any(|t| selectors::task_awaits_user(&store, t)));
    assert_eq!(selectors::active_agent_turn_at(&store, &dm_ctx, now), None);

    // Negative control B: replayed historical `agent.progress` journal frame from 10 minutes ago
    // (`frame.at` older than `AGENT_PROGRESS_TTL_MS`) MUST expire immediately on startup!
    let replayed_old_progress = tr.streamed(
        "agent.progress",
        &json!({
            "conversation_id": DM_ANA,
            "agent": "principal-ana",
            "run_id": "run-old-restart",
            "idx": 1,
            "kind": "typing",
            "state": "thinking",
            "turn_id": "turn-old"
        }),
        Frame { seq: Some(30), at: Some((now.0 / 1000) - 600) },
        now,
    );
    apply_all(&mut store, &mut seq, now, replayed_old_progress.events);
    assert!(store.live_agent_progress(&dm_ctx, now).is_none());
    assert_eq!(selectors::active_agent_turn_at(&store, &dm_ctx, now), None);

    // Positive control C: a genuinely live pending PRX approval lights up `needs_me_count == 1`
    // and `task_awaits_user == true` (while STILL keeping `active_agent_turn_at == None`, because
    // a paused approval awaits Allow/Deny rather than `agent.turn.stop`), and drops back to `0`
    // immediately once decided!
    let live_approval =
        DomainEvent::AgentApprovalsUpdated(vec![ramflux_desktop_core::AgentApproval {
            approval_id: "ap-live-1".to_owned(),
            conversation_id: DM_ANA.to_owned(),
            agent: "principal-ana".to_owned(),
            tool: "shell".to_owned(),
            preview: "echo live".to_owned(),
            status: "pending".to_owned(),
            expires_at: Some((now.0 / 1000) + 900),
            decision: None,
            has_outcome: false,
        }]);
    let live_task = tr.fetched(
        &Fetch::Task(dm_ctx.clone(), "prx-live-pending-3".to_owned()),
        &json!({
            "task_id": "prx-live-pending-3",
            "conversation_id": DM_ANA,
            "version": 3,
            "title": "shell",
            "state": "needs_me",
            "assignee": "principal-ana",
            "steps": [{
                "id": "approval",
                "title": "shell",
                "state": "needs_me",
                "needs_me": {
                    "kind": "approval",
                    "grant_id": "grant_approval_ramflux-prx-bridge_prx_pending_approval_live3"
                }
            }]
        }),
        now,
    );
    apply_all(&mut store, &mut seq, now, vec![live_approval]);
    apply_all(&mut store, &mut seq, now, live_task.events);
    assert_eq!(selectors::needs_me_count(&store, &dm_ctx), 1);
    assert!(store.tasks().any(|t| selectors::task_awaits_user(&store, t)));
    assert_eq!(selectors::active_agent_turn_at(&store, &dm_ctx, now), None);

    // Once the live approval is decided/evicted, `needs_me_count` immediately returns to `0`!
    apply_all(&mut store, &mut seq, now, vec![DomainEvent::AgentApprovalsUpdated(Vec::new())]);
    assert_eq!(selectors::needs_me_count(&store, &dm_ctx), 0);
    assert!(!store.tasks().any(|t| selectors::task_awaits_user(&store, t)));

    // Positive control D: a genuinely live `agent.progress` frame (`frame.at == now`) enables `Stop`,
    // then automatically clears past `AGENT_PROGRESS_TTL_MS`!
    let fresh_progress = tr.streamed(
        "agent.progress",
        &json!({
            "conversation_id": DM_ANA,
            "agent": "principal-ana",
            "run_id": "run-live-99",
            "idx": 1,
            "kind": "typing",
            "state": "thinking",
            "turn_id": "turn-live-99"
        }),
        Frame { seq: Some(31), at: Some(now.0 / 1000) },
        now,
    );
    apply_all(&mut store, &mut seq, now, fresh_progress.events);
    assert_eq!(
        selectors::active_agent_turn_at(&store, &dm_ctx, now),
        Some(("principal-ana".to_owned(), Some("turn-live-99".to_owned())))
    );
    assert_eq!(
        selectors::active_agent_turn_at(
            &store,
            &dm_ctx,
            Timestamp(now.0 + AGENT_PROGRESS_TTL_MS + 1)
        ),
        None
    );
}
