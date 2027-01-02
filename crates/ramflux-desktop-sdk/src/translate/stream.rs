// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Topics of the daemon's event stream and what each one calls for.
//!
//! Event bodies carry ids and metadata, never content, so most events are
//! not shown as such: an event calls for the reads that refresh what it
//! names, and those reads report the differences as usual (the translator
//! emits only what changed, so a replayed or repeated event changes
//! nothing). A conversation someone else starts (`conversation.changed`,
//! or a `message.received` naming a conversation not shown yet) appears
//! through the conversation directory.
//!
//! The daemon's own state topics are read directly: `account.state` (this
//! account locked) and `sync.status` (its background sync, shown in
//! diagnostics).
//!
//! `message.received` is also an announcement: the daemon publishes it only
//! when it commits a message it received from the network, never for an
//! edit, a reaction, a receipt or a page read. It becomes a
//! [`DomainEvent::MessageAnnounced`] with the stream entry's journal
//! sequence, the only thing a system notification is raised for; a
//! `group.event` `post` by another member is announced the same way (see
//! `mls_group`). A row's own `journal_sequence` is its *last change* and so cannot
//! tell an arrival from an old message that someone reacted to.

use ramflux_desktop_core::{ContextId, DaemonSyncState, DomainEvent, Timestamp};
use serde_json::Value;

use super::conversation::message_moment_id;
use super::{Translator, seconds, text};
use crate::plan::fetch::{Fetch, Paged};

/// Topics whose events call for reads.
pub const READ_TOPICS: &[&str] = &[
    "conversation.changed",
    "message.received",
    "message.updated",
    "contact.changed",
    super::identity_status::IDENTITY_CHANGED,
    super::identity_status::DEVICES_CHANGED,
    "object.changed",
    "object.transfer.progress",
    "mcp.approval.request",
    "mcp.approval.granted",
    "mcp.approval.denied",
    "agent.approval",
    "message.unrouted",
    "surface.changed",
    "surface.rejected",
    "task.changed",
    super::mls_group::GROUP_EVENT,
    super::avatar::PROFILE_AVATAR_CHANGED,
];

/// The daemon's state topics, read directly.
pub const STATE_TOPICS: [&str; 3] =
    ["account.state", "sync.status", crate::bus::client::SESSION_CHANGED];

/// The voice call topic (CALL-01 §6), subscribed only to a daemon with the
/// call API; its body is the call row, read directly.
pub const CALL_TOPIC: &str = "call.changed";

/// Live bidirectional 1:1 call translation subtitle stream topic.
pub const CALL_TRANSLATION_TOPIC: &str = "call.translation";

/// The conversation send state-change topic (`SDK-LAT-SEND-02`), carrying
/// terminal (`submitted` / `failed`) and intermediate (`pending`) outcomes
/// correlated by `operation_id` and `client_message_id`.
pub const SEND_CHANGED_TOPIC: &str = "conversation.send.changed";

/// Live PRX agent turn progress topic (`agent.progress`), carrying transient
/// thinking / tool / terminal state per run without mutating message history.
pub const AGENT_PROGRESS_TOPIC: &str = "agent.progress";

/// Live on-device voice transcription progress & completion topic
/// (`voice.transcript.updated`).
pub const VOICE_TRANSCRIPT_UPDATED_TOPIC: &str = "voice.transcript.updated";

/// Approval and tool topics the stream carries as pushed events (their
/// bodies are translated directly, besides the reads they call for).
pub const PUSHED_TOPICS: [&str; 6] = [
    "mcp.approval.request",
    "mcp.approval.granted",
    "mcp.approval.denied",
    "mcp.tool.started",
    "ramflux.a2ui.action_submitted",
    "ramflux.a2ui.action_result",
];

/// Every topic the desktop subscribes to on the stream, with the
/// daemon's attachment transfer snapshots. Not subscribed: `node.health`
/// (it names no node), tool starts and the older A2UI records (they have no
/// conversation to land in; conversation surfaces come through
/// `surface.changed`).
pub fn topics() -> Vec<&'static str> {
    READ_TOPICS
        .iter()
        .chain(STATE_TOPICS.iter())
        .copied()
        .chain([
            super::objects::TRANSFER_TOPIC,
            super::history_erase::TOPIC,
            SEND_CHANGED_TOPIC,
            AGENT_PROGRESS_TOPIC,
            VOICE_TRANSCRIPT_UPDATED_TOPIC,
        ])
        .collect()
}

/// The daemon's background sync as `sync.status` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DaemonSync {
    /// Its state, when the daemon named a known one.
    pub state: Option<DaemonSyncState>,
    /// When it last ran.
    pub last_run: Option<Timestamp>,
    /// Inbound messages it holds but cannot route yet.
    pub unrouted: Option<u64>,
}

impl DaemonSync {
    /// Reads a `sync.status` body.
    pub fn from_body(body: &Value) -> Self {
        let state = match text(body, "state") {
            "running" => Some(DaemonSyncState::Running),
            "idle" => Some(DaemonSyncState::Idle),
            "error" => Some(DaemonSyncState::Error),
            _ => None,
        };
        Self {
            state,
            last_run: body.get("last_run").and_then(seconds),
            unrouted: body.get("unrouted").and_then(Value::as_u64),
        }
    }
}

/// Whether an `account.state` body says `account` was locked.
pub fn locks(body: &Value, account: &str) -> bool {
    text(body, "local_account_id") == account && text(body, "state") == "locked"
}

/// The conversation an event names, in any of the shapes the daemon uses:
/// a top-level `conversation_id`, a conversation row (`conversation.id`),
/// a message row (`message.conversation_id`), or, for
/// `conversation.changed`, the row itself (`id`).
pub fn conversation_of(topic: &str, body: &Value) -> Option<ContextId> {
    let nested = |outer: &str, field: &str| {
        body.get(outer).and_then(|v| v.get(field)).and_then(Value::as_str).filter(|s| !s.is_empty())
    };
    let top = |field: &str| body.get(field).and_then(Value::as_str).filter(|s| !s.is_empty());
    top("conversation_id")
        .or_else(|| nested("conversation", "id"))
        .or_else(|| nested("message", "conversation_id"))
        .or_else(|| (topic == "conversation.changed").then(|| top("id")).flatten())
        .map(ContextId::new)
}

/// The stream entry an event came in: its sequence number and time (Unix
/// seconds), when the daemon gives them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Frame {
    /// Sequence number.
    pub seq: Option<u64>,
    /// Time, in Unix seconds.
    pub at: Option<i64>,
}

impl Translator {
    /// What a stream event shows by itself (a task decision the assignee
    /// could not confirm, a task the daemon pruned, an authenticated
    /// rename), and the reads it calls for. A rename takes its id and time
    /// from the stream entry (`frame`); `now` when the frame has no time.
    pub fn streamed(
        &mut self,
        topic: &str,
        body: &Value,
        frame: Frame,
        now: Timestamp,
    ) -> super::Translated {
        let mut follow = self.stream_reads(topic, body);
        let mut events: Vec<DomainEvent> = self.announced(topic, body, frame).into_iter().collect();
        if topic == super::identity_status::IDENTITY_CHANGED {
            let (changed, reads) = self.identity_changed_event(body, now);
            events.extend(changed);
            follow.extend(reads);
        }
        if topic == "task.changed" {
            events.extend(self.task_decision_rejected(body));
            events.extend(self.task_removed(body));
        }
        if topic == super::contacts::CONTACT_CHANGED {
            events.extend(self.contact_changed(body, frame, now));
        }
        if topic == super::history_erase::TOPIC {
            events.extend(self.history_erase(body, frame, now));
        }
        if topic == AGENT_PROGRESS_TOPIC
            && let Some(event) = super::agents::progress_event(&self.contexts, body, frame, now)
        {
            events.push(event);
        }
        if topic == VOICE_TRANSCRIPT_UPDATED_TOPIC {
            let (vt_events, vt_follow) = self.streamed_voice_transcript(body);
            events.extend(vt_events);
            for fetch in vt_follow {
                if !follow.contains(&fetch) {
                    follow.push(fetch);
                }
            }
        }
        if topic == CALL_TRANSLATION_TOPIC
            && let Some(event) = super::calls::call_translation_subtitle(body)
        {
            events.push(event);
        }
        if topic == super::mls_group::GROUP_EVENT {
            let mut enriched = body.clone();
            if let Some(obj) = enriched.as_object_mut() {
                if !obj.contains_key("seq")
                    && let Some(seq) = frame.seq
                {
                    obj.insert("seq".to_owned(), serde_json::json!(seq));
                }
                if !obj.contains_key("appended_at")
                    && let Some(at) = frame.at
                {
                    obj.insert("appended_at".to_owned(), serde_json::json!(at * 1000));
                }
            }
            if let Some(event) = super::mls_group::group_event(&enriched) {
                let extra = self.register_mls_events(std::slice::from_ref(&event));
                let (cached_avatars, avatar_follow) =
                    self.mls_avatar_sync(std::slice::from_ref(&event));
                for fetch in avatar_follow {
                    if !follow.contains(&fetch) {
                        follow.push(fetch);
                    }
                }
                events.extend(extra);
                events.push(event);
                events.extend(cached_avatars);
            }
        }
        if topic == super::avatar::PROFILE_AVATAR_CHANGED {
            let translated = self.own_avatar_changed(body);
            events.extend(translated.events);
            for fetch in translated.follow {
                if !follow.contains(&fetch) {
                    follow.push(fetch);
                }
            }
        }
        super::Translated { events, follow }
    }

    /// The announcement a received-message event carries: the message it
    /// names (its moment id, as the read model's row will have it) and the
    /// stream entry's journal sequence. None for other topics, without a
    /// sequence, or for a message deleted before the event was read.
    fn announced(&self, topic: &str, body: &Value, frame: Frame) -> Option<DomainEvent> {
        let sequence = frame.seq.filter(|seq| *seq > 0)?;
        if topic != "message.received" {
            return None;
        }
        let message = &body["message"];
        if message["deleted"].as_bool() == Some(true)
            || body["notification_suppressed"].as_bool() == Some(true)
            || message["notification_suppressed"].as_bool() == Some(true)
            || body["is_notepad"].as_bool() == Some(true)
            || body["conversation"]["is_notepad"].as_bool() == Some(true)
        {
            return None;
        }
        let id = [text(message, "id"), text(message, "message_id")]
            .into_iter()
            .find(|id| !id.is_empty())?;
        let context = conversation_of(topic, body)?;
        if ramflux_desktop_core::is_notepad_id(&context)
            || self.contexts.get(&context).is_some_and(ramflux_desktop_core::Context::is_notepad)
        {
            return None;
        }
        Some(DomainEvent::MessageAnnounced {
            moment_id: message_moment_id(&context, self.local_id(id)),
            sequence,
        })
    }

    /// The reads a stream event calls for (none for other topics).
    pub fn stream_reads(&self, topic: &str, body: &Value) -> Vec<Fetch> {
        let conversations = Fetch::first(Paged::Conversations);
        let context = conversation_of(topic, body);
        let kind = context.as_ref().and_then(|c| self.contexts.get(c)).map(|c| c.kind);
        match topic {
            "conversation.changed" => vec![conversations],
            "message.received" | "message.updated" => {
                match (context, kind) {
                    (Some(context), Some(_)) => {
                        let mut reads = self.messages_read(&context);
                        reads.push(conversations);
                        reads
                    }
                    // A conversation not shown yet: the directory lists it.
                    _ => vec![conversations],
                }
            }
            super::mls_group::GROUP_EVENT => vec![Fetch::first(Paged::Groups)],
            "contact.changed" => vec![Fetch::ContactList, Fetch::first(Paged::Identities)],
            // The identity change itself is translated by `streamed`; its
            // status is read there. A device set change reads the security
            // of a direct conversation shown.
            super::identity_status::DEVICES_CHANGED => context
                .filter(|_| kind == Some(ramflux_desktop_core::ContextKind::Direct))
                .map(|context| vec![Fetch::ConversationSecurity(context)])
                .unwrap_or_default(),
            "mcp.approval.request" | "mcp.approval.granted" | "mcp.approval.denied" => {
                vec![Fetch::first(Paged::Approvals), Fetch::Grants]
            }
            topic if topic == "agent.approval" || topic.starts_with("agent.approval.") => {
                vec![Fetch::AgentApprovals]
            }
            "state.changed"
                if body
                    .get("key")
                    .or_else(|| body.get("kind"))
                    .or_else(|| body.get("state_kind"))
                    .and_then(Value::as_str)
                    .is_some_and(|k| k.starts_with("agent-approval/")) =>
            {
                vec![Fetch::AgentApprovals]
            }
            // Held until the daemon can route it; it lists it then.
            "message.unrouted" => vec![conversations],
            // Metadata only: read the surface when it names another state
            // than the one shown (a rejection names the surface, if any).
            "surface.changed" | "surface.rejected" => {
                let mut reads: Vec<Fetch> = match text(body, "surface_ref") {
                    "" => Vec::new(),
                    _ if topic == "surface.changed" && !self.surface_stale(body) => Vec::new(),
                    reference => vec![Fetch::Surface(reference.to_owned())],
                };
                if context.is_some() && kind.is_none() {
                    reads.push(conversations);
                }
                reads
            }
            // Metadata only: read the task when it names a state not shown,
            // plus approvals and grants so inline Approve/Deny resolves
            // `grant_approval_* -> task_approval_*` immediately.
            "task.changed" => {
                let mut reads: Vec<Fetch> = Vec::new();
                if self.task_stale(body) {
                    reads.extend(Self::task_read(body));
                    for extra in [Fetch::first(Paged::Approvals), Fetch::Grants] {
                        if !reads.contains(&extra) {
                            reads.push(extra);
                        }
                    }
                }
                if context.is_some() && kind.is_none() {
                    reads.push(conversations);
                }
                reads
            }
            _ => Vec::new(),
        }
    }

    /// The reads that show the watched contexts' stored messages (no pull
    /// from the node: the daemon receives by itself).
    pub fn watched_reads(&self) -> Vec<Fetch> {
        self.watched().into_iter().flat_map(|(id, _)| self.messages_read(&id)).collect()
    }

    /// Recover watched conversations and already loaded tasks and surfaces.
    /// A directory row alone never causes history reads or a group pull.
    /// Known tasks and surfaces remain recoverable after focus moves away.
    pub fn recovery_reads(&self) -> Vec<Fetch> {
        let mut reads = self.watched_reads();
        reads.extend(self.tasks.values().map(|task| {
            Fetch::Task(task.target.conversation.clone(), task.target.task_id.clone())
        }));
        reads.extend(self.surfaces.keys().cloned().map(Fetch::Surface));
        reads
    }

    /// The read that shows one context's stored messages, if it is known.
    pub fn context_reads(&self, context: &ContextId) -> Vec<Fetch> {
        if self.contexts.contains_key(context) { self.messages_read(context) } else { Vec::new() }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::translate::Scope;

    fn translator() -> Translator {
        Translator::new(Scope::Account(ramflux_desktop_core::AccountId::new("a")), "s")
    }

    #[test]
    fn recovery_reads_only_two_watched_of_fifty_listed_conversations() {
        let mut translator = translator();
        let rows: Vec<_> = (0..50)
            .map(|n| json!({"id": format!("c-{n}"), "kind": "direct", "participants": []}))
            .collect();
        translator.fetched(
            &Fetch::first(Paged::Conversations),
            &json!({"conversations": rows}),
            Timestamp(0),
        );
        translator.set_pins(vec![ContextId::new("c-0")]);
        translator.set_focus(Some(ContextId::new("c-1")));
        let reads = translator.recovery_reads();
        assert_eq!(translator.contexts.len(), 50);
        assert_eq!(reads.len(), 6, "three reads per watched conversation only");
        assert_eq!(reads.iter().filter(|r| matches!(r, Fetch::Messages(_))).count(), 2);
        translator.set_focus(None);
        translator.set_pins(Vec::new());
        assert!(
            translator.recovery_reads().is_empty(),
            "unwatched directory rows require no recovery"
        );
    }

    #[test]
    fn a_new_conversation_is_read_from_the_directory() {
        let translator = translator();
        let received = json!({
            "message": { "id": "m-1", "conversation_id": "new" },
            "conversation": { "id": "new" },
        });
        assert_eq!(
            translator.stream_reads("message.received", &received),
            [Fetch::first(Paged::Conversations)]
        );
        assert_eq!(
            translator.stream_reads("conversation.changed", &json!({ "id": "new" })),
            [Fetch::first(Paged::Conversations)]
        );
        assert!(translator.stream_reads("mcp.tool.started", &json!({})).is_empty());
        assert!(translator.stream_reads("sync.status", &json!({})).is_empty());
    }

    #[test]
    fn conversations_are_found_in_every_body_shape() {
        let id = Some(ContextId::new("c-1"));
        let receipt = json!({ "message_id": "m", "conversation_id": "c-1" });
        assert_eq!(conversation_of("message.updated", &receipt), id);
        let row = json!({ "message": { "conversation_id": "c-1" }, "conversation": {} });
        assert_eq!(conversation_of("message.received", &row), id);
        let joined = json!({ "message": {}, "conversation": { "id": "c-1" } });
        assert_eq!(conversation_of("message.received", &joined), id);
        assert_eq!(conversation_of("conversation.changed", &json!({ "id": "c-1" })), id);
        assert_eq!(conversation_of("object.changed", &json!({ "id": "o-1" })), None);
    }

    const DM: &str = "dm-ana";

    /// A translator that knows the direct conversation [`DM`].
    fn knowing_dm() -> Translator {
        let mut translator = translator();
        translator.fetched(
            &Fetch::first(Paged::Conversations),
            &json!({"conversations": [{"id": DM, "kind": "direct", "participants": []}]}),
            Timestamp(0),
        );
        translator
    }

    /// A read-model row Ana wrote, last changed at `journal`.
    fn row(id: &str, journal: u64, hlc: u64) -> Value {
        json!({
            "id": id, "conversation_id": DM,
            "author": {"account_anchor": "", "device_id": "device-ana", "device_epoch": 0},
            "hlc_ms": hlc, "journal_sequence": journal, "is_own": false,
            "state": "content", "kind": "message", "text": "hello",
            "revision": 0, "edited": false, "reactions": [], "receipts": [],
        })
    }

    fn page(rows: &[Value], snapshot: u64) -> Value {
        json!({
            "schema": "ramflux.message.read_model.v1", "conversation_id": DM,
            "messages": rows, "next_before": null, "snapshot_sequence": snapshot,
        })
    }

    fn changes(rows: &[Value], snapshot: u64) -> Value {
        json!({
            "schema": "ramflux.message.read_model.v1", "conversation_id": DM,
            "changes": rows, "next_after": snapshot, "more": false,
            "snapshot_sequence": snapshot,
        })
    }

    /// The journal position of each moment added, by id.
    fn positions(events: &[DomainEvent]) -> Vec<(String, Option<u64>)> {
        events
            .iter()
            .filter_map(|event| match event {
                DomainEvent::MomentAdded(moment) => {
                    Some((moment.id.as_str().to_owned(), moment.journal))
                }
                _ => None,
            })
            .collect()
    }

    fn snapshots(events: &[DomainEvent]) -> Vec<u64> {
        events
            .iter()
            .filter_map(|event| match event {
                DomainEvent::JournalSnapshot { sequence } => Some(*sequence),
                _ => None,
            })
            .collect()
    }

    fn announcements(events: &[DomainEvent]) -> Vec<(String, u64)> {
        events
            .iter()
            .filter_map(|event| match event {
                DomainEvent::MessageAnnounced { moment_id, sequence } => {
                    Some((moment_id.as_str().to_owned(), *sequence))
                }
                _ => None,
            })
            .collect()
    }

    fn moment(id: &str) -> String {
        format!("msg:{DM}:{id}")
    }

    #[test]
    fn rows_carry_their_journal_position_except_on_an_older_page() {
        let mut translator = knowing_dm();
        // The newest page: its snapshot first, then each row at its position.
        let newest = translator.fetched(
            &Fetch::Messages(ContextId::new(DM)),
            &page(&[row("m2", 3, 2_000), row("m1", 2, 1_000)], 3),
            Timestamp(0),
        );
        assert_eq!(snapshots(&newest.events), [3]);
        assert!(matches!(newest.events.first(), Some(DomainEvent::JournalSnapshot { .. })));
        assert_eq!(positions(&newest.events), [(moment("m1"), Some(2)), (moment("m2"), Some(3))]);
        // An older page is history: its rows carry no position, whatever
        // their last change.
        let older = translator.fetched(
            &Fetch::MessagesBefore(ContextId::new(DM), "{}".into()),
            &page(&[row("m0", 40, 500)], 41),
            Timestamp(0),
        );
        assert_eq!(positions(&older.events), [(moment("m0"), None)]);
        // A change read: the row's position and the read's snapshot.
        let changed = translator.fetched(
            &Fetch::MessageChanges(ContextId::new(DM), 3),
            &changes(&[row("m3", 5, 3_000)], 5),
            Timestamp(0),
        );
        assert_eq!(snapshots(&changed.events), [5]);
        assert_eq!(positions(&changed.events), [(moment("m3"), Some(5))]);
        // None of these is an announcement.
        for events in [&newest.events, &older.events, &changed.events] {
            assert!(announcements(events).is_empty(), "{events:?}");
        }
    }

    #[test]
    fn a_reaction_or_an_edit_on_an_old_message_is_never_announced() {
        let mut translator = knowing_dm();
        translator.fetched(
            &Fetch::Messages(ContextId::new(DM)),
            &page(&[row("m1", 3, 2_000)], 3),
            Timestamp(0),
        );
        // Someone reacts to Ana's old message, never loaded here: the daemon
        // says the row changed, the change read brings it at a position far
        // above the snapshot.
        let updated = json!({"message_id": "old-x", "conversation_id": DM});
        let frame = Frame { seq: Some(10), at: None };
        let event = translator.streamed("message.updated", &updated, frame, Timestamp(0));
        assert!(announcements(&event.events).is_empty());
        let mut reacted = row("old-x", 10, 2_023);
        reacted["reactions"] = json!([{"emoji": "+1", "count": 1}]);
        let read = translator.fetched(
            &Fetch::MessageChanges(ContextId::new(DM), 3),
            &changes(&[reacted], 10),
            Timestamp(0),
        );
        assert_eq!(positions(&read.events), [(moment("old-x"), Some(10))]);
        assert!(announcements(&read.events).is_empty(), "a changed row is not an arrival");
    }

    #[test]
    fn a_received_message_is_announced_with_its_stream_sequence() {
        let translator_events = |topic: &str, body: &Value, seq: Option<u64>| {
            let mut translator = knowing_dm();
            let frame = Frame { seq, at: None };
            announcements(&translator.streamed(topic, body, frame, Timestamp(0)).events)
        };
        let received = json!({
            "message": {"id": "m-new", "message_id": "m-new", "conversation_id": DM},
            "conversation": {"id": DM},
        });
        assert_eq!(
            translator_events("message.received", &received, Some(11)),
            [(moment("m-new"), 11)]
        );
        // No sequence, a deleted message, another topic: no announcement.
        assert!(translator_events("message.received", &received, None).is_empty());
        assert!(translator_events("message.received", &received, Some(0)).is_empty());
        let deleted = json!({
            "message": {"message_id": "m-new", "conversation_id": DM, "deleted": true},
            "conversation": {"id": DM},
        });
        assert!(translator_events("message.received", &deleted, Some(13)).is_empty());
        assert!(translator_events("message.updated", &received, Some(14)).is_empty());
        assert!(translator_events("conversation.changed", &received, Some(15)).is_empty());
    }

    #[test]
    fn daemon_state_topics_are_read_directly() {
        let sync = DaemonSync::from_body(&json!({ "state": "idle", "last_run": 7, "unrouted": 2 }));
        assert_eq!(sync.state, Some(DaemonSyncState::Idle));
        assert_eq!(sync.last_run, Some(Timestamp(7_000)));
        assert_eq!(sync.unrouted, Some(2));
        assert_eq!(DaemonSync::from_body(&json!({ "state": "odd" })).state, None);
        let locked = json!({ "local_account_id": "a", "state": "locked" });
        assert!(locks(&locked, "a"));
        assert!(!locks(&locked, "b"));
        assert!(!locks(&json!({ "local_account_id": "a", "state": "unlocked" }), "a"));
    }

    #[test]
    fn topics_include_conversation_send_changed() {
        let subscribed = topics();
        assert!(
            subscribed.contains(&SEND_CHANGED_TOPIC),
            "bus.subscribe topics must include conversation.send.changed: {subscribed:?}"
        );
    }
}
