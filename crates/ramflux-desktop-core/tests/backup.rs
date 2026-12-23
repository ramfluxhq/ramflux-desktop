// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Full backup and restore jobs in the store (the job state machine,
//! versions, identity) and in policy (human only, one job at a time,
//! install only a verified restore, cancel until it installs).

mod common;

use common::*;
use ramflux_desktop_core::*;

fn account() -> Account {
    serde_json::from_value(serde_json::json!({
        "id": "acct-main", "label": "Main", "lock_state": "Unlocked",
    }))
    .expect("account")
}

fn job(id: &str, kind: BackupJobKind, phase: BackupPhase, version: u64) -> BackupJob {
    BackupJob {
        id: BackupJobId::new(id),
        kind,
        path: "/b/personal.rfbackup".to_owned(),
        phase,
        version,
        started_at: Timestamp(1_000),
        finished_at: None,
        progress: BackupProgress::default(),
        summary: None,
        preview: None,
        report: None,
        failure: None,
    }
}

fn restore(phase: BackupPhase, version: u64) -> DomainEvent {
    DomainEvent::BackupJobUpdated(Box::new(job("j-1", BackupJobKind::Restore, phase, version)))
}

fn feed() -> Feed {
    let mut feed = Feed::new();
    feed.ok(1, DomainEvent::AccountUpdated(account()));
    feed
}

fn decide(store: &Store, kind: IntentKind) -> Result<Vec<Effect>, IntentError> {
    handle_intent(store, Intent::human(kind), Timestamp(10))
}

fn create(path: &str, secret: &str) -> IntentKind {
    IntentKind::CreateBackup {
        account_id: AccountId::new("acct-main"),
        path: path.into(),
        secret: SecretInput::new(secret),
        allow_missing_attachments: false,
    }
}

fn backup(phase: BackupPhase, version: u64) -> DomainEvent {
    DomainEvent::BackupJobUpdated(Box::new(job("b-1", BackupJobKind::Backup, phase, version)))
}

#[test]
fn a_restore_moves_through_verification_review_and_installation() {
    let mut feed = feed();
    let changes = feed.ok(2, restore(BackupPhase::Verifying, 1));
    assert!(changes.backup_jobs.contains(&BackupJobId::new("j-1")));
    feed.ok(3, restore(BackupPhase::Verifying, 2));
    feed.ok(4, restore(BackupPhase::Verified, 3));
    feed.ok(5, restore(BackupPhase::Installing, 4));
    feed.ok(6, restore(BackupPhase::Done, 5));
    assert_eq!(selectors::latest_backup_job(&feed.store).unwrap().phase, BackupPhase::Done);
    assert!(selectors::running_backup_job(&feed.store).is_none());
}

#[test]
fn job_updates_are_validated_in_full() {
    let mut feed = feed();
    feed.ok(2, restore(BackupPhase::Verifying, 3));
    assert!(matches!(
        feed.push(3, restore(BackupPhase::Verified, 3)),
        Err(ApplyError::StaleBackupVersion { current: 3, found: 3, .. })
    ));
    // Nothing installs before it verified.
    assert!(matches!(
        feed.push(4, restore(BackupPhase::Installing, 4)),
        Err(ApplyError::IllegalBackupTransition { .. })
    ));
    let mut moved = job("j-1", BackupJobKind::Restore, BackupPhase::Verified, 5);
    moved.path = "/elsewhere".to_owned();
    assert_eq!(
        feed.push(5, DomainEvent::BackupJobUpdated(Box::new(moved))),
        Err(ApplyError::BackupJobChanged(BackupJobId::new("j-1")))
    );
    feed.ok(6, restore(BackupPhase::Verified, 6));
    feed.ok(7, restore(BackupPhase::Installing, 7));
    // An installing restore cannot be cancelled.
    assert!(feed.push(8, restore(BackupPhase::Cancelled, 8)).is_err());
    // A backup never verifies; a restore never writes.
    let odd = job("j-2", BackupJobKind::Backup, BackupPhase::Verifying, 1);
    assert!(feed.push(9, DomainEvent::BackupJobUpdated(Box::new(odd))).is_err());
    let odd = job("j-3", BackupJobKind::Restore, BackupPhase::Writing, 1);
    assert!(feed.push(10, DomainEvent::BackupJobUpdated(Box::new(odd))).is_err());
    assert_eq!(feed.store.backup_job(&BackupJobId::new("j-1")).unwrap().version, 7);
}

#[test]
fn a_backup_writes_only_after_preparing_as_the_daemon_moves_it() {
    let mut feed = feed();
    feed.ok(2, backup(BackupPhase::Preparing, 1));
    // The daemon never skips writing (its machine: preparing -> writing).
    assert!(matches!(
        feed.push(3, backup(BackupPhase::Done, 2)),
        Err(ApplyError::IllegalBackupTransition { .. })
    ));
    feed.ok(4, backup(BackupPhase::Writing, 3));
    feed.ok(5, backup(BackupPhase::Done, 4));
    assert_eq!(feed.store.backup_job(&BackupJobId::new("b-1")).unwrap().phase, BackupPhase::Done);
}

#[test]
fn of_two_jobs_started_in_the_same_second_the_one_seen_last_is_the_latest() {
    let mut feed = feed();
    // A backup failed and was made again within the same second; the
    // retry's id sorts first.
    let mut failed = job("zz-first", BackupJobKind::Backup, BackupPhase::Failed, 3);
    failed.failure = Some(BackupFailure::AttachmentsUnavailable {
        count: 2,
        selectors: vec!["obj-1".to_owned(), "obj-2".to_owned()],
        next_cursor: None,
    });
    feed.ok(2, DomainEvent::BackupJobUpdated(Box::new(failed)));
    let retry = job("aa-retry", BackupJobKind::Backup, BackupPhase::Preparing, 1);
    feed.ok(3, DomainEvent::BackupJobUpdated(Box::new(retry)));
    let latest = selectors::latest_backup_job(&feed.store).unwrap();
    assert_eq!(latest.id, BackupJobId::new("aa-retry"));
    assert_eq!(
        selectors::running_backup_job(&feed.store).unwrap().id,
        BackupJobId::new("aa-retry")
    );
}

#[test]
fn a_file_check_passes_only_with_every_file_matched_or_recorded_missing() {
    let recorded = AttachmentCheck {
        verified: 10,
        missing: 2,
        unavailable_at_source: 2,
        local_missing_kept: 7,
        ..AttachmentCheck::default()
    };
    assert!(recorded.all_verified(), "recorded omissions and local pending files pass");
    assert_eq!(recorded.unapproved_missing(), 0);
    let unrecorded = AttachmentCheck { missing: 3, ..recorded };
    assert!(!unrecorded.all_verified());
    assert_eq!(unrecorded.unapproved_missing(), 1);
    let mismatched = AttachmentCheck { mismatched: 1, ..recorded };
    assert!(!mismatched.all_verified());
}

#[test]
fn fetching_is_a_preparing_backup_counting_files() {
    let fetching = BackupProgress {
        category: BackupCategory::Attachments,
        items_done: 2,
        items_total: Some(8),
        ..BackupProgress::default()
    };
    assert!(fetching.is_fetching(BackupPhase::Preparing));
    assert!(!fetching.is_fetching(BackupPhase::Writing));
    let snapshot = BackupProgress { category: BackupCategory::Identity, ..fetching };
    assert!(!snapshot.is_fetching(BackupPhase::Preparing));
    assert_eq!(fetching.fraction(), Some(0.25));
}

#[test]
fn progress_reads_bytes_first_then_items() {
    let bytes = BackupProgress {
        items_done: 1,
        items_total: Some(4),
        bytes_done: 30,
        bytes_total: Some(40),
        ..BackupProgress::default()
    };
    assert_eq!(bytes.fraction(), Some(0.75));
    let items = BackupProgress { items_done: 1, items_total: Some(4), ..BackupProgress::default() };
    assert_eq!(items.fraction(), Some(0.25));
    assert_eq!(BackupProgress::default().fraction(), None);
    let empty = BackupProgress { bytes_total: Some(0), ..BackupProgress::default() };
    assert_eq!(empty.fraction(), Some(1.0));
}

#[test]
fn starting_a_job_carries_the_passphrase_as_a_secret_one_job_at_a_time() {
    let mut feed = feed();
    let effects = decide(&feed.store, create("/b/new.rfbackup", "quiet harbor lights")).unwrap();
    let [Effect::SecretCall { method, body, secrets }] = effects.as_slice() else {
        panic!("a secret call");
    };
    assert_eq!(method, methods::BACKUP_CREATE);
    assert_eq!(body["path"], "/b/new.rfbackup");
    assert_eq!(body["account_id"], "acct-main");
    assert_eq!(body["allow_missing_attachments"], false, "strict by default");
    assert!(!body.to_string().contains("quiet harbor"));
    assert_eq!(secrets[0].expose(), "quiet harbor lights");
    let verify = IntentKind::VerifyRestore { path: "/b/x".into(), secret: SecretInput::new("pw") };
    let verified = decide(&feed.store, verify).unwrap();
    assert_eq!(verified[0].method(), Some(methods::RESTORE_VERIFY));
    assert!(matches!(&verified[0], Effect::SecretCall { secrets, .. } if secrets.len() == 1));
    assert_eq!(
        decide(&feed.store, create("/b/x", "")).unwrap_err(),
        IntentError::Empty("backup passphrase")
    );
    assert_eq!(
        decide(&feed.store, create(" ", "pw")).unwrap_err(),
        IntentError::Empty("backup path")
    );

    feed.ok(2, restore(BackupPhase::Verifying, 1));
    assert_eq!(
        decide(&feed.store, create("/b/y", "pw")).unwrap_err(),
        IntentError::BackupInProgress
    );
    let verify = IntentKind::VerifyRestore { path: "/b/x".into(), secret: SecretInput::new("pw") };
    assert_eq!(decide(&feed.store, verify).unwrap_err(), IntentError::BackupInProgress);
    feed.ok(3, restore(BackupPhase::Failed, 2));
    assert!(decide(&feed.store, create("/b/y", "pw")).is_ok());
    // Recording unavailable files is asked for explicitly.
    let allowed = IntentKind::CreateBackup {
        account_id: AccountId::new("acct-main"),
        path: "/b/y".into(),
        secret: SecretInput::new("pw"),
        allow_missing_attachments: true,
    };
    let effects = decide(&feed.store, allowed).unwrap();
    assert_eq!(effects[0].body().unwrap()["allow_missing_attachments"], true);
}

#[test]
fn only_a_verified_restore_installs_and_cancelling_ends_before_installing() {
    let mut feed = feed();
    let id = BackupJobId::new("j-1");
    let install = || IntentKind::InstallRestore {
        job_id: BackupJobId::new("j-1"),
        code: SecretInput::new(""),
    };
    let cancel = || IntentKind::CancelBackupJob { job_id: BackupJobId::new("j-1") };
    assert_eq!(
        decide(&feed.store, install()).unwrap_err(),
        IntentError::UnknownBackupJob(id.clone())
    );
    feed.ok(2, restore(BackupPhase::Verifying, 1));
    assert_eq!(
        decide(&feed.store, install()).unwrap_err(),
        IntentError::BackupJobPhase(id.clone())
    );
    assert!(decide(&feed.store, cancel()).is_ok());
    feed.ok(3, restore(BackupPhase::Verified, 2));
    let effects = decide(&feed.store, install()).unwrap();
    assert_eq!(effects[0].method(), Some(methods::RESTORE_INSTALL));
    assert_eq!(effects[0].body().unwrap()["job_id"], "j-1");
    assert_eq!(decide(&feed.store, cancel()).unwrap()[0].method(), Some(methods::BACKUP_CANCEL));
    feed.ok(4, restore(BackupPhase::Installing, 3));
    assert_eq!(decide(&feed.store, cancel()).unwrap_err(), IntentError::BackupJobPhase(id.clone()));
    // A backup is never installed.
    feed.ok(
        5,
        DomainEvent::BackupJobUpdated(Box::new(job(
            "j-2",
            BackupJobKind::Backup,
            BackupPhase::Done,
            1,
        ))),
    );
    let install_backup =
        IntentKind::InstallRestore { job_id: BackupJobId::new("j-2"), code: SecretInput::new("") };
    assert!(matches!(decide(&feed.store, install_backup), Err(IntentError::BackupJobPhase(_))));
}

#[test]
fn a_fresh_install_carries_a_six_digit_local_code_as_a_secret_a_merge_none() {
    let mut feed = feed();
    feed.ok(2, restore(BackupPhase::Verified, 1));
    let with = |code: &str| IntentKind::InstallRestore {
        job_id: BackupJobId::new("j-1"),
        code: SecretInput::new(code),
    };
    for bad in ["12345", "1234567", "12345a", "111111", "123456", "654321"] {
        assert_eq!(decide(&feed.store, with(bad)).unwrap_err(), IntentError::InvalidLocalCode);
    }
    let effects = decide(&feed.store, with("483926")).unwrap();
    let Effect::SecretCall { method, body, secrets } = &effects[0] else {
        panic!("a secret call");
    };
    assert_eq!(method, methods::RESTORE_INSTALL);
    assert_eq!(body["job_id"], "j-1");
    assert!(!body.to_string().contains("483926"), "the code never rides in the body");
    assert_eq!(secrets.len(), 1);
    assert_eq!(secrets[0].expose(), "483926");
    // A merge sends none.
    let effects = decide(&feed.store, with("")).unwrap();
    assert!(matches!(effects[0], Effect::Call { .. }));
}

#[test]
fn agents_never_back_up_or_restore() {
    let mut feed = feed();
    feed.ok(
        1,
        DomainEvent::ParticipantUpserted(participant(
            "p-bot",
            ParticipantKind::Agent,
            "Bot",
            false,
        )),
    );
    feed.ok(2, restore(BackupPhase::Verified, 1));
    let agent = |kind| {
        handle_intent(&feed.store, Intent::agent(ParticipantId::new("p-bot"), kind), Timestamp(10))
    };
    for kind in [
        create("/b/x", "pw"),
        IntentKind::VerifyRestore { path: "/b/x".into(), secret: SecretInput::new("pw") },
        IntentKind::InstallRestore { job_id: BackupJobId::new("j-1"), code: SecretInput::new("") },
        IntentKind::CancelBackupJob { job_id: BackupJobId::new("j-1") },
    ] {
        assert!(matches!(agent(kind), Err(IntentError::AgentForbidden(_))));
    }
}

#[test]
fn a_backend_without_the_job_api_refuses_every_backup_intent() {
    let mut feed = feed();
    let unsupported = [
        methods::BACKUP_CREATE,
        methods::RESTORE_VERIFY,
        methods::RESTORE_INSTALL,
        methods::BACKUP_CANCEL,
    ]
    .into_iter()
    .map(|m| (m.to_owned(), "backend.gap.full_backup".to_owned()))
    .collect();
    feed.ok(
        1,
        DomainEvent::CapabilitiesUpdated(Capabilities { unsupported, ..Capabilities::default() }),
    );
    assert!(matches!(
        decide(&feed.store, create("/b/x", "pw")),
        Err(IntentError::UnsupportedByBackend { method: "backup.create", .. })
    ));
}

fn install_of(job: &str, code: &str) -> IntentKind {
    IntentKind::InstallRestore { job_id: BackupJobId::new(job), code: SecretInput::new(code) }
}

#[test]
fn a_marked_restore_is_never_installed_again_by_any_store_sharing_the_mark() {
    let marks = InstallMarks::in_memory();
    let mut first = feed();
    first.store.share_install_marks(marks.clone());
    first.ok(2, restore(BackupPhase::Verified, 1));
    // Another store of the process (an account session beside the daemon's).
    let mut second = feed();
    second.store.share_install_marks(marks.clone());
    second.ok(2, restore(BackupPhase::Verified, 1));
    assert!(decide(&second.store, install_of("j-1", "483926")).is_ok());
    marks.mark(&BackupJobId::new("j-1"));
    let id = BackupJobId::new("j-1");
    for store in [&first.store, &second.store] {
        for code in ["", "483926", "582947"] {
            assert_eq!(
                decide(store, install_of("j-1", code)).unwrap_err(),
                IntentError::InstallOutcomeUnknown(id.clone()),
                "code {code:?}"
            );
        }
    }
    // Another job is not held.
    second.ok(
        3,
        DomainEvent::BackupJobUpdated(Box::new(job(
            "j-2",
            BackupJobKind::Restore,
            BackupPhase::Verified,
            1,
        ))),
    );
    assert!(decide(&second.store, install_of("j-2", "483926")).is_ok());
}

#[test]
fn the_mark_ends_when_the_job_reads_installing_done_failed_or_cancelled_not_otherwise() {
    for end in
        [BackupPhase::Installing, BackupPhase::Done, BackupPhase::Failed, BackupPhase::Cancelled]
    {
        let mut feed = feed();
        feed.store.share_install_marks(InstallMarks::in_memory());
        feed.ok(2, restore(BackupPhase::Verified, 1));
        let id = BackupJobId::new("j-1");
        feed.store.install_marks().mark(&id);
        // A listing that shows nothing of the job, or the same checked
        // state again, ends nothing.
        feed.ok(
            3,
            DomainEvent::BackupJobUpdated(Box::new(job(
                "j-9",
                BackupJobKind::Restore,
                BackupPhase::Verifying,
                1,
            ))),
        );
        assert!(feed.store.install_marks().is_marked(&id), "{end:?}: unrelated update");
        if end == BackupPhase::Done {
            // A list read after a restart shows it done at first sight.
            let mut late = Feed::new();
            late.store.share_install_marks(feed.store.install_marks().clone());
            late.ok(1, restore(end, 3));
        } else {
            feed.ok(4, restore(end, 2));
        }
        assert!(!feed.store.install_marks().is_marked(&id), "{end:?} ends the mark");
    }
}

#[test]
fn a_mark_loaded_from_the_state_file_refuses_in_a_new_store() {
    let dir = std::env::temp_dir().join(format!("rf-marks-policy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join(INSTALL_MARKS_FILE);
    InstallMarks::persistent(path.clone()).mark(&BackupJobId::new("j-1"));
    // A restart: a new process state, a new store, the mark read from disk.
    let mut after = feed();
    after.store.share_install_marks(InstallMarks::persistent(path.clone()));
    after.ok(2, restore(BackupPhase::Verified, 1));
    assert_eq!(
        decide(&after.store, install_of("j-1", "483926")).unwrap_err(),
        IntentError::InstallOutcomeUnknown(BackupJobId::new("j-1"))
    );
    // Discarding (the job ends cancelled) clears the file too.
    after.ok(3, restore(BackupPhase::Cancelled, 2));
    assert!(!path.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn two_lost_jobs_are_both_held_and_end_independently() {
    let mut feed = feed();
    feed.store.share_install_marks(InstallMarks::in_memory());
    for (seq, id) in [(2, "j-1"), (3, "j-2")] {
        feed.ok(
            seq,
            DomainEvent::BackupJobUpdated(Box::new(job(
                id,
                BackupJobKind::Restore,
                BackupPhase::Verified,
                1,
            ))),
        );
        feed.store.install_marks().mark(&BackupJobId::new(id));
    }
    for id in ["j-1", "j-2"] {
        assert!(decide(&feed.store, install_of(id, "483926")).is_err(), "{id} is held");
    }
    // Job 2 moves on; job 1 stays held.
    feed.ok(
        4,
        DomainEvent::BackupJobUpdated(Box::new(job(
            "j-2",
            BackupJobKind::Restore,
            BackupPhase::Installing,
            2,
        ))),
    );
    assert!(feed.store.install_marks().is_marked(&BackupJobId::new("j-1")));
    assert!(!feed.store.install_marks().is_marked(&BackupJobId::new("j-2")));
    assert_eq!(
        decide(&feed.store, install_of("j-1", "")).unwrap_err(),
        IntentError::InstallOutcomeUnknown(BackupJobId::new("j-1"))
    );
}

#[test]
fn a_full_set_refuses_new_installs_and_drops_no_mark() {
    let mut feed = feed();
    let marks = InstallMarks::in_memory();
    feed.store.share_install_marks(marks.clone());
    feed.ok(2, restore(BackupPhase::Verified, 1));
    for n in 0..MAX_INSTALL_MARKS {
        marks.mark(&BackupJobId::new(format!("lost-{n}")));
    }
    assert_eq!(
        decide(&feed.store, install_of("j-1", "483926")).unwrap_err(),
        IntentError::TooManyUnknownInstalls
    );
    for n in 0..MAX_INSTALL_MARKS {
        assert!(marks.is_marked(&BackupJobId::new(format!("lost-{n}"))));
    }
    marks.clear(&BackupJobId::new("lost-0"));
    assert!(decide(&feed.store, install_of("j-1", "483926")).is_ok());
}

fn install_effect(store: &Store, job: &str, code: &str) -> Effect {
    decide(store, install_of(job, code)).expect("allowed").remove(0)
}

fn install_failed(code: FailureCode) -> DomainEvent {
    DomainEvent::EffectFailed(EffectFailure {
        method: methods::RESTORE_INSTALL.to_owned(),
        code,
        message: "backend.backup.restore_setup_required".to_owned(),
        context_id: None,
    })
}

#[test]
fn an_install_is_marked_on_disk_before_it_is_sent_and_never_sent_twice() {
    let dir = std::env::temp_dir().join(format!("rf-marks-send-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join(INSTALL_MARKS_FILE);
    let mut first = feed();
    first.store.share_install_marks(InstallMarks::persistent(path.clone()));
    first.ok(2, restore(BackupPhase::Verified, 1));
    let effect = install_effect(&first.store, "j-1", "483926");
    let id = BackupJobId::new("j-1");
    assert!(!first.store.install_marks().is_marked(&id), "deciding marks nothing");
    first.store.before_send(&effect);
    let text = std::fs::read_to_string(&path).expect("on disk before the send");
    assert!(text.contains("\"j-1\""), "{text}");
    assert!(first.store.install_in_flight(&id), "pending, not yet lost");
    // Waiting for the answer, a second install is refused, with any code.
    for code in ["", "483926", "582947"] {
        assert_eq!(
            decide(&first.store, install_of("j-1", code)).unwrap_err(),
            IntentError::InstallOutcomeUnknown(id.clone())
        );
    }
    // The window goes away mid-install (session switch, close, quit): a
    // new store over the state file refuses it too.
    let mut after = feed();
    after.store.share_install_marks(InstallMarks::persistent(path.clone()));
    after.ok(2, restore(BackupPhase::Verified, 1));
    assert!(!after.store.install_in_flight(&id), "the new session sent nothing");
    assert_eq!(
        decide(&after.store, install_of("j-1", "")).unwrap_err(),
        IntentError::InstallOutcomeUnknown(id.clone())
    );
    // Other effects mark nothing.
    let cancel = decide(&after.store, IntentKind::CancelBackupJob { job_id: id.clone() })
        .expect("cancel")
        .remove(0);
    after.store.before_send(&cancel);
    assert!(!after.store.install_in_flight(&id));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_lost_reply_or_timeout_keeps_the_mark_and_a_refusal_ends_it() {
    for (code, ends) in [
        (FailureCode::Transport, false),
        (FailureCode::Timeout, false),
        (FailureCode::Daemon("restore_setup_required".to_owned()), true),
        (FailureCode::UnsupportedByBackend, true),
    ] {
        let mut feed = feed();
        feed.store.share_install_marks(InstallMarks::in_memory());
        feed.ok(2, restore(BackupPhase::Verified, 1));
        let id = BackupJobId::new("j-1");
        feed.store.before_send(&install_effect(&feed.store, "j-1", "483926"));
        feed.ok(3, install_failed(code.clone()));
        assert!(!feed.store.install_in_flight(&id), "{code:?}: answered");
        assert_eq!(feed.store.install_marks().is_marked(&id), !ends, "{code:?}");
        assert_eq!(decide(&feed.store, install_of("j-1", "483926")).is_ok(), ends, "{code:?}");
    }
}

#[test]
fn a_refusal_ends_nothing_when_two_installs_wait_for_their_answers() {
    let mut feed = feed();
    feed.store.share_install_marks(InstallMarks::in_memory());
    feed.ok(2, restore(BackupPhase::Verified, 1));
    feed.ok(
        3,
        DomainEvent::BackupJobUpdated(Box::new(job(
            "j-2",
            BackupJobKind::Restore,
            BackupPhase::Verified,
            1,
        ))),
    );
    feed.store.before_send(&install_effect(&feed.store, "j-1", "483926"));
    feed.store.before_send(&install_effect(&feed.store, "j-2", "483926"));
    // The answer names no job: it cannot say which one started nothing.
    feed.ok(4, install_failed(FailureCode::Daemon("restore_setup_required".to_owned())));
    for id in ["j-1", "j-2"] {
        let id = BackupJobId::new(id);
        assert!(feed.store.install_marks().is_marked(&id), "{id:?}");
        assert!(!feed.store.install_in_flight(&id), "{id:?} now reads unknown, not pending");
    }
    // A row is positive evidence for its own job only.
    feed.ok(
        5,
        DomainEvent::BackupJobUpdated(Box::new(job(
            "j-2",
            BackupJobKind::Restore,
            BackupPhase::Installing,
            2,
        ))),
    );
    assert!(feed.store.install_marks().is_marked(&BackupJobId::new("j-1")));
    assert!(!feed.store.install_marks().is_marked(&BackupJobId::new("j-2")));
}

#[test]
fn a_successful_answer_ends_the_mark_through_its_job_row() {
    let mut feed = feed();
    feed.store.share_install_marks(InstallMarks::in_memory());
    feed.ok(2, restore(BackupPhase::Verified, 1));
    let id = BackupJobId::new("j-1");
    feed.store.before_send(&install_effect(&feed.store, "j-1", "483926"));
    // The bridge emits the answer's job row, then the success.
    feed.ok(3, restore(BackupPhase::Installing, 2));
    feed.ok(4, DomainEvent::EffectSucceeded { method: methods::RESTORE_INSTALL.to_owned() });
    assert!(!feed.store.install_marks().is_marked(&id));
    assert!(!feed.store.install_in_flight(&id));
}

fn adding_restore(account: &str, merge: bool) -> DomainEvent {
    let mut job = job("j-1", BackupJobKind::Restore, BackupPhase::Verified, 1);
    job.preview = Some(RestorePreview {
        account_id: AccountId::new(account),
        account_label: None,
        created_at: Timestamp(900),
        counts: BackupCounts::default(),
        file_bytes: 1,
        merge,
        attachments: AttachmentCheck::default(),
    });
    DomainEvent::BackupJobUpdated(Box::new(job))
}

fn other_account(id: &str) -> Account {
    serde_json::from_value(serde_json::json!({
        "id": id, "label": "Restored", "lock_state": "Locked",
    }))
    .expect("account")
}

#[test]
fn the_restored_account_found_on_the_device_ends_the_mark_of_the_restore_that_adds_it() {
    let mut adding = feed();
    adding.store.share_install_marks(InstallMarks::in_memory());
    adding.ok(2, adding_restore("acct-new", false));
    let id = BackupJobId::new("j-1");
    adding.store.before_send(&install_effect(&adding.store, "j-1", "483926"));
    // Another account showing up proves nothing about this restore.
    adding.ok(3, DomainEvent::AccountUpdated(other_account("acct-other")));
    assert!(adding.store.install_marks().is_marked(&id));
    // The account the restore adds is here: the install committed.
    adding.ok(4, DomainEvent::AccountUpdated(other_account("acct-new")));
    assert!(!adding.store.install_marks().is_marked(&id));

    // Seen the other way round after a restart: the account is listed
    // first, then the job row (still read as checked) arrives.
    let marks = InstallMarks::in_memory();
    marks.mark(&id);
    let mut late = Feed::new();
    late.store.share_install_marks(marks.clone());
    late.ok(1, DomainEvent::AccountUpdated(other_account("acct-new")));
    late.ok(2, adding_restore("acct-new", false));
    assert!(!marks.is_marked(&id));

    // A merge into an account already here proves nothing.
    let marks = InstallMarks::in_memory();
    marks.mark(&id);
    let mut merge = feed();
    merge.store.share_install_marks(marks.clone());
    merge.ok(2, adding_restore("acct-main", true));
    merge.ok(3, DomainEvent::AccountUpdated(account()));
    assert!(marks.is_marked(&id), "a merge keeps its mark");
}

#[test]
fn a_mark_set_before_the_send_ends_thirty_five_minutes_later() {
    let marks = InstallMarks::in_memory();
    let id = BackupJobId::new("j-1");
    marks.mark_at(&id, 10_000);
    assert!(marks.is_marked_at(&id, 10_000 + 30 * 60), "core's window alone is not enough");
    assert!(marks.is_marked_at(&id, 10_000 + 35 * 60 - 1));
    assert!(!marks.is_marked_at(&id, 10_000 + 35 * 60));
}
