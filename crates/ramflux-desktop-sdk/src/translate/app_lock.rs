// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The app lock of an account: the daemon's state reads and answers, the
//! unlock that clears it, and the refusal that means the lock holds the
//! account closed.

use std::time::Duration;

use ramflux_desktop_core::{AccountId, AppLock, AppLockState, DomainEvent, LockReport};
use serde_json::Value;

use super::Translator;

/// The app lock a daemon body reports (`account.app_lock.state` and the
/// answers of its configure and lifecycle calls). Fails closed: `armed` is
/// unlocked, `unavailable` is unavailable, and any other or missing state is
/// locked.
pub fn app_lock_of(body: &Value) -> AppLock {
    let state = match body["state"].as_str() {
        Some("unlocked" | "armed") => AppLockState::Unlocked,
        Some("unavailable") => AppLockState::Unavailable,
        _ => AppLockState::Locked,
    };
    AppLock {
        enabled: body["enabled"].as_bool().unwrap_or(false),
        timeout_ms: body["timeout_ms"].as_u64().unwrap_or(0),
        state,
        reason: body["reason"].as_str().map(str::to_owned),
        generation: body["generation"].as_u64().unwrap_or(0),
        armed: body["state"].as_str() == Some("armed")
            || body["remaining_ms"].as_u64().is_some_and(|ms| ms > 0),
        code_retry_after_ms: body["code_retry_after_secs"]
            .as_u64()
            .map(|secs| secs.saturating_mul(1_000))
            .filter(|ms| *ms > 0),
        code_attempts_exhausted: body["code_attempts_exhausted"].as_bool().unwrap_or(false),
        code_attempts_left: body["code_attempts_before_exhausted"]
            .as_u64()
            .and_then(|left| u32::try_from(left).ok()),
        engaged: body["engaged"].as_bool(),
    }
}

/// What a daemon lock body (the same bodies as [`app_lock_of`]) vouches for,
/// received at `at` on the clock of [`crate::clock::since_boot`]. Fails
/// closed: a missing `enabled` counts as on, and a missing time left as none.
pub fn lock_report_of(body: &Value, at: Option<Duration>) -> LockReport {
    let remaining_ms = body["remaining_ms"].as_u64().unwrap_or(0);
    LockReport {
        unlocked: matches!(body["state"].as_str(), Some("unlocked" | "armed")),
        enabled: body["enabled"].as_bool().unwrap_or(true),
        armed: body["state"].as_str() == Some("armed") || remaining_ms > 0,
        remaining_ms,
        at,
    }
}

impl Translator {
    /// The app lock an answer or read reports for `account`. The daemon
    /// raises the lock's `generation` on every lock and unlock, so an answer
    /// that would open a lock held closed here is taken only when it is not
    /// older than what closed it; an older one was written before the lock
    /// and is dropped (its account stays closed, and the read that follows
    /// every lock change corrects it). An answer without a generation counts
    /// as the oldest. A closed answer is always taken, whatever its
    /// generation (a daemon that restarted counts from its stored policy).
    pub(super) fn app_lock_answer(
        &mut self,
        account: &AccountId,
        answer: &Value,
    ) -> Vec<DomainEvent> {
        let lock = app_lock_of(answer);
        let held =
            self.app_locks.get(account).is_some_and(|held| held.state == AppLockState::Locked);
        if lock.state == AppLockState::Locked {
            self.app_lock_floors.insert(account.clone(), lock.generation);
        } else if held {
            let floor = self.app_lock_floors.get(account).copied().unwrap_or(0);
            let generation = answer["generation"].as_u64();
            if generation.is_none_or(|generation| generation < floor) {
                return Vec::new();
            }
        }
        self.set_app_lock(account, lock)
    }

    /// The daemon refused an account code of `account`: the attempts left
    /// cached before it are one too high and are dropped; `left`, the count
    /// the refusal carried, takes their place when it came.
    pub fn app_lock_code_refused(
        &mut self,
        account: &AccountId,
        left: Option<u32>,
    ) -> Vec<DomainEvent> {
        let Some(lock) = self.app_locks.get_mut(account) else { return Vec::new() };
        lock.code_attempts_left = None;
        let Some(left) = left else { return Vec::new() };
        let mut lock = lock.clone();
        lock.code_attempts_left = Some(left);
        self.set_app_lock(account, lock)
    }

    /// The app lock read failed (not a refusal): the account stays closed
    /// until its account code opens it, and the next read corrects it.
    pub fn app_lock_unreadable(&mut self, account: &AccountId) -> Vec<DomainEvent> {
        let mut lock = self.app_locks.get(account).cloned().unwrap_or_default();
        lock.enabled = true;
        lock.state = AppLockState::Locked;
        lock.reason = Some("unreadable".to_owned());
        lock.engaged = None;
        // Nothing new is known of the lock: an answer as new as the last
        // one may open it again.
        self.app_lock_floors.entry(account.clone()).or_insert(lock.generation);
        self.set_app_lock(account, lock)
    }

    /// The account code opened the account, which the daemon takes as the
    /// app lock's unlock as well. Nothing is known about an unread lock; its
    /// read (queued with the unlock) reports it.
    pub(super) fn app_unlocked(&mut self, account: &AccountId) -> Vec<DomainEvent> {
        let Some(mut lock) = self.app_locks.get(account).cloned() else { return Vec::new() };
        if lock.state != AppLockState::Locked {
            return Vec::new();
        }
        lock.state = AppLockState::Unlocked;
        lock.reason = Some("authenticated".to_owned());
        lock.engaged = Some(false);
        self.set_app_lock(account, lock)
    }

    /// The daemon refused a request because the app lock holds `account`
    /// closed, or announced that it closed it: the lock screen takes over,
    /// and no error is shown for it. A refusal only comes from an account
    /// whose lock is on. `reason` is the one the daemon's event carries
    /// (a refusal carries none): it replaces the cached reason. `engaged` is
    /// the event's flag; a refusal carries none, and a lock that closes now
    /// without it is taken as engaged until it is read, so whether the
    /// account is held never rests on an earlier read. `generation` is the
    /// event's; a refusal carries none, and it means the daemon locked the
    /// account after the last answer read here, so only a newer answer
    /// opens it.
    pub fn app_locked(
        &mut self,
        account: &AccountId,
        reason: Option<&str>,
        engaged: Option<bool>,
        generation: Option<u64>,
    ) -> Vec<DomainEvent> {
        let mut lock = self.app_locks.get(account).cloned().unwrap_or_default();
        if engaged.is_some() || lock.state != AppLockState::Locked {
            lock.engaged = engaged;
        }
        match generation {
            Some(generation) => {
                lock.generation = generation;
                self.app_lock_floors.insert(account.clone(), generation);
            }
            None => {
                let floor = lock.generation.saturating_add(1);
                let held = self.app_lock_floors.entry(account.clone()).or_insert(floor);
                *held = (*held).max(floor);
            }
        }
        lock.enabled = true;
        lock.state = AppLockState::Locked;
        if let Some(reason) = reason.filter(|reason| !reason.is_empty()) {
            lock.reason = Some(reason.to_owned());
        }
        self.set_app_lock(account, lock)
    }

    /// Whether a configure of `account` to `enabled` and `timeout_ms` weakens
    /// the lock the daemon last reported (the rule the daemon asks the account
    /// code by): the lock is on and is turned off or given a longer timeout.
    /// An unread lock counts as weakening, so the daemon decides.
    pub(crate) fn app_lock_weakens(
        &self,
        account: &AccountId,
        enabled: bool,
        timeout_ms: u64,
    ) -> bool {
        self.app_locks
            .get(account)
            .is_none_or(|lock| lock.enabled && (!enabled || timeout_ms > lock.timeout_ms))
    }

    /// Whether the app lock of `account` is known and not closed.
    pub(crate) fn app_lock_open(&self, account: &AccountId) -> bool {
        self.app_locks.get(account).is_some_and(|lock| lock.state != AppLockState::Locked)
    }

    /// Whether the app lock of `account` is known to be enabled (`Some(true)`),
    /// disabled (`Some(false)`), or unread (`None`).
    pub(crate) fn app_lock_enabled(&self, account: &AccountId) -> Option<bool> {
        self.app_locks.get(account).map(|lock| lock.enabled)
    }

    fn set_app_lock(&mut self, account: &AccountId, lock: AppLock) -> Vec<DomainEvent> {
        self.app_locks.insert(account.clone(), lock.clone());
        vec![DomainEvent::AppLockChanged { account_id: account.clone(), lock }]
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_lock_counting_down_is_armed_and_one_without_a_deadline_is_not() {
        let armed = app_lock_of(&json!({"enabled": true, "state": "armed", "remaining_ms": 900}));
        assert!(armed.armed);
        let counting =
            app_lock_of(&json!({"enabled": true, "state": "unlocked", "remaining_ms": 900}));
        assert!(counting.armed);
        let open = app_lock_of(&json!({"enabled": true, "state": "unlocked", "remaining_ms": 0}));
        assert_eq!(open.state, AppLockState::Unlocked);
        assert!(!open.armed);
    }

    fn state(state: &str, generation: Option<u64>) -> Value {
        let mut body = json!({"enabled": true, "state": state, "timeout_ms": 60_000});
        if let Some(generation) = generation {
            body["generation"] = json!(generation);
        }
        body
    }

    fn held(t: &Translator, account: &AccountId) -> AppLockState {
        t.app_locks.get(account).map(|lock| lock.state).unwrap_or_default()
    }

    /// An "unlocked" answer written before a lock lands after it: it is
    /// dropped, and only an answer at least as new as the lock opens it.
    #[test]
    fn a_stale_unlocked_answer_never_opens_a_lock() {
        let mut t = Translator::new(super::super::Scope::Daemon, "rfd.sock");
        let a = AccountId::new("acct-main");
        t.app_lock_answer(&a, &state("unlocked", Some(4)));
        // Locked by the daemon's event (generation 5).
        t.app_locked(&a, Some("manual"), Some(true), Some(5));
        assert!(t.app_lock_answer(&a, &state("unlocked", Some(4))).is_empty(), "older: dropped");
        assert!(t.app_lock_answer(&a, &state("unlocked", None)).is_empty(), "unknown: dropped");
        assert_eq!(held(&t, &a), AppLockState::Locked);
        assert!(!t.app_lock_answer(&a, &state("unlocked", Some(6))).is_empty());
        assert_eq!(held(&t, &a), AppLockState::Unlocked);

        // Locked by a refusal (no generation): the daemon locked after the
        // last answer, so an answer of the same generation is stale too.
        t.app_locked(&a, None, None, None);
        assert!(t.app_lock_answer(&a, &state("unlocked", Some(6))).is_empty(), "equal: dropped");
        assert!(t.app_lock_answer(&a, &state("armed", Some(6))).is_empty());
        assert_eq!(held(&t, &a), AppLockState::Locked);
        assert!(!t.app_lock_answer(&a, &state("unlocked", Some(7))).is_empty());
        assert_eq!(held(&t, &a), AppLockState::Unlocked);

        // A closed answer is always taken, also one counted from a lower
        // generation (a daemon that restarted), and it sets the floor.
        assert!(!t.app_lock_answer(&a, &state("locked", Some(2))).is_empty());
        assert_eq!(held(&t, &a), AppLockState::Locked);
        assert!(!t.app_lock_answer(&a, &state("unlocked", Some(3))).is_empty());
        assert_eq!(held(&t, &a), AppLockState::Unlocked);

        // A failed read adds nothing: an answer as new as the last opens it.
        t.app_lock_unreadable(&a);
        assert_eq!(held(&t, &a), AppLockState::Locked);
        assert!(!t.app_lock_answer(&a, &state("unlocked", Some(3))).is_empty());
        assert_eq!(held(&t, &a), AppLockState::Unlocked);
    }

    /// A refused account code drops the cached count, so no later change
    /// built from the cache shows the count from before the attempt.
    #[test]
    fn a_refused_code_replaces_the_cached_count() {
        let mut t = Translator::new(super::super::Scope::Daemon, "rfd.sock");
        let a = AccountId::new("acct-main");
        let mut body = state("locked", Some(3));
        body["code_attempts_before_exhausted"] = json!(9);
        t.app_lock_answer(&a, &body);
        let counted = t.app_lock_code_refused(&a, Some(8));
        assert!(matches!(
            counted.as_slice(),
            [DomainEvent::AppLockChanged { lock, .. }] if lock.code_attempts_left == Some(8)
        ));
        assert!(t.app_lock_code_refused(&a, None).is_empty());
        let later = t.app_lock_unreadable(&a);
        assert!(matches!(
            later.as_slice(),
            [DomainEvent::AppLockChanged { lock, .. }] if lock.code_attempts_left.is_none()
        ));
    }

    #[test]
    fn a_report_says_what_the_body_said_and_fails_closed() {
        let at = Some(Duration::from_secs(7));
        let armed = lock_report_of(
            &json!({"enabled": true, "state": "armed", "remaining_ms": 900, "timeout_ms": 900}),
            at,
        );
        assert_eq!(
            armed,
            LockReport { unlocked: true, enabled: true, armed: true, remaining_ms: 900, at }
        );
        let open = lock_report_of(&json!({"state": "unlocked"}), None);
        assert!(open.unlocked && open.enabled && !open.armed, "a missing enabled is on");
        assert_eq!(open.remaining_ms, 0);
        for state in [json!("locked"), json!("unavailable"), json!(null), json!("other")] {
            assert!(!lock_report_of(&json!({"enabled": false, "state": state}), at).unlocked);
        }
    }
}
