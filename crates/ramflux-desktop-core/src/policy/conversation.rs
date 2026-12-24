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
            message_target(p, moment_id).and_then(|(moment, _)| {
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
        IntentKind::ReactMessage { moment_id, token, remove } => message_target(p, moment_id)
            .and_then(|(moment, _)| {
                if token.trim().is_empty() {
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
            let crate::MomentKind::Message(payload) = &moment.kind else {
                return Err(IntentError::NotActionable(moment_id.clone()));
            };
            let local_failed_text = *scope == DeleteScope::Local
                && !payload.tombstone
                && own(p, moment)
                && payload.media.is_empty()
                && matches!(payload.receipt, crate::Receipt::Failed { .. });
            if !local_failed_text {
                message_target(p, moment_id)?;
            }
            let scope = match scope {
                DeleteScope::Local => "local",
                DeleteScope::Everyone => {
                    if !own(p, moment) {
                        return Err(IntentError::NotActionable(moment_id.clone()));
                    }
                    "everyone"
                }
            };
            supported_in(p, &moment.context_id, methods::MESSAGE_DELETE)?;
            Ok(p.gated(
                crate::model::Risk::High,
                methods::MESSAGE_DELETE,
                json!({"context_id":moment.context_id,"moment_id":moment_id,"scope":scope}),
            ))
        })(),
        IntentKind::AttachObject { context_id, path } => p.context(context_id).and_then(|_| {
            non_empty(path, "path")?;
            supported_in(p, context_id, methods::ATTACH_OBJECT)?;
            Ok(Decision::Call(
                methods::ATTACH_OBJECT,
                json!({ "context_id": context_id, "path": path }),
            ))
        }),
        IntentKind::AttachMedia { context_id, paths, caption, mentions } => {
            p.context(context_id).and_then(|_| {
                if paths.is_empty() || paths.iter().any(|path| path.trim().is_empty()) {
                    return Err(IntentError::Empty("path"));
                }
                if mentions.len() > crate::model::mls_group::MAX_MENTIONS {
                    return Err(IntentError::MlsPostInvalid);
                }
                supported_in(p, context_id, methods::ATTACH_OBJECT)?;
                let mut body = json!({ "context_id": context_id, "paths": paths, "text": caption });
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
            let pullable = (object.direction == Direction::Inbound
                && matches!(object.transfer, TransferState::Queued))
                || (object.direction == Direction::Outbound
                    && matches!(object.transfer, TransferState::Complete)
                    && object.local_path.is_none());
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
/// message for everyone).
fn own(p: &Policy<'_>, moment: &crate::Moment) -> bool {
    crate::selectors::self_participant(p.store).as_ref() == Some(&moment.origin)
}

fn non_empty(value: &str, what: &'static str) -> Result<(), IntentError> {
    if value.trim().is_empty() { Err(IntentError::Empty(what)) } else { Ok(()) }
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
