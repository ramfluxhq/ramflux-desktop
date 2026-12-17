// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The entry page (P0): daemon, then node, then account.
//!
//! The step comes from the store ([`crate::route::page_for`]); the user may
//! look back at the node step from the account step (view-local). Every path
//! in is enabled: confirm a discovered node or add one by URL (NODE-01 card,
//! trust-on-first-use pins need a confirmation), unlock, create an account, join as
//! a new device, or restore a backup.
//!
//! Non-secret decisions bubble as UI events through the root sink (scope
//! `Panel(entry)`). Secrets are typed only here: they leave their masked
//! input as a [`ramflux_desktop_core::SecretInput`] straight into
//! [`IntentRoot::submit_secret`], never as a UI event, and the input is
//! cleared immediately.
//!
//! - `daemon_step`: no daemon yet; the user may start a local one.
//! - `node_step`: node cards and the add-node form.
//! - `account_step`: unlock, create, join and restore forms.
//! - `ceremony`: account creation with a recovery phrase, when the daemon
//!   offers it.
//! - `recovery`: recovering an account from its recovery phrase, when the
//!   user asks for it on the account.

mod abandon;
mod account_step;
mod ceremony;
mod daemon_step;
mod node_card;
mod node_step;
mod pairing_join;
mod parts;
mod recovery;
mod remove;

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, StyledExt as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, IntoElement, Render, Subscription, Window, div, rems};
use ramflux_desktop_core::{AccountId, CeremonyFailure, NodeId, Scope};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, h_flex};
use ramflux_desktop_navigation::scale::space;

use crate::app::{StoreEvent, StoreHandle};
use crate::bubble::EventSink;
use crate::i18n::{self, tr, tr_args};
use crate::launch::DaemonLauncher;
use crate::root::{ConfirmHost, IntentRoot};
use crate::route::{EntryStep, Page, page_for};
use crate::settings::backup::BackupPanel;

pub(crate) use account_step::{display_name, person_avatar};
pub use ceremony::{CeremonyEvent, CeremonyPanel, Held, Pending};
pub use daemon_step::failure_text as daemon_failure_text;
pub use node_card::NodeCard;
pub use pairing_join::{JoinerPhase, PairingJoinEvent, PairingJoinPanel};
pub use recovery::{RecoveryEvent, RecoveryPanel, RecoveryPending};

/// Which account path the account step shows (view-local).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountPath {
    /// Create a new identity.
    Create,
    /// Restore from an encrypted backup.
    Restore,
    /// Link this device to an existing account on another device.
    Link,
}

/// The text inputs of the entry page.
struct Inputs {
    passphrase: Entity<InputState>,
    node_url: Entity<InputState>,
    /// The key the node's operator gave the user.
    operator_key: Entity<InputState>,
}

impl Inputs {
    fn new(window: &mut Window, cx: &mut App) -> Self {
        let plain = |key: &'static str, window: &mut Window, cx: &mut App| {
            i18n::localized_input(key, window, cx, |input| input)
        };
        let masked = |key: &'static str, window: &mut Window, cx: &mut App| {
            i18n::localized_input(key, window, cx, |input| input.masked(true))
        };
        Self {
            passphrase: masked("entry.account.passphrase", window, cx),
            node_url: plain("entry.node.url_placeholder", window, cx),
            operator_key: plain("node.operator_key", window, cx),
        }
    }
}

/// How long a freshly opened account session is waited for before the page
/// says it did not load and offers a way out.
const SESSION_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// The wait for a freshly opened account session.
enum SessionWait {
    /// Not waiting.
    Idle,
    /// Waiting; the task ends the wait after [`SESSION_WAIT`].
    Loading { _timer: gpui_kit::Task<()> },
    /// The bound passed (or the session reported a failure) without data.
    Failed,
}

/// The entry page view.
pub struct EntryPage {
    store: Entity<StoreHandle>,
    root: Entity<IntentRoot>,
    launcher: Entity<DaemonLauncher>,
    sink: EventSink,
    inputs: Inputs,
    path: AccountPath,
    /// The full restore flow (verify, review, install, result), shared with
    /// Settings · Backup; it needs no account.
    full_restore: Entity<BackupPanel>,
    /// Account creation with a recovery phrase, shown in place of the
    /// account forms while `ceremony_open`.
    ceremony: Entity<CeremonyPanel>,
    ceremony_open: bool,
    /// Phone -> Desktop device-pairing joiner flow, shown in place of the
    /// account forms while `pairing_join_open`.
    pairing_join: Entity<PairingJoinPanel>,
    pairing_join_open: bool,
    /// Recovering an account from its recovery phrase, shown in place of
    /// the account forms while `recovery_open`. Opened only by the user's
    /// own action on an account.
    recovery: Entity<RecoveryPanel>,
    recovery_open: bool,
    /// The confirmation of removing the lock page's exhausted account.
    remove_dialog: Option<remove::RemoveDialog>,
    remove_focus: gpui_kit::FocusHandle,
    /// What the lock page tells after a recovery's code answer.
    lock_notice: Option<remove::LockNotice>,
    /// The node step's "Technical details" disclosure is open.
    node_details: bool,
    /// The daemon step's "Technical details" disclosure is open.
    daemon_details: bool,
    /// The session-failed page's "Technical details" disclosure is open.
    session_details: bool,
    /// The operator key field under the node's technical details is open.
    node_operator: bool,
    /// A card of a node whose key changed was cancelled: it stays hidden
    /// until the next lookup.
    changed_dismissed: bool,
    /// The node address last looked up, to say when it is trusted already.
    node_looked_up: Option<String>,
    /// The name of an account just removed from this device.
    removed_notice: Option<gpui_kit::SharedString>,
    /// The held account the user picked on the account picker; its lock
    /// page is shown until the user goes back to the picker.
    lock_choice: Option<AccountId>,
    /// The user asked to add another account from the picker, a lock page
    /// or the account switcher.
    adding_account: bool,
    /// The pick or the add request was made over an open account (from the
    /// account switcher or the session-failed page): "Back" returns to it.
    over_open: bool,
    /// The person accounts that were open when the user asked for another
    /// account: the request ends once one opens that was not.
    open_at_request: std::collections::BTreeSet<AccountId>,
    node: Option<NodeId>,
    review_nodes: bool,
    submitted: Option<AccountId>,
    /// The account the lock page unlocks, the generation of its app lock, and
    /// the store's failure count when that pair was first seen: only an unlock
    /// refusal after it is shown on the lock page.
    lock_mark: Option<(AccountId, u64, u64)>,
    /// The last app lock wait the window saw on the lock page, and when.
    code_clock: std::rc::Rc<std::cell::Cell<Option<(u64, std::time::Instant)>>>,
    /// Whether a refresh for the lock page countdown is already scheduled.
    code_ticking: std::rc::Rc<std::cell::Cell<bool>>,
    /// Whether the user began typing a new code after the last refusal: the
    /// refusal line is no longer shown then (the daemon's state is kept).
    code_edited: bool,
    /// The wait line a screen reader was already given: the countdown is
    /// announced once, not on each tick.
    wait_announced: std::rc::Rc<std::cell::RefCell<Option<&'static str>>>,
    /// The store's failure count when a node was last looked up; a node
    /// lookup failure after it is shown under the add-node form.
    node_lookup: Option<u64>,
    /// Where the wait for a freshly opened account session is (see
    /// [`EntryPage::awaits_session`]).
    session_wait: SessionWait,
    /// `Some(cover)` while the window is held by the app lock: the lock view
    /// (`false`) or the blank cover (`true`) replaces the steps. Set by the
    /// shell, which decides the page.
    lock_view: Option<bool>,
    _subscriptions: Vec<Subscription>,
}

impl EntryPage {
    /// An entry page reading `store`, emitting through `root`, and
    /// offering to start a local daemon through `launcher`.
    pub fn new(
        store: Entity<StoreHandle>,
        root: Entity<IntentRoot>,
        launcher: Entity<DaemonLauncher>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let inputs = Inputs::new(window, cx);
        let full_restore =
            cx.new(|cx| BackupPanel::standalone(store.clone(), root.clone(), window, cx));
        let ceremony = cx.new(|cx| CeremonyPanel::new(store.clone(), root.clone(), window, cx));
        let pairing_join =
            cx.new(|cx| PairingJoinPanel::new(store.clone(), root.clone(), window, cx));
        let recovery = cx.new(|cx| RecoveryPanel::new(store.clone(), root.clone(), window, cx));
        let subscriptions = vec![
            cx.observe(&full_restore, |_, _, cx| cx.notify()),
            cx.observe(&ceremony, |_, _, cx| cx.notify()),
            cx.observe(&pairing_join, |_, _, cx| cx.notify()),
            cx.observe(&recovery, |_, _, cx| cx.notify()),
            cx.subscribe_in(
                &full_restore,
                window,
                |this, _, event: &crate::settings::backup::BackupEvent, window, cx| match event {
                    crate::settings::backup::BackupEvent::RecoverNetworking(account) => {
                        this.open_recovery(account.clone(), window, cx);
                    }
                    crate::settings::backup::BackupEvent::Unlock(account) => {
                        if this.store.read(cx).has_stored_credential(account) {
                            this.store.update(cx, |handle, _| {
                                handle.prefer_account(account.clone());
                            });
                            cx.notify();
                        } else {
                            this.choose_account(account.clone(), window, cx);
                        }
                    }
                },
            ),
            cx.subscribe_in(&recovery, window, |this, panel, event: &RecoveryEvent, window, cx| {
                match event {
                    RecoveryEvent::Closed => {
                        this.recovery_open = false;
                        cx.notify();
                    }
                    RecoveryEvent::Code(failure) => {
                        // On the lock page the daemon's state (read again by
                        // the bridge) decides what shows next: the lock form
                        // with its countdown, or the exhausted page.
                        if this.lock_view == Some(false) {
                            this.lock_notice = match failure {
                                CeremonyFailure::CodeWait => {
                                    Some(remove::LockNotice::PhraseAccepted)
                                }
                                CeremonyFailure::WrongCode => Some(remove::LockNotice::WrongCode),
                                _ => None,
                            };
                            panel.update(cx, |panel, cx| panel.close(window, cx));
                        }
                    }
                }
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    return;
                }
                // The lock page keeps nothing open under a window that lost
                // focus: the removal dialog closes, and a recovery that is
                // not finished is cancelled and its inputs cleared.
                this.close_remove(cx);
                if this.lock_view == Some(false) && this.recovery_open {
                    let keeps = this.recovery.read(cx).shows_result(cx);
                    if !keeps {
                        this.recovery.update(cx, |panel, cx| panel.cancel_for_close(window, cx));
                        this.recovery.update(cx, |panel, cx| panel.close(window, cx));
                    }
                }
            }),
            cx.subscribe(&ceremony, |this, _, event: &CeremonyEvent, cx| {
                let CeremonyEvent::Closed = event;
                this.ceremony_open = false;
                cx.notify();
            }),
            cx.subscribe(&pairing_join, |this, _, event: &PairingJoinEvent, cx| {
                let PairingJoinEvent::Closed = event;
                this.pairing_join_open = false;
                if this.path == AccountPath::Link {
                    this.path = AccountPath::Create;
                }
                cx.notify();
            }),
            cx.subscribe_in(&store, window, |this, _, event: &StoreEvent, window, cx| {
                if let StoreEvent::Changed(changes) = event
                    && changes.touches_status()
                {
                    this.submitted = None;
                    cx.notify();
                }
                // The lock page draws the daemon's refusals, waits and
                // exhaustion, and the session-failed page the accounts it
                // offers a way to: any change of the store redraws them.
                if matches!(event, StoreEvent::Changed(_))
                    && (this.lock_view.is_some() || this.session_failed(cx))
                {
                    cx.notify();
                }
                this.sync_session_wait(cx);
                // A request of the account switcher (lead decision 10.17).
                let request = this.store.update(cx, |handle, _| handle.take_accounts_request());
                if let Some(request) = request {
                    this.request(request, window, cx);
                }
                this.sync_picker(cx);
                this.sync_lock_mark(window, cx);
                this.sync_remove(cx);
                this.sync_node_url(window, cx);
            }),
            cx.observe(&root, |_, _, cx| cx.notify()),
            cx.observe(&launcher, |_, _, cx| cx.notify()),
            cx.subscribe_in(&inputs.passphrase, window, |this, _, event, window, cx| {
                match event {
                    InputEvent::PressEnter { .. } => this.unlock(window, cx),
                    // Typing a new code clears the line of the last refusal;
                    // emptying the field after a submit does not.
                    InputEvent::Change => {
                        let typed = !this.inputs.passphrase.read(cx).value().is_empty();
                        if typed && !this.code_edited {
                            this.code_edited = true;
                            cx.notify();
                        }
                    }
                    _ => {}
                }
            }),
            cx.subscribe_in(&inputs.node_url, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.add_node(window, cx);
                }
            }),
            // The typed operator key is compared with the node's key as it
            // changes, so the page can say when it does not match.
            cx.subscribe_in(&inputs.operator_key, window, |_, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        // Closing the window lets the daemon go of a running ceremony or
        // recovery at once (it also does when the connection drops). A
        // window has one such handler, so one here serves both panels.
        let (closing_ceremony, closing_pairing_join, closing_recovery) =
            (ceremony.downgrade(), pairing_join.downgrade(), recovery.downgrade());
        window.on_window_should_close(cx, move |window, cx| {
            closing_ceremony.update(cx, |panel, cx| panel.cancel_for_close(window, cx)).ok();
            closing_pairing_join.update(cx, |panel, cx| panel.cancel_for_close(window, cx)).ok();
            closing_recovery.update(cx, |panel, cx| panel.cancel_for_close(window, cx)).ok();
            true
        });
        Self {
            sink: IntentRoot::sink(&root).scoped(Scope::Panel("entry".into())),
            store,
            root,
            launcher,
            inputs,
            path: AccountPath::Create,
            full_restore,
            ceremony,
            ceremony_open: false,
            pairing_join,
            pairing_join_open: false,
            recovery,
            recovery_open: false,
            remove_dialog: None,
            remove_focus: cx.focus_handle(),
            lock_notice: None,
            removed_notice: None,
            lock_choice: None,
            adding_account: false,
            over_open: false,
            open_at_request: std::collections::BTreeSet::new(),
            node_details: false,
            daemon_details: false,
            session_details: false,
            node_operator: false,
            changed_dismissed: false,
            node_looked_up: None,
            node: None,
            review_nodes: false,
            submitted: None,
            lock_mark: None,
            code_clock: std::rc::Rc::default(),
            code_ticking: std::rc::Rc::default(),
            wait_announced: std::rc::Rc::default(),
            code_edited: false,
            node_lookup: None,
            session_wait: SessionWait::Idle,
            lock_view: None,
            _subscriptions: subscriptions,
        }
    }

    /// The unlock passphrase input.
    pub fn passphrase(&self) -> &Entity<InputState> {
        &self.inputs.passphrase
    }

    /// The full restore flow's panel.
    pub fn full_restore(&self) -> &Entity<BackupPanel> {
        &self.full_restore
    }

    /// The account creation with a recovery phrase.
    pub fn ceremony(&self) -> &Entity<CeremonyPanel> {
        &self.ceremony
    }

    /// Whether the ceremony screens are shown instead of the account forms.
    pub fn ceremony_open(&self) -> bool {
        self.ceremony_open
    }

    /// The Phone -> Desktop device-pairing joiner panel.
    pub fn pairing_join(&self) -> &Entity<PairingJoinPanel> {
        &self.pairing_join
    }

    /// Whether the device-pairing joiner screens are shown instead of the account forms.
    pub fn pairing_join_open(&self) -> bool {
        self.pairing_join_open
    }

    /// The recovery of an account from its recovery phrase.
    pub fn recovery(&self) -> &Entity<RecoveryPanel> {
        &self.recovery
    }

    /// Whether the recovery screens are shown instead of the account forms.
    pub fn recovery_open(&self) -> bool {
        self.recovery_open
    }

    /// Whether the account a recovery just restored is in view (see
    /// [`EntryPage::holds_ceremony`]).
    pub fn holds_recovery(&self, cx: &App) -> bool {
        self.recovery_open && self.recovery.read(cx).shows_result(cx)
    }

    /// Whether the account the ceremony just made is in view: the shell
    /// keeps the entry page (instead of opening the account's workspace)
    /// until the user closes the result, which says whether the account
    /// is connected.
    pub fn holds_ceremony(&self, cx: &App) -> bool {
        self.ceremony_open && self.ceremony.read(cx).shows_result(cx)
    }

    /// Whether the page holds a full restore's result (or its progress) in
    /// view: the shell keeps showing the entry page then, even when the
    /// daemon already reopened the restored account, until the user
    /// closes it.
    pub fn holds_restore(&self, cx: &App) -> bool {
        self.full_restore.read(cx).holds_result(cx)
    }

    /// Whether the restore result is held only until the store's first jobs
    /// listing (the account session that took over is still empty): the
    /// page then stays on the account step, whatever the empty store says.
    pub fn awaits_restore_listing(&self, cx: &App) -> bool {
        self.full_restore.read(cx).awaits_listing(cx)
    }

    /// Whether the installed restore lost its daemon before the session loaded.
    pub(crate) fn restore_session_lost(&self, cx: &App) -> bool {
        self.full_restore.read(cx).installed_session_lost(cx)
    }

    /// Whether the account session that was just opened (an unlock) has
    /// received nothing yet while the daemon itself is reachable: its empty
    /// store would route to the daemon step, which is not where the user
    /// is. The account step shows a neutral loading line until the first
    /// data arrives.
    pub fn awaits_session(&self, cx: &App) -> bool {
        let handle = self.store.read(cx);
        handle.is_live()
            && !handle.daemon_unreachable()
            && matches!(
                page_for(handle.store(), handle.entry_store(), handle.presented_account(), true),
                Page::Entry(EntryStep::Daemon) | Page::Cover
            )
    }

    /// Whether the wait for the account session has run out: the bound
    /// passed, or the session reported a failure, and still no data.
    pub fn session_failed(&self, cx: &App) -> bool {
        self.awaits_session(cx)
            && (matches!(self.session_wait, SessionWait::Failed)
                || !self.store.read(cx).store().failures().is_empty())
    }

    /// Starts counting refusals afresh when the lock page unlocks another
    /// account, or the account's app lock closed again. When the page
    /// changes to another account while it stays a lock page (the cover
    /// taking over an over-open lock page, R4-F3), the code typed for the
    /// previous account and an open recovery of it are cleared, so nothing
    /// typed for one account is sent for another.
    fn sync_lock_mark(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.unlock_target(cx) else {
            self.lock_mark = None;
            return;
        };
        let rebound = self.lock_mark.as_ref().is_some_and(|(id, _, _)| *id != target);
        let handle = self.store.read(cx);
        let store = handle.entry_store();
        let generation = store.app_lock(&target).map_or(0, |lock| lock.generation);
        if self.lock_mark.as_ref().is_none_or(|(id, seen, _)| *id != target || *seen != generation)
        {
            self.lock_mark = Some((target, generation, store.failures_total()));
        }
        if rebound {
            self.inputs.passphrase.update(cx, |input, cx| input.set_value("", window, cx));
            self.lock_notice = None;
            if self.recovery_open && !self.recovery.read(cx).shows_result(cx) {
                self.recovery.update(cx, |panel, cx| panel.cancel_for_close(window, cx));
                self.recovery_open = false;
            }
            cx.notify();
        }
    }

    /// Starts or ends the bounded wait as the store's state changes.
    fn sync_session_wait(&mut self, cx: &mut Context<Self>) {
        if !self.awaits_session(cx) {
            self.session_wait = SessionWait::Idle;
            return;
        }
        if matches!(self.session_wait, SessionWait::Idle) {
            self.session_wait = SessionWait::Loading {
                _timer: cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(SESSION_WAIT).await;
                    let _ = this.update(cx, |this, cx| {
                        if matches!(this.session_wait, SessionWait::Loading { .. }) {
                            this.session_wait = SessionWait::Failed;
                            cx.notify();
                        }
                    });
                }),
            };
        }
    }

    /// Opens the account session again and waits for it anew.
    pub fn retry_session(&mut self, cx: &mut Context<Self>) {
        self.session_wait = SessionWait::Idle;
        self.store.update(cx, |handle, cx| handle.reload_active_session(cx));
        self.sync_session_wait(cx);
        cx.notify();
    }

    /// Every masked secret input, for tests that check secrets are cleared.
    pub fn secret_inputs(&self) -> [&Entity<InputState>; 1] {
        [&self.inputs.passphrase]
    }

    /// The step shown: the store's step, or the node step while the user
    /// reviews nodes from the account step.
    pub fn step(&self, cx: &App) -> EntryStep {
        // Early account readiness leaves cached account rows while a restore
        // listing is held. The daemon's loss still routes entry to its controls.
        if self.restore_session_lost(cx) {
            return EntryStep::Daemon;
        }
        // A restore waiting for the session that took over to list its
        // jobs: that session's store is empty, so its own step would be an
        // earlier one (the daemon step). Likewise an active device-pairing
        // join stays on the account step while the daemon is reachable.
        if self.awaits_restore_listing(cx)
            || self.awaits_session(cx)
            || (self.pairing_join_open && !self.store.read(cx).daemon_unreachable())
        {
            return EntryStep::Account;
        }
        let handle = self.store.read(cx);
        match page_for(
            handle.store(),
            handle.entry_store(),
            handle.presented_account(),
            handle.is_live(),
        ) {
            Page::Entry(EntryStep::Account) if self.review_nodes && !self.has_account(cx) => {
                EntryStep::Node
            }
            Page::Entry(step) => step,
            Page::Workspace | Page::Lock | Page::Cover => EntryStep::Account,
        }
    }

    fn has_account(&self, cx: &App) -> bool {
        self.store.read(cx).store().accounts().next().is_some()
    }
}

impl Render for EntryPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.lock_view {
            Some(cover) => self.render_lock(cover, window, cx).into_any_element(),
            None => self.render_entry(window, cx).into_any_element(),
        }
    }
}

impl EntryPage {
    /// Sets the lock view the shell asks for (see `lock_view`). Whenever the
    /// view changes (the lock lifted, the cover came up, the lock page was
    /// left) the lock page's unsubmitted code is cleared, and an open recovery
    /// is cancelled and cleared (its phrase inputs emptied, the daemon's
    /// ceremony cancelled), so the next lock opens at its code form. The one
    /// exception: a recovery that already restored the account keeps its
    /// result in view when the lock lifts, so the recovered account is shown.
    pub fn set_lock_view(
        &mut self,
        lock_view: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.inputs.passphrase.update(cx, |input, cx| input.set_value("", window, cx));
        self.close_remove(cx);
        self.lock_notice = None;
        let keeps_result =
            lock_view.is_none() && self.recovery_open && self.recovery.read(cx).shows_result(cx);
        if self.recovery_open && !keeps_result {
            self.recovery.update(cx, |panel, cx| panel.cancel_for_close(window, cx));
            self.recovery_open = false;
        }
        if self.pairing_join_open {
            self.pairing_join.update(cx, |panel, cx| panel.cancel_for_close(window, cx));
            self.pairing_join_open = false;
        }
        self.lock_view = lock_view;
        cx.notify();
    }

    /// The steps of the entry page.
    fn render_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let step = self.step(cx);
        let selected = match step {
            EntryStep::Daemon => 0,
            EntryStep::Node => 1,
            EntryStep::Account => 2,
        };
        let adding = self.adding_account && step == EntryStep::Account;
        // A page that failed to load an account is not part of setting up:
        // no stepper there either.
        // The recovered account's result is no part of setting up either:
        // the page is titled for the recovery, with no stepper or setup text.
        let recovered = self.holds_recovery(cx);
        let auto_unlocking = self.store.read(cx).is_auto_unlocking();
        let setting_up = !adding && !self.session_failed(cx) && !recovered && !auto_unlocking;
        let content = match step {
            EntryStep::Daemon => self.render_daemon(cx).into_any_element(),
            EntryStep::Node => self.render_node_step(cx).into_any_element(),
            EntryStep::Account => self.render_account_step(window, cx).into_any_element(),
        };
        let root = self.root.read(cx);
        // The footer (and its rule) only while a confirmation is open.
        let strip = (root.host() == ConfirmHost::Entry && root.confirm_strip().read(cx).is_open())
            .then(|| root.confirm_strip().clone());
        let scroll = div().id("entry").test_support().flex_1().min_h_0().overflow_y_scroll().child(
            v_flex()
                .mx_auto()
                .w_full()
                .max_w(rems(656.0 / 15.0))
                .gap(space(6.))
                .px(space(6.))
                // The shell already keeps the 52 px drag region above (macOS).
                .pb(space(12.))
                // Design A01: the product name, then the page title in the
                // page size over a one-line description.
                .child({
                    let palette = ramflux_desktop_navigation::palette(cx);
                    v_flex()
                        .id("entry-header")
                        .test_support()
                        .gap(space(4.))
                        .child(
                            div()
                                .text_size(rems(palette.size_title / 15.0))
                                .font_semibold()
                                .child(tr("app.name")),
                        )
                        // The brand signature (design A01, `RF / Signature`).
                        .child(
                            gpui_kit::svg()
                                .path(crate::assets::SIGNATURE)
                                .w(rems(160.0 / 15.0))
                                .h(rems(40.0 / 15.0))
                                .text_color(palette.text),
                        )
                        .child(
                            div().text_size(rems(palette.size_page / 15.0)).font_semibold().child(
                                tr(if adding {
                                    "entry.accounts.add"
                                } else if recovered {
                                    "recovery.intro.title"
                                } else {
                                    "entry.title"
                                }),
                            ),
                        )
                        .when(!adding && !recovered, |header| {
                            header.child(
                                div()
                                    .text_size(rems(palette.size_secondary / 15.0))
                                    .text_color(palette.secondary)
                                    .child(tr("entry.subtitle")),
                            )
                        })
                })
                // Design A01: the three steps as chips, the current one filled.
                // Adding another account next to existing ones has done the
                // first two already: no stepper then (P1-16).
                .when(setting_up, |column| {
                    column.child({
                        let palette = ramflux_desktop_navigation::palette(cx);
                        h_flex()
                            .id("entry-steps")
                            .test_support()
                            .role(gpui_kit::Role::List)
                            .gap(space(2.))
                            .children(
                                ["entry.step.daemon", "entry.step.node", "entry.step.account"]
                                    .into_iter()
                                    .enumerate()
                                    .map(|(ix, key)| {
                                        let current = ix == selected;
                                        let label = tr_args(
                                            "entry.step.numbered",
                                            &[
                                                ("number", &(ix + 1).to_string()),
                                                ("step", tr(key).as_ref()),
                                            ],
                                        );
                                        div()
                                            .id(gpui_kit::SharedString::from(format!(
                                                "entry-step-{ix}"
                                            )))
                                            .role(gpui_kit::Role::ListItem)
                                            .aria_label(label.clone())
                                            .aria_selected(current)
                                            .test_support()
                                            .px(space(3.))
                                            .py(rems(6.0 / 15.0))
                                            .rounded(rems(palette.radius_button / 15.0))
                                            .border_1()
                                            .text_size(rems(palette.size_button / 15.0))
                                            .font_medium()
                                            .when(current, |chip| {
                                                chip.bg(palette.primary)
                                                    .border_color(palette.primary)
                                                    .text_color(palette.on_primary)
                                            })
                                            .when(!current, |chip| {
                                                chip.border_color(palette.text)
                                                    .text_color(palette.text)
                                            })
                                            .child(label)
                                    }),
                            )
                    })
                })
                .child(content),
        );
        // The confirm strip stays in view at the foot of the page. It is a
        // footer that reserves its own height (it never shrinks), separated
        // by a rule, so the scrolling content ends above it and is never
        // drawn underneath.
        // The window commands the title bar used to carry (settings and the
        // theme), quietly at the top right: entry has no rail.
        let commands = h_flex()
            .id("entry-commands")
            .test_support()
            .absolute()
            .top(rems(12.0 / 15.0))
            .inset_end(rems(16.0 / 15.0))
            .gap(space(1.))
            .child(
                gpui_kit::component::button::Button::new("entry-settings")
                    .ghost()
                    .small()
                    .icon(gpui_kit::component::IconName::Settings)
                    .accessibility_label(tr("status.settings"))
                    .tooltip(tr("status.settings"))
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(crate::actions::OpenSettings), cx)
                    }),
            )
            .child(
                gpui_kit::component::button::Button::new("entry-theme")
                    .ghost()
                    .small()
                    .icon(if cx.theme().is_dark() {
                        gpui_kit::component::IconName::Sun
                    } else {
                        gpui_kit::component::IconName::Moon
                    })
                    .accessibility_label(tr("status.toggle_theme"))
                    .tooltip(tr("status.toggle_theme"))
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(crate::actions::ToggleTheme), cx)
                    }),
            );
        v_flex()
            .relative()
            .size_full()
            .bg(cx.theme().background)
            .child(scroll)
            .child(commands)
            .children(strip.map(|strip| {
                div()
                    .id("entry-confirm-footer")
                    .test_support()
                    .flex_shrink_0()
                    .w_full()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().background)
                    .child(div().mx_auto().w_full().max_w(rems(38.)).pb(space(3.)).child(strip))
            }))
    }
}
