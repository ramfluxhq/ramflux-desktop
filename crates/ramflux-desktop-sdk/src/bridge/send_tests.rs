// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Deterministic send deadlines and real fake-bus request identities.
use super::super::scope::{Ceremonies, Inbox, Link, build};
use super::*;
use crate::config::SdkConfig;
use crate::translate::Scope;
use ramflux_desktop_core::{AccountId, DomainEvent};
use ramflux_desktop_test::fake_bus::{FakeBus, Reply, socket_path};
use serde_json::json;
use std::sync::{Arc, mpsc};

fn fixture(name: &str) -> (Task, Inbox, mpsc::Receiver<super::super::Delivery>, FakeBus) {
    let path = socket_path(name);
    let fake = FakeBus::start(&path, |_, _, _| Reply::Ok(json!({"message_id":"m"})));
    let mut config = SdkConfig::new(path);
    // These daemons report no schema generation (the gate is opened by hand).
    config.schema_support = crate::config::SchemaSupport::Legacy;
    config.settings_path = None;
    config.backup_api = false;
    let (tx, rx) = mpsc::channel();
    let (phrase, _) = mpsc::channel();
    let (mut task, inbox) = build(
        config,
        Scope::Account(AccountId::new("a")),
        tx,
        Ceremonies { phrases: phrase.into(), audit: Arc::default() },
    );
    task.link = Link::Live;
    task.open_gate_for_tests();
    (task, inbox, rx, fake)
}

fn start(task: &mut Task) {
    task.start_send(
        json!({"context_id":"c","text":"hello"}),
        BusRequest::new(
            Some("a"),
            "message",
            "message.submit",
            json!({"message_id":"m","conversation_id":"c"}),
        )
        .with_operation_id("original".to_owned()),
        Vec::new(),
    );
}

fn refusal(hint: Option<u64>) -> BusError {
    BusError::from_error_body(Some(ramflux_sdk::LocalBusErrorBody {
        code: "NetworkingPending".into(),
        message: "wording is irrelevant".into(),
        retry_after_ms: hint,
        reason_code: None,
        cause: None,
        details: Some(Box::new(json!({"networking":{"state":"networking_pending"}}))),
    }))
}

fn receipt(rx: &mpsc::Receiver<super::super::Delivery>) -> Receipt {
    rx.try_iter()
        .filter_map(|d| {
            let (kind, lifecycle) = match d.event {
                DomainEvent::MomentAdded(m) => (Some(m.kind), Some(m.lifecycle)),
                DomainEvent::MomentUpdated { kind, lifecycle, .. } => (kind, lifecycle),
                _ => return None,
            };
            let Some(ramflux_desktop_core::MomentKind::Message(p)) = kind else { return None };
            let expected = match p.receipt {
                Receipt::Sent | Receipt::Delivered | Receipt::Read => {
                    ramflux_desktop_core::Lifecycle::Done
                }
                Receipt::Failed { .. } => ramflux_desktop_core::Lifecycle::Failed,
                _ => ramflux_desktop_core::Lifecycle::InProgress,
            };
            assert_eq!(lifecycle, Some(expected), "receipt and lifecycle must agree");
            Some(p.receipt)
        })
        .last()
        .expect("receipt")
}

#[tokio::test]
async fn send_while_offline_shows_waiting_with_retry_countdown_then_sends_on_live() {
    let (mut task, mut inbox, rx, fake) = fixture("offline-send");
    start(&mut task);
    // Complete the first dispatched request before injecting the typed refusal.
    let _ = inbox.internal.recv().await.expect("first request");
    task.send_done("m", Err(refusal(Some(5_000))));
    assert!(matches!(receipt(&rx), Receipt::WaitingForNode { .. }));
    let due = task.next_send_due().expect("one-shot");
    assert!(due > Instant::now() + Duration::from_secs(4));
    task.retry_sends(false);
    assert_eq!(fake.seen().len(), 1, "not before deadline");
    task.networking_event(&json!({"account_id":"a","state":"live","session":{"state":"live"}}));
    let Internal::SendDone { id, result } = inbox.internal.recv().await.expect("retry") else {
        panic!("send")
    };
    task.send_done(&id, result);
    assert_eq!(receipt(&rx), Receipt::Sent);
    let seen = fake.seen();
    assert_eq!(seen.len(), 2);
    assert_ne!(seen[0].operation_id, seen[1].operation_id);
    assert_eq!(seen[0].body, seen[1].body, "same logical message");
}

#[tokio::test]
async fn repeated_pending_reschedules_without_live_event() {
    let (mut task, mut inbox, rx, fake) = fixture("repeat-pending");
    start(&mut task);
    let _ = inbox.internal.recv().await.expect("first");
    // Account may already be Live when the method refuses pre-acceptance.
    task.networking_event(&json!({"account_id":"a","state":"live","session":{"state":"live"}}));
    task.send_done("m", Err(refusal(Some(1))));
    tokio::time::pause();
    for _ in 0..3 {
        let due = task.next_send_due().expect("each refusal rearms");
        tokio::time::advance(due.saturating_duration_since(Instant::now())).await;
        task.retry_sends(false);
        tokio::time::resume();
        let _ = inbox.internal.recv().await.expect("retry reached bus");
        tokio::time::pause();
        task.send_done("m", Err(refusal(Some(1))));
        assert!(matches!(receipt(&rx), Receipt::WaitingForNode { .. }));
    }
    assert_eq!(fake.seen().len(), 4);
    let keys: std::collections::BTreeSet<_> =
        fake.seen().iter().map(|r| r.operation_id.clone()).collect();
    assert_eq!(keys.len(), 4);
}

#[tokio::test]
async fn pending_without_hint_follows_ladder() {
    let (mut task, mut inbox, _rx, _fake) = fixture("ladder-pending");
    start(&mut task);
    let _ = inbox.internal.recv().await.expect("first");
    for delay in [2_000, 5_000, 15_000, 30_000, 60_000, 60_000] {
        let before = Instant::now();
        task.send_done("m", Err(refusal(None)));
        let after = Instant::now();
        let due = task.next_send_due().expect("deadline");
        assert!(due >= before + Duration::from_millis(delay));
        assert!(due <= after + Duration::from_millis(delay));
    }
    assert_eq!(
        pending(&BusError::daemon("NetworkingPending", "networking words")),
        None,
        "details required"
    );
    let mut wrong = refusal(Some(1));
    if let BusError::Daemon { code, .. } = &mut wrong {
        *code = "Other".into();
    }
    assert_eq!(pending(&wrong), None, "code required");
}

#[tokio::test]
async fn waiting_send_fails_after_ten_minutes_and_manual_retry_uses_new_key() {
    use ramflux_desktop_core::{
        EventEnvelope, Intent, IntentKind, MomentKind, Store, Timestamp, handle_intent,
    };
    let (mut task, mut inbox, rx, fake) = fixture("waiting-expiry");
    let frames: std::collections::BTreeMap<String, Value> =
        serde_json::from_str(include_str!("../../tests/fixtures/rfd_frames.json")).expect("frames");
    for (fetch, key) in [
        (Fetch::AccountStatus(AccountId::new("a")), "account.status"),
        (Fetch::DeviceList, "device.list"),
        (Fetch::first(crate::plan::fetch::Paged::Identities), "identity.directory"),
        (Fetch::first(crate::plan::fetch::Paged::Conversations), "conversation.directory"),
    ] {
        let out = task.translator.fetched(&fetch, &frames[key], Timestamp(0));
        task.emit(out.events);
    }
    task.start_send(
        json!({"context_id":"dm-ana","text":"hello"}),
        BusRequest::new(
            Some("a"),
            "message",
            "message.submit",
            json!({"message_id":"m","conversation_id":"dm-ana"}),
        )
        .with_operation_id("original".to_owned()),
        Vec::new(),
    );
    let _ = inbox.internal.recv().await.expect("first");
    tokio::time::pause();
    task.send_done("m", Err(refusal(Some(600_000))));
    tokio::time::advance(Duration::from_secs(599)).await;
    task.retry_sends(false);
    assert!(task.sends.contains_key("m"), "not before ten minutes");
    tokio::time::advance(Duration::from_secs(1)).await;
    task.retry_sends(false);
    assert!(task.sends.is_empty());
    let mut store = Store::new();
    for (index, d) in rx.try_iter().enumerate() {
        store.apply(&EventEnvelope::new(index as u64 + 1, d.at, d.event)).expect("project");
    }
    let moment = store.moments().find(|m| matches!(&m.kind, MomentKind::Message(p) if p.receipt == (Receipt::Failed { retryable: true }))).expect("failed").id.clone();
    let effects = handle_intent(
        &store,
        Intent::human(IntentKind::RetryMessage { moment_id: moment.clone() }),
        Timestamp(0),
    )
    .expect("manual retry");
    tokio::time::resume();
    for effect in effects {
        task.effect(effect);
    }
    // Manual retry transitions the existing failed bubble back to Sending in
    // place (no duplicate MomentAdded), while dispatching a fresh message_id
    // and operation_id on the wire.
    let mut updated = Vec::new();
    let mut added = 0usize;
    for delivery in rx.try_iter() {
        match delivery.event {
            DomainEvent::MomentAdded(_) => added += 1,
            DomainEvent::MomentUpdated { moment_id, lifecycle, kind } if moment_id == moment => {
                updated.push((lifecycle, kind));
            }
            _ => {}
        }
    }
    assert_eq!(added, 0, "manual retry must not spawn a duplicate bubble");
    assert_eq!(updated.len(), 1, "the failed bubble transitions to Sending in place");
    assert_eq!(updated[0].0, Some(ramflux_desktop_core::Lifecycle::InProgress));
    assert!(matches!(&updated[0].1, Some(MomentKind::Message(payload))
        if payload.receipt == Receipt::Sending));
    let Internal::SendDone { id, result } =
        tokio::time::timeout(Duration::from_secs(3), inbox.internal.recv())
            .await
            .expect("manual send deadline")
            .expect("manual request")
    else {
        panic!("send")
    };
    task.send_done(&id, result);
    let settled: Vec<_> = rx
        .try_iter()
        .filter_map(|delivery| match delivery.event {
            DomainEvent::MomentUpdated { moment_id, lifecycle, kind } if moment_id == moment => {
                Some((lifecycle, kind))
            }
            _ => None,
        })
        .collect();
    assert_eq!(settled.len(), 1, "the same bubble settles to Sent in place");
    assert_eq!(settled[0].0, Some(ramflux_desktop_core::Lifecycle::Done));
    assert!(matches!(&settled[0].1, Some(MomentKind::Message(payload))
        if payload.receipt == Receipt::Sent));
    let seen = fake.seen();
    assert_eq!(seen.len(), 2);
    assert_ne!(seen[0].operation_id, seen[1].operation_id);
    assert_ne!(
        seen[0].body["message_id"], seen[1].body["message_id"],
        "manual retry is a new action"
    );
}

#[tokio::test]
async fn timeout_send_is_never_retried_with_fresh_key() {
    for (name, error) in [
        ("send-timeout", BusError::Timeout),
        ("send-transport", BusError::Transport("answer lost".into())),
    ] {
        let (mut task, mut inbox, rx, fake) = fixture(name);
        start(&mut task);
        let _ = inbox.internal.recv().await.expect("first");
        task.send_done("m", Err(error));
        assert_eq!(receipt(&rx), Receipt::Failed { retryable: false });
        task.networking_event(&json!({"account_id":"a","state":"live","session":{"state":"live"}}));
        task.retry_sends(true);
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        assert_eq!(fake.seen().len(), 1, "no fresh operation after an ambiguous outcome");
        assert!(task.next_send_due().is_none());
        assert!(task.sends.is_empty());
        fake.shutdown();
    }
}

#[tokio::test]
async fn waiting_send_survives_lost_and_attaching_links_until_live_or_expiry() {
    for link in [Link::Lost, Link::Attaching] {
        for expire in [false, true] {
            let (mut task, mut inbox, rx, fake) = fixture(&format!("send-{link:?}-{expire}"));
            start(&mut task);
            let _ = inbox.internal.recv().await.expect("first");
            task.send_done("m", Err(refusal(Some(1_000))));
            task.link = link;
            let expiry = task.sends["m"].started + Duration::from_secs(600);
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(1)).await;
            task.retry_sends(false);
            assert!(matches!(receipt(&rx), Receipt::WaitingForNode { .. }));
            assert_eq!(fake.seen().len(), 1, "offline link dispatches nothing");
            assert_eq!(task.next_send_due(), Some(expiry), "no busy wake on overdue retry");
            assert_eq!(task.sends["m"].request.operation_id.as_deref(), Some("original"));
            if expire {
                tokio::time::advance(expiry.saturating_duration_since(Instant::now())).await;
                task.retry_sends(false);
                assert_eq!(receipt(&rx), Receipt::Failed { retryable: true });
                assert!(task.sends.is_empty());
                assert_eq!(fake.seen().len(), 1);
                tokio::time::resume();
            } else {
                task.link = Link::Live;
                task.retry_sends(false);
                tokio::time::resume();
                let Internal::SendDone { id, result } =
                    tokio::time::timeout(Duration::from_secs(3), inbox.internal.recv())
                        .await
                        .expect("retry deadline")
                        .expect("retry")
                else {
                    panic!("send")
                };
                task.send_done(&id, result);
                assert_eq!(receipt(&rx), Receipt::Sent);
                assert_eq!(fake.seen().len(), 2);
            }
            fake.shutdown();
        }
    }
}

#[tokio::test]
async fn unresolved_group_members_are_terminal_even_with_networking_details() {
    let (mut task, mut inbox, rx, fake) = fixture("unresolved-group-send");
    start(&mut task);
    let _ = inbox.internal.recv().await.expect("first request");
    let error = BusError::from_error_body(Some(ramflux_sdk::LocalBusErrorBody {
        code: "ValidationFailed".into(),
        message: r#"local bus error: group routes unresolved: {"group_id":"g-team","unreachable_members":["device-bo","device-zz"]}"#.into(),
        retry_after_ms: Some(1),
        reason_code: None,
        cause: None,
        details: Some(Box::new(json!({"networking":{"state":"networking_pending"}}))),
    }));
    task.send_done("m", Err(error));
    assert_eq!(receipt(&rx), Receipt::Failed { retryable: false });
    assert!(task.sends.is_empty(), "terminal refusals retain no retry entry");
    assert!(task.next_send_due().is_none(), "no retry or expiry timer");
    task.networking_event(&json!({"account_id":"a","state":"live","session":{"state":"live"}}));
    task.retry_sends(true);
    assert!(task.sends.is_empty());
    assert!(task.next_send_due().is_none());
    assert_eq!(fake.seen().len(), 1, "Live does not retry the refused request");
    fake.shutdown();
}

#[tokio::test]
async fn identity_blocked_send_is_manually_retryable_and_never_resent() {
    let (mut task, mut inbox, rx, fake) = fixture("identity-blocked");
    let frames: std::collections::BTreeMap<String, Value> =
        serde_json::from_str(include_str!("../../tests/fixtures/rfd_frames.json")).expect("frames");
    for (fetch, key) in [
        (Fetch::AccountStatus(AccountId::new("a")), "account.status"),
        (Fetch::DeviceList, "device.list"),
        (Fetch::first(crate::plan::fetch::Paged::Identities), "identity.directory"),
        (Fetch::first(crate::plan::fetch::Paged::Conversations), "conversation.directory"),
    ] {
        let out = task.translator.fetched(&fetch, &frames[key], ramflux_desktop_core::Timestamp(0));
        task.emit(out.events);
    }
    let _ = rx.try_iter().count();
    task.start_send(
        json!({"context_id":"dm-ana","text":"hello"}),
        BusRequest::new(
            Some("a"),
            "message",
            "message.submit",
            json!({"message_id":"m","conversation_id":"dm-ana"}),
        )
        .with_operation_id("original".to_owned()),
        Vec::new(),
    );
    let _ = inbox.internal.recv().await.expect("first");
    task.send_done("m", Err(BusError::daemon("identity_change_pending", "held back")));
    let events: Vec<_> = rx.try_iter().map(|d| d.event).collect();
    assert!(events.iter().any(|e| matches!(e, DomainEvent::SendBlockedByIdentity { .. })));
    let last = events
        .iter()
        .rev()
        .find_map(|e| match e {
            DomainEvent::MomentAdded(m) => Some(m.kind.clone()),
            DomainEvent::MomentUpdated { kind: Some(k), .. } => Some(k.clone()),
            _ => None,
        })
        .expect("message moment");
    assert!(
        matches!(last, ramflux_desktop_core::MomentKind::Message(p)
        if p.receipt == Receipt::Failed { retryable: true }),
        "the user may retry by hand"
    );
    assert!(task.sends.is_empty(), "nothing keeps the send for an automatic retry");
    task.networking_event(&json!({"account_id":"a","state":"live","session":{"state":"live"}}));
    task.retry_sends(true);
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    let submits = fake.seen().iter().filter(|r| r.method == "message.submit").count();
    assert_eq!(submits, 1, "never sent again by itself");
    assert!(task.next_send_due().is_none());
    fake.shutdown();
}

#[tokio::test]
async fn manual_retry_after_daemon_failure_updates_in_place_and_supersedes_old_journal_row() {
    use ramflux_desktop_core::{
        ContextId, EventEnvelope, Intent, IntentKind, Lifecycle, MomentKind, Store, Timestamp,
        handle_intent,
    };
    let (mut task, mut inbox, rx, fake) = fixture("manual-retry-in-place");
    let frames: std::collections::BTreeMap<String, Value> =
        serde_json::from_str(include_str!("../../tests/fixtures/rfd_frames.json")).expect("frames");
    for (fetch, key) in [
        (Fetch::AccountStatus(AccountId::new("a")), "account.status"),
        (Fetch::DeviceList, "device.list"),
        (Fetch::first(crate::plan::fetch::Paged::Identities), "identity.directory"),
        (Fetch::first(crate::plan::fetch::Paged::Conversations), "conversation.directory"),
    ] {
        let out = task.translator.fetched(&fetch, &frames[key], Timestamp(0));
        task.emit(out.events);
    }
    task.start_send(
        json!({"context_id":"dm-ana","text":"retry me"}),
        BusRequest::new(
            Some("a"),
            "message",
            "message.submit",
            json!({"message_id":"local-1","conversation_id":"dm-ana"}),
        )
        .with_operation_id("op-1".to_owned()),
        Vec::new(),
    );
    let _ = inbox.internal.recv().await.expect("first");
    task.send_done("local-1", Err(BusError::daemon("DeliveryFailed", "relay unreachable")));
    let mut store = Store::new();
    let mut seq = 0u64;
    for d in rx.try_iter() {
        seq += 1;
        store.apply(&EventEnvelope::new(seq, d.at, d.event)).expect("project");
    }
    // Reconcile a stale journal row persisted by the failed attempt.
    let stale_journal = json!({
        "messages": [{
            "id": "daemon-old",
            "is_own": true,
            "state": "content",
            "kind": "message",
            "text": "retry me",
            "hlc_ms": 100,
            "journal_sequence": 1,
            "delivery_state": "failed",
            "receipts": [],
            "author": { "device_id": "dev-self" }
        }]
    });
    let out = task.translator.fetched(
        &Fetch::Messages(ContextId::new("dm-ana")),
        &stale_journal,
        Timestamp(101),
    );
    for event in out.events {
        seq += 1;
        store.apply(&EventEnvelope::new(seq, Timestamp(101), event)).expect("project");
    }
    let failed_moment = store
        .moments()
        .find(|m| matches!(&m.kind, MomentKind::Message(p) if p.receipt == Receipt::Failed { retryable: true }))
        .expect("daemon failure is retryable")
        .id
        .clone();
    let effects = handle_intent(
        &store,
        Intent::human(IntentKind::RetryMessage { moment_id: failed_moment.clone() }),
        Timestamp(102),
    )
    .expect("retry allowed");
    for effect in effects {
        task.effect(effect);
    }
    let mut sending_updates = 0usize;
    for d in rx.try_iter() {
        assert!(!matches!(d.event, DomainEvent::MomentAdded(_)), "no duplicate bubble on retry");
        if matches!(
            &d.event,
            DomainEvent::MomentUpdated {
                moment_id,
                lifecycle: Some(Lifecycle::InProgress),
                kind: Some(MomentKind::Message(p)),
            } if *moment_id == failed_moment && p.receipt == Receipt::Sending
        ) {
            sending_updates += 1;
        }
        seq += 1;
        store.apply(&EventEnvelope::new(seq, d.at, d.event)).expect("project");
    }
    assert_eq!(sending_updates, 1);
    let Internal::SendDone { id, result } =
        tokio::time::timeout(Duration::from_secs(3), inbox.internal.recv())
            .await
            .expect("retry deadline")
            .expect("retry result")
    else {
        panic!("send")
    };
    task.send_done(&id, result);
    for d in rx.try_iter() {
        assert!(!matches!(d.event, DomainEvent::MomentAdded(_)), "no duplicate bubble on success");
        seq += 1;
        store.apply(&EventEnvelope::new(seq, d.at, d.event)).expect("project");
    }
    // Subsequent journal fetch containing both the superseded old failed row
    // and the new succeeded row must keep a single Sent bubble.
    let refresh_journal = json!({
        "messages": [
            {
                "id": "daemon-old",
                "is_own": true,
                "state": "content",
                "kind": "message",
                "text": "retry me",
                "hlc_ms": 100,
                "journal_sequence": 1,
                "delivery_state": "failed",
                "receipts": [],
                "author": { "device_id": "dev-self" }
            },
            {
                "id": "m",
                "is_own": true,
                "state": "content",
                "kind": "message",
                "text": "retry me",
                "hlc_ms": 105,
                "journal_sequence": 2,
                "receipts": [],
                "author": { "device_id": "dev-self" }
            }
        ]
    });
    let out = task.translator.fetched(
        &Fetch::Messages(ContextId::new("dm-ana")),
        &refresh_journal,
        Timestamp(106),
    );
    for event in out.events {
        assert!(!matches!(event, DomainEvent::MomentAdded(_)), "no duplicate bubble on refresh");
        seq += 1;
        store.apply(&EventEnvelope::new(seq, Timestamp(106), event)).expect("project");
    }
    let msg = store.moment(&failed_moment).expect("retried moment stays in store");
    assert_eq!(msg.lifecycle, Lifecycle::Done);
    assert!(matches!(&msg.kind, MomentKind::Message(p) if p.receipt == Receipt::Sent));
    assert_eq!(
        store.moments().filter(|m| store.body(&m.id) == Some("retry me")).count(),
        1,
        "exactly one bubble for the retried message"
    );
    fake.shutdown();
}
/// A daemon for media sends: prepares accept their bytes (a prepare begun
/// again under its operation is already sealed), the transfer controls
/// answer, and `conversation.send` answers with `send` (counted).
fn media_daemon(
    name: &str,
    send: impl Fn(usize) -> Reply + Send + Sync + 'static,
) -> (FakeBus, std::path::PathBuf) {
    let path = socket_path(name);
    let begun = Arc::new(parking_lot::Mutex::new(std::collections::BTreeSet::new()));
    let sends = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let fake = FakeBus::start(&path, move |method, _, body| match method {
        "attachment.enable" => Reply::Ok(json!({ "enabled": true })),
        "attachment.prepare.begin" => {
            let operation = body["operation_id"].as_str().unwrap_or_default().to_owned();
            let index = operation.rsplit(':').next().unwrap_or("0").to_owned();
            let again = !begun.lock().insert(operation);
            Reply::Ok(json!({
                "prepare_id": format!("prep-{index}"), "generation": 1,
                "state": if again { "sealed" } else { "accepting" },
                "accepted_through": 0, "max_chunk": 524_288,
            }))
        }
        "attachment.prepare.chunk" | "attachment.prepare.finish" => {
            Reply::Ok(json!({ "state": "accepting" }))
        }
        "attachment.transfer.pause" => Reply::Ok(json!({ "paused": true })),
        "attachment.transfer.resume" => Reply::Ok(json!({ "paused": false })),
        "attachment.transfer.list" => Reply::Ok(json!({ "transfers": [
            { "prepare_id": "prep-0", "paused": false, "total_bytes": 1_000, "unique_bytes": 400 },
        ] })),
        "conversation.send" => send(sends.fetch_add(1, std::sync::atomic::Ordering::SeqCst)),
        _ => Reply::Ok(json!({})),
    });
    (fake, path)
}

/// An account task on `path` whose media folder is under `dir`.
fn media_task(
    path: std::path::PathBuf,
    dir: &std::path::Path,
) -> (Task, Inbox, mpsc::Receiver<super::super::Delivery>) {
    let mut config = SdkConfig::new(path);
    config.schema_support = crate::config::SchemaSupport::Legacy;
    config.settings_path = Some(dir.join("settings.json"));
    config.backup_api = false;
    let (tx, rx) = mpsc::channel();
    let (phrase, _) = mpsc::channel();
    let (mut task, inbox) = build(
        config,
        Scope::Account(AccountId::new("a")),
        tx,
        Ceremonies { phrases: phrase.into(), audit: Arc::default() },
    );
    task.link = Link::Live;
    task.open_gate_for_tests();
    // The account's stream is open: the media engine may act for it.
    task.resume_media();
    (task, inbox, rx)
}

fn media_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("rf-media-send-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    dir
}

/// A send of two PNGs (re-encoded, with facts and a thumbnail), as one
/// album message under operation `op`. (A picture that cannot be cleaned is
/// never sent in an album, so both are real pictures.)
fn album_job(dir: &std::path::Path) -> crate::plan::media::SendJob {
    use crate::plan::media::{SendItem, SendJob, object_id};
    let picture = dir.join("photo.png");
    std::fs::write(&picture, ramflux_desktop_test::v1_fixtures::REAL_PNG).expect("png");
    let clip = dir.join("second.png");
    std::fs::write(&clip, ramflux_desktop_test::v1_fixtures::REAL_PNG).expect("png");
    let item = |index: u64, source: std::path::PathBuf, mime: &str| SendItem {
        object: object_id("desk-msg-album", index),
        name: source.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_owned(),
        size: std::fs::metadata(&source).map_or(0, |m| m.len()),
        source,
        mime: mime.to_owned(),
        kind: ramflux_desktop_core::MediaKind::Image,
        prebaked: None,
    };
    SendJob {
        message: "desk-msg-album".to_owned(),
        context: ramflux_desktop_core::ContextId::new("c"),
        group: None,
        items: vec![item(0, picture, "image/png"), item(1, clip, "image/png")],
        caption: "two".to_owned(),
        mentions: Vec::new(),
        as_media: true,
        operation: "op".to_owned(),
        voice_note: None,
        started_direct: None,
    }
}

/// Applies the media notes the running jobs send until `done` holds.
async fn media_until(task: &mut Task, inbox: &mut Inbox, mut done: impl FnMut(&Task) -> bool) {
    while !done(task) {
        let note = match tokio::time::timeout(Duration::from_secs(10), inbox.internal.recv()).await
        {
            Ok(note) => note.expect("open"),
            Err(_) => panic!(
                "no media note in time: {:?} {:?}",
                state_of(task, "desk-msg-album#0"),
                state_of(task, "desk-msg-album#1")
            ),
        };
        if let Internal::Media(note) = note {
            task.on_media(note);
        }
    }
}

fn state_of(task: &Task, object: &str) -> Option<ramflux_desktop_core::TransferState> {
    task.translator.transfer_of(&ramflux_desktop_core::ObjectId::new(object)).cloned()
}

#[tokio::test]
async fn an_album_sends_once_with_facts_follows_transfer_events_and_pauses() {
    use ramflux_desktop_core::{Fraction, TransferState};
    let dir = media_dir("album");
    let (fake, path) = media_daemon("media-album", |_| {
        Reply::Ok(
            json!({ "message_id": "m-album", "delivery_state": "submitted", "deliveries": [] }),
        )
    });
    fake.hold_next_answer("conversation.send");
    let (mut task, mut inbox, _rx) = media_task(path, &dir);
    let job = album_job(&dir);
    task.media(crate::plan::media::Job::Send(Box::new(job.clone())));
    assert!(matches!(state_of(&task, "desk-msg-album#0"), Some(TransferState::Preparing { .. })));
    let size = job.items[0].size;
    media_until(&mut task, &mut inbox, |t| {
        matches!(state_of(t, "desk-msg-album#1"), Some(TransferState::Transferring { .. }))
    })
    .await;
    let seen = fake.seen();
    let begins: Vec<_> = seen.iter().filter(|s| s.method == "attachment.prepare.begin").collect();
    assert_eq!(begins.len(), 2);
    assert_eq!(begins[0].body["operation_id"], "op:0");
    assert_eq!(begins[1].body["operation_id"], "op:1");
    assert!(
        begins[0].body["file_name"].as_str().is_some_and(|n| n.starts_with("IMG_")),
        "a re-encoded picture goes under a generated name"
    );
    let finish = seen.iter().find(|s| s.method == "attachment.prepare.finish").expect("finish");
    assert_eq!((finish.body["width"].as_u64(), finish.body["height"].as_u64()), (Some(1), Some(1)));
    assert_eq!(finish.body["animated"], false);
    assert_eq!(finish.body["thumbnail"]["mime_type"], "image/jpeg");
    // The message send: both prepares, the caption, the durable key.
    let held =
        (0..200).find_map(|_| fake.seen().into_iter().find(|s| s.method == "conversation.send"));
    let send = held.expect("the message send");
    assert_eq!(send.body["prepares"].as_array().map(Vec::len), Some(2));
    assert_eq!(send.body["text"], "two");
    assert_eq!(send.operation_id.as_deref(), Some("op:send"));
    // Transfer snapshots drive the share; a lower count does not go back.
    let snapshot = |done: u64| {
        json!({ "direction": "upload", "prepare_id": "prep-0", "phase": "uploading",
            "generation": 1, "uploaded_bytes": done, "total_bytes": 1_000 })
    };
    task.transfer_changed(&snapshot(600));
    task.transfer_changed(&snapshot(500));
    let object = ramflux_desktop_core::ObjectId::new("desk-msg-album#0");
    assert_eq!(
        state_of(&task, "desk-msg-album#0"),
        Some(TransferState::Transferring { transferred: Fraction::of(6, 10).of_bytes(size) })
    );
    // Pause: every prepare of the message, held at its share, kept in the
    // outbox for a restart.
    task.media(crate::plan::media::Job::Pause { object: object.clone() });
    assert!(matches!(state_of(&task, "desk-msg-album#0"), Some(TransferState::Paused { .. })));
    let outbox = dir.join("media").join("a").join("outbox").join("op");
    let entry = std::fs::read_to_string(outbox.join("entry.json")).expect("outbox entry");
    assert!(entry.contains("\"user_paused\":true"));
    assert!(!entry.contains("two"), "the caption stays in memory");
    for _ in 0..200 {
        if fake.seen().iter().filter(|s| s.method == "attachment.transfer.pause").count() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let pauses: Vec<_> = fake
        .seen()
        .into_iter()
        .filter(|s| s.method == "attachment.transfer.pause")
        .map(|s| s.body["prepare_id"].clone())
        .collect();
    assert_eq!(pauses, vec![json!("prep-0"), json!("prep-1")]);
    task.media(crate::plan::media::Job::Resume { object: object.clone() });
    assert!(matches!(
        state_of(&task, "desk-msg-album#0"),
        Some(TransferState::Transferring { transferred }) if transferred > 0
    ));
    fake.release_held_answer();
    media_until(&mut task, &mut inbox, |t| {
        matches!(state_of(t, "desk-msg-album#1"), Some(TransferState::Complete))
    })
    .await;
    assert!(!outbox.exists(), "a sent message leaves no outbox entry");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_send_that_lost_the_daemon_continues_under_the_same_operation() {
    use ramflux_desktop_core::TransferState;
    let dir = media_dir("lost");
    let (fake, path) = media_daemon("media-lost", |attempt| match attempt {
        0 => Reply::Error("ValidationFailed", "stream_closed: the relay stream closed".to_owned()),
        _ => Reply::Ok(json!({ "message_id": "m-lost", "delivery_state": "submitted" })),
    });
    let (mut task, mut inbox, _rx) = media_task(path, &dir);
    let mut job = album_job(&dir);
    job.items.truncate(1);
    task.media(crate::plan::media::Job::Send(Box::new(job)));
    // The first send stops on a closed stream: it waits, not "not sent".
    media_until(&mut task, &mut inbox, |t| t.sends_waiting() == 1).await;
    assert!(matches!(
        state_of(&task, "desk-msg-album#0"),
        Some(TransferState::Transferring { .. })
    ));
    // The relay is back: the same operation, the same prepares, no restage.
    task.networking_event(&json!({"account_id":"a","state":"live","session":{"state":"live"}}));
    media_until(&mut task, &mut inbox, |t| {
        matches!(state_of(t, "desk-msg-album#0"), Some(TransferState::Complete))
    })
    .await;
    let seen = fake.seen();
    let sends: Vec<_> = seen.iter().filter(|s| s.method == "conversation.send").collect();
    assert_eq!(sends.len(), 2);
    assert_eq!(sends[0].operation_id, sends[1].operation_id, "the same durable operation");
    assert_eq!(sends[0].body, sends[1].body, "the same prepares and caption");
    assert_eq!(seen.iter().filter(|s| s.method == "attachment.prepare.chunk").count(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

// The restart of the desktop with a paused send is in `bridge::media`'s
// tests, against a fake that follows core.

fn seed_dm_ana_directory(task: &mut Task) {
    let mut frames: std::collections::BTreeMap<String, Value> =
        serde_json::from_str(include_str!("../../tests/fixtures/rfd_frames.json")).expect("frames");
    let mut dm_bo = frames["conversation.directory"]["conversations"][0].clone();
    dm_bo["id"] = json!("dm-bo");
    dm_bo["title"] = json!("Bo");
    frames.get_mut("conversation.directory").expect("conv dir")["conversations"]
        .as_array_mut()
        .expect("rows")
        .push(dm_bo);
    for (fetch, key) in [
        (Fetch::AccountStatus(AccountId::new("a")), "account.status"),
        (Fetch::DeviceList, "device.list"),
        (Fetch::first(crate::plan::fetch::Paged::Identities), "identity.directory"),
        (Fetch::first(crate::plan::fetch::Paged::Conversations), "conversation.directory"),
    ] {
        let out = task.translator.fetched(&fetch, &frames[key], ramflux_desktop_core::Timestamp(0));
        task.emit(out.events);
    }
}

fn drain_to_store(
    rx: &mpsc::Receiver<super::super::Delivery>,
    store: &mut ramflux_desktop_core::Store,
    seq: &mut u64,
) -> Vec<DomainEvent> {
    let mut events = Vec::new();
    for d in rx.try_iter() {
        *seq += 1;
        events.push(d.event.clone());
        store
            .apply(&ramflux_desktop_core::EventEnvelope::new(*seq, d.at, d.event))
            .expect("project");
    }
    events
}

#[tokio::test]
async fn async_text_send_reconciles_cmi_to_wire_id_with_single_bubble_and_upgrades_receipt() {
    use crate::plan::Known as _;
    use ramflux_desktop_core::{
        ContextId, Intent, IntentKind, Lifecycle, MomentKind, Store, Timestamp, handle_intent,
    };

    let path = socket_path("async-text-dm-single-bubble");
    let fake = FakeBus::start(&path, |method, _, body| match method {
        "conversation.send" => Reply::Ok(json!({
            "message_id": null,
            "client_message_id": "cmi-901",
            "conversation_id": body["conversation_id"],
            "delivery_state": "pending",
            "reason": "submitting",
            "deliveries": []
        })),
        _ => Reply::Ok(json!({})),
    });
    let mut config = SdkConfig::new(path);
    config.schema_support = crate::config::SchemaSupport::Legacy;
    config.settings_path = None;
    config.backup_api = false;
    let (tx, rx) = mpsc::channel();
    let (phrase, _) = mpsc::channel();
    let (mut task, mut inbox) = build(
        config,
        Scope::Account(AccountId::new("a")),
        tx,
        Ceremonies { phrases: phrase.into(), audit: Arc::default() },
    );
    task.link = Link::Live;
    task.open_gate_for_tests();
    seed_dm_ana_directory(&mut task);

    let mut store = Store::new();
    let mut seq = 0u64;
    let _ = drain_to_store(&rx, &mut store, &mut seq);

    let effects = handle_intent(
        &store,
        Intent::human(IntentKind::SendMessage {
            context_id: ContextId::new("dm-ana"),
            text: "???".into(),
        }),
        Timestamp(10),
    )
    .expect("send intent");
    for effect in effects {
        task.effect(effect);
    }

    let Internal::SendDone { id, result } = inbox.internal.recv().await.expect("send done") else {
        panic!("expected SendDone");
    };
    let wire_op = fake
        .seen()
        .iter()
        .find(|s| s.method == "conversation.send")
        .and_then(|s| s.operation_id.clone())
        .expect("wire operation_id recorded");
    task.send_done(&id, result);

    let events = drain_to_store(&rx, &mut store, &mut seq);
    assert!(
        events.iter().any(|e| matches!(
            e,
            DomainEvent::EffectSucceeded { method }
                if method == ramflux_desktop_core::methods::SEND_MESSAGE
        )),
        "composer clears as soon as daemon accepts pending send"
    );
    let dm_moments: Vec<_> =
        store.moments().filter(|m| m.context_id == ContextId::new("dm-ana")).collect();
    assert_eq!(dm_moments.len(), 1, "optimistic bubble exists once");
    let local_moment_id = dm_moments[0].id.clone();
    assert_eq!(dm_moments[0].lifecycle, Lifecycle::InProgress);
    assert!(
        matches!(&dm_moments[0].kind, MomentKind::Message(p) if p.receipt == Receipt::Sending),
        "pending fast-accept must stay Sending, not premature single-check Sent"
    );

    // An in-flight send in `dm-ana` must NOT block own-row history loads in another context `dm-bo`.
    let other_read = json!({
        "schema": "ramflux.message.read_model.v1",
        "snapshot_sequence": 3,
        "next_before": null,
        "messages": [{
            "id": "wire-other-ctx",
            "is_own": true,
            "state": "content",
            "kind": "message",
            "text": "other conversation history",
            "hlc_ms": 50,
            "journal_sequence": 3,
            "receipts": [],
            "author": { "device_id": "dev-self" }
        }]
    });
    let other_out = task.translator.fetched(
        &Fetch::Messages(ContextId::new("dm-bo")),
        &other_read,
        Timestamp(11),
    );
    task.emit(other_out.events);
    let _ = drain_to_store(&rx, &mut store, &mut seq);
    assert_eq!(
        store.moments().filter(|m| m.context_id == ContextId::new("dm-bo")).count(),
        1,
        "per-context sending guard never blocks unrelated conversations"
    );

    // Daemon finishes background sealing with distinct wire_id != client_message_id.
    task.send_changed(&json!({
        "operation_id": wire_op,
        "client_message_id": "cmi-901",
        "message_id": "wire-sealed-901",
        "conversation_id": "dm-ana",
        "delivery_state": "submitted",
        "deliveries": [{ "target": "dev-ana", "state": "submitted", "message_id": "wire-sealed-901" }]
    }));
    let _ = drain_to_store(&rx, &mut store, &mut seq);

    let dm_moments: Vec<_> =
        store.moments().filter(|m| m.context_id == ContextId::new("dm-ana")).collect();
    assert_eq!(dm_moments.len(), 1, "still strictly 1 bubble after send.changed");
    assert_eq!(dm_moments[0].id, local_moment_id);
    assert_eq!(dm_moments[0].lifecycle, Lifecycle::Done);
    assert!(matches!(&dm_moments[0].kind, MomentKind::Message(p) if p.receipt == Receipt::Sent));
    assert_eq!(
        task.translator.message_target(&local_moment_id).map(|t| t.daemon_id.as_str()),
        Some("wire-sealed-901"),
        "reply/edit/delete target immediately resolves sealed wire_id"
    );

    // Subsequent read-model page lists ONLY `id: "wire-sealed-901"` (no `client_message_id`),
    // first without peer receipts, then with a peer `delivered` receipt (✓✓).
    for (snap, receipts, expected_receipt) in [
        (10u64, json!([]), Receipt::Sent),
        (11u64, json!([{ "device_id": "dev-ana", "state": "delivered" }]), Receipt::Delivered),
    ] {
        let page = json!({
            "schema": "ramflux.message.read_model.v1",
            "snapshot_sequence": snap,
            "next_before": null,
            "messages": [{
                "id": "wire-sealed-901",
                "is_own": true,
                "state": "content",
                "kind": "message",
                "text": "???",
                "hlc_ms": 1000,
                "journal_sequence": snap,
                "receipts": receipts,
                "author": { "device_id": "dev-self" }
            }]
        });
        let out = task.translator.fetched(
            &Fetch::Messages(ContextId::new("dm-ana")),
            &page,
            Timestamp(20 + snap as i64),
        );
        task.emit(out.events);
        let _ = drain_to_store(&rx, &mut store, &mut seq);
        let dm_moments: Vec<_> =
            store.moments().filter(|m| m.context_id == ContextId::new("dm-ana")).collect();
        assert_eq!(dm_moments.len(), 1, "read-model sync must never spawn a second bubble");
        assert_eq!(dm_moments[0].id, local_moment_id);
        assert!(
            matches!(&dm_moments[0].kind, MomentKind::Message(p) if p.receipt == expected_receipt),
            "expected {expected_receipt:?}, got {:?}",
            dm_moments[0].kind
        );
    }

    fake.shutdown();
}

#[tokio::test]
async fn out_of_order_read_model_before_send_changed_never_leaves_two_bubbles() {
    use crate::plan::Known as _;
    use ramflux_desktop_core::{ContextId, MomentId, MomentKind, Store, Timestamp};

    let (mut task, mut inbox, rx, fake) = fixture("async-out-of-order-dedup");
    seed_dm_ana_directory(&mut task);
    let mut store = Store::new();
    let mut seq = 0u64;
    let _ = drain_to_store(&rx, &mut store, &mut seq);

    // Case A: `message.read` arrives while the accepted send is still pending in `sending`,
    // BEFORE `conversation.send.changed` delivers `wire-race-a`.
    task.start_send_with_id(
        "desk-msg-race-a".into(),
        json!({ "context_id": "dm-ana", "text": "race-a" }),
        BusRequest::new(
            Some("a"),
            "conversation",
            "conversation.send",
            json!({ "conversation_id": "dm-ana", "text": "race-a" }),
        )
        .with_operation_id("op-race-a".into()),
        vec![Fetch::Messages(ContextId::new("dm-ana"))],
    );
    let _ = inbox.internal.recv().await.expect("dispatched race-a");
    task.send_done(
        "desk-msg-race-a",
        Ok(json!({
            "message_id": null,
            "client_message_id": "cmi-race-a",
            "conversation_id": "dm-ana",
            "delivery_state": "pending",
            "reason": "submitting"
        })),
    );
    let _ = drain_to_store(&rx, &mut store, &mut seq);

    let early_page_a = json!({
        "schema": "ramflux.message.read_model.v1",
        "snapshot_sequence": 21,
        "next_before": null,
        "messages": [{
            "id": "wire-race-a",
            "is_own": true,
            "state": "content",
            "kind": "message",
            "text": "race-a",
            "hlc_ms": 2000,
            "journal_sequence": 21,
            "receipts": [{ "device_id": "dev-ana", "state": "delivered" }],
            "author": { "device_id": "device-me" }
        }]
    });
    let early_out = task.translator.fetched(
        &Fetch::Messages(ContextId::new("dm-ana")),
        &early_page_a,
        Timestamp(21),
    );
    task.emit(early_out.events);
    let _ = drain_to_store(&rx, &mut store, &mut seq);
    assert_eq!(
        store.moments().filter(|m| m.context_id == ContextId::new("dm-ana")).count(),
        1,
        "early read-model row before send.changed must not add a second bubble"
    );

    task.send_changed(&json!({
        "operation_id": "op-race-a",
        "client_message_id": "cmi-race-a",
        "message_id": "wire-race-a",
        "conversation_id": "dm-ana",
        "delivery_state": "submitted"
    }));
    let refresh_out = task.translator.fetched(
        &Fetch::Messages(ContextId::new("dm-ana")),
        &early_page_a,
        Timestamp(22),
    );
    task.emit(refresh_out.events);
    let _ = drain_to_store(&rx, &mut store, &mut seq);
    let moments_a: Vec<_> =
        store.moments().filter(|m| m.context_id == ContextId::new("dm-ana")).collect();
    assert_eq!(moments_a.len(), 1);
    assert_eq!(moments_a[0].id, MomentId::new("msg:dm-ana:desk-msg-race-a"));
    assert!(
        matches!(&moments_a[0].kind, MomentKind::Message(p) if p.receipt == Receipt::Delivered)
    );

    // Case B: Forced duplicate-projection safety net — even if `msg:dm-ana:wire-race-b`
    // was already projected into `Translator` & `Store` before `wire-race-b` was bound
    // (for example, if `sending` had been cleared before `send.changed` arrived),
    // `reconcile_wire_message_id` must emit `MomentRemoved` for the wire duplicate and
    // collapse `Store` back to 1 canonical bubble.
    task.start_send_with_id(
        "desk-msg-race-b".into(),
        json!({ "context_id": "dm-ana", "text": "race-b" }),
        BusRequest::new(
            Some("a"),
            "conversation",
            "conversation.send",
            json!({ "conversation_id": "dm-ana", "text": "race-b" }),
        )
        .with_operation_id("op-race-b".into()),
        vec![Fetch::Messages(ContextId::new("dm-ana"))],
    );
    let _ = inbox.internal.recv().await.expect("dispatched race-b");
    task.send_done(
        "desk-msg-race-b",
        Ok(json!({
            "message_id": null,
            "client_message_id": "cmi-race-b",
            "conversation_id": "dm-ana",
            "delivery_state": "pending",
            "reason": "submitting"
        })),
    );
    // Force-clear `sending` to simulate an unguarded read-model projection before `send.changed`.
    task.translator.clear_sending("desk-msg-race-b");
    let page_with_unmapped_b = json!({
        "schema": "ramflux.message.read_model.v1",
        "snapshot_sequence": 25,
        "next_before": null,
        "messages": [
            {
                "id": "wire-race-b",
                "is_own": true,
                "state": "content",
                "kind": "message",
                "text": "race-b",
                "hlc_ms": 2500,
                "journal_sequence": 25,
                "receipts": [{ "device_id": "dev-ana", "state": "delivered" }],
                "author": { "device_id": "device-me" }
            },
            {
                "id": "wire-race-a",
                "is_own": true,
                "state": "content",
                "kind": "message",
                "text": "race-a",
                "hlc_ms": 2000,
                "journal_sequence": 21,
                "receipts": [{ "device_id": "dev-ana", "state": "delivered" }],
                "author": { "device_id": "device-me" }
            }
        ]
    });
    let dup_out = task.translator.fetched(
        &Fetch::Messages(ContextId::new("dm-ana")),
        &page_with_unmapped_b,
        Timestamp(25),
    );
    task.emit(dup_out.events);
    let _ = drain_to_store(&rx, &mut store, &mut seq);
    assert!(
        store.moment(&MomentId::new("msg:dm-ana:wire-race-b")).is_some(),
        "precondition: unguarded projection inserted wire-race-b"
    );

    // Now `send.changed` arrives and reconciles `cmi-race-b` -> `wire-race-b`.
    task.send_changed(&json!({
        "operation_id": "op-race-b",
        "client_message_id": "cmi-race-b",
        "message_id": "wire-race-b",
        "conversation_id": "dm-ana",
        "delivery_state": "submitted"
    }));
    let post_out = task.translator.fetched(
        &Fetch::Messages(ContextId::new("dm-ana")),
        &page_with_unmapped_b,
        Timestamp(26),
    );
    task.emit(post_out.events);
    let events = drain_to_store(&rx, &mut store, &mut seq);
    assert!(
        events.iter().any(|e| matches!(
            e,
            DomainEvent::MomentRemoved { moment_id }
                if *moment_id == MomentId::new("msg:dm-ana:wire-race-b")
        )),
        "MomentRemoved must evict the duplicate wire bubble"
    );
    assert!(store.moment(&MomentId::new("msg:dm-ana:wire-race-b")).is_none());
    let b_moments: Vec<_> =
        store.moments().filter(|m| store.body(&m.id) == Some("race-b")).collect();
    assert_eq!(b_moments.len(), 1, "strictly 1 bubble remains for race-b");
    assert_eq!(b_moments[0].id, MomentId::new("msg:dm-ana:desk-msg-race-b"));
    assert!(
        matches!(&b_moments[0].kind, MomentKind::Message(p) if p.receipt == Receipt::Delivered)
    );
    assert_eq!(
        task.translator
            .message_target(&MomentId::new("msg:dm-ana:desk-msg-race-b"))
            .map(|t| t.daemon_id.as_str()),
        Some("wire-race-b")
    );

    fake.shutdown();
}

#[tokio::test]
async fn async_text_send_failure_transitions_in_place_to_failed_never_fake_sent() {
    use ramflux_desktop_core::{ContextId, Lifecycle, MomentId, MomentKind, Store, Timestamp};

    let (mut task, mut inbox, rx, fake) = fixture("async-text-send-failed-neg-ctrl");
    seed_dm_ana_directory(&mut task);
    let mut store = Store::new();
    let mut seq = 0u64;
    let _ = drain_to_store(&rx, &mut store, &mut seq);

    task.start_send_with_id(
        "desk-msg-fail-1".into(),
        json!({ "context_id": "dm-ana", "text": "must fail cleanly" }),
        BusRequest::new(
            Some("a"),
            "conversation",
            "conversation.send",
            json!({ "conversation_id": "dm-ana", "text": "must fail cleanly" }),
        )
        .with_operation_id("op-fail-1".into()),
        vec![Fetch::Messages(ContextId::new("dm-ana"))],
    );
    let _ = inbox.internal.recv().await.expect("dispatched fail-1");
    task.send_done(
        "desk-msg-fail-1",
        Ok(json!({
            "message_id": null,
            "client_message_id": "cmi-fail-1",
            "conversation_id": "dm-ana",
            "delivery_state": "pending",
            "reason": "submitting"
        })),
    );
    let _ = drain_to_store(&rx, &mut store, &mut seq);

    // Async delivery fails after sealing `wire-fail-1` locally.
    task.send_changed(&json!({
        "operation_id": "op-fail-1",
        "client_message_id": "cmi-fail-1",
        "message_id": "wire-fail-1",
        "conversation_id": "dm-ana",
        "delivery_state": "failed",
        "deliveries": [{ "target": "dev-ana", "state": "failed", "error_code": "relay_unreachable" }]
    }));
    let _ = drain_to_store(&rx, &mut store, &mut seq);

    let canonical = MomentId::new("msg:dm-ana:desk-msg-fail-1");
    let moment = store.moment(&canonical).expect("failed moment present");
    assert_eq!(moment.lifecycle, Lifecycle::Failed);
    assert!(
        matches!(&moment.kind, MomentKind::Message(p) if p.receipt == Receipt::Failed { retryable: true }),
        "async failed send must immediately turn red/Failed, never stay Sending or Sent"
    );

    // Even if a subsequent read-model page lists `wire-fail-1` without an explicit
    // `delivery_state: "failed"` field (empty receipts), `failed_ids` keeps it Failed!
    let journal_page = json!({
        "schema": "ramflux.message.read_model.v1",
        "snapshot_sequence": 30,
        "next_before": null,
        "messages": [{
            "id": "wire-fail-1",
            "is_own": true,
            "state": "content",
            "kind": "message",
            "text": "must fail cleanly",
            "hlc_ms": 3000,
            "journal_sequence": 30,
            "receipts": [],
            "author": { "device_id": "dev-self" }
        }]
    });
    let out = task.translator.fetched(
        &Fetch::Messages(ContextId::new("dm-ana")),
        &journal_page,
        Timestamp(31),
    );
    task.emit(out.events);
    let _ = drain_to_store(&rx, &mut store, &mut seq);

    let dm_moments: Vec<_> =
        store.moments().filter(|m| m.context_id == ContextId::new("dm-ana")).collect();
    assert_eq!(dm_moments.len(), 1, "strictly 1 bubble after journal refresh");
    assert_eq!(dm_moments[0].id, canonical);
    assert_eq!(dm_moments[0].lifecycle, Lifecycle::Failed);
    assert!(
        matches!(&dm_moments[0].kind, MomentKind::Message(p) if p.receipt == Receipt::Failed { retryable: true }),
        "journal refresh without peer receipts must never turn a failed async send into fake ✓"
    );

    fake.shutdown();
}

#[tokio::test]
async fn reconnect_send_status_reconciles_accepted_text_send_when_stream_missed_event() {
    use ramflux_desktop_core::{ContextId, Lifecycle, MomentId, MomentKind, Store};

    let (mut task, mut inbox, rx, fake) = fixture("async-reconnect-send-status");
    seed_dm_ana_directory(&mut task);
    let mut store = Store::new();
    let mut seq = 0u64;
    let _ = drain_to_store(&rx, &mut store, &mut seq);

    task.start_send_with_id(
        "desk-msg-recon-1".into(),
        json!({ "context_id": "dm-ana", "text": "settled during disconnect" }),
        BusRequest::new(
            Some("a"),
            "conversation",
            "conversation.send",
            json!({ "conversation_id": "dm-ana", "text": "settled during disconnect" }),
        )
        .with_operation_id("op-recon-1".into()),
        vec![Fetch::Messages(ContextId::new("dm-ana"))],
    );
    let _ = inbox.internal.recv().await.expect("dispatched recon-1");
    task.send_done(
        "desk-msg-recon-1",
        Ok(json!({
            "message_id": null,
            "client_message_id": "cmi-recon-1",
            "conversation_id": "dm-ana",
            "delivery_state": "pending",
            "reason": "submitting"
        })),
    );
    let _ = drain_to_store(&rx, &mut store, &mut seq);

    // Reconnect snapshot runs `Fetch::PendingSends` and finds the send already left `sends`.
    let _ = task.on_read(&Fetch::PendingSends, Ok(json!({ "sends": [] })));
    assert!(
        task.read_recovery.running.contains_key(&Fetch::SendStatus("op-recon-1".into())),
        "reconcile_accepted_sends must dispatch Fetch::SendStatus for finished accepted send"
    );

    // `Fetch::SendStatus` answers completed with sealed `wire-recon-1`.
    let _ = task.on_read(
        &Fetch::SendStatus("op-recon-1".into()),
        Ok(json!({
            "phase": "completed",
            "delivered": true,
            "cancelled": false,
            "message_id": "wire-recon-1",
            "deliveries": []
        })),
    );
    let _ = drain_to_store(&rx, &mut store, &mut seq);

    let moment = store.moment(&MomentId::new("msg:dm-ana:desk-msg-recon-1")).expect("settled");
    assert_eq!(moment.lifecycle, Lifecycle::Done);
    assert!(matches!(&moment.kind, MomentKind::Message(p) if p.receipt == Receipt::Sent));
    assert!(task.accepted_sends.is_empty());

    fake.shutdown();
}
