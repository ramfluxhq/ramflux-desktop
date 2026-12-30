// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Sends: direct and group text messages (attachments: see `media`).
//!
//! A direct message is `conversation.send` `{conversation_id, text}`: the
//! daemon resolves every verified peer device, sender sibling self-sync
//! copies, and any federated route itself, so desktop sends stay in sync
//! across all linked devices.
//!
//! A group message is `group.send` `{group_id, text}` to the MLS group the
//! conversation stands for: the daemon encrypts it for the group's current
//! epoch and answers `{post_id, state, params}`; the post then shows in the
//! group's history (`group.history`).

use ramflux_desktop_core::{ContextId, ContextKind, methods};
use serde_json::Value;

use super::fetch::{Fetch, Paged};
use super::{Known, Plan, refuse, refuse_invalid, text};
use crate::bus::BusRequest;
use crate::capabilities;
use crate::translate::reason::key;

/// Time to live of a direct message, in seconds (the reference CLI's default).
pub const MESSAGE_TTL: u32 = 300;

/// A fresh id with `prefix`.
pub(crate) fn fresh_id(prefix: &str) -> Result<String, String> {
    let random = zeroize::Zeroizing::new(
        ramflux_crypto::random_32().map_err(|error| format!("no randomness: {error}"))?,
    );
    let hex: String = random.iter().take(16).map(|b| format!("{b:02x}")).collect();
    Ok(format!("{prefix}{hex}"))
}

/// Plans `message.send`.
pub(super) fn send(acct: Option<&str>, body: &Value, known: &impl Known) -> Plan {
    let context = ContextId::new(text(body, "context_id"));
    match known.context_kind(&context) {
        Some(ContextKind::Group) => group_send(acct, &context, text(body, "text"), known),
        Some(ContextKind::Direct | ContextKind::Notepad) => {
            direct(acct, &context, text(body, "text"), known)
        }
        Some(kind) => refuse(
            capabilities::reason_for(&methods::in_context(methods::SEND_MESSAGE, kind))
                .unwrap_or(key::NO_ROUTE),
        ),
        None => refuse_invalid("unknown conversation"),
    }
}

fn direct(acct: Option<&str>, context: &ContextId, message: &str, known: &impl Known) -> Plan {
    let Some(directory) = known.directory() else { return refuse(key::NO_ROUTE) };
    if !ramflux_desktop_core::is_notepad_id(context) {
        if let Some(conversation) = directory.conversations.get(context) {
            let has_participants = !conversation.participants.is_empty();
            let has_route = conversation
                .direct_route
                .as_ref()
                .is_some_and(|route| !route.device_ids.is_empty() && route.target.is_some());
            if !has_route && !has_participants {
                return refuse(key::NO_ROUTE);
            }
        } else if !known.is_started_context(context) {
            return refuse(key::NO_ROUTE);
        }
    }
    if directory.self_principal.is_none() || known.self_device().is_none() {
        return refuse(key::NO_SELF);
    }
    let refresh = vec![Fetch::Messages(context.clone()), Fetch::first(Paged::Conversations)];
    Plan::Call {
        request: BusRequest::new(
            acct,
            "conversation",
            "conversation.send",
            serde_json::json!({
                "conversation_id": context.as_str(),
                "text": message,
            }),
        ),
        refresh,
    }
}

fn group_send(acct: Option<&str>, context: &ContextId, message: &str, known: &impl Known) -> Plan {
    let Some(group) = known.directory().and_then(|d| d.group_of(context)) else {
        return refuse(key::NO_GROUP_LINK);
    };
    Plan::Call {
        request: BusRequest::new(
            acct,
            "group",
            "group.send",
            serde_json::json!({ "group_id": group, "text": message }),
        ),
        refresh: vec![Fetch::GroupHistory(context.clone()), Fetch::first(Paged::Groups)],
    }
}

/// What an action on a listed message names: the daemon's id of the
/// message (base64url of its event id) and the edit revision shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageTarget {
    /// The daemon's message id.
    pub daemon_id: String,
    /// The highest applied edit revision (0 when unedited).
    pub revision: u64,
}

/// A delete for everyone as it was sent: the request the daemon started a
/// PRX history erase for, kept so a Retry sends it again under the same
/// retry key (the daemon answers the stored receipt and re-arms the erase).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EraseRequest {
    /// The account it ran for.
    pub account: Option<String>,
    /// The `conversation.delete` body.
    pub body: Value,
    /// Its retry key.
    pub operation_id: String,
}

impl EraseRequest {
    /// The same request again.
    #[must_use]
    pub fn request(&self) -> BusRequest {
        BusRequest::new(
            self.account.as_deref(),
            "message",
            "conversation.delete",
            self.body.clone(),
        )
        .with_operation_id(self.operation_id.clone())
    }

    /// The delete for everyone `request` is, if it is one.
    #[must_use]
    pub fn of(request: &BusRequest) -> Option<Self> {
        if request.method != "conversation.delete" || request.body["scope"] != "everyone" {
            return None;
        }
        Some(Self {
            account: request.account.clone(),
            body: request.body.clone(),
            operation_id: request.operation_id.clone()?,
        })
    }
}

/// Plans the Retry of a PRX history erase: the delete for everyone that
/// started it, again under its own retry key. Refused when this session did
/// not send one for the conversation.
pub(super) fn erase_retry(body: &Value, known: &impl Known) -> Plan {
    let context = ContextId::new(text(body, "context_id"));
    match known.erase_request(&context) {
        Some(erase) => {
            Plan::Call { request: erase.request(), refresh: vec![Fetch::Messages(context)] }
        }
        None => refuse_invalid("no delete to send again for this conversation"),
    }
}

/// Plans a reply, an edit or a delete for everyone: the daemon's
/// conversation mutations, which build, sign and deliver the event to every
/// recipient of the conversation (direct or group) themselves.
///
/// - `conversation.reply` `{conversation_id, message_id, text}`;
/// - `conversation.edit` `{conversation_id, message_id, text,
///   expected_revision}`: the revision shown, so an edit made meanwhile on
///   another device is refused (`edit_conflict`) instead of overwritten;
/// - `conversation.delete` `{conversation_id, message_id, scope}`, the scope
///   the intent named: `local` (this device) or `everyone`.
///
/// The frame's retry key makes a resend the same operation.
pub(super) fn mutate(acct: Option<&str>, method: &str, body: &Value, known: &impl Known) -> Plan {
    let context = ContextId::new(text(body, "context_id"));
    let moment = ramflux_desktop_core::MomentId::new(text(body, "moment_id"));
    if known.context_kind(&context).is_none() {
        return refuse_invalid("unknown conversation");
    }
    let Some(target) = known.message_target(&moment) else {
        if method == methods::MESSAGE_DELETE
            && text(body, "scope") == "local"
            && known.is_local_failed_moment(&moment)
        {
            return Plan::Local;
        }
        return refuse(key::MESSAGE_NOT_READY);
    };
    let (daemon, request) = match method {
        methods::MESSAGE_REPLY => (
            "conversation.reply",
            serde_json::json!({
                "conversation_id": context,
                "message_id": target.daemon_id,
                "text": text(body, "text"),
            }),
        ),
        methods::MESSAGE_EDIT => (
            "conversation.edit",
            serde_json::json!({
                "conversation_id": context,
                "message_id": target.daemon_id,
                "text": text(body, "text"),
                "expected_revision": target.revision,
            }),
        ),
        methods::MESSAGE_REACT => (
            "conversation.react",
            serde_json::json!({
                "conversation_id": context,
                "message_id": target.daemon_id,
                "token": text(body, "token"),
                "remove": body["remove"].as_bool().unwrap_or(false),
            }),
        ),
        _ => {
            let scope = text(body, "scope");
            if !matches!(scope, "local" | "everyone") {
                return refuse_invalid("unknown delete scope");
            }
            (
                "conversation.delete",
                serde_json::json!({
                    "conversation_id": context,
                    "message_id": target.daemon_id,
                    "scope": scope,
                }),
            )
        }
    };
    Plan::Call {
        request: BusRequest::new(acct, "message", daemon, request),
        refresh: vec![Fetch::Messages(context), Fetch::first(Paged::Conversations)],
    }
}
