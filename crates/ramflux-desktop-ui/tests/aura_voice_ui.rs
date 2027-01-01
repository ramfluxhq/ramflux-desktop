// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! GPUI UI adversarial tests for Aura Phase 3:
//! 1. Dedicated Settings · Aura section (`1,048,576` context baseline,
//!    fail-closed `Unready` when `problems` exist, `Check models`, confirmed
//!    `Start`, strictly separated from Settings · Agents) and Settings · Agents
//!    per-agent `Voice ready` chip + voice preset controls.
//! 2. Agent DM Header & Contact Profile audio-call unlock (`voice_call_capable`)
//!    while video call buttons remain strictly hidden for AI agents.
//! 3. Inline Agent Voice Call Bar coexisting with live `NeedsMe` tool approval
//!    cards (`Listening -> Thinking -> Speaking`, `Interrupt`, fail-closed vs
//!    accepted `call.media.set_translation`, in-place `"call.translation"`
//!    bilingual subtitles, and mid-call `Deny` / `Allow` approval dispatch).

mod common;

use std::cell::RefCell;
use std::rc::Rc;

use common::*;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{Entity, TestAppContext};
use ramflux_desktop_core::{
    AURA_BASELINE_CONTEXT_TOKENS, AgentAccess, AgentApproval, AgentLifecycle, AgentPersona,
    AgentProgress, AgentRecord, AgentSettings, AuraHostMode, AuraHostState, AuraHostStatus,
    AuraLiveEngines, AuraModelProblem, AuraModelsReport, Call, CallDirection, CallId, CallState,
    CallTranslationLane, CallTranslationMixPolicy, CallTranslationState, CallTranslationSubtitle,
    CallTransport, ContactLink, Context, ContextId, ContextKind, DomainEvent, IdentityState,
    KindClaim, NameWarnings, Participant, ParticipantId, ParticipantKind, Timestamp, methods,
};
use ramflux_desktop_ui::app::{CallAudio, CallQuality, LiveCall, LiveStatus};
use ramflux_desktop_ui::workspace::WorkspaceRoute;
use ramflux_desktop_ui::{Shell, settings::SettingsSection};

fn inject_event(cx: &mut TestAppContext, shell: &Entity<Shell>, event: DomainEvent) {
    let store = store_handle(cx, shell);
    cx.update(|cx| {
        store.update(cx, |h, _| {
            h.mock_mut().expect("mock source").inject(0, event);
        });
    });
    advance(cx, 100);
}

#[derive(Clone, Default)]
struct NoopAudio(Rc<RefCell<usize>>);

struct NoopLive;

impl LiveCall for NoopLive {
    fn set_muted(&mut self, _: bool) {}
    fn status(&self) -> LiveStatus {
        LiveStatus { quality: CallQuality::Good, microphone_blocked: false }
    }
}

impl CallAudio for NoopAudio {
    fn start(&self, _: CallTransport) -> Result<Box<dyn LiveCall>, String> {
        *self.0.borrow_mut() += 1;
        Ok(Box::new(NoopLive))
    }

    fn ring(&self) -> Option<Box<dyn std::any::Any>> {
        None
    }
}

#[gpui_kit::test]
fn aura_runtime_card_fails_closed_on_problems_and_manages_confirmed_start_and_agent_voice_config(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let (handle, shell) = open_at(
        cx,
        ramflux_desktop_ui::shell::ShellOptions::for_scenario("s09_multi_account_day", true),
        1120.,
        2200.,
    );
    advance(cx, 1_000);
    cx.update(|cx| {
        ramflux_desktop_ui::i18n::select_locale("en", cx);
        shell.update(cx, |shell, cx| shell.open_settings_at(SettingsSection::Agents, cx));
    });
    cx.run_until_parked();
    assert!(
        !exists(cx, handle, "aura-runtime-card"),
        "Settings · Agents must stay separate and must not embed the Aura runtime card"
    );
    assert!(
        exists(cx, handle, "settings-section-aura"),
        "Aura must have its own dedicated entry in the settings navigation sidebar"
    );
    click(cx, handle, "settings-section-aura");
    assert_eq!(
        cx.update(|cx| shell.read(cx).settings().read(cx).section()),
        SettingsSection::Aura,
        "clicking settings-section-aura opens the dedicated Aura settings section"
    );

    // 1. Stopped/absent Aura runtime reporting `baseline_context_tokens: 0, pid: None`
    // renders the required `1,048,576` baseline target on `#aura-runtime-context-badge`
    // (never `"0 tokens"`), and `"rfa-voice-host socket is not running"` maps cleanly
    // in `i18n::backend_text` without falling back to `backend.failure.generic`!
    assert_eq!(
        ramflux_desktop_ui::i18n::backend_text("rfa-voice-host socket is not running"),
        ramflux_desktop_ui::i18n::tr("backend.aura.unready"),
    );
    ramflux_desktop_ui::i18n::log_unmapped("rfa-voice-host socket is not running");
    inject_event(
        cx,
        &shell,
        DomainEvent::AuraHostUpdated(AuraHostStatus {
            state: AuraHostState::Stopped,
            protocol_version: "aura-voice-rpc/v1".into(),
            baseline_context_tokens: 0,
            ready: false,
            socket_path: None,
            pid: None,
            active_sessions: 0,
            live_engines: AuraLiveEngines::default(),
            problems: Vec::new(),
            refusal: None,
        }),
    );
    let stopped_context_label = in_window(cx, handle, |w, _| {
        w.find("aura-runtime-context-badge").label().map(str::to_owned)
    });
    assert!(
        stopped_context_label.as_deref().is_some_and(|l| l.contains("1,048,576")),
        "stopped Aura runtime badge must show 1,048,576 baseline target: {stopped_context_label:?}"
    );

    // 1b. NEGATIVE CONTROL: Host claiming `Running` + `ready: true` while carrying a model problem
    // MUST render `Unready` (never green `Running`) and display the model id + formatted byte size!
    inject_event(
        cx,
        &shell,
        DomainEvent::AuraHostUpdated(AuraHostStatus {
            state: AuraHostState::Running,
            protocol_version: "aura-voice-rpc/v1".into(),
            baseline_context_tokens: AURA_BASELINE_CONTEXT_TOKENS,
            ready: true,
            socket_path: None,
            pid: Some(9001),
            active_sessions: 0,
            live_engines: AuraLiveEngines { vad: 1, asr: 0, tts: 1, mt: 0, refine: 0 },
            problems: vec![AuraModelProblem {
                role: "asr".into(),
                slot: "primary".into(),
                kind: "model_not_installed".into(),
                message: "Speech recognition weights missing".into(),
                model_id: "qwen3-asr-0.6b".into(),
                size_bytes: Some(1_288_490_188),
            }],
            refusal: None,
        }),
    );

    assert!(exists(cx, handle, "aura-runtime-card"));
    let state_label =
        in_window(cx, handle, |w, _| w.find("aura-runtime-state").label().map(str::to_owned));
    assert_eq!(
        state_label.as_deref(),
        Some("Unready"),
        "problem-bearing Aura status must render Unready, never green Running"
    );
    let context_label = in_window(cx, handle, |w, _| {
        w.find("aura-runtime-context-badge").label().map(str::to_owned)
    });
    assert!(
        context_label.as_deref().is_some_and(|l| l.contains("1,048,576")),
        "1M context baseline badge must render tabular 1,048,576: {context_label:?}"
    );
    assert!(exists(cx, handle, "aura-runtime-problems"));
    let problem_label =
        in_window(cx, handle, |w, _| w.find("aura-host-problem-0").label().map(str::to_owned));
    assert!(
        problem_label
            .as_deref()
            .is_some_and(|l| l.contains("qwen3-asr-0.6b") && l.contains("1.2 GiB")),
        "problem row must show model id and formatted byte size: {problem_label:?}"
    );

    // 2. Clicking `Check models` dispatches `aura.host.manage` `{"action": "models"}`,
    // and unready models report renders warning alert.
    click(cx, handle, "aura-mode-call_translation");
    click(cx, handle, "aura-runtime-check-models");
    assert_eq!(
        last_body(cx, &shell, methods::AURA_HOST_MANAGE).get("action").and_then(|v| v.as_str()),
        Some("models")
    );
    assert_eq!(
        last_body(cx, &shell, methods::AURA_HOST_MANAGE).get("mode").and_then(|v| v.as_str()),
        Some("call_translation")
    );
    inject_event(
        cx,
        &shell,
        DomainEvent::AuraModelsChecked(AuraModelsReport {
            ready: false,
            mode: AuraHostMode::CallTranslation,
            near_lang: Some("zh".into()),
            far_lang: Some("en".into()),
            voice_id: None,
            problems: vec![AuraModelProblem {
                role: "mt".into(),
                slot: "primary".into(),
                kind: "model_not_installed".into(),
                message: "Translation weights missing".into(),
                model_id: "qwen3-mt-1.7b".into(),
                size_bytes: Some(2_147_483_648),
            }],
            refusal: None,
        }),
    );
    assert!(exists(cx, handle, "aura-models-report"));

    // 3. Clicking `Start` opens the host confirmation strip, and confirming dispatches
    // `aura.host.manage` `{"action": "start", "confirmed": true}`!
    click(cx, handle, "aura-runtime-start");
    assert!(strip_open(cx, &shell), "starting Aura runtime must require confirmation");
    tap_confirm(cx, handle);
    advance(cx, 200);
    let start_body = last_body(cx, &shell, methods::AURA_HOST_MANAGE);
    assert_eq!(start_body.get("action").and_then(|v| v.as_str()), Some("start"));
    assert_eq!(start_body.get("confirmed").and_then(|v| v.as_bool()), Some(true));

    // MockAgents answers `Running` with zero problems -> badge becomes `Running`.
    let state_after =
        in_window(cx, handle, |w, _| w.find("aura-runtime-state").label().map(str::to_owned));
    assert_eq!(state_after.as_deref(), Some("Running"));

    // 4. Switch to Settings · Agents for per-agent `Voice ready` chip and voice preset controls:
    cx.update(|cx| {
        shell.update(cx, |shell, cx| shell.open_settings_at(SettingsSection::Agents, cx));
    });
    cx.run_until_parked();
    assert!(!exists(cx, handle, "aura-runtime-card"));
    let owner = with_store(cx, &shell, |s| {
        s.bound_account()
            .cloned()
            .or_else(|| s.accounts().next().map(|a| a.id.clone()))
            .expect("owner")
    });
    inject_event(
        cx,
        &shell,
        DomainEvent::AgentsListed {
            records: vec![AgentRecord {
                agent_anchor: "agent-orbit".into(),
                custodian_anchor: owner.as_str().to_owned(),
                persona: AgentPersona {
                    name: "Orbit".into(),
                    avatar: "preset:spark:teal".into(),
                    responsibility: "Realtime voice helper".into(),
                },
                lifecycle: AgentLifecycle::Active,
                access: AgentAccess::owner_only(),
                role: "named".into(),
                base: serde_json::json!({ "id": "base-orbit" }),
                runtime_name: "orbit".into(),
                settings: Some(AgentSettings {
                    provider: "anthropic".into(),
                    model: "claude-sonnet-4".into(),
                    autonomy: "full".into(),
                    prompt: None,
                    tools: Vec::new(),
                    enabled: true,
                    max_concurrent_turns: Some(2),
                    max_cost_per_day_cents: Some(500),
                    revision: Some("rev-1".into()),
                    voice_enabled: false,
                    voice_preset: None,
                }),
                voice_call_capable: false,
            }],
            journal_cursor: "c-1".into(),
        },
    );
    assert!(
        !exists(cx, handle, "agent-voice-ready-agent-orbit"),
        "agent with voice_call_capable == false must not show Voice ready chip"
    );

    click(cx, handle, "agent-settings-agent-orbit");
    assert!(exists(cx, handle, "agent-settings-voice-enabled"));
    // Negative control: invalid custom preset shows alert and disables Save.
    type_into(cx, handle, "agent-settings-voice-preset-input", "bad preset!");
    assert!(exists(cx, handle, "agent-settings-voice-preset-invalid"));
    assert_eq!(
        in_window(cx, handle, |w, _| w.find("agent-settings-save").disabled()),
        Some(true),
        "invalid voice preset must disable Save"
    );

    // Selecting curated preset `nova` clears invalid alert, enables voice, and submits `agent.update`.
    click(cx, handle, "agent-settings-voice-preset-nova");
    assert!(!exists(cx, handle, "agent-settings-voice-preset-invalid"));
    click(cx, handle, "agent-settings-voice-enabled");
    click(cx, handle, "agent-settings-save");
    let update_body = last_body(cx, &shell, methods::AGENT_UPDATE);
    assert_eq!(update_body.get("voice_enabled").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(update_body.get("voice_preset").and_then(|v| v.as_str()), Some("nova"));

    inject_event(
        cx,
        &shell,
        DomainEvent::AgentSettingsChanged {
            agent_anchor: "agent-orbit".into(),
            settings: AgentSettings {
                provider: "anthropic".into(),
                model: "claude-sonnet-4".into(),
                autonomy: "full".into(),
                prompt: None,
                tools: Vec::new(),
                enabled: true,
                max_concurrent_turns: Some(2),
                max_cost_per_day_cents: Some(500),
                revision: Some("rev-2".into()),
                voice_enabled: true,
                voice_preset: Some("nova".into()),
            },
            voice_call_capable: Some(true),
        },
    );
    assert!(
        exists(cx, handle, "agent-voice-ready-agent-orbit"),
        "agent with voice_call_capable == true shows Voice ready chip"
    );
}

#[gpui_kit::test]
fn agent_call_buttons_inline_call_bar_subtitles_and_mid_call_approval_coexist(
    cx: &mut TestAppContext,
) {
    let _locale = locale_guard();
    let (handle, shell) = open_width(cx, "s02_daily", 1280.);
    advance(cx, 3_000);
    let sh = store_handle(cx, &shell);
    cx.update(|cx| {
        ramflux_desktop_ui::i18n::select_locale("en", cx);
        sh.update(cx, |store, _| store.set_call_audio(Rc::new(NoopAudio::default())));
    });
    cx.run_until_parked();

    let owner = with_store(cx, &shell, |s| {
        s.bound_account()
            .cloned()
            .or_else(|| s.accounts().next().map(|a| a.id.clone()))
            .expect("owner")
    });
    let me = with_store(cx, &shell, |s| {
        ramflux_desktop_core::selectors::self_participant(s).expect("self participant")
    });

    // Enable calls + video transport capabilities so the ONLY reason video is hidden is Agent gating!
    inject_event(
        cx,
        &shell,
        DomainEvent::CapabilitiesUpdated(ramflux_desktop_core::Capabilities {
            call_video_transport: true,
            ..Default::default()
        }),
    );

    let orbit_anchor = "8RhfVrE9rW-zBDb9h6619zbtl9N0CGQNLY32D-Ay1vY";
    let orbit_pid = ParticipantId::new("principal-g_nnUTvSsM3bjVwrKvIjC_DiAa3Ue2vycKoZB86boyY");
    let orbit_ctx = ContextId::new("c-orbit");

    // Seed Orbit with a distinct `principal-*` ParticipantId linked to `orbit_anchor`
    // via `root_commitment`, matching live daemon directory rows (`voice_call_capable = false`).
    inject_event(
        cx,
        &shell,
        DomainEvent::ParticipantUpserted(Participant {
            id: orbit_pid.clone(),
            kind: ParticipantKind::Agent,
            display: "Orbit".into(),
            identity: IdentityState::Verified,
            pending_change: None,
            ai_flag: true,
            contact: true,
            link: ContactLink::Accepted,
            reachable: Some(true),
            kind_claim: KindClaim::default(),
            name_warnings: NameWarnings::default(),
            root_source: None,
            root_commitment: Some(orbit_anchor.into()),
            voice_call_capable: false,
        }),
    );
    inject_event(
        cx,
        &shell,
        DomainEvent::ContextUpserted(Context {
            id: orbit_ctx.clone(),
            kind: ContextKind::Direct,
            title: "Orbit".into(),
            participants: vec![me.clone(), orbit_pid.clone()],
            pinned: false,
            pin_order: None,
            unread: 0,
            muted: false,
            archived: false,
            hidden: false,
            disappearing_secs: None,
            roles: Default::default(),
            epoch: None,
            last_activity: None,
            preview: None,
        }),
    );
    inject_event(
        cx,
        &shell,
        DomainEvent::AgentsListed {
            records: vec![AgentRecord {
                agent_anchor: orbit_anchor.into(),
                custodian_anchor: owner.as_str().to_owned(),
                persona: AgentPersona {
                    name: "Orbit".into(),
                    avatar: "preset:spark:teal".into(),
                    responsibility: "Studio voice assistant".into(),
                },
                lifecycle: AgentLifecycle::Active,
                access: AgentAccess::owner_only(),
                role: "named".into(),
                base: serde_json::json!({ "id": "base-orbit" }),
                runtime_name: "orbit".into(),
                settings: Some(AgentSettings {
                    provider: "anthropic".into(),
                    model: "claude-sonnet-4".into(),
                    autonomy: "full".into(),
                    prompt: None,
                    tools: Vec::new(),
                    enabled: true,
                    max_concurrent_turns: Some(2),
                    max_cost_per_day_cents: Some(500),
                    revision: Some("rev-1".into()),
                    voice_enabled: false,
                    voice_preset: Some("nova".into()),
                }),
                voice_call_capable: false,
            }],
            journal_cursor: "cur-1".into(),
        },
    );

    // 1. NEGATIVE CONTROL: Agent with `voice_call_capable = false` hides BOTH audio & video buttons
    // on the Agent DM header AND on Contact Profile!
    show_context(cx, handle, &shell, "c-orbit");
    assert!(
        !exists(cx, handle, "conversation-call"),
        "voice_call_capable == false must hide audio call button on Agent DM"
    );
    assert!(
        !exists(cx, handle, "conversation-video-call"),
        "video call button must always stay hidden on Agent DM"
    );

    let workspace = cx.update(|cx| shell.read(cx).workspace().clone());
    in_window(cx, handle, {
        let workspace = workspace.clone();
        let orbit_pid = orbit_pid.clone();
        move |window, cx| {
            workspace.update(cx, |w, cx| {
                w.navigate(WorkspaceRoute::Contacts, window, cx);
                w.contact_profile().update(cx, |p, cx| p.set_participant(Some(orbit_pid), cx));
            });
        }
    });
    assert!(exists(cx, handle, "contact-profile"));
    assert!(!exists(cx, handle, "contact-call"));
    assert!(!exists(cx, handle, "contact-video-call"));

    // 2. POSITIVE CONTROL: Flip `voice_call_capable = true` via `AgentSettingsChanged`
    // (keyed by `orbit_anchor`, WITHOUT mutating `Participant`) -> immediately unlocks
    // `contact-call` & `conversation-call` live while keeping video call strictly hidden!
    inject_event(
        cx,
        &shell,
        DomainEvent::AgentSettingsChanged {
            agent_anchor: orbit_anchor.into(),
            settings: AgentSettings {
                provider: "anthropic".into(),
                model: "claude-sonnet-4".into(),
                autonomy: "full".into(),
                prompt: None,
                tools: Vec::new(),
                enabled: true,
                max_concurrent_turns: Some(2),
                max_cost_per_day_cents: Some(500),
                revision: Some("rev-2".into()),
                voice_enabled: true,
                voice_preset: Some("nova".into()),
            },
            voice_call_capable: Some(true),
        },
    );
    assert!(exists(cx, handle, "contact-call"), "audio call unlocked live on Contact Profile");
    assert!(
        !exists(cx, handle, "contact-video-call"),
        "video call remains hidden on Agent Contact Profile"
    );

    in_window(cx, handle, {
        let workspace = workspace.clone();
        move |window, cx| {
            workspace.update(cx, |w, cx| w.navigate(WorkspaceRoute::Messages, window, cx));
        }
    });
    show_context(cx, handle, &shell, "c-orbit");
    assert!(exists(cx, handle, "conversation-call"), "audio call unlocked live on Agent DM header");
    assert!(
        !exists(cx, handle, "conversation-video-call"),
        "video call remains hidden on Agent DM header"
    );

    // Live disable (`voice_enabled = false`) immediately hides `conversation-call` in place
    // without requiring a view switch or daemon reconnect, and re-enabling restores it!
    inject_event(
        cx,
        &shell,
        DomainEvent::AgentSettingsChanged {
            agent_anchor: orbit_anchor.into(),
            settings: AgentSettings {
                provider: "anthropic".into(),
                model: "claude-sonnet-4".into(),
                autonomy: "full".into(),
                prompt: None,
                tools: Vec::new(),
                enabled: true,
                max_concurrent_turns: Some(2),
                max_cost_per_day_cents: Some(500),
                revision: Some("rev-3".into()),
                voice_enabled: false,
                voice_preset: Some("nova".into()),
            },
            voice_call_capable: Some(false),
        },
    );
    assert!(
        !exists(cx, handle, "conversation-call"),
        "disabling voice_enabled must hide conversation-call live without reconnect"
    );
    inject_event(
        cx,
        &shell,
        DomainEvent::AgentSettingsChanged {
            agent_anchor: orbit_anchor.into(),
            settings: AgentSettings {
                provider: "anthropic".into(),
                model: "claude-sonnet-4".into(),
                autonomy: "full".into(),
                prompt: None,
                tools: Vec::new(),
                enabled: true,
                max_concurrent_turns: Some(2),
                max_cost_per_day_cents: Some(500),
                revision: Some("rev-4".into()),
                voice_enabled: true,
                voice_preset: Some("nova".into()),
            },
            voice_call_capable: Some(true),
        },
    );
    assert!(
        exists(cx, handle, "conversation-call"),
        "re-enabling voice_enabled restores call button"
    );

    // Clicking `conversation-call` dispatches `call.invite` without `video: true`!
    click(cx, handle, "conversation-call");
    let invite_body = last_body(cx, &shell, methods::CALL_INVITE);
    assert_eq!(invite_body.get("context_id").and_then(|v| v.as_str()), Some("c-orbit"));
    assert_eq!(
        invite_body.get("peer").and_then(|v| v.as_str()),
        Some("principal-g_nnUTvSsM3bjVwrKvIjC_DiAa3Ue2vycKoZB86boyY")
    );
    assert_ne!(invite_body.get("video").and_then(|v| v.as_bool()), Some(true));

    // 3. INLINE COEXISTENCE: Start active Agent audio call -> `CallStageOverlay` stays minimized
    // (`call-expand` shown, `call-minimize` absent, `call-video-toggle` hidden), leaving the Agent DM
    // timeline and inline `NeedsMe` approval cards 100% visible and clickable!
    let call_id = CallId::new("call-agent-live-1");
    inject_event(
        cx,
        &shell,
        DomainEvent::CallUpserted(Call {
            id: call_id.clone(),
            context_id: orbit_ctx.clone(),
            peer: orbit_pid.clone(),
            caller: me,
            direction: CallDirection::Outgoing,
            state: CallState::Active,
            version: 2,
            started_at: Timestamp(3_000),
            answered_at: Some(Timestamp(3_100)),
            ended_at: None,
            failure_reason: None,
            video_offered: false,
            video_negotiated: false,
            local_video_enabled: false,
            peer_video_enabled: false,
            local_receive_enabled: false,
            peer_receive_enabled: false,
            local_revision: 0,
            peer_revision: 0,
            max_rung: 0,
            order: None,
        }),
    );

    assert!(exists(cx, handle, "call-bar"));
    assert!(
        exists(cx, handle, "call-expand") && !exists(cx, handle, "call-minimize"),
        "Agent audio call must default to non-blocking inline CallBar, not full-screen CallStageOverlay"
    );
    assert!(!exists(cx, handle, "call-video-toggle"), "Agent CallBar must hide video toggle");

    // Phase progression: `Listening` -> `Thinking` -> `Speaking` + `Interrupt` (`agent.turn.stop`)!
    let phase_label =
        in_window(cx, handle, |w, _| w.find("agent-call-phase").label().map(str::to_owned));
    assert_eq!(phase_label.as_deref(), Some("Listening"));
    assert_eq!(
        in_window(cx, handle, |w, _| w.find("call-agent-interrupt").disabled()),
        Some(true),
        "Interrupt is disabled while Listening with no active turn"
    );

    let now_ts = cx.update(|cx| sh.read(cx).session().map_or(Timestamp(3_200), |s| s.now()));
    inject_event(
        cx,
        &shell,
        DomainEvent::AgentProgressUpdated(AgentProgress {
            context_id: orbit_ctx.clone(),
            agent: "orbit".into(),
            run_id: "run-1".into(),
            idx: 1,
            kind: "typing".into(),
            state: Some("thinking".into()),
            tool: None,
            task_id: None,
            turn_id: Some("turn-live-7".into()),
            updated_at: now_ts,
        }),
    );
    assert_eq!(
        in_window(cx, handle, |w, _| w.find("agent-call-phase").label().map(str::to_owned))
            .as_deref(),
        Some("Thinking")
    );

    let now_ts2 = cx.update(|cx| sh.read(cx).session().map_or(Timestamp(3_300), |s| s.now()));
    inject_event(
        cx,
        &shell,
        DomainEvent::AgentProgressUpdated(AgentProgress {
            context_id: orbit_ctx.clone(),
            agent: "orbit".into(),
            run_id: "run-1".into(),
            idx: 2,
            kind: "delta".into(),
            state: None,
            tool: None,
            task_id: None,
            turn_id: Some("turn-live-7".into()),
            updated_at: now_ts2,
        }),
    );
    assert_eq!(
        in_window(cx, handle, |w, _| w.find("agent-call-phase").label().map(str::to_owned))
            .as_deref(),
        Some("Speaking")
    );
    click(cx, handle, "call-agent-interrupt");
    let stop_body = last_body(cx, &shell, methods::AGENT_TURN_STOP);
    assert_eq!(stop_body.get("conversation_id").and_then(|v| v.as_str()), Some("c-orbit"));
    assert_eq!(stop_body.get("turn_id").and_then(|v| v.as_str()), Some("turn-live-7"));

    // 4. Call Translation UI: refusal keeps toggle OFF with error banner; accepted + subtitles
    // updates bilingual clause in place (`provisional -> final`) without duplicates!
    click(cx, handle, "call-translation-toggle");
    let tr_req = last_body(cx, &shell, methods::CALL_SET_TRANSLATION);
    assert_eq!(tr_req.get("enabled").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(tr_req.get("near_lang").and_then(|v| v.as_str()), Some("zh"));
    assert_eq!(tr_req.get("far_lang").and_then(|v| v.as_str()), Some("en"));

    inject_event(
        cx,
        &shell,
        DomainEvent::CallTranslationUpdated(CallTranslationState {
            call_id: call_id.clone(),
            enabled: false,
            session_id: None,
            near_lang: Some("zh".into()),
            far_lang: Some("en".into()),
            near_mix_policy: CallTranslationMixPolicy::DuckOriginal,
            far_mix_policy: CallTranslationMixPolicy::DuckOriginal,
            voice_id: Some("nova".into()),
            peer_voice_cloning: false,
            last_error: Some("models_unready".into()),
        }),
    );
    assert!(
        exists(cx, handle, "call-translation-error"),
        "refused call.media.set_translation must display error banner"
    );
    assert!(
        with_store(cx, &shell, |s| { s.call_translation(&call_id).is_some_and(|t| !t.enabled) }),
        "refused call.media.set_translation must stay OFF"
    );

    // Accept translation, switch language pair & mix policy, and stream provisional -> final subtitles:
    inject_event(
        cx,
        &shell,
        DomainEvent::CallTranslationUpdated(CallTranslationState {
            call_id: call_id.clone(),
            enabled: true,
            session_id: Some("tr-sess-ui".into()),
            near_lang: Some("zh".into()),
            far_lang: Some("en".into()),
            near_mix_policy: CallTranslationMixPolicy::DuckOriginal,
            far_mix_policy: CallTranslationMixPolicy::DuckOriginal,
            voice_id: Some("nova".into()),
            peer_voice_cloning: false,
            last_error: None,
        }),
    );
    assert!(!exists(cx, handle, "call-translation-error"));
    click(cx, handle, "call-translation-pair-ja-en");
    let pair_req = last_body(cx, &shell, methods::CALL_SET_TRANSLATION);
    assert_eq!(pair_req.get("near_lang").and_then(|v| v.as_str()), Some("ja"));
    click(cx, handle, "call-translation-mix-translation_only");
    let mix_req = last_body(cx, &shell, methods::CALL_SET_TRANSLATION);
    assert_eq!(mix_req.get("near_mix_policy").and_then(|v| v.as_str()), Some("translation_only"));

    inject_event(
        cx,
        &shell,
        DomainEvent::CallTranslationSubtitleReceived(CallTranslationSubtitle {
            call_id: call_id.clone(),
            session_id: "tr-sess-ui".into(),
            source_lane: CallTranslationLane::Far,
            target_lane: CallTranslationLane::Near,
            near_lang: "ja".into(),
            far_lang: "en".into(),
            segment_id: 1,
            clause_index: 0,
            src_text: "Deploying preview".into(),
            dst_text: "Desplegando vista previa".into(),
            provisional: true,
        }),
    );
    assert!(exists(cx, handle, "call-translation-subtitles"));
    assert!(exists(cx, handle, "call-subtitle-far-1-0"));

    inject_event(
        cx,
        &shell,
        DomainEvent::CallTranslationSubtitleReceived(CallTranslationSubtitle {
            call_id: call_id.clone(),
            session_id: "tr-sess-ui".into(),
            source_lane: CallTranslationLane::Far,
            target_lane: CallTranslationLane::Near,
            near_lang: "ja".into(),
            far_lang: "en".into(),
            segment_id: 1,
            clause_index: 0,
            src_text: "Deploying preview build now.".into(),
            dst_text: "Desplegando compilacion preliminar ahora.".into(),
            provisional: false,
        }),
    );
    let sub_label =
        in_window(cx, handle, |w, _| w.find("call-subtitle-far-1-0").label().map(str::to_owned));
    assert!(
        sub_label.as_deref().is_some_and(|l| l.contains("Deploying preview build now.")),
        "subtitle updated in place to final text: {sub_label:?}"
    );
    assert_eq!(
        with_store(cx, &shell, |s| s.call_translation_subtitles(&call_id).len()),
        1,
        "zero duplicate subtitle clauses"
    );

    // 5. MID-CALL `NeedsMe` APPROVAL COEXISTENCE:
    // While the Agent audio call is STILL ACTIVE, live `AgentApproval` rows in `c-orbit`
    // render inline ONLY when strictly pending (`decision.is_none() && !has_outcome`),
    // and single-click `Deny` & single-click `Allow` both immediately dismiss the banner
    // and dispatch `agent.approval.decide` without any secondary `ConfirmStrip` trap!
    inject_event(
        cx,
        &shell,
        DomainEvent::AgentApprovalsUpdated(vec![
            AgentApproval {
                approval_id: "ap-deny-1".into(),
                conversation_id: "c-orbit".into(),
                agent: "orbit".into(),
                tool: "shell.exec".into(),
                preview: "rm -rf /var/log/old".into(),
                status: "pending".into(),
                decision: None,
                has_outcome: false,
                expires_at: None,
            },
            AgentApproval {
                approval_id: "ap-allow-2".into(),
                conversation_id: "c-orbit".into(),
                agent: "orbit".into(),
                tool: "calendar.write".into(),
                preview: "Schedule release review at 16:00".into(),
                status: "pending".into(),
                decision: None,
                has_outcome: false,
                expires_at: None,
            },
            AgentApproval {
                approval_id: "ap-stale-decided-3".into(),
                conversation_id: "c-orbit".into(),
                agent: "orbit".into(),
                tool: "http.get".into(),
                preview: "Already approved row still reporting status=pending".into(),
                status: "pending".into(),
                decision: Some("approved".into()),
                has_outcome: false,
                expires_at: None,
            },
            AgentApproval {
                approval_id: "ap-stale-outcome-4".into(),
                conversation_id: "c-orbit".into(),
                agent: "orbit".into(),
                tool: "http.post".into(),
                preview: "Already settled row with outcome".into(),
                status: "pending".into(),
                decision: None,
                has_outcome: true,
                expires_at: None,
            },
        ]),
    );
    assert!(exists(cx, handle, "conversation-agent-approvals"));
    assert!(exists(cx, handle, "inline-agent-approval-ap-deny-1"));
    assert!(exists(cx, handle, "inline-agent-approval-ap-allow-2"));
    assert!(
        !exists(cx, handle, "inline-agent-approval-ap-stale-decided-3"),
        "rows with decision: Some(...) must NEVER render as pending yellow banners"
    );
    assert!(
        !exists(cx, handle, "inline-agent-approval-ap-stale-outcome-4"),
        "rows with has_outcome == true must NEVER render as pending yellow banners"
    );

    // Single-click Deny on `ap-deny-1` -> immediate disappearance + `agent.approval.decide` (`decision: "denied"`):
    click(cx, handle, "inline-agent-approval-deny-ap-deny-1");
    assert!(
        !exists(cx, handle, "inline-agent-approval-ap-deny-1"),
        "inline-agent-approval-ap-deny-1 must disappear immediately on single click"
    );
    let deny_body = last_body(cx, &shell, methods::AGENT_APPROVAL_DECIDE);
    assert_eq!(deny_body.get("approval_id").and_then(|v| v.as_str()), Some("ap-deny-1"));
    assert_eq!(deny_body.get("decision").and_then(|v| v.as_str()), Some("denied"));

    // Single-click Allow on `ap-allow-2` -> immediate disappearance + direct `decision: "approved"` (zero secondary ConfirmStrip):
    click(cx, handle, "inline-agent-approval-allow-ap-allow-2");
    assert!(
        !strip_open(cx, &shell),
        "single-click Allow on inline approval card must NOT open a secondary ConfirmStrip"
    );
    assert!(
        !exists(cx, handle, "inline-agent-approval-ap-allow-2"),
        "inline-agent-approval-ap-allow-2 must disappear immediately on single click"
    );
    assert!(
        !exists(cx, handle, "conversation-agent-approvals"),
        "conversation-agent-approvals region must vanish once all pending approvals are decided"
    );
    let allow_body = last_body(cx, &shell, methods::AGENT_APPROVAL_DECIDE);
    assert_eq!(allow_body.get("approval_id").and_then(|v| v.as_str()), Some("ap-allow-2"));
    assert_eq!(allow_body.get("decision").and_then(|v| v.as_str()), Some("approved"));

    // Verify the Agent voice call remained active throughout the entire mid-call approval flow!
    assert_eq!(
        with_store(cx, &shell, |s| s.call(&call_id).map(|c| c.state)),
        Some(CallState::Active),
        "Agent audio call must stay active while deciding inline tool approvals"
    );
}
