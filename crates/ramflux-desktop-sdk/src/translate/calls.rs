// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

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
    Call, CallDirection, CallEndReason, CallFailureReason, CallId, CallState, CallTranslationLane,
    CallTranslationMixPolicy, CallTranslationState, CallTranslationSubtitle, ContextId,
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
        if id.is_empty() || conversation.is_empty() {
            return None;
        }
        let direction = match text(row, "direction") {
            "outgoing" => CallDirection::Outgoing,
            "incoming" => CallDirection::Incoming,
            _ => return None,
        };
        // Core's ended summary rows in `call.list` omit `peer_id` and provide
        // `caller_principal_id` / `callee_principal_id` instead.
        let peer = match text(row, "peer_id") {
            "" => match direction {
                CallDirection::Incoming => text(row, "caller_principal_id"),
                CallDirection::Outgoing => text(row, "callee_principal_id"),
            },
            value => value,
        };
        if peer.is_empty() {
            return None;
        }
        let caller = match direction {
            CallDirection::Incoming => peer.to_owned(),
            CallDirection::Outgoing => match text(row, "caller_principal_id") {
                "" => self.directory.self_principal.clone()?,
                value => value.to_owned(),
            },
        };
        let parsed_state = state(row)?;
        let version = match row["seq"].as_u64() {
            Some(seq) => seq,
            None if parsed_state.is_ended() => 0,
            None => return None,
        };
        // Core's live `CallRow` nests video flags under `video: { offered, negotiated,
        // local_enabled, peer_enabled, local_receive_enabled, peer_receive_enabled,
        // local_revision, peer_revision, max_rung }`; accept both nested and flat wire forms.
        let video = row.get("video");
        let video_negotiated_raw = video
            .and_then(|v| v.get("negotiated"))
            .and_then(Value::as_bool)
            .or_else(|| row.get("video_negotiated").and_then(Value::as_bool))
            .unwrap_or(false);
        let video_offered = video
            .and_then(|v| v.get("offered"))
            .and_then(Value::as_bool)
            .or_else(|| row.get("video_offered").and_then(Value::as_bool))
            .unwrap_or(video_negotiated_raw);
        let video_negotiated = video_negotiated_raw
            || (video_offered
                && matches!(parsed_state, CallState::IncomingRinging | CallState::OutgoingRinging));
        let peer_video_enabled = video
            .and_then(|v| v.get("peer_enabled"))
            .and_then(Value::as_bool)
            .or_else(|| row.get("peer_video_enabled").and_then(Value::as_bool))
            .unwrap_or(false)
            && !parsed_state.is_ended();
        // Iron camera rule: local_video_enabled is never true unless the call is active
        // and video-negotiated, and peer_video_enabled never enables it.
        let local_video_enabled = video
            .and_then(|v| v.get("local_enabled"))
            .and_then(Value::as_bool)
            .or_else(|| row.get("local_video_enabled").and_then(Value::as_bool))
            .unwrap_or(false)
            && parsed_state == CallState::Active
            && video_negotiated;
        let local_receive_enabled = video
            .and_then(|v| v.get("local_receive_enabled"))
            .and_then(Value::as_bool)
            .or_else(|| row.get("local_receive_enabled").and_then(Value::as_bool))
            .unwrap_or(false)
            && !parsed_state.is_ended();
        let peer_receive_enabled = video
            .and_then(|v| v.get("peer_receive_enabled"))
            .and_then(Value::as_bool)
            .or_else(|| row.get("peer_receive_enabled").and_then(Value::as_bool))
            .unwrap_or(false)
            && !parsed_state.is_ended();
        let local_revision = video
            .and_then(|v| v.get("local_revision"))
            .and_then(Value::as_u64)
            .or_else(|| row.get("local_revision").and_then(Value::as_u64))
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        let peer_revision = video
            .and_then(|v| v.get("peer_revision"))
            .and_then(Value::as_u64)
            .or_else(|| row.get("peer_revision").and_then(Value::as_u64))
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        let max_rung = video
            .and_then(|v| v.get("max_rung"))
            .and_then(Value::as_u64)
            .or_else(|| row.get("max_rung").and_then(Value::as_u64))
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        Some(Call {
            id: CallId::new(id),
            context_id: ContextId::new(conversation),
            peer: ParticipantId::new(peer),
            caller: ParticipantId::new(caller),
            direction,
            state: parsed_state,
            version,
            started_at: row.get("created_at").and_then(seconds)?,
            answered_at: row.get("answered_at").and_then(seconds),
            ended_at: row.get("ended_at").and_then(seconds),
            failure_reason: failure_reason(row),
            video_offered,
            video_negotiated,
            local_video_enabled,
            peer_video_enabled,
            local_receive_enabled,
            peer_receive_enabled,
            local_revision,
            peer_revision,
            max_rung,
            order: None,
        })
    }

    /// Translates one call row (an effect's answer or a `call.changed`
    /// body). A row for a conversation not listed yet waits for the
    /// listing it asks for.
    pub fn call_row(&mut self, row: &Value) -> Translated {
        let Some(mut call) = self.call_of(row) else { return Translated::default() };
        let omitted_seq = row["seq"].as_u64().is_none();
        if let Some(&(prev_seq, prev_ended)) = self.reported_calls.get(&call.id) {
            if omitted_seq && call.state.is_ended() {
                if prev_ended {
                    return Translated::default();
                }
                // Ended summary rows from `call.list` omit `seq`; synthesize a rising
                // version so previously tracked non-ended calls still transition to Ended.
                call.version = prev_seq.saturating_add(1);
            } else if prev_seq >= call.version {
                return Translated::default();
            }
        }
        if !self.contexts.contains_key(&call.context_id) {
            let newer = self.pending_calls.get(&call.id).is_none_or(|held| {
                let held_ended = state(held).is_some_and(CallState::is_ended);
                if omitted_seq && call.state.is_ended() && !held_ended {
                    true
                } else {
                    held["seq"].as_u64().unwrap_or(0) < call.version
                }
            });
            if newer {
                self.pending_calls.insert(call.id.clone(), row.clone());
            }
            return Translated {
                events: Vec::new(),
                follow: vec![Fetch::first(Paged::Conversations)],
            };
        }
        self.reported_calls.insert(call.id.clone(), (call.version, call.state.is_ended()));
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

fn opt_str(primary: &Value, fallback: &Value, key: &str) -> Option<String> {
    let first = text(primary, key);
    if !first.is_empty() {
        return Some(super::agents::strip_format(first));
    }
    let second = text(fallback, key);
    (!second.is_empty()).then(|| super::agents::strip_format(second))
}

fn mix_policy(primary: &Value, fallback: &Value, key: &str) -> CallTranslationMixPolicy {
    CallTranslationMixPolicy::from_wire(text(primary, key))
        .or_else(|| CallTranslationMixPolicy::from_wire(text(fallback, key)))
        .unwrap_or_default()
}

/// Translates a `call.media.set_translation` answer fail-closed: `enabled` is
/// set `true` only when the daemon explicitly returns `{"enabled": true}`.
pub fn call_translation_answer(body: &Value, answer: &Value) -> Vec<DomainEvent> {
    let call_id = {
        let from_answer = text(answer, "call_id");
        if from_answer.is_empty() { text(body, "call_id") } else { from_answer }
    };
    if call_id.is_empty() {
        return Vec::new();
    }
    let enabled = answer.get("enabled").and_then(Value::as_bool) == Some(true);
    let session_id = enabled
        .then(|| text(answer, "session_id"))
        .filter(|s| !s.is_empty())
        .map(super::agents::strip_format);
    let peer_voice_cloning = answer
        .get("peer_voice_cloning")
        .and_then(Value::as_bool)
        .or_else(|| body.get("peer_voice_cloning").and_then(Value::as_bool))
        .unwrap_or(false);
    vec![DomainEvent::CallTranslationUpdated(CallTranslationState {
        call_id: CallId::new(call_id),
        enabled,
        session_id,
        near_lang: opt_str(answer, body, "near_lang"),
        far_lang: opt_str(answer, body, "far_lang"),
        near_mix_policy: mix_policy(answer, body, "near_mix_policy"),
        far_mix_policy: mix_policy(answer, body, "far_mix_policy"),
        voice_id: opt_str(answer, body, "voice_id"),
        peer_voice_cloning,
        last_error: None,
    })]
}

fn is_unknown_bus_method(error: &crate::bus::BusError) -> bool {
    error.is_unknown_method()
        || matches!(
            error,
            crate::bus::BusError::Daemon { code, reason_code, message, .. }
                if code == "UnknownMethod"
                    || code == "unknown_method"
                    || reason_code.as_deref() == Some("unknown_method")
                    || message.contains("unknown method")
                    || message.contains("unknown_method")
        )
}

/// Builds a fail-closed `CallTranslationUpdated` (`enabled: false`) carrying a
/// user-visible error reason when `call.media.set_translation` is refused.
pub fn call_translation_refused(body: &Value, error: &crate::bus::BusError) -> Vec<DomainEvent> {
    let call_id = text(body, "call_id");
    if call_id.is_empty() {
        return Vec::new();
    }
    let reason = if is_unknown_bus_method(error) {
        "backend.call.translation_unsupported".to_owned()
    } else {
        match error {
            crate::bus::BusError::Timeout => "backend.agent.timeout".to_owned(),
            crate::bus::BusError::Transport(_) => "backend.agent.transport".to_owned(),
            crate::bus::BusError::Daemon { code, reason_code, message, .. } => {
                let cleaned = super::agents::strip_format(message);
                let trimmed = cleaned.trim();
                if !trimmed.is_empty() {
                    trimmed.chars().take(256).collect()
                } else {
                    let token = reason_code.as_deref().filter(|r| !r.is_empty()).unwrap_or(code);
                    super::agents::strip_format(token).chars().take(128).collect()
                }
            }
        }
    };
    vec![DomainEvent::CallTranslationUpdated(CallTranslationState {
        call_id: CallId::new(call_id),
        enabled: false,
        session_id: None,
        near_lang: opt_str(body, body, "near_lang"),
        far_lang: opt_str(body, body, "far_lang"),
        near_mix_policy: mix_policy(body, body, "near_mix_policy"),
        far_mix_policy: mix_policy(body, body, "far_mix_policy"),
        voice_id: opt_str(body, body, "voice_id"),
        peer_voice_cloning: body
            .get("peer_voice_cloning")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        last_error: Some(reason),
    })]
}

/// Decodes a `"call.translation"` stream event into [`DomainEvent::CallTranslationSubtitleReceived`].
pub fn call_translation_subtitle(body: &Value) -> Option<DomainEvent> {
    let call_id = text(body, "call_id");
    if call_id.is_empty() {
        return None;
    }
    let source_lane = CallTranslationLane::from_wire(text(body, "source_lane"))?;
    let target_lane =
        CallTranslationLane::from_wire(text(body, "target_lane")).unwrap_or(match source_lane {
            CallTranslationLane::Near => CallTranslationLane::Far,
            CallTranslationLane::Far => CallTranslationLane::Near,
        });
    let segment_id = body
        .get("segment_id")
        .and_then(Value::as_u64)
        .or_else(|| text(body, "segment_id").parse().ok())?;
    let clause_index = body
        .get("clause_index")
        .and_then(Value::as_u64)
        .or_else(|| text(body, "clause_index").parse().ok())
        .and_then(|v| u32::try_from(v).ok())?;
    Some(DomainEvent::CallTranslationSubtitleReceived(CallTranslationSubtitle {
        call_id: CallId::new(call_id),
        session_id: super::agents::strip_format(text(body, "session_id")),
        source_lane,
        target_lane,
        near_lang: super::agents::strip_format(text(body, "near_lang")),
        far_lang: super::agents::strip_format(text(body, "far_lang")),
        segment_id,
        clause_index,
        src_text: super::agents::strip_format(text(body, "src_text")),
        dst_text: super::agents::strip_format(text(body, "dst_text")),
        provisional: body.get("provisional").and_then(Value::as_bool).unwrap_or(false),
    }))
}

#[cfg(test)]
mod tests {
    use ramflux_desktop_core::{AccountId, CallDirection, CallEndReason, CallState, DomainEvent};
    use serde_json::json;

    use crate::translate::{Scope, Translator};

    fn seeded_translator() -> Translator {
        let mut translator =
            Translator::new(Scope::Account(AccountId::new("acct-main")), "rfd.sock");
        translator.directory.self_principal = Some("principal-me".to_owned());
        let _ = translator.conversations(&[json!({
            "id": "dm:peer",
            "peer_id": "principal-peer",
            "kind": "direct"
        })]);
        translator
    }

    #[test]
    fn ended_summary_rows_without_seq_or_peer_id_parse_cleanly() {
        let mut translator = seeded_translator();
        let list = json!({
            "calls": [
                {
                    "call_id": "call-in-1",
                    "conversation_id": "dm:peer",
                    "state": "ended",
                    "direction": "incoming",
                    "end_reason": "missed",
                    "created_at": 1_700_000_000,
                    "ended_at": 1_700_000_030,
                    "caller_principal_id": "principal-peer",
                    "callee_principal_id": "principal-me"
                },
                {
                    "call_id": "call-out-2",
                    "conversation_id": "dm:peer",
                    "state": "ended",
                    "direction": "outgoing",
                    "end_reason": "completed",
                    "created_at": 1_700_000_100,
                    "answered_at": 1_700_000_105,
                    "ended_at": 1_700_000_200,
                    "caller_principal_id": "principal-me",
                    "callee_principal_id": "principal-peer"
                }
            ]
        });
        let translated = translator.call_list(&list);
        assert_eq!(translated.events.len(), 2);
        let DomainEvent::CallUpserted(first) = &translated.events[0] else {
            panic!("expected CallUpserted");
        };
        assert_eq!(first.id.as_str(), "call-in-1");
        assert_eq!(first.peer.as_str(), "principal-peer");
        assert_eq!(first.direction, CallDirection::Incoming);
        assert_eq!(first.state, CallState::Ended(CallEndReason::Missed));
        assert_eq!(first.version, 0);

        let DomainEvent::CallUpserted(second) = &translated.events[1] else {
            panic!("expected CallUpserted");
        };
        assert_eq!(second.id.as_str(), "call-out-2");
        assert_eq!(second.peer.as_str(), "principal-peer");
        assert_eq!(second.caller.as_str(), "principal-me");
        assert_eq!(second.direction, CallDirection::Outgoing);
        assert_eq!(second.state, CallState::Ended(CallEndReason::Completed));
        assert_eq!(second.version, 0);

        // Repeated summary row deduplicates cleanly at version 0.
        assert!(translator.call_list(&list).events.is_empty());
    }

    #[test]
    fn nested_video_object_and_media_held_ringing_parse_cleanly() {
        let mut translator = seeded_translator();
        let ringing = json!({
            "call_id": "call-vid-1",
            "conversation_id": "dm:peer",
            "peer_id": "principal-peer",
            "direction": "incoming",
            "state": "incoming_ringing",
            "seq": 1,
            "created_at": 1_700_000_300,
            "video": {
                "offered": true,
                "negotiated": false,
                "local_enabled": true,
                "peer_enabled": false
            }
        });
        let first = translator.call_row(&ringing);
        let DomainEvent::CallUpserted(call) = &first.events[0] else {
            panic!("expected CallUpserted");
        };
        assert_eq!(call.state, CallState::IncomingRinging);
        assert!(call.video_negotiated, "offered video shows as video call while ringing");
        assert!(!call.local_video_enabled, "iron camera rule holds while ringing");

        let active = json!({
            "call_id": "call-vid-1",
            "conversation_id": "dm:peer",
            "peer_id": "principal-peer",
            "direction": "incoming",
            "state": "active",
            "seq": 2,
            "created_at": 1_700_000_300,
            "answered_at": 1_700_000_305,
            "video": {
                "offered": true,
                "negotiated": true,
                "local_enabled": true,
                "peer_enabled": true,
                "local_receive_enabled": true,
                "peer_receive_enabled": true,
                "local_revision": 1,
                "peer_revision": 2,
                "max_rung": 3
            }
        });
        let second = translator.call_row(&active);
        let DomainEvent::CallUpserted(active_call) = &second.events[0] else {
            panic!("expected CallUpserted");
        };
        assert_eq!(active_call.state, CallState::Active);
        assert!(active_call.video_offered);
        assert!(active_call.video_negotiated);
        assert!(active_call.local_video_enabled);
        assert!(active_call.peer_video_enabled);
        assert!(active_call.local_receive_enabled);
        assert!(active_call.peer_receive_enabled);
        assert_eq!(active_call.local_revision, 1);
        assert_eq!(active_call.peer_revision, 2);
        assert_eq!(active_call.max_rung, 3);
    }

    #[test]
    fn ended_summary_without_seq_transitions_previously_active_call() {
        let mut translator = seeded_translator();
        let active = json!({
            "call_id": "call-active-to-summary",
            "conversation_id": "dm:peer",
            "peer_id": "principal-peer",
            "direction": "outgoing",
            "state": "active",
            "seq": 3,
            "created_at": 1_700_000_500,
            "answered_at": 1_700_000_505
        });
        let first = translator.call_row(&active);
        assert_eq!(first.events.len(), 1);

        let ended_summary = json!({
            "call_id": "call-active-to-summary",
            "conversation_id": "dm:peer",
            "direction": "outgoing",
            "state": "ended",
            "end_reason": "completed",
            "created_at": 1_700_000_500,
            "answered_at": 1_700_000_505,
            "ended_at": 1_700_000_600,
            "caller_principal_id": "principal-me",
            "callee_principal_id": "principal-peer"
        });
        let second = translator.call_row(&ended_summary);
        assert_eq!(second.events.len(), 1, "ended summary without seq must not be dropped");
        let DomainEvent::CallUpserted(ended) = &second.events[0] else {
            panic!("expected CallUpserted");
        };
        assert_eq!(ended.state, CallState::Ended(CallEndReason::Completed));
        assert_eq!(ended.version, 4, "synthesized version advances past last live seq");

        // Subsequent repeated summary rows deduplicate cleanly.
        assert!(translator.call_row(&ended_summary).events.is_empty());
    }

    #[test]
    fn audio_only_answer_keeps_video_offered_true_and_marks_video_declined() {
        let mut translator = seeded_translator();
        let active_audio_only = json!({
            "call_id": "call-vid-declined",
            "conversation_id": "dm:peer",
            "peer_id": "principal-peer",
            "direction": "incoming",
            "state": "active",
            "seq": 2,
            "created_at": 1_700_000_700,
            "answered_at": 1_700_000_705,
            "video": {
                "offered": true,
                "negotiated": false,
                "local_enabled": false,
                "peer_enabled": false,
                "local_receive_enabled": false,
                "peer_receive_enabled": true,
                "local_revision": 0,
                "peer_revision": 0,
                "max_rung": 3
            }
        });
        let translated = translator.call_row(&active_audio_only);
        let DomainEvent::CallUpserted(call) = &translated.events[0] else {
            panic!("expected CallUpserted");
        };
        assert!(call.video_offered);
        assert!(!call.video_negotiated);
        assert!(call.video_declined());
        assert!(!call.allows_video_toggle());
        assert!(!call.local_receive_enabled);
        assert!(call.peer_receive_enabled);
        assert_eq!(call.max_rung, 3);
    }

    #[test]
    fn midcall_voice_to_video_upgrade_preserves_video_offered_false_and_iron_camera_rule() {
        let mut translator = seeded_translator();
        // Voice-initiated active call before upgrade: video_offered == false, video_negotiated == false.
        let active_voice = json!({
            "call_id": "call-midcall-upgrade",
            "conversation_id": "dm:peer",
            "peer_id": "principal-peer",
            "direction": "incoming",
            "state": "active",
            "seq": 2,
            "created_at": 1_700_000_800,
            "answered_at": 1_700_000_805,
            "video": {
                "offered": false,
                "negotiated": false,
                "local_enabled": false,
                "peer_enabled": false
            }
        });
        let first = translator.call_row(&active_voice);
        let DomainEvent::CallUpserted(voice_call) = &first.events[0] else {
            panic!("expected CallUpserted");
        };
        assert!(!voice_call.video_offered);
        assert!(!voice_call.video_negotiated);
        assert!(voice_call.allows_video_toggle());

        // Peer upgrades voice call mid-call: offered stays false, negotiated & peer_enabled turn true,
        // local_enabled remains false.
        let peer_upgrade = json!({
            "call_id": "call-midcall-upgrade",
            "conversation_id": "dm:peer",
            "peer_id": "principal-peer",
            "direction": "incoming",
            "state": "active",
            "seq": 3,
            "created_at": 1_700_000_800,
            "answered_at": 1_700_000_805,
            "video": {
                "offered": false,
                "negotiated": true,
                "local_enabled": false,
                "peer_enabled": true
            }
        });
        let second = translator.call_row(&peer_upgrade);
        let DomainEvent::CallUpserted(peer_call) = &second.events[0] else {
            panic!("expected CallUpserted");
        };
        assert!(!peer_call.video_offered);
        assert!(peer_call.video_negotiated);
        assert!(peer_call.peer_video_enabled);
        assert!(!peer_call.local_video_enabled);
        assert!(peer_call.allows_video_toggle());

        // Local user explicitly turns camera on too: offered stays false, both streams active.
        let local_upgrade = json!({
            "call_id": "call-midcall-upgrade",
            "conversation_id": "dm:peer",
            "peer_id": "principal-peer",
            "direction": "incoming",
            "state": "active",
            "seq": 4,
            "created_at": 1_700_000_800,
            "answered_at": 1_700_000_805,
            "video": {
                "offered": false,
                "negotiated": true,
                "local_enabled": true,
                "peer_enabled": true
            }
        });
        let third = translator.call_row(&local_upgrade);
        let DomainEvent::CallUpserted(local_call) = &third.events[0] else {
            panic!("expected CallUpserted");
        };
        assert!(!local_call.video_offered);
        assert!(local_call.video_negotiated);
        assert!(local_call.peer_video_enabled);
        assert!(local_call.local_video_enabled);
    }
}
