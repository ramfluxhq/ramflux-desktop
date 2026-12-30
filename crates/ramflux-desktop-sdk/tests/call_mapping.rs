// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Every supported contract method maps to its daemon request, and every
//! unsupported one is refused with its reason. Routes and group links come
//! from the directories the fixture's answers produce.

mod common;

use ramflux_desktop_core::{
    AccountId, ContextId, ContextKind, Effect, FailureCode, SecretInput, methods,
};
use ramflux_desktop_sdk::capabilities;
use ramflux_desktop_sdk::directory::Directory;
use ramflux_desktop_sdk::plan::fetch::{Fetch, Paged};
use ramflux_desktop_sdk::plan::{Known, Plan, plan};
use serde_json::{Value, json};

struct Fake(Directory);

impl Known for Fake {
    fn context_kind(&self, context: &ContextId) -> Option<ContextKind> {
        match context.as_str() {
            "thread-team" => Some(ContextKind::Group),
            "dm-ana" | "dm-unrouted" => Some(ContextKind::Direct),
            _ => None,
        }
    }
    fn directory(&self) -> Option<&Directory> {
        Some(&self.0)
    }
    fn self_device(&self) -> Option<&str> {
        Some("device-me")
    }
    fn daemon_grant_id(&self, approval: &str) -> Option<&str> {
        (approval == "appr-1").then_some("grant-1")
    }
}

fn fake() -> Fake {
    Fake(common::directory())
}

fn call(method: &str, body: Value) -> Effect {
    Effect::Call { method: method.to_owned(), body }
}

fn secret(method: &str, body: Value, secrets: &[&str]) -> Effect {
    Effect::SecretCall {
        method: method.to_owned(),
        body,
        secrets: secrets.iter().map(|s| SecretInput::new(*s)).collect(),
    }
}

/// (daemon method, account, wire body, refresh reads).
fn mapped(effect: Effect) -> (String, Option<String>, Value, Vec<Fetch>) {
    let account = AccountId::new("acct-main");
    match plan(Some(&account), effect, &fake()).plan {
        Plan::Call { request, refresh } => {
            let wire = request.wire_body();
            (request.method.clone(), request.account.clone(), wire, refresh)
        }
        other => panic!("expected a call, got {other:?}"),
    }
}

#[test]
fn entry_and_node_methods_map_to_daemon_requests() {
    let (m, a, b, _) = mapped(call(methods::NODE_ADD, json!({ "url": "https://n.example" })));
    assert_eq!((m.as_str(), a, b), ("node.add", None, json!({ "url": "https://n.example" })));
    let (m, _, b, _) = mapped(call(
        methods::NODE_CONFIRM,
        json!({ "node_id": "n", "pin_source": "Manual", "public_key": "key-aa" }),
    ));
    // First use sends back the key the user was shown as the expected key.
    assert_eq!(
        (m.as_str(), b),
        (
            "node.confirm",
            json!({ "node_id": "n", "pin_source": "tofu", "expected_public_key": "key-aa" })
        )
    );
    let (_, _, b, _) =
        mapped(call(methods::NODE_CONFIRM, json!({ "node_id": "n", "pin_source": "Invite" })));
    assert_eq!(b["pin_source"], "invitation");
    for (method, daemon) in [
        (methods::NODE_PROBE, "node.probe"),
        (methods::NODE_REMOVE, "node.remove"),
        (methods::NODE_SET_DEFAULT, "node.set_default"),
    ] {
        let (m, _, b, _) = mapped(call(method, json!({ "node_id": "n" })));
        assert_eq!((m.as_str(), b), (daemon, json!({ "node_id": "n" })));
    }
    let (m, _, b, _) =
        mapped(call(methods::NODE_SET_ENABLED, json!({ "node_id": "n", "enabled": false })));
    assert_eq!((m.as_str(), b), ("node.set_enabled", json!({ "node_id": "n", "enabled": false })));
    let (m, a, b, _) =
        mapped(secret(methods::ACCOUNT_UNLOCK, json!({ "account_id": "acct-x" }), &["pw"]));
    assert_eq!(
        (m.as_str(), a.as_deref(), b),
        ("account.unlock", Some("acct-x"), json!({ "passphrase": "pw" }))
    );
    let (m, a, _, _) = mapped(call(methods::ACCOUNT_LOCK, json!({ "account_id": "acct-main" })));
    assert_eq!((m.as_str(), a.as_deref()), ("account.lock", Some("acct-main")));
    let (m, _, b, _) = mapped(secret(
        methods::ACCOUNT_ROTATE_PASSPHRASE,
        json!({ "account_id": "acct-main" }),
        &["old", "new"],
    ));
    assert_eq!(
        (m.as_str(), b),
        ("account.passphrase.rotate", json!({ "old_passphrase": "old", "new_passphrase": "new" }))
    );
}

#[test]
fn account_methods_map_to_daemon_requests() {
    let (m, a, b, r) =
        mapped(call(methods::GRANT_APPROVE, json!({ "grant_id": "appr-1", "args_hash": "h" })));
    assert_eq!(
        (m.as_str(), a.as_deref(), b, r),
        (
            "grant.approve",
            Some("acct-main"),
            json!({ "approval_id": "appr-1" }),
            vec![Fetch::Grants]
        )
    );
    let (m, _, b, _) = mapped(call(methods::GRANT_DENY, json!({ "grant_id": "appr-2" })));
    assert_eq!((m.as_str(), b), ("grant.deny", json!({ "approval_id": "appr-2" })));
    let (m, _, b, _) = mapped(call(methods::GRANT_REVOKE, json!({ "grant_id": "appr-1" })));
    assert_eq!(
        (m.as_str(), b),
        ("grant.revoke", json!({ "grant_id": "grant-1" })),
        "the daemon's grant id"
    );
    let (m, _, b, r) = mapped(call(methods::STANDING_REVOKE, json!({ "approval_id": "sa-1" })));
    assert_eq!(
        (m.as_str(), b, r),
        (
            "grant.revoke_standing_approval",
            json!({ "standing_approval_id": "sa-1" }),
            vec![Fetch::StandingApprovals]
        )
    );
    let (m, _, b, _) =
        mapped(call(methods::CONTEXT_MUTE, json!({ "context_id": "dm-ana", "muted": true })));
    assert_eq!(
        (m.as_str(), b),
        ("conversation.mute", json!({ "conversation_id": "dm-ana", "unmute": false }))
    );
    let (m, _, b, _) = mapped(call(
        methods::CONTEXT_DISAPPEARING,
        json!({ "context_id": "dm-ana", "seconds": 3600 }),
    ));
    assert_eq!(
        (m.as_str(), b),
        ("conversation.disappearing.set", json!({ "conversation_id": "dm-ana", "ttl_secs": 3600 }))
    );
    let (m, _, b, r) = mapped(call(methods::DEVICE_REVOKE, json!({ "device_id": "device-desk" })));
    assert_eq!(
        (m.as_str(), b, r),
        ("device.revoke", json!({ "device_id": "device-desk" }), vec![Fetch::DeviceList])
    );
    let (m, _, b, r) =
        mapped(call(methods::SEND_MESSAGE, json!({ "context_id": "thread-team", "text": "hi" })));
    assert_eq!((m.as_str(), b), ("group.send", json!({ "group_id": "g-team", "text": "hi" })));
    assert_eq!(
        r,
        vec![Fetch::GroupHistory(ContextId::new("thread-team")), Fetch::first(Paged::Groups)]
    );
    let (m, _, b, r) =
        mapped(call(methods::SEND_MESSAGE, json!({ "context_id": "dm-ana", "text": "hi" })));
    assert_eq!(
        (m.as_str(), b),
        ("conversation.send", json!({ "conversation_id": "dm-ana", "text": "hi" }))
    );
    assert_eq!(
        r,
        vec![Fetch::Messages(ContextId::new("dm-ana")), Fetch::first(Paged::Conversations)]
    );
    let (m, _, b, r) = mapped(call(
        methods::DEVICE_UNLINK_SELF,
        json!({ "account_id": "acct-main", "allow_offline_force_local": false }),
    ));
    assert_eq!(
        (m.as_str(), b, r),
        (
            "device.unlink_self",
            json!({ "confirmation": "acct-main", "allow_offline_force_local": false }),
            vec![]
        )
    );
}

#[test]
fn local_and_unsupported_methods_never_reach_the_daemon() {
    let account = AccountId::new("acct-main");
    let Plan::Call { request: pin_req, refresh: pin_refresh } = plan(
        Some(&account),
        call(methods::CONTEXT_PIN, json!({ "context_id": "dm-ana" })),
        &fake(),
    )
    .plan
    else {
        panic!("conversation.pin must be planned as a daemon call");
    };
    assert_eq!(pin_req.method, "conversation.pin");
    assert_eq!(pin_req.body, json!({ "conversation_id": "dm-ana", "pinned": true }));
    assert!(pin_req.operation_id.is_some());
    assert_eq!(pin_refresh, vec![Fetch::first(Paged::Conversations)]);

    let Plan::Call { request: gpin_req, refresh: gpin_refresh } = plan(
        Some(&account),
        call(methods::CONTEXT_UNPIN, json!({ "context_id": "mls:g-1" })),
        &fake(),
    )
    .plan
    else {
        panic!("group.pin must be planned as a daemon call");
    };
    assert_eq!(gpin_req.method, "group.pin");
    assert_eq!(gpin_req.body, json!({ "group_id": "g-1", "pinned": false }));
    assert!(gpin_req.operation_id.is_some());
    assert_eq!(gpin_refresh, vec![Fetch::first(Paged::Groups)]);

    let Plan::Call { request: notepad_req, .. } =
        plan(Some(&account), call(methods::CONVERSATION_NOTEPAD_GET, json!({})), &fake()).plan
    else {
        panic!("conversation.notepad.get must be planned as a daemon read");
    };
    assert_eq!(notepad_req.method, "conversation.notepad.get");
    assert_eq!(notepad_req.body, json!({}));
    assert!(
        notepad_req.operation_id.is_none(),
        "conversation.notepad.get is LocalRead and must omit operation_id"
    );
    assert!(matches!(
        plan(None, call(methods::DIAGNOSTICS_EXPORT, json!({ "path": "/tmp/d" })), &fake()).plan,
        Plan::Diagnostics { .. }
    ));
    for method in capabilities::unsupported().keys().filter(|m| !m.contains('@')) {
        let planned = plan(Some(&account), call(method, json!({})), &fake());
        assert!(
            matches!(&planned.plan, Plan::Refuse { code: FailureCode::UnsupportedByBackend, message } if message.starts_with("backend.gap.")),
            "{method}: {:?}",
            planned.plan
        );
    }
    let unrouted = plan(
        Some(&account),
        call(methods::SEND_MESSAGE, json!({ "context_id": "dm-unrouted", "text": "x" })),
        &fake(),
    );
    assert!(matches!(
        unrouted.plan,
        Plan::Refuse { code: FailureCode::UnsupportedByBackend, ref message } if message == "backend.gap.no_route"
    ));
    let no_account = plan(None, call(methods::GRANT_APPROVE, json!({ "grant_id": "a" })), &fake());
    assert!(matches!(no_account.plan, Plan::Refuse { .. }));
}

#[test]
fn voice_call_methods_map_to_the_call_api_with_retry_keys() {
    // Starting and answering wait for the new call transport (CALL-TRANSPORT).
    let account = AccountId::new("acct-main");
    let (m, _, b, _) = mapped(call(
        methods::CALL_INVITE,
        json!({ "context_id": "dm-ana", "peer": "principal-ana", "proposed_by": "Human" }),
    ));
    assert_eq!((m.as_str(), b), ("call.invite", json!({ "conversation_id": "dm-ana" })));
    for (method, daemon) in [
        (methods::CALL_ANSWER, "call.answer"),
        (methods::CALL_REJECT, "call.reject"),
        (methods::CALL_HANGUP, "call.hangup"),
    ] {
        let (m, _, b, _) = mapped(call(method, json!({ "call_id": "call-1" })));
        assert_eq!((m.as_str(), b), (daemon, json!({ "call_id": "call-1" })));
        let Plan::Call { request, .. } =
            plan(Some(&account), call(method, json!({ "call_id": "call-1" })), &fake()).plan
        else {
            panic!("a call");
        };
        assert!(request.operation_id.is_some(), "{method} changes daemon state");
        let refused = plan(Some(&account), call(method, json!({})), &fake());
        assert!(matches!(refused.plan, Plan::Refuse { .. }), "{method} without a call id");
    }
    // Without the call API, the capabilities declare every call method.
    let declared = capabilities::capabilities(capabilities::Found::default());
    for method in capabilities::CALL_METHODS {
        assert_eq!(declared.unsupported_reason(method), Some(capabilities::reason::CALLS));
    }
    let calls = capabilities::Found { calls: true, ..Default::default() };
    let found = capabilities::capabilities(calls);
    for method in capabilities::CALL_METHODS {
        assert!(found.unsupported_reason(method).is_none(), "{method} should be supported");
    }
    // Without `call_video_transport`, `call.set_video` is gated cleanly while voice stays supported.
    assert_eq!(
        found.unsupported_reason(methods::CALL_SET_VIDEO),
        Some(capabilities::reason::CALL_VIDEO_TRANSPORT)
    );
    assert!(!found.call_video_transport);

    // With `call_video_transport: true`, `call.set_video` is enabled too.
    let video_found = capabilities::capabilities(capabilities::Found {
        calls: true,
        call_video_transport: true,
        ..Default::default()
    });
    assert!(video_found.call_video_transport);
    assert!(video_found.unsupported_reason(methods::CALL_SET_VIDEO).is_none());

    // Video invite, video answer, and set_video payloads map cleanly.
    let (m, _, b, _) = mapped(call(
        methods::CALL_INVITE,
        json!({ "context_id": "dm-ana", "peer": "principal-ana", "video": true }),
    ));
    assert_eq!(
        (m.as_str(), b),
        ("call.invite", json!({ "conversation_id": "dm-ana", "video": true }))
    );
    let (m, _, b, _) =
        mapped(call(methods::CALL_ANSWER, json!({ "call_id": "call-1", "video": true })));
    assert_eq!((m.as_str(), b), ("call.answer", json!({ "call_id": "call-1", "video": true })));
    let (m, _, b, _) =
        mapped(call(methods::CALL_SET_VIDEO, json!({ "call_id": "call-1", "enabled": true })));
    assert_eq!(
        (m.as_str(), b),
        ("call.media.set_video", json!({ "call_id": "call-1", "enabled": true }))
    );
}
