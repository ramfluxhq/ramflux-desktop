// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The local Aura voice runtime card in Settings · Agents, plus shared
//! per-agent realtime voice call and synthesis voice preset controls.

use std::sync::Arc;

use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::Selectable as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{Icon, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, ElementId, Entity, Font, FontFeatures, FontWeight, Role,
    SharedString, Window, div,
};
use ramflux_desktop_core::{
    AURA_BASELINE_CONTEXT_TOKENS, AuraHostMode, AuraHostState, AuraModelProblem,
    AuraRuntimeManageAction, CURATED_VOICE_PRESETS, Intent, IntentKind, is_valid_voice_preset,
};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::{space, text_caption, text_font, text_secondary};

use super::{AgentsPanel, muted};
use crate::i18n::{self, tr, tr_args};
use crate::style::{ButtonKind, DesignButton as _};

fn tabular_font(weight: FontWeight) -> Font {
    let mut font = text_font(weight);
    font.features = FontFeatures(Arc::new(vec![("tnum".to_owned(), 1)]));
    font
}

/// Locale key for a curated synthesis voice preset name.
pub(super) fn preset_label_key(preset: &str) -> &'static str {
    match preset {
        "alloy" => "agents.voice.preset.alloy",
        "nova" => "agents.voice.preset.nova",
        "echo" => "agents.voice.preset.echo",
        "serene" => "agents.voice.preset.serene",
        _ => "agents.voice.preset.default",
    }
}

/// Human-readable display label for an optional voice preset (`None` -> Default).
pub(super) fn preset_display(preset: Option<&str>) -> SharedString {
    match preset.map(str::trim).filter(|p| !p.is_empty()) {
        None | Some("default") => tr("agents.voice.preset.default"),
        Some(other) if CURATED_VOICE_PRESETS.contains(&other) => tr(preset_label_key(other)),
        Some(custom) => SharedString::from(custom.to_owned()),
    }
}

fn mode_label_key(mode: AuraHostMode) -> &'static str {
    match mode {
        AuraHostMode::CallTranslation => "agents.aura.mode.call_translation",
        AuraHostMode::AgentWork | AuraHostMode::HybridCallAndAgent => "agents.aura.mode.agent_work",
    }
}

fn state_label_key(state: Option<AuraHostState>) -> &'static str {
    match state {
        None => "agents.aura.state.checking",
        Some(AuraHostState::Running) => "agents.aura.state.running",
        Some(AuraHostState::Unready) => "agents.aura.state.unready",
        Some(AuraHostState::Starting) => "agents.aura.state.starting",
        Some(AuraHostState::Stopped) => "agents.aura.state.stopped",
        Some(AuraHostState::Absent) => "agents.aura.state.absent",
    }
}

pub(super) fn format_aura_refusal(reason: &str) -> SharedString {
    let generic = tr("backend.failure.generic");
    let mapped = i18n::backend_text(reason);
    if reason.starts_with("backend.") || mapped != generic {
        mapped
    } else {
        SharedString::from(reason.to_owned())
    }
}

fn render_problem_row(
    prefix: &str,
    index: usize,
    problem: &AuraModelProblem,
    cx: &App,
) -> AnyElement {
    let role_text = if problem.role.trim().is_empty() {
        tr("backend.failure.action.other").to_string()
    } else {
        problem.role.trim().to_owned()
    };
    let summary = if problem.message.trim().is_empty() {
        if problem.kind.trim().is_empty() {
            tr("agents.aura.state.unready").to_string()
        } else {
            problem.kind.trim().to_owned()
        }
    } else {
        problem.message.trim().to_owned()
    };
    let headline =
        tr_args("agents.aura.problem_item", &[("role", &role_text), ("message", &summary)]);
    let mut details: Vec<SharedString> = Vec::new();
    if !problem.model_id.trim().is_empty() {
        details.push(tr_args("agents.aura.problem_model", &[("model", problem.model_id.trim())]));
    }
    if let Some(bytes) = problem.size_bytes.filter(|b| *b > 0) {
        let formatted = i18n::bytes(bytes);
        details.push(tr_args("agents.aura.problem_size", &[("size", &formatted)]));
    }
    let detail_line = (!details.is_empty()).then(|| {
        let refs: Vec<&str> = details.iter().map(AsRef::as_ref).collect();
        i18n::join_all(&refs)
    });
    v_flex()
        .id(ElementId::from(format!("{prefix}-problem-{index}")))
        .role(Role::ListItem)
        .aria_label(match &detail_line {
            Some(detail) => i18n::join(&headline, detail),
            None => headline.clone(),
        })
        .test_support()
        .gap(space(0.5))
        .px(space(2.5))
        .py(space(1.5))
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().warning.opacity(0.45))
        .bg(cx.theme().warning.opacity(0.08))
        .child(
            div()
                .text_size(text_secondary())
                .font_weight(FontWeight::MEDIUM)
                .whitespace_normal()
                .child(headline),
        )
        .when_some(detail_line, |col, line| {
            col.child(
                div()
                    .font(tabular_font(FontWeight::NORMAL))
                    .text_size(text_caption())
                    .text_color(cx.theme().muted_foreground)
                    .whitespace_normal()
                    .child(line),
            )
        })
        .into_any_element()
}

/// Shared per-agent voice call toggle + synthesis preset picker used in both
/// the new-agent wizard and the post-creation agent configuration form.
pub(super) fn render_voice_config_controls(
    prefix: &'static str,
    voice_enabled: bool,
    preset_input: &Entity<InputState>,
    on_toggle: impl Fn(&mut AgentsPanel, &mut Window, &mut Context<AgentsPanel>) + 'static,
    on_choose_preset: impl Fn(&mut AgentsPanel, &'static str, &mut Window, &mut Context<AgentsPanel>)
    + Copy
    + 'static,
    cx: &mut Context<AgentsPanel>,
) -> AnyElement {
    let typed = preset_input.read(cx).value().trim().to_owned();
    let invalid = !typed.is_empty() && !is_valid_voice_preset(&typed);
    let active_curated = if typed.is_empty() { "default" } else { typed.as_str() };
    v_flex()
        .id(ElementId::from(format!("{prefix}-section")))
        .test_support()
        .gap(space(1.5))
        .child(
            h_flex()
                .gap(space(2.))
                .flex_wrap()
                .items_center()
                .child(
                    Button::new(ElementId::from(format!("{prefix}-enabled")))
                        .small()
                        .design_secondary(cx)
                        .icon(IconName::Phone)
                        .selected(voice_enabled)
                        .toggled(voice_enabled)
                        .design_label(tr("agents.voice.enable"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_toggle(this, window, cx);
                        })),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(gpui_kit::px(180.))
                        .text_size(text_caption())
                        .text_color(cx.theme().muted_foreground)
                        .whitespace_normal()
                        .child(tr("agents.voice.enable_help")),
                ),
        )
        .child(
            h_flex()
                .id(ElementId::from(format!("{prefix}-presets")))
                .role(Role::List)
                .gap(space(1.5))
                .flex_wrap()
                .items_center()
                .child(
                    div()
                        .text_size(text_caption())
                        .text_color(cx.theme().muted_foreground)
                        .child(tr("agents.voice.preset")),
                )
                .children(CURATED_VOICE_PRESETS.iter().copied().map(|preset| {
                    let selected = active_curated == preset;
                    Button::new(ElementId::from(format!("{prefix}-preset-{preset}")))
                        .xsmall()
                        .design_secondary(cx)
                        .selected(selected)
                        .toggled(selected)
                        .design_label(tr(preset_label_key(preset)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_choose_preset(this, preset, window, cx);
                        }))
                }))
                .child(
                    div().w(gpui_kit::px(220.)).child(
                        Input::new(preset_input)
                            .small()
                            .id(ElementId::from(format!("{prefix}-preset-input")))
                            .aria_label(tr("agents.voice.preset")),
                    ),
                ),
        )
        .children(invalid.then(|| {
            div()
                .id(ElementId::from(format!("{prefix}-preset-invalid")))
                .role(Role::Alert)
                .test_support()
                .text_size(text_caption())
                .text_color(cx.theme().danger)
                .whitespace_normal()
                .child(tr("agents.voice.preset_invalid"))
        }))
        .into_any_element()
}

impl AgentsPanel {
    /// Refreshes local Aura voice runtime status without requiring confirmation.
    pub(super) fn refresh_aura_status(&mut self, cx: &mut Context<Self>) {
        let handle = self.store.read(cx);
        if handle.is_live() && handle.active_account().is_none() {
            return;
        }
        self.store.update(cx, |store, cx| {
            store.dispatch(Intent::human(IntentKind::AuraRuntimeStatus), cx);
        });
    }

    /// Runs a model readiness check on the local Aura voice runtime.
    pub(super) fn check_aura_models(&mut self, cx: &mut Context<Self>) {
        let handle = self.store.read(cx);
        if handle.is_live() && handle.active_account().is_none() {
            return;
        }
        let mode = self.aura_check_mode;
        let (near_lang, far_lang) = match mode {
            AuraHostMode::CallTranslation | AuraHostMode::HybridCallAndAgent => {
                (Some("zh".to_owned()), Some("en".to_owned()))
            }
            AuraHostMode::AgentWork => (None, None),
        };
        let kind = IntentKind::AuraRuntimeCheckModels { mode, near_lang, far_lang, voice_id: None };
        self.store.update(cx, |store, cx| {
            store.dispatch(Intent::human(kind), cx);
        });
    }

    /// Submits a confirmed `Start` or `Stop` request for the Aura voice runtime.
    pub(super) fn manage_aura_runtime(
        &mut self,
        action: AuraRuntimeManageAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let handle = self.store.read(cx);
        if handle.is_live() && handle.active_account().is_none() {
            return;
        }
        self.submit(IntentKind::AuraRuntimeManage { action }, window, cx);
    }

    /// Renders the Aura Voice Runtime management card in Settings · Agents.
    pub(super) fn render_aura_runtime(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let (host, models_report) = {
            let store = self.state(cx);
            (store.aura_host().cloned(), store.aura_models_report().cloned())
        };
        let display_state = host.as_ref().map(ramflux_desktop_core::AuraHostStatus::display_state);
        let effective_ready =
            host.as_ref().is_some_and(ramflux_desktop_core::AuraHostStatus::effective_ready);
        let state_text = tr(state_label_key(display_state));
        let state_badge: AnyElement = if effective_ready {
            Tag::success().small().child(state_text.clone()).into_any_element()
        } else if matches!(display_state, Some(AuraHostState::Unready)) {
            Tag::warning().small().child(state_text.clone()).into_any_element()
        } else {
            div()
                .px(space(2.))
                .py(space(0.5))
                .rounded_full()
                .border_1()
                .border_color(cx.theme().border)
                .text_size(text_caption())
                .text_color(cx.theme().muted_foreground)
                .child(state_text.clone())
                .into_any_element()
        };

        let baseline_tokens = host.as_ref().map_or(
            AURA_BASELINE_CONTEXT_TOKENS,
            ramflux_desktop_core::AuraHostStatus::display_baseline_context_tokens,
        );
        let baseline_label =
            tr_args("agents.aura.context_baseline", &[("tokens", &i18n::number(baseline_tokens))]);
        let protocol_text = host
            .as_ref()
            .map(|h| h.protocol_version.trim())
            .filter(|v| !v.is_empty())
            .map(|version| tr_args("agents.aura.protocol", &[("version", version)]));
        let sessions_text = host.as_ref().map(|h| {
            tr_args(
                "agents.aura.sessions",
                &[("count", &i18n::number(u64::from(h.active_sessions)))],
            )
        });
        let engines_text = host.as_ref().map(|h| {
            tr_args(
                "agents.aura.engines",
                &[
                    ("vad", &h.live_engines.vad.to_string()),
                    ("asr", &h.live_engines.asr.to_string()),
                    ("tts", &h.live_engines.tts.to_string()),
                    ("mt", &h.live_engines.mt.to_string()),
                    ("refine", &h.live_engines.refine.to_string()),
                ],
            )
        });
        let starting = display_state == Some(AuraHostState::Starting);
        let running_or_unready =
            matches!(display_state, Some(AuraHostState::Running | AuraHostState::Unready))
                && host
                    .as_ref()
                    .is_some_and(|h| h.pid.is_some() || h.state == AuraHostState::Running);
        let can_start = !starting && !effective_ready;
        let can_stop = !starting && running_or_unready;
        let check_mode = self.aura_check_mode;

        v_flex()
            .id("aura-runtime-card")
            .test_support()
            .role(Role::Group)
            .aria_label(tr("agents.aura.title"))
            .gap(space(2.5))
            .child(muted(tr("agents.aura.intro"), cx))
            .child(
                h_flex()
                    .gap(space(2.))
                    .flex_wrap()
                    .items_center()
                    .child(
                        h_flex()
                            .id("aura-runtime-state")
                            .role(Role::Status)
                            .aria_label(state_text)
                            .test_support()
                            .gap(space(1.5))
                            .items_center()
                            .children(starting.then(|| Spinner::new().small()))
                            .child(state_badge),
                    )
                    .child(
                        div()
                            .id("aura-runtime-context-badge")
                            .role(Role::Status)
                            .aria_label(baseline_label.clone())
                            .test_support()
                            .px(space(2.))
                            .py(space(0.5))
                            .rounded_full()
                            .border_1()
                            .border_color(cx.theme().border)
                            .font(tabular_font(FontWeight::MEDIUM))
                            .text_size(text_caption())
                            .text_color(cx.theme().foreground)
                            .child(baseline_label),
                    )
                    .when_some(protocol_text, |row, proto| {
                        row.child(
                            div()
                                .id("aura-runtime-protocol")
                                .test_support()
                                .text_size(text_caption())
                                .text_color(cx.theme().muted_foreground)
                                .child(proto),
                        )
                    }),
            )
            .when_some(sessions_text.zip(engines_text), |col, (sessions, engines)| {
                let combined = i18n::join(&sessions, &engines);
                col.child(
                    div()
                        .id("aura-runtime-engines")
                        .role(Role::Status)
                        .aria_label(combined.clone())
                        .test_support()
                        .font(tabular_font(FontWeight::NORMAL))
                        .text_size(text_caption())
                        .text_color(cx.theme().muted_foreground)
                        .whitespace_normal()
                        .child(combined),
                )
            })
            .when_some(host.as_ref().and_then(|h| h.refusal.as_deref()), |col, refusal| {
                let text = format_aura_refusal(refusal);
                col.child(
                    div()
                        .id("aura-runtime-refusal")
                        .role(Role::Alert)
                        .aria_label(text.clone())
                        .test_support()
                        .child(Alert::warning("aura-runtime-refusal-alert", text).small()),
                )
            })
            .when(host.as_ref().is_some_and(|h| !h.problems.is_empty()), |col| {
                let problems = host.as_ref().map(|h| h.problems.as_slice()).unwrap_or_default();
                col.child(
                    v_flex()
                        .id("aura-runtime-problems")
                        .role(Role::List)
                        .aria_label(tr("agents.aura.problems_title"))
                        .test_support()
                        .gap(space(1.5))
                        .child(
                            h_flex()
                                .gap(space(1.5))
                                .items_center()
                                .child(
                                    Icon::new(IconName::TriangleAlert)
                                        .xsmall()
                                        .text_color(cx.theme().warning),
                                )
                                .child(
                                    div()
                                        .text_size(text_caption())
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(cx.theme().muted_foreground)
                                        .child(tr("agents.aura.problems_title")),
                                ),
                        )
                        .children(
                            problems
                                .iter()
                                .enumerate()
                                .map(|(ix, p)| render_problem_row("aura-host", ix, p, cx)),
                        ),
                )
            })
            .child(
                h_flex()
                    .id("aura-runtime-modes")
                    .gap(space(1.5))
                    .flex_wrap()
                    .items_center()
                    .children(
                        [AuraHostMode::AgentWork, AuraHostMode::CallTranslation].into_iter().map(
                            |mode| {
                                let selected = check_mode == mode;
                                Button::new(ElementId::from(format!("aura-mode-{}", mode.wire())))
                                    .xsmall()
                                    .design_secondary(cx)
                                    .selected(selected)
                                    .toggled(selected)
                                    .design_label(tr(mode_label_key(mode)))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.aura_check_mode = mode;
                                        cx.notify();
                                    }))
                            },
                        ),
                    ),
            )
            .when_some(models_report, |col, report| {
                let mode_name = tr(mode_label_key(report.mode));
                let report_ok = report.effective_ready();
                let summary = if let Some(refusal) = report.refusal.as_deref() {
                    format_aura_refusal(refusal)
                } else if report_ok {
                    tr_args("agents.aura.models.ready", &[("mode", &mode_name)])
                } else {
                    tr_args("agents.aura.models.unready", &[("mode", &mode_name)])
                };
                col.child(
                    v_flex()
                        .id("aura-models-report")
                        .role(if report_ok { Role::Status } else { Role::Alert })
                        .aria_label(summary.clone())
                        .test_support()
                        .gap(space(1.5))
                        .child(if report_ok {
                            Alert::success("aura-models-report-alert", summary).small()
                        } else {
                            Alert::warning("aura-models-report-alert", summary).small()
                        })
                        .children(
                            report
                                .problems
                                .iter()
                                .enumerate()
                                .map(|(ix, p)| render_problem_row("aura-models", ix, p, cx)),
                        ),
                )
            })
            .child(
                h_flex()
                    .gap(space(2.))
                    .flex_wrap()
                    .child(
                        Button::new("aura-runtime-refresh")
                            .small()
                            .design_secondary(cx)
                            .icon(IconName::RefreshCw)
                            .design_label(tr("agents.aura.refresh"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.refresh_aura_status(cx);
                            })),
                    )
                    .child(
                        Button::new("aura-runtime-check-models")
                            .small()
                            .design_secondary(cx)
                            .design_label(tr("agents.aura.check_models"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.check_aura_models(cx);
                            })),
                    )
                    .children(can_start.then(|| {
                        Button::new("aura-runtime-start")
                            .small()
                            .design_primary(cx)
                            .design_label(tr("agents.aura.start"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.manage_aura_runtime(
                                    AuraRuntimeManageAction::Start,
                                    window,
                                    cx,
                                );
                            }))
                    }))
                    .children(can_stop.then(|| {
                        Button::new("aura-runtime-stop")
                            .small()
                            .design(ButtonKind::DangerQuiet, cx)
                            .design_label(tr("agents.aura.stop"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.manage_aura_runtime(AuraRuntimeManageAction::Stop, window, cx);
                            }))
                    })),
            )
            .into_any_element()
    }
}
