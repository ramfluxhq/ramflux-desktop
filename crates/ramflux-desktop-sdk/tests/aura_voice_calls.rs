// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Adversarial FakeBus integration tests for Aura Phase 3:
//! - `aura.host.manage` (`status`, `models`, confirmed `start`/`stop`, unready
//!   problems fail-closed, and pre-upgrade `UnknownMethod` fail-closed);
//! - Per-agent `voice_enabled`, `voice_preset`, and `voice_call_capable` union
//!   gating audio calls (`video == false`) while strictly refusing video calls;
//! - `call.media.set_translation` fail-closed refusal vs accepted activation,
//!   in-place `"call.translation"` provisional -> final subtitle deduplication,
//!   6-clause sliding window, and teardown on call end.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use common::*;
use parking_lot::Mutex;
use ramflux_desktop_core::{
    AURA_BASELINE_CONTEXT_TOKENS, AccountId, AgentAccess, AgentChange, AgentConfig,
    AgentCreateRequest, AgentPersona, AgentTools, AuraHostMode, AuraHostState,
    AuraRuntimeManageAction, CallId, CallState, CallTranslationLane, CallTranslationMixPolicy,
    ConfirmationIssuer, ContextId, Intent, IntentError, IntentKind, ParticipantId, Source as _,
    Timestamp, VoicePresetChange, handle_intent, methods,
};
use ramflux_desktop_sdk::SdkHub;
use serde_json::{Value, json};

#[test]
fn aura_host_manage_fail_closed_on_unknown_method_and_problems_and_confirmed_start_stop() {
    let unknown_mode = Arc::new(AtomicBool::new(true));
    let report_problem = Arc::new(AtomicBool::new(true));
    let seen_aura_bodies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));

    let unknown_bus = Arc::clone(&unknown_mode);
    let problem_bus = Arc::clone(&report_problem);
    let bodies_bus = Arc::clone(&seen_aura_bodies);

    let bus_path = socket_path("aura-host-manage");
    let _fake = FakeBus::start(&bus_path, move |method, _, body| match method {
        "aura.host.manage" => {
            bodies_bus.lock().push(body.clone());
            if unknown_bus.load(Ordering::SeqCst) {
                return Reply::Error(
                    "LocalBus",
                    "unsupported local bus method: aura.host.manage".to_owned(),
                );
            }
            match body["action"].as_str().unwrap_or("status") {
                "models" => {
                    if problem_bus.load(Ordering::SeqCst) {
                        Reply::Ok(json!({
                            "ready": true,
                            "mode": body["mode"].as_str().unwrap_or("agent_work"),
                            "near_lang": body["near_lang"],
                            "far_lang": body["far_lang"],
                            "problems": [{
                                "role": "asr",
                                "slot": "primary",
                                "kind": "model_not_installed",
                                "message": "Required speech recognition model is missing",
                                "model_id": "qwen3-asr-0.6b",
                                "size_bytes": 1_288_490_188_u64
                            }]
                        }))
                    } else {
                        Reply::Ok(json!({
                            "ready": true,
                            "mode": body["mode"].as_str().unwrap_or("agent_work"),
                            "near_lang": body["near_lang"],
                            "far_lang": body["far_lang"],
                            "problems": []
                        }))
                    }
                }
                "start" => {
                    assert_eq!(
                        body.get("confirmed").and_then(Value::as_bool),
                        Some(true),
                        "aura.host.manage start must send confirmed: true"
                    );
                    Reply::Ok(json!({
                        "state": "running",
                        "protocol_version": "aura-voice-rpc/v1",
                        "baseline_context_tokens": AURA_BASELINE_CONTEXT_TOKENS,
                        "ready": !problem_bus.load(Ordering::SeqCst),
                        "pid": 4242,
                        "active_sessions": 1,
                        "live_engines": { "vad": 1, "asr": 1, "tts": 1, "mt": 1, "refine": 1 },
                        "problems": if problem_bus.load(Ordering::SeqCst) {
                            json!([{
                                "role": "asr",
                                "slot": "primary",
                                "kind": "model_not_installed",
                                "message": "Required speech recognition model is missing",
                                "model_id": "qwen3-asr-0.6b",
                                "size_bytes": 1_288_490_188_u64
                            }])
                        } else {
                            json!([])
                        }
                    }))
                }
                "stop" => {
                    assert_eq!(
                        body.get("confirmed").and_then(Value::as_bool),
                        Some(true),
                        "aura.host.manage stop must send confirmed: true"
                    );
                    Reply::Ok(json!({
                        "state": "stopped",
                        "protocol_version": "aura-voice-rpc/v1",
                        "baseline_context_tokens": 0,
                        "pid": 0,
                        "ready": false,
                        "active_sessions": 0,
                        "live_engines": { "vad": 0, "asr": 0, "tts": 0, "mt": 0, "refine": 0 },
                        "problems": []
                    }))
                }
                _ => Reply::Ok(json!({
                    "state": "running",
                    "protocol_version": "aura-voice-rpc/v1",
                    "baseline_context_tokens": AURA_BASELINE_CONTEXT_TOKENS,
                    "ready": true,
                    "pid": 4242,
                    "active_sessions": 0,
                    "live_engines": { "vad": 1, "asr": 1, "tts": 1, "mt": 0, "refine": 0 },
                    "problems": if problem_bus.load(Ordering::SeqCst) {
                        json!([{
                            "role": "tts",
                            "slot": "primary",
                            "kind": "checksum_mismatch",
                            "message": "Synthesis weights failed verification",
                            "model_id": "qwen3-tts-0.6b",
                            "size_bytes": 987_654_321_u64
                        }])
                    } else {
                        json!([])
                    }
                })),
            }
        }
        other => fixture(other),
    });

    let hub_handle = hub(&bus_path);
    let mut fed =
        Fed::woken(hub_handle.account_source(AccountId::new("acct-main")), hub_handle.wake());
    fed.until("connected", |s, _| s.accounts().next().is_some());

    // 1. NEGATIVE CONTROL: UnknownMethod maps fail-closed to `Unready` with refusal (never fake Running!).
    for effect in
        handle_intent(&fed.store, Intent::human(IntentKind::AuraRuntimeStatus), Timestamp(100))
            .expect("AuraRuntimeStatus allowed")
    {
        fed.source.submit(effect);
    }
    fed.until("unknown-method unready status", |s, _| {
        s.aura_host().is_some_and(|h| h.refusal.as_deref() == Some("backend.aura.unsupported"))
    });
    let status = fed.store.aura_host().expect("aura host status");
    assert!(!status.effective_ready());
    assert_eq!(status.display_state(), AuraHostState::Unready);

    // 2. NEGATIVE CONTROL: Even if daemon reports `"state": "running"` and `"ready": true`,
    // non-empty `problems` MUST downgrade `effective_ready()` to false and `display_state()` to `Unready`!
    unknown_mode.store(false, Ordering::SeqCst);
    for effect in
        handle_intent(&fed.store, Intent::human(IntentKind::AuraRuntimeStatus), Timestamp(200))
            .expect("AuraRuntimeStatus")
    {
        fed.source.submit(effect);
    }
    fed.until("problem-bearing status", |s, _| {
        s.aura_host().is_some_and(|h| h.problems.len() == 1 && h.refusal.is_none())
    });
    let status = fed.store.aura_host().expect("status");
    assert_eq!(
        status.state,
        AuraHostState::Unready,
        "translator downgrades running+problems to Unready"
    );
    assert!(!status.effective_ready(), "non-empty problems must fail closed");
    assert_eq!(status.display_state(), AuraHostState::Unready);
    assert_eq!(status.problems[0].model_id, "qwen3-tts-0.6b");

    // Model check with problems also fails closed (`!effective_ready()`).
    for effect in handle_intent(
        &fed.store,
        Intent::human(IntentKind::AuraRuntimeCheckModels {
            mode: AuraHostMode::CallTranslation,
            near_lang: Some("zh".into()),
            far_lang: Some("en".into()),
            voice_id: Some("alloy".into()),
        }),
        Timestamp(300),
    )
    .expect("check models")
    {
        fed.source.submit(effect);
    }
    fed.until("models report with problem", |s, _| s.aura_models_report().is_some());
    let report = fed.store.aura_models_report().expect("models report");
    assert!(!report.effective_ready(), "models report with problem must fail closed");
    assert_eq!(report.mode, AuraHostMode::CallTranslation);
    assert_eq!(report.problems[0].model_id, "qwen3-asr-0.6b");

    // 3. Unconfirmed `AuraRuntimeManage` is held behind `RequireConfirmation`;
    // confirmed `Start` sends `{"action": "start", "confirmed": true}` and reaches `Running` when problems clear!
    let unconfirmed = handle_intent(
        &fed.store,
        Intent::human(IntentKind::AuraRuntimeManage { action: AuraRuntimeManageAction::Start }),
        Timestamp(400),
    )
    .expect("unconfirmed requires confirmation");
    assert!(
        matches!(
            unconfirmed.as_slice(),
            [ramflux_desktop_core::Effect::RequireConfirmation { .. }]
        ),
        "unconfirmed Start must require human confirmation"
    );

    let issuer = ConfirmationIssuer::new();
    report_problem.store(false, Ordering::SeqCst);
    for effect in handle_intent(
        &fed.store,
        Intent::human(IntentKind::AuraRuntimeManage { action: AuraRuntimeManageAction::Start })
            .confirmed_by_human(issuer.issue_tap()),
        Timestamp(450),
    )
    .expect("confirmed start")
    {
        fed.source.submit(effect);
    }
    fed.until("healthy running aura host", |s, _| {
        s.aura_host().is_some_and(ramflux_desktop_core::AuraHostStatus::effective_ready)
    });
    let healthy = fed.store.aura_host().expect("healthy");
    assert_eq!(healthy.display_state(), AuraHostState::Running);
    assert_eq!(healthy.baseline_context_tokens, AURA_BASELINE_CONTEXT_TOKENS);

    for effect in handle_intent(
        &fed.store,
        Intent::human(IntentKind::AuraRuntimeManage { action: AuraRuntimeManageAction::Stop })
            .confirmed_by_human(issuer.issue_tap()),
        Timestamp(500),
    )
    .expect("confirmed stop")
    {
        fed.source.submit(effect);
    }
    fed.until("stopped aura host", |s, _| {
        s.aura_host().is_some_and(|h| h.display_state() == AuraHostState::Stopped)
    });
    let stopped = fed.store.aura_host().expect("stopped aura host");
    assert_eq!(stopped.pid, None, "stopped pid: 0 on wire must decode as None");
    assert_eq!(
        stopped.baseline_context_tokens, AURA_BASELINE_CONTEXT_TOKENS,
        "stopped baseline_context_tokens: 0 on wire must normalize to 1,048,576 target"
    );

    // Negative control: a RUNNING host reporting `baseline_context_tokens: 0` still fails closed
    // to `Unready` without masking the degraded `0` token count!
    let degraded_running = ramflux_desktop_sdk::translate::agents::aura_host_status_of(&json!({
        "state": "running",
        "protocol_version": "aura-voice-rpc/v1",
        "baseline_context_tokens": 0,
        "pid": 4242,
        "ready": true,
        "problems": []
    }));
    assert_eq!(degraded_running.state, AuraHostState::Unready);
    assert!(!degraded_running.effective_ready());
    assert_eq!(degraded_running.baseline_context_tokens, 0);

    // Offline socket refusal `"rfa-voice-host socket is not running"` maps cleanly to `backend.aura.unready`.
    let offline_refusal = ramflux_desktop_sdk::translate::agents::aura_models_refusal(
        &json!({ "action": "models", "mode": "agent_work" }),
        &ramflux_desktop_sdk::bus::BusError::daemon(
            "ValidationFailed",
            "rfa-voice-host socket is not running",
        ),
    );
    assert!(!offline_refusal.effective_ready());
    assert_eq!(offline_refusal.refusal.as_deref(), Some("backend.aura.unready"));

    let actions: Vec<String> = seen_aura_bodies
        .lock()
        .iter()
        .filter_map(|b| b["action"].as_str().map(str::to_owned))
        .collect();
    assert!(actions.contains(&"start".to_owned()) && actions.contains(&"stop".to_owned()));
}

#[test]
fn agent_voice_capability_gates_audio_vs_video_calls_and_translation_subtitles_update_in_place() {
    let agent_voice_capable = Arc::new(AtomicBool::new(false));
    let refuse_translation = Arc::new(AtomicBool::new(true));
    let seen_requests: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));

    let capable_bus = Arc::clone(&agent_voice_capable);
    let refuse_tr_bus = Arc::clone(&refuse_translation);
    let seen_bus = Arc::clone(&seen_requests);

    let bus_path = socket_path("aura-calls-and-translation");
    let fake = FakeBus::start(&bus_path, move |method, _, body| {
        seen_bus.lock().push((method.to_owned(), body.clone()));
        match method {
            "daemon.status" => {
                let mut status = frames()["daemon.status"].clone();
                status["capabilities"]["call_video_transport"] = json!(true);
                Reply::Ok(status)
            }
            "conversation.directory" => {
                let mut dir = frames()["conversation.directory"].clone();
                dir["conversations"].as_array_mut().expect("conversations").push(json!({
                    "id": "dm-orbit",
                    "kind": "direct",
                    "title": "Orbit",
                    "participants": ["principal-agent-orbit", "principal-me"],
                    "self_principal_id": "principal-me",
                    "archived": false,
                    "hidden": false,
                    "unread_count": 0,
                    "is_unread": false,
                    "muted": false,
                    "disappearing": null,
                    "direct_route": {
                        "recipient_principal_commitment": "AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwM",
                        "recipient_device_ids": ["device-orbit"],
                        "target_delivery_id": "target-orbit",
                        "federation": null
                    }
                }));
                Reply::Ok(dir)
            }
            "contact.list" => {
                let mut contacts = frames()["contact.list"].clone();
                contacts["contacts"].as_array_mut().expect("contacts").push(json!({
                    "link_id": "link-orbit",
                    "requester_id": "principal-me",
                    "target_id": "principal-agent-orbit",
                    "state": "accepted",
                    "blocked": false,
                    "peer_kind": "agent",
                    "voice_call_capable": false
                }));
                Reply::Ok(contacts)
            }
            "identity.directory" => {
                let mut idents = frames()["identity.directory"].clone();
                idents["identities"].as_array_mut().expect("identities").push(json!({
                    "principal_id": "principal-agent-orbit",
                    "display_name": "Orbit",
                    "peer_kind": "agent",
                    "ai_flag": true,
                    "trust_state": "verified",
                    "voice_call_capable": false,
                    "devices": [{
                        "device_id": "device-orbit",
                        "target_delivery_id": "target-orbit",
                        "federation": null
                    }]
                }));
                Reply::Ok(idents)
            }
            "agent.catalog" => Reply::Ok(json!({
                "prx_version": "0.9.27",
                "revision": "cat-1",
                "models": [],
                "tools": [],
                "default_autonomy": "full",
                "reserved_names": []
            })),
            "agent.approval.list" => Reply::Ok(json!({ "approvals": [] })),
            "aura.host.manage" => Reply::Ok(json!({
                "state": "running",
                "protocol_version": "aura-voice-rpc/v1",
                "baseline_context_tokens": AURA_BASELINE_CONTEXT_TOKENS,
                "ready": true,
                "problems": []
            })),
            "agent.list" => Reply::Ok(json!({
                "page": {
                    "records": [{
                        "agent_anchor": "agent-orbit",
                        "custodian_anchor": "principal-me",
                        "lifecycle": "U",
                        "role": "named",
                        "persona": {
                            "name": "Orbit",
                            "avatar": "preset:spark:teal",
                            "responsibility": "Voice assistant"
                        },
                        "access": { "dm": "owner", "group_inviters": "owner", "allowed_humans": [] },
                        "base": { "id": "base-orbit" },
                        "voice_call_capable": capable_bus.load(Ordering::SeqCst),
                        "config": {
                            "provider": "anthropic",
                            "model": "claude-sonnet-4",
                            "autonomy": "full",
                            "enabled": true,
                            "voice_enabled": capable_bus.load(Ordering::SeqCst),
                            "voice_preset": "nova",
                            "revision": "rev-1"
                        }
                    }],
                    "journal_cursor": "cur-1"
                }
            })),
            "agent.create" => Reply::Ok(json!({
                "custody": {
                    "request_id": "req-create-1",
                    "state": "authorization_pending"
                }
            })),
            "agent.update" => Reply::Ok(json!({
                "agent_anchor": body["agent_anchor"],
                "voice_call_capable": body["voice_enabled"].as_bool().unwrap_or(true),
                "revision": "rev-2",
                "config": {
                    "provider": "anthropic",
                    "model": "claude-sonnet-4",
                    "autonomy": "full",
                    "enabled": true,
                    "voice_enabled": body["voice_enabled"].as_bool().unwrap_or(true),
                    "voice_preset": body["voice_preset"].as_str().unwrap_or("alloy"),
                    "revision": "rev-2"
                }
            })),
            "call.list" => Reply::Ok(json!({ "calls": [] })),
            "call.invite" => Reply::Ok(json!({
                "call_id": "call-orbit-1",
                "conversation_id": body["conversation_id"],
                "peer_id": "principal-agent-orbit",
                "caller_principal_id": "principal-me",
                "direction": "outgoing",
                "state": "active",
                "seq": 2,
                "created_at": 1_000,
                "answered_at": 1_100,
                "video": { "offered": false, "negotiated": false }
            })),
            "call.media.set_translation" => {
                if refuse_tr_bus.load(Ordering::SeqCst) {
                    Reply::Error("models_unready", "models_unready: missing qwen3-mt".to_owned())
                } else if body["enabled"].as_bool() == Some(true) {
                    Reply::Ok(json!({
                        "call_id": body["call_id"],
                        "enabled": true,
                        "session_id": "tr-sess-1",
                        "near_lang": body["near_lang"],
                        "far_lang": body["far_lang"],
                        "near_mix_policy": body["near_mix_policy"],
                        "far_mix_policy": body["far_mix_policy"],
                        "voice_id": body["voice_id"]
                    }))
                } else {
                    Reply::Ok(json!({
                        "call_id": body["call_id"],
                        "enabled": false
                    }))
                }
            }
            "call.hangup" => Reply::Ok(json!({
                "call_id": body["call_id"],
                "conversation_id": "dm-orbit",
                "peer_id": "principal-agent-orbit",
                "caller_principal_id": "principal-me",
                "direction": "outgoing",
                "state": "ended",
                "end_reason": "completed",
                "seq": 5,
                "created_at": 1_000,
                "answered_at": 1_100,
                "ended_at": 4_000
            })),
            other => fixture(other),
        }
    });
    fake.enable_stream();

    let mut cfg = config(&bus_path);
    cfg.call_api = true;
    let hub_handle = SdkHub::start(cfg).expect("bridge");
    let mut fed =
        Fed::woken(hub_handle.account_source(AccountId::new("acct-main")), hub_handle.wake());
    fed.until("dm-orbit loaded", |s, _| s.context(&ContextId::new("dm-orbit")).is_some());
    for effect in
        handle_intent(&fed.store, Intent::human(IntentKind::AgentCatalogRefresh), Timestamp(900))
            .expect("refresh agent catalog & roster")
    {
        fed.source.submit(effect);
    }
    fed.until("agent-orbit loaded and stream active", |s, _| {
        s.agent("agent-orbit").is_some() && fake.streaming("acct-main")
    });

    let dm_orbit = ContextId::new("dm-orbit");
    let orbit_pid = ParticipantId::new("principal-agent-orbit");

    // 1. NEGATIVE CONTROL: `voice_call_capable = false` refuses BOTH audio and video calls to Agent!
    assert!(!fed.store.participant_voice_call_capable(&orbit_pid));
    assert_eq!(
        handle_intent(
            &fed.store,
            Intent::human(IntentKind::StartCall { context_id: dm_orbit.clone(), video: false }),
            Timestamp(1_000),
        )
        .err(),
        Some(IntentError::AgentVoiceCallUnsupported(orbit_pid.clone()))
    );
    assert_eq!(
        handle_intent(
            &fed.store,
            Intent::human(IntentKind::StartCall { context_id: dm_orbit.clone(), video: true }),
            Timestamp(1_000),
        )
        .err(),
        Some(IntentError::AgentVideoCallUnsupported(orbit_pid.clone()))
    );

    // 2. `agent.create` and `agent.update` validate `voice_preset` and forward `voice_enabled` + `voice_preset`.
    let bad_update = handle_intent(
        &fed.store,
        Intent::human(IntentKind::AgentUpdate {
            owner_id: AccountId::new("acct-main"),
            agent: "agent-orbit".into(),
            revision: Some("rev-1".into()),
            change: AgentChange {
                voice_enabled: Some(true),
                voice_preset: VoicePresetChange::Set("bad preset!".into()),
                ..AgentChange::default()
            },
            confirm_high_risk: false,
        }),
        Timestamp(1_050),
    );
    assert!(bad_update.is_err(), "invalid voice_preset with spaces/! must be rejected by policy");

    agent_voice_capable.store(true, Ordering::SeqCst);
    for effect in handle_intent(
        &fed.store,
        Intent::human(IntentKind::AgentUpdate {
            owner_id: AccountId::new("acct-main"),
            agent: "agent-orbit".into(),
            revision: Some("rev-1".into()),
            change: AgentChange {
                voice_enabled: Some(true),
                voice_preset: VoicePresetChange::Set("serene".into()),
                ..AgentChange::default()
            },
            confirm_high_risk: false,
        }),
        Timestamp(1_100),
    )
    .expect("valid agent.update")
    {
        fed.source.submit(effect);
    }
    fed.until("agent voice_call_capable enabled via union", |s, _| {
        s.participant_voice_call_capable(&orbit_pid)
    });

    let issuer = ConfirmationIssuer::new();
    for effect in handle_intent(
        &fed.store,
        Intent::human(IntentKind::AgentCreate {
            owner_id: AccountId::new("acct-main"),
            request: AgentCreateRequest {
                persona: AgentPersona {
                    name: "Echo".into(),
                    avatar: "preset:spark:teal".into(),
                    responsibility: "Realtime translator".into(),
                },
                config: AgentConfig {
                    provider: "anthropic".into(),
                    model: "claude-sonnet-4".into(),
                    autonomy: "full".into(),
                    tools: AgentTools::All,
                    prompt: None,
                    max_concurrent_turns: 2,
                    max_cost_per_day_cents: 500,
                    voice_enabled: true,
                    voice_preset: Some("alloy".into()),
                },
                access: AgentAccess::owner_only(),
            },
        })
        .confirmed_by_human(issuer.issue_tap()),
        Timestamp(1_150),
    )
    .expect("agent.create with voice config")
    {
        fed.source.submit(effect);
    }
    fed.until("agent.create dispatched", |s, _| s.agent_creations().next().is_some());
    {
        let guard = seen_requests.lock();
        let (_, update_body) =
            guard.iter().find(|(m, _)| m == methods::AGENT_UPDATE).expect("agent.update sent");
        assert_eq!(update_body["voice_enabled"], json!(true));
        assert_eq!(update_body["voice_preset"], json!("serene"));

        let (_, create_body) =
            guard.iter().find(|(m, _)| m == methods::AGENT_CREATE).expect("agent.create sent");
        assert_eq!(create_body["config"]["voice_enabled"], json!(true));
        assert_eq!(create_body["config"]["voice_preset"], json!("alloy"));
    }

    // 3. POSITIVE & NEGATIVE CALL GATE: With `voice_call_capable = true`, video calls are STILL refused,
    // while audio calls (`video: false`) succeed!
    assert_eq!(
        handle_intent(
            &fed.store,
            Intent::human(IntentKind::StartCall { context_id: dm_orbit.clone(), video: true }),
            Timestamp(1_200),
        )
        .err(),
        Some(IntentError::AgentVideoCallUnsupported(orbit_pid.clone()))
    );

    for effect in handle_intent(
        &fed.store,
        Intent::human(IntentKind::StartCall { context_id: dm_orbit.clone(), video: false }),
        Timestamp(1_250),
    )
    .expect("audio call to voice-capable agent allowed")
    {
        fed.source.submit(effect);
    }
    let call_id = CallId::new("call-orbit-1");
    fed.until("active agent audio call", |s, _| {
        s.call(&call_id).is_some_and(|c| c.state == CallState::Active)
    });

    // Mid-call video upgrade on an Agent call is ALSO refused!
    assert_eq!(
        handle_intent(
            &fed.store,
            Intent::human(IntentKind::SetCallVideo { call_id: call_id.clone(), enabled: true }),
            Timestamp(1_300),
        )
        .err(),
        Some(IntentError::AgentVideoCallUnsupported(orbit_pid))
    );

    // 4. NEGATIVE CONTROL: `call.media.set_translation` refusal keeps `enabled == false` with `last_error`!
    for effect in handle_intent(
        &fed.store,
        Intent::human(IntentKind::SetCallTranslation {
            call_id: call_id.clone(),
            enabled: true,
            near_lang: Some("zh".into()),
            far_lang: Some("en".into()),
            near_mix_policy: Some(CallTranslationMixPolicy::DuckOriginal),
            far_mix_policy: Some(CallTranslationMixPolicy::DuckOriginal),
            voice_id: Some("serene".into()),
            peer_voice_cloning: Some(false),
        }),
        Timestamp(1_400),
    )
    .expect("set_translation intent")
    {
        fed.source.submit(effect);
    }
    fed.until("refused translation recorded fail-closed", |s, _| {
        s.call_translation(&call_id).is_some_and(|t| t.last_error.is_some())
    });
    let refused_state = fed.store.call_translation(&call_id).expect("translation state");
    assert!(!refused_state.enabled, "refused set_translation must keep enabled == false");

    // 5. POSITIVE CONTROL: Accepted `set_translation` + `"call.translation"` provisional -> final
    // updates in place without duplicates, enforces 6-clause window, and clears on hangup!
    refuse_translation.store(false, Ordering::SeqCst);
    for effect in handle_intent(
        &fed.store,
        Intent::human(IntentKind::SetCallTranslation {
            call_id: call_id.clone(),
            enabled: true,
            near_lang: Some("zh".into()),
            far_lang: Some("en".into()),
            near_mix_policy: Some(CallTranslationMixPolicy::TranslationOnly),
            far_mix_policy: Some(CallTranslationMixPolicy::DuckOriginal),
            voice_id: Some("serene".into()),
            peer_voice_cloning: None,
        }),
        Timestamp(1_500),
    )
    .expect("accepted set_translation")
    {
        fed.source.submit(effect);
    }
    fed.until("translation enabled", |s, _| {
        s.call_translation(&call_id).is_some_and(|t| t.enabled && t.last_error.is_none())
    });

    // Provisional subtitle on `(far, segment 1, clause 0)`:
    fake.publish(
        "acct-main",
        "call.translation",
        json!({
            "call_id": "call-orbit-1",
            "session_id": "tr-sess-1",
            "source_lane": "far",
            "target_lane": "near",
            "near_lang": "zh",
            "far_lang": "en",
            "segment_id": 1,
            "clause_index": 0,
            "src_text": "Checking deployment",
            "dst_text": "\u{6b63}\u{5728}\u{68c0}\u{67e5}\u{90e8}\u{7f72}",
            "provisional": true
        }),
    );
    fed.until("provisional subtitle", |s, _| s.call_translation_subtitles(&call_id).len() == 1);
    assert!(fed.store.call_translation_subtitles(&call_id)[0].provisional);

    // Final subtitle on the SAME `(far, segment 1, clause 0)` updates in place (len stays 1!).
    fake.publish(
        "acct-main",
        "call.translation",
        json!({
            "call_id": "call-orbit-1",
            "session_id": "tr-sess-1",
            "source_lane": "far",
            "target_lane": "near",
            "near_lang": "zh",
            "far_lang": "en",
            "segment_id": 1,
            "clause_index": 0,
            "src_text": "Checking deployment logs now.",
            "dst_text": "\u{73b0}\u{5728}\u{6b63}\u{5728}\u{68c0}\u{67e5}\u{90e8}\u{7f72}\u{65e5}\u{5fd7}\u{3002}",
            "provisional": false
        }),
    );
    fed.until("final subtitle replaces provisional", |s, _| {
        s.call_translation_subtitles(&call_id)
            .first()
            .is_some_and(|c| !c.provisional && c.src_text == "Checking deployment logs now.")
    });
    assert_eq!(
        fed.store.call_translation_subtitles(&call_id).len(),
        1,
        "provisional -> final must update in place without duplicate clauses"
    );

    // Push 6 more distinct clauses (segments 2..=7) to verify the 6-clause bounded window:
    for seg in 2_u64..=7 {
        fake.publish(
            "acct-main",
            "call.translation",
            json!({
                "call_id": "call-orbit-1",
                "session_id": "tr-sess-1",
                "source_lane": "near",
                "target_lane": "far",
                "near_lang": "zh",
                "far_lang": "en",
                "segment_id": seg,
                "clause_index": 0,
                "src_text": format!("segment-{seg}"),
                "dst_text": format!("translated-{seg}"),
                "provisional": false
            }),
        );
    }
    fed.until("6-clause sliding window", |s, _| {
        s.call_translation_subtitles(&call_id).last().is_some_and(|c| c.segment_id == 7)
    });
    let clauses = fed.store.call_translation_subtitles(&call_id);
    assert_eq!(clauses.len(), 6, "bounded 6-clause window");
    assert_eq!(clauses[0].segment_id, 2);
    assert_eq!(clauses[0].source_lane, CallTranslationLane::Near);

    // Hang up clears both `call_translation` and `call_translation_subtitles`!
    for effect in handle_intent(
        &fed.store,
        Intent::human(IntentKind::HangUpCall { call_id: call_id.clone() }),
        Timestamp(2_000),
    )
    .expect("hang up")
    {
        fed.source.submit(effect);
    }
    fed.until("call ended clears translation", |s, _| {
        s.call(&call_id).is_some_and(|c| c.state.is_ended())
    });
    assert!(fed.store.call_translation(&call_id).is_none());
    assert!(fed.store.call_translation_subtitles(&call_id).is_empty());
}

#[test]
fn principal_participant_linked_by_root_commitment_toggles_voice_call_live_on_agent_update() {
    let voice_on = Arc::new(AtomicBool::new(false));
    let voice_bus = Arc::clone(&voice_on);

    let agent_anchor = "8RhfVrE9rW-zBDb9h6619zbtl9N0CGQNLY32D-Ay1vY";
    let agent_principal = "principal-g_nnUTvSsM3bjVwrKvIjC_DiAa3Ue2vycKoZB86boyY";
    let dm_ctx_str = "dm:dZJZneH8KvI1gUEhTdk_GFxprXrAMZGXppGU8nEXBI4";

    let bus_path = socket_path("aura-principal-root-commitment");
    let fake = FakeBus::start(&bus_path, move |method, _, body| match method {
        "daemon.status" => {
            let mut status = frames()["daemon.status"].clone();
            status["capabilities"]["call_video_transport"] = json!(true);
            Reply::Ok(status)
        }
        "conversation.directory" => {
            let mut dir = frames()["conversation.directory"].clone();
            dir["conversations"].as_array_mut().expect("conversations").push(json!({
                "id": dm_ctx_str,
                "kind": "direct",
                "title": "QA-Bot-R4",
                "participants": [agent_principal, "principal-me"],
                "self_principal_id": "principal-me",
                "archived": false,
                "hidden": false,
                "unread_count": 0,
                "is_unread": false,
                "muted": false,
                "disappearing": null,
                "preview": null,
                "last_activity": 1_790_000_200,
                "direct_route": {
                    "recipient_principal_commitment": agent_anchor,
                    "recipient_device_ids": ["dev-qabot-1"],
                    "target_delivery_id": "del-qabot-1"
                }
            }));
            Reply::Ok(dir)
        }
        "identity.directory" => Reply::Ok(json!({
            "identities": [
                {
                    "principal_id": "principal-me",
                    "display_name": "Alex",
                    "kind": "human",
                    "kind_verified": true,
                    "contact_identity_commitment": "c-me-root-000000000000000000000000000000000",
                    "is_self": true,
                    "devices": [{
                        "device_id": "dev-me-1",
                        "signing_public_key": "pk-me",
                        "target_delivery_id": "del-me"
                    }]
                },
                {
                    "principal_id": agent_principal,
                    "display_name": "QA-Bot-R4",
                    "kind": "headless_ai",
                    "kind_verified": true,
                    "verified_classification": "ai_agent",
                    "contact_identity_commitment": agent_anchor,
                    "is_self": false,
                    "voice_call_capable": false,
                    "devices": [{
                        "device_id": "dev-qabot-1",
                        "signing_public_key": "pk-qabot",
                        "target_delivery_id": "del-qabot-1"
                    }]
                }
            ]
        })),
        "contact.list" => Reply::Ok(json!({
            "contacts": [{
                "link_id": "lnk-qabot",
                "requester_id": "principal-me",
                "target_id": agent_anchor,
                "principal_id": agent_principal,
                "root_commitment": agent_anchor,
                "state": "accepted",
                "display_name": "QA-Bot-R4",
                "reachable": true,
                "kind_asserted": "headless_ai",
                "kind_verified": true,
                "verified_classification": "ai_agent",
                "root_source": "card",
                "voice_call_capable": false
            }]
        })),
        "agent.catalog" => Reply::Ok(json!({
            "prx_version": "0.9.27",
            "revision": "cat-1",
            "models": [],
            "tools": [],
            "default_autonomy": "full",
            "reserved_names": []
        })),
        "agent.approval.list" => Reply::Ok(json!({ "approvals": [] })),
        "agent.list" => Reply::Ok(json!({
            "page": {
                "records": [{
                    "agent_anchor": agent_anchor,
                    "custodian_anchor": "principal-me",
                    "lifecycle": "U",
                    "role": "named",
                    "runtime_name": "qa-bot-r4",
                    "voice_call_capable": voice_bus.load(Ordering::SeqCst),
                    "persona": {
                        "name": "QA-Bot-R4",
                        "avatar": "preset:spark:teal",
                        "responsibility": "Multiparty QA assistant"
                    },
                    "access": { "dm": "owner", "group_inviters": "owner", "allowed_humans": [] },
                    "base": { "id": "base-qabot" },
                    "config": {
                        "provider": "anthropic",
                        "model": "claude-sonnet-4",
                        "autonomy": "full",
                        "enabled": true,
                        "tools": [],
                        "voice_enabled": voice_bus.load(Ordering::SeqCst),
                        "voice_preset": "nova",
                        "revision": "rev-1"
                    }
                }],
                "journal_cursor": "cur-qabot-1"
            }
        })),
        "agent.get" => {
            let enabled = voice_bus.load(Ordering::SeqCst);
            Reply::Ok(json!({
                "record": {
                    "agent_anchor": agent_anchor,
                    "revision": "rev-1",
                    "voice_call_capable": enabled,
                    "config": {
                        "provider": "anthropic",
                        "model": "claude-sonnet-4",
                        "autonomy": "full",
                        "enabled": true,
                        "tools": [],
                        "voice_enabled": enabled,
                        "voice_preset": "nova"
                    }
                }
            }))
        }
        "agent.update" => {
            let next_voice = body["voice_enabled"]
                .as_bool()
                .or_else(|| body["patch"]["voice_enabled"].as_bool())
                .or_else(|| body["config"]["voice_enabled"].as_bool())
                .unwrap_or(false);
            voice_bus.store(next_voice, Ordering::SeqCst);
            Reply::Ok(json!({
                "agent_anchor": agent_anchor,
                "revision": if next_voice { "rev-2" } else { "rev-3" },
                "voice_call_capable": next_voice,
                "config": {
                    "provider": "anthropic",
                    "model": "claude-sonnet-4",
                    "autonomy": "full",
                    "enabled": true,
                    "tools": [],
                    "voice_enabled": next_voice,
                    "voice_preset": "nova"
                }
            }))
        }
        other => fixture(other),
    });
    fake.enable_stream();

    let mut cfg = config(&bus_path);
    cfg.call_api = true;
    let hub_handle = SdkHub::start(cfg).expect("bridge");
    let mut fed =
        Fed::woken(hub_handle.account_source(AccountId::new("acct-main")), hub_handle.wake());
    let dm_ctx = ContextId::new(dm_ctx_str);
    let qabot_pid = ParticipantId::new(agent_principal);

    fed.until("dm_ctx hydrated", |s, _| s.context(&dm_ctx).is_some());
    for effect in
        handle_intent(&fed.store, Intent::human(IntentKind::AgentCatalogRefresh), Timestamp(100))
            .expect("AgentCatalogRefresh")
    {
        fed.source.submit(effect);
    }
    fed.until("hydrated principal-* participant and owned agent_anchor", |s, _| {
        s.participant(&qabot_pid)
            .is_some_and(|p| p.root_commitment.as_deref() == Some(agent_anchor))
            && s.agent(agent_anchor).is_some()
            && fake.streaming("acct-main")
    });

    // `agent_for_participant` joins `ParticipantId("principal-g_nn...")` -> `agent_anchor("8Rhf...")`!
    assert_eq!(
        fed.store.agent_for_participant(&qabot_pid).map(|a| a.agent_anchor.as_str()),
        Some(agent_anchor)
    );
    assert!(!fed.store.participant_voice_call_capable(&qabot_pid));
    assert_eq!(
        handle_intent(
            &fed.store,
            Intent::human(IntentKind::StartCall { context_id: dm_ctx.clone(), video: false }),
            Timestamp(160),
        )
        .err(),
        Some(IntentError::AgentVoiceCallUnsupported(qabot_pid.clone()))
    );

    // Toggling `voice_enabled = true` via `AgentUpdate` immediately unlocks `participant_voice_call_capable`
    // and `StartCall { video: false }` WITHOUT reloading `contact.list` or `identity.directory`!
    for effect in handle_intent(
        &fed.store,
        Intent::human(IntentKind::AgentUpdate {
            owner_id: AccountId::new("acct-main"),
            agent: agent_anchor.into(),
            revision: Some("rev-1".into()),
            change: AgentChange {
                voice_enabled: Some(true),
                voice_preset: VoicePresetChange::Set("nova".into()),
                ..AgentChange::default()
            },
            confirm_high_risk: false,
        }),
        Timestamp(200),
    )
    .expect("AgentUpdate enable voice")
    {
        fed.source.submit(effect);
    }
    fed.until("live voice_call_capable == true without reconnect", |s, _| {
        s.participant_voice_call_capable(&qabot_pid)
    });
    assert!(
        handle_intent(
            &fed.store,
            Intent::human(IntentKind::StartCall { context_id: dm_ctx.clone(), video: false }),
            Timestamp(250),
        )
        .is_ok(),
        "audio call must unlock immediately after agent.update"
    );
    assert_eq!(
        handle_intent(
            &fed.store,
            Intent::human(IntentKind::StartCall { context_id: dm_ctx.clone(), video: true }),
            Timestamp(260),
        )
        .err(),
        Some(IntentError::AgentVideoCallUnsupported(qabot_pid.clone())),
        "video call must remain strictly refused for AI agents"
    );

    // Toggling `voice_enabled = false` immediately re-locks `participant_voice_call_capable`!
    for effect in handle_intent(
        &fed.store,
        Intent::human(IntentKind::AgentUpdate {
            owner_id: AccountId::new("acct-main"),
            agent: agent_anchor.into(),
            revision: Some("rev-2".into()),
            change: AgentChange { voice_enabled: Some(false), ..AgentChange::default() },
            confirm_high_risk: false,
        }),
        Timestamp(300),
    )
    .expect("AgentUpdate disable voice")
    {
        fed.source.submit(effect);
    }
    fed.until("live voice_call_capable == false without reconnect", |s, _| {
        !s.participant_voice_call_capable(&qabot_pid)
    });
    assert_eq!(
        handle_intent(
            &fed.store,
            Intent::human(IntentKind::StartCall { context_id: dm_ctx, video: false }),
            Timestamp(310),
        )
        .err(),
        Some(IntentError::AgentVoiceCallUnsupported(qabot_pid))
    );

    fake.shutdown();
}
