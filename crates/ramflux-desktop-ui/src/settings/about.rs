// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Settings · About: application version, legal notices, and support links.
//!
//! External links open in the system browser only after passing the same
//! `https` host check used elsewhere in the desktop client.

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::setting::{SettingGroup, SettingItem, SettingPage};
use gpui_kit::component::v_flex;
use gpui_kit::prelude::*;
use gpui_kit::{App, IntoElement, div, rems};

use super::design;
use crate::i18n::tr;
use crate::launch::version;
use crate::style::DesignButton as _;

/// Public privacy policy URL.
pub const PRIVACY_POLICY_URL: &str = "https://ramflux.org/privacy";

/// Public terms of use URL.
pub const TERMS_OF_USE_URL: &str = "https://ramflux.org/terms";

/// Public support URL.
pub const SUPPORT_URL: &str = "https://ramflux.org/support";

/// Opens a verified `https` URL in the system browser.
pub(crate) fn open_external_url(url: &str, cx: &mut App) {
    if ramflux_desktop_core::https_host(url).is_some() {
        cx.open_url(url);
    }
}

/// The about section: application version and persistent legal/support links.
pub fn page(_: &App) -> SettingPage {
    SettingPage::new(tr("settings.section.about")).group(
        SettingGroup::new()
            .item(SettingItem::render(|_, _, cx: &mut App| body(cx).into_any_element())),
    )
}

fn body(cx: &App) -> impl IntoElement {
    const LINKS: [(&str, &str, &str, &str, &str); 3] = [
        (
            "about-row-privacy",
            "about-link-privacy",
            "legal.privacy_policy",
            "legal.privacy_policy_help",
            PRIVACY_POLICY_URL,
        ),
        (
            "about-row-terms",
            "about-link-terms",
            "legal.terms_of_use",
            "legal.terms_of_use_help",
            TERMS_OF_USE_URL,
        ),
        (
            "about-row-support",
            "about-link-support",
            "legal.support",
            "legal.support_help",
            SUPPORT_URL,
        ),
    ];

    let app_section = design::section("about-app", tr("app.name"), cx).child(
        div().id("about-version-row").test_support().child(design::row(
            tr("settings.launch.version"),
            version::display(),
            None,
            cx,
        )),
    );

    let legal_section = LINKS.into_iter().fold(
        design::section("about-legal", tr("settings.about.legal_title"), cx),
        |section, (row_id, button_id, title_key, help_key, url)| {
            let title = tr(title_key);
            let help = tr(help_key);
            let button = Button::new(button_id)
                .small()
                .flex_none()
                .design_secondary(cx)
                .design_label(tr("settings.about.open"))
                .accessibility_label(title.clone())
                .tooltip(title.clone())
                .on_click(move |_, _, cx| open_external_url(url, cx))
                .into_any_element();
            section.child(div().id(row_id).test_support().child(design::row(
                title,
                help,
                Some(button),
                cx,
            )))
        },
    );

    v_flex()
        .id("settings-about")
        .test_support()
        .w_full()
        .gap(rems(24.0 / 15.0))
        .child(app_section)
        .child(legal_section)
}

#[cfg(test)]
mod tests {
    use super::{PRIVACY_POLICY_URL, SUPPORT_URL, TERMS_OF_USE_URL};

    #[test]
    fn legal_and_support_urls_are_valid_https_ramflux_links() {
        assert_eq!(PRIVACY_POLICY_URL, "https://ramflux.org/privacy");
        assert_eq!(TERMS_OF_USE_URL, "https://ramflux.org/terms");
        assert_eq!(SUPPORT_URL, "https://ramflux.org/support");
        for url in [PRIVACY_POLICY_URL, TERMS_OF_USE_URL, SUPPORT_URL] {
            assert!(!url.ends_with(".html"), "canonical route must omit .html: {url}");
            assert_eq!(ramflux_desktop_core::https_host(url), Some("ramflux.org"));
        }
    }
}
