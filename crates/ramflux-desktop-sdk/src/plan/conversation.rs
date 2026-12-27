// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Starting a direct conversation: its first message.
//!
//! A direct conversation's first message goes out via `conversation.send`
//! `{conversation_id, text}` so the daemon resolves every verified peer
//! device, sender sibling self-sync copies, and any federated route itself
//! (never pinpointing one device or hardcoding `federation: None`).
//!
//! Before submitting, we verify that `identity.directory` lists the contact's
//! commitment and at least one verified device with a signing key and a
//! delivery target. When no such device is listed the start is refused,
//! saying which part is missing (the identity, a delivery target, or a
//! verified key), so the user knows what to do; no route is guessed.

use ramflux_desktop_core::ContextId;
use serde_json::{Value, json};

use super::fetch::{Fetch, Paged};
use super::{Known, Plan, refuse, refuse_invalid, text};
use crate::bus::BusRequest;
use crate::directory::{Identity, IdentityDevice};
use crate::translate::reason::{key, keyed};

/// A fresh conversation id: a random UUID (version 4, RFC 9562 layout).
///
/// # Errors
///
/// Returns the reason when the system has no randomness.
pub fn fresh_conversation_id() -> Result<ContextId, String> {
    let mut bytes = zeroize::Zeroizing::new(
        ramflux_crypto::random_32().map_err(|error| format!("no randomness: {error}"))?,
    );
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().take(16).map(|b| format!("{b:02x}")).collect();
    Ok(ContextId::new(format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )))
}

/// Why no route to a contact can be chosen, if none can; else the device.
pub(super) fn check_direct_route<'a>(
    identity: Option<&'a Identity>,
    name: &str,
) -> Result<&'a IdentityDevice, String> {
    let named = |reason: &str| keyed(reason, &[("name", name)]);
    let Some(identity) = identity else { return Err(named(key::START_NO_IDENTITY)) };
    if let Some(device) = identity.devices.iter().find(|d| d.routable()) {
        return Ok(device);
    }
    if identity.devices.iter().any(|d| d.target.is_some()) {
        // A target without a verified signing key: the key is not verified.
        Err(named(key::START_UNVERIFIED_KEY))
    } else {
        Err(named(key::START_NO_TARGET))
    }
}

/// Plans `conversation.start`: the first message under the new id.
pub(super) fn start(acct: Option<&str>, body: &Value, known: &impl Known) -> Plan {
    let context = ContextId::new(text(body, "context_id"));
    let participant = text(body, "participant_id");
    if context.as_str().is_empty() || participant.is_empty() {
        return refuse_invalid("no conversation or contact named");
    }
    if known.context_kind(&context).is_some() {
        return refuse_invalid("the conversation already exists");
    }
    let title = body["title"].as_str().filter(|t| !t.trim().is_empty());
    let name = title.unwrap_or(participant);
    let Some(directory) = known.directory() else { return refuse(key::NO_SELF) };
    let identity = directory.identities.get(participant);
    let _device = match check_direct_route(identity, name) {
        Ok(device) => device,
        Err(reason) => return refuse(&reason),
    };
    let Some(_commitment) = identity.and_then(|i| i.commitment.as_ref()) else {
        return refuse(key::NO_COMMITMENT);
    };
    if directory.self_principal.is_none() || known.self_device().is_none() {
        return refuse(key::NO_SELF);
    }
    let wire_context = match directory.resolve_direct_conversation_id(participant, &context) {
        Ok(id) => id,
        Err(reason) => return refuse_invalid(&reason),
    };
    Plan::Call {
        request: BusRequest::new(
            acct,
            "conversation",
            "conversation.send",
            json!({
                "conversation_id": wire_context.as_str(),
                "text": text(body, "text"),
            }),
        ),
        refresh: vec![Fetch::first(Paged::Conversations), Fetch::Messages(wire_context)],
    }
}

/// Plans `conversation.security {conversation_id}` for account `acct`.
pub(super) fn security(acct: Option<&str>, body: &Value) -> Plan {
    let context = ContextId::new(text(body, "context_id"));
    if context.as_str().is_empty() {
        return refuse_invalid("no conversation named");
    }
    super::call(Fetch::ConversationSecurity(context).request(acct))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_ids_are_version_4_uuids_and_differ() {
        let a = fresh_conversation_id().expect("id");
        let b = fresh_conversation_id().expect("id");
        assert_ne!(a, b);
        let parts: Vec<&str> = a.as_str().split('-').collect();
        assert_eq!(parts.iter().map(|p| p.len()).collect::<Vec<_>>(), [8, 4, 4, 4, 12]);
        assert!(parts[2].starts_with('4'));
        assert!(matches!(parts[3].as_bytes()[0], b'8' | b'9' | b'a' | b'b'));
    }

    #[test]
    fn a_route_needs_a_device_with_key_and_target() {
        let device = |key: Option<&str>, target: Option<&str>| IdentityDevice {
            device_id: "d".to_owned(),
            signing_key: key.map(str::to_owned),
            target: target.map(str::to_owned),
        };
        let identity = |devices| Identity { commitment: Some("c".into()), is_self: false, devices };
        let reason = |r: Result<&IdentityDevice, String>| r.err().unwrap_or_default();
        assert!(reason(check_direct_route(None, "Bob")).starts_with(key::START_NO_IDENTITY));
        let none = identity(vec![device(Some("k"), None)]);
        assert!(reason(check_direct_route(Some(&none), "Bob")).starts_with(key::START_NO_TARGET));
        let unverified = identity(vec![device(None, Some("t"))]);
        assert!(
            reason(check_direct_route(Some(&unverified), "Bob"))
                .starts_with(key::START_UNVERIFIED_KEY)
        );
        let ok = identity(vec![device(None, Some("t")), device(Some("k"), Some("t2"))]);
        assert_eq!(
            check_direct_route(Some(&ok), "Bob").map(|d| d.target.clone()),
            Ok(Some("t2".into()))
        );
    }
}
