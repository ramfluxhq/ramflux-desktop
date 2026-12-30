// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The window root: title bar status strip, the page the store calls for
//! (entry or workspace), the settings overlay, the command palette and the
//! developer panel.
//!
//! Window-wide commands are handled here and routed to the view that owns
//! them, so a command works the same from a key binding, the title bar, the
//! palette or a menu. The shell also tells the intent root which page hosts
//! the confirm strip.

use gpui_kit::component::{ActiveTheme as _, Theme, ThemeMode, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Context, Entity, FocusHandle, Focusable, IntoElement, Render, Subscription, Window, div,
};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, h_flex};
use ramflux_desktop_sdk::{SdkConfig, SdkHub};
#[cfg(feature = "demo")]
use ramflux_desktop_test::load_fixture;

use crate::actions::{
    ClosePalette, CloseSettings, GoToNeedsMe, NextSettingsSection, OpenAgentsSettings,
    OpenDiagnosticsSettings, OpenPalette, OpenSettings, PreviousSettingsSection, SelectStackEntry1,
    SelectStackEntry2, SelectStackEntry3, SelectStackEntry4, SelectStackEntry5, SelectStackEntry6,
    StartLocalDaemon, StopLocalDaemon, ToggleApprovalsDock, ToggleContactsDock, ToggleDevPanel,
    ToggleEvidenceDock, ToggleObjectsDock, TogglePinContext, ToggleTheme,
};
use crate::app::{StoreEvent, StoreHandle};
#[cfg(feature = "demo")]
use crate::dev::DevPanel;
use crate::entry::EntryPage;
use crate::launch::{DaemonLauncher, LaunchOptions};
use crate::palette::{CommandPalette, PaletteChoice, PaletteEvent};
use crate::root::{ConfirmHost, IntentRoot};
use crate::route::{EntryStep, Page, page_for};
use crate::settings::{SettingsPage, SettingsSection};
use crate::workspace::{DockTool, PrefsStore, StatusStrip, Workspace};

/// Scenario played when the application starts.
pub const DEFAULT_SCENARIO: &str = "s01_first_launch";

/// File name of the desktop settings (pinned contexts, launch settings) in
/// the state directory.
pub const DESKTOP_SETTINGS_FILE: &str = ramflux_desktop_sdk::local::paths::SETTINGS_FILE;

/// Where the data comes from.
#[derive(Debug, Clone)]
// One value is built at start-up; boxing the settings would only add noise.
#[allow(clippy::large_enum_variant)]
pub enum SourceChoice {
    /// The bundled scenario named in [`ShellOptions::scenario`].
    Mock,
    /// A real daemon over its local bus.
    Rfd(SdkConfig),
}

impl SourceChoice {
    /// The default: scenarios in debug builds with the `demo` feature, the
    /// daemon at its default socket otherwise.
    pub fn default_for_build() -> Self {
        if cfg!(all(debug_assertions, feature = "demo")) {
            Self::Mock
        } else {
            Self::Rfd(SdkConfig::default())
        }
    }
}

/// How a shell is set up.
#[derive(Debug, Clone)]
pub struct ShellOptions {
    /// Where the data comes from.
    pub source: SourceChoice,
    /// Bundled scenario to play.
    pub scenario: String,
    /// Run the real-time clock (false: time moves only through the developer controls).
    pub start_clock: bool,
    /// Anchor playback to the wall clock so moment times are real local times.
    pub wall_clock: bool,
    /// Where the dock layout persists.
    pub prefs: PrefsStore,
    /// Launch settings, bundled daemon and daemon log of the launcher.
    pub launch: LaunchOptions,
}

impl ShellOptions {
    /// Deterministic options for tests and reference screenshots: fixture
    /// epoch, layout kept in memory.
    pub fn for_scenario(name: &str, start_clock: bool) -> Self {
        Self {
            source: SourceChoice::Mock,
            scenario: name.to_owned(),
            start_clock,
            wall_clock: false,
            prefs: PrefsStore::in_memory(),
            launch: LaunchOptions::in_memory(),
        }
    }
}

/// Set to `0` to turn voice calls off. Otherwise calls are on whenever the
/// daemon has the call API (CALL-01): it answers `call.list`.
pub const CALLS_ENV: &str = "RAMFLUX_DESKTOP_CALLS";

/// Brief coalescing window before flushing a native repaint on an occluded
/// window, so a burst of startup store updates commits in one frame.
const OCCLUDED_REPAINT_DELAY: std::time::Duration = std::time::Duration::from_millis(60);

/// The window root view.
pub struct Shell {
    store: Entity<StoreHandle>,
    root: Entity<IntentRoot>,
    status: Entity<StatusStrip>,
    /// A press in the window drag region waits for a move (macOS).
    drag_pending: std::rc::Rc<std::cell::Cell<bool>>,
    entry: Entity<EntryPage>,
    workspace: Entity<Workspace>,
    settings: Entity<SettingsPage>,
    palette: Entity<CommandPalette>,
    launcher: Entity<DaemonLauncher>,
    #[cfg(feature = "demo")]
    dev: Option<Entity<DevPanel>>,
    dev_visible: bool,
    settings_open: bool,
    palette_open: bool,
    page: Page,
    focus_handle: FocusHandle,
    /// Where keyboard focus returns when an overlay (settings, palette) closes.
    return_focus: Option<FocusHandle>,
    /// The conversation a notification asked for while the lock page or the
    /// cover was up: opened once the workspace shows again.
    pending_conversation:
        Option<(ramflux_desktop_core::AccountId, ramflux_desktop_core::ContextId)>,
    /// The accounts held by their app lock at the last routing: one more
    /// takes back the notifications on screen.
    held_seen: std::collections::BTreeSet<ramflux_desktop_core::AccountId>,
    /// Monotonic counter incremented when store state, launcher state, or page
    /// routing changes; compared against `rendered_generation` to detect
    /// unrendered updates on occluded windows.
    paint_generation: u64,
    /// Latest `paint_generation` already rendered or flushed.
    rendered_generation: u64,
    /// Coalesced one-shot task that flushes one native repaint when the window
    /// is occluded and has unrendered changes.
    occluded_repaint_task: Option<gpui_kit::Task<()>>,
    /// Count of occluded-window repaint flushes scheduled (when state changed
    /// while `!window.is_visible()`).
    occluded_repaint_schedules: u64,
    /// Count of occluded-window repaint flushes executed (when the coalesced
    /// timer fired before any platform draw rendered the update).
    occluded_repaint_flushes: u64,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for Shell {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Shell {
    /// The application window root: [`DEFAULT_SCENARIO`] in real time,
    /// anchored to the wall clock, with the dock layout persisted.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::application(SourceChoice::default_for_build(), window, cx)
    }

    /// The application window root on `source`: scenarios in real time
    /// anchored to the wall clock, or the live daemon; the dock layout and
    /// (live) the pinned contexts are persisted.
    pub fn application(source: SourceChoice, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Pinned contexts persist in the desktop settings file beside the
        // dock layout.
        let source = match source {
            SourceChoice::Rfd(mut config) => {
                if config.settings_path.is_none() {
                    config.settings_path = ramflux_desktop_sdk::local::paths::settings_file();
                }
                if config.credentials.is_in_memory() {
                    config.credentials = ramflux_desktop_sdk::local::CredentialStore::os_keychain();
                }
                // Calls follow the daemon's call API unless turned off.
                if std::env::var(CALLS_ENV).is_ok_and(|value| value == "0") {
                    config.call_api = false;
                }
                SourceChoice::Rfd(config)
            }
            SourceChoice::Mock => SourceChoice::Mock,
        };
        let options = ShellOptions {
            source,
            scenario: DEFAULT_SCENARIO.to_owned(),
            start_clock: true,
            wall_clock: true,
            prefs: PrefsStore::default_location(),
            launch: LaunchOptions::application(),
        };
        let shell = Self::with_options(options, window, cx);
        // Calls use the computer's microphone and speaker.
        shell.store.update(cx, |store, _| {
            store.set_call_audio(std::rc::Rc::new(crate::app::DeviceAudio::default()));
        });
        shell
    }

    /// A root playing the bundled scenario `name` deterministically. With
    /// `start_clock` false time only moves through the developer controls.
    pub fn with_scenario(
        name: &str,
        start_clock: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_options(ShellOptions::for_scenario(name, start_clock), window, cx)
    }

    /// A root set up by `options`.
    pub fn with_options(
        options: ShellOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let store = cx.new(|cx| {
            let mut store = StoreHandle::new();
            store.set_wall_clock_anchor(options.wall_clock);
            // The restores whose install outcome is unknown outlive a restart
            // inside the staging window: kept next to the daemon record in the
            // state directory (memory only when there is none).
            store.set_install_marks(
                options.launch.owned.path().and_then(std::path::Path::parent).map_or_else(
                    ramflux_desktop_core::InstallMarks::in_memory,
                    |dir| {
                        ramflux_desktop_core::InstallMarks::persistent(
                            dir.join(ramflux_desktop_core::INSTALL_MARKS_FILE),
                        )
                    },
                ),
            );
            match &options.source {
                #[cfg(feature = "demo")]
                SourceChoice::Mock => {
                    if let Ok(scenario) = load_fixture(&options.scenario) {
                        store.load_scenario(&scenario, cx);
                    }
                }
                // Not reached: without the scenarios the launch choice
                // resolves to the daemon.
                #[cfg(not(feature = "demo"))]
                SourceChoice::Mock => ramflux_desktop_sdk::local::app_log::warn(
                    "this build has no demo scenarios; nothing to show",
                ),
                SourceChoice::Rfd(config) => match SdkHub::start(config.clone()) {
                    Ok(hub) => store.attach_live(hub, cx),
                    // Without a bridge the entry page keeps waiting for the daemon.
                    Err(error) => ramflux_desktop_sdk::local::app_log::warn(&format!(
                        "cannot start the daemon bridge: {error}"
                    )),
                },
            }
            store.set_render_visible(window.is_visible(), cx);
            if options.start_clock {
                store.start_clock(cx);
            }
            store
        });
        let root = IntentRoot::attach(store.clone(), window, cx);
        let launcher = cx.new(|cx| DaemonLauncher::new(store.clone(), options.launch.clone(), cx));
        let status = cx.new(|cx| StatusStrip::new(store.clone(), cx));
        let entry =
            cx.new(|cx| EntryPage::new(store.clone(), root.clone(), launcher.clone(), window, cx));
        let workspace = cx.new(|cx| {
            Workspace::new(store.clone(), root.clone(), options.prefs.clone(), window, cx)
        });
        workspace.update(cx, |workspace, _| workspace.set_status(status.clone()));
        let settings = cx
            .new(|cx| SettingsPage::new(store.clone(), root.clone(), launcher.clone(), window, cx));
        let palette =
            cx.new(|cx| CommandPalette::new(store.clone(), IntentRoot::sink(&root), window, cx));
        #[cfg(feature = "demo")]
        let dev = cfg!(debug_assertions)
            .then(|| cx.new(|cx| DevPanel::new(store.clone(), workspace.downgrade(), cx)));
        let subscriptions = vec![
            cx.observe_window_visibility(window, |this: &mut Self, visibility, _, cx| {
                let visible = visibility.is_visible();
                this.store.update(cx, |store, cx| store.set_render_visible(visible, cx));
                if visible {
                    this.occluded_repaint_task = None;
                } else if this.paint_generation > this.rendered_generation {
                    this.schedule_occluded_repaint(cx);
                }
            }),
            // The entry page holds a full restore's result in view: the
            // page it asks for changes when that result is closed.
            cx.observe_in(&entry, window, |this, _, window, cx| this.sync_page(window, cx)),
            // Launcher state transitions while on the daemon step (e.g.
            // external connect probe settling) also repaint occluded windows.
            cx.observe_in(&launcher, window, |this, _, window, cx| {
                if this.page == Page::Entry(EntryStep::Daemon) {
                    this.note_occluded_change(window, cx);
                }
            }),
            // A theme that follows the system follows its light/dark switch.
            cx.observe_window_appearance(window, |_, window, cx| {
                crate::preferences::appearance_changed(window.appearance(), cx);
            }),
            cx.subscribe_in(&store, window, |this, _, event: &StoreEvent, window, cx| {
                if let StoreEvent::Changed(changes) = event {
                    if changes.touches_status() {
                        this.sync_page(window, cx);
                    }
                    if !changes.is_domain_empty() || changes.is_reset() {
                        this.note_occluded_change(window, cx);
                    }
                }
            }),
            cx.subscribe_in(&palette, window, |this, _, event: &PaletteEvent, window, cx| {
                this.on_palette_event(event.clone(), window, cx);
            }),
            // A focused control can stop rendering (a confirmed node card, a
            // closed strip, a finished entry step). Keyboard focus then moves
            // to its closest rendered ancestor, or the window root, so Tab
            // and every shortcut keep working.
            cx.on_focus_lost(window, |this: &mut Self, window, cx| {
                let target = window
                    .focus_lost_restore_target(cx)
                    .unwrap_or_else(|| this.focus_handle.clone());
                target.focus(window, cx);
            }),
        ];
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        let mut shell = Self {
            store,
            root,
            status,
            drag_pending: std::rc::Rc::default(),
            entry,
            workspace,
            settings,
            palette,
            launcher,
            #[cfg(feature = "demo")]
            dev,
            dev_visible: false,
            settings_open: false,
            palette_open: false,
            page: Page::Entry(EntryStep::Daemon),
            focus_handle,
            return_focus: None,
            pending_conversation: None,
            held_seen: std::collections::BTreeSet::new(),
            paint_generation: 0,
            rendered_generation: 0,
            occluded_repaint_task: None,
            occluded_repaint_schedules: 0,
            occluded_repaint_flushes: 0,
            _subscriptions: subscriptions,
        };
        shell.sync_page(window, cx);
        shell
    }

    /// The store handle.
    pub fn store(&self) -> &Entity<StoreHandle> {
        &self.store
    }

    /// The intent root.
    pub fn root(&self) -> &Entity<IntentRoot> {
        &self.root
    }

    /// The workspace page.
    pub fn workspace(&self) -> &Entity<Workspace> {
        &self.workspace
    }

    /// The entry page.
    pub fn entry(&self) -> &Entity<EntryPage> {
        &self.entry
    }

    /// The settings overlay.
    pub fn settings(&self) -> &Entity<SettingsPage> {
        &self.settings
    }

    /// The command palette.
    pub fn palette(&self) -> &Entity<CommandPalette> {
        &self.palette
    }

    /// The local daemon launcher.
    pub fn launcher(&self) -> &Entity<DaemonLauncher> {
        &self.launcher
    }

    /// The developer panel, in debug builds with the `demo` feature.
    #[cfg(feature = "demo")]
    pub fn dev_panel(&self) -> Option<&Entity<DevPanel>> {
        self.dev.as_ref()
    }

    /// The shown page.
    pub fn page(&self) -> Page {
        self.page
    }

    /// Whether the developer panel is showing.
    pub fn is_dev_panel_visible(&self) -> bool {
        self.dev_visible
    }

    /// The developer panel when it is showing.
    fn dev_panel_shown(&self) -> Option<gpui_kit::AnyView> {
        #[cfg(feature = "demo")]
        return self.dev.clone().filter(|_| self.dev_visible).map(Into::into);
        #[cfg(not(feature = "demo"))]
        None
    }

    /// Whether the lock page or the cover holds the window.
    pub(crate) fn is_held(&self) -> bool {
        matches!(self.page, Page::Lock | Page::Cover)
    }

    /// Keeps the conversation a notification of `account` asked for until
    /// the workspace shows that account (nothing of the accounts is routed
    /// over the lock page; a click whose account is not the one shown then
    /// is dropped).
    pub(crate) fn defer_conversation(
        &mut self,
        account: ramflux_desktop_core::AccountId,
        id: ramflux_desktop_core::ContextId,
    ) {
        self.pending_conversation = Some((account, id));
    }

    /// Whether the settings overlay is showing.
    pub fn is_settings_open(&self) -> bool {
        self.settings_open
    }

    /// Whether the command palette is showing.
    pub fn is_palette_open(&self) -> bool {
        self.palette_open
    }

    /// Number of occluded-window repaint flushes scheduled by this shell.
    pub fn occluded_repaint_schedules(&self) -> u64 {
        self.occluded_repaint_schedules
    }

    /// Number of occluded-window repaint flushes executed by this shell.
    pub fn occluded_repaint_flushes(&self) -> u64 {
        self.occluded_repaint_flushes
    }

    fn note_occluded_change(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.paint_generation = self.paint_generation.saturating_add(1);
        if !window.is_visible() {
            self.schedule_occluded_repaint(cx);
        }
    }

    fn schedule_occluded_repaint(&mut self, cx: &mut Context<Self>) {
        if self.occluded_repaint_task.is_some() {
            return;
        }
        self.occluded_repaint_schedules = self.occluded_repaint_schedules.saturating_add(1);
        self.occluded_repaint_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(OCCLUDED_REPAINT_DELAY).await;
            let should_repaint = this
                .update(cx, |this, _| {
                    if let Some(task) = this.occluded_repaint_task.take() {
                        task.detach();
                    }
                    if this.paint_generation > this.rendered_generation {
                        this.rendered_generation = this.paint_generation;
                        this.occluded_repaint_flushes =
                            this.occluded_repaint_flushes.saturating_add(1);
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
            if should_repaint {
                crate::platform_repaint::request_occluded_window_repaint();
            }
        }));
    }

    fn sync_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let suppress_auto_unlock = {
            let entry = self.entry.read(cx);
            entry.pairing_join_open()
                || entry.ceremony_open()
                || entry.recovery_open()
                || entry.adds_account()
                || entry.holds_restore(cx)
        };
        self.store.update(cx, |handle, cx| {
            handle.set_auto_unlock_suppressed(suppress_auto_unlock, cx);
        });
        let handle = self.store.read(cx);
        let auto_unlocking = handle.is_auto_unlocking();
        // Lead decision 10.17: one rule for which account the window shows,
        // covers and binds to (`route::accounts`).
        let rule = crate::route::accounts(
            handle.entry_store(),
            handle.presented_account(),
            handle.is_live(),
        );
        let mut page = page_for(
            handle.store(),
            handle.entry_store(),
            handle.presented_account(),
            handle.is_live(),
        );
        // The content of an account whose app lock is awaited after a resume
        // stays covered until the daemon answers.
        if page == Page::Workspace && handle.resume_held() {
            page = Page::Cover;
        }
        // Only the cover (row 1) holds the page as it is: nothing else is
        // routed over it. Every other lock page is an account's own (rows
        // 6-7, or one asked for from an open account, rows 3-4), with the
        // picker and "Add another account" where the rule offers them.
        let app_held = matches!(rule, crate::route::Accounts::Cover(_));
        // An account that becomes held by its app lock takes back what was
        // shown of it, presented or not (10.17 invariants).
        let held: std::collections::BTreeSet<ramflux_desktop_core::AccountId> = {
            let locks = handle.entry_store();
            locks.accounts().filter(|a| locks.app_lock_holds(&a.id)).map(|a| a.id.clone()).collect()
        };
        let newly: Vec<ramflux_desktop_core::AccountId> =
            held.iter().filter(|id| !self.held_seen.contains(*id)).cloned().collect();
        crate::notify::withdraw_accounts(&newly, cx);
        self.held_seen = held;
        if matches!(rule, crate::route::Accounts::Open(_)) && page != Page::Cover {
            let entry = self.entry.read(cx);
            if entry.over_open() {
                page =
                    if entry.adds_account() { Page::Entry(EntryStep::Account) } else { Page::Lock };
            }
        }
        let account_lock = page == Page::Lock && !app_held;
        if !matches!(page, Page::Lock | Page::Cover) || account_lock {
            let entry = self.entry.read(cx);
            // A full restore's result stays on the entry page until the user
            // closes it, even once the daemon reopened the restored account.
            // The session that took over from the daemon's starts empty, so it
            // would also route back to an earlier step (the daemon step) until
            // its first jobs listing: the account step holds that interval too.
            if entry.holds_restore(cx)
                && (page == Page::Workspace || account_lock || entry.awaits_restore_listing(cx))
            {
                page = Page::Entry(EntryStep::Account);
            }
            // "Add another account" on the picker of held accounts: the
            // account step's create and restore paths.
            if account_lock && entry.adds_account() {
                page = Page::Entry(EntryStep::Account);
            }
            // Active device-pairing join stays on the account step even when
            // background daemon refreshes list locked accounts or transient
            // node states, so Shell never snaps to Page::Lock and cancels QR.
            if entry.pairing_join_open() && (account_lock || page == Page::Entry(EntryStep::Node)) {
                page = Page::Entry(EntryStep::Account);
            }
            // While startup auto-unlock is silently opening a saved account
            // (App Lock is off), hold the account step's loading state instead
            // of flashing Page::Lock.
            if account_lock && auto_unlocking {
                page = Page::Entry(EntryStep::Account);
            }
            if entry.restore_session_lost(cx) {
                page = Page::Entry(EntryStep::Daemon);
            }
            // The result of a ceremony stays in view until it is closed, though
            // the account it made is listed (and unlocked) by now.
            if page == Page::Workspace && (entry.holds_ceremony(cx) || entry.holds_recovery(cx)) {
                page = Page::Entry(EntryStep::Account);
            }
            // A freshly opened account session is waited for on the account
            // step too, so the page value is the step that is rendered.
            if page == Page::Entry(EntryStep::Daemon) && entry.awaits_session(cx) {
                page = Page::Entry(EntryStep::Account);
            }
        }
        if page != self.page {
            if page == Page::Lock {
                // Whatever was shown while the accounts were open says who
                // wrote (the store handle took it back already when a lock
                // engaged; this covers every other way to the lock page).
                let held: Vec<ramflux_desktop_core::AccountId> =
                    self.held_seen.iter().cloned().collect();
                crate::notify::withdraw_accounts(&held, cx);
            }
            self.page = page;
            let lock_view = match page {
                Page::Lock => Some(false),
                Page::Cover => Some(true),
                _ => None,
            };
            self.entry.update(cx, |entry, cx| entry.set_lock_view(lock_view, window, cx));
            let show = page == Page::Workspace;
            self.status.update(cx, |status, cx| status.set_show_commands(show, cx));
            if !show {
                self.settings_open = false;
                self.settings.update(cx, |page, cx| page.closed(cx));
                self.palette_open = false;
            }
            self.note_occluded_change(window, cx);
            cx.notify();
        }
        self.sync_host(cx);
    }

    fn sync_host(&mut self, cx: &mut Context<Self>) {
        let host = if self.settings_open {
            ConfirmHost::Settings
        } else if self.page == Page::Workspace {
            ConfirmHost::Workspace
        } else {
            ConfirmHost::Entry
        };
        self.root.update(cx, |root, cx| root.set_host(host, cx));
    }

    fn toggle_dev_panel(&mut self, _: &ToggleDevPanel, _: &mut Window, cx: &mut Context<Self>) {
        #[cfg(feature = "demo")]
        if self.dev.is_some() {
            self.dev_visible = !self.dev_visible;
            cx.notify();
        }
        #[cfg(not(feature = "demo"))]
        let _ = cx;
    }

    fn go_to_needs_me(&mut self, _: &GoToNeedsMe, window: &mut Window, cx: &mut Context<Self>) {
        if self.page == Page::Workspace {
            self.workspace.update(cx, |workspace, cx| workspace.go_to_needs_me(window, cx));
        }
    }

    fn toggle_pin(&mut self, _: &TogglePinContext, window: &mut Window, cx: &mut Context<Self>) {
        if self.page == Page::Workspace {
            Workspace::toggle_pin(&self.workspace, window, cx);
        }
    }

    /// Opens the settings overlay at `section`.
    /// Returns false (and does nothing) behind the lock or the cover.
    pub fn open_settings_at(&mut self, section: SettingsSection, cx: &mut Context<Self>) -> bool {
        // Nothing of the accounts is shown behind the lock or the cover.
        if matches!(self.page, Page::Lock | Page::Cover) {
            return false;
        }
        self.palette_open = false;
        self.settings_open = true;
        self.settings.update(cx, |page, cx| page.show(section, cx));
        self.sync_host(cx);
        cx.notify();
        true
    }

    /// Opens settings at `section` and moves keyboard focus into them, only
    /// when they opened.
    fn open_settings_focused(
        &mut self,
        section: SettingsSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(self.page, Page::Lock | Page::Cover) {
            return;
        }
        if !self.settings_open {
            self.remember_focus(window, cx);
        }
        if self.open_settings_at(section, cx) {
            let focus = self.settings.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }
    }

    fn open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings_focused(SettingsSection::Account, window, cx);
    }

    fn open_diagnostics(
        &mut self,
        _: &OpenDiagnosticsSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings_focused(SettingsSection::Diagnostics, window, cx);
    }

    fn start_daemon(&mut self, _: &StartLocalDaemon, _: &mut Window, cx: &mut Context<Self>) {
        self.launcher.update(cx, |launcher, cx| launcher.start(cx));
    }

    fn stop_daemon(&mut self, _: &StopLocalDaemon, _: &mut Window, cx: &mut Context<Self>) {
        self.launcher.update(cx, |launcher, cx| launcher.stop(cx));
    }

    /// Saves the focused element so closing an overlay can return to it.
    fn remember_focus(&mut self, window: &mut Window, cx: &App) {
        self.return_focus = window.focused(cx);
    }

    /// Returns keyboard focus after an overlay closed: to the element that
    /// had it, or the window root when that element is gone.
    fn restore_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.return_focus.take().unwrap_or_else(|| self.focus_handle.clone());
        window.focus(&target, cx);
    }

    fn select_stack_entry(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.page == Page::Workspace {
            self.workspace.update(cx, |w, cx| w.select_stack_entry(ix, window, cx));
        }
    }

    fn toggle_dock(&mut self, tool: DockTool, window: &mut Window, cx: &mut Context<Self>) {
        if self.page == Page::Workspace {
            self.workspace.update(cx, |w, cx| w.toggle_tool_with_focus(tool, window, cx));
        }
    }

    fn settings_section(&mut self, step: isize, cx: &mut Context<Self>) {
        if self.settings_open {
            self.settings.update(cx, |page, cx| page.step_section(step, cx));
        } else {
            cx.propagate();
        }
    }

    /// Closes the settings overlay.
    pub fn close_settings_now(&mut self, cx: &mut Context<Self>) {
        self.settings_open = false;
        self.settings.update(cx, |page, cx| page.closed(cx));
        self.sync_host(cx);
        cx.notify();
    }

    fn close_settings(&mut self, _: &CloseSettings, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_open {
            self.settings_open = false;
            self.settings.update(cx, |page, cx| page.closed(cx));
            self.sync_host(cx);
            self.restore_focus(window, cx);
            cx.notify();
        } else {
            cx.propagate();
        }
    }

    fn open_palette(&mut self, _: &OpenPalette, window: &mut Window, cx: &mut Context<Self>) {
        if self.page != Page::Workspace {
            return;
        }
        let current = self.workspace.read(cx).current_context().cloned();
        if !self.palette_open {
            self.remember_focus(window, cx);
        }
        self.settings_open = false;
        self.settings.update(cx, |page, cx| page.closed(cx));
        self.sync_host(cx);
        self.palette_open = true;
        self.palette.update(cx, |palette, cx| palette.open(current, window, cx));
        cx.notify();
    }

    fn close_palette(&mut self, _: &ClosePalette, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_palette(window, cx);
    }

    fn dismiss_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette_open {
            self.palette_open = false;
            self.restore_focus(window, cx);
            cx.notify();
        }
    }

    fn on_palette_event(
        &mut self,
        event: PaletteEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_palette(window, cx);
        let PaletteEvent::Navigate(choice) = event else { return };
        let workspace = self.workspace.clone();
        match choice {
            PaletteChoice::Notepad => {
                workspace.update(cx, |w, cx| w.open_notepad(window, cx));
            }
            PaletteChoice::Context(id) => {
                workspace.update(cx, |w, cx| w.select_context(Some(id), window, cx));
            }
            PaletteChoice::Moment(context, moment) => workspace.update(cx, |w, cx| {
                w.select_context(Some(context), window, cx);
                w.conversation().update(cx, |field, cx| field.focus_moment(&moment, cx));
            }),
            PaletteChoice::Object(_) => {
                workspace.update(cx, |w, cx| w.open_tool(DockTool::Objects, window, cx))
            }
            PaletteChoice::Contact(participant) => {
                workspace.update(cx, |w, cx| w.open_conversation_with(participant, window, cx));
            }
            PaletteChoice::SwitchAccount(account) => {
                self.store.update(cx, |store, cx| store.set_active_account(&account, cx));
            }
            PaletteChoice::OpenSettings => {
                self.open_settings_at(SettingsSection::Account, cx);
            }
            PaletteChoice::OpenSettingsSection(section) => {
                self.open_settings_focused(section, window, cx);
            }
            PaletteChoice::OpenDock(tool) => {
                workspace.update(cx, |w, cx| w.open_tool(tool, window, cx))
            }
            PaletteChoice::AddContact => {
                workspace.update(cx, |w, cx| w.open_add_contact(window, cx));
            }
            PaletteChoice::NewGroup => workspace.update(cx, |w, cx| w.open_new_group(window, cx)),
            PaletteChoice::NeedsMe => workspace.update(cx, |w, cx| w.go_to_needs_me(window, cx)),
            PaletteChoice::AskAgent(agent) => {
                workspace.update(cx, |w, cx| w.ask_agent(agent, window, cx));
            }
            PaletteChoice::ToggleTheme => self.toggle_theme(&ToggleTheme, window, cx),
            PaletteChoice::Pin(..) | PaletteChoice::Mute(..) | PaletteChoice::Disappearing(..) => {}
        }
    }

    fn toggle_theme(&mut self, _: &ToggleTheme, window: &mut Window, cx: &mut Context<Self>) {
        let mode = if cx.theme().is_dark() { ThemeMode::Light } else { ThemeMode::Dark };
        Theme::change(mode, Some(window), cx);
        cx.refresh_windows();
    }
}

/// Height of the macOS window drag region at the top of every board.
pub const WINDOW_DRAG_HEIGHT: f32 = 52.0;

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.rendered_generation = self.paint_generation;
        self.occluded_repaint_task = None;
        if self.page == Page::Workspace
            && let Some((account, id)) = self.pending_conversation.take()
            && self.store.read(cx).active_account() == Some(&account)
        {
            cx.defer_in(window, move |shell, window, cx| {
                shell
                    .workspace()
                    .update(cx, |workspace, cx| workspace.select_context(Some(id), window, cx));
            });
        }
        // The status banner sits at the top of the content: above the entry
        // page here, inside the workspace's content column there.
        let content = match self.page {
            // The lock and the cover show the entry page's lock view, and no
            // status strip: a daemon failure there would be a generic notice.
            Page::Lock | Page::Cover => v_flex()
                .size_full()
                .when(cfg!(target_os = "macos"), |page| {
                    page.child(div().flex_none().h(gpui_kit::rems(WINDOW_DRAG_HEIGHT / 15.0)))
                })
                .child(div().flex_1().min_h_0().child(self.entry.clone()))
                .into_any_element(),
            Page::Entry(step) => v_flex()
                .size_full()
                // Below the macOS drag region (and its traffic lights).
                .when(cfg!(target_os = "macos"), |page| {
                    page.child(div().flex_none().h(gpui_kit::rems(WINDOW_DRAG_HEIGHT / 15.0)))
                })
                // Board A01: the local service step says itself that the
                // service is not connected (its tip bar); no banner repeats it.
                .when(step != crate::route::EntryStep::Daemon, |page| {
                    page.child(self.status.clone())
                })
                .child(div().flex_1().min_h_0().child(self.entry.clone()))
                .into_any_element(),
            Page::Workspace => self.workspace.clone().into_any_element(),
        };
        v_flex()
            .id("shell")
            .key_context("Shell")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::toggle_dev_panel))
            .on_action(cx.listener(Self::go_to_needs_me))
            .on_action(cx.listener(Self::toggle_pin))
            .on_action(cx.listener(Self::open_settings))
            .on_action(cx.listener(
                |this, _: &crate::actions::FocusConversationSearch, window, cx| {
                    if this.page == Page::Workspace {
                        this.workspace.update(cx, |workspace, cx| workspace.show_list(window, cx));
                    }
                },
            ))
            .on_action(cx.listener(|this, _: &OpenAgentsSettings, window, cx| {
                this.open_settings_focused(SettingsSection::Agents, window, cx);
            }))
            .on_action(cx.listener(Self::open_diagnostics))
            .on_action(cx.listener(Self::start_daemon))
            .on_action(cx.listener(Self::stop_daemon))
            .on_action(cx.listener(Self::close_settings))
            .on_action(cx.listener(Self::open_palette))
            .on_action(cx.listener(Self::close_palette))
            .on_action(cx.listener(Self::toggle_theme))
            .on_action(
                cx.listener(|this, _: &SelectStackEntry1, w, cx| this.select_stack_entry(0, w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SelectStackEntry2, w, cx| this.select_stack_entry(1, w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SelectStackEntry3, w, cx| this.select_stack_entry(2, w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SelectStackEntry4, w, cx| this.select_stack_entry(3, w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SelectStackEntry5, w, cx| this.select_stack_entry(4, w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SelectStackEntry6, w, cx| this.select_stack_entry(5, w, cx)),
            )
            .on_action(cx.listener(|this, _: &ToggleObjectsDock, w, cx| {
                this.toggle_dock(DockTool::Objects, w, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleContactsDock, w, cx| {
                this.toggle_dock(DockTool::Contacts, w, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleApprovalsDock, w, cx| {
                this.toggle_dock(DockTool::Approvals, w, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleEvidenceDock, w, cx| {
                this.toggle_dock(DockTool::Evidence, w, cx)
            }))
            .on_action(
                cx.listener(|this, _: &NextSettingsSection, _, cx| this.settings_section(1, cx)),
            )
            .on_action(
                cx.listener(|this, _: &PreviousSettingsSection, _, cx| {
                    this.settings_section(-1, cx)
                }),
            )
            .relative()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            // Text starts at the start edge of the interface's direction;
            // identifiers and messages set their own alignment.
            .text_start()
            // The design's faces: Hanken Grotesk for Latin, Noto Sans SC for
            // CJK (both bundled, see `assets::load_fonts`).
            .font(crate::assets::design_font(gpui_kit::FontWeight::NORMAL))
            // Window chrome (design 02 and every board): on macOS no title
            // bar, a 52 px drag region under the content and the traffic
            // lights over the rail; elsewhere Kit's title bar carries the
            // platform window controls, unless the compositor decorates or
            // tiles the window (`chrome`).
            .when(!cfg!(target_os = "macos") && crate::chrome::draws_title_bar(window), |root| {
                root.child(gpui_kit::component::TitleBar::new())
            })
            .when(cfg!(target_os = "macos"), |root| {
                root.child(
                    div()
                        .id("window-drag-region")
                        .absolute()
                        .top_0()
                        .inset_start(gpui_kit::px(0.))
                        .inset_end(gpui_kit::px(0.))
                        .h(gpui_kit::rems(WINDOW_DRAG_HEIGHT / 15.0))
                        .window_control_area(gpui_kit::WindowControlArea::Drag)
                        // A press then a move drags the window (as Kit's title
                        // bar does); a plain click reaches the control above.
                        .on_mouse_down(gpui_kit::MouseButton::Left, {
                            let pending = self.drag_pending.clone();
                            move |_, _, _| pending.set(true)
                        })
                        .on_mouse_up(gpui_kit::MouseButton::Left, {
                            let pending = self.drag_pending.clone();
                            move |_, _, _| pending.set(false)
                        })
                        .on_mouse_move({
                            let pending = self.drag_pending.clone();
                            move |event, window, _| {
                                if pending.get() && event.pressed_button.is_some() {
                                    pending.set(false);
                                    window.start_window_move();
                                }
                            }
                        }),
                )
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(content)
                            .when(self.settings_open, |area| {
                                // In the workspace the navigation rail stays
                                // beside settings (design G01–G13).
                                area.child(
                                    div()
                                        .absolute()
                                        .top_0()
                                        .bottom_0()
                                        .inset_end(gpui_kit::px(0.))
                                        .when(self.page == Page::Workspace, |frame| {
                                            frame.inset_start(gpui_kit::rems(
                                                ramflux_desktop_navigation::theme::RAIL_REM,
                                            ))
                                        })
                                        .when(self.page != Page::Workspace, |frame| {
                                            frame.inset_start(gpui_kit::px(0.))
                                        })
                                        .child(self.settings.clone()),
                                )
                            })
                            .when(self.palette_open, |area| area.child(self.palette.clone())),
                    )
                    .when_some(self.dev_panel_shown(), |row, dev| row.child(dev)),
            )
    }
}
