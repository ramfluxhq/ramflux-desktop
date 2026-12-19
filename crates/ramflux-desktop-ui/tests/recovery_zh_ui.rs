// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Localization check for Desktop L1 unlink, local removal, and session-ended
//! notices across all 6 shipped beta locales (`en`, `zh-CN`, `zh-TW`, `ja`,
//! `ko`, `es`).

mod common;

use common::*;
use ramflux_desktop_ui::i18n::{set_locale, tr};

const BETA_LOCALES: [&str; 6] = ["en", "zh-CN", "zh-TW", "ja", "ko", "es"];

#[test]
fn desktop_l1_unlink_and_session_ended_strings_are_translated_in_all_beta_locales() {
    let _locale = locale_guard();
    let keys = [
        "settings.account.this_device_title",
        "settings.account.this_device_help",
        "settings.account.unlink_device",
        "settings.account.remove_local",
        "settings.account.unlink_offline_error",
        "settings.account.unlink_retry",
        "settings.account.username_mobile_only",
        "settings.devices.link_primary_only",
        "confirm.device.unlink_self",
        "confirm.device.unlink_self_detail",
        "confirm.device.unlink_self_offline_detail",
        "confirm.account.remove_local",
        "confirm.account.remove_local_detail",
        "entry.session_ended.deleted",
        "entry.session_ended.unlinked",
        "entry.session_ended.removed",
        "group.agent.reset_denied",
    ];
    for locale in BETA_LOCALES {
        set_locale(locale);
        for key in keys {
            let value = tr(key);
            assert!(
                !value.trim().is_empty() && value.as_ref() != key,
                "{locale}: missing translation for {key}"
            );
        }
    }
    set_locale("en");
}
