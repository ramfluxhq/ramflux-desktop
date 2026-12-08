// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The info panel of an MLS group (boards C02, C23, C24) and the one-time
//! notice about the group's server.
//!
//! The panel shows the name, the member count (and the agent count when it
//! is above zero), the row "the group's server can see your network
//! address" with the server's name, the approval mode and this device's
//! notification mode (both read-only), and the entries: Invite links (any
//! member), Members, Refresh, and Leave. Leave asks for a confirmation;
//! "owner_protected" answers that the owner cannot leave, and on "committed"
//! the group becomes read-only. The group is read again when the panel
//! opens.

use crate::style::DesignButton as _;
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    Context, Entity, FocusHandle, IntoElement, Render, Role, Subscription, Window, div,
};
use ramflux_desktop_core::mls_group::{self as mls, LeaveResult, PushSetting, WarningCode};
use ramflux_desktop_core::{Scope, UiEventKind};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary};

use super::banners::warning_text;
use super::{commit_quota_text, group_name, privacy_armed, quota_due};
use crate::app::{StoreEvent, StoreHandle};
use crate::bubble::EventSink;
use crate::i18n::{self, tr, tr_args, tr_count};

/// The info panel.
pub struct MlsInfo {
    store: Entity<StoreHandle>,
    sink: EventSink,
    group: Option<String>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl MlsInfo {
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
            sink: sink.scoped(Scope::Panel("mls_info".to_owned())),
            group: None,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    /// Opens the panel of `group_id` and reads the group.
    pub fn open(&mut self, group_id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.sink.emit(UiEventKind::MlsInfoRequested { group_id: group_id.clone() }, window, cx);
        // An owner or admin of an approval group gets the first page of
        // requests too, once (not while it is loaded or loading).
        let wanted = {
            let store = self.store.read(cx).store();
            store.mls_is_admin(&group_id)
                && store.mls_group(&group_id).is_some_and(|g| g.approval)
                && store.mls_requests(&group_id).is_none_or(|p| !p.loaded && !p.loading)
        };
        if wanted {
            self.sink.emit(
                UiEventKind::MlsRequestsRequested { group_id: group_id.clone(), cursor: None },
                window,
                cx,
            );
        }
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

    fn panel(&mut self, panel: mls::MlsPanel, window: &mut Window, cx: &mut Context<Self>) {
        self.sink.emit(UiEventKind::MlsPanelRequested { panel }, window, cx);
    }
}

impl Render for MlsInfo {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(group) = self.group.clone() else {
            return div().id("mls-info").into_any_element();
        };
        let store = self.store.read(cx).store();
        let summary = store.mls_group(&group).cloned();
        let read_only = store.mls_read_only(&group);
        let leave_failure = store.mls_leave_failure(&group).cloned();
        let leaving = store.mls_leaving(&group);
        let muted = cx.theme().muted_foreground;
        let danger = crate::tone::text(cx.theme().danger, cx);
        let this = cx.weak_entity();
        let title = tr("group.info.title");
        let Some(summary) = summary else {
            // A group that left the list has no info to show; a group whose
            // details are not known (yet, or again after a lock) reads as
            // loading, never as left.
            return crate::modal::Modal::new("mls-info", title, &self.focus, move |_, cx| {
                this.update(cx, |panel, cx| panel.close(cx)).ok();
            })
            .child(
                div().id("mls-info-unknown").text_size(text_secondary()).text_color(muted).child(
                    match read_only {
                        Some(mls::ReadOnly::Removed) => tr("group.state.removed"),
                        Some(mls::ReadOnly::Banned) => tr("group.state.banned"),
                        Some(mls::ReadOnly::Left) => tr("group.leave.done"),
                        Some(mls::ReadOnly::Dissolved) => tr("group.state.dissolved"),
                        None => tr("list.loading"),
                    },
                ),
            )
            .render(cx);
        };
        let fact = |text: gpui_kit::SharedString| div().text_size(text_secondary()).child(text);
        let store = self.store.read(cx).store();
        let admin = store.mls_is_admin(&group);
        let owner = store.mls_is_owner(&group);
        let dissolved_by = store.mls_dissolved_by(&group);
        let has_avatar = summary.avatar.is_some();
        let push_saving = store.mls_push_saving(&group).cloned();
        let push_failed = store.mls_push_failed(&group);
        let host_ip = store.mls_host_ip_visible(&group);
        let warnings: Vec<WarningCode> = store.mls_warnings(&group).into_iter().cloned().collect();
        // The rows loaded, whether pages remain, and whether the first page
        // failed (the entry then stays, so the screen's Try again is reachable).
        let requests = store
            .mls_requests(&group)
            .map(|p| (p.rows.len(), p.cursor.is_some(), p.error.is_some() && !p.loaded));
        let commit_quota = summary.quota_commit.clone().filter(quota_due);
        let push_current = match summary.push {
            PushSetting::MentionsReplies | PushSetting::Unknown(_) => PushSetting::MentionsReplies,
            ref other => other.clone(),
        };
        let approval =
            if summary.approval { "group.info.approval_on" } else { "group.info.approval_off" };
        let leave_text = match &leave_failure {
            Some(LeaveResult::OwnerProtected) => Some(tr("group.leave.owner")),
            Some(LeaveResult::Failed { code }) => Some(tr(mls::error_key(code))),
            _ => None,
        };
        let group_for = group.clone();
        let body = v_flex()
            .id("mls-info-body")
            .test_support()
            .gap(space(3.))
            .child(
                div()
                    .id("mls-info-name")
                    .test_support()
                    .text_size(gpui_kit::rems(
                        ramflux_desktop_navigation::palette(cx).size_subheading / 15.0,
                    ))
                    .font_semibold()
                    .child(group_name(&summary.name)),
            )
            .child(fact(i18n::join_all(&{
                let mut facts =
                    vec![tr_count("group.info.members", u64::from(summary.members)).to_string()];
                if summary.agents > 0 {
                    facts
                        .push(tr_count("group.info.agents", u64::from(summary.agents)).to_string());
                }
                facts
            })))
            .children((!summary.is_ready()).then(|| {
                div()
                    .id("mls-info-readiness")
                    .role(Role::Status)
                    .test_support()
                    .text_size(text_secondary())
                    .text_color(muted)
                    .child(tr("group.readiness.syncing"))
            }))
            .children(host_ip.then(|| {
                div().id("mls-info-host").test_support().text_size(text_secondary()).child(tr_args(
                    "group.warning.host_ip_visible",
                    &[("host", &i18n::bidi::ltr(&summary.host_node))],
                ))
            }))
            .child(fact(tr(approval)))
            .children(
                // The picker is this device's mode: every member of a group
                // that takes posts may change it (hidden once read only).
                read_only.is_none().then(|| {
                    let choices = [
                        (PushSetting::MentionsReplies, "group.push.mentions_replies"),
                        (PushSetting::All, "group.push.all"),
                        (PushSetting::None, "group.push.none"),
                    ];
                    v_flex()
                        .id("mls-info-push")
                        .test_support()
                        .gap(space(1.))
                        .child(
                            div()
                                .text_size(text_secondary())
                                .font_semibold()
                                .child(tr("group.push.title")),
                        )
                        .child(
                            div()
                                .text_size(text_caption())
                                .text_color(muted)
                                .child(tr("group.push.help")),
                        )
                        .child(h_flex().gap(space(2.)).flex_wrap().children(
                            choices.into_iter().enumerate().map(|(ix, (choice, key))| {
                                let chosen = push_current == choice;
                                let saving = push_saving.as_ref() == Some(&choice);
                                let group = group.clone();
                                let label = if saving { tr("group.push.saving") } else { tr(key) };
                                let button = Button::new(gpui_kit::SharedString::from(format!(
                                    "mls-info-push-{ix}"
                                )));
                                // The current mode reads selected (filled, with
                                // a check), never disabled; pressing it calls
                                // nothing. While a change saves, the other
                                // choices are off.
                                let button = if chosen {
                                    button
                                        .design_primary(cx)
                                        .icon(gpui_kit::assets::IconName::Check)
                                } else {
                                    button.design_secondary(cx)
                                };
                                let busy = push_saving.is_some();
                                let selected = i18n::clause(&label, &tr("group.push.selected"));
                                button
                                    .design_label(label)
                                    .when(chosen, |b| b.accessibility_label(selected))
                                    .design_disabled(busy && !chosen, cx)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if chosen || busy {
                                            return;
                                        }
                                        this.sink.emit(
                                            UiEventKind::MlsPushPressed {
                                                group_id: group.clone(),
                                                push: choice.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                    }))
                            }),
                        ))
                        .children(push_failed.then(|| {
                            div()
                                .id("mls-info-push-failed")
                                .role(Role::Alert)
                                .text_size(text_caption())
                                .text_color(danger)
                                .child(tr("group.push.failed"))
                        }))
                }),
            )
            .children(privacy_armed(&summary.privacy_delay).then(|| {
                div()
                    .id("mls-info-privacy-delay")
                    .test_support()
                    .text_size(text_secondary())
                    .child(tr("group.privacy_delay.info"))
            }))
            .children(commit_quota.map(|quota| {
                div()
                    .id("mls-info-commit-quota")
                    .test_support()
                    .text_size(text_secondary())
                    .child(commit_quota_text(&quota))
            }))
            // Every warning repeats its banner text here; an unknown code
            // reads generic. The admission row carries the hint actions.
            .children(
                warnings
                    .iter()
                    .filter(|w| !matches!(w, WarningCode::HostIpVisible { .. }))
                    .enumerate()
                    .map(|(ix, code)| {
                        let hint = matches!(code, WarningCode::AdmissionNeedsOnline)
                            && read_only.is_none();
                        let group = group.clone();
                        v_flex()
                            .id(gpui_kit::SharedString::from(format!("mls-info-warning-{ix}")))
                            .test_support()
                            .gap(space(1.))
                            .child(div().text_size(text_secondary()).child(warning_text(code)))
                            .children(hint.then(|| {
                                v_flex()
                                    .gap(space(1.))
                                    .child(
                                        div()
                                            .text_size(text_caption())
                                            .text_color(muted)
                                            .child(tr("group.hint.agent.desktop")),
                                    )
                                    .child(
                                        h_flex()
                                            .gap(space(2.))
                                            .children(admin.then(|| {
                                                Button::new("mls-info-hint-invite")
                                                    .design_secondary(cx)
                                                    .design_label(tr("group.hint.agent.invite"))
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.panel(
                                                                mls::MlsPanel::Invites {
                                                                    group_id: group.clone(),
                                                                },
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    ))
                                            }))
                                            .child(
                                                Button::new("mls-info-hint-agents")
                                                    .design_secondary(cx)
                                                    .design_label(tr(
                                                        "group.hint.agent.open_agents",
                                                    ))
                                                    .on_click(cx.listener(
                                                        |this, _, window, cx| {
                                                            this.panel(
                                                                mls::MlsPanel::Agents,
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    )),
                                            ),
                                    )
                            }))
                    }),
            )
            .children(read_only.map(|reason| {
                let label = match reason {
                    mls::ReadOnly::Left => tr("group.leave.done"),
                    mls::ReadOnly::Removed => tr("group.state.removed"),
                    mls::ReadOnly::Banned => tr("group.state.banned"),
                    mls::ReadOnly::Dissolved => match &dissolved_by {
                        Some(name) => {
                            crate::i18n::tr_args("group.state.dissolved_by", &[("name", name)])
                        }
                        None => tr("group.state.dissolved"),
                    },
                };
                div()
                    .id("mls-info-read-only")
                    .role(Role::Status)
                    .text_size(text_secondary())
                    .text_color(danger)
                    .child(label)
            }))
            .children(leave_text.map(|text| {
                div()
                    .id("mls-info-leave-error")
                    .role(Role::Alert)
                    .text_size(text_caption())
                    .text_color(danger)
                    .child(text)
            }))
            .child(
                h_flex()
                    .gap(space(2.))
                    .flex_wrap()
                    // The admin entries: the join requests of an approval group
                    // (with the count of the rows loaded) and the settings.
                    .children((admin && summary.approval).then_some(requests).flatten().and_then(
                        |(count, more, failed)| {
                            // Hidden while there is nothing to answer (no "0 join requests").
                            let label = match (count, more, failed) {
                                (_, _, true) => tr("group.requests.title"),
                                (_, true, _) => tr_args(
                                    "group.requests.entry_more",
                                    &[("count", &count.to_string())],
                                ),
                                (0, false, _) => return None,
                                (count, false, _) => tr_count("group.requests.entry", count as u64),
                            };
                            Some(
                                Button::new("mls-info-requests")
                                    .design_secondary(cx)
                                    .design_label(label)
                                    .on_click({
                                        let group = group.clone();
                                        cx.listener(move |this, _, window, cx| {
                                            this.panel(
                                                mls::MlsPanel::Requests { group_id: group.clone() },
                                                window,
                                                cx,
                                            );
                                        })
                                    }),
                            )
                        },
                    ))
                    .children(admin.then(|| {
                        Button::new("mls-info-settings")
                            .design_secondary(cx)
                            .design_label(tr("group.settings.entry"))
                            .on_click({
                                let group = group.clone();
                                cx.listener(move |this, _, window, cx| {
                                    this.panel(
                                        mls::MlsPanel::Settings { group_id: group.clone() },
                                        window,
                                        cx,
                                    );
                                })
                            })
                    }))
                    // Invites, bans, agents, and avatar controls are owner/admin only.
                    .children((admin && read_only.is_none()).then(|| {
                        Button::new("mls-info-invites")
                            .design_secondary(cx)
                            .design_label(tr("group.invite.list"))
                            .on_click({
                                let group = group.clone();
                                cx.listener(move |this, _, window, cx| {
                                    this.panel(
                                        mls::MlsPanel::Invites { group_id: group.clone() },
                                        window,
                                        cx,
                                    );
                                })
                            })
                    }))
                    .children((admin && read_only.is_none()).then(|| {
                        Button::new("mls-info-bans")
                            .design_secondary(cx)
                            .design_label(tr("group.bans.title"))
                            .on_click({
                                let group = group.clone();
                                cx.listener(move |this, _, window, cx| {
                                    this.panel(
                                        mls::MlsPanel::Bans { group_id: group.clone() },
                                        window,
                                        cx,
                                    );
                                })
                            })
                    }))
                    .children((admin && read_only.is_none()).then(|| {
                        Button::new("mls-info-agents")
                            .design_secondary(cx)
                            .design_label(tr("group.agent.manage"))
                            .on_click({
                                let group = group.clone();
                                cx.listener(move |this, _, window, cx| {
                                    this.panel(
                                        mls::MlsPanel::AgentGroup { group_id: group.clone() },
                                        window,
                                        cx,
                                    );
                                })
                            })
                    }))
                    .children((admin && read_only.is_none()).then(|| {
                        Button::new("mls-info-avatar-change")
                            .design_secondary(cx)
                            .design_label(tr("group.avatar.change"))
                            .on_click({
                                let group = group.clone();
                                cx.listener(move |this, _, window, cx| {
                                    let chosen = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
                                        files: true,
                                        directories: false,
                                        multiple: false,
                                        prompt: None,
                                    });
                                    let group_id = group.clone();
                                    let sink = this.sink.clone();
                                    cx.spawn_in(window, async move |_, cx| {
                                        if let Ok(Ok(Some(paths))) = chosen.await
                                            && let Some(src) = paths.into_iter().next()
                                        {
                                            let dest = std::env::temp_dir().join(format!(
                                                "rf-group-avatar-{}.png",
                                                std::process::id()
                                            ));
                                            if ramflux_desktop_sdk::importer::avatar::write_square_avatar_png(
                                                &src, &dest,
                                            )
                                            .is_ok()
                                            {
                                                let path = dest.to_string_lossy().into_owned();
                                                let _ = cx.update(|window, cx| {
                                                    sink.emit(
                                                        UiEventKind::MlsAvatarSetPressed {
                                                            group_id,
                                                            path,
                                                        },
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }
                                        }
                                    })
                                    .detach();
                                })
                            })
                    }))
                    .children((admin && has_avatar && read_only.is_none()).then(|| {
                        Button::new("mls-info-avatar-clear")
                            .design_secondary(cx)
                            .design_label(tr("group.avatar.clear"))
                            .on_click({
                                let group = group.clone();
                                cx.listener(move |this, _, window, cx| {
                                    this.sink.emit(
                                        UiEventKind::MlsAvatarClearPressed {
                                            group_id: group.clone(),
                                        },
                                        window,
                                        cx,
                                    );
                                })
                            })
                    }))
                    .child(
                        Button::new("mls-info-members")
                            .design_secondary(cx)
                            .design_label(tr("group.info.members_entry"))
                            .on_click({
                                let group = group.clone();
                                cx.listener(move |this, _, window, cx| {
                                    this.panel(
                                        mls::MlsPanel::Members { group_id: group.clone() },
                                        window,
                                        cx,
                                    );
                                })
                            }),
                    )
                    .child(
                        Button::new("mls-info-refresh")
                            .design_secondary(cx)
                            .design_label(tr("group.info.refresh"))
                            .design_disabled(read_only.is_some(), cx)
                            .on_click({
                                let group = group.clone();
                                cx.listener(move |this, _, window, cx| {
                                    this.sink.emit(
                                        UiEventKind::MlsRefreshPressed { group_id: group.clone() },
                                        window,
                                        cx,
                                    );
                                    this.sink.emit(
                                        UiEventKind::MlsInfoRequested { group_id: group.clone() },
                                        window,
                                        cx,
                                    );
                                })
                            }),
                    )
                    .children((owner && read_only.is_none()).then(|| {
                        Button::new("mls-info-dissolve")
                            .design_danger_quiet(cx)
                            .design_label(tr("group.dissolve.action"))
                            .on_click({
                                let group = group.clone();
                                cx.listener(move |this, _, window, cx| {
                                    this.panel(
                                        mls::MlsPanel::ConfirmDissolve { group_id: group.clone() },
                                        window,
                                        cx,
                                    );
                                })
                            })
                    }))
                    .child(
                        Button::new("mls-info-leave")
                            .design_danger_quiet(cx)
                            .design_label(tr("group.info.leave"))
                            .design_disabled(read_only.is_some() || leaving, cx)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let panel = if owner {
                                    mls::MlsPanel::OwnerLeaveChoice { group_id: group_for.clone() }
                                } else {
                                    mls::MlsPanel::ConfirmLeave { group_id: group_for.clone() }
                                };
                                this.panel(panel, window, cx);
                            })),
                    ),
            );
        crate::modal::Modal::new("mls-info", title, &self.focus, move |_, cx| {
            this.update(cx, |panel, cx| panel.close(cx)).ok();
        })
        .child(body)
        .render(cx)
    }
}

/// The one-time notice about the group's server (shown after a group is
/// created, once per account and group while the app runs).
pub struct MlsHostNotice {
    store: Entity<StoreHandle>,
    group: Option<String>,
    focus: FocusHandle,
}

impl MlsHostNotice {
    /// A closed notice.
    pub fn new(store: Entity<StoreHandle>, cx: &mut Context<Self>) -> Self {
        Self { store, group: None, focus: cx.focus_handle() }
    }

    /// Shows the notice for `group_id`.
    pub fn open(&mut self, group_id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.group = Some(group_id);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Whether the notice is open.
    pub fn is_open(&self) -> bool {
        self.group.is_some()
    }

    /// Closes the notice.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.group.take().is_some() {
            cx.notify();
        }
    }
}

impl Render for MlsHostNotice {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(group) = self.group.clone() else {
            return div().id("mls-host-notice").into_any_element();
        };
        let host = self
            .store
            .read(cx)
            .store()
            .mls_group(&group)
            .map(|g| g.host_node.clone())
            .unwrap_or_default();
        let this = cx.weak_entity();
        let ok = Button::new("mls-host-notice-ok")
            .design_primary(cx)
            .design_label(tr("common.close"))
            .on_click(cx.listener(|this, _, _, cx| this.close(cx)));
        crate::modal::Modal::new(
            "mls-host-notice",
            tr("group.notice.host_ip.title"),
            &self.focus,
            move |_, cx| {
                this.update(cx, |notice, cx| notice.close(cx)).ok();
            },
        )
        .width(crate::modal::width::NARROW)
        .child(
            div()
                .id("mls-host-notice-body")
                .test_support()
                .text_size(text_secondary())
                .child(tr_args("group.notice.host_ip.body", &[("host", &i18n::bidi::ltr(&host))])),
        )
        .button(ok)
        .render(cx)
    }
}
