// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Starting a direct conversation: the first message goes out as
//! `message.submit` under a fresh conversation id, to the route the identity
//! directory lists for the contact (its commitment and the first device with
//! a verified key and a delivery target). Without such a device the start is
//! refused, naming what is missing; nothing is guessed. Against a fake
//! daemon the conversation is shown once the submission was accepted, with
//! its first message.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use common::*;
use ramflux_desktop_core::{
    AccountId, ContextId, ContextKind, DomainEvent, Effect, FailureCode, MomentId, Source as _,
    methods,
};
use ramflux_desktop_sdk::bus::BusRequest;
use ramflux_desktop_sdk::directory::Directory;
use ramflux_desktop_sdk::plan::fetch::{Fetch, Paged};
use ramflux_desktop_sdk::plan::{Known, Plan, plan};
use ramflux_desktop_sdk::translate::reason::key;
use serde_json::{Value, json};

struct Listed(Directory);

impl Known for Listed {
    fn context_kind(&self, context: &ContextId) -> Option<ContextKind> {
        (context.as_str() == "dm-ana").then_some(ContextKind::Direct)
    }
    fn self_device(&self) -> Option<&str> {
        Some("device-me")
    }
    fn daemon_grant_id(&self, _: &str) -> Option<&str> {
        None
    }
    fn directory(&self) -> Option<&Directory> {
        Some(&self.0)
    }
}

fn start_body(context: &str, participant: &str) -> Value {
    json!({
        "context_id": context,
        "participant_id": participant,
        "text": "Hello Ana",
        "title": "Ana",
        "proposed_by": "Human",
        "confirmed_by": null,
    })
}

fn planned_with(directory: Directory, body: Value) -> Plan {
    let effect = Effect::Call { method: methods::CONVERSATION_START.to_owned(), body };
    plan(Some(&AccountId::new("acct-main")), effect, &Listed(directory)).plan
}

fn refusal(plan: Plan) -> String {
    match plan {
        Plan::Refuse { code: FailureCode::UnsupportedByBackend, message } => message,
        other => panic!("a refusal with a reason expected, got {other:?}"),
    }
}

const NEW: &str = "0f3c2a91-5b7e-4d0a-9c1e-2f4b6d8a0c13";

#[test]
fn the_first_message_goes_over_conversation_send() {
    // 1. When `conversation.directory` already lists a direct conversation for
    //    `principal-ana` (`dm-ana`), `start()` resolves `dm-ana` directly.
    let Plan::Call { request, refresh } =
        planned_with(common::directory(), start_body(NEW, "principal-ana"))
    else {
        panic!("one request expected");
    };
    let request: BusRequest = request;
    assert_eq!(request.method, "conversation.send");
    assert_eq!(request.sdk_api, "conversation");
    assert!(request.operation_id.is_some(), "a start carries a retry key");
    let body = request.wire_body();
    assert_eq!(body, json!({ "conversation_id": "dm-ana", "text": "Hello Ana" }));
    assert!(body.get("recipient_device_id").is_none());
    assert!(body.get("federation").is_none());
    assert_eq!(
        refresh,
        [Fetch::first(Paged::Conversations), Fetch::Messages(ContextId::new("dm-ana"))]
    );

    // 2. When no direct conversation is listed yet and both principals hold
    //    canonical 32-byte base64url root commitments, `start()` derives the
    //    canonical `dm:<blake3>` conversation id instead of sending random `NEW`.
    let own_root = ramflux_protocol::encode_base64url([0x11; 32]);
    let peer_root = ramflux_protocol::encode_base64url([0x22; 32]);
    let expected_dm =
        ramflux_protocol::message::dm_scope::derive(&own_root, &peer_root).expect("dm scope");
    let mut canonical_dir = common::directory();
    canonical_dir.conversations.clear();
    canonical_dir.self_commitment = Some(own_root);
    canonical_dir.identities.get_mut("principal-ana").expect("ana").commitment = Some(peer_root);
    let Plan::Call { request: derived_req, refresh: derived_refresh } =
        planned_with(canonical_dir, start_body(NEW, "principal-ana"))
    else {
        panic!("derived request expected");
    };
    assert_eq!(
        derived_req.wire_body(),
        json!({ "conversation_id": expected_dm, "text": "Hello Ana" })
    );
    assert_eq!(
        derived_refresh,
        [Fetch::first(Paged::Conversations), Fetch::Messages(ContextId::new(&expected_dm))]
    );
}

#[test]
fn any_verified_device_with_a_target_allows_starting() {
    let mut directory = common::directory();
    // Cy has two devices; the first loses its target, the second keeps it.
    let cy = directory.identities.get_mut("principal-cy").expect("cy");
    cy.devices[0].target = None;
    let Plan::Call { request, .. } = planned_with(directory, start_body(NEW, "principal-cy"))
    else {
        panic!("one request expected");
    };
    assert_eq!(request.method, "conversation.send");
    assert_eq!(request.wire_body(), json!({ "conversation_id": NEW, "text": "Hello Ana" }));
}

#[test]
fn a_missing_route_is_refused_with_what_is_missing() {
    let named = |reason: &str| format!("{reason} {{\"name\":\"Ana\"}}");
    let unknown = refusal(planned_with(common::directory(), start_body(NEW, "principal-zed")));
    assert_eq!(unknown, named(key::START_NO_IDENTITY));

    let mut no_target = common::directory();
    no_target.identities.get_mut("principal-ana").expect("ana").devices[0].target = None;
    let reason = refusal(planned_with(no_target, start_body(NEW, "principal-ana")));
    assert_eq!(reason, named(key::START_NO_TARGET));

    let mut unverified = common::directory();
    unverified.identities.get_mut("principal-ana").expect("ana").devices[0].signing_key = None;
    let reason = refusal(planned_with(unverified, start_body(NEW, "principal-ana")));
    assert_eq!(reason, named(key::START_UNVERIFIED_KEY));

    let mut no_commitment = common::directory();
    no_commitment.identities.get_mut("principal-ana").expect("ana").commitment = None;
    let reason = refusal(planned_with(no_commitment, start_body(NEW, "principal-ana")));
    assert_eq!(reason, key::NO_COMMITMENT);
}

#[test]
fn a_known_conversation_is_never_started_again() {
    let plan = planned_with(common::directory(), start_body("dm-ana", "principal-ana"));
    assert!(matches!(plan, Plan::Refuse { .. }), "{plan:?}");
}

/// The fixture's conversation directory, plus the new conversation with Cy once
/// `started` is set (as the daemon records it from the submission).
fn conversations(started: bool) -> Value {
    let mut frame = frames()["conversation.directory"].clone();
    if started {
        let mut row = frame["conversations"][0].clone();
        row["id"] = json!(NEW);
        row["title"] = json!("Cy");
        row["participants"] = json!(["principal-cy", "principal-me"]);
        row["unread_count"] = json!(0);
        row["is_unread"] = json!(false);
        frame["conversations"].as_array_mut().expect("rows").push(row);
    }
    frame
}

fn new_messages() -> Value {
    let record = json!({
        "conversation_id": NEW, "message_id": "desk-msg-first", "sender_id": "device-me",
        "encrypted_body": b"Hello Ana".to_vec(), "deleted": false, "created_at": 1_790_000_200,
        "receipts": [],
    });
    ramflux_desktop_test::fake_read_model::page(NEW, &[record], "device-me")
}

#[test]
fn a_started_conversation_is_shown_with_its_first_message() {
    let path = socket_path("startdm");
    let started = Arc::new(AtomicBool::new(false));
    let flag = started.clone();
    let fake = FakeBus::start(&path, move |method, _, body| match method {
        "conversation.send" => {
            flag.store(true, Ordering::SeqCst);
            Reply::Ok(json!({
                "message_id": "desk-msg-first",
                "client_message_id": "desk-msg-first",
                "conversation_id": body["conversation_id"],
                "delivery_state": "submitted",
                "deliveries": []
            }))
        }
        "conversation.directory" => Reply::Ok(conversations(flag.load(Ordering::SeqCst))),
        "message.read" if body["conversation_id"] == NEW => Reply::Ok(new_messages()),
        _ => fixture(method),
    });
    let hub = hub(&path);
    let mut account = Fed::new(hub.account_source(AccountId::new("acct-main")));
    account.until("the identities", |s, _| {
        s.context(&ContextId::new("dm-ana")).is_some()
            && s.participant(&"principal-cy".into()).is_some()
    });
    let mut start_cy = start_body(NEW, "principal-cy");
    start_cy["title"] = json!("Cy");
    account
        .source
        .submit(Effect::Call { method: methods::CONVERSATION_START.to_owned(), body: start_cy });
    let id = ContextId::new(NEW);
    account.until("the new conversation", |s, _| s.context(&id).is_some());
    let context = account.store.context(&id).cloned().expect("context");
    assert_eq!(context.kind, ContextKind::Direct);
    assert_eq!(context.title, "Cy");
    account.source.focus(Some(&id));
    let first = MomentId::new(format!("msg:{NEW}:desk-msg-first"));
    account.until("the first message", |s, _| s.body(&first).is_some());
    assert_eq!(account.store.body(&first), Some("Hello Ana"));
    account.settle(400);
    assert!(account.store.context(&id).is_some(), "the directory row keeps it");
    assert!(
        !account.envelopes.iter().any(|e| matches!(
            &e.event, DomainEvent::ContextRemoved { context_id } if *context_id == id
        )),
        "never removed while the directory caught up"
    );
    let submits: Vec<_> =
        fake.seen().into_iter().filter(|s| s.method == "conversation.send").collect();
    assert_eq!(submits.len(), 1);
    assert_eq!(submits[0].body["conversation_id"], NEW);
    drop(account);
    fake.shutdown();
}

/// A listing the daemon read before the start can reach the source after a
/// newer one that already lists the conversation (requests share one
/// connection and are answered as they finish). That older listing is out
/// of date and must not remove what the newer one listed.
#[test]
fn a_listing_read_before_the_start_and_answered_last_removes_nothing() {
    let path = socket_path("startlate");
    let started = Arc::new(AtomicBool::new(false));
    let hold = Arc::new(AtomicBool::new(false));
    let (flag, held) = (started.clone(), hold.clone());
    let fake = FakeBus::start(&path, move |method, _, body| match method {
        "conversation.send" => {
            flag.store(true, Ordering::SeqCst);
            Reply::Ok(json!({
                "message_id": "desk-msg-first",
                "client_message_id": "desk-msg-first",
                "conversation_id": body["conversation_id"],
                "delivery_state": "submitted",
                "deliveries": []
            }))
        }
        "conversation.directory" => {
            let listed = flag.load(Ordering::SeqCst);
            let frame = conversations(listed);
            // Read now, answered after the start and its own listing.
            if held.load(Ordering::SeqCst) && !listed {
                Reply::Slow(Duration::from_millis(600), frame)
            } else {
                Reply::Ok(frame)
            }
        }
        "message.read" if body["conversation_id"] == NEW => Reply::Ok(new_messages()),
        _ => fixture(method),
    });
    fake.enable_stream();
    let hub = hub(&path);
    let mut account = Fed::new(hub.account_source(AccountId::new("acct-main")));
    account.until("the identities", |s, _| {
        s.context(&ContextId::new("dm-ana")).is_some()
            && s.participant(&"principal-ana".into()).is_some()
    });
    account.until("stream", |_, _| fake.streaming("acct-main"));
    account.settle(50);
    hold.store(true, Ordering::SeqCst);
    let mark = fake.seen().len();
    fake.publish("acct-main", "conversation.changed", json!({"conversation_id":"dm-ana"}));
    account.until("a listing read before the start", |_, _| {
        fake.seen().iter().skip(mark).any(|s| s.method == "conversation.directory")
    });
    let mut start_cy = start_body(NEW, "principal-cy");
    start_cy["title"] = json!("Cy");
    account
        .source
        .submit(Effect::Call { method: methods::CONVERSATION_START.to_owned(), body: start_cy });
    let id = ContextId::new(NEW);
    account.until("a listing read after the start", |_, _| {
        let seen = fake.seen();
        seen.iter().position(|s| s.method == "conversation.send").is_some_and(|submit| {
            seen[submit + 1..].iter().any(|s| s.method == "conversation.directory")
        })
    });
    account.until("the new conversation", |s, _| s.context(&id).is_some());
    // The held listing arrives now.
    account.settle(1_000);
    assert!(account.store.context(&id).is_some(), "still shown");
    assert!(
        !account.envelopes.iter().any(|e| matches!(
            &e.event, DomainEvent::ContextRemoved { context_id } if *context_id == id
        )),
        "an older listing answered last removes nothing"
    );
    drop(account);
    fake.shutdown();
}

#[test]
fn a_refused_start_reports_the_reason_and_creates_nothing() {
    let path = socket_path("startno");
    let fake = FakeBus::start(&path, |method, _, _| fixture(method));
    let hub = hub(&path);
    let mut account = Fed::new(hub.account_source(AccountId::new("acct-main")));
    account.until("the identities", |s, _| s.participant(&"principal-ana".into()).is_some());
    account.source.submit(Effect::Call {
        method: methods::CONVERSATION_START.to_owned(),
        body: start_body(NEW, "principal-zed"),
    });
    account.until("the refusal", |s, _| !s.failures().is_empty());
    let failure = account.store.failures().last().cloned().expect("failure");
    assert_eq!(failure.method, methods::CONVERSATION_START);
    assert!(failure.message.starts_with(key::START_NO_IDENTITY), "{}", failure.message);
    assert!(account.store.context(&ContextId::new(NEW)).is_none());
    assert!(!fake.seen().iter().any(|s| s.method == "conversation.send"), "nothing was sent");
    drop(account);
    fake.shutdown();
}

#[test]
fn async_pending_start_and_followup_dms_render_single_bubbles_across_send_changed() {
    use ramflux_desktop_core::{Intent, IntentKind, MomentKind, Receipt, Timestamp, handle_intent};
    use std::sync::Mutex;

    let path = socket_path("startdm-async-flight");
    let rows: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let seq_gen = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let rows_bus = rows.clone();
    let seq_bus = seq_gen.clone();

    let fake = FakeBus::start(&path, move |method, _, body| match method {
        "conversation.send" => {
            let n = seq_bus.fetch_add(1, Ordering::SeqCst) + 1;
            Reply::Ok(json!({
                "message_id": null,
                "client_message_id": format!("cmi-{n}"),
                "conversation_id": body["conversation_id"],
                "delivery_state": "pending",
                "reason": "submitting",
                "deliveries": []
            }))
        }
        "conversation.directory" => {
            let started = !rows_bus.lock().expect("rows").is_empty();
            Reply::Ok(conversations(started))
        }
        "message.read" if body["conversation_id"] == NEW => {
            let stored = rows_bus.lock().expect("rows").clone();
            Reply::Ok(ramflux_desktop_test::fake_read_model::page(NEW, &stored, "device-me"))
        }
        _ => fixture(method),
    });
    fake.enable_stream();
    let hub = hub(&path);
    let mut account = Fed::new(hub.account_source(AccountId::new("acct-main")));
    account.until("identities & stream", |s, _| {
        s.context(&ContextId::new("dm-ana")).is_some()
            && s.participant(&"principal-ana".into()).is_some()
            && fake.streaming("acct-main")
    });

    // 1. Async CONVERSATION_START (`message_id: null, delivery_state: "pending"` -> `send.changed`).
    let mut start_cy = start_body(NEW, "principal-cy");
    start_cy["title"] = json!("Cy");
    account
        .source
        .submit(Effect::Call { method: methods::CONVERSATION_START.to_owned(), body: start_cy });
    let conv_id = ContextId::new(NEW);
    account.until("optimistic started context", |s, _| s.context(&conv_id).is_some());
    account.until("first conversation.send admitted on fake bus", |_, _| {
        seq_gen.load(Ordering::SeqCst) >= 1
    });
    account.source.focus(Some(&conv_id));

    rows.lock().expect("rows").push(json!({
        "conversation_id": NEW,
        "message_id": "wire-first-1",
        "sender_id": "device-me",
        "encrypted_body": b"Hello Ana".to_vec(),
        "deleted": false,
        "created_at": 1_790_000_200,
        "receipts": [{ "device_id": "device-ana", "state": "delivered" }],
    }));
    fake.publish(
        "acct-main",
        "conversation.send.changed",
        json!({
            "operation_id": "op-start-1",
            "client_message_id": "cmi-1",
            "message_id": "wire-first-1",
            "conversation_id": NEW,
            "delivery_state": "submitted",
            "deliveries": []
        }),
    );
    let first_moment = MomentId::new(format!("msg:{NEW}:wire-first-1"));
    account.until("first message sealed", |s, _| s.body(&first_moment) == Some("Hello Ana"));

    // 2. Two live follow-up text DMs matching the back-to-back async fast-accept repro.
    for (idx, text_body, wire_id, cmi) in [
        (2u64, "???", "wire-owner-2", "cmi-2"),
        (3u64, "All clear, continue testing", "wire-owner-3", "cmi-3"),
    ] {
        let effects = handle_intent(
            &account.store,
            Intent::human(IntentKind::SendMessage {
                context_id: conv_id.clone(),
                text: text_body.to_owned(),
            }),
            Timestamp(1_000 + idx as i64),
        )
        .expect("send message");
        for effect in effects {
            account.source.submit(effect);
        }
        account.until("optimistic Sending bubble", |s, _| {
            s.moments().any(|m| {
                m.context_id == conv_id
                    && s.body(&m.id) == Some(text_body)
                    && matches!(&m.kind, MomentKind::Message(p) if p.receipt == Receipt::Sending)
            })
        });
        assert_eq!(
            account
                .store
                .moments()
                .filter(|m| m.context_id == conv_id && account.store.body(&m.id) == Some(text_body))
                .count(),
            1,
            "strictly 1 bubble while pending for {text_body}"
        );

        // Wait until FakeBus has actually processed the `conversation.send` RPC (`seq_gen == idx`)
        // before reading `send_op` and publishing `conversation.send.changed`; otherwise under
        // heavy runner scheduling load `seen().rfind("conversation.send")` can grab the previous
        // message's `operation_id` before this send reaches FakeBus.
        account.until("conversation.send admitted on fake bus", |_, _| {
            seq_gen.load(Ordering::SeqCst) >= idx
        });

        rows.lock().expect("rows").push(json!({
            "conversation_id": NEW,
            "message_id": wire_id,
            "sender_id": "device-me",
            "encrypted_body": text_body.as_bytes().to_vec(),
            "deleted": false,
            "created_at": 1_790_000_200 + idx,
            "receipts": [{ "device_id": "device-ana", "state": "delivered" }],
        }));
        let send_op = fake
            .seen()
            .into_iter()
            .rfind(|s| s.method == "conversation.send")
            .and_then(|s| s.operation_id)
            .expect("wire op");
        fake.publish(
            "acct-main",
            "conversation.send.changed",
            json!({
                "operation_id": send_op,
                "client_message_id": cmi,
                "message_id": wire_id,
                "conversation_id": NEW,
                "delivery_state": "submitted",
                "deliveries": []
            }),
        );
        account.until("in-place upgrade to Delivered (✓✓)", |s, _| {
            s.moments().any(|m| {
                m.context_id == conv_id
                    && s.body(&m.id) == Some(text_body)
                    && matches!(&m.kind, MomentKind::Message(p) if p.receipt == Receipt::Delivered)
            })
        });
        account.settle(80);
        let matching: Vec<_> = account
            .store
            .moments()
            .filter(|m| m.context_id == conv_id && account.store.body(&m.id) == Some(text_body))
            .collect();
        assert_eq!(
            matching.len(),
            1,
            "must render strictly 1 bubble for {text_body}, got {matching:?}"
        );
    }

    assert_eq!(
        account.store.moments().filter(|m| m.context_id == conv_id).count(),
        3,
        "conversation holds exactly 3 unique messages with zero phantom duplicates"
    );
    drop(account);
    fake.shutdown();
}
