// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Settings · Notifications: how much of a message a system notification
//! shows. A local preference, not an intent: nothing here reaches the store
//! or the source. The choice applies at once and is saved on this device
//! (see [`crate::notify`]). Whatever the level, nothing is shown while an
//! account's app lock is engaged. When the system does not let the app show
//! notifications, the page says so and what to do: on macOS with a button
//! to the system's notification settings, on Linux when no notification
//! service answers.

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::setting::{SettingGroup, SettingItem, SettingPage};
use gpui_kit::component::{StyledExt as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{App, IntoElement, Window, div, rems};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::space;
use ramflux_desktop_sdk::local::PreviewLevel;

use crate::controls::{RadioChoice, radio_list};
use crate::i18n::{tr, tr_args};
use crate::notify::{self, Permission};
use crate::style::DesignButton as _;

/// System Settings › Notifications, at this app (macOS).
const NOTIFICATION_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.Notifications-Settings.extension?id=org.ramflux.desktop";

/// The warning a permission calls for: its id and text key, or none.
pub(crate) fn permission_warning(permission: Permission) -> Option<(&'static str, &'static str)> {
    match permission {
        Permission::Denied => Some(("notifications-denied", "settings.notifications.denied")),
        // Linux has no per-app permission: unavailable means that no
        // notification service answers.
        Permission::Unavailable if cfg!(target_os = "linux") => {
            Some(("notifications-no-server", "settings.notifications.no_server"))
        }
        Permission::Unavailable => {
            Some(("notifications-unavailable", "settings.notifications.unavailable"))
        }
        Permission::Unknown | Permission::Granted => None,
    }
}

/// The key of a level's name (`settings.notifications.level.<key>`).
pub(crate) const fn level_key(level: PreviewLevel) -> &'static str {
    match level {
        PreviewLevel::SenderAndText => "sender_and_text",
        PreviewLevel::SenderOnly => "sender_only",
        PreviewLevel::Generic => "generic",
    }
}

/// The notifications section: a one-line note, the system's permission
/// when it refuses, then the preview choice.
pub fn page(_: &App) -> SettingPage {
    SettingPage::new(tr("settings.section.notifications")).group(SettingGroup::new().item(
        SettingItem::render(|_, window: &mut Window, cx: &mut App| {
            body(window, cx).into_any_element()
        }),
    ))
}

fn body(window: &mut Window, cx: &mut App) -> impl IntoElement {
    let palette = ramflux_desktop_navigation::palette(cx);
    let rem = |px: f32| rems(px / 15.0);
    let current = notify::preview_level(cx);
    let choices: Vec<RadioChoice> = PreviewLevel::ALL
        .into_iter()
        .map(|level| {
            let key = level_key(level);
            let name = tr(&format!("settings.notifications.level.{key}"));
            let help = tr(&format!("settings.notifications.level.{key}_help"));
            let default = level == PreviewLevel::default();
            let accessible = if default {
                tr_args("settings.notifications.default_named", &[("name", &name)])
            } else {
                name.clone()
            };
            RadioChoice {
                id: format!("notifications-level-{key}").into(),
                name: accessible,
                description: Some(help.clone()),
                selected: level == current,
                content: v_flex()
                    .gap(space(1.))
                    .child(
                        // The default chip sits right after the name, as in
                        // Appearance.
                        h_flex()
                            .gap(space(2.))
                            .items_center()
                            .child(
                                div().text_size(rem(palette.size_body)).font_medium().child(name),
                            )
                            .when(default, |row| {
                                row.child(super::design::chip(
                                    tr("settings.notifications.default"),
                                    cx,
                                ))
                            }),
                    )
                    .child(
                        div()
                            .text_size(rem(palette.size_secondary))
                            .text_color(palette.secondary)
                            .child(help),
                    )
                    .into_any_element(),
            }
        })
        .collect();
    let list = radio_list(
        "notifications-levels",
        tr("settings.notifications.preview"),
        choices,
        |ix, _, cx| {
            if let Some(level) = PreviewLevel::ALL.get(ix) {
                notify::set_preview(*level, cx);
            }
        },
        window,
        cx,
    )
    .test_support()
    .rounded(rem(palette.radius_input))
    .border_1()
    .border_color(palette.line_strong)
    .bg(palette.surface_white);
    let permission = notify::permission(cx);
    let warning = permission_warning(permission);
    // On macOS a refusal comes with the way to the system's settings.
    let open = (cfg!(target_os = "macos") && permission == Permission::Denied).then(|| {
        Button::new("notifications-open-settings")
            .small()
            .flex_none()
            .design_secondary(cx)
            .design_label(tr("settings.notifications.open_system_settings"))
            .on_click(|_, _, cx| cx.open_url(NOTIFICATION_SETTINGS))
    });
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
        .when_some(warning, |page, (id, key)| {
            page.child(
                crate::status::tip_bar(crate::status::Tone::Warning, None, tr(key), cx)
                    .when_some(open, |bar, open| bar.child(open))
                    .id(id)
                    .test_support(),
            )
        })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_refusal_names_its_own_text() {
        assert_eq!(permission_warning(Permission::Granted), None);
        assert_eq!(permission_warning(Permission::Unknown), None);
        assert_eq!(
            permission_warning(Permission::Denied),
            Some(("notifications-denied", "settings.notifications.denied"))
        );
        let unavailable = permission_warning(Permission::Unavailable).map(|(_, key)| key);
        if cfg!(target_os = "linux") {
            assert_eq!(unavailable, Some("settings.notifications.no_server"));
        } else {
            assert_eq!(unavailable, Some("settings.notifications.unavailable"));
        }
        assert!(NOTIFICATION_SETTINGS.ends_with(ramflux_desktop_sdk::local::identity::APP_ID));
    }
}
