// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Diagnostics for the event stream and the daemon's background sync.
//! All displayed state comes from the store, without message content.

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::description_list::DescriptionList;
use gpui_kit::component::setting::{SettingGroup, SettingItem};
use gpui_kit::component::v_flex;
use gpui_kit::prelude::*;
use gpui_kit::{App, Role, SharedString, div};
use ramflux_desktop_core::{DaemonSyncState, SyncMode, SyncStatus};
use ramflux_desktop_navigation::scale::space;

use super::SectionContext;
use crate::i18n::{date_time, tr, tr_args};

/// The locale key naming `mode`.
pub fn mode_key(mode: SyncMode) -> &'static str {
    match mode {
        SyncMode::Connecting => "settings.diagnostics.sync_mode.connecting",
        SyncMode::Stream => "settings.diagnostics.sync_mode.stream",
        SyncMode::Polling => "settings.diagnostics.sync_mode.polling",
        SyncMode::Off => "settings.diagnostics.sync_mode.off",
    }
}

fn daemon_key(state: DaemonSyncState) -> &'static str {
    match state {
        DaemonSyncState::Running => "settings.diagnostics.daemon_sync.running",
        DaemonSyncState::Idle => "settings.diagnostics.daemon_sync.idle",
        DaemonSyncState::Error => "settings.diagnostics.daemon_sync.error",
    }
}

/// The label and value rows shown for `status`.
pub fn rows(status: &SyncStatus) -> Vec<(&'static str, SharedString)> {
    let mut rows = vec![("settings.diagnostics.sync_updates", tr(mode_key(status.mode)))];
    if let Some(reason) = &status.reason {
        rows.push(("settings.diagnostics.sync_reason", SharedString::from(reason.clone())));
    }
    if let Some(state) = status.daemon_sync {
        let value = match status.last_run {
            Some(at) => tr_args(
                "settings.diagnostics.daemon_sync.with_time",
                &[("state", &tr(daemon_key(state))), ("time", &date_time(at))],
            ),
            None => tr(daemon_key(state)),
        };
        rows.push(("settings.diagnostics.daemon_sync.label", value));
    }
    if let Some(waiting) = status.unrouted.filter(|n| *n > 0) {
        rows.push(("settings.diagnostics.sync_unrouted", SharedString::from(waiting.to_string())));
    }
    if let Some(cursor) = status.cursor {
        rows.push(("settings.diagnostics.sync_cursor", SharedString::from(cursor.to_string())));
    }
    rows
}

/// The message sync group, when an account is shown (its source reports
/// how it is kept up to date).
pub fn group(context: &SectionContext, cx: &App) -> Option<SettingGroup> {
    let status = context.store.read(cx).store().sync_status().cloned()?;
    let mode = tr(mode_key(status.mode));
    let rows = rows(&status);
    let item = SettingItem::render(move |_, _, _cx: &mut App| {
        let list = rows.iter().fold(DescriptionList::new().columns(1), |list, (key, value)| {
            list.item(tr(key), value.clone(), 1)
        });
        v_flex()
            .gap(space(3.))
            .child(
                div()
                    .id("diagnostics-sync")
                    .role(Role::Status)
                    .aria_label(mode.clone())
                    .test_support()
                    .child(list),
            )
            .into_any_element()
    });
    Some(SettingGroup::new().title(tr("settings.diagnostics.sync")).item(item))
}
