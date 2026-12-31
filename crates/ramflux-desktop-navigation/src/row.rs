// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Stateless two-line conversation content; a Kit Button owns row interaction.

use crate::direction::h_flex;
use crate::scale::{DesignText as _, space, style};
use crate::theme;
use gpui_kit::component::{Sizable as _, StyledExt as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{App, FontWeight, IntoElement, SharedString, div, rems};

/// Asset path of the authored Personal Notepad vector SVG icon.
pub const NOTEPAD_ICON_PATH: &str = "icons/notepad.svg";

/// Asset path of the authored conversation Pin vector SVG icon.
pub const PIN_ICON_PATH: &str = "icons/pin.svg";

/// Corner radius of an agent or Notepad squircle, as a share of its edge
/// (RVT-2: people and groups are circles, agents and Notepad squircles).
pub const SQUIRCLE_RATIO: f32 = 0.28;

/// The squircle corner radius for an avatar `size` pixels across.
#[must_use]
pub fn squircle_radius(size: f32) -> f32 {
    size * SQUIRCLE_RATIO
}

/// Whether an avatar of `kind` is drawn as a squircle (otherwise a circle).
#[must_use]
pub fn is_squircle(kind: AvatarKind) -> bool {
    matches!(kind, AvatarKind::Agent | AvatarKind::Notepad)
}

/// Avatar shape is a source identity-kind fact, never a trust assertion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AvatarKind {
    /// Person: circular initials.
    Person,
    /// Group: circular initials (or users glyph when unnamed).
    Group,
    /// Agent: rounded-square initials.
    Agent,
    /// Built-in personal Notepad: rounded-square authored Notepad vector icon.
    Notepad,
}

/// Controlled presentation supplied by the account-scoped host.
#[non_exhaustive]
pub struct Row {
    /// Display title.
    pub title: SharedString,
    /// Current preview or localized unavailable state.
    pub preview: SharedString,
    /// Time if the source supplied it.
    pub time: SharedString,
    /// Unread messages, independent of pending decisions.
    pub unread: u32,
    /// Loaded pending decisions.
    pub attention: usize,
    /// A warning glyph before the counts (a changed contact identity); the
    /// host puts the words in the row's accessibility label.
    pub warning: bool,
    /// Source kind; this does not mean verified.
    pub kind: AvatarKind,
    /// A fixed avatar glyph instead of the title's initial (the strangers
    /// entry shows "?").
    pub glyph: Option<SharedString>,
    /// Whether the row shows its avatar (the component board `List row /
    /// Conversation` draws none; every screen board does).
    pub avatar: bool,
    /// The AI marker after an agent's name (D-8), localized by the host.
    pub marker: Option<SharedString>,
    /// Optional cached local PNG path for the row avatar; falls back to initials.
    pub avatar_path: Option<String>,
    /// Whether this row is the currently open/selected conversation or group.
    pub selected: bool,
    /// Whether this conversation or group is pinned to the top of the list.
    pub pinned: bool,
}

impl Row {
    /// Creates a row with no time, counts or inferred identity facts.
    #[must_use]
    pub fn new(title: SharedString, preview: SharedString) -> Self {
        Self {
            title,
            preview,
            time: SharedString::default(),
            unread: 0,
            attention: 0,
            warning: false,
            kind: AvatarKind::Person,
            glyph: None,
            avatar: true,
            marker: None,
            avatar_path: None,
            selected: false,
            pinned: false,
        }
    }

    /// Composes content only; the host supplies Button, stable ID and callback.
    ///
    /// Geometry follows the design's `List row / Conversation`: a 40 px
    /// avatar, the name in the body size over a secondary-size preview, the
    /// time in the caption size and the unread count in a badge.
    pub fn content(self, cx: &App) -> impl IntoElement {
        let colors = theme::colors(cx);
        let palette = theme::palette(cx);
        let initial = self.glyph.clone().or_else(|| {
            self.title
                .chars()
                .find(|c| !matches!(c, '\u{2068}' | '\u{2069}') && !c.is_whitespace())
                .map(|c| c.to_string().into())
        });
        let (background, foreground) = match self.kind {
            AvatarKind::Person | AvatarKind::Group => (colors.avatar, colors.on_avatar),
            AvatarKind::Agent => (colors.agent, colors.on_agent),
            AvatarKind::Notepad => (palette.surface, palette.text),
        };
        let rem = |px: f32| rems(px / 15.0);
        h_flex()
            .w_full()
            .min_w_0()
            .gap(space(3.))
            .when(self.avatar, |row| {
                let radius = if is_squircle(self.kind) {
                    rem(squircle_radius(crate::geometry::AVATAR))
                } else {
                    rem(palette.radius_full)
                };
                if self.kind == AvatarKind::Notepad {
                    row.child(
                        div()
                            .flex_none()
                            .size(rem(crate::geometry::AVATAR))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(radius)
                            .border_1()
                            .border_color(palette.line_soft)
                            .bg(background)
                            .child(
                                gpui_kit::component::Icon::new(
                                    gpui_kit::assets::IconName::Bookmark,
                                )
                                .size(rem(18.0))
                                .text_color(foreground),
                            ),
                    )
                } else if let Some(path) = self.avatar_path.as_deref().filter(|p| !p.is_empty()) {
                    // The image takes the corner itself: a parent's
                    // `overflow_hidden` clips to a rectangle, which drew
                    // square group photos in a list of circles.
                    row.child(
                        div()
                            .flex_none()
                            .size(rem(crate::geometry::AVATAR))
                            .rounded(radius)
                            .bg(background)
                            .child(
                                gpui_kit::img(std::path::PathBuf::from(path))
                                    .size_full()
                                    .rounded(radius)
                                    .object_fit(gpui_kit::ObjectFit::Cover),
                            ),
                    )
                } else {
                    let placeholder = match (self.kind, initial) {
                        (AvatarKind::Group, None) => {
                            gpui_kit::component::Icon::new(gpui_kit::assets::IconName::Users)
                                .size(rem(20.0))
                                .into_any_element()
                        }
                        (_, Some(text)) => text.into_any_element(),
                        (_, None) => SharedString::from("?").into_any_element(),
                    };
                    row.child(
                        div()
                            .flex_none()
                            .size(rem(crate::geometry::AVATAR))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(radius)
                            .bg(background)
                            .text_color(foreground)
                            .font_semibold()
                            .child(placeholder),
                    )
                }
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .gap(space(2.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .design_text(style::body().weight(
                                        if self.selected || self.unread > 0 {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        },
                                    ))
                                    .text_color(palette.text)
                                    .child(self.title),
                            )
                            .when_some(self.marker, |line, marker| {
                                line.child(marker_chip(marker, cx))
                            })
                            .when(self.pinned, |line| {
                                line.child(
                                    div().flex_none().flex().items_center().justify_center().child(
                                        gpui_kit::svg()
                                            .path(PIN_ICON_PATH)
                                            .size(rem(13.0))
                                            .text_color(palette.secondary),
                                    ),
                                )
                            })
                            .child(
                                div()
                                    .flex_none()
                                    .design_text(if self.unread > 0 {
                                        style::caption().weight(FontWeight::SEMIBOLD)
                                    } else {
                                        style::caption()
                                    })
                                    .text_color(if self.unread > 0 {
                                        palette.accent
                                    } else {
                                        palette.secondary
                                    })
                                    .child(self.time),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap(space(2.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .design_text(style::secondary())
                                    .text_color(if self.unread > 0 {
                                        palette.text.opacity(0.84)
                                    } else if self.selected {
                                        palette.text.opacity(0.76)
                                    } else {
                                        palette.secondary
                                    })
                                    .child(self.preview),
                            )
                            .when(self.warning, |row| {
                                row.child(
                                    gpui_kit::component::Icon::new(
                                        gpui_kit::assets::IconName::TriangleAlert,
                                    )
                                    .xsmall()
                                    .text_color(palette.warning),
                                )
                            })
                            .when(self.attention > 0, |row| {
                                row.child(
                                    div()
                                        .flex_none()
                                        .text_size(rem(palette.size_caption))
                                        .font_bold()
                                        .text_color(palette.text)
                                        .child(format!("! {}", self.attention)),
                                )
                            })
                            .when(self.unread > 0, |row| {
                                row.child(
                                    div()
                                        .flex_none()
                                        .min_w(rem(18.0))
                                        .h(rem(18.0))
                                        .px(rem(5.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(rem(palette.radius_full))
                                        .bg(palette.badge)
                                        .text_color(palette.on_badge)
                                        .text_size(rem(palette.size_caption))
                                        .font_bold()
                                        .child(self.unread.to_string()),
                                )
                            }),
                    ),
            )
    }
}

/// The outlined chip that marks an agent after its name (D-8), with the
/// host's localized marker text. Shared by every place that names an agent.
pub fn marker_chip(marker: SharedString, cx: &App) -> gpui_kit::Div {
    let palette = theme::palette(cx);
    let rem = |px: f32| rems(px / 15.0);
    div()
        .flex_none()
        .px(rem(4.0))
        .rounded(rem(palette.radius_xs))
        .border_1()
        .border_color(palette.line_strong)
        .design_text(style::caption())
        .text_color(palette.secondary)
        .child(marker)
}

/// Single-line untrusted label, bounded before copying and isolated from surrounding UI.
/// Scan at most 4096 scalars, even when a peer prefixes a huge body with controls.
#[must_use]
pub fn list_text(text: &str) -> SharedString {
    const SCAN_LIMIT: usize = 4096;
    const DISPLAY_LIMIT: usize = 200;
    let mut clean = String::new();
    let mut length = 0;
    let mut space = false;
    for c in text.chars().take(SCAN_LIMIT) {
        if c == '\n' || c == '\r' {
            if !clean.is_empty() {
                break;
            }
            continue;
        }
        if c.is_control()
            || matches!(c, '\u{200b}'..='\u{200d}' | '\u{2060}' | '\u{feff}')
            || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            continue;
        }
        if c.is_whitespace() {
            space = !clean.is_empty();
            continue;
        }
        if length >= DISPLAY_LIMIT {
            clean.push('…');
            break;
        }
        if space {
            clean.push(' ');
            length += 1;
            space = false;
        }
        clean.push(c);
        length += 1;
    }
    if clean.is_empty() {
        return SharedString::default();
    }
    format!("\u{2068}{clean}\u{2069}").into()
}

/// First visible scalar of a sanitized identity, excluding directional isolates.
#[must_use]
pub fn initial(text: &str) -> SharedString {
    list_text(text)
        .chars()
        .find(|c| !matches!(c, '\u{2068}' | '\u{2069}') && !c.is_whitespace())
        .map_or_else(|| "?".into(), |c| c.to_string().into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn labels_are_single_line_bounded_and_bidi_isolated() {
        assert_eq!(
            list_text("\n  \nمرحبا  world\u{202e}\t !\nsecret"),
            "\u{2068}مرحبا world !\u{2069}",
            "unsafe controls and later lines must not escape into the row"
        );
        const LARGE_BODY_BYTES: usize = 1_048_576;
        let label = list_text(&"x".repeat(LARGE_BODY_BYTES));
        assert!(label.chars().count() <= 203, "a megabyte body must produce a small snapshot");
        assert_eq!(list_text("\n\r\u{202e}"), "", "control-only input must remain empty");
    }
}
