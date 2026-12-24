// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! MCP approvals, grants and standing approvals.
//!
//! A desktop grant id is the daemon's approval id: a pending approval is a
//! pending grant, and the daemon's grant record that an approval produces is
//! the same desktop grant, approved (its daemon grant id is kept for
//! revocation). An approval that names the conversation it came from is
//! also shown there (see `interventions`). A task step that waits on the
//! grant an approval requests (`details.requested_grant_id`) is decided
//! through that approval (see `tasks`). Pending approvals are read from
//! `mcp.approval.list` and from `grant.list` `approvals` (where a task
//! assignee's remote approval to this requester is listed).

use ramflux_desktop_core::{
    DomainEvent, Grant, GrantId, GrantState, Risk, StandingApproval, StandingApprovalId, Timestamp,
};
use serde_json::Value;

use super::{Translator, list, seconds, text};

fn risk(value: &Value) -> Risk {
    match value.as_str() {
        Some("critical") => Risk::Critical,
        Some("high") => Risk::High,
        Some("medium") => Risk::Medium,
        _ => Risk::Low,
    }
}

/// Maximum characters kept for an unwrapped PRX bridge pending tool label.
const MAX_PENDING_TOOL_CHARS: usize = 64;

fn sanitize_tool_name(raw: &str) -> Option<String> {
    let mut clean = String::new();
    let mut prev_space = false;
    for c in raw.chars() {
        let bidi = matches!(
            c,
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}'
        );
        if c.is_control() || bidi {
            continue;
        }
        if c.is_whitespace() {
            if !clean.is_empty() && !prev_space {
                clean.push(' ');
                prev_space = true;
            }
        } else {
            clean.push(c);
            prev_space = false;
        }
    }
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().count() > MAX_PENDING_TOOL_CHARS {
        let cut: String = trimmed.chars().take(MAX_PENDING_TOOL_CHARS - 1).collect();
        Some(format!("{cut}\u{2026}"))
    } else {
        Some(trimmed.to_owned())
    }
}

fn pending_tool_in_args(args: &Value) -> Option<String> {
    let parsed;
    let obj = match args {
        Value::Object(_) => args,
        Value::String(raw) if raw.len() <= 16_384 => {
            parsed = serde_json::from_str::<Value>(raw).ok()?;
            &parsed
        }
        _ => return None,
    };
    obj.get("pending_tool").and_then(Value::as_str).and_then(sanitize_tool_name).or_else(|| {
        obj.get("arguments_summary")
            .and_then(|s| s.get("pending_tool"))
            .and_then(Value::as_str)
            .and_then(sanitize_tool_name)
    })
}

fn unwrap_prx_pending_tool(record: &Value) -> Option<String> {
    pending_tool_in_args(&record["details"]["arguments"])
        .or_else(|| pending_tool_in_args(&record["details"]["arguments_summary"]))
        .or_else(|| pending_tool_in_args(&record["arguments"]))
        .or_else(|| {
            record["details"]["arguments_summary"]["pending_tool"]
                .as_str()
                .and_then(sanitize_tool_name)
        })
        .or_else(|| {
            record["tool_scope"]
                .as_str()
                .filter(|s| !s.is_empty() && *s != "prx_pending_approval")
                .and_then(sanitize_tool_name)
        })
}

pub(super) fn scope(record: &Value) -> String {
    let server = text(record, "server_id");
    let tool_name = text(record, "tool_name");
    if server == "ramflux-prx-bridge" && tool_name == "prx_pending_approval" {
        return unwrap_prx_pending_tool(record).unwrap_or_else(|| "pending_approval".to_owned());
    }
    let tool = format!("{server}/{tool_name}");
    match record["tool_scope"].as_str() {
        Some(extra) if !extra.is_empty() => format!("{tool} ({extra})"),
        _ => tool,
    }
}

impl Translator {
    /// A pending approval (listed or pushed) as a requested grant, and as
    /// an intervention in the conversation it came from.
    pub(super) fn approval(&mut self, record: &Value, now: Timestamp) -> Vec<DomainEvent> {
        let id = GrantId::new(text(record, "approval_id"));
        if id.as_str().is_empty() {
            return Vec::new();
        }
        if self.grants.contains_key(&id) {
            if self.grants.get(&id) == Some(&GrantState::Pending)
                && let Some(status) = record["status"].as_str()
                && status != "pending"
            {
                return match status {
                    "approved" | "granted" => self.resolve(&id, GrantState::Approved),
                    "denied" | "rejected" => self.resolve(&id, GrantState::Denied),
                    "expired" => self.fail_grant(&id, ramflux_desktop_core::GrantFailure::Expired),
                    _ => self.fail_grant(&id, ramflux_desktop_core::GrantFailure::Invalidated),
                };
            }
            return Vec::new();
        }
        if record["status"].as_str().is_some_and(|s| s != "pending") {
            return Vec::new();
        }
        self.grants.insert(id.clone(), GrantState::Pending);
        let args_hash = record["details"]["arguments_hash"].as_str().unwrap_or_default().to_owned();
        let expiry = seconds(&record["expires_at"]);
        self.bind(&id, &args_hash, expiry);
        let grant = Grant {
            id: id.clone(),
            scope: scope(record),
            risk: risk(&record["risk_level"]),
            single_use: record["details"]["single_use"].as_bool().unwrap_or(false),
            args_hash,
            expiry,
            state: GrantState::Pending,
            failure: None,
        };
        let mut events = vec![DomainEvent::GrantRequested(grant.clone())];
        events.extend(self.intervene(&grant, record, now));
        // A task step waiting on the grant this approval requests decides it.
        if let Some(requested) = record["details"]["requested_grant_id"].as_str() {
            self.requested_grants.insert(requested.to_owned(), id.to_string());
            events.extend(self.tasks_naming(requested));
        }
        events
    }

    pub(super) fn approval_list(&mut self, rows: &[Value], now: Timestamp) -> Vec<DomainEvent> {
        rows.iter().flat_map(|record| self.approval(record, now)).collect()
    }

    /// Reconciles a complete `Paged::Approvals` (`mcp.approval.list`) snapshot:
    /// records newly listed pending approvals and closes any previously listed
    /// pending approval that disappeared while offline or retired without an
    /// approved grant record.
    pub(super) fn paged_approval_list(
        &mut self,
        rows: &[Value],
        now: Timestamp,
    ) -> Vec<DomainEvent> {
        let mut active_pending = std::collections::BTreeSet::new();
        for record in rows {
            let id = text(record, "approval_id");
            if !id.is_empty() && record["status"].as_str().is_none_or(|s| s == "pending") {
                active_pending.insert(GrantId::new(id));
            }
        }
        let mut events = self.approval_list(rows, now);
        let vanished: Vec<GrantId> =
            self.paged_approvals.difference(&active_pending).cloned().collect();
        self.paged_approvals = active_pending;
        for old_id in vanished {
            if self.grants.get(&old_id) == Some(&GrantState::Pending)
                && !self.daemon_grants.contains_key(old_id.as_str())
            {
                let failure = if self.is_grant_expired(&old_id, now) {
                    ramflux_desktop_core::GrantFailure::Expired
                } else {
                    ramflux_desktop_core::GrantFailure::Invalidated
                };
                events.extend(self.fail_grant(&old_id, failure));
            }
        }
        events
    }

    /// A decision on a known pending grant.
    pub(super) fn approval_decided(&mut self, body: &Value, state: GrantState) -> Vec<DomainEvent> {
        let id = GrantId::new(text(body, "approval_id"));
        if let Some(grant) = body["grant_id"].as_str() {
            self.daemon_grants.insert(id.to_string(), grant.to_owned());
        }
        self.resolve(&id, state)
    }

    pub(super) fn resolve(&mut self, id: &GrantId, state: GrantState) -> Vec<DomainEvent> {
        match self.grants.get(id) {
            Some(GrantState::Pending) => {
                self.grants.insert(id.clone(), state);
                let mut events = vec![DomainEvent::GrantResolved { grant_id: id.clone(), state }];
                events.extend(self.intervention_closed(id, state));
                events
            }
            _ => Vec::new(),
        }
    }

    pub(super) fn revoked(&mut self, id: &GrantId) -> Vec<DomainEvent> {
        match self.grants.get(id) {
            Some(GrantState::Approved) => {
                self.grants.insert(id.clone(), GrantState::Revoked);
                vec![DomainEvent::GrantRevoked { grant_id: id.clone() }]
            }
            _ => Vec::new(),
        }
    }

    /// Approved grants. One the desktop has not seen pending is reported as
    /// requested then approved, which is what happened. The pending
    /// approvals `grant.list` also names are taken first: a task assignee's
    /// approval that reached this requester (`task_approval_…`, with its
    /// `task_binding`) is listed there, not in the `mcp.approval.list`
    /// read model.
    pub(super) fn grant_list(&mut self, value: &Value, now: Timestamp) -> Vec<DomainEvent> {
        let mut events = self.approval_list(list(value, "approvals"), now);
        for record in list(value, "grants") {
            let body = &record["signing_body"];
            let approval = text(body, "approval_id");
            let daemon_grant = text(record, "grant_id");
            if approval.is_empty() {
                continue;
            }
            self.daemon_grants.insert(approval.to_owned(), daemon_grant.to_owned());
            let id = GrantId::new(approval);
            if !self.grants.contains_key(&id) {
                self.grants.insert(id.clone(), GrantState::Pending);
                events.push(DomainEvent::GrantRequested(Grant {
                    id: id.clone(),
                    scope: scope(body),
                    risk: Risk::default(),
                    single_use: body["single_use"].as_bool().unwrap_or(false),
                    args_hash: body["arguments_hash"].as_str().unwrap_or_default().to_owned(),
                    expiry: seconds(&body["expires_at"]),
                    state: GrantState::Pending,
                    failure: None,
                }));
            }
            events.extend(self.resolve(&id, GrantState::Approved));
            if record["state"]["revoked"].as_bool().unwrap_or(false) {
                events.extend(self.revoked(&id));
            }
        }
        events
    }

    pub(super) fn standing_list(&mut self, value: &Value) -> Vec<DomainEvent> {
        let mut events = Vec::new();
        for record in list(value, "standing_approvals") {
            let approval = StandingApproval {
                id: StandingApprovalId::new(text(record, "standing_approval_id")),
                scope: scope(record),
                max_risk: risk(&record["risk_level"]),
                expiry: seconds(&record["expires_at"]),
                // The daemon reports no use count.
                uses: 0,
                revoked: record["revoked"].as_bool().unwrap_or(false),
            };
            if self.standing.get(&approval.id) != Some(&approval) {
                self.standing.insert(approval.id.clone(), approval.clone());
                events.push(DomainEvent::StandingApprovalUpserted(approval));
            }
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::scope;

    #[test]
    fn prx_bridge_pending_approval_unwraps_real_tool_name() {
        let direct = json!({
            "server_id": "ramflux-prx-bridge",
            "tool_name": "prx_pending_approval",
            "tool_scope": "prx_pending_approval",
            "details": {
                "arguments": {
                    "pending_tool": "shell_exec"
                }
            }
        });
        assert_eq!(scope(&direct), "shell_exec");

        let summary_fallback = json!({
            "server_id": "ramflux-prx-bridge",
            "tool_name": "prx_pending_approval",
            "tool_scope": "prx_pending_approval",
            "details": {
                "arguments": {
                    "arguments_summary": {
                        "pending_tool": "http.request\n\u{202E}"
                    }
                }
            }
        });
        assert_eq!(scope(&summary_fallback), "http.request");

        let long_name = "x".repeat(90);
        let bounded = json!({
            "server_id": "ramflux-prx-bridge",
            "tool_name": "prx_pending_approval",
            "details": { "arguments": { "pending_tool": long_name } }
        });
        let shown = scope(&bounded);
        assert_eq!(shown.chars().count(), 64);
        assert!(shown.ends_with('\u{2026}'));

        let no_tool = json!({
            "server_id": "ramflux-prx-bridge",
            "tool_name": "prx_pending_approval",
            "tool_scope": "prx_pending_approval",
            "details": {}
        });
        assert!(!scope(&no_tool).contains("ramflux-prx-bridge"));
        assert!(!scope(&no_tool).contains("prx_pending_approval"));
    }

    #[test]
    fn non_bridge_mcp_server_keeps_normal_server_tool_formatting() {
        let plain = json!({
            "server_id": "qa-local-audit",
            "tool_name": "conversation.list",
            "details": { "arguments": { "pending_tool": "ignored" } }
        });
        assert_eq!(scope(&plain), "qa-local-audit/conversation.list");

        let with_scope = json!({
            "server_id": "qa-local-audit",
            "tool_name": "conversation.list",
            "tool_scope": "read",
            "details": {}
        });
        assert_eq!(scope(&with_scope), "qa-local-audit/conversation.list (read)");
    }
}
