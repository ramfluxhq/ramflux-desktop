// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! MLS groups as group conversations: their listing, history and events.
//!
//! Every group is an MLS group on the pinned daemon, and it has no row in
//! `conversation.directory` and no read-model page. This module keeps the
//! existing group conversations readable on that interface, and nothing
//! more (the MLS member, invitation and settings interface is batch
//! GROUP-MLS-UI):
//!
//! - `group.list` info rows (`group_id`, `name`, `my_role`, `unread`,
//!   `last_activity_at` in milliseconds, `last_post.snippet`) become group
//!   conversations whose context id is the group id. This account's role
//!   (`my_role`) is shown on its own participant.
//! - `group.history` pages (newest first by `log_seq`, `more` when older
//!   rows remain) become message moments: a `text` post is a message, a
//!   deleted post a tombstone, an unsent own post (no `log_seq`) a message
//!   on its way; attachment and card posts and undecryptable posts are shown
//!   as content this build cannot show. Service rows (membership, settings,
//!   void, dissolved) are not shown: the listing carries the name.
//! - An author is named by its group anchor; the daemon's `display` (the
//!   viewer's contact name, else the author's own name) names it when no
//!   contact does.
//! - `group.event` calls for the listing, and for the history of a group
//!   that is shown; a `post` by someone else is announced, as a received
//!   direct message is.
//! - The read mark of a shown group moves through `group.mark_read` to the
//!   newest post another member wrote.

use std::collections::BTreeMap;

use ramflux_desktop_core::{
    ContextId, DomainEvent, FallbackPayload, Lifecycle, MessagePayload, Moment, MomentKind,
    ParticipantId, Receipt, ReplyRef, SystemLevel, SystemPayload, Timestamp, UnsupportedInfo,
};
use serde_json::{Value, json};

use super::conversation::message_moment_id;
use super::{Translated, Translator, list, text};
use crate::plan::fetch::{Fetch, Paged};

/// The id of the "Leaving…" note in a group conversation.
const LEAVING_NOTE: &str = "leave-pending";

/// The topic of every MLS group event.
pub const GROUP_EVENT_TOPIC: &str = "group.event";

/// The conversation row an info row stands for (the shape of a
/// `conversation.directory` row, so a group is listed as a conversation is).
pub(super) fn conversation_row(info: &Value) -> Option<Value> {
    // An MLS info row always names this account's role; a row without one
    // is not a group this account is in.
    let group = text(info, "group_id");
    if group.is_empty() || info.get("my_role").is_none() {
        return None;
    }
    let snippet = info["last_post"]["snippet"].as_str();
    Some(json!({
        "id": group,
        "kind": "group",
        "group_id": group,
        "title": info["name"].as_str().filter(|name| !name.is_empty()),
        "last_activity": info["last_activity_at"].as_i64().map(|ms| ms / 1000),
        "unread_count": info["unread"].as_u64().unwrap_or(0),
        "preview": snippet.map_or(Value::Null, |snippet| json!({ "kind": "text", "text": snippet })),
    }))
}

/// Whether a history row is a post (not a service row).
fn is_post(row: &Value) -> bool {
    matches!(text(row, "kind"), "text" | "attachment" | "card")
}

impl Translator {
    /// Whether `context` is an MLS group `group.list` named (a group
    /// conversation the directory lists is read as a conversation).
    pub(super) fn is_group(&self, context: &ContextId) -> bool {
        self.group_rows.iter().any(|row| row["id"].as_str() == Some(context.as_str()))
    }

    /// The group conversations of a complete `group.list`.
    pub(super) fn group_conversation_rows(rows: &[Value]) -> Vec<Value> {
        rows.iter().filter_map(conversation_row).collect()
    }

    /// One `group.history` page of a known group conversation. The newest
    /// page sets where older history continues while no older page was
    /// read; an older page moves it.
    pub(super) fn group_history(
        &mut self,
        context: &ContextId,
        fetch: &Fetch,
        value: &Value,
        now: Timestamp,
    ) -> Translated {
        let older = matches!(fetch, Fetch::GroupHistoryBefore(..));
        if older {
            self.older_reading.remove(context);
        }
        if !self.contexts.contains_key(context) {
            return Translated::default();
        }
        let posts = list(value, "posts");
        let oldest = posts.iter().filter_map(|row| row["log_seq"].as_u64()).min();
        let next = match (value["more"].as_bool().unwrap_or(false), oldest) {
            (true, Some(oldest)) => Some(oldest.to_string()),
            _ => None,
        };
        if older || !self.older.contains_key(context) {
            self.older.insert(context.clone(), next);
        }
        // Oldest first, so moments are added in the order they were written.
        let mut rows: Vec<&Value> = posts.iter().filter(|row| is_post(row)).collect();
        rows.sort_by_key(|row| row["log_seq"].as_u64().unwrap_or(u64::MAX));
        let mut events = Vec::new();
        for row in rows {
            events.extend(self.group_post(context, row, now));
        }
        Translated { events, follow: Vec::new() }
    }

    /// One post as a message moment, and the author it names.
    fn group_post(&mut self, context: &ContextId, row: &Value, now: Timestamp) -> Vec<DomainEvent> {
        let post = text(row, "post_id");
        if post.is_empty() {
            return Vec::new();
        }
        let author = &row["author"];
        let own = author["is_me"].as_bool().unwrap_or(false);
        let mut events = Vec::new();
        let origin = if own {
            self.own_origin()
        } else {
            let anchor = text(author, "anchor");
            events.extend(self.group_author(anchor, author["display"].as_str()));
            ParticipantId::new(anchor)
        };
        let log_seq = row["log_seq"].as_u64();
        if !own
            && text(row, "state") == "visible"
            && let Some(seq) = log_seq
        {
            let newest = self.newest_peer.get(context).map(|(seen, _)| *seen);
            if newest.is_none_or(|seen| seq >= seen) {
                self.newest_peer.insert(context.clone(), (seq, seq.to_string()));
            }
        }
        let message = self.local_id(post).to_owned();
        let pending = log_seq.is_none();
        let kind = match (text(row, "state"), text(row, "kind")) {
            ("deleted", _) => {
                MomentKind::Message(MessagePayload { tombstone: true, ..Default::default() })
            }
            ("visible" | "pending", "text") => MomentKind::Message(MessagePayload {
                text: text(row, "body").to_owned(),
                receipt: match (own, pending) {
                    (true, true) => Receipt::Sending,
                    (true, false) => Receipt::Sent,
                    (false, _) => Receipt::default(),
                },
                reply_to: row["reply_to"].as_str().filter(|target| !target.is_empty()).map(
                    |target| ReplyRef {
                        message_id: message_moment_id(context, self.local_id(target)),
                    },
                ),
                ..Default::default()
            }),
            (state, kind) => MomentKind::Fallback(FallbackPayload {
                reason: "backend.message.unsupported_kind".to_owned(),
                text: String::new(),
                unsupported: Some(UnsupportedInfo {
                    kind: kind.to_owned(),
                    layer: "group".to_owned(),
                    reason: state.to_owned(),
                    raw_length: 0,
                }),
            }),
        };
        let at = row["appended_at"]
            .as_u64()
            .and_then(|ms| i64::try_from(ms).ok())
            .map_or(now, Timestamp);
        let moment = Moment {
            journal: None,
            order: None,
            id: message_moment_id(context, &message),
            context_id: context.clone(),
            origin,
            at,
            kind,
            lifecycle: if pending { Lifecycle::InProgress } else { Lifecycle::Done },
        };
        events.extend(self.report_moment(moment));
        events
    }

    /// The participant a group anchor stands for, named by the daemon's
    /// display when it has one.
    fn group_author(&mut self, anchor: &str, display: Option<&str>) -> Vec<DomainEvent> {
        match display.filter(|d| !d.is_empty()) {
            Some(display) => {
                self.peer_facts(&json!({ "principal_id": anchor, "display_name": display }))
            }
            None => self.named(anchor),
        }
    }

    /// The reads a `group.event` calls for: the listing, and the history
    /// of its group when that group is shown.
    pub(super) fn group_event_reads(&self, body: &Value) -> Vec<Fetch> {
        let mut reads = Vec::new();
        let context = ContextId::new(text(body, "group_id"));
        if self.is_group(&context) && self.watched().iter().any(|(id, _)| *id == context) {
            reads.push(Fetch::GroupHistory(context));
        }
        reads.push(Fetch::first(Paged::Groups));
        reads
    }

    /// The announcement a `group.event` `post` by another member carries.
    pub(super) fn group_event_announced(&self, body: &Value, sequence: u64) -> Option<DomainEvent> {
        if text(body, "kind") != "post" {
            return None;
        }
        let post = &body["post"];
        if post["author"]["is_me"].as_bool().unwrap_or(false) || text(post, "state") != "visible" {
            return None;
        }
        let id = text(post, "post_id");
        let context = ContextId::new(text(body, "group_id"));
        if id.is_empty() || context.as_str().is_empty() {
            return None;
        }
        Some(DomainEvent::MessageAnnounced {
            moment_id: message_moment_id(&context, self.local_id(id)),
            sequence,
        })
    }

    /// A leave held back by the group's pacing (`rate_limited`): the group
    /// shows "Leaving…" as a note on its way, not a failure. The note goes
    /// with the group once a listing no longer has it.
    pub fn group_leaving(&mut self, body: &Value, now: Timestamp) -> Vec<DomainEvent> {
        let context = ContextId::new(text(body, "context_id"));
        if !self.is_group(&context) {
            return Vec::new();
        }
        let moment = Moment {
            journal: None,
            order: None,
            id: message_moment_id(&context, LEAVING_NOTE),
            context_id: context,
            origin: self.own_origin(),
            at: now,
            kind: MomentKind::System(SystemPayload {
                level: SystemLevel::Info,
                text: super::reason::key::GROUP_LEAVING.to_owned(),
            }),
            lifecycle: Lifecycle::InProgress,
        };
        self.report_moment(moment).into_iter().collect()
    }

    /// The `group.mark_read` due for the shown group, once per new mark.
    pub(super) fn group_read(
        &mut self,
        context: &ContextId,
        account: &str,
    ) -> Option<crate::bus::BusRequest> {
        let (seq, mark) = self.newest_peer.get(context).cloned()?;
        if self.read_sent.get(context) == Some(&mark) {
            return None;
        }
        self.read_sent.insert(context.clone(), mark);
        Some(crate::bus::BusRequest::new(
            Some(account),
            "group",
            "group.mark_read",
            json!({ "group_id": context, "log_seq": seq }),
        ))
    }
}

/// This account's role in each listed group, by group id (`my_role`).
pub(super) fn own_roles(rows: &[Value]) -> BTreeMap<String, String> {
    rows.iter()
        .filter_map(|row| {
            let group = row["group_id"].as_str()?;
            let role = row["my_role"].as_str()?;
            Some((group.to_owned(), role.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::translate::Scope;

    fn translator() -> Translator {
        let mut t = Translator::new(Scope::Account(ramflux_desktop_core::AccountId::new("a")), "s");
        t.directory.self_principal = Some("me".to_owned());
        t
    }

    fn info(group: &str, name: &str) -> Value {
        json!({
            "group_id": group, "name": name, "tier": 1000, "members": 3, "my_role": "admin",
            "unread": 2, "last_activity_at": 1_700_000_000_000_i64,
            "last_post": { "log_seq": 4, "kind": "text", "snippet": "hello" },
        })
    }

    fn listed(t: &mut Translator, rows: &[Value]) -> Vec<DomainEvent> {
        let mut events = t
            .fetched(
                &Fetch::first(Paged::Conversations),
                &json!({"conversations": []}),
                Timestamp(0),
            )
            .events;
        events.extend(
            t.fetched(&Fetch::first(Paged::Groups), &json!({ "groups": rows }), Timestamp(0))
                .events,
        );
        events
    }

    #[test]
    fn a_listed_group_is_a_group_conversation_with_its_name_unread_and_role() {
        let mut t = translator();
        let events = listed(&mut t, &[info("g-1", "Team")]);
        let context = events
            .iter()
            .find_map(|e| match e {
                DomainEvent::ContextUpserted(c) => Some(c.clone()),
                _ => None,
            })
            .expect("a context");
        assert_eq!(context.id, ContextId::new("g-1"));
        assert_eq!(context.kind, ramflux_desktop_core::ContextKind::Group);
        assert_eq!(context.title, "Team");
        assert_eq!(context.unread, 2);
        assert_eq!(context.last_activity, Some(Timestamp(1_700_000_000_000)));
        assert_eq!(
            context.roles.get(&ParticipantId::new("me")),
            Some(&ramflux_desktop_core::Role::Admin)
        );
        assert_eq!(
            t.context_reads(&ContextId::new("g-1")),
            [Fetch::GroupHistory(ContextId::new("g-1"))]
        );
        // A group no longer listed (left, removed) leaves the list.
        let events = listed(&mut t, &[]);
        assert!(events.iter().any(|e| matches!(e, DomainEvent::ContextRemoved { .. })));
    }

    #[test]
    fn history_posts_become_messages_and_older_pages_continue_below_the_oldest() {
        let mut t = translator();
        let _ = listed(&mut t, &[info("g-1", "Team")]);
        let context = ContextId::new("g-1");
        let page = json!({
            "posts": [
                { "log_seq": 7, "appended_at": 7_000, "kind": "text", "post_id": "p7",
                  "author": { "anchor": "ana", "display": "Ana", "is_me": false },
                  "body": "hi", "reply_to": "p5", "mentions": [], "state": "visible" },
                { "log_seq": 6, "appended_at": 6_000, "kind": "membership", "changes": [] },
                { "log_seq": 5, "appended_at": 5_000, "kind": "text", "post_id": "p5",
                  "author": { "anchor": "me-anchor", "is_me": true },
                  "body": "first", "mentions": [], "state": "visible" },
                { "log_seq": 4, "appended_at": 4_000, "kind": "attachment", "post_id": "p4",
                  "author": { "anchor": "ana", "is_me": false }, "body": "", "state": "visible" },
                { "log_seq": null, "appended_at": null, "kind": "text", "post_id": "p8",
                  "author": { "anchor": "me-anchor", "is_me": true }, "body": "later",
                  "state": "pending", "send": { "state": "queued" } },
            ],
            "floor_log_seq": 1, "last_log_seq": 7, "more": true,
        });
        let events = t.fetched(&Fetch::GroupHistory(context.clone()), &page, Timestamp(0)).events;
        let moments: Vec<Moment> = events
            .iter()
            .filter_map(|e| match e {
                DomainEvent::MomentAdded(m) => Some((**m).clone()),
                _ => None,
            })
            .collect();
        let ids: Vec<&str> = moments.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["msg:g-1:p4", "msg:g-1:p5", "msg:g-1:p7", "msg:g-1:p8"]);
        let MomentKind::Message(hi) = &moments[2].kind else { panic!("a message") };
        assert_eq!(hi.text, "hi");
        assert_eq!(moments[2].origin, ParticipantId::new("ana"));
        assert_eq!(moments[2].at, Timestamp(7_000));
        assert_eq!(hi.reply_to.as_ref().map(|r| r.message_id.as_str()), Some("msg:g-1:p5"));
        assert_eq!(moments[1].origin, ParticipantId::new("me"));
        assert!(matches!(moments[0].kind, MomentKind::Fallback(_)));
        assert_eq!(moments[3].lifecycle, Lifecycle::InProgress);
        // The author is named by the daemon's display.
        assert!(events.iter().any(|e| matches!(e,
            DomainEvent::ParticipantUpserted(p) if p.id.as_str() == "ana" && p.display == "Ana")));
        assert_eq!(t.older_read(&context), Some(Fetch::GroupHistoryBefore(context.clone(), 4)));
        // The shown group's read mark is the newest post another member wrote.
        let read = t.group_read(&context, "a").expect("a read mark");
        assert_eq!(read.method, "group.mark_read");
        assert_eq!(read.body["log_seq"], 7);
        assert!(t.group_read(&context, "a").is_none(), "once per mark");
    }

    #[test]
    fn a_paced_leave_is_shown_as_leaving_not_as_a_failure() {
        let mut t = translator();
        let _ = listed(&mut t, &[info("g-1", "Team")]);
        let events = t.group_leaving(&json!({ "context_id": "g-1" }), Timestamp(5));
        let [DomainEvent::MomentAdded(moment)] = events.as_slice() else { panic!("one note") };
        assert_eq!(moment.lifecycle, Lifecycle::InProgress);
        assert!(matches!(&moment.kind,
            MomentKind::System(p) if p.text == "backend.group.leaving" && p.level == SystemLevel::Info));
        assert!(t.group_leaving(&json!({ "context_id": "g-1" }), Timestamp(6)).is_empty());
        assert!(t.group_leaving(&json!({ "context_id": "dm" }), Timestamp(6)).is_empty());
    }

    #[test]
    fn a_group_event_reads_the_list_and_announces_posts_by_others() {
        let mut t = translator();
        let _ = listed(&mut t, &[info("g-1", "Team")]);
        t.set_focus(Some(ContextId::new("g-1")));
        let post = json!({ "seq": 3, "at": 1, "group_id": "g-1", "kind": "post",
            "post": { "post_id": "p9", "author": { "anchor": "ana", "is_me": false },
                      "state": "visible", "kind": "text" } });
        let translated = t.streamed(
            GROUP_EVENT_TOPIC,
            &post,
            super::super::stream::Frame { seq: Some(3), at: None },
            Timestamp(0),
        );
        assert_eq!(
            translated.follow,
            [Fetch::GroupHistory(ContextId::new("g-1")), Fetch::first(Paged::Groups)]
        );
        assert!(translated.events.iter().any(|e| matches!(e,
            DomainEvent::MessageAnnounced { moment_id, sequence: 3 } if moment_id.as_str() == "msg:g-1:p9")));
        let mine = json!({ "group_id": "g-1", "kind": "post",
            "post": { "post_id": "p10", "author": { "is_me": true }, "state": "visible" } });
        assert!(t.group_event_announced(&mine, 4).is_none());
        let other = json!({ "group_id": "g-2", "kind": "read" });
        assert_eq!(t.group_event_reads(&other), [Fetch::first(Paged::Groups)]);
    }
}
