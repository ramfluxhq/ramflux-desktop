// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Shared per-agent realtime voice call and synthesis voice preset controls
//! used in the new-agent wizard and per-agent configuration form.

use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::Selectable as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::v_flex;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, ElementId, Entity, Role, SharedString, Window, div};
use ramflux_desktop_core::{CURATED_VOICE_PRESETS, is_valid_voice_preset};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::{space, text_caption};

use super::AgentsPanel;
use crate::i18n::tr;
use crate::style::DesignButton as _;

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
