// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! MLS groups: contract methods to wire requests (method table r4).
//!
//! | contract | wire | request |
//! |---|---|---|
//! | `mls_group.list` | `group.list` | `{cursor?, limit}` |
//! | `mls_group.info` | `group.info` | `{group_id}` |
//! | `mls_group.create` | `group.create` | `{name, tier, approval}` |
//! | `mls_group.invite.create` | `group.invite.create` | `{group_id, max_uses, ttl_s}` |
//! | `mls_group.invite.list` | `group.invite.list` | `{group_id}` |
//! | `mls_group.invite.revoke` | `group.invite.revoke` | `{group_id, invite_id}` |
//! | `mls_group.join` | `group.join` | `{link}` (the attempt stays here) |
//! | `mls_group.join.pending` | `group.join.pending` | `{}` |
//! | `mls_group.members` | `group.members` | `{group_id, cursor?, limit}` |
//! | `mls_group.history` | `group.history` | `{group_id, after_log_seq? or before_log_seq?, limit}` |
//! | `mls_group.send` | `group.send` | `{group_id, text, reply_to?, mentions}` |
//! | `mls_group.refresh` | `group.refresh` | `{group_id}` |
//! | `mls_group.mark_read` | `group.mark_read` | `{group_id, log_seq}` |
//! | `mls_group.message.delete` | `group.message.delete` | `{group_id, post_id}` |
//! | `mls_group.leave` | `group.leave` | `{group_id}` |
//!
//! The M3 methods (join requests, roles, removal, ban, settings, the
//! per-device mode, catch-up and void) have one arm each below. The epoch
//! and the action id of such a call, the page generation, the event counter
//! and the catch-up sequence are the store's bookkeeping: they never go on
//! the wire.
//!
//! The link of a join is passed verbatim and never logged.

use ramflux_desktop_core::{SecretInput, methods};
use serde_json::{Value, json};

use super::{Plan, call, refuse_invalid, text};
use crate::bus::BusRequest;

/// Plans one MLS group (or hosted-agent group membership) method.
pub(super) fn plan(acct: Option<&str>, method: &str, body: &Value) -> Plan {
    let group = || text(body, "group_id");
    let with_op = |req: BusRequest| match body
        .get("operation_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        Some(op) => req.with_operation_id(op.to_owned()),
        None => req,
    };
    let request =
        |wire: &'static str, body: Value| call(BusRequest::new(acct, "group", wire, body));
    let op_request =
        |wire: &'static str, body: Value| call(with_op(BusRequest::new(acct, "group", wire, body)));
    match method {
        methods::MLS_GROUP_LIST => {
            request("group.list", json!({ "cursor": body["cursor"], "limit": body["limit"] }))
        }
        methods::MLS_GROUP_INFO => request("group.info", json!({ "group_id": group() })),
        methods::MLS_GROUP_CREATE => request(
            "group.create",
            json!({ "name": text(body, "name"), "tier": body["tier"], "approval": body["approval"] }),
        ),
        methods::MLS_GROUP_INVITE_CREATE => request(
            "group.invite.create",
            json!({ "group_id": group(), "max_uses": body["max_uses"], "ttl_s": body["ttl_s"] }),
        ),
        methods::MLS_GROUP_INVITE_LIST => {
            request("group.invite.list", json!({ "group_id": group() }))
        }
        methods::MLS_GROUP_INVITE_REVOKE => request(
            "group.invite.revoke",
            json!({ "group_id": group(), "invite_id": text(body, "invite_id") }),
        ),
        // The link only (the attempt number never goes on the wire). It
        // travels as a secret field, so no `Debug` of the request prints it.
        methods::MLS_GROUP_JOIN => call(with_op(
            BusRequest::new(acct, "group", "group.join", json!({}))
                .with_secret("link", SecretInput::new(text(body, "link"))),
        )),
        methods::MLS_GROUP_JOIN_CANCEL => {
            op_request("group.join.cancel", json!({ "request_id": text(body, "request_id") }))
        }
        methods::MLS_GROUP_JOIN_PENDING => request("group.join.pending", json!({})),
        methods::MLS_GROUP_MEMBERS => request(
            "group.members",
            json!({ "group_id": group(), "cursor": body["cursor"], "limit": body["limit"] }),
        ),
        methods::MLS_GROUP_HISTORY => {
            let mut wire = json!({ "group_id": group(), "limit": body["limit"] });
            for field in ["after_log_seq", "before_log_seq"] {
                if let Some(value) = body.get(field).filter(|v| !v.is_null()) {
                    wire[field] = value.clone();
                }
            }
            request("group.history", wire)
        }
        methods::MLS_GROUP_SEND => {
            let mut wire = json!({
                "group_id": group(),
                "text": text(body, "text"),
                "mentions": body["mentions"],
            });
            for field in ["reply_to", "card_json", "prepares"] {
                if let Some(val) = body.get(field).filter(|v| !v.is_null()) {
                    wire[field] = val.clone();
                }
            }
            request("group.send", wire)
        }
        methods::MLS_GROUP_REFRESH => {
            let gid = group();
            let wire = if gid.is_empty() { json!({}) } else { json!({ "group_id": gid }) };
            request("group.refresh", wire)
        }
        methods::MLS_GROUP_MARK_READ => {
            request("group.mark_read", json!({ "group_id": group(), "log_seq": body["log_seq"] }))
        }
        methods::MLS_GROUP_MESSAGE_DELETE => request(
            "group.message.delete",
            json!({ "group_id": group(), "post_id": text(body, "post_id") }),
        ),
        methods::MLS_GROUP_LEAVE => request("group.leave", json!({ "group_id": group() })),
        methods::MLS_GROUP_REQUESTS_LIST => request(
            "group.requests.list",
            json!({ "group_id": group(), "cursor": body["cursor"], "limit": body["limit"] }),
        ),
        methods::MLS_GROUP_REQUESTS_APPROVE => request(
            "group.requests.approve",
            json!({ "group_id": group(), "request_id": text(body, "request_id") }),
        ),
        methods::MLS_GROUP_REQUESTS_DECLINE => op_request(
            "group.requests.decline",
            json!({ "group_id": group(), "request_id": text(body, "request_id") }),
        ),
        methods::MLS_GROUP_ROLE_SET => op_request(
            "group.role.set",
            json!({ "group_id": group(), "anchor": text(body, "anchor"), "role": text(body, "role") }),
        ),
        methods::MLS_GROUP_MEMBER_REMOVE => request(
            "group.member.remove",
            json!({ "group_id": group(), "anchor": text(body, "anchor") }),
        ),
        methods::MLS_GROUP_MEMBER_BAN => request(
            "group.member.ban",
            json!({ "group_id": group(), "anchor": text(body, "anchor") }),
        ),
        methods::MLS_GROUP_MEMBER_UNBAN => request(
            "group.member.unban",
            json!({ "group_id": group(), "anchor": text(body, "anchor") }),
        ),
        methods::MLS_GROUP_OWNER_TRANSFER => op_request(
            "group.owner.transfer",
            json!({ "group_id": group(), "anchor": text(body, "anchor") }),
        ),
        methods::MLS_GROUP_DISSOLVE => op_request("group.dissolve", json!({ "group_id": group() })),
        // One field per call.
        methods::MLS_GROUP_SETTINGS_SET => {
            let mut wire = json!({ "group_id": group() });
            for field in ["name", "approval", "push"] {
                if let Some(value) = body.get(field).filter(|v| !v.is_null()) {
                    wire[field] = value.clone();
                    break;
                }
            }
            request("group.settings.set", wire)
        }
        methods::MLS_GROUP_PUSH_SET => request(
            "group.settings.set",
            json!({ "group_id": group(), "push": text(body, "push") }),
        ),
        methods::MLS_GROUP_CATCH_UP => {
            request("group.catch_up", json!({ "group_id": group(), "skip": true }))
        }
        methods::MLS_GROUP_VOID => {
            request("group.void", json!({ "group_id": group(), "log_seq": body["log_seq"] }))
        }
        methods::MLS_GROUP_AVATAR_GET => {
            request("group.avatar.get", json!({ "group_id": group() }))
        }
        methods::MLS_GROUP_AVATAR_SET => {
            request("group.avatar.set", json!({ "group_id": group(), "path": text(body, "path") }))
        }
        methods::MLS_GROUP_AVATAR_CLEAR => {
            request("group.avatar.clear", json!({ "group_id": group() }))
        }
        methods::MLS_GROUP_BANS_LIST => request(
            "group.bans.list",
            json!({ "group_id": group(), "cursor": body["cursor"], "limit": body["limit"] }),
        ),
        methods::MLS_GROUP_MESSAGE_EDIT => request(
            "group.message.edit",
            json!({
                "group_id": group(),
                "post_id": text(body, "post_id"),
                "text": text(body, "text"),
                "expected_revision": body["expected_revision"],
            }),
        ),
        methods::MLS_GROUP_MESSAGE_REACT => {
            let mut wire = json!({
                "group_id": group(),
                "post_id": text(body, "post_id"),
                "token": text(body, "token"),
            });
            if body.get("remove").and_then(Value::as_bool) == Some(true) {
                wire["remove"] = json!(true);
            }
            request("group.message.react", wire)
        }
        methods::AGENT_GROUP_JOIN => call(with_op(
            BusRequest::new(
                acct,
                "agent",
                "agent.group.join",
                json!({ "agent_id": text(body, "agent_id") }),
            )
            .with_secret("invite", SecretInput::new(text(body, "invite"))),
        )),
        methods::AGENT_GROUP_LEAVE => call(BusRequest::new(
            acct,
            "agent",
            "agent.group.leave",
            json!({ "agent_id": text(body, "agent_id"), "group_id": group() }),
        )),
        _ => refuse_invalid("no daemon counterpart"),
    }
}
