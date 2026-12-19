// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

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
        Plan::Call { request, .. } => request,
        other => panic!("one request expected, got {other:?}"),
    }
}

fn refused(plan: Plan) -> String {
    match plan {
        Plan::Refuse { code: FailureCode::UnsupportedByBackend, message } => message,
        other => panic!("a refusal with a reason expected, got {other:?}"),
    }
}

const CM_ANA: &str = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE";

#[test]
fn a_direct_message_is_submitted_over_conversation_send() {
    let request =
        one(planned(methods::SEND_MESSAGE, json!({ "context_id": "dm-ana", "text": "hi" })));
    assert_eq!(request.method, "conversation.send");
    assert_eq!(request.sdk_api, "conversation");
    assert!(request.operation_id.is_some(), "a send carries a retry key");
    let body = request.wire_body();
    assert_eq!(body, json!({ "conversation_id": "dm-ana", "text": "hi" }));
    assert!(body.get("recipient_device_id").is_none(), "multi-device fanout is owned by core");
    assert!(body.get("federation").is_none(), "federation routing is owned by core");
}

#[test]
fn a_conversation_without_a_route_is_refused_with_the_reason() {
    let reason = refused(planned(
        methods::SEND_MESSAGE,
        json!({ "context_id": "dm-unrouted", "text": "x" }),
    ));
    assert_eq!(reason, "backend.gap.no_route");
    // No captured route (a conversation the contact started, or a selected
    // device no longer verified): the client verifies the peer still has a
    // verified device in the identity directory and lets Core fan out via
    // `conversation.send`.
    let mut directory = common::directory();
    if let Some(dm) = directory.conversations.get_mut(&ContextId::new("dm-ana")) {
        dm.direct_route = None;
        dm.participants = vec!["principal-me".to_owned(), "principal-ana".to_owned()];
    }
    let send = json!({ "context_id": "dm-ana", "text": "x" });
    let request = one(planned_with(directory.clone(), methods::SEND_MESSAGE, send.clone()));
    assert_eq!(request.method, "conversation.send");
    assert_eq!(request.wire_body(), json!({ "conversation_id": "dm-ana", "text": "x" }));
    // Without a direct_route and without participants there is no route.
    if let Some(dm) = directory.conversations.get_mut(&ContextId::new("dm-ana")) {
        dm.participants.clear();
    }
    assert_eq!(
        refused(planned_with(directory, methods::SEND_MESSAGE, send)),
        "backend.gap.no_route"
    );
}

#[test]
fn the_identity_calls_name_the_contact_commitment_and_the_shown_anchor() {
    let body = json!({ "participant_id": "principal-ana", "new_anchor": "A2" });
    let accept = planned(methods::IDENTITY_ACCEPT_CHANGE, body);
    let Plan::Call { request, refresh } = accept else { panic!("one call") };
    assert_eq!(request.method, "contact.trust.accept_change");
    assert_eq!(request.body, json!({ "contact": CM_ANA, "pending_anchor": "A2" }));
    assert_eq!(refresh.len(), 1, "the status is read again");
    let status =
        one(planned(methods::IDENTITY_STATUS, json!({ "participant_id": "principal-ana" })));
    assert_eq!(status.method, "contact.verification.status");
    assert_eq!(status.body, json!({ "contact_identity_commitment": CM_ANA }));
    let security = one(planned(methods::CONVERSATION_SECURITY, json!({ "context_id": "dm-ana" })));
    assert_eq!(security.method, "conversation.security");
    assert_eq!(security.body, json!({ "conversation_id": "dm-ana" }));
}

#[test]
fn device_unlink_self_carries_confirmation_and_force_local_flag() {
    let request = one(planned(
        methods::DEVICE_UNLINK_SELF,
        json!({ "account_id": "acct-main", "allow_offline_force_local": false }),
    ));
    assert_eq!(request.method, "device.unlink_self");
    assert!(request.operation_id.is_some());
    assert_eq!(
        request.wire_body(),
        json!({ "confirmation": "acct-main", "allow_offline_force_local": false })
    );
    let forced = one(planned(
        methods::DEVICE_UNLINK_SELF,
        json!({ "account_id": "acct-main", "allow_offline_force_local": true }),
    ));
    assert_eq!(
        forced.wire_body(),
        json!({ "confirmation": "acct-main", "allow_offline_force_local": true })
    );
}

#[test]
fn direct_conversation_mutes() {
    let mute =
        one(planned(methods::CONTEXT_MUTE, json!({ "context_id": "dm-ana", "muted": true })));
    assert_eq!(mute.method, "conversation.mute");
}
