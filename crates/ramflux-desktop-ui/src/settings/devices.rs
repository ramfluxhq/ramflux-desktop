// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Settings · Devices: the account's devices (their private names, platform,
//! last active day, revoked), renaming, revocation through the confirm strip,
//! and own-device sync export and import.

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::setting::{SettingGroup, SettingItem, SettingPage};
use gpui_kit::component::{Sizable as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{App, SharedString, div};
use ramflux_desktop_core::{Device, Listing, SourceStatus, SyncDirection, UiEventKind};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::space;
use ramflux_desktop_navigation::{generated::catalog, palette};

use super::{SectionContext, SettingsSection, presentation};
use crate::file_dialog::{self, StartDir};
use crate::i18n::{self, tr, tr_args};
use crate::ids::domain_id;
use crate::style::DesignButton as _;

/// File name suggested for an exported sync bundle.
pub const SYNC_FILE_NAME: &str = "ramflux-device-sync.bundle";

/// The devices section.
pub(crate) fn page(
    context: &SectionContext,
    errors: &super::errors::ErrorScope,
    on_link_device: impl Fn(&mut gpui_kit::Window, &mut App) + Clone + 'static,
    cx: &App,
) -> SettingPage {
    let account = super::account::active_account(context, cx).map(|account| account.id);
    let rendered = context.store.read(cx).active_account().cloned();
    let store = context.store.read(cx).store();
    let devices: Vec<Device> = store
        .devices()
        .filter(|device| account.as_ref() == Some(&device.account_id))
        .cloned()
        .collect();
    let this_device_is_primary = devices.iter().any(|d| d.this_device && d.is_primary);
    // Listed per account: one account's answer never ends another's loading.
    let listed = errors.devices_listed(rendered.as_ref()) && store.is_listed(Listing::Devices);
    let offline = store.source_status() == SourceStatus::Disconnected;
    let store_offline = store.source_status() != SourceStatus::Connected;
    // Only a directory failure newer than the last success, switch or
    // reconnect for this account explains an empty list.
    let failure = errors
        .current_method(
            rendered.as_ref(),
            SettingsSection::Devices,
            super::errors::DEVICE_LIST,
            store,
        )
        .map(|failure| i18n::backend_text(&failure.message));
    let revoke_reason = crate::gate::reason(store, ramflux_desktop_core::methods::DEVICE_REVOKE);
    let rename_reason = crate::gate::reason(store, ramflux_desktop_core::methods::DEVICE_RENAME);
    let sink = context.sink(SettingsSection::Devices);
    let list_sink = sink.clone();
    let export_reason = crate::gate::reason(
        context.store.read(cx).store(),
        ramflux_desktop_core::methods::DEVICE_SYNC_EXPORT,
    );
    let render_list = move |window: &mut gpui_kit::Window, cx: &mut App| -> gpui_kit::AnyElement {
        // The devices whose "Technical details" are open (view-local).
        let open_details = window.use_keyed_state("settings-devices-details", cx, |_, _| {
            std::collections::BTreeSet::<String>::new()
        });
        // The device being renamed and its name field (view-local).
        let renaming =
            window.use_keyed_state("settings-devices-renaming", cx, |_, _| None::<Renaming>);
        let rename_input =
            window.use_keyed_state("settings-devices-rename-input", cx, |window, cx| {
                InputState::new(window, cx).placeholder(tr("settings.devices.rename_placeholder"))
            });
        if devices.is_empty() {
            let (title, description, kind) = if let Some(reason) = failure.as_ref() {
                (tr("settings_ui.devices_error"), reason.clone(), catalog::StateKind::Error)
            } else if offline {
                (
                    tr("settings_ui.offline"),
                    tr("settings_ui.offline_help"),
                    catalog::StateKind::Offline,
                )
            } else if listed {
                (
                    tr("settings.devices.none"),
                    tr("settings_ui.devices_empty_help"),
                    catalog::StateKind::Empty,
                )
            } else {
                (
                    tr("settings_ui.devices_loading"),
                    tr("settings_ui.devices_loading_help"),
                    catalog::StateKind::Loading,
                )
            };
            return presentation::notice("settings-devices-state", title, description, kind, cx);
        }
        v_flex()
            .id("settings-devices")
            .test_support()
            .min_w_0()
            .children(devices.iter().map(|device| {
                let detail = device_detail(device);
                let revoke = (!device.revoked && !device.this_device).then(|| {
                    let sink = list_sink.clone();
                    let device_id = device.id.clone();
                    // Design G08: a quiet danger button.
                    Button::new("revoke")
                        .design_danger_quiet(cx)
                        .design_label(tr("settings.devices.revoke"))
                        .on_click(move |_, window, cx| {
                            sink.emit(
                                UiEventKind::RevokeDevicePressed { device_id: device_id.clone() },
                                window,
                                cx,
                            );
                        })
                });
                // A chip for this device or a revoked one, else the action.
                let chip = if device.this_device {
                    Some(super::design::chip(tr("settings.devices.this_chip"), cx))
                } else if device.revoked {
                    Some(super::design::chip(tr("settings.devices.revoked_chip"), cx))
                } else {
                    None
                };
                let editing = renaming
                    .read(cx)
                    .as_ref()
                    .is_some_and(|open| open.device == device.id.as_str());
                let rename = (!device.revoked && !editing).then(|| {
                    let renaming = renaming.clone();
                    let input = rename_input.clone();
                    let key = device.id.to_string();
                    let label = plain_label(&device.label);
                    Button::new(domain_id("device-rename", &device.id))
                        .design_secondary(cx)
                        .design_label(tr("settings.devices.rename"))
                        .on_click(move |_, window, cx| {
                            input.update(cx, |input, cx| {
                                input.set_value(label.clone(), window, cx);
                                input.focus(window, cx);
                            });
                            renaming.update(cx, |open, cx| {
                                *open = Some(Renaming { device: key.clone(), problem: None });
                                cx.notify();
                            });
                            window.refresh();
                        })
                });
                let action = h_flex()
                    .gap(space(2.))
                    .children(chip)
                    .children(
                        rename.map(|button| crate::gate::gated(button, rename_reason.clone(), cx)),
                    )
                    .children(
                        revoke.map(|button| crate::gate::gated(button, revoke_reason.clone(), cx)),
                    );
                // This SDK version provides no authenticated platform/origin
                // facts. Never infer native custody from a label or local flag.
                let trust = ramflux_desktop_core::projection::devices::trust(device, None);
                v_flex()
                    .id(domain_id("device", &device.id))
                    .test_support()
                    .min_w_0()
                    .child(super::design::row(
                        // The name the account gave the device, else a
                        // person's word for it; its id is only in the
                        // disclosure below.
                        device_title(device),
                        detail,
                        Some(action.into_any_element()),
                        cx,
                    ))
                    .when(editing, |row| {
                        row.child(rename_form(&device.id, &rename_input, &renaming, &list_sink, cx))
                    })
                    .child({
                        let key = device.id.to_string();
                        let open = open_details.read(cx).contains(&key);
                        let toggle_state = open_details.clone();
                        let toggle_key = key.clone();
                        v_flex()
                            .id(domain_id("device-technical", &device.id))
                            .test_support()
                            .gap(space(1.))
                            .child(
                                h_flex().child(
                                    Button::new(domain_id("device-details-toggle", &device.id))
                                        .ghost()
                                        .small()
                                        .icon(if open {
                                            gpui_kit::component::IconName::ChevronDown
                                        } else {
                                            ramflux_desktop_navigation::direction::forward_icon()
                                        })
                                        .label(tr("node.details"))
                                        .on_click(move |_, window, cx| {
                                            toggle_state.update(cx, |set, cx| {
                                                if !set.remove(&toggle_key) {
                                                    set.insert(toggle_key.clone());
                                                }
                                                cx.notify();
                                            });
                                            window.refresh();
                                        }),
                                ),
                            )
                            .when(open, |column| {
                                column.child(
                                    div()
                                        .id(domain_id("device-id", &device.id))
                                        .test_support()
                                        .text_size(gpui_kit::rems(
                                            palette(cx).size_secondary / 15.0,
                                        ))
                                        .text_color(palette(cx).secondary)
                                        .child(SharedString::from(device.id.to_string())),
                                )
                            })
                    })
                    .when(
                        trust == ramflux_desktop_core::projection::devices::DeviceTrust::Unverified
                            && !device.revoked
                            && !device.this_device
                            && device.platform.is_none(),
                        |row| {
                            // The daemon lists no platform or origin facts yet:
                            // another device says so in one neutral line.
                            row.child(
                                div()
                                    .id("device-origin-note")
                                    .test_support()
                                    .role(gpui_kit::Role::Status)
                                    .aria_label(tr("settings.devices.no_details"))
                                    .pb(space(3.))
                                    .border_b_1()
                                    .border_color(palette(cx).line)
                                    .text_size(gpui_kit::rems(palette(cx).size_secondary / 15.0))
                                    .text_color(palette(cx).secondary)
                                    .child(tr("settings.devices.no_details")),
                            )
                        },
                    )
            }))
            .into_any_element()
    };
    // Design G08: "Linked devices" with the primary-only "Link a new device"
    // shown only when this device holds primary custody, the rows, then sync.
    let linked = SettingItem::render(move |_, window, cx: &mut App| {
        let rows = render_list(window, cx);
        let offline = store_offline;
        let offline_reason = offline.then(|| tr("settings.devices.link_offline"));
        let start_link = on_link_device.clone();
        super::design::section("devices-linked", SharedString::default(), cx)
            .child(
                h_flex()
                    .w_full()
                    .child(
                        div()
                            .flex_1()
                            .text_size(gpui_kit::rems(palette(cx).size_subheading / 15.0))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(tr("settings.devices.linked")),
                    )
                    .when(this_device_is_primary, |row| {
                        row.child(crate::gate::gated(
                            crate::style::primary_button("settings-link-device", cx)
                                .label(tr("settings_ui.link_device"))
                                .on_click(move |_, window, cx| start_link(window, cx)),
                            offline_reason.clone(),
                            cx,
                        ))
                    }),
            )
            .when(!this_device_is_primary, |col| {
                col.child(
                    div()
                        .id("settings-link-device-primary-only")
                        .test_support()
                        .child(super::design::help(tr("settings.devices.link_primary_only"), cx)),
                )
            })
            .children(
                this_device_is_primary
                    .then_some(offline_reason)
                    .flatten()
                    .map(|reason| super::design::help(reason, cx)),
            )
            .child(rows)
            .into_any_element()
    });
    let sync = SettingItem::render(move |_, _, cx: &mut App| {
        let export = sink.clone();
        let buttons = h_flex().flex_wrap().gap(space(2.)).child(crate::gate::gated(
            Button::new("sync-export")
                .design_secondary(cx)
                .design_label(tr("settings.devices.export"))
                .on_click(move |_, window, cx| {
                    let export = export.clone();
                    file_dialog::save_as(
                        StartDir::Documents,
                        SYNC_FILE_NAME,
                        window,
                        cx,
                        move |path, window, cx| {
                            export.emit(
                                UiEventKind::DeviceSyncRequested {
                                    direction: SyncDirection::Export,
                                    path,
                                },
                                window,
                                cx,
                            );
                        },
                    );
                }),
            export_reason.clone(),
            cx,
        ));
        super::design::section("devices-sync", tr("settings.devices.sync"), cx)
            .child(super::design::help(tr("settings.devices.sync_help"), cx))
            .child(buttons)
            .into_any_element()
    });
    SettingPage::new(tr("settings.section.devices"))
        .group(SettingGroup::new().item(linked).item(sync))
}

/// A device's title: the name the account gave it, else "This device" or
/// "Other device".
fn device_title(device: &Device) -> SharedString {
    let label = plain_label(&device.label);
    if label.is_empty() {
        tr(if device.this_device {
            "settings.devices.this_device"
        } else {
            "settings.devices.other_device"
        })
    } else {
        // A name another device of the account set: it never reorders the
        // text around it.
        SharedString::from(crate::i18n::bidi::isolate(&label))
    }
}

/// A device name as it is shown and edited: without directional controls
/// and without line or paragraph separators (a name is one line).
fn plain_label(label: &str) -> String {
    crate::i18n::bidi::strip_controls(label)
        .chars()
        .filter(|c| !matches!(c, '\u{2028}' | '\u{2029}'))
        .collect()
}

/// The platform's name for a platform the device declared (`None` for one
/// this client does not know).
fn platform_name(platform: &str) -> Option<SharedString> {
    let key = match platform {
        "ios" => "settings.devices.platform.ios",
        "android" => "settings.devices.platform.android",
        "macos" => "settings.devices.platform.macos",
        "linux" => "settings.devices.platform.linux",
        "windows" => "settings.devices.platform.windows",
        "cli" => "settings.devices.platform.cli",
        _ => return None,
    };
    Some(tr(key))
}

/// The line under a device's title: revoked; else its platform and, for
/// another device, the day it was last active ("Never seen" before any).
/// This device says nothing more than its platform: the chip says the rest.
fn device_detail(device: &Device) -> SharedString {
    if device.revoked {
        return tr("settings.devices.revoked");
    }
    let platform = device.platform.as_deref().and_then(platform_name);
    let activity = (!device.this_device).then(|| {
        device.last_seen.map_or_else(
            || tr("settings.devices.never"),
            |day| tr_args("settings.devices.last_active", &[("date", &i18n::format::date(day))]),
        )
    });
    match (platform, activity) {
        (Some(platform), Some(activity)) => {
            tr_args("settings.devices.detail", &[("platform", &platform), ("activity", &activity)])
        }
        (Some(text), None) | (None, Some(text)) => text,
        (None, None) => SharedString::default(),
    }
}

/// The device whose name field is open, and why its last Save was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Renaming {
    device: String,
    problem: Option<&'static str>,
}

/// Why a typed device name cannot be saved: the key of its sentence.
fn label_problem(label: &str) -> Option<&'static str> {
    if label.is_empty() {
        Some("settings.devices.rename_empty")
    } else if label.len() > ramflux_desktop_core::policy::DEVICE_LABEL_MAX_BYTES {
        Some("settings.devices.rename_too_long")
    } else {
        None
    }
}

/// The name field under a device being renamed, with Cancel and Save. Save
/// sends a name of one to 64 bytes (the daemon normalises it); otherwise it
/// says why under the field and keeps the field open.
fn rename_form(
    device_id: &ramflux_desktop_core::DeviceId,
    input: &gpui_kit::Entity<InputState>,
    renaming: &gpui_kit::Entity<Option<Renaming>>,
    sink: &crate::bubble::EventSink,
    cx: &App,
) -> gpui_kit::AnyElement {
    let problem = renaming.read(cx).as_ref().and_then(|open| open.problem);
    let cancel = {
        let renaming = renaming.clone();
        Button::new("device-rename-cancel")
            .design_secondary(cx)
            .design_label(tr("settings.devices.rename_cancel"))
            .on_click(move |_, window, cx| {
                renaming.update(cx, |open, cx| {
                    *open = None;
                    cx.notify();
                });
                window.refresh();
            })
    };
    let save = {
        let renaming = renaming.clone();
        let input = input.clone();
        let sink = sink.clone();
        let device_id = device_id.clone();
        crate::style::primary_button("device-rename-save", cx)
            .label(tr("settings.devices.rename_save"))
            .on_click(move |_, window, cx| {
                let label = input.read(cx).value().trim().to_owned();
                let problem = label_problem(&label);
                if problem.is_none() {
                    sink.emit(
                        UiEventKind::RenameDevicePressed { device_id: device_id.clone(), label },
                        window,
                        cx,
                    );
                }
                renaming.update(cx, |open, cx| {
                    *open = problem.map(|problem| Renaming {
                        device: device_id.to_string(),
                        problem: Some(problem),
                    });
                    cx.notify();
                });
                window.refresh();
            })
    };
    v_flex()
        .id(domain_id("device-rename-form", device_id))
        .test_support()
        .gap(space(2.))
        .pb(space(3.))
        .child(
            Input::new(input)
                .id("device-rename-input")
                .aria_label(tr("settings.devices.rename_label")),
        )
        .children(problem.map(|key| {
            div()
                .id("device-rename-problem")
                .test_support()
                .role(gpui_kit::Role::Status)
                .text_size(gpui_kit::rems(palette(cx).size_secondary / 15.0))
                .text_color(palette(cx).danger)
                .child(tr(key))
        }))
        // The buttons sit at the row's end in either direction.
        .child(h_flex().gap(space(2.)).child(div().flex_1()).child(cancel).child(save))
        .into_any_element()
}
