// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! The actions the client directories unlock, as frames: each parses into
//! the product SDK's request type at the pinned revision (every field sent
//! is the type's, except an attachment's documented `name`), and its ids,
//! routes, devices and commitments are the ones the directories listed (the
//! fixture's answers, translated). Missing routes are refused with their
//! reason before anything is sent; nothing is guessed.

mod common;

use ramflux_desktop_core::{AccountId, ContextId, ContextKind, Effect, FailureCode, methods};
use ramflux_desktop_sdk::bus::BusRequest;
use ramflux_desktop_sdk::directory::Directory;
use ramflux_desktop_sdk::plan::{Known, Plan, plan};
use ramflux_sdk::{LocalBusContactSafetyRequest, LocalBusMessageSubmitRequest};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

struct Listed(Directory);

impl Known for Listed {
    fn context_kind(&self, context: &ContextId) -> Option<ContextKind> {
        match context.as_str() {
            "thread-team" => Some(ContextKind::Group),
            "dm-ana" | "dm-unrouted" => Some(ContextKind::Direct),
            _ => None,
        }
    }
    fn self_device(&self) -> Option<&str> {
        Some("device-me")
    }
    fn daemon_grant_id(&self, _: &str) -> Option<&str> {
        None
    }
    fn directory(&self) -> Option<&Directory> {
        Some(&self.0)
    }
}

fn planned_with(directory: Directory, method: &str, body: Value) -> Plan {
    let effect = Effect::Call { method: method.to_owned(), body };
    plan(Some(&AccountId::new("acct-main")), effect, &Listed(directory)).plan
}

fn planned(method: &str, body: Value) -> Plan {
    planned_with(common::directory(), method, body)
}

fn one(plan: Plan) -> BusRequest {
    match plan {
        Plan::Call { request, .. } | Plan::Verify { lookup: request, .. } => request,
        other => panic!("one request expected, got {other:?}"),
    }
}

fn refused(plan: Plan) -> String {
    match plan {
        Plan::Refuse { code: FailureCode::UnsupportedByBackend, message } => message,
        other => panic!("a refusal with a reason expected, got {other:?}"),
    }
}

/// The body parses into `T` and every field but `extras` survives.
fn typed<T: DeserializeOwned + serde::Serialize>(request: &BusRequest, extras: &[&str]) -> T {
    let body = request.wire_body();
    let parsed: T = serde_json::from_value(body.clone())
        .unwrap_or_else(|e| panic!("{}: not the SDK request type: {e}", request.method));
    let back = serde_json::to_value(&parsed).expect("json");
    for (field, value) in body.as_object().expect("object body") {
        if !extras.contains(&field.as_str()) {
            assert_eq!(
                back.get(field),
                Some(value),
                "{}: {field} is not the SDK's",
                request.method
            );
        }
    }
    parsed
}

#[test]
fn a_direct_message_is_submitted_over_the_listed_route() {
    let request =
        one(planned(methods::SEND_MESSAGE, json!({ "context_id": "dm-ana", "text": "hi" })));
    assert_eq!(request.method, "message.submit");
    assert!(request.operation_id.is_some(), "a send carries a retry key");
    let submit: LocalBusMessageSubmitRequest = typed(&request, &[]);
    assert_eq!(submit.conversation_id, "dm-ana");
    assert_eq!(submit.source_principal_id, "principal-me", "this account's principal");
    assert_eq!(submit.sender_id, "device-me");
    assert_eq!(submit.recipient_device_id.as_deref(), Some("device-ana"), "the route's device");
    assert_eq!(submit.recipient_principal_commitment.as_deref(), Some("cm-ana"));
    assert_eq!(submit.target_delivery_id, "target-ana");
    assert_eq!(submit.plaintext_body_base64, Some(ramflux_protocol::encode_base64url(b"hi")));
    assert!(submit.attachments.is_empty() && submit.federation.is_none());
    // One id: the recipient's daemon and the receipt name the message by
    // its envelope id.
    assert!(submit.message_id.starts_with("desk-msg-"));
    assert_eq!(submit.envelope_id, submit.message_id);
    assert_eq!(submit.ttl, 300);
}

#[test]
fn a_conversation_without_a_route_is_refused_with_the_reason() {
    let reason = refused(planned(
        methods::SEND_MESSAGE,
        json!({ "context_id": "dm-unrouted", "text": "x" }),
    ));
    assert_eq!(reason, "backend.gap.no_route");
    // No captured route (a conversation the contact started, or a selected
    // device no longer verified): the client selects the other
    // participant's verified device from the identity directory.
    let mut directory = common::directory();
    if let Some(dm) = directory.conversations.get_mut(&ContextId::new("dm-ana")) {
        dm.direct_route = None;
        dm.participants = vec!["principal-me".to_owned(), "principal-ana".to_owned()];
    }
    let send = json!({ "context_id": "dm-ana", "text": "x" });
    let request = one(planned_with(directory.clone(), methods::SEND_MESSAGE, send.clone()));
    let submit: LocalBusMessageSubmitRequest = typed(&request, &[]);
    assert_eq!(submit.recipient_device_id.as_deref(), Some("device-ana"));
    assert_eq!(submit.recipient_principal_commitment.as_deref(), Some("cm-ana"));
    assert_eq!(submit.target_delivery_id, "target-ana");
    // Without a verified device of the peer there is still no route.
    if let Some(ana) = directory.identities.get_mut("principal-ana") {
        ana.devices.clear();
    }
    assert_eq!(
        refused(planned_with(directory, methods::SEND_MESSAGE, send)),
        "backend.gap.no_route"
    );
}

#[test]
fn verification_names_the_contact_commitment_from_the_identity_directory() {
    let request =
        one(planned(methods::SAFETY_VERIFY, json!({ "participant_id": "principal-ana" })));
    assert_eq!(request.method, "contact.safety_number", "the compared snapshot is read first");
    let verify: LocalBusContactSafetyRequest = typed(&request, &[]);
    assert_eq!(verify.contact_identity_commitment, "cm-ana");
    let unknown =
        refused(planned(methods::SAFETY_VERIFY, json!({ "participant_id": "principal-zed" })));
    assert_eq!(unknown, "backend.gap.no_commitment");
}

#[test]
fn group_governance_is_refused_until_the_mls_member_interface() {
    // Every group is an MLS group: its members are added by invitation link
    // and named by anchor, which this desktop does not offer yet.
    let member =
        json!({ "context_id": "thread-team", "participant_id": "principal-cy", "role": "Member" });
    for method in [
        methods::GROUP_ADD_MEMBER,
        methods::GROUP_REMOVE_MEMBER,
        methods::GROUP_KICK,
        methods::GROUP_SET_ROLE,
    ] {
        assert_eq!(refused(planned(method, member.clone())), "backend.gap.group_mls", "{method}");
    }
    let create = json!({ "context_id": "thread-new", "title": "New", "members": ["principal-cy"] });
    assert_eq!(refused(planned(methods::GROUP_CREATE, create)), "backend.gap.group_mls");
    let rename = json!({ "context_id": "thread-team", "title": "Renamed" });
    assert_eq!(refused(planned(methods::CONTEXT_RENAME, rename)), "backend.gap.group_mls");
    for method in [methods::GROUP_INVITATION_ACCEPT, methods::GROUP_INVITATION_DECLINE] {
        let answer = refused(planned(method, json!({ "group_id": "g-team" })));
        assert_eq!(answer, "backend.gap.group_mls", "{method}");
    }
    // Leaving names the group only.
    let leave = one(planned(methods::GROUP_LEAVE, json!({ "context_id": "thread-team" })));
    assert_eq!(
        (leave.method.as_str(), leave.body.clone()),
        ("group.leave", json!({ "group_id": "g-team" }))
    );
    let unlinked = refused(planned(methods::GROUP_LEAVE, json!({ "context_id": "dm-ana" })));
    assert_eq!(unlinked, "backend.gap.no_group_link");
}

#[test]
fn group_conversation_actions_the_mls_interface_lacks_are_refused() {
    let body = json!({ "context_id": "thread-team", "moment_id": "m", "text": "x",
        "scope": "everyone", "muted": true, "seconds": 60 });
    for method in [
        methods::MESSAGE_REPLY,
        methods::MESSAGE_EDIT,
        methods::MESSAGE_DELETE,
        methods::CONTEXT_MUTE,
        methods::CONTEXT_DISAPPEARING,
    ] {
        assert_eq!(refused(planned(method, body.clone())), "backend.gap.group_mls", "{method}");
    }
    // A direct conversation still mutes.
    let mute =
        one(planned(methods::CONTEXT_MUTE, json!({ "context_id": "dm-ana", "muted": true })));
    assert_eq!(mute.method, "conversation.mute");
}
