// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Admin-only banned members list (`group.bans.list` + `group.member.unban`)
//! and hosted-agent group membership panel (`agent.group.join` /
//! `agent.group.leave` / `/new` reset).

use crate::style::DesignButton as _;
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Context, Entity, EventEmitter, FocusHandle, IntoElement, Render, Role, Subscription,
    Window, div,
};
use ramflux_desktop_core::mls_group::{self as mls, MlsPanel, OpaqueId};
use ramflux_desktop_core::{Scope, UiEventKind};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary};

use super::{InspectorNav, name_text};
use crate::app::{StoreEvent, StoreHandle};
use crate::bubble::EventSink;
use crate::i18n::tr;

/// Mode of the admin auxiliary panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminAuxMode {
    /// Banned members (`group.bans.list`).
    Bans,
    /// Hosted agents in this group (`agent.group.join` / `agent.group.leave`).
    Agents,
}

/// Inspector panel for banned members and hosted group agents.
pub struct MlsAdminAuxPanel {
    store: Entity<StoreHandle>,
    sink: EventSink,
    group: Option<String>,
    mode: AdminAuxMode,
    focus: FocusHandle,
    can_go_back: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<InspectorNav> for MlsAdminAuxPanel {}

impl MlsAdminAuxPanel {
    /// A closed panel.
    pub fn new(
        store: Entity<StoreHandle>,
        sink: EventSink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = vec![
            cx.subscribe(&store, |this, _, event: &StoreEvent, cx| {
                if matches!(event, StoreEvent::Changed(_)) && this.group.is_some() {
                    cx.notify();
                }
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() {
                    this.close(cx);
                }
            }),
        ];
        Self {
            store,
            sink: sink.scoped(Scope::Panel("mls_admin_aux".to_owned())),
            group: None,
            mode: AdminAuxMode::Bans,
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

    /// Opens the banned members panel for `group_id` and requests the first page.
    pub fn open_bans(&mut self, group_id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.mode = AdminAuxMode::Bans;
        self.group = Some(group_id.clone());
        self.sink.emit(UiEventKind::MlsBansRequested { group_id, cursor: None }, window, cx);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Opens the hosted group agents panel for `group_id`.
    pub fn open_agents(&mut self, group_id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.mode = AdminAuxMode::Agents;
        self.group = Some(group_id);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Closes the panel.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.group.take().is_some() {
            cx.notify();
        }
    }

    /// Whether the panel is open.
    pub fn is_open(&self) -> bool {
        self.group.is_some()
    }

    fn render_bans(&self, group_id: &str, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let palette = ramflux_desktop_navigation::palette(cx);
        let store = self.store.read(cx).store();
        let bans = store.mls_bans(group_id).to_vec();
        let admin = store.mls_is_admin(group_id);
        let muted = cx.theme().muted_foreground;
        if bans.is_empty() {
            return div()
                .id("mls-bans-empty")
                .role(Role::Status)
                .test_support()
                .text_size(text_secondary())
                .text_color(muted)
                .child(tr("group.bans.empty"))
                .into_any_element();
        }
        let mut list = v_flex().id("mls-bans-list").gap(space(2.));
        for (ix, row) in bans.into_iter().enumerate() {
            let label = name_text(row.display.as_deref(), false);
            let gid = group_id.to_owned();
            let anchor = row.anchor.clone();
            list = list.child(
                h_flex()
                    .id(gpui_kit::SharedString::from(format!("mls-ban-row-{ix}")))
                    .justify_between()
                    .items_center()
                    .gap(space(2.))
                    .p(space(3.))
                    .rounded(gpui_kit::rems(palette.radius_card / 15.0))
                    .border_1()
                    .border_color(palette.line)
                    .bg(palette.surface)
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(space(2.))
                            .items_center()
                            .child(crate::avatar::avatar_sized_with_image(
                                ramflux_desktop_navigation::row::initial(&label),
                                ramflux_desktop_navigation::generated::catalog::AvatarKind::Person,
                                None,
                                32.0,
                                palette,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(text_secondary())
                                    .child(label),
                            ),
                    )
                    .children(admin.then(|| {
                        Button::new(gpui_kit::SharedString::from(format!("mls-unban-{ix}")))
                            .small()
                            .design_secondary(cx)
                            .design_label(tr("group.bans.unban"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.sink.emit(
                                    UiEventKind::MlsPanelRequested {
                                        panel: MlsPanel::ConfirmUnban {
                                            group_id: gid.clone(),
                                            anchor: anchor.clone(),
                                        },
                                    },
                                    window,
                                    cx,
                                );
                            }))
                    })),
            );
        }
        list.into_any_element()
    }

    fn render_agents(&self, group_id: &str, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let palette = ramflux_desktop_navigation::palette(cx);
        let store = self.store.read(cx).store();
        let admin = store.mls_is_admin(group_id);
        let muted = cx.theme().muted_foreground;
        let members: Vec<_> = store
            .mls_members(group_id)
            .map(|p| p.rows.values().filter(|m| m.ai_flag).cloned().collect())
            .unwrap_or_default();
        let joined_anchors: std::collections::BTreeSet<&str> =
            members.iter().map(|m| m.anchor.as_str()).collect();
        let hosted_anchors: std::collections::BTreeSet<String> =
            store.agents().map(|a| a.agent_anchor.clone()).collect();
        // Exclude hosted agents that have already joined this group from the
        // "Add hosted agent" picker.
        let hosted_available: Vec<_> = store
            .agents()
            .filter(|a| !joined_anchors.contains(a.agent_anchor.as_str()))
            .cloned()
            .collect();
        let latest_invite = store.mls_invites(group_id).first().cloned();

        if members.is_empty() && (!admin || hosted_available.is_empty()) {
            return div()
                .id("mls-agents-empty")
                .role(Role::Status)
                .test_support()
                .text_size(text_secondary())
                .text_color(muted)
                .child(tr("group.agent.empty"))
                .into_any_element();
        }

        let mut body = v_flex().id("mls-agents-body").gap(space(2.));
        if !members.is_empty() {
            for (ix, agent) in members.into_iter().enumerate() {
                let label = name_text(agent.display.as_deref(), false);
                let gid_reset = group_id.to_owned();
                let gid_leave = group_id.to_owned();
                let anchor_reset = OpaqueId::new(agent.anchor.clone());
                let agent_id_leave = agent.anchor.clone();
                let display_reset = agent.display.clone();
                let is_owner = hosted_anchors.contains(&agent.anchor);
                let can_reset = admin || is_owner;
                let can_remove = admin || is_owner;
                body = body.child(
                    h_flex()
                        .id(gpui_kit::SharedString::from(format!("mls-group-agent-{ix}")))
                        .justify_between()
                        .items_center()
                        .gap(space(2.))
                        .p(space(3.))
                        .rounded(gpui_kit::rems(palette.radius_card / 15.0))
                        .border_1()
                        .border_color(palette.line)
                        .bg(palette.surface)
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(space(2.))
                                .items_center()
                                .child(crate::avatar::avatar_sized_with_image(
                                    ramflux_desktop_navigation::row::initial(&label),
                                    ramflux_desktop_navigation::generated::catalog::AvatarKind::Agent,
                                    None,
                                    32.0,
                                    palette,
                                ))
                                .child(div().flex_1().min_w_0().truncate().text_size(text_secondary()).child(label))
                                .child(crate::identity::ai_mark(
                                    format!("mls-group-agent-ai-{ix}"),
                                    cx,
                                )),
                        )
                        .child(
                            h_flex()
                                .gap(space(2.))
                                .children(can_reset.then(|| {
                                    Button::new(gpui_kit::SharedString::from(format!(
                                        "mls-agent-reset-{ix}"
                                    )))
                                    .small()
                                    .design_secondary(cx)
                                    .design_label(tr("group.agent.reset"))
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.sink.emit(
                                                UiEventKind::MlsPanelRequested {
                                                    panel: MlsPanel::ConfirmResetAgent {
                                                        group_id: gid_reset.clone(),
                                                        anchor: anchor_reset.clone(),
                                                        display: display_reset.clone(),
                                                    },
                                                },
                                                window,
                                                cx,
                                            );
                                        },
                                    ))
                                }))
                                .children(can_remove.then(|| {
                                    Button::new(gpui_kit::SharedString::from(format!(
                                        "mls-agent-remove-{ix}"
                                    )))
                                    .small()
                                    .design_danger_quiet(cx)
                                    .design_label(tr("group.agent.remove"))
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.sink.emit(
                                                UiEventKind::AgentGroupLeavePressed {
                                                    agent_id: agent_id_leave.clone(),
                                                    group_id: gid_leave.clone(),
                                                },
                                                window,
                                                cx,
                                            );
                                        },
                                    ))
                                })),
                        ),
                );
            }
        }
        if admin && !hosted_available.is_empty() {
            for (ix, record) in hosted_available.into_iter().enumerate() {
                let invite = latest_invite.clone();
                let agent_id = record.agent_anchor.clone();
                let name = if record.persona.name.is_empty() {
                    tr("group.member.unnamed")
                } else {
                    record.persona.name.clone().into()
                };
                body = body.child(
                    h_flex()
                        .id(gpui_kit::SharedString::from(format!("mls-hosted-agent-{ix}")))
                        .justify_between()
                        .items_center()
                        .gap(space(2.))
                        .p(space(3.))
                        .rounded(gpui_kit::rems(palette.radius_card / 15.0))
                        .border_1()
                        .border_color(palette.line)
                        .bg(palette.surface)
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(space(2.))
                                .items_center()
                                .child(crate::avatar::avatar_sized_with_image(
                                    ramflux_desktop_navigation::row::initial(&name),
                                    ramflux_desktop_navigation::generated::catalog::AvatarKind::Agent,
                                    None,
                                    32.0,
                                    palette,
                                ))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(text_caption())
                                        .text_color(muted)
                                        .child(name),
                                ),
                        )
                        .child(
                            Button::new(gpui_kit::SharedString::from(format!(
                                "mls-agent-add-{ix}"
                            )))
                            .small()
                            .design_secondary(cx)
                            .design_label(tr("group.agent.add"))
                            .design_disabled(invite.is_none(), cx)
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    if let Some(inv) = &invite {
                                        this.sink.emit(
                                            UiEventKind::AgentGroupJoinPressed {
                                                agent_id: agent_id.clone(),
                                                invite: inv.link.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                    }
                                },
                            )),
                        ),
                );
            }
        }
        let _ = mls::INVITE_LINK_PREFIX;
        body.into_any_element()
    }
}

impl Render for MlsAdminAuxPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(group_id) = self.group.clone() else {
            return div().id("mls-admin-aux").into_any_element();
        };
        let title = match self.mode {
            AdminAuxMode::Bans => tr("group.bans.title"),
            AdminAuxMode::Agents => tr("group.agent.manage"),
        };
        let content = match self.mode {
            AdminAuxMode::Bans => self.render_bans(&group_id, cx),
            AdminAuxMode::Agents => self.render_agents(&group_id, cx),
        };
        let this_close = cx.weak_entity();
        let this_back = cx.weak_entity();
        crate::modal::InspectorDrawer::new("mls-admin-aux", title, &self.focus, move |_, cx| {
            this_close
                .update(cx, |panel, cx| {
                    panel.close(cx);
                    cx.emit(InspectorNav::Close);
                })
                .ok();
        })
        .when_back(self.can_go_back, move |_, cx| {
            this_back.update(cx, |_, cx| cx.emit(InspectorNav::Back)).ok();
        })
        .child(div().id("mls-admin-aux-region").role(Role::Region).child(content))
        .render(cx)
    }
}
