// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Actual framed sends during settled idle, failure backoff and action
//! refreshes, and the sends a scope still makes as it ends.
use super::*;
use crate::bus::stream::{StreamEnd, Streamed};
use ramflux_desktop_core::{AccountId, SyncMode};
use ramflux_desktop_test::fake_bus::{FakeBus, Reply, socket_path};
use serde_json::json;

fn task(path: &std::path::Path, scope: Scope) -> (Task, Inbox, std_mpsc::Receiver<Delivery>) {
    let mut config = SdkConfig::new(path);
    // These daemons report no schema generation (the gate is opened by hand).
    config.schema_support = crate::config::SchemaSupport::Legacy;
    config.call_api = false;
    config.backup_api = true;
    let (out, delivered) = std_mpsc::channel();
    let (phrases, _) = std_mpsc::channel();
    let (task, inbox) =
        build(config, scope, out, Ceremonies { phrases: phrases.into(), audit: Arc::default() });
    (task, inbox, delivered)
}

async fn pump(task: &mut Task, inbox: &mut Inbox, done: impl Fn(&Task) -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        while let Ok(status) = inbox.connection_states.try_recv() {
            task.connection_changed(status);
        }
        while let Ok(read) = inbox.internal.try_recv() {
            task.internal(read);
        }
        while let Ok(event) = inbox.streamed.try_recv() {
            task.on_streamed(event);
        }
        while let Ok(event) = inbox.jobs.try_recv() {
            task.on_jobs(event);
        }
        task.tick();
        if done(task) {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "bridge settles");
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_micros(100));
    }
}

async fn settle(task: &mut Task, inbox: &mut Inbox) {
    pump(task, inbox, |t| {
        t.read_recovery.running.is_empty()
            && t.snapshot_task.is_none()
            && t.jobs == super::super::jobs::Jobs::Open
    })
    .await;
}

fn data_count(fake: &FakeBus, mark: usize) -> usize {
    fake.seen()[mark..]
        .iter()
        .filter(|r| !matches!(r.method.as_str(), "bus.subscribe" | "subscription.open"))
        .count()
}

#[tokio::test(start_paused = true)]
async fn no_periodic_requests_when_idle() {
    let path = socket_path("settled-idle");
    let fake = FakeBus::start(&path, |_, _, _| Reply::Ok(json!({})));
    fake.enable_stream();
    let (mut task, mut inbox, _deliveries) =
        task(&path, Scope::Account(AccountId::new("acct-main")));
    task.snapshot();
    pump(&mut task, &mut inbox, |t| {
        t.sync.mode == SyncMode::Stream
            && t.read_recovery.running.is_empty()
            && t.snapshot_task.is_none()
    })
    .await;
    settle(&mut task, &mut inbox).await;
    // Attach, stream-head and job-open reads finished before this window.
    let mark = fake.seen().len();
    for _ in 0..600 {
        tokio::time::advance(Duration::from_secs(1)).await;
        task.tick();
        settle(&mut task, &mut inbox).await;
    }
    assert_eq!(data_count(&fake, mark), 0, "zero data requests over ten minutes");
    assert_eq!(fake.seen().len() - mark, 0, "zero subscription/setup/control requests");
}

#[tokio::test(start_paused = true)]
async fn failed_stream_only_reopens_subscription_without_data_polls() {
    let path = socket_path("failed-idle");
    let fake = FakeBus::start(&path, |_, _, _| Reply::Ok(json!({})));
    let (mut task, mut inbox, _deliveries) =
        task(&path, Scope::Account(AccountId::new("acct-main")));
    task.snapshot();
    pump(&mut task, &mut inbox, |t| t.sync.mode == SyncMode::Off && t.sync.open_at.is_some()).await;
    settle(&mut task, &mut inbox).await;
    let mark = fake.seen().len();
    let mut prev_wait =
        task.sync.open_at.expect("scheduled").saturating_duration_since(Instant::now());
    let base = task.config.reconnect_backoff;
    assert!(
        prev_wait >= base && prev_wait <= base + base / 8,
        "initial unsupported wait uses backoff base: {prev_wait:?}"
    );
    for attempt in 1..=5 {
        let before_due = prev_wait.saturating_sub(Duration::from_millis(1));
        tokio::time::advance(before_due).await;
        task.tick();
        tokio::task::yield_now().await;
        assert_eq!(fake.seen().len() - mark, attempt - 1, "no attempt before backoff");
        tokio::time::advance(Duration::from_millis(1)).await;
        task.tick();
        pump(&mut task, &mut inbox, |t| t.sync.open_at.is_some()).await;
        assert_eq!(fake.seen().len() - mark, attempt);
        assert_eq!(data_count(&fake, mark), 0, "refusals never start data polls");
        let next_wait =
            task.sync.open_at.expect("rescheduled").saturating_duration_since(Instant::now());
        assert!(
            next_wait > prev_wait,
            "unsupported backoff must grow: {prev_wait:?} -> {next_wait:?}"
        );
        assert!(next_wait <= UNSUPPORTED_BACKOFF_CAP, "capped at 60s: {next_wait:?}");
        prev_wait = next_wait;
    }
    fake.enable_stream();
    tokio::time::advance(prev_wait).await;
    task.tick();
    pump(&mut task, &mut inbox, |t| {
        t.sync.mode == SyncMode::Stream && t.read_recovery.running.is_empty()
    })
    .await;
    // Recovery action reads settle, then restart the healthy observation window.
    let mark = fake.seen().len();
    tokio::time::advance(Duration::from_secs(600)).await;
    task.tick();
    settle(&mut task, &mut inbox).await;
    assert_eq!(data_count(&fake, mark), 0);
    assert_eq!(fake.seen().len() - mark, 0);
    // Connection loss resets to exponential base (1s..1.125s with bounded jitter).
    task.on_streamed(Streamed::Ended(StreamEnd::Lost(BusError::Timeout)));
    let lost_wait =
        task.sync.open_at.expect("lost retry").saturating_duration_since(Instant::now());
    assert!(
        lost_wait >= base && lost_wait <= base + base / 8,
        "first lost wait starts at exponential base: {lost_wait:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn daemon_scope_refreshes_on_actions_not_timers() {
    let path = socket_path("daemon-actions");
    let fake = FakeBus::start(&path, |_, _, _| Reply::Ok(json!({"accounts":[]})));
    let (mut daemon, mut inbox, _deliveries) = task(&path, Scope::Daemon);
    daemon.snapshot();
    settle(&mut daemon, &mut inbox).await;
    let mark = fake.seen().len();
    tokio::time::advance(Duration::from_secs(600)).await;
    daemon.tick();
    settle(&mut daemon, &mut inbox).await;
    assert_eq!(fake.seen().len(), mark);
    daemon.on_effect_done("account.unlock", &json!({}), None, Ok(json!({})), vec![]);
    settle(&mut daemon, &mut inbox).await;
    let methods: Vec<_> = fake.seen()[mark..].iter().map(|r| r.method.clone()).collect();
    assert_eq!(methods.len(), 2);
    assert!(methods.contains(&"daemon.status".into()) && methods.contains(&"account.list".into()));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (mut account, _, _delivered) = task(&path, Scope::Account(AccountId::new("acct-main")));
    account.daemon_refresh = Some(tx);
    account.on_streamed(Streamed::Opened { head_seq: 0, floor_seq: 0 });
    assert!(
        matches!(rx.try_recv(), Ok(super::super::DaemonNotice::Refresh)),
        "every stream reopen refreshes daemon"
    );
    account.on_streamed(Streamed::Event {
        seq: Some(1),
        at: None,
        topic: "account.state".into(),
        body: json!({}),
    });
    assert!(
        matches!(rx.try_recv(), Ok(super::super::DaemonNotice::Refresh)),
        "account.state refreshes daemon"
    );
}

#[tokio::test(start_paused = true)]
async fn ordinary_disconnect_is_observed_without_data_requests() {
    let path = socket_path("ordinary-idle-close");
    let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = sent.clone();
    let fake = FakeBus::start(&path, move |_, _, _| {
        count.fetch_add(1, Ordering::SeqCst);
        Reply::Ok(json!({}))
    });
    let (mut daemon, mut inbox, delivered) = task(&path, Scope::Daemon);
    daemon.config.backup_api = false;
    daemon.snapshot();
    pump(&mut daemon, &mut inbox, |t| {
        t.link == Link::Live && t.snapshot_task.is_none() && t.read_recovery.running.is_empty()
    })
    .await;
    delivered.try_iter().for_each(drop);
    let before = sent.load(Ordering::SeqCst);
    fake.shutdown();
    pump(&mut daemon, &mut inbox, |t| t.transport_disconnected && t.link == Link::Lost).await;
    assert_eq!(daemon.link, Link::Lost, "ordinary EOF schedules independent recovery");
    assert!(
        delivered.try_iter().any(|d| matches!(
            d.event,
            DomainEvent::SourceStatusChanged(SourceStatus::Disconnected)
        ))
    );
    daemon.internal(daemon.fetched_now((Fetch::DaemonStatus, None, Ok(json!({})))));
    assert!(
        !delivered
            .try_iter()
            .any(|d| matches!(d.event, DomainEvent::SourceStatusChanged(SourceStatus::Connected))),
        "late pre-EOF reply cannot restore connectivity"
    );
    let mut prev_wait = daemon.reconnect_at.saturating_duration_since(Instant::now());
    for _ in 0..3 {
        tokio::time::advance(prev_wait).await;
        daemon.tick();
        pump(&mut daemon, &mut inbox, |t| t.link == Link::Lost && t.snapshot_task.is_none()).await;
        assert_eq!(sent.load(Ordering::SeqCst), before, "down daemon receives no frames");
        let next_wait = daemon.reconnect_at.saturating_duration_since(Instant::now());
        assert!(next_wait > prev_wait, "reconnect backoff grows: {prev_wait:?} -> {next_wait:?}");
        assert!(next_wait <= RECONNECT_BACKOFF_CAP, "reconnect backoff is capped: {next_wait:?}");
        prev_wait = next_wait;
    }
    let restarted = FakeBus::start(&path, |_, _, _| Reply::Ok(json!({})));
    tokio::time::advance(prev_wait.saturating_sub(Duration::from_millis(1))).await;
    daemon.tick();
    assert!(restarted.seen().is_empty(), "reconnect respects backoff");
    tokio::time::advance(Duration::from_millis(1)).await;
    daemon.tick();
    pump(&mut daemon, &mut inbox, |t| t.link == Link::Live && t.snapshot_task.is_none()).await;
    let methods: Vec<_> = restarted.seen().iter().map(|r| r.method.clone()).collect();
    assert_eq!(methods.len(), 3, "exactly one full daemon snapshot: {methods:?}");
    for method in ["daemon.status", "account.list", "node.list"] {
        assert!(methods.iter().any(|m| m == method), "snapshot includes {method}");
    }
    tokio::time::advance(Duration::from_secs(600)).await;
    daemon.tick();
    assert_eq!(restarted.seen().len(), 3, "no recurring snapshot");
}

#[tokio::test(start_paused = true)]
async fn daemon_eof_with_only_locked_account_reconnects_and_refreshes_nodes_without_jobs() {
    let path = socket_path("daemon-locked-restart");
    let mut frames: std::collections::BTreeMap<String, serde_json::Value> =
        serde_json::from_str(include_str!("../../tests/fixtures/rfd_frames.json")).expect("frames");
    frames.insert(
        "account.list".into(),
        json!({"accounts":[],"account_details":[{"id":"acct-main","label":"Me","state":"locked"}]}),
    );
    let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = sent.clone();
    let first = frames.clone();
    let fake = FakeBus::start(&path, move |method, _, _| {
        observed.fetch_add(1, Ordering::SeqCst);
        Reply::Ok(first.get(method).cloned().unwrap_or(json!({})))
    });
    let (mut daemon, mut inbox, delivered) = task(&path, Scope::Daemon);
    daemon.config.backup_api = false;
    let (mut account, _account_inbox, _account_delivery) =
        task(&path, Scope::Account(AccountId::new("acct-main")));
    account.config.backup_api = false;
    account.locked();
    daemon.accounts_live(true);
    assert_eq!(account.link, Link::Locked);
    assert!(account.sync.open_at.is_none());
    daemon.snapshot();
    pump(&mut daemon, &mut inbox, |t| {
        t.link == Link::Live && t.snapshot_task.is_none() && t.read_recovery.running.is_empty()
    })
    .await;
    assert!(!daemon.found.backup);
    assert!(daemon.jobs_open_at.is_none());
    assert!(delivered.try_iter().any(|d| matches!(d.event, DomainEvent::NodeUpserted(_))));
    let count = sent.load(Ordering::SeqCst);
    fake.shutdown();
    pump(&mut daemon, &mut inbox, |t| t.transport_disconnected && t.link == Link::Lost).await;
    assert_eq!(daemon.link, Link::Lost);
    let base = daemon.config.reconnect_backoff;
    assert!(
        daemon.reconnect_at >= Instant::now() + base
            && daemon.reconnect_at <= Instant::now() + base + base / 8,
        "first reconnect wait follows exponential backoff base"
    );
    // Failed reconnects back off exponentially (base -> 2*base -> 4*base) and send no frames while rfd is down.
    let mut prev_wait = daemon.reconnect_at.saturating_duration_since(Instant::now());
    for _ in 0..2 {
        let before_due = prev_wait.saturating_sub(Duration::from_millis(1));
        tokio::time::advance(before_due).await;
        daemon.tick();
        assert_eq!(daemon.link, Link::Lost);
        tokio::time::advance(Duration::from_millis(1)).await;
        daemon.tick();
        pump(&mut daemon, &mut inbox, |t| t.link == Link::Lost && t.snapshot_task.is_none()).await;
        assert_eq!(sent.load(Ordering::SeqCst), count);
        let next_wait = daemon.reconnect_at.saturating_duration_since(Instant::now());
        assert!(next_wait > prev_wait, "backoff must grow: {prev_wait:?} -> {next_wait:?}");
        prev_wait = next_wait;
    }
    let mut second = frames;
    second.get_mut("node.list").expect("nodes")["nodes"][0]["node_id"] = json!("n-restarted");
    second.get_mut("node.list").expect("nodes")["default_node_id"] = json!("n-restarted");
    let restarted = FakeBus::start(&path, move |method, _, _| {
        Reply::Ok(second.get(method).cloned().unwrap_or(json!({})))
    });
    tokio::time::advance(prev_wait.saturating_sub(Duration::from_millis(1))).await;
    daemon.tick();
    assert!(restarted.seen().is_empty());
    tokio::time::advance(Duration::from_millis(1)).await;
    daemon.tick();
    pump(&mut daemon, &mut inbox, |t| {
        t.link == Link::Live && t.snapshot_task.is_none() && t.read_recovery.running.is_empty()
    })
    .await;
    assert!(delivered.try_iter().any(
        |d| matches!(d.event, DomainEvent::NodeUpserted(node) if node.id.as_str() == "n-restarted")
    ));
    let methods: Vec<_> = restarted.seen().iter().map(|r| r.method.clone()).collect();
    // The snapshot also reads the app lock of each listed account (one here).
    assert_eq!(methods.len(), 4, "exactly one full daemon snapshot");
    for method in ["daemon.status", "node.list", "account.list", "account.app_lock.state"] {
        assert_eq!(methods.iter().filter(|m| *m == method).count(), 1);
    }
    tokio::time::advance(Duration::from_secs(600)).await;
    daemon.tick();
    assert_eq!(restarted.seen().len(), 4, "settled reconnect does not poll");
}

#[tokio::test(start_paused = true)]
async fn stream_timeout_keeps_healthy_ordinary_connection_connected() {
    let path = socket_path("stream-only-timeout");
    let fake = FakeBus::start(&path, |_, _, _| Reply::Ok(json!({})));
    fake.enable_stream();
    let (mut task, mut inbox, delivered) = task(&path, Scope::Account(AccountId::new("acct-main")));
    task.snapshot();
    settle(&mut task, &mut inbox).await;
    delivered.try_iter().for_each(drop);
    task.on_streamed(Streamed::Ended(StreamEnd::Lost(BusError::Timeout)));
    task.on_jobs(JobStreamed::Ended(StreamEnd::Lost(BusError::Timeout)));
    assert!(!task.transport_disconnected);
    assert_eq!(task.link, Link::Live);
    assert!(
        !delivered.try_iter().any(|d| matches!(
            d.event,
            DomainEvent::SourceStatusChanged(SourceStatus::Disconnected)
        ))
    );
}

/// The source went away before its scope read the card disposes it sent
/// last (the first delivery already fails): they still reach the daemon,
/// the queued ones past the one-at-a-time gate.
#[tokio::test]
async fn disposes_read_after_the_source_went_away_still_reach_the_daemon() {
    let path = socket_path("disposes-after-drop");
    let fake = FakeBus::start(&path, |method, _, _| match method {
        "card.session.dispose" => {
            Reply::Ok(json!({ "result": "disposed", "render_allowed": true, "fallback_text": "" }))
        }
        _ => Reply::Ok(json!({})),
    });
    let mut config = SdkConfig::new(&path);
    config.schema_support = crate::config::SchemaSupport::Legacy;
    config.call_api = false;
    let (out, delivered) = std_mpsc::channel();
    drop(delivered);
    let (phrases, _) = std_mpsc::channel();
    let (commands, inbox) = mpsc::unbounded_channel();
    for session in 1..=3_u64 {
        let effect = Effect::Call {
            method: ramflux_desktop_core::methods::CARD_SESSION_DISPOSE.to_owned(),
            body: json!({ "surface_id": format!("s-{session}"), "session": session }),
        };
        commands.send(ScopeCommand::Effect(Box::new(effect))).expect("queued");
    }
    // The detach: nothing more comes from the source.
    drop(commands);
    let (refresh, _refreshes) = mpsc::unbounded_channel();
    run(
        config,
        Scope::Account(AccountId::new("acct-main")),
        out.into(),
        Ceremonies { phrases: phrases.into(), audit: Arc::default() },
        inbox,
        refresh,
    )
    .await;
    // The disposes run on after their scope ended.
    let disposed = || {
        let mut sessions: Vec<u64> = fake
            .seen()
            .into_iter()
            .filter(|s| s.method == "card.session.dispose")
            .filter_map(|s| s.body["session"].as_u64())
            .collect();
        sessions.sort_unstable();
        sessions
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while disposed() != [1, 2, 3] {
        assert!(std::time::Instant::now() < deadline, "disposes seen: {:?}", disposed());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[test]
fn exponential_backoff_grows_caps_and_bounds_jitter() {
    let base = Duration::from_secs(1);
    let expected = [1, 2, 4, 8, 16, 30, 30];
    for (streak, secs) in expected.iter().enumerate() {
        let streak = u32::try_from(streak).unwrap_or(0);
        assert_eq!(
            exponential_backoff(base, streak, RECONNECT_BACKOFF_CAP, 0),
            Duration::from_secs(*secs),
            "unjittered streak {streak}"
        );
        let jittered = exponential_backoff(base, streak, RECONNECT_BACKOFF_CAP, 0xCAFE_BABE);
        let raw = Duration::from_secs(*secs);
        assert!(jittered >= raw, "jitter never shrinks below raw");
        assert!(jittered <= RECONNECT_BACKOFF_CAP, "jitter never exceeds cap");
        assert!(
            jittered <= raw.saturating_add(raw / 8).min(RECONNECT_BACKOFF_CAP),
            "jitter stays within +12.5%: {jittered:?}"
        );
    }
    assert_eq!(exponential_backoff(base, 10, UNSUPPORTED_BACKOFF_CAP, 0), UNSUPPORTED_BACKOFF_CAP);
}

#[tokio::test(start_paused = true)]
async fn system_woke_resets_backoff_and_probes_lost_link_immediately() {
    let path = socket_path("wake-resets-backoff");
    let fake = FakeBus::start(&path, |_, _, _| Reply::Ok(json!({})));
    let (mut daemon, mut inbox, _delivered) = task(&path, Scope::Daemon);
    daemon.config.backup_api = false;
    daemon.snapshot();
    pump(&mut daemon, &mut inbox, |t| {
        t.link == Link::Live && t.snapshot_task.is_none() && t.read_recovery.running.is_empty()
    })
    .await;

    // Drop the daemon and accumulate a long exponential backoff (>10s).
    fake.shutdown();
    pump(&mut daemon, &mut inbox, |t| t.transport_disconnected && t.link == Link::Lost).await;
    for _ in 0..4 {
        let wait = daemon.reconnect_at.saturating_duration_since(Instant::now());
        tokio::time::advance(wait).await;
        daemon.tick();
        pump(&mut daemon, &mut inbox, |t| t.link == Link::Lost && t.snapshot_task.is_none()).await;
    }
    assert!(
        daemon.reconnect_at.saturating_duration_since(Instant::now()) >= Duration::from_secs(16),
        "backoff grew before wake"
    );

    // Bring daemon back and fire system_woke: reconnect happens immediately without advancing time.
    let _restarted = FakeBus::start(&path, |_, _, _| Reply::Ok(json!({})));
    daemon.system_woke();
    assert_eq!(daemon.reconnect_streak, 0);
    pump(&mut daemon, &mut inbox, |t| t.link == Link::Live && t.snapshot_task.is_none()).await;
}

#[tokio::test(start_paused = true)]
async fn stream_opened_while_request_connection_is_disconnected_does_not_double_snapshot() {
    let path = socket_path("stream-open-no-double-snap");
    let fake = FakeBus::start(&path, |_, _, _| Reply::Ok(json!({})));
    fake.enable_stream();
    let (mut account, mut inbox, _delivered) =
        task(&path, Scope::Account(AccountId::new("acct-main")));
    account.snapshot();
    pump(&mut account, &mut inbox, |t| {
        t.sync.mode == SyncMode::Stream && t.read_recovery.running.is_empty()
    })
    .await;
    settle(&mut account, &mut inbox).await;
    let mark = fake.seen().len();

    // Simulate request connection disconnected while a stale/racing Streamed::Opened arrives.
    account.transport_disconnected = true;
    account.sync.reload_on_open = true;
    account.on_streamed(Streamed::Opened { head_seq: 42, floor_seq: 1 });
    // `stream_opened` must NOT have fired an immediate `resync()` while disconnected.
    assert_eq!(
        fake.seen()[mark..].iter().filter(|r| r.method == "node.list").count(),
        0,
        "no duplicate snapshot while request connection is still disconnected"
    );
}

#[tokio::test]
async fn system_woke_dispatches_network_changed_on_daemon_scope_only() {
    let path = socket_path("wake-network-changed");
    let fake = FakeBus::start(&path, |method, _, _| {
        if method == "network.changed" {
            Reply::Ok(json!({ "generation": 1 }))
        } else {
            Reply::Ok(json!({}))
        }
    });

    // Account scope wake must not dispatch daemon-level `network.changed`.
    let (mut account, mut account_inbox, _account_delivered) =
        task(&path, Scope::Account(AccountId::new("acct-main")));
    account.snapshot();
    pump(&mut account, &mut account_inbox, |t| {
        t.link == Link::Live && t.snapshot_task.is_none() && t.read_recovery.running.is_empty()
    })
    .await;
    account.system_woke();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !fake.seen().iter().any(|r| r.method == "network.changed"),
        "account scope must not dispatch daemon-level network.changed"
    );

    // Daemon scope wake dispatches best-effort `network.changed` matching Core schema.
    let (mut daemon, mut daemon_inbox, _daemon_delivered) = task(&path, Scope::Daemon);
    daemon.config.backup_api = false;
    daemon.snapshot();
    pump(&mut daemon, &mut daemon_inbox, |t| {
        t.link == Link::Live && t.snapshot_task.is_none() && t.read_recovery.running.is_empty()
    })
    .await;
    let mark = fake.seen().len();
    daemon.system_woke();

    let mut received = None;
    for _ in 0..40 {
        if let Some(req) = fake.seen()[mark..].iter().find(|r| r.method == "network.changed") {
            received = Some(req.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let req = received.expect("daemon scope system_woke must dispatch network.changed");
    assert_eq!(req.account, None, "network.changed is a daemon-level RPC");
    assert_eq!(req.body, json!({ "kind": "changed" }), "exact Core network.changed schema");
    assert!(req.deadline_ms.is_some(), "network.changed carries a deadline");
}

#[tokio::test]
async fn system_woke_network_changed_is_non_blocking_on_bridge_command() {
    let path = socket_path("wake-bridge-network-changed");
    let fake = FakeBus::start(&path, |method, _, _| {
        if method == "network.changed" {
            Reply::Error("Unavailable", "simulated refusal".to_owned())
        } else {
            Reply::Ok(json!({}))
        }
    });
    let mut config = SdkConfig::new(&path);
    config.schema_support = crate::config::SchemaSupport::Legacy;
    config.settings_path = None;
    config.call_api = false;
    config.backup_api = false;

    let bridge = super::super::Bridge::start(config).expect("start bridge");
    let (outbox, _delivered) = std_mpsc::channel();
    let (phrases, _) = std_mpsc::channel();
    bridge.send(super::super::Command::Attach {
        scope: Scope::Daemon,
        outbox: outbox.into(),
        phrases: phrases.into(),
    });
    for _ in 0..50 {
        if fake.seen().iter().any(|r| r.method == "daemon.status") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mark = fake.seen().len();
    bridge.send(super::super::Command::SystemWoke);

    let mut received = None;
    for _ in 0..50 {
        if let Some(req) = fake.seen()[mark..].iter().find(|r| r.method == "network.changed") {
            received = Some(req.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let req = received.expect("Bridge Command::SystemWoke dispatches network.changed");
    assert_eq!(req.account, None);
    assert_eq!(req.body, json!({ "kind": "changed" }));
}
