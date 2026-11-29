// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! What raises a notification: a message that just arrived in a direct or
//! group conversation while the window is not the active one.
//!
//! [`notices`] is the decision, pure and unit-tested; [`raise`] runs it for
//! one account's batch of changes and posts the result. Rules:
//!
//! - only a message moment that entered the store in this batch, written by
//!   someone else, not deleted, in a direct or group conversation that is
//!   not muted, and recent (history read when a conversation opens, or an
//!   older page, arrives as added moments too and must stay silent);
//! - nothing at all from an account whose app lock is engaged;
//! - one notice per conversation per batch (the newest message), at most
//!   [`MAX_PER_BATCH`] conversations;
//! - never while the window is the active one, and only on a live daemon.
//!
//! A notice carries the message text only so [`super::compose`] can show it
//! when the device's preview level allows; the default level drops it, and
//! nothing here logs it.

use std::collections::{BTreeMap, BTreeSet};

use gpui_kit::App;
use ramflux_desktop_core::{
    AccountId, ContextKind, MessagePayload, MomentId, MomentKind, Store, Timestamp, selectors,
};

use super::{Notice, NoticeKind};
use crate::app::{StoreHandle, wall_clock_now};

/// Messages older than this when they enter the store are history, not news.
pub const FRESH_MS: u64 = 120_000;

/// The most conversations that raise a notice for one batch.
pub const MAX_PER_BATCH: usize = 5;

/// The notices the messages in `added` call for, at most one per
/// conversation, oldest conversation first.
///
/// `store` is the account's own store; `locked` is whether the account's app
/// lock is engaged (nothing is returned then).
pub fn notices(
    store: &Store,
    locked: bool,
    added: &BTreeSet<MomentId>,
    now: Timestamp,
) -> Vec<Notice> {
    if locked || added.is_empty() {
        return Vec::new();
    }
    // Without the account's own participant a message cannot be told from
    // one this account wrote: it is never guessed.
    let Some(me) = selectors::self_participant(store) else { return Vec::new() };
    let mut newest: BTreeMap<_, (Timestamp, MomentId)> = BTreeMap::new();
    for id in added {
        let Some(moment) = store.moment(id) else { continue };
        let MomentKind::Message(MessagePayload { tombstone: false, .. }) = &moment.kind else {
            continue;
        };
        if moment.origin == me || now.saturating_since(moment.at) > FRESH_MS {
            continue;
        }
        let Some(context) = store.context(&moment.context_id) else { continue };
        if context.muted || !matches!(context.kind, ContextKind::Direct | ContextKind::Group) {
            continue;
        }
        let entry = newest.entry(moment.context_id.clone()).or_insert((moment.at, id.clone()));
        if (moment.at, id) > (entry.0, &entry.1) {
            *entry = (moment.at, id.clone());
        }
    }
    let mut picked: Vec<_> = newest.into_iter().collect();
    picked.sort_by(|a, b| a.1.0.cmp(&b.1.0).then_with(|| a.0.cmp(&b.0)));
    picked
        .into_iter()
        .take(MAX_PER_BATCH)
        .filter_map(|(context, (_, id))| {
            let moment = store.moment(&id)?;
            let MomentKind::Message(payload) = &moment.kind else { return None };
            Some(Notice {
                kind: NoticeKind::Message,
                conversation: Some(context),
                sender: store.participant(&moment.origin).map(|p| p.display.clone()),
                text: Some(payload.text.clone()),
            })
        })
        .collect()
}

/// Posts the notices for the messages `added` to `account` in this batch.
pub fn raise(handle: &StoreHandle, account: &AccountId, added: &BTreeSet<MomentId>, cx: &App) {
    if added.is_empty() || !handle.is_live() || cx.active_window().is_some() {
        return;
    }
    let Some(store) = handle.account_store(account) else { return };
    // The daemon's store holds the app locks of every account; the
    // account's own store may know it too. Either one engaged counts.
    let locked = handle.entry_store().app_locked(account) || store.app_locked(account);
    for notice in notices(store, locked, added, wall_clock_now()) {
        super::post(&notice, locked, cx);
    }
}

#[cfg(test)]
mod tests {
    use ramflux_desktop_core::{
        Account, Context, DomainEvent, EventEnvelope, Lifecycle, Moment, Participant, ParticipantId,
    };
    use serde_json::json;

    use super::*;
    use ramflux_desktop_core::ContextId;

    const NOW: Timestamp = Timestamp(1_000_000_000);

    struct Fixture {
        store: Store,
        seq: u64,
    }

    impl Fixture {
        fn new() -> Self {
            let mut f = Self { store: Store::new(), seq: 0 };
            f.account(Some("me"));
            for (id, name) in [("me", "Me"), ("mira", "Mira Okafor")] {
                let participant: Participant = serde_json::from_value(json!({
                    "id": id, "kind": "Human", "display": name,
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

        fn account(&mut self, me: Option<&str>) {
            let account: Account = serde_json::from_value(json!({
                "id": "acct-1", "label": "Main", "lock_state": "Unlocked",
                "self_participant_id": me,
            }))
            .expect("account");
            self.apply(DomainEvent::AccountUpdated(account));
        }

        fn apply(&mut self, event: DomainEvent) {
            self.seq += 1;
            let env = EventEnvelope::new(self.seq, NOW, event);
            self.store.apply(&env).expect("apply");
        }

        fn context(&mut self, id: &str, kind: &str, muted: bool) {
            let context: Context = serde_json::from_value(json!({
                "id": id, "kind": kind, "title": id, "muted": muted,
            }))
            .expect("context");
            self.apply(DomainEvent::ContextUpserted(context));
        }

        fn message(&mut self, id: &str, context: &str, origin: &str, at: i64) -> MomentId {
            self.moment(id, context, origin, at, false)
        }

        fn moment(
            &mut self,
            id: &str,
            context: &str,
            origin: &str,
            at: i64,
            gone: bool,
        ) -> MomentId {
            let moment = Moment {
                id: MomentId::new(id),
                context_id: ContextId::new(context),
                origin: ParticipantId::new(origin),
                at: Timestamp(at),
                kind: MomentKind::Message(MessagePayload {
                    text: "the vault code is 4417".into(),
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

    #[test]
    fn a_fresh_message_from_someone_else_raises_one_notice() {
        let mut f = Fixture::new();
        let id = f.message("m1", "direct", "mira", NOW.0);
        let got = notices(&f.store, false, &set(&[id]), NOW);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].kind, NoticeKind::Message);
        assert_eq!(got[0].conversation, Some(ContextId::new("direct")));
        assert_eq!(got[0].sender.as_deref(), Some("Mira Okafor"));
        let group = f.message("m2", "group", "mira", NOW.0);
        assert_eq!(notices(&f.store, false, &set(&[group]), NOW).len(), 1);
    }

    #[test]
    fn what_stays_silent() {
        let mut f = Fixture::new();
        let own = f.message("own", "direct", "me", NOW.0);
        let old =
            f.message("old", "direct", "mira", NOW.0 - i64::try_from(FRESH_MS).unwrap_or(0) - 1);
        let muted = f.message("muted", "muted", "mira", NOW.0);
        let space = f.message("space", "space", "mira", NOW.0);
        let gone = f.moment("gone", "direct", "mira", NOW.0, true);
        let quiet = set(&[own, old, muted, space, gone]);
        assert!(notices(&f.store, false, &quiet, NOW).is_empty());
        let fresh = f.message("fresh", "direct", "mira", NOW.0);
        assert!(notices(&f.store, true, &set(&[fresh]), NOW).is_empty(), "app lock engaged");
        assert!(notices(&f.store, false, &BTreeSet::new(), NOW).is_empty());
    }

    #[test]
    fn unknown_self_is_never_guessed() {
        let mut f = Fixture::new();
        f.account(None);
        let id = f.message("m1", "direct", "mira", NOW.0);
        assert!(notices(&f.store, false, &set(&[id]), NOW).is_empty());
    }

    #[test]
    fn one_notice_per_conversation_for_the_newest_message() {
        let mut f = Fixture::new();
        let a = f.message("a", "direct", "mira", NOW.0 - 3000);
        let b = f.message("b", "direct", "mira", NOW.0 - 1000);
        let c = f.message("c", "direct", "mira", NOW.0 - 2000);
        let other = f.message("d", "group", "mira", NOW.0 - 500);
        let got = notices(&f.store, false, &set(&[a, b, c, other]), NOW);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].conversation, Some(ContextId::new("direct")), "oldest first");
    }

    #[test]
    fn the_batch_is_capped() {
        let mut f = Fixture::new();
        let mut ids = Vec::new();
        for n in 0..(MAX_PER_BATCH + 3) {
            f.context(&format!("c{n}"), "Direct", false);
            ids.push(f.message(&format!("m{n}"), &format!("c{n}"), "mira", NOW.0));
        }
        assert_eq!(notices(&f.store, false, &set(&ids), NOW).len(), MAX_PER_BATCH);
    }

    #[test]
    fn the_default_level_hides_what_was_written() {
        let mut f = Fixture::new();
        let id = f.message("m1", "direct", "mira", NOW.0);
        let notice = notices(&f.store, false, &set(&[id]), NOW).remove(0);
        let shown =
            crate::notify::compose(&notice, ramflux_desktop_sdk::local::PreviewLevel::default());
        assert!(!shown.summary.contains("4417") && !shown.body.contains("4417"));
        assert!(shown.summary.contains("Mira Okafor"));
    }
}
