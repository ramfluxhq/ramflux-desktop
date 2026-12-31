// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The design's message bubble (`RF / Bubble / Peer`, `Own`, `Group` on
//! board 00B; boards 02 and H04).
//!
//! A bubble is its content on the incoming (`rf-incoming`, `rf-text`) or
//! outgoing (`rf-outgoing`, `rf-outgoing-text`) fill, 8 px above and below
//! and 12 px either side, at the bubble radius (`rf-radius-bubble`). One
//! line of message text (15 px on its 24 px line) makes a 40 px bubble.
//! The content arranges sender, body and time; the shell adds nothing else
//! (the generated catalog bubble it replaces put empty quote, attachment
//! and footer slots around the content, each with its 4 px gap, so every
//! bubble was 12 px taller than the boards).

use gpui_kit::prelude::*;
use gpui_kit::{App, Div, ElementId, Stateful, div};
use ramflux_desktop_navigation::direction::DirectionalExt as _;
use ramflux_desktop_navigation::scale::{DesignText as _, design_px, space, style};

/// Whose message a bubble holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BubbleKind {
    /// Someone else's message.
    Peer,
    /// The account's own message.
    Own,
    /// A peer message joined to the one above it (same author, minutes
    /// apart): no sender line.
    Joined,
}

/// How a bubble connects to adjacent messages from the same speaker within the
/// turn-grouping window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BubbleJoin {
    /// Same speaker immediately precedes this bubble.
    pub prev: bool,
    /// Same speaker immediately follows this bubble.
    pub next: bool,
}

/// The bubble's inset above and below its content.
const INSET_PX: f32 = 8.0;

/// A message bubble around `content`.
pub fn message_shell(
    id: impl Into<ElementId>,
    kind: BubbleKind,
    content: impl IntoElement,
    cx: &App,
) -> Stateful<Div> {
    message_shell_grouped(
        id,
        kind,
        BubbleJoin { prev: kind == BubbleKind::Joined, next: false },
        content,
        cx,
    )
}

/// A message bubble around `content` with speaker-edge joined corners
/// (`radius_bubble_joined`) for consecutive messages in the same turn.
pub fn message_shell_grouped(
    id: impl Into<ElementId>,
    kind: BubbleKind,
    join: BubbleJoin,
    content: impl IntoElement,
    cx: &App,
) -> Stateful<Div> {
    let p = ramflux_desktop_navigation::palette(cx);
    let (fill, ink) = match kind {
        BubbleKind::Own => (p.outgoing, p.outgoing_text),
        BubbleKind::Peer | BubbleKind::Joined => (p.incoming, p.text),
    };
    let full = design_px(p.radius_bubble);
    let tight = design_px(p.radius_bubble_joined);
    let (top_start, bottom_start, top_end, bottom_end) = match kind {
        BubbleKind::Own => {
            (full, full, if join.prev { tight } else { full }, if join.next { tight } else { full })
        }
        BubbleKind::Peer | BubbleKind::Joined => {
            (if join.prev { tight } else { full }, if join.next { tight } else { full }, full, full)
        }
    };
    div()
        .id(id)
        .flex()
        .flex_col()
        .min_w_0()
        .py(design_px(INSET_PX))
        .px(space(3.))
        .rounded_top_start(top_start)
        .rounded_bottom_start(bottom_start)
        .rounded_top_end(top_end)
        .rounded_bottom_end(bottom_end)
        .bg(fill)
        .text_color(ink)
        .child(content)
}

/// A chromeless transparent container for sticker messages (`STICKER-MEDIA-SPEC-01`):
/// omits the opaque bubble fill and corner clipping while preserving alignment
/// and interactive chrome (hover menu, context menu, focus ring).
pub fn chromeless_message_shell(
    id: impl Into<ElementId>,
    content: impl IntoElement,
    cx: &App,
) -> Stateful<Div> {
    let p = ramflux_desktop_navigation::palette(cx);
    div()
        .id(id)
        .flex()
        .flex_col()
        .min_w_0()
        .py(design_px(4.0))
        .px(space(1.))
        .text_color(p.text)
        .child(content)
}

/// The author's avatar beside a bubble (boards 00B, 02): 32 px, a circle
/// for a person and a rounded square for an agent, the initial in 13 px
/// semibold.
pub fn message_avatar(initial: gpui_kit::SharedString, agent: bool, cx: &App) -> impl IntoElement {
    let theme = ramflux_desktop_navigation::palette(cx);
    let (fill, ink, radius) = if agent {
        (
            theme.agent_av,
            theme.on_agent_av,
            ramflux_desktop_navigation::row::squircle_radius(AVATAR_PX),
        )
    } else {
        (theme.avatar_person, theme.on_avatar_person, theme.radius_full)
    };
    div()
        .size(design_px(AVATAR_PX))
        .flex()
        .items_center()
        .justify_center()
        .rounded(design_px(radius))
        .bg(fill)
        .text_color(ink)
        .design_text(style::secondary().weight(gpui_kit::FontWeight::SEMIBOLD))
        .child(initial)
}

/// The avatar beside a bubble.
pub const AVATAR_PX: f32 = 32.0;

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;
    use ramflux_desktop_navigation::direction::{LayoutDirection, set_layout_direction};

    #[gpui_kit::test]
    fn joined_bubbles_tighten_only_speaker_side_corners(cx: &mut TestAppContext) {
        set_layout_direction(LayoutDirection::LeftToRight);
        cx.update(gpui_kit::component::init);
        cx.update(|cx| {
            let p = ramflux_desktop_navigation::palette(cx);
            let full = Some(design_px(p.radius_bubble).into());
            let tight = Some(design_px(p.radius_bubble_joined).into());

            // Peer first in a turn: bottom-start tight, others full.
            let mut peer_first = message_shell_grouped(
                "p1",
                BubbleKind::Peer,
                BubbleJoin { prev: false, next: true },
                div(),
                cx,
            );
            assert_eq!(peer_first.style().corner_radii.top_left, full);
            assert_eq!(peer_first.style().corner_radii.bottom_left, tight);
            assert_eq!(peer_first.style().corner_radii.top_right, full);
            assert_eq!(peer_first.style().corner_radii.bottom_right, full);

            // Peer middle in a turn: both start corners tight.
            let mut peer_mid = message_shell_grouped(
                "p2",
                BubbleKind::Joined,
                BubbleJoin { prev: true, next: true },
                div(),
                cx,
            );
            assert_eq!(peer_mid.style().corner_radii.top_left, tight);
            assert_eq!(peer_mid.style().corner_radii.bottom_left, tight);
            assert_eq!(peer_mid.style().corner_radii.top_right, full);
            assert_eq!(peer_mid.style().corner_radii.bottom_right, full);

            // Own middle in a turn: both end corners tight.
            let mut own_mid = message_shell_grouped(
                "o2",
                BubbleKind::Own,
                BubbleJoin { prev: true, next: true },
                div(),
                cx,
            );
            assert_eq!(own_mid.style().corner_radii.top_left, full);
            assert_eq!(own_mid.style().corner_radii.bottom_left, full);
            assert_eq!(own_mid.style().corner_radii.top_right, tight);
            assert_eq!(own_mid.style().corner_radii.bottom_right, tight);

            // Own last in a turn: top-end tight, bottom-end full.
            let mut own_last = message_shell_grouped(
                "o3",
                BubbleKind::Own,
                BubbleJoin { prev: true, next: false },
                div(),
                cx,
            );
            assert_eq!(own_last.style().corner_radii.top_right, tight);
            assert_eq!(own_last.style().corner_radii.bottom_right, full);
        });
    }
}
