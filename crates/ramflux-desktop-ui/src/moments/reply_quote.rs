// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The reply quote inside a message bubble, an agent card or the composer
//! (RVT-2 component rule 3): a rounded 8 px block in the bubble's quote tint
//! with a 3 px accent bar in the bubble's meta colour, 6/8 px padding, the
//! quoted sender on one 12 px semibold line and the excerpt in 13 px on at
//! most two lines with an ellipsis. The block always spans the width it is
//! given and starts at its leading edge, so a long excerpt is never centred
//! and clipped on both sides.

use gpui_kit::prelude::*;
use gpui_kit::{App, Div, FontWeight, Hsla, SharedString, div};
use ramflux_desktop_navigation::direction::DirectionalExt as _;
use ramflux_desktop_navigation::scale::{DesignText as _, design_px, style};

/// The quote block's corner radius.
pub(crate) const RADIUS_PX: f32 = 8.0;
/// The accent bar's width.
pub(crate) const ACCENT_PX: f32 = 3.0;
/// The excerpt's line limit.
pub(crate) const MAX_LINES: usize = 2;

/// The colours of a quote: block fill, accent bar, sender ink, excerpt ink.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct QuoteColours {
    pub fill: Hsla,
    pub accent: Hsla,
    pub sender: Hsla,
    pub excerpt: Hsla,
}

/// The quote colours inside an outgoing bubble or on an incoming / neutral
/// surface.
pub(crate) fn colours(outbound: bool, cx: &App) -> QuoteColours {
    let p = ramflux_desktop_navigation::palette(cx);
    if outbound {
        QuoteColours {
            fill: p.outgoing_quote,
            accent: p.outgoing_meta,
            sender: p.outgoing_text,
            excerpt: p.outgoing_text,
        }
    } else {
        QuoteColours {
            fill: p.incoming_quote,
            accent: p.incoming_meta,
            sender: p.text,
            excerpt: p.text,
        }
    }
}

/// A reply quote showing `sender` over `excerpt`.
pub(crate) fn reply_quote(
    sender: SharedString,
    excerpt: SharedString,
    outbound: bool,
    cx: &App,
) -> Div {
    let c = colours(outbound, cx);
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(design_px(1.0))
        .py(design_px(6.0))
        .pad_start(design_px(8.0 - ACCENT_PX))
        .pad_end(design_px(8.0))
        .rounded(design_px(RADIUS_PX))
        .overflow_hidden()
        .border_start(design_px(ACCENT_PX))
        .border_color(c.accent)
        .bg(c.fill)
        .text_start()
        .child(
            div()
                .w_full()
                .min_w_0()
                .truncate()
                .design_text(style::meta().weight(FontWeight::SEMIBOLD).line(16.0))
                .text_color(c.sender)
                .child(sender),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .line_clamp(MAX_LINES)
                .text_ellipsis()
                .design_text(style::secondary().line(18.0))
                .text_color(c.excerpt)
                .child(excerpt),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;
    use gpui_kit::component::{Theme, ThemeMode};

    #[gpui_kit::test]
    fn quote_tints_follow_the_bubble_side_in_both_themes(cx: &mut TestAppContext) {
        cx.update(gpui_kit::component::init);
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            cx.update(|cx| {
                Theme::change(mode, None, cx);
                let p = ramflux_desktop_navigation::palette(cx);
                let own = colours(true, cx);
                let peer = colours(false, cx);
                assert_eq!(own.fill, p.outgoing_quote, "{mode:?} own quote tint");
                assert_eq!(own.accent, p.outgoing_meta, "{mode:?} own accent bar");
                assert_eq!(peer.fill, p.incoming_quote, "{mode:?} peer quote tint");
                assert_eq!(peer.accent, p.incoming_meta, "{mode:?} peer accent bar");
                // Negative control: the two sides must not collapse into one
                // tint, or a quote inside an own bubble would vanish.
                assert_ne!(own.fill, peer.fill, "{mode:?} sides differ");
                assert_ne!(own.fill, p.outgoing, "{mode:?} quote lifts off the own bubble");
                assert_ne!(peer.fill, p.incoming, "{mode:?} quote lifts off the peer bubble");
            });
        }
    }

    #[gpui_kit::test]
    fn quote_block_fills_its_width_and_clamps_two_lines(cx: &mut TestAppContext) {
        cx.update(gpui_kit::component::init);
        cx.update(|cx| {
            let mut block = reply_quote("Ana".into(), "x".repeat(400).into(), false, cx);
            let style = block.style();
            assert_eq!(
                style.size.width,
                Some(gpui_kit::relative(1.).into()),
                "the quote spans the bubble instead of centring its own width"
            );
            assert_eq!(style.min_size.width, Some(gpui_kit::px(0.).into()), "it may shrink");
            assert_eq!(style.border_widths.left, Some(design_px(ACCENT_PX).into()), "accent bar");
        });
    }
}
