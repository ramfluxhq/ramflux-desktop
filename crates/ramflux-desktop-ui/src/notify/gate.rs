// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The one place that decides, at the moment of showing, whether a
//! notification may appear, and the only caller of [`Notifier::show`].
//!
//! The [`super::Ledger`] decides *when* something may be presented (the
//! cool-down and the caps) and keeps a [`Candidate`]: a reference to the
//! message, never its text. [`Gate::present_due`] takes each candidate that
//! is due and asks [`admit`] against the current state ([`ShowView`]): the
//! daemon is connected now, the account's session is open, its app lock is
//! known and open, the window does not wait for the daemon after coming back
//! (for a lock that is on), the window is not the active one, the message is
//! still there, not deleted, not from a blocked sender, in a conversation
//! that is not muted, and was not shown already. Only then is the text
//! composed, at
//! the preview level in force, and wrapped in an [`Admitted`], the only
//! argument [`Notifier::show`] takes. Nothing outside this file can make
//! one, so nothing outside it can show anything.
//!
//! An app lock counts as known and open only while the latest daemon report
//! of it, received on the current connection, still vouches for that
//! ([`LockReport::vouches`]): a lock that counts down stops vouching shortly
//! before its deadline and when its report grows old, measured on a clock
//! that keeps running while the computer sleeps (the wall clock never takes
//! part). So a lock that engaged during a sleep counts as engaged from its
//! deadline, before the daemon is read again; and after the daemon was away,
//! no lock counts as open until it has been read again.
//!
//! A refused candidate is dropped, never queued again, and does not count
//! against the rate cap. [`allows`] is also the rule for taking back: the
//! sweep in [`super`] removes everything of an account it does not allow.

use std::fmt;
use std::time::{Duration, Instant};

use ramflux_desktop_core::{AccountId, AppLock, AppLockState, MomentId, SourceStatus, Store};
use ramflux_desktop_sdk::local::PreviewLevel;

use super::{Candidate, Finish, Ledger, NoticeKind, Notifier, Shown, Tag, compose, incoming};
use crate::app::StoreHandle;

/// A notification the gate admitted at the moment of showing. Only this
/// module can make one. Its `Debug` prints none of what it shows.
pub struct Admitted {
    shown: Shown,
}

impl fmt::Debug for Admitted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Admitted { .. }")
    }
}

impl Admitted {
    /// What the notification shows.
    pub fn shown(&self) -> &Shown {
        &self.shown
    }
}

/// The current state the gate reads; nothing in it is cached.
pub(crate) trait ShowView {
    /// The live daemon's own store (its connection, every account's app lock
    /// and the reports of them), if a daemon feeds the window.
    fn daemon(&self) -> Option<&Store>;
    /// Now, on the clock of the lock reports
    /// ([`ramflux_desktop_sdk::clock::since_boot`]), sampled once per wake,
    /// flush or sweep; `None` when it is unavailable.
    fn boot_now(&self) -> Option<Duration>;
    /// Whether the window is the active one.
    fn window_active(&self) -> bool;
    /// The account currently rendered in the active window, if any.
    fn active_account(&self) -> Option<&AccountId>;
    /// The store of `account`'s own open session, if it has one.
    fn own(&self, account: &AccountId) -> Option<&Store>;
    /// Whether the window waits for the daemon about `account` after it
    /// came back.
    fn resume_held(&self, account: &AccountId) -> bool;
}

/// The view over the application's store handle.
pub(crate) struct HandleView<'a> {
    handle: &'a StoreHandle,
    active: bool,
    boot_now: Option<Duration>,
}

impl<'a> HandleView<'a> {
    /// A view over `handle`; `active` is whether the window is the active
    /// one, and `boot_now` the sleep-counting clock sampled now.
    pub(crate) fn new(handle: &'a StoreHandle, active: bool, boot_now: Option<Duration>) -> Self {
        Self { handle, active, boot_now }
    }
}

impl ShowView for HandleView<'_> {
    fn daemon(&self) -> Option<&Store> {
        self.handle.daemon_store()
    }
    fn boot_now(&self) -> Option<Duration> {
        self.boot_now
    }
    fn window_active(&self) -> bool {
        self.active
    }
    fn active_account(&self) -> Option<&AccountId> {
        self.handle.active_account()
    }
    fn own(&self, account: &AccountId) -> Option<&Store> {
        self.handle.account_store(account)
    }
    fn resume_held(&self, account: &AccountId) -> bool {
        self.handle.resume_holds(account)
    }
}

/// The view when there is no store handle (not installed, or dropped): it
/// allows nothing.
#[derive(Debug, Default)]
pub(crate) struct NoView;

impl ShowView for NoView {
    fn daemon(&self) -> Option<&Store> {
        None
    }
    fn boot_now(&self) -> Option<Duration> {
        None
    }
    fn window_active(&self) -> bool {
        false
    }
    fn active_account(&self) -> Option<&AccountId> {
        None
    }
    fn own(&self, _: &AccountId) -> Option<&Store> {
        None
    }
    fn resume_held(&self, _: &AccountId) -> bool {
        true
    }
}

/// Whether the resume hold counts against an account with this lock: only
/// a lock that is on can have engaged while the window was away.
fn resume_hold_counts(lock: &AppLock) -> bool {
    lock.enabled
}

/// Whether `account` may have anything shown, held back or waiting now.
/// One rule for admission and for taking back.
pub(crate) fn allows(view: &dyn ShowView, account: &AccountId) -> bool {
    // A live daemon, connected now (no report survives a disconnect, so this
    // line is defence: the report check below refuses as well).
    let Some(daemon) = view.daemon() else { return false };
    if daemon.source_status() != SourceStatus::Connected {
        return false;
    }
    let Some(own) = view.own(account) else { return false };
    // Never read: unknown.
    let Some(lock) = daemon.app_lock(account) else { return false };
    // Not read on this connection: unknown.
    let Some(report) = daemon.app_lock_report(account) else { return false };
    // Still true now, on the clock that counts sleep.
    report.vouches(view.boot_now())
        && lock.state == AppLockState::Unlocked
        && !daemon.app_locked(account)
        && !own.app_locked(account)
        && !(view.resume_held(account) && resume_hold_counts(lock))
}

/// What to show for `candidate` of `account`, composed now at `level`, or
/// `None` when it is refused. `last` is the message the slot showed last.
pub(crate) fn admit(
    view: &dyn ShowView,
    level: PreviewLevel,
    account: &AccountId,
    candidate: &Candidate,
    last: Option<&MomentId>,
) -> Option<Shown> {
    // Background unlocked accounts must still notify for incoming calls while
    // the window is focused on another account (never ghost-ring silently).
    let background_call =
        candidate.kind == NoticeKind::Call && view.active_account() != Some(account);
    if (view.window_active() && !background_call) || !allows(view, account) {
        return None;
    }
    if last == Some(&candidate.moment) {
        return None;
    }
    let store = view.own(account)?;
    let notice = match candidate.kind {
        // A finished history erase is offered like a message (announced).
        NoticeKind::Message | NoticeKind::Erased => incoming::describe(store, &candidate.moment)?,
        NoticeKind::Call => incoming::describe_call(store, &candidate.moment)?,
        // Nothing raises approvals yet; a producer adds its own description.
        NoticeKind::Approval => return None,
    };
    if notice.conversation.as_ref() != Some(&candidate.conversation) {
        return None;
    }
    Some(compose(&notice, level))
}

/// Owns the platform sender: the only caller of [`Notifier::show`].
pub(crate) struct Gate {
    notifier: Box<dyn Notifier>,
}

impl Gate {
    /// A gate in front of `notifier`.
    pub(crate) fn new(notifier: Box<dyn Notifier>) -> Self {
        Self { notifier }
    }

    /// Presents every candidate the ledger has due at `now` that [`admit`]
    /// lets through; the others are dropped.
    pub(crate) fn present_due(
        &self,
        ledger: &mut Ledger,
        view: &dyn ShowView,
        level: PreviewLevel,
        now: Instant,
    ) {
        while let Some((tag, account, candidate)) = ledger.next_ready(now) {
            match admit(view, level, &account, &candidate, ledger.last_moment(tag)) {
                Some(shown) => {
                    self.notifier.show(tag, &Admitted { shown });
                    ledger.presented(tag, candidate.moment, now);
                }
                None => ledger.refused(tag),
            }
        }
    }

    /// Takes these back.
    pub(crate) fn withdraw(&self, tags: &[Tag]) {
        self.notifier.withdraw(tags);
    }

    /// See [`Notifier::finish`].
    pub(crate) fn finish(&self) -> Finish {
        self.notifier.finish()
    }
}

/// What the tests of the notification service share: a view with fixed
/// state, stores to put in it, and a platform sender that records calls.
#[cfg(test)]
pub(crate) mod testing {
    use std::cell::{Cell, RefCell};
    use std::collections::{BTreeMap, BTreeSet};
    use std::rc::Rc;

    use ramflux_desktop_core::{
        Account, Context, ContextId, DomainEvent, EventEnvelope, Lifecycle, MessagePayload, Moment,
        MomentKind, Participant, ParticipantId, SourceStatus, Timestamp,
    };
    use ramflux_desktop_sdk::translate::{app_lock_of, lock_report_of};
    use serde_json::{Value, json};

    use super::*;
    use crate::notify::{Finish, Notifier};

    /// The secret every fixture message carries.
    pub(crate) const SECRET: &str = "the vault code is 4417";

    /// Where the fixtures' sleep-counting clock stands when they start.
    pub(crate) const T0: Duration = Duration::from_secs(1_000);

    /// A view whose state the test sets. Its daemon's connection and lock
    /// reports come only from events applied to its daemon store.
    pub(crate) struct FixedView {
        pub(crate) daemon: Option<Store>,
        pub(crate) own: BTreeMap<AccountId, Store>,
        pub(crate) active: bool,
        pub(crate) active_account: Option<AccountId>,
        pub(crate) held: BTreeSet<AccountId>,
        /// Now, on the sleep-counting clock.
        pub(crate) boot: Option<Duration>,
    }

    impl ShowView for FixedView {
        fn daemon(&self) -> Option<&Store> {
            self.daemon.as_ref()
        }
        fn boot_now(&self) -> Option<Duration> {
            self.boot
        }
        fn window_active(&self) -> bool {
            self.active
        }
        fn active_account(&self) -> Option<&AccountId> {
            self.active_account.as_ref()
        }
        fn own(&self, account: &AccountId) -> Option<&Store> {
            self.own.get(account)
        }
        fn resume_held(&self, account: &AccountId) -> bool {
            self.held.contains(account)
        }
    }

    /// Applies `event` to `store` as its next envelope.
    pub(crate) fn put(store: &mut Store, event: DomainEvent) {
        let env = EventEnvelope::new(store.last_seq() + 1, Timestamp(1_000_000_000), event);
        store.apply(&env).expect("apply");
    }

    fn account_event(id: &str, me: Option<&str>) -> DomainEvent {
        let account: Account = serde_json::from_value(json!({
            "id": id, "label": id, "lock_state": "Unlocked", "self_participant_id": me,
        }))
        .expect("account");
        DomainEvent::AccountUpdated(account)
    }

    /// Applies what the bridge delivers for one daemon lock `body` of
    /// `account` received at `at` (the sleep-counting clock): the lock, and
    /// the report of it, both through the real parsers.
    pub(crate) fn report(store: &mut Store, account: &str, body: &Value, at: Option<Duration>) {
        let account_id = AccountId::new(account);
        let lock = app_lock_of(body);
        put(store, DomainEvent::AppLockChanged { account_id: account_id.clone(), lock });
        let report = lock_report_of(body, at);
        put(store, DomainEvent::AppLockReported { account_id, report });
    }

    /// A daemon body: the lock on and open, nothing counting down.
    pub(crate) fn open_body() -> Value {
        json!({"enabled": true, "state": "unlocked", "remaining_ms": 0})
    }

    /// A daemon body: the lock on and engaged.
    pub(crate) fn locked_body() -> Value {
        json!({"enabled": true, "state": "locked", "reason": "manual", "remaining_ms": 0})
    }

    /// A daemon body: the lock on and counting down `ms`.
    pub(crate) fn armed_body(ms: u64) -> Value {
        json!({"enabled": true, "state": "armed", "remaining_ms": ms, "timeout_ms": ms})
    }

    /// The daemon's connection changes to `status`.
    pub(crate) fn connection(store: &mut Store, status: SourceStatus) {
        put(store, DomainEvent::SourceStatusChanged(status));
    }

    /// The store of `account`'s own session: itself, a person and an agent,
    /// and direct conversations `c0` to `c11`.
    pub(crate) fn own_store(account: &str) -> Store {
        let mut store = Store::new();
        put(&mut store, account_event(account, Some("me")));
        for (id, name, kind) in
            [("me", "Me", "Human"), ("mira", "Mira Okafor", "Human"), ("aide", "Aide", "Agent")]
        {
            let participant: Participant =
                serde_json::from_value(json!({"id": id, "kind": kind, "display": name}))
                    .expect("participant");
            put(&mut store, DomainEvent::ParticipantUpserted(participant));
        }
        for n in 0..12 {
            context(&mut store, &format!("c{n}"), "Direct", false);
        }
        store
    }

    /// Adds or changes a conversation.
    pub(crate) fn context(store: &mut Store, id: &str, kind: &str, muted: bool) {
        let context: Context = serde_json::from_value(json!({
            "id": id, "kind": kind, "title": format!("{id} title"), "muted": muted,
        }))
        .expect("context");
        put(store, DomainEvent::ContextUpserted(context));
    }

    /// Adds a message from `origin` to `conversation` with `text`.
    pub(crate) fn message(
        store: &mut Store,
        id: &str,
        conversation: &str,
        origin: &str,
        text: &str,
    ) {
        let moment = Moment {
            journal: None,
            id: MomentId::new(id),
            context_id: ContextId::new(conversation),
            origin: ParticipantId::new(origin),
            at: Timestamp(1_000_000_000),
            kind: MomentKind::Message(MessagePayload {
                text: text.into(),
                ..MessagePayload::default()
            }),
            lifecycle: Lifecycle::Done,
            order: None,
        };
        put(store, DomainEvent::MomentAdded(Box::new(moment)));
    }

    /// Deletes message `id` (it becomes a tombstone).
    pub(crate) fn delete(store: &mut Store, id: &str) {
        let kind = MomentKind::Message(MessagePayload { tombstone: true, ..Default::default() });
        put(
            store,
            DomainEvent::MomentUpdated {
                moment_id: MomentId::new(id),
                lifecycle: None,
                kind: Some(kind),
            },
        );
    }

    /// Blocks participant `id`.
    pub(crate) fn block(store: &mut Store, id: &str) {
        let participant: Participant = serde_json::from_value(json!({
            "id": id, "kind": "Human", "display": "Mira Okafor", "link": "Blocked",
        }))
        .expect("participant");
        put(store, DomainEvent::ParticipantUpserted(participant));
    }

    /// A daemon store, connected, that knows `accounts` (no lock read yet).
    pub(crate) fn connected_daemon(accounts: &[&str]) -> Store {
        let mut daemon = Store::new();
        connection(&mut daemon, SourceStatus::Connected);
        for id in accounts {
            put(&mut daemon, account_event(id, None));
        }
        daemon
    }

    /// Accounts `acct-a` and `acct-b`, both open, their locks on and open
    /// (reported at [`T0`]), a connected daemon and the window in the
    /// background, at [`T0`].
    pub(crate) fn allowed() -> FixedView {
        let mut daemon = connected_daemon(&["acct-a", "acct-b"]);
        let mut own = BTreeMap::new();
        for id in ["acct-a", "acct-b"] {
            report(&mut daemon, id, &open_body(), Some(T0));
            own.insert(AccountId::new(id), own_store(id));
        }
        FixedView {
            daemon: Some(daemon),
            own,
            active: false,
            active_account: None,
            held: BTreeSet::new(),
            boot: Some(T0),
        }
    }

    /// A view that allows nothing (no daemon, the window active, no lock
    /// known, no session, no clock).
    pub(crate) fn refusing() -> FixedView {
        FixedView {
            daemon: None,
            own: BTreeMap::new(),
            active: true,
            active_account: None,
            held: BTreeSet::new(),
            boot: None,
        }
    }

    impl FixedView {
        /// The daemon store (which must exist).
        pub(crate) fn daemon_mut(&mut self) -> &mut Store {
            self.daemon.as_mut().expect("a daemon store")
        }

        /// Applies one daemon lock `body` of `account`, received now.
        pub(crate) fn report(&mut self, account: &str, body: &Value) {
            let at = self.boot;
            report(self.daemon_mut(), account, body, at);
        }

        /// The own store of `account` (which must have one).
        pub(crate) fn store(&mut self, account: &AccountId) -> &mut Store {
            self.own.get_mut(account).expect("an open account")
        }

        /// A message `moment` in `conversation` of `account`, from Mira,
        /// with `text`, and its candidate.
        pub(crate) fn say(
            &mut self,
            account: &AccountId,
            conversation: &str,
            moment: &str,
            text: &str,
        ) -> Candidate {
            message(self.store(account), moment, conversation, "mira", text);
            candidate(conversation, moment)
        }
    }

    /// The candidate for message `moment` in `conversation`.
    pub(crate) fn candidate(conversation: &str, moment: &str) -> Candidate {
        Candidate {
            kind: NoticeKind::Message,
            conversation: ContextId::new(conversation),
            moment: MomentId::new(moment),
        }
    }

    /// What the platform sender was asked.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) enum Call {
        Show(Tag, Shown),
        Withdraw(Vec<Tag>),
    }

    /// The platform seam: records what it was asked, and how often it was
    /// asked to finish (only after a withdrawal).
    #[derive(Clone, Default)]
    pub(crate) struct FakeSender(pub(crate) Rc<RefCell<Vec<Call>>>, pub(crate) Rc<Cell<u32>>);

    impl Notifier for FakeSender {
        fn show(&self, tag: Tag, admitted: &Admitted) {
            self.0.borrow_mut().push(Call::Show(tag, admitted.shown().clone()));
        }
        fn withdraw(&self, tags: &[Tag]) {
            self.0.borrow_mut().push(Call::Withdraw(tags.to_vec()));
        }
        fn finish(&self) -> Finish {
            let finished = self.1.clone();
            let withdrawn = self.0.borrow().iter().any(|c| matches!(c, Call::Withdraw(_)));
            Box::pin(async move {
                if withdrawn {
                    finished.set(finished.get() + 1);
                }
            })
        }
    }

    impl FakeSender {
        /// The shows recorded so far.
        pub(crate) fn shows(&self) -> Vec<(Tag, Shown)> {
            self.0
                .borrow()
                .iter()
                .filter_map(|c| match c {
                    Call::Show(tag, shown) => Some((*tag, shown.clone())),
                    Call::Withdraw(_) => None,
                })
                .collect()
        }

        /// Every withdrawal recorded so far, one entry per call.
        pub(crate) fn withdrawals(&self) -> Vec<Vec<Tag>> {
            self.0
                .borrow()
                .iter()
                .filter_map(|c| match c {
                    Call::Withdraw(tags) => Some(tags.clone()),
                    Call::Show(..) => None,
                })
                .collect()
        }

        /// Every tag withdrawn so far, sorted.
        pub(crate) fn withdrawn(&self) -> Vec<Tag> {
            let mut tags: Vec<Tag> = self.withdrawals().into_iter().flatten().collect();
            tags.sort_unstable();
            tags
        }

        /// Forgets what was recorded.
        pub(crate) fn clear(&self) {
            self.0.borrow_mut().clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ramflux_desktop_sdk::local::NotificationStore;

    use super::testing::*;
    use super::*;
    use crate::notify::{
        COOL_DOWN, Notifications, RATE_CAP, RATE_WINDOW, flush_now, offer_now, sweep,
    };

    fn service(level: PreviewLevel) -> (Notifications, FakeSender) {
        let fake = FakeSender::default();
        let mut service =
            Notifications::new(Box::new(fake.clone()), NotificationStore::in_memory());
        service.set_level(level);
        (service, fake)
    }

    fn a() -> AccountId {
        AccountId::new("acct-a")
    }

    fn b() -> AccountId {
        AccountId::new("acct-b")
    }

    fn secs(t0: Instant, n: u64) -> Instant {
        t0 + Duration::from_secs(n)
    }

    /// The gate alone, as in an offer's drain, without the sweep that runs
    /// before it in a flush: it refuses by itself.
    fn gate_alone(service: &mut Notifications, view: &FixedView, now: Instant) {
        let level = service.preview();
        service.gate.present_due(&mut service.ledger, view, level, now);
    }

    /// A shows c1/m1 (tag 0) and holds c1/m2 back for the cool-down.
    fn shown_then_held(view: &mut FixedView) -> (Notifications, FakeSender, Instant) {
        let (mut service, fake) = service(PreviewLevel::SenderAndText);
        let t0 = Instant::now();
        let first = view.say(&a(), "c1", "m1", "one");
        offer_now(&mut service, &a(), vec![first], view, t0);
        assert_eq!(fake.shows().len(), 1);
        let second = view.say(&a(), "c1", "m2", "two");
        offer_now(&mut service, &a(), vec![second], view, secs(t0, 5));
        assert_eq!(fake.shows().len(), 1, "held back by the cool-down");
        assert!(service.ledger().next_due().is_some());
        (service, fake, t0)
    }

    #[test]
    fn held_back_then_locked_is_never_shown() {
        let mut view = allowed();
        let (mut service, fake, t0) = shown_then_held(&mut view);
        view.report("acct-a", &locked_body());
        gate_alone(&mut service, &view, secs(t0, 15));
        assert_eq!(fake.shows().len(), 1, "the gate alone refuses");
        flush_now(&mut service, &view, secs(t0, 15));
        assert_eq!(fake.shows().len(), 1, "no show after the lock");
        assert_eq!(fake.withdrawn(), vec![0]);
        assert!(service.ledger().tags_of(&a()).is_empty());
        flush_now(&mut service, &view, secs(t0, 60));
        assert_eq!(fake.shows().len(), 1);
    }

    #[test]
    fn held_back_by_the_cap_then_lock_unknown_is_dropped() {
        let mut view = allowed();
        let (mut service, fake) = service(PreviewLevel::SenderOnly);
        let t0 = Instant::now();
        let all: Vec<Candidate> = (0..=RATE_CAP)
            .map(|n| view.say(&a(), &format!("c{n}"), &format!("m{n}"), "hi"))
            .collect();
        offer_now(&mut service, &a(), all, &view, t0);
        assert_eq!(fake.shows().len(), RATE_CAP, "the ninth is held by the cap");
        // The daemon's store knows A but not its lock.
        view.daemon = Some(connected_daemon(&["acct-a"]));
        gate_alone(&mut service, &view, t0 + RATE_WINDOW);
        assert_eq!(fake.shows().len(), RATE_CAP, "the gate alone refuses");
        flush_now(&mut service, &view, t0 + RATE_WINDOW);
        assert_eq!(fake.shows().len(), RATE_CAP);
        let delivered: Vec<Tag> = (0..RATE_CAP as Tag).collect();
        assert_eq!(fake.withdrawn(), delivered);
        assert_eq!(service.ledger().next_due(), None);
    }

    #[test]
    fn held_back_under_the_resume_hold_is_dropped() {
        let mut view = allowed();
        let (mut service, fake, t0) = shown_then_held(&mut view);
        view.held.insert(a());
        gate_alone(&mut service, &view, secs(t0, 15));
        assert_eq!(fake.shows().len(), 1, "the gate alone refuses");
        flush_now(&mut service, &view, secs(t0, 15));
        assert_eq!(fake.shows().len(), 1);
        assert_eq!(fake.withdrawn(), vec![0]);
    }

    #[test]
    fn held_back_without_a_live_daemon_is_dropped() {
        let mut view = allowed();
        let (mut service, fake, t0) = shown_then_held(&mut view);
        let other = view.say(&b(), "c1", "b1", "hi");
        offer_now(&mut service, &b(), vec![other], &view, secs(t0, 6));
        assert_eq!(fake.shows().len(), 2);
        connection(view.daemon_mut(), ramflux_desktop_core::SourceStatus::Disconnected);
        gate_alone(&mut service, &view, secs(t0, 15));
        assert_eq!(fake.shows().len(), 2, "the gate alone refuses");
        flush_now(&mut service, &view, secs(t0, 15));
        assert_eq!(fake.shows().len(), 2);
        assert_eq!(fake.withdrawn(), vec![0, 1], "both accounts' cards");
        assert!(service.ledger().is_empty());
    }

    #[test]
    fn held_back_after_sign_out_is_dropped() {
        let mut view = allowed();
        let (mut service, fake, t0) = shown_then_held(&mut view);
        view.own.remove(&a());
        gate_alone(&mut service, &view, secs(t0, 15));
        assert_eq!(fake.shows().len(), 1, "the gate alone refuses");
        flush_now(&mut service, &view, secs(t0, 15));
        assert_eq!(fake.shows().len(), 1);
        assert_eq!(fake.withdrawn(), vec![0]);
    }

    #[test]
    fn the_text_is_composed_at_show_time() {
        let mut view = allowed();
        let (mut service, fake) = service(PreviewLevel::Generic);
        let t0 = Instant::now();
        let first = view.say(&a(), "c1", "m1", "first words");
        offer_now(&mut service, &a(), vec![first], &view, t0);
        let shown = fake.shows();
        assert!(!shown[0].1.body.contains("first words") && !shown[0].1.summary.contains("Mira"));
        let second = view.say(&a(), "c1", "m2", SECRET);
        offer_now(&mut service, &a(), vec![second], &view, secs(t0, 1));
        service.set_level(PreviewLevel::SenderAndText);
        flush_now(&mut service, &view, secs(t0, 15));
        let shown = fake.shows();
        assert_eq!(shown.len(), 2);
        assert_eq!(shown[1].0, 0, "replaced in place");
        assert_eq!(shown[1].1.body, SECRET, "composed now, at the level in force");
        // Held at the text level, then the level is lowered: nothing waits
        // and nothing with text is shown later.
        let third = view.say(&a(), "c1", "m3", "late secret");
        offer_now(&mut service, &a(), vec![third], &view, secs(t0, 20));
        assert!(service.ledger().next_due().is_some());
        service.set_level(PreviewLevel::SenderOnly);
        assert_eq!(service.ledger().next_due(), None);
        flush_now(&mut service, &view, secs(t0, 60));
        assert!(fake.shows().iter().all(|(_, s)| !s.body.contains("late secret")));
        assert_eq!(fake.shows().len(), 2);
    }

    #[test]
    fn deleted_muted_or_blocked_while_held_is_dropped() {
        type Change = fn(&mut FixedView);
        let cases: [(&str, Change); 3] = [
            ("deleted", |v| delete(v.store(&a()), "m2")),
            ("muted", |v| context(v.store(&a()), "c1", "Direct", true)),
            ("blocked", |v| block(v.store(&a()), "mira")),
        ];
        for (name, change) in cases {
            let mut view = allowed();
            let (mut service, fake, t0) = shown_then_held(&mut view);
            change(&mut view);
            flush_now(&mut service, &view, secs(t0, 15));
            assert_eq!(fake.shows().len(), 1, "{name}: not shown");
            assert_eq!(service.ledger().next_due(), None, "{name}: dropped");
        }
    }

    #[test]
    fn a_blocked_sender_never_notifies() {
        let mut view = allowed();
        let (mut service, fake) = service(PreviewLevel::SenderAndText);
        context(view.store(&a()), "g1", "Group", false);
        block(view.store(&a()), "mira");
        let blocked = view.say(&a(), "g1", "m1", SECRET);
        offer_now(&mut service, &a(), vec![blocked], &view, Instant::now());
        assert!(fake.shows().is_empty());
        assert!(service.ledger().is_empty());
    }

    #[test]
    fn the_same_message_is_never_presented_twice() {
        let mut view = allowed();
        let (mut service, fake) = service(PreviewLevel::SenderOnly);
        let t0 = Instant::now();
        let first = view.say(&a(), "c1", "m1", "hi");
        offer_now(&mut service, &a(), vec![first], &view, t0);
        offer_now(&mut service, &a(), vec![candidate("c1", "m1")], &view, t0 + COOL_DOWN);
        flush_now(&mut service, &view, t0 + COOL_DOWN * 2);
        assert_eq!(fake.shows().len(), 1);
    }

    #[test]
    fn a_refused_notice_does_not_use_the_cap() {
        let mut view = allowed();
        let (mut service, fake) = service(PreviewLevel::SenderOnly);
        let t0 = Instant::now();
        view.report("acct-a", &locked_body());
        let refused: Vec<Candidate> = (0..RATE_CAP)
            .map(|n| view.say(&a(), &format!("c{n}"), &format!("r{n}"), "hi"))
            .collect();
        offer_now(&mut service, &a(), refused, &view, t0);
        assert!(fake.shows().is_empty());
        view.report("acct-a", &open_body());
        let admitted: Vec<Candidate> = (0..RATE_CAP)
            .map(|n| view.say(&a(), &format!("c{n}"), &format!("s{n}"), "hi"))
            .collect();
        offer_now(&mut service, &a(), admitted, &view, secs(t0, 1));
        assert_eq!(fake.shows().len(), RATE_CAP, "within the same window");
    }

    #[test]
    fn incoming_call_notification_is_admitted_while_ringing_and_withdrawn_when_answered_or_ended() {
        use std::collections::BTreeMap;

        use ramflux_desktop_core::{
            Call as DomainCall, CallDirection, CallId, CallState, ContextId, DomainEvent,
            ParticipantId, Timestamp,
        };

        let mut view = allowed();
        let (mut service, fake) = service(PreviewLevel::SenderOnly);
        let t0 = Instant::now();
        let call_id = CallId::new("call-bg-1");
        let ringing = DomainCall {
            id: call_id.clone(),
            context_id: ContextId::new("c1"),
            peer: ParticipantId::new("mira"),
            caller: ParticipantId::new("mira"),
            direction: CallDirection::Incoming,
            state: CallState::IncomingRinging,
            version: 1,
            started_at: Timestamp(1_000),
            answered_at: None,
            ended_at: None,
            failure_reason: None,
            video_offered: false,
            video_negotiated: false,
            local_video_enabled: false,
            peer_video_enabled: false,
            local_receive_enabled: false,
            peer_receive_enabled: false,
            local_revision: 0,
            peer_revision: 0,
            max_rung: 0,
            order: None,
        };
        put(view.store(&a()), DomainEvent::CallUpserted(ringing.clone()));
        let arrived =
            incoming::Arrivals { announced: BTreeMap::new(), calls: [call_id.clone()].into() };
        let offers = incoming::decide(&mut service, &view, Some(&b()), &[(a(), arrived)], t0);
        assert_eq!(offers.len(), 1);
        assert_eq!(offers[0].0, a());
        assert_eq!(offers[0].1.len(), 1);
        assert_eq!(offers[0].1[0].kind, NoticeKind::Call);
        for (account, found) in offers {
            offer_now(&mut service, &account, found, &view, t0);
        }
        let shows = fake.shows();
        assert_eq!(shows.len(), 1, "background incoming call emits OS notification");
        assert_eq!(shows[0].1.urgency, crate::notify::Urgency::Critical);
        assert!(shows[0].1.summary.contains("Mira Okafor"));

        // Leaving IncomingRinging (e.g. answered -> Active) withdraws the call notification.
        let active = DomainCall {
            state: CallState::Active,
            version: 2,
            answered_at: Some(Timestamp(2_000)),
            ..ringing
        };
        put(view.store(&a()), DomainEvent::CallUpserted(active));
        let offers = incoming::decide(&mut service, &view, Some(&b()), &[], secs(t0, 1));
        assert!(offers.is_empty());
        assert_eq!(fake.withdrawn(), vec![0], "call notification withdrawn once no longer ringing");
        assert!(service.ledger().is_empty());
    }

    /// One account's state before a transition: A has a delivered card
    /// (tag 0), a card with a replacement held back (tag 1), a card the
    /// platform reported closed (tag 2) and an announcement waiting for its
    /// row; B has one card (tag 3).
    fn busy(view: &mut FixedView) -> (Notifications, FakeSender) {
        let (mut service, fake) = service(PreviewLevel::SenderOnly);
        let t0 = Instant::now();
        let first = vec![
            view.say(&a(), "c1", "m1", "x"),
            view.say(&a(), "c2", "m2", "x"),
            view.say(&a(), "c3", "m3", "x"),
        ];
        offer_now(&mut service, &a(), first, view, t0);
        let other = view.say(&b(), "c1", "b1", "x");
        offer_now(&mut service, &b(), vec![other], view, t0);
        let held = view.say(&a(), "c2", "m4", "x");
        offer_now(&mut service, &a(), vec![held], view, secs(t0, 1));
        service.ledger.closed(2);
        let seen = service.fresh.of(&a());
        seen.hold_for_test(&MomentId::new("waiting"), 999, t0);
        assert_eq!(fake.shows().len(), 4);
        fake.clear();
        (service, fake)
    }

    #[test]
    fn every_disallow_transition_takes_everything_back() {
        type Change = fn(&mut FixedView);
        let cases: [(&str, Change, bool); 6] = [
            ("lock engaged in the daemon store", |v| v.report("acct-a", &locked_body()), false),
            (
                "lock engaged in own",
                |v| {
                    let own = v.store(&a());
                    report(own, "acct-a", &locked_body(), Some(T0));
                },
                false,
            ),
            (
                "lock unknown",
                |v| {
                    let mut daemon = connected_daemon(&["acct-a", "acct-b"]);
                    report(&mut daemon, "acct-b", &open_body(), Some(T0));
                    v.daemon = Some(daemon);
                },
                false,
            ),
            ("resume hold", |v| assert!(v.held.insert(a())), false),
            ("session gone", |v| assert!(v.own.remove(&a()).is_some()), false),
            (
                "daemon lost",
                |v| connection(v.daemon_mut(), ramflux_desktop_core::SourceStatus::Disconnected),
                true,
            ),
        ];
        // Each through the store wake and through the timer flush.
        type Path = fn(&mut Notifications, &FixedView);
        let paths: [(&str, Path); 2] = [
            ("wake", |service, view| {
                let offers = incoming::decide(service, view, None, &[], Instant::now());
                assert!(offers.is_empty());
            }),
            ("flush", |service, view| flush_now(service, view, Instant::now())),
        ];
        for ((case, change, everyone), (path, run)) in
            cases.iter().flat_map(|c| paths.iter().map(move |p| (c, p)))
        {
            let name = format!("{case} via {path}");
            let mut view = allowed();
            let (mut service, fake) = busy(&mut view);
            change(&mut view);
            run(&mut service, &view);
            let mut expected = vec![0, 1, 2];
            if *everyone {
                expected.push(3);
            }
            let calls = fake.withdrawals();
            let of_a = calls.first().cloned().unwrap_or_default();
            assert_eq!(of_a, vec![0, 1, 2], "{name}: one withdrawal with all of A's");
            assert_eq!(fake.withdrawn(), expected, "{name}");
            assert!(service.ledger().tags_of(&a()).is_empty(), "{name}");
            assert_eq!(service.fresh.of(&a()).pending_len(), 0, "{name}");
            assert!(fake.shows().is_empty(), "{name}");
            if *everyone {
                assert!(service.ledger().is_empty(), "{name}");
            } else {
                assert_eq!(service.ledger().tags_of(&b()), vec![3], "{name}: B untouched");
            }
        }
    }

    #[test]
    fn a_card_reported_closed_is_still_taken_back_at_lock() {
        let mut view = allowed();
        let (mut service, fake) = service(PreviewLevel::SenderOnly);
        let first = view.say(&a(), "c1", "m1", "x");
        offer_now(&mut service, &a(), vec![first], &view, Instant::now());
        service.ledger.closed(0);
        view.report("acct-a", &locked_body());
        sweep(&mut service, &view);
        assert_eq!(fake.withdrawals(), vec![vec![0]]);
    }

    #[test]
    fn the_resume_hold_spares_an_account_without_a_lock() {
        let mut view = allowed();
        let (mut service, fake) = service(PreviewLevel::SenderOnly);
        let first = view.say(&a(), "c1", "m1", "x");
        offer_now(&mut service, &a(), vec![first], &view, Instant::now());
        view.report("acct-a", &serde_json::json!({"enabled": false, "state": "unlocked"}));
        view.held.insert(a());
        sweep(&mut service, &view);
        assert!(fake.withdrawals().is_empty(), "nothing to reveal without a lock");
        assert_eq!(service.ledger().tags_of(&a()), vec![0]);
    }

    /// `allows(A)` with the sleep-counting clock at `T0 + ms`.
    fn allows_at(view: &mut FixedView, ms: u64) -> bool {
        view.boot = Some(T0 + Duration::from_millis(ms));
        allows(view, &a())
    }

    #[test]
    fn before_the_deadline_the_same_report_still_vouches() {
        let mut view = allowed();
        view.report("acct-a", &armed_body(300_000));
        assert!(allows_at(&mut view, 100_000));
        assert!(!allows_at(&mut view, 299_500), "at the deadline, less the guard");
        assert!(!allows_at(&mut view, 200_000), "too old, though before the deadline");
        // A new report vouches again, until its own deadline less the guard.
        view.boot = Some(T0 + Duration::from_secs(180));
        view.report("acct-a", &armed_body(120_000));
        assert!(allows_at(&mut view, 200_000));
        assert!(allows_at(&mut view, 298_900), "a guard of one second, no more");
        assert!(!allows_at(&mut view, 299_500), "within the guard of the deadline");
        // B, whose lock does not count down, is unaffected by time.
        view.boot = Some(T0 + Duration::from_secs(3 * 3_600));
        assert!(allows(&view, &b()));
    }

    #[test]
    fn a_clock_that_went_back_or_failed_does_not_vouch() {
        let mut view = allowed();
        view.report("acct-a", &armed_body(300_000));
        assert!(allows_at(&mut view, 1_000), "a fresh report vouches");
        view.boot = Some(T0 - Duration::from_secs(1));
        assert!(!allows(&view, &a()), "the clock went back");
        view.boot = None;
        assert!(!allows(&view, &a()), "the clock is unavailable now");
        // The bridge could not read the clock when the report came.
        report(view.daemon_mut(), "acct-a", &armed_body(300_000), None);
        view.boot = Some(T0);
        assert!(!allows(&view, &a()), "a report without a time");
        view.boot = Some(Duration::from_secs(10));
        assert!(!allows(&view, &a()), "a report without a time, early after boot");
        // A report stamped at the very start of the clock, and no clock now.
        report(view.daemon_mut(), "acct-a", &armed_body(300_000), Some(Duration::ZERO));
        view.boot = None;
        assert!(!allows(&view, &a()), "no clock now, whatever the report's time");
    }

    #[test]
    fn the_lock_rule_never_reads_the_wall_clock() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let wall = concat!("System", "Time");
        for path in [
            root.join("src/notify/gate.rs"),
            root.join("../ramflux-desktop-sdk/src/clock.rs"),
            root.join("../ramflux-desktop-core/src/model/account.rs"),
        ] {
            let text = std::fs::read_to_string(&path).expect("read");
            assert!(!text.contains(wall), "{} reads the wall clock", path.display());
        }
    }

    #[test]
    fn admitted_never_prints_its_text() {
        let notice = crate::notify::Notice {
            kind: NoticeKind::Message,
            sender: Some(SECRET.to_owned()),
            text: Some(SECRET.to_owned()),
            ..Default::default()
        };
        let shown = compose(&notice, PreviewLevel::SenderAndText);
        assert!(shown.body.contains(SECRET) && shown.summary.contains(SECRET));
        let printed = format!("{:?}", Admitted { shown });
        assert!(!printed.contains(SECRET), "{printed}");
        assert!(!printed.contains("4417"), "{printed}");
    }

    #[test]
    fn only_the_gate_can_admit() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        let mut dirs = vec![root.join("src"), root.join("tests")];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).expect("read dir").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    files.push(path);
                }
            }
        }
        let gate = root.join("src/notify/gate.rs");
        let notify = root.join("src/notify");
        assert!(files.contains(&gate));
        let (build_brace, build_paren) = (concat!("Admitted", " {"), concat!("Admitted", "("));
        let call = concat!(".", "show(");
        for path in files.iter().filter(|p| **p != gate) {
            let text = std::fs::read_to_string(path).expect("read");
            assert!(
                !text.contains(build_brace) && !text.contains(build_paren),
                "{} builds an admitted notification",
                path.display()
            );
            for line in text.lines() {
                let lower = line.to_lowercase();
                assert!(
                    !(line.contains(call) && lower.contains("admitted")),
                    "{} shows an admitted notification: {line}",
                    path.display()
                );
            }
            if path.starts_with(&notify) {
                assert!(!text.contains(call), "{} calls show", path.display());
            }
        }
    }

    #[test]
    fn background_account_call_is_admitted_while_window_is_active_on_another_account() {
        use ramflux_desktop_core::{
            Call as DomainCall, CallDirection, CallId, CallState, ContextId, DomainEvent,
            ParticipantId, Timestamp,
        };

        let mut view = allowed();
        view.active = true;
        view.active_account = Some(b());

        // Ordinary message on background account A is still suppressed when window is active.
        let msg = view.say(&a(), "c1", "m-bg", "hello");
        assert!(
            admit(&view, PreviewLevel::SenderAndText, &a(), &msg, None).is_none(),
            "ordinary background message stays suppressed while window is active"
        );

        // Incoming ringing call on background account A IS admitted even though window is active on B.
        let call_id = CallId::new("call-bg-active-win");
        let ringing = DomainCall {
            id: call_id.clone(),
            context_id: ContextId::new("c1"),
            peer: ParticipantId::new("mira"),
            caller: ParticipantId::new("mira"),
            direction: CallDirection::Incoming,
            state: CallState::IncomingRinging,
            version: 1,
            started_at: Timestamp(1_000),
            answered_at: None,
            ended_at: None,
            failure_reason: None,
            video_offered: false,
            video_negotiated: false,
            local_video_enabled: false,
            peer_video_enabled: false,
            local_receive_enabled: false,
            peer_receive_enabled: false,
            local_revision: 0,
            peer_revision: 0,
            max_rung: 0,
            order: None,
        };
        put(view.store(&a()), DomainEvent::CallUpserted(ringing));
        let call_cand = Candidate {
            kind: NoticeKind::Call,
            conversation: ContextId::new("c1"),
            moment: DomainCall::moment_id(&call_id),
        };
        let shown = admit(&view, PreviewLevel::SenderAndText, &a(), &call_cand, None)
            .expect("background account call admitted while another account is active");
        assert_eq!(shown.urgency, crate::notify::Urgency::Critical);

        // Once account A itself becomes the active account, the active window suppresses OS notice.
        view.active_account = Some(a());
        assert!(
            admit(&view, PreviewLevel::SenderAndText, &a(), &call_cand, None).is_none(),
            "active account call uses in-window card instead of duplicate OS notice"
        );
    }
}
