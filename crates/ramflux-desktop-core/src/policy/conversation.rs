// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Policy for messages, context settings and object transfers.

use serde_json::json;

use super::{Decision, IntentError, Policy};
use crate::ids::ObjectId;
use crate::intent::{IntentKind, methods};
use crate::model::{DeleteScope, Direction, Object, TransferState};

/// Decides conversation-area kinds; `None` for kinds of other areas.
pub(super) fn decide(p: &Policy<'_>, kind: &IntentKind) -> Option<Result<Decision, IntentError>> {
    Some(match kind {
        IntentKind::RetryMessage { moment_id } => p.moment(moment_id).and_then(|moment| {
            let crate::MomentKind::Message(payload) = &moment.kind else {
                return Err(IntentError::NotActionable(moment_id.clone()));
            };
            if !matches!(payload.receipt, crate::Receipt::Failed { .. })
                || !payload.media.is_empty()
            {
                return Err(IntentError::NotActionable(moment_id.clone()));
            }
            let text = p.store.body(moment_id).ok_or(IntentError::Empty("message text"))?;
            Ok(Decision::Call(
                methods::SEND_MESSAGE,
                json!({"context_id":moment.context_id,"text":text,"retry_moment":moment_id}),
            ))
        }),
        IntentKind::RetryHistoryErase { moment_id } => {
            p.moment(moment_id).and_then(|moment| match &moment.kind {
                crate::MomentKind::System(note)
                    if note.text == crate::model::history_erase::FAILED =>
                {
                    Ok(Decision::Call(
                        methods::PRX_HISTORY_ERASE_RETRY,
                        json!({ "context_id": moment.context_id }),
                    ))
                }
                _ => Err(IntentError::NotActionable(moment_id.clone())),
            })
        }
        IntentKind::SendMessage { context_id, text } => p.context(context_id).and_then(|_| {
            if text.trim().is_empty() {
                return Err(IntentError::Empty("message text"));
            }
            supported_in(p, context_id, methods::SEND_MESSAGE)?;
            Ok(Decision::Call(
                methods::SEND_MESSAGE,
                json!({ "context_id": context_id, "text": text }),
            ))
        }),
        IntentKind::ReplyMessage { moment_id, text } => {
            actionable_moment(p, moment_id).and_then(|moment| {
                if text.trim().is_empty() {
                    return Err(IntentError::Empty("message text"));
                }
                supported_in(p, &moment.context_id, methods::MESSAGE_REPLY)?;
                Ok(Decision::Call(
                    methods::MESSAGE_REPLY,
                    json!({"context_id":moment.context_id,"moment_id":moment_id,"text":text}),
                ))
            })
        }
        IntentKind::EditMessage { moment_id, text } => {
            message_target(p, moment_id).and_then(|(moment, payload)| {
                if text.trim().is_empty() {
                    return Err(IntentError::Empty("message text"));
                }
                if !own(p, moment) || !payload.media.is_empty() {
                    return Err(IntentError::NotActionable(moment_id.clone()));
                }
                supported_in(p, &moment.context_id, methods::MESSAGE_EDIT)?;
                Ok(Decision::Call(
                    methods::MESSAGE_EDIT,
                    json!({"context_id":moment.context_id,"moment_id":moment_id,"text":text}),
                ))
            })
        }
        IntentKind::ReactMessage { moment_id, token, remove } => actionable_moment(p, moment_id)
            .and_then(|moment| {
                if !crate::is_valid_reaction_token(token) {
                    return Err(IntentError::Empty("reaction token"));
                }
                supported_in(p, &moment.context_id, methods::MESSAGE_REACT)?;
                Ok(Decision::Call(
                    methods::MESSAGE_REACT,
                    json!({
                        "context_id": moment.context_id,
                        "moment_id": moment_id,
                        "token": token,
                        "remove": remove,
                    }),
                ))
            }),
        IntentKind::DeleteMessage { moment_id, scope } => (|| {
            let moment = p
                .store
                .moment(moment_id)
                .ok_or_else(|| IntentError::UnknownMoment(moment_id.clone()))?;
            let local_failed_text = match &moment.kind {
                crate::MomentKind::Message(payload) => {
                    *scope == DeleteScope::Local
                        && !payload.tombstone
                        && own(p, moment)
                        && payload.media.is_empty()
                        && matches!(payload.receipt, crate::Receipt::Failed { .. })
                }
                crate::MomentKind::AgentSurface(_) => false,
                _ => return Err(IntentError::NotActionable(moment_id.clone())),
            };
            if !local_failed_text {
                actionable_moment(p, moment_id)?;
            }
            let scope = match scope {
                DeleteScope::Local => "local",
                DeleteScope::Everyone => "everyone",
            };
            supported_in(p, &moment.context_id, methods::MESSAGE_DELETE)?;
            Ok(p.gated(
                crate::model::Risk::High,
                methods::MESSAGE_DELETE,
                json!({"context_id":moment.context_id,"moment_id":moment_id,"scope":scope}),
            ))
        })(),
        IntentKind::AttachObject { context_id, path } => resolve_attach_target(p, context_id)
            .and_then(|peer| {
                non_empty(path, "path")?;
                let mut body = json!({ "context_id": context_id, "path": path });
                attach_peer_fields(&mut body, peer);
                Ok(Decision::Call(methods::ATTACH_OBJECT, body))
            }),
        IntentKind::AttachMedia { context_id, paths, caption, mentions } => {
            resolve_attach_target(p, context_id).and_then(|peer| {
                if paths.is_empty() || paths.iter().any(|path| path.trim().is_empty()) {
                    return Err(IntentError::Empty("path"));
                }
                if mentions.len() > crate::model::mls_group::MAX_MENTIONS {
                    return Err(IntentError::MlsPostInvalid);
                }
                let mut body = json!({ "context_id": context_id, "paths": paths, "text": caption });
                attach_peer_fields(&mut body, peer);
                if !mentions.is_empty() {
                    body["mentions"] = json!(mentions);
                }
                Ok(Decision::Call(methods::ATTACH_OBJECT, body))
            })
        }
        IntentKind::SendSticker {
            context_id,
            file_name,
            payload_base64,
            thumb_base64,
            width,
            height,
            thumb_width,
            thumb_height,
        } => p.context(context_id).and_then(|_| {
            if !crate::is_sticker_filename(file_name) {
                return Err(IntentError::Empty("sticker file name"));
            }
            if payload_base64.trim().is_empty() || thumb_base64.trim().is_empty() {
                return Err(IntentError::Empty("sticker payload"));
            }
            if !crate::is_sticker_dimensions(Some(*width), Some(*height)) {
                return Err(IntentError::Empty("sticker dimensions"));
            }
            supported_in(p, context_id, methods::ATTACH_OBJECT)?;
            Ok(Decision::Call(
                methods::ATTACH_OBJECT,
                json!({
                    "context_id": context_id,
                    "sticker": {
                        "file_name": file_name,
                        "payload_base64": payload_base64,
                        "thumb_base64": thumb_base64,
                        "width": width,
                        "height": height,
                        "thumb_width": thumb_width,
                        "thumb_height": thumb_height,
                    },
                }),
            ))
        }),
        IntentKind::SendVoiceNote {
            context_id,
            path,
            mime_type,
            duration_ms,
            waveform,
            caption,
            reply_to,
            mentions,
        } => resolve_attach_target(p, context_id).and_then(|peer| {
            non_empty(path, "voice note path")?;
            if !crate::is_voice_note_mime(mime_type) {
                return Err(IntentError::Empty("voice note mime_type"));
            }
            if *duration_ms < crate::VOICE_NOTE_MIN_DURATION_MS
                || *duration_ms > crate::VOICE_NOTE_MAX_DURATION_MS
            {
                return Err(IntentError::Empty("voice note duration_ms"));
            }
            if waveform.is_empty()
                || waveform.len() > crate::MAX_WAVEFORM_SAMPLES
                || waveform.iter().any(|&b| b > 100)
            {
                return Err(IntentError::Empty("voice note waveform"));
            }
            if mentions.len() > crate::model::mls_group::MAX_MENTIONS {
                return Err(IntentError::MlsPostInvalid);
            }
            let resolved_reply =
                reply_to.as_ref().map(|mid| resolve_reply_or_post_id(p, context_id, mid));
            let mut body = json!({
                "context_id": context_id,
                "text": caption,
                "voice_note": {
                    "path": path,
                    "mime_type": mime_type,
                    "duration_ms": duration_ms,
                    "waveform": waveform,
                },
            });
            attach_peer_fields(&mut body, peer);
            if let Some(reply_id) = resolved_reply {
                body["reply_to"] = json!(reply_id);
            }
            if !mentions.is_empty() {
                body["mentions"] = json!(mentions);
            }
            Ok(Decision::Call(methods::ATTACH_OBJECT, body))
        }),
        IntentKind::MarkVoiceNotePlayed { context, message_id } => {
            p.context(context).and_then(|_| {
                non_empty(message_id.as_str(), "message_id")?;
                if let Some(group_id) = crate::model::mls_group::group_of(context) {
                    let post_id = resolve_mls_post_id(p, group_id, message_id);
                    Ok(Decision::Call(
                        methods::GROUP_VOICE_PLAYED,
                        json!({
                            "context_id": context,
                            "group_id": group_id,
                            "moment_id": message_id,
                            "post_id": post_id,
                        }),
                    ))
                } else {
                    Ok(Decision::Call(
                        methods::MESSAGE_VOICE_PLAYED,
                        json!({
                            "context_id": context,
                            "moment_id": message_id,
                        }),
                    ))
                }
            })
        }
        IntentKind::TranscribeVoice {
            context_id,
            moment_id,
            message_id_or_post_id,
            ui_locale,
            force,
        } => p.context(context_id).and_then(|_| {
            non_empty(moment_id.as_str(), "moment_id")?;
            let moment = p.moment(moment_id)?;
            if &moment.context_id != context_id {
                return Err(IntentError::NotActionable(moment_id.clone()));
            }
            let crate::MomentKind::Message(payload) = &moment.kind else {
                return Err(IntentError::NotActionable(moment_id.clone()));
            };
            if payload.tombstone || payload.voice_note.is_none() {
                return Err(IntentError::NotActionable(moment_id.clone()));
            }
            let locale = {
                let trimmed = ui_locale.trim();
                if trimmed.is_empty() { "en" } else { trimmed }
            };
            if let Some(group_id) = crate::model::mls_group::group_of(context_id) {
                let post_id = message_id_or_post_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| try_resolve_mls_post_id(p, group_id, moment_id))
                    .ok_or_else(|| IntentError::NotActionable(moment_id.clone()))?;
                Ok(Decision::Call(
                    methods::CONVERSATION_TRANSCRIBE_VOICE,
                    json!({
                        "context_id": context_id,
                        "group_id": group_id,
                        "moment_id": moment_id,
                        "post_id": post_id,
                        "message_id": post_id,
                        "ui_locale": locale,
                        "force": force,
                    }),
                ))
            } else {
                let mut body = json!({
                    "context_id": context_id,
                    "moment_id": moment_id,
                    "ui_locale": locale,
                    "force": force,
                });
                if let Some(mid) =
                    message_id_or_post_id.as_deref().map(str::trim).filter(|s| !s.is_empty())
                {
                    body["message_id"] = json!(mid);
                }
                Ok(Decision::Call(methods::CONVERSATION_TRANSCRIBE_VOICE, body))
            }
        }),
        IntentKind::ToggleVoiceTranscript { context_id, moment_id } => {
            p.context(context_id).and_then(|_| {
                let moment = p.moment(moment_id)?;
                if &moment.context_id != context_id {
                    return Err(IntentError::NotActionable(moment_id.clone()));
                }
                let crate::MomentKind::Message(payload) = &moment.kind else {
                    return Err(IntentError::NotActionable(moment_id.clone()));
                };
                if payload.tombstone
                    || !payload
                        .voice_transcript
                        .as_deref()
                        .is_some_and(crate::VoiceTranscriptView::is_ready)
                {
                    return Err(IntentError::NotActionable(moment_id.clone()));
                }
                Ok(Decision::Call(
                    methods::VOICE_TRANSCRIPT_TOGGLE,
                    json!({
                        "context_id": context_id,
                        "moment_id": moment_id,
                    }),
                ))
            })
        }
        IntentKind::PinContext { context_id } | IntentKind::UnpinContext { context_id } => {
            let pin = matches!(kind, IntentKind::PinContext { .. });
            p.context(context_id).and_then(|context| {
                if context.pinned == pin {
                    return Err(IntentError::PinUnchanged(context_id.clone()));
                }
                let method = if pin { methods::CONTEXT_PIN } else { methods::CONTEXT_UNPIN };
                Ok(Decision::Call(method, json!({ "context_id": context_id })))
            })
        }
        IntentKind::MuteContext { context_id, muted } => p.context(context_id).and_then(|_| {
            supported_in(p, context_id, methods::CONTEXT_MUTE)?;
            Ok(Decision::Call(
                methods::CONTEXT_MUTE,
                json!({ "context_id": context_id, "muted": muted }),
            ))
        }),
        IntentKind::ArchiveContext { context_id, archived } => p
            .human_only("archive a conversation")
            .and_then(|()| p.context(context_id))
            .and_then(|_| {
                supported_in(p, context_id, methods::CONTEXT_ARCHIVE)?;
                Ok(Decision::Call(
                    methods::CONTEXT_ARCHIVE,
                    json!({ "context_id": context_id, "archived": archived }),
                ))
            }),
        IntentKind::HideContext { context_id, hidden } => p
            .human_only("hide a conversation")
            .and_then(|()| p.context(context_id))
            .and_then(|_| {
                supported_in(p, context_id, methods::CONTEXT_HIDE)?;
                Ok(Decision::Call(
                    methods::CONTEXT_HIDE,
                    json!({ "context_id": context_id, "hidden": hidden }),
                ))
            }),
        IntentKind::PurgeContext { context_id } => p
            .human_only("delete a conversation")
            .and_then(|()| p.context(context_id))
            .and_then(|_| {
                supported_in(p, context_id, methods::CONTEXT_PURGE)?;
                Ok(p.gated(
                    crate::model::Risk::High,
                    methods::CONTEXT_PURGE,
                    json!({ "context_id": context_id }),
                ))
            }),
        IntentKind::OpenNotepad => p
            .human_only("open notepad")
            .map(|()| Decision::Call(methods::CONVERSATION_NOTEPAD_GET, json!({}))),
        IntentKind::SaveToNotepad { moment_id } => {
            p.human_only("save to notepad").and_then(|()| decide_save_to_notepad(p, moment_id))
        }
        IntentKind::SetDisappearing { context_id, seconds } => {
            p.context(context_id).and_then(|_| {
                supported_in(p, context_id, methods::CONTEXT_DISAPPEARING)?;
                Ok(Decision::Call(
                    methods::CONTEXT_DISAPPEARING,
                    json!({ "context_id": context_id, "seconds": seconds }),
                ))
            })
        }
        IntentKind::PullObject { object_id } => object(p, object_id).and_then(|object| {
            let has_local_file = object
                .local_path
                .as_deref()
                .is_some_and(|path| std::path::Path::new(path).is_file());
            let pullable = !has_local_file
                && matches!(
                    object.transfer,
                    TransferState::Queued | TransferState::Waiting | TransferState::Complete
                );
            transfer(pullable, object_id, "be pulled", methods::OBJECT_PULL)
        }),
        IntentKind::SaveObject { object_id, path } => object(p, object_id).and_then(|object| {
            non_empty(path, "path")?;
            if !matches!(object.transfer, TransferState::Complete) {
                return Err(IntentError::TransferState {
                    object: object_id.clone(),
                    action: "be saved",
                });
            }
            Ok(Decision::Call(
                methods::OBJECT_SAVE,
                json!({ "object_id": object_id, "path": path }),
            ))
        }),
        IntentKind::RetryTransfer { object_id } => object(p, object_id).and_then(|object| {
            // A failed transfer goes again; a delete for everyone that did
            // not finish tries again.
            let retryable = matches!(
                object.transfer,
                TransferState::Failed { .. } | TransferState::NotDeleted { .. }
            );
            transfer(retryable, object_id, "be retried", methods::OBJECT_RETRY)
        }),
        IntentKind::RemoveTransferLocally { object_id } => {
            object(p, object_id).and_then(|object| {
                if !matches!(
                    object.transfer,
                    TransferState::NotDeleted { .. } | TransferState::SendStopped
                ) {
                    return Err(IntentError::TransferState {
                        object: object_id.clone(),
                        action: "be removed from this device",
                    });
                }
                // It gives up the later retry, so it is confirmed first.
                Ok(p.gated(
                    crate::model::Risk::High,
                    methods::OBJECT_REMOVE_LOCAL,
                    json!({ "object_id": object_id }),
                ))
            })
        }
        IntentKind::CancelTransfer { object_id } => object(p, object_id).and_then(|object| {
            // A send the client stopped itself is deleted for everyone only.
            if object.direction == Direction::Outbound
                && matches!(object.transfer, TransferState::SendStopped)
            {
                return Ok(p.gated(
                    crate::model::Risk::High,
                    methods::OBJECT_CANCEL,
                    json!({ "object_id": object_id }),
                ));
            }
            if !object.transfer.is_under_way() {
                return Err(IntentError::TransferState {
                    object: object_id.clone(),
                    action: "be cancelled",
                });
            }
            // A send that is uploading (or paused while uploading) is in the
            // daemon already: cancelling it deletes it for everyone, so it is
            // confirmed first. Staging and downloads cancel at once.
            let sending = object.direction == Direction::Outbound
                && matches!(
                    object.transfer,
                    TransferState::Transferring { .. } | TransferState::Paused { .. }
                );
            let body = json!({ "object_id": object_id });
            // A send still preparing may have been issued already (a
            // prepare recorded): every cancel of a send is Delete for
            // everyone, confirmed first; the bridge cancels locally when
            // nothing was issued.
            let sending = sending
                || (object.direction == Direction::Outbound
                    && matches!(object.transfer, TransferState::Preparing { .. }));
            Ok(if sending {
                p.gated(crate::model::Risk::High, methods::OBJECT_CANCEL, body)
            } else {
                Decision::Call(methods::OBJECT_CANCEL, body)
            })
        }),
        IntentKind::PauseTransfer { object_id } => object(p, object_id).and_then(|object| {
            // A send pauses while it uploads; a download only once the
            // daemon has the download form of the pause.
            let moving = matches!(object.transfer, TransferState::Transferring { .. });
            let pausable = moving
                && (object.direction == Direction::Outbound
                    || p.store.unsupported_reason(methods::OBJECT_PAUSE_DOWNLOAD).is_none());
            transfer(pausable, object_id, "be paused", methods::OBJECT_PAUSE)
        }),
        IntentKind::ResumeTransfer { object_id } => object(p, object_id).and_then(|object| {
            let paused = matches!(object.transfer, TransferState::Paused { .. });
            transfer(paused, object_id, "be resumed", methods::OBJECT_RETRY)
        }),
        IntentKind::OpenObject { object_id } => object(p, object_id).and_then(|object| {
            // Only a complete local file whose content checked out as a
            // playable video leaves the app.
            if !object.openable() {
                return Err(IntentError::TransferState {
                    object: object_id.clone(),
                    action: "be opened",
                });
            }
            Ok(p.gated(
                crate::model::Risk::High,
                methods::OBJECT_OPEN,
                json!({ "object_id": object_id }),
            ))
        }),
        _ => return None,
    })
}

/// A message or direct-conversation surface card that is shown, not deleted,
/// and already accepted by the node.
fn actionable_moment<'a>(
    p: &Policy<'a>,
    moment_id: &crate::ids::MomentId,
) -> Result<&'a crate::Moment, IntentError> {
    let moment =
        p.store.moment(moment_id).ok_or_else(|| IntentError::UnknownMoment(moment_id.clone()))?;
    match &moment.kind {
        crate::MomentKind::Message(payload) => {
            if payload.tombstone
                || matches!(
                    payload.receipt,
                    crate::Receipt::Sending
                        | crate::Receipt::Failed { .. }
                        | crate::Receipt::WaitingForNode { .. }
                )
            {
                return Err(IntentError::NotActionable(moment_id.clone()));
            }
            Ok(moment)
        }
        crate::MomentKind::AgentSurface(_)
            if crate::model::mls_group::group_of(&moment.context_id).is_none() =>
        {
            Ok(moment)
        }
        _ => Err(IntentError::NotActionable(moment_id.clone())),
    }
}

/// A message that is shown, not deleted and already accepted by the node
/// (an action names the message the daemon stored).
fn message_target<'a>(
    p: &Policy<'a>,
    moment_id: &crate::ids::MomentId,
) -> Result<(&'a crate::Moment, &'a crate::MessagePayload), IntentError> {
    let moment =
        p.store.moment(moment_id).ok_or_else(|| IntentError::UnknownMoment(moment_id.clone()))?;
    let crate::MomentKind::Message(payload) = &moment.kind else {
        return Err(IntentError::NotActionable(moment_id.clone()));
    };
    if payload.tombstone
        || matches!(
            payload.receipt,
            crate::Receipt::Sending
                | crate::Receipt::Failed { .. }
                | crate::Receipt::WaitingForNode { .. }
        )
    {
        return Err(IntentError::NotActionable(moment_id.clone()));
    }
    Ok((moment, payload))
}

/// Refuses `method` when the attached backend declared it unavailable for the
/// kind of `context_id` (for example `message.reply@Group`).
fn supported_in(
    p: &Policy<'_>,
    context_id: &crate::ids::ContextId,
    method: &'static str,
) -> Result<(), IntentError> {
    if let Some(context) = p.store.context(context_id)
        && let Some(reason) = p.store.unsupported_reason(&methods::in_context(method, context.kind))
    {
        return Err(IntentError::UnsupportedByBackend { method, reason: reason.to_owned() });
    }
    Ok(())
}

/// Whether this account wrote `moment` (only its author edits or deletes a
/// message for everyone; every note in Notepad belongs to this account).
fn own(p: &Policy<'_>, moment: &crate::Moment) -> bool {
    crate::is_notepad_id(&moment.context_id)
        || p.store.context(&moment.context_id).is_some_and(crate::Context::is_notepad)
        || crate::selectors::self_participant(p.store).as_ref() == Some(&moment.origin)
}

const MAX_SOURCE_LABEL_BYTES: usize = 256;

fn bound_utf8(raw: &str, max_bytes: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.len() <= max_bytes {
        return trimmed.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    trimmed[..end].trim_end().to_owned()
}

fn decide_save_to_notepad(
    p: &Policy<'_>,
    moment_id: &crate::ids::MomentId,
) -> Result<Decision, IntentError> {
    let moment = p.moment(moment_id)?;
    if crate::is_notepad_id(&moment.context_id)
        || p.store.context(&moment.context_id).is_some_and(crate::Context::is_notepad)
    {
        return Err(IntentError::NotActionable(moment_id.clone()));
    }
    match &moment.kind {
        crate::MomentKind::Message(payload) => {
            if payload.tombstone
                || matches!(
                    payload.receipt,
                    crate::Receipt::Sending
                        | crate::Receipt::Failed { .. }
                        | crate::Receipt::WaitingForNode { .. }
                        | crate::Receipt::Queued { .. }
                        | crate::Receipt::Delayed { .. }
                        | crate::Receipt::NotSent { .. }
                )
            {
                return Err(IntentError::NotActionable(moment_id.clone()));
            }
        }
        crate::MomentKind::AgentSurface(_) => {}
        _ => return Err(IntentError::NotActionable(moment_id.clone())),
    }
    if let Some(group_id) = crate::model::mls_group::group_of(&moment.context_id) {
        let post_id = resolve_mls_post_id(p, group_id, moment_id);
        if post_id.trim().is_empty() {
            return Err(IntentError::NotActionable(moment_id.clone()));
        }
        if let Some(tl) = p.store.mls_timeline(group_id)
            && !tl.posted.values().any(|post| {
                post.post_id == post_id && post.state == crate::model::mls_group::PostState::Sent
            })
        {
            return Err(IntentError::NotActionable(moment_id.clone()));
        }
        let raw_group_name = p
            .store
            .mls_group(group_id)
            .map(|g| g.name.as_str())
            .filter(|n| !n.trim().is_empty())
            .or_else(|| {
                p.store
                    .context(&moment.context_id)
                    .map(|c| c.title.as_str())
                    .filter(|t| !t.trim().is_empty() && *t != moment.context_id.as_str())
            })
            .unwrap_or_default();
        let source_label = bound_utf8(raw_group_name, MAX_SOURCE_LABEL_BYTES);
        return Ok(Decision::Call(
            methods::CONVERSATION_SAVE_TO_NOTEPAD,
            json!({
                "source_conversation_id": moment.context_id,
                "group_id": group_id,
                "post_id": post_id,
                "source_label": source_label,
            }),
        ));
    }
    let me = crate::selectors::self_participant(p.store);
    let raw_peer_name = p
        .store
        .context(&moment.context_id)
        .and_then(|ctx| {
            ctx.participants
                .iter()
                .find(|pid| me.as_ref() != Some(*pid))
                .and_then(|pid| p.store.participant(pid))
                .map(|person| person.display.clone())
                .filter(|d| !d.trim().is_empty())
                .or_else(|| {
                    let title = crate::selectors::context_title(p.store, ctx);
                    (!title.trim().is_empty() && title != moment.context_id.as_str())
                        .then_some(title)
                })
        })
        .or_else(|| {
            (me.as_ref() != Some(&moment.origin))
                .then(|| p.store.participant(&moment.origin).map(|person| person.display.clone()))
                .flatten()
                .filter(|d| !d.trim().is_empty())
        })
        .unwrap_or_default();
    let source_label = bound_utf8(&raw_peer_name, MAX_SOURCE_LABEL_BYTES);
    Ok(Decision::Call(
        methods::CONVERSATION_SAVE_TO_NOTEPAD,
        json!({
            "source_conversation_id": moment.context_id,
            "moment_id": moment_id,
            "source_label": source_label,
        }),
    ))
}

fn non_empty(value: &str, what: &'static str) -> Result<(), IntentError> {
    if value.trim().is_empty() { Err(IntentError::Empty(what)) } else { Ok(()) }
}

type AttachPeer = (crate::ids::ParticipantId, Option<String>);

fn attach_peer_fields(body: &mut serde_json::Value, peer: Option<AttachPeer>) {
    if let Some((participant_id, title)) = peer {
        body["participant_id"] = json!(participant_id);
        if let Some(title) = title.filter(|t| !t.trim().is_empty()) {
            body["title"] = json!(title);
        }
    }
}

/// Validates `context_id` for attachment / voice-note sends: either a known
/// context in `Store`, or an unstarted 1:1 `dm:<peer>` target whose first
/// message creates/resolves the direct conversation.
fn resolve_attach_target(
    p: &Policy<'_>,
    context_id: &crate::ids::ContextId,
) -> Result<Option<AttachPeer>, IntentError> {
    if let Some(ctx) = p.store.context(context_id) {
        supported_in(p, context_id, methods::ATTACH_OBJECT)?;
        if ctx.kind == crate::model::ContextKind::Direct {
            let me = crate::selectors::self_participant(p.store);
            let peer =
                ctx.participants.iter().find(|id| me.as_ref() != Some(*id)).cloned().or_else(
                    || {
                        context_id
                            .as_str()
                            .strip_prefix("dm:")
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(crate::ids::ParticipantId::new)
                    },
                );
            if let Some(peer_id) = peer {
                let title = p
                    .store
                    .participant(&peer_id)
                    .map(|c| c.display.clone())
                    .or_else(|| Some(ctx.title.clone()))
                    .filter(|t| !t.trim().is_empty() && t != context_id.as_str());
                return Ok(Some((peer_id, title)));
            }
        }
        return Ok(None);
    }
    let Some(peer_raw) =
        context_id.as_str().strip_prefix("dm:").map(str::trim).filter(|s| !s.is_empty())
    else {
        return Err(IntentError::UnknownContext(context_id.clone()));
    };
    p.human_only("start a conversation")?;
    if let Some(reason) = p.store.unsupported_reason(&methods::in_context(
        methods::ATTACH_OBJECT,
        crate::ContextKind::Direct,
    )) {
        return Err(IntentError::UnsupportedByBackend {
            method: methods::ATTACH_OBJECT,
            reason: reason.to_owned(),
        });
    }
    let peer_id = crate::ids::ParticipantId::new(peer_raw);
    if crate::selectors::self_participant(p.store).as_ref() == Some(&peer_id) {
        return Err(IntentError::SelfParticipant(peer_id));
    }
    let title = p.store.participant(&peer_id).map(|c| c.display.clone());
    Ok(Some((peer_id, title)))
}

fn try_resolve_mls_post_id(
    p: &Policy<'_>,
    group_id: &str,
    moment_id: &crate::ids::MomentId,
) -> Option<String> {
    let raw = moment_id.as_str();
    let prefix = format!("mls:{group_id}:");
    if let Some(rest) = raw.strip_prefix(&prefix) {
        if let Some(pid) = rest.strip_prefix("p:") {
            let trimmed = pid.trim();
            return (!trimmed.is_empty()).then(|| trimmed.to_owned());
        }
        if let Ok(ls) = rest.parse::<u64>() {
            return p
                .store
                .mls_timeline(group_id)
                .and_then(|tl| tl.posted.get(&ls))
                .map(|post| post.post_id.clone())
                .filter(|s| !s.trim().is_empty());
        }
        return None;
    }
    (!raw.trim().is_empty()).then(|| raw.trim().to_owned())
}

fn resolve_mls_post_id(p: &Policy<'_>, group_id: &str, moment_id: &crate::ids::MomentId) -> String {
    try_resolve_mls_post_id(p, group_id, moment_id).unwrap_or_else(|| moment_id.as_str().to_owned())
}

fn resolve_reply_or_post_id(
    p: &Policy<'_>,
    context_id: &crate::ids::ContextId,
    moment_id: &crate::ids::MomentId,
) -> String {
    if let Some(group_id) = crate::model::mls_group::group_of(context_id) {
        resolve_mls_post_id(p, group_id, moment_id)
    } else {
        moment_id.as_str().to_owned()
    }
}

fn object<'a>(p: &Policy<'a>, id: &ObjectId) -> Result<&'a Object, IntentError> {
    p.store.object(id).ok_or_else(|| IntentError::UnknownObject(id.clone()))
}

fn transfer(
    allowed: bool,
    object_id: &ObjectId,
    action: &'static str,
    method: &'static str,
) -> Result<Decision, IntentError> {
    if allowed {
        Ok(Decision::Call(method, json!({ "object_id": object_id })))
    } else {
        Err(IntentError::TransferState { object: object_id.clone(), action })
    }
}
