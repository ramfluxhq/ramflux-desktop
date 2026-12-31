// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The design's identity avatars (`Avatar / Identity`, `Agent`, `Group` on
//! boards 00B and 00D): the catalog avatar frame with the initial in
//! semibold, which the generated frame leaves to the inherited weight.
//!
//! Group avatars follow the boards: a named group shows its initial in the
//! person circle (boards 02 and C02, list row and group profile); a group with
//! no name to take an initial from shows the users glyph (board 00D,
//! `Avatar / Group`). The generated group style paints its ink in its own fill,
//! so a group is never drawn through it.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, StyledExt as _};
use gpui_kit::prelude::*;
use gpui_kit::{Div, div};
use ramflux_desktop_navigation::generated::catalog::{self, AvatarKind};
use ramflux_desktop_navigation::generated::rf_tokens::RFTheme;
use ramflux_desktop_navigation::row::squircle_radius;
use ramflux_desktop_navigation::scale::design_px;

/// The avatar of an account that has no display name: the person disc with
/// the person glyph, never a letter taken from the fallback word.
pub fn person_glyph(theme: RFTheme) -> Div {
    div()
        .flex_none()
        .size(design_px(40.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(theme.avatar_person)
        .text_color(theme.on_avatar_person)
        .child(Icon::new(IconName::User).size(design_px(20.0)))
}

/// An avatar of `kind` showing `initial`.
pub fn avatar(initial: gpui_kit::SharedString, kind: AvatarKind, theme: RFTheme) -> Div {
    // Light ink on the agent's dark fill reads heavier than dark on light,
    // so an agent's initial is one weight lighter (measured against 00B).
    let frame = div().flex_none();
    let frame =
        if matches!(kind, AvatarKind::Agent) { frame.font_medium() } else { frame.font_semibold() };
    match kind {
        AvatarKind::Group if initial.is_empty() => frame
            .size(design_px(40.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(theme.avatar_person)
            .text_color(theme.on_avatar_person)
            .child(Icon::new(IconName::Users).size(design_px(20.0))),
        AvatarKind::Group => frame.child(catalog::avatar(initial, AvatarKind::Person, theme)),
        kind => frame.child(catalog::avatar(initial, kind, theme)),
    }
}

/// An avatar of `kind` showing a cached local PNG image when `image_path` is
/// `Some`, falling back cleanly to [`avatar`] initials/glyph when unset.
pub fn avatar_with_image(
    initial: gpui_kit::SharedString,
    kind: AvatarKind,
    image_path: Option<&str>,
    theme: RFTheme,
) -> Div {
    let Some(path) = image_path.filter(|p| !p.is_empty()) else {
        return avatar(initial, kind, theme);
    };
    image_frame(path, kind, 40.0, theme)
}

/// The corner radius of an avatar of `kind`, `size_px` across: a circle for
/// people and groups, the RVT-2 squircle for agents.
#[must_use]
pub fn corner_px(kind: AvatarKind, size_px: f32) -> f32 {
    if matches!(kind, AvatarKind::Agent) { squircle_radius(size_px) } else { size_px / 2.0 }
}

/// A cached avatar image `size_px` across. The image takes the corner itself:
/// GPUI clips a parent's `overflow_hidden` to a rectangle, which painted
/// group photos as squares among circles.
fn image_frame(path: &str, kind: AvatarKind, size_px: f32, theme: RFTheme) -> Div {
    let radius = design_px(corner_px(kind, size_px));
    div().flex_none().size(design_px(size_px)).rounded(radius).bg(theme.avatar_person).child(
        gpui_kit::img(std::path::PathBuf::from(path))
            .size_full()
            .rounded(radius)
            .object_fit(gpui_kit::ObjectFit::Cover),
    )
}

/// A compact avatar (custom pixel edge) showing a cached local PNG image when
/// present, falling back to an initial disc.
pub fn avatar_sized_with_image(
    initial: gpui_kit::SharedString,
    kind: AvatarKind,
    image_path: Option<&str>,
    size_px: f32,
    theme: RFTheme,
) -> Div {
    if let Some(path) = image_path.filter(|p| !p.is_empty()) {
        return image_frame(path, kind, size_px, theme);
    }
    let base = div().flex_none().size(design_px(size_px)).overflow_hidden();
    let base = if matches!(kind, AvatarKind::Agent) {
        base.rounded(design_px(squircle_radius(size_px)))
    } else {
        base.rounded_full()
    };
    let (bg, fg) = if matches!(kind, AvatarKind::Agent) {
        (theme.agent_av, theme.on_agent_av)
    } else {
        (theme.avatar_person, theme.on_avatar_person)
    };
    let content = if matches!(kind, AvatarKind::Group) && initial.is_empty() {
        Icon::new(IconName::Users).size(design_px((size_px * 0.5).max(14.0))).into_any_element()
    } else {
        initial.into_any_element()
    };
    base.flex().items_center().justify_center().bg(bg).text_color(fg).font_semibold().child(content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn people_and_groups_are_circles_and_agents_squircles() {
        for size in [24.0_f32, 32.0, 40.0, 56.0] {
            assert!((corner_px(AvatarKind::Person, size) - size / 2.0).abs() < 1e-4);
            assert!((corner_px(AvatarKind::Group, size) - size / 2.0).abs() < 1e-4);
            let agent = corner_px(AvatarKind::Agent, size);
            assert!((agent - size * 0.28).abs() < 1e-4, "agent squircle 0.28 x {size}");
            // Negative control: the squircle is visibly not a circle and not
            // the old 0.25 corner.
            assert!(agent < size / 2.0 - 1.0, "squircle is not a circle at {size}");
            assert!((agent - size * 0.25).abs() > 1e-3, "not the pre-RVT-2 corner");
        }
    }
}
