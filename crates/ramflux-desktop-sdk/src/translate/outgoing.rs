// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! What this device sends that the daemon has not listed yet: a new
//! conversation (an attachment on its way: see `objects`).
//!
//! - A started conversation is shown as soon as the daemon accepted its
//!   first message; its `conversation.directory` row follows with the next
//!   read and replaces it. Until the directory lists it once, a listing
//!   without it (read before the start) does not remove it.

use std::collections::BTreeSet;

use ramflux_desktop_core::{
    Context, ContextId, ContextKind, DomainEvent, Lifecycle, MessagePayload, Moment, MomentKind,
    ParticipantId, Receipt, Timestamp,
};
use serde_json::Value;

use super::conversation::message_moment_id;
use super::{Translator, text};
use crate::directory::field;

impl Translator {
    /// Projects a locally submitted text message using its final daemon identity.
    pub(crate) fn outgoing_message(
        &mut self,
        body: &Value,
        message: &str,
        receipt: Receipt,
        at: Timestamp,
    ) -> Vec<DomainEvent> {
        let context = ContextId::new(text(body, "context_id"));
        let target = self.local_id(message).to_owned();
        self.remember_sent(&target, text(body, "text"));
        if matches!(receipt, Receipt::Sending | Receipt::WaitingForNode { .. }) {
            self.sending.insert(target.clone(), context.clone());
            if message != target {
                self.sending.insert(message.to_owned(), context.clone());
            }
        } else {
            self.sending.remove(message);
            self.sending.remove(&target);
        }
        if matches!(receipt, Receipt::Failed { .. }) {
            self.failed_ids.insert(target.clone());
            let body_text = text(body, "text").to_owned();
            if !body_text.is_empty()
                && !self.failed_sends.iter().any(|(ctx, id, _)| ctx == &context && id == &target)
            {
                if self.failed_sends.len() >= 64 {
                    self.failed_sends.remove(0);
                }
                self.failed_sends.push((context.clone(), target.clone(), body_text));
            }
        } else if matches!(receipt, Receipt::Sent | Receipt::Delivered | Receipt::Read) {
            self.failed_ids.remove(&target);
            self.failed_sends.retain(|(_, id, _)| id != &target);
        }
        let moment = Moment {
            journal: None,
            order: None,
            id: message_moment_id(&context, &target),
            context_id: context,
            origin: self.own_origin(),
            at,
            lifecycle: match receipt {
                Receipt::Failed { .. } => Lifecycle::Failed,
                Receipt::Sent => Lifecycle::Done,
                _ => Lifecycle::InProgress,
            },
            kind: MomentKind::Message(MessagePayload {
                text: text(body, "text").to_owned(),
                receipt,
                tombstone: false,
                attachment: None,
                franking: None,
                ..Default::default()
            }),
        };
        self.report_moment(moment).into_iter().collect()
    }

    /// A conversation this device started (its first message was accepted).
    pub(super) fn conversation_started(
        &mut self,
        body: &Value,
        answer: &Value,
    ) -> Vec<DomainEvent> {
        let id = ContextId::new(text(body, "context_id"));
        if id.as_str().is_empty() || self.contexts.contains_key(&id) {
            return Vec::new();
        }
        if let Some(message) = answer["message_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| answer["client_message_id"].as_str().filter(|s| !s.is_empty()))
        {
            self.remember_sent(message, text(body, "text"));
        }
        // The participants the directory will list: this account and the
        // contact.
        let mut participants: BTreeSet<String> =
            self.directory.self_principal.iter().cloned().collect();
        participants.insert(text(body, "participant_id").to_owned());
        self.started.insert(id.clone());
        let title = field(body, "title").unwrap_or_else(|| id.to_string());
        let context = Context {
            id,
            kind: ContextKind::Direct,
            title,
            participants: participants.iter().map(|p| ParticipantId::new(p.as_str())).collect(),
            pinned: false,
            unread: 0,
            muted: false,
            disappearing_secs: None,
            roles: std::collections::BTreeMap::new(),
            epoch: None,
            last_activity: None,
            preview: None,
        };
        self.put_context(context)
    }

    /// Binds a manual retry's fresh wire `new_message` id onto the existing
    /// failed moment (`retry_moment`) so it transitions back to `Sending` in
    /// place without spawning a duplicate bubble, and supersedes any prior
    /// failed daemon rows that mapped to that moment.
    pub(crate) fn begin_retry(
        &mut self,
        context: &ContextId,
        retry_moment: &str,
        new_message: &str,
    ) {
        let prefix = format!("msg:{context}:");
        let Some(old_local) = retry_moment.strip_prefix(&prefix) else { return };
        if old_local.is_empty() || new_message.is_empty() {
            return;
        }
        let prior_daemons: Vec<String> = self
            .local_ids
            .iter()
            .filter(|(k, v)| v.as_str() == old_local && k.as_str() != new_message)
            .map(|(k, _)| k.clone())
            .collect();
        for daemon in prior_daemons {
            self.superseded_ids.insert(daemon);
        }
        self.superseded_ids.insert(old_local.to_owned());
        self.failed_ids.remove(old_local);
        self.failed_sends.retain(|(ctx, id, _)| !(ctx == context && id == old_local));
        self.local_ids.insert(new_message.to_owned(), old_local.to_owned());
    }

    /// The daemon answered a message this device sent (`local`) with its
    /// own id (`daemon`): the read model's row of `daemon` is that moment.
    pub(crate) fn sent_as(&mut self, local: &str, daemon: &str) {
        if !local.is_empty() && !daemon.is_empty() && local != daemon {
            let canonical = self.local_id(local).to_owned();
            if canonical != daemon {
                self.local_ids.insert(daemon.to_owned(), canonical);
            }
            self.superseded_ids.remove(daemon);
        }
    }

    /// Binds an asynchronously sealed `wire_id` onto an optimistic `local`
    /// send in `context`. If an out-of-order read-model fetch already emitted
    /// a separate moment under `msg:<context>:<wire_id>`, removes that
    /// duplicate moment and migrates its daemon target onto the canonical
    /// local moment so only one bubble exists.
    pub(crate) fn reconcile_wire_message_id(
        &mut self,
        context: &ContextId,
        local: &str,
        wire_id: &str,
        body_text: &str,
    ) -> (Vec<DomainEvent>, bool) {
        if local.is_empty() || wire_id.is_empty() {
            return (Vec::new(), false);
        }
        let canonical = self.local_id(local).to_owned();
        self.sent_as(&canonical, wire_id);
        if !body_text.is_empty() {
            self.remember_sent(wire_id, body_text);
        }
        let canonical_moment = message_moment_id(context, &canonical);
        let wire_moment = message_moment_id(context, wire_id);
        let mut events = Vec::new();
        let mut removed_duplicate = false;
        if !context.as_str().is_empty() && wire_moment != canonical_moment {
            if let Some(target) = self.message_targets.remove(&wire_moment) {
                self.message_targets.insert(canonical_moment.clone(), target);
            }
            self.moment_page_cursor.remove(&wire_moment);
            self.resend.remove(&wire_moment);
            if self.moments.remove(&wire_moment).is_some() {
                removed_duplicate = true;
                self.resend.insert(canonical_moment.clone());
                events.push(DomainEvent::MomentRemoved { moment_id: wire_moment });
            }
        }
        if !context.as_str().is_empty() {
            self.message_targets.entry(canonical_moment).or_insert_with(|| {
                crate::plan::message::MessageTarget { daemon_id: wire_id.to_owned(), revision: 0 }
            });
        }
        (events, removed_duplicate)
    }

    /// Whether `wire_id` has already been projected from a stored own-message
    /// read-model row onto its canonical moment in `context`.
    pub(crate) fn has_projected_own_message(&self, context: &ContextId, wire_id: &str) -> bool {
        let canonical_moment = message_moment_id(context, self.local_id(wire_id));
        self.moments.contains_key(&canonical_moment)
            && self.own_messages.get(context).is_some_and(|rows| rows.contains_key(wire_id))
    }

    /// Clears `local` (and its canonical local id) from the in-flight `sending` map.
    pub(crate) fn clear_sending(&mut self, local: &str) {
        let canonical = self.local_id(local).to_owned();
        self.sending.remove(local);
        self.sending.remove(&canonical);
    }

    /// The id this device gave a message it sent, else `message` itself.
    pub(crate) fn local_id<'a>(&'a self, message: &'a str) -> &'a str {
        self.local_ids.get(message).map_or(message, String::as_str)
    }

    /// This account as the origin of what it sends.
    pub(super) fn own_origin(&self) -> ParticipantId {
        let own = self.directory.self_principal.as_deref().or(self.self_device.as_deref());
        ParticipantId::new(own.unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_listing_read_before_the_start_does_not_remove_the_started_conversation() {
        use crate::plan::fetch::{Fetch, Paged};
        let mut translator = Translator::new(
            super::super::Scope::Account(ramflux_desktop_core::AccountId::new("a")),
            "s",
        );
        let listing = |ids: &[&str]| {
            let rows: Vec<Value> = ids
                .iter()
                .map(|id| json!({ "id": id, "kind": "direct", "participants": [] }))
                .collect();
            json!({ "conversations": rows, "next_cursor": null })
        };
        let read = Fetch::first(Paged::Conversations);
        let removed = |events: &[DomainEvent]| {
            events.iter().any(|e| matches!(e, DomainEvent::ContextRemoved { .. }))
        };
        let _ = translator.fetched(&read, &listing(&["old"]), Timestamp(0));
        let body = json!({ "context_id": "new", "participant_id": "p", "text": "hi" });
        let shown = translator.conversation_started(&body, &json!({ "message_id": "m" }));
        assert!(!shown.is_empty());
        // A listing that was read before the start.
        let stale = translator.fetched(&read, &listing(&["old"]), Timestamp(0));
        assert!(!removed(&stale.events), "kept until the directory lists it");
        let _ = translator.fetched(&read, &listing(&["old", "new"]), Timestamp(0));
        // Once listed, it follows the directory like any other.
        let gone = translator.fetched(&read, &listing(&["old"]), Timestamp(0));
        assert!(removed(&gone.events));
    }
}
