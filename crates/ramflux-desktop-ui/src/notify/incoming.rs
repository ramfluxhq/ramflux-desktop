// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! What raises a notification: a message the daemon announced as received
//! from the network, in a direct or group conversation, while the window is
//! not the active one; and what takes notifications back.
//!
//! [`notices`] is the decision, pure and unit-tested; [`wake`] runs it once
//! per wake of the store handle, after every session of that wake (the
//! daemon's included) has applied its changes, so an app lock and a message
//! arriving together never notify. Rules:
//!
//! - **New** is what the daemon says arrived, never what a row looks like:
//!   only a message named by a `message.received` or
//!   `group.message.received` announcement ([`Arrivals::announced`]) whose
//!   journal sequence is above the journal position of the account's first
//!   snapshot in this process ([`Seen`]) may notify, once per message. A row
//!   that reaches the store any other way (a page, a change read after an
//!   edit, a reaction or a receipt, an unsupported row becoming readable)
//!   never notifies by itself: a row's journal position is its *last
//!   change*, so an old message someone reacted to would otherwise look new.
//!   History, a restart, a reconnect and a reload of the session therefore
//!   never notify; what arrived while the laptop slept does, as one
//!   notification per conversation (the newest).
//! - An announcement usually comes before its row (the row is read because
//!   of it). The announced id then waits in a bounded per-account set
//!   ([`PENDING_CAP`] ids, each for at most [`PENDING_TTL`]) and is decided
//!   when its row is in the store, so the banner can carry what the preview
//!   level allows. The set is dropped when the account locks, signs out or
//!   is removed, and when the window switches accounts.
//! - Only a message written by someone else, not deleted, in a direct or
//!   group conversation that is not muted.
//! - Nothing at all for an account whose app lock is engaged, whose lock
//!   state is not known yet, or whose content waits for the daemon after
//!   the window came back ([`may_show`]); and nothing while the window is
//!   the active one, or without a live daemon. A message decided while
//!   nothing may be shown is never shown later.
//! - One notice per conversation per wake (the newest), at most
//!   [`MAX_PER_BATCH`] conversations; the [`super::Ledger`] adds the
//!   cool-down and the caps.
//!
//! A notice carries the message text (from the store's body cache) only so
//! [`super::compose`] can show it when the device's preview level allows;
//! nothing here logs it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::{Duration, Instant};

use gpui_kit::{App, BorrowAppContext as _};
use ramflux_desktop_core::{
    AccountId, AppLockState, ContextKind, MessagePayload, MomentId, MomentKind, ParticipantKind,
    Store, selectors,
};

use super::{Notice, NoticeKind, Notifications};
use crate::app::StoreHandle;

/// The most conversations that raise a notice for one wake.
pub const MAX_PER_BATCH: usize = 5;

/// The most decided message ids remembered per account (the oldest are
/// forgotten first; an announcement at or below the baseline is held back
/// anyway).
pub const SEEN_CAP: usize = 20_000;

/// The most announced messages per account that wait for their row; past
/// it the oldest announcement is dropped (it never notifies).
pub const PENDING_CAP: usize = 64;

/// How long an announced message waits for its row before it is dropped
/// (it never notifies).
pub const PENDING_TTL: Duration = Duration::from_secs(120);

/// What one wake brought for one account.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Arrivals {
    /// The messages the daemon announced as received, with the journal
    /// sequence of each announcement.
    pub announced: BTreeMap<MomentId, u64>,
}

impl Arrivals {
    /// Whether nothing arrived.
    pub fn is_empty(&self) -> bool {
        self.announced.is_empty()
    }
}

/// What this process has seen of one account's messages.
#[derive(Debug, Default)]
pub struct Seen {
    /// The journal position of the account's first snapshot in this process.
    baseline: Option<u64>,
    /// Announced messages already decided (shown or not).
    decided: BTreeSet<MomentId>,
    order: VecDeque<MomentId>,
    /// Announced messages waiting for their row: sequence and since when.
    pending: BTreeMap<MomentId, (u64, Instant)>,
}

impl Seen {
    /// Records that `id` was decided.
    fn decide(&mut self, id: &MomentId) {
        if !self.decided.insert(id.clone()) {
            return;
        }
        self.order.push_back(id.clone());
        while self.order.len() > SEEN_CAP {
            if let Some(old) = self.order.pop_front() {
                self.decided.remove(&old);
            }
        }
    }

    /// Holds an announcement until its row arrives; the oldest announcement
    /// goes when the set is full.
    fn hold(&mut self, id: &MomentId, sequence: u64, now: Instant) {
        if self.decided.contains(id) || self.pending.contains_key(id) {
            return;
        }
        while self.pending.len() >= PENDING_CAP {
            let Some(oldest) =
                self.pending.iter().min_by_key(|(_, (seq, _))| *seq).map(|(id, _)| id.clone())
            else {
                break;
            };
            self.pending.remove(&oldest);
        }
        self.pending.insert(id.clone(), (sequence, now));
    }

    /// Drops every announcement still waiting for its row.
    pub fn drop_pending(&mut self) {
        self.pending.clear();
    }

    /// How many announcements wait for their row.
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// The journal position history ends at, once known.
    pub fn baseline(&self) -> Option<u64> {
        self.baseline
    }
}

/// What this process has seen, per account, for its whole lifetime (a
/// reload or a lock of a session keeps it).
#[derive(Debug, Default)]
pub struct Freshness {
    accounts: BTreeMap<AccountId, Seen>,
    /// The account the window rendered at the last wake.
    active: Option<AccountId>,
}

impl Freshness {
    /// The record of `account`.
    pub fn of(&mut self, account: &AccountId) -> &mut Seen {
        self.accounts.entry(account.clone()).or_default()
    }

    /// Accounts with announcements waiting for their row.
    pub fn waiting(&self) -> Vec<AccountId> {
        self.accounts
            .iter()
            .filter(|(_, s)| !s.pending.is_empty())
            .map(|(a, _)| a.clone())
            .collect()
    }

    /// Drops every waiting announcement of every account.
    pub fn drop_all_pending(&mut self) {
        for seen in self.accounts.values_mut() {
            seen.drop_pending();
        }
    }

    /// Records the account the window renders; a switch drops every waiting
    /// announcement.
    pub fn rendered(&mut self, active: Option<&AccountId>) {
        if self.active.as_ref() != active {
            self.active = active.cloned();
            self.drop_all_pending();
        }
    }
}

/// Whether `account` may show anything now: its app lock is known and open
/// in the daemon's store (`entry`) and not engaged in its own store (`own`),
/// and its content does not wait for the daemon after the window came back.
pub fn may_show(entry: &Store, own: &Store, account: &AccountId, resume_held: bool) -> bool {
    !resume_held
        && entry.app_lock(account).is_some_and(|lock| lock.state == AppLockState::Unlocked)
        && !entry.app_locked(account)
        && !own.app_locked(account)
}

/// Whether what `account` shows must be taken back: its app lock engaged,
/// or it has no open session any more (locked, signed out or removed).
pub fn closed(entry: &Store, own: Option<&Store>, account: &AccountId) -> bool {
    match own {
        None => true,
        Some(own) => entry.app_locked(account) || own.app_locked(account),
    }
}

/// The notices the announcements in `arrived` call for, at most one per
/// conversation (the newest by announced sequence), oldest first.
///
/// An announcement above the baseline whose row is not in `store` yet waits
/// (see [`PENDING_CAP`], [`PENDING_TTL`]); one whose row is there is decided
/// now, whatever `show` says, and never again. The first snapshot's journal
/// position becomes the baseline; announcements before it is known, or at
/// or below it, are history.
///
/// `store` is the account's own store; `show` is whether the account may
/// show anything now ([`may_show`], and the window not the active one);
/// `now` ages the waiting announcements.
pub fn notices(
    store: &Store,
    seen: &mut Seen,
    show: bool,
    arrived: &Arrivals,
    now: Instant,
) -> Vec<Notice> {
    if seen.baseline.is_none() {
        seen.baseline = store.journal_snapshot();
    }
    seen.pending.retain(|_, (_, since)| now.saturating_duration_since(*since) < PENDING_TTL);
    if let Some(baseline) = seen.baseline {
        for (id, sequence) in &arrived.announced {
            if *sequence > baseline {
                seen.hold(id, *sequence, now);
            }
        }
    }
    let ready: Vec<(MomentId, u64)> = seen
        .pending
        .iter()
        .filter(|(id, _)| store.moment(id).is_some())
        .map(|(id, (sequence, _))| (id.clone(), *sequence))
        .collect();
    for (id, _) in &ready {
        seen.pending.remove(id);
        seen.decide(id);
    }
    // Without the account's own participant a message cannot be told from
    // one this account wrote: it is never guessed.
    let (true, Some(me)) = (show, selectors::self_participant(store)) else {
        return Vec::new();
    };
    let mut newest: BTreeMap<_, (u64, MomentId)> = BTreeMap::new();
    for (id, sequence) in ready {
        let Some(moment) = store.moment(&id) else { continue };
        let MomentKind::Message(MessagePayload { tombstone: false, .. }) = &moment.kind else {
            continue;
        };
        if moment.origin == me {
            continue;
        }
        let Some(context) = store.context(&moment.context_id) else { continue };
        if context.muted || !matches!(context.kind, ContextKind::Direct | ContextKind::Group) {
            continue;
        }
        let entry = newest.entry(moment.context_id.clone()).or_insert((sequence, id.clone()));
        if (sequence, &id) > (entry.0, &entry.1) {
            *entry = (sequence, id);
        }
    }
    let mut picked: Vec<_> = newest.into_iter().collect();
    picked.sort_by(|a, b| a.1.0.cmp(&b.1.0).then_with(|| a.0.cmp(&b.0)));
    picked
        .into_iter()
        .take(MAX_PER_BATCH)
        .filter_map(|(context_id, (_, id))| {
            let moment = store.moment(&id)?;
            let context = store.context(&context_id)?;
            let participant = store.participant(&moment.origin);
            Some(Notice {
                kind: NoticeKind::Message,
                conversation: Some(context_id),
                sender: participant.map(|p| p.display.clone()),
                agent: participant.is_some_and(|p| p.kind == ParticipantKind::Agent),
                group: (context.kind == ContextKind::Group).then(|| context.title.clone()),
                text: store.body(&id).map(str::to_owned),
            })
        })
        .collect()
}

/// Runs after every session of one wake applied its changes: takes back
/// what closed accounts and read conversations show, drops what closed
/// accounts (or an account switch) left waiting, and offers the notices the
/// announcements call for. `arrivals` are what each account's session
/// brought in this wake. Does nothing before [`super::install`].
pub fn wake(handle: &StoreHandle, arrivals: &[(AccountId, Arrivals)], cx: &mut App) {
    if !cx.has_global::<Notifications>() {
        return;
    }
    let entry = handle.entry_store();
    let quiet = !handle.is_live() || cx.active_window().is_some();
    let now = cx.background_executor().now();
    let mut offers = Vec::new();
    cx.update_global::<Notifications, _>(|service, _| {
        service.fresh.rendered(handle.active_account());
        for account in service.ledger.accounts() {
            let own = handle.account_store(&account);
            let commands = if closed(entry, own, &account) {
                service.ledger.withdraw_account(&account)
            } else {
                own.map(|own| service.ledger.reconcile_reads(&account, own)).unwrap_or_default()
            };
            service.run(commands);
        }
        for account in service.fresh.waiting() {
            if closed(entry, handle.account_store(&account), &account) {
                service.fresh.of(&account).drop_pending();
            }
        }
        // Accounts with something announced now or still waiting.
        let mut due: BTreeMap<AccountId, Arrivals> = service
            .fresh
            .waiting()
            .into_iter()
            .map(|account| (account, Arrivals::default()))
            .collect();
        for (account, arrived) in arrivals {
            due.entry(account.clone()).or_default().announced.extend(arrived.announced.clone());
        }
        for (account, arrived) in &due {
            let Some(own) = handle.account_store(account) else { continue };
            let show = !quiet && may_show(entry, own, account, handle.resume_holds(account));
            let found = notices(own, service.fresh.of(account), show, arrived, now);
            if !found.is_empty() {
                offers.push((account.clone(), found));
            }
        }
    });
    for (account, found) in offers {
        super::offer(&account, found, cx);
    }
}

#[cfg(test)]
mod tests {
    use ramflux_desktop_core::{
        Account, AppLock, Context, DomainEvent, EventEnvelope, Lifecycle, Moment, Participant,
        ParticipantId, Timestamp,
    };
    use ramflux_desktop_sdk::local::PreviewLevel;
    use serde_json::json;

    use super::*;
    use crate::notify::compose;
    use ramflux_desktop_core::ContextId;

    const NOW: Timestamp = Timestamp(1_000_000_000);
    const SECRET: &str = "the vault code is 4417";
    /// The journal position of the fixture's first snapshot.
    const SNAPSHOT: u64 = 100;

    struct Fixture {
        store: Store,
        seq: u64,
    }

    fn account_event(me: Option<&str>) -> DomainEvent {
        let account: Account = serde_json::from_value(json!({
            "id": "acct-1", "label": "Main", "lock_state": "Unlocked",
            "self_participant_id": me,
        }))
        .expect("account");
        DomainEvent::AccountUpdated(account)
    }

    fn lock_event(state: &str) -> DomainEvent {
        let lock: AppLock = serde_json::from_value(json!({
            "enabled": true, "timeout_ms": 0, "state": state, "reason": "timeout",
        }))
        .expect("lock");
        DomainEvent::AppLockChanged { account_id: AccountId::new("acct-1"), lock }
    }

    fn account() -> AccountId {
        AccountId::new("acct-1")
    }

    impl Fixture {
        fn empty() -> Self {
            Self { store: Store::new(), seq: 0 }
        }

        fn new() -> Self {
            let mut f = Self::empty();
            f.apply(account_event(Some("me")));
            for (id, name, kind) in
                [("me", "Me", "Human"), ("mira", "Mira Okafor", "Human"), ("aide", "Aide", "Agent")]
            {
                let participant: Participant = serde_json::from_value(json!({
                    "id": id, "kind": kind, "display": name,
                }))
                .expect("participant");
                f.apply(DomainEvent::ParticipantUpserted(participant));
            }
            f.context("direct", "Direct", false);
            f.context("group", "Group", false);
            f.context("muted", "Direct", true);
            f.context("space", "Space", false);
            f
        }

        /// The daemon's store of the same moment, with the app lock read
        /// (or not read yet).
        fn entry(state: Option<&str>) -> Store {
            let mut entry = Self::empty();
            entry.apply(account_event(None));
            if let Some(state) = state {
                entry.apply(lock_event(state));
            }
            entry.store
        }

        fn apply(&mut self, event: DomainEvent) {
            self.seq += 1;
            let env = EventEnvelope::new(self.seq, NOW, event);
            self.store.apply(&env).expect("apply");
        }

        fn snapshot(&mut self, sequence: u64) {
            self.apply(DomainEvent::JournalSnapshot { sequence });
        }

        fn context(&mut self, id: &str, kind: &str, muted: bool) {
            let context: Context = serde_json::from_value(json!({
                "id": id, "kind": kind, "title": format!("{id} title"), "muted": muted,
            }))
            .expect("context");
            self.apply(DomainEvent::ContextUpserted(context));
        }

        /// A message at journal position `journal`, shown at [`NOW`].
        fn message(
            &mut self,
            id: &str,
            context: &str,
            origin: &str,
            journal: Option<u64>,
        ) -> MomentId {
            self.moment(id, context, origin, journal, NOW.0)
        }

        fn moment(
            &mut self,
            id: &str,
            context: &str,
            origin: &str,
            journal: Option<u64>,
            at: i64,
        ) -> MomentId {
            self.add(id, context, origin, journal, (at, false))
        }

        /// A deleted message (a tombstone).
        fn deleted(
            &mut self,
            id: &str,
            context: &str,
            origin: &str,
            journal: Option<u64>,
        ) -> MomentId {
            self.add(id, context, origin, journal, (NOW.0, true))
        }

        fn add(
            &mut self,
            id: &str,
            context: &str,
            origin: &str,
            journal: Option<u64>,
            (at, gone): (i64, bool),
        ) -> MomentId {
            let moment = Moment {
                journal,
                id: MomentId::new(id),
                context_id: ContextId::new(context),
                origin: ParticipantId::new(origin),
                at: Timestamp(at),
                kind: MomentKind::Message(MessagePayload {
                    text: SECRET.into(),
                    tombstone: gone,
                    ..MessagePayload::default()
                }),
                lifecycle: Lifecycle::Done,
                order: None,
            };
            self.apply(DomainEvent::MomentAdded(Box::new(moment)));
            MomentId::new(id)
        }
    }

    /// Announcements of `ids`, each with its sequence.
    fn announced(ids: &[(&MomentId, u64)]) -> Arrivals {
        Arrivals { announced: ids.iter().map(|(id, seq)| ((*id).clone(), *seq)).collect() }
    }

    fn quiet() -> Arrivals {
        Arrivals::default()
    }

    /// A fixture whose first snapshot is known and seen.
    fn started() -> (Fixture, Seen, Instant) {
        let mut f = Fixture::new();
        f.snapshot(SNAPSHOT);
        let mut seen = Seen::default();
        let now = Instant::now();
        assert!(notices(&f.store, &mut seen, true, &quiet(), now).is_empty());
        assert_eq!(seen.baseline(), Some(SNAPSHOT));
        (f, seen, now)
    }

    #[test]
    fn a_new_message_from_someone_else_raises_one_notice() {
        let (mut f, mut seen, now) = started();
        let id = f.message("m1", "direct", "mira", Some(SNAPSHOT + 1));
        let got = notices(&f.store, &mut seen, true, &announced(&[(&id, SNAPSHOT + 1)]), now);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].kind, NoticeKind::Message);
        assert_eq!(got[0].conversation, Some(ContextId::new("direct")));
        assert_eq!(got[0].sender.as_deref(), Some("Mira Okafor"));
        assert_eq!(got[0].group, None);
        assert!(!got[0].agent);
        // Decided once: the same announcement again (a replay) stays silent.
        assert!(
            notices(&f.store, &mut seen, true, &announced(&[(&id, SNAPSHOT + 1)]), now).is_empty()
        );
        let group = f.message("m2", "group", "aide", Some(SNAPSHOT + 2));
        let got = notices(&f.store, &mut seen, true, &announced(&[(&group, SNAPSHOT + 2)]), now);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].group.as_deref(), Some("group title"));
        assert!(got[0].agent, "an agent sender is marked");
    }

    #[test]
    fn a_row_that_was_not_announced_never_notifies() {
        let (mut f, mut seen, now) = started();
        // A row above the snapshot that came through a page or a change
        // read (an edit, a reaction, a receipt), never announced.
        f.message("changed", "direct", "mira", Some(SNAPSHOT + 40));
        f.message("paged", "group", "mira", None);
        assert!(notices(&f.store, &mut seen, true, &quiet(), now).is_empty());
        assert_eq!(seen.pending_len(), 0);
    }

    #[test]
    fn what_stays_silent() {
        let (mut f, mut seen, now) = started();
        let own = f.message("own", "direct", "me", Some(SNAPSHOT + 1));
        let muted = f.message("muted", "muted", "mira", Some(SNAPSHOT + 2));
        let space = f.message("space", "space", "mira", Some(SNAPSHOT + 3));
        let gone = f.deleted("gone", "direct", "mira", Some(SNAPSHOT + 4));
        let all = announced(&[
            (&own, SNAPSHOT + 1),
            (&muted, SNAPSHOT + 2),
            (&space, SNAPSHOT + 3),
            (&gone, SNAPSHOT + 4),
        ]);
        assert!(notices(&f.store, &mut seen, true, &all, now).is_empty());
        let fresh = f.message("fresh", "direct", "mira", Some(SNAPSHOT + 5));
        let arrived = announced(&[(&fresh, SNAPSHOT + 5)]);
        assert!(notices(&f.store, &mut seen, false, &arrived, now).is_empty());
        // Decided once: not shown later either (it was decided while quiet).
        assert!(notices(&f.store, &mut seen, true, &arrived, now).is_empty());
    }

    #[test]
    fn history_restart_and_reload_never_notify_whatever_their_time() {
        // A new process: the first snapshot arrives with its rows. Rows are
        // never news by themselves, whatever time they carry; replayed
        // announcements at or below the snapshot are history.
        let mut f = Fixture::new();
        let mut seen = Seen::default();
        let now = Instant::now();
        let ten_years = 315_360_000_000;
        let future = f.moment("future", "direct", "mira", Some(SNAPSHOT - 1), NOW.0 + ten_years);
        let undated = f.moment("undated", "direct", "mira", Some(SNAPSHOT), 0);
        // Before any snapshot nothing is known to be new.
        let early = f.message("early", "group", "mira", Some(SNAPSHOT + 50));
        let arrived = announced(&[(&early, SNAPSHOT + 50)]);
        assert!(notices(&f.store, &mut seen, true, &arrived, now).is_empty());
        f.snapshot(SNAPSHOT);
        let replayed = announced(&[(&future, SNAPSHOT - 1), (&undated, SNAPSHOT)]);
        assert!(notices(&f.store, &mut seen, true, &replayed, now).is_empty());
        assert_eq!(seen.pending_len(), 0);
        // A reload: a fresh store re-adds what was seen before, with a
        // later snapshot (the first one of this process still counts), and
        // the stream replays an announcement already decided.
        let mut reloaded = Fixture::new();
        reloaded.snapshot(SNAPSHOT + 500);
        let late = f.message("late", "direct", "mira", Some(SNAPSHOT + 1));
        assert_eq!(
            notices(&f.store, &mut seen, true, &announced(&[(&late, SNAPSHOT + 1)]), now).len(),
            1
        );
        let again = reloaded.message("late", "direct", "mira", Some(SNAPSHOT + 1));
        let replay = announced(&[(&again, SNAPSHOT + 1)]);
        assert!(notices(&reloaded.store, &mut seen, true, &replay, now).is_empty());
        assert_eq!(seen.baseline(), Some(SNAPSHOT));
        // An announced message after the snapshot does notify, dated in the
        // future or not dated at all, like any other.
        let late_future = f.moment("late-future", "direct", "mira", None, i64::MAX);
        let arrived = announced(&[(&late_future, SNAPSHOT + 2)]);
        assert_eq!(notices(&f.store, &mut seen, true, &arrived, now).len(), 1);
        let late_undated = f.moment("late-undated", "group", "mira", None, 0);
        let arrived = announced(&[(&late_undated, SNAPSHOT + 3)]);
        assert_eq!(notices(&f.store, &mut seen, true, &arrived, now).len(), 1);
    }

    #[test]
    fn unknown_self_is_never_guessed() {
        let (mut f, mut seen, now) = started();
        f.apply(account_event(None));
        let id = f.message("m1", "direct", "mira", Some(SNAPSHOT + 1));
        assert!(
            notices(&f.store, &mut seen, true, &announced(&[(&id, SNAPSHOT + 1)]), now).is_empty()
        );
    }

    #[test]
    fn what_arrived_meanwhile_is_one_notice_per_conversation_the_newest() {
        let (mut f, mut seen, now) = started();
        // The display time is the sender's choice and never picks the
        // newest; nor does a row's last change: the announcement does.
        let a = f.moment("a", "direct", "mira", Some(SNAPSHOT + 90), NOW.0 + 9_000_000);
        let b = f.moment("b", "direct", "mira", Some(SNAPSHOT + 9), NOW.0 - 9_000_000);
        let c = f.message("c", "direct", "mira", Some(SNAPSHOT + 5));
        let other = f.message("d", "group", "mira", Some(SNAPSHOT + 1));
        // An old row someone reacted to: far above, never announced.
        f.message("reacted", "direct", "mira", Some(SNAPSHOT + 99));
        let arrived = announced(&[
            (&a, SNAPSHOT + 3),
            (&b, SNAPSHOT + 9),
            (&c, SNAPSHOT + 5),
            (&other, SNAPSHOT + 1),
        ]);
        let got = notices(&f.store, &mut seen, true, &arrived, now);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].conversation, Some(ContextId::new("group")), "oldest first");
        assert_eq!(got[1].conversation, Some(ContextId::new("direct")));
    }

    #[test]
    fn the_batch_is_capped() {
        let (mut f, mut seen, now) = started();
        let mut arrived = Arrivals::default();
        for n in 0..(MAX_PER_BATCH + 3) {
            f.context(&format!("c{n}"), "Direct", false);
            let journal = SNAPSHOT + 1 + u64::try_from(n).unwrap_or(0);
            let id = f.message(&format!("m{n}"), &format!("c{n}"), "mira", Some(journal));
            arrived.announced.insert(id, journal);
        }
        assert_eq!(notices(&f.store, &mut seen, true, &arrived, now).len(), MAX_PER_BATCH);
    }

    #[test]
    fn the_default_level_hides_what_was_written_and_the_text_level_shows_it() {
        let (mut f, mut seen, now) = started();
        let id = f.message("m1", "direct", "mira", Some(SNAPSHOT + 1));
        let notice =
            notices(&f.store, &mut seen, true, &announced(&[(&id, SNAPSHOT + 1)]), now).remove(0);
        assert_eq!(notice.text.as_deref(), Some(SECRET), "the body comes from the body cache");
        let generic = compose(&notice, PreviewLevel::default());
        assert!(!generic.summary.contains("4417") && !generic.body.contains("4417"));
        assert!(!generic.summary.contains("Mira") && !generic.body.contains("Mira"));
        let sender = compose(&notice, PreviewLevel::SenderOnly);
        assert!(sender.summary.contains("Mira Okafor") && !sender.body.contains("4417"));
        let text = compose(&notice, PreviewLevel::SenderAndText);
        assert_eq!(text.summary, "Mira Okafor");
        assert_eq!(text.body, SECRET);
    }

    #[test]
    fn an_announcement_waits_for_its_row_within_bounds() {
        let (mut f, mut seen, now) = started();
        // The announcement comes first: nothing yet, it waits.
        let id = MomentId::new("m1");
        let arrived = announced(&[(&id, SNAPSHOT + 1)]);
        assert!(notices(&f.store, &mut seen, true, &arrived, now).is_empty());
        assert_eq!(seen.pending_len(), 1);
        // The row arrives in a later wake, with its text: one notice.
        f.message("m1", "direct", "mira", Some(SNAPSHOT + 1));
        let got = notices(&f.store, &mut seen, true, &quiet(), now + Duration::from_secs(1));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].text.as_deref(), Some(SECRET));
        assert_eq!(seen.pending_len(), 0);
        // A row that comes too late is dropped, never shown.
        let slow = MomentId::new("slow");
        let arrived = announced(&[(&slow, SNAPSHOT + 2)]);
        assert!(notices(&f.store, &mut seen, true, &arrived, now).is_empty());
        f.message("slow", "group", "mira", Some(SNAPSHOT + 2));
        assert!(notices(&f.store, &mut seen, true, &quiet(), now + PENDING_TTL).is_empty());
        assert_eq!(seen.pending_len(), 0);
        // At most the cap waits; the oldest announcements go first.
        let mut many = Arrivals::default();
        for n in 0..(PENDING_CAP + 5) {
            let seq = SNAPSHOT + 10 + u64::try_from(n).unwrap_or(0);
            many.announced.insert(MomentId::new(format!("w{n}")), seq);
        }
        assert!(notices(&f.store, &mut seen, true, &many, now).is_empty());
        assert_eq!(seen.pending_len(), PENDING_CAP);
        f.message("w0", "direct", "mira", Some(SNAPSHOT + 10));
        assert!(notices(&f.store, &mut seen, true, &quiet(), now).is_empty(), "w0 was dropped");
        f.message(&format!("w{}", PENDING_CAP + 4), "direct", "mira", None);
        assert_eq!(notices(&f.store, &mut seen, true, &quiet(), now).len(), 1);
    }

    #[test]
    fn a_lock_or_an_account_switch_drops_what_waits() {
        let (mut f, mut seen, now) = started();
        let id = MomentId::new("m1");
        assert!(
            notices(&f.store, &mut seen, true, &announced(&[(&id, SNAPSHOT + 1)]), now).is_empty()
        );
        seen.drop_pending();
        f.message("m1", "direct", "mira", Some(SNAPSHOT + 1));
        assert!(notices(&f.store, &mut seen, true, &quiet(), now).is_empty());
        // A switch of the rendered account drops every account's waiting set.
        let mut fresh = Freshness::default();
        let a = AccountId::new("acct-a");
        fresh.rendered(Some(&a));
        let waiting = MomentId::new("m2");
        let arrived = announced(&[(&waiting, SNAPSHOT + 2)]);
        let seen = fresh.of(&account());
        seen.baseline = Some(SNAPSHOT);
        assert!(notices(&f.store, seen, true, &arrived, now).is_empty());
        assert_eq!(fresh.waiting(), vec![account()]);
        fresh.rendered(Some(&a));
        assert_eq!(fresh.waiting(), vec![account()], "the same account keeps it");
        fresh.rendered(Some(&AccountId::new("acct-b")));
        assert!(fresh.waiting().is_empty());
    }

    #[test]
    fn a_lock_and_a_message_in_the_same_wake_never_notify() {
        let (mut f, mut seen, now) = started();
        let account = account();
        // The daemon's store after this wake applied the lock: engaged.
        let entry = Fixture::entry(Some("locked"));
        let id = f.message("m1", "direct", "mira", Some(SNAPSHOT + 1));
        let show = may_show(&entry, &f.store, &account, false);
        assert!(!show);
        assert!(
            notices(&f.store, &mut seen, show, &announced(&[(&id, SNAPSHOT + 1)]), now).is_empty()
        );
        assert!(closed(&entry, Some(&f.store), &account), "and what was shown is taken back");
        // Unknown lock state, a resume hold, an engaged lock in the
        // account's own store: silent too.
        assert!(!may_show(&Fixture::entry(None), &f.store, &account, false));
        let open = Fixture::entry(Some("unlocked"));
        assert!(may_show(&open, &f.store, &account, false));
        assert!(!may_show(&open, &f.store, &account, true));
        assert!(!closed(&open, Some(&f.store), &account));
        f.apply(lock_event("locked"));
        assert!(!may_show(&open, &f.store, &account, false));
        // A signed-out or removed account has no store any more.
        assert!(closed(&open, None, &account));
    }

    /// The daemon's real path, from its events and reads through the
    /// translator into the store and the decision.
    mod through_the_translator {
        use ramflux_desktop_sdk::Scope;
        use ramflux_desktop_sdk::plan::fetch::{Fetch, Paged};
        use ramflux_desktop_sdk::translate::Translator;
        use ramflux_desktop_sdk::translate::stream::Frame;
        use serde_json::Value;

        use super::*;

        const DM: &str = "dm-ana";

        fn row(id: &str, journal: u64, hlc: u64, text: &str) -> Value {
            json!({
                "id": id, "conversation_id": DM,
                "author": {"account_anchor": "", "device_id": "device-ana", "device_epoch": 0},
                "hlc_ms": hlc, "journal_sequence": journal, "is_own": false,
                "state": "content", "kind": "message", "text": text,
                "revision": 0, "edited": false, "reactions": [], "receipts": [],
            })
        }

        /// A daemon session of one account: the translator, the account's
        /// store and what this process has seen.
        struct Session {
            translator: Translator,
            f: Fixture,
            seen: Seen,
            now: Instant,
        }

        impl Session {
            /// A session whose newest page of [`DM`] was read at journal
            /// position 3, with one message.
            fn new() -> Self {
                let mut s = Self {
                    translator: Translator::new(Scope::Account(account()), "s"),
                    f: Fixture::new(),
                    seen: Seen::default(),
                    now: Instant::now(),
                };
                s.read(
                    &Fetch::first(Paged::Conversations),
                    &json!({"conversations": [{"id": DM, "kind": "direct", "participants": []}]}),
                );
                s.read(
                    &Fetch::Messages(ContextId::new(DM)),
                    &json!({
                        "schema": "ramflux.message.read_model.v1", "conversation_id": DM,
                        "messages": [row("m1", 3, 2_000, "first")], "next_before": null,
                        "snapshot_sequence": 3,
                    }),
                );
                assert!(s.wake(Arrivals::default()).is_empty());
                assert_eq!(s.seen.baseline(), Some(3));
                s
            }

            fn apply(&mut self, events: Vec<ramflux_desktop_core::DomainEvent>) -> Arrivals {
                let mut arrived = Arrivals::default();
                for event in events {
                    self.f.seq += 1;
                    let env = EventEnvelope::new(self.f.seq, NOW, event);
                    let changes = self.f.store.apply(&env).expect("apply");
                    arrived.announced.extend(changes.announced);
                }
                arrived
            }

            fn read(&mut self, fetch: &Fetch, value: &Value) -> Arrivals {
                let events = self.translator.fetched(fetch, value, NOW).events;
                self.apply(events)
            }

            /// A stream event and the change read it calls for, returning
            /// the rows changed after journal position 3.
            fn event(&mut self, topic: &str, body: &Value, seq: u64) -> Arrivals {
                let frame = Frame { seq: Some(seq), at: None };
                let events = self.translator.streamed(topic, body, frame, NOW).events;
                self.apply(events)
            }

            fn changes(&mut self, rows: &[Value], head: u64) -> Arrivals {
                self.read(
                    &Fetch::MessageChanges(ContextId::new(DM), 3),
                    &json!({
                        "schema": "ramflux.message.read_model.v1", "conversation_id": DM,
                        "changes": rows, "next_after": head, "more": false,
                        "snapshot_sequence": head,
                    }),
                )
            }

            fn wake(&mut self, arrived: Arrivals) -> Vec<Notice> {
                notices(&self.f.store, &mut self.seen, true, &arrived, self.now)
            }
        }

        #[test]
        fn a_reaction_on_a_never_loaded_old_message_raises_nothing() {
            let mut s = Session::new();
            let updated = json!({"message_id": "old-x", "conversation_id": DM});
            let mut arrived = s.event("message.updated", &updated, 10);
            let mut reacted = row("old-x", 10, 2_023, "years ago");
            reacted["reactions"] = json!([{"emoji": "+1", "count": 1}]);
            arrived.announced.extend(s.changes(&[reacted], 10).announced);
            let old = ramflux_desktop_core::MomentId::new(format!("msg:{DM}:old-x"));
            assert_eq!(s.f.store.moment(&old).and_then(|m| m.journal), Some(10));
            assert!(s.wake(arrived).is_empty(), "an old message reacted to is not news");
        }

        #[test]
        fn an_edit_of_an_old_message_raises_nothing() {
            let mut s = Session::new();
            // Ana edits a message of hers from long ago, never loaded here.
            let updated = json!({"message_id": "old-y", "conversation_id": DM});
            let mut arrived = s.event("message.updated", &updated, 11);
            let mut edited = row("old-y", 11, 1_500, "years ago, edited");
            edited["revision"] = json!(1);
            edited["edited"] = json!(true);
            arrived.announced.extend(s.changes(&[edited], 11).announced);
            // And the loaded one, edited too.
            let mut loaded = row("m1", 12, 2_000, "first, edited");
            loaded["revision"] = json!(1);
            arrived.announced.extend(s.changes(&[loaded], 12).announced);
            assert!(s.wake(arrived).is_empty(), "an edit is not news");
        }

        #[test]
        fn a_new_message_raises_exactly_one_notice_even_when_announced_twice() {
            let mut s = Session::new();
            let received = json!({
                "message": {"id": "m-new", "message_id": "m-new", "conversation_id": DM},
                "conversation": {"id": DM},
            });
            // The announcement first, its row with the change read after it.
            let announced = s.event("message.received", &received, 12);
            assert_eq!(announced.announced.len(), 1);
            assert!(s.wake(announced).is_empty(), "the row is not here yet");
            let read = s.changes(&[row("m-new", 12, 3_000, SECRET)], 12);
            let got = s.wake(read);
            assert_eq!(got.len(), 1);
            assert_eq!(got[0].text.as_deref(), Some(SECRET));
            // The same event delivered again (a reconnect replays it), and a
            // reaction on it later: nothing more.
            let again = s.event("message.received", &received, 12);
            assert!(s.wake(again).is_empty());
            let mut reacted = row("m-new", 13, 3_000, SECRET);
            reacted["reactions"] = json!([{"emoji": "+1", "count": 1}]);
            let read = s.changes(&[reacted], 13);
            assert!(s.wake(read).is_empty());
        }

        #[test]
        fn the_same_announcement_twice_in_one_wake_is_one_notice() {
            let mut s = Session::new();
            let received = json!({
                "message": {"id": "m-new", "conversation_id": DM},
                "conversation": {"id": DM},
            });
            let mut arrived = s.event("message.received", &received, 12);
            arrived.announced.extend(s.event("message.received", &received, 12).announced);
            arrived.announced.extend(s.changes(&[row("m-new", 12, 3_000, "hi")], 12).announced);
            assert_eq!(s.wake(arrived).len(), 1);
        }
    }
}
