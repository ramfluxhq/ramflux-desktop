// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Live mode: the store handle on a real daemon through the SDK source.
//!
//! The daemon session's store is the truth about accounts: an account it
//! reports unlocked gets a session of its own (fed by that account's
//! source) and becomes the rendered account when none is; an account it no
//! longer reports unlocked loses its session (its store, and with it every
//! cached message, is dropped). Intents are decided against the rendered
//! store; lock (and every entry intent while no account is rendered) is
//! performed by the daemon session, everything else by the account's.

use gpui_kit::Context;
use ramflux_desktop_core::{AccountId, AccountKind, Intent, IntentKind, LockState, methods};
use ramflux_desktop_sdk::{DaemonStop, SdkHub};

use super::{
    AccountSession, DispatchOutcome, InspectorEntry, StoreEvent, StoreHandle, effect_label,
};

/// Label of the daemon session (shown by the developer panel).
pub const DAEMON_SESSION: &str = "rfd";

/// The hub and the daemon session.
pub(super) struct LiveLink {
    hub: SdkHub,
    daemon: AccountSession,
}

impl LiveLink {
    /// The SDK hub.
    pub(super) fn hub(&self) -> &SdkHub {
        &self.hub
    }

    /// The daemon session.
    pub(super) fn daemon(&self) -> &AccountSession {
        &self.daemon
    }

    pub(super) fn daemon_mut(&mut self) -> &mut AccountSession {
        &mut self.daemon
    }

    /// The recovery phrase the daemon session's source handed out, once.
    pub(super) fn take_daemon_recovery_phrase(
        &mut self,
    ) -> Option<ramflux_desktop_core::RecoveryPhrase> {
        self.daemon.take_recovery_phrase()
    }
}

impl StoreHandle {
    /// Switches to live mode on `hub`: every scenario session is dropped and
    /// the daemon session starts; account sessions follow the daemon.
    pub fn attach_live(&mut self, hub: SdkHub, cx: &mut Context<Self>) {
        let wake = hub.wake();
        self.completion_task = Some(cx.spawn(async move |this, cx| {
            loop {
                wake.notified().await;
                if this.update(cx, |handle, cx| handle.advance(0, cx)).is_err() {
                    break;
                }
            }
        }));
        self.sessions.clear();
        self.wedged_reloads.clear();
        self.wedged_reload_tasks.clear();
        self.active = None;
        // P is chosen afresh on every attach (memory only, lead decision 10.17).
        self.presented = None;
        self.prefer = None;
        self.reset_auto_unlock_state();
        self.inspector.clear();
        let executor = cx.background_executor().clone();
        let mut daemon = AccountSession::live_with_clock(
            DAEMON_SESSION,
            Box::new(hub.daemon_source()),
            move || executor.now(),
        );
        daemon.set_serial(self.mint_serial());
        daemon.share_install_marks(self.install_marks.clone());
        self.live = Some(LiveLink { hub, daemon });
        super::agent_sync::AgentSync::start(self, cx);
        self.emit_reset(cx);
    }

    /// The daemon socket in live mode.
    pub fn live_socket(&self) -> Option<&str> {
        self.live.as_ref().map(|link| link.hub.socket())
    }

    /// Asks the daemon on the live socket to stop gracefully (`daemon.stop`);
    /// `None` when the window plays scenarios. A local application command
    /// of the launcher, not a domain intent.
    pub fn request_daemon_stop(&self) -> Option<DaemonStop> {
        self.live.as_ref().map(|link| link.hub.stop_daemon())
    }

    /// Sends one `device.pair.*` request through the live SDK bridge;
    /// `None` when the window plays scenarios.
    pub fn call_pairing(
        &self,
        request: ramflux_desktop_sdk::bus::BusRequest,
    ) -> Option<ramflux_desktop_sdk::PairingCall> {
        self.live.as_ref().map(|link| link.hub.pairing_call(request))
    }

    /// Sends a `device.pair.join` request with an attended one-shot account code
    /// through the live SDK bridge; `None` when the window plays scenarios.
    pub fn call_pairing_join(
        &self,
        request: ramflux_desktop_sdk::bus::BusRequest,
        account_code: ramflux_desktop_core::SecretInput,
    ) -> Option<ramflux_desktop_sdk::PairingCall> {
        self.live.as_ref().map(|link| link.hub.pairing_join_call(request, account_code))
    }

    /// Asks the live daemon scope to refresh its account and node snapshot right away.
    pub fn refresh_daemon(&self) {
        if let Some(link) = self.live.as_ref() {
            link.hub.refresh_daemon();
        }
    }

    /// Tells the live SDK bridge that the computer woke from sleep so
    /// reconnect backoffs reset immediately and live links are probed.
    pub fn system_woke(&self) {
        if let Some(link) = self.live.as_ref() {
            link.hub.system_woke();
        }
    }

    pub(super) fn advance_live(&mut self, ms: u64, cx: &mut Context<Self>) {
        let Some(link) = self.live.as_mut() else { return };
        let applied = link.daemon.advance(ms);
        let status = link.daemon.store().source_status();
        // The ceremony of an AI participant, the accounts the daemon lists
        // and the credential exports are the daemon session's, also while
        // an account is open (its settings show them).
        let daemon_part = applied.changes.daemon_part();
        let daemon_succeeded = applied.changes.domain().succeeded_methods.clone();
        let refused = self.unlock_refused(&applied.changes);
        if let (Some(part), Some(_)) = (daemon_part, self.active.as_ref()) {
            cx.emit(StoreEvent::Changed(std::rc::Rc::new(part)));
        }
        self.release_resume_hold(&applied.changes);
        // A lost daemon cannot answer: nothing stays covered for it, and what
        // it had is unknown when it returns.
        if status != ramflux_desktop_core::SourceStatus::Connected && self.resume_hold.lost() {
            self.emit_reset(cx);
        }
        if self.active.is_none() {
            self.publish(applied, cx);
        } else if self.daemon_status.is_some_and(|seen| seen != status) {
            // The daemon's connection changed while an account session is
            // shown: routing follows it (an entry page held for a restore
            // lets go when the daemon is gone).
            let changes = ramflux_desktop_core::Changes {
                source_status: true,
                ..ramflux_desktop_core::Changes::default()
            };
            let mut set = super::ChangeSet::default();
            set.merge(changes);
            cx.emit(super::StoreEvent::Changed(std::rc::Rc::new(set)));
        }
        self.daemon_status = Some(status);
        self.check_pending_app_lock_enable(&daemon_succeeded, cx);
        self.reconcile_live(refused, cx);
        self.sync_auto_unlock(cx);
        self.refresh_bus_trace(cx);
    }

    /// Opens the rendered account's session again (a live daemon only): a
    /// fresh source, a fresh snapshot, an empty store until it answers.
    pub fn reload_active_session(&mut self, cx: &mut Context<Self>) {
        let (Some(id), true) = (self.active.clone(), self.live.is_some()) else { return };
        // The old source goes first: it detaches by account, which must not
        // reach the scope the new source attaches. The daemon drops its card
        // sessions with the connection that opened them.
        self.sessions.remove(&id);
        if let Some(link) = self.live.as_ref() {
            let source = link.hub.account_source(id.clone());
            let executor = cx.background_executor().clone();
            let mut session =
                AccountSession::live_with_clock(id.to_string(), Box::new(source), move || {
                    executor.now()
                });
            session.share_card_budget(self.card_budget.clone());
            session.bind_account(id.clone());
            self.install_session(id, session);
        }
        self.emit_reset(cx);
    }

    /// Whether the daemon refused the unlock that set the preference: a typed
    /// refusal of that account's code in `changes`, or an unlock failure
    /// recorded since the preference was set.
    fn unlock_refused(&self, changes: &super::ChangeSet) -> bool {
        let (Some(link), Some(id)) = (self.live.as_ref(), self.prefer.as_ref()) else {
            return false;
        };
        let daemon = link.daemon.store();
        let typed =
            changes.domain().app_lock_codes.contains(id) && daemon.app_lock_refusal(id).is_some();
        typed
            || daemon
                .failures_since(self.prefer_failures)
                .iter()
                .any(|failure| failure.method == methods::ACCOUNT_UNLOCK)
    }

    /// Follows the daemon's accounts: a session per open person account, then
    /// the rendered and presented accounts of lead decision 10.17, decided by
    /// [`crate::route::next_presentation`].
    fn reconcile_live(&mut self, refused: bool, cx: &mut Context<Self>) {
        let Some(link) = self.live.as_ref() else { return };
        let daemon = link.daemon.store();
        let unlocked: Vec<AccountId> = daemon
            .accounts()
            // An AI participant is started by the agent host: the daemon may
            // list it unlocked (it opens the account it just created), but
            // this app never attaches an attended session to it, so it is
            // never in the account switcher and never the rendered account.
            .filter(|a| a.lock_state == LockState::Unlocked && a.kind != AccountKind::HeadlessAi)
            .map(|a| a.id.clone())
            .collect();
        let stale: Vec<AccountId> =
            self.sessions.keys().filter(|id| !unlocked.contains(id)).cloned().collect();
        let fresh: Vec<AccountId> =
            unlocked.iter().filter(|id| !self.sessions.contains_key(*id)).cloned().collect();
        let sessions_changed = !stale.is_empty() || !fresh.is_empty();
        let removed_accounts: Vec<AccountId> =
            stale.iter().filter(|id| daemon.account(id).is_none()).cloned().collect();
        let mut ended_notices = Vec::new();
        for id in stale {
            // The account locked, signed out or was removed: the daemon
            // dropped its card sessions, so nothing is disposed here; the
            // session and its pool go, and the resumed budget is given back.
            if let Some(session) = self.sessions.remove(&id)
                && let Some((ended_id, reason)) = session.store().last_session_ended().cloned()
            {
                ended_notices.push((ended_id, reason));
            }
            self.wedged_reloads.remove(&id);
            self.wedged_reload_tasks.remove(&id);
        }
        let opened: Vec<(AccountId, AccountSession)> = fresh
            .into_iter()
            .map(|id| {
                let source = link.hub.account_source(id.clone());
                let executor = cx.background_executor().clone();
                let mut session =
                    AccountSession::live_with_clock(id.to_string(), Box::new(source), move || {
                        executor.now()
                    });
                session.share_card_budget(self.card_budget.clone());
                session.bind_account(id.clone());
                (id, session)
            })
            .collect();
        if let Some(link) = self.live.as_mut() {
            for (ended_id, reason) in ended_notices {
                link.daemon.record_session_ended(ended_id, reason);
            }
        }
        for id in removed_accounts {
            self.note_account_removed(&id);
        }
        for (id, session) in opened {
            self.install_session(id, session);
        }
        self.schedule_wedged_session_reloads(&unlocked, cx);
        let Some(link) = self.live.as_ref() else { return };
        let was = crate::route::Presentation {
            presented: self.presented.clone(),
            active: self.active.clone(),
            prefer: self.prefer.clone(),
        };
        let open: std::collections::BTreeSet<AccountId> = self.sessions.keys().cloned().collect();
        let next = crate::route::next_presentation(link.daemon.store(), &open, &was, refused);
        let moved = next.presented != was.presented || next.active != was.active;
        self.presented = next.presented;
        self.active = next.active;
        self.prefer = next.prefer;
        if sessions_changed || moved {
            self.emit_reset(cx);
        }
    }

    /// Schedules a bounded reload when an account session landed in `Locked`
    /// (for example from a transient `AccountNotOpen` race right after pairing
    /// or unlock) while the daemon still lists the account as unlocked.
    fn schedule_wedged_session_reloads(&mut self, unlocked: &[AccountId], cx: &mut Context<Self>) {
        const MAX_WEDGED_RELOADS: u8 = 3;
        const WEDGED_RELOAD_DELAY: std::time::Duration = std::time::Duration::from_millis(100);

        let mut recovered = Vec::new();
        let mut to_schedule = Vec::new();
        for id in unlocked {
            let Some(session) = self.sessions.get(id) else { continue };
            match session.store().account(id).map(|a| a.lock_state) {
                Some(LockState::Unlocked) => recovered.push(id.clone()),
                Some(LockState::Locked) => {
                    let attempts = self.wedged_reloads.get(id).copied().unwrap_or(0);
                    if attempts < MAX_WEDGED_RELOADS && !self.wedged_reload_tasks.contains_key(id) {
                        to_schedule.push(id.clone());
                    }
                }
                None => {}
            }
        }
        for id in recovered {
            self.wedged_reloads.remove(&id);
            self.wedged_reload_tasks.remove(&id);
        }
        for id in to_schedule {
            let target = id.clone();
            let task = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(WEDGED_RELOAD_DELAY).await;
                let _ = this.update(cx, |handle, cx| handle.reload_wedged_session(&target, cx));
            });
            self.wedged_reload_tasks.insert(id, task);
        }
    }

    fn reload_wedged_session(&mut self, id: &AccountId, cx: &mut Context<Self>) {
        self.wedged_reload_tasks.remove(id);
        let still_unlocked_on_daemon = self.live.as_ref().is_some_and(|link| {
            link.daemon().store().account(id).is_some_and(|a| {
                a.lock_state == LockState::Unlocked && a.kind != AccountKind::HeadlessAi
            })
        });
        let still_locked_in_session = self.sessions.get(id).is_some_and(|session| {
            session.store().account(id).is_some_and(|a| a.lock_state == LockState::Locked)
        });
        if !still_unlocked_on_daemon || !still_locked_in_session {
            return;
        }
        let attempts = self.wedged_reloads.entry(id.clone()).or_insert(0);
        *attempts = attempts.saturating_add(1);
        self.sessions.remove(id);
        if let Some(link) = self.live.as_ref() {
            let source = link.hub.account_source(id.clone());
            let executor = cx.background_executor().clone();
            let mut session =
                AccountSession::live_with_clock(id.to_string(), Box::new(source), move || {
                    executor.now()
                });
            session.share_card_budget(self.card_budget.clone());
            session.bind_account(id.clone());
            self.install_session(id.clone(), session);
            self.emit_reset(cx);
        }
    }

    pub(super) fn dispatch_live(
        &mut self,
        intent: Intent,
        cx: &mut Context<Self>,
    ) -> DispatchOutcome {
        match &intent.kind {
            IntentKind::LockAccount { account_id } | IntentKind::LockAppNow { account_id } => {
                self.note_manual_lock(account_id);
            }
            IntentKind::RemoveLocalAccount { account } => {
                self.note_account_removed(account);
            }
            IntentKind::UnlinkSelfDevice { .. } => {}
            _ => {}
        }
        // The entry page's ceremonies belong to the daemon's session, also
        // once the account one of them opened is rendered. So do the app lock
        // and the unlock: the daemon's store is where the lock is decided.
        let ceremony = runs_on_daemon(&intent.kind);
        // A card intent is the rendered account's: its session keeps the
        // card's queue of host events and its pool, so it dispatches it.
        if !ceremony && super::session::is_card_intent(&intent.kind) {
            let Some(session) = self.active_session_mut() else {
                return DispatchOutcome::NoAccount;
            };
            let (outcome, records) = session.dispatch(intent);
            for record in records {
                self.inspector.push(record);
            }
            cx.emit(StoreEvent::Inspected);
            return outcome;
        }
        let Some(mut session) = self.session() else { return DispatchOutcome::NoAccount };
        if ceremony && let Some(link) = self.live.as_ref() {
            session = link.daemon();
        }
        // An account whose own session has not loaded yet is known to the
        // daemon's: locking it is decided there (and goes there anyway).
        if let IntentKind::LockAccount { account_id } = &intent.kind
            && session.store().account(account_id).is_none()
            && let Some(link) = self.live.as_ref()
        {
            session = link.daemon();
        }
        // A node known only to the daemon session (for example while a newly
        // paired account's own snapshot is still loading) is decided and run
        // on the daemon session.
        let mut daemon_fallback = false;
        if let IntentKind::SetDefaultNode { node_id } = &intent.kind
            && session.store().node(node_id).is_none()
            && let Some(link) = self.live.as_ref()
            && link.daemon().store().node(node_id).is_some()
        {
            session = link.daemon();
            daemon_fallback = true;
        }
        let approval_id = match &intent.kind {
            IntentKind::AgentApprovalDecide { approval_id, .. } => Some(approval_id.clone()),
            _ => None,
        };
        let mark = super::session::card_mark(&intent.kind);
        let (decided, records) = session.decide(intent);
        if decided.is_ok() {
            session.note_card_mark(mark);
        }
        for record in records {
            self.inspector.push(record);
        }
        let effects = match decided {
            Ok(effects) => effects,
            Err(outcome) => {
                cx.emit(StoreEvent::Inspected);
                return outcome;
            }
        };
        let mut labels = Vec::new();
        for effect in effects {
            let label = effect_label(&effect);
            self.inspector.push(InspectorEntry::Effect { label: label.clone() });
            labels.push(label);
            let to_daemon = ceremony
                || daemon_fallback
                || self.active.is_none()
                || effect.method() == Some(methods::ACCOUNT_LOCK);
            if to_daemon {
                if let Some(link) = self.live.as_mut() {
                    link.daemon.submit(effect);
                }
            } else if let Some(session) = self.active_session_mut() {
                session.submit(effect);
            }
        }
        if let Some(approval_id) = approval_id {
            self.mark_optimistic_approval_decided(approval_id, cx);
        }
        cx.emit(StoreEvent::Inspected);
        DispatchOutcome::Submitted(labels)
    }
}

/// Whether `kind` runs on the daemon scope: the ceremonies, the app lock and
/// the unlock (whose answer, lock state and refusal the daemon's store holds).
fn runs_on_daemon(kind: &IntentKind) -> bool {
    is_ceremony(kind)
        || matches!(
            kind,
            IntentKind::ConfigureAppLock { .. }
                | IntentKind::LockAppNow { .. }
                | IntentKind::AnswerAppLockCode { .. }
                | IntentKind::AppLockLifecycle { .. }
                | IntentKind::Unlock { .. }
                | IntentKind::RemoveLocalAccount { .. }
                | IntentKind::UnlinkSelfDevice { .. }
        )
}

/// Whether `kind` belongs to the creation or recovery ceremony of the entry
/// page (decided against the daemon's accounts and run on the daemon scope,
/// on a connection of its own).
fn is_ceremony(kind: &IntentKind) -> bool {
    matches!(
        kind,
        IntentKind::BeginCeremony { .. }
            | IntentKind::ShowRecoveryPhrase
            | IntentKind::HideRecoveryPhrase
            | IntentKind::ConfirmCeremony { .. }
            | IntentKind::CancelCeremony
            | IntentKind::BeginRecovery { .. }
            | IntentKind::ConfirmRecovery { .. }
            | IntentKind::CancelRecovery
    )
}
