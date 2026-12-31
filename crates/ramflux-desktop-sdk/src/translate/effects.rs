// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Answers to effects, and the audit record of confirmed ones.

use ramflux_desktop_core::{
    AccountId, AccountKind, Actor, AuditEntry, ContextId, Disappearing, DomainEvent, GrantId,
    GrantState, LockState, NodeId, ParticipantId, Timestamp, methods,
};
use serde_json::Value;

use super::agents;
use super::daemon::node_from_profile;
use super::{Translator, text};
use crate::plan::agents::RUNTIME_METHOD;
use crate::plan::fetch::Fetch;

impl Translator {
    /// Translates the daemon's answer to a performed effect.
    pub fn effect_done(
        &mut self,
        method: &str,
        body: &Value,
        answer: &Value,
        now: Timestamp,
    ) -> Vec<DomainEvent> {
        self.note_surface_decision(method, body, answer);
        let mut events = self.effect_events(method, body, answer, now);
        if !body["confirmed_by"].is_null() {
            events.push(audit(method, body, now));
        }
        events
    }

    fn effect_events(
        &mut self,
        method: &str,
        body: &Value,
        answer: &Value,
        now: Timestamp,
    ) -> Vec<DomainEvent> {
        let node_id = || NodeId::new(text(body, "node_id"));
        let context = || ContextId::new(text(body, "context_id"));
        match method {
            methods::AGENT_CREATE
            | methods::AGENT_OPERATION_GET
            | methods::AGENT_CATALOG
            | methods::AGENT_GET
            | methods::AGENT_UPDATE
            | methods::AGENT_PAUSE
            | methods::AGENT_RESUME
            | methods::AGENT_PERSONA_EDIT
            | methods::AGENT_ACCESS_SET
            | methods::AGENT_DELETE => agents::effect_events(method, answer),
            methods::AURA_HOST_MANAGE => agents::aura_effect_events(body, answer),
            RUNTIME_METHOD => {
                let nonce = body["nonce"].as_u64().unwrap_or_default();
                vec![DomainEvent::AgentHostUpdated(agents::host_status_of(
                    answer,
                    text(body, "action"),
                    nonce,
                ))]
            }
            // The roster's changes since the cursor: its records and the new cursor.
            methods::AGENT_WATCH => agents::read_events(&Fetch::AgentList, answer),
            methods::AGENT_APPROVAL_LIST => agents::read_events(&Fetch::AgentApprovals, answer),
            methods::AGENT_APPROVAL_DECIDE => {
                let id = text(body, "approval_id");
                if id.is_empty() {
                    Vec::new()
                } else {
                    self.evicted_agent_approvals.insert(id.to_owned(), std::time::Instant::now());
                    vec![DomainEvent::AgentApprovalEvicted { approval_id: id.to_owned() }]
                }
            }
            // The job list of the agent the panel asked for.
            methods::AGENT_JOB_LIST => agents::read_events(
                &Fetch::AgentJobs(text(body, "agent_anchor").to_owned()),
                answer,
            ),
            methods::NODE_ADD => {
                let default = self.default_node().map(str::to_owned);
                let mut node = node_from_profile(&answer["node"], default.as_deref(), false);
                if let Some(fingerprint) = answer["key_fingerprint"].as_str() {
                    node.fingerprint = Some(fingerprint.to_owned());
                }
                // A node already pinned with this very key is trusted as it
                // stands: nothing waits for a decision, and what the listing
                // carries (default, enabled, last probe) is kept.
                if let Some(known) = self.nodes.get(&node.id)
                    && known.confirmed
                    && !known.key_changed
                    && !node.key_changed
                    && known.public_key == node.public_key
                {
                    node.confirmed = true;
                    node.enabled = known.enabled;
                    node.is_default = known.is_default;
                    node.pin_source = known.pin_source;
                    node.health = known.health;
                    node.probe.clone_from(&known.probe);
                }
                vec![self.upsert_node(node)]
            }
            methods::NODE_CONFIRM => {
                let default = self.default_node().map(str::to_owned);
                vec![self.upsert_node(node_from_profile(answer, default.as_deref(), true))]
            }
            methods::NODE_PROBE => {
                vec![DomainEvent::NodeProbed {
                    node_id: node_id(),
                    probe: Self::probe_result(answer, now),
                }]
            }
            methods::NODE_REMOVE => {
                self.nodes.remove(&node_id());
                vec![DomainEvent::NodeRemoved { node_id: node_id() }]
            }
            methods::NODE_SET_DEFAULT => {
                for node in self.nodes.values_mut() {
                    node.is_default = node.id == node_id();
                }
                vec![DomainEvent::NodeSettingsChanged {
                    node_id: node_id(),
                    enabled: None,
                    is_default: Some(true),
                }]
            }
            methods::NODE_SET_ENABLED => {
                let enabled = body["enabled"].as_bool();
                if let (Some(node), Some(enabled)) = (self.nodes.get_mut(&node_id()), enabled) {
                    node.enabled = enabled;
                }
                vec![DomainEvent::NodeSettingsChanged {
                    node_id: node_id(),
                    enabled,
                    is_default: None,
                }]
            }
            methods::ACCOUNT_UNLOCK => {
                let id = AccountId::new(text(answer, "local_account_id"));
                let mut events = self.opened_account(&id, answer, None);
                events.extend(self.app_unlocked(&id));
                events
            }
            methods::ACCOUNT_LOCK => {
                let id = AccountId::new(text(body, "account_id"));
                self.set_lock(&id, LockState::Locked)
            }
            methods::ACCOUNT_REACH_SET => super::account::account_reach(answer),
            methods::CALL_SETTINGS_SET => super::calls::call_settings(answer),
            // The daemon erased the account's local data: the account and
            // everything held for it leaves the store.
            methods::ACCOUNT_REMOVE_LOCAL if answer["removed"].as_bool() == Some(true) => {
                let id = AccountId::new(text(body, "account_id"));
                self.account_session_ended(&id, ramflux_desktop_core::AccountRemovalReason::Removed)
            }
            methods::DEVICE_UNLINK_SELF
                if answer["unlinked"].as_bool() == Some(true)
                    || answer["local_erased"].as_bool() == Some(true) =>
            {
                let id = AccountId::new(text(body, "account_id"));
                self.account_session_ended(
                    &id,
                    ramflux_desktop_core::AccountRemovalReason::Unlinked,
                )
            }
            methods::APP_LOCK_STATE | methods::APP_LOCK_CONFIGURE | methods::APP_LOCK_LOCK => {
                self.app_lock_answer(&AccountId::new(text(body, "account_id")), answer)
            }
            methods::APP_LOCK_LIFECYCLE => {
                let id = AccountId::new(text(body, "account_id"));
                let mut events = self.app_lock_answer(&id, answer);
                let phase = match body["state"].as_str() {
                    Some("foreground") => Some(ramflux_desktop_core::AppLockPhase::Foreground),
                    Some("background") => Some(ramflux_desktop_core::AppLockPhase::Background),
                    Some("device_locked") => Some(ramflux_desktop_core::AppLockPhase::DeviceLocked),
                    _ => None,
                };
                if let Some(phase) = phase {
                    events.push(DomainEvent::AppLockLifecycleAnswered { account_id: id, phase });
                }
                events
            }
            methods::GRANT_APPROVE | methods::GRANT_DENY if body["retry"] == true => {
                self.task_decision_resent(text(body, "grant_id"))
            }
            methods::GRANT_APPROVE => {
                let id = GrantId::new(text(body, "grant_id"));
                if let Some(grant) = answer["grant_id"].as_str() {
                    self.daemon_grants.insert(id.to_string(), grant.to_owned());
                }
                let mut events = self.resolve(&id, GrantState::Approved);
                events.extend(self.approval_answer(&id, text(body, "args_hash"), answer, now));
                events
            }
            methods::BACKUP_CREATE
            | methods::RESTORE_VERIFY
            | methods::RESTORE_INSTALL
            | methods::BACKUP_CANCEL => self.backup_job_row(&answer["job"]).events,
            methods::CALL_INVITE
            | methods::CALL_ANSWER
            | methods::CALL_REJECT
            | methods::CALL_HANGUP
            | methods::CALL_SET_VIDEO => self.call_row(answer).events,
            methods::CALL_SET_TRANSLATION => super::calls::call_translation_answer(body, answer),
            methods::PROFILE_AVATAR_GET
            | methods::PROFILE_AVATAR_SET
            | methods::PROFILE_AVATAR_REMOVE => self.own_avatar_answer(answer).events,
            methods::CONTACT_AVATAR_GET => {
                self.contact_avatar_answer(text(body, "contact"), answer).events
            }
            methods::GRANT_DENY => {
                self.resolve(&GrantId::new(text(body, "grant_id")), GrantState::Denied)
            }
            methods::TASK_START | methods::TASK_CANCEL | methods::TASK_RESOLVE => {
                self.task_answer(method, body, answer)
            }
            methods::GRANT_REVOKE => self.revoked(&GrantId::new(text(body, "grant_id"))),
            methods::CONTEXT_PIN | methods::CONTEXT_UNPIN => {
                let pinned = answer
                    .get("pinned")
                    .and_then(Value::as_bool)
                    .unwrap_or(method == methods::CONTEXT_PIN);
                let pin_order = answer.get("pin_order").and_then(Value::as_i64);
                self.local_pin_with_order(&context(), pinned, pin_order)
            }
            methods::CONVERSATION_NOTEPAD_GET => self.materialize_notepad(answer).1,
            methods::CONVERSATION_SAVE_TO_NOTEPAD => self.notepad_saved(answer).1,
            methods::CONTEXT_MUTE => {
                self.context_setting(&context(), body["muted"].as_bool(), None, None, None)
            }
            methods::CONTEXT_ARCHIVE => {
                let archived = answer
                    .get("archived")
                    .and_then(Value::as_bool)
                    .or_else(|| body["archived"].as_bool());
                self.context_setting(&context(), None, None, archived, None)
            }
            methods::CONTEXT_HIDE => {
                let hidden = answer
                    .get("hidden")
                    .and_then(Value::as_bool)
                    .or_else(|| body["hidden"].as_bool());
                self.context_setting(&context(), None, None, None, hidden)
            }
            methods::CONTEXT_PURGE => self.context_purged(&context()),
            methods::CONTEXT_DISAPPEARING => {
                let timer = body["seconds"]
                    .as_u64()
                    .and_then(|s| u32::try_from(s).ok())
                    .map_or(Disappearing::Off, Disappearing::After);
                self.context_setting(&context(), None, Some(timer), None, None)
            }
            methods::CONTACT_ADD => self.added_contact(answer, false),
            methods::CONTACT_CARD_IMPORT => self.added_contact(answer, true),
            methods::CONTACT_ACCEPT if answer["contact"].is_object() => {
                // The local accept answers the link record and the resolved
                // contact.
                let mut events = self.contact_record(answer);
                events.extend(self.added_contact(answer, false));
                events
            }
            methods::CONTACT_ACCEPT
            | methods::CONTACT_REJECT
            | methods::CONTACT_BLOCK
            | methods::CONTACT_UNBLOCK
            | methods::CONTACT_REMOVE => {
                // The daemon answers with the link record (the federated
                // accept wraps it in `link`).
                let mut events = self.contact_record(answer.get("link").unwrap_or(answer));
                if matches!(method, methods::CONTACT_REMOVE | methods::CONTACT_BLOCK) {
                    let principal = text(body, "participant_id");
                    let principal =
                        if principal.is_empty() { text(body, "from") } else { principal };
                    events.extend(self.evict_contact_avatar(principal));
                }
                events
            }
            methods::CONTACT_CARD_EXPORT => crate::plan::contact_card::exported_card(answer)
                .map(DomainEvent::OwnContactCardUpdated)
                .into_iter()
                .collect(),
            methods::CONVERSATION_START => self.conversation_started(body, answer),
            methods::IDENTITY_STATUS => {
                self.identity_status_read(&ParticipantId::new(text(body, "participant_id")), answer)
            }
            methods::IDENTITY_ACCEPT_CHANGE => {
                let anchor = Some(text(body, "new_anchor")).filter(|a| !a.is_empty());
                self.identity_accepted(
                    &ParticipantId::new(text(body, "participant_id")),
                    anchor,
                    answer,
                )
            }
            methods::CONVERSATION_SECURITY => self.security_read(&context(), answer),
            methods::SEND_MESSAGE => {
                // A group post is named by its `post_id`.
                if let Some(id) =
                    answer["message_id"].as_str().or_else(|| answer["post_id"].as_str())
                {
                    self.remember_sent(id, text(body, "text"));
                }
                Vec::new()
            }
            methods::MESSAGE_REPLY => {
                if let Some(id) = answer["event_id"]
                    .as_str()
                    .or_else(|| answer["message_id"].as_str())
                    .filter(|s| !s.is_empty())
                {
                    self.remember_sent(id, text(body, "text"));
                    self.local_ids.entry(id.to_owned()).or_insert_with(|| id.to_owned());
                }
                Vec::new()
            }
            methods::MESSAGE_REACT => {
                let moment_id = ramflux_desktop_core::MomentId::new(text(body, "moment_id"));
                let token = text(body, "token");
                let remove = body["remove"].as_bool().unwrap_or(false);
                self.optimistic_dm_reaction(&moment_id, token, remove)
            }
            methods::MESSAGE_DELETE if text(body, "scope") == "local" => {
                let moment_id = ramflux_desktop_core::MomentId::new(text(body, "moment_id"));
                self.remove_local_failed_moment(&context(), &moment_id)
            }
            methods::MESSAGE_VOICE_PLAYED | methods::GROUP_VOICE_PLAYED => {
                self.optimistic_voice_played(body)
            }
            methods::CONVERSATION_TRANSCRIBE_VOICE => self.voice_transcribe_done(body, answer),
            methods::SURFACE_ACTION | methods::SURFACE_REQUEST_RESYNC => {
                self.surface_effect_done(method, body, answer)
            }
            _ => Vec::new(),
        }
    }

    /// Applies a desktop-local effect (pin or local failed-message dismissal)
    /// and returns its events.
    pub fn local(&mut self, method: &str, body: &Value) -> Vec<DomainEvent> {
        let context = ContextId::new(text(body, "context_id"));
        if method == methods::MESSAGE_DELETE {
            let moment_id = ramflux_desktop_core::MomentId::new(text(body, "moment_id"));
            return self.remove_local_failed_moment(&context, &moment_id);
        }
        if method == methods::VOICE_TRANSCRIPT_TOGGLE {
            let moment_id = ramflux_desktop_core::MomentId::new(text(body, "moment_id"));
            return vec![DomainEvent::VoiceTranscriptToggled { context_id: context, moment_id }];
        }
        self.local_pin(&context, method == methods::CONTEXT_PIN)
    }

    /// An account a creation or recovery ceremony opened (unlocked), named
    /// as the ceremony named it: a person's account, or an AI participant.
    pub(crate) fn native_account_opened(
        &mut self,
        opened: &crate::bridge::NativeAccount,
    ) -> Vec<DomainEvent> {
        let mut account = self.account_record(&opened.id);
        account.lock_state = LockState::Unlocked;
        account.kind = opened.kind;
        if !opened.display_name.is_empty() {
            account.label.clone_from(&opened.display_name);
        }
        if account.networking_session.is_none() {
            account.networking = opened.networking;
        }
        self.put_account(account)
    }

    fn opened_account(
        &mut self,
        id: &AccountId,
        answer: &Value,
        kind: Option<AccountKind>,
    ) -> Vec<DomainEvent> {
        let mut account = self.account_record(id);
        account.lock_state = LockState::Unlocked;
        if let Some(kind) = kind {
            account.kind = kind;
        }
        if let Some(device) = answer["device_id"].as_str() {
            account.device_id = Some(device.to_owned());
        }
        if let Some(principal) = answer["principal_id"].as_str() {
            account.self_participant_id = Some(ParticipantId::new(principal));
        }
        super::daemon::apply_networking(&mut account, answer);
        self.put_account(account)
    }
}

/// The audit record of an effect the attended human confirmed.
fn audit(method: &str, body: &Value, at: Timestamp) -> DomainEvent {
    let subject = [
        "grant_id",
        "approval_id",
        "node_id",
        "device_id",
        "moment_id",
        "context_id",
        "participant_id",
    ]
    .into_iter()
    .find_map(|field| body[field].as_str())
    .unwrap_or_default()
    .to_owned();
    let proposed_by =
        serde_json::from_value::<Actor>(body["proposed_by"].clone()).unwrap_or(Actor::Human);
    DomainEvent::AuditAppended(AuditEntry {
        at,
        action: method.to_owned(),
        subject,
        proposed_by,
        human_confirmed: true,
    })
}
