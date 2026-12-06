// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! Voice calls (CALL-01): the daemon's call rows as `CallUpserted`.
//!
//! A call row comes as the answer to a call effect, as the body of each
//! `call.changed` event (stream or push), in the `calls` of a `call.list`
//! (read with every snapshot, so calls come back after a reload), and as
//! the `call` of a `message.list` row of kind `call`. Rows are reported once per
//! sequence number: a replayed or repeated row, or one older than the last
//! reported, changes nothing. A row whose conversation is not listed yet
//! waits for the conversation listing it calls for, then is reported.
//!
//! Row fields: `call_id`, `conversation_id`, `peer_id`, `direction`
//! (`outgoing` / `incoming`), `state` (`outgoing_ringing`,
//! `incoming_ringing`, `connecting`, `active`, `ended`), `end_reason`
//! (`completed`, `cancelled`, `declined`, `busy`, `timeout`,
//! `answered_elsewhere`, `failed`, `missed`), `seq`, `created_at`,
//! `answered_at`, `ended_at` (Unix seconds), and the reserved
//! `media_generation` (zero; not read). A row missing what a call needs, or
//! naming an unknown state, is dropped (nothing is guessed).

use ramflux_desktop_core::{
    Call, CallDirection, CallEndReason, CallFailureReason, CallId, CallState, ContextId,
    DomainEvent, ParticipantId,
};
use serde_json::Value;

use super::{Translated, Translator, seconds, text};
use crate::plan::fetch::{Fetch, Paged};

fn end_reason(row: &Value) -> CallEndReason {
    match text(row, "end_reason") {
        "completed" => CallEndReason::Completed,
        "cancelled" => CallEndReason::Cancelled,
        "declined" => CallEndReason::Declined,
        "busy" => CallEndReason::Busy,
        "timeout" => CallEndReason::Timeout,
        "answered_elsewhere" => CallEndReason::AnsweredElsewhere,
        "missed" => CallEndReason::Missed,
        // An ended call whose reason this desktop does not know failed as
        // far as it can tell.
        _ => CallEndReason::Failed,
    }
}

fn failure_reason(row: &Value) -> Option<CallFailureReason> {
    match text(row, "failure_reason") {
        "authority_unavailable" => Some(CallFailureReason::AuthorityUnavailable),
        "authority_refused" => Some(CallFailureReason::AuthorityRefused),
        "relay_unavailable" => Some(CallFailureReason::RelayUnavailable),
        "media_lease_expired" => Some(CallFailureReason::MediaLeaseExpired),
        "daemon_restarted" => Some(CallFailureReason::DaemonRestarted),
        "signaling_unavailable" => Some(CallFailureReason::SignalingUnavailable),
        _ => None,
    }
}

fn state(row: &Value) -> Option<CallState> {
    Some(match text(row, "state") {
        "outgoing_ringing" => CallState::OutgoingRinging,
        "incoming_ringing" => CallState::IncomingRinging,
        "connecting" => CallState::Connecting,
        "active" => CallState::Active,
        "ended" => CallState::Ended(end_reason(row)),
        _ => return None,
    })
}

impl Translator {
    /// The call a row describes, as seen by this account.
    fn call_of(&self, row: &Value) -> Option<Call> {
        let id = text(row, "call_id");
        let conversation = text(row, "conversation_id");
        let peer = text(row, "peer_id");
        if id.is_empty() || conversation.is_empty() || peer.is_empty() {
            return None;
        }
        let direction = match text(row, "direction") {
            "outgoing" => CallDirection::Outgoing,
            "incoming" => CallDirection::Incoming,
            _ => return None,
        };
        let caller = match direction {
            CallDirection::Incoming => peer.to_owned(),
            CallDirection::Outgoing => self.directory.self_principal.clone()?,
        };
        let parsed_state = state(row)?;
        let video_negotiated =
            row.get("video_negotiated").and_then(Value::as_bool).unwrap_or(false);
        let peer_video_enabled =
            row.get("peer_video_enabled").and_then(Value::as_bool).unwrap_or(false)
                && !parsed_state.is_ended();
        // Iron camera rule: local_video_enabled is never true unless the call is active
        // and video-negotiated, and peer_video_enabled never enables it.
        let local_video_enabled =
            row.get("local_video_enabled").and_then(Value::as_bool).unwrap_or(false)
                && parsed_state == CallState::Active
                && video_negotiated;
        Some(Call {
            id: CallId::new(id),
            context_id: ContextId::new(conversation),
            peer: ParticipantId::new(peer),
            caller: ParticipantId::new(caller),
            direction,
            state: parsed_state,
            version: row["seq"].as_u64()?,
            started_at: row.get("created_at").and_then(seconds)?,
            answered_at: row.get("answered_at").and_then(seconds),
            ended_at: row.get("ended_at").and_then(seconds),
            failure_reason: failure_reason(row),
            video_negotiated,
            local_video_enabled,
            peer_video_enabled,
            order: None,
        })
    }

    /// Translates one call row (an effect's answer or a `call.changed`
    /// body). A row for a conversation not listed yet waits for the
    /// listing it asks for.
    pub fn call_row(&mut self, row: &Value) -> Translated {
        let Some(call) = self.call_of(row) else { return Translated::default() };
        if self.reported_calls.get(&call.id).is_some_and(|seq| *seq >= call.version) {
            return Translated::default();
        }
        if !self.contexts.contains_key(&call.context_id) {
            let newer = self
                .pending_calls
                .get(&call.id)
                .is_none_or(|held| held["seq"].as_u64() < Some(call.version));
            if newer {
                self.pending_calls.insert(call.id.clone(), row.clone());
            }
            return Translated {
                events: Vec::new(),
                follow: vec![Fetch::first(Paged::Conversations)],
            };
        }
        self.reported_calls.insert(call.id.clone(), call.version);
        self.pending_calls.remove(&call.id);
        Translated::events(vec![DomainEvent::CallUpserted(call)])
    }

    /// Translates a `call.list` answer (`calls`: the daemon's ringing and
    /// active calls and its recent records).
    pub fn call_list(&mut self, value: &Value) -> Translated {
        let mut out = Translated::default();
        for row in value["calls"].as_array().map(Vec::as_slice).unwrap_or_default() {
            let translated = self.call_row(row);
            out.events.extend(translated.events);
            for fetch in translated.follow {
                if !out.follow.contains(&fetch) {
                    out.follow.push(fetch);
                }
            }
        }
        out
    }

    /// Reports held call rows whose conversation is listed now.
    pub(super) fn listed_calls(&mut self) -> Vec<DomainEvent> {
        let ready: Vec<Value> = self
            .pending_calls
            .values()
            .filter(|row| self.contexts.contains_key(&ContextId::new(text(row, "conversation_id"))))
            .cloned()
            .collect();
        ready.iter().flat_map(|row| self.call_row(row).events).collect()
    }
}

/// A `call.settings.get` or `call.settings.set` answer: `{ always_relay: bool }`.
pub fn call_settings(value: &Value) -> Vec<DomainEvent> {
    let Some(always_relay) = value.get("always_relay").and_then(Value::as_bool) else {
        return Vec::new();
    };
    vec![DomainEvent::CallAlwaysRelayUpdated(Some(always_relay))]
}
