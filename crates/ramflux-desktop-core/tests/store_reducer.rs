// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Reducer behavior of the single-writer store.

mod common;

use common::*;
use ramflux_desktop_core::*;

fn seeded() -> Feed {
    let mut feed = Feed::new();
    feed.ok(10, DomainEvent::ContextUpserted(context("c-1", false)));
    feed.ok(20, added(moment("m-1", "c-1", 20, message("hi"), Lifecycle::Pending)));
    feed
}

#[test]
fn schema_mismatch_is_rejected_without_consuming_seq() {
    let mut store = Store::new();
    let mut env =
        EventEnvelope::new(1, Timestamp(1), DomainEvent::ContextUpserted(context("c-1", false)));
    env.schema = "ramflux.desktop.event.v0".to_owned();

    let result = store.apply(&env);

    assert!(matches!(result, Err(ApplyError::SchemaMismatch { .. })));
    assert_eq!(store.last_seq(), 0);
    assert!(store.context(&ContextId::new("c-1")).is_none());
    assert_eq!(store.rejections().len(), 1);
}

#[test]
fn duplicate_and_older_seq_are_ignored() {
    let mut store = Store::new();
    let first =
        EventEnvelope::new(5, Timestamp(1), DomainEvent::ContextUpserted(context("c-1", false)));
    let changes = store.apply(&first).expect("first apply");
    assert!(changes.contexts.contains(&ContextId::new("c-1")));

    let mut replay = first.clone();
    replay.event = DomainEvent::ContextUpserted(context("c-1", true));
    let again = store.apply(&replay).expect("duplicate is not an error");
    assert!(again.is_empty());
    replay.seq = 3;
    assert!(store.apply(&replay).expect("older seq").is_empty());

    assert_eq!(store.last_seq(), 5);
    assert!(!store.context(&ContextId::new("c-1")).expect("context").pinned);
}

#[test]
fn illegal_lifecycle_transition_is_rejected_and_recorded() {
    let mut feed = seeded();
    feed.ok(30, set_lifecycle("m-1", Lifecycle::Done));

    let result = feed.push(40, set_lifecycle("m-1", Lifecycle::InProgress));

    assert!(matches!(
        result,
        Err(ApplyError::IllegalTransition { from: Lifecycle::Done, to: Lifecycle::InProgress, .. })
    ));
    let moment = feed.store.moment(&MomentId::new("m-1")).expect("moment");
    assert_eq!(moment.lifecycle, Lifecycle::Done);
    let last = feed.store.rejections().last().expect("rejection recorded");
    assert_eq!(last.seq, feed.seq);
    // The rejected seq is consumed: redelivery is a no-op, not a second error.
    let redelivered =
        EventEnvelope::new(feed.seq, Timestamp(40), set_lifecycle("m-1", Lifecycle::InProgress));
    assert!(feed.store.apply(&redelivered).expect("redelivery").is_empty());
}

#[test]
fn rejected_event_changes_nothing_even_with_valid_parts() {
    let mut feed = seeded();
    // Legal lifecycle but a payload of a different kind: whole event rejected.
    let result = feed.push(
        30,
        DomainEvent::MomentUpdated {
            moment_id: MomentId::new("m-1"),
            lifecycle: Some(Lifecycle::NeedsMe),
            kind: Some(surface("s-1")),
        },
    );
    assert_eq!(result, Err(ApplyError::KindMismatch(MomentId::new("m-1"))));
    let moment = feed.store.moment(&MomentId::new("m-1")).expect("moment");
    assert_eq!(moment.lifecycle, Lifecycle::Pending);
    assert!(feed.store.needs_me_since(&MomentId::new("m-1")).is_none());
}

#[test]
fn changes_list_exactly_the_touched_ids() {
    let mut feed = seeded();
    let changes = feed.ok(30, set_lifecycle("m-1", Lifecycle::InProgress));
    assert_eq!(changes.moments.len(), 1);
    assert!(changes.moments.contains(&MomentId::new("m-1")));
    assert!(changes.contexts.is_empty());
    assert!(!changes.pin_order);

    let changes = feed.ok(40, DomainEvent::ContextUpserted(context("c-2", true)));
    assert!(changes.contexts.contains(&ContextId::new("c-2")));
    assert!(changes.pin_order);

    let changes = feed.ok(50, DomainEvent::SourceStatusChanged(SourceStatus::Connected));
    assert!(changes.source_status);
    let unchanged = feed.ok(60, DomainEvent::SourceStatusChanged(SourceStatus::Connected));
    assert!(unchanged.is_empty());
}

#[test]
fn moment_requires_known_context_and_unique_id() {
    let mut feed = seeded();
    let unknown = feed.push(30, added(moment("m-2", "c-x", 30, message("x"), Lifecycle::Pending)));
    assert_eq!(unknown, Err(ApplyError::UnknownContext(ContextId::new("c-x"))));
    let dup = feed.push(31, added(moment("m-1", "c-1", 31, message("x"), Lifecycle::Pending)));
    assert_eq!(dup, Err(ApplyError::DuplicateMoment(MomentId::new("m-1"))));
}

#[test]
fn needs_me_since_tracks_envelope_time() {
    let mut feed = seeded();
    feed.ok(30, set_lifecycle("m-1", Lifecycle::NeedsMe));
    assert_eq!(feed.store.needs_me_since(&MomentId::new("m-1")), Some(Timestamp(30)));
    feed.ok(40, set_lifecycle("m-1", Lifecycle::InProgress));
    assert_eq!(feed.store.needs_me_since(&MomentId::new("m-1")), None);
}

#[test]
fn grant_resolves_once() {
    let mut feed = seeded();
    feed.ok(30, DomainEvent::GrantRequested(grant("g-1", Risk::High)));
    let resolve = || DomainEvent::GrantResolved {
        grant_id: GrantId::new("g-1"),
        state: GrantState::Approved,
    };
    feed.ok(40, resolve());
    assert_eq!(feed.push(50, resolve()), Err(ApplyError::GrantNotPending(GrantId::new("g-1"))));
    let back_to_pending = feed.push(
        60,
        DomainEvent::GrantResolved { grant_id: GrantId::new("g-1"), state: GrantState::Pending },
    );
    assert_eq!(back_to_pending, Err(ApplyError::InvalidGrantResolution(GrantId::new("g-1"))));
}

#[test]
fn removing_a_context_drops_its_moments_and_pin() {
    let mut feed = Feed::new();
    feed.ok(1, DomainEvent::ContextUpserted(context("c-1", true)));
    feed.ok(2, DomainEvent::ContextUpserted(context("c-2", false)));
    feed.ok(3, added(moment("m-1", "c-1", 3, message("a"), Lifecycle::NeedsMe)));
    feed.ok(4, added(moment("m-2", "c-2", 4, message("b"), Lifecycle::Pending)));

    let changes = feed.ok(5, DomainEvent::ContextRemoved { context_id: ContextId::new("c-1") });

    assert!(changes.pin_order);
    assert!(changes.moments.contains(&MomentId::new("m-1")));
    assert!(feed.store.moment(&MomentId::new("m-1")).is_none());
    assert!(feed.store.moment(&MomentId::new("m-2")).is_some());
    assert!(feed.store.pin_order().is_empty());
}

#[test]
fn unknown_node_health_is_rejected() {
    let mut feed = Feed::new();
    let result = feed.push(
        1,
        DomainEvent::NodeHealthChanged { node_id: NodeId::new("n-x"), health: NodeHealth::Healthy },
    );
    assert_eq!(result, Err(ApplyError::UnknownNode(NodeId::new("n-x"))));
}

#[test]
fn rejection_log_is_bounded() {
    let mut feed = Feed::new();
    for i in 0..(MAX_REJECTIONS + 10) {
        let _ = feed.push(i as i64, set_lifecycle("missing", Lifecycle::Done));
    }
    assert_eq!(feed.store.rejections().len(), MAX_REJECTIONS);
    assert_eq!(feed.store.rejections()[0].seq, 11);
}

#[test]
fn replay_is_deterministic() {
    let build = || {
        let mut feed = seeded();
        feed.ok(30, DomainEvent::ContextUpserted(context("c-2", true)));
        feed.ok(40, set_lifecycle("m-1", Lifecycle::NeedsMe));
        feed.ok(50, DomainEvent::GrantRequested(grant("g-1", Risk::Low)));
        feed.store
    };
    assert_eq!(format!("{:?}", build()), format!("{:?}", build()));
}

#[test]
fn listings_are_recorded_once_and_tell_empty_from_loading() {
    let mut feed = Feed::new();
    assert!(!feed.store.is_listed(Listing::Nodes));
    let changes = feed.ok(1, DomainEvent::ListingsLoaded(vec![Listing::Nodes, Listing::Accounts]));
    assert!(changes.listings);
    assert!(feed.store.is_listed(Listing::Nodes) && feed.store.is_listed(Listing::Accounts));
    assert!(!feed.store.is_listed(Listing::Contacts));
    let again = feed.ok(2, DomainEvent::ListingsLoaded(vec![Listing::Nodes]));
    assert!(again.is_empty(), "a repeated listing changes nothing");
    let empty = feed.store.nodes().next().is_none();
    assert_eq!(ListState::of(feed.store.is_listed(Listing::Nodes), empty), ListState::Empty);
    assert_eq!(ListState::of(feed.store.is_listed(Listing::Contacts), true), ListState::Loading);
}

#[test]
fn failures_are_counted_past_the_cap_and_new_ones_found() {
    let mut feed = Feed::new();
    let fail = |n: usize| {
        DomainEvent::EffectFailed(EffectFailure {
            method: format!("m-{n}"),
            code: FailureCode::Transport,
            message: String::new(),
            context_id: None,
        })
    };
    for n in 0..MAX_FAILURES {
        feed.ok(1, fail(n));
    }
    let since = feed.store.failures_total();
    assert!(feed.store.failures_since(since).is_empty());
    feed.ok(2, fail(100));
    feed.ok(2, fail(101));
    assert_eq!(feed.store.failures_total(), since + 2);
    assert_eq!(feed.store.failures().len(), MAX_FAILURES, "the kept list stays capped");
    let new: Vec<&str> =
        feed.store.failures_since(since).iter().map(|f| f.method.as_str()).collect();
    assert_eq!(new, ["m-100", "m-101"]);
    assert_eq!(feed.store.failures_since(0).len(), MAX_FAILURES, "only kept failures");
}

#[test]
fn sync_status_is_replaced_and_reports_a_change_only_when_it_differs() {
    let mut feed = Feed::new();
    assert!(feed.store.sync_status().is_none());
    let stream = SyncStatus {
        mode: SyncMode::Stream,
        cursor: Some(41),
        daemon_sync: Some(DaemonSyncState::Idle),
        last_run: Some(Timestamp(5_000)),
        unrouted: Some(0),
        ..SyncStatus::default()
    };
    let changes = feed.ok(1, DomainEvent::SyncStatusChanged(stream.clone()));
    assert!(changes.source_status);
    assert_eq!(feed.store.sync_status(), Some(&stream));

    let same = feed.ok(2, DomainEvent::SyncStatusChanged(stream.clone()));
    assert!(same.is_empty(), "the same status changes nothing");

    let polling = SyncStatus {
        mode: SyncMode::Polling,
        reason: Some("unsupported method: bus.subscribe".to_owned()),
        ..SyncStatus::default()
    };
    assert!(feed.ok(3, DomainEvent::SyncStatusChanged(polling.clone())).source_status);
    assert_eq!(feed.store.sync_status(), Some(&polling), "a new status replaces the old one");
}

#[test]
fn only_an_app_lock_answer_names_the_account_in_app_locks() {
    let mut feed = Feed::new();
    let account = AccountId::new("a-1");
    let lock = AppLock {
        enabled: true,
        timeout_ms: 0,
        state: AppLockState::Locked,
        reason: None,
        generation: 1,
        armed: false,
        code_retry_after_ms: None,
        code_attempts_exhausted: false,
        code_attempts_left: None,
        engaged: None,
    };
    feed.ok(
        5,
        DomainEvent::AccountUpdated(Account {
            id: account.clone(),
            label: "a-1".to_owned(),
            kind: AccountKind::HumanInteractive,
            account_anchor: None,
            custodian_account_id: None,
            node_id: None,
            device_id: None,
            lock_state: LockState::Unlocked,
            self_participant_id: None,
            secure_sessions: SecureSessions::Ready,
            networking_session: None,
            networking_custody: None,
            authority_blocked: false,
            networking_failure: None,
            networking_reason: None,
            networking: Networking::Live,
        }),
    );
    let answered = feed
        .ok(10, DomainEvent::AppLockChanged { account_id: account.clone(), lock: lock.clone() });
    assert!(answered.app_locks.contains(&account));
    assert!(answered.accounts.contains(&account));

    let unrelated = feed.ok(
        20,
        DomainEvent::AccountLockChanged {
            account_id: account.clone(),
            lock_state: LockState::Locked,
        },
    );
    assert!(unrelated.accounts.contains(&account));
    assert!(unrelated.app_locks.is_empty());
}

#[test]
fn a_report_while_disconnected_is_not_kept() {
    let mut feed = Feed::new();
    let account = AccountId::new("a-1");
    let lock = AppLock { enabled: true, armed: true, ..AppLock::default() };
    let report = LockReport {
        unlocked: true,
        enabled: true,
        armed: true,
        remaining_ms: 300_000,
        at: Some(std::time::Duration::from_secs(1_000)),
    };
    let reported =
        || DomainEvent::AppLockReported { account_id: account.clone(), report: report.clone() };
    feed.ok(1, DomainEvent::AppLockChanged { account_id: account.clone(), lock: lock.clone() });
    // A fresh store is disconnected: the report is not kept.
    assert_eq!(feed.store.source_status(), SourceStatus::Disconnected);
    feed.ok(2, reported());
    assert_eq!(feed.store.app_lock_report(&account), None);
    // Connected, it is.
    feed.ok(3, DomainEvent::SourceStatusChanged(SourceStatus::Connected));
    let changes = feed.ok(4, reported());
    assert_eq!(feed.store.app_lock_report(&account), Some(&report));
    assert!(changes.accounts.contains(&account));
    assert!(changes.app_locks.is_empty(), "a report alone is not a lock change");
    // The connection goes: the report goes with it, the lock state stays.
    feed.ok(5, DomainEvent::SourceStatusChanged(SourceStatus::Disconnected));
    assert_eq!(feed.store.app_lock_report(&account), None);
    assert_eq!(feed.store.app_lock(&account), Some(&lock));
    // And one that arrives late from the old connection is not kept either.
    feed.ok(6, reported());
    assert_eq!(feed.store.app_lock_report(&account), None);
    // Removing the account removes its report.
    feed.ok(7, DomainEvent::SourceStatusChanged(SourceStatus::Connected));
    feed.ok(8, reported());
    feed.ok(9, DomainEvent::AccountRemoved { account_id: account.clone() });
    assert_eq!(feed.store.app_lock_report(&account), None);
}

#[test]
fn only_a_foreground_lifecycle_answer_counts_for_the_resume_hold() {
    let mut feed = Feed::new();
    let account = AccountId::new("a-1");
    let background = feed.ok(
        1,
        DomainEvent::AppLockLifecycleAnswered {
            account_id: account.clone(),
            phase: AppLockPhase::Background,
        },
    );
    assert!(background.foreground_answers.is_empty());
    assert_eq!(background.lifecycle_phases.get(&account), Some(&AppLockPhase::Background));
    let foreground = feed.ok(
        2,
        DomainEvent::AppLockLifecycleAnswered {
            account_id: account.clone(),
            phase: AppLockPhase::Foreground,
        },
    );
    assert_eq!(foreground.foreground_answers.get(&account), Some(&1));
    assert_eq!(foreground.lifecycle_phases.get(&account), Some(&AppLockPhase::Foreground));
    assert!(!foreground.is_empty());
}

#[test]
fn the_first_journal_snapshot_is_kept_and_announcements_stay_in_the_batch() {
    let mut feed = Feed::new();
    assert_eq!(feed.store.journal_snapshot(), None);
    feed.ok(1, DomainEvent::JournalSnapshot { sequence: 3 });
    feed.ok(2, DomainEvent::JournalSnapshot { sequence: 9 });
    assert_eq!(feed.store.journal_snapshot(), Some(3), "the first answer is the baseline");
    let id = MomentId::new("msg:c-1:m-9");
    let changes = feed.ok(3, DomainEvent::MessageAnnounced { moment_id: id.clone(), sequence: 12 });
    assert_eq!(changes.announced.get(&id), Some(&12));
    assert!(!changes.is_empty());
    assert!(feed.store.moment(&id).is_none(), "an announcement stores nothing");
    // A batch keeps the first sequence an id was announced with.
    let mut merged = changes.clone();
    let mut again = Changes::default();
    again.announced.insert(id.clone(), 40);
    merged.merge(again);
    assert_eq!(merged.announced.get(&id), Some(&12));
}

#[test]
fn pending_sends_handle_submitting_failed_and_completed_phases() {
    let mut feed = Feed::new();
    let ctx = ContextId::new("dm:OXhDd7a");
    let row = ramflux_desktop_core::PendingSend {
        operation_id: "lat-a48e".to_owned(),
        client_message_id: "VT3bvEhz".to_owned(),
        context_id: ctx.clone(),
        group_id: None,
        phase: "submitting".to_owned(),
        drain_paused: false,
        live: true,
        expires_at: 1_796_825_999,
        delivered: None,
        message_id: None,
    };
    let replaced = feed.ok(1, DomainEvent::PendingSendsReplaced(vec![row]));
    assert!(replaced.contexts.contains(&ctx));
    assert_eq!(feed.store.pending_send("lat-a48e").map(|p| p.phase.as_str()), Some("submitting"));

    let failed = feed.ok(
        2,
        DomainEvent::PendingSendStatusUpdated {
            operation_id: "lat-a48e".to_owned(),
            phase: "failed".to_owned(),
            delivered: Some(false),
            message_id: None,
        },
    );
    assert!(failed.contexts.contains(&ctx));
    let entry = feed.store.pending_send("lat-a48e").expect("failed row retained");
    assert_eq!(entry.phase, "failed");
    assert_eq!(entry.delivered, Some(false));

    let completed = feed.ok(
        3,
        DomainEvent::PendingSendStatusUpdated {
            operation_id: "lat-a48e".to_owned(),
            phase: "completed".to_owned(),
            delivered: Some(true),
            message_id: Some("n7TX9YtG".to_owned()),
        },
    );
    assert!(completed.contexts.contains(&ctx));
    assert!(feed.store.pending_send("lat-a48e").is_none());
}
