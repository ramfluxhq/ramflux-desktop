// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The application layer: [`StoreHandle`], the single writer.
//!
//! `StoreHandle` owns one [`AccountSession`] (store plus source) per account
//! and a GPUI timer task that advances every session in real time. After a
//! batch of envelopes is applied it emits [`StoreEvent::Changed`] with the
//! merged [`ChangeSet`]; each view subscribes and notifies itself only when
//! its own area changed. Views read the active store through
//! [`StoreHandle::store`] and never mutate it.
//!
//! In live mode ([`StoreHandle::attach_live`]) a daemon session (the entry
//! page's store: daemon status, nodes, accounts) runs beside one session per
//! unlocked account; sessions appear when the daemon reports an account
//! unlocked and disappear when it reports it locked. See `live`.

mod agent_sync;
mod auto_unlock;
mod call_audio;
mod changes;
mod clock;
mod inspector;
mod live;
mod names;
mod resume_hold;
mod session;

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use gpui_kit::{Context, EventEmitter, Task};
use ramflux_desktop_core::{
    AccountId, AppLockPhase, AttentionItem, CallState, ContextId, Intent, IntentKind, LockState,
    MomentId, Store, SurfaceId, Timestamp, selectors,
};
#[cfg(feature = "demo")]
use ramflux_desktop_test::{Scenario, load_fixture};

pub use call_audio::{
    CallAudio, CallAudioView, CallQuality, DeviceAudio, LiveCall, LiveStatus, NO_AUDIO,
    quality_from_stats,
};
pub use changes::ChangeSet;
pub use inspector::{INSPECTOR_CAP, Inspector, InspectorEntry, UiOutcome};
pub use names::{
    effect_label, event_name, format_path, format_scope, intent_kind_name, intent_name,
    ui_event_name,
};
pub use session::{AccountSession, Applied, DispatchOutcome, SessionSerial, audit_label};

/// Interval of the clock task.
pub const TICK: Duration = Duration::from_millis(50);

/// Account slot used for scenarios that declare no account.
pub const LOCAL_ACCOUNT: &str = "local";

static EMPTY_STORE: LazyLock<Store> = LazyLock::new(Store::new);

/// Emitted after the store handle changed state.
#[derive(Debug, Clone)]
pub enum StoreEvent {
    /// The active account's store (or clock) changed.
    Changed(Rc<ChangeSet>),
    /// A background account's store changed (attention counts only).
    BackgroundChanged(AccountId),
    /// The inspector log grew without a store change.
    Inspected,
    /// The current call's audio changed (started, failed, muted).
    CallAudio,
    /// The focused conversation in the active account changed.
    FocusChanged(Option<ContextId>),
}

/// One "needs me" item in any account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountAttention {
    /// Account whose store holds the moment.
    pub account: AccountId,
    /// The attention item.
    pub item: AttentionItem,
}

/// The session a confirmation was raised on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionBinding {
    /// The rendered account at raise time; `None` when the daemon session
    /// decided it.
    account: Option<AccountId>,
    serial: SessionSerial,
}

/// Why a binding no longer holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingLost {
    /// Another account (or none) is rendered.
    AccountChanged,
    /// The same account is rendered by another session instance.
    SessionReplaced,
    /// No session takes intents any more.
    SessionClosed,
    /// The account is locked while it is still rendered.
    Locked,
}

/// How long a card waits for the card freed for it before it is tried anyway.
const CARD_WAIT_MS: u64 = 5_000;

/// A card the runtime would not open or resume for a limit, waiting for
/// another card to free a slot; it is tried again once.
#[derive(Debug)]
struct CardWait {
    account: AccountId,
    hit: session::CardLimitHit,
    /// The card asked to make room (the account, the card, and whether it
    /// is disposed rather than suspended), if there was one.
    victim: Option<(AccountId, SurfaceId, bool)>,
    waited_ms: u64,
}

/// An incoming ringing call across any unlocked session (active or background).
pub struct IncomingRingingCall<'a> {
    /// The account receiving the call (`None` for single-store daemon/scenario views).
    pub account: Option<&'a AccountId>,
    /// Display label of the receiving account when it is a background account.
    pub account_label: Option<String>,
    /// The store holding the call and its peer metadata.
    pub store: &'a Store,
    /// The earliest ringing call.
    pub call: &'a ramflux_desktop_core::Call,
    /// Whether this call belongs to a background (non-active) unlocked account.
    pub is_background: bool,
    /// Additional ringing calls across all unlocked sessions.
    pub more: usize,
}

/// Owns every account session and is the only path to the store and source.
pub struct StoreHandle {
    /// Whether the active account was locked at the last publish (a lock
    /// makes its cards forget their sessions).
    cards_locked: bool,
    /// The resumed cards of the whole process, counted across accounts.
    card_budget: ramflux_desktop_core::ResumedBudget,
    /// Restores whose install outcome is unknown, shared by every store.
    install_marks: ramflux_desktop_core::InstallMarks,
    /// Cards waiting for another card to free a slot before they are tried
    /// again, once.
    card_waits: Vec<CardWait>,
    /// Accounts whose app lock the window waits for after it came back to
    /// the front, with the number of foreground reports not answered yet:
    /// their content stays covered until the daemon has answered the latest
    /// one (an answer to an older report, or any other app lock change,
    /// does not release it) or has closed the lock.
    resume_hold: resume_hold::ResumeHold,
    /// The presented account on a live daemon ("P" of lead decision 10.17):
    /// the person account the window shows. It follows the rendered account,
    /// except that it stays on an account while that account's app lock holds
    /// it (core's hard app lock closes the session and the rendered account
    /// moves on; the cover stays bound to P). Memory only.
    presented: Option<AccountId>,
    /// An account the user just unlocked or asked to open: it becomes the
    /// rendered and presented account as soon as its session exists (see
    /// [`crate::route::next_presentation`]).
    prefer: Option<AccountId>,
    /// The daemon store's failure count when `prefer` was set: an unlock
    /// failure after it ends the preference.
    prefer_failures: u64,
    /// A request of the account switcher for the entry page (lead decision
    /// 10.17, rows 3 and 4), taken by the entry page.
    accounts_request: Option<crate::route::AccountsRequest>,
    sessions: BTreeMap<AccountId, AccountSession>,
    /// Bounded reload attempts for account sessions wedged in `Locked` by a
    /// transient `AccountNotOpen` race while the daemon still lists them open.
    wedged_reloads: BTreeMap<AccountId, u8>,
    /// Pending short timers scheduled to recover wedged account sessions.
    wedged_reload_tasks: BTreeMap<AccountId, Task<()>>,
    /// The serial the next installed session gets (never reused).
    next_serial: u64,
    active: Option<AccountId>,
    inspector: Inspector,
    clock: Option<Task<()>>,
    completion_task: Option<Task<()>>,
    last_tick: Option<Instant>,
    clock_enabled: bool,
    render_visible: bool,
    clock_generation: u64,
    logical_clock: Option<Task<()>>,
    logical_due: Option<Timestamp>,
    wall_clock: bool,
    live: Option<live::LiveLink>,
    /// The daemon session's connection as last announced (a status change
    /// of the daemon is announced even while an account session is shown).
    daemon_status: Option<ramflux_desktop_core::SourceStatus>,
    call_audio: Option<Rc<dyn CallAudio>>,
    call: Option<call_audio::CallLink>,
    ringer: Option<Box<dyn std::any::Any>>,
    ringing: bool,
    /// The periodic agent reads of a live store (see [`agent_sync`]).
    agent_sync: agent_sync::AgentSync,
    /// Fallback in-memory credential store outside live mode.
    fallback_credentials: ramflux_desktop_sdk::local::CredentialStore,
    /// Accounts explicitly locked during this run (for example via "Lock now").
    manual_locked: BTreeSet<AccountId>,
    /// Accounts whose startup auto-unlock failed or was refused this run.
    auto_unlock_failed: BTreeSet<AccountId>,
    /// Accounts confirmed to have no stored credential this run.
    auto_unlock_missing: BTreeSet<AccountId>,
    /// Active background startup auto-unlock state machine.
    auto_unlock: auto_unlock::AutoUnlockState,
    /// Suppresses startup auto-unlock while an entry overlay is open.
    auto_unlock_suppressed: bool,
    /// Accounts currently running a background credential presence probe.
    credential_probes: BTreeSet<AccountId>,
    /// Inline Settings -> Account App Lock code setup state.
    app_lock_setup: Option<auto_unlock::AppLockSetup>,
    /// Pending `ConfigureAppLock { enabled: true }` awaiting `RotatePassphrase`.
    pending_app_lock_enable: Option<auto_unlock::PendingAppLockEnable>,
    /// Approval IDs optimistically dismissed on Frame 0 when the user clicks Allow / Deny.
    optimistic_decided_approvals: BTreeSet<String>,
}

impl EventEmitter<StoreEvent> for StoreHandle {}

impl Default for StoreHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl StoreHandle {
    /// Creates a handle with no account and a stopped clock.
    pub fn new() -> Self {
        Self {
            cards_locked: false,
            card_budget: ramflux_desktop_core::ResumedBudget::new(),
            install_marks: ramflux_desktop_core::InstallMarks::in_memory(),
            card_waits: Vec::new(),
            resume_hold: resume_hold::ResumeHold::default(),
            presented: None,
            prefer: None,
            prefer_failures: 0,
            accounts_request: None,
            sessions: BTreeMap::new(),
            wedged_reloads: BTreeMap::new(),
            wedged_reload_tasks: BTreeMap::new(),
            next_serial: 1,
            active: None,
            inspector: Inspector::default(),
            clock: None,
            completion_task: None,
            last_tick: None,
            clock_enabled: false,
            render_visible: true,
            clock_generation: 0,
            logical_clock: None,
            logical_due: None,
            wall_clock: false,
            live: None,
            daemon_status: None,
            call_audio: None,
            call: None,
            ringer: None,
            ringing: false,
            agent_sync: agent_sync::AgentSync::default(),
            fallback_credentials: ramflux_desktop_sdk::local::CredentialStore::in_memory(),
            manual_locked: BTreeSet::new(),
            auto_unlock_failed: BTreeSet::new(),
            auto_unlock_missing: BTreeSet::new(),
            auto_unlock: auto_unlock::AutoUnlockState::Idle,
            auto_unlock_suppressed: false,
            credential_probes: BTreeSet::new(),
            app_lock_setup: None,
            pending_app_lock_enable: None,
            optimistic_decided_approvals: BTreeSet::new(),
        }
    }

    /// Uses `marks` for the restores whose install outcome is unknown: every
    /// store of the process, the daemon's and each account's, shares it.
    /// Call before the daemon is attached.
    pub fn set_install_marks(&mut self, marks: ramflux_desktop_core::InstallMarks) {
        self.install_marks = marks;
        for session in self.sessions.values_mut() {
            session.share_install_marks(self.install_marks.clone());
        }
        if let Some(link) = self.live.as_mut() {
            link.daemon_mut().share_install_marks(self.install_marks.clone());
        }
    }

    /// Anchors scenarios loaded from now on to the wall clock: offset 0 is
    /// the moment of loading, so moment times are real local times. Tests and
    /// reference screenshots keep the fixture epoch for determinism.
    pub fn set_wall_clock_anchor(&mut self, enabled: bool) {
        self.wall_clock = enabled;
    }

    #[cfg(feature = "demo")]
    fn new_session(&self, scenario: &Scenario) -> AccountSession {
        let mut session = if self.wall_clock {
            AccountSession::with_epoch(scenario, wall_clock_now())
        } else {
            AccountSession::new(scenario)
        };
        session.share_card_budget(self.card_budget.clone());
        session
    }

    /// Plays `scenario` as the active account and its companions as
    /// background accounts. Every other session is dropped: a scenario is a
    /// whole world.
    #[cfg(feature = "demo")]
    pub fn load_scenario(&mut self, scenario: &Scenario, cx: &mut Context<Self>) {
        let account = scenario_account(scenario);
        self.live = None;
        self.completion_task = None;
        self.sessions.clear();
        let session = self.new_session(scenario);
        self.install_session(account.clone(), session);
        for companion in &scenario.companions {
            if let Ok(other) = load_fixture(&companion.scenario) {
                let session = self.new_session(&other);
                self.install_session(companion.account_id.clone(), session);
            }
        }
        self.active = Some(account);
        self.reset_auto_unlock_state();
        self.inspector.clear();
        self.emit_reset(cx);
    }

    /// Adds `scenario` as a background account under `account`.
    #[cfg(feature = "demo")]
    pub fn add_background_account(
        &mut self,
        account: AccountId,
        scenario: &Scenario,
        cx: &mut Context<Self>,
    ) {
        let session = self.new_session(scenario);
        self.install_session(account.clone(), session);
        if self.active.is_none() {
            self.active = Some(account);
            self.emit_reset(cx);
        }
    }

    /// A serial no session of this handle has had.
    fn mint_serial(&mut self) -> SessionSerial {
        let serial = SessionSerial(self.next_serial);
        self.next_serial = self.next_serial.saturating_add(1);
        serial
    }

    /// Installs `session` as `id`'s, with a fresh serial. Every account
    /// session enters the handle here.
    fn install_session(&mut self, id: AccountId, mut session: AccountSession) {
        session.set_serial(self.mint_serial());
        session.share_install_marks(self.install_marks.clone());
        self.sessions.insert(id, session);
    }

    /// The binding of the session intents are decided on now (see
    /// [`StoreHandle::session`]); `None` when there is none.
    pub fn binding(&self) -> Option<SessionBinding> {
        self.session().map(|session| SessionBinding {
            account: self.active.clone(),
            serial: session.serial(),
        })
    }

    /// Whether `binding` no longer names the session intents would go to
    /// now, and why. This is the one test of whether a confirmation raised
    /// on a session may still be confirmed there.
    pub fn binding_lost(&self, binding: &SessionBinding) -> Option<BindingLost> {
        if self.active.as_ref() != binding.account.as_ref() {
            return Some(BindingLost::AccountChanged);
        }
        let Some(session) = self.session() else {
            return Some(BindingLost::SessionClosed);
        };
        if session.serial() != binding.serial {
            return Some(BindingLost::SessionReplaced);
        }
        if let Some(account) = &binding.account {
            // A missing account record is not a loss (a scenario may lack
            // one); removal and sign-out close the session instead.
            let entry = self.entry_store();
            let locked = entry.app_locked(account)
                || entry.account(account).is_some_and(|a| a.lock_state != LockState::Unlocked);
            if locked {
                return Some(BindingLost::Locked);
            }
        }
        None
    }

    /// Dispatches `intent` on the session `binding` names, or nowhere: when
    /// the binding no longer holds nothing is decided or submitted. The test
    /// and the dispatch run in one call, so no switch falls between them.
    pub fn dispatch_bound(
        &mut self,
        intent: Intent,
        binding: &SessionBinding,
        cx: &mut Context<Self>,
    ) -> DispatchOutcome {
        if self.binding_lost(binding).is_some() {
            return DispatchOutcome::SessionChanged;
        }
        self.dispatch_decided(intent, cx)
    }

    /// Switches the rendered account. Switching keeps every store; nothing
    /// reloads. An account the daemon's app lock holds is never switched to:
    /// it is met on its own lock page (lead decision 10.17).
    pub fn set_active_account(&mut self, account: &AccountId, cx: &mut Context<Self>) {
        // Never to a held account, and never away from a held P (the cover
        // offers nothing else; a request that reaches here anyway is refused).
        let presented = if self.live.is_some() { self.presented.as_ref() } else { None };
        if !crate::route::may_switch(self.entry_store(), presented, account) {
            return;
        }
        if self.sessions.contains_key(account) && self.active.as_ref() != Some(account) {
            // Tear down video transport and disable local camera on any
            // backgrounded account before switching away.
            if let Some(link) = self.call.as_mut().filter(|l| &l.account != account) {
                link.video_transport = None;
                link.video_requested = false;
                let old_account = link.account.clone();
                if let Some(old_session) = self.sessions.get_mut(&old_account)
                    && let Some(call_id) = selectors::current_call(old_session.store())
                        .filter(|c| c.local_video_enabled)
                        .map(|c| c.id.clone())
                {
                    let _ = old_session.dispatch(Intent::human(
                        ramflux_desktop_core::IntentKind::SetCallVideo { call_id, enabled: false },
                    ));
                }
            }
            self.active = Some(account.clone());
            if self.live.is_some() {
                self.presented = Some(account.clone());
            }
            self.emit_reset(cx);
        }
    }

    /// The presented account ("P" of lead decision 10.17): on a live daemon
    /// the one kept by [`StoreHandle::reconcile_live`], else the rendered
    /// account (a scenario keeps every session).
    pub fn presented_account(&self) -> Option<&AccountId> {
        if self.live.is_some() { self.presented.as_ref() } else { self.active.as_ref() }
    }

    /// The account the user just unlocked: it is rendered and presented as
    /// soon as the daemon opens it, unless the daemon refuses the unlock or
    /// the lock page is left first ([`StoreHandle::forget_preference`]).
    pub fn prefer_account(&mut self, account: AccountId) {
        self.prefer_failures =
            self.live.as_ref().map_or(0, |link| link.daemon().store().failures_total());
        self.prefer = Some(account);
    }

    /// The lock page the preference was typed on is gone (Back, another
    /// account picked or requested, the cover taking over): nothing the
    /// daemon opens later moves the window for it (R4-M1).
    pub fn forget_preference(&mut self) {
        self.prefer = None;
    }

    /// Asks the entry page for a lock page, the picker or the add paths from
    /// the account switcher (lead decision 10.17, row 3).
    pub fn request_accounts(
        &mut self,
        request: crate::route::AccountsRequest,
        cx: &mut Context<Self>,
    ) {
        self.accounts_request = Some(request);
        cx.emit(StoreEvent::Inspected);
    }

    /// The pending request of the account switcher, once.
    pub fn take_accounts_request(&mut self) -> Option<crate::route::AccountsRequest> {
        self.accounts_request.take()
    }

    /// Every account slot, ordered by id.
    pub fn accounts(&self) -> impl Iterator<Item = &AccountId> {
        self.sessions.keys()
    }

    /// The rendered account.
    pub fn active_account(&self) -> Option<&AccountId> {
        self.active.as_ref()
    }

    /// The rendered account's session; in live mode with no account
    /// rendered, the daemon session.
    pub fn session(&self) -> Option<&AccountSession> {
        self.active
            .as_ref()
            .and_then(|id| self.sessions.get(id))
            .or_else(|| self.live.as_ref().map(live::LiveLink::daemon))
    }

    /// The rendered session's scenario-playing source, if it has one (see
    /// [`AccountSession::mock_mut`]).
    #[cfg(feature = "demo")]
    pub fn mock_mut(&mut self) -> Option<&mut ramflux_desktop_test::MockSource> {
        let id = self.active.clone();
        match id {
            Some(id) => self.sessions.get_mut(&id)?.mock_mut(),
            None => None,
        }
    }

    /// The live daemon's own store (what the daemon scope knows, also while
    /// an account session is shown).
    pub fn daemon_store(&self) -> Option<&Store> {
        self.live.as_ref().map(|link| link.daemon().store())
    }

    /// Whether the live daemon's own session reports the daemon as not
    /// reachable (`false` without a live daemon).
    pub fn daemon_unreachable(&self) -> bool {
        self.live.as_ref().is_some_and(|link| {
            link.daemon().store().source_status()
                == ramflux_desktop_core::SourceStatus::Disconnected
        })
    }

    /// The source status the title bar shows. An account session that has
    /// received nothing yet (it just opened) is `Disconnected` only because
    /// it has not reported; the daemon's own session says whether the
    /// daemon is there, so that one is shown until the account has data.
    pub fn shown_source_status(&self) -> ramflux_desktop_core::SourceStatus {
        let own = self.store().source_status();
        let silent =
            self.store().accounts().next().is_none() && self.store().contexts().next().is_none();
        if own == ramflux_desktop_core::SourceStatus::Disconnected
            && self.active.is_some()
            && silent
            && let Some(daemon) = self.daemon_store()
        {
            return daemon.source_status();
        }
        own
    }

    /// Whether a live daemon feeds the handle.
    pub fn is_live(&self) -> bool {
        self.live.is_some()
    }

    /// The conversation currently focused in the active account, if any.
    pub fn focused_context(&self) -> Option<&ContextId> {
        self.session().and_then(AccountSession::focused_context)
    }

    /// Tells the rendered account's source which context the user looks at;
    /// what that conversation shows as a system notification is taken back.
    pub fn focus(&mut self, context: Option<&ContextId>, cx: &mut Context<Self>) {
        let changed = self.focused_context() != context;
        if let Some(session) = self.active_session_mut() {
            session.focus(context);
        }
        if let (Some(account), Some(context)) = (self.active.clone(), context) {
            crate::notify::withdraw_conversation(&account, context, cx);
        }
        if changed {
            cx.emit(StoreEvent::FocusChanged(context.cloned()));
        }
    }

    /// Asks the rendered account's source for message bodies a view shows
    /// but the store's body cache no longer holds.
    pub fn request_bodies(&mut self, moments: &[MomentId]) {
        if let Some(session) = self.active_session_mut() {
            session.request_bodies(moments);
        }
    }

    /// Asks the rendered account's source for the history older than what
    /// a view shows of `context`.
    pub fn request_older(&mut self, context: &ContextId) {
        if let Some(session) = self.active_session_mut() {
            session.request_older(context);
        }
    }

    /// The rendered account's store; an empty store before any account exists.
    pub fn store(&self) -> &Store {
        self.session().map_or(&EMPTY_STORE, AccountSession::store)
    }

    /// The store the entry page's ceremonies (creating an account with a
    /// recovery phrase, recovering one) read and are decided against: the
    /// daemon's own on a live daemon, also once the account a ceremony
    /// opened has a session of its own and is rendered (its store knows
    /// nothing of the ceremony that opened it); else the rendered store.
    pub fn entry_store(&self) -> &Store {
        self.daemon_store().unwrap_or_else(|| self.store())
    }

    /// Number of "needs me" moments in an account's store.
    pub fn needs_me_count(&self, account: &AccountId) -> usize {
        self.sessions.get(account).map_or(0, |s| selectors::attention(s.store()).len())
    }

    /// The store of one account's own session (never another account's).
    pub fn account_store(&self, account: &AccountId) -> Option<&Store> {
        self.sessions.get(account).map(AccountSession::store)
    }

    /// Display label of an account slot: the account record's label in its
    /// own store, or `None` while the slot has no account record yet.
    pub fn account_label(&self, account: &AccountId) -> Option<String> {
        self.sessions
            .get(account)
            .and_then(|s| s.store().account(account).or_else(|| s.store().accounts().next()))
            .map(|a| a.label.clone())
    }

    /// Every "needs me" item across accounts: the active account first, then
    /// the others in id order; oldest first within an account.
    pub fn attention_across_accounts(&self) -> Vec<AccountAttention> {
        let active = self.active.iter();
        let others = self.sessions.keys().filter(|id| Some(*id) != self.active.as_ref());
        active
            .chain(others)
            .filter_map(|account| self.sessions.get(account).map(|s| (account, s)))
            .flat_map(|(account, session)| {
                selectors::attention(session.store())
                    .into_iter()
                    .map(|item| AccountAttention { account: account.clone(), item })
            })
            .collect()
    }

    /// Collects newly sent bus metadata when the inspector opens or refreshes.
    pub fn refresh_bus_trace(&mut self, cx: &mut Context<Self>) {
        if let Some(socket) = self.live_socket().map(std::path::PathBuf::from)
            && self.inspector.collect_bus_trace(&socket)
        {
            cx.emit(StoreEvent::Inspected);
            cx.notify();
        }
    }

    /// The inspector log.
    pub fn inspector(&self) -> &Inspector {
        &self.inspector
    }

    /// Appends an inspector entry recorded by a view or the root.
    pub fn record(&mut self, entry: InspectorEntry, cx: &mut Context<Self>) {
        self.inspector.push(entry);
        cx.emit(StoreEvent::Inspected);
    }

    /// Installs the audio calls use (the computer's devices in the
    /// application, a stand-in in tests). Without it calls show but carry
    /// no audio.
    pub fn set_call_audio(&mut self, audio: Rc<dyn CallAudio>) {
        self.call_audio = Some(audio);
    }

    /// The current call's audio, while a call is answered.
    pub fn call_audio(&self) -> Option<CallAudioView> {
        self.call.as_ref().map(call_audio::CallLink::view)
    }

    /// The incoming ringing call to show in the workspace card across all
    /// unlocked sessions (preferring the active account, then falling back to
    /// background unlocked accounts so they never ghost-ring silently).
    /// Returns `None` while any unlocked session already has an active/outgoing call.
    pub fn incoming_ringing_call(&self) -> Option<IncomingRingingCall<'_>> {
        if self.sessions.is_empty() {
            let store = self.store();
            if selectors::current_call(store).is_some() {
                return None;
            }
            let ringing = selectors::ringing_calls(store);
            let call = ringing.first().copied()?;
            return Some(IncomingRingingCall {
                account: None,
                account_label: None,
                store,
                call,
                is_background: false,
                more: ringing.len().saturating_sub(1),
            });
        }
        let entry = self.entry_store();
        let is_session_unlocked = |id: &AccountId, sess: &AccountSession| {
            !entry.app_locked(id)
                && !sess.store().app_locked(id)
                && entry.account(id).is_none_or(|a| a.lock_state == LockState::Unlocked)
        };
        let any_current = self.sessions.iter().any(|(id, sess)| {
            is_session_unlocked(id, sess) && selectors::current_call(sess.store()).is_some()
        });
        if any_current {
            return None;
        }
        let mut total = 0_usize;
        let mut active_pick: Option<(&AccountId, &Store, &ramflux_desktop_core::Call)> = None;
        let mut bg_pick: Option<(&AccountId, &Store, &ramflux_desktop_core::Call)> = None;
        for (id, sess) in &self.sessions {
            if !is_session_unlocked(id, sess) {
                continue;
            }
            let ringing = selectors::ringing_calls(sess.store());
            total = total.saturating_add(ringing.len());
            if let Some(&call) = ringing.first() {
                if self.active.as_ref() == Some(id) {
                    active_pick = Some((id, sess.store(), call));
                } else if bg_pick.is_none_or(|(_, _, cur)| {
                    (call.started_at, &call.id) < (cur.started_at, &cur.id)
                }) {
                    bg_pick = Some((id, sess.store(), call));
                }
            }
        }
        let (account, store, call, is_background) = match (active_pick, bg_pick) {
            (Some((id, store, call)), _) => (id, store, call, false),
            (None, Some((id, store, call))) => (id, store, call, true),
            (None, None) => return None,
        };
        let account_label = is_background.then(|| {
            entry
                .account(account)
                .or_else(|| store.account(account))
                .map(|a| a.label.trim())
                .filter(|label| !label.is_empty())
                .unwrap_or_else(|| account.as_str())
                .to_owned()
        });
        Some(IncomingRingingCall {
            account: Some(account),
            account_label,
            store,
            call,
            is_background,
            more: total.saturating_sub(1),
        })
    }

    /// Mutes or unmutes the current call's microphone.
    pub fn set_call_muted(&mut self, muted: bool, cx: &mut Context<Self>) {
        if let Some(link) = self.call.as_mut() {
            link.set_muted(muted);
            cx.emit(StoreEvent::CallAudio);
        }
    }

    /// Marks whether camera permission is currently denied for the active call.
    pub fn set_call_camera_blocked(&mut self, blocked: bool, cx: &mut Context<Self>) {
        if let Some(link) = self.call.as_mut()
            && link.camera_blocked != blocked
        {
            link.camera_blocked = blocked;
            cx.emit(StoreEvent::CallAudio);
        }
    }

    /// Makes the audio follow the calls: the ring tone while a call rings
    /// in the rendered account, the media engine while a call is under way.
    /// A call's audio stays with its account while another one is shown
    /// (its keys start once: stopping it would end its audio for good).
    fn drive_calls(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        let audio = self.call_audio.clone();
        // Media completions may belong to the account whose call continues
        // while another account is rendered. Drain stale answers too.
        for (account, session) in &mut self.sessions {
            while let Some((id, answer)) = session.take_call_transport() {
                if let Some(link) =
                    self.call.as_mut().filter(|l| l.call_id == id && &l.account == account)
                {
                    link.transport(answer, audio.as_ref());
                    changed = true;
                }
            }
            while let Some((id, answer)) = session.take_call_video_transport() {
                if let Some(link) =
                    self.call.as_mut().filter(|l| l.call_id == id && &l.account == account)
                {
                    match answer {
                        Ok(transport) => {
                            link.video_transport = Some(transport);
                            link.camera_blocked = false;
                        }
                        Err(reason) => {
                            link.video_transport = None;
                            link.camera_blocked = call_audio::is_camera_permission_error(&reason);
                        }
                    }
                    changed = true;
                }
            }
        }
        let account =
            self.call.as_ref().map(|link| link.account.clone()).or_else(|| self.active.clone());
        let entry_locked = account.as_ref().is_some_and(|id| {
            let entry = self.entry_store();
            entry.app_locked(id)
                || entry.account(id).is_some_and(|a| a.lock_state != LockState::Unlocked)
        });
        let session = account.as_ref().and_then(|id| self.sessions.get_mut(id));
        if let Some((account, session)) = account.zip(session) {
            let locked = entry_locked || session.store().app_locked(&account);
            let is_active_account = self.active.as_ref() == Some(&account);
            let (answered, active, video_ready) = selectors::current_call(session.store())
                .filter(|c| matches!(c.state, CallState::Connecting | CallState::Active))
                .map_or((None, false, false), |c| {
                    let active = c.state == CallState::Active;
                    let video_ready = active
                        && !locked
                        && is_active_account
                        && c.video_negotiated
                        && (c.local_video_enabled || c.peer_video_enabled)
                        && session.store().offers_call_video_transport();
                    (Some(c.id.clone()), active, video_ready)
                });
            let linked = self.call.as_ref().map(|l| (&l.account, &l.call_id));
            if answered.as_ref().map(|id| (&account, id)) != linked {
                self.call = answered.map(|id| call_audio::CallLink::new(account.clone(), id));
                changed = true;
            }
            // Immediately tear down video transport whenever the account is locked
            // or backgrounded (voice continues uninterrupted on account switch).
            if let Some(link) = self.call.as_mut()
                && (locked || !is_active_account)
                && (link.video_transport.is_some() || link.video_requested || link.camera_blocked)
            {
                link.video_transport = None;
                link.video_requested = false;
                link.camera_blocked = false;
                changed = true;
            }
            // Open the daemon PCM transport once the call is active.
            if let Some(link) = self.call.as_mut().filter(|link| active && !link.requested) {
                link.requested = true;
                session.request_call_transport(&link.call_id);
                changed = true;
            }
            // Open the daemon H.264 AVCC video transport once the call is active,
            // unlocked, on the active account, video-negotiated, supported by the
            // daemon, and either side has video enabled.
            if let Some(link) =
                self.call.as_mut().filter(|link| video_ready && !link.video_requested)
            {
                link.video_requested = true;
                session.request_call_video_transport(&link.call_id);
                changed = true;
            }
        } else {
            changed |= self.call.take().is_some();
        }
        // Scan all unlocked sessions (active and background) for incoming ringing
        // calls so background unlocked accounts ring too, while suppressing the
        // ringtone whenever any unlocked account already has a call under way.
        let entry = self.entry_store();
        let is_session_unlocked = |id: &AccountId, sess: &AccountSession| {
            !entry.app_locked(id)
                && !sess.store().app_locked(id)
                && entry.account(id).is_none_or(|a| a.lock_state == LockState::Unlocked)
        };
        let any_current = self.sessions.iter().any(|(id, sess)| {
            is_session_unlocked(id, sess) && selectors::current_call(sess.store()).is_some()
        });
        let ringing = !any_current
            && self.sessions.iter().any(|(id, sess)| {
                is_session_unlocked(id, sess) && !selectors::ringing_calls(sess.store()).is_empty()
            });
        if ringing != self.ringing {
            self.ringing = ringing;
            self.ringer = if ringing { audio.as_ref().and_then(|a| a.ring()) } else { None };
        }
        if changed {
            cx.emit(StoreEvent::CallAudio);
        }
    }

    /// Moves every unpaused session's clock forward by `ms`.
    pub fn advance(&mut self, ms: u64, cx: &mut Context<Self>) {
        let active = self.active.clone();
        let mut background = Vec::new();
        let mut foreground = None;
        let mut arrivals = Vec::new();
        for (account, session) in &mut self.sessions {
            let applied = session.advance(ms);
            let announced = &applied.changes.domain().announced;
            let calls = &applied.changes.domain().calls;
            if !announced.is_empty() || !calls.is_empty() {
                let arrived = crate::notify::incoming::Arrivals {
                    announced: announced.clone(),
                    calls: calls.clone(),
                };
                arrivals.push((account.clone(), arrived));
            }
            if Some(account) == active.as_ref() {
                foreground = Some(applied);
            } else if !applied.changes.is_domain_empty() {
                background.push(account.clone());
            }
        }
        if let Some(applied) = foreground {
            let succeeded = applied.changes.domain().succeeded_methods.clone();
            self.publish(applied, cx);
            self.check_pending_app_lock_enable(&succeeded, cx);
        }
        for account in background {
            cx.emit(StoreEvent::BackgroundChanged(account));
        }
        self.advance_live(ms, cx);
        // Notifications are decided only now, once the daemon session's
        // changes of this wake (app locks, accounts, the resume hold) are
        // applied: a lock and a message arriving together never notify, and
        // what a locked or closed account shows is taken back before the
        // window renders the lock.
        crate::notify::incoming::wake(self, &arrivals, cx);
        self.coordinate_cards(ms);
        self.drive_calls(cx);
        self.refresh_clocks(cx);
    }

    /// Frees a card for the ones the runtime would not take for a limit, and
    /// tries them again once. The runtime's resident-card cap is per daemon
    /// process, so the card to suspend is the least recently used resumed
    /// card of any account; the sessions-per-account cap frees the least
    /// recently used held card of that account.
    fn coordinate_cards(&mut self, ms: u64) {
        let mut hits = Vec::new();
        for (account, session) in &mut self.sessions {
            for hit in session.take_card_limits() {
                hits.push((account.clone(), hit));
            }
        }
        for (account, hit) in hits {
            let victim = match hit.limit {
                ramflux_desktop_core::CardLimit::Account => self
                    .sessions
                    .get(&account)
                    .and_then(|session| session.card_lru_open(&hit.surface))
                    .map(|card| (account.clone(), card, true)),
                ramflux_desktop_core::CardLimit::Process => self
                    .sessions
                    .iter()
                    .filter_map(|(id, session)| {
                        let keep = (id == &account).then_some(&hit.surface);
                        session.card_lru_resumed(keep).map(|(card, used)| (used, id, card))
                    })
                    .min_by_key(|(used, _, _)| *used)
                    .map(|(_, id, card)| (id.clone(), card, false)),
            };
            if let Some((owner, card, dispose)) = &victim
                && let Some(session) = self.sessions.get_mut(owner)
            {
                let records = if *dispose {
                    session.card_dispose_one(card)
                } else {
                    session.card_suspend_one(card)
                };
                for record in records {
                    self.inspector.push(record);
                }
            }
            self.card_waits.push(CardWait { account, hit, victim, waited_ms: 0 });
        }
        let waits = std::mem::take(&mut self.card_waits);
        for mut wait in waits {
            wait.waited_ms = wait.waited_ms.saturating_add(ms);
            let freed = match &wait.victim {
                None => true,
                Some((owner, card, dispose)) => self.sessions.get(owner).is_none_or(|session| {
                    if *dispose { !session.card_held(card) } else { !session.card_resumed(card) }
                }),
            };
            if !freed && wait.waited_ms < CARD_WAIT_MS {
                self.card_waits.push(wait);
                continue;
            }
            if let Some(session) = self.sessions.get_mut(&wait.account) {
                for record in session.card_retry(&wait.hit) {
                    self.inspector.push(record);
                }
            }
        }
    }

    /// Whether the active session's clock is frozen.
    pub fn is_paused(&self) -> bool {
        self.session().is_some_and(AccountSession::is_paused)
    }

    /// Freezes or unfreezes the active session's clock.
    pub fn set_paused(&mut self, paused: bool, cx: &mut Context<Self>) {
        if let Some(session) = self.active_session_mut() {
            session.set_paused(paused);
            let mut changes = ChangeSet::default();
            changes.mark_clock();
            cx.emit(StoreEvent::Changed(Rc::new(changes)));
        }
    }

    /// Applies exactly the next scheduled envelope of the active session.
    #[cfg(feature = "demo")]
    pub fn step(&mut self, cx: &mut Context<Self>) {
        if let Some(applied) = self.active_session_mut().map(AccountSession::step) {
            self.publish(applied, cx);
        }
    }

    /// Resets the active store and replays its scenario up to `ms`.
    #[cfg(feature = "demo")]
    pub fn seek(&mut self, ms: u64, cx: &mut Context<Self>) {
        if let Some(applied) = self.active_session_mut().map(|s| s.seek(ms)) {
            self.publish(applied, cx);
        }
    }

    /// Runs policy for `intent` against the active store and submits the
    /// resulting effects to the active source.
    pub fn dispatch(&mut self, intent: Intent, cx: &mut Context<Self>) -> DispatchOutcome {
        self.dispatch_decided(intent, cx)
    }

    /// Suspends every card session: the window went away for a while, or the
    /// app locked. The runtime drops its VMs and keeps the drafts.
    pub fn card_suspend_all(&mut self, cx: &mut Context<Self>) {
        self.dispatch(Intent::human(IntentKind::CardSuspendAll), cx);
    }

    /// Resumes the most recently used cards, when the app is unlocked.
    pub fn card_resume_all(&mut self, cx: &mut Context<Self>) {
        let locked = self
            .active
            .as_ref()
            .and_then(|id| self.session().map(|s| s.store().app_locked(id)))
            .unwrap_or(false);
        if !locked {
            self.dispatch(Intent::human(IntentKind::CardResumeAll), cx);
        }
    }

    /// Releases the sessions of cards that are no longer in the loaded
    /// window (`visible`), once each.
    pub fn card_retain(&mut self, visible: &BTreeSet<SurfaceId>, cx: &mut Context<Self>) {
        // Decoded pictures of cards that are gone (disposed, forgotten) are released.
        let keep: BTreeSet<String> =
            self.sessions.values().flat_map(AccountSession::card_image_paths).collect();
        crate::moments::card::images::retain(cx, &keep);
        let stale: Vec<(MomentId, SurfaceId)> = match self.session() {
            Some(session) if !session.is_live() => return,
            Some(session) => session
                .cards_held()
                .into_iter()
                .filter(|card| !visible.contains(card) && !session.card_disposing(card))
                .filter_map(|card| session.card_moment(&card).map(|moment| (moment, card)))
                .collect(),
            None => return,
        };
        for (moment_id, surface_id) in stale {
            self.dispatch(Intent::human(IntentKind::CardDispose { moment_id, surface_id }), cx);
        }
    }

    /// Brings a card on screen up to date: its session is opened once, or
    /// presented again in `locale` and `dark` when the runtime shows another
    /// presentation. Nothing is sent when neither applies.
    pub fn card_on_screen(
        &mut self,
        moment: &MomentId,
        surface: &SurfaceId,
        locale: &str,
        dark: bool,
        cx: &mut Context<Self>,
    ) {
        // A demo (mock) session answers cards from the fixture trees; a surface
        // without one is refused and shows its fallback text.
        // The images a card shows are read once, beside its own session.
        if let Some(records) = self.active_session_mut().map(|s| s.card_load_images(surface)) {
            for record in records {
                self.inspector.push(record);
            }
        }
        let kind = match self.session() {
            Some(session) if session.card_open_pending(surface) => IntentKind::CardOpen {
                moment_id: moment.clone(),
                surface_id: surface.clone(),
                locale: locale.to_owned(),
                dark,
            },
            Some(session) if session.card_presentation_stale(surface, locale, dark) => {
                IntentKind::CardPresent {
                    moment_id: moment.clone(),
                    surface_id: surface.clone(),
                    locale: locale.to_owned(),
                    dark,
                }
            }
            _ => return,
        };
        self.dispatch(Intent::human(kind), cx);
    }

    /// Whether `approval_id` has already been optimistically dismissed in this session.
    pub fn is_approval_optimistically_decided(&self, approval_id: &str) -> bool {
        self.optimistic_decided_approvals.contains(approval_id)
    }

    pub(super) fn mark_optimistic_approval_decided(
        &mut self,
        approval_id: String,
        cx: &mut Context<Self>,
    ) {
        if self.optimistic_decided_approvals.insert(approval_id) {
            let mut set = ChangeSet::default();
            set.merge(ramflux_desktop_core::Changes {
                agents: true,
                ..ramflux_desktop_core::Changes::default()
            });
            cx.emit(StoreEvent::Changed(Rc::new(set)));
        }
    }

    fn dispatch_decided(&mut self, intent: Intent, cx: &mut Context<Self>) -> DispatchOutcome {
        let approval_id = match &intent.kind {
            IntentKind::AgentApprovalDecide { approval_id, .. } => Some(approval_id.clone()),
            _ => None,
        };
        if self.live.is_some() {
            return self.dispatch_live(intent, cx);
        }
        let Some(session) = self.active_session_mut() else {
            return DispatchOutcome::NoAccount;
        };
        let (outcome, records) = session.dispatch(intent);
        for record in records {
            self.inspector.push(record);
        }
        if matches!(outcome, DispatchOutcome::Submitted(_))
            && let Some(approval_id) = approval_id
        {
            self.mark_optimistic_approval_decided(approval_id, cx);
        }
        cx.emit(StoreEvent::Inspected);
        outcome
    }

    /// The recovery phrase the source handed out for the running creation
    /// ceremony, once. The entry page's ceremony runs in the daemon scope
    /// (no account is open); the caller owns the phrase and must drop it
    /// when the user hides it.
    pub fn take_recovery_phrase(&mut self) -> Option<ramflux_desktop_core::RecoveryPhrase> {
        // A live daemon's ceremonies run in the daemon's own session, also
        // once the account they open has a session of its own.
        if let Some(link) = self.live.as_mut() {
            return link.take_daemon_recovery_phrase();
        }
        self.active_session_mut()?.take_recovery_phrase()
    }

    fn active_session_mut(&mut self) -> Option<&mut AccountSession> {
        let id = self.active.clone()?;
        self.sessions.get_mut(&id)
    }

    /// Covers the content of `accounts` until the daemon answers the
    /// foreground report about to be sent for each of them.
    pub fn hold_for_resume(&mut self, accounts: Vec<AccountId>, cx: &mut Context<Self>) {
        if accounts.is_empty() {
            return;
        }
        for account in accounts {
            self.resume_hold.hold(account);
        }
        // What a held account (with its lock on) shows goes at once, not at
        // the next wake.
        crate::notify::sweep_now(self, cx);
        self.emit_reset(cx);
    }

    /// Takes back one hold of `accounts` whose foreground report was never
    /// sent (the window went to the background again before it settled).
    pub fn cancel_resume_hold(&mut self, accounts: &[AccountId], cx: &mut Context<Self>) {
        let mut released = false;
        for account in accounts {
            released |= self.resume_hold.answered(account, 1);
        }
        if released {
            self.emit_reset(cx);
        }
    }

    /// Whether an account's app lock is still awaited after a resume.
    pub fn resume_held(&self) -> bool {
        !self.resume_hold.is_empty()
    }

    /// Whether `account`'s app lock is still awaited after a resume.
    pub fn resume_holds(&self, account: &AccountId) -> bool {
        self.resume_hold.holds(account)
    }

    /// Releases the resume hold of an account when the daemon answered its
    /// latest foreground report, or when its app lock is closed (the lock
    /// page covers it, and nothing is left to wait for). Any other change
    /// naming the account leaves the hold in place.
    fn release_resume_hold(&mut self, changes: &ChangeSet) {
        let domain = changes.domain();
        for (account, phase) in &domain.lifecycle_phases {
            self.resume_hold.reported(account, *phase);
        }
        // Another client's unlock leaves the account open with no deadline
        // while this window is in the background: it is reported again.
        let unarmed: Vec<AccountId> = domain
            .app_locks
            .iter()
            .filter(|id| {
                self.entry_store().app_lock(id).is_some_and(|lock| {
                    lock.state == ramflux_desktop_core::AppLockState::Unlocked && !lock.armed
                })
            })
            .cloned()
            .collect();
        for account in &unarmed {
            self.resume_hold.unarmed(account);
        }
        if self.resume_hold.is_empty() {
            return;
        }
        for (account, answers) in &domain.foreground_answers {
            self.resume_hold.answered(account, *answers);
        }
        let closed: Vec<AccountId> = domain
            .app_locks
            .iter()
            .filter(|id| self.resume_hold.holds(id) && self.entry_store().app_locked(id))
            .cloned()
            .collect();
        for account in closed {
            self.resume_hold.closed(&account);
        }
    }

    /// The phase of the window the daemon last answered for `account`.
    pub fn reported_phase(&self, account: &AccountId) -> Option<AppLockPhase> {
        self.resume_hold.phase(account)
    }

    /// Forgets the phases of accounts that are no longer reported.
    pub fn retain_reported(&mut self, accounts: &[AccountId]) {
        self.resume_hold.retain_phases(accounts);
    }

    /// Whether the daemon's connection is up (only then does it have an app
    /// lock to report to).
    pub fn daemon_connected(&self) -> bool {
        self.daemon_store().is_some_and(|store| {
            store.source_status() == ramflux_desktop_core::SourceStatus::Connected
        })
    }

    fn publish(&mut self, applied: Applied, cx: &mut Context<Self>) {
        // A locked app holds no card session: they are suspended with the lock
        // and resumed when it opens.
        let locked = self
            .active
            .as_ref()
            .and_then(|id| self.session().map(|s| s.store().app_locked(id)))
            .unwrap_or(false);
        if locked != self.cards_locked {
            self.cards_locked = locked;
            // The daemon drops an account's card sessions when its lock
            // closes: the handles are forgotten here without a call, and
            // unlocking resumes nothing (a card opens on the next interaction).
            if locked && let Some(session) = self.active_session_mut() {
                session.forget_cards();
            }
        }
        if applied.changes.is_empty() && applied.records.is_empty() && applied.open_urls.is_empty()
        {
            return;
        }
        for record in applied.records {
            self.inspector.push(record);
        }
        // A link the host confirmed opens in the system browser now, and only
        // now: the runtime's `opened` answer came after the sheet's Open.
        for url in &applied.open_urls {
            // Checked again right before the platform opener sees it.
            if ramflux_desktop_core::https_host(url).is_some() {
                cx.open_url(url);
            }
        }
        cx.emit(StoreEvent::Changed(Rc::new(applied.changes)));
    }

    fn emit_reset(&mut self, cx: &mut Context<Self>) {
        self.optimistic_decided_approvals.clear();
        self.refresh_clocks(cx);
        let mut changes = ChangeSet::reset();
        changes.mark_clock();
        cx.emit(StoreEvent::Changed(Rc::new(changes)));
    }
}

/// The current wall-clock time, for anchoring live playback.
pub(crate) fn wall_clock_now() -> Timestamp {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    Timestamp(i64::try_from(millis).unwrap_or(i64::MAX))
}

/// The account a mock scenario plays: the first account it declares, or the
/// [`LOCAL_ACCOUNT`] slot.
#[cfg(feature = "demo")]
pub fn scenario_account(scenario: &Scenario) -> AccountId {
    let timeline = scenario.timeline.iter().map(|(_, event)| event);
    let responses = scenario.responses.iter().flat_map(|rule| rule.emit.iter().map(|(_, e)| e));
    timeline
        .chain(responses)
        .find_map(|event| match event {
            ramflux_desktop_core::DomainEvent::AccountUpdated(account) => Some(account.id.clone()),
            _ => None,
        })
        .unwrap_or_else(|| AccountId::new(LOCAL_ACCOUNT))
}

#[cfg(test)]
mod tests {
    use ramflux_desktop_test::load_fixture;

    use super::*;

    #[test]
    fn scenarios_map_to_their_declared_account() {
        let s01 = load_fixture("s01_first_launch").expect("s01");
        assert_eq!(scenario_account(&s01), AccountId::new("a-main"));
        let s02 = load_fixture("s02_daily").expect("s02");
        assert_eq!(scenario_account(&s02), AccountId::new(LOCAL_ACCOUNT));
        let s09 = load_fixture("s09_multi_account_day").expect("s09");
        assert_eq!(scenario_account(&s09), AccountId::new("a-personal"));
    }
}
