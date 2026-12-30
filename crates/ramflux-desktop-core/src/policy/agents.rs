// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Policy for named agents (AGENT-IDENTITY-01): creating one from the
//! desktop (the account's phone approves it), editing its persona and
//! access, deleting it, its PRX jobs, the approvals it waits on, and the
//! PRX runtime on this computer.
//!
//! Every step is human only. The owner's account must be an unlocked,
//! connected person's account of the daemon. The daemon enforces the same
//! rules; the policy keeps the desktop from sending a request it knows is
//! refused. An agent never changes an agent.

use serde_json::{Value, json};

use super::{Decision, IntentError, Policy};
use crate::ids::AccountId;
use crate::intent::{Effect, IntentKind, methods};
use crate::model::{
    AgentChange, AgentCreateRequest, AgentCustodyProblem, AgentJobAction, AgentLifecycle,
    AgentPersona, AgentRecord, AgentRuntimeAction,
};
use crate::store::Store;

const WHAT: &str = "change an AI participant or its runtime";

/// The label of the runtime confirmation. It is not a bus method: a runtime
/// action never reaches the bus.
pub(crate) const RUNTIME_LABEL: &str = "agent.runtime.local";

/// Why `owner` cannot own an agent, if it cannot: an unlocked, connected
/// person's account the daemon lists.
///
/// # Errors
///
/// The [`AgentCustodyProblem`] that applies first.
pub fn check_agent_custodian(store: &Store, owner: &AccountId) -> Result<(), AgentCustodyProblem> {
    use crate::model::{AccountKind, LockState, Networking};
    let account = store.account(owner).ok_or(AgentCustodyProblem::Unknown)?;
    if account.kind != AccountKind::HumanInteractive {
        return Err(AgentCustodyProblem::NotPerson);
    }
    if account.lock_state != LockState::Unlocked {
        return Err(AgentCustodyProblem::Locked);
    }
    if account.networking != Networking::Live {
        return Err(AgentCustodyProblem::NotConnected);
    }
    Ok(())
}

/// Resolves a record's `custodian_anchor` to the local [`AccountId`] on this
/// daemon: matches `account.id` directly (scenarios/tests), `account_anchor`,
/// or `self_participant_id` from `account.status`.
fn custodian_account_id(store: &Store, custodian_anchor: &str) -> AccountId {
    if store.account(&AccountId::new(custodian_anchor)).is_some() {
        return AccountId::new(custodian_anchor);
    }
    store
        .accounts()
        .find(|a| {
            a.account_anchor.as_deref() == Some(custodian_anchor)
                || a.self_participant_id.as_ref().map(|p| p.as_str()) == Some(custodian_anchor)
        })
        .map_or_else(|| AccountId::new(custodian_anchor), |a| a.id.clone())
}

/// Whether `owner` (`AccountId`) owns a record whose custodian is
/// `custodian_anchor` (matching `owner` directly, `account_anchor`, or
/// `self_participant_id`).
fn owner_matches_custodian(store: &Store, owner: &AccountId, custodian_anchor: &str) -> bool {
    custodian_anchor == owner.as_str()
        || store.account(owner).is_some_and(|a| {
            a.account_anchor.as_deref() == Some(custodian_anchor)
                || a.self_participant_id.as_ref().map(|p| p.as_str()) == Some(custodian_anchor)
        })
}

/// The owner a decision names is the active account: the one this store
/// belongs to. A store that was not given an account (a scenario) cannot say,
/// and the other checks stand alone.
fn check_active_owner(store: &Store, owner: &AccountId) -> Result<(), IntentError> {
    match store.bound_account() {
        Some(active) if active != owner => Err(IntentError::AgentOwnerNotActive),
        _ => Ok(()),
    }
}

/// Decides agent kinds; `None` for kinds of other areas.
pub(super) fn decide(p: &Policy<'_>, kind: &IntentKind) -> Option<Result<Decision, IntentError>> {
    Some(match kind {
        IntentKind::AgentCreate { owner_id, request } => p.human_only(WHAT).and_then(|()| {
            check_agent_custodian(p.store, owner_id).map_err(IntentError::AgentCustody)?;
            check_create(request)?;
            if !p.human_confirmed {
                return Ok(Decision::Confirm(methods::AGENT_CREATE));
            }
            Ok(Decision::Call(methods::AGENT_CREATE, create_body(request)?))
        }),
        IntentKind::AgentOperationRefresh { request_id } => p.human_only(WHAT).and_then(|()| {
            if request_id.trim().is_empty() {
                return Err(IntentError::Empty("request id"));
            }
            Ok(Decision::Call(methods::AGENT_OPERATION_GET, json!({ "operation_id": request_id })))
        }),
        IntentKind::AgentPersonaEdit { agent, persona } => p.human_only(WHAT).and_then(|()| {
            let record = live_record(p.store, agent)?;
            check_persona(persona)?;
            let body = json!({ "agent_anchor": record.agent_anchor, "persona": persona });
            Ok(confirmed(p, methods::AGENT_PERSONA_EDIT, body))
        }),
        IntentKind::AgentAccessSet { agent, access } => p.human_only(WHAT).and_then(|()| {
            let record = live_record(p.store, agent)?;
            if !access.is_valid() {
                return Err(IntentError::AgentAccessInvalid);
            }
            if record.base.is_null() {
                return Err(IntentError::AgentRecordBase(agent.clone()));
            }
            let body = json!({
                "agent_anchor": record.agent_anchor,
                "access": access,
                "base": record.base,
            });
            Ok(confirmed(p, methods::AGENT_ACCESS_SET, body))
        }),
        IntentKind::AgentDelete { agent } => p.human_only(WHAT).and_then(|()| {
            let record = live_record(p.store, agent)?;
            let body = json!({ "agent_anchor": record.agent_anchor });
            Ok(confirmed(p, methods::AGENT_DELETE, body))
        }),
        IntentKind::AgentJob { owner_id, agent, kind, id, action } => {
            p.human_only(WHAT).and_then(|()| {
                check_active_owner(p.store, owner_id)?;
                let record = live_record(p.store, agent)?;
                if !owner_matches_custodian(p.store, owner_id, &record.custodian_anchor) {
                    return Err(IntentError::AgentApprovalOwner(agent.clone()));
                }
                if id.trim().is_empty() {
                    return Err(IntentError::Empty("job id"));
                }
                let method = match action {
                    AgentJobAction::Pause => methods::AGENT_JOB_PAUSE,
                    AgentJobAction::Resume => methods::AGENT_JOB_RESUME,
                    AgentJobAction::Remove => methods::AGENT_JOB_REMOVE,
                };
                let body = json!({ "agent_anchor": agent, "kind": kind.code(), "id": id });
                if *action == AgentJobAction::Remove {
                    return Ok(confirmed(p, method, body));
                }
                Ok(Decision::Call(method, body))
            })
        }
        IntentKind::AgentJobsRefresh { agent } => p.human_only(WHAT).and_then(|()| {
            if agent.trim().is_empty() {
                return Err(IntentError::Empty("agent anchor"));
            }
            live_record(p.store, agent)?;
            Ok(Decision::Call(methods::AGENT_JOB_LIST, json!({ "agent_anchor": agent })))
        }),
        IntentKind::AgentApprovalDecide { owner_id, approval_id, approved } => {
            p.human_only(WHAT).and_then(|()| {
                if approval_id.trim().is_empty() {
                    return Err(IntentError::Empty("approval id"));
                }
                check_active_owner(p.store, owner_id)?;
                check_agent_custodian(p.store, owner_id).map_err(IntentError::AgentCustody)?;
                let approval = p
                    .store
                    .agent_approvals()
                    .iter()
                    .find(|a| {
                        a.approval_id == *approval_id
                            && a.status == "pending"
                            && a.decision.is_none()
                            && !a.has_outcome
                    })
                    .ok_or_else(|| IntentError::AgentApprovalUnknown(approval_id.clone()))?;
                if approval.is_expired(p.now.0) {
                    return Err(IntentError::AgentApprovalExpired(approval_id.clone()));
                }
                // Approving needs a roster record whose custodian is the owner.
                // Denying an agent the roster does not hold stays allowed.
                match p.store.agent_of_approval(approval) {
                    Some(record)
                        if owner_matches_custodian(p.store, owner_id, &record.custodian_anchor) => {
                    }
                    Some(_) => return Err(IntentError::AgentApprovalOwner(approval_id.clone())),
                    None if !*approved => {}
                    None => return Err(IntentError::AgentApprovalOwner(approval_id.clone())),
                }
                let decision = if *approved { "approved" } else { "denied" };
                let body = json!({ "approval_id": approval_id, "decision": decision });
                // Both the inline conversation approval card and the Approvals
                // drawer already display the explicit human confirmation prompt
                // (agent name, tool, and preview): both Allow and Deny execute
                // directly in a single click without a secondary ConfirmStrip.
                Ok(Decision::Call(methods::AGENT_APPROVAL_DECIDE, body))
            })
        }
        IntentKind::AgentRuntime { action, provider, model, key, nonce, confirmed_path } => {
            runtime(p, *action, (provider, model), key.is_some(), *nonce, confirmed_path.as_deref())
        }
        IntentKind::AgentCatalogRefresh => {
            p.human_only(WHAT).map(|()| Decision::Call(methods::AGENT_CATALOG, json!({})))
        }
        IntentKind::AgentApprovalsRefresh => {
            p.human_only(WHAT).map(|()| Decision::Call(methods::AGENT_APPROVAL_LIST, json!({})))
        }
        IntentKind::AgentRead { agent } => p.human_only(WHAT).and_then(|()| {
            live_record(p.store, agent)?;
            Ok(Decision::Call(methods::AGENT_GET, json!({ "agent_anchor": agent })))
        }),
        IntentKind::AgentUpdate { owner_id, agent, revision, change, confirm_high_risk } => {
            p.human_only(WHAT).and_then(|()| {
                owned_live_record(p.store, owner_id, agent)?;
                let body = update_body(agent, revision.as_deref(), change, *confirm_high_risk)?;
                Ok(Decision::Call(methods::AGENT_UPDATE, body))
            })
        }
        IntentKind::AgentSwitch { owner_id, agent, revision, enabled } => {
            p.human_only(WHAT).and_then(|()| {
                owned_live_record(p.store, owner_id, agent)?;
                let mut body = json!({ "agent_anchor": agent });
                if let Some(revision) = revision.as_deref().filter(|r| !r.is_empty()) {
                    body["revision"] = json!(revision);
                }
                let method = if *enabled { methods::AGENT_RESUME } else { methods::AGENT_PAUSE };
                Ok(Decision::Call(method, body))
            })
        }
        IntentKind::AgentWatchRefresh => p.human_only(WHAT).and_then(|()| {
            let cursor = p.store.agent_cursor().ok_or(IntentError::Empty("journal cursor"))?;
            Ok(Decision::Call(methods::AGENT_WATCH, json!({ "journal_cursor": cursor })))
        }),
        IntentKind::AuraRuntimeStatus => p
            .human_only(WHAT)
            .map(|()| Decision::Call(methods::AURA_HOST_MANAGE, json!({ "action": "status" }))),
        IntentKind::AuraRuntimeManage { action } => p
            .human_only(WHAT)
            .map(|()| confirmed(p, methods::AURA_HOST_MANAGE, json!({ "action": action.wire() }))),
        IntentKind::AuraRuntimeCheckModels { mode, near_lang, far_lang, voice_id } => {
            p.human_only(WHAT).and_then(|()| {
                let mut body = json!({ "action": "models", "mode": mode.wire() });
                if let Some(near) = near_lang.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    body["near_lang"] = json!(near);
                }
                if let Some(far) = far_lang.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    body["far_lang"] = json!(far);
                }
                if let Some(preset) = voice_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    if !crate::model::is_valid_voice_preset(preset) {
                        return Err(IntentError::AgentFieldMissing("voice_preset"));
                    }
                    body["voice_id"] = json!(preset);
                }
                Ok(Decision::Call(methods::AURA_HOST_MANAGE, body))
            })
        }
        _ => return None,
    })
}

/// A runtime action: checked, then either asked of the owner or handed to
/// the source as an in-process effect (no bus call).
fn runtime(
    p: &Policy<'_>,
    action: AgentRuntimeAction,
    (provider, model): (&str, &str),
    has_key: bool,
    nonce: u64,
    confirmed_path: Option<&str>,
) -> Result<Decision, IntentError> {
    p.human_only(WHAT)?;
    check_runtime(action, provider, model, has_key)?;
    if runtime_needs_confirmation(action) && !p.human_confirmed {
        return Ok(Decision::Confirm(RUNTIME_LABEL));
    }
    Ok(Decision::Local(Effect::AgentRuntime {
        action,
        provider: provider.trim().to_owned(),
        model: model.trim().to_owned(),
        key: None,
        nonce,
        // Only what the owner confirmed is carried: a path nobody confirmed
        // is not one to compare with.
        confirmed_path: confirmed_path.filter(|_| p.human_confirmed).map(str::to_owned),
    }))
}

/// A confirmed call: asks the human first when the proposal was not
/// confirmed, otherwise sends `confirmed: true` with the body.
fn confirmed(p: &Policy<'_>, method: &'static str, mut body: Value) -> Decision {
    if !p.human_confirmed {
        return Decision::Confirm(method);
    }
    if let Value::Object(map) = &mut body {
        map.insert("confirmed".to_owned(), Value::Bool(true));
    }
    Decision::Call(method, body)
}

/// The record of an agent the owner can change: known, not retired, and
/// its owner is an unlocked, connected person of this daemon.
fn live_record<'a>(store: &'a Store, agent: &str) -> Result<&'a AgentRecord, IntentError> {
    let record =
        store.agent(agent).ok_or_else(|| IntentError::AgentRecordUnknown(agent.to_owned()))?;
    match record.lifecycle {
        AgentLifecycle::Active => {}
        AgentLifecycle::Retired => return Err(IntentError::AgentRecordRetired(agent.to_owned())),
        AgentLifecycle::Other => return Err(IntentError::AgentRecordUnknown(agent.to_owned())),
    }
    let owner = custodian_account_id(store, &record.custodian_anchor);
    check_agent_custodian(store, &owner).map_err(IntentError::AgentCustody)?;
    Ok(record)
}

/// The agent's record, when the active account owns it and may change it.
fn owned_live_record<'a>(
    store: &'a Store,
    owner: &AccountId,
    agent: &str,
) -> Result<&'a AgentRecord, IntentError> {
    check_active_owner(store, owner)?;
    let record = live_record(store, agent)?;
    if !owner_matches_custodian(store, owner, &record.custodian_anchor) {
        return Err(IntentError::AgentApprovalOwner(agent.to_owned()));
    }
    Ok(record)
}

/// The `agent.update` body: closed, every field optional, only what changes.
fn update_body(
    agent: &str,
    revision: Option<&str>,
    change: &AgentChange,
    confirm_high_risk: bool,
) -> Result<Value, IntentError> {
    use crate::model::{LimitsChange, PromptChange, VoicePresetChange, is_valid_voice_preset};
    let mut body = json!({ "agent_anchor": agent });
    if let Some(revision) = revision.filter(|r| !r.is_empty()) {
        body["revision"] = json!(revision);
    }
    let named = |value: &Option<String>, what: &'static str| match value {
        Some(text) if text.trim().is_empty() => Err(IntentError::Empty(what)),
        Some(text) => Ok(Some(text.trim().to_owned())),
        None => Ok(None),
    };
    if let Some(provider) = named(&change.provider, "provider")? {
        body["provider"] = json!(provider);
    }
    if let Some(model) = named(&change.model, "model")? {
        body["model"] = json!(model);
    }
    if let Some(autonomy) = &change.autonomy {
        if !matches!(autonomy.as_str(), "full" | "supervised" | "readonly") {
            return Err(IntentError::AgentFieldMissing("autonomy"));
        }
        body["autonomy"] = json!(autonomy);
    }
    match &change.prompt {
        PromptChange::Keep => {}
        PromptChange::Reset => body["prompt"] = Value::Null,
        PromptChange::Set(text) => body["prompt"] = json!(text),
    }
    if let Some(tools) = &change.tools {
        body["tools"] = json!(tools);
    }
    match &change.limits {
        LimitsChange::Keep => {}
        LimitsChange::Clear => body["limits"] = Value::Null,
        LimitsChange::Set { max_concurrent_turns, max_cost_per_day_cents } => {
            if !max_concurrent_turns
                .is_none_or(crate::projection::wizard::valid_max_concurrent_turns)
            {
                return Err(IntentError::AgentFieldMissing("max_concurrent_turns"));
            }
            if !max_cost_per_day_cents
                .is_none_or(crate::projection::wizard::valid_max_cost_per_day_cents)
            {
                return Err(IntentError::AgentFieldMissing("max_cost_per_day_cents"));
            }
            body["limits"] = json!({
                "max_concurrent_turns": max_concurrent_turns,
                "max_cost_per_day_cents": max_cost_per_day_cents,
            });
        }
    }
    if let Some(voice_enabled) = change.voice_enabled {
        body["voice_enabled"] = json!(voice_enabled);
    }
    match &change.voice_preset {
        VoicePresetChange::Keep => {}
        VoicePresetChange::Clear => body["voice_preset"] = Value::Null,
        VoicePresetChange::Set(preset) => {
            let trimmed = preset.trim();
            if !is_valid_voice_preset(trimmed) {
                return Err(IntentError::AgentFieldMissing("voice_preset"));
            }
            body["voice_preset"] = json!(trimmed);
        }
    }
    if confirm_high_risk {
        body["confirm_high_risk"] = json!(true);
    }
    if body.as_object().is_some_and(|fields| {
        fields
            .keys()
            .all(|key| key == "agent_anchor" || key == "revision" || key == "confirm_high_risk")
    }) {
        return Err(IntentError::Empty("change"));
    }
    Ok(body)
}

/// Whether a runtime action changes the computer's runtime and so needs
/// the owner's confirmation.
fn runtime_needs_confirmation(action: AgentRuntimeAction) -> bool {
    matches!(
        action,
        AgentRuntimeAction::Install | AgentRuntimeAction::Stop | AgentRuntimeAction::Uninstall
    )
}

fn check_runtime(
    action: AgentRuntimeAction,
    provider: &str,
    model: &str,
    has_key: bool,
) -> Result<(), IntentError> {
    match action {
        AgentRuntimeAction::Install => {
            if provider.trim().is_empty() {
                return Err(IntentError::Empty("provider"));
            }
            if model.trim().is_empty() {
                return Err(IntentError::Empty("model"));
            }
            if !has_key {
                return Err(IntentError::Empty("provider key"));
            }
            Ok(())
        }
        AgentRuntimeAction::Restart
        | AgentRuntimeAction::Stop
        | AgentRuntimeAction::Uninstall
        | AgentRuntimeAction::Status => Ok(()),
    }
}

fn check_persona(persona: &AgentPersona) -> Result<(), IntentError> {
    if persona.name.trim().is_empty() {
        return Err(IntentError::AgentFieldMissing("name"));
    }
    if persona.responsibility.trim().is_empty() {
        return Err(IntentError::AgentFieldMissing("responsibility"));
    }
    Ok(())
}

fn check_create(request: &AgentCreateRequest) -> Result<(), IntentError> {
    check_persona(&request.persona)?;
    if request.config.provider.trim().is_empty() {
        return Err(IntentError::AgentFieldMissing("provider"));
    }
    if request.config.model.trim().is_empty() {
        return Err(IntentError::AgentFieldMissing("model"));
    }
    if request.config.autonomy.trim().is_empty() {
        return Err(IntentError::AgentFieldMissing("autonomy"));
    }
    if !crate::projection::wizard::valid_max_concurrent_turns(request.config.max_concurrent_turns) {
        return Err(IntentError::AgentFieldMissing("max_concurrent_turns"));
    }
    if !crate::projection::wizard::valid_max_cost_per_day_cents(
        request.config.max_cost_per_day_cents,
    ) {
        return Err(IntentError::AgentFieldMissing("max_cost_per_day_cents"));
    }
    if let Some(preset) =
        request.config.voice_preset.as_deref().map(str::trim).filter(|p| !p.is_empty())
        && !crate::model::is_valid_voice_preset(preset)
    {
        return Err(IntentError::AgentFieldMissing("voice_preset"));
    }
    if !request.access.is_valid() {
        return Err(IntentError::AgentAccessInvalid);
    }
    Ok(())
}

/// The `agent.create` body: never `host` (the daemon refuses it at this
/// core rev), and both limits, which the daemon needs to publish the agent.
fn create_body(request: &AgentCreateRequest) -> Result<Value, IntentError> {
    let config = &request.config;
    let mut body = json!({
        "persona": request.persona,
        "config": {
            "provider": config.provider.trim(),
            "model": config.model.trim(),
            "autonomy": config.autonomy.trim(),
            "tools": config.tools.bus_list(),
            "limits": {
                "max_concurrent_turns": config.max_concurrent_turns,
                "max_cost_per_day_cents": config.max_cost_per_day_cents,
            },
        },
        "access": request.access,
        "role": "named",
        "confirmed": true,
    });
    if let Some(prompt) = config.prompt.as_deref().map(str::trim).filter(|p| !p.is_empty())
        && let Some(object) = body["config"].as_object_mut()
    {
        object.insert("prompt".to_owned(), Value::String(prompt.to_owned()));
    }
    if config.voice_enabled
        && let Some(object) = body["config"].as_object_mut()
    {
        object.insert("voice_enabled".to_owned(), Value::Bool(true));
    }
    if let Some(preset) = config.voice_preset.as_deref().map(str::trim).filter(|p| !p.is_empty())
        && let Some(object) = body["config"].as_object_mut()
    {
        object.insert("voice_preset".to_owned(), Value::String(preset.to_owned()));
    }
    Ok(body)
}
