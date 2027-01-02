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

use std::path::PathBuf;

use crate::style::DesignButton as _;
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, StyledExt as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Context, Entity, EventEmitter, FocusHandle, IntoElement, Render, Role, SharedString,
    Subscription, Window, div,
};
use ramflux_desktop_core::mls_group::{self as mls, LeaveResult, PushSetting, WarningCode};
use ramflux_desktop_core::{Scope, UiEventKind};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary};

use super::banners::warning_text;
use super::{
    InspectorNav, MlsFetchKind, SharedMlsFetchCache, group_initial, group_name, privacy_armed,
};
use crate::app::{StoreEvent, StoreHandle};
use crate::bubble::EventSink;
use crate::i18n::{self, tr, tr_args, tr_count};

/// The info panel.
pub struct MlsInfo {
    store: Entity<StoreHandle>,
    sink: EventSink,
    fetches: SharedMlsFetchCache,
    group: Option<String>,
    focus: FocusHandle,
    can_go_back: bool,
    avatar_busy: bool,
    avatar_picking: bool,
    avatar_error: Option<SharedString>,
    avatar_baseline_seq: u64,
    avatar_staged_path: Option<PathBuf>,
    avatar_fetch_pending: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<InspectorNav> for MlsInfo {}

impl Drop for MlsInfo {
    fn drop(&mut self) {
        if !self.avatar_busy
            && let Some(path) = self.avatar_staged_path.take()
        {
            ramflux_desktop_sdk::importer::avatar::remove_temp_avatar_file(&path);
        }
    }
}

impl MlsInfo {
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
                if matches!(event, StoreEvent::Changed(_))
                    && let Some(group) = this.group.clone()
                {
                    if this.avatar_busy {
                        let handle = this.store.read(cx);
                        let store = handle.store();
                        if store.mls_avatar_mutation_seq(&group) != this.avatar_baseline_seq {
                            this.avatar_busy = false;
                            this.clear_staged_avatar();
                            if let Some(code) = store.mls_avatar_error(&group) {
                                let key = mls::error_key(code);
                                this.avatar_error = Some(tr(if key == "group.error.generic" {
                                    "group.avatar.failed"
                                } else {
                                    key
                                }));
                            } else {
                                this.avatar_error = None;
                                if store.mls_group(&group).is_some_and(|g| g.avatar.is_some()) {
                                    this.avatar_fetch_pending = true;
                                }
                            }
                        }
                    }
                    cx.notify();
                }
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() && !this.avatar_picking {
                    this.close(cx);
                }
            }),
        ];
        Self {
            store,
            sink: sink.scoped(Scope::Panel("mls_info".to_owned())),
            fetches,
            group: None,
            focus: cx.focus_handle(),
            can_go_back: false,
            avatar_busy: false,
            avatar_picking: false,
            avatar_error: None,
            avatar_baseline_seq: 0,
            avatar_staged_path: None,
            avatar_fetch_pending: false,
            _subscriptions: subscriptions,
        }
    }

    fn clear_staged_avatar(&mut self) {
        if let Some(path) = self.avatar_staged_path.take() {
            ramflux_desktop_sdk::importer::avatar::remove_temp_avatar_file(&path);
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

    /// Opens the panel of `group_id` immediately from cached store state and
    /// refreshes metadata asynchronously when stale or invalidated.
    pub fn open(&mut self, group_id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.avatar_busy = false;
        self.avatar_picking = false;
        self.avatar_error = None;
        self.avatar_fetch_pending = false;
        self.clear_staged_avatar();
        let now = cx.background_executor().now();
        let (
            scope,
            mutation_gen,
            has_cached,
            info_failed,
            requests_wanted,
            need_avatar,
            baseline_seq,
        ) = {
            let handle = self.store.read(cx);
            let store = handle.store();
            let scope = (handle.active_account().cloned(), store.mls_epoch());
            let mutation_gen = store.mls_mutation_gen(&group_id);
            let has_cached = store.mls_group(&group_id).is_some();
            let info_failed = store
                .mls_failure(ramflux_desktop_core::methods::MLS_GROUP_INFO, Some(&group_id))
                .is_some();
            let requests_wanted = store.mls_is_admin(&group_id)
                && store.mls_group(&group_id).is_some_and(|g| g.approval)
                && store.mls_requests(&group_id).is_none_or(|p| !p.loaded && !p.loading);
            let need_avatar =
                store.mls_avatar_needs_fetch(&group_id) && !store.mls_avatar_in_flight(&group_id);
            (
                scope,
                mutation_gen,
                has_cached,
                info_failed,
                requests_wanted,
                need_avatar,
                store.mls_avatar_mutation_seq(&group_id),
            )
        };
        let (fetch_info, fetch_requests, fetch_avatar) = {
            let mut cache = self.fetches.borrow_mut();
            cache.sync_scope(scope);
            let fetch_info = if !has_cached || info_failed {
                cache.mark_fetched(MlsFetchKind::Info, &group_id, now, mutation_gen);
                true
            } else {
                cache.should_fetch_and_mark(MlsFetchKind::Info, &group_id, now, mutation_gen)
            };
            let fetch_requests = requests_wanted
                && cache.should_fetch_and_mark(
                    MlsFetchKind::Requests,
                    &group_id,
                    now,
                    mutation_gen,
                );
            let fetch_avatar = need_avatar
                && cache.should_fetch_and_mark(MlsFetchKind::Avatar, &group_id, now, mutation_gen);
            (fetch_info, fetch_requests, fetch_avatar)
        };
        self.avatar_baseline_seq = baseline_seq;
        if fetch_info {
            self.sink.emit(
                UiEventKind::MlsInfoRequested { group_id: group_id.clone() },
                window,
                cx,
            );
        }
        if fetch_requests {
            self.sink.emit(
                UiEventKind::MlsRequestsRequested { group_id: group_id.clone(), cursor: None },
                window,
                cx,
            );
        }
        if fetch_avatar {
            self.sink.emit(
                UiEventKind::MlsAvatarGetRequested { group_id: group_id.clone() },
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
        self.avatar_picking = false;
        self.avatar_fetch_pending = false;
        if !self.avatar_busy {
            self.clear_staged_avatar();
        }
        self.avatar_busy = false;
        self.avatar_error = None;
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

    fn pick_group_avatar(&mut self, group_id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.avatar_busy {
            return;
        }
        self.avatar_picking = true;
        self.avatar_error = None;
        cx.notify();
        let chosen = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        let sink = self.sink.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let picked = chosen.await;
            let src = match picked {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let Some(src) = src else {
                let _ = weak.update(cx, |this, cx| {
                    this.avatar_picking = false;
                    cx.notify();
                });
                return;
            };
            let _ = weak.update(cx, |this, cx| {
                this.avatar_picking = false;
                this.avatar_busy = true;
                this.avatar_error = None;
                this.avatar_baseline_seq =
                    this.store.read(cx).store().mls_avatar_mutation_seq(&group_id);
                cx.notify();
            });
            let staged = cx
                .background_executor()
                .spawn(async move {
                    ramflux_desktop_sdk::importer::avatar::write_temp_square_avatar_png(&src)
                })
                .await;
            match staged {
                Ok(dest) => {
                    let mut emitted = false;
                    let _ = weak.update_in(cx, |this, window, cx| {
                        if this.group.as_deref() == Some(group_id.as_str()) {
                            this.clear_staged_avatar();
                            this.avatar_staged_path = Some(dest.clone());
                            let path = dest.to_string_lossy().into_owned();
                            sink.emit(
                                UiEventKind::MlsAvatarSetPressed { group_id, path },
                                window,
                                cx,
                            );
                            emitted = true;
                        }
                    });
                    if !emitted {
                        ramflux_desktop_sdk::importer::avatar::remove_temp_avatar_file(&dest);
                    }
                }
                Err(err) => {
                    let key = if err.contains("maximum size") {
                        "avatar.error.too_large"
                    } else {
                        "avatar.error.invalid_image"
                    };
                    let _ = weak.update(cx, |this, cx| {
                        this.avatar_busy = false;
                        this.avatar_error = Some(tr(key));
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }
}

impl Render for MlsInfo {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(group) = self.group.clone() else {
            return div().id("mls-info").into_any_element();
        };
        if self.avatar_fetch_pending {
            self.avatar_fetch_pending = false;
            if self.store.read(cx).store().mls_avatar_needs_fetch(&group)
                && !self.store.read(cx).store().mls_avatar_in_flight(&group)
            {
                let sink = self.sink.clone();
                let group_id = group.clone();
                window.defer(cx, move |window, cx| {
                    sink.emit(UiEventKind::MlsAvatarGetRequested { group_id }, window, cx);
                });
            }
        }
        let palette = ramflux_desktop_navigation::palette(cx);
        let store = self.store.read(cx).store();
        let summary = store.mls_group(&group).cloned();
        let avatar_path = store.mls_avatar_path(&group).map(str::to_owned);
        let read_only = store.mls_read_only(&group);
        let leave_failure = store.mls_leave_failure(&group).cloned();
        let leaving = store.mls_leaving(&group);
        let muted = cx.theme().muted_foreground;
        let danger = crate::tone::text(cx.theme().danger, cx);
        let this_close = cx.weak_entity();
        let this_back = cx.weak_entity();
        let title = tr("group.info.title");
        let Some(summary) = summary else {
            // A group that left the list has no info to show; a group whose
            // details are not known (yet, or again after a lock) reads as
            // loading, never as left.
            let loading = read_only.is_none();
            return crate::modal::InspectorDrawer::new(
                "mls-info",
                title,
                &self.focus,
                move |_, cx| {
                    this_close
                        .update(cx, |panel, cx| {
                            panel.close(cx);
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
                    .id("mls-info-unknown")
                    .role(Role::Status)
                    .gap(space(2.))
                    .items_center()
                    .text_size(text_secondary())
                    .text_color(muted)
                    .when(loading, |row| row.child(Spinner::new().small()))
                    .child(match read_only {
                        Some(mls::ReadOnly::Removed) => tr("group.state.removed"),
                        Some(mls::ReadOnly::Banned) => tr("group.state.banned"),
                        Some(mls::ReadOnly::Left) => tr("group.leave.done"),
                        Some(mls::ReadOnly::Dissolved) => tr("group.state.dissolved"),
                        None => tr("list.loading"),
                    }),
            )
            .render(cx);
        };
        let fact = |text: gpui_kit::SharedString| div().text_size(text_secondary()).child(text);
        let store = self.store.read(cx).store();
        let admin = store.mls_is_admin(&group);
        let owner = store.mls_is_owner(&group);
        let has_hosted_agents = store.agents().next().is_some();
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
        let avatar_busy = self.avatar_busy;
        let avatar_error = self.avatar_error.clone();
        let member_facts = i18n::join_all(&{
            let mut facts =
                vec![tr_count("group.info.members", u64::from(summary.members)).to_string()];
            if summary.agents > 0 {
                facts.push(tr_count("group.info.agents", u64::from(summary.agents)).to_string());
            }
            facts
        });
        let can_edit_group = admin && read_only.is_none();
        let avatar_action_label =
            tr(if has_avatar { "group.avatar.replace" } else { "group.avatar.change" });
        let avatar_controls = can_edit_group.then(|| {
            h_flex()
                .gap(space(2.))
                .flex_wrap()
                .child(
                    Button::new("mls-info-avatar-change")
                        .small()
                        .design_quiet(cx)
                        .design_label(avatar_action_label.clone())
                        .design_disabled(avatar_busy, cx)
                        .on_click({
                            let group = group.clone();
                            cx.listener(move |this, _, window, cx| {
                                this.pick_group_avatar(group.clone(), window, cx);
                            })
                        }),
                )
                .children(has_avatar.then(|| {
                    Button::new("mls-info-avatar-clear")
                        .small()
                        .design_quiet(cx)
                        .design_label(tr("group.avatar.clear"))
                        .design_disabled(avatar_busy, cx)
                        .on_click({
                            let group = group.clone();
                            cx.listener(move |this, _, window, cx| {
                                if this.avatar_busy {
                                    return;
                                }
                                this.avatar_busy = true;
                                this.avatar_error = None;
                                this.avatar_baseline_seq =
                                    this.store.read(cx).store().mls_avatar_mutation_seq(&group);
                                cx.notify();
                                this.sink.emit(
                                    UiEventKind::MlsAvatarClearPressed { group_id: group.clone() },
                                    window,
                                    cx,
                                );
                            })
                        })
                }))
        });

        let avatar_disc = crate::avatar::avatar_sized_with_image(
            group_initial(&summary.name),
            ramflux_desktop_navigation::generated::catalog::AvatarKind::Group,
            avatar_path.as_deref(),
            56.0,
            palette,
        );
        let avatar_element = if can_edit_group {
            let group_click = group.clone();
            div()
                .id("mls-info-avatar")
                .test_support()
                .flex_none()
                .rounded_full()
                .cursor_pointer()
                .aria_label(avatar_action_label)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.pick_group_avatar(group_click.clone(), window, cx);
                }))
                .child(avatar_disc)
                .into_any_element()
        } else {
            div()
                .id("mls-info-avatar")
                .test_support()
                .flex_none()
                .child(avatar_disc)
                .into_any_element()
        };

        let trimmed_description = summary.description.trim();
        let description_element = if !trimmed_description.is_empty() {
            let full_desc = SharedString::from(trimmed_description.to_owned());
            Some(
                v_flex()
                    .id("mls-info-description")
                    .test_support()
                    .aria_label(full_desc)
                    .gap(space(0.5))
                    .text_size(text_secondary())
                    .text_color(palette.text)
                    .children(trimmed_description.split('\n').map(|line| {
                        div().min_h(space(3.)).child(if line.is_empty() {
                            SharedString::from(" ")
                        } else {
                            i18n::bidi::isolate(line).into()
                        })
                    }))
                    .into_any_element(),
            )
        } else if can_edit_group {
            let group_add_desc = group.clone();
            Some(
                h_flex()
                    .child(
                        Button::new("mls-info-add-description")
                            .small()
                            .design_quiet(cx)
                            .design_label(tr("group.info.add_description"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.panel(
                                    mls::MlsPanel::Settings { group_id: group_add_desc.clone() },
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .into_any_element(),
            )
        } else {
            None
        };

        let hero_card = crate::style::grouped_card(cx)
            .id("mls-info-hero")
            .test_support()
            .gap(space(3.))
            .p(space(4.))
            .child(
                h_flex().gap(space(3.)).items_center().child(avatar_element).child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(space(1.))
                        .child(
                            div()
                                .id("mls-info-name")
                                .test_support()
                                .truncate()
                                .text_size(gpui_kit::rems(palette.size_subheading / 15.0))
                                .font_semibold()
                                .child(group_name(&summary.name)),
                        )
                        .child(
                            div().text_size(text_secondary()).text_color(muted).child(member_facts),
                        ),
                ),
            )
            .children(description_element)
            .children((!summary.is_ready()).then(|| {
                div()
                    .id("mls-info-readiness")
                    .role(Role::Status)
                    .test_support()
                    .text_size(text_secondary())
                    .text_color(muted)
                    .child(tr("group.readiness.syncing"))
            }))
            .children(avatar_controls)
            .children(avatar_busy.then(|| {
                h_flex()
                    .id("mls-info-avatar-busy")
                    .role(Role::Status)
                    .test_support()
                    .gap(space(2.))
                    .items_center()
                    .text_size(text_caption())
                    .text_color(muted)
                    .child(Spinner::new().small())
                    .child(tr("group.avatar.updating"))
            }))
            .children(avatar_error.map(|text| {
                div()
                    .id("mls-info-avatar-error")
                    .role(Role::Alert)
                    .test_support()
                    .text_size(text_secondary())
                    .text_color(danger)
                    .child(text)
            }));

        let mut detail_rows: Vec<gpui_kit::AnyElement> = Vec::new();
        if host_ip {
            detail_rows.push(
                div()
                    .id("mls-info-host")
                    .test_support()
                    .text_size(text_secondary())
                    .child(tr_args(
                        "group.warning.host_ip_visible",
                        &[("host", &i18n::bidi::ltr(&summary.host_node))],
                    ))
                    .into_any_element(),
            );
        }
        detail_rows.push(fact(tr(approval)).into_any_element());
        if read_only.is_none() {
            // The picker is this device's mode: every member of a group
            // that takes posts may change it (hidden once read only).
            let choices = [
                (PushSetting::MentionsReplies, "group.push.mentions_replies"),
                (PushSetting::All, "group.push.all"),
                (PushSetting::None, "group.push.none"),
            ];
            detail_rows.push(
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
                    // A segmented control (D6): one track, three equal
                    // segments, the current mode raised. Pressing the
                    // current mode calls nothing; while a change saves,
                    // the other choices are off.
                    .child(crate::style::segmented_track(cx).mt(space(1.)).children(
                        choices.into_iter().enumerate().map(|(ix, (choice, key))| {
                            let chosen = push_current == choice;
                            let saving = push_saving.as_ref() == Some(&choice);
                            let group = group.clone();
                            let label = if saving { tr("group.push.saving") } else { tr(key) };
                            let busy = push_saving.is_some();
                            let selected = i18n::clause(&label, &tr("group.push.selected"));
                            crate::style::segment(
                                gpui_kit::SharedString::from(format!("mls-info-push-{ix}")),
                                label.clone(),
                                chosen,
                                cx,
                            )
                            .accessibility_label(if chosen { selected } else { label })
                            .disabled(busy && !chosen)
                            .when(busy && !chosen, |b| b.opacity(0.5))
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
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
                                },
                            ))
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
                    .into_any_element(),
            );
        }
        if privacy_armed(&summary.privacy_delay) {
            detail_rows.push(
                div()
                    .id("mls-info-privacy-delay")
                    .test_support()
                    .text_size(text_secondary())
                    .child(tr("group.privacy_delay.info"))
                    .into_any_element(),
            );
        }
        // Every warning repeats its banner text here; an unknown code
        // reads generic. The admission row carries the hint actions.
        for (ix, code) in
            warnings.iter().filter(|w| !matches!(w, WarningCode::HostIpVisible { .. })).enumerate()
        {
            let hint = matches!(code, WarningCode::AdmissionNeedsOnline) && read_only.is_none();
            let group = group.clone();
            detail_rows.push(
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
                                            .small()
                                            .design_quiet(cx)
                                            .design_label(tr("group.hint.agent.invite"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.panel(
                                                    mls::MlsPanel::Invites {
                                                        group_id: group.clone(),
                                                    },
                                                    window,
                                                    cx,
                                                );
                                            }))
                                    }))
                                    .child(
                                        Button::new("mls-info-hint-agents")
                                            .small()
                                            .design_quiet(cx)
                                            .design_label(tr("group.hint.agent.open_agents"))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.panel(mls::MlsPanel::Agents, window, cx);
                                            })),
                                    ),
                            )
                    }))
                    .into_any_element(),
            );
        }
        if let Some(reason) = read_only {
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
            detail_rows.push(
                div()
                    .id("mls-info-read-only")
                    .role(Role::Status)
                    .text_size(text_secondary())
                    .text_color(danger)
                    .child(label)
                    .into_any_element(),
            );
        }
        let mut details_content =
            crate::style::grouped_card(cx).id("mls-info-details-card").test_support();
        for (ix, row) in detail_rows.into_iter().enumerate() {
            if ix > 0 {
                details_content = details_content.child(crate::style::row_divider(cx));
            }
            details_content = details_content.child(div().px(space(4.)).py(space(3.)).child(row));
        }

        // Navigation rows only (`Members >`, `Manage agents >`); `Refresh`
        // lives in the drawer header so utility actions never mix with `>` rows.
        let show_member_agents =
            !admin && read_only.is_none() && summary.agents > 0 && has_hosted_agents;
        let entries_card = crate::style::grouped_card(cx)
            .id("mls-info-entries")
            .test_support()
            .p(space(1.))
            .child(
                crate::style::nav_row(
                    "mls-info-members",
                    Some(gpui_kit::assets::IconName::Users),
                    tr("group.info.members_entry"),
                    true,
                    cx,
                )
                .on_click({
                    let group = group.clone();
                    cx.listener(move |this, _, window, cx| {
                        this.panel(mls::MlsPanel::Members { group_id: group.clone() }, window, cx);
                    })
                }),
            )
            .children(show_member_agents.then(|| crate::style::row_divider(cx)))
            .children(show_member_agents.then(|| {
                crate::style::nav_row(
                    "mls-info-agents",
                    Some(gpui_kit::assets::IconName::Bot),
                    tr("group.agent.manage"),
                    true,
                    cx,
                )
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
            }));

        let refresh_button = Button::new("mls-info-refresh")
            .ghost()
            .small()
            .icon(gpui_kit::assets::IconName::RefreshCw)
            .accessibility_label(tr("group.info.refresh"))
            .tooltip(tr("group.info.refresh"))
            .design_disabled(read_only.is_some(), cx)
            .on_click({
                let group = group.clone();
                cx.listener(move |this, _, window, cx| {
                    let now = cx.background_executor().now();
                    let (scope, mutation_gen) = {
                        let handle = this.store.read(cx);
                        let store = handle.store();
                        (
                            (handle.active_account().cloned(), store.mls_epoch()),
                            store.mls_mutation_gen(&group),
                        )
                    };
                    {
                        let mut cache = this.fetches.borrow_mut();
                        cache.sync_scope(scope);
                        cache.invalidate_group(&group);
                        cache.mark_fetched(MlsFetchKind::Info, &group, now, mutation_gen);
                    }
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
            });
        let details_section = v_flex()
            .id("mls-info-section-details")
            .test_support()
            .gap(space(2.))
            .child(
                div()
                    .text_size(text_caption())
                    .font_semibold()
                    .text_color(muted)
                    .child(tr("group.info.section.details")),
            )
            .child(details_content)
            .child(entries_card);

        let admin_section = admin.then(|| {
            let mut controls = crate::style::grouped_card(cx).p(space(1.));
            if let Some((count, more, failed)) = summary.approval.then_some(requests).flatten() {
                let label = match (count, more, failed) {
                    (_, _, true) => Some(tr("group.requests.title")),
                    (_, true, _) => {
                        Some(tr_args("group.requests.entry_more", &[("count", &count.to_string())]))
                    }
                    (0, false, _) => None,
                    (count, false, _) => Some(tr_count("group.requests.entry", count as u64)),
                };
                if let Some(label) = label {
                    let group = group.clone();
                    controls = controls.child(
                        crate::style::nav_row(
                            "mls-info-requests",
                            Some(gpui_kit::assets::IconName::UserPlus),
                            label,
                            true,
                            cx,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.panel(
                                    mls::MlsPanel::Requests { group_id: group.clone() },
                                    window,
                                    cx,
                                );
                            },
                        )),
                    );
                    controls = controls.child(crate::style::row_divider(cx));
                }
            }
            controls = controls.child(
                crate::style::nav_row(
                    "mls-info-settings",
                    Some(gpui_kit::assets::IconName::Settings),
                    tr("group.settings.entry"),
                    true,
                    cx,
                )
                .on_click({
                    let group = group.clone();
                    cx.listener(move |this, _, window, cx| {
                        this.panel(mls::MlsPanel::Settings { group_id: group.clone() }, window, cx);
                    })
                }),
            );
            if read_only.is_none() {
                controls = controls
                    .child(crate::style::row_divider(cx))
                    .child(
                        crate::style::nav_row(
                            "mls-info-invites",
                            Some(gpui_kit::assets::IconName::Link),
                            tr("group.invite.list"),
                            true,
                            cx,
                        )
                        .on_click({
                            let group = group.clone();
                            cx.listener(move |this, _, window, cx| {
                                this.panel(
                                    mls::MlsPanel::Invites { group_id: group.clone() },
                                    window,
                                    cx,
                                );
                            })
                        }),
                    )
                    .child(crate::style::row_divider(cx))
                    .child(
                        crate::style::nav_row(
                            "mls-info-bans",
                            Some(gpui_kit::assets::IconName::Ban),
                            tr("group.bans.title"),
                            true,
                            cx,
                        )
                        .on_click({
                            let group = group.clone();
                            cx.listener(move |this, _, window, cx| {
                                this.panel(
                                    mls::MlsPanel::Bans { group_id: group.clone() },
                                    window,
                                    cx,
                                );
                            })
                        }),
                    )
                    .child(crate::style::row_divider(cx))
                    .child(
                        crate::style::nav_row(
                            "mls-info-agents",
                            Some(gpui_kit::assets::IconName::Bot),
                            tr("group.agent.manage"),
                            true,
                            cx,
                        )
                        .on_click({
                            let group = group.clone();
                            cx.listener(move |this, _, window, cx| {
                                this.panel(
                                    mls::MlsPanel::AgentGroup { group_id: group.clone() },
                                    window,
                                    cx,
                                );
                            })
                        }),
                    );
            }
            v_flex()
                .id("mls-info-section-admin")
                .test_support()
                .gap(space(2.))
                .child(
                    div()
                        .text_size(text_caption())
                        .font_semibold()
                        .text_color(muted)
                        .child(tr("group.info.section.admin")),
                )
                .child(controls)
        });

        let danger_section = v_flex()
            .id("mls-info-section-danger")
            .test_support()
            .gap(space(2.))
            .child(
                div()
                    .text_size(text_caption())
                    .font_semibold()
                    .text_color(danger)
                    .child(tr("group.info.section.danger")),
            )
            .child(
                crate::style::grouped_card(cx)
                    .gap(space(2.))
                    .p(space(3.))
                    .border_color(danger.opacity(0.22))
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
                            .w_full()
                            .gap(space(2.))
                            .child(
                                Button::new("mls-info-leave")
                                    .flex_1()
                                    .small()
                                    .design_danger_quiet(cx)
                                    .design_label(tr("group.info.leave"))
                                    .design_disabled(read_only.is_some() || leaving, cx)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let panel = if owner {
                                            mls::MlsPanel::OwnerLeaveChoice {
                                                group_id: group_for.clone(),
                                            }
                                        } else {
                                            mls::MlsPanel::ConfirmLeave {
                                                group_id: group_for.clone(),
                                            }
                                        };
                                        this.panel(panel, window, cx);
                                    })),
                            )
                            .children((owner && read_only.is_none()).then(|| {
                                Button::new("mls-info-dissolve")
                                    .flex_1()
                                    .small()
                                    .design_danger(cx)
                                    .design_label(tr("group.dissolve.action"))
                                    .on_click({
                                        let group = group.clone();
                                        cx.listener(move |this, _, window, cx| {
                                            this.panel(
                                                mls::MlsPanel::ConfirmDissolve {
                                                    group_id: group.clone(),
                                                },
                                                window,
                                                cx,
                                            );
                                        })
                                    })
                            })),
                    ),
            );
        let body = v_flex()
            .id("mls-info-body")
            .test_support()
            .gap(space(4.))
            .child(hero_card)
            .child(details_section)
            .children(admin_section)
            .child(danger_section);
        crate::modal::InspectorDrawer::new("mls-info", title, &self.focus, move |_, cx| {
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
        .header_action(refresh_button)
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
    can_go_back: bool,
}

impl EventEmitter<InspectorNav> for MlsHostNotice {}

impl MlsHostNotice {
    /// A closed notice.
    pub fn new(store: Entity<StoreHandle>, cx: &mut Context<Self>) -> Self {
        Self { store, group: None, focus: cx.focus_handle(), can_go_back: false }
    }

    /// Sets whether the drawer header displays a Back button.
    pub fn set_can_go_back(&mut self, can_go_back: bool) {
        self.can_go_back = can_go_back;
    }

    /// Moves keyboard focus into the inspector drawer.
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus, cx);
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
        let this_close = cx.weak_entity();
        let this_back = cx.weak_entity();
        let can_go_back = self.can_go_back;
        let ok = Button::new("mls-host-notice-ok")
            .design_primary(cx)
            .design_label(tr("common.close"))
            .on_click(cx.listener(move |this, _, _, cx| {
                if can_go_back {
                    cx.emit(InspectorNav::Back);
                } else {
                    this.close(cx);
                    cx.emit(InspectorNav::Close);
                }
            }));
        crate::modal::InspectorDrawer::new(
            "mls-host-notice",
            tr("group.notice.host_ip.title"),
            &self.focus,
            move |_, cx| {
                this_close
                    .update(cx, |notice, cx| {
                        notice.close(cx);
                        cx.emit(InspectorNav::Close);
                    })
                    .ok();
            },
        )
        .when_back(self.can_go_back, move |_, cx| {
            this_back.update(cx, |_, cx| cx.emit(InspectorNav::Back)).ok();
        })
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
