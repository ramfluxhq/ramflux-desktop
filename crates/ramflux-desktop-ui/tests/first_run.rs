// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! First run on the daemon source: no daemon answers, so the entry page
//! offers "Start local daemon" and starts nothing by itself; a start runs the
//! configured program on the watched socket and can be stopped; a missing
//! program disables the offer and points to Settings › Diagnostics; a daemon
//! that exits at once is reported; launch settings typed in Settings ›
//! Diagnostics persist; a daemon left behind by a crashed session is offered
//! for a graceful stop, and a daemon the user started is not.
//!
//! This test binary stands in for `rf` (it records its arguments, then
//! waits or exits as the test set up, see `stand_in`), so no real daemon
//! runs here and no newly written program is started. It has its own
//! `main` for that, and runs its tests through `harness`.

mod common;
mod harness;
mod stand_in;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use common::*;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{Entity, ScrollDelta, TestAppContext, point, px};
use ramflux_desktop_core::SourceStatus;
use ramflux_desktop_sdk::SdkConfig;
use ramflux_desktop_sdk::local::{LaunchError, LaunchStore, OwnedDaemon, OwnedDaemonFile};
use ramflux_desktop_test::fake_bus::{FakeBus, Reply};
use ramflux_desktop_ui::Shell;
use ramflux_desktop_ui::launch::{DaemonLauncher, LaunchFailure, LaunchOptions, LaunchState};
use ramflux_desktop_ui::route::{EntryStep, Page};
use ramflux_desktop_ui::settings::SettingsSection;
use ramflux_desktop_ui::shell::{ShellOptions, SourceChoice};
use stand_in::Behavior;

struct Fixture {
    dir: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rf-f5-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        Self { dir }
    }

    /// The stand-in `rf` for this fixture's socket: records its
    /// arguments, then behaves as `behavior`. The arguments are renamed
    /// into place once written, so `args` exists only when complete.
    fn program(&self, behavior: Behavior<'_>) -> PathBuf {
        stand_in::program(&self.dir, behavior)
    }

    fn socket(&self) -> PathBuf {
        self.dir.join("rfd.sock")
    }

    fn owned(&self) -> OwnedDaemonFile {
        OwnedDaemonFile::at(self.dir.join("owned-daemon.json"))
    }

    fn args(&self) -> Option<String> {
        std::fs::read_to_string(self.dir.join("args")).ok()
    }

    fn options(&self, bundled: Option<PathBuf>, settings: LaunchStore) -> ShellOptions {
        self.options_with_auto_start(bundled, settings, false)
    }

    fn options_with_auto_start(
        &self,
        bundled: Option<PathBuf>,
        settings: LaunchStore,
        auto_start: bool,
    ) -> ShellOptions {
        let config = SdkConfig {
            reconnect_backoff: Duration::from_millis(100),
            ..SdkConfig::new(self.socket())
        };
        ShellOptions {
            source: SourceChoice::Rfd(config),
            launch: LaunchOptions {
                store: settings,
                bundled,
                log_dir: Some(self.dir.join("logs")),
                owned: self.owned(),
                auto_start,
                ..LaunchOptions::in_memory()
            },
            ..ShellOptions::for_scenario("", true)
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn launcher(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<DaemonLauncher> {
    cx.update(|cx| shell.read(cx).launcher().clone())
}

fn state(cx: &mut TestAppContext, launcher: &Entity<DaemonLauncher>) -> LaunchState {
    cx.update(|cx| launcher.read(cx).state().clone())
}

/// Lets the child process run while the GPUI test clock ticks, until
/// `done` holds. The wall-clock limit only bounds a failure; a busy machine
/// just takes longer.
fn wait(cx: &mut TestAppContext, what: &str, mut done: impl FnMut(&mut TestAppContext) -> bool) {
    let limit = std::time::Instant::now() + common::WAIT_LIMIT;
    while !done(cx) {
        assert!(std::time::Instant::now() < limit, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(10));
        advance(cx, 100);
    }
}

fn no_daemon_offers_a_start_and_starts_nothing_by_itself(cx: &mut TestAppContext) {
    let fx = Fixture::new("offer");
    let program = fx.program(Behavior::Wait);
    let (handle, shell) =
        open_with(cx, fx.options(Some(program.clone()), LaunchStore::in_memory()));
    let launcher = launcher(cx, &shell);
    advance(cx, 3_000);
    assert_eq!(page(cx, &shell), Page::Entry(EntryStep::Daemon));
    for id in ["entry-daemon-start", "entry-daemon-settings", "entry-daemon-details-toggle"] {
        assert!(exists(cx, handle, id), "{id} is offered");
    }
    assert!(!exists(cx, handle, "entry-daemon-missing"));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(state(cx, &launcher), LaunchState::Idle, "nothing starts without the user");
    assert_eq!(fx.args(), None, "the program never ran");

    click(cx, handle, "entry-daemon-start");
    assert!(matches!(state(cx, &launcher), LaunchState::Starting { .. }));
    assert!(exists(cx, handle, "entry-daemon-starting"), "the start shows its progress");
    wait(cx, "the program ran", |_| fx.args().is_some());
    let args = fx.args().unwrap_or_default();
    assert!(
        args.starts_with(&format!("--socket {} daemon start --data-root", fx.socket().display())),
        "started on the watched socket: {args}"
    );
    let first = state(cx, &launcher);
    cx.update(|cx| launcher.update(cx, |launcher, cx| launcher.start(cx)));
    assert_eq!(state(cx, &launcher), first, "a second start request starts nothing");
    let LaunchState::Starting { pid } = first else { panic!("starting: {first:?}") };
    assert_eq!(
        fx.owned().load(),
        Some(OwnedDaemon { pid, socket: fx.socket() }),
        "the started daemon is recorded"
    );

    // The stand-in cannot be asked over the bus, so the stop falls back to
    // the terminate signal.
    cx.update(|cx| launcher.update(cx, |launcher, cx| launcher.stop(cx)));
    wait(cx, "stopped", |cx| state(cx, &launcher) == LaunchState::Idle);
    assert!(!cx.update(|cx| launcher.read(cx).owns_daemon()));
    assert_eq!(fx.owned().load(), None, "the record goes with the daemon");
    assert!(exists(cx, handle, "entry-daemon-start"), "the offer comes back");
}

fn a_missing_program_disables_the_start_and_points_to_settings(cx: &mut TestAppContext) {
    let fx = Fixture::new("missing");
    let (handle, shell) = open_with(cx, fx.options(None, LaunchStore::in_memory()));
    let launcher = launcher(cx, &shell);
    advance(cx, 500);
    assert!(exists(cx, handle, "entry-daemon-missing"), "the missing program is explained");
    assert!(!exists(cx, handle, "entry-daemon-binary"));
    click(cx, handle, "entry-daemon-start");
    assert_eq!(state(cx, &launcher), LaunchState::Idle, "a disabled start does nothing");
    click(cx, handle, "entry-daemon-settings");
    assert!(cx.update(|cx| shell.read(cx).is_settings_open()));
    let section = cx.update(|cx| shell.read(cx).settings().read(cx).section());
    assert_eq!(section, SettingsSection::Diagnostics);
    assert!(exists(cx, handle, "diagnostics-preview"), "diagnostics is shown");
    // A start requested anyway (command palette, key binding) fails clearly.
    cx.update(|cx| launcher.update(cx, |launcher, cx| launcher.start(cx)));
    assert_eq!(
        state(cx, &launcher),
        LaunchState::Failed(LaunchFailure::Launch(LaunchError::BinaryMissing))
    );
}

fn a_daemon_that_exits_at_once_is_reported_and_can_be_retried(cx: &mut TestAppContext) {
    let fx = Fixture::new("exit");
    let program = fx.program(Behavior::Exit { code: 3, message: "" });
    let (handle, shell) = open_with(cx, fx.options(Some(program), LaunchStore::in_memory()));
    let launcher = launcher(cx, &shell);
    advance(cx, 500);
    click(cx, handle, "entry-daemon-start");
    wait(cx, "exit seen", |cx| matches!(state(cx, &launcher), LaunchState::Failed(_)));
    assert_eq!(state(cx, &launcher), LaunchState::Failed(LaunchFailure::Exited(Some(3))));
    assert!(exists(cx, handle, "entry-daemon-failed"), "the failure is shown");
    assert!(exists(cx, handle, "entry-daemon-start"), "and can be retried");
}

fn a_configured_program_that_is_gone_is_named(cx: &mut TestAppContext) {
    let fx = Fixture::new("gone");
    let gone = fx.dir.join("no-such-rf");
    let (handle, shell) = open_with(cx, fx.options(Some(gone.clone()), LaunchStore::in_memory()));
    let launcher = launcher(cx, &shell);
    advance(cx, 500);
    click(cx, handle, "entry-daemon-start");
    assert_eq!(
        state(cx, &launcher),
        LaunchState::Failed(LaunchFailure::Launch(LaunchError::BinaryNotFound(gone)))
    );
    assert!(exists(cx, handle, "entry-daemon-failed"));
}

fn launch_settings_typed_in_diagnostics_persist(cx: &mut TestAppContext) {
    let fx = Fixture::new("save");
    let file = fx.dir.join("desktop-settings.json");
    let (handle, shell) = open_with(cx, fx.options(None, LaunchStore::at(file.clone())));
    let launcher = launcher(cx, &shell);
    click(cx, handle, "entry-daemon-settings");
    // The local setup follows the export.
    in_window(cx, handle, |window, cx| {
        let delta = ScrollDelta::Pixels(point(px(0.), px(-900.)));
        window.scroll("launch-socket", delta, cx);
    });
    type_into(cx, handle, "launch-binary", "/opt/ramflux/bin/rf");
    type_into(cx, handle, "launch-data-dir", "/tmp/rf-demo-data");
    click(cx, handle, "launch-save");
    assert!(exists(cx, handle, "launch-saved"), "saving is confirmed");
    let saved = LaunchStore::at(file).load();
    assert_eq!(saved.daemon_binary.as_deref(), Some(Path::new("/opt/ramflux/bin/rf")));
    assert_eq!(saved.data_dir.as_deref(), Some(Path::new("/tmp/rf-demo-data")));
    assert_eq!(saved.socket_path, None, "an empty field keeps the default");
    let binary = cx.update(|cx| launcher.read(cx).binary());
    assert_eq!(binary.path(), Some(Path::new("/opt/ramflux/bin/rf")), "used by the next start");
}

fn scenarios_show_the_wait_without_an_offer(cx: &mut TestAppContext) {
    let (handle, shell) = open(cx, "s01_first_launch");
    advance(cx, 1);
    assert_eq!(page(cx, &shell), Page::Entry(EntryStep::Daemon));
    assert!(exists(cx, handle, "entry-daemon"));
    assert!(!exists(cx, handle, "entry-daemon-start"), "scenarios never start a daemon");
}

fn daemon_frames() -> std::collections::BTreeMap<String, serde_json::Value> {
    let text = include_str!("../../ramflux-desktop-sdk/tests/fixtures/rfd_frames.json");
    serde_json::from_str(text).expect("fixture json")
}

fn visible(
    cx: &mut TestAppContext,
    handle: gpui_kit::WindowHandle<gpui_kit::base::Root>,
    id: &'static str,
) -> bool {
    in_window(cx, handle, |window, _| window.try_find(id).is_some_and(|e| e.visible()))
}

/// Waits until the daemon is attached and the shell has settled on the
/// page its listings route to. Settings is an overlay that closes on any
/// route change away from the workspace, and the account and node listings
/// land after `Connected`: opening Settings before they did lets a late
/// listing close it under the test (see
/// `a_daemon_left_behind_by_a_slow_daemon_is_offered_and_stopped_gracefully`).
/// The sync group of Diagnostics is shown once the account's sync status is
/// known, so waiting for it too keeps the page's group list fixed.
fn wait_settled(cx: &mut TestAppContext, shell: &Entity<Shell>) {
    wait(cx, "attached and listed", |cx| {
        let settled = with_store(cx, shell, |s| {
            s.source_status() == SourceStatus::Connected
                && s.accounts().next().is_some()
                && s.nodes().next().is_some()
                && s.sync_status().is_some()
        });
        settled && page(cx, shell) == Page::Workspace
    });
}

/// Opens Settings › Diagnostics and scrolls to the local daemon group.
fn open_diagnostics(
    cx: &mut TestAppContext,
    handle: gpui_kit::WindowHandle<gpui_kit::base::Root>,
    shell: &Entity<Shell>,
) {
    cx.update(|cx| {
        shell.update(cx, |shell, cx| shell.open_settings_at(SettingsSection::Diagnostics, cx));
    });
    advance(cx, 50);
    for _ in 0..12 {
        assert!(cx.update(|cx| shell.read(cx).is_settings_open()), "settings stays open");
        if visible(cx, handle, "launch-daemon-status") {
            return;
        }
        // The wheel lands on the anchor's center. An anchor scrolled mostly
        // under the page header still counts as visible while its center is
        // outside the list, so the lowest anchor shown is the one scrolled at.
        // The anchor is chosen and scrolled in one frame: no task runs in
        // between, so it cannot leave the tree before the wheel lands.
        let anchors = ["diagnostics-preview", "launch-socket", "launch-save"];
        let scrolled = in_window(cx, handle, |window, cx| {
            let bottom = window.viewport_size().height;
            let anchor = anchors.into_iter().rev().find(|id| {
                window.try_find(*id).is_some_and(|e| e.visible() && e.bounds().center().y < bottom)
            });
            if let Some(anchor) = anchor {
                let delta = ScrollDelta::Pixels(point(px(0.), px(-300.)));
                window.scroll(anchor, delta, cx);
            }
            anchor.is_some()
        });
        if !scrolled {
            return;
        }
        advance(cx, 50);
    }
}

fn answering_daemon(socket: &Path) -> FakeBus {
    answering_daemon_gated(socket, Arc::new(AtomicBool::new(true)))
}

/// A daemon that answers `node.list` and `account.list` only once `open`
/// is set: a daemon that is attached (`Connected`) but slow to list, as on
/// a loaded machine, deterministically.
fn answering_daemon_gated(socket: &Path, open: Arc<AtomicBool>) -> FakeBus {
    let frames = daemon_frames();
    FakeBus::start(socket, move |method, _, _| {
        if matches!(method, "node.list" | "account.list") {
            let limit = std::time::Instant::now() + common::WAIT_LIMIT;
            while !open.load(Ordering::SeqCst) && std::time::Instant::now() < limit {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        match method {
            "daemon.stop" => Reply::Ok(serde_json::json!({ "stopping": true })),
            _ => Reply::Ok(frames.get(method).cloned().unwrap_or_else(|| serde_json::json!({}))),
        }
    })
}

fn a_daemon_left_behind_by_a_crash_is_offered_and_stopped_gracefully(cx: &mut TestAppContext) {
    left_behind_daemon_is_offered_and_stopped_gracefully(cx, "left", false);
}

/// The same with listings that land well after the daemon is attached: the
/// interleaving behind the old intermittent "missing ElementId
/// launch-socket", where a late listing changed the route and closed
/// Settings between two frames of the scroll.
fn a_daemon_left_behind_by_a_slow_daemon_is_offered_and_stopped_gracefully(
    cx: &mut TestAppContext,
) {
    left_behind_daemon_is_offered_and_stopped_gracefully(cx, "left-slow", true);
}

fn left_behind_daemon_is_offered_and_stopped_gracefully(
    cx: &mut TestAppContext,
    name: &str,
    slow_listing: bool,
) {
    let fx = Fixture::new(name);
    fx.owned().record(&OwnedDaemon { pid: 4242, socket: fx.socket() });
    let listing = Arc::new(AtomicBool::new(!slow_listing));
    let fake = answering_daemon_gated(&fx.socket(), listing.clone());
    let (handle, shell) = open_with(cx, fx.options(None, LaunchStore::in_memory()));
    let launcher = launcher(cx, &shell);
    wait(cx, "attached", |cx| {
        with_store(cx, &shell, |s| s.source_status() == SourceStatus::Connected)
    });
    if slow_listing {
        assert_ne!(page(cx, &shell), Page::Workspace, "attached, not listed yet");
        listing.store(true, Ordering::SeqCst);
    }
    wait_settled(cx, &shell);
    assert_eq!(cx.update(|cx| launcher.read(cx).left_behind(cx)), Some(4242));
    assert!(cx.update(|cx| launcher.read(cx).can_stop(cx)), "Stop is offered");
    open_diagnostics(cx, handle, &shell);
    assert!(exists(cx, handle, "launch-daemon-stop"), "the Stop button shows");

    cx.update(|cx| launcher.update(cx, |launcher, cx| launcher.stop(cx)));
    assert_eq!(state(cx, &launcher), LaunchState::Stopping { pid: 4242 });
    wait(cx, "asked to stop", |_| fake.seen().iter().any(|s| s.method == "daemon.stop"));
    let stop = fake.seen().into_iter().find(|s| s.method == "daemon.stop").expect("stop");
    assert!(stop.deadline_ms.is_some(), "a bounded request");
    // The daemon drains and goes away.
    fake.shutdown();
    wait(cx, "stopped", |cx| state(cx, &launcher) == LaunchState::Idle);
    assert_eq!(fx.owned().load(), None, "the record is cleared");
    assert!(!cx.update(|cx| launcher.read(cx).can_stop(cx)));
}

fn a_daemon_the_user_started_is_never_offered_for_stopping(cx: &mut TestAppContext) {
    let fx = Fixture::new("theirs");
    let fake = answering_daemon(&fx.socket());
    let (handle, shell) = open_with(cx, fx.options(None, LaunchStore::in_memory()));
    let launcher = launcher(cx, &shell);
    wait_settled(cx, &shell);
    assert_eq!(cx.update(|cx| launcher.read(cx).left_behind(cx)), None);
    assert!(!cx.update(|cx| launcher.read(cx).can_stop(cx)));
    open_diagnostics(cx, handle, &shell);
    assert!(exists(cx, handle, "launch-daemon-status"), "the daemon group shows");
    assert!(!exists(cx, handle, "launch-daemon-stop"));
    cx.update(|cx| launcher.update(cx, |launcher, cx| launcher.stop(cx)));
    advance(cx, 500);
    assert!(fake.seen().iter().all(|s| s.method != "daemon.stop"), "never asked");
    fake.shutdown();
}

fn auto_start_triggers_once_when_offline_in_rfd_mode(cx: &mut TestAppContext) {
    let fx = Fixture::new("auto-start");
    let program = fx.program(Behavior::Wait);
    let (handle, shell) =
        open_with(cx, fx.options_with_auto_start(Some(program), LaunchStore::in_memory(), true));
    let launcher = launcher(cx, &shell);
    assert!(cx.update(|cx| launcher.read(cx).is_auto_starting()), "probing before auto-start");
    assert!(
        exists(cx, handle, "entry-daemon-starting"),
        "shows smooth starting state instead of flashing offline offer"
    );
    assert!(
        !exists(cx, handle, "entry-daemon-start"),
        "no offline start button while auto-starting"
    );

    wait(cx, "auto-started", |cx| matches!(state(cx, &launcher), LaunchState::Starting { .. }));
    let first = state(cx, &launcher);
    let LaunchState::Starting { pid } = first else { panic!("starting: {first:?}") };
    wait(cx, "stand-in ran", |_| fx.args().is_some());
    let args = fx.args().unwrap_or_default();
    assert!(
        args.starts_with(&format!("--socket {} daemon start --data-root", fx.socket().display())),
        "auto-started on the watched socket: {args}"
    );
    assert_eq!(
        fx.owned().load(),
        Some(OwnedDaemon { pid, socket: fx.socket() }),
        "auto-started daemon is recorded"
    );

    // Waiting longer never spawns a duplicate.
    advance(cx, 1_500);
    assert_eq!(state(cx, &launcher), first, "auto-start fires only once");

    cx.update(|cx| launcher.update(cx, |launcher, cx| launcher.stop(cx)));
    wait(cx, "stopped", |cx| state(cx, &launcher) == LaunchState::Idle);
    assert_eq!(fx.owned().load(), None, "owned record cleared on stop");
}

fn auto_start_does_not_spawn_when_daemon_is_already_online(cx: &mut TestAppContext) {
    let fx = Fixture::new("auto-online");
    let program = fx.program(Behavior::Wait);
    let fake = answering_daemon(&fx.socket());
    let (_handle, shell) =
        open_with(cx, fx.options_with_auto_start(Some(program), LaunchStore::in_memory(), true));
    let launcher = launcher(cx, &shell);
    wait_settled(cx, &shell);
    advance(cx, 1_000);
    assert_eq!(state(cx, &launcher), LaunchState::Idle, "attaches without spawning");
    assert!(!cx.update(|cx| launcher.read(cx).owns_daemon()));
    assert_eq!(fx.args(), None, "bundled daemon binary never ran");
    fake.shutdown();
}

fn auto_start_does_not_retrigger_after_explicit_stop(cx: &mut TestAppContext) {
    let fx = Fixture::new("auto-stop");
    let program = fx.program(Behavior::Wait);
    let (handle, shell) =
        open_with(cx, fx.options_with_auto_start(Some(program), LaunchStore::in_memory(), true));
    let launcher = launcher(cx, &shell);
    wait(cx, "auto-started", |cx| matches!(state(cx, &launcher), LaunchState::Starting { .. }));
    wait(cx, "stand-in ran", |_| fx.args().is_some());

    cx.update(|cx| launcher.update(cx, |launcher, cx| launcher.stop(cx)));
    wait(cx, "stopped", |cx| state(cx, &launcher) == LaunchState::Idle);
    let _ = std::fs::remove_file(fx.dir.join("args"));

    advance(cx, 2_000);
    std::thread::sleep(Duration::from_millis(100));
    advance(cx, 500);
    assert_eq!(state(cx, &launcher), LaunchState::Idle, "stays idle after explicit stop");
    assert_eq!(fx.args(), None, "never re-spawns after explicit stop");
    assert!(exists(cx, handle, "entry-daemon-start"), "manual start button is available");
}

fn auto_start_does_not_trigger_in_demo_mode_or_when_disabled(cx: &mut TestAppContext) {
    let fx = Fixture::new("auto-demo");
    let program = fx.program(Behavior::Wait);
    let demo_options = ShellOptions {
        launch: LaunchOptions {
            bundled: Some(program.clone()),
            owned: fx.owned(),
            auto_start: true,
            ..LaunchOptions::in_memory()
        },
        ..ShellOptions::for_scenario("s01_first_launch", true)
    };
    let (_handle, shell) = open_with(cx, demo_options);
    let demo_launcher = launcher(cx, &shell);
    advance(cx, 1_500);
    assert!(!cx.update(|cx| demo_launcher.read(cx).is_auto_starting()));
    assert_eq!(state(cx, &demo_launcher), LaunchState::Idle, "demo mode never auto-starts");
    assert_eq!(fx.args(), None);

    let fx_off = Fixture::new("auto-off");
    let program_off = fx_off.program(Behavior::Wait);
    let (_handle_off, shell_off) = open_with(
        cx,
        fx_off.options_with_auto_start(Some(program_off), LaunchStore::in_memory(), false),
    );
    let launcher_off = launcher(cx, &shell_off);
    advance(cx, 1_500);
    assert!(!cx.update(|cx| launcher_off.read(cx).is_auto_starting()));
    assert_eq!(state(cx, &launcher_off), LaunchState::Idle, "disabled auto_start stays idle");
    assert_eq!(fx_off.args(), None);
}

fn auto_start_failure_transitions_to_failed_once_with_manual_retry(cx: &mut TestAppContext) {
    // Missing binary transitions cleanly to Failed(BinaryMissing).
    let fx_missing = Fixture::new("auto-missing");
    let (handle_missing, shell_missing) =
        open_with(cx, fx_missing.options_with_auto_start(None, LaunchStore::in_memory(), true));
    let launcher_missing = launcher(cx, &shell_missing);
    wait(cx, "missing failure", |cx| {
        matches!(state(cx, &launcher_missing), LaunchState::Failed(_))
    });
    assert_eq!(
        state(cx, &launcher_missing),
        LaunchState::Failed(LaunchFailure::Launch(LaunchError::BinaryMissing))
    );
    assert!(exists(cx, handle_missing, "entry-daemon-failed"));
    assert!(exists(cx, handle_missing, "entry-daemon-start"));

    // Immediate exit transitions cleanly to Failed(Exited(3)) and never loops.
    let fx_exit = Fixture::new("auto-exit");
    let program = fx_exit.program(Behavior::Exit { code: 3, message: "" });
    let (handle_exit, shell_exit) = open_with(
        cx,
        fx_exit.options_with_auto_start(Some(program), LaunchStore::in_memory(), true),
    );
    let launcher_exit = launcher(cx, &shell_exit);
    wait(cx, "exit failure", |cx| matches!(state(cx, &launcher_exit), LaunchState::Failed(_)));
    assert_eq!(state(cx, &launcher_exit), LaunchState::Failed(LaunchFailure::Exited(Some(3))));
    let _ = std::fs::remove_file(fx_exit.dir.join("args"));
    advance(cx, 2_000);
    assert_eq!(fx_exit.args(), None, "failed auto-start never retries in a loop");
    assert!(exists(cx, handle_exit, "entry-daemon-failed"));
    assert!(exists(cx, handle_exit, "entry-daemon-start"), "manual retry remains available");
}

const TESTS: &[harness::Test] = &[
    (
        "no_daemon_offers_a_start_and_starts_nothing_by_itself",
        no_daemon_offers_a_start_and_starts_nothing_by_itself,
    ),
    (
        "a_missing_program_disables_the_start_and_points_to_settings",
        a_missing_program_disables_the_start_and_points_to_settings,
    ),
    (
        "a_daemon_that_exits_at_once_is_reported_and_can_be_retried",
        a_daemon_that_exits_at_once_is_reported_and_can_be_retried,
    ),
    ("a_configured_program_that_is_gone_is_named", a_configured_program_that_is_gone_is_named),
    ("launch_settings_typed_in_diagnostics_persist", launch_settings_typed_in_diagnostics_persist),
    ("scenarios_show_the_wait_without_an_offer", scenarios_show_the_wait_without_an_offer),
    (
        "a_daemon_left_behind_by_a_crash_is_offered_and_stopped_gracefully",
        a_daemon_left_behind_by_a_crash_is_offered_and_stopped_gracefully,
    ),
    (
        "a_daemon_left_behind_by_a_slow_daemon_is_offered_and_stopped_gracefully",
        a_daemon_left_behind_by_a_slow_daemon_is_offered_and_stopped_gracefully,
    ),
    (
        "a_daemon_the_user_started_is_never_offered_for_stopping",
        a_daemon_the_user_started_is_never_offered_for_stopping,
    ),
    (
        "auto_start_triggers_once_when_offline_in_rfd_mode",
        auto_start_triggers_once_when_offline_in_rfd_mode,
    ),
    (
        "auto_start_does_not_spawn_when_daemon_is_already_online",
        auto_start_does_not_spawn_when_daemon_is_already_online,
    ),
    (
        "auto_start_does_not_retrigger_after_explicit_stop",
        auto_start_does_not_retrigger_after_explicit_stop,
    ),
    (
        "auto_start_does_not_trigger_in_demo_mode_or_when_disabled",
        auto_start_does_not_trigger_in_demo_mode_or_when_disabled,
    ),
    (
        "auto_start_failure_transitions_to_failed_once_with_manual_retry",
        auto_start_failure_transitions_to_failed_once_with_manual_retry,
    ),
];

fn main() {
    stand_in::run_if_started();
    // The stand-in is stopped with a terminate signal.
    if cfg!(unix) {
        harness::main(TESTS);
    }
    println!("first run: skipped; the stand-in daemon needs unix signals");
}
