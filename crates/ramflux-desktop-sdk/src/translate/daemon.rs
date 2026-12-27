// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Daemon status, node profiles and the account list.

use ramflux_desktop_core::{
    Account, AccountId, DaemonInfo, DomainEvent, LockState, Node, NodeHealth, NodeId, PinSource,
    SourceStatus, Timestamp,
};
use serde_json::Value;

use super::{Translated, Translator, list, text};
use crate::directory::field;
use crate::plan::fetch::Fetch;

/// The account kind an `account_details` row declares; `bot` and unknown
/// kinds have no desktop counterpart and keep the record's kind.
fn account_kind(detail: &Value) -> Option<ramflux_desktop_core::AccountKind> {
    match detail["kind"].as_str() {
        Some("human") => Some(ramflux_desktop_core::AccountKind::HumanInteractive),
        Some("headless_ai") => Some(ramflux_desktop_core::AccountKind::HeadlessAi),
        _ => None,
    }
}

/// The networking state an account row or an unlock answer reports
/// (`networking`: `live` or `networking_pending`); `None` when it says
/// nothing, so a row of an older daemon keeps what is known.
pub(crate) fn networking(row: &Value) -> Option<ramflux_desktop_core::Networking> {
    let raw = row["networking"]
        .as_str()
        .or_else(|| row.get("networking").and_then(|v| v.get("state")).and_then(Value::as_str));
    match raw {
        Some("networking_pending" | "offline" | "suspended") => {
            Some(ramflux_desktop_core::Networking::Pending)
        }
        Some("live") => Some(ramflux_desktop_core::Networking::Live),
        _ => None,
    }
}

/// Apply custody and resident state from either a status or an event.
pub(super) fn apply_networking(account: &mut Account, row: &Value) {
    let custody_state = networking(row).or_else(|| match row["state"].as_str() {
        Some("live") => Some(ramflux_desktop_core::Networking::Live),
        Some("networking_pending") => Some(ramflux_desktop_core::Networking::Pending),
        _ => None,
    });
    if let Some(state) = custody_state {
        account.networking_custody = Some(state);
    }
    if let Some(blocked) = row["authority_blocked"].as_bool() {
        account.authority_blocked = blocked;
    } else if custody_state == Some(ramflux_desktop_core::Networking::Live) {
        // The daemon reports blocked authority as custody NetworkingPending.
        // A Live custody event therefore proves authority has been restored.
        account.authority_blocked = false;
    }
    let session = row.get("session").or_else(|| row.get("networking_snapshot"));
    if let Some(session) = session {
        account.networking_session = match session["state"].as_str() {
            Some("live") => Some(ramflux_desktop_core::Networking::Live),
            Some("networking_pending") => Some(ramflux_desktop_core::Networking::Pending),
            _ => account.networking_session,
        };
    }
    let custody = row.get("networking_reason").and_then(|v| {
        serde_json::from_value::<ramflux_desktop_core::NetworkingReason>(v.clone()).ok()
    });
    let resident = session.and_then(|v| {
        serde_json::from_value::<ramflux_desktop_core::NetworkingReason>(v["cause"].clone()).ok()
    });
    if session.is_some()
        || (row.get("networking_reason").is_some() && account.networking_session.is_none())
    {
        let mut reason = custody
            .filter(ramflux_desktop_core::NetworkingReason::requires_action)
            .or(resident)
            .or_else(|| {
                row.get("networking_reason").and_then(|v| serde_json::from_value(v.clone()).ok())
            });
        if let Some(reason) = &mut reason {
            reason.node_binding = row.get("node_binding").filter(|v| !v.is_null()).cloned();
            if reason.retry_after_ms.is_none() {
                reason.retry_after_ms = session.and_then(|s| s["retry_after_ms"].as_u64());
            }
        }
        account.networking_reason = reason;
    } else if custody.as_ref().is_some_and(ramflux_desktop_core::NetworkingReason::requires_action)
    {
        account.networking_reason = custody;
    }
    account.refresh_networking();
}

/// A daemon node profile as a desktop node.
///
/// `confirmed` is false for a discovery answer (`node.add`) and true for a
/// listed (persisted, pinned) profile.
pub(crate) fn node_from_profile(profile: &Value, default: Option<&str>, confirmed: bool) -> Node {
    let id = text(profile, "node_id");
    let endpoints = [
        &profile["gateway"]["quic_addr"],
        &profile["gateway"]["tcp_addr"],
        &profile["relay"]["quic_addr"],
        &profile["discovery_url"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .filter(|e| !e.is_empty())
    .map(str::to_owned)
    .collect();
    let key = text(profile, "node_public_key");
    let fingerprint = (!key.is_empty()).then(|| {
        ramflux_protocol::hash_hex(ramflux_protocol::CLIENT_DISCOVERY_DOMAIN, key.as_bytes())
    });
    // The daemon's four pin sources: the built-in list, an invitation, the
    // operator's key and trust on first use.
    let pin_source = match text(profile, "pin_source") {
        "invitation" => PinSource::Invite,
        "tofu" => PinSource::Manual,
        "operator" => PinSource::Operator,
        _ => PinSource::Bootstrap,
    };
    Node {
        id: NodeId::new(id),
        endpoints,
        fingerprint,
        public_key: (!key.is_empty()).then(|| key.to_owned()),
        discovery_url: field(profile, "discovery_url"),
        pin_source,
        health: NodeHealth::Unknown,
        capabilities: list(profile, "client_capabilities")
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        expires_at: super::seconds(&profile["expires_at"]),
        confirmed,
        key_changed: list(profile, "safety_warnings")
            .iter()
            .any(|w| w.as_str() == Some("key_changed")),
        builtin: profile["builtin"].as_bool().unwrap_or(false),
        enabled: profile["enabled"].as_bool().unwrap_or(true),
        is_default: default == Some(id),
        probe: None,
    }
}

impl Translator {
    pub(super) fn daemon_status(&mut self, value: &Value) -> Vec<DomainEvent> {
        let socket =
            value["socket_path"].as_str().map_or_else(|| self.socket.clone(), str::to_owned);
        let open = value["accounts"].as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0);
        vec![
            DomainEvent::SourceStatusChanged(SourceStatus::Connected),
            DomainEvent::DaemonInfoUpdated(DaemonInfo { socket_path: socket, open_accounts: open }),
        ]
    }

    pub(super) fn node_list(&mut self, value: &Value) -> Vec<DomainEvent> {
        let default = value["default_node_id"].as_str();
        // The relay a node-bound account uses, named as the daemon names it.
        self.node_relays = list(value, "nodes")
            .iter()
            .filter_map(|p| {
                let addr = p["relay"]["quic_addr"].as_str().filter(|a| !a.is_empty())?;
                Some((NodeId::new(text(p, "node_id")), format!("quic://{addr}")))
            })
            .collect();
        // Account status may arrive before this list during local readiness.
        // Resolve its relay again whenever node profiles change, including removal.
        if let Some(id) = self.scope.account() {
            self.directory.relay_endpoint = self
                .accounts
                .get(id)
                .and_then(|account| account.node_id.as_ref())
                .and_then(|node| self.node_relays.get(node))
                .cloned();
        }
        let listed: Vec<Node> =
            list(value, "nodes").iter().map(|p| node_from_profile(p, default, true)).collect();
        let mut events = Vec::new();
        let gone: Vec<NodeId> = self
            .nodes
            .values()
            .filter(|n| n.confirmed && !listed.iter().any(|l| l.id == n.id))
            .map(|n| n.id.clone())
            .collect();
        for id in gone {
            self.nodes.remove(&id);
            events.push(DomainEvent::NodeRemoved { node_id: id });
        }
        for mut node in listed {
            if let Some(known) = self.nodes.get(&node.id) {
                // Keep what the list does not carry: the last probe.
                node.health = known.health;
                node.probe.clone_from(&known.probe);
                if known == &node {
                    continue;
                }
            }
            self.nodes.insert(node.id.clone(), node.clone());
            events.push(DomainEvent::NodeUpserted(node));
        }
        events
    }

    /// Records a node reported by an effect answer and returns its upsert.
    pub(super) fn upsert_node(&mut self, node: Node) -> DomainEvent {
        self.nodes.insert(node.id.clone(), node.clone());
        DomainEvent::NodeUpserted(node)
    }

    pub(super) fn default_node(&self) -> Option<&str> {
        self.nodes.values().find(|n| n.is_default).map(|n| n.id.as_str())
    }

    /// `account.list`: one picker row `{id, display_name, locked}` per
    /// account in `accounts` (locked ones too; a row the app lock holds is
    /// redacted to `{id, locked: true}`), and every account in
    /// `account_details` with its state, declared label and kind. An account
    /// is open only when its row says `locked: false`.
    pub(super) fn account_list(&mut self, value: &Value) -> Translated {
        let open: Vec<AccountId> = list(value, "accounts")
            .iter()
            .filter(|row| row["locked"].as_bool() == Some(false))
            .filter_map(|row| field(row, "id"))
            .map(AccountId::new)
            .collect();
        let mut out = Translated::default();
        let mut ignored = std::collections::BTreeSet::new();
        let mut listed = std::collections::BTreeSet::new();
        for detail in list(value, "account_details") {
            let Some(id) = field(detail, "id").map(AccountId::new) else { continue };
            let is_unlocked = detail["state"].as_str() == Some("unlocked") || open.contains(&id);
            let setup_failed = detail["setup_failed"].as_bool() == Some(true)
                || detail["reason"].as_str() == Some("setup_failed_before_authority");
            let setup_incomplete = detail["setup_incomplete"].as_bool() == Some(true);
            // Incomplete or failed custody staging directories (for example an
            // in-progress or aborted pairing join) cannot be unlocked and must
            // never surface as selectable locked accounts.
            if setup_failed || (setup_incomplete && !is_unlocked) {
                ignored.insert(id);
                continue;
            }
            listed.insert(id.clone());
            let mut account = self.account_record(&id);
            account.lock_state = if is_unlocked { LockState::Unlocked } else { LockState::Locked };
            // The account's own display name names it (core falls back to
            // the label itself); the bare label only when no name is listed.
            if let Some(label) = field(detail, "display_name")
                .filter(|name| !name.trim().is_empty())
                .or_else(|| field(detail, "label"))
            {
                account.label = label;
            }
            if let Some(kind) = account_kind(detail) {
                account.kind = kind;
            }
            if let Some(anchor) = field(detail, "account_anchor") {
                account.account_anchor = Some(anchor);
            }
            if let Some(custodian) = field(detail, "custodian_account_id") {
                account.custodian_account_id = Some(AccountId::new(custodian));
            }
            apply_networking(&mut account, detail);
            // A row the app lock holds is listed without its name; a request
            // that names the account reads it, once per account (a name is kept).
            if app_lock_redacted(detail)
                && account.label == id.as_str()
                && self.names_asked.insert(id.clone())
            {
                out.follow.push(Fetch::AccountName(id.clone()));
            }
            out.events.extend(self.put_account(account));
            // The app lock is read for every listed account, open or held
            // closed: the daemon's store is where the lock screen is decided.
            out.follow.push(Fetch::AppLock(id.clone()));
        }
        for row in list(value, "accounts") {
            if let Some(id) = field(row, "id").map(AccountId::new)
                && !ignored.contains(&id)
            {
                listed.insert(id);
            }
        }
        // When the daemon includes the authoritative `account_details` array
        // (every on-disk and open account), any previously known account absent
        // from the listing (deleted, remotely deleted, unlinked, or locally
        // removed) is evicted so the UI never stays trapped on a lock screen
        // for a wiped account. Responses omitting `account_details` only list
        // open sessions and fall through to `locked_elsewhere` below.
        if value.get("account_details").is_some() {
            let gone: Vec<AccountId> =
                self.accounts.keys().filter(|id| !listed.contains(*id)).cloned().collect();
            for id in gone {
                self.accounts.remove(&id);
                self.names_asked.remove(&id);
                self.app_locks.remove(&id);
                out.events.push(DomainEvent::AccountRemoved { account_id: id });
            }
        }
        let locked_elsewhere: Vec<AccountId> = self
            .accounts
            .values()
            .filter(|a| a.lock_state == LockState::Unlocked && !open.contains(&a.id))
            .map(|a| a.id.clone())
            .collect();
        for id in locked_elsewhere {
            out.events.extend(self.set_lock(&id, LockState::Locked));
        }
        for id in open {
            if ignored.contains(&id) {
                continue;
            }
            // Held closed again later, it is asked again.
            self.names_asked.remove(&id);
            let unknown = self.accounts.get(&id).is_none_or(|a| a.node_id.is_none());
            out.events.extend(self.set_lock(&id, LockState::Unlocked));
            if unknown {
                out.follow.push(Fetch::AccountStatus(id));
            }
        }
        out
    }

    /// `account.list` asked as `id`: reads that account's display name and
    /// custody networking state when `account_details` includes a row for `id`.
    pub(super) fn account_name(&mut self, id: &AccountId, value: &Value) -> Vec<DomainEvent> {
        let detail = list(value, "account_details")
            .iter()
            .find(|row| field(row, "id").as_deref() == Some(id.as_str()));
        let named = |rows: &[Value]| {
            rows.iter()
                .find(|row| field(row, "id").as_deref() == Some(id.as_str()))
                .and_then(|row| field(row, "display_name"))
                .filter(|name| !name.trim().is_empty())
        };
        let name = detail
            .and_then(|row| field(row, "display_name"))
            .filter(|name| !name.trim().is_empty())
            .or_else(|| named(list(value, "accounts")));
        if name.is_none() && detail.is_none() {
            return Vec::new();
        }
        let mut account = self.account_record(id);
        if let Some(detail) = detail {
            if detail["state"].as_str() == Some("unlocked") {
                account.lock_state = LockState::Unlocked;
            }
            apply_networking(&mut account, detail);
        }
        if let Some(name) = name {
            account.label = name;
        }
        self.put_account(account)
    }

    /// The account record as known so far. The id stands in for a label the
    /// daemon did not report.
    pub(super) fn account_record(&self, id: &AccountId) -> Account {
        self.accounts.get(id).cloned().unwrap_or_else(|| Account {
            id: id.clone(),
            label: id.to_string(),
            kind: ramflux_desktop_core::AccountKind::default(),
            account_anchor: None,
            custodian_account_id: None,
            node_id: None,
            device_id: None,
            lock_state: LockState::Locked,
            self_participant_id: None,
            secure_sessions: ramflux_desktop_core::SecureSessions::Ready,
            networking_session: None,
            networking_custody: None,
            authority_blocked: false,
            networking_failure: None,
            networking_reason: None,
            networking: ramflux_desktop_core::Networking::Live,
        })
    }

    /// Emits the account when it differs from what was reported.
    pub(super) fn put_account(&mut self, account: Account) -> Vec<DomainEvent> {
        if self.accounts.get(&account.id) == Some(&account) {
            return Vec::new();
        }
        self.accounts.insert(account.id.clone(), account.clone());
        vec![DomainEvent::AccountUpdated(account)]
    }

    pub(super) fn set_lock(&mut self, id: &AccountId, lock_state: LockState) -> Vec<DomainEvent> {
        let mut account = self.account_record(id);
        account.lock_state = lock_state;
        self.put_account(account)
    }

    pub(super) fn probe_result(value: &Value, at: Timestamp) -> ramflux_desktop_core::NodeProbe {
        let gateway_ok = value["gateway"]["app"].as_str() == Some("ok");
        let rtt = value["gateway"]["rtt_ms"].as_u64().and_then(|ms| u32::try_from(ms).ok());
        let relay_status = text(&value["relay"], "status");
        ramflux_desktop_core::NodeProbe {
            at,
            gateway: ramflux_desktop_core::ProbeOutcome {
                ok: gateway_ok,
                latency_ms: if gateway_ok { rtt } else { None },
                detail: text(&value["discovery"], "status").to_owned(),
            },
            relay: ramflux_desktop_core::ProbeOutcome {
                ok: relay_status == "ok",
                latency_ms: None,
                detail: relay_status.to_owned(),
            },
        }
    }
}

/// Whether an `account.list` row is one the app lock holds closed, which
/// the daemon lists with its lock state only (`engaged` marks it).
fn app_lock_redacted(row: &Value) -> bool {
    row.get("engaged").is_some() && field(row, "display_name").is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::translate::Scope;
    use serde_json::json;

    /// `account.list` as core answers it: a picker row per account (the app
    /// lock's redacted row too) and the detail rows.
    fn listing(main_open: bool) -> Value {
        let main = if main_open { "unlocked" } else { "locked" };
        json!({
            "active_account_id": if main_open { json!("acct-main") } else { Value::Null },
            "accounts": [
                {"id": "acct-held", "locked": true},
                {"id": "acct-main", "display_name": "Main", "locked": !main_open},
                {"id": "acct-work", "display_name": "Work", "locked": true},
            ],
            "account_details": [
                {"id": "acct-held", "state": "locked", "locked": true},
                {"id": "acct-main", "label": "Main", "display_name": "Main", "kind": "human",
                 "state": main, "locked": !main_open},
                {"id": "acct-work", "label": "Work", "display_name": "Work", "kind": "human",
                 "state": "locked", "locked": true},
            ],
        })
    }

    fn updates(out: &Translated) -> Vec<(String, LockState)> {
        out.events
            .iter()
            .filter_map(|event| match event {
                DomainEvent::AccountUpdated(a) => Some((a.id.to_string(), a.lock_state)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_account_list_reads_open_accounts_from_the_picker_rows() {
        let mut t = Translator::new(Scope::Daemon, "test.sock");
        let first = t.fetched(&Fetch::AccountList, &listing(true), Timestamp(1));
        assert_eq!(
            updates(&first),
            vec![
                ("acct-held".to_owned(), LockState::Locked),
                ("acct-main".to_owned(), LockState::Unlocked),
                ("acct-work".to_owned(), LockState::Locked),
            ]
        );
        // Only the open account's status is read; the locked ones answer
        // "account not open".
        let status: Vec<&Fetch> =
            first.follow.iter().filter(|f| matches!(f, Fetch::AccountStatus(_))).collect();
        assert_eq!(status, vec![&Fetch::AccountStatus(AccountId::new("acct-main"))]);

        // The same listing again changes nothing: an open account is never
        // reported locked and then unlocked on a refresh.
        let again = t.fetched(&Fetch::AccountList, &listing(true), Timestamp(2));
        assert_eq!(updates(&again), Vec::new());

        // Locked by another client: the next listing locks it.
        let locked = t.fetched(&Fetch::AccountList, &listing(false), Timestamp(3));
        assert_eq!(updates(&locked), vec![("acct-main".to_owned(), LockState::Locked)]);
    }

    #[test]
    fn account_list_filters_setup_failed_and_incomplete_staging_rows() {
        let mut t = Translator::new(Scope::Daemon, "test.sock");
        let payload = json!({
            "active_account_id": Value::Null,
            "accounts": [
                {"id": "acct-zombie-failed", "locked": true},
                {"id": "acct-staging-incomplete", "locked": true},
                {"id": "acct-real-locked", "display_name": "Real", "locked": true},
            ],
            "account_details": [
                {
                    "id": "acct-zombie-failed",
                    "local_account_id": "acct-zombie-failed",
                    "state": "networking_pending",
                    "locked": true,
                    "setup_incomplete": true,
                    "setup_failed": true,
                    "reason": "setup_failed_before_authority",
                    "setup_error": "CustodySetupInvalid"
                },
                {
                    "id": "acct-staging-incomplete",
                    "local_account_id": "acct-staging-incomplete",
                    "state": "networking_pending",
                    "locked": true,
                    "setup_incomplete": true,
                    "setup_failed": false
                },
                {
                    "id": "acct-real-locked",
                    "label": "Real",
                    "display_name": "Real",
                    "kind": "human",
                    "state": "locked",
                    "locked": true
                }
            ],
        });
        let out = t.fetched(&Fetch::AccountList, &payload, Timestamp(1));
        assert_eq!(updates(&out), vec![("acct-real-locked".to_owned(), LockState::Locked)]);
        let app_locks: Vec<&Fetch> =
            out.follow.iter().filter(|f| matches!(f, Fetch::AppLock(_))).collect();
        assert_eq!(app_locks, vec![&Fetch::AppLock(AccountId::new("acct-real-locked"))]);
    }

    #[test]
    fn account_list_populates_hosted_agent_anchor_and_custodian_account_id() {
        let mut t = Translator::new(Scope::Daemon, "test.sock");
        let payload = json!({
            "active_account_id": "acct-owner",
            "accounts": [
                {"id": "acct-owner", "display_name": "Owner", "locked": false},
                {"id": "acct-agent-local", "display_name": "Bot", "locked": false},
            ],
            "account_details": [
                {
                    "id": "acct-owner",
                    "local_account_id": "acct-owner",
                    "account_anchor": "anchor-owner",
                    "kind": "human",
                    "display_name": "Owner",
                    "state": "unlocked",
                    "locked": false
                },
                {
                    "id": "acct-agent-local",
                    "local_account_id": "acct-agent-local",
                    "account_anchor": "anchor-agent-1",
                    "custodian_account_id": "acct-owner",
                    "kind": "headless_ai",
                    "display_name": "Bot",
                    "state": "unlocked",
                    "locked": false
                }
            ],
        });
        let out = t.fetched(&Fetch::AccountList, &payload, Timestamp(1));
        let agent = out
            .events
            .iter()
            .find_map(|event| match event {
                DomainEvent::AccountUpdated(a) if a.id.as_str() == "acct-agent-local" => Some(a),
                _ => None,
            })
            .expect("hosted agent AccountUpdated event");
        assert_eq!(agent.kind, ramflux_desktop_core::AccountKind::HeadlessAi);
        assert_eq!(agent.account_anchor.as_deref(), Some("anchor-agent-1"));
        assert_eq!(agent.custodian_account_id.as_ref().map(AccountId::as_str), Some("acct-owner"));
    }
}
