// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! Settings · Notifications: how much of a message a system notification
//! shows. A local preference, not an intent: nothing here reaches the store
//! or the source. The choice applies at once and is saved on this device
//! (see [`crate::notify`]). Whatever the level, nothing is shown while an
//! account's app lock is engaged.

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::setting::{SettingGroup, SettingItem, SettingPage};
use gpui_kit::component::{StyledExt as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{App, IntoElement, SharedString, div, rems};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::space;
use ramflux_desktop_sdk::local::PreviewLevel;

use crate::i18n::tr;
use crate::notify;

/// The key of a level's name (`settings.notifications.level.<key>`).
const fn level_key(level: PreviewLevel) -> &'static str {
    match level {
        PreviewLevel::SenderAndText => "sender_and_text",
        PreviewLevel::SenderOnly => "sender_only",
        PreviewLevel::Nothing => "nothing",
    }
}

/// The notifications section: a one-line note, then the preview choice.
pub fn page(_: &App) -> SettingPage {
    SettingPage::new(tr("settings.section.notifications")).group(
        SettingGroup::new()
            .item(SettingItem::render(|_, _, cx: &mut App| body(cx).into_any_element())),
    )
}

fn body(cx: &App) -> impl IntoElement {
    let palette = ramflux_desktop_navigation::palette(cx);
    let rem = |px: f32| rems(px / 15.0);
    let current = notify::preview_level(cx);
    let options = PreviewLevel::ALL.into_iter().map(|level| {
        let selected = level == current;
        let key = level_key(level);
        let name = tr(&format!("settings.notifications.level.{key}"));
        let help = tr(&format!("settings.notifications.level.{key}_help"));
        Button::new(SharedString::from(format!("notifications-level-{key}")))
            .ghost()
            .w_full()
            .h_auto()
            .p(rem(12.0))
            .toggled(selected)
            .accessibility_label(name.clone())
            .on_click(move |_, _, cx| notify::set_preview(level, cx))
            .child(
                h_flex()
                    .w_full()
                    .gap(space(3.))
                    .child(crate::controls::radio_indicator(selected, cx))
                    .child(
                        v_flex()
                            .gap(space(1.))
                            .child(
                                div().text_size(rem(palette.size_body)).font_medium().child(name),
                            )
                            .child(
                                div()
                                    .text_size(rem(palette.size_secondary))
                                    .text_color(palette.secondary)
                                    .child(help),
                            ),
                    )
                    .when(level == PreviewLevel::default(), |row| {
                        row.child(div().flex_1()).child(
                            div()
                                .px(space(2.))
                                .py(rem(4.0))
                                .rounded(rem(palette.radius_chip))
                                .bg(palette.surface)
                                .text_size(rem(palette.size_meta))
                                .child(tr("settings.notifications.default")),
                        )
                    }),
            )
    });
    let list = v_flex()
        .id("notifications-levels")
        .test_support()
        .role(gpui_kit::Role::RadioGroup)
        .aria_label(tr("settings.notifications.preview"))
        .rounded(rem(palette.radius_input))
        .border_1()
        .border_color(palette.line_strong)
        .bg(palette.surface_white)
        .children(options);
    v_flex()
        .id("notifications")
        .w_full()
        .gap(rem(24.0))
        .child(
            div()
                .text_size(rem(palette.size_body))
                .text_color(palette.secondary)
                .child(tr("settings.notifications.local_only")),
        )
        .child(
            v_flex()
                .gap(space(2.))
                .child(
                    div()
                        .text_size(rem(palette.size_subheading))
                        .font_semibold()
                        .child(tr("settings.notifications.preview")),
                )
                .child(list)
                .child(
                    div()
                        .text_size(rem(palette.size_secondary))
                        .text_color(palette.secondary)
                        .child(tr("settings.notifications.preview_help")),
                ),
        )
}
