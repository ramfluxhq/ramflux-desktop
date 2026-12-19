// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! PRX history erase notices. A delete for everyone in a conversation makes
//! the daemon ask PRX to erase its copy of that conversation; the daemon
//! reports each step on `prx.history.erase.changed`
//! `{conversation_id, agent_id|null, attempt 1..8, state}`. Each becomes a
//! system moment in the conversation, one per conversation and agent, the
//! latest state replacing the one before:
//!
//! - `in_progress`: erasing, the user is told when it ends;
//! - `completed`: erased, and announced like an arriving message so the
//!   notification gate raises a local notification (once, above the
//!   account's first snapshot);
//! - `failed_final`: the failure, with Retry. Retry sends the delete for
//!   everyone that started the erase again under its own retry key
//!   ([`crate::plan::message::EraseRequest`]); the daemon answers the stored
//!   receipt and re-arms the erase.

use ramflux_desktop_core::{
    ContextId, DomainEvent, Lifecycle, Moment, MomentKind, SystemLevel, SystemPayload, Timestamp,
    history_erase,
};
use serde_json::Value;

use super::conversation::message_moment_id;
use super::stream::Frame;
use super::{Translator, text};
use crate::plan::message::EraseRequest;

/// The daemon's topic.
pub const TOPIC: &str = "prx.history.erase.changed";

impl Translator {
    /// Remembers a delete for everyone as it was sent, per conversation (the
    /// latest wins), so a failed erase can be retried.
    pub fn erase_sent(&mut self, request: EraseRequest) {
        let context = ContextId::new(text(&request.body, "conversation_id"));
        if !context.as_str().is_empty() {
            self.erase_requests.insert(context, request);
        }
    }

    /// The delete for everyone that started an erase of `context`.
    pub(super) fn erase_request_of(&self, context: &ContextId) -> Option<&EraseRequest> {
        self.erase_requests.get(context)
    }

    /// The notice a `prx.history.erase.changed` event shows, and for a
    /// completed erase its announcement. Nothing for an unknown state or a
    /// conversation this session does not list.
    pub(super) fn history_erase(
        &mut self,
        body: &Value,
        frame: Frame,
        now: Timestamp,
    ) -> Vec<DomainEvent> {
        let raw = text(body, "conversation_id");
        let direct = ContextId::new(raw);
        let context = if self.contexts.contains_key(&direct) {
            direct
        } else if let Some(group_id) =
            raw.strip_prefix(ramflux_desktop_core::mls_group::CONTEXT_PREFIX)
        {
            if self.directory.groups.contains_key(group_id) {
                ramflux_desktop_core::mls_group::context_id(group_id)
            } else {
                let unprefixed = ContextId::new(group_id);
                if self.contexts.contains_key(&unprefixed) {
                    unprefixed
                } else {
                    return Vec::new();
                }
            }
        } else if self.directory.groups.contains_key(raw) {
            ramflux_desktop_core::mls_group::context_id(raw)
        } else {
            return Vec::new();
        };
        let (level, note, lifecycle) = match text(body, "state") {
            "in_progress" => (SystemLevel::Info, history_erase::IN_PROGRESS, Lifecycle::InProgress),
            "completed" => (SystemLevel::Info, history_erase::COMPLETED, Lifecycle::Done),
            "failed_final" => (SystemLevel::Error, history_erase::FAILED, Lifecycle::Failed),
            _ => return Vec::new(),
        };
        // One notice per agent; an erase that never reached an agent has none.
        let agent = body["agent_id"].as_str().unwrap_or_default();
        let local: String = agent
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .take(64)
            .collect();
        let id = message_moment_id(&context, &format!("prx-erase:{local}"));
        let moment = Moment {
            journal: None,
            order: None,
            id: id.clone(),
            context_id: context,
            origin: self.own_origin(),
            at: frame.at.map_or(now, |at| Timestamp(at.saturating_mul(1000))),
            kind: MomentKind::System(SystemPayload { level, text: note.to_owned() }),
            lifecycle,
        };
        let mut events: Vec<DomainEvent> = self.report_moment(moment).into_iter().collect();
        if note == history_erase::COMPLETED
            && let Some(sequence) = frame.seq.filter(|seq| *seq > 0)
        {
            events.push(DomainEvent::MessageAnnounced { moment_id: id, sequence });
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::bus::BusRequest;

    fn translator() -> Translator {
        let mut t = Translator::new(
            super::super::Scope::Account(ramflux_desktop_core::AccountId::new("acct")),
            "s",
        );
        let rows =
            json!({"conversations": [{"id": "conv-1", "kind": "direct", "participants": []}]});
        t.fetched(
            &crate::plan::fetch::Fetch::first(crate::plan::fetch::Paged::Conversations),
            &rows,
            Timestamp(0),
        );
        t
    }

    fn event(state: &str) -> Value {
        json!({"conversation_id": "conv-1", "agent_id": "agent-a", "attempt": 2, "state": state})
    }

    fn note(events: &[DomainEvent]) -> Option<(SystemLevel, String, Lifecycle)> {
        events.iter().find_map(|e| match e {
            DomainEvent::MomentAdded(m) => match &m.kind {
                MomentKind::System(p) => Some((p.level, p.text.clone(), m.lifecycle)),
                _ => None,
            },
            DomainEvent::MomentUpdated { kind: Some(MomentKind::System(p)), lifecycle, .. } => {
                Some((p.level, p.text.clone(), lifecycle.unwrap_or(Lifecycle::Done)))
            }
            _ => None,
        })
    }

    #[test]
    fn each_erase_state_replaces_the_notice_and_a_completion_is_announced() {
        let mut t = translator();
        let frame = Frame { seq: Some(7), at: Some(1_900_000_000) };
        let now = Timestamp(1000);
        let running = t.history_erase(&event("in_progress"), frame, now);
        assert_eq!(
            note(&running),
            Some((SystemLevel::Info, history_erase::IN_PROGRESS.into(), Lifecycle::InProgress))
        );
        assert!(!running.iter().any(|e| matches!(e, DomainEvent::MessageAnnounced { .. })));
        let done = t.history_erase(&event("completed"), frame, now);
        assert!(matches!(done.first(), Some(DomainEvent::MomentUpdated { .. })), "replaced");
        assert_eq!(note(&done).map(|n| n.1), Some(history_erase::COMPLETED.into()));
        assert!(
            done.iter().any(|e| matches!(e, DomainEvent::MessageAnnounced { sequence: 7, .. }))
        );
        let failed = t.history_erase(&event("failed_final"), frame, now);
        assert_eq!(
            note(&failed),
            Some((SystemLevel::Error, history_erase::FAILED.into(), Lifecycle::Failed))
        );
        assert!(t.history_erase(&event("other"), frame, now).is_empty());
        let mut unknown = event("completed");
        unknown["conversation_id"] = json!("conv-unknown");
        assert!(t.history_erase(&unknown, frame, now).is_empty());
    }

    #[test]
    fn a_retry_sends_the_delete_for_everyone_again_under_its_key() {
        let mut t = translator();
        let body = json!({"conversation_id": "conv-1", "message_id": "m", "scope": "everyone"});
        let sent = BusRequest::new(Some("acct"), "message", "conversation.delete", body.clone())
            .with_operation_id("desk-op-1".into());
        let local = BusRequest::new(
            Some("acct"),
            "message",
            "conversation.delete",
            json!({"conversation_id": "conv-1", "message_id": "m", "scope": "local"}),
        )
        .with_operation_id("desk-op-2".into());
        assert_eq!(EraseRequest::of(&local), None, "a local delete starts no erase");
        t.erase_sent(EraseRequest::of(&sent).expect("a delete for everyone"));
        let erase = t.erase_request_of(&ContextId::new("conv-1")).expect("kept");
        let again = erase.request();
        assert_eq!(again.method, "conversation.delete");
        assert_eq!(again.body, body);
        assert_eq!(again.operation_id.as_deref(), Some("desk-op-1"));
        assert!(t.erase_request_of(&ContextId::new("conv-2")).is_none());
    }

    #[test]
    fn history_erase_resolves_mls_group_keys() {
        let mut t = translator();
        let group_rows = json!({
            "groups": [{
                "group_id": "grp-1",
                "name": "Team",
                "epoch": 1,
                "members": [],
            }]
        });
        t.fetched(
            &crate::plan::fetch::Fetch::first(crate::plan::fetch::Paged::Groups),
            &group_rows,
            Timestamp(0),
        );
        let frame = Frame { seq: Some(9), at: Some(1_900_000_000) };
        let now = Timestamp(2000);
        let mls_prefixed = json!({
            "conversation_id": "mls:grp-1",
            "agent_id": "agent-a",
            "attempt": 1,
            "state": "completed",
        });
        let events = t.history_erase(&mls_prefixed, frame, now);
        assert_eq!(note(&events).map(|n| n.1), Some(history_erase::COMPLETED.into()));
    }
}
