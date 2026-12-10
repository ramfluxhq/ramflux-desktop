// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Pieces the ceremony screens (creation and recovery) share: a message
//! node a screen reader and the tests can read, the warning block, muted
//! text, the focus ring and the countdown clock.

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, ThemeStyled as _};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, IntoElement, ParentElement, Role, SharedString, Styled, Window, div,
};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::{design_px, space, text_secondary};

use crate::i18n::tr;

/// A node that announces `text` with `role`, which `child` shows. A `div`
/// with no role is not in the accessibility tree and the alert's own text
/// is not exposed, so this node carries the message.
pub(super) fn announced(
    id: &'static str,
    role: Role,
    text: SharedString,
    child: impl IntoElement,
) -> AnyElement {
    div().id(id).role(role).aria_label(text).test_support().child(child).into_any_element()
}

pub(super) fn warning(id: &'static str, key: &str) -> AnyElement {
    let text = tr(key);
    announced(
        id,
        Role::Status,
        text.clone(),
        Alert::warning(SharedString::from(format!("{id}-alert")), text).small(),
    )
}

/// A refusal the user can try again on the same form: one line in the error
/// colour with the alert icon before it, no container and no tint. A
/// countdown is announced once: while `announced` the line is a timer (not
/// a live region), so its changing text is read when a user moves to it but
/// not spoken again on each tick.
pub(crate) fn status_line(
    id: &'static str,
    text: SharedString,
    announced: bool,
    cx: &App,
) -> AnyElement {
    status_line_body(text.clone(), cx)
        .id(id)
        .role(if announced { Role::Timer } else { Role::Status })
        .aria_label(text)
        .test_support()
        .into_any_element()
}

/// The icon and text of a status line, for a node that carries its own id,
/// role and name.
pub(crate) fn status_line_body(text: SharedString, cx: &App) -> gpui_kit::Div {
    let danger = cx.theme().danger;
    h_flex()
        .w_full()
        .items_start()
        .gap(space(1.5))
        .text_size(text_secondary())
        .text_color(danger)
        .child(
            Icon::new(IconName::CircleAlert)
                .flex_none()
                .size(design_px(16.0))
                .mt(design_px(2.0))
                .text_color(danger),
        )
        .child(div().flex_1().min_w_0().child(text))
}

pub(super) fn muted(text: SharedString, cx: &App) -> AnyElement {
    div()
        .text_size(text_secondary())
        .text_color(cx.theme().muted_foreground)
        .child(text)
        .into_any_element()
}

/// Draws the framework's focus ring around `element` while `focused`.
pub(super) fn ringed<E: Styled + ParentElement>(
    element: E,
    focused: bool,
    window: &Window,
    cx: &App,
) -> E {
    if focused { element.focus_ring_style(window, cx) } else { element }
}

pub(super) fn clock(remaining_ms: u64) -> String {
    let seconds = remaining_ms.div_ceil(1_000);
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// The short form of an account id for the one line where two accounts can
/// share a name (the account picker and the remove dialog): the first eight
/// characters after the type prefix, in two groups of four.
pub(super) fn short_id(id: &str) -> String {
    let tail = id.split_once('-').map_or(id, |(_, rest)| rest);
    let head: Vec<char> = tail.chars().filter(|c| !c.is_whitespace()).take(8).collect();
    let (first, second) = head.split_at(head.len().min(4));
    let first: String = first.iter().collect();
    let second: String = second.iter().collect();
    if second.is_empty() { first } else { format!("{first} {second}") }
}
