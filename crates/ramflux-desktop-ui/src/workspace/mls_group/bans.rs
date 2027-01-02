// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Admin-only banned members list (`group.bans.list` + `group.member.unban`)
//! and hosted-agent group membership panel (`agent.group.join` /
//! `agent.group.leave` / `/new` reset).

use crate::style::DesignButton as _;
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::Button;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Context, Entity, EventEmitter, FocusHandle, IntoElement, Render, Role, Subscription,
    Window, div,
};
use ramflux_desktop_core::mls_group::{self as mls, MlsPanel, MlsRole, OpaqueId};
use ramflux_desktop_core::{AccountId, Scope, UiEventKind};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary};

use super::{InspectorNav, MlsFetchKind, SharedMlsFetchCache, name_text};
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
    fetches: SharedMlsFetchCache,
    group: Option<String>,
    mode: AdminAuxMode,
    focus: FocusHandle,
    can_go_back: bool,
    /// `Store::mls_agent_group_seq()` observed when opening the Group Agents
    /// drawer or starting an action, so stale outcomes never bleed in.
    agent_feedback_since: u64,
    /// Set to `Some(seq)` when an `agent.group.{join,leave}` action is in
    /// flight; clears once `Store::mls_agent_group_seq() > seq`.
    agent_pending_since: Option<u64>,
    /// Group whose Group Agents drawer initiated the in-flight or most recent
    /// `agent.group.{join,leave}` action, so outcomes with `group_id: None`
    /// (such as a failed `agent.group.join`) only render in that group's drawer.
    agent_pending_group: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<InspectorNav> for MlsAdminAuxPanel {}

impl MlsAdminAuxPanel {
    /// A closed panel.
    pub fn new(
        store: Entity<StoreHandle>,
        sink: EventSink,
        fetches: SharedMlsFetchCache,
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
            fetches,
            group: None,
            mode: AdminAuxMode::Bans,
            focus: cx.focus_handle(),
            can_go_back: false,
            agent_feedback_since: 0,
            agent_pending_since: None,
            agent_pending_group: None,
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

    /// Opens the banned members panel for `group_id` from cache immediately
    /// and requests a fresh page when stale or invalidated.
    pub fn open_bans(&mut self, group_id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.mode = AdminAuxMode::Bans;
        self.group = Some(group_id.clone());
        let now = cx.background_executor().now();
        let (scope, mutation_gen) = {
            let handle = self.store.read(cx);
            let store = handle.store();
            (
                (handle.active_account().cloned(), store.mls_epoch()),
                store.mls_mutation_gen(&group_id),
            )
        };
        let should_fetch = {
            let mut cache = self.fetches.borrow_mut();
            cache.sync_scope(scope);
            cache.should_fetch_and_mark(MlsFetchKind::Bans, &group_id, now, mutation_gen)
        };
        if should_fetch {
            self.sink.emit(UiEventKind::MlsBansRequested { group_id, cursor: None }, window, cx);
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Opens the hosted group agents panel for `group_id` from cache
    /// immediately and refreshes invites/members when stale or invalidated.
    pub fn open_agents(&mut self, group_id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.mode = AdminAuxMode::Agents;
        self.group = Some(group_id.clone());
        let now = cx.background_executor().now();
        let (scope, mutation_gen, seq, needs_daemon_refresh, members_failed) = {
            let handle = self.store.read(cx);
            let store = handle.store();
            let owner = handle.active_account().or_else(|| store.bound_account());
            let missing_local_id = owner.is_some_and(|owner| {
                store.agents().any(|agent| {
                    resolve_local_agent_id(handle, owner, &agent.agent_anchor).is_none()
                })
            });
            (
                (handle.active_account().cloned(), store.mls_epoch()),
                store.mls_mutation_gen(&group_id),
                store.mls_agent_group_seq(),
                missing_local_id,
                store.mls_members(&group_id).is_some_and(|p| p.failed.is_some()),
            )
        };
        self.agent_feedback_since = seq;
        self.agent_pending_since = None;
        self.agent_pending_group = None;
        let (fetch_invites, fetch_members) = {
            let mut cache = self.fetches.borrow_mut();
            cache.sync_scope(scope);
            let fetch_invites =
                cache.should_fetch_and_mark(MlsFetchKind::Invites, &group_id, now, mutation_gen);
            let fetch_members = if members_failed {
                cache.mark_fetched(MlsFetchKind::Members, &group_id, now, mutation_gen);
                true
            } else {
                cache.should_fetch_and_mark(MlsFetchKind::Members, &group_id, now, mutation_gen)
            };
            (fetch_invites, fetch_members)
        };
        if fetch_invites {
            self.sink.emit(
                UiEventKind::MlsInviteListRequested { group_id: group_id.clone() },
                window,
                cx,
            );
        }
        if fetch_members {
            self.sink.emit(UiEventKind::MlsMembersRequested { group_id, cursor: None }, window, cx);
        }
        if needs_daemon_refresh {
            self.store.read(cx).refresh_daemon();
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Closes the panel.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.group.take().is_some() {
            self.agent_pending_since = None;
            self.agent_pending_group = None;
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
        let handle = self.store.read(cx);
        let store = handle.store();
        let owner = handle.active_account().or_else(|| store.bound_account());
        let is_group_owner = store.mls_is_owner(group_id);
        let admin = store.mls_is_admin(group_id);
        let now = handle.session().map(|s| s.now()).unwrap_or_default();
        let muted = cx.theme().muted_foreground;
        let members: Vec<_> = store
            .mls_members(group_id)
            .map(|p| {
                p.rows
                    .values()
                    .filter(|m| m.ai_flag || store.mls_is_ai(group_id, &m.anchor))
                    .cloned()
                    .collect()
            })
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
        let latest_invite =
            store.mls_invites(group_id).iter().find(|i| !i.revoked && i.expires_at > now).cloned();
        let outcome_seq = store.mls_agent_group_seq();
        let initiated_here = self.agent_pending_group.as_deref() == Some(group_id);
        let pending =
            initiated_here && self.agent_pending_since.is_some_and(|since| outcome_seq <= since);
        let feedback = store
            .mls_agent_group_outcome()
            .filter(|record| {
                record.seq > self.agent_feedback_since
                    && match record.group_id.as_deref() {
                        Some(target) => target == group_id,
                        None => initiated_here,
                    }
            })
            .cloned();

        let feedback_banner = pending
            .then(|| {
                h_flex()
                    .id("mls-agents-pending")
                    .role(Role::Status)
                    .test_support()
                    .gap(space(2.))
                    .items_center()
                    .text_size(text_caption())
                    .text_color(muted)
                    .child(Spinner::new().small())
                    .child(tr("group.agent.working"))
                    .into_any_element()
            })
            .or_else(|| {
                feedback.map(|record| {
                    let (alert, role) = match &record.result {
                        mls::AgentGroupResult::Joined { pending: true, .. } => (
                            Alert::info(
                                "mls-agents-feedback-alert",
                                tr("group.agent.join_pending"),
                            )
                            .small(),
                            Role::Status,
                        ),
                        mls::AgentGroupResult::Joined { pending: false, .. } => (
                            Alert::info("mls-agents-feedback-alert", tr("group.agent.joined"))
                                .small(),
                            Role::Status,
                        ),
                        mls::AgentGroupResult::Left => (
                            Alert::info("mls-agents-feedback-alert", tr("group.agent.left"))
                                .small(),
                            Role::Status,
                        ),
                        mls::AgentGroupResult::Failed { code } => (
                            Alert::error("mls-agents-feedback-alert", tr(mls::error_key(code)))
                                .small(),
                            Role::Alert,
                        ),
                    };
                    div()
                        .id("mls-agents-feedback")
                        .role(role)
                        .test_support()
                        .child(alert)
                        .into_any_element()
                })
            });

        if members.is_empty() && (!admin || hosted_available.is_empty()) {
            return v_flex()
                .gap(space(2.))
                .children(feedback_banner)
                .child(
                    div()
                        .id("mls-agents-empty")
                        .role(Role::Status)
                        .test_support()
                        .text_size(text_secondary())
                        .text_color(muted)
                        .child(tr("group.agent.empty")),
                )
                .into_any_element();
        }

        let mut body = v_flex().id("mls-agents-body").gap(space(2.)).children(feedback_banner);
        if !members.is_empty() {
            for (ix, agent) in members.into_iter().enumerate() {
                let label = name_text(agent.display.as_deref(), false);
                let gid_reset = group_id.to_owned();
                let gid_remove = group_id.to_owned();
                let anchor_reset = OpaqueId::new(agent.anchor.clone());
                let anchor_remove = OpaqueId::new(agent.anchor.clone());
                let display_reset = agent.display.clone();
                let is_owner = hosted_anchors.contains(&agent.anchor);
                let local_agent_id = owner
                    .and_then(|o| resolve_local_agent_id(handle, o, &agent.anchor))
                    .map(|id| id.as_str().to_owned());
                let can_reset = admin || is_owner;
                // Hosted agent owners on this desktop remove via `agent.group.leave`
                // using the hosted agent's local `account_id`; non-owner group admins
                // (or admins without a local host account) remove via `group.member.remove`.
                let can_admin_remove = !agent.is_me
                    && match agent.role {
                        MlsRole::Owner | MlsRole::Unknown(_) => false,
                        MlsRole::Admin => is_group_owner,
                        MlsRole::Member => admin,
                    };
                let remove_via_leave = if is_owner { local_agent_id } else { None };
                let can_remove = remove_via_leave.is_some() || can_admin_remove;
                body = body.child(
                    h_flex()
                        .id(gpui_kit::SharedString::from(format!("mls-group-agent-{ix}")))
                        .test_support()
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
                                    let leave_id = remove_via_leave.clone();
                                    Button::new(gpui_kit::SharedString::from(format!(
                                        "mls-agent-remove-{ix}"
                                    )))
                                    .small()
                                    .design_danger_quiet(cx)
                                    .design_label(tr("group.agent.remove"))
                                    .design_disabled(pending && leave_id.is_some(), cx)
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            if let Some(agent_id) = &leave_id {
                                                let seq =
                                                    this.store.read(cx).store().mls_agent_group_seq();
                                                this.agent_feedback_since = seq;
                                                this.agent_pending_since = Some(seq);
                                                this.agent_pending_group = Some(gid_remove.clone());
                                                this.sink.emit(
                                                    UiEventKind::AgentGroupLeavePressed {
                                                        agent_id: agent_id.clone(),
                                                        group_id: gid_remove.clone(),
                                                    },
                                                    window,
                                                    cx,
                                                );
                                                cx.notify();
                                            } else {
                                                this.sink.emit(
                                                    UiEventKind::MlsPanelRequested {
                                                        panel: MlsPanel::ConfirmRemove {
                                                            group_id: gid_remove.clone(),
                                                            anchor: anchor_remove.clone(),
                                                        },
                                                    },
                                                    window,
                                                    cx,
                                                );
                                            }
                                        },
                                    ))
                                })),
                        ),
                );
            }
        }
        if admin && !hosted_available.is_empty() {
            if latest_invite.is_none() {
                body = body.child(
                    div()
                        .id("mls-agents-no-invite")
                        .role(Role::Status)
                        .test_support()
                        .text_size(text_caption())
                        .text_color(muted)
                        .child(tr("group.agent.no_active_invite")),
                );
            }
            for (ix, record) in hosted_available.into_iter().enumerate() {
                let invite = latest_invite.clone();
                let gid_join = group_id.to_owned();
                let local_agent_id = owner
                    .and_then(|o| resolve_local_agent_id(handle, o, &record.agent_anchor))
                    .map(|id| id.as_str().to_owned());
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
                            .design_disabled(
                                invite.is_none() || local_agent_id.is_none() || pending,
                                cx,
                            )
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    if let (Some(inv), Some(agent_id)) = (&invite, &local_agent_id)
                                    {
                                        let seq =
                                            this.store.read(cx).store().mls_agent_group_seq();
                                        this.agent_feedback_since = seq;
                                        this.agent_pending_since = Some(seq);
                                        this.agent_pending_group = Some(gid_join.clone());
                                        this.sink.emit(
                                            UiEventKind::AgentGroupJoinPressed {
                                                agent_id: agent_id.clone(),
                                                invite: inv.link.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                        cx.notify();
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

/// Resolves a hosted agent's local `account_id` from `account.list`
/// `account_details` (checking daemon `entry_store()` first, then active
/// `store()` for single-store test fixtures). Never falls back to `anchor`.
fn resolve_local_agent_id<'a>(
    handle: &'a StoreHandle,
    owner: &AccountId,
    agent_anchor: &str,
) -> Option<&'a AccountId> {
    handle
        .entry_store()
        .hosted_agent_account_id(owner, agent_anchor)
        .or_else(|| handle.store().hosted_agent_account_id(owner, agent_anchor))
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
