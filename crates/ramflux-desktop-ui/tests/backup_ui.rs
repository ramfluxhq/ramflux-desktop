// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Settings · Backup on Desktop L1: creating full backups (with location,
//! double-entry passphrase, missing-attachment confirmation, and progress)
//! works through the job API, while Desktop L1 hides backup restore (which
//! runs on the primary mobile device).

mod common;
mod sdk_fake;

use std::sync::Arc;

use common::*;
use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use ramflux_desktop_core::{
    BackupFailure, BackupJob, BackupPhase, SecureSessions, SyncMode, selectors,
};
use ramflux_desktop_test::fake_backup::{Counts, FakeBackup};
use ramflux_desktop_test::fake_bus::FakeBus;
use ramflux_desktop_ui::Shell;
use ramflux_desktop_ui::route::Page;
use ramflux_desktop_ui::settings::SettingsSection;
use ramflux_desktop_ui::settings::backup::Form;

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

fn requests(world: &World, method: &str) -> Vec<serde_json::Value> {
    world.fake.seen().into_iter().filter(|s| s.method == method).map(|s| s.body).collect()
}

#[gpui_kit::test]
fn a_full_backup_asks_where_and_a_passphrase_twice_then_shows_progress_and_counts(
    cx: &mut TestAppContext,
) {
    let world = open_backup(cx, "ui-backup-create", true);
    assert!(!exists(cx, world.handle, "restore-open"), "Desktop L1 hides backup restore");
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
fn without_the_job_api_backup_is_disabled_and_restore_is_hidden(cx: &mut TestAppContext) {
    let world = open_backup(cx, "ui-backup-absent", false);
    advance(cx, 300);
    assert_eq!(disabled(cx, &world, "backup-open"), Some(true));
    assert!(!exists(cx, world.handle, "restore-open"), "Desktop L1 hides backup restore");
    assert!(!requests(&world, "account.backup.jobs").is_empty(), "it asked");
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
