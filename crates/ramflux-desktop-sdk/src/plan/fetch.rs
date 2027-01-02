// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Reads: every daemon list or status the source pulls, as a request.
//!
//! The client directories and the lists that accept paging are read a page
//! at a time ([`Paged`]): the first page without a cursor, each next page
//! with the cursor the previous one returned, until the daemon returns none.
//! The daemon bounds each page by its response budget, so a page may hold
//! fewer rows than asked for and still have a next one.

use ramflux_desktop_core::{AccountId, ContextId};
use serde_json::json;

use crate::bus::BusRequest;

/// Rows asked for per page (the daemon's maximum).
pub const PAGE_LIMIT: u32 = 100;

/// Rows asked for per `group.history` page (the daemon rejects above 200).
pub const GROUP_PAGE_LIMIT: u32 = 100;

/// Whether `value` is a canonical unpadded base64url-encoded 32-byte custody
/// commitment accepted by `contact.verification.status`.
pub(crate) fn is_valid_commitment(value: &str) -> bool {
    ramflux_protocol::decode_base64url(value)
        .is_ok_and(|bytes| bytes.len() == 32 && ramflux_protocol::encode_base64url(&bytes) == value)
}

/// A paged list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Paged {
    /// `identity.directory`.
    Identities,
    /// `conversation.directory`.
    Conversations,
    /// `group.list`.
    Groups,
    /// `mcp.approval.list`.
    Approvals,
    /// `mcp.server.list`.
    McpServers,
}

impl Paged {
    /// The `sdk_api` label, daemon method and the response field holding the rows.
    pub const fn method(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Identities => ("contact", "identity.directory", "identities"),
            Self::Conversations => ("message", "conversation.directory", "conversations"),
            Self::Groups => ("group", "group.list", "groups"),
            Self::Approvals => ("mcp", "mcp.approval.list", "approvals"),
            Self::McpServers => ("mcp", "mcp.server.list", "server_details"),
        }
    }
}

/// One read of daemon state.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Fetch {
    /// `daemon.status`.
    DaemonStatus,
    /// `daemon.status` read for the schema gate of one connection epoch: the
    /// answer is never translated, and an answer of another epoch is ignored.
    SchemaStatus(u64),
    /// `node.list`.
    NodeList,
    /// `account.list`.
    AccountList,
    /// `account.list` asked as one account (the request names it), read
    /// only for that account's display name: the daemon names an account its
    /// app lock holds closed only to a request that names it.
    AccountName(AccountId),
    /// `account.status` of one account.
    AccountStatus(AccountId),
    /// `account.app_lock.state` of one account: its lock policy and state.
    AppLock(AccountId),
    /// `device.list`.
    DeviceList,
    /// One page of a paged list; `None` asks for the first page.
    Page(Paged, Option<String>),
    /// `contact.list`.
    ContactList,
    /// `grant.list`.
    Grants,
    /// `grant.list_standing_approvals`.
    StandingApprovals,
    /// `mcp.tool.list`.
    McpTools,
    /// `message.read` (the read model's newest page) of one conversation,
    /// direct or group.
    Messages(ContextId),
    /// `message.read` of the page older than `before` (the `next_before`
    /// event identity of the last page, as JSON text).
    MessagesBefore(ContextId, String),
    /// `message.read` of the rows changed after journal sequence `after`.
    MessageChanges(ContextId, u64),
    /// `conversation.send.pending`: unfinished prepare sends on reconnect/unlock.
    PendingSends,
    /// `conversation.send.status`: read-only reconciliation of one pending send.
    SendStatus(String),
    /// `surface.list` of one conversation; `None` asks for the first page.
    Surfaces(ContextId, Option<String>),
    /// `surface.get` of one surface, by the daemon's scoped `surface_ref`.
    Surface(String),
    /// `task.list` of one conversation; `None` asks for the first page.
    Tasks(ContextId, Option<String>),
    /// `task.get` of one task: its conversation and the daemon's task id.
    Task(ContextId, String),
    /// `contact.requests.list`: the pending contact requests and the
    /// account's request setting. Its answer also tells whether the daemon
    /// has contact requests (CONTACT-02).
    ContactRequests,
    /// `call.list`: the account's ringing and active calls and recent call
    /// records. Its answer also tells whether the daemon has the call API.
    Calls,
    /// `account.backup.jobs`: the account's backup and restore jobs (running
    /// and recent). Its answer also tells whether the daemon has the full
    /// backup API.
    BackupJobs,
    /// `group.history` of one MLS group (its newest page): the context of
    /// a group is named by its group id.
    GroupHistory(ContextId),
    /// `group.history` of the page older than log position `before`.
    GroupHistoryBefore(ContextId, u64),
    /// `group.avatar.get` of one MLS group, by its `group_id`.
    GroupAvatar(String),
    /// `username.status`: this account's username, or why the directory
    /// cannot be used.
    /// A claim's own operation id asks for that operation's state; `None`
    /// reads the current one.
    UsernameStatus(Option<String>),
    /// `account.reach.get`: this account's open-account messaging reach mode and revision.
    AccountReach,
    /// `call.settings.get`: this account's call relay-only ICE policy (`always_relay`).
    CallSettings,
    /// `profile.avatar.get {include_bytes: true}`: this account's own avatar.
    OwnAvatar,
    /// `agent.list`: the first page of the account's named agents.
    AgentList,
    /// `agent.list` from a page's `next` cursor: the rest of the roster.
    AgentListPage(String),
    /// `agent.approval.list`: the approvals of agents waiting for an answer.
    AgentApprovals,
    /// `agent.job.list` of one agent, by its anchor.
    AgentJobs(String),
    /// `agent.operation.get` of one creation request this desktop started.
    AgentOperation(String),
    /// `agent.catalog`: the PRX catalog of models, tools and reserved names.
    AgentCatalog,
    /// `agent.get` of one agent, by its anchor: its configuration with the
    /// revision a change must be sent with.
    AgentGet(String),
    /// `aura.host.manage {action: "status"}`: local Aura voice runtime status.
    AuraRuntimeStatus,
    /// `contact.verification.status` of one contact: the participant it
    /// answers for and the identifier the SDK knows the contact by.
    IdentityStatus {
        /// The participant (principal) id.
        participant: String,
        /// The `contact` identifier sent.
        contact: String,
    },
    /// `conversation.security` of one direct conversation.
    ConversationSecurity(ContextId),
}

impl Fetch {
    /// The first page of `paged`.
    pub const fn first(paged: Paged) -> Self {
        Self::Page(paged, None)
    }

    /// The request; `account` is the scope's account (`None` for the daemon).
    pub fn request(&self, account: Option<&str>) -> BusRequest {
        let empty = json!({});
        match self {
            Self::DaemonStatus | Self::SchemaStatus(_) => {
                BusRequest::new(None, "daemon", "daemon.status", empty)
            }
            Self::NodeList => BusRequest::new(None, "node", "node.list", empty),
            Self::AccountList => BusRequest::new(None, "account", "account.list", empty),
            Self::AccountName(id) => {
                BusRequest::new(Some(id.as_str()), "account", "account.list", empty)
            }
            Self::AccountStatus(id) => {
                BusRequest::new(Some(id.as_str()), "account", "account.status", empty)
            }
            Self::AppLock(id) => {
                BusRequest::new(Some(id.as_str()), "account", "account.app_lock.state", empty)
            }
            Self::DeviceList => BusRequest::new(account, "device", "device.list", empty),
            Self::Page(paged, cursor) => {
                let (api, method, _) = paged.method();
                BusRequest::new(
                    account,
                    api,
                    method,
                    json!({ "limit": PAGE_LIMIT, "cursor": cursor }),
                )
            }
            Self::ContactList => BusRequest::new(account, "contact", "contact.list", empty),
            Self::Grants => BusRequest::new(account, "grant", "grant.list", empty),
            Self::StandingApprovals => {
                BusRequest::new(account, "grant", "grant.list_standing_approvals", empty)
            }
            Self::McpTools => BusRequest::new(account, "mcp", "mcp.tool.list", empty),
            Self::Calls => BusRequest::new(account, "call", "call.list", empty),
            Self::ContactRequests => {
                BusRequest::new(account, "contact", "contact.requests.list", empty)
            }
            Self::BackupJobs => BusRequest::new(account, "account", "account.backup.jobs", empty),
            Self::GroupHistory(group) => {
                let group_id =
                    ramflux_desktop_core::mls_group::group_of(group).unwrap_or(group.as_str());
                BusRequest::new(
                    account,
                    "group",
                    "group.history",
                    json!({ "group_id": group_id, "limit": GROUP_PAGE_LIMIT }),
                )
            }
            Self::GroupHistoryBefore(group, before) => {
                let group_id =
                    ramflux_desktop_core::mls_group::group_of(group).unwrap_or(group.as_str());
                BusRequest::new(
                    account,
                    "group",
                    "group.history",
                    json!({ "group_id": group_id, "before_log_seq": before, "limit": GROUP_PAGE_LIMIT }),
                )
            }
            Self::GroupAvatar(group_id) => BusRequest::new(
                account,
                "group",
                "group.avatar.get",
                json!({ "group_id": group_id }),
            ),
            Self::AgentList => BusRequest::new(
                account,
                "agent",
                "agent.list",
                json!({ "cursor": null, "limit": PAGE_LIMIT }),
            ),
            Self::AgentListPage(cursor) => BusRequest::new(
                account,
                "agent",
                "agent.list",
                json!({ "cursor": cursor, "limit": PAGE_LIMIT }),
            ),
            Self::AgentApprovals => BusRequest::new(account, "agent", "agent.approval.list", empty),
            Self::AgentJobs(anchor) => BusRequest::new(
                account,
                "agent",
                "agent.job.list",
                json!({ "agent": super::agents::prx_name(anchor).unwrap_or_default() }),
            ),
            Self::AgentCatalog => BusRequest::new(account, "agent", "agent.catalog", json!({})),
            Self::AgentGet(anchor) => {
                BusRequest::new(account, "agent", "agent.get", json!({ "agent_anchor": anchor }))
            }
            Self::AuraRuntimeStatus => {
                BusRequest::new(None, "aura", "aura.host.manage", json!({ "action": "status" }))
            }
            Self::AgentOperation(request_id) => BusRequest::new(
                account,
                "agent",
                "agent.operation.get",
                json!({ "operation_id": request_id }),
            ),
            Self::UsernameStatus(operation_id) => BusRequest::new(
                account,
                "username",
                "username.status",
                json!({ "operation_id": operation_id }),
            ),
            Self::AccountReach => BusRequest::new(account, "account", "account.reach.get", empty),
            Self::CallSettings => BusRequest::new(account, "call", "call.settings.get", empty),
            Self::OwnAvatar => BusRequest::new(
                account,
                "profile",
                "profile.avatar.get",
                json!({ "include_bytes": true }),
            ),
            Self::Messages(context) => BusRequest::new(
                account,
                "message",
                "message.read",
                json!({ "conversation_id": context, "read_model": true, "limit": PAGE_LIMIT }),
            ),
            Self::MessagesBefore(context, before) => BusRequest::new(
                account,
                "message",
                "message.read",
                json!({
                    "conversation_id": context,
                    "read_model": true,
                    "limit": PAGE_LIMIT,
                    "before_order_key": serde_json::from_str::<serde_json::Value>(before)
                        .unwrap_or_default(),
                }),
            ),
            Self::MessageChanges(context, after) => BusRequest::new(
                account,
                "message",
                "message.read",
                json!({ "conversation_id": context, "after_sequence": after, "limit": PAGE_LIMIT }),
            ),
            Self::PendingSends => {
                BusRequest::new(account, "message", "conversation.send.pending", json!({}))
            }
            Self::SendStatus(operation_id) => BusRequest::new(
                account,
                "message",
                "conversation.send.status",
                json!({ "operation_id": operation_id }),
            ),
            Self::Surfaces(context, cursor) => BusRequest::new(
                account,
                "surface",
                "surface.list",
                json!({
                    "conversation_id": context,
                    "limit": PAGE_LIMIT,
                    "cursor": cursor.as_deref().unwrap_or_default(),
                }),
            ),
            Self::Surface(reference) => BusRequest::new(
                account,
                "surface",
                "surface.get",
                json!({ "surface_ref": reference }),
            ),
            Self::Tasks(context, cursor) => BusRequest::new(
                account,
                "task",
                "task.list",
                json!({ "conversation_id": context, "limit": PAGE_LIMIT, "cursor": cursor }),
            ),
            Self::IdentityStatus { contact, .. } => BusRequest::new(
                account,
                "contact",
                "contact.verification.status",
                json!({ "contact_identity_commitment": contact }),
            ),
            Self::ConversationSecurity(context) => BusRequest::new(
                account,
                "conversation",
                "conversation.security",
                json!({ "conversation_id": context }),
            ),
            Self::Task(context, task) => BusRequest::new(
                account,
                "task",
                "task.get",
                json!({ "conversation_id": context, "task_id": task }),
            ),
        }
    }

    /// The reads of the daemon scope's snapshot, in translation order.
    pub fn daemon_snapshot() -> Vec<Self> {
        vec![Self::DaemonStatus, Self::NodeList, Self::AccountList]
    }

    /// Priority 1 (first-screen critical path) account snapshot reads in
    /// translation order: `Identities` before `Groups` and `Conversations` so
    /// chat list, active conversation, agents, and pending sends render before
    /// secondary account lists.
    pub fn account_snapshot_primary(account: &AccountId) -> Vec<Self> {
        vec![
            Self::DaemonStatus,
            Self::AccountStatus(account.clone()),
            Self::first(Paged::Identities),
            Self::first(Paged::Groups),
            Self::first(Paged::Conversations),
            Self::AgentList,
            Self::AgentApprovals,
            Self::PendingSends,
        ]
    }

    /// Priority 2 (deferred secondary wave) account snapshot reads dispatched
    /// concurrently immediately after Priority 1 finishes so full account
    /// state converges without stalling the first screen.
    pub fn account_snapshot_secondary() -> Vec<Self> {
        vec![
            Self::ContactList,
            Self::ContactRequests,
            Self::NodeList,
            Self::DeviceList,
            Self::first(Paged::Approvals),
            Self::Grants,
            Self::StandingApprovals,
            Self::McpTools,
            Self::first(Paged::McpServers),
            Self::UsernameStatus(None),
            Self::AccountReach,
            Self::CallSettings,
        ]
    }

    /// The reads of an account's snapshot, in priority and translation order:
    /// Priority 1 critical reads (identities before conversations and groups)
    /// followed by Priority 2 deferred secondary reads.
    pub fn account_snapshot(account: &AccountId) -> Vec<Self> {
        let mut reads = Self::account_snapshot_primary(account);
        reads.extend(Self::account_snapshot_secondary());
        reads
    }
}
