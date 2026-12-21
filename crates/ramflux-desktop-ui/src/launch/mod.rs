// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The local daemon launcher and the launch settings: the application-layer
//! model behind automatic local-daemon startup, "Start local daemon" and
//! Settings › Diagnostics.
//!
//! When [`LaunchOptions::auto_start`] is enabled in live (`Rfd`) mode,
//! [`DaemonLauncher`] waits briefly for an already-running daemon to answer on
//! the watched socket; if none answers, it automatically calls
//! [`DaemonLauncher::start`] once to run `rf daemon start`. When a daemon is
//! already running and answering on the socket, the live source attaches to it
//! without spawning a duplicate. A daemon the launcher started is owned by it:
//! it is stopped on the user's "Stop" command (which prevents automatic
//! re-launch) and when the application quits, gracefully over the local bus
//! (`daemon.stop`) with a bounded fallback to terminating the child process
//! (see [`stopping`]). A daemon left behind by a session that crashed is
//! recognised by its record and can be stopped gracefully too; a daemon the
//! user started without the desktop is never offered.
//!
//! Launching a process is a local application action, not a domain intent:
//! it involves no account, no daemon method and no policy, so it travels as
//! a window command handled by the shell, not through the intent root.
//!
//! - [`choice`]: the source chosen by flags, environment and settings.
//! - [`stopping`]: the bounded stop sequence of an owned daemon.
//! - [`version`]: version information shown in diagnostics.

pub mod choice;
pub mod stopping;
pub mod version;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui_kit::{App, Context, Entity, Subscription, Task};
use ramflux_desktop_core::SourceStatus;
use ramflux_desktop_sdk::DaemonStop;
use ramflux_desktop_sdk::local::{
    DaemonBinary, DaemonCommand, DaemonProcess, LaunchError, LaunchSettings, LaunchStore,
    OwnedDaemon, OwnedDaemonFile, SourceKind, app_log, daemon_process, paths,
};

use crate::app::{StoreEvent, StoreHandle};
use stopping::{GRACEFUL_POLLS, StopSequence, StopStep};

/// Interval at which a stopping sequence steps its shutdown timeouts.
pub const POLL: Duration = Duration::from_millis(250);

/// Set to `0` (or `false`) to disable automatic startup of the local daemon
/// on application launch.
pub const AUTO_START_ENV: &str = "RAMFLUX_DESKTOP_AUTO_START";

/// Grace period on application launch before automatically starting the local
/// daemon, giving the live SDK bridge a chance to attach to an already-running
/// daemon without spawning a duplicate process.
pub const AUTO_START_DELAY: Duration = Duration::from_millis(250);

/// Maximum time the daemon step shows "Connecting…" when `auto_start` is
/// disabled and an external daemon socket already exists on disk before
/// falling back to the offline offer if the bridge still has not attached.
pub const EXTERNAL_CONNECT_GRACE: Duration = Duration::from_secs(2);

/// Maximum automatic restarts of a previously running desktop-owned daemon
/// within [`AUTO_RESTART_WINDOW`] before transitioning to `LaunchState::Failed`.
pub const AUTO_RESTART_MAX: usize = 3;

/// Rolling window for [`AUTO_RESTART_MAX`].
pub const AUTO_RESTART_WINDOW: Duration = Duration::from_secs(60);

/// Backoff delays before each bounded auto-restart attempt (1s, 2s, 4s).
pub const AUTO_RESTART_BACKOFFS: [Duration; AUTO_RESTART_MAX] =
    [Duration::from_secs(1), Duration::from_secs(2), Duration::from_secs(4)];

/// Maximum time `on_app_quit` waits asynchronously for the background daemon
/// shutdown thread before yielding back to GPUI shutdown. Covers the worst-case
/// stop sequence (graceful answer wait + exit wait + SIGTERM grace + margin) so
/// `owned-daemon.json` is cleared only once the daemon has actually stopped.
const QUIT_ASYNC_BOUND: Duration = Duration::from_secs(12);

/// How long `on_app_quit` waits on its background thread for the daemon's
/// graceful stop answer before falling back to `SIGTERM` + `SIGKILL`.
const QUIT_ON_QUIT_ANSWER_WAIT: Duration = Duration::from_secs(5);

/// How long `on_app_quit` waits on its background thread for exit after a
/// graceful stop answer before signalling.
const QUIT_ON_QUIT_EXIT_WAIT: Duration = Duration::from_secs(3);

/// Grace period after `SIGTERM` during `on_app_quit` before `SIGKILL`.
const QUIT_ON_QUIT_STOP_GRACE: Duration = Duration::from_secs(2);

/// How long quitting waits for the daemon's answer to a graceful stop: the
/// daemon answers after its shutdown ran (bounded by its own 4.5 s watchdog).
const QUIT_ANSWER_WAIT: Duration = Duration::from_secs(5);

/// How long quitting waits for the process to exit after that answer (the
/// daemon exits about a second after it); only then is it signalled.
const QUIT_EXIT_WAIT: Duration = Duration::from_secs(5);

fn supervision_level(scenario_process: bool) -> &'static str {
    if scenario_process { "INFO" } else { "WARN" }
}

/// What the launcher has done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchState {
    /// Nothing started by the desktop.
    Idle,
    /// Started; the daemon does not answer yet.
    Starting {
        /// Process id.
        pid: u32,
    },
    /// Started and answering.
    Running {
        /// Process id.
        pid: u32,
    },
    /// Asked to stop (an owned daemon, or one left behind); not gone yet.
    Stopping {
        /// Process id.
        pid: u32,
    },
    /// Not started, or exited on its own.
    Failed(LaunchFailure),
}

/// Why a daemon the user asked for is not running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchFailure {
    /// It could not be started.
    Launch(LaunchError),
    /// It exited by itself, with this exit code (none when ended by a
    /// signal).
    Exited(Option<i32>),
    /// A daemon left behind by an earlier session refused to stop, or did
    /// not stop in time (the reason).
    Stop(String),
}

/// The graceful stop of a daemon left behind by an earlier session (no
/// process handle: it can only be asked).
#[derive(Debug)]
struct LeftBehindStop {
    request: Option<DaemonStop>,
    accepted: bool,
    polls: u32,
}

/// Starts, watches and stops a local daemon; keeps the launch settings.
pub struct DaemonLauncher {
    store: Entity<StoreHandle>,
    settings_store: LaunchStore,
    settings: LaunchSettings,
    scenario_process: bool,
    bundled: Option<PathBuf>,
    log_dir: Option<PathBuf>,
    process: Option<DaemonProcess>,
    state: LaunchState,
    saved: Option<Result<(), String>>,
    owned_file: OwnedDaemonFile,
    left_behind: Option<OwnedDaemon>,
    stopping: Option<StopSequence>,
    stopping_left_behind: Option<LeftBehindStop>,
    last_stop_graceful: Option<bool>,
    /// Short step timer active ONLY while stopping an owned or left-behind daemon.
    poll: Option<Task<()>>,
    /// Event-driven waiter that wakes GPUI only when the owned child actually exits.
    exit_watcher: Option<Task<()>>,
    /// Scheduled delayed restart after an unexpected crash of a running daemon.
    auto_restart: Option<Task<()>>,
    /// Recent unexpected crash timestamps within [`AUTO_RESTART_WINDOW`].
    crash_times: VecDeque<Instant>,
    /// Store subscription for immediate `Starting -> Running` transition without polling.
    _store_sub: Subscription,
    /// Whether automatic daemon startup on launch is enabled.
    auto_start: bool,
    /// Set once the initial auto-start check has completed (or an existing
    /// daemon attached), so initial auto-start never fires more than once.
    auto_started: bool,
    /// Set when the user explicitly stops the daemon, preventing automatic
    /// startup or crash restart from overriding the user's choice.
    user_stopped: bool,
    /// Pending one-shot initial probe/auto-start task.
    auto_start_task: Option<Task<()>>,
    /// True during initial attach when `auto_start` is disabled and an
    /// external daemon socket already exists on disk.
    connecting_external: bool,
    /// Bounded probe/grace task for `connecting_external`.
    external_probe_task: Option<Task<()>>,
    /// The PRX state directory the daemon adopts (set after an install or
    /// a restart of the runtime).
    runtime_state_dir: Option<PathBuf>,
    /// Start again once the owned daemon has stopped (a runtime restart).
    restart_pending: bool,
    /// How many times the owned daemon was restarted to adopt the runtime.
    runtime_adoptions: u32,
}

/// Where a launcher keeps its settings, finds a bundled daemon and writes
/// daemon output.
#[derive(Debug, Clone, Default)]
pub struct LaunchOptions {
    /// The settings file part.
    pub store: LaunchStore,
    /// A daemon binary shipped with the application.
    pub bundled: Option<PathBuf>,
    /// Directory of the daemon log.
    pub log_dir: Option<PathBuf>,
    /// The record of a started daemon (to find one left behind by a crash).
    pub owned: OwnedDaemonFile,
    /// Supervision uses informational diagnostics for a scenario's stand-in process.
    pub scenario_process: bool,
    /// Automatically start the local daemon on app launch in live (`Rfd`) mode
    /// when no daemon is already answering on the watched socket.
    pub auto_start: bool,
}

fn parse_auto_start_env(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off")
    })
}

/// Returns whether a local daemon appears to be accepting connections on
/// `socket` right now, preventing duplicate spawns if the SDK bridge has not
/// finished its initial handshake yet.
fn socket_is_listening(socket: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::net::UnixStream::connect(socket).is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = socket;
        false
    }
}

impl LaunchOptions {
    /// Nothing persisted, nothing bundled, no log (tests, screenshots).
    pub fn in_memory() -> Self {
        Self { scenario_process: true, ..Self::default() }
    }

    /// The application's: the platform settings file, a daemon bundled next
    /// to the executable, the platform log directory.
    pub fn application() -> Self {
        let env = std::env::var(AUTO_START_ENV).ok();
        Self {
            store: LaunchStore::default_location(),
            bundled: paths::bundled_daemon(),
            log_dir: paths::log_dir(),
            owned: OwnedDaemonFile::default_location(),
            scenario_process: false,
            auto_start: parse_auto_start_env(env.as_deref()),
        }
    }
}

/// Before a start on the platform's default socket, makes the folder the
/// desktop is responsible for (under `$XDG_RUNTIME_DIR`, or its private
/// fallback) private to the user; the daemon would otherwise create it with
/// the process umask. Another socket's folder is the daemon's business. A
/// failure is logged and the start goes on: the daemon reports its own error
/// if it cannot bind.
fn prepare_socket_dir(socket: &std::path::Path, default: &paths::SocketChoice) {
    let Some(dir) = default.private_dir.as_deref() else { return };
    if socket != default.path || socket.parent() != Some(dir) {
        return;
    }
    if let Err(error) = ramflux_desktop_sdk::local::platform_dirs::ensure_private_dir(dir) {
        app_log::warn(&format!("cannot prepare the socket folder: {error}"));
    }
}

impl DaemonLauncher {
    /// A launcher for the daemon `store` watches, set up by `options`.
    pub fn new(store: Entity<StoreHandle>, options: LaunchOptions, cx: &mut Context<Self>) -> Self {
        // A daemon the desktop owns stops with the application off the GPUI
        // main thread so quitting never freezes rendering for up to 13 s.
        cx.on_app_quit(|this: &mut Self, cx| this.stop_on_quit(cx)).detach();
        let store_sub = cx.subscribe(&store, |this, store, event: &StoreEvent, cx| {
            if let StoreEvent::Changed(changes) = event {
                let handle = store.read(cx);
                let attached = handle.store().source_status() != SourceStatus::Disconnected;
                if handle.entry_store().last_session_ended().is_some()
                    && (changes.is_reset() || !changes.domain().accounts.is_empty())
                    && this.runtime_state_dir.take().is_some()
                {
                    cx.notify();
                }
                if attached {
                    let was_auto_starting = this.auto_start_task.take().is_some();
                    let was_connecting_external = this.connecting_external;
                    this.connecting_external = false;
                    this.external_probe_task = None;
                    this.auto_started = true;
                    if let LaunchState::Starting { pid } = this.state {
                        app_log::info(&format!("local daemon answering pid={pid}"));
                        this.state = LaunchState::Running { pid };
                        cx.notify();
                    } else if was_auto_starting || was_connecting_external {
                        cx.notify();
                    }
                }
            }
        });
        let mut launcher = Self {
            store,
            settings: options.store.load(),
            scenario_process: options.scenario_process,
            settings_store: options.store,
            bundled: options.bundled,
            log_dir: options.log_dir,
            process: None,
            state: LaunchState::Idle,
            saved: None,
            left_behind: options.owned.load(),
            owned_file: options.owned,
            stopping: None,
            stopping_left_behind: None,
            last_stop_graceful: None,
            poll: None,
            exit_watcher: None,
            auto_restart: None,
            crash_times: VecDeque::new(),
            _store_sub: store_sub,
            auto_start: options.auto_start,
            auto_started: false,
            user_stopped: false,
            auto_start_task: None,
            connecting_external: false,
            external_probe_task: None,
            runtime_state_dir: None,
            restart_pending: false,
            runtime_adoptions: 0,
        };
        launcher.schedule_auto_start(cx);
        launcher.schedule_external_connect_probe(cx);
        launcher
    }

    /// Whether automatic daemon startup on launch is enabled for this launcher.
    pub fn auto_start(&self) -> bool {
        self.auto_start
    }

    /// Whether the launcher is currently waiting out its initial launch check
    /// before automatically starting the local daemon.
    pub fn is_auto_starting(&self) -> bool {
        self.auto_start_task.is_some()
    }

    /// Whether the launcher is waiting for the live SDK bridge to attach to
    /// an external daemon whose socket already exists when `auto_start` is off.
    pub fn is_connecting_external(&self) -> bool {
        self.connecting_external
    }

    fn schedule_external_connect_probe(&mut self, cx: &mut Context<Self>) {
        if self.auto_start || self.user_stopped {
            return;
        }
        let handle = self.store.read(cx);
        if !handle.is_live() || handle.store().source_status() != SourceStatus::Disconnected {
            return;
        }
        let Some(socket) = handle.live_socket().map(PathBuf::from) else {
            return;
        };
        if !socket.exists() {
            return;
        }
        self.connecting_external = true;
        self.external_probe_task = Some(cx.spawn(async move |this, cx| {
            let probe_socket = socket.clone();
            let listening = cx
                .background_executor()
                .spawn(async move { socket_is_listening(&probe_socket) })
                .await;
            if !listening {
                let _ = this.update(cx, |this, cx| {
                    if this.connecting_external {
                        this.connecting_external = false;
                        this.external_probe_task = None;
                        cx.notify();
                    }
                });
                return;
            }
            cx.background_executor().timer(EXTERNAL_CONNECT_GRACE).await;
            let _ = this.update(cx, |this, cx| {
                if this.connecting_external {
                    this.connecting_external = false;
                    this.external_probe_task = None;
                    cx.notify();
                }
            });
        }));
    }

    fn schedule_auto_start(&mut self, cx: &mut Context<Self>) {
        if !self.auto_start || self.auto_started || self.user_stopped {
            return;
        }
        let handle = self.store.read(cx);
        if !handle.is_live() {
            return;
        }
        if handle.store().source_status() != SourceStatus::Disconnected {
            self.auto_started = true;
            return;
        }
        let Some(socket) = handle.live_socket().map(PathBuf::from) else {
            return;
        };
        let scenario_process = self.scenario_process;
        self.auto_start_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(AUTO_START_DELAY).await;
            let probe_socket = socket.clone();
            let (listening, detected_prx) = cx
                .background_executor()
                .spawn(async move {
                    let listening = socket_is_listening(&probe_socket);
                    let prx = if listening || scenario_process {
                        None
                    } else {
                        ramflux_desktop_sdk::prx_host::detect_fresh_state_dir_blocking()
                    };
                    (listening, prx)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.auto_start_task = None;
                if !this.auto_start || this.auto_started || this.user_stopped {
                    cx.notify();
                    return;
                }
                this.auto_started = true;
                if !this.can_start(cx) {
                    cx.notify();
                    return;
                }
                if listening {
                    app_log::info("local daemon already listening; skipping auto-start");
                    cx.notify();
                    return;
                }
                if this.runtime_state_dir.is_none()
                    && let Some(dir) = detected_prx
                {
                    app_log::info(&format!(
                        "detected running PRX runtime; launching daemon with {}",
                        dir.display()
                    ));
                    this.runtime_state_dir = Some(dir);
                }
                app_log::info("no local daemon answering on launch; starting automatically");
                this.start(cx);
            });
        }));
    }

    /// The saved launch settings.
    pub fn settings(&self) -> &LaunchSettings {
        &self.settings
    }

    /// What the launcher has done.
    pub fn state(&self) -> &LaunchState {
        &self.state
    }

    /// The PRX state directory the next start of the owned daemon adopts,
    /// once an install or a restart of the runtime has named one.
    pub fn runtime_state_dir(&self) -> Option<&std::path::Path> {
        self.runtime_state_dir.as_deref()
    }

    /// How many times the owned daemon was restarted to adopt the runtime
    /// since this launcher was made.
    pub fn runtime_adoptions(&self) -> u32 {
        self.runtime_adoptions
    }

    /// Whether a daemon started by the desktop is running (or stopping).
    pub fn owns_daemon(&self) -> bool {
        self.process.is_some()
    }

    /// The process id of a daemon an earlier session of the desktop started
    /// and did not stop (it crashed), when that daemon is the one attached
    /// now; `None` otherwise.
    pub fn left_behind(&self, cx: &App) -> Option<u32> {
        let record = self.left_behind.as_ref()?;
        let handle = self.store.read(cx);
        let attached = handle.store().source_status() != SourceStatus::Disconnected;
        let same_socket = handle.live_socket().map(PathBuf::from).as_ref() == Some(&record.socket);
        (self.process.is_none() && attached && same_socket && self.state == LaunchState::Idle)
            .then_some(record.pid)
    }

    /// Whether the last stop of a daemon the desktop started ended it
    /// gracefully (`daemon.stop`) rather than by signal; `None` before any.
    pub fn last_stop_graceful(&self) -> Option<bool> {
        self.last_stop_graceful
    }

    /// Whether "Stop daemon" can be offered now: a daemon the desktop
    /// started, or one an earlier session left behind.
    pub fn can_stop(&self, cx: &App) -> bool {
        (self.process.is_some() && !matches!(self.state, LaunchState::Stopping { .. }))
            || self.left_behind(cx).is_some()
    }

    /// The result of the last save, if any.
    pub fn last_save(&self) -> Option<&Result<(), String>> {
        self.saved.as_ref()
    }

    /// A daemon binary shipped with the application, if any.
    pub fn bundled(&self) -> Option<&std::path::Path> {
        self.bundled.as_deref()
    }

    /// The binary a start would run.
    pub fn binary(&self) -> DaemonBinary {
        self.settings.daemon_binary_with(self.bundled.clone())
    }

    /// The data directory a start would use.
    pub fn data_dir(&self) -> Option<PathBuf> {
        self.settings.data_dir_or_default()
    }

    /// The file a started daemon writes its output to.
    pub fn daemon_log(&self) -> Option<PathBuf> {
        self.log_dir.as_ref().map(|dir| dir.join(app_log::DAEMON_LOG_FILE))
    }

    /// The settings file, if the settings persist.
    pub fn settings_file(&self) -> Option<PathBuf> {
        self.settings_store.path().map(PathBuf::from)
    }

    /// The socket the live source watches (and a start listens on); `None`
    /// when the window plays scenarios.
    pub fn socket(&self, cx: &App) -> Option<PathBuf> {
        self.store.read(cx).live_socket().map(PathBuf::from)
    }

    /// Whether "Start local daemon" can be offered now: live, not attached,
    /// and nothing started or starting.
    pub fn can_start(&self, cx: &App) -> bool {
        let handle = self.store.read(cx);
        handle.is_live()
            && handle.store().source_status() == SourceStatus::Disconnected
            && self.process.is_none()
    }

    /// Starts the daemon on the watched socket. Does nothing when a start is
    /// not possible now.
    pub fn start(&mut self, cx: &mut Context<Self>) {
        if !self.can_start(cx) {
            return;
        }
        self.user_stopped = false;
        self.auto_started = true;
        self.auto_start_task = None;
        self.connecting_external = false;
        self.external_probe_task = None;
        self.auto_restart = None;
        self.spawn_owned(cx);
    }

    fn spawn_owned(&mut self, cx: &mut Context<Self>) {
        let Some(socket) = self.socket(cx) else { return };
        let result =
            self.command(socket.clone()).and_then(|command| DaemonProcess::spawn(&command));
        match result {
            Ok(process) => {
                let pid = process.pid();
                let exit_wake = process.exit_wake();
                app_log::info(&format!("local daemon started on request pid={pid}"));
                self.owned_file.record(&OwnedDaemon { pid, socket: socket.clone() });
                self.left_behind = None;
                self.process = Some(process);
                let attached =
                    self.store.read(cx).store().source_status() != SourceStatus::Disconnected;
                self.state = if attached {
                    LaunchState::Running { pid }
                } else {
                    LaunchState::Starting { pid }
                };
                self.watch_exit(exit_wake, cx);
            }
            Err(error) => {
                app_log::warn(&format!("local daemon not started: {error}"));
                self.state = LaunchState::Failed(LaunchFailure::Launch(error));
            }
        }
        cx.notify();
    }

    fn command(&self, socket: PathBuf) -> Result<DaemonCommand, LaunchError> {
        let binary = self.binary().path().map(PathBuf::from).ok_or(LaunchError::BinaryMissing)?;
        daemon_process::check_binary(&binary)?;
        let data_dir = self.data_dir().ok_or(LaunchError::NoDataDir)?;
        prepare_socket_dir(&socket, &paths::default_socket_choice());
        Ok(DaemonCommand {
            binary,
            socket,
            data_dir,
            log_file: self.daemon_log(),
            prx_state_dir: self.runtime_state_dir.clone(),
        })
    }

    /// Clears any adopted PRX runtime state directory (e.g. when the custodian
    /// account is removed, unlinked, or deleted).
    pub fn clear_runtime_state_dir(&mut self, cx: &mut Context<Self>) {
        if self.runtime_state_dir.take().is_some() {
            cx.notify();
        }
    }

    /// Restarts the owned daemon so it adopts the PRX runtime in
    /// `state_dir` (after an install or a restart of the runtime). A daemon
    /// that is running is stopped first and started again once it has
    /// stopped; otherwise it is started now.
    pub fn restart_for_runtime(&mut self, state_dir: Option<PathBuf>, cx: &mut Context<Self>) {
        self.runtime_adoptions = self.runtime_adoptions.saturating_add(1);
        self.runtime_state_dir = state_dir;
        if self.process.is_some() {
            self.restart_pending = true;
            self.stop(cx);
        } else {
            self.start(cx);
        }
    }

    /// Stops a daemon the desktop started (gracefully, then by signal, then
    /// by force, each step bounded), or asks one an earlier session left
    /// behind to stop. Never touches a daemon the user started without the
    /// desktop.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.user_stopped = true;
        self.auto_started = true;
        let cancelled_auto_start = self.auto_start_task.take().is_some();
        let cancelled_external = std::mem::take(&mut self.connecting_external);
        self.external_probe_task = None;
        self.auto_restart = None;
        if !self.can_stop(cx) {
            if cancelled_auto_start || cancelled_external {
                cx.notify();
            }
            return;
        }
        let request = self.store.read(cx).request_daemon_stop();
        if let Some(process) = self.process.as_ref() {
            let pid = process.pid();
            app_log::info(&format!("local daemon graceful stop requested pid={pid}"));
            self.stopping = Some(StopSequence::new(request));
            self.state = LaunchState::Stopping { pid };
        } else if let Some(pid) = self.left_behind(cx) {
            app_log::info(&format!("left-behind daemon graceful stop requested pid={pid}"));
            self.stopping_left_behind = Some(LeftBehindStop { request, accepted: false, polls: 0 });
            self.state = LaunchState::Stopping { pid };
        }
        self.watch_stop(cx);
        cx.notify();
    }

    /// Non-blocking quit handler: detaches the blocking graceful stop onto a
    /// background thread and awaits it asynchronously up to [`QUIT_ASYNC_BOUND`]
    /// so GPUI's main thread never stalls during application quit while still
    /// guaranteeing the owned daemon is terminated cleanly.
    fn stop_on_quit(&mut self, cx: &App) -> Task<()> {
        self.user_stopped = true;
        self.auto_started = true;
        self.auto_start_task = None;
        self.connecting_external = false;
        self.external_probe_task = None;
        self.auto_restart = None;
        self.exit_watcher = None;
        self.poll = None;
        let Some(mut process) = self.process.take() else {
            return cx.background_executor().spawn(async {});
        };
        let pid = process.pid();
        let request = self.store.read(cx).request_daemon_stop();
        let owned_file = self.owned_file.clone();
        self.stopping = None;
        self.state = LaunchState::Idle;
        let done = ramflux_desktop_core::source::SourceWake::default();
        let done_bg = done.clone();
        let _ = std::thread::Builder::new().name("rf-daemon-quit".to_owned()).spawn(move || {
            let accepted = request
                .and_then(|mut req| req.wait(QUIT_ON_QUIT_ANSWER_WAIT))
                .is_some_and(|answer| answer.is_ok());
            let graceful = accepted && process.wait_exit(QUIT_ON_QUIT_EXIT_WAIT);
            if graceful {
                app_log::info(&format!("local daemon stopped gracefully on quit pid={pid}"));
            } else {
                app_log::info(&format!("local daemon terminated on quit pid={pid}"));
                process.stop(QUIT_ON_QUIT_STOP_GRACE);
            }
            owned_file.clear();
            done_bg.notify();
        });
        let executor = cx.background_executor().clone();
        cx.background_executor().spawn(async move {
            let timer = executor.timer(QUIT_ASYNC_BOUND);
            let notified = done.notified();
            futures_race(notified, timer).await;
        })
    }

    /// Stops a daemon the desktop started and waits for it (synchronous
    /// fallback for tests): a graceful request first, then the bounded fallback.
    pub fn stop_now(&mut self, cx: &App) {
        self.user_stopped = true;
        self.auto_started = true;
        self.auto_start_task = None;
        self.connecting_external = false;
        self.external_probe_task = None;
        self.auto_restart = None;
        self.exit_watcher = None;
        self.poll = None;
        let Some(mut process) = self.process.take() else { return };
        let pid = process.pid();
        let accepted = self
            .store
            .read(cx)
            .request_daemon_stop()
            .and_then(|mut request| request.wait(QUIT_ANSWER_WAIT))
            .is_some_and(|answer| answer.is_ok());
        let graceful = accepted && process.wait_exit(QUIT_EXIT_WAIT);
        self.last_stop_graceful = Some(graceful);
        if graceful {
            app_log::info(&format!("local daemon stopped gracefully on quit pid={pid}"));
        } else {
            app_log::info(&format!("local daemon terminated on quit pid={pid}"));
            process.stop(daemon_process::STOP_GRACE);
        }
        self.owned_file.clear();
        self.stopping = None;
        self.state = LaunchState::Idle;
    }

    /// Event-driven exit watcher: wakes GPUI only when the owned daemon exits
    /// (zero periodic UI polling while the daemon is healthy).
    fn watch_exit(
        &mut self,
        exit_wake: ramflux_desktop_core::source::SourceWake,
        cx: &mut Context<Self>,
    ) {
        self.exit_watcher = Some(cx.spawn(async move |this, cx| {
            exit_wake.notified().await;
            let _ = this.update(cx, |this, cx| this.on_owned_exited(cx));
        }));
    }

    fn on_owned_exited(&mut self, cx: &mut Context<Self>) {
        self.exit_watcher = None;
        let Some(mut process) = self.process.take() else { return };
        let pid = process.pid();
        let code = process.exit_code().unwrap_or(None);
        self.owned_file.clear();
        self.poll = None;
        let was_running = matches!(self.state, LaunchState::Running { .. });
        let stopping = self.stopping.take();
        match stopping {
            Some(sequence) => {
                self.last_stop_graceful = Some(sequence.graceful());
                let how = if sequence.graceful() { "gracefully" } else { "after a signal" };
                app_log::info(&format!("local daemon stopped {how} pid={pid}"));
                self.state = LaunchState::Idle;
                cx.notify();
                if self.restart_pending {
                    self.restart_pending = false;
                    self.start(cx);
                }
            }
            None => {
                let status = code.map_or_else(|| "signal".to_owned(), |c| c.to_string());
                app_log::write(
                    supervision_level(self.scenario_process),
                    &format!("local daemon exited pid={pid} status {status}"),
                );
                if was_running
                    && !self.user_stopped
                    && let Some(delay) = self.next_auto_restart_delay(Instant::now())
                {
                    app_log::warn(&format!(
                        "local daemon crashed unexpectedly; scheduling restart in {}s",
                        delay.as_secs()
                    ));
                    self.state = LaunchState::Idle;
                    self.auto_restart = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(delay).await;
                        let _ = this.update(cx, |this, cx| {
                            this.auto_restart = None;
                            if this.process.is_none()
                                && this.stopping.is_none()
                                && !this.user_stopped
                            {
                                this.spawn_owned(cx);
                            }
                        });
                    }));
                } else {
                    self.state = LaunchState::Failed(LaunchFailure::Exited(code));
                }
                cx.notify();
            }
        }
    }

    /// Computes the next bounded auto-restart backoff delay (1s, 2s, 4s) for up
    /// to [`AUTO_RESTART_MAX`] crashes within [`AUTO_RESTART_WINDOW`]; returns
    /// `None` once the budget is exhausted.
    pub(crate) fn next_auto_restart_delay(&mut self, now: Instant) -> Option<Duration> {
        next_auto_restart_delay_in(&mut self.crash_times, now)
    }

    /// Short step timer active ONLY while stopping an owned or left-behind daemon.
    fn watch_stop(&mut self, cx: &mut Context<Self>) {
        if self.poll.is_some() {
            return;
        }
        self.poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL).await;
                let watching = this.update(cx, |this, cx| this.check_stop(cx)).unwrap_or(false);
                if !watching {
                    break;
                }
            }
        }));
    }

    /// One step of an active stop sequence; returns whether to keep stepping.
    fn check_stop(&mut self, cx: &mut Context<Self>) -> bool {
        let watching = if self.process.is_some() {
            self.check_owned_stop(cx)
        } else {
            self.check_left_behind(cx)
        };
        if !watching {
            self.poll = None;
            cx.notify();
            if self.restart_pending && self.process.is_none() {
                self.restart_pending = false;
                self.start(cx);
            }
        }
        watching
    }

    fn check_owned_stop(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(process) = self.process.as_mut() else { return false };
        let pid = process.pid();
        if process.exit_code().is_some() {
            self.on_owned_exited(cx);
            return false;
        }
        if let Some(sequence) = self.stopping.as_mut() {
            match sequence.step() {
                StopStep::Wait => {}
                StopStep::Terminate => {
                    let why = sequence.refused().unwrap_or("no exit in time").to_owned();
                    let level = supervision_level(self.scenario_process);
                    app_log::write(level, &format!("local daemon terminated pid={pid}: {why}"));
                    process.terminate();
                }
                StopStep::Kill => {
                    let level = supervision_level(self.scenario_process);
                    app_log::write(level, &format!("local daemon killed after no exit pid={pid}"));
                    process.kill();
                    self.process = None;
                    self.exit_watcher = None;
                    self.stopping = None;
                    self.last_stop_graceful = Some(false);
                    self.owned_file.clear();
                    self.state = LaunchState::Idle;
                    return false;
                }
            }
            return true;
        }
        false
    }

    fn check_left_behind(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(stop) = self.stopping_left_behind.as_mut() else { return false };
        stop.polls += 1;
        let answer = stop
            .request
            .as_mut()
            .map_or_else(|| Some(Err("no daemon link".to_owned())), DaemonStop::poll);
        let failed = match answer {
            Some(Ok(())) => {
                stop.accepted = true;
                None
            }
            Some(Err(reason)) if !stop.accepted => Some(reason),
            _ if stop.polls > GRACEFUL_POLLS => Some("the daemon kept answering".to_owned()),
            _ => None,
        };
        let gone = self.store.read(cx).store().source_status() == SourceStatus::Disconnected;
        if let Some(reason) = failed {
            app_log::warn(&format!("left-behind daemon did not stop: {reason}"));
            self.stopping_left_behind = None;
            self.state = LaunchState::Failed(LaunchFailure::Stop(reason));
            return false;
        }
        if stop.accepted && gone {
            app_log::info("left-behind daemon stopped gracefully");
            self.stopping_left_behind = None;
            self.left_behind = None;
            self.owned_file.clear();
            self.state = LaunchState::Idle;
            return false;
        }
        true
    }

    /// Saves `settings`. Daemon binary and data directory apply to the next
    /// start; source and socket to the next application start.
    pub fn save(&mut self, settings: LaunchSettings, cx: &mut Context<Self>) {
        let result = self.settings_store.save(&settings).map_err(|e| e.to_string());
        match &result {
            Ok(()) => {
                app_log::info("launch settings saved");
                self.settings = settings;
            }
            Err(error) => app_log::warn(&format!("launch settings not saved: {error}")),
        }
        self.saved = Some(result);
        cx.notify();
    }

    /// Saves the source choice alone.
    pub fn set_source(&mut self, source: SourceKind, cx: &mut Context<Self>) {
        let settings = LaunchSettings { source: Some(source), ..self.settings.clone() };
        self.save(settings, cx);
    }
}

/// Computes the next bounded auto-restart delay for `crash_times` at `now`.
fn next_auto_restart_delay_in(
    crash_times: &mut VecDeque<Instant>,
    now: Instant,
) -> Option<Duration> {
    while crash_times
        .front()
        .is_some_and(|at| now.saturating_duration_since(*at) >= AUTO_RESTART_WINDOW)
    {
        crash_times.pop_front();
    }
    if crash_times.len() >= AUTO_RESTART_MAX {
        return None;
    }
    let attempt = crash_times.len();
    crash_times.push_back(now);
    Some(AUTO_RESTART_BACKOFFS[attempt.min(AUTO_RESTART_BACKOFFS.len() - 1)])
}

/// Resolves as soon as either `first` or `second` completes (zero extra deps).
async fn futures_race<A, B>(first: A, second: B)
where
    A: std::future::Future<Output = ()>,
    B: std::future::Future<Output = ()>,
{
    let mut first = std::pin::pin!(first);
    let mut second = std::pin::pin!(second);
    std::future::poll_fn(|cx| {
        if first.as_mut().poll(cx).is_ready() || second.as_mut().poll(cx).is_ready() {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scenario_supervision_is_explicit_and_independent_of_the_settings_path() {
        let scenario = LaunchOptions {
            store: LaunchStore::at(PathBuf::from(crate::shell::DESKTOP_SETTINGS_FILE)),
            ..LaunchOptions::in_memory()
        };
        assert_eq!(supervision_level(scenario.scenario_process), "INFO");
        let production =
            LaunchOptions { store: LaunchStore::default(), ..LaunchOptions::application() };
        assert!(production.store.path().is_none());
        assert_eq!(supervision_level(production.scenario_process), "WARN");
        assert_eq!(supervision_level(LaunchOptions::default().scenario_process), "WARN");
    }

    #[cfg(unix)]
    #[test]
    fn only_the_default_socket_folder_is_prepared() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = std::env::temp_dir().join(format!("rf-sockdir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("run/ramflux");
        let default =
            paths::SocketChoice { path: dir.join("rfd.sock"), private_dir: Some(dir.clone()) };
        prepare_socket_dir(&root.join("elsewhere/rfd.sock"), &default);
        assert!(!dir.exists() && !root.join("elsewhere").exists(), "another socket is left alone");
        prepare_socket_dir(&default.path, &default);
        let mode = std::fs::metadata(&dir).expect("dir").permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        let legacy = paths::SocketChoice { path: root.join("cli/rfd.sock"), private_dir: None };
        prepare_socket_dir(&legacy.path, &legacy);
        assert!(!root.join("cli").exists(), "the CLI socket folder is the daemon's");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn auto_restart_budget_allows_three_crashes_in_window_then_stops_and_recovers() {
        let mut times: VecDeque<Instant> = VecDeque::new();
        let t0 = Instant::now();
        assert_eq!(next_auto_restart_delay_in(&mut times, t0), Some(Duration::from_secs(1)));
        assert_eq!(
            next_auto_restart_delay_in(&mut times, t0 + Duration::from_secs(5)),
            Some(Duration::from_secs(2))
        );
        assert_eq!(
            next_auto_restart_delay_in(&mut times, t0 + Duration::from_secs(10)),
            Some(Duration::from_secs(4))
        );
        assert_eq!(
            next_auto_restart_delay_in(&mut times, t0 + Duration::from_secs(15)),
            None,
            "budget exhausted at 3"
        );
        // After the rolling 60s window expires for the oldest crash, budget recovers.
        assert_eq!(
            next_auto_restart_delay_in(&mut times, t0 + AUTO_RESTART_WINDOW),
            Some(Duration::from_secs(4)),
            "rolling window frees one slot"
        );
        assert_eq!(
            next_auto_restart_delay_in(&mut times, t0 + AUTO_RESTART_WINDOW * 2),
            Some(Duration::from_secs(1)),
            "fully expired window resets to initial 1s backoff"
        );
    }

    #[test]
    fn launch_options_auto_start_defaults_and_env_parsing() {
        assert!(!LaunchOptions::default().auto_start);
        assert!(!LaunchOptions::in_memory().auto_start);
        assert!(parse_auto_start_env(None));
        assert!(parse_auto_start_env(Some("")));
        assert!(parse_auto_start_env(Some("1")));
        assert!(parse_auto_start_env(Some("true")));
        assert!(!parse_auto_start_env(Some("0")));
        assert!(!parse_auto_start_env(Some(" 0 ")));
        assert!(!parse_auto_start_env(Some("false")));
        assert!(!parse_auto_start_env(Some("FALSE")));
        assert!(!parse_auto_start_env(Some("no")));
        assert!(!parse_auto_start_env(Some("off")));
        if std::env::var(AUTO_START_ENV).is_err() {
            assert!(LaunchOptions::application().auto_start);
        }
    }

    #[cfg(unix)]
    #[test]
    fn socket_is_listening_distinguishes_bound_from_missing_or_stale() {
        use std::os::unix::net::UnixListener;
        let root = std::env::temp_dir().join(format!("rf-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("dir");
        let sock = root.join("rfd.sock");
        assert!(!socket_is_listening(&sock), "missing socket is not listening");
        let listener = UnixListener::bind(&sock).expect("bind");
        assert!(socket_is_listening(&sock), "bound listener answers probe");
        drop(listener);
        assert!(!socket_is_listening(&sock), "stale socket without listener is not listening");
        let _ = std::fs::remove_dir_all(&root);
    }
}
