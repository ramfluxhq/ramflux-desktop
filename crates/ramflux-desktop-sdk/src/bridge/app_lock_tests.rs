// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! A lock the daemon starts reaches the store without any focus change.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::*;
use crate::bus::stream::{StreamEnd, Streamed};
use ramflux_desktop_core::{AccountId, AppLockState};
use ramflux_desktop_core::{Effect, methods};
use ramflux_desktop_test::fake_bus::{FakeBus, Reply, socket_path};
use serde_json::json;

fn task(path: &std::path::Path, scope: Scope) -> (Task, Inbox, std_mpsc::Receiver<Delivery>) {
    let mut config = SdkConfig::new(path);
    config.schema_support = crate::config::SchemaSupport::Legacy;
    config.call_api = false;
    config.backup_api = true;
    let (out, delivered) = std_mpsc::channel();
    let (phrases, _) = std_mpsc::channel();
    let (mut task, inbox) =
        build(config, scope, out, Ceremonies { phrases: phrases.into(), audit: Arc::default() });
    task.client = BusClient::new(path.to_path_buf(), Duration::from_secs(2), task.config.deadlines);
    task.link = Link::Live;
    task.open_gate_for_tests();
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

fn lock_reads(fake: &FakeBus) -> usize {
    fake.seen().iter().filter(|r| r.method == "account.app_lock.state").count()
}

fn app_lock_states(delivered: &std_mpsc::Receiver<Delivery>) -> Vec<AppLockState> {
    delivered
        .try_iter()
        .filter_map(|d| match d.event {
            DomainEvent::AppLockChanged { lock, .. } => Some(lock.state),
            _ => None,
        })
        .collect()
}

fn daemon_listing() -> serde_json::Value {
    json!({
        "accounts": [{"id": "acct-main", "display_name": "Main", "locked": false}],
        "account_details": [{"id": "acct-main", "state": "unlocked", "label": "Main"}]
    })
}

fn lifecycle(state: &str) -> Effect {
    Effect::Call {
        method: methods::APP_LOCK_LIFECYCLE.to_owned(),
        body: json!({"account_id": "acct-main", "state": state}),
    }
}

/// The daemon session reads the lock at the time its own answer to the
/// background report said, with no focus change after it.
#[tokio::test(start_paused = true)]
async fn a_daemon_lock_is_read_when_it_is_due_without_a_focus_change() {
    let path = socket_path("app-lock-due");
    let closed = Arc::new(AtomicBool::new(false));
    let flag = closed.clone();
    let fake = FakeBus::start(&path, move |method, _, _| match method {
        "account.app_lock.lifecycle" => Reply::Ok(json!({
            "enabled": true, "timeout_ms": 5_000, "state": "armed",
            "reason": "authenticated", "remaining_ms": 5_000
        })),
        "account.app_lock.state" if flag.load(Ordering::SeqCst) => {
            Reply::Ok(json!({"enabled": true, "state": "locked", "reason": "timeout"}))
        }
        "account.app_lock.state" => Reply::Ok(json!({
            "enabled": true, "state": "armed", "remaining_ms": 100
        })),
        _ => Reply::Ok(json!({})),
    });
    let (mut task, mut inbox, delivered) = task(&path, Scope::Daemon);
    assert!(task.account().is_none(), "the daemon session has no account of its own");
    task.effect(lifecycle("background"));
    pump(&mut task, &mut inbox, |t| t.app_lock_watch.next_due(Instant::now()).is_some()).await;
    assert_eq!(app_lock_states(&delivered).last(), Some(&AppLockState::Unlocked));
    let reads = lock_reads(&fake);

    // The daemon locks at its deadline; the window never changes focus.
    closed.store(true, Ordering::SeqCst);
    tokio::time::advance(Duration::from_millis(4_900)).await;
    task.tick();
    tokio::task::yield_now().await;
    assert_eq!(lock_reads(&fake), reads, "nothing is read before the lock is due");
    tokio::time::advance(Duration::from_millis(500)).await;
    pump(&mut task, &mut inbox, |t| {
        lock_reads(&fake) > reads && t.read_recovery.running.is_empty()
    })
    .await;
    assert_eq!(app_lock_states(&delivered).last(), Some(&AppLockState::Locked));
    assert!(
        task.app_lock_watch.next_due(Instant::now()).is_none(),
        "a closed lock is not read again"
    );
}

fn lock_reports(
    delivered: &std_mpsc::Receiver<Delivery>,
) -> Vec<(AccountId, ramflux_desktop_core::LockReport)> {
    delivered
        .try_iter()
        .filter_map(|d| match d.event {
            DomainEvent::AppLockReported { account_id, report } => Some((account_id, report)),
            _ => None,
        })
        .collect()
}

/// Every daemon answer that reports the lock (the lifecycle report's answer
/// and the bridge's own planned read) is delivered with what it said and
/// when it came, on the clock that keeps running during sleep.
#[tokio::test(start_paused = true)]
async fn every_lock_answer_carries_its_report() {
    let path = socket_path("app-lock-report");
    let armed = json!({
        "enabled": true, "timeout_ms": 300_000, "state": "armed",
        "reason": "authenticated", "remaining_ms": 300_000
    });
    let answer = armed.clone();
    let fake = FakeBus::start(&path, move |method, _, _| match method {
        "account.app_lock.lifecycle" | "account.app_lock.state" => Reply::Ok(answer.clone()),
        _ => Reply::Ok(json!({})),
    });
    let (mut task, mut inbox, delivered) = task(&path, Scope::Daemon);
    let check = |reports: &[(AccountId, ramflux_desktop_core::LockReport)], site: &str| {
        let Some((account, report)) = reports.last() else {
            panic!("{site}: the answer carries a report");
        };
        assert_eq!(account, &AccountId::new("acct-main"), "{site}");
        assert!(report.unlocked && report.enabled && report.armed, "{site}");
        assert_eq!(report.remaining_ms, 300_000, "{site}");
        if cfg!(any(target_vendor = "apple", target_os = "linux")) {
            assert!(report.at.is_some(), "{site}: stamped on the sleep-counting clock");
        }
    };

    // The answer to the background report.
    task.effect(lifecycle("background"));
    pump(&mut task, &mut inbox, |t| t.app_lock_watch.next_due(Instant::now()).is_some()).await;
    check(&lock_reports(&delivered), "lifecycle answer");

    // The read the bridge planned for itself (at the latest a refresh away).
    let reads = lock_reads(&fake);
    tokio::time::advance(crate::bridge::app_lock::REFRESH).await;
    pump(&mut task, &mut inbox, |t| {
        lock_reads(&fake) > reads && t.read_recovery.running.is_empty()
    })
    .await;
    check(&lock_reports(&delivered), "planned read");
}

/// An open account with no deadline reports `unlocked` with 0 remaining: the
/// bridge schedules nothing and sends no reads of its own.
#[tokio::test(start_paused = true)]
async fn an_unlocked_account_without_a_deadline_is_never_polled() {
    let path = socket_path("app-lock-idle");
    let fake = FakeBus::start(&path, |method, _, _| match method {
        "account.app_lock.lifecycle" | "account.app_lock.state" => Reply::Ok(json!({
            "enabled": true, "state": "unlocked", "reason": "authenticated", "remaining_ms": 0
        })),
        _ => Reply::Ok(json!({})),
    });
    let (mut task, mut inbox, delivered) = task(&path, Scope::Daemon);
    task.effect(lifecycle("foreground"));
    let seen = std::cell::RefCell::new(Vec::new());
    pump(&mut task, &mut inbox, |_| {
        seen.borrow_mut().extend(app_lock_states(&delivered));
        !seen.borrow().is_empty()
    })
    .await;
    assert_eq!(seen.borrow().last(), Some(&AppLockState::Unlocked));
    assert!(task.app_lock_watch.next_due(Instant::now()).is_none());
    tokio::time::advance(Duration::from_secs(10)).await;
    task.tick();
    tokio::task::yield_now().await;
    assert_eq!(lock_reads(&fake), 0);
}

/// The deadline of each account is kept apart: a second account's answer does
/// not move the first one's read.
#[tokio::test(start_paused = true)]
async fn every_account_keeps_its_own_read() {
    let path = socket_path("app-lock-two");
    let _fake = FakeBus::start(&path, |method, _, _| match method {
        "account.app_lock.lifecycle" => Reply::Ok(json!({
            "enabled": true, "state": "armed", "remaining_ms": 1_000
        })),
        _ => Reply::Ok(json!({})),
    });
    let (mut task, mut inbox, _delivered) = task(&path, Scope::Daemon);
    task.effect(lifecycle("background"));
    task.effect(Effect::Call {
        method: methods::APP_LOCK_LIFECYCLE.to_owned(),
        body: json!({"account_id": "acct-other", "state": "foreground"}),
    });
    pump(&mut task, &mut inbox, |t| t.app_lock_watch.next_due(Instant::now()).is_some()).await;
    assert_eq!(
        task.app_lock_watch.take_due(Instant::now() + Duration::from_secs(2), None).len(),
        2
    );
}

/// A refusal in an account session sends the daemon session to list and read
/// the locks again; its store then holds the lock the page is routed from.
#[tokio::test(start_paused = true)]
async fn an_app_locked_refusal_in_an_account_session_closes_the_daemon_store() {
    let path = socket_path("app-lock-refusal");
    let _fake = FakeBus::start(&path, |method, _, _| match method {
        "account.list" => Reply::Ok(daemon_listing()),
        "account.app_lock.state" => {
            Reply::Ok(json!({"enabled": true, "state": "locked", "reason": "timeout"}))
        }
        "account.status" | "message.list" => Reply::Error("app_locked", "locked".into()),
        _ => Reply::Ok(json!({})),
    });
    let (mut account, mut account_inbox, _account_events) =
        task(&path, Scope::Account(AccountId::new("acct-main")));
    let (notices_tx, mut notices) = tokio::sync::mpsc::unbounded_channel();
    account.daemon_refresh = Some(notices_tx);
    account.spawn_fetches(vec![Fetch::AccountStatus(AccountId::new("acct-main"))]);
    pump(&mut account, &mut account_inbox, |t| t.read_recovery.running.is_empty()).await;
    assert!(
        matches!(notices.try_recv(), Ok(crate::bridge::DaemonNotice::Refresh)),
        "the refusal refreshes the daemon session"
    );

    let (mut daemon, mut daemon_inbox, delivered) = task(&path, Scope::Daemon);
    daemon.refresh_daemon();
    let seen = std::cell::RefCell::new(Vec::new());
    pump(&mut daemon, &mut daemon_inbox, |t| {
        seen.borrow_mut().extend(app_lock_states(&delivered));
        t.read_recovery.running.is_empty() && !seen.borrow().is_empty()
    })
    .await;
    assert_eq!(seen.borrow().last(), Some(&AppLockState::Locked));
}

#[tokio::test(start_paused = true)]
async fn an_app_locked_refusal_of_the_stream_refreshes_the_daemon() {
    let path = socket_path("app-lock-stream");
    let _fake = FakeBus::start(&path, |_, _, _| Reply::Ok(json!({})));
    let (mut task, _inbox, delivered) = task(&path, Scope::Account(AccountId::new("acct-main")));
    let (tx, mut notices) = tokio::sync::mpsc::unbounded_channel();
    task.daemon_refresh = Some(tx);
    task.on_streamed(Streamed::Ended(StreamEnd::AppLocked));
    assert_eq!(app_lock_states(&delivered), vec![AppLockState::Locked]);
    assert_eq!(task.sync.open_at, Some(Instant::now() + task.config.reconnect_backoff));
    assert!(matches!(notices.try_recv(), Ok(crate::bridge::DaemonNotice::Refresh)));
}

#[tokio::test(start_paused = true)]
async fn a_dropped_stream_reopens_from_the_head_with_backoff_and_never_locks() {
    let path = socket_path("dropped-stream");
    let _fake = FakeBus::start(&path, |_, _, _| Reply::Ok(json!({})));
    let (mut task, _inbox, delivered) = task(&path, Scope::Account(AccountId::new("acct-main")));
    let (tx, mut notices) = tokio::sync::mpsc::unbounded_channel();
    task.daemon_refresh = Some(tx);
    task.sync.cursor = Some(7);
    task.on_streamed(Streamed::Ended(StreamEnd::Dropped));
    assert!(app_lock_states(&delivered).is_empty(), "a dropped stream is not the app lock");
    assert!(notices.try_recv().is_err(), "nothing asks the daemon about a lock");
    assert!(task.sync.reload_on_open, "the reopen follows from the head and reloads");
    assert_eq!(task.sync.open_at, Some(Instant::now()), "the first reopen is at once");
    // Drops in a row with nothing delivered back off, up to the cap.
    let base = task.config.reconnect_backoff;
    task.on_streamed(Streamed::Ended(StreamEnd::Dropped));
    assert_eq!(task.sync.open_at, Some(Instant::now() + base));
    task.on_streamed(Streamed::Ended(StreamEnd::Dropped));
    assert_eq!(task.sync.open_at, Some(Instant::now() + base * 2));
    // The reopened stream starts at the head: the cursor moves there.
    task.on_streamed(Streamed::Opened { head_seq: 40, floor_seq: 1 });
    assert_eq!(task.sync.cursor, Some(40));
    assert!(!task.sync.reload_on_open);
    // A delivered entry starts the count again.
    task.on_streamed(Streamed::Event {
        seq: Some(41),
        at: None,
        topic: "x.unknown".into(),
        body: json!({}),
    });
    task.on_streamed(Streamed::Ended(StreamEnd::Dropped));
    assert_eq!(task.sync.open_at, Some(Instant::now()));
    assert!(app_lock_states(&delivered).is_empty());
}

#[tokio::test]
async fn a_daemon_session_refusal_names_the_account_of_its_request() {
    let path = socket_path("app-lock-effect");
    let _fake = FakeBus::start(&path, |method, _, _| match method {
        "account.app_lock.configure" => Reply::Error("app_locked", "locked".into()),
        _ => Reply::Ok(json!({})),
    });
    let (mut task, mut inbox, delivered) = task(&path, Scope::Daemon);
    task.effect(Effect::Call {
        method: methods::APP_LOCK_CONFIGURE.to_owned(),
        body: json!({"account_id": "acct-other", "enabled": true, "timeout_ms": 1_000}),
    });
    let response = inbox.internal.recv().await.expect("answer");
    task.internal(response);
    let locked: Vec<_> = delivered
        .try_iter()
        .filter_map(|d| match d.event {
            DomainEvent::AppLockChanged { account_id, lock } => Some((account_id, lock.state)),
            _ => None,
        })
        .collect();
    assert_eq!(locked, vec![(AccountId::new("acct-other"), AppLockState::Locked)]);
}

fn locked_event() -> serde_json::Value {
    json!({"state": "locked", "reason": "manual", "generation": 4, "remaining_ms": 0})
}

/// Another client locked the account while this window was idle: the account
/// stream carries the event, the lock page is routed at once, and the lock
/// and the daemon's listing are read again.
#[tokio::test(start_paused = true)]
async fn a_changed_event_on_the_stream_locks_the_account_at_once() {
    let path = socket_path("app-lock-changed-stream");
    let fake = FakeBus::start(&path, |method, _, _| match method {
        "account.app_lock.state" => {
            Reply::Ok(json!({"enabled": true, "state": "locked", "reason": "manual"}))
        }
        _ => Reply::Ok(json!({})),
    });
    let (mut task, mut inbox, delivered) = task(&path, Scope::Account(AccountId::new("acct-main")));
    let (tx, mut notices) = tokio::sync::mpsc::unbounded_channel();
    task.daemon_refresh = Some(tx);
    task.on_streamed(Streamed::Event {
        seq: None,
        at: None,
        topic: "account.app_lock.changed".to_owned(),
        body: locked_event(),
    });
    assert_eq!(app_lock_states(&delivered), vec![AppLockState::Locked], "applied before any read");
    assert!(matches!(notices.try_recv(), Ok(crate::bridge::DaemonNotice::Refresh)));
    pump(&mut task, &mut inbox, |t| t.read_recovery.running.is_empty()).await;
    assert_eq!(lock_reads(&fake), 1, "the lock is read again");
}

/// An unlock by another client is read, not assumed, and does not lock.
#[tokio::test(start_paused = true)]
async fn a_changed_event_that_is_not_locked_only_reads_the_lock() {
    let path = socket_path("app-lock-changed-open");
    let fake = FakeBus::start(&path, |_, _, _| Reply::Ok(json!({})));
    let (mut task, mut inbox, delivered) = task(&path, Scope::Account(AccountId::new("acct-main")));
    let (tx, _notices) = tokio::sync::mpsc::unbounded_channel();
    task.daemon_refresh = Some(tx);
    task.app_lock_changed(None, &json!({"state": "unlocked", "remaining_ms": 0}));
    pump(&mut task, &mut inbox, |t| t.read_recovery.running.is_empty()).await;
    assert_eq!(lock_reads(&fake), 1);
    assert_eq!(app_lock_states(&delivered), vec![AppLockState::Unlocked]);
}

/// An event that names another account is not this session's.
#[tokio::test(start_paused = true)]
async fn a_changed_event_of_another_account_is_ignored_by_an_account_session() {
    let path = socket_path("app-lock-changed-other");
    let fake = FakeBus::start(&path, |_, _, _| Reply::Ok(json!({})));
    let (mut task, _inbox, delivered) = task(&path, Scope::Account(AccountId::new("acct-main")));
    task.app_lock_changed(Some("acct-other"), &locked_event());
    assert!(app_lock_states(&delivered).is_empty());
    assert_eq!(lock_reads(&fake), 0);
}

/// With no account stream attached, the daemon session's request connection
/// is told: its store closes and it lists the accounts again.
#[tokio::test(start_paused = true)]
async fn a_changed_event_on_the_daemon_request_connection_locks_the_daemon_store() {
    let path = socket_path("app-lock-changed-daemon");
    let fake = FakeBus::start(&path, |method, _, _| match method {
        "account.list" => Reply::Ok(daemon_listing()),
        "account.app_lock.state" => {
            Reply::Ok(json!({"enabled": true, "state": "locked", "reason": "manual"}))
        }
        _ => Reply::Ok(json!({})),
    });
    let (mut task, mut inbox, delivered) = task(&path, Scope::Daemon);
    let (events, mut locks) = tokio::sync::mpsc::unbounded_channel();
    task.client = BusClient::with_status(
        path.clone(),
        Duration::from_secs(2),
        task.config.deadlines,
        None,
        Some(events),
        None,
    );
    task.client.attach().await.expect("connects");
    // The fake may not have registered the connection yet.
    let mut event = None;
    for _ in 0..200 {
        fake.push_to_connections("acct-main", "account.app_lock.changed", locked_event());
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(5));
        if let Ok(received) = locks.try_recv() {
            event = Some(received);
            break;
        }
    }
    let event = event.expect("the request connection forwards the event");
    task.app_lock_changed(event.account.as_deref(), &event.body);
    assert_eq!(app_lock_states(&delivered), vec![AppLockState::Locked], "applied at once");
    pump(&mut task, &mut inbox, |t| t.read_recovery.running.is_empty()).await;
    assert!(fake.seen().iter().any(|r| r.method == "account.list"), "the accounts are listed");
    assert!(lock_reads(&fake) >= 1);
}

#[test]
fn the_locked_stream_retry_backs_off_to_the_cap() {
    let base = Duration::from_secs(2);
    let waits: Vec<_> = (0..8).map(|n| crate::bridge::app_lock::stream_backoff(base, n)).collect();
    assert_eq!(waits[0], base);
    assert_eq!(waits[1], Duration::from_secs(4));
    assert_eq!(waits[3], Duration::from_secs(16));
    assert_eq!(waits[4], Duration::from_secs(30));
    assert_eq!(waits[7], Duration::from_secs(30));
}

#[tokio::test(start_paused = true)]
async fn repeated_locked_refusals_of_the_stream_retry_later_each_time() {
    let path = socket_path("app-lock-stream-backoff");
    let _fake = FakeBus::start(&path, |_, _, _| Reply::Ok(json!({})));
    let (mut task, _inbox, _delivered) = task(&path, Scope::Account(AccountId::new("acct-main")));
    let base = task.config.reconnect_backoff;
    let mut waits = Vec::new();
    for _ in 0..3 {
        task.on_streamed(Streamed::Ended(StreamEnd::AppLocked));
        waits.push(task.sync.open_at.map(|at| at - Instant::now()));
    }
    assert_eq!(waits, vec![Some(base), Some(base * 2), Some(base * 4)]);
}

/// An account session whose status read says the account is not open sends
/// the daemon session to list the accounts again.
#[tokio::test(start_paused = true)]
async fn an_account_not_open_answer_refreshes_the_daemon() {
    let path = socket_path("app-lock-not-open");
    let _fake = FakeBus::start(&path, |method, _, _| match method {
        "account.status" => Reply::Error("ValidationFailed", "account not open: acct-main".into()),
        _ => Reply::Ok(json!({})),
    });
    let (mut task, mut inbox, _delivered) =
        task(&path, Scope::Account(AccountId::new("acct-main")));
    let (tx, mut notices) = tokio::sync::mpsc::unbounded_channel();
    task.daemon_refresh = Some(tx);
    task.spawn_fetches(vec![Fetch::AccountStatus(AccountId::new("acct-main"))]);
    pump(&mut task, &mut inbox, |t| t.read_recovery.running.is_empty() && t.link == Link::Locked)
        .await;
    assert!(matches!(notices.try_recv(), Ok(crate::bridge::DaemonNotice::Refresh)));
}

/// Runs the bridge until it delivered an event `done` accepts; returns every
/// event delivered by then.
async fn events_until(
    task: &mut Task,
    inbox: &mut Inbox,
    delivered: &std_mpsc::Receiver<Delivery>,
    done: impl Fn(&DomainEvent) -> bool,
) -> Vec<DomainEvent> {
    let events = std::cell::RefCell::new(Vec::new());
    pump(task, inbox, |_| {
        events.borrow_mut().extend(delivered.try_iter().map(|d| d.event));
        events.borrow().iter().any(&done)
    })
    .await;
    events.into_inner()
}

/// A wrong account code shows the attempts left its refusal carried (core
/// puts the counters in the error frame's body), at once: the count read
/// before the attempt is never shown after it, and nothing waits for a lock
/// read.
#[tokio::test]
async fn a_wrong_code_shows_the_attempts_left_its_refusal_carried() {
    let path = socket_path("app-lock-wrong-count");
    let fake = FakeBus::start(&path, |method, _, _| match method {
        "account.app_lock.state" => Reply::Ok(json!({
            "enabled": true, "state": "locked", "reason": "timeout", "generation": 3,
            "code_attempts_before_exhausted": 9,
        })),
        "account.unlock" => Reply::ErrorWithBody(
            json!({"code": "wrong_passphrase", "message": "the account code is wrong",
                   "reason_code": "wrong_passphrase", "retry_after_ms": null}),
            json!({"reason_code": "wrong_passphrase", "code_attempts_before_wait": 3,
                   "code_attempts_before_exhausted": 8}),
        ),
        _ => Reply::Ok(json!({})),
    });
    let (mut task, mut inbox, delivered) = task(&path, Scope::Daemon);
    let account = AccountId::new("acct-main");
    task.spawn_fetches(vec![Fetch::AppLock(account.clone())]);
    let read = events_until(&mut task, &mut inbox, &delivered, |e| {
        matches!(e, DomainEvent::AppLockChanged { .. })
    })
    .await;
    assert!(read.iter().any(|e| matches!(
        e,
        DomainEvent::AppLockChanged { lock, .. } if lock.code_attempts_left == Some(9)
    )));
    let reads = lock_reads(&fake);
    task.effect(Effect::SecretCall {
        method: methods::ACCOUNT_UNLOCK.to_owned(),
        body: json!({"account_id": "acct-main"}),
        secrets: vec![ramflux_desktop_core::SecretInput::new("wrong code")],
    });
    let events = events_until(&mut task, &mut inbox, &delivered, |e| {
        matches!(e, DomainEvent::AppLockChanged { .. })
    })
    .await;
    let refused = events.iter().position(|e| {
        matches!(
            e,
            DomainEvent::AppLockCodeRefused {
                refusal: ramflux_desktop_core::AppLockCodeRefusal::Wrong,
                ..
            }
        )
    });
    let counted = events.iter().position(|e| {
        matches!(
            e,
            DomainEvent::AppLockChanged { account_id, lock }
                if *account_id == account && lock.code_attempts_left == Some(8)
                    && lock.state == AppLockState::Locked
        )
    });
    assert!(refused.is_some() && counted > refused, "the count follows the refusal: {events:?}");
    assert!(
        !events.iter().any(|e| matches!(
            e,
            DomainEvent::AppLockChanged { lock, .. } if lock.code_attempts_left == Some(9)
        )),
        "the count read before the attempt is not shown again"
    );
    assert_eq!(lock_reads(&fake), reads, "shown before any lock read answered");
}

fn refused(code: &str) -> Result<serde_json::Value, BusError> {
    Err(BusError::Daemon {
        retry_after_ms: None,
        code: code.to_owned(),
        message: "account app lock is closed".to_owned(),
        reason_code: Some(code.to_owned()),
        details: None,
        cause: None,
        code_attempts: None,
    })
}

/// A restore names no account; the daemon refuses it while another account
/// on this device is locked. In an open account's window that is a failure
/// shown under the restore form, and the open account is not marked locked.
#[tokio::test]
async fn a_restore_refused_for_another_locked_account_fails_and_leaves_this_one_open() {
    let path = socket_path("app-lock-restore");
    let _fake = FakeBus::start(&path, |_, _, _| Reply::Ok(json!({})));
    let (mut task, _inbox, delivered) = task(&path, Scope::Account(AccountId::new("acct-main")));
    let (tx, _notices) = tokio::sync::mpsc::unbounded_channel();
    task.daemon_refresh = Some(tx);
    for method in [methods::RESTORE_VERIFY, methods::RESTORE_INSTALL] {
        task.on_effect_done(
            method,
            &json!({"path": "/b/good", "job_id": "job-1"}),
            None,
            refused("app_locked"),
            Vec::new(),
        );
        let events: Vec<_> = delivered.try_iter().map(|d| d.event).collect();
        assert!(
            !events.iter().any(|e| matches!(e, DomainEvent::AppLockChanged { .. })),
            "{method}: the open account is not marked locked: {events:?}"
        );
        let failure = events.iter().find_map(|e| match e {
            DomainEvent::EffectFailed(failure) => Some(failure),
            _ => None,
        });
        let failure = failure.unwrap_or_else(|| panic!("{method}: a failure is raised"));
        assert_eq!(failure.method, method);
        assert_eq!(failure.message, "backend.backup.other_account_locked");
    }
}

/// A refusal of a request that named its account still locks that account,
/// in an account's window as in the daemon session.
#[tokio::test]
async fn an_app_locked_refusal_of_a_named_request_still_locks_its_account() {
    let path = socket_path("app-lock-named");
    let _fake = FakeBus::start(&path, |_, _, _| Reply::Ok(json!({})));
    let account = AccountId::new("acct-main");
    let (mut task, _inbox, delivered) = task(&path, Scope::Account(account.clone()));
    let (tx, _notices) = tokio::sync::mpsc::unbounded_channel();
    task.daemon_refresh = Some(tx);
    task.on_effect_done(
        methods::MESSAGE_EDIT,
        &json!({}),
        Some(&account),
        refused("app_locked"),
        Vec::new(),
    );
    let events: Vec<_> = delivered.try_iter().map(|d| d.event).collect();
    assert!(events.iter().any(|e| matches!(
        e,
        DomainEvent::AppLockChanged { account_id, lock }
            if *account_id == account && lock.state == AppLockState::Locked
    )));
    assert!(!events.iter().any(|e| matches!(e, DomainEvent::EffectFailed(_))), "{events:?}");
}

/// The daemon closed the account stream for good (terminal `stream.lagged`,
/// reason `app_locked`), naming the account or not: the lock screen takes
/// over for it, no retry is planned while it stays locked, and a fresh
/// subscription (from the head, with a reload) opens only once its lock
/// reads open again.
#[tokio::test(start_paused = true)]
async fn a_terminal_close_holds_the_stream_until_the_lock_reads_open() {
    for named in [Some("acct-main".to_owned()), None] {
        let path = socket_path(if named.is_some() { "terminal-named" } else { "terminal-own" });
        let open = Arc::new(AtomicBool::new(false));
        let answer = open.clone();
        let fake = FakeBus::start(&path, move |method, _, _| match method {
            "account.app_lock.state" if answer.load(Ordering::SeqCst) => Reply::Ok(
                json!({"enabled": true, "state": "unlocked", "remaining_ms": 0, "generation": 9}),
            ),
            "account.app_lock.state" => Reply::Ok(
                json!({"enabled": true, "state": "locked", "reason": "manual", "generation": 8}),
            ),
            _ => Reply::Ok(json!({})),
        });
        let (mut task, mut inbox, delivered) =
            task(&path, Scope::Account(AccountId::new("acct-main")));
        let (tx, mut notices) = tokio::sync::mpsc::unbounded_channel();
        task.daemon_refresh = Some(tx);
        task.sync.cursor = Some(41);
        task.on_streamed(Streamed::Ended(StreamEnd::Terminated {
            locked_account_id: named.clone(),
        }));
        assert_eq!(app_lock_states(&delivered), vec![AppLockState::Locked], "{named:?}");
        assert!(task.sync.terminated, "the subscription is marked terminated");
        assert_eq!(task.sync.open_at, None, "no retry while locked");
        assert!(matches!(notices.try_recv(), Ok(crate::bridge::DaemonNotice::Refresh)));
        // A read that finds the lock still closed keeps the stream closed.
        task.request_reads(vec![Fetch::AppLock(AccountId::new("acct-main"))]);
        pump(&mut task, &mut inbox, |t| t.read_recovery.running.is_empty()).await;
        task.tick();
        assert!(task.sync.terminated && task.sync.open_at.is_none() && task.sync.task.is_none());
        assert!(!fake.seen().iter().any(|r| r.method == "bus.subscribe"));
        // The account code opened it: the daemon says so, the lock reads open,
        // and a fresh subscription is planned at once, from the head.
        open.store(true, Ordering::SeqCst);
        task.app_lock_changed(Some("acct-main"), &json!({"state": "unlocked", "remaining_ms": 0}));
        pump(&mut task, &mut inbox, |t| t.read_recovery.running.is_empty()).await;
        assert!(!task.sync.terminated);
        // Planned at once; the pump's tick may already have opened it.
        assert!(task.sync.open_at == Some(Instant::now()) || task.sync.task.is_some());
        assert!(task.sync.reload_on_open, "the fresh subscription starts at the head");
        task.tick();
        assert!(task.sync.task.is_some(), "the stream is opened");
        let mut subscribe = None;
        for _ in 0..200 {
            subscribe = fake.seen().into_iter().find(|r| r.method == "bus.subscribe");
            if subscribe.is_some() {
                break;
            }
            tokio::task::yield_now().await;
            std::thread::sleep(Duration::from_millis(5));
        }
        let subscribe = subscribe.expect("a fresh subscription");
        assert!(subscribe.body.get("since_seq").is_none(), "no cursor is resumed");
        task.sync.stop();
    }
}

/// The resubscribe path after a drop (`StreamEnd::Dropped`: a closed stream
/// or a `backlog_overflow` lag) reopens with its backoff; a terminal
/// `app_locked` close is never reopened by it, not by a backoff deadline
/// that was already planned and not by a late drop, until the lock reads
/// open again.
#[tokio::test(start_paused = true)]
async fn the_drop_backoff_reopens_a_dropped_stream_but_never_a_terminal_close() {
    let path = socket_path("terminal-vs-drop");
    let fake = FakeBus::start(&path, |method, _, _| match method {
        "account.app_lock.state" => Reply::Ok(
            json!({"enabled": true, "state": "locked", "reason": "manual", "generation": 8}),
        ),
        _ => Reply::Ok(json!({})),
    });
    let (mut task, mut inbox, delivered) = task(&path, Scope::Account(AccountId::new("acct-main")));
    let base = task.config.reconnect_backoff;
    // Two drops in a row: a reopen at once, then one after the backoff.
    task.on_streamed(Streamed::Ended(crate::bus::stream::lag_end(
        &json!({"reason": "backlog_overflow"}),
    )));
    assert_eq!(task.sync.open_at, Some(Instant::now()));
    task.on_streamed(Streamed::Ended(StreamEnd::Dropped));
    assert_eq!(task.sync.open_at, Some(Instant::now() + base), "the drop backoff is planned");
    // The terminal close arrives: the planned reopen is cancelled.
    task.on_streamed(Streamed::Ended(crate::bus::stream::lag_end(
        &json!({"reason": "app_locked", "terminal": true, "resubscribe": true,
            "last_delivered_seq": null, "locked_account_id": "acct-main"}),
    )));
    assert_eq!(app_lock_states(&delivered), vec![AppLockState::Locked]);
    assert!(task.sync.terminated);
    assert_eq!(task.sync.open_at, None, "no backoff reopen after a terminal close");
    // A late drop plans nothing either.
    task.on_streamed(Streamed::Ended(StreamEnd::Dropped));
    assert_eq!(task.sync.open_at, None, "a late drop does not reopen a terminal close");
    // Past every backoff step (the cap is 30 s) nothing has subscribed.
    pump(&mut task, &mut inbox, |t| t.read_recovery.running.is_empty()).await;
    tokio::time::advance(Duration::from_secs(31)).await;
    task.tick();
    assert!(task.sync.terminated && task.sync.task.is_none() && task.sync.open_at.is_none());
    assert!(!fake.seen().iter().any(|r| r.method == "bus.subscribe"));
}

/// A terminal close that names another account leaves this account open:
/// no lock is applied here, and its stream reopens at once.
#[tokio::test(start_paused = true)]
async fn a_terminal_close_of_another_account_leaves_this_account_open() {
    let path = socket_path("terminal-other");
    let _fake = FakeBus::start(&path, |_, _, _| Reply::Ok(json!({})));
    let (mut task, _inbox, delivered) = task(&path, Scope::Account(AccountId::new("acct-main")));
    let (tx, mut notices) = tokio::sync::mpsc::unbounded_channel();
    task.daemon_refresh = Some(tx);
    task.on_streamed(Streamed::Ended(StreamEnd::Terminated {
        locked_account_id: Some("acct-other".to_owned()),
    }));
    assert!(app_lock_states(&delivered).is_empty());
    assert!(!task.sync.terminated);
    assert_eq!(task.sync.open_at, Some(Instant::now()));
    assert!(matches!(notices.try_recv(), Ok(crate::bridge::DaemonNotice::Refresh)));
}

/// An ordinary lag keeps its old handling: no lock, a resume planned.
#[tokio::test(start_paused = true)]
async fn an_ordinary_lag_is_not_a_terminal_close() {
    let path = socket_path("terminal-lag");
    let _fake = FakeBus::start(&path, |_, _, _| Reply::Ok(json!({})));
    let (mut task, _inbox, delivered) = task(&path, Scope::Account(AccountId::new("acct-main")));
    task.on_streamed(Streamed::Ended(StreamEnd::Lagged { last_delivered_seq: Some(3) }));
    assert!(app_lock_states(&delivered).is_empty());
    assert!(!task.sync.terminated);
    assert!(task.sync.open_at.is_some());
}
