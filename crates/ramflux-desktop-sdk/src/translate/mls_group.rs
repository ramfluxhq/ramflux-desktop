// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! MLS groups: replies, error frames and `group.event` frames to domain
//! events (method table r4).
//!
//! Pure functions: nothing here calls, keeps or resends anything. Times are
//! unix milliseconds (`*_at`), durations seconds (`*_s`). A token this build
//! does not know becomes the `Unknown` case of its family, with one log line
//! that carries the token only (never a name, a link, an id or a body).
//!
//! | wire | domain event |
//! |---|---|
//! | `group.list` `{groups[], cursor?}` | `MlsGroupsListed` |
//! | `group.info` | `MlsGroupInfoRead` |
//! | `group.members` `{rows[], cursor?}` | `MlsMembersPage` (a failed page keeps its code) |
//! | `group.history` `{posts[], floor_log_seq, last_log_seq, more}` | `MlsHistoryPage` |
//! | `group.create` `{group_id, invite}` | `MlsCreated`, else `MlsCreateFailed` |
//! | `group.invite.create` / `.list` / `.revoke` | `MlsInviteCreated` / `MlsInvitesListed` / `MlsInviteRevoked` |
//! | `group.join` `joined` / `pending` / `refused` | `MlsJoinOutcome` (an error frame is `Failed`) |
//! | `group.join.pending` `{requests[]}` | `MlsJoinPendingListed` |
//! | `group.send` `{post_id, state, params}` | `MlsSendOutcome` (an error frame is `NotSent`) |
//! | `group.message.delete` | `MlsDeleteOutcome` |
//! | `group.leave` | `MlsLeft` |
//! | `group.requests.list` `{requests[], cursor?}` | `MlsRequestsPage` (a failed page keeps its code) |
//! | `group.requests.approve`, `group.role.set`, `group.member.remove`, `group.member.ban`, `group.settings.set`, `group.void` `{state: committed, log_seq}` | `MlsAdminOutcome` (an error frame is a typed refusal) |
//! | `group.requests.decline` `{state: declined}` | `MlsDeclineOutcome` |
//! | `group.settings.set` `{group_id, push}` | `MlsPushOutcome` |
//! | `group.catch_up` `{state: rejoining}` or `{state: running, done, total}` | `MlsSkipOutcome` |
//! | `group.refresh` `{groups[{group_id, last_log_seq}]}` | `MlsRefreshed` |
//! | `group.mark_read` | `MlsMarkedRead` |
//! | event `group.event` `post`, `post_state`, `post_deleted`, `membership`, `settings`, `join_result`, `read`, `pending_join`, `catch_up`, `warning`, `void` | `MlsGroupEvent` |
//!
//! A kind this build does not know on `group.event` is skipped without
//! logging its payload. The body of `pending_join`, `catch_up`, `warning` and
//! `void` is nested under `body` like `membership` and `settings`. A void
//! that arrives as `kind: void` and as `post{kind: void}` makes the same
//! row, which the store deduplicates by position. Every M3 reply is echoed
//! with the epoch and the action id of the call; no anchor, request id,
//! name or parameter value is ever logged.

use ramflux_desktop_core::mls_group::{
    AdminResult, AgentGroupResult, Author, AvatarResult, BannedRow, CatchUp, CatchUpState,
    DeclineResult, DeleteResult, ERROR_CODES, EditResult, GroupEventKind, GroupReadiness,
    HistoryDirection, Invite, InviteLink, JoinCancelResult, JoinOutcome, JoinRecord, JoinRefusal,
    JoinRequest, LastPost, LeaveResult, MemberRow, MembershipChange, MembershipKind, MlsAttachment,
    MlsAvatar, MlsGroupSummary, MlsReaction, MlsRole, NotSentReason, OpaqueId, PendingReason, Post,
    PostBody, PostKind, PostState, PrivacyDelay, PushResult, PushSetting, QueueReason, Quota,
    ReactResult, RetryHint, SendState, SettingsChange, SkipResult, Warning, WarningCode,
};
use ramflux_desktop_core::{DomainEvent, Timestamp, methods};
use serde_json::Value;

use crate::bus::BusError;
use crate::local::app_log;

/// The topic of the MLS group events.
pub const GROUP_EVENT: &str = "group.event";

fn str_of<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value.get(field).and_then(Value::as_str)
}

fn string(value: &Value, field: &str) -> String {
    str_of(value, field).unwrap_or_default().to_owned()
}

fn opt_string(value: &Value, field: &str) -> Option<String> {
    str_of(value, field).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn number(value: &Value, field: &str) -> u64 {
    value.get(field).and_then(Value::as_u64).unwrap_or(0)
}

fn small(value: &Value, field: &str) -> u32 {
    u32::try_from(number(value, field)).unwrap_or(u32::MAX)
}

fn time(value: &Value, field: &str) -> Option<Timestamp> {
    value.get(field).and_then(Value::as_i64).filter(|&ms| ms > 0).map(Timestamp)
}

fn flag(value: &Value, field: &str) -> bool {
    value.get(field).and_then(Value::as_bool).unwrap_or(false)
}

fn array<'a>(value: &'a Value, field: &str) -> &'a [Value] {
    value.get(field).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn unknown(family: &str, token: &str) {
    app_log::warn(&format!("unknown {family}: {token}"));
}

/// The code of an error frame: its typed reason (top-level or nested in
/// `details.reason_code`), else its code.
pub fn error_code(error: &BusError) -> String {
    match error {
        BusError::Daemon { reason_code: Some(reason), .. } => reason.clone(),
        BusError::Daemon { details: Some(details), code, .. } => details
            .get("reason_code")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map_or_else(|| code.clone(), str::to_owned),
        BusError::Daemon { code, .. } => code.clone(),
        BusError::Timeout => "host_unreachable".to_owned(),
        BusError::Transport(_) => "host_unreachable".to_owned(),
    }
}

fn error_details(error: &BusError) -> Value {
    match error {
        BusError::Daemon { details: Some(details), .. } => {
            if let Some(inner) = details.get("details").filter(|v| !v.is_null()) {
                inner.clone()
            } else {
                (**details).clone()
            }
        }
        _ => Value::Null,
    }
}

/// Parses `error.details.retryable` and `error.details.retry_after_s` (never
/// `retry_after_ms`) on group refusals.
pub fn retry_hint(error: &BusError) -> RetryHint {
    let details = error_details(error);
    RetryHint {
        retryable: details.get("retryable").and_then(Value::as_bool).unwrap_or(false),
        retry_after_s: details.get("retry_after_s").and_then(Value::as_u64),
    }
}

fn readiness(value: &Value) -> Option<GroupReadiness> {
    let obj = value.get("readiness")?.as_object()?;
    let ready = obj.get("ready").and_then(Value::as_bool)?;
    let reasons = obj
        .get("reasons")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
        .unwrap_or_default();
    Some(GroupReadiness { ready, reasons })
}

fn role(token: &str) -> MlsRole {
    match token {
        "owner" => MlsRole::Owner,
        "admin" => MlsRole::Admin,
        "member" => MlsRole::Member,
        other => {
            unknown("role", other);
            MlsRole::Unknown(other.to_owned())
        }
    }
}

fn push(token: &str) -> PushSetting {
    match token {
        "mentions_replies" | "mentions" => PushSetting::MentionsReplies,
        "all" => PushSetting::All,
        "none" => PushSetting::None,
        other => {
            unknown("push", other);
            PushSetting::Unknown(other.to_owned())
        }
    }
}

/// An author object; a bare anchor string is read as an author with no name.
/// Falls back to `{ pseudonym }` when Core emits a pseudonymized actor.
pub fn author(value: &Value) -> Option<Author> {
    if let Some(anchor) = value.as_str() {
        return Some(Author {
            anchor: anchor.to_owned(),
            display: None,
            ai_flag: false,
            is_me: false,
        });
    }
    let anchor = opt_string(value, "anchor").or_else(|| opt_string(value, "pseudonym"))?;
    Some(Author {
        anchor,
        display: opt_string(value, "display"),
        ai_flag: flag(value, "ai_flag"),
        is_me: flag(value, "is_me"),
    })
}

fn avatar(value: &Value) -> Option<MlsAvatar> {
    if !value.is_object() {
        return None;
    }
    let avatar_id = opt_string(value, "avatar_id")?;
    Some(MlsAvatar { avatar_id, updated_at: time(value, "updated_at") })
}

fn reaction(value: &Value) -> Option<MlsReaction> {
    let token = opt_string(value, "token")?;
    Some(MlsReaction {
        token,
        count: small(value, "count"),
        mine: flag(value, "mine"),
        by: array(value, "by").iter().filter_map(|v| v.as_str().map(OpaqueId::new)).collect(),
    })
}

fn banned_row(value: &Value) -> Option<BannedRow> {
    let anchor = OpaqueId::new(opt_string(value, "anchor")?);
    Some(BannedRow {
        anchor,
        display: opt_string(value, "display"),
        banned_at: time(value, "banned_at"),
        banned_by: value.get("banned_by").and_then(author),
    })
}

fn quota(value: &Value) -> Option<Quota> {
    value.is_object().then(|| Quota {
        limit: number(value, "limit"),
        remaining: number(value, "remaining"),
        first_day: flag(value, "first_day"),
        resets_at: time(value, "resets_at"),
    })
}

/// A group as `group.list` and `group.info` describe it.
pub fn summary(value: &Value) -> Option<MlsGroupSummary> {
    let group_id = opt_string(value, "group_id")?;
    let privacy_delay = match value.get("privacy_delay") {
        None | Some(Value::Null) => PrivacyDelay::None,
        Some(delay) => time(delay, "send_after").map_or(PrivacyDelay::Armed, PrivacyDelay::Waiting),
    };
    let quotas = value.get("quota").cloned().unwrap_or(Value::Null);
    Some(MlsGroupSummary {
        group_id,
        name: string(value, "name"),
        tier: small(value, "tier"),
        members: small(value, "members"),
        leaves: small(value, "leaves"),
        agents: small(value, "agents"),
        approval: flag(value, "approval"),
        my_role: role(str_of(value, "my_role").unwrap_or("member")),
        host_node: string(value, "host_node"),
        push: push(str_of(value, "push").unwrap_or("mentions_replies")),
        catch_up: value.get("catch_up").filter(|c| c.is_object()).map(|c| CatchUp {
            state: string(c, "state"),
            done: number(c, "done"),
            total: number(c, "total"),
        }),
        privacy_delay,
        quota_post: quotas.get("post").and_then(quota),
        quota_commit: quotas.get("commit").and_then(quota),
        last_log_seq: number(value, "last_log_seq"),
        warnings: array(value, "warnings")
            .iter()
            .map(|w| Warning {
                code: string(w, "code"),
                params: w.get("params").cloned().unwrap_or(Value::Null),
                cleared: flag(w, "cleared"),
            })
            .collect(),
        last_activity_at: time(value, "last_activity_at"),
        unread: small(value, "unread"),
        unread_mentions: small(value, "unread_mentions"),
        read_log_seq: number(value, "read_log_seq"),
        last_post: value.get("last_post").filter(|p| p.is_object()).map(|p| LastPost {
            log_seq: number(p, "log_seq"),
            kind: string(p, "kind"),
            author: p.get("author").and_then(author),
            snippet: opt_string(p, "snippet"),
            appended_at: time(p, "appended_at"),
        }),
        dissolved: str_of(value, "state") == Some("dissolved") || flag(value, "dissolved"),
        dissolved_at_log_seq: value.get("dissolved_at_log_seq").and_then(Value::as_u64),
        owner: opt_string(value, "owner").map(OpaqueId::new),
        closer_unverified: str_of(value, "closer_reason") == Some("closer_unverified")
            || flag(value, "closer_unverified"),
        avatar: value.get("avatar").and_then(avatar),
        pending_requests: value
            .get("pending_requests")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok()),
        head_commit_log_seq: value.get("head_commit_log_seq").and_then(Value::as_u64),
        roster_ready: value.get("roster_ready").and_then(Value::as_bool).unwrap_or(true),
        readiness: readiness(value),
    })
}

fn member(value: &Value) -> Option<MemberRow> {
    let devices = match value.get("devices") {
        Some(Value::Array(list)) => u32::try_from(list.len()).unwrap_or(u32::MAX),
        _ => small(value, "devices"),
    };
    Some(MemberRow {
        anchor: opt_string(value, "anchor")?,
        display: opt_string(value, "display"),
        role: role(str_of(value, "role").unwrap_or("member")),
        ai_flag: flag(value, "ai_flag"),
        devices,
        is_me: flag(value, "is_me"),
    })
}

/// An invite row or reply.
pub fn invite(value: &Value) -> Option<Invite> {
    Some(Invite {
        invite_id: opt_string(value, "invite_id")?,
        link: InviteLink::new(string(value, "link")),
        max_uses: small(value, "max_uses"),
        uses_left: value
            .get("uses_left")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok()),
        expires_at: time(value, "expires_at").unwrap_or_default(),
        revoked: flag(value, "revoked"),
    })
}

fn queue_reason(params: &Value) -> QueueReason {
    match str_of(params, "reason").unwrap_or_default() {
        "catching_up" => QueueReason::CatchingUp,
        "host_unreachable" => QueueReason::HostUnreachable,
        "fetching_tokens" => QueueReason::FetchingTokens,
        other => {
            unknown("queue reason", other);
            QueueReason::Unknown
        }
    }
}

/// The state of a send: `sent{log_seq}`, `queued{reason}`,
/// `delayed_privacy{send_after}`, `rate_limited{..}`, `failed`.
pub fn send_state(state: &str, params: &Value, log_seq: Option<u64>) -> SendState {
    match state {
        "sent" => params
            .get("log_seq")
            .and_then(Value::as_u64)
            .or(log_seq)
            .map_or(SendState::Queued(QueueReason::Unknown), |log_seq| SendState::Sent { log_seq }),
        "queued" | "pending" => SendState::Queued(queue_reason(params)),
        "delayed_privacy" => time(params, "send_after")
            .map_or(SendState::Queued(QueueReason::Unknown), |send_after| SendState::Delayed {
                send_after,
            }),
        "rate_limited" => SendState::NotSent(NotSentReason::from_code("rate_limited", params)),
        "failed" => SendState::NotSent(NotSentReason::Failed),
        other => {
            unknown("send state", other);
            SendState::Queued(QueueReason::Unknown)
        }
    }
}

fn post_kind(token: &str) -> PostKind {
    match token {
        "text" => PostKind::Text,
        "attachment" => PostKind::Attachment,
        "card" => PostKind::Card,
        "membership" => PostKind::Membership,
        "settings" => PostKind::Settings,
        "void" => PostKind::Void,
        "dissolved" => PostKind::Dissolved,
        other => {
            unknown("post kind", other);
            PostKind::Unknown(other.to_owned())
        }
    }
}

fn post_state(token: &str) -> PostState {
    match token {
        "sent" | "visible" => PostState::Sent,
        "pending" => PostState::Pending,
        "queued" => PostState::Queued,
        "delayed_privacy" => PostState::DelayedPrivacy,
        "rate_limited" => PostState::RateLimited,
        "failed" => PostState::Failed,
        "deleted" => PostState::Deleted,
        other => {
            unknown("post state", other);
            PostState::Unknown(other.to_owned())
        }
    }
}

fn membership_kind(token: &str) -> MembershipKind {
    match token {
        "joined" => MembershipKind::Joined,
        "left" => MembershipKind::Left,
        "removed" => MembershipKind::Removed,
        "banned" => MembershipKind::Banned,
        "unbanned" => MembershipKind::Unbanned,
        "role_changed" => MembershipKind::RoleChanged,
        "device_added" => MembershipKind::DeviceAdded,
        "device_removed" => MembershipKind::DeviceRemoved,
        other => {
            unknown("membership change", other);
            MembershipKind::Unknown(other.to_owned())
        }
    }
}

fn attachment_row(value: &Value) -> Option<MlsAttachment> {
    if !value.is_object() {
        return None;
    }
    let attachment_id = opt_string(value, "attachment_id").unwrap_or_default();
    let name = string(value, "name");
    let mime = string(value, "mime");
    if attachment_id.is_empty() && name.is_empty() && mime.is_empty() {
        return None;
    }
    let size = number(value, "size");
    let state = opt_string(value, "state").unwrap_or_else(|| "available".to_owned());
    let thumbnail = value.get("thumb").and_then(super::objects::thumbnail_from_wire);
    Some(MlsAttachment { attachment_id, name, mime, size, state, thumbnail })
}

/// A history row (also the body of a `post`, `membership` or `settings` event).
pub fn post(value: &Value) -> Option<Post> {
    let post_id = opt_string(value, "post_id")?;
    let kind = post_kind(str_of(value, "kind").unwrap_or("text"));
    let raw = value.get("body").cloned().unwrap_or(Value::Null);
    let by = || raw.get("by").and_then(author);
    let body = match &kind {
        PostKind::Text => PostBody::Text(raw.as_str().map(str::to_owned).unwrap_or_default()),
        PostKind::Attachment => {
            let attachments: Vec<MlsAttachment> =
                array(value, "attachments").iter().filter_map(attachment_row).collect();
            if attachments.is_empty() {
                PostBody::Opaque
            } else {
                PostBody::Attachment {
                    text: raw.as_str().map(str::to_owned).unwrap_or_default(),
                    attachments,
                }
            }
        }
        PostKind::Membership => PostBody::Membership {
            changes: array(&raw, "changes")
                .iter()
                .filter_map(|c| {
                    Some(MembershipChange {
                        kind: membership_kind(str_of(c, "change")?),
                        anchor: opt_string(c, "anchor")?,
                        display: opt_string(c, "display"),
                        ai_flag: flag(c, "ai_flag"),
                        role: str_of(c, "role").map(role),
                        is_me: flag(c, "is_me"),
                    })
                })
                .collect(),
            by: by(),
        },
        PostKind::Settings => PostBody::Settings {
            change: SettingsChange {
                name: opt_string(&raw, "name"),
                approval: raw.get("approval").and_then(Value::as_bool),
                avatar: raw.get("avatar").map(avatar),
            },
            by: by(),
        },
        PostKind::Void => PostBody::Void {
            voided_log_seq: raw.get("voided_log_seq").and_then(Value::as_u64),
            by: by(),
        },
        PostKind::Dissolved => PostBody::Dissolved {
            by: by(),
            closer_unverified: str_of(&raw, "closer_reason") == Some("closer_unverified")
                || flag(&raw, "closer_unverified"),
        },
        _ => PostBody::Opaque,
    };
    let (surface_ref, surface_id) = if kind == PostKind::Card {
        (
            opt_string(value, "surface_ref").filter(|s| !s.trim().is_empty()),
            opt_string(value, "surface_id").filter(|s| !s.trim().is_empty()),
        )
    } else {
        (None, None)
    };
    let state = post_state(str_of(value, "state").unwrap_or("sent"));
    let send = value.get("send").filter(|s| s.is_object()).map(|s| {
        send_state(
            str_of(s, "state").unwrap_or("queued"),
            s.get("params").unwrap_or(&Value::Null),
            None,
        )
    });
    Some(Post {
        log_seq: value.get("log_seq").and_then(Value::as_u64),
        post_id,
        author: value.get("author").and_then(author),
        appended_at: time(value, "appended_at"),
        kind,
        body,
        reply_to: opt_string(value, "reply_to"),
        mentions: array(value, "mentions")
            .iter()
            .filter_map(|m| m.as_str().map(str::to_owned))
            .collect(),
        state,
        send,
        revision: small(value, "revision"),
        edited_at: time(value, "edited_at"),
        reactions: array(value, "reactions").iter().filter_map(reaction).collect(),
        surface_ref,
        surface_id,
    })
}

fn pending_reason(token: &str) -> PendingReason {
    match token {
        "awaiting_admin" => PendingReason::AwaitingAdmin,
        "awaiting_member_online" => PendingReason::AwaitingMemberOnline,
        other => {
            unknown("pending reason", other);
            PendingReason::Unknown(other.to_owned())
        }
    }
}

/// A join refusal: the reason and its parameters.
pub fn join_refusal(reason: &str, params: &Value) -> JoinRefusal {
    match reason {
        "link_invalid" => JoinRefusal::LinkInvalid,
        "invite_expired" => JoinRefusal::InviteExpired { expired_at: time(params, "expired_at") },
        "invite_invalid" => JoinRefusal::InviteInvalid,
        "group_full" => JoinRefusal::GroupFull {
            leaf_cap: params
                .get("leaf_cap")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok()),
        },
        "queue_full" => JoinRefusal::QueueFull,
        "request_expired" => JoinRefusal::RequestExpired { expired_at: time(params, "expired_at") },
        "already_member" => JoinRefusal::AlreadyMember { group_id: opt_string(params, "group_id") },
        "rate_limited" => JoinRefusal::RateLimited {
            retry_after_s: params.get("retry_after_s").and_then(Value::as_u64),
        },
        "banned" => JoinRefusal::Banned,
        "declined" => JoinRefusal::Declined,
        other => {
            unknown("join refusal", other);
            JoinRefusal::Unknown(other.to_owned())
        }
    }
}

/// The outcome of a `group.join` reply.
pub fn join_outcome(reply: &Value) -> JoinOutcome {
    let state = str_of(reply, "state").or_else(|| str_of(reply, "result")).unwrap_or_default();
    match state {
        "joined" => JoinOutcome::Joined { group_id: string(reply, "group_id") },
        "pending" => JoinOutcome::Pending {
            request_id: string(reply, "request_id"),
            reason: pending_reason(str_of(reply, "reason").unwrap_or_default()),
            expires_at: time(reply, "expires_at"),
            group_id: opt_string(reply, "group_id"),
        },
        "refused" => JoinOutcome::Refused(join_refusal(
            str_of(reply, "reason").unwrap_or_default(),
            reply.get("params").unwrap_or(&Value::Null),
        )),
        other => {
            unknown("join state", other);
            JoinOutcome::Refused(JoinRefusal::Unknown(other.to_owned()))
        }
    }
}

fn join_record(value: &Value) -> Option<JoinRecord> {
    Some(JoinRecord {
        request_id: opt_string(value, "request_id")?,
        reason: pending_reason(str_of(value, "reason").unwrap_or_default()),
        expires_at: time(value, "expires_at"),
        group_id: opt_string(value, "group_id"),
        attempt: 0,
    })
}

/// A join request row (also the body of a `pending_join` event).
pub fn join_request(value: &Value) -> Option<JoinRequest> {
    Some(JoinRequest {
        request_id: OpaqueId::new(opt_string(value, "request_id")?),
        anchor: OpaqueId::new(opt_string(value, "anchor")?),
        display: opt_string(value, "display"),
        ai_flag: flag(value, "ai_flag"),
        requested_at: time(value, "requested_at"),
        expires_at: time(value, "expires_at"),
    })
}

/// A warning of a `group.event`: the code and its parameters. An unknown code
/// is logged by its token only.
fn warning_code(code: &str, params: &Value) -> WarningCode {
    let parsed = WarningCode::parse(code, params);
    if !parsed.is_known() {
        unknown("warning", code);
    }
    parsed
}

/// A `group.event` frame as the domain event it stands for, `None` for a
/// kind this build does not know.
pub fn group_event(frame: &Value) -> Option<DomainEvent> {
    let group_id = opt_string(frame, "group_id")?;
    let seq = number(frame, "seq");
    let log_seq = frame.get("log_seq").and_then(Value::as_u64);
    let row = frame.get("post").unwrap_or(frame);
    let kind = match str_of(frame, "kind")? {
        "post" => {
            let row = post(row)?;
            // A void row is the same row whichever way it arrives.
            if row.kind == PostKind::Void {
                GroupEventKind::Void(Box::new(row))
            } else {
                GroupEventKind::Post(Box::new(row))
            }
        }
        "membership" => {
            let mut row = post(row)?;
            row.kind = PostKind::Membership;
            GroupEventKind::Membership(Box::new(row))
        }
        "settings" => {
            let mut row = post(row)?;
            row.kind = PostKind::Settings;
            GroupEventKind::Settings(Box::new(row))
        }
        "post_state" => GroupEventKind::PostState {
            post_id: opt_string(frame, "post_id")?,
            state: send_state(
                str_of(frame, "state")?,
                frame.get("params").unwrap_or(&Value::Null),
                log_seq,
            ),
        },
        "post_deleted" => GroupEventKind::PostDeleted {
            post_id: opt_string(frame, "post_id")?,
            post_log_seq: frame.get("post_log_seq").and_then(Value::as_u64),
            log_seq,
        },
        "join_result" => {
            let params = frame.get("params").unwrap_or(&Value::Null);
            let result = match str_of(frame, "state") {
                Some("joined") => Ok(()),
                _ => {
                    Err(join_refusal(str_of(frame, "reason").unwrap_or("request_expired"), params))
                }
            };
            GroupEventKind::JoinResult {
                request_id: opt_string(frame, "request_id")?,
                group_id: group_id.clone(),
                result,
            }
        }
        "read" => GroupEventKind::Read {
            read_log_seq: number(frame, "read_log_seq"),
            unread: small(frame, "unread"),
            unread_mentions: small(frame, "unread_mentions"),
        },
        "pending_join" => {
            GroupEventKind::PendingJoin(Box::new(join_request(frame.get("body").unwrap_or(frame))?))
        }
        "catch_up" => {
            let body = frame.get("body").unwrap_or(frame);
            GroupEventKind::CatchUp {
                state: CatchUpState::parse(str_of(body, "state")?),
                done: number(body, "done"),
                total: number(body, "total"),
            }
        }
        "warning" => {
            let body = frame.get("body").unwrap_or(frame);
            GroupEventKind::Warning {
                code: warning_code(
                    str_of(body, "code")?,
                    body.get("params").unwrap_or(&Value::Null),
                ),
                cleared: flag(body, "cleared"),
            }
        }
        "void" => {
            // The same row a `post{kind: void}` makes.
            let raw = frame.get("body").unwrap_or(frame);
            let mut row = post(row).or_else(|| {
                let at = log_seq?;
                Some(Post {
                    log_seq,
                    post_id: format!("void-{at}"),
                    author: None,
                    appended_at: time(frame, "appended_at"),
                    kind: PostKind::Void,
                    body: PostBody::Opaque,
                    reply_to: None,
                    mentions: Vec::new(),
                    state: PostState::Sent,
                    send: None,
                    revision: 0,
                    edited_at: None,
                    reactions: Vec::new(),
                    surface_ref: None,
                    surface_id: None,
                })
            })?;
            row.kind = PostKind::Void;
            if !matches!(row.body, PostBody::Void { .. }) {
                row.body = PostBody::Void {
                    voided_log_seq: raw.get("voided_log_seq").and_then(Value::as_u64),
                    by: raw.get("by").and_then(author),
                };
            }
            if row.log_seq.is_none() {
                row.log_seq = log_seq;
            }
            GroupEventKind::Void(Box::new(row))
        }
        "post_edited" => {
            let body = frame.get("body").unwrap_or(frame);
            GroupEventKind::PostEdited {
                post_id: opt_string(body, "post_id").or_else(|| opt_string(frame, "post_id"))?,
                text: string(body, "text"),
                revision: small(body, "revision"),
                edited_at: time(body, "edited_at").or_else(|| time(frame, "appended_at")),
                log_seq,
            }
        }
        "reaction" => {
            let body = frame.get("body").unwrap_or(frame);
            let by_author = body.get("by").and_then(author);
            GroupEventKind::Reaction {
                post_id: opt_string(body, "post_id").or_else(|| opt_string(frame, "post_id"))?,
                token: opt_string(body, "token")?,
                remove: flag(body, "remove"),
                is_me: flag(body, "is_me") || by_author.as_ref().is_some_and(|a| a.is_me),
                by: by_author.map(|a| OpaqueId::new(a.anchor)),
                log_seq,
            }
        }
        "dissolved" => {
            let body = frame.get("body").unwrap_or(frame);
            GroupEventKind::Dissolved {
                dissolved_at_log_seq: body
                    .get("dissolved_at_log_seq")
                    .and_then(Value::as_u64)
                    .or(log_seq),
                by: body.get("by").and_then(author),
                closer_unverified: str_of(body, "closer_reason") == Some("closer_unverified")
                    || flag(body, "closer_unverified"),
            }
        }
        "mutation_refused" => {
            let body = frame.get("body").unwrap_or(frame);
            GroupEventKind::MutationRefused {
                post_id: opt_string(body, "post_id").or_else(|| opt_string(frame, "post_id"))?,
                operation_id: opt_string(body, "operation_id"),
                reason: opt_string(body, "reason").unwrap_or_else(|| "mutation_refused".to_owned()),
            }
        }
        // Anything else is skipped, without its payload.
        _ => return None,
    };
    Some(DomainEvent::MlsGroupEvent { seq, group_id, log_seq, kind })
}

/// What a finished call of an MLS group method says to the store.
pub fn outcome(method: &str, body: &Value, result: &Result<Value, BusError>) -> Vec<DomainEvent> {
    let group = || opt_string(body, "group_id");
    let failed = |error: &BusError| {
        let hint = retry_hint(error);
        DomainEvent::MlsFailed {
            method: method.to_owned(),
            group_id: group(),
            invite_id: opt_string(body, "invite_id"),
            code: error_code(error),
            retryable: hint.retryable,
            retry_after_s: hint.retry_after_s,
        }
    };
    let reply = match result {
        Ok(reply) => reply,
        Err(error) => {
            if method == methods::MLS_GROUP_MARK_READ {
                super::log_read_failure(
                    "group.mark_read",
                    "group",
                    str_of(body, "group_id").unwrap_or_default(),
                    error,
                );
            }
            return vec![error_outcome(method, body, error).unwrap_or_else(|| failed(error))];
        }
    };
    let event = match method {
        methods::MLS_GROUP_LIST => DomainEvent::MlsGroupsListed {
            rows: array(reply, "groups").iter().filter_map(summary).collect(),
            cursor: opt_string(reply, "cursor"),
            first_page: body.get("cursor").is_none_or(Value::is_null),
        },
        methods::MLS_GROUP_INFO => match summary(reply) {
            Some(summary) => DomainEvent::MlsGroupInfoRead {
                summary: Box::new(summary),
                issued: number(body, "issued"),
            },
            None => return Vec::new(),
        },
        methods::MLS_GROUP_CREATE => {
            match (opt_string(reply, "group_id"), reply.get("invite").and_then(invite)) {
                (Some(group_id), Some(invite)) => DomainEvent::MlsCreated {
                    group_id,
                    name: string(body, "name"),
                    approval: flag(body, "approval"),
                    invite,
                },
                _ => DomainEvent::MlsCreateFailed { code: "generic".to_owned() },
            }
        }
        methods::MLS_GROUP_INVITE_CREATE => match (group(), invite(reply)) {
            (Some(group_id), Some(invite)) => DomainEvent::MlsInviteCreated { group_id, invite },
            _ => return Vec::new(),
        },
        methods::MLS_GROUP_INVITE_LIST => DomainEvent::MlsInvitesListed {
            group_id: group().unwrap_or_default(),
            invites: array(reply, "invites").iter().filter_map(invite).collect(),
        },
        methods::MLS_GROUP_INVITE_REVOKE => DomainEvent::MlsInviteRevoked {
            group_id: group().unwrap_or_default(),
            invite_id: string(body, "invite_id"),
        },
        methods::MLS_GROUP_JOIN => DomainEvent::MlsJoinOutcome {
            attempt: number(body, "attempt"),
            outcome: join_outcome(reply),
        },
        methods::MLS_GROUP_JOIN_PENDING => DomainEvent::MlsJoinPendingListed {
            records: array(reply, "requests").iter().filter_map(join_record).collect(),
        },
        methods::MLS_GROUP_MEMBERS => DomainEvent::MlsMembersPage {
            group_id: group().unwrap_or_default(),
            rows: array(reply, "rows").iter().filter_map(member).collect(),
            cursor: opt_string(reply, "cursor"),
            failed: None,
        },
        methods::MLS_GROUP_HISTORY => {
            let direction = match (
                body.get("before_log_seq").and_then(Value::as_u64),
                body.get("after_log_seq").and_then(Value::as_u64),
            ) {
                (Some(ls), _) => HistoryDirection::Before(ls),
                (None, Some(ls)) => HistoryDirection::After(ls),
                (None, None) => HistoryDirection::Newest,
            };
            DomainEvent::MlsHistoryPage {
                group_id: group().unwrap_or_default(),
                direction,
                posts: array(reply, "posts").iter().filter_map(post).collect(),
                floor_log_seq: reply.get("floor_log_seq").and_then(Value::as_u64),
                last_log_seq: number(reply, "last_log_seq"),
                more: flag(reply, "more"),
            }
        }
        methods::MLS_GROUP_SEND => DomainEvent::MlsSendOutcome {
            group_id: group().unwrap_or_default(),
            local_id: string(body, "local_id"),
            post_id: opt_string(reply, "post_id"),
            state: send_state(
                str_of(reply, "state").unwrap_or_default(),
                reply.get("params").unwrap_or(&Value::Null),
                None,
            ),
        },
        methods::MLS_GROUP_MESSAGE_DELETE => DomainEvent::MlsDeleteOutcome {
            group_id: group().unwrap_or_default(),
            post_id: string(body, "post_id"),
            result: match str_of(reply, "state").unwrap_or_default() {
                "queued" => DeleteResult::Queued,
                "delayed_privacy" => DeleteResult::Delayed,
                _ => DeleteResult::Committed { log_seq: number(reply, "log_seq") },
            },
        },
        methods::MLS_GROUP_LEAVE => DomainEvent::MlsLeft {
            group_id: group().unwrap_or_default(),
            result: LeaveResult::Committed,
        },
        methods::MLS_GROUP_REFRESH => {
            let id = group().unwrap_or_default();
            if id.is_empty() {
                return array(reply, "groups")
                    .iter()
                    .filter_map(|g| {
                        Some(DomainEvent::MlsRefreshed {
                            group_id: opt_string(g, "group_id")?,
                            last_log_seq: number(g, "last_log_seq"),
                            readiness: readiness(g),
                        })
                    })
                    .collect();
            }
            let row =
                array(reply, "groups").iter().find(|g| str_of(g, "group_id") == Some(id.as_str()));
            let last = row.map_or(0, |g| number(g, "last_log_seq"));
            let row_readiness = row.and_then(readiness);
            DomainEvent::MlsRefreshed { group_id: id, last_log_seq: last, readiness: row_readiness }
        }
        methods::MLS_GROUP_MARK_READ => DomainEvent::MlsMarkedRead {
            group_id: group().unwrap_or_default(),
            read_log_seq: number(reply, "read_log_seq"),
            unread: small(reply, "unread"),
            unread_mentions: small(reply, "unread_mentions"),
        },
        methods::MLS_GROUP_REQUESTS_LIST => {
            requests_page(body, array(reply, "requests"), opt_string(reply, "cursor"), None)
        }
        methods::MLS_GROUP_REQUESTS_APPROVE
        | methods::MLS_GROUP_ROLE_SET
        | methods::MLS_GROUP_MEMBER_REMOVE
        | methods::MLS_GROUP_MEMBER_BAN
        | methods::MLS_GROUP_MEMBER_UNBAN
        | methods::MLS_GROUP_SETTINGS_SET
        | methods::MLS_GROUP_VOID
        | methods::MLS_GROUP_OWNER_TRANSFER
        | methods::MLS_GROUP_DISSOLVE => {
            let state = str_of(reply, "state");
            let result = match state {
                Some("pending") => AdminResult::Queued,
                Some("unchanged") => AdminResult::Unchanged,
                Some("voided") => AdminResult::Committed {
                    log_seq: reply.get("log_seq").and_then(Value::as_u64).unwrap_or(0),
                },
                Some("committed" | "applied" | "dissolved") | None => {
                    match reply.get("log_seq").and_then(Value::as_u64) {
                        Some(log_seq) => AdminResult::Committed { log_seq },
                        None if state == Some("applied") => AdminResult::Committed { log_seq: 0 },
                        None => AdminResult::Refused {
                            code: "generic".to_owned(),
                            retry_at: None,
                            head_log_seq: None,
                            retryable: false,
                            retry_after_s: None,
                        },
                    }
                }
                _ => AdminResult::Refused {
                    code: "generic".to_owned(),
                    retry_at: None,
                    head_log_seq: None,
                    retryable: false,
                    retry_after_s: None,
                },
            };
            return admin_event(method, body, result).into_iter().collect();
        }
        methods::MLS_GROUP_REQUESTS_DECLINE => DomainEvent::MlsDeclineOutcome {
            epoch: number(body, "epoch"),
            group_id: group().unwrap_or_default(),
            request_id: OpaqueId::new(string(body, "request_id")),
            result: if str_of(reply, "state").is_none_or(|s| s == "declined") {
                DeclineResult::Declined
            } else {
                DeclineResult::Refused { code: "generic".to_owned() }
            },
        },
        methods::MLS_GROUP_PUSH_SET => DomainEvent::MlsPushOutcome {
            epoch: number(body, "epoch"),
            group_id: group().unwrap_or_default(),
            result: PushResult::Set(push(
                str_of(reply, "push").or_else(|| str_of(body, "push")).unwrap_or_default(),
            )),
        },
        methods::MLS_GROUP_CATCH_UP => DomainEvent::MlsSkipOutcome {
            epoch: number(body, "epoch"),
            group_id: group().unwrap_or_default(),
            from_seq: number(body, "from_seq"),
            result: match str_of(reply, "state").unwrap_or_default() {
                "running" => SkipResult::Running {
                    done: number(reply, "done"),
                    total: number(reply, "total"),
                },
                _ => SkipResult::Rejoining,
            },
        },
        methods::MLS_GROUP_JOIN_CANCEL => DomainEvent::MlsJoinCancelled {
            request_id: OpaqueId::new(string(body, "request_id")),
            result: JoinCancelResult::Cancelled,
        },
        methods::MLS_GROUP_BANS_LIST => DomainEvent::MlsBansPage {
            group_id: group().unwrap_or_default(),
            rows: array(reply, "bans")
                .iter()
                .chain(array(reply, "rows").iter())
                .filter_map(banned_row)
                .collect(),
            cursor: opt_string(reply, "cursor"),
            failed: None,
        },
        methods::MLS_GROUP_AVATAR_GET => DomainEvent::MlsAvatarOutcome {
            group_id: group().unwrap_or_default(),
            result: AvatarResult::Path {
                avatar_id: opt_string(reply, "avatar_id"),
                path: opt_string(reply, "path"),
            },
        },
        methods::MLS_GROUP_AVATAR_SET => DomainEvent::MlsAvatarOutcome {
            group_id: group().unwrap_or_default(),
            result: AvatarResult::Set {
                log_seq: reply.get("log_seq").and_then(Value::as_u64),
                avatar: reply.get("avatar").and_then(avatar).or_else(|| avatar(reply)),
            },
        },
        methods::MLS_GROUP_AVATAR_CLEAR => DomainEvent::MlsAvatarOutcome {
            group_id: group().unwrap_or_default(),
            result: AvatarResult::Cleared { log_seq: reply.get("log_seq").and_then(Value::as_u64) },
        },
        methods::MLS_GROUP_MESSAGE_EDIT => DomainEvent::MlsEditOutcome {
            group_id: group().unwrap_or_default(),
            post_id: string(body, "post_id"),
            result: match str_of(reply, "state").unwrap_or_default() {
                "queued" => EditResult::Queued,
                "delayed_privacy" => EditResult::Delayed,
                _ => EditResult::Committed {
                    log_seq: number(reply, "log_seq"),
                    revision: small(reply, "revision"),
                    edited_at: time(reply, "edited_at"),
                },
            },
        },
        methods::MLS_GROUP_MESSAGE_REACT => DomainEvent::MlsReactOutcome {
            group_id: group().unwrap_or_default(),
            post_id: string(body, "post_id"),
            token: string(body, "token"),
            remove: flag(body, "remove"),
            result: match str_of(reply, "state").unwrap_or_default() {
                "queued" => ReactResult::Queued,
                "delayed_privacy" => ReactResult::Delayed,
                _ => ReactResult::Committed { log_seq: number(reply, "log_seq") },
            },
        },
        methods::AGENT_GROUP_JOIN => DomainEvent::AgentGroupOutcome {
            agent_id: string(body, "agent_id"),
            group_id: opt_string(reply, "group_id"),
            result: AgentGroupResult::Joined {
                group_id: opt_string(reply, "group_id"),
                pending: str_of(reply, "state") == Some("pending"),
                request_id: opt_string(reply, "request_id"),
            },
        },
        methods::AGENT_GROUP_LEAVE => DomainEvent::AgentGroupOutcome {
            agent_id: string(body, "agent_id"),
            group_id: group(),
            result: AgentGroupResult::Left,
        },
        _ => return Vec::new(),
    };
    vec![event]
}

/// The code a refusal shows: a code with its own text stays; any other is
/// logged by its token (nothing else) and read as generic.
fn typed_code(code: String) -> String {
    const OTHERS: [&str; 24] = [
        "void_not_head",
        "unavailable",
        "generic",
        "owner_must_transfer",
        "owner_device_unavailable",
        "owner_required",
        "operation_pending",
        "operation_conflict",
        "request_decided",
        "group_dissolved",
        "group_invite_forbidden",
        "agent_retired",
        "agent_unknown",
        "account_unavailable",
        "access_policy_invalid",
        "edit_conflict",
        "reaction_capacity",
        "avatar_too_large",
        "avatar_invalid_image",
        "settings_conflict",
        "not_ready",
        "policy_not_ready",
        "catch_up_running",
        "mutation_refused",
    ];
    if ERROR_CODES.contains(&code.as_str()) || OTHERS.contains(&code.as_str()) {
        code
    } else {
        unknown("error code", &code);
        "generic".to_owned()
    }
}

/// A page of join requests, or its failure; the page generation and the
/// first-page mark come back from the call.
fn requests_page(
    body: &Value,
    rows: &[Value],
    cursor: Option<String>,
    failed: Option<String>,
) -> DomainEvent {
    DomainEvent::MlsRequestsPage {
        group_id: string(body, "group_id"),
        page_gen: number(body, "page_gen"),
        first_page: body.get("cursor").is_none_or(Value::is_null),
        rows: rows.iter().filter_map(join_request).collect(),
        cursor,
        failed,
    }
}

/// The outcome event of an admin call: its kind and target are read from the
/// call body, and the epoch and the action id come back with it.
fn admin_event(method: &str, body: &Value, result: AdminResult) -> Option<DomainEvent> {
    let (kind, target) = ramflux_desktop_core::event::admin_of(method, body)?;
    Some(DomainEvent::MlsAdminOutcome {
        epoch: number(body, "epoch"),
        action_id: number(body, "action_id"),
        group_id: string(body, "group_id"),
        kind,
        target,
        result,
    })
}

/// The events of an error frame that have their own shape (a join that
/// failed, a send that was not sent, a page that failed, a refused leave or
/// delete, a refused create); `None` for a plain `MlsFailed`.
fn error_outcome(method: &str, body: &Value, error: &BusError) -> Option<DomainEvent> {
    let code = error_code(error);
    let group_id = opt_string(body, "group_id").unwrap_or_default();
    Some(match method {
        methods::MLS_GROUP_JOIN => DomainEvent::MlsJoinOutcome {
            attempt: number(body, "attempt"),
            outcome: JoinOutcome::Failed { code },
        },
        methods::MLS_GROUP_CREATE => DomainEvent::MlsCreateFailed { code },
        methods::MLS_GROUP_MEMBERS => DomainEvent::MlsMembersPage {
            group_id,
            rows: Vec::new(),
            cursor: None,
            failed: Some(code),
        },
        methods::MLS_GROUP_SEND => DomainEvent::MlsSendOutcome {
            group_id,
            local_id: string(body, "local_id"),
            post_id: None,
            state: SendState::NotSent(NotSentReason::from_code(&code, &error_details(error))),
        },
        methods::MLS_GROUP_MESSAGE_DELETE => DomainEvent::MlsDeleteOutcome {
            group_id,
            post_id: string(body, "post_id"),
            result: DeleteResult::Failed { code },
        },
        methods::MLS_GROUP_LEAVE => DomainEvent::MlsLeft {
            group_id,
            result: if matches!(code.as_str(), "owner_protected" | "owner_must_transfer") {
                LeaveResult::OwnerProtected
            } else {
                LeaveResult::Failed { code }
            },
        },
        methods::MLS_GROUP_REQUESTS_LIST => requests_page(body, &[], None, Some(typed_code(code))),
        methods::MLS_GROUP_REQUESTS_APPROVE
        | methods::MLS_GROUP_ROLE_SET
        | methods::MLS_GROUP_MEMBER_REMOVE
        | methods::MLS_GROUP_MEMBER_BAN
        | methods::MLS_GROUP_MEMBER_UNBAN
        | methods::MLS_GROUP_SETTINGS_SET
        | methods::MLS_GROUP_VOID
        | methods::MLS_GROUP_OWNER_TRANSFER
        | methods::MLS_GROUP_DISSOLVE => {
            let details = error_details(error);
            // `not_admin{required: owner}` has its own text.
            let code = if code == "not_admin" && str_of(&details, "required") == Some("owner") {
                "not_owner".to_owned()
            } else {
                typed_code(code)
            };
            let hint = retry_hint(error);
            let result = AdminResult::Refused {
                retry_at: if code == "paced" { time(&details, "retry_at") } else { None },
                head_log_seq: details.get("head_log_seq").and_then(Value::as_u64),
                retryable: hint.retryable,
                retry_after_s: hint.retry_after_s,
                code,
            };
            return admin_event(method, body, result);
        }
        methods::MLS_GROUP_REQUESTS_DECLINE => DomainEvent::MlsDeclineOutcome {
            epoch: number(body, "epoch"),
            group_id,
            request_id: OpaqueId::new(string(body, "request_id")),
            result: DeclineResult::Refused { code: typed_code(code) },
        },
        methods::MLS_GROUP_PUSH_SET => DomainEvent::MlsPushOutcome {
            epoch: number(body, "epoch"),
            group_id,
            result: PushResult::Refused { code: typed_code(code) },
        },
        methods::MLS_GROUP_CATCH_UP => DomainEvent::MlsSkipOutcome {
            epoch: number(body, "epoch"),
            group_id,
            from_seq: number(body, "from_seq"),
            result: SkipResult::Refused { code: typed_code(code) },
        },
        methods::MLS_GROUP_JOIN_CANCEL => DomainEvent::MlsJoinCancelled {
            request_id: OpaqueId::new(string(body, "request_id")),
            result: JoinCancelResult::Failed { code: typed_code(code) },
        },
        methods::MLS_GROUP_BANS_LIST => DomainEvent::MlsBansPage {
            group_id,
            rows: Vec::new(),
            cursor: None,
            failed: Some(typed_code(code)),
        },
        methods::MLS_GROUP_AVATAR_GET
        | methods::MLS_GROUP_AVATAR_SET
        | methods::MLS_GROUP_AVATAR_CLEAR => DomainEvent::MlsAvatarOutcome {
            group_id,
            result: AvatarResult::Failed { code: typed_code(code) },
        },
        methods::MLS_GROUP_MESSAGE_EDIT => {
            let details = error_details(error);
            let result = match code.as_str() {
                "edit_conflict" => EditResult::Conflict {
                    current_revision: details
                        .get("current_revision")
                        .and_then(Value::as_u64)
                        .and_then(|n| u32::try_from(n).ok()),
                },
                "delayed_privacy" => EditResult::Delayed,
                "queued" => EditResult::Queued,
                _ => EditResult::Failed { code: typed_code(code) },
            };
            DomainEvent::MlsEditOutcome { group_id, post_id: string(body, "post_id"), result }
        }
        methods::MLS_GROUP_MESSAGE_REACT => DomainEvent::MlsReactOutcome {
            group_id,
            post_id: string(body, "post_id"),
            token: string(body, "token"),
            remove: flag(body, "remove"),
            result: match code.as_str() {
                "delayed_privacy" => ReactResult::Delayed,
                "queued" => ReactResult::Queued,
                _ => ReactResult::Failed { code: typed_code(code) },
            },
        },
        methods::AGENT_GROUP_JOIN | methods::AGENT_GROUP_LEAVE => DomainEvent::AgentGroupOutcome {
            agent_id: string(body, "agent_id"),
            group_id: opt_string(body, "group_id"),
            result: AgentGroupResult::Failed { code: typed_code(code) },
        },
        _ => return None,
    })
}

/// The events of a refusal on a live source before the pin batch (W): the
/// call is not sent, and the typed unavailable outcome names what it was
/// for. The link and the text of the call are not carried.
pub fn unavailable(method: &str, body: &Value) -> DomainEvent {
    DomainEvent::MlsUnavailable {
        method: method.to_owned(),
        group_id: opt_string(body, "group_id"),
        attempt: body.get("attempt").and_then(Value::as_u64),
        local_id: opt_string(body, "local_id"),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_group_event_of_an_unknown_kind_is_dropped() {
        for kind in ["poll", "banana", "device_note"] {
            let frame = json!({ "seq": 1, "group_id": "g", "kind": kind, "secret": "x" });
            assert!(group_event(&frame).is_none(), "{kind}");
        }
    }

    #[test]
    fn a_join_reply_reads_every_state() {
        assert_eq!(
            join_outcome(&json!({ "state": "joined", "group_id": "g" })),
            JoinOutcome::Joined { group_id: "g".to_owned() }
        );
        assert!(matches!(
            join_outcome(&json!({ "state": "refused", "reason": "banana" })),
            JoinOutcome::Refused(JoinRefusal::Unknown(_))
        ));
        assert!(matches!(
            join_outcome(
                &json!({ "state": "pending", "request_id": "r", "reason": "awaiting_admin", "expires_at": 5 })
            ),
            JoinOutcome::Pending { .. }
        ));
    }

    #[test]
    fn bd16a383d_shapes_and_events_translate() {
        // Summary with dissolved, avatar, owner, closer_unverified, pending_requests, head_commit_log_seq.
        let s = summary(&json!({
            "group_id": "g-1",
            "name": "Team",
            "tier": 1000,
            "members": 5,
            "leaves": 0,
            "agents": 1,
            "approval": true,
            "my_role": "owner",
            "host_node": "n",
            "push": "none",
            "state": "dissolved",
            "dissolved_at_log_seq": 42,
            "owner": "anc-owner",
            "closer_reason": "closer_unverified",
            "avatar": { "avatar_id": "av-1", "updated_at": 1234 },
            "pending_requests": 3,
            "head_commit_log_seq": 41
        }))
        .expect("summary");
        assert!(s.dissolved);
        assert_eq!(s.dissolved_at_log_seq, Some(42));
        assert!(s.closer_unverified);
        assert_eq!(s.avatar.as_ref().map(|a| a.avatar_id.as_str()), Some("av-1"));
        assert_eq!(s.pending_requests, Some(3));
        assert_eq!(s.head_commit_log_seq, Some(41));

        // Member devices as string array.
        let m = member(&json!({
            "anchor": "anc-1",
            "role": "admin",
            "devices": ["d-1", "d-2", "d-3"]
        }))
        .expect("member");
        assert_eq!(m.devices, 3);

        // New group.event kinds: post_edited, reaction, dissolved.
        let edited = group_event(&json!({
            "seq": 10,
            "group_id": "g-1",
            "kind": "post_edited",
            "body": { "post_id": "p-1", "text": "v2", "revision": 1, "edited_at": 99 }
        }));
        assert!(matches!(
            edited,
            Some(DomainEvent::MlsGroupEvent {
                kind: GroupEventKind::PostEdited { revision: 1, .. },
                ..
            })
        ));
        let react = group_event(&json!({
            "seq": 11,
            "group_id": "g-1",
            "kind": "reaction",
            "body": { "post_id": "p-1", "token": "thumbs_up", "remove": false, "is_me": true }
        }));
        assert!(matches!(
            react,
            Some(DomainEvent::MlsGroupEvent {
                kind: GroupEventKind::Reaction { remove: false, is_me: true, .. },
                ..
            })
        ));
        let dissolved = group_event(&json!({
            "seq": 12,
            "group_id": "g-1",
            "kind": "dissolved",
            "log_seq": 50,
            "body": { "closer_reason": "closer_unverified" }
        }));
        assert!(matches!(
            dissolved,
            Some(DomainEvent::MlsGroupEvent {
                kind: GroupEventKind::Dissolved { closer_unverified: true, .. },
                ..
            })
        ));

        // Leave owner_must_transfer maps to OwnerProtected.
        let left = outcome(
            methods::MLS_GROUP_LEAVE,
            &json!({ "group_id": "g-1" }),
            &Err(BusError::daemon("owner_must_transfer", "transfer first")),
        );
        assert!(matches!(
            left.as_slice(),
            [DomainEvent::MlsLeft { result: LeaveResult::OwnerProtected, .. }]
        ));

        // Approve queued {state: "pending", log_seq: 0}.
        let approved = outcome(
            methods::MLS_GROUP_REQUESTS_APPROVE,
            &json!({ "group_id": "g-1", "request_id": "r-1", "epoch": 1, "action_id": 2 }),
            &Ok(json!({ "state": "pending", "log_seq": 0 })),
        );
        assert!(matches!(
            approved.as_slice(),
            [DomainEvent::MlsAdminOutcome { result: AdminResult::Queued, .. }]
        ));

        // All 7 op/deadline methods get 30s budget.
        let deadlines = crate::bus::deadline::Deadlines::standard();
        for op in [
            "group.join",
            "group.join.cancel",
            "group.requests.decline",
            "group.role.set",
            "group.owner.transfer",
            "group.dissolve",
            "agent.group.join",
        ] {
            assert_eq!(
                deadlines.budget(op),
                std::time::Duration::from_secs(30),
                "{op} must have 30s deadline"
            );
            assert!(
                crate::bus::idempotency::is_mutation(op),
                "{op} must carry a frame operation_id"
            );
        }
    }

    #[test]
    fn a690777a4_readiness_retry_hint_and_mutation_refused_translate() {
        // group.list / group.info readiness + roster_ready + nullable owner.
        let pending = summary(&json!({
            "group_id": "g-sync",
            "name": "Syncing",
            "state": "active",
            "owner": null,
            "roster_ready": false,
            "readiness": {
                "ready": false,
                "reasons": [
                    "snapshot_pending",
                    "catching_up",
                    "rejoin_pending",
                    "outbox_pending",
                    "owner_unknown"
                ]
            }
        }))
        .expect("summary");
        assert!(!pending.roster_ready);
        assert!(pending.owner.is_none());
        assert!(!pending.is_ready());
        let r = pending.readiness.as_ref().expect("readiness");
        assert!(!r.ready);
        assert_eq!(
            r.reasons,
            vec![
                "snapshot_pending",
                "catching_up",
                "rejoin_pending",
                "outbox_pending",
                "owner_unknown"
            ]
        );

        // group.refresh carries readiness too.
        let refreshed = outcome(
            methods::MLS_GROUP_REFRESH,
            &json!({ "group_id": "g-sync" }),
            &Ok(json!({
                "groups": [{
                    "group_id": "g-sync",
                    "last_log_seq": 12,
                    "new_posts": 0,
                    "readiness": { "ready": true, "reasons": [] }
                }]
            })),
        );
        assert!(matches!(
            refreshed.as_slice(),
            [DomainEvent::MlsRefreshed {
                group_id,
                last_log_seq: 12,
                readiness: Some(GroupReadiness { ready: true, reasons }),
            }] if group_id == "g-sync" && reasons.is_empty()
        ));

        // Retryable readiness refusals parse retryable + retry_after_s (never retry_after_ms).
        for code in ["not_ready", "policy_not_ready", "catch_up_running"] {
            let err = BusError::Daemon {
                code: code.to_owned(),
                message: "syncing".to_owned(),
                reason_code: None,
                retry_after_ms: Some(9_999),
                details: Some(Box::new(json!({
                    "details": { "detail": "syncing", "retryable": true, "retry_after_s": 2 }
                }))),
                cause: None,
                code_attempts: None,
            };
            let hint = retry_hint(&err);
            assert!(hint.retryable, "{code} must be retryable");
            assert_eq!(hint.retry_after_s, Some(2), "{code} must read retry_after_s");

            // MlsFailed carries retryable + retry_after_s.
            let failed = outcome(
                methods::MLS_GROUP_INFO,
                &json!({ "group_id": "g-sync" }),
                &Err(err.clone()),
            );
            assert!(matches!(
                failed.as_slice(),
                [DomainEvent::MlsFailed {
                    code: c,
                    retryable: true,
                    retry_after_s: Some(2),
                    ..
                }] if c == code
            ));

            // AdminResult::Refused preserves code + retryable + retry_after_s.
            let admin = outcome(
                methods::MLS_GROUP_SETTINGS_SET,
                &json!({ "group_id": "g-sync", "name": "X", "epoch": 1, "action_id": 3 }),
                &Err(err.clone()),
            );
            assert!(matches!(
                admin.as_slice(),
                [DomainEvent::MlsAdminOutcome {
                    result: AdminResult::Refused {
                        code: c,
                        retryable: true,
                        retry_after_s: Some(2),
                        ..
                    },
                    ..
                }] if c == code
            ));

            // Send refusal maps to NotSentReason::NotReady with retryable + retry_after_s.
            let send = outcome(
                methods::MLS_GROUP_SEND,
                &json!({ "group_id": "g-sync", "local_id": "l-1" }),
                &Err(err),
            );
            assert!(matches!(
                send.as_slice(),
                [DomainEvent::MlsSendOutcome {
                    state: SendState::NotSent(NotSentReason::NotReady {
                        retryable: true,
                        retry_after_s: Some(2),
                    }),
                    ..
                }]
            ));

            // Error with only retry_after_ms and no retry_after_s leaves retry_after_s as None.
            let ms_only = BusError::Daemon {
                code: code.to_owned(),
                message: "syncing".to_owned(),
                reason_code: None,
                retry_after_ms: Some(5_000),
                details: Some(Box::new(json!({ "retryable": true }))),
                cause: None,
                code_attempts: None,
            };
            assert_eq!(retry_hint(&ms_only).retry_after_s, None);
        }

        // group.event kind == "mutation_refused".
        let refused_event = group_event(&json!({
            "seq": 20,
            "group_id": "g-sync",
            "kind": "mutation_refused",
            "body": {
                "post_id": "p-9",
                "operation_id": "op-123",
                "reason": "edit_conflict"
            }
        }));
        assert!(matches!(
            refused_event,
            Some(DomainEvent::MlsGroupEvent {
                seq: 20,
                group_id,
                kind: GroupEventKind::MutationRefused { post_id, operation_id, reason },
                ..
            }) if group_id == "g-sync"
                && post_id == "p-9"
                && operation_id.as_deref() == Some("op-123")
                && reason == "edit_conflict"
        ));

        // group.message.edit and group.message.react accept state == "queued".
        let edit_queued = outcome(
            methods::MLS_GROUP_MESSAGE_EDIT,
            &json!({ "group_id": "g-sync", "post_id": "p-9" }),
            &Ok(
                json!({ "post_id": "p-9", "state": "queued", "params": { "reason": "catching_up" } }),
            ),
        );
        assert!(matches!(
            edit_queued.as_slice(),
            [DomainEvent::MlsEditOutcome { result: EditResult::Queued, .. }]
        ));
        let react_queued = outcome(
            methods::MLS_GROUP_MESSAGE_REACT,
            &json!({ "group_id": "g-sync", "post_id": "p-9", "token": "thumbs_up", "remove": false }),
            &Ok(
                json!({ "post_id": "p-9", "state": "queued", "params": { "reason": "catching_up" } }),
            ),
        );
        assert!(matches!(
            react_queued.as_slice(),
            [DomainEvent::MlsReactOutcome { result: ReactResult::Queued, .. }]
        ));
    }

    #[test]
    fn agent_group_refusals_preserve_core_typed_codes() {
        for code in [
            "owner_required",
            "group_invite_forbidden",
            "agent_retired",
            "agent_unknown",
            "account_unavailable",
            "access_policy_invalid",
        ] {
            let err = BusError::Daemon {
                retry_after_ms: None,
                code: code.to_owned(),
                message: code.to_owned(),
                reason_code: Some(code.to_owned()),
                details: None,
                cause: None,
                code_attempts: None,
            };
            let events = outcome(
                methods::AGENT_GROUP_JOIN,
                &json!({ "agent_id": "acct-agent-1" }),
                &Err(err),
            );
            assert!(
                matches!(
                    events.as_slice(),
                    [DomainEvent::AgentGroupOutcome {
                        agent_id,
                        group_id: None,
                        result: AgentGroupResult::Failed { code: got },
                    }] if agent_id == "acct-agent-1" && got == code
                ),
                "typed refusal {code} must not collapse to generic: {events:?}"
            );
        }
    }

    #[test]
    fn post_state_maps_visible_to_sent_and_preserves_unknown_tokens() {
        let visible_post = post(&json!({
            "log_seq": 7,
            "post_id": "p-visible",
            "kind": "text",
            "state": "visible",
            "body": "hello group",
        }))
        .expect("visible post");
        assert_eq!(visible_post.state, PostState::Sent);

        let sent_post = post(&json!({
            "log_seq": 8,
            "post_id": "p-sent",
            "kind": "text",
            "state": "sent",
            "body": "hello sent",
        }))
        .expect("sent post");
        assert_eq!(sent_post.state, PostState::Sent);

        // Negative control: unrecognized tokens still translate to Unknown.
        let unknown_post = post(&json!({
            "log_seq": 9,
            "post_id": "p-unknown",
            "kind": "text",
            "state": "future_state_token",
            "body": "hello unknown",
        }))
        .expect("unknown post");
        assert_eq!(unknown_post.state, PostState::Unknown("future_state_token".to_owned()));
    }

    #[test]
    fn non_positive_timestamps_map_to_none_so_empty_groups_never_show_unix_epoch() {
        let zero = summary(&json!({
            "group_id": "g-empty",
            "name": "Empty Group",
            "last_activity_at": 0,
            "last_post": {
                "log_seq": 0,
                "kind": "text",
                "appended_at": 0
            }
        }))
        .expect("summary with 0");
        assert_eq!(zero.last_activity_at, None, "0 timestamp must map to None");
        assert_eq!(zero.last_post.as_ref().and_then(|p| p.appended_at), None);

        let negative = summary(&json!({
            "group_id": "g-neg",
            "name": "Negative",
            "last_activity_at": -42
        }))
        .expect("summary with negative");
        assert_eq!(negative.last_activity_at, None, "negative timestamp must map to None");

        // Positive control: real positive unix ms timestamp still translates.
        let active = summary(&json!({
            "group_id": "g-active",
            "name": "Active",
            "last_activity_at": 1_766_500_000_000_i64
        }))
        .expect("summary with positive");
        assert_eq!(active.last_activity_at, Some(Timestamp(1_766_500_000_000)));
    }

    #[test]
    fn attachment_post_parses_video_attachments_and_empty_falls_back_opaque() {
        let video_post = post(&json!({
            "log_seq": 12,
            "post_id": "p-vid-1",
            "kind": "attachment",
            "state": "visible",
            "body": "check this clip",
            "author": { "anchor": "anc-alice", "display": "Alice", "ai_flag": false, "is_me": false },
            "attachments": [{
                "attachment_id": "att-1",
                "name": "clip.mp4",
                "mime": "video/mp4",
                "size": 4096,
                "state": "available"
            }]
        }))
        .expect("attachment post");
        assert_eq!(video_post.kind, PostKind::Attachment);
        match &video_post.body {
            PostBody::Attachment { text, attachments } => {
                assert_eq!(text, "check this clip");
                assert_eq!(attachments.len(), 1);
                assert_eq!(attachments[0].name, "clip.mp4");
                assert_eq!(attachments[0].mime, "video/mp4");
                assert_eq!(attachments[0].size, 4096);
                assert_eq!(attachments[0].state, "available");
            }
            other => panic!("expected PostBody::Attachment, got {other:?}"),
        }

        // Negative control: attachment post without valid attachment rows stays Opaque.
        let opaque = post(&json!({
            "log_seq": 13,
            "post_id": "p-empty-att",
            "kind": "attachment",
            "state": "visible",
            "body": "",
            "attachments": []
        }))
        .expect("opaque attachment post");
        assert_eq!(opaque.body, PostBody::Opaque);
    }

    #[test]
    fn mark_read_failure_logs_diagnostic_warning_and_success_stays_quiet() {
        let body = json!({ "group_id": "g-cap-256", "log_seq": 9 });
        let cursor = app_log::capture_cursor();
        let failed = outcome(
            methods::MLS_GROUP_MARK_READ,
            &body,
            &Err(BusError::Daemon {
                retry_after_ms: None,
                code: "Internal".to_owned(),
                message: "own-device retry capacity exceeded".to_owned(),
                reason_code: Some("retry_capacity_exceeded".to_owned()),
                details: None,
                cause: None,
                code_attempts: None,
            }),
        );
        assert!(matches!(
            failed.as_slice(),
            [DomainEvent::MlsFailed { method, group_id, code, .. }]
                if method == methods::MLS_GROUP_MARK_READ
                    && group_id.as_deref() == Some("g-cap-256")
                    && code == "retry_capacity_exceeded"
        ));
        let lines = app_log::captured_since(cursor);
        assert!(
            lines.iter().any(|l| {
                l.contains(" WARN ")
                    && l.contains("group.mark_read failed:")
                    && l.contains("group=g-cap-256")
                    && l.contains("err=Internal")
                    && l.contains("reason=retry_capacity_exceeded")
                    && l.contains("own-device retry capacity exceeded")
            }),
            "expected group.mark_read diagnostic warning in app_log, got: {lines:?}"
        );

        // Long opaque group ids are compacted so app_log::redact preserves them,
        // while embedded secrets in daemon detail are still redacted.
        let long_cursor = app_log::capture_cursor();
        let _ = outcome(
            methods::MLS_GROUP_MARK_READ,
            &json!({ "group_id": "a1b2c3d4e5f60718293a4b5c6d7e8f90", "log_seq": 10 }),
            &Err(BusError::daemon(
                "InternalError",
                "token=secretvalue123 own-device retry capacity exceeded",
            )),
        );
        let long_lines = app_log::captured_since(long_cursor);
        assert!(
            long_lines.iter().any(|l| {
                l.contains("group=a1b2c3d4e5f6..")
                    && l.contains("err=InternalError")
                    && l.contains("token=[redacted]")
                    && !l.contains("secretvalue123")
            }),
            "expected compacted group id and redacted secret, got: {long_lines:?}"
        );

        // Timeout emits err=Timeout.
        let timeout_cursor = app_log::capture_cursor();
        let _ = outcome(methods::MLS_GROUP_MARK_READ, &body, &Err(BusError::Timeout));
        let timeout_lines = app_log::captured_since(timeout_cursor);
        assert!(
            timeout_lines.iter().any(|l| {
                l.contains("group.mark_read failed:")
                    && l.contains("group=g-cap-256")
                    && l.contains("err=Timeout")
            }),
            "expected Timeout warning, got: {timeout_lines:?}"
        );

        // Negative control: succeeded group.mark_read emits MlsMarkedRead and zero warnings.
        let ok_cursor = app_log::capture_cursor();
        let ok_events = outcome(
            methods::MLS_GROUP_MARK_READ,
            &body,
            &Ok(json!({ "read_log_seq": 9, "unread": 0, "unread_mentions": 0 })),
        );
        assert_eq!(
            ok_events,
            vec![DomainEvent::MlsMarkedRead {
                group_id: "g-cap-256".to_owned(),
                read_log_seq: 9,
                unread: 0,
                unread_mentions: 0,
            }]
        );
        let ok_lines = app_log::captured_since(ok_cursor);
        assert!(
            !ok_lines.iter().any(|l| l.contains("group.mark_read") && l.contains("g-cap-256")),
            "negative control: succeeded group.mark_read must not emit failure warning: {ok_lines:?}"
        );
    }
}
