// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Generated presentation slots around existing settings behavior owners.
use crate::i18n::tr;
use gpui_kit::component::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ElementId, IntoElement, Role, SharedString, TestSupportExt as _, div,
};
use ramflux_desktop_navigation::scale::space;
use ramflux_desktop_navigation::{generated::catalog, palette};

pub(super) fn contract_reason(gap: ramflux_desktop_sdk::business::ContractGap) -> SharedString {
    use ramflux_desktop_sdk::business::ContractGap;
    tr(match gap {
        ContractGap::DevicePairingApproval => "settings_ui.pairing_unavailable",
        ContractGap::AccountPrivacy => "settings_ui.privacy_unavailable",
        _ => "settings_ui.source_unavailable",
    })
}

pub(crate) fn field(label: SharedString, editor: impl IntoElement, cx: &App) -> AnyElement {
    // Keep the host's masked editor, IDs and one-shot secret handoff intact.
    gpui_kit::component::v_flex()
        .gap(space(2.))
        .min_w_0()
        // Design: a 13 px medium label above the editor.
        .child(
            div()
                .text_size(gpui_kit::rems(palette(cx).size_secondary / 15.0))
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .text_color(palette(cx).text)
                .child(label),
        )
        .child(editor)
        .into_any_element()
}

pub(super) struct NoticeSpec {
    pub(super) id: ElementId,
    pub(super) title: SharedString,
    pub(super) description: SharedString,
    pub(super) kind: catalog::StateKind,
}

pub(super) fn notice(
    id: impl Into<ElementId>,
    title: SharedString,
    description: SharedString,
    kind: catalog::StateKind,
    cx: &App,
) -> AnyElement {
    notice_with_dismiss(NoticeSpec { id: id.into(), title, description, kind }, None, cx)
}

pub(super) fn dismissible_notice(
    spec: NoticeSpec,
    dismiss_id: &'static str,
    on_dismiss: impl Fn(&mut gpui_kit::Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    use gpui_kit::component::Sizable as _;
    use gpui_kit::component::button::{Button, ButtonVariants as _};
    let close = Button::new(dismiss_id)
        .ghost()
        .xsmall()
        .icon(IconName::Close)
        .accessibility_label(tr("common.close"))
        .tooltip(tr("common.close"))
        .on_click(move |_, window, cx| on_dismiss(window, cx))
        .into_any_element();
    notice_with_dismiss(spec, Some(close), cx)
}

fn notice_with_dismiss(spec: NoticeSpec, dismiss: Option<AnyElement>, cx: &App) -> AnyElement {
    let NoticeSpec { id, title, description, kind } = spec;
    let bar = crate::status::tip_bar(
        if kind == catalog::StateKind::Error {
            crate::status::Tone::Danger
        } else {
            crate::status::Tone::Neutral
        },
        (kind == catalog::StateKind::Loading).then_some(IconName::LoaderCircle),
        crate::i18n::sentences(&title, &description),
        cx,
    )
    .children(dismiss);
    div()
        .id(id)
        .test_support()
        .role(if kind == catalog::StateKind::Error { Role::Alert } else { Role::Status })
        .aria_label(crate::i18n::sentences(&title, &description))
        .min_w_0()
        .w_full()
        .whitespace_normal()
        // Design `RF / Tip bar`: the tone's icon and one line of text
        // (title, then description), danger for an error.
        .child(bar)
        .into_any_element()
}

pub(super) fn offline(cx: &App) -> AnyElement {
    notice(
        "settings-offline",
        tr("settings_ui.offline"),
        tr("settings_ui.offline_help"),
        catalog::StateKind::Offline,
        cx,
    )
}
