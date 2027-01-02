// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The Profile panel (the former contacts dock, as the conversation header
//! offers it): about the peer of the open conversation only. It shows that
//! contact's row (safety state, Verify, Message, the actions menu) and, at
//! the bottom, a collapsed "Technical details" disclosure that holds the
//! evidence of the conversation (franking, group epoch, home node). Add
//! contact, the account's own card, requests, the auto-accept setting,
//! invitations and the blocked list live in the Contacts section.

use crate::style::DesignButton as _;
use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, StyledExt as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, Entity, IntoElement, Render, Subscription, Window, div};
use ramflux_desktop_core::mls_group::{self as mls, MlsPanel};
use ramflux_desktop_core::{ContextId, ContextKind, ParticipantId, Scope, UiEventKind, selectors};
use ramflux_desktop_navigation::direction::{forward_icon, h_flex};
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary};

use super::contacts::ContactsDock;
use super::empty_line;
use super::evidence::EvidenceDock;
use crate::app::{StoreEvent, StoreHandle};
use crate::bubble::EventSink;
use crate::i18n::{self, tr, tr_count};
use crate::workspace::mls_group::{group_initial, group_name};

/// The Profile panel content.
pub struct ProfileDock {
    store: Entity<StoreHandle>,
    contacts: Entity<ContactsDock>,
    evidence: Entity<EvidenceDock>,
    sink: EventSink,
    context_id: Option<ContextId>,
    technical_open: bool,
    _subscriptions: Vec<Subscription>,
}

impl ProfileDock {
    /// A panel over `store`, drawing direct peers through `contacts`, MLS group
    /// summaries directly, and technical details through `evidence`.
    pub fn new(
        store: Entity<StoreHandle>,
        contacts: Entity<ContactsDock>,
        evidence: Entity<EvidenceDock>,
        sink: EventSink,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscription = cx.subscribe(&store, |_, _, event: &StoreEvent, cx| {
            if let StoreEvent::Changed(changes) = event
                && (changes.touches_docks()
                    || !changes.domain().mls.is_empty()
                    || changes.domain().avatars)
            {
                cx.notify();
            }
        });
        // The contact's row follows its dock (a dialog, a state change).
        let followed = cx.observe(&contacts, |_, _, cx| cx.notify());
        Self {
            store,
            contacts,
            evidence,
            sink: sink.scoped(Scope::Panel("dock-profile".to_owned())),
            context_id: None,
            technical_open: false,
            _subscriptions: vec![subscription, followed],
        }
    }

    /// Shows the profile of `context_id`.
    pub fn set_context(&mut self, context_id: Option<ContextId>, cx: &mut Context<Self>) {
        if self.context_id != context_id {
            self.context_id = context_id;
            cx.notify();
        }
    }

    /// The peer of the open direct conversation: the participant who is not
    /// this account.
    fn peer(&self, cx: &Context<Self>) -> Option<ParticipantId> {
        let store = self.store.read(cx).store();
        let context = self.context_id.as_ref().and_then(|id| store.context(id))?;
        if context.kind != ContextKind::Direct {
            return None;
        }
        let me = selectors::self_participant(store);
        selectors::participants(store, &context.id)
            .into_iter()
            .find(|p| Some(&p.id) != me.as_ref())
            .map(|p| p.id.clone())
    }

    /// Whether the currently open conversation is the account's built-in Notepad.
    fn is_notepad(&self, cx: &Context<Self>) -> bool {
        let store = self.store.read(cx).store();
        self.context_id.as_ref().is_some_and(|id| {
            ramflux_desktop_core::is_notepad_id(id)
                || store.context(id).is_some_and(ramflux_desktop_core::Context::is_notepad)
        })
    }

    fn notepad_section(&self, cx: &Context<Self>) -> AnyElement {
        let palette = ramflux_desktop_navigation::palette(cx);
        let muted = cx.theme().muted_foreground;
        v_flex()
            .id("dock-profile-notepad")
            .test_support()
            .p(space(3.))
            .gap(space(3.))
            .child(
                v_flex()
                    .gap(space(3.))
                    .p(space(3.))
                    .rounded(gpui_kit::rems(palette.radius_card / 15.0))
                    .border_1()
                    .border_color(palette.line)
                    .bg(palette.surface)
                    .child(
                        h_flex()
                            .gap(space(3.))
                            .items_center()
                            .child(
                                div()
                                    .id("dock-profile-notepad-icon")
                                    .test_support()
                                    .flex_none()
                                    .child(crate::assets::notepad_badge(48.0, 24.0, cx)),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(space(1.))
                                    .child(
                                        div()
                                            .id("dock-profile-notepad-title")
                                            .test_support()
                                            .truncate()
                                            .text_size(gpui_kit::rems(
                                                palette.size_subheading / 15.0,
                                            ))
                                            .font_semibold()
                                            .child(tr("notepad.title")),
                                    )
                                    .child(
                                        div()
                                            .id("dock-profile-notepad-subtitle")
                                            .test_support()
                                            .text_size(text_secondary())
                                            .text_color(muted)
                                            .child(tr("notepad.subtitle")),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .text_size(text_caption())
                            .text_color(muted)
                            .child(tr("notepad.empty_body")),
                    ),
            )
            .into_any_element()
    }

    /// The MLS group id of the open MLS group conversation, if any.
    fn mls_group_id(&self, cx: &Context<Self>) -> Option<String> {
        let store = self.store.read(cx).store();
        let context = self.context_id.as_ref().and_then(|id| store.context(id))?;
        if context.kind != ContextKind::MlsGroup {
            return None;
        }
        mls::group_of(&context.id).map(str::to_owned)
    }

    fn mls_group_section(&self, group_id: &str, cx: &Context<Self>) -> Option<AnyElement> {
        let store = self.store.read(cx).store();
        let summary = store.mls_group(group_id)?;
        let avatar_path = store.mls_avatar_path(group_id);
        let palette = ramflux_desktop_navigation::palette(cx);
        let muted = cx.theme().muted_foreground;
        let facts = i18n::join_all(&{
            let mut list =
                vec![tr_count("group.info.members", u64::from(summary.members)).to_string()];
            if summary.agents > 0 {
                list.push(tr_count("group.info.agents", u64::from(summary.agents)).to_string());
            }
            list
        });
        let approval =
            tr(if summary.approval { "group.info.approval_on" } else { "group.info.approval_off" });
        let info_group = group_id.to_owned();
        let info_sink = self.sink.clone();
        let members_group = group_id.to_owned();
        let members_sink = self.sink.clone();
        Some(
            v_flex()
                .id("dock-profile-mls-group")
                .test_support()
                .p(space(3.))
                .gap(space(3.))
                .child(
                    v_flex()
                        .gap(space(3.))
                        .p(space(3.))
                        .rounded(gpui_kit::rems(palette.radius_card / 15.0))
                        .border_1()
                        .border_color(palette.line)
                        .bg(palette.surface)
                        .child(
                            h_flex()
                                .gap(space(3.))
                                .items_center()
                                .child(
                                    div()
                                        .id("dock-profile-mls-avatar")
                                        .test_support()
                                        .flex_none()
                                        .child(crate::avatar::avatar_sized_with_image(
                                            group_initial(&summary.name),
                                            ramflux_desktop_navigation::generated::catalog::AvatarKind::Group,
                                            avatar_path,
                                            48.0,
                                            palette,
                                        )),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(space(1.))
                                        .child(
                                            div()
                                                .id("dock-profile-mls-name")
                                                .test_support()
                                                .truncate()
                                                .text_size(gpui_kit::rems(
                                                    palette.size_subheading / 15.0,
                                                ))
                                                .font_semibold()
                                                .child(group_name(&summary.name)),
                                        )
                                        .child(
                                            div()
                                                .id("dock-profile-mls-members")
                                                .test_support()
                                                .text_size(text_secondary())
                                                .text_color(muted)
                                                .child(facts),
                                        ),
                                ),
                        )
                        .child(div().text_size(text_caption()).text_color(muted).child(approval))
                        .child(
                            h_flex()
                                .gap(space(2.))
                                .flex_wrap()
                                .child(
                                    Button::new("dock-profile-mls-open-info")
                                        .small()
                                        .design_primary(cx)
                                        .icon(IconName::Info)
                                        .design_label(tr("group.info.title"))
                                        .on_click(move |_, window, cx| {
                                            info_sink.emit(
                                                UiEventKind::MlsPanelRequested {
                                                    panel: MlsPanel::Info {
                                                        group_id: info_group.clone(),
                                                    },
                                                },
                                                window,
                                                cx,
                                            );
                                        }),
                                )
                                .child(
                                    Button::new("dock-profile-mls-open-members")
                                        .small()
                                        .design_secondary(cx)
                                        .icon(IconName::Users)
                                        .design_label(tr("group.info.members_entry"))
                                        .on_click(move |_, window, cx| {
                                            members_sink.emit(
                                                UiEventKind::MlsPanelRequested {
                                                    panel: MlsPanel::Members {
                                                        group_id: members_group.clone(),
                                                    },
                                                },
                                                window,
                                                cx,
                                            );
                                        }),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}

impl Render for ProfileDock {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = if self.is_notepad(cx) {
            Some(self.notepad_section(cx))
        } else if let Some(peer) = self.peer(cx) {
            self.contacts.update(cx, |dock, cx| dock.peer_section(&peer, cx))
        } else if let Some(group_id) = self.mls_group_id(cx) {
            self.mls_group_section(&group_id, cx)
        } else {
            None
        };
        let open = self.technical_open;
        let body = v_flex().id("dock-profile").test_support().size_full().overflow_y_scroll();
        let Some(row) = content else {
            return body.child(empty_line("dock.profile.none", cx));
        };
        body.child(row).child(
            v_flex()
                .id("profile-technical")
                .test_support()
                .px(space(3.))
                .pt(space(3.))
                .gap(space(2.))
                .child(
                    h_flex().child(
                        Button::new("profile-technical-toggle")
                            .ghost()
                            .small()
                            .icon(if open {
                                gpui_kit::component::IconName::ChevronDown
                            } else {
                                forward_icon()
                            })
                            .label(tr("node.details"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.technical_open = !this.technical_open;
                                cx.notify();
                            })),
                    ),
                )
                .when(open, |column| column.child(div().child(self.evidence.clone()))),
        )
    }
}
