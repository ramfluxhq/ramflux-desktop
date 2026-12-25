// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! When the app lock of the open account is read again by the bridge itself.
//!
//! The daemon locks an account on its own clock, which keeps running while
//! the computer sleeps, and an unfocused window receives nothing on its
//! ordinary connections. Two reads therefore come from the bridge: one at the
//! time the daemon said the lock is due (plus a small margin, and at least
//! every [`REFRESH`] while it counts down), and a repeated one, with growing
//! backoff, after a read that could not be answered (the lock stays closed
//! meanwhile). The first is planned on the uptime clock and on the
//! sleep-counting clock of [`crate::clock::since_boot`]: the uptime clock
//! stops during sleep, so while a lock counts down the bridge checks at
//! least every [`PROBE`] whether its deadline passed during a sleep.

use std::collections::BTreeMap;
use std::time::Duration;

use ramflux_desktop_core::{AccountId, AppLockCodeRefusal, DomainEvent, LockReport, SecretInput};
use serde_json::Value;
use tokio::time::Instant;

use super::scope::Task;
use crate::bus::attended::CodeRequest;
use crate::translate::{self, Scope};

/// Added to the daemon's remaining time so the read lands after the lock.
pub(super) const MARGIN: Duration = Duration::from_millis(250);

/// The longest wait between two reads of a lock that counts down, so a report
/// of it never grows too old to vouch while the bridge is awake.
pub(super) const REFRESH: Duration = Duration::from_secs(60);

/// The longest wait between two checks of the sleep-counting clock while a
/// lock counts down (a sleep does not advance the uptime clock).
pub(super) const PROBE: Duration = Duration::from_secs(5);

/// The longest wait between two repeated reads of an unreadable lock (and
/// between two tries to open a stream the lock refuses).
const BACKOFF_CAP: Duration = Duration::from_secs(30);

/// The wait before the next try to open a stream the app lock refused:
/// `base`, doubled for every refusal in a row, up to a cap.
pub(super) fn stream_backoff(base: Duration, streak: u32) -> Duration {
    base.saturating_mul(1u32 << streak.min(5)).min(BACKOFF_CAP.max(base))
}

/// The account code of the app lock change in flight (in memory only).
#[derive(Default)]
pub(super) struct AppLockCode {
    /// The account whose configure is in flight.
    account: Option<AccountId>,
    /// The daemon's prompt waiting for the window's answer.
    reply: Option<std::sync::mpsc::SyncSender<SecretInput>>,
    /// The window dismissed the sheet during the configure in flight.
    cancelled: bool,
    /// Zeroizing copy of the last non-empty code answered for this configure;
    /// persisted to the OS credential store only if disabling App Lock succeeds,
    /// and always dropped/zeroized on [`Self::finish`].
    last_answer: Option<SecretInput>,
}

impl AppLockCode {
    /// A configure of `account` starts: its code prompt, if any, is its own.
    /// Whether one is already in flight is the attended gate's to say (its
    /// slot is dropped when the task ends, even if the task is lost), never
    /// this record's.
    pub(super) fn begin(&mut self, account: Option<AccountId>) {
        *self = Self { account, ..Self::default() };
    }

    /// Takes the last answered code for post-configure credential persistence.
    pub(super) fn take_answer(&mut self) -> Option<SecretInput> {
        self.last_answer.take()
    }

    /// The configure ended: a prompt still waiting is dropped (refused).
    pub(super) fn finish(&mut self) {
        *self = Self::default();
    }

    /// The lock of `account` closed while its configure runs: a prompt still
    /// waiting is refused as a cancellation and the sheet closes, so the code
    /// is never typed into, or answered from, a window under the lock.
    pub(super) fn dismiss(&mut self, account: &AccountId) -> Option<DomainEvent> {
        if self.account.as_ref() != Some(account) {
            return None;
        }
        self.cancelled = true;
        self.last_answer = None;
        self.reply
            .take()
            .map(|_| DomainEvent::AppLockCodeSheet { account_id: account.clone(), open: false })
    }
}

/// The next read of each account's app lock, if one is planned.
#[derive(Debug, Default)]
pub(super) struct AppLockWatch {
    plans: BTreeMap<AccountId, Plan>,
}

#[derive(Debug, Default)]
struct Plan {
    /// When the read is due, on the uptime clock.
    due: Option<Instant>,
    /// When the read is due on the sleep-counting clock, for a lock that
    /// counts down (`None` for the backoff after an unreadable read).
    due_boot: Option<Duration>,
    failures: u32,
}

impl AppLockWatch {
    /// Plans the next read of `account` from a daemon lock body received at
    /// `now` (uptime) and `boot` (the sleep-counting clock), and returns what
    /// the body vouches for. A lock that is open, on and counting down is
    /// read at its remaining time, and at least every [`REFRESH`]; otherwise
    /// nothing is due.
    pub(super) fn observe(
        &mut self,
        account: &AccountId,
        body: &Value,
        now: Instant,
        boot: Option<Duration>,
    ) -> LockReport {
        let report = translate::lock_report_of(body, boot);
        if report.unlocked && report.enabled && report.armed && report.remaining_ms > 0 {
            let wait = (Duration::from_millis(report.remaining_ms) + MARGIN).min(REFRESH);
            self.plans.insert(
                account.clone(),
                Plan { due: Some(now + wait), due_boot: boot.map(|boot| boot + wait), failures: 0 },
            );
        } else {
            self.plans.remove(account);
        }
        report
    }

    /// Plans a repeated read of `account` after an unreadable one: `base`,
    /// doubled for every failure in a row, up to a cap.
    pub(super) fn unreadable(&mut self, account: &AccountId, base: Duration, now: Instant) {
        let plan = self.plans.entry(account.clone()).or_default();
        let doubled = base.saturating_mul(1u32 << plan.failures.min(5));
        plan.failures = plan.failures.saturating_add(1);
        plan.due = Some(now + doubled.min(BACKOFF_CAP.max(base)));
        plan.due_boot = None;
    }

    /// Drops the plan of one account (it was removed from this device).
    pub(super) fn forget(&mut self, account: &AccountId) {
        self.plans.remove(account);
    }

    /// Drops every plan (the account closed or the daemon is gone).
    pub(super) fn clear(&mut self) {
        self.plans.clear();
    }

    #[cfg(test)]
    pub(super) fn planned_count(&self) -> usize {
        self.plans.len()
    }

    /// When the earliest read is due; while a lock counts down, at most
    /// [`PROBE`] from `now` (a sleep does not advance `now`, so this bounds
    /// the read after a wake).
    pub(super) fn next_due(&self, now: Instant) -> Option<Instant> {
        let due = self.plans.values().filter_map(|plan| plan.due).min();
        if self.plans.values().any(|plan| plan.due_boot.is_some()) {
            Some(due.map_or(now + PROBE, |due| due.min(now + PROBE)))
        } else {
            due
        }
    }

    /// The accounts whose read is due at `now` (uptime) or at `boot` (the
    /// deadline passed during a sleep); each is taken (planned again by the
    /// answer).
    pub(super) fn take_due(&mut self, now: Instant, boot: Option<Duration>) -> Vec<AccountId> {
        let mut due = Vec::new();
        for (account, plan) in &mut self.plans {
            let by_uptime = plan.due.is_some_and(|at| now >= at);
            let by_boot = plan.due_boot.zip(boot).is_some_and(|(at, boot)| boot >= at);
            if by_uptime || by_boot {
                plan.due = None;
                plan.due_boot = None;
                due.push(account.clone());
            }
        }
        due
    }
}

impl Task {
    /// The daemon said the app lock of an account changed (on the account
    /// stream, or on a request connection attached to the account). A lock
    /// that is closed takes over at once; in any case the lock is read again
    /// and the daemon session lists the accounts again, so the stores hold
    /// what the daemon holds. `account` is the account the frame named, if it
    /// did; an account session only follows its own account.
    pub(super) fn app_lock_changed(&mut self, account: Option<&str>, body: &Value) {
        let own = self.account();
        let named = account.map(str::to_owned).or_else(|| own.clone());
        let Some(named) = named else { return };
        if own.as_ref().is_some_and(|own| *own != named) {
            return;
        }
        let account = AccountId::new(named);
        if body["state"].as_str() == Some("locked") {
            // The app lock closed the account (now, or on its timeout):
            // nothing more is done for it until it opens again.
            if own.is_some() {
                self.close_media();
            }
            let mut closed = self.translator.app_locked(
                &account,
                body["reason"].as_str(),
                body["engaged"].as_bool(),
                body["generation"].as_u64(),
            );
            closed.extend(self.app_lock_code.dismiss(&account));
            self.emit(closed);
        } else if self.sync.task.is_none() && self.sync.open_at.is_some() {
            // Opened again: the stream the lock refused is tried at once.
            self.sync.open_at = Some(Instant::now());
        }
        self.sync.locked_streak = 0;
        self.request_reads(vec![crate::plan::fetch::Fetch::AppLock(account)]);
        self.refresh_daemon();
    }

    /// The daemon refused a request of `account` because the app lock holds
    /// it closed. The lock screen is routed from the daemon's store, so an
    /// account session also has the daemon list and read the locks again; the
    /// daemon session's own refusal is already its store's.
    pub(super) fn app_lock_refused(&mut self, account: Option<AccountId>) {
        if let Some(account) = account {
            let closed = self.translator.app_locked(&account, None, None, None);
            self.emit(closed);
        }
        if self.scope != Scope::Daemon {
            self.refresh_daemon();
        }
    }

    /// The daemon asks the window for the account code of the configure in
    /// flight. The sheet opens; the prompt waits for the answer (the provider
    /// refuses after its own bounded wait). With no configure in flight the
    /// request is dropped, which refuses it.
    pub(super) fn code_requested(&mut self, request: CodeRequest) {
        let Some(account) = self.app_lock_code.account.clone() else { return };
        self.app_lock_code.reply = Some(request.reply);
        self.app_lock_code.cancelled = false;
        self.emit(vec![DomainEvent::AppLockCodeSheet { account_id: account, open: true }]);
    }

    /// The window answers the sheet: a non-empty code goes to the prompt in
    /// flight; an empty one dismisses it. The secret is dropped (zeroized)
    /// here whether or not a prompt waits.
    pub(super) fn answer_code(&mut self, secrets: Vec<SecretInput>) {
        let secret = secrets.into_iter().next().unwrap_or_else(|| SecretInput::new(String::new()));
        if secret.is_empty() {
            self.app_lock_code.cancelled = true;
            self.app_lock_code.last_answer = None;
        } else {
            self.app_lock_code.last_answer = Some(SecretInput::new(secret.expose().to_owned()));
        }
        if let Some(reply) = self.app_lock_code.reply.take() {
            let _ = reply.send(secret);
        }
    }

    /// The refusal of an account code, as the window shows it. A refused
    /// prompt is a cancellation when the window dismissed the sheet.
    pub(super) fn code_refusal(&self, refusal: AppLockCodeRefusal) -> AppLockCodeRefusal {
        if refusal == AppLockCodeRefusal::TimedOut && self.app_lock_code.cancelled {
            AppLockCodeRefusal::Cancelled
        } else {
            refusal
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn id(name: &str) -> AccountId {
        AccountId::new(name)
    }

    /// A point on the sleep-counting clock.
    const B0: Duration = Duration::from_secs(1_000);

    fn armed(ms: u64) -> Value {
        json!({"enabled": true, "state": "armed", "remaining_ms": ms, "timeout_ms": ms})
    }

    #[test]
    fn an_armed_lock_is_read_after_its_remaining_time() {
        let now = Instant::now();
        let mut watch = AppLockWatch::default();
        let a = id("a");
        watch.observe(&a, &armed(4_000), now, Some(B0));
        assert_eq!(watch.next_due(now), Some(now + Duration::from_millis(4_000) + MARGIN));
        assert!(watch.take_due(now, Some(B0)).is_empty());
        assert_eq!(watch.take_due(now + Duration::from_secs(5), Some(B0)), vec![a]);
        assert_eq!(watch.next_due(now), None);
    }

    #[test]
    fn a_lock_that_is_not_armed_plans_nothing() {
        let now = Instant::now();
        let mut watch = AppLockWatch::default();
        let a = id("a");
        for body in [
            json!({"enabled": false, "state": "armed", "remaining_ms": 4_000}),
            json!({"enabled": true, "state": "locked", "remaining_ms": 0}),
            // An open account with no deadline: nothing to wait for.
            json!({"enabled": true, "state": "unlocked", "remaining_ms": 0}),
            json!({"enabled": true, "state": "armed", "remaining_ms": 0}),
            json!({"enabled": true, "state": "armed"}),
        ] {
            watch.observe(&a, &body, now, Some(B0));
            assert_eq!(watch.next_due(now), None, "{body}");
        }
        // Time left on an open lock counts down as an armed one does (its
        // report stops vouching at the deadline), so it is read too.
        let counting = json!({"enabled": true, "state": "unlocked", "remaining_ms": 4_000});
        watch.observe(&a, &counting, now, Some(B0));
        assert_eq!(watch.take_due(now + Duration::from_millis(4_250), None), vec![a]);
    }

    #[test]
    fn every_account_has_its_own_due_time() {
        let now = Instant::now();
        let mut watch = AppLockWatch::default();
        let (a, b) = (id("a"), id("b"));
        watch.observe(&a, &armed(1_000), now, Some(B0));
        watch.observe(&b, &armed(9_000), now, Some(B0));
        assert_eq!(watch.take_due(now + Duration::from_secs(2), None), vec![a.clone()]);
        assert!(watch.take_due(now + Duration::from_secs(9), None).is_empty());
        // A later answer of one account leaves the other's plan alone.
        let open = json!({"enabled": true, "state": "unlocked", "remaining_ms": 0});
        watch.observe(&a, &open, now, Some(B0));
        assert_eq!(watch.take_due(now + Duration::from_secs(10), None), vec![b]);
    }

    #[test]
    fn an_unreadable_lock_is_read_again_with_growing_backoff() {
        let now = Instant::now();
        let base = Duration::from_secs(1);
        let mut watch = AppLockWatch::default();
        let a = id("a");
        let mut waits = Vec::new();
        for _ in 0..8 {
            watch.unreadable(&a, base, now);
            waits.push(watch.next_due(now).map(|at| at - now));
        }
        assert_eq!(waits[0], Some(Duration::from_secs(1)));
        assert_eq!(waits[1], Some(Duration::from_secs(2)));
        assert_eq!(waits[2], Some(Duration::from_secs(4)));
        assert_eq!(waits[7], Some(Duration::from_secs(30)));
        watch.observe(&a, &json!({"enabled": true, "state": "locked"}), now, Some(B0));
        watch.unreadable(&a, base, now);
        assert_eq!(watch.next_due(now), Some(now + base));
    }

    #[test]
    fn a_deadline_that_passed_during_sleep_is_read_at_the_next_probe() {
        let i0 = Instant::now();
        let mut watch = AppLockWatch::default();
        let a = id("a");
        let report = watch.observe(&a, &armed(300_000), i0, Some(B0));
        assert!(report.armed && report.remaining_ms == 300_000 && report.at == Some(B0));
        // The bridge wakes within the probe, whatever the uptime deadline.
        assert_eq!(watch.next_due(i0), Some(i0 + PROBE));
        // Five seconds of uptime, but three hours on the clock that counts
        // sleep: the deadline passed during the sleep, so it is read now.
        let three_hours = Duration::from_secs(3 * 3_600);
        assert_eq!(
            watch.take_due(i0 + Duration::from_secs(5), Some(B0 + three_hours)),
            vec![a.clone()]
        );
        // Without a sleep, five seconds in, nothing is due yet.
        watch.observe(&a, &armed(300_000), i0, Some(B0));
        assert!(watch.take_due(i0 + Duration::from_secs(5), Some(B0 + PROBE)).is_empty());
    }

    #[test]
    fn an_armed_lock_is_read_again_within_the_refresh() {
        let i0 = Instant::now();
        let mut watch = AppLockWatch::default();
        let a = id("a");
        watch.observe(&a, &armed(3_600_000), i0, Some(B0));
        assert!(watch.next_due(i0).is_some_and(|due| due <= i0 + PROBE));
        assert!(watch.take_due(i0 + REFRESH - Duration::from_millis(1), None).is_empty());
        assert_eq!(watch.take_due(i0 + REFRESH, None), vec![a]);
    }
}
