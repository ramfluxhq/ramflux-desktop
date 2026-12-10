// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! System and fallback notices: quiet status lines inside the conversation.

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{App, IntoElement, div};
use ramflux_desktop_core::{
    FallbackPayload, SystemLevel, SystemPayload, UiEventKind, history_erase,
};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary};

use crate::i18n::{self, tr};

/// Renders a system note. The level is named in text, not only by color.
/// A PRX history erase that failed offers Retry, which asks the daemon to
/// erase again.
pub fn system(
    payload: &SystemPayload,
    sink: &crate::bubble::EventSink,
    cx: &App,
) -> impl IntoElement {
    let (icon, color) = match payload.level {
        SystemLevel::Info => (IconName::Info, cx.theme().muted_foreground),
        SystemLevel::Warning => (IconName::TriangleAlert, cx.theme().warning),
        SystemLevel::Error => (IconName::CircleAlert, cx.theme().danger),
    };
    let text = i18n::backend_text(&payload.text);
    h_flex()
        .id("system-note")
        .aria_label(text.clone())
        .gap(space(2.))
        .text_size(text_secondary())
        .child(Icon::new(icon).small().text_color(color))
        .child(
            div().text_color(crate::tone::text(color, cx)).child(i18n::system_level(payload.level)),
        )
        .child(div().min_w_0().text_color(cx.theme().foreground).child(text))
        .when(payload.text == history_erase::FAILED, |line| {
            let sink = sink.clone();
            line.child(
                gpui_kit::component::button::Button::new("history-erase-retry")
                    .ghost()
                    .xsmall()
                    .label(tr("moment.history_erase.retry"))
                    .on_click(move |_, window, cx| {
                        sink.emit(UiEventKind::RetryHistoryErasePressed, window, cx)
                    }),
            )
        })
        .test_support()
}

/// Renders a capability downgrade notice.
pub fn fallback(payload: &FallbackPayload, cx: &App) -> impl IntoElement {
    // An attachment or a card received in an MLS group is not shown yet.
    let opaque = payload.reason == "mls.opaque";
    let reason = if opaque {
        tr("group.timeline.opaque")
    } else {
        crate::i18n::backend_text(&payload.reason)
    };
    v_flex()
        .id("fallback-notice")
        .aria_label(reason.clone())
        .gap(space(1.))
        .text_size(text_secondary())
        .child(
            h_flex()
                .gap(space(2.))
                .text_color(cx.theme().muted_foreground)
                .child(Icon::new(IconName::EyeOff).small())
                .child(tr("moment.fallback.title"))
                .child(div().text_size(text_caption()).child(reason)),
        )
        .child(div().text_color(cx.theme().foreground).child(payload.text.clone()))
        .test_support()
}
