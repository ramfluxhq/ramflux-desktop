// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The settings of an MLS group (board C23): the name and the approval
//! switch, for an owner or admin.
//!
//! - **One field per call.** Save sends the name alone (`group.settings.set`
//!   with the name); the switch sends the approval alone. The notification
//!   mode is a per-device setting of the info panel and is never sent here.
//! - **The name** is trimmed and checked locally (1 to 64 characters,
//!   `chars`); an unchanged name leaves Save off and calls nothing.
//! - **The confirmed value shows.** The field and the switch read the group
//!   as the store has it, never the requested value: a change shows only
//!   after the committed reply and the `settings` event (A5), with "Saving…"
//!   meanwhile. Turning approval off asks first (the confirmation carries the
//!   explanation and the hint); turning it on needs no confirmation.

use crate::style::DesignButton as _;
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Context, Entity, EventEmitter, FocusHandle, IntoElement, Render, Role, SharedString,
    Subscription, Window, div,
};
use ramflux_desktop_core::mls_group::{self as mls, AdminKind, AdminTarget, SettingsField};
use ramflux_desktop_core::{Scope, UiEventKind};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary};

use super::InspectorNav;

use crate::app::{StoreEvent, StoreHandle};
use crate::bubble::EventSink;
use crate::i18n::{self, tr};

/// The settings form and its view-local state.
pub struct MlsSettings {
    store: Entity<StoreHandle>,
    sink: EventSink,
    group: Option<String>,
    name: Entity<InputState>,
    /// A local problem with the name typed (no call was made).
    local: Option<SharedString>,
    focus: FocusHandle,
    can_go_back: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<InspectorNav> for MlsSettings {}

impl MlsSettings {
    /// A closed form.
    pub fn new(
        store: Entity<StoreHandle>,
        sink: EventSink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = i18n::localized_input("group.settings.name", window, cx, |input| input);
        let subscriptions = vec![
            cx.subscribe(&store, |this, _, event: &StoreEvent, cx| {
                if matches!(event, StoreEvent::Changed(_)) && this.group.is_some() {
                    cx.notify();
                }
            }),
            cx.subscribe_in(&name, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => this.save(window, cx),
                InputEvent::Change => {
                    this.local = None;
                    cx.notify();
                }
                _ => {}
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() {
                    this.close(window, cx);
                }
            }),
        ];
        Self {
            store,
            sink: sink.scoped(Scope::Panel("mls_settings".to_owned())),
            group: None,
            name,
            local: None,
            focus: cx.focus_handle(),
            can_go_back: false,
            _subscriptions: subscriptions,
        }
    }

    /// Sets whether the drawer header displays a Back button.
    pub fn set_can_go_back(&mut self, can_go_back: bool) {
        self.can_go_back = can_go_back;
    }

    /// Moves keyboard focus into the inspector drawer.
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus, cx);
    }

    /// Opens the form of `group_id` with its current name.
    pub fn open(&mut self, group_id: String, window: &mut Window, cx: &mut Context<Self>) {
        let current = self
            .store
            .read(cx)
            .store()
            .mls_group(&group_id)
            .map(|g| g.name.clone())
            .unwrap_or_default();
        self.local = None;
        self.name.update(cx, |name, cx| {
            name.set_value(current, window, cx);
            name.focus(window, cx);
        });
        self.group = Some(group_id);
        cx.notify();
    }

    /// Closes the form (a local error and the typed name go with it).
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.local = None;
        if self.group.take().is_some() {
            self.name.update(cx, |name, cx| name.set_value("", window, cx));
            cx.notify();
        }
    }

    /// Whether the form is open.
    pub fn is_open(&self) -> bool {
        self.group.is_some()
    }

    /// Save: the name alone, after the local check. An unchanged name calls
    /// nothing.
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(group_id) = self.group.clone() else { return };
        let typed = self.name.read(cx).value().to_string();
        let trimmed = typed.trim();
        let now = self.store.read(cx).session().map(|s| s.now()).unwrap_or_default();
        let store = self.store.read(cx).store();
        let Some(current) = store.mls_group(&group_id).map(|g| g.name.clone()) else { return };
        if trimmed == current
            || store.mls_admin_busy(&group_id)
            || store.mls_paced_until(&group_id, now).is_some()
        {
            return;
        }
        if trimmed.is_empty() {
            self.local = Some(tr("group.create.name_required"));
        } else if !mls::check_name(trimmed) {
            self.local = Some(tr("group.create.name_too_long"));
        } else {
            self.sink.emit(
                UiEventKind::MlsSettingsPressed {
                    group_id,
                    field: SettingsField::Name(trimmed.to_owned()),
                },
                window,
                cx,
            );
        }
        cx.notify();
    }

    /// The approval switch: on needs no confirmation, off opens one.
    fn approval(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(group_id) = self.group.clone() else { return };
        if self.store.read(cx).store().mls_admin_busy(&group_id) {
            return;
        }
        if on {
            self.sink.emit(
                UiEventKind::MlsSettingsPressed { group_id, field: SettingsField::Approval(true) },
                window,
                cx,
            );
        } else {
            self.sink.emit(
                UiEventKind::MlsPanelRequested {
                    panel: mls::MlsPanel::ConfirmApprovalOff { group_id },
                },
                window,
                cx,
            );
        }
    }
}

impl Render for MlsSettings {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(group) = self.group.clone() else {
            return div().id("mls-settings").into_any_element();
        };
        let now = self.store.read(cx).session().map(|s| s.now()).unwrap_or_default();
        let (known, current, approval, saving_name, saving_approval, busy, paced, failure) = {
            let store = self.store.read(cx).store();
            let summary = store.mls_group(&group);
            let action = store.mls_admin_action(&group);
            let is = |target: AdminTarget| {
                action.is_some_and(|a| a.kind == AdminKind::Settings && a.target == target)
            };
            (
                summary.is_some(),
                summary.map(|g| g.name.clone()).unwrap_or_default(),
                summary.is_some_and(|g| g.approval),
                is(AdminTarget::Name),
                is(AdminTarget::Approval),
                store.mls_admin_busy(&group),
                store.mls_paced_until(&group, now),
                store.mls_admin_failure(&group).filter(|f| f.kind == AdminKind::Settings).cloned(),
            )
        };
        if !known {
            // The group's details are not known (yet, or again after a lock):
            // nothing to edit, and nothing claimed about the group.
            let this_close = cx.weak_entity();
            let this_back = cx.weak_entity();
            return crate::modal::InspectorDrawer::new(
                "mls-settings",
                tr("group.settings.title"),
                &self.focus,
                move |window, cx| {
                    this_close
                        .update(cx, |form, cx| {
                            form.close(window, cx);
                            cx.emit(InspectorNav::Close);
                        })
                        .ok();
                },
            )
            .when_back(self.can_go_back, move |_, cx| {
                this_back.update(cx, |_, cx| cx.emit(InspectorNav::Back)).ok();
            })
            .child(
                h_flex()
                    .id("mls-settings-loading")
                    .role(Role::Status)
                    .gap(space(2.))
                    .items_center()
                    .text_size(text_secondary())
                    .text_color(cx.theme().muted_foreground)
                    .child(Spinner::new().small())
                    .child(tr("list.loading")),
            )
            .render(cx);
        }
        let typed = self.name.read(cx).value().to_string();
        let changed = typed.trim() != current;
        // A name over the limit is said at once and keeps Save off (no call).
        let too_long = !typed.trim().is_empty() && !mls::check_name(typed.trim());
        let muted = cx.theme().muted_foreground;
        let danger = crate::tone::text(cx.theme().danger, cx);
        let this_close = cx.weak_entity();
        let this_back = cx.weak_entity();
        let this_cancel = cx.weak_entity();
        let can_go_back = self.can_go_back;
        let cancel = crate::modal::cancel_button(
            "mls-settings-cancel",
            tr("common.cancel"),
            cx,
            move |window, cx| {
                this_cancel
                    .update(cx, |form, cx| {
                        if can_go_back {
                            cx.emit(InspectorNav::Back);
                        } else {
                            form.close(window, cx);
                            cx.emit(InspectorNav::Close);
                        }
                    })
                    .ok();
            },
        );
        let save = Button::new("mls-settings-save")
            .design_primary(cx)
            .design_label(if saving_name {
                tr("group.settings.saving")
            } else {
                tr("group.settings.save")
            })
            .design_disabled(!changed || busy || too_long || paced.is_some(), cx)
            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx)));
        // Paced commits: the live line with the time while it holds; a paced
        // refusal without a time reads the time-less text.
        let text = self
            .local
            .clone()
            .or_else(|| too_long.then(|| tr("group.create.name_too_long")))
            .or_else(|| {
                paced.map(|until| {
                    i18n::tr_args("group.error.paced", &[("time", &i18n::time_of_day(until))])
                })
            })
            .or_else(|| failure.as_ref().and_then(super::failure_text));
        let body = v_flex()
            .id("mls-settings-body")
            .test_support()
            .gap(space(4.))
            .child(
                v_flex()
                    .gap(space(1.))
                    .child(div().text_size(text_secondary()).child(tr("group.settings.name")))
                    .child(
                        Input::new(&self.name)
                            .id("mls-settings-name")
                            .aria_label(tr("group.settings.name")),
                    ),
            )
            .child(
                v_flex()
                    .gap(space(1.))
                    .child(
                        Switch::new("mls-settings-approval")
                            .label(tr("group.settings.approval"))
                            .checked(approval)
                            .disabled(busy)
                            .on_change(cx.listener(|this, checked: &bool, window, cx| {
                                this.approval(*checked, window, cx);
                            })),
                    )
                    .children(saving_approval.then(|| {
                        h_flex()
                            .id("mls-settings-approval-saving")
                            .role(Role::Status)
                            .gap(space(2.))
                            .items_center()
                            .text_size(text_caption())
                            .text_color(muted)
                            .child(Spinner::new().small())
                            .child(tr("group.settings.saving"))
                    })),
            )
            .children(text.map(|text| {
                div()
                    .id("mls-settings-error")
                    .role(Role::Alert)
                    .text_size(text_secondary())
                    .text_color(danger)
                    .child(text)
            }));
        crate::modal::InspectorDrawer::new(
            "mls-settings",
            tr("group.settings.title"),
            &self.focus,
            move |window, cx| {
                this_close
                    .update(cx, |form, cx| {
                        form.close(window, cx);
                        cx.emit(InspectorNav::Close);
                    })
                    .ok();
            },
        )
        .when_back(self.can_go_back, move |_, cx| {
            this_back.update(cx, |_, cx| cx.emit(InspectorNav::Back)).ok();
        })
        .child(body)
        .button(cancel)
        .button(save)
        .render(cx)
    }
}
