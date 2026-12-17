// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Automatic startup unlock and OS-keychain credential orchestration.
//!
//! When App Lock is off (the default), Desktop keeps a locally generated
//! 6-digit account code in the operating system's secure credential store
//! (`CredentialStore`) and silently unlocks the preferred/first closed account
//! on startup or reconnect without flashing `Page::Lock`.
//!
//! Safety guarantees:
//! - Never auto-unlocks when App Lock is enabled (`lock.enabled`), engaged
//!   (`lock.engaged == Some(true)` or `AppLockState::Locked`), throttled, or
//!   exhausted.
//! - Never auto-unlocks an account the user explicitly locked during this run.
//! - Never loops on unlock failure: records the account as failed (clearing
//!   stale credentials on `AppLockCodeRefusal::Wrong`) and falls back cleanly
//!   to `Page::Lock`.
//! - Never blocks the GPUI main thread with synchronous OS Keychain calls.

use std::collections::BTreeSet;
use std::time::Duration;

use gpui_kit::{Context, Task};
use ramflux_desktop_core::{
    AccountId, AccountKind, AppLockCodeRefusal, AppLockState, Intent, IntentKind, LockState,
    SecretInput, SourceStatus, methods,
};
use ramflux_desktop_sdk::local::{CredentialStore, app_log};

use super::{DispatchOutcome, StoreHandle};
use crate::route::{self, Accounts};

/// Bounded wait for `Fetch::AppLock` before deciding whether to auto-unlock.
const APP_LOCK_WAIT: Duration = Duration::from_secs(2);

/// Bounded wait for `account.unlock` to open the account before falling back.
const UNLOCK_WAIT: Duration = Duration::from_secs(8);

/// Active startup auto-unlock state.
#[derive(Default)]
pub(super) enum AutoUnlockState {
    #[default]
    Idle,
    /// Waiting briefly for `Fetch::AppLock(account_id)` to confirm App Lock is off.
    AwaitingAppLock { account_id: AccountId, _timeout: Task<()> },
    /// Reading the account's saved code from the OS Keychain off the UI thread.
    ReadingCredential { account_id: AccountId, _task: Task<()> },
    /// `account.unlock` has been dispatched; waiting for open or refusal.
    Unlocking { account_id: AccountId, failures_mark: u64, _timeout: Task<()> },
}

/// Inline Settings -> Account flow for choosing a custom 6-digit App Lock code
/// when turning App Lock ON for an account that currently uses a stored code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AppLockSetup {
    pub(super) account_id: AccountId,
    pub(super) timeout_ms: u64,
    pub(super) in_flight: bool,
}

/// Pending `ConfigureAppLock { enabled: true }` waiting for `RotatePassphrase`
/// to finish rotating from the stored Keychain code to the user's chosen code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PendingAppLockEnable {
    pub(super) account_id: AccountId,
    pub(super) timeout_ms: u64,
    pub(super) daemon_failures_mark: u64,
    pub(super) active_failures_mark: u64,
}

impl StoreHandle {
    /// Secure credential store shared with the SDK bridge (or an isolated
    /// in-memory store outside live mode).
    #[must_use]
    pub fn credentials(&self) -> CredentialStore {
        self.live.as_ref().map_or_else(
            || self.fallback_credentials.clone(),
            |link| link.hub().credentials().clone(),
        )
    }

    /// Canonical credential scope key for the active daemon socket.
    #[must_use]
    pub fn credential_scope(&self) -> String {
        self.live.as_ref().map_or_else(|| "mock".to_owned(), |link| link.hub().socket().to_owned())
    }

    /// Non-blocking check for whether `account_id` is known to have a stored
    /// credential in [`Self::credentials`].
    #[must_use]
    pub fn has_stored_credential(&self, account_id: &AccountId) -> bool {
        self.credentials()
            .cached_present(&self.credential_scope(), account_id.as_str())
            .unwrap_or(false)
    }

    /// Stores `secret` for `account_id` in the credential store without blocking
    /// the UI thread (synchronously for in-memory test stores, on the background
    /// executor for the OS Keychain).
    pub fn store_credential_async(
        &mut self,
        account_id: String,
        secret: SecretInput,
        cx: &mut Context<Self>,
    ) {
        let id = AccountId::new(&account_id);
        self.auto_unlock_missing.remove(&id);
        self.auto_unlock_failed.remove(&id);
        self.manual_locked.remove(&id);
        let credentials = self.credentials();
        let scope = self.credential_scope();
        if credentials.is_in_memory() {
            let _ = credentials.store(&scope, &account_id, &secret);
            cx.notify();
            return;
        }
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { credentials.store(&scope, &account_id, &secret) })
                .await;
            if let Err(err) = result {
                app_log::warn(&format!("account code not saved to credential store: {err}"));
            }
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    /// Deletes any stored credential for `account_id` without blocking the UI thread.
    pub fn delete_credential_async(&mut self, account_id: String, cx: &mut Context<Self>) {
        let credentials = self.credentials();
        let scope = self.credential_scope();
        if credentials.is_in_memory() {
            let _ = credentials.delete(&scope, &account_id);
            cx.notify();
            return;
        }
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { credentials.delete(&scope, &account_id) })
                .await;
            if let Err(err) = result {
                app_log::warn(&format!("account code not deleted from credential store: {err}"));
            }
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    /// Whether a silent startup auto-unlock is currently in progress.
    ///
    /// While true, the shell holds the entry page in a loading state instead of
    /// flashing `Page::Lock`.
    #[must_use]
    pub fn is_auto_unlocking(&self) -> bool {
        !matches!(self.auto_unlock, AutoUnlockState::Idle)
    }

    /// Suppresses or re-enables background auto-unlock (suppressed while an
    /// entry overlay such as pairing, ceremony, recovery, or restore is open).
    pub fn set_auto_unlock_suppressed(&mut self, suppressed: bool, cx: &mut Context<Self>) {
        if self.auto_unlock_suppressed == suppressed {
            return;
        }
        self.auto_unlock_suppressed = suppressed;
        if suppressed {
            if matches!(
                self.auto_unlock,
                AutoUnlockState::AwaitingAppLock { .. } | AutoUnlockState::ReadingCredential { .. }
            ) {
                self.auto_unlock = AutoUnlockState::Idle;
                cx.notify();
            }
        } else {
            self.sync_auto_unlock(cx);
        }
    }

    /// Whether the inline App Lock code setup is open for `account_id`, returning
    /// `(timeout_ms, in_flight)`.
    #[must_use]
    pub fn app_lock_setup_for(&self, account_id: &AccountId) -> Option<(u64, bool)> {
        self.app_lock_setup
            .as_ref()
            .filter(|setup| &setup.account_id == account_id)
            .map(|setup| (setup.timeout_ms, setup.in_flight))
    }

    /// Opens the inline App Lock code setup for `account_id` before enabling App Lock.
    pub fn open_app_lock_setup(
        &mut self,
        account_id: AccountId,
        timeout_ms: u64,
        cx: &mut Context<Self>,
    ) {
        self.app_lock_setup = Some(AppLockSetup { account_id, timeout_ms, in_flight: false });
        self.emit_reset(cx);
    }

    /// Cancels the inline App Lock code setup.
    pub fn cancel_app_lock_setup(&mut self, cx: &mut Context<Self>) {
        if self.app_lock_setup.take().is_some() || self.pending_app_lock_enable.take().is_some() {
            self.emit_reset(cx);
        }
    }

    /// Rotates `account_id` from its stored Keychain code to `next_code` and,
    /// once rotation succeeds, enables App Lock with `timeout_ms` (which deletes
    /// the stored Keychain credential).
    pub fn submit_app_lock_setup_code(
        &mut self,
        account_id: AccountId,
        timeout_ms: u64,
        next_code: SecretInput,
        cx: &mut Context<Self>,
    ) {
        self.app_lock_setup =
            Some(AppLockSetup { account_id: account_id.clone(), timeout_ms, in_flight: true });
        self.emit_reset(cx);
        let credentials = self.credentials();
        let scope = self.credential_scope();
        if credentials.is_in_memory() {
            let loaded = credentials.load(&scope, account_id.as_str());
            self.finish_app_lock_setup_load(account_id, timeout_ms, next_code, loaded, cx);
            return;
        }
        let target = account_id.clone();
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move { credentials.load(&scope, target.as_str()) })
                .await;
            let _ = this.update(cx, |handle, cx| {
                handle.finish_app_lock_setup_load(account_id, timeout_ms, next_code, loaded, cx);
            });
        })
        .detach();
    }

    fn finish_app_lock_setup_load(
        &mut self,
        account_id: AccountId,
        timeout_ms: u64,
        next_code: SecretInput,
        loaded: Result<Option<SecretInput>, ramflux_desktop_sdk::local::CredentialError>,
        cx: &mut Context<Self>,
    ) {
        let Some(current) = loaded.ok().flatten() else {
            // No stored code found (e.g. deleted externally): fall back to
            // enabling App Lock directly without rotation.
            self.app_lock_setup = None;
            self.pending_app_lock_enable = None;
            let _ = self.dispatch(
                Intent::human(IntentKind::ConfigureAppLock {
                    account_id,
                    enabled: true,
                    timeout_ms,
                }),
                cx,
            );
            self.emit_reset(cx);
            return;
        };
        let daemon_failures_mark = self.entry_store().failures_total();
        let active_failures_mark = self.store().failures_total();
        let outcome = self.dispatch(
            Intent::human(IntentKind::RotatePassphrase {
                account_id: account_id.clone(),
                current,
                next: next_code,
            }),
            cx,
        );
        if matches!(outcome, DispatchOutcome::Submitted(_)) {
            self.pending_app_lock_enable = Some(PendingAppLockEnable {
                account_id,
                timeout_ms,
                daemon_failures_mark,
                active_failures_mark,
            });
        } else {
            self.app_lock_setup = None;
            self.pending_app_lock_enable = None;
            self.emit_reset(cx);
        }
    }

    /// Submits a passphrase rotation using the account's stored Keychain code as
    /// `current` (used when the user leaves the current-code field blank while
    /// App Lock is off).
    pub fn submit_rotate_with_stored_current(
        &mut self,
        account_id: AccountId,
        next_code: SecretInput,
        cx: &mut Context<Self>,
    ) {
        let credentials = self.credentials();
        let scope = self.credential_scope();
        if credentials.is_in_memory() {
            if let Ok(Some(current)) = credentials.load(&scope, account_id.as_str()) {
                let _ = self.dispatch(
                    Intent::human(IntentKind::RotatePassphrase {
                        account_id,
                        current,
                        next: next_code,
                    }),
                    cx,
                );
            }
            return;
        }
        let target = account_id.clone();
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move { credentials.load(&scope, target.as_str()) })
                .await;
            let _ = this.update(cx, |handle, cx| {
                if let Ok(Some(current)) = loaded {
                    let _ = handle.dispatch(
                        Intent::human(IntentKind::RotatePassphrase {
                            account_id,
                            current,
                            next: next_code,
                        }),
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    /// Advances any pending App Lock enablement once `RotatePassphrase` settles.
    pub(super) fn check_pending_app_lock_enable(
        &mut self,
        succeeded: &BTreeSet<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.pending_app_lock_enable.clone() else { return };
        if succeeded.contains(methods::ACCOUNT_ROTATE_PASSPHRASE) {
            self.pending_app_lock_enable = None;
            self.app_lock_setup = None;
            let _ = self.dispatch(
                Intent::human(IntentKind::ConfigureAppLock {
                    account_id: pending.account_id,
                    enabled: true,
                    timeout_ms: pending.timeout_ms,
                }),
                cx,
            );
            self.emit_reset(cx);
            return;
        }
        let rotate_failed = self
            .entry_store()
            .failures_since(pending.daemon_failures_mark)
            .iter()
            .chain(self.store().failures_since(pending.active_failures_mark).iter())
            .any(|f| f.method == methods::ACCOUNT_ROTATE_PASSPHRASE);
        if rotate_failed {
            self.pending_app_lock_enable = None;
            if let Some(setup) = self.app_lock_setup.as_mut() {
                setup.in_flight = false;
            }
            self.emit_reset(cx);
        }
    }

    pub(super) fn reset_auto_unlock_state(&mut self) {
        self.manual_locked.clear();
        self.auto_unlock_failed.clear();
        self.auto_unlock_missing.clear();
        self.auto_unlock = AutoUnlockState::Idle;
        self.credential_probes.clear();
        self.app_lock_setup = None;
        self.pending_app_lock_enable = None;
    }

    pub(super) fn note_manual_lock(&mut self, account_id: &AccountId) {
        self.manual_locked.insert(account_id.clone());
        if self.auto_unlock_target() == Some(account_id) {
            self.auto_unlock = AutoUnlockState::Idle;
        }
        if self.app_lock_setup.as_ref().is_some_and(|s| &s.account_id == account_id) {
            self.app_lock_setup = None;
        }
        if self.pending_app_lock_enable.as_ref().is_some_and(|p| &p.account_id == account_id) {
            self.pending_app_lock_enable = None;
        }
    }

    pub(super) fn note_account_removed(&mut self, account_id: &AccountId) {
        self.manual_locked.remove(account_id);
        self.auto_unlock_failed.remove(account_id);
        self.auto_unlock_missing.remove(account_id);
        if self.auto_unlock_target() == Some(account_id) {
            self.auto_unlock = AutoUnlockState::Idle;
        }
    }

    fn auto_unlock_target(&self) -> Option<&AccountId> {
        match &self.auto_unlock {
            AutoUnlockState::Idle => None,
            AutoUnlockState::AwaitingAppLock { account_id, .. }
            | AutoUnlockState::ReadingCredential { account_id, .. }
            | AutoUnlockState::Unlocking { account_id, .. } => Some(account_id),
        }
    }

    fn probe_credential_if_unknown(&mut self, account_id: &AccountId, cx: &mut Context<Self>) {
        let credentials = self.credentials();
        let scope = self.credential_scope();
        if credentials.cached_present(&scope, account_id.as_str()).is_some() {
            return;
        }
        if !self.credential_probes.insert(account_id.clone()) {
            return;
        }
        let target = account_id.clone();
        cx.spawn(async move |this, cx| {
            let id_str = target.to_string();
            let _ = cx
                .background_executor()
                .spawn(async move { credentials.probe(&scope, &id_str) })
                .await;
            let _ = this.update(cx, |handle, cx| {
                handle.credential_probes.remove(&target);
                cx.notify();
            });
        })
        .detach();
    }

    /// Reconciles startup auto-unlock with the live daemon snapshot.
    pub(super) fn sync_auto_unlock(&mut self, cx: &mut Context<Self>) {
        let Some(link) = self.live.as_ref() else { return };
        let daemon = link.daemon().store();
        if daemon.source_status() != SourceStatus::Connected {
            if !matches!(self.auto_unlock, AutoUnlockState::Idle) {
                self.auto_unlock = AutoUnlockState::Idle;
                self.emit_reset(cx);
            }
            return;
        }

        // Any account currently unlocked clears prior lock/failure flags and
        // warms its credential presence cache for Settings -> Account.
        let open_accounts: Vec<AccountId> = daemon
            .accounts()
            .filter(|a| {
                a.kind != AccountKind::HeadlessAi
                    && a.lock_state == LockState::Unlocked
                    && !daemon.app_locked(&a.id)
            })
            .map(|a| a.id.clone())
            .collect();
        for id in &open_accounts {
            self.manual_locked.remove(id);
            self.auto_unlock_failed.remove(id);
            self.auto_unlock_missing.remove(id);
            self.probe_credential_if_unknown(id, cx);
        }

        let Some(link) = self.live.as_ref() else { return };
        let daemon = link.daemon().store();
        let rule = route::accounts(daemon, self.presented.as_ref(), true);

        if !matches!(rule, Accounts::Closed(_)) {
            if !matches!(self.auto_unlock, AutoUnlockState::Idle) {
                self.auto_unlock = AutoUnlockState::Idle;
                self.emit_reset(cx);
            }
            return;
        }

        if self.auto_unlock_suppressed {
            if matches!(
                self.auto_unlock,
                AutoUnlockState::AwaitingAppLock { .. } | AutoUnlockState::ReadingCredential { .. }
            ) {
                self.auto_unlock = AutoUnlockState::Idle;
                self.emit_reset(cx);
            }
            return;
        }

        // Handle an in-flight `account.unlock` attempt.
        if let AutoUnlockState::Unlocking { account_id, failures_mark, .. } = &self.auto_unlock {
            let account_id = account_id.clone();
            let failures_mark = *failures_mark;
            let refusal = daemon.app_lock_refusal(&account_id);
            let failed_effect = daemon
                .failures_since(failures_mark)
                .iter()
                .any(|f| f.method == methods::ACCOUNT_UNLOCK);
            let lock_blocked = daemon.app_lock(&account_id).is_some_and(app_lock_blocks_auto);
            let gone = daemon.account(&account_id).is_none();
            if refusal.is_some() || failed_effect || lock_blocked || gone {
                self.auto_unlock = AutoUnlockState::Idle;
                self.forget_preference();
                if refusal.is_some() || failed_effect {
                    self.auto_unlock_failed.insert(account_id.clone());
                }
                if refusal == Some(AppLockCodeRefusal::Wrong) {
                    self.delete_credential_async(account_id.to_string(), cx);
                }
                self.emit_reset(cx);
            }
            return;
        }

        // Choose the preferred closed person account, else the first closed person account.
        let closed = |id: &&AccountId| daemon.account(id).is_some_and(|a| route::closed(daemon, a));
        let candidate =
            self.prefer.as_ref().filter(closed).cloned().or_else(|| {
                daemon.accounts().find(|a| route::closed(daemon, a)).map(|a| a.id.clone())
            });
        let Some(candidate) = candidate else {
            if !matches!(self.auto_unlock, AutoUnlockState::Idle) {
                self.auto_unlock = AutoUnlockState::Idle;
                self.emit_reset(cx);
            }
            return;
        };

        if self.manual_locked.contains(&candidate)
            || self.auto_unlock_failed.contains(&candidate)
            || self.auto_unlock_missing.contains(&candidate)
        {
            if !matches!(self.auto_unlock, AutoUnlockState::Idle) {
                self.auto_unlock = AutoUnlockState::Idle;
                self.emit_reset(cx);
            }
            return;
        }

        let credentials = self.credentials();
        let scope = self.credential_scope();
        let cached = credentials.cached_present(&scope, candidate.as_str());

        // If we already know no credential exists (including every in-memory
        // test store without a seeded credential), never delay Page::Lock.
        if cached == Some(false) {
            if !matches!(self.auto_unlock, AutoUnlockState::Idle) {
                self.auto_unlock = AutoUnlockState::Idle;
                self.emit_reset(cx);
            }
            return;
        }

        // Wait briefly for `Fetch::AppLock` before reading Keychain or unlocking.
        let Some(lock) = daemon.app_lock(&candidate) else {
            let already_waiting = matches!(
                &self.auto_unlock,
                AutoUnlockState::AwaitingAppLock { account_id, .. } if account_id == &candidate
            );
            if !already_waiting {
                let target = candidate.clone();
                let timeout = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(APP_LOCK_WAIT).await;
                    let _ = this.update(cx, |handle, cx| {
                        if matches!(
                            &handle.auto_unlock,
                            AutoUnlockState::AwaitingAppLock { account_id, .. } if account_id == &target
                        ) {
                            handle.auto_unlock_failed.insert(target);
                            handle.auto_unlock = AutoUnlockState::Idle;
                            handle.emit_reset(cx);
                        }
                    });
                });
                self.auto_unlock =
                    AutoUnlockState::AwaitingAppLock { account_id: candidate, _timeout: timeout };
                self.emit_reset(cx);
            }
            return;
        };

        // Respect App Lock unconditionally: if enabled, engaged, throttled, or
        // exhausted, never auto-unlock.
        if app_lock_blocks_auto(lock) {
            if !matches!(self.auto_unlock, AutoUnlockState::Idle) {
                self.auto_unlock = AutoUnlockState::Idle;
                self.emit_reset(cx);
            }
            return;
        }

        if matches!(
            &self.auto_unlock,
            AutoUnlockState::ReadingCredential { account_id, .. } if account_id == &candidate
        ) {
            return;
        }

        if credentials.is_in_memory() {
            match credentials.load(&scope, candidate.as_str()) {
                Ok(Some(secret)) => self.begin_auto_unlock(candidate, secret, cx),
                Ok(None) => {
                    self.auto_unlock_missing.insert(candidate);
                    if !matches!(self.auto_unlock, AutoUnlockState::Idle) {
                        self.auto_unlock = AutoUnlockState::Idle;
                        self.emit_reset(cx);
                    }
                }
                Err(_) => {
                    self.auto_unlock_failed.insert(candidate);
                    self.auto_unlock = AutoUnlockState::Idle;
                    self.emit_reset(cx);
                }
            }
            return;
        }

        let target = candidate.clone();
        let task = cx.spawn(async move |this, cx| {
            let id_str = target.to_string();
            let loaded = cx
                .background_executor()
                .spawn(async move { credentials.load(&scope, &id_str) })
                .await;
            let _ = this.update(cx, |handle, cx| {
                let still_reading = matches!(
                    &handle.auto_unlock,
                    AutoUnlockState::ReadingCredential { account_id, .. } if account_id == &target
                );
                if !still_reading {
                    return;
                }
                match loaded {
                    Ok(Some(secret)) => handle.begin_auto_unlock(target, secret, cx),
                    Ok(None) => {
                        handle.auto_unlock_missing.insert(target);
                        handle.auto_unlock = AutoUnlockState::Idle;
                        handle.emit_reset(cx);
                    }
                    Err(err) => {
                        app_log::warn(&format!("auto-unlock credential load failed: {err}"));
                        handle.auto_unlock_failed.insert(target);
                        handle.auto_unlock = AutoUnlockState::Idle;
                        handle.emit_reset(cx);
                    }
                }
            });
        });
        self.auto_unlock =
            AutoUnlockState::ReadingCredential { account_id: candidate, _task: task };
        self.emit_reset(cx);
    }

    fn begin_auto_unlock(
        &mut self,
        account_id: AccountId,
        secret: SecretInput,
        cx: &mut Context<Self>,
    ) {
        if self.live.is_none()
            || self.auto_unlock_suppressed
            || self.manual_locked.contains(&account_id)
            || self.entry_store().app_lock(&account_id).is_some_and(app_lock_blocks_auto)
        {
            self.auto_unlock = AutoUnlockState::Idle;
            self.emit_reset(cx);
            return;
        }
        let failures_mark = self.entry_store().failures_total();
        self.prefer_account(account_id.clone());
        let outcome = self.dispatch_live(
            Intent::human(IntentKind::Unlock { account_id: account_id.clone(), secret }),
            cx,
        );
        if !matches!(outcome, DispatchOutcome::Submitted(_)) {
            self.auto_unlock_failed.insert(account_id);
            self.auto_unlock = AutoUnlockState::Idle;
            self.forget_preference();
            self.emit_reset(cx);
            return;
        }
        let target = account_id.clone();
        let timeout = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(UNLOCK_WAIT).await;
            let _ = this.update(cx, |handle, cx| {
                if matches!(
                    &handle.auto_unlock,
                    AutoUnlockState::Unlocking { account_id, .. } if account_id == &target
                ) {
                    handle.auto_unlock_failed.insert(target);
                    handle.auto_unlock = AutoUnlockState::Idle;
                    handle.forget_preference();
                    handle.emit_reset(cx);
                }
            });
        });
        self.auto_unlock =
            AutoUnlockState::Unlocking { account_id, failures_mark, _timeout: timeout };
        self.emit_reset(cx);
    }
}

/// Whether `lock` forbids automatic unlock (enabled, engaged, locked, or throttled).
fn app_lock_blocks_auto(lock: &ramflux_desktop_core::AppLock) -> bool {
    lock.enabled
        || lock.engaged == Some(true)
        || lock.state == AppLockState::Locked
        || lock.code_attempts_exhausted
        || lock.code_retry_after_ms.is_some()
}
