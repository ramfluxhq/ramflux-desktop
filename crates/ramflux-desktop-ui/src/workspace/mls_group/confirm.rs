// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The confirmation of the actions of an MLS group that cannot be taken
//! back or that admit or remove people: revoking an invite, deleting an own
//! post for everyone, leaving, approving or declining a join request, a role
//! change, removing and banning a member, undoing a change, skipping the
//! catch-up and turning approval off.
//!
//! One tap on the confirm button emits the action's event, once; Escape, the
//! scrim and the cancel button close it with no action. Every question opens
//! with the keyboard focus on Cancel (each one admits, empowers or removes
//! someone, or cannot be taken back), so Tab or the pointer has to reach the
//! confirm button. Return and Space press only the focused button, and only
//! after a fresh key-down inside the open dialog: the key that opened it,
//! held down or repeating, presses nothing in it. Nothing is confirmed by
//! itself.
//!
//! A confirmation names the person it is about: the display name, "this
//! member" when there is none (never an id), the AI marker with its note when
//! the SDK said the account is an AI, and the group name. A target that
//! changed meanwhile still reads "this member"; the policy refuses the call.

use crate::style::DesignButton as _;
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    ClickEvent, Context, Entity, EventEmitter, FocusHandle, IntoElement, KeyDownEvent, Render,
    Role, SharedString, Subscription, Window, div,
};
use ramflux_desktop_core::mls_group::{MlsPanel, OpaqueId, SettingsField};
use ramflux_desktop_core::{Scope, Store, Timestamp, UiEventKind};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary};

use super::{group_name, name_text, when};
use crate::app::StoreHandle;
use crate::bubble::EventSink;
use crate::i18n::{tr, tr_args};

/// Hours a join request lives on the host.
const REQUEST_LIFETIME_MS: i64 = 24 * 3_600_000;

/// The confirmation dialog and what it asks.
pub struct MlsConfirm {
    store: Entity<StoreHandle>,
    sink: EventSink,
    panel: Option<MlsPanel>,
    /// The focus trap of the dialog card.
    focus: FocusHandle,
    /// Tracked by the Cancel button: the focus a question opens with.
    cancel_focus: FocusHandle,
    /// Whether Return or Space went down fresh (not a repeat) since the
    /// question opened; keyboard presses count only after one.
    fresh_key: bool,
    /// Name confirmation input for 2-step group dissolve.
    dissolve_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<super::ConfirmClosed> for MlsConfirm {}

/// How the dialog reads: the title, the body paragraphs, the confirm label,
/// and whether the confirm is the destructive style.
struct Text {
    title: SharedString,
    body: Vec<SharedString>,
    confirm: SharedString,
    cancel: SharedString,
    destructive: bool,
    /// The person the question is about (name, AI marker).
    about: Option<(SharedString, bool)>,
    /// The hint actions of the approval-off question.
    hint: bool,
}

/// The name a confirmation shows: the display name (bidi-isolated), or "this
/// member" when there is none (never an id).
fn who(display: Option<&str>) -> SharedString {
    match display.filter(|d| !d.is_empty()) {
        Some(name) => name_text(Some(name), false),
        None => tr("group.member.this"),
    }
}

/// The person line under the title: the display name, or "Member" when
/// there is none (the title says "this member").
fn line(display: Option<&str>) -> SharedString {
    name_text(display, false)
}

/// A person as a confirmation names them: in the title, in the person line,
/// and whether the SDK said the account is an AI.
fn person(store: &Store, group: &str, anchor: &OpaqueId) -> (SharedString, SharedString, bool) {
    match store.mls_members(group).and_then(|p| p.rows.get(anchor.expose())) {
        Some(row) => (
            who(row.display.as_deref()),
            line(row.display.as_deref()),
            row.ai_flag || store.mls_is_ai(group, anchor.expose()),
        ),
        None => (who(None), line(None), store.mls_is_ai(group, anchor.expose())),
    }
}

/// A requester as a confirmation names them (as [`person`]), with the time
/// the request expires.
fn requester(
    store: &Store,
    group: &str,
    id: &OpaqueId,
) -> (SharedString, SharedString, bool, Option<Timestamp>) {
    match store.mls_requests(group).and_then(|p| p.row(id)) {
        Some(row) => {
            let request = &row.request;
            let ai = request.ai_flag || store.mls_is_ai(group, request.anchor.expose());
            let expires = request
                .expires_at
                .or_else(|| request.requested_at.map(|at| Timestamp(at.0 + REQUEST_LIFETIME_MS)));
            (who(request.display.as_deref()), line(request.display.as_deref()), ai, expires)
        }
        None => (who(None), line(None), false, None),
    }
}

impl MlsConfirm {
    /// A closed dialog.
    pub fn new(
        store: Entity<StoreHandle>,
        sink: EventSink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let dissolve_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("group.dissolve.placeholder")));
        let subscriptions = vec![
            // The window going to the background closes it with no action.
            cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() {
                    this.close(cx);
                }
            }),
            cx.observe(&dissolve_input, |_, _, cx| cx.notify()),
        ];
        Self {
            store,
            sink: sink.scoped(Scope::Panel("mls_confirm".to_owned())),
            panel: None,
            focus: cx.focus_handle(),
            cancel_focus: cx.focus_handle().tab_stop(true),
            fresh_key: false,
            dissolve_input,
            _subscriptions: subscriptions,
        }
    }

    /// Asks the question `panel` names (a confirm panel); anything else is
    /// not a question.
    pub fn open(&mut self, panel: MlsPanel, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(
            panel,
            MlsPanel::ConfirmDelete { .. }
                | MlsPanel::ConfirmLeave { .. }
                | MlsPanel::ConfirmRevoke { .. }
                | MlsPanel::ConfirmApprove { .. }
                | MlsPanel::ConfirmDecline { .. }
                | MlsPanel::ConfirmRole { .. }
                | MlsPanel::ConfirmRemove { .. }
                | MlsPanel::ConfirmBan { .. }
                | MlsPanel::ConfirmVoid { .. }
                | MlsPanel::ConfirmSkip { .. }
                | MlsPanel::ConfirmApprovalOff { .. }
                | MlsPanel::ConfirmUnban { .. }
                | MlsPanel::ConfirmTransferOwner { .. }
                | MlsPanel::ConfirmDissolve { .. }
                | MlsPanel::OwnerLeaveChoice { .. }
                | MlsPanel::ConfirmCancelJoin { .. }
                | MlsPanel::ConfirmResetAgent { .. }
        ) {
            self.dissolve_input.update(cx, |input, cx| input.set_value("", window, cx));
            self.panel = Some(panel);
            self.fresh_key = false;
            window.focus(&self.cancel_focus, cx);
            cx.notify();
        }
    }

    /// Closes the dialog with no action.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.panel.take().is_some() {
            cx.emit(super::ConfirmClosed);
            cx.notify();
        }
    }

    /// Whether a question is open.
    pub fn is_open(&self) -> bool {
        self.panel.is_some()
    }

    /// The focus a question opens with (its Cancel button).
    pub fn cancel_focus(&self) -> &FocusHandle {
        &self.cancel_focus
    }

    /// Whether a click may act: a pointer click always, a keyboard press
    /// only after a fresh key-down inside the open dialog.
    fn accepts(&self, event: &ClickEvent) -> bool {
        !event.is_keyboard() || self.fresh_key
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, _: &mut Context<Self>) {
        if matches!(event.keystroke.key.as_str(), "enter" | "space") && !event.is_held {
            self.fresh_key = true;
        }
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.panel.take() else { return };
        let kind = match panel {
            MlsPanel::ConfirmDelete { group_id, post_id } => {
                UiEventKind::MlsDeletePressed { group_id, post_id }
            }
            MlsPanel::ConfirmLeave { group_id } => UiEventKind::MlsLeavePressed { group_id },
            MlsPanel::ConfirmRevoke { group_id, invite_id } => {
                UiEventKind::MlsInviteRevokePressed { group_id, invite_id }
            }
            MlsPanel::ConfirmApprove { group_id, request_id } => {
                UiEventKind::MlsApprovePressed { group_id, request_id }
            }
            MlsPanel::ConfirmDecline { group_id, request_id } => {
                UiEventKind::MlsDeclinePressed { group_id, request_id }
            }
            MlsPanel::ConfirmRole { group_id, anchor, admin } => {
                UiEventKind::MlsRolePressed { group_id, anchor, admin }
            }
            MlsPanel::ConfirmRemove { group_id, anchor } => {
                UiEventKind::MlsRemovePressed { group_id, anchor }
            }
            MlsPanel::ConfirmBan { group_id, anchor } => {
                UiEventKind::MlsBanPressed { group_id, anchor }
            }
            MlsPanel::ConfirmVoid { group_id, log_seq } => {
                UiEventKind::MlsVoidPressed { group_id, log_seq }
            }
            MlsPanel::ConfirmSkip { group_id } => UiEventKind::MlsSkipPressed { group_id },
            MlsPanel::ConfirmApprovalOff { group_id } => {
                UiEventKind::MlsSettingsPressed { group_id, field: SettingsField::Approval(false) }
            }
            MlsPanel::ConfirmUnban { group_id, anchor } => {
                UiEventKind::MlsMemberUnbanPressed { group_id, anchor }
            }
            MlsPanel::ConfirmTransferOwner { group_id, anchor } => {
                UiEventKind::MlsOwnerTransferPressed { group_id, anchor }
            }
            MlsPanel::ConfirmDissolve { group_id } => UiEventKind::MlsDissolvePressed { group_id },
            MlsPanel::OwnerLeaveChoice { group_id } => {
                self.hint(MlsPanel::ConfirmDissolve { group_id }, window, cx);
                return;
            }
            MlsPanel::ConfirmCancelJoin { request_id } => {
                UiEventKind::MlsJoinCancelPressed { request_id }
            }
            MlsPanel::ConfirmResetAgent { group_id, anchor, display } => {
                let store = self.store.read(cx).store();
                let label = display.unwrap_or_else(|| tr("group.member.unnamed").to_string());
                store.mls_mentions_spent(&group_id);
                store.mls_toggle_mention(&group_id, anchor.expose(), &label);
                let ctx = ramflux_desktop_core::mls_group::context_id(&group_id);
                self.sink.scoped(Scope::Context(ctx)).emit(
                    UiEventKind::SubmitMessage { text: "/new".to_owned() },
                    window,
                    cx,
                );
                cx.notify();
                return;
            }
            _ => return,
        };
        self.sink.emit(kind, window, cx);
        cx.notify();
    }

    /// A hint action: opens a panel (nothing is created or copied) and closes
    /// the question with no action.
    fn hint(&mut self, panel: MlsPanel, window: &mut Window, cx: &mut Context<Self>) {
        self.panel = None;
        self.sink.emit(UiEventKind::MlsPanelRequested { panel }, window, cx);
        cx.notify();
    }

    fn text(&self, panel: &MlsPanel, cx: &gpui_kit::App) -> Text {
        let store = self.store.read(cx).store();
        let group_of = |id: &str| {
            store.mls_group(id).map_or_else(|| tr("group.info.title"), |g| group_name(&g.name))
        };
        let plain = |title: SharedString, body: Option<SharedString>, confirm: SharedString| Text {
            title,
            body: body.into_iter().collect(),
            confirm,
            cancel: tr("common.cancel"),
            destructive: true,
            about: None,
            hint: false,
        };
        match panel {
            MlsPanel::ConfirmDelete { .. } => {
                plain(tr("group.delete.title"), None, tr("group.delete.confirm"))
            }
            MlsPanel::ConfirmLeave { .. } => plain(
                tr("group.leave.title"),
                Some(tr("group.leave.body")),
                tr("group.leave.confirm"),
            ),
            MlsPanel::ConfirmRevoke { .. } => plain(
                tr("group.invite.revoke_confirm.title"),
                Some(tr("group.invite.revoke_confirm.body")),
                tr("group.invite.revoke"),
            ),
            MlsPanel::ConfirmApprove { group_id, request_id } => {
                let (name, shown, ai, _) = requester(store, group_id, request_id);
                Text {
                    title: tr_args(
                        "group.requests.approve_confirm.title",
                        &[("name", &name), ("group", &group_of(group_id))],
                    ),
                    body: vec![tr("group.requests.approve_confirm.body")],
                    confirm: tr("group.requests.approve_confirm.confirm"),
                    cancel: tr("common.cancel"),
                    destructive: false,
                    about: Some((shown, ai)),
                    hint: false,
                }
            }
            MlsPanel::ConfirmDecline { group_id, request_id } => {
                let (name, shown, ai, expires) = requester(store, group_id, request_id);
                let now = self.store.read(cx).session().map(|s| s.now()).unwrap_or_default();
                let expires = expires.unwrap_or(Timestamp(now.0 + REQUEST_LIFETIME_MS));
                Text {
                    title: tr_args("group.requests.decline_confirm.title", &[("name", &name)]),
                    body: vec![tr_args(
                        "group.requests.decline_confirm.body",
                        &[("time", &when(expires))],
                    )],
                    confirm: tr("group.requests.decline_confirm.confirm"),
                    cancel: tr("common.cancel"),
                    destructive: false,
                    about: Some((shown, ai)),
                    hint: false,
                }
            }
            MlsPanel::ConfirmRole { group_id, anchor, admin } => {
                let (name, shown, ai) = person(store, group_id, anchor);
                let (title_key, body_key, confirm_key) = if *admin {
                    (
                        "group.member.admin_confirm.title",
                        "group.member.admin_confirm.body",
                        "group.member.admin_confirm.confirm",
                    )
                } else {
                    (
                        "group.member.demote_confirm.title",
                        "group.member.demote_confirm.body",
                        "group.member.demote_confirm.confirm",
                    )
                };
                Text {
                    title: tr_args(title_key, &[("name", &name), ("group", &group_of(group_id))]),
                    body: vec![tr(body_key)],
                    confirm: tr(confirm_key),
                    cancel: tr("common.cancel"),
                    destructive: false,
                    about: Some((shown, ai)),
                    hint: false,
                }
            }
            MlsPanel::ConfirmRemove { group_id, anchor } => {
                let (name, shown, ai) = person(store, group_id, anchor);
                Text {
                    title: tr_args(
                        "group.member.remove_confirm.title",
                        &[("name", &name), ("group", &group_of(group_id))],
                    ),
                    body: vec![tr("group.member.remove_confirm.body")],
                    confirm: tr("group.member.remove_confirm.confirm"),
                    cancel: tr("common.cancel"),
                    destructive: true,
                    about: Some((shown, ai)),
                    hint: false,
                }
            }
            MlsPanel::ConfirmBan { group_id, anchor } => {
                let (name, shown, ai) = person(store, group_id, anchor);
                Text {
                    title: tr_args(
                        "group.member.ban_confirm.title",
                        &[("name", &name), ("group", &group_of(group_id))],
                    ),
                    body: vec![tr("group.member.ban_confirm.body")],
                    confirm: tr("group.member.ban_confirm.confirm"),
                    cancel: tr("common.cancel"),
                    destructive: true,
                    about: Some((shown, ai)),
                    hint: false,
                }
            }
            MlsPanel::ConfirmVoid { .. } => {
                plain(tr("group.void.title"), Some(tr("group.void.body")), tr("group.void.confirm"))
            }
            MlsPanel::ConfirmSkip { .. } => Text {
                title: tr("group.skip.title"),
                body: vec![tr("group.skip.body"), tr("group.skip.body_more")],
                confirm: tr("group.skip.confirm"),
                cancel: tr("group.skip.cancel"),
                destructive: true,
                about: None,
                hint: false,
            },
            MlsPanel::ConfirmUnban { group_id, anchor } => {
                let name = store
                    .mls_bans(group_id)
                    .iter()
                    .find(|b| &b.anchor == anchor)
                    .and_then(|b| b.display.as_deref());
                let (title_name, shown) = (who(name), line(name));
                Text {
                    title: tr_args("group.bans.unban_title", &[("name", &title_name)]),
                    body: vec![tr_args(
                        "group.bans.unban_body",
                        &[("name", &title_name), ("group", &group_of(group_id))],
                    )],
                    confirm: tr("group.bans.unban"),
                    cancel: tr("common.cancel"),
                    destructive: false,
                    about: Some((shown, false)),
                    hint: false,
                }
            }
            MlsPanel::ConfirmTransferOwner { group_id, anchor } => {
                let (name, shown, ai) = person(store, group_id, anchor);
                Text {
                    title: tr_args("group.transfer.title", &[("name", &name)]),
                    body: vec![tr_args(
                        "group.transfer.body",
                        &[("name", &name), ("group", &group_of(group_id))],
                    )],
                    confirm: tr("group.transfer.confirm"),
                    cancel: tr("common.cancel"),
                    destructive: true,
                    about: Some((shown, ai)),
                    hint: false,
                }
            }
            MlsPanel::ConfirmDissolve { group_id } => plain(
                tr_args("group.dissolve.title", &[("group", &group_of(group_id))]),
                Some(tr("group.dissolve.body")),
                tr("group.dissolve.confirm"),
            ),
            MlsPanel::OwnerLeaveChoice { .. } => plain(
                tr("group.leave.owner_choice_title"),
                Some(tr("group.leave.owner_choice_body")),
                tr("group.dissolve.action"),
            ),
            MlsPanel::ConfirmCancelJoin { .. } => plain(
                tr("group.join.cancel_title"),
                Some(tr("group.join.cancel_body")),
                tr("group.join.cancel"),
            ),
            MlsPanel::ConfirmResetAgent { display, .. } => {
                let name = who(display.as_deref());
                Text {
                    title: tr_args("group.agent.reset_title", &[("name", &name)]),
                    body: vec![tr("group.agent.reset_body")],
                    confirm: tr("group.agent.reset_confirm"),
                    cancel: tr("common.cancel"),
                    destructive: true,
                    about: Some((line(display.as_deref()), true)),
                    hint: false,
                }
            }
            _ => Text {
                title: tr("group.settings.approval_off_confirm.title"),
                body: vec![
                    tr("group.settings.approval_off_confirm.body"),
                    tr("group.hint.agent.desktop"),
                ],
                confirm: tr("group.settings.approval_off_confirm.confirm"),
                cancel: tr("common.cancel"),
                destructive: true,
                about: None,
                hint: true,
            },
        }
    }
}

impl Render for MlsConfirm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(panel) = self.panel.clone() else {
            return div().id("mls-confirm").into_any_element();
        };
        let text = self.text(&panel, cx);
        let muted = cx.theme().muted_foreground;
        let this = cx.weak_entity();
        // Cancel is the default button of every question and holds the focus
        // it opens with; it never sends anything. The button inside is drawn
        // only: the wrapper takes the focus, the click and the keyboard press
        // (the kit button keeps its focus handle to itself).
        let cancel_focused = self.cancel_focus.is_focused(window);
        let palette = ramflux_desktop_navigation::palette(cx);
        let cancel = div()
            .id("mls-confirm-cancel")
            .role(Role::Button)
            .aria_label(text.cancel.clone())
            .test_support()
            .track_focus(&self.cancel_focus)
            .p(gpui_kit::px(2.0))
            .rounded(ramflux_desktop_navigation::scale::design_px(palette.radius_button + 2.0))
            .border_1()
            .border_color(if cancel_focused {
                palette.focus.opacity(0.45)
            } else {
                cx.theme().transparent
            })
            .child(
                Button::new("mls-confirm-cancel-face")
                    .design_secondary(cx)
                    .design_label(text.cancel.clone())
                    .tab_stop(false),
            )
            .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                if this.accepts(event) {
                    this.close(cx);
                }
            }));
        let is_dissolve = matches!(&panel, MlsPanel::ConfirmDissolve { .. });
        let dissolve_expected = match &panel {
            MlsPanel::ConfirmDissolve { group_id } => {
                self.store.read(cx).store().mls_group(group_id).map(|g| g.name.clone())
            }
            _ => None,
        };
        let dissolve_ready = if is_dissolve {
            dissolve_expected.as_ref().is_some_and(|expected| {
                self.dissolve_input.read(cx).value().trim() == expected.trim()
            })
        } else {
            true
        };
        let ok = {
            let button = Button::new("mls-confirm-ok");
            let button =
                if text.destructive { button.design_danger(cx) } else { button.design_primary(cx) };
            button.design_label(text.confirm.clone()).design_disabled(!dissolve_ready, cx).on_click(
                cx.listener(|this, event: &ClickEvent, window, cx| {
                    if this.accepts(event) {
                        this.confirm(window, cx);
                    }
                }),
            )
        };
        let transfer_choice = match &panel {
            MlsPanel::OwnerLeaveChoice { group_id } => {
                let group = group_id.clone();
                Some(
                    Button::new("mls-confirm-transfer-first")
                        .design_primary(cx)
                        .design_label(tr("group.leave.transfer_first"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.hint(MlsPanel::Members { group_id: group.clone() }, window, cx);
                        })),
                )
            }
            _ => None,
        };
        let dissolve_field = dissolve_expected
            .is_some()
            .then(|| div().id("mls-confirm-dissolve-name").child(Input::new(&self.dissolve_input)));
        let hint = text.hint.then(|| {
            let group = match &panel {
                MlsPanel::ConfirmApprovalOff { group_id } => group_id.clone(),
                _ => String::new(),
            };
            h_flex()
                .id("mls-confirm-hint")
                .gap(space(2.))
                .child(
                    Button::new("mls-confirm-hint-invite")
                        .design_secondary(cx)
                        .design_label(tr("group.hint.agent.invite"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.hint(MlsPanel::Invites { group_id: group.clone() }, window, cx);
                        })),
                )
                .child(
                    Button::new("mls-confirm-hint-agents")
                        .design_secondary(cx)
                        .design_label(tr("group.hint.agent.open_agents"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.hint(MlsPanel::Agents, window, cx);
                        })),
                )
        });
        let about = text.about.clone().map(|(name, ai)| {
            v_flex()
                .id("mls-confirm-about")
                .test_support()
                .gap(space(1.))
                .child(
                    h_flex()
                        .gap(space(2.))
                        .child(div().text_size(text_secondary()).child(name))
                        .children(ai.then(|| crate::identity::ai_mark("mls-confirm-ai", cx))),
                )
                .children(ai.then(|| {
                    div()
                        .text_size(text_caption())
                        .text_color(muted)
                        .child(tr("group.member.agent_note"))
                }))
        });
        let mut modal = crate::modal::Modal::new(
            "mls-confirm",
            super::tidy(text.title),
            &self.focus,
            move |_, cx| {
                this.update(cx, |dialog, cx| dialog.close(cx)).ok();
            },
        )
        .width(crate::modal::width::NARROW)
        .children_of(about);
        for (ix, paragraph) in text.body.into_iter().enumerate() {
            modal = modal.child(
                div()
                    .id(SharedString::from(format!("mls-confirm-body-{ix}")))
                    .test_support()
                    .text_size(text_secondary())
                    .child(paragraph),
            );
        }
        let mut modal = modal.children_of(dissolve_field).children_of(hint).button(cancel);
        if let Some(transfer) = transfer_choice {
            modal = modal.button(transfer);
        }
        div()
            .id("mls-confirm-keys")
            .absolute()
            .inset_0()
            .on_key_down(cx.listener(Self::on_key_down))
            .child(modal.button(ok).render(cx))
            .into_any_element()
    }
}
