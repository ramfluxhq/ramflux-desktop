// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Policy for voice calls (CALL-01 §1, §6).
//!
//! Only the attended human places, answers, declines or hangs up a call;
//! an agent never does. A call is one-to-one, so it is placed only in a
//! direct conversation, to its other participant, never while that
//! participant's identity changed without being accepted, never
//! to a participant reported unreachable, and never while another call is
//! under way (one call at a time). Answering and declining apply to a call
//! that still rings here; hanging up to one that has not ended.

use serde_json::json;

use super::{Decision, IntentError, Policy};
use crate::ids::{CallId, ContextId, ParticipantId};
use crate::intent::{IntentKind, methods};
use crate::model::{Call, CallDirection, CallState, ContextKind};
use crate::selectors;
use crate::store::Store;

/// Decides the call kinds; `None` for other kinds.
pub(super) fn decide(p: &Policy<'_>, kind: &IntentKind) -> Option<Result<Decision, IntentError>> {
    let decision = match kind {
        IntentKind::StartCall { context_id, video } => {
            p.human_only("place a call").and_then(|()| start(p.store, context_id, *video))
        }
        IntentKind::AnswerCall { call_id, video } => p.human_only("answer a call").and_then(|()| {
            let call = ringing(p.store, call_id)?;
            if *video && p.store.participant_is_agent(&call.peer) {
                return Err(IntentError::AgentVideoCallUnsupported(call.peer.clone()));
            }
            if selectors::current_call(p.store).is_some() {
                return Err(IntentError::CallInProgress);
            }
            let body = if *video {
                json!({ "call_id": call.id, "video": true })
            } else {
                json!({ "call_id": call.id })
            };
            Ok(Decision::Call(methods::CALL_ANSWER, body))
        }),
        IntentKind::RejectCall { call_id } => p.human_only("decline a call").and_then(|()| {
            let call = ringing(p.store, call_id)?;
            Ok(Decision::Call(methods::CALL_REJECT, json!({ "call_id": call.id })))
        }),
        IntentKind::HangUpCall { call_id } => p.human_only("hang up a call").and_then(|()| {
            let call = known(p.store, call_id)?;
            if call.state.is_ended() {
                return Err(IntentError::CallState(call_id.clone()));
            }
            Ok(Decision::Call(methods::CALL_HANGUP, json!({ "call_id": call.id })))
        }),
        IntentKind::SetCallVideo { call_id, enabled } => {
            p.human_only("change call video").and_then(|()| {
                let call = known(p.store, call_id)?;
                // Iron camera rule: local camera can only be enabled on an active
                // call that was not explicitly video-declined (`!(video_offered &&
                // !video_negotiated)`) by explicit human action, allowing mid-call
                // voice-to-video upgrade on voice-initiated calls. Video is never
                // offered or upgraded on AI agent calls. Disabling is permitted on
                // any non-ended call (fail-closed).
                if *enabled {
                    if p.store.participant_is_agent(&call.peer) {
                        return Err(IntentError::AgentVideoCallUnsupported(call.peer.clone()));
                    }
                    if !call.allows_video_toggle() {
                        return Err(IntentError::CallState(call_id.clone()));
                    }
                } else if call.state.is_ended() {
                    return Err(IntentError::CallState(call_id.clone()));
                }
                Ok(Decision::Call(
                    methods::CALL_SET_VIDEO,
                    json!({ "call_id": call.id, "enabled": *enabled }),
                ))
            })
        }
        IntentKind::SetCallTranslation {
            call_id,
            enabled,
            near_lang,
            far_lang,
            near_mix_policy,
            far_mix_policy,
            voice_id,
            peer_voice_cloning,
        } => p.human_only("change call translation").and_then(|()| {
            let call = known(p.store, call_id)?;
            if *enabled {
                if call.state != CallState::Active {
                    return Err(IntentError::CallState(call_id.clone()));
                }
                let mut body = json!({ "call_id": call.id, "enabled": true });
                if let Some(near) = near_lang.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    body["near_lang"] = json!(near);
                }
                if let Some(far) = far_lang.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    body["far_lang"] = json!(far);
                }
                if let Some(policy) = near_mix_policy {
                    body["near_mix_policy"] = json!(policy.wire());
                }
                if let Some(policy) = far_mix_policy {
                    body["far_mix_policy"] = json!(policy.wire());
                }
                if let Some(preset) = voice_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    if !crate::model::is_valid_voice_preset(preset) {
                        return Err(IntentError::AgentFieldMissing("voice_preset"));
                    }
                    body["voice_id"] = json!(preset);
                }
                if let Some(cloning) = peer_voice_cloning {
                    body["peer_voice_cloning"] = json!(*cloning);
                }
                Ok(Decision::Call(methods::CALL_SET_TRANSLATION, body))
            } else {
                if call.state.is_ended() {
                    return Err(IntentError::CallState(call_id.clone()));
                }
                Ok(Decision::Call(
                    methods::CALL_SET_TRANSLATION,
                    json!({ "call_id": call.id, "enabled": false }),
                ))
            }
        }),
        IntentKind::SetCallAlwaysRelay { always_relay } => {
            p.human_only("change call relay setting").map(|()| {
                Decision::Call(methods::CALL_SETTINGS_SET, json!({ "always_relay": *always_relay }))
            })
        }
        _ => return None,
    };
    Some(decision)
}

fn start(store: &Store, context_id: &ContextId, video: bool) -> Result<Decision, IntentError> {
    let peer = check_start_call_with_media(store, context_id, video)?;
    let body = if video {
        json!({ "context_id": context_id, "peer": peer, "video": true })
    } else {
        json!({ "context_id": context_id, "peer": peer })
    };
    Ok(Decision::Call(methods::CALL_INVITE, body))
}

fn known<'a>(store: &'a Store, call_id: &CallId) -> Result<&'a Call, IntentError> {
    store.call(call_id).ok_or_else(|| IntentError::UnknownCall(call_id.clone()))
}

fn ringing<'a>(store: &'a Store, call_id: &CallId) -> Result<&'a Call, IntentError> {
    let call = known(store, call_id)?;
    if call.direction != CallDirection::Incoming || call.state != CallState::IncomingRinging {
        return Err(IntentError::CallState(call_id.clone()));
    }
    Ok(call)
}

/// The other participant of a direct conversation, when there is exactly
/// one besides this account.
pub fn call_peer(store: &Store, context_id: &ContextId) -> Option<ParticipantId> {
    let context = store.context(context_id)?;
    let me = selectors::self_participant(store);
    let mut others = context.participants.iter().filter(|p| Some(*p) != me.as_ref());
    match (others.next(), others.next()) {
        (Some(peer), None) => Some(peer.clone()),
        _ => None,
    }
}

/// Checks that an audio call can be placed in `context_id` now and returns the
/// participant it would ring. The call button runs the same check to show why
/// it is disabled.
///
/// # Errors
///
/// [`IntentError::UnknownContext`], [`IntentError::CallNeedsDirect`] (not
/// a direct conversation, or no single other participant),
/// [`IntentError::IdentityUnresolved`], [`IntentError::NotReachable`],
/// [`IntentError::AgentVoiceCallUnsupported`] or [`IntentError::CallInProgress`].
pub fn check_start_call(
    store: &Store,
    context_id: &ContextId,
) -> Result<ParticipantId, IntentError> {
    check_start_call_with_media(store, context_id, false)
}

/// Checks that an audio (`video == false`) or video (`video == true`) call can
/// be placed in `context_id` now and returns the target peer.
///
/// AI participants permit audio calls iff [`Store::participant_voice_call_capable`]
/// is `true` and always refuse video calls.
///
/// # Errors
///
/// [`IntentError::UnknownContext`], [`IntentError::CallNeedsDirect`],
/// [`IntentError::IdentityUnresolved`], [`IntentError::NotReachable`],
/// [`IntentError::AgentVideoCallUnsupported`],
/// [`IntentError::AgentVoiceCallUnsupported`], or [`IntentError::CallInProgress`].
pub fn check_start_call_with_media(
    store: &Store,
    context_id: &ContextId,
    video: bool,
) -> Result<ParticipantId, IntentError> {
    let context =
        store.context(context_id).ok_or_else(|| IntentError::UnknownContext(context_id.clone()))?;
    if context.kind != ContextKind::Direct {
        return Err(IntentError::CallNeedsDirect(context_id.clone()));
    }
    let peer = call_peer(store, context_id)
        .ok_or_else(|| IntentError::CallNeedsDirect(context_id.clone()))?;
    if let Some(participant) = store.participant(&peer) {
        if participant.identity.is_changed() {
            return Err(IntentError::IdentityUnresolved(peer));
        }
        if participant.reachable == Some(false) {
            return Err(IntentError::NotReachable(peer));
        }
    }
    if store.participant_is_agent(&peer) {
        if video {
            return Err(IntentError::AgentVideoCallUnsupported(peer));
        }
        if !store.participant_voice_call_capable(&peer) {
            return Err(IntentError::AgentVoiceCallUnsupported(peer));
        }
    }
    if selectors::call_under_way(store) {
        return Err(IntentError::CallInProgress);
    }
    Ok(peer)
}
