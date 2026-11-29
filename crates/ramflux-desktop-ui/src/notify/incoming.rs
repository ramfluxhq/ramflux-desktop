// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! What raises a notification: a message this client has not seen before,
//! in a direct or group conversation, while the window is not the active
//! one; and what takes notifications back.
//!
//! [`notices`] is the decision, pure and unit-tested; [`wake`] runs it once
//! per wake of the store handle, after every session of that wake (the
//! daemon's included) has applied its changes, so an app lock and a message
//! arriving together never notify. Rules:
//!
//! - **New** is judged by what this process has not seen, never by a time a
//!   sender chose: a message is new when its daemon journal sequence is
//!   above the journal position of the account's first snapshot in this
//!   process ([`Seen`]) and its id was not seen before. History, a restart,
//!   a reconnect and a reload of the session therefore never notify; what
//!   arrived while the laptop slept does, as one notification per
//!   conversation (the newest).
//! - Only a message written by someone else, not deleted, in a direct or
//!   group conversation that is not muted.
//! - Nothing at all for an account whose app lock is engaged, whose lock
//!   state is not known yet, or whose content waits for the daemon after
//!   the window came back ([`may_show`]); and nothing while the window is
//!   the active one, or without a live daemon.
//! - One notice per conversation per wake (the newest), at most
//!   [`MAX_PER_BATCH`] conversations; the [`super::Ledger`] adds the
//!   cool-down and the caps.
//!
//! A notice carries the message text (from the store's body cache) only so
//! [`super::compose`] can show it when the device's preview level allows;
//! nothing here logs it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use gpui_kit::{App, BorrowAppContext as _};
use ramflux_desktop_core::{
    AccountId, AppLockState, ContextKind, MessagePayload, MomentId, MomentKind, ParticipantKind,
    Store, selectors,
};

use super::{Notice, NoticeKind, Notifications};
use crate::app::StoreHandle;

/// The most conversations that raise a notice for one wake.
pub const MAX_PER_BATCH: usize = 5;

/// The most message ids remembered per account (the oldest are forgotten
/// first; the journal position still holds history back).
pub const SEEN_CAP: usize = 20_000;

/// What this process has seen of one account's messages.
#[derive(Debug, Default)]
pub struct Seen {
    /// The journal position of the account's first snapshot in this process.
    baseline: Option<u64>,
    ids: BTreeSet<MomentId>,
    order: VecDeque<MomentId>,
}

impl Seen {
    /// Remembers `id`; whether it was not seen before.
    fn remember(&mut self, id: &MomentId) -> bool {
        if !self.ids.insert(id.clone()) {
            return false;
        }
        self.order.push_back(id.clone());
        while self.order.len() > SEEN_CAP {
            if let Some(old) = self.order.pop_front() {
                self.ids.remove(&old);
            }
        }
        true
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
}

impl Freshness {
    /// The record of `account`.
    pub fn of(&mut self, account: &AccountId) -> &mut Seen {
        self.accounts.entry(account.clone()).or_default()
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

/// The notices the messages in `added` call for, at most one per
/// conversation (the newest by journal position), oldest first. Every
/// added id is remembered in `seen` whatever is decided, and the first
/// snapshot's journal position becomes the baseline.
///
/// `store` is the account's own store; `show` is whether the account may
/// show anything now ([`may_show`], and the window not the active one).
pub fn notices(
    store: &Store,
    seen: &mut Seen,
    show: bool,
    added: &BTreeSet<MomentId>,
) -> Vec<Notice> {
    if seen.baseline.is_none() {
        seen.baseline = store.journal_snapshot();
    }
    let unseen: Vec<&MomentId> = added.iter().filter(|id| seen.remember(id)).collect();
    // Without the account's own participant a message cannot be told from
    // one this account wrote: it is never guessed.
    let (true, Some(baseline), Some(me)) =
        (show, seen.baseline, selectors::self_participant(store))
    else {
        return Vec::new();
    };
    let mut newest: BTreeMap<_, (u64, MomentId)> = BTreeMap::new();
    for id in unseen {
        let Some(moment) = store.moment(id) else { continue };
        let MomentKind::Message(MessagePayload { tombstone: false, .. }) = &moment.kind else {
            continue;
        };
        let Some(journal) = moment.journal.filter(|journal| *journal > baseline) else {
            continue;
        };
        if moment.origin == me {
            continue;
        }
        let Some(context) = store.context(&moment.context_id) else { continue };
        if context.muted || !matches!(context.kind, ContextKind::Direct | ContextKind::Group) {
            continue;
        }
        let entry = newest.entry(moment.context_id.clone()).or_insert((journal, id.clone()));
        if (journal, id) > (entry.0, &entry.1) {
            *entry = (journal, id.clone());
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
/// what closed accounts and read conversations show, remembers what
/// arrived, and offers the notices it calls for. `arrivals` are the moments
/// added per account in this wake. Does nothing before
/// [`super::install`].
pub fn wake(handle: &StoreHandle, arrivals: &[(AccountId, BTreeSet<MomentId>)], cx: &mut App) {
    if !cx.has_global::<Notifications>() {
        return;
    }
    let entry = handle.entry_store();
    let quiet = !handle.is_live() || cx.active_window().is_some();
    let mut offers = Vec::new();
    cx.update_global::<Notifications, _>(|service, _| {
        for account in service.ledger.accounts() {
            let own = handle.account_store(&account);
            let commands = if closed(entry, own, &account) {
                service.ledger.withdraw_account(&account)
            } else {
                own.map(|own| service.ledger.reconcile_reads(&account, own)).unwrap_or_default()
            };
            service.run(commands);
        }
        for (account, added) in arrivals {
            let Some(own) = handle.account_store(account) else { continue };
            let show = !quiet && may_show(entry, own, account, handle.resume_holds(account));
            let found = notices(own, service.fresh.of(account), show, added);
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

    fn set(ids: &[MomentId]) -> BTreeSet<MomentId> {
        ids.iter().cloned().collect()
    }

    /// A fixture whose first snapshot is known and seen.
    fn started() -> (Fixture, Seen) {
        let mut f = Fixture::new();
        f.snapshot(SNAPSHOT);
        let mut seen = Seen::default();
        assert!(notices(&f.store, &mut seen, true, &BTreeSet::new()).is_empty());
        assert_eq!(seen.baseline(), Some(SNAPSHOT));
        (f, seen)
    }

    #[test]
    fn a_new_message_from_someone_else_raises_one_notice() {
        let (mut f, mut seen) = started();
        let id = f.message("m1", "direct", "mira", Some(SNAPSHOT + 1));
        let got = notices(&f.store, &mut seen, true, &set(std::slice::from_ref(&id)));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].kind, NoticeKind::Message);
        assert_eq!(got[0].conversation, Some(ContextId::new("direct")));
        assert_eq!(got[0].sender.as_deref(), Some("Mira Okafor"));
        assert_eq!(got[0].group, None);
        assert!(!got[0].agent);
        // Seen once: the same id again (a reload) stays silent.
        assert!(notices(&f.store, &mut seen, true, &set(&[id])).is_empty());
        let group = f.message("m2", "group", "aide", Some(SNAPSHOT + 2));
        let got = notices(&f.store, &mut seen, true, &set(&[group]));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].group.as_deref(), Some("group title"));
        assert!(got[0].agent, "an agent sender is marked");
    }

    #[test]
    fn what_stays_silent() {
        let (mut f, mut seen) = started();
        let own = f.message("own", "direct", "me", Some(SNAPSHOT + 1));
        let muted = f.message("muted", "muted", "mira", Some(SNAPSHOT + 2));
        let space = f.message("space", "space", "mira", Some(SNAPSHOT + 3));
        let gone = f.deleted("gone", "direct", "mira", Some(SNAPSHOT + 4));
        let older_page = f.message("older", "direct", "mira", None);
        let quiet = set(&[own, muted, space, gone, older_page]);
        assert!(notices(&f.store, &mut seen, true, &quiet).is_empty());
        let fresh = f.message("fresh", "direct", "mira", Some(SNAPSHOT + 5));
        assert!(notices(&f.store, &mut seen, false, &set(std::slice::from_ref(&fresh))).is_empty());
        // Decided once: not shown later either (it was seen while quiet).
        assert!(notices(&f.store, &mut seen, true, &set(&[fresh])).is_empty());
    }

    #[test]
    fn history_restart_and_reload_never_notify_whatever_their_time() {
        // A new process: the first snapshot arrives with its rows. Rows at
        // or below its journal position are history, whatever time they
        // carry: a message dated ten years ahead, and one without a time.
        let mut f = Fixture::new();
        let mut seen = Seen::default();
        let ten_years = 315_360_000_000;
        let future = f.moment("future", "direct", "mira", Some(SNAPSHOT - 1), NOW.0 + ten_years);
        let undated = f.moment("undated", "direct", "mira", Some(SNAPSHOT), 0);
        // Before any snapshot nothing is known to be new.
        let early = f.message("early", "group", "mira", Some(SNAPSHOT + 50));
        assert!(notices(&f.store, &mut seen, true, &set(&[early])).is_empty());
        f.snapshot(SNAPSHOT);
        assert!(notices(&f.store, &mut seen, true, &set(&[future, undated])).is_empty());
        // A reload: a fresh store re-adds what was seen before, with a
        // later snapshot (the first one of this process still counts).
        let mut reloaded = Fixture::new();
        reloaded.snapshot(SNAPSHOT + 500);
        let again = reloaded.moment("future", "direct", "mira", Some(SNAPSHOT + 400), NOW.0);
        assert!(notices(&reloaded.store, &mut seen, true, &set(&[again])).is_empty());
        assert_eq!(seen.baseline(), Some(SNAPSHOT));
        // A message that arrives after the snapshot does notify, dated in
        // the future or not dated at all, like any other.
        let late_future = f.moment("late-future", "direct", "mira", Some(SNAPSHOT + 1), i64::MAX);
        assert_eq!(notices(&f.store, &mut seen, true, &set(&[late_future])).len(), 1);
        let late_undated = f.moment("late-undated", "group", "mira", Some(SNAPSHOT + 2), 0);
        assert_eq!(notices(&f.store, &mut seen, true, &set(&[late_undated])).len(), 1);
    }

    #[test]
    fn unknown_self_is_never_guessed() {
        let (mut f, mut seen) = started();
        f.apply(account_event(None));
        let id = f.message("m1", "direct", "mira", Some(SNAPSHOT + 1));
        assert!(notices(&f.store, &mut seen, true, &set(&[id])).is_empty());
    }

    #[test]
    fn what_arrived_meanwhile_is_one_notice_per_conversation_the_newest() {
        let (mut f, mut seen) = started();
        // The display time is the sender's choice and never picks the
        // newest: the journal position does.
        let a = f.moment("a", "direct", "mira", Some(SNAPSHOT + 3), NOW.0 + 9_000_000);
        let b = f.moment("b", "direct", "mira", Some(SNAPSHOT + 9), NOW.0 - 9_000_000);
        let c = f.message("c", "direct", "mira", Some(SNAPSHOT + 5));
        let other = f.message("d", "group", "mira", Some(SNAPSHOT + 1));
        let got = notices(&f.store, &mut seen, true, &set(&[a, b, c, other]));
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].conversation, Some(ContextId::new("group")), "oldest first");
        assert_eq!(got[1].conversation, Some(ContextId::new("direct")));
    }

    #[test]
    fn the_batch_is_capped() {
        let (mut f, mut seen) = started();
        let mut ids = Vec::new();
        for n in 0..(MAX_PER_BATCH + 3) {
            f.context(&format!("c{n}"), "Direct", false);
            let journal = SNAPSHOT + 1 + u64::try_from(n).unwrap_or(0);
            ids.push(f.message(&format!("m{n}"), &format!("c{n}"), "mira", Some(journal)));
        }
        assert_eq!(notices(&f.store, &mut seen, true, &set(&ids)).len(), MAX_PER_BATCH);
    }

    #[test]
    fn the_default_level_hides_what_was_written_and_the_text_level_shows_it() {
        let (mut f, mut seen) = started();
        let id = f.message("m1", "direct", "mira", Some(SNAPSHOT + 1));
        let notice = notices(&f.store, &mut seen, true, &set(&[id])).remove(0);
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
    fn a_lock_and_a_message_in_the_same_wake_never_notify() {
        let (mut f, mut seen) = started();
        let account = account();
        // The daemon's store after this wake applied the lock: engaged.
        let entry = Fixture::entry(Some("locked"));
        let id = f.message("m1", "direct", "mira", Some(SNAPSHOT + 1));
        let show = may_show(&entry, &f.store, &account, false);
        assert!(!show);
        assert!(notices(&f.store, &mut seen, show, &set(&[id])).is_empty());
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
}
