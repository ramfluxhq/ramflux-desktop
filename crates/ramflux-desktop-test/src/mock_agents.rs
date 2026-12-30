// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The daemon side of named agents (AGENT-IDENTITY-01) for a mock source:
//! a creation waits for the phone until a test scripts its custody state, an
//! edit or an access change replaces the record, a delete retires it, and
//! the PRX runtime answers in process. Nothing is written anywhere.

use std::collections::{BTreeMap, BTreeSet};

use ramflux_desktop_core::{
    AgentAccess, AgentCreation, AgentCreationState, AgentHostState, AgentHostStatus,
    AgentLifecycle, AgentRecord, AgentRefusal, AgentRosterState, AgentRuntimeAction, DomainEvent,
    Effect, methods,
};
use serde_json::Value;

/// The mock daemon's agents: records by anchor, and the state the next
/// creation answer reports.
#[derive(Debug)]
pub struct MockAgents {
    records: BTreeMap<String, AgentRecord>,
    custody_state: String,
    next_request: u64,
    host: AgentHostStatus,
    /// A restart gets no answer (a runtime that hangs).
    restart_unanswered: bool,
    /// The numbers of the restarts left unanswered, until a test lets
    /// their answers arrive late.
    held_restarts: BTreeSet<u64>,
    /// A stop gets no answer yet (it is still stopping the runtime).
    stop_unanswered: bool,
    /// A status read is refused with this code (a runtime that does not
    /// answer the read either).
    status_refusal: Option<AgentRefusal>,
}

impl Default for MockAgents {
    fn default() -> Self {
        Self {
            records: BTreeMap::new(),
            custody_state: "authorization_pending".to_owned(),
            next_request: 1,
            restart_unanswered: false,
            held_restarts: BTreeSet::new(),
            stop_unanswered: false,
            status_refusal: None,
            host: AgentHostStatus {
                state: AgentHostState::Absent,
                prx_version: None,
                refusal: None,
                state_dir: None,
                applied: false,
                nonce: 0,
                changes_runtime: false,
            },
        }
    }
}

impl MockAgents {
    /// The custody state the next creation status reports (for example
    /// `complete`, `refused` or `expired`, as the daemon names them).
    pub fn script_custody_state(&mut self, state: &str) {
        self.custody_state = state.to_owned();
    }

    /// Sets the state the runtime is in (running, stopped, starting,
    /// unreachable, ...): a status read answers it until an action changes it.
    pub fn script_host_state(&mut self, state: AgentHostState) {
        self.host.state = state;
        if state == AgentHostState::Running {
            self.host.prx_version = Some("mock".to_owned());
        }
    }

    /// Whether a restart goes unanswered, as for a runtime that hangs. A
    /// status read still answers the scripted state.
    pub fn script_restart_unanswered(&mut self, unanswered: bool) {
        self.restart_unanswered = unanswered;
    }

    /// Whether a stop goes unanswered, as for a runtime that takes its time
    /// to stop: an answer sent meanwhile for another action arrives first.
    pub fn script_stop_unanswered(&mut self, unanswered: bool) {
        self.stop_unanswered = unanswered;
    }

    /// Whether a status read is refused, and with which code. The refusal
    /// carries the read's number, as the bridge reports a failed action.
    pub fn script_status_refusal(&mut self, refusal: Option<AgentRefusal>) {
        self.status_refusal = refusal;
    }

    /// The answer of the oldest restart left unanswered, as it would arrive
    /// late: the runtime restarted and runs. `None` when no restart is held.
    pub fn answer_held_restart(&mut self) -> Option<DomainEvent> {
        let nonce = self.held_restarts.pop_first()?;
        Some(self.runtime(AgentRuntimeAction::Restart, nonce))
    }

    /// The late answer of the held restart `nonce`: the runtime restarted
    /// and runs. `None` when that restart is not held.
    pub fn answer_held_restart_of(&mut self, nonce: u64) -> Option<DomainEvent> {
        self.held_restarts.remove(&nonce).then(|| self.runtime(AgentRuntimeAction::Restart, nonce))
    }

    /// The late refusal of the held restart `nonce`, shaped as the bridge
    /// reports a failed runtime change: no state of its own, the refusal,
    /// its number. `None` when that restart is not held.
    pub fn refuse_held_restart(
        &mut self,
        nonce: u64,
        refusal: AgentRefusal,
    ) -> Option<DomainEvent> {
        self.held_restarts.remove(&nonce).then_some(DomainEvent::AgentHostUpdated(
            AgentHostStatus {
                state: AgentHostState::Unknown,
                prx_version: None,
                refusal: Some(refusal),
                state_dir: None,
                applied: false,
                nonce,
                changes_runtime: true,
            },
        ))
    }

    /// Adds a record, as the daemon would list it.
    pub fn insert_record(&mut self, record: AgentRecord) {
        self.records.insert(record.agent_anchor.clone(), record);
    }

    /// Answers one effect; `None` for effects this mock does not own.
    pub fn answer(&mut self, effect: &Effect) -> Option<Vec<DomainEvent>> {
        if let Effect::AgentRuntime { action, nonce, .. } = effect {
            if self.restart_unanswered && *action == AgentRuntimeAction::Restart {
                self.held_restarts.insert(*nonce);
                return Some(Vec::new());
            }
            if self.stop_unanswered && *action == AgentRuntimeAction::Stop {
                return Some(Vec::new());
            }
            if let (AgentRuntimeAction::Status, Some(refusal)) = (action, &self.status_refusal) {
                return Some(vec![DomainEvent::AgentHostUpdated(AgentHostStatus {
                    refusal: Some(refusal.clone()),
                    applied: false,
                    nonce: *nonce,
                    changes_runtime: false,
                    ..self.host.clone()
                })]);
            }
            return Some(vec![self.runtime(*action, *nonce)]);
        }
        let method = effect.method()?;
        let body = effect.body()?;
        Some(match method {
            methods::AGENT_CREATE => vec![self.create()],
            methods::AGENT_OPERATION_GET => {
                let request_id = text(body, "operation_id").to_owned();
                vec![DomainEvent::AgentCreationUpdated(self.creation_status(request_id))]
            }
            methods::AGENT_LIST => vec![DomainEvent::AgentsListed {
                records: self.records.values().cloned().collect(),
                journal_cursor: "mock-cursor-1".to_owned(),
            }],
            methods::AGENT_PERSONA_EDIT => self.edit(body, |record| {
                if let Some(persona) = body.get("persona") {
                    record.persona = serde_json::from_value(persona.clone()).ok()?;
                }
                Some(())
            }),
            methods::AGENT_ACCESS_SET => {
                let access: Option<AgentAccess> =
                    body.get("access").and_then(|a| serde_json::from_value(a.clone()).ok());
                self.edit(body, |record| {
                    record.access = access.clone()?;
                    Some(())
                })
            }
            methods::AGENT_DELETE => self.edit(body, |record| {
                record.lifecycle = AgentLifecycle::Retired;
                Some(())
            }),
            methods::AGENT_JOB_PAUSE | methods::AGENT_JOB_RESUME | methods::AGENT_JOB_REMOVE => {
                Vec::new()
            }
            methods::AGENT_JOB_LIST => vec![DomainEvent::AgentJobsUpdated {
                agent: text(body, "agent_anchor").to_owned(),
                jobs: Vec::new(),
            }],
            methods::AGENT_APPROVAL_DECIDE => {
                let id = text(body, "approval_id");
                if id.is_empty() {
                    vec![DomainEvent::AgentApprovalsUpdated(Vec::new())]
                } else {
                    vec![DomainEvent::AgentApprovalEvicted { approval_id: id.to_owned() }]
                }
            }
            methods::AURA_HOST_MANAGE => {
                let action = text(body, "action");
                if action == "models" {
                    vec![DomainEvent::AuraModelsChecked(ramflux_desktop_core::AuraModelsReport {
                        ready: true,
                        mode: ramflux_desktop_core::AuraHostMode::from_wire(text(body, "mode")),
                        near_lang: body.get("near_lang").and_then(Value::as_str).map(str::to_owned),
                        far_lang: body.get("far_lang").and_then(Value::as_str).map(str::to_owned),
                        voice_id: body.get("voice_id").and_then(Value::as_str).map(str::to_owned),
                        problems: Vec::new(),
                        refusal: None,
                    })]
                } else {
                    let state = if action == "stop" {
                        ramflux_desktop_core::AuraHostState::Stopped
                    } else {
                        ramflux_desktop_core::AuraHostState::Running
                    };
                    let ready = state == ramflux_desktop_core::AuraHostState::Running;
                    vec![DomainEvent::AuraHostUpdated(ramflux_desktop_core::AuraHostStatus {
                        state,
                        protocol_version: ramflux_desktop_core::AURA_PROTOCOL_VERSION.to_owned(),
                        baseline_context_tokens: ramflux_desktop_core::AURA_BASELINE_CONTEXT_TOKENS,
                        ready,
                        socket_path: ready.then(|| "/mock/aura-voice.sock".to_owned()),
                        pid: ready.then_some(4242),
                        active_sessions: 0,
                        live_engines: ramflux_desktop_core::AuraLiveEngines {
                            vad: u32::from(ready),
                            asr: u32::from(ready),
                            tts: u32::from(ready),
                            mt: 0,
                            refine: 0,
                        },
                        problems: Vec::new(),
                        refusal: None,
                    })]
                }
            }
            _ => return None,
        })
    }

    fn create(&mut self) -> DomainEvent {
        let request_id = format!("mock-req-{}", self.next_request);
        self.next_request += 1;
        DomainEvent::AgentCreationUpdated(AgentCreation {
            request_id,
            request_hash: "mock-hash".to_owned(),
            state: AgentCreationState::PendingPhone,
            agent_anchor: None,
            expires_at: Some(4_102_444_800),
        })
    }

    fn creation_status(&self, request_id: String) -> AgentCreation {
        let state = AgentCreationState::from_custody_state(&self.custody_state);
        let agent_anchor = (state == AgentCreationState::Created).then(|| "mock-agent".to_owned());
        AgentCreation {
            request_id,
            request_hash: "mock-hash".to_owned(),
            state,
            agent_anchor,
            expires_at: None,
        }
    }

    /// Applies `change` to the record named in the body and answers with it,
    /// or with a refusal of the roster when it is unknown.
    fn edit(
        &mut self,
        body: &Value,
        change: impl FnOnce(&mut AgentRecord) -> Option<()>,
    ) -> Vec<DomainEvent> {
        let anchor = text(body, "agent_anchor").to_owned();
        let Some(record) = self.records.get_mut(&anchor) else {
            return vec![DomainEvent::AgentRosterStateChanged(AgentRosterState::Failed(
                AgentRefusal::Unsupported,
            ))];
        };
        if change(record).is_none() {
            return vec![DomainEvent::AgentRosterStateChanged(AgentRosterState::Failed(
                AgentRefusal::PersonaInvalid,
            ))];
        }
        vec![DomainEvent::AgentRecordUpdated(Box::new(record.clone()))]
    }

    fn runtime(&mut self, action: AgentRuntimeAction, nonce: u64) -> DomainEvent {
        self.host.nonce = nonce;
        self.host.applied =
            matches!(action, AgentRuntimeAction::Install | AgentRuntimeAction::Restart);
        self.host.changes_runtime = action != AgentRuntimeAction::Status;
        self.host.state = match action {
            AgentRuntimeAction::Install | AgentRuntimeAction::Restart => AgentHostState::Running,
            AgentRuntimeAction::Stop => AgentHostState::Stopped,
            AgentRuntimeAction::Uninstall => AgentHostState::Absent,
            AgentRuntimeAction::Status => self.host.state,
        };
        if self.host.state == AgentHostState::Running {
            self.host.prx_version = Some("mock".to_owned());
            self.host.state_dir = Some(std::path::PathBuf::from("/mock/prx"));
        }
        DomainEvent::AgentHostUpdated(self.host.clone())
    }
}

fn text<'a>(body: &'a Value, field: &str) -> &'a str {
    body.get(field).and_then(Value::as_str).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use ramflux_desktop_core::AgentPersona;
    use serde_json::json;

    use super::*;

    fn call(method: &str, body: Value) -> Effect {
        Effect::Call { method: method.to_owned(), body }
    }

    fn record() -> AgentRecord {
        AgentRecord {
            agent_anchor: "agent-1".into(),
            custodian_anchor: "owner".into(),
            persona: AgentPersona::default(),
            lifecycle: AgentLifecycle::Active,
            access: AgentAccess::owner_only(),
            role: "named".into(),
            base: json!({"id": "base-1"}),
            runtime_name: String::new(),
            settings: None,
            voice_call_capable: false,
        }
    }

    #[test]
    fn a_creation_waits_for_the_phone_until_the_script_says_otherwise() {
        let mut mock = MockAgents::default();
        let events = mock.answer(&call(methods::AGENT_CREATE, json!({}))).expect("ours");
        let [DomainEvent::AgentCreationUpdated(created)] = events.as_slice() else {
            panic!("test: a creation update")
        };
        assert_eq!(created.state, AgentCreationState::PendingPhone);

        mock.script_custody_state("complete");
        let status = mock
            .answer(&call(methods::AGENT_OPERATION_GET, json!({"operation_id": "mock-req-1"})))
            .expect("ours");
        let [DomainEvent::AgentCreationUpdated(done)] = status.as_slice() else {
            panic!("test: a status update")
        };
        assert_eq!(done.state, AgentCreationState::Created);
        assert_eq!(done.agent_anchor.as_deref(), Some("mock-agent"));
    }

    #[test]
    fn an_edit_replaces_the_record_and_an_unknown_one_is_refused() {
        let mut mock = MockAgents::default();
        mock.insert_record(record());
        let edit = call(
            methods::AGENT_PERSONA_EDIT,
            json!({"agent_anchor": "agent-1", "persona": {"name": "N", "avatar": "", "responsibility": "R"}}),
        );
        let events = mock.answer(&edit).expect("ours");
        let [DomainEvent::AgentRecordUpdated(updated)] = events.as_slice() else {
            panic!("test: a record update")
        };
        assert_eq!(updated.persona.name, "N");

        let unknown = call(methods::AGENT_DELETE, json!({"agent_anchor": "nope"}));
        assert!(matches!(
            mock.answer(&unknown).expect("ours").as_slice(),
            [DomainEvent::AgentRosterStateChanged(AgentRosterState::Failed(_))]
        ));
    }

    #[test]
    fn a_status_read_answers_each_scripted_host_state() {
        let mut mock = MockAgents::default();
        for state in [
            AgentHostState::Running,
            AgentHostState::Stopped,
            AgentHostState::Starting,
            AgentHostState::Unreachable,
        ] {
            mock.script_host_state(state);
            let effect = Effect::AgentRuntime {
                action: AgentRuntimeAction::Status,
                provider: String::new(),
                model: String::new(),
                key: None,
                nonce: 1,
                confirmed_path: None,
            };
            assert!(matches!(
                mock.answer(&effect).expect("ours").as_slice(),
                [DomainEvent::AgentHostUpdated(status)] if status.state == state
                    && status.refusal.is_none()
            ));
        }
    }

    #[test]
    fn an_unanswered_stop_gets_no_answer_until_it_is_scripted_back() {
        let mut mock = MockAgents::default();
        mock.script_host_state(AgentHostState::Running);
        mock.script_stop_unanswered(true);
        let stop = Effect::AgentRuntime {
            action: AgentRuntimeAction::Stop,
            provider: String::new(),
            model: String::new(),
            key: None,
            nonce: 4,
            confirmed_path: None,
        };
        assert_eq!(mock.answer(&stop), Some(Vec::new()));
        mock.script_stop_unanswered(false);
        assert!(matches!(
            mock.answer(&stop).expect("ours").as_slice(),
            [DomainEvent::AgentHostUpdated(status)] if status.nonce == 4
        ));
    }

    #[test]
    fn an_unanswered_restart_gets_no_answer_but_a_status_read_does() {
        let mut mock = MockAgents::default();
        mock.script_host_state(AgentHostState::Running);
        mock.script_restart_unanswered(true);
        let effect = |action| Effect::AgentRuntime {
            action,
            provider: String::new(),
            model: String::new(),
            key: None,
            nonce: 3,
            confirmed_path: None,
        };
        assert_eq!(mock.answer(&effect(AgentRuntimeAction::Restart)), Some(Vec::new()));
        assert!(matches!(
            mock.answer(&effect(AgentRuntimeAction::Status)).expect("ours").as_slice(),
            [DomainEvent::AgentHostUpdated(status)] if status.nonce == 3
        ));
        // The held restart answers late, once: running, applied, its own number.
        assert!(matches!(
            mock.answer_held_restart(),
            Some(DomainEvent::AgentHostUpdated(status)) if status.nonce == 3
                && status.applied
                && status.state == AgentHostState::Running
                && status.state_dir.is_some()
        ));
        assert_eq!(mock.answer_held_restart(), None);
    }

    #[test]
    fn held_restarts_answer_or_refuse_by_number() {
        let mut mock = MockAgents::default();
        mock.script_restart_unanswered(true);
        let restart = |nonce| Effect::AgentRuntime {
            action: AgentRuntimeAction::Restart,
            provider: String::new(),
            model: String::new(),
            key: None,
            nonce,
            confirmed_path: None,
        };
        for nonce in [1, 3, 5] {
            assert_eq!(mock.answer(&restart(nonce)), Some(Vec::new()));
        }
        assert!(matches!(
            mock.answer_held_restart_of(3),
            Some(DomainEvent::AgentHostUpdated(status)) if status.nonce == 3
                && status.changes_runtime
                && status.adoptable().is_some()
        ));
        assert_eq!(mock.answer_held_restart_of(3), None, "answered once");
        assert!(matches!(
            mock.refuse_held_restart(5, AgentRefusal::PrxSpawn),
            Some(DomainEvent::AgentHostUpdated(status)) if status.nonce == 5
                && status.changes_runtime
                && status.refusal == Some(AgentRefusal::PrxSpawn)
                && status.adoptable().is_none()
        ));
        // The oldest held restart is the one answered without a number.
        assert!(matches!(
            mock.answer_held_restart(),
            Some(DomainEvent::AgentHostUpdated(status)) if status.nonce == 1
        ));
        assert_eq!(mock.answer_held_restart(), None);
    }

    #[test]
    fn a_scripted_refusal_answers_the_status_read_under_its_number() {
        let mut mock = MockAgents::default();
        mock.script_host_state(AgentHostState::Running);
        mock.script_status_refusal(Some(AgentRefusal::PrxUnavailable));
        let effect = Effect::AgentRuntime {
            action: AgentRuntimeAction::Status,
            provider: String::new(),
            model: String::new(),
            key: None,
            nonce: 7,
            confirmed_path: None,
        };
        assert!(matches!(
            mock.answer(&effect).expect("ours").as_slice(),
            [DomainEvent::AgentHostUpdated(status)] if status.nonce == 7
                && status.refusal == Some(AgentRefusal::PrxUnavailable)
                && !status.applied
        ));
    }

    #[test]
    fn runtime_actions_answer_in_process_and_other_methods_are_not_ours() {
        let mut mock = MockAgents::default();
        let effect = Effect::AgentRuntime {
            action: AgentRuntimeAction::Install,
            provider: "p".into(),
            model: "m".into(),
            key: None,
            nonce: 1,
            confirmed_path: None,
        };
        assert!(matches!(
            mock.answer(&effect).expect("ours").as_slice(),
            [DomainEvent::AgentHostUpdated(status)] if status.state == AgentHostState::Running
        ));
        assert!(mock.answer(&call("x", json!({}))).is_none());
    }
}
