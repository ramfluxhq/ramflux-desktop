// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Settings · Backup in the production window, on a fake daemon with the
//! BACKUP-01 job API as merged: a full backup needs a location and a
//! passphrase typed twice (with a strength hint), hands the passphrase to
//! the daemon as a secret, shows its progress with Cancel, then its counts
//! and size; a backup that fails on files it could not fetch offers, only
//! explicitly, to record them as missing; a restore checks the whole file
//! first, shows what it holds, its file check and that it merges (newer
//! wins), installs only after Restore, then shows what it installed, the
//! file check and what was kept because it was newer here, per category; a
//! file that does not match fails the restore before anything installs; a
//! wrong passphrase, a refused request and a daemon without the job API are
//! each explained.

mod common;
mod sdk_fake;

use std::sync::Arc;

use common::*;
use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use ramflux_desktop_core::{
    BackupFailure, BackupJob, BackupPhase, LockState, SecureSessions, SyncMode, selectors,
};
use ramflux_desktop_test::fake_backup::{Archive, Counts, FakeBackup};
use ramflux_desktop_test::fake_bus::FakeBus;
use ramflux_desktop_ui::Shell;
use ramflux_desktop_ui::i18n::{tr, tr_args};
use ramflux_desktop_ui::route::{EntryStep, Page};
use ramflux_desktop_ui::settings::SettingsSection;
use ramflux_desktop_ui::settings::backup::{BackupPanel, Form};

const ACCOUNT: &str = "acct-main";
const PASSPHRASE: &str = "river stone lantern harbor";

type Handle = gpui_kit::WindowHandle<gpui_kit::base::Root>;

struct World {
    fake: Arc<FakeBus>,
    backup: Arc<FakeBackup>,
    handle: Handle,
    shell: gpui_kit::Entity<Shell>,
}

fn holdings() -> Counts {
    Counts {
        contacts: 1_200,
        conversations: 240,
        messages: 12_000,
        groups: 210,
        surfaces: 9,
        tasks: 4,
        attachments: 320,
        attachment_bytes: 1_300_000_000,
    }
}

fn archive(mismatched: u64) -> Archive {
    Archive { mismatched, ..Archive::new(PASSPHRASE, ACCOUNT, "Personal", holdings()) }
}

fn open_backup(cx: &mut TestAppContext, name: &str, available: bool) -> World {
    let (fake, state, path) = sdk_fake::start(name);
    fake.enable_stream();
    let fake = Arc::new(fake);
    let backup = state.lock().expect("state").backup.clone();
    backup.set_available(available);
    backup.account(ACCOUNT, holdings());
    let bus = Arc::downgrade(&fake);
    backup.set_publisher(Box::new(move |row| {
        if let Some(bus) = bus.upgrade() {
            bus.publish_job(row);
        }
    }));
    let (handle, shell) = open_sized(cx, sdk_fake::options(&path), 900.);
    wait(cx, "workspace", |cx| page(cx, &shell) == Page::Workspace);
    wait(cx, "the stream", |cx| {
        with_store(cx, &shell, |s| s.sync_status().is_some_and(|x| x.mode == SyncMode::Stream))
    });
    if available {
        wait(cx, "the job API", |cx| {
            with_store(cx, &shell, |s| {
                s.unsupported_reason(ramflux_desktop_core::methods::BACKUP_CREATE).is_none()
            })
        });
    }
    cx.update(|cx| {
        shell.update(cx, |shell, cx| shell.open_settings_at(SettingsSection::Backup, cx))
    });
    cx.run_until_parked();
    in_window(cx, handle, |_, _| {});
    World { fake, backup, handle, shell }
}

fn job(cx: &mut TestAppContext, world: &World) -> Option<BackupJob> {
    with_store(cx, &world.shell, |s| selectors::latest_backup_job(s).cloned())
}

fn phase(cx: &mut TestAppContext, world: &World) -> Option<BackupPhase> {
    job(cx, world).map(|j| j.phase)
}

fn disabled(cx: &mut TestAppContext, world: &World, id: &'static str) -> Option<bool> {
    in_window(cx, world.handle, move |window, _| window.find(id).disabled())
}

fn panel(
    cx: &mut TestAppContext,
    world: &World,
) -> gpui_kit::Entity<ramflux_desktop_ui::settings::backup::BackupPanel> {
    cx.update(|cx| world.shell.read(cx).settings().read(cx).backup_panel().clone())
}

fn form(cx: &mut TestAppContext, world: &World) -> Option<Form> {
    let panel = panel(cx, world);
    cx.update(|cx| panel.read(cx).form())
}

/// Sets one of the panel's masked inputs (0 new, 1 repeat, 2 restore).
fn set_input(cx: &mut TestAppContext, world: &World, index: usize, value: &'static str) {
    let panel = panel(cx, world);
    in_window(cx, world.handle, move |window, cx| {
        let input = panel.read(cx).inputs()[index].clone();
        input.update(cx, |input, cx| input.set_value(value, window, cx));
    });
}

fn input_empty(cx: &mut TestAppContext, world: &World, index: usize) -> bool {
    let panel = panel(cx, world);
    cx.update(|cx| panel.read(cx).inputs()[index].read(cx).value().is_empty())
}

fn requests_of(fake: &FakeBus, method: &str) -> Vec<serde_json::Value> {
    fake.seen().into_iter().filter(|s| s.method == method).map(|s| s.body).collect()
}

fn requests(world: &World, method: &str) -> Vec<serde_json::Value> {
    world.fake.seen().into_iter().filter(|s| s.method == method).map(|s| s.body).collect()
}

fn choose_file(cx: &mut TestAppContext, world: &World, path: &'static str) {
    click(cx, world.handle, "restore-choose-file");
    assert!(cx.did_prompt_for_paths(), "the native open dialog opened");
    cx.simulate_path_prompt_response(move |options| {
        assert!(options.files && !options.directories && !options.multiple);
        Some(vec![path.into()])
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_full_backup_asks_where_and_a_passphrase_twice_then_shows_progress_and_counts(
    cx: &mut TestAppContext,
) {
    let world = open_backup(cx, "ui-backup-create", true);
    click(cx, world.handle, "backup-open");
    assert_eq!(form(cx, &world), Some(Form::Backup));
    assert_eq!(disabled(cx, &world, "backup-start"), Some(true), "nothing chosen yet");

    click(cx, world.handle, "backup-choose-location");
    cx.simulate_new_path_selection(|dir| Some(dir.join("personal.rfbackup")));
    cx.run_until_parked();
    set_input(cx, &world, 0, "short");
    assert!(exists(cx, world.handle, "backup-strength"), "a strength hint");
    assert_eq!(disabled(cx, &world, "backup-start"), Some(true), "too short");
    set_input(cx, &world, 0, PASSPHRASE);
    set_input(cx, &world, 1, "river stone");
    assert!(exists(cx, world.handle, "backup-mismatch"));
    assert_eq!(disabled(cx, &world, "backup-start"), Some(true), "not the same twice");
    set_input(cx, &world, 1, PASSPHRASE);
    assert!(!exists(cx, world.handle, "backup-mismatch"));
    assert_ne!(disabled(cx, &world, "backup-start"), Some(true));

    click(cx, world.handle, "backup-start");
    assert!(input_empty(cx, &world, 0) && input_empty(cx, &world, 1), "the secret left the inputs");
    wait(cx, "the job", |cx| phase(cx, &world).is_some());
    let sent = requests(&world, "account.backup.create");
    assert_eq!(sent[0]["passphrase"], PASSPHRASE);
    assert_eq!(sent[0]["allow_missing_attachments"], false, "every file, unless allowed");
    assert!(sent[0]["output_path"].as_str().is_some_and(|p| p.ends_with("/personal.rfbackup")));
    assert!(exists(cx, world.handle, "backup-job"));
    assert!(exists(cx, world.handle, "backup-progress"));
    assert!(exists(cx, world.handle, "backup-job-cancel"));
    assert!(!exists(cx, world.handle, "backup-open"), "one job at a time");

    for _ in 0..4 {
        world.backup.step();
    }
    wait(cx, "writing", |cx| {
        job(cx, &world)
            .is_some_and(|j| j.phase == BackupPhase::Writing && j.progress.bytes_done > 0)
    });
    world.backup.run_out();
    wait(cx, "done", |cx| phase(cx, &world) == Some(BackupPhase::Done));
    advance(cx, 50);
    assert!(exists(cx, world.handle, "backup-result"));
    assert_eq!(job(cx, &world).unwrap().summary.unwrap().counts.messages, 12_000);
    click(cx, world.handle, "backup-job-close");
    assert!(exists(cx, world.handle, "backup-open"), "closed: the forms again");
}

#[gpui_kit::test]
fn files_that_cannot_be_fetched_are_recorded_as_missing_only_when_asked(cx: &mut TestAppContext) {
    let world = open_backup(cx, "ui-backup-missing", true);
    world.backup.missing_files(ACCOUNT, 4, 7);
    click(cx, world.handle, "backup-open");
    click(cx, world.handle, "backup-choose-location");
    cx.simulate_new_path_selection(|dir| Some(dir.join("personal.rfbackup")));
    cx.run_until_parked();
    set_input(cx, &world, 0, PASSPHRASE);
    set_input(cx, &world, 1, PASSPHRASE);
    assert!(!exists(cx, world.handle, "backup-allow-missing-note"), "strict by default");
    click(cx, world.handle, "backup-start");
    wait(cx, "the job", |cx| phase(cx, &world).is_some());
    world.backup.step();
    wait(cx, "fetching", |cx| {
        job(cx, &world)
            .is_some_and(|j| j.progress.is_fetching(j.phase) && j.progress.items_done > 0)
    });
    world.backup.run_out();
    wait(cx, "failed", |cx| phase(cx, &world) == Some(BackupPhase::Failed));
    advance(cx, 50);
    assert!(matches!(
        job(cx, &world).unwrap().failure,
        Some(BackupFailure::AttachmentsUnavailable { count: 7, .. })
    ));
    assert!(exists(cx, world.handle, "backup-failure"));
    assert_eq!(requests(&world, "account.backup.create").len(), 1, "nothing sent on its own");

    click(cx, world.handle, "backup-allow-missing");
    assert_eq!(form(cx, &world), Some(Form::Backup));
    let panel = panel(cx, &world);
    assert_eq!(cx.update(|cx| panel.read(cx).allowed_missing()), Some(7));
    assert!(exists(cx, world.handle, "backup-allow-missing-note"), "it says what it records");
    assert_eq!(disabled(cx, &world, "backup-start"), Some(true), "the passphrase again");
    set_input(cx, &world, 0, PASSPHRASE);
    set_input(cx, &world, 1, PASSPHRASE);
    click(cx, world.handle, "backup-start");
    wait(cx, "the second job", |_| requests(&world, "account.backup.create").len() == 2);
    let sent = requests(&world, "account.backup.create");
    assert_eq!(sent[1]["allow_missing_attachments"], true);
    assert_eq!(sent[1]["output_path"], sent[0]["output_path"], "the same file");
    world.backup.run_out();
    wait(cx, "done", |cx| phase(cx, &world) == Some(BackupPhase::Done));
    let path = sent[1]["output_path"].as_str().unwrap().to_owned();
    assert_eq!(world.backup.archive_at(&path).unwrap().unavailable_at_source, 7);
    // The next backup is strict again.
    advance(cx, 50);
    click(cx, world.handle, "backup-job-close");
    click(cx, world.handle, "backup-open");
    assert!(!exists(cx, world.handle, "backup-allow-missing-note"));
}

#[gpui_kit::test]
fn a_file_that_does_not_match_fails_the_check_and_nothing_can_be_restored(cx: &mut TestAppContext) {
    let world = open_backup(cx, "ui-backup-mismatch", true);
    world.backup.archive("/b/personal.rfbackup", archive(2));
    click(cx, world.handle, "restore-open");
    choose_file(cx, &world, "/b/personal.rfbackup");
    set_input(cx, &world, 2, PASSPHRASE);
    click(cx, world.handle, "restore-verify");
    wait(cx, "checking", |cx| phase(cx, &world) == Some(BackupPhase::Verifying));
    world.backup.run_out();
    wait(cx, "failed", |cx| phase(cx, &world) == Some(BackupPhase::Failed));
    advance(cx, 50);
    assert!(exists(cx, world.handle, "backup-failure"));
    assert!(!exists(cx, world.handle, "backup-review"), "nothing to review");
    assert!(!exists(cx, world.handle, "restore-install"));
    let Some(BackupFailure::AttachmentMismatch { checks: Some(checks) }) =
        job(cx, &world).unwrap().failure
    else {
        panic!("expected a file mismatch");
    };
    assert_eq!(checks.mismatched, 2);
    assert!(requests(&world, "account.restore.install").is_empty());
}

// Real core asks a merge for the code only when the account it merged into
// was removed between the check and the install (the preview said merge,
// the install finds a new account). While that account still exists, core
// refuses a code with `CustodySetupInvalid`; the fake's `demand_local_code`
// models the removal.
#[gpui_kit::test]
fn a_daemon_asking_for_the_local_code_gets_it_on_the_same_job(cx: &mut TestAppContext) {
    let world = open_backup(cx, "ui-backup-setup-required", true);
    world.backup.archive("/b/personal.rfbackup", archive(0));
    world.backup.demand_local_code(true);
    click(cx, world.handle, "restore-open");
    choose_file(cx, &world, "/b/personal.rfbackup");
    set_input(cx, &world, 2, PASSPHRASE);
    click(cx, world.handle, "restore-verify");
    wait(cx, "checking", |cx| phase(cx, &world) == Some(BackupPhase::Verifying));
    world.backup.run_out();
    wait(cx, "checked", |cx| phase(cx, &world) == Some(BackupPhase::Verified));
    advance(cx, 50);
    let id = job(cx, &world).unwrap().id;
    assert!(!exists(cx, world.handle, "restore-code"), "a merge asks for no code at first");
    click(cx, world.handle, "restore-install");
    wait(cx, "the daemon asked for the code", |_cx| {
        !requests(&world, "account.restore.install").is_empty()
    });
    advance(cx, 50);
    assert!(requests(&world, "account.restore.install")[0].get("passphrase").is_none());
    assert!(exists(cx, world.handle, "backup-refused"), "the refusal is said in the review");
    assert!(exists(cx, world.handle, "restore-code"), "and the code is asked for again");
    assert_eq!(phase(cx, &world), Some(BackupPhase::Verified), "the same job stays checked");
    assert_eq!(disabled(cx, &world, "restore-install"), Some(true), "not before a good code");
    let settings = panel(cx, &world);
    let typed = settings.clone();
    in_window(cx, world.handle, move |window, cx| {
        for input in typed.read(cx).code_inputs().map(Clone::clone) {
            input.update(cx, |input, cx| input.set_value("483926", window, cx));
        }
    });
    cx.run_until_parked();
    click(cx, world.handle, "restore-install");
    wait(cx, "installing", |cx| phase(cx, &world) == Some(BackupPhase::Installing));
    let sent = requests(&world, "account.restore.install");
    assert_eq!(sent.len(), 2);
    assert_eq!(
        (&sent[1]["passphrase"], &sent[1]["job_id"]),
        (&"483926".into(), &id.as_str().into())
    );
    assert!(
        settings
            .read_with(cx, |p, cx| p.code_inputs().iter().all(|i| i.read(cx).value().is_empty())),
        "the code leaves the inputs at once"
    );
}

#[gpui_kit::test]
fn a_restore_is_checked_reviewed_then_merged_with_its_attachment_check(cx: &mut TestAppContext) {
    let world = open_backup(cx, "ui-backup-restore", true);
    let recorded = Archive { unavailable_at_source: 3, ..archive(0) };
    world.backup.archive("/b/personal.rfbackup", recorded);
    world.backup.local_pending(ACCOUNT, 5);
    click(cx, world.handle, "restore-open");
    assert_eq!(disabled(cx, &world, "restore-verify"), Some(true));
    choose_file(cx, &world, "/b/personal.rfbackup");
    set_input(cx, &world, 2, PASSPHRASE);
    click(cx, world.handle, "restore-verify");
    assert!(input_empty(cx, &world, 2));
    wait(cx, "checking", |cx| phase(cx, &world) == Some(BackupPhase::Verifying));
    assert_eq!(requests(&world, "account.restore.verify")[0]["input_path"], "/b/personal.rfbackup");
    world.backup.run_out();
    wait(cx, "checked", |cx| phase(cx, &world) == Some(BackupPhase::Verified));
    advance(cx, 50);
    assert!(exists(cx, world.handle, "backup-review"));
    assert!(exists(cx, world.handle, "backup-review-effect"), "it says it merges, newer wins");
    assert!(!exists(cx, world.handle, "restore-code"), "a merge takes no new code");
    assert!(exists(cx, world.handle, "backup-review-unavailable"), "recorded omissions named");
    // The preview counts the matched files among the available ones too, so
    // the row does not contradict the note under it. Read through the
    // accessibility snapshot, as a screen reader gets it.
    let preview = tr_args("settings.backup.verified.files_value_available", &[("count", "320")]);
    assert!(has_label(cx, world.handle, &preview), "the preview row says available: {preview}");
    assert!(requests(&world, "account.restore.install").is_empty(), "nothing before Restore");

    click(cx, world.handle, "restore-install");
    wait(cx, "installing", |cx| phase(cx, &world) == Some(BackupPhase::Installing));
    advance(cx, 50);
    assert!(!exists(cx, world.handle, "backup-job-cancel"), "installing cannot be cancelled");
    assert!(!exists(cx, world.handle, "backup-result"), "installing shows only its progress");
    assert!(!exists(cx, world.handle, "backup-job-close"), "no Done while installing");
    world.backup.run_out();
    wait(cx, "restored", |cx| phase(cx, &world) == Some(BackupPhase::Done));
    advance(cx, 50);
    assert!(exists(cx, world.handle, "backup-result"));
    // A merge never offers unlock or recover networking (rule 5).
    assert!(!exists(cx, world.handle, "restore-recover-networking"));
    assert!(!exists(cx, world.handle, "restore-networking-pending"));
    assert!(!exists(cx, world.handle, "entry-open-account"));
    assert!(exists(cx, world.handle, "restore-files"));
    // The matched files are counted among the available ones, so the line
    // does not contradict the unavailable files named under it.
    let matched = tr_args("settings.backup.done.files_verified_available", &[("count", "320")]);
    assert!(has_label(cx, world.handle, &matched), "the check line says available: {matched}");
    assert!(exists(cx, world.handle, "restore-unavailable"));
    assert!(exists(cx, world.handle, "restore-kept-newer"), "what was newer here, per kind");
    let report = job(cx, &world).unwrap().report.unwrap();
    assert_eq!((report.attachments.verified, report.attachments.mismatched), (320, 0));
    assert!(report.attachments.all_verified());
    assert_eq!(report.attachments.local_missing_kept, 5);
    assert_eq!((report.kept_newer.messages, report.kept_newer.contacts), (2, 1));
}

#[gpui_kit::test]
fn a_wrong_passphrase_is_explained_and_the_file_is_kept_to_try_again(cx: &mut TestAppContext) {
    let world = open_backup(cx, "ui-backup-wrong", true);
    world.backup.archive("/b/personal.rfbackup", archive(0));
    click(cx, world.handle, "restore-open");
    choose_file(cx, &world, "/b/personal.rfbackup");
    set_input(cx, &world, 2, "wrong words entirely");
    click(cx, world.handle, "restore-verify");
    wait(cx, "checking", |cx| phase(cx, &world) == Some(BackupPhase::Verifying));
    world.backup.step();
    wait(cx, "failed", |cx| phase(cx, &world) == Some(BackupPhase::Failed));
    advance(cx, 50);
    assert_eq!(job(cx, &world).unwrap().failure, Some(BackupFailure::WrongPassphrase));
    assert!(exists(cx, world.handle, "backup-failure"));
    click(cx, world.handle, "backup-job-retry");
    assert_eq!(form(cx, &world), Some(Form::Restore));
    assert_eq!(disabled(cx, &world, "restore-verify"), Some(true), "the passphrase again");
    set_input(cx, &world, 2, PASSPHRASE);
    assert_ne!(disabled(cx, &world, "restore-verify"), Some(true), "the file is kept");

    // A request the daemon refuses is explained in the form: another
    // frontend's job runs (one at a time), not yet seen here.
    world.backup.set_publisher(Box::new(|_| {}));
    world.backup.archive("/b/other.rfbackup", archive(0));
    let other = serde_json::json!({ "input_path": "/b/other.rfbackup", "passphrase": PASSPHRASE });
    world.backup.handle("account.restore.verify", None, &other).expect("started");
    click(cx, world.handle, "restore-verify");
    wait(cx, "refused", |cx| exists(cx, world.handle, "backup-refused"));
}

#[gpui_kit::test]
fn without_the_job_api_backup_and_restore_are_disabled_with_the_reason(cx: &mut TestAppContext) {
    let world = open_backup(cx, "ui-backup-absent", false);
    advance(cx, 300);
    assert_eq!(disabled(cx, &world, "backup-open"), Some(true));
    assert_eq!(disabled(cx, &world, "restore-open"), Some(true));
    assert!(!requests(&world, "account.backup.jobs").is_empty(), "it asked");
}

/// The entry page's full-restore panel.
fn entry_panel(
    cx: &mut TestAppContext,
    shell: &gpui_kit::Entity<Shell>,
) -> gpui_kit::Entity<BackupPanel> {
    cx.update(|cx| shell.read(cx).entry().read(cx).full_restore().clone())
}

/// Types the new local code and its repetition into the review of a fresh
/// installation.
fn enter_code(
    cx: &mut TestAppContext,
    handle: Handle,
    panel: &gpui_kit::Entity<BackupPanel>,
    code: &'static str,
    repeat: &'static str,
) {
    let panel = panel.clone();
    in_window(cx, handle, move |window, cx| {
        let [first, second] = panel.read(cx).code_inputs().map(Clone::clone);
        first.update(cx, |input, cx| input.set_value(code, window, cx));
        second.update(cx, |input, cx| input.set_value(repeat, window, cx));
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_file_already_at_the_chosen_location_is_refused_in_the_form(cx: &mut TestAppContext) {
    let world = open_backup(cx, "ui-backup-exists", true);
    click(cx, world.handle, "backup-open");
    click(cx, world.handle, "backup-choose-location");
    cx.simulate_new_path_selection(|dir| {
        let taken = dir.join("taken.rfbackup");
        std::fs::write(&taken, b"an older backup").expect("a file there already");
        Some(taken)
    });
    cx.run_until_parked();
    set_input(cx, &world, 0, PASSPHRASE);
    set_input(cx, &world, 1, PASSPHRASE);
    assert!(exists(cx, world.handle, "backup-location-exists"), "the daemon never replaces a file");
    assert_eq!(disabled(cx, &world, "backup-start"), Some(true));
    click(cx, world.handle, "backup-choose-location");
    cx.simulate_new_path_selection(|dir| Some(dir.join("fresh.rfbackup")));
    cx.run_until_parked();
    assert!(!exists(cx, world.handle, "backup-location-exists"));
    assert_ne!(disabled(cx, &world, "backup-start"), Some(true));
}

#[gpui_kit::test]
fn secure_sessions_being_reestablished_show_a_banner_until_the_daemon_says_ready(
    cx: &mut TestAppContext,
) {
    let (fake, state, path) = sdk_fake::start("ui-backup-sessions");
    fake.enable_stream();
    state.lock().expect("state").secure_sessions = Some("reestablishing".to_owned());
    let (handle, shell) = open_sized(cx, sdk_fake::options(&path), 900.);
    wait(cx, "workspace", |cx| page(cx, &shell) == Page::Workspace);
    wait(cx, "the stream", |cx| {
        with_store(cx, &shell, |s| s.sync_status().is_some_and(|x| x.mode == SyncMode::Stream))
    });
    let sessions = |cx: &mut TestAppContext| {
        with_store(cx, &shell, |s| s.accounts().next().map(|a| a.secure_sessions))
    };
    assert_eq!(sessions(cx), Some(SecureSessions::Reestablishing));
    advance(cx, 50);
    assert!(exists(cx, handle, "secure-sessions-banner"), "the workspace says so, persistently");
    fake.publish(
        ACCOUNT,
        "account.secure_sessions.changed",
        serde_json::json!({ "local_account_id": ACCOUNT, "secure_sessions": "ready" }),
    );
    wait(cx, "ready", |cx| sessions(cx) == Some(SecureSessions::Ready));
    advance(cx, 50);
    assert!(!exists(cx, handle, "secure-sessions-banner"));
    fake.shutdown();
}

#[gpui_kit::test]
fn a_fresh_device_restores_a_full_backup_from_the_entry_page(cx: &mut TestAppContext) {
    let (fake, state, path) = sdk_fake::start("ui-backup-entry");
    fake.enable_stream();
    let fake = Arc::new(fake);
    let backup = state.lock().expect("state").backup.clone();
    backup.archive("/b/personal.rfbackup", archive(0));
    let bus = Arc::downgrade(&fake);
    backup.set_publisher(Box::new(move |row| {
        if let Some(bus) = bus.upgrade() {
            bus.publish_job(row);
        }
    }));
    // No account on this device yet.
    state.lock().expect("state").accounts =
        Some(serde_json::json!({ "accounts": [], "account_details": [] }));
    let (handle, shell) = open_sized(cx, sdk_fake::options(&path), 900.);
    wait(cx, "the entry page", |cx| matches!(page(cx, &shell), Page::Entry(_)));
    if page(cx, &shell) == Page::Entry(EntryStep::Node) {
        click_in(cx, handle, "node-n-harbor", "node-confirm");
    }
    wait(cx, "the account step", |cx| page(cx, &shell) == Page::Entry(EntryStep::Account));
    wait(cx, "the job API at daemon scope", |cx| {
        with_store(cx, &shell, |s| {
            s.unsupported_reason(ramflux_desktop_core::methods::RESTORE_VERIFY).is_none()
        })
    });
    click(cx, handle, "entry-path-1");
    assert!(exists(cx, handle, "entry-full-restore"), "a full backup is the default");
    let panel = entry_panel(cx, &shell);
    click(cx, handle, "restore-choose-file");
    cx.simulate_path_prompt_response(|_| Some(vec!["/b/personal.rfbackup".into()]));
    cx.run_until_parked();
    let typed_into = panel.clone();
    in_window(cx, handle, move |window, cx| {
        let input = typed_into.read(cx).inputs()[2].clone();
        input.update(cx, |input, cx| input.set_value(PASSPHRASE, window, cx));
    });
    click(cx, handle, "restore-verify");
    wait(cx, "checking", |cx| {
        with_store(cx, &shell, |s| selectors::latest_backup_job(s).map(|j| j.phase))
            == Some(BackupPhase::Verifying)
    });
    let sent = fake.seen().into_iter().rfind(|s| s.method == "account.restore.verify");
    let sent = sent.expect("sent");
    assert_eq!(sent.account, None, "a daemon-level job");
    assert_eq!(sent.body["input_path"], "/b/personal.rfbackup");
    backup.run_out();
    wait(cx, "verified", |cx| {
        with_store(cx, &shell, |s| selectors::latest_backup_job(s).map(|j| j.phase))
            == Some(BackupPhase::Verified)
    });
    advance(cx, 50);
    assert!(exists(cx, handle, "backup-review"));
    // The daemon will list the account once it is installed.
    state.lock().expect("state").accounts = Some(serde_json::json!({
        "accounts": [],
        "account_details": [{ "id": ACCOUNT, "label": "Personal", "kind": "human",
                              "state": "locked" }],
    }));
    // A fresh installation asks for its own six-digit code, twice, and sends
    // nothing until the code is acceptable and typed the same both times.
    assert!(exists(cx, handle, "restore-code"), "a new account asks for its local code");
    for (code, repeat) in [("", ""), ("12345", "12345"), ("111111", "111111"), ("483926", "483927")]
    {
        enter_code(cx, handle, &panel, code, repeat);
        click(cx, handle, "restore-install");
        advance(cx, 50);
        assert!(
            requests_of(&fake, "account.restore.install").is_empty(),
            "nothing is sent for code {code:?} / {repeat:?}"
        );
    }
    // A mismatch says so under the repeat field and never together with
    // "This code can be used."
    enter_code(cx, handle, &panel, "483926", "483927");
    advance(cx, 50);
    assert!(exists(cx, handle, "restore-code-mismatch"));
    assert!(!exists(cx, handle, "restore-code-hint"), "no 'usable' line beside the mismatch");
    enter_code(cx, handle, &panel, "483926", "483926");
    advance(cx, 50);
    assert!(!exists(cx, handle, "restore-code-mismatch"));
    assert!(exists(cx, handle, "restore-code-hint"), "usable once both match");
    click(cx, handle, "restore-install");
    wait(cx, "installing", |cx| {
        with_store(cx, &shell, |s| selectors::latest_backup_job(s).map(|j| j.phase))
            == Some(BackupPhase::Installing)
    });
    let sent = requests_of(&fake, "account.restore.install");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["passphrase"], "483926", "the new code travels as the passphrase");
    assert_ne!(sent[0]["passphrase"], PASSPHRASE, "never the archive passphrase");
    backup.run_out();
    wait(cx, "restored", |cx| {
        with_store(cx, &shell, |s| selectors::latest_backup_job(s).map(|j| j.phase))
            == Some(BackupPhase::Done)
    });
    wait(cx, "the account listed", |cx| {
        with_store(cx, &shell, |s| s.accounts().next().map(|a| a.lock_state))
            == Some(LockState::Locked)
    });
    advance(cx, 50);
    assert_eq!(page(cx, &shell), Page::Entry(EntryStep::Account));
    assert!(exists(cx, handle, "backup-result"), "the result stays in view");
    assert!(
        exists(cx, handle, "restore-networking-pending"),
        "content restored, networking pending, unlock with the new code"
    );
    // The account is on the picker; its row opens its lock page.
    assert!(exists(cx, handle, &format!("account-{ACCOUNT}")), "and the account can be unlocked");
    // Recover networking asks first (it may sign out other devices), and
    // only the confirmation starts the phrase recovery of that account.
    let recovery_open =
        |cx: &mut TestAppContext| cx.update(|cx| shell.read(cx).entry().read(cx).recovery_open());
    assert!(exists(cx, handle, "restore-recover-networking"));
    click(cx, handle, "restore-recover-networking");
    advance(cx, 50);
    assert!(exists(cx, handle, "restore-recover-confirm"), "it asks before starting");
    assert!(!recovery_open(cx), "nothing starts before the confirmation");
    click(cx, handle, "restore-recover-decline");
    advance(cx, 50);
    assert!(!exists(cx, handle, "restore-recover-confirm"));
    assert!(!recovery_open(cx));
    click(cx, handle, "restore-recover-networking");
    advance(cx, 50);
    click(cx, handle, "restore-recover-continue");
    advance(cx, 50);
    assert!(recovery_open(cx), "the existing phrase recovery of the account opens");
    if let Ok(fake) = Arc::try_unwrap(fake) {
        fake.shutdown();
    }
}

#[gpui_kit::test]
fn the_typed_code_does_not_survive_a_discard(cx: &mut TestAppContext) {
    // The standalone fresh-install restore panel of the entry page.
    let world = restoring(cx, "ui-backup-discard-code");
    let panel = entry_panel(cx, &world.shell);
    enter_code(cx, world.handle, &panel, "483926", "483926");
    click(cx, world.handle, "restore-discard");
    advance(cx, 50);
    let typed = panel.clone();
    assert!(
        typed.read_with(cx, |p, cx| {
            p.code_inputs().iter().all(|i| i.read(cx).value().is_empty())
        }),
        "the typed code does not survive a discard"
    );
    assert!(
        requests_of(&world.fake, "account.restore.install").is_empty(),
        "a discard installs nothing"
    );
}

#[gpui_kit::test]
fn a_discard_in_settings_clears_the_typed_code_too(cx: &mut TestAppContext) {
    let world = open_backup(cx, "ui-backup-discard-settings", true);
    world.backup.archive("/b/personal.rfbackup", archive(0));
    world.backup.demand_local_code(true);
    click(cx, world.handle, "restore-open");
    choose_file(cx, &world, "/b/personal.rfbackup");
    set_input(cx, &world, 2, PASSPHRASE);
    click(cx, world.handle, "restore-verify");
    wait(cx, "checking", |cx| phase(cx, &world) == Some(BackupPhase::Verifying));
    world.backup.run_out();
    wait(cx, "checked", |cx| phase(cx, &world) == Some(BackupPhase::Verified));
    advance(cx, 50);
    click(cx, world.handle, "restore-install");
    wait(cx, "the code asked for", |cx| exists(cx, world.handle, "restore-code"));
    let settings = panel(cx, &world);
    let typed = settings.clone();
    in_window(cx, world.handle, move |window, cx| {
        for input in typed.read(cx).code_inputs().map(Clone::clone) {
            input.update(cx, |input, cx| input.set_value("483926", window, cx));
        }
    });
    cx.run_until_parked();
    click(cx, world.handle, "restore-discard");
    advance(cx, 50);
    assert!(
        settings
            .read_with(cx, |p, cx| p.code_inputs().iter().all(|i| i.read(cx).value().is_empty())),
        "the typed code does not survive a discard"
    );
}

/// A fresh device whose full restore is checked and awaits Restore on the
/// entry page, the daemon reopening the account once it installs. The
/// reopened account's first jobs listing is held back (`account_jobs`), so
/// the interval before it is observed, not raced.
struct Restoring {
    fake: Arc<FakeBus>,
    state: sdk_fake::Shared,
    backup: Arc<FakeBackup>,
    handle: Handle,
    shell: gpui_kit::Entity<Shell>,
}

fn restoring(cx: &mut TestAppContext, name: &str) -> Restoring {
    restoring_with(cx, name, None, false)
}

/// [`restoring`] with a short budget for local requests (the install
/// included), the others unchanged.
fn restoring_short_local(cx: &mut TestAppContext, name: &str) -> Restoring {
    restoring_full(cx, name, None, false, Some(std::time::Duration::from_secs(1)))
}

/// The entry page's restore checked and waiting for Install. `state_dir`: the
/// application state directory (the restore marks are kept there, so a second
/// world over the same one is a restart). `merge`: the account is already on
/// the device, so the restore merges into it.
fn restoring_with(
    cx: &mut TestAppContext,
    name: &str,
    state_dir: Option<&std::path::Path>,
    merge: bool,
) -> Restoring {
    restoring_full(cx, name, state_dir, merge, None)
}

fn restoring_full(
    cx: &mut TestAppContext,
    name: &str,
    state_dir: Option<&std::path::Path>,
    merge: bool,
    local_budget: Option<std::time::Duration>,
) -> Restoring {
    let (fake, state, path) = sdk_fake::start(name);
    fake.enable_stream();
    let fake = Arc::new(fake);
    let backup = state.lock().expect("state").backup.clone();
    backup.archive("/b/personal.rfbackup", archive(0));
    let bus = Arc::downgrade(&fake);
    backup.set_publisher(Box::new(move |row| {
        if let Some(bus) = bus.upgrade() {
            bus.publish_job(row);
        }
    }));
    state.lock().expect("state").accounts =
        Some(serde_json::json!({ "accounts": [], "account_details": [] }));
    // The held jobs listing must outlive the usual 3 s deadline: the test
    // opens it on cue, never on a timer.
    let mut options = sdk_fake::options(&path);
    if let ramflux_desktop_ui::shell::SourceChoice::Rfd(config) = &mut options.source {
        config.deadlines =
            ramflux_desktop_sdk::Deadlines::uniform(std::time::Duration::from_secs(120));
        if let Some(budget) = local_budget {
            config.deadlines.local = budget;
        }
    }
    if let Some(dir) = state_dir {
        options.launch.owned =
            ramflux_desktop_sdk::local::OwnedDaemonFile::at(dir.join("owned-daemon.json"));
    }
    if merge {
        backup.account(ACCOUNT, holdings());
    }
    let (handle, shell) = open_sized(cx, options, 900.);
    wait(cx, "the entry page", |cx| matches!(page(cx, &shell), Page::Entry(_)));
    if page(cx, &shell) == Page::Entry(EntryStep::Node) {
        click_in(cx, handle, "node-n-harbor", "node-confirm");
    }
    wait(cx, "the account step", |cx| page(cx, &shell) == Page::Entry(EntryStep::Account));
    wait(cx, "the job API at daemon scope", |cx| {
        with_store(cx, &shell, |s| {
            s.unsupported_reason(ramflux_desktop_core::methods::RESTORE_VERIFY).is_none()
        })
    });
    click(cx, handle, "entry-path-1");
    let panel = entry_panel(cx, &shell);
    click(cx, handle, "restore-choose-file");
    cx.simulate_path_prompt_response(|_| Some(vec!["/b/personal.rfbackup".into()]));
    cx.run_until_parked();
    in_window(cx, handle, move |window, cx| {
        let input = panel.read(cx).inputs()[2].clone();
        input.update(cx, |input, cx| input.set_value(PASSPHRASE, window, cx));
    });
    click(cx, handle, "restore-verify");
    backup.run_out();
    wait(cx, "verified", |cx| {
        with_store(cx, &shell, |s| selectors::latest_backup_job(s).map(|j| j.phase))
            == Some(BackupPhase::Verified)
    });
    advance(cx, 50);
    Restoring { fake, state, backup, handle, shell }
}

impl Restoring {
    fn set_account(&self, cx: &mut TestAppContext, state: &str) {
        self.set_labeled_account(cx, state, "Personal");
    }

    fn set_labeled_account(&self, cx: &mut TestAppContext, state: &str, label: &str) {
        let open = state == "unlocked";
        let was_locked = self
            .state
            .lock()
            .expect("state")
            .accounts
            .as_ref()
            .and_then(|accounts| accounts["account_details"].as_array())
            .is_some_and(|rows| {
                rows.iter().any(|row| row["id"] == ACCOUNT && row["state"] == "locked")
            });
        self.state.lock().expect("state").accounts = Some(serde_json::json!({
            "accounts": [{ "id": ACCOUNT, "display_name": label, "locked": !open }],
            "account_details": [{ "id": ACCOUNT, "label": label, "kind": "human",
                                  "state": state }],
        }));
        // The fixture models a lifecycle action. The daemon refreshes its
        // account list after that action, without relying on a timer.
        let intent = if !open {
            Some(ramflux_desktop_core::IntentKind::LockAccount {
                account_id: ramflux_desktop_core::AccountId::new(ACCOUNT),
            })
        } else if was_locked {
            Some(ramflux_desktop_core::IntentKind::Unlock {
                account_id: ramflux_desktop_core::AccountId::new(ACCOUNT),
                secret: ramflux_desktop_core::SecretInput::new("fixture passphrase"),
            })
        } else {
            None
        };
        if let Some(intent) = intent {
            let root = cx.update(|cx| self.shell.read(cx).root().clone());
            in_window(cx, self.handle, |window, cx| {
                root.update(cx, |root, cx| root.submit_secret(intent, window, cx))
            });
            if !open {
                wait(cx, "lock detaches the previous account session", |cx| {
                    let store = store_handle(cx, &self.shell);
                    cx.update(|cx| store.read(cx).active_account().is_none())
                });
            }
        }
    }

    /// Installs; as the real daemon does, the account is reopened,
    /// unlocked, and its session's first jobs listing is held back.
    fn install_and_hold(&self, cx: &mut TestAppContext) -> Arc<sdk_fake::Latch> {
        self.set_account(cx, "unlocked");
        let account_jobs = self.state.lock().expect("state").account_jobs.clone();
        account_jobs.close();
        let panel = entry_panel(cx, &self.shell);
        enter_code(cx, self.handle, &panel, "483926", "483926");
        click(cx, self.handle, "restore-install");
        self.backup.run_out();
        wait(cx, "the account's own session", |cx| {
            let store = store_handle(cx, &self.shell);
            cx.update(|cx| store.read(cx).active_account().is_some())
        });
        advance(cx, 300);
        account_jobs
    }

    /// Merges (no new code); the account is open, its session's first jobs
    /// listing is held back.
    fn install_and_hold_merge(&self, cx: &mut TestAppContext) -> Arc<sdk_fake::Latch> {
        self.set_account(cx, "unlocked");
        let account_jobs = self.state.lock().expect("state").account_jobs.clone();
        account_jobs.close();
        click(cx, self.handle, "restore-install");
        self.backup.run_out();
        wait(cx, "the account's own session", |cx| {
            let store = store_handle(cx, &self.shell);
            cx.update(|cx| store.read(cx).active_account().is_some())
        });
        advance(cx, 300);
        account_jobs
    }

    fn step(&self, cx: &mut TestAppContext) -> EntryStep {
        cx.update(|cx| self.shell.read(cx).entry().read(cx).step(cx))
    }

    fn finish(self) {
        if let Ok(fake) = Arc::try_unwrap(self.fake) {
            fake.shutdown();
        }
    }
}

#[gpui_kit::test]
fn a_restored_account_left_closed_is_unlocked_from_the_done_page(cx: &mut TestAppContext) {
    let world = restoring(cx, "ui-backup-entry-closed");
    // The daemon installs the account and leaves it closed, as the contract
    // says: it opens only with the new local code.
    world.state.lock().expect("state").accounts = Some(serde_json::json!({
        "accounts": [],
        "account_details": [{ "id": ACCOUNT, "label": "Personal", "kind": "human",
                              "state": "locked" }],
    }));
    let panel = entry_panel(cx, &world.shell);
    enter_code(cx, world.handle, &panel, "483926", "483926");
    click(cx, world.handle, "restore-install");
    world.backup.run_out();
    wait(cx, "restored, the account closed", |cx| {
        with_store(cx, &world.shell, |s| {
            selectors::latest_backup_job(s).map(|j| j.phase) == Some(BackupPhase::Done)
                && s.accounts().next().map(|a| a.lock_state) == Some(LockState::Locked)
        })
    });
    advance(cx, 300);
    assert!(exists(cx, world.handle, "backup-result"));
    assert!(exists(cx, world.handle, "restore-recover-networking"), "recover stays");
    assert!(exists(cx, world.handle, "backup-job-close"), "done stays");
    assert!(exists(cx, world.handle, "entry-open-account"), "unlock is offered");
    click(cx, world.handle, "entry-open-account");
    advance(cx, 300);
    assert!(!exists(cx, world.handle, "backup-result"), "the result gives way to the lock page");
    let target = cx.update(|cx| world.shell.read(cx).entry().read(cx).unlock_target(cx));
    assert_eq!(target.as_ref().map(|id| id.as_str()), Some(ACCOUNT), "that account's page");
    world.finish();
}

/// Waits in real time, long enough for a request the guard failed to stop to
/// reach the fake bus (the bus runs on its own thread), then lets the window
/// take in what came back.
fn let_the_bus_answer(cx: &mut TestAppContext) {
    for _ in 0..300 {
        std::thread::sleep(std::time::Duration::from_millis(10));
        advance(cx, 50);
    }
}

fn installs(world: &Restoring) -> usize {
    requests_of(&world.fake, "account.restore.install").len()
}

fn job_id(cx: &mut TestAppContext, world: &Restoring) -> ramflux_desktop_core::BackupJobId {
    with_store(cx, &world.shell, |s| selectors::latest_backup_job(s).map(|j| j.id.clone()))
        .expect("job")
}

/// A restore of a fresh installation whose install reply is lost: the
/// outcome is unknown, the job still reads checked and the account it adds
/// is not on the device (its presence would prove the install committed).
fn lost_install(world: &Restoring, cx: &mut TestAppContext) -> ramflux_desktop_core::BackupJobId {
    let panel = entry_panel(cx, &world.shell);
    enter_code(cx, world.handle, &panel, "483926", "483926");
    world.backup.lose_next_install_reply();
    click(cx, world.handle, "restore-install");
    wait(cx, "the unknown outcome said", |cx| exists(cx, world.handle, "restore-install-unknown"));
    assert_eq!(installs(world), 1);
    job_id(cx, world)
}

/// Types a valid code again into `panel` and asks it to install `id`; the
/// code is ready, so only the rule-7 guard can stop the request.
fn install_again(
    cx: &mut TestAppContext,
    world: &Restoring,
    panel: &gpui_kit::Entity<BackupPanel>,
    id: &ramflux_desktop_core::BackupJobId,
) {
    enter_code(cx, world.handle, panel, "582947", "582947");
    assert!(cx.update(|cx| panel.read(cx).code_ready(cx)), "a valid code is typed again");
    let (held, id) = (panel.clone(), id.clone());
    in_window(cx, world.handle, move |window, cx| {
        held.update(cx, |panel, cx| panel.install(id, true, window, cx));
    });
    let_the_bus_answer(cx);
}

fn code_left_in_inputs(cx: &mut TestAppContext, panel: &gpui_kit::Entity<BackupPanel>) -> bool {
    cx.update(|cx| panel.read(cx).code_inputs().iter().all(|i| !i.read(cx).value().is_empty()))
}

#[gpui_kit::test]
fn a_lost_install_reply_is_never_answered_with_a_second_install(cx: &mut TestAppContext) {
    let world = restoring(cx, "ui-backup-entry-lost");
    let id = lost_install(&world, cx);
    let panel = entry_panel(cx, &world.shell);
    // The job still reads checked, yet nothing offers or sends an install.
    assert_eq!(
        with_store(cx, &world.shell, |s| selectors::latest_backup_job(s).map(|j| j.phase)),
        Some(BackupPhase::Verified)
    );
    assert!(!exists(cx, world.handle, "restore-install"), "no install button");
    assert!(!exists(cx, world.handle, "restore-code"), "no new code to type");
    assert!(exists(cx, world.handle, "restore-discard"), "discard is the way out");
    assert!(cx.update(|cx| panel.read(cx).install_outcome_unknown(&id, cx)));
    // The code is typed AGAIN, valid, and the caller asks anyway.
    install_again(cx, &world, &panel, &id);
    assert_eq!(installs(&world), 1, "no second install, whatever the caller does");
    assert!(code_left_in_inputs(cx, &panel), "a refused install does not take the code");
    assert!(cx.update(|cx| panel.read(cx).holds_install()), "the job id stays held");
    // The same through the intent root, with no panel in between: policy
    // refuses a marked job whoever sends it.
    for code in ["", "483926"] {
        let root = cx.update(|cx| world.shell.read(cx).root().clone());
        let kind = ramflux_desktop_core::IntentKind::InstallRestore {
            job_id: id.clone(),
            code: ramflux_desktop_core::SecretInput::new(code),
        };
        in_window(cx, world.handle, move |window, cx| {
            root.update(cx, |root, cx| {
                root.submit(ramflux_desktop_core::Intent::human(kind), window, cx)
            });
        });
        let_the_bus_answer(cx);
        assert_eq!(installs(&world), 1, "policy refuses code {code:?}");
    }
    click(cx, world.handle, "restore-discard");
    wait(cx, "cancelled", |cx| {
        with_store(cx, &world.shell, |s| selectors::latest_backup_job(s).map(|j| j.phase))
            == Some(BackupPhase::Cancelled)
    });
    assert!(!cx.update(|cx| panel.read(cx).holds_install()), "discard clears the hold");
    assert!(!cx.update(|cx| panel.read(cx).install_outcome_unknown(&id, cx)), "and the mark");
    assert_eq!(requests_of(&world.fake, "account.backup.cancel").len(), 1);
    assert_eq!(installs(&world), 1);
    world.finish();
}

#[gpui_kit::test]
fn the_other_panel_refuses_the_install_of_a_job_the_first_lost(cx: &mut TestAppContext) {
    let world = restoring(cx, "ui-backup-entry-lost-other");
    let id = lost_install(&world, cx);
    // The Settings panel is another instance over the same store and root.
    let other = cx.update(|cx| world.shell.read(cx).settings().read(cx).backup_panel().clone());
    assert!(
        cx.update(|cx| other.read(cx).install_outcome_unknown(&id, cx)),
        "it reads the session's mark and renders the rule-7 state"
    );
    install_again(cx, &world, &other, &id);
    assert_eq!(installs(&world), 1, "the second panel sends no second install");
    assert!(code_left_in_inputs(cx, &other), "and does not take the code");
    world.finish();
}

#[gpui_kit::test]
fn a_restart_inside_the_window_does_not_offer_install_for_a_lost_job(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("rf-ui-restart-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("state dir");
    let first = restoring_with(cx, "ui-backup-restart-a", Some(&dir), false);
    let id = lost_install(&first, cx);
    let file = dir.join(ramflux_desktop_core::INSTALL_MARKS_FILE);
    let text = std::fs::read_to_string(&file).expect("the mark is on disk");
    assert!(text.contains(id.as_str()) && text.contains("marked_at"), "{text}");
    first.finish();
    // A new process: a new store loading the state file. The daemon still
    // lists the job as checked (job-1 again).
    let second = restoring_with(cx, "ui-backup-restart-b", Some(&dir), false);
    assert_eq!(job_id(cx, &second), id);
    assert_eq!(
        with_store(cx, &second.shell, |s| selectors::latest_backup_job(s).map(|j| j.phase)),
        Some(BackupPhase::Verified)
    );
    assert!(exists(cx, second.handle, "restore-install-unknown"), "the rule-7 state");
    assert!(!exists(cx, second.handle, "restore-install"), "no Install after a restart");
    let panel = entry_panel(cx, &second.shell);
    install_again(cx, &second, &panel, &id);
    assert_eq!(installs(&second), 0, "no install request at all");
    // Discard ends it, and the file goes with it.
    click(cx, second.handle, "restore-discard");
    wait(cx, "cancelled", |cx| {
        with_store(cx, &second.shell, |s| selectors::latest_backup_job(s).map(|j| j.phase))
            == Some(BackupPhase::Cancelled)
    });
    assert!(!file.exists(), "the mark is dropped when the job ends");
    second.finish();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Asks for the install of the checked job and holds its answer at the
/// daemon: the request has arrived, nothing has come back. The mark must
/// already be in the state file at that point (it is written before the
/// request is sent, not when the reply is found lost).
fn install_in_flight(
    world: &Restoring,
    cx: &mut TestAppContext,
    file: Option<&std::path::Path>,
) -> ramflux_desktop_core::BackupJobId {
    let id = job_id(cx, world);
    let panel = entry_panel(cx, &world.shell);
    enter_code(cx, world.handle, &panel, "483926", "483926");
    world.fake.hold_next_answer("account.restore.install");
    click(cx, world.handle, "restore-install");
    wait(cx, "the install at the daemon", |_| world.fake.answer_held());
    assert_eq!(installs(world), 1);
    if let Some(file) = file {
        let text = std::fs::read_to_string(file).expect("the mark is on disk before any answer");
        assert!(text.contains(id.as_str()), "{text}");
    }
    id
}

/// Submits an install of `id` through the intent root, as any caller may.
fn submit_install(
    cx: &mut TestAppContext,
    world: &Restoring,
    id: &ramflux_desktop_core::BackupJobId,
    code: &str,
) {
    let root = cx.update(|cx| world.shell.read(cx).root().clone());
    let kind = ramflux_desktop_core::IntentKind::InstallRestore {
        job_id: id.clone(),
        code: ramflux_desktop_core::SecretInput::new(code),
    };
    in_window(cx, world.handle, move |window, cx| {
        root.update(cx, |root, cx| {
            root.submit(ramflux_desktop_core::Intent::human(kind), window, cx)
        });
    });
}

/// The daemon lists the account as `state` and the window reads the list
/// again (the job stream ends and is opened again, which refreshes the
/// daemon's view); waits until the account session is open (`unlocked`) or
/// gone (`locked`).
fn account_seen_as(cx: &mut TestAppContext, world: &Restoring, state: &str) {
    let open = state == "unlocked";
    world.state.lock().expect("state").accounts = Some(serde_json::json!({
        "accounts": [{ "id": ACCOUNT, "display_name": "Personal", "locked": !open }],
        "account_details": [{ "id": ACCOUNT, "label": "Personal", "kind": "human",
                              "state": state }],
    }));
    world.fake.end_job_streams(false);
    wait(cx, "the account session follows the daemon", |cx| {
        let store = store_handle(cx, &world.shell);
        cx.update(|cx| store.read(cx).active_account().is_some()) == open
    });
    advance(cx, 300);
}

/// Opens the account and waits for its session to list `id` as checked.
fn reopen_account(
    cx: &mut TestAppContext,
    world: &Restoring,
    id: &ramflux_desktop_core::BackupJobId,
) {
    account_seen_as(cx, world, "unlocked");
    wait(cx, "the job listed in the account session", |cx| {
        with_store(cx, &world.shell, |s| {
            s.backup_job(id).is_some_and(|j| j.phase == BackupPhase::Verified)
        })
    });
    advance(cx, 300);
}

#[gpui_kit::test]
fn a_session_switch_mid_install_keeps_the_mark_and_refuses_a_second_install(
    cx: &mut TestAppContext,
) {
    // A merge: the account is on the device and open, so the install goes
    // out on the account's own session.
    let world = restoring_with(cx, "ui-backup-switch-mid-install", None, true);
    let id = job_id(cx, &world);
    reopen_account(cx, &world, &id);
    world.fake.hold_next_answer("account.restore.install");
    world.backup.lose_next_install_reply();
    submit_install(cx, &world, &id, "");
    wait(cx, "the install at the daemon", |_| world.fake.answer_held());
    // The account locks while the daemon works: its session (the one that
    // sent the install) goes away, and with it any panel hold.
    account_seen_as(cx, &world, "locked");
    // Only now is the reply lost, with no session left to hear it.
    world.fake.release_held_answer();
    let_the_bus_answer(cx);
    // The account opens again in a new session; the job still reads checked.
    reopen_account(cx, &world, &id);
    let settings = cx.update(|cx| world.shell.read(cx).settings().read(cx).backup_panel().clone());
    assert!(cx.update(|cx| settings.read(cx).install_outcome_unknown(&id, cx)));
    for code in ["", "483926"] {
        submit_install(cx, &world, &id, code);
        let_the_bus_answer(cx);
    }
    assert_eq!(installs(&world), 1, "no second install after the switch");
    world.finish();
}

#[gpui_kit::test]
fn a_window_closed_mid_install_leaves_the_mark_for_the_next_start(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("rf-ui-mid-install-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("state dir");
    let file = dir.join(ramflux_desktop_core::INSTALL_MARKS_FILE);
    let first = restoring_with(cx, "ui-backup-mid-install-a", Some(&dir), false);
    let id = install_in_flight(&first, cx, Some(&file));
    // The app quits (or its window closes) with the install still at the
    // daemon, before any answer or failure reaches a panel; the next start
    // reads the state file while the daemon still lists the job as checked.
    let second = restoring_with(cx, "ui-backup-mid-install-b", Some(&dir), false);
    assert_eq!(job_id(cx, &second), id);
    assert!(exists(cx, second.handle, "restore-install-unknown"), "the rule-7 state");
    assert!(!exists(cx, second.handle, "restore-install"), "no Install offered");
    let panel = entry_panel(cx, &second.shell);
    install_again(cx, &second, &panel, &id);
    assert_eq!(installs(&second), 0, "no install request from the next start");
    first.fake.release_held_answer();
    second.finish();
    first.finish();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Starts a second restore job on the daemon beside the first (as another
/// frontend would) and checks it.
fn second_job(cx: &mut TestAppContext, world: &Restoring) -> ramflux_desktop_core::BackupJobId {
    world.backup.allow_concurrent_jobs();
    let body =
        serde_json::json!({ "input_path": "/b/personal.rfbackup", "passphrase": PASSPHRASE });
    world.backup.handle("account.restore.verify", None, &body).expect("started");
    world.backup.run_out();
    wait(cx, "the second job checked", |cx| {
        with_store(cx, &world.shell, |s| {
            s.backup_job(&ramflux_desktop_core::BackupJobId::new("job-2"))
                .is_some_and(|j| j.phase == BackupPhase::Verified)
        })
    });
    advance(cx, 50);
    ramflux_desktop_core::BackupJobId::new("job-2")
}

#[gpui_kit::test]
fn two_lost_jobs_are_each_installed_once_at_most_through_either_panel_and_after_a_restart(
    cx: &mut TestAppContext,
) {
    let dir = std::env::temp_dir().join(format!("rf-ui-two-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("state dir");
    let world = restoring_with(cx, "ui-backup-two-a", Some(&dir), false);
    let first = lost_install(&world, cx);
    let second = second_job(cx, &world);
    let entry = entry_panel(cx, &world.shell);
    enter_code(cx, world.handle, &entry, "483926", "483926");
    world.backup.lose_next_install_reply();
    let (panel, id) = (entry.clone(), second.clone());
    in_window(cx, world.handle, move |window, cx| {
        panel.update(cx, |panel, cx| panel.install(id, true, window, cx));
    });
    wait(cx, "the second install asked", |_| installs(&world) == 2);
    wait(cx, "the second outcome unknown", |cx| {
        cx.update(|cx| entry.read(cx).install_outcome_unknown(&second, cx))
    });
    assert_eq!(installs(&world), 2, "one request per job");
    let settings = cx.update(|cx| world.shell.read(cx).settings().read(cx).backup_panel().clone());
    for panel in [&entry, &settings] {
        for id in [&first, &second] {
            assert!(cx.update(|cx| panel.read(cx).install_outcome_unknown(id, cx)));
            install_again(cx, &world, panel, id);
        }
    }
    assert_eq!(installs(&world), 2, "no job is installed again from either panel");
    world.finish();
    // A restart: both ids come back from the state file.
    let after = restoring_with(cx, "ui-backup-two-b", Some(&dir), false);
    second_job(cx, &after);
    let entry = entry_panel(cx, &after.shell);
    for id in [&first, &second] {
        assert!(cx.update(|cx| entry.read(cx).install_outcome_unknown(id, cx)), "{id:?}");
        install_again(cx, &after, &entry, id);
    }
    assert_eq!(installs(&after), 0, "nothing is installed after a restart");
    after.finish();
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui_kit::test]
fn a_merge_restore_never_offers_unlock_on_the_done_page(cx: &mut TestAppContext) {
    let world = restoring_with(cx, "ui-backup-entry-merge", None, true);
    assert!(!exists(cx, world.handle, "restore-code"), "a merge asks for no new code");
    // The account the restore merges into is open, as core requires.
    let account_jobs = world.install_and_hold_merge(cx);
    account_jobs.open();
    wait(cx, "the jobs listed", |cx| {
        with_store(cx, &world.shell, |s| {
            s.is_listed(ramflux_desktop_core::Listing::BackupJobs)
                && s.accounts().next().map(|a| a.lock_state) == Some(LockState::Unlocked)
                && selectors::latest_backup_job(s).map(|j| j.phase) == Some(BackupPhase::Done)
        })
    });
    advance(cx, 300);
    assert!(exists(cx, world.handle, "backup-result"), "the merge result is in view");
    assert!(exists(cx, world.handle, "backup-job-close"));
    assert!(!exists(cx, world.handle, "entry-open-account"), "a merge never offers unlock");
    assert!(!exists(cx, world.handle, "restore-recover-networking"));
    world.finish();
}

#[gpui_kit::test]
fn the_restore_result_stays_in_view_when_the_daemon_reopens_the_account(cx: &mut TestAppContext) {
    let world = restoring(cx, "ui-backup-entry-open");
    let account_jobs = world.install_and_hold(cx);
    assert!(
        with_store(cx, &world.shell, |s| !s.is_listed(ramflux_desktop_core::Listing::BackupJobs)),
        "the account session has listed nothing yet"
    );
    // What is rendered, not only what is routed: the account step with the
    // restore result as last seen, never the daemon step.
    assert_eq!(page(cx, &world.shell), Page::Entry(EntryStep::Account));
    assert_eq!(world.step(cx), EntryStep::Account, "the rendered step follows the hold");
    assert!(exists(cx, world.handle, "entry-restore-finishing"));
    // The title bar reads the daemon's own status while the account session
    // is silent: the daemon is up, so it does not say it is disconnected.
    // A connected daemon raises no source alarm in the status banner.
    let store = store_handle(cx, &world.shell);
    assert_eq!(
        cx.update(|cx| store.read(cx).shown_source_status()),
        ramflux_desktop_core::SourceStatus::Connected,
        "the banner reads the daemon's own status"
    );
    assert_eq!(source_shown(cx, &world), None, "the daemon is connected");
    // Only the finishing line shows: neither "Content restored" nor an
    // active "Done" before the job is done and listed.
    assert!(exists(cx, world.handle, "entry-restore-finishing-line"));
    assert!(!exists(cx, world.handle, "backup-result"), "no result while finishing");
    assert!(!exists(cx, world.handle, "backup-job-close"), "no Done while finishing");
    assert!(!exists(cx, world.handle, "passphrase"), "no unlock form for an open account");
    account_jobs.open();
    wait(cx, "the jobs listed", |cx| {
        with_store(cx, &world.shell, |s| {
            s.is_listed(ramflux_desktop_core::Listing::BackupJobs)
                && s.accounts().next().map(|a| a.lock_state) == Some(LockState::Unlocked)
        })
    });
    advance(cx, 300);
    assert_eq!(page(cx, &world.shell), Page::Entry(EntryStep::Account), "the result is held");
    assert!(!exists(cx, world.handle, "entry-restore-finishing"));
    assert!(exists(cx, world.handle, "backup-result"), "counts, kept-newer and the file check");
    // The daemon reopened the account: nothing to unlock (rule 5), the
    // result closes with Done.
    assert!(!exists(cx, world.handle, "entry-open-account"));
    assert!(exists(cx, world.handle, "restore-recover-networking"));
    assert!(exists(cx, world.handle, "restore-networking-pending"));
    click(cx, world.handle, "backup-job-close");
    wait(cx, "the workspace", |cx| page(cx, &world.shell) == Page::Workspace);
    world.finish();
}

#[gpui_kit::test]
fn a_daemon_that_goes_away_during_the_hold_releases_it(cx: &mut TestAppContext) {
    let world = restoring(cx, "ui-backup-entry-gone");
    let account_jobs = world.install_and_hold(cx);
    assert_eq!(world.step(cx), EntryStep::Account, "held while the daemon is there");
    // The daemon stops: the page falls back to the daemon step, which has
    // the daemon controls and says it is not reachable.
    let Restoring { fake, handle, shell, .. } = world;
    let fake = Arc::try_unwrap(fake).ok().expect("only the test holds the daemon");
    fake.shutdown();
    wait(cx, "the daemon is seen gone", |cx| {
        let store = store_handle(cx, &shell);
        cx.update(|cx| store.read(cx).daemon_unreachable())
    });
    wait(cx, "the daemon step", |cx| {
        cx.update(|cx| shell.read(cx).entry().read(cx).step(cx)) == EntryStep::Daemon
    });
    assert!(!cx.update(|cx| shell.read(cx).entry().read(cx).awaits_restore_listing(cx)));
    assert!(exists(cx, handle, "entry-daemon-state"), "the daemon step is rendered");
    // Only now let the held listing go (its answer has nowhere to arrive).
    account_jobs.open();
}

#[gpui_kit::test]
fn only_the_installed_restore_is_held_not_an_old_one_after_lock_and_unlock(
    cx: &mut TestAppContext,
) {
    let world = restoring(cx, "ui-backup-entry-relock");
    let account_jobs = world.install_and_hold(cx);
    account_jobs.open();
    wait(cx, "the jobs listed", |cx| {
        with_store(cx, &world.shell, |s| s.is_listed(ramflux_desktop_core::Listing::BackupJobs))
    });
    advance(cx, 300);
    let awaits = |cx: &mut TestAppContext| {
        cx.update(|cx| world.shell.read(cx).entry().read(cx).awaits_restore_listing(cx))
    };
    assert!(!awaits(cx), "the first listing ended the hold");
    // The account locks and opens again: a fresh session starts empty, and
    // the old, unclosed result must not take the page over again.
    world.set_account(cx, "locked");
    wait(cx, "locked", |cx| {
        with_store(cx, &world.shell, |s| {
            s.accounts().next().map(|a| a.lock_state) != Some(LockState::Unlocked)
        })
    });
    account_jobs.close();
    world.set_account(cx, "unlocked");
    wait(cx, "the new session", |cx| {
        with_store(cx, &world.shell, |s| !s.is_listed(ramflux_desktop_core::Listing::BackupJobs))
    });
    advance(cx, 300);
    assert!(!awaits(cx), "no hold: the installed restore is not awaited any more");
    account_jobs.open();
    world.finish();
}

/// The source alarm the status banner shows (none while connected).
fn source_shown(cx: &mut TestAppContext, world: &Restoring) -> Option<String> {
    in_window(cx, world.handle, |window, _| {
        window.try_find("status-source-value").and_then(|e| e.label().map(str::to_owned))
    })
}

#[gpui_kit::test]
fn a_freshly_unlocked_account_shows_a_loading_line_not_the_daemon_step(cx: &mut TestAppContext) {
    let world = restoring(cx, "ui-backup-entry-fresh");
    let account_jobs = world.install_and_hold(cx);
    account_jobs.open();
    wait(cx, "the jobs listed", |cx| {
        with_store(cx, &world.shell, |s| s.is_listed(ramflux_desktop_core::Listing::BackupJobs))
    });
    advance(cx, 300);
    // The account locks and opens again, and its new session has received
    // nothing yet.
    world.set_account(cx, "locked");
    wait(cx, "locked", |cx| {
        with_store(cx, &world.shell, |s| {
            s.accounts().next().map(|a| a.lock_state) != Some(LockState::Unlocked)
        })
    });
    let account_reads = world.state.lock().expect("state").account_reads.clone();
    account_reads.close();
    world.set_account(cx, "unlocked");
    wait(cx, "the new session", |cx| {
        with_store(cx, &world.shell, |s| !s.is_listed(ramflux_desktop_core::Listing::BackupJobs))
    });
    advance(cx, 300);
    // What is rendered: the account step with a neutral line, never the
    // daemon step (the daemon is there).
    assert_eq!(world.step(cx), EntryStep::Account);
    assert!(exists(cx, world.handle, "entry-session-loading"));
    assert!(!exists(cx, world.handle, "entry-daemon-state"), "no daemon step is rendered");
    // The page value agrees with the rendered step, and the title bar
    // reads the daemon's own status, not the empty session's.
    assert_eq!(page(cx, &world.shell), Page::Entry(EntryStep::Account));
    // A connected daemon raises no source alarm in the status banner.
    let store = store_handle(cx, &world.shell);
    assert_eq!(
        cx.update(|cx| store.read(cx).shown_source_status()),
        ramflux_desktop_core::SourceStatus::Connected,
        "the banner reads the daemon's own status"
    );
    assert_eq!(source_shown(cx, &world), None, "the daemon is connected");
    account_reads.open();
    wait(cx, "the first data", |cx| !exists(cx, world.handle, "entry-session-loading"));
    world.finish();
}

/// A restored account that is locked and opened again while its new
/// session's answers are held back for good: the loading line first, then
/// (past the bound) the error. Returns the latch holding the answers.
fn never_loading(cx: &mut TestAppContext, world: &Restoring) -> Arc<sdk_fake::Latch> {
    let account_reads = never_loading_as(cx, world, "Personal");
    // The error names the account by its label.
    let named = |cx: &mut TestAppContext, id: &'static str| {
        in_window(cx, world.handle, move |window, _| {
            window.try_find(id).and_then(|e| e.label().map(str::to_owned))
        })
    };
    let failed = tr_args("entry.account.load_failed_single", &[("name", "Personal")]);
    assert_eq!(
        named(cx, "entry-session-failed-text"),
        Some(failed.to_string()),
        "the error names it"
    );
    account_reads
}

/// [`never_loading`] for an account the daemon lists with `label`.
fn never_loading_as(
    cx: &mut TestAppContext,
    world: &Restoring,
    label: &str,
) -> Arc<sdk_fake::Latch> {
    let account_jobs = world.install_and_hold(cx);
    account_jobs.open();
    wait(cx, "the jobs listed", |cx| {
        with_store(cx, &world.shell, |s| s.is_listed(ramflux_desktop_core::Listing::BackupJobs))
    });
    advance(cx, 300);
    world.set_labeled_account(cx, "locked", label);
    wait(cx, "locked", |cx| {
        with_store(cx, &world.shell, |s| {
            s.accounts().next().map(|a| a.lock_state) != Some(LockState::Unlocked)
        })
    });
    let account_reads = world.state.lock().expect("state").account_reads.clone();
    account_reads.close();
    world.set_labeled_account(cx, "unlocked", label);
    wait(cx, "the loading line", |cx| exists(cx, world.handle, "entry-session-loading"));
    assert!(!exists(cx, world.handle, "entry-session-retry"), "nothing to retry yet");
    // Past the bound with no answer: the error and the ways out replace
    // the spinner.
    advance(cx, 10_500);
    assert!(exists(cx, world.handle, "entry-session-failed"));
    assert!(exists(cx, world.handle, "entry-session-retry"));
    // One account: the way out is "Add another account" (10.17 row 4).
    assert!(exists(cx, world.handle, "entry-session-add"));
    assert!(!exists(cx, world.handle, "entry-session-accounts"));
    // One lock concept (D-6): the error offers no session lock.
    assert!(!exists(cx, world.handle, "entry-session-lock"));
    assert!(!exists(cx, world.handle, "entry-session-loading"));
    assert_eq!(world.step(cx), EntryStep::Account);
    account_reads
}

fn status_reads(world: &Restoring) -> usize {
    world.fake.seen().iter().filter(|s| s.account.is_some() && s.method == "account.status").count()
}

#[gpui_kit::test]
fn an_account_that_never_loads_says_so_and_try_again_opens_it_anew(cx: &mut TestAppContext) {
    let world = restoring(cx, "ui-backup-entry-never");
    let account_reads = never_loading(cx, &world);
    let before = status_reads(&world);
    click(cx, world.handle, "entry-session-retry");
    // The loading line is back, and the daemon is asked again.
    wait(cx, "the loading line again", |cx| exists(cx, world.handle, "entry-session-loading"));
    assert!(!exists(cx, world.handle, "entry-session-retry"));
    wait(cx, "the daemon asked again", |_| status_reads(&world) > before);
    // This time the account answers.
    account_reads.open();
    wait(cx, "the account loaded", |cx| {
        !exists(cx, world.handle, "entry-session-loading")
            && !exists(cx, world.handle, "entry-session-failed")
    });
    world.finish();
}

#[gpui_kit::test]
fn an_account_without_a_label_is_never_named_by_its_id_in_the_error(cx: &mut TestAppContext) {
    let world = restoring(cx, "ui-backup-entry-never-id");
    // The daemon lists the account with a blank label: "Account" names it,
    // never its id (D-1).
    let account_reads = never_loading_as(cx, &world, "  ");
    let named = |cx: &mut TestAppContext, id: &'static str| {
        in_window(cx, world.handle, move |window, _| {
            window.try_find(id).and_then(|e| e.label().map(str::to_owned))
        })
    };
    let fallback = tr("entry.account.fallback");
    let failed = tr_args("entry.account.load_failed_single", &[("name", &fallback)]);
    assert_eq!(named(cx, "entry-session-failed-text"), Some(failed.to_string()));
    account_reads.open();
    world.finish();
}

/// The error names the account by its whole label, however long.
fn error_names_the_whole_account(cx: &mut TestAppContext, name: &str, label: &str) {
    let world = restoring(cx, name);
    let account_reads = never_loading_as(cx, &world, label);
    let named = |cx: &mut TestAppContext, id: &'static str| {
        in_window(cx, world.handle, move |window, _| {
            window.try_find(id).and_then(|e| e.label().map(str::to_owned))
        })
    };
    let failed = tr_args("entry.account.load_failed_single", &[("name", label)]);
    assert_eq!(
        named(cx, "entry-session-failed-text"),
        Some(failed.to_string()),
        "the error is whole"
    );
    account_reads.open();
    world.finish();
}

#[gpui_kit::test]
fn a_long_latin_account_label_is_named_whole_in_the_error(cx: &mut TestAppContext) {
    let label = "Quarterly planning and archive account of the operations team";
    error_names_the_whole_account(cx, "ui-backup-entry-never-long", label);
}

#[gpui_kit::test]
fn a_long_cjk_account_label_is_named_whole_in_the_error(cx: &mut TestAppContext) {
    let label = "\u{7b2c}\u{56db}\u{5b63}\u{5ea6}\u{8fd0}\u{8425}\u{56e2}\u{961f}\u{7684}\u{89c4}\u{5212}\u{4e0e}\u{5f52}\u{6863}\u{8d26}\u{6237}\u{7b2c}\u{56db}\u{5b63}\u{5ea6}\u{8fd0}\u{8425}\u{56e2}\u{961f}";
    error_names_the_whole_account(cx, "ui-backup-entry-never-cjk", label);
}

#[gpui_kit::test]
fn an_account_label_of_marks_and_emoji_is_named_whole_in_the_error(cx: &mut TestAppContext) {
    let label = "Cafe\u{301} team 👨\u{200d}👩\u{200d}👧\u{200d}👦 archive 🚀 account 🚀 of ops";
    error_names_the_whole_account(cx, "ui-backup-entry-never-emoji", label);
}

/// One lock concept (D-6, lead decision 10.12): the error of an account that
/// never loads offers Try again only; nothing on it sends `account.lock`.
#[gpui_kit::test]
fn an_account_that_never_loads_offers_no_session_lock(cx: &mut TestAppContext) {
    let world = restoring(cx, "ui-backup-entry-never-lock");
    let account_reads = never_loading(cx, &world);
    assert!(!exists(cx, world.handle, "entry-session-lock"));
    let locks =
        |world: &Restoring| world.fake.seen().iter().filter(|s| s.method == "account.lock").count();
    let before = locks(&world);
    click(cx, world.handle, "entry-session-retry");
    advance(cx, 300);
    assert_eq!(locks(&world), before, "Try again never locks the account");
    account_reads.open();
    world.finish();
}

#[gpui_kit::test]
fn a_daemon_without_the_job_api_gates_the_full_restore(cx: &mut TestAppContext) {
    let (fake, state, path) = sdk_fake::start("ui-backup-entry-key");
    fake.enable_stream();
    {
        let state = state.lock().expect("state");
        state.backup.set_available(false);
    }
    state.lock().expect("state").accounts =
        Some(serde_json::json!({ "accounts": [], "account_details": [] }));
    let (handle, shell) = open_sized(cx, sdk_fake::options(&path), 900.);
    wait(cx, "the entry page", |cx| matches!(page(cx, &shell), Page::Entry(_)));
    if page(cx, &shell) == Page::Entry(EntryStep::Node) {
        click_in(cx, handle, "node-n-harbor", "node-confirm");
    }
    wait(cx, "the account step", |cx| page(cx, &shell) == Page::Entry(EntryStep::Account));
    advance(cx, 300);
    click(cx, handle, "entry-path-1");
    // The full restore is the only one offered; its Check is gated.
    assert!(exists(cx, handle, "entry-full-restore"));
    let gated = in_window(cx, handle, |window, _| window.find("restore-verify").disabled());
    assert_eq!(gated, Some(true));
    fake.shutdown();
}

#[gpui_kit::test]
fn a_merge_restore_whose_account_reads_closed_never_offers_unlock(cx: &mut TestAppContext) {
    let world = restoring_with(cx, "ui-backup-entry-merge-closed", None, true);
    // The merged account was closed while the install ran (a lock from
    // another frontend): the done page of a merge still offers no unlock.
    world.state.lock().expect("state").accounts = Some(serde_json::json!({
        "accounts": [],
        "account_details": [{ "id": ACCOUNT, "label": "Personal", "kind": "human",
                              "state": "locked" }],
    }));
    click(cx, world.handle, "restore-install");
    world.backup.run_out();
    wait(cx, "merged, the account closed", |cx| {
        with_store(cx, &world.shell, |s| {
            selectors::latest_backup_job(s).map(|j| j.phase) == Some(BackupPhase::Done)
                && s.accounts().next().map(|a| a.lock_state) == Some(LockState::Locked)
        })
    });
    advance(cx, 300);
    assert!(exists(cx, world.handle, "backup-result"), "the merge result is in view");
    assert!(exists(cx, world.handle, "backup-job-close"), "done stays");
    assert!(!exists(cx, world.handle, "entry-open-account"), "a merge never offers unlock");
    world.finish();
}

#[gpui_kit::test]
fn an_install_that_times_out_is_held_like_a_lost_reply(cx: &mut TestAppContext) {
    let world = restoring_short_local(cx, "ui-backup-entry-timeout");
    world.state.lock().expect("state").accounts = Some(serde_json::json!({
        "accounts": [],
        "account_details": [{ "id": ACCOUNT, "label": "Personal", "kind": "human",
                              "state": "locked" }],
    }));
    let panel = entry_panel(cx, &world.shell);
    enter_code(cx, world.handle, &panel, "483926", "483926");
    // The reply comes after the 1 s budget: the client gives up first.
    world.backup.stall_next_install_reply(std::time::Duration::from_secs(3));
    click(cx, world.handle, "restore-install");
    wait(cx, "the unknown outcome said", |cx| exists(cx, world.handle, "restore-install-unknown"));
    let failure = with_store(cx, &world.shell, |s| {
        s.failures()
            .iter()
            .find(|f| f.method == ramflux_desktop_core::methods::RESTORE_INSTALL)
            .map(|f| f.code.clone())
    });
    assert_eq!(failure, Some(ramflux_desktop_core::FailureCode::Timeout), "a timeout, not a loss");
    assert_eq!(installs(&world), 1);
    let id = job_id(cx, &world);
    assert!(cx.update(|cx| panel.read(cx).install_outcome_unknown(&id, cx)));
    assert!(!exists(cx, world.handle, "restore-install"), "no install button");
    install_again(cx, &world, &panel, &id);
    assert_eq!(installs(&world), 1, "no second install");
    world.finish();
}

#[gpui_kit::test]
fn a_full_set_of_held_restores_says_so_and_offers_no_install(cx: &mut TestAppContext) {
    let world = restoring(cx, "ui-backup-entry-cap");
    let marks = with_store(cx, &world.shell, |s| s.install_marks().clone());
    for n in 0..ramflux_desktop_core::MAX_INSTALL_MARKS {
        marks.mark(&ramflux_desktop_core::BackupJobId::new(format!("held-{n}")));
    }
    advance(cx, 300);
    let panel = entry_panel(cx, &world.shell);
    assert!(cx.update(|cx| panel.read(cx).install_cap_reached(cx)));
    in_window(cx, world.handle, |_, _| {});
    advance(cx, 300);
    assert!(exists(cx, world.handle, "restore-install-cap"), "the cap is said in words");
    assert_eq!(installs(&world), 0);
    world.finish();
}
