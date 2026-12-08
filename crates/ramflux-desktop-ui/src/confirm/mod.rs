// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The inline confirm strip for high-risk intents (rule B4).
//!
//! The strip sits inline (above the composer, under the entry node card, at
//! the foot of settings); it is never a modal dialog. It owns only the
//! decision: the pending intent stays with the intent root, which re-submits
//! it with the human's confirmation when the strip reports
//! [`ConfirmEvent::Confirmed`]. The host draws the facts, then Cancel first
//! and Confirm beside it. One click on Confirm, or one press of Enter or
//! Space while it has the focus, confirms; Cancel or Escape dismisses.
//!
//! A destructive request (high or critical risk), or one that grants
//! authority (an approval, a role or member change, a program install,
//! trust in a node), opens with the focus on Cancel, so Tab (or the pointer)
//! has to reach Confirm; other requests open on Confirm. A key only
//! activates either button after a fresh key-down inside the open strip: the
//! key that opened it, held down or repeating, never confirms or cancels it.

use crate::actions::{CONFIRM_CONTEXT, CancelConfirmation};
use crate::i18n::{tr, tr_args};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, ThemeStyled as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, ClickEvent, Context, EventEmitter, FocusHandle, Focusable, IntoElement, KeyDownEvent,
    Render, Role, Window, div,
};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, h_flex};
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary};

mod request;

pub use request::ConfirmRequest;

/// Reported to the owner of the strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmEvent {
    /// The human pressed Confirm; the owner submits the confirmed intent.
    Confirmed,
    /// The user cancelled; the owner discards the intent.
    Cancelled,
}

/// The confirm strip.
pub struct ConfirmStrip {
    request: Option<ConfirmRequest>,
    /// Tracked by the Confirm button.
    focus_handle: FocusHandle,
    /// Tracked by the Cancel button.
    cancel_focus: FocusHandle,
    /// Whether Enter or Space went down fresh (not a repeat) since the
    /// strip opened; keyboard clicks count only after one.
    fresh_key: bool,
}

impl EventEmitter<ConfirmEvent> for ConfirmStrip {}

impl Focusable for ConfirmStrip {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ConfirmStrip {
    /// A closed strip.
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            request: None,
            focus_handle: cx.focus_handle().tab_stop(true),
            cancel_focus: cx.focus_handle().tab_stop(true),
            fresh_key: false,
        }
    }

    /// Shows `request` and moves keyboard focus into the strip: to Cancel
    /// for a destructive request or one that grants authority, to Confirm
    /// otherwise.
    pub fn open(&mut self, request: ConfirmRequest, window: &mut Window, cx: &mut Context<Self>) {
        let target = if request.focuses_cancel() { &self.cancel_focus } else { &self.focus_handle };
        window.focus(target, cx);
        self.request = Some(request);
        self.fresh_key = false;
        cx.notify();
    }

    /// Hides the strip without emitting anything.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.request = None;
        cx.notify();
    }

    /// Whether a request is showing.
    pub fn is_open(&self) -> bool {
        self.request.is_some()
    }

    /// The showing request.
    pub fn request(&self) -> Option<&ConfirmRequest> {
        self.request.as_ref()
    }

    /// Whether a click may act: a pointer click always, a keyboard click
    /// only after a fresh key-down inside the open strip.
    fn accepts(&self, event: &ClickEvent) -> bool {
        !event.is_keyboard() || self.fresh_key
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, _: &mut Context<Self>) {
        if matches!(event.keystroke.key.as_str(), "enter" | "space") && !event.is_held {
            self.fresh_key = true;
        }
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        if self.request.as_ref().is_some_and(|request| !request.is_confirmable()) {
            return;
        }
        if self.request.take().is_some() {
            cx.emit(ConfirmEvent::Confirmed);
            cx.notify();
        }
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.request.take().is_some() {
            cx.emit(ConfirmEvent::Cancelled);
            cx.notify();
        }
    }

    fn on_cancel_action(&mut self, _: &CancelConfirmation, _: &mut Window, cx: &mut Context<Self>) {
        if self.request.is_some() {
            self.cancel(cx);
        } else {
            cx.propagate();
        }
    }
}

impl Render for ConfirmStrip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(request) = self.request.clone() else {
            return div().id("confirm-strip").into_any_element();
        };
        // The design's button roles: a destructive confirm is red, any other
        // is the primary button; Cancel is always the secondary one on its
        // left. No risk badge: the sentence carries the weight.
        let palette = ramflux_desktop_navigation::palette(cx);
        let destructive = request.is_destructive();
        let accent = if destructive { palette.danger } else { palette.text };
        let (accept_fill, accept_label) = if destructive {
            (palette.danger, palette.on_danger)
        } else {
            (palette.primary, palette.on_primary)
        };
        let confirm_label = request.accept_label();
        let announce = tr_args("confirm.announce", &[("summary", &request.spoken())]);
        let confirmable = request.is_confirmable();
        let focused = self.focus_handle.is_focused(window);
        let cancel_focused = self.cancel_focus.is_focused(window);
        let cancel_label = request.dismiss_label();
        h_flex()
            .id("confirm-strip")
            .role(Role::Alert)
            .aria_label(announce)
            .test_support()
            .key_context(CONFIRM_CONTEXT)
            .on_action(cx.listener(Self::on_cancel_action))
            .on_key_down(cx.listener(Self::on_key_down))
            .flex_shrink_0()
            .mx(space(3.))
            .mt(space(2.))
            .gap(space(3.))
            .px(space(3.))
            .py(space(2.))
            .border_1()
            .border_color(accent)
            .rounded(cx.theme().radius_lg)
            .bg(cx.theme().group_box)
            .child(if destructive {
                Icon::new(IconName::TriangleAlert).text_color(accent)
            } else {
                Icon::new(IconName::Info).text_color(cx.theme().muted_foreground)
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(space(1.))
                    .child(
                        div()
                            .text_size(text_secondary())
                            .text_color(cx.theme().foreground)
                            .child(request.summary().clone()),
                    )
                    // The agent's words: one quoted line in a block of its
                    // own (a rule on its leading edge, the agent's text in
                    // italics), never in a sentence or a label of ours.
                    .when_some(request.quote().cloned(), |col, quote| {
                        col.child(
                            h_flex()
                                .id("confirm-quote")
                                .test_support()
                                .aria_label(tr_args(
                                    "confirm.agent_words_spoken",
                                    &[("words", &quote)],
                                ))
                                .gap(space(2.))
                                .pad_start(space(2.))
                                .border_start_1()
                                .border_color(cx.theme().border)
                                .min_w_0()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(text_caption())
                                        .text_color(cx.theme().muted_foreground)
                                        .child(tr("confirm.agent_words")),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .italic()
                                        .text_size(text_secondary())
                                        .text_color(cx.theme().foreground)
                                        .child(tr_args(
                                            "confirm.agent_quote",
                                            &[("words", &quote)],
                                        )),
                                ),
                        )
                    })
                    .when_some(request.detail().cloned(), |col, detail| {
                        col.child(
                            div()
                                .id("confirm-detail")
                                .test_support()
                                .text_size(text_caption())
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_color(cx.theme().muted_foreground)
                                .child(detail),
                        )
                    })
                    .when_some(request.proposed_by().cloned(), |col, agent| {
                        col.child(
                            h_flex().gap(space(2.)).text_size(text_caption()).child(
                                div().text_color(cx.theme().muted_foreground).child(tr_args(
                                    "confirm.proposed_by_agent",
                                    &[("agent", &agent)],
                                )),
                            ),
                        )
                    }),
            )
            .child(
                div()
                    .id("confirm-cancel")
                    .role(Role::Button)
                    .aria_label(cancel_label.clone())
                    .test_support()
                    .track_focus(&self.cancel_focus)
                    .h_8()
                    .px(space(3.))
                    .flex()
                    .items_center()
                    .gap(space(1.))
                    .border_1()
                    .border_color(palette.text)
                    .bg(palette.surface_white)
                    .rounded(cx.theme().radius)
                    .text_size(text_secondary())
                    .text_color(palette.text)
                    .cursor_pointer()
                    .when(cancel_focused, |control| control.focus_ring_style(window, cx))
                    .child(Icon::new(IconName::Close))
                    .child(cancel_label)
                    .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                        if this.accepts(event) {
                            this.cancel(cx);
                        }
                    })),
            )
            .child(
                div()
                    .id("confirm-accept")
                    .role(Role::Button)
                    .aria_label(tr_args("confirm.accept_named", &[("summary", &request.spoken())]))
                    .aria_description(tr("confirm.keys"))
                    .aria_keyshortcuts("Enter")
                    .test_support()
                    .track_focus(&self.focus_handle)
                    .h_8()
                    .px(space(3.))
                    .flex()
                    .items_center()
                    .rounded(cx.theme().radius)
                    .bg(accept_fill)
                    .text_size(text_secondary())
                    .text_color(accept_label)
                    .when(!confirmable, |control| control.opacity(0.4))
                    .when(confirmable, |control| control.cursor_pointer())
                    .when(focused, |control| control.focus_ring_style(window, cx))
                    .child(confirm_label)
                    // A click, or Enter or Space pressed fresh and released
                    // while the button has the focus (GPUI's keyboard click).
                    .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                        if this.accepts(event) {
                            this.confirm(cx);
                        }
                    })),
            )
            .into_any_element()
    }
}
