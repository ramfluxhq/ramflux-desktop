// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The design's buttons on top of Kit's buttons (design components
//! `Button / Primary`, `Secondary`, `Disabled`, `Danger`, `Danger / Quiet`
//! and `Text` on boards 00B and 00D).
//!
//! Every design button is 32 px high with a 12 px inset, the button radius
//! (`rf-radius-button`) and its label in the button size (`rf-size-button`,
//! 14 px). Colours are design variables:
//!
//! | Button | Fill | Label | Edge |
//! |---|---|---|---|
//! | Primary | `rf-primary` | `rf-on-primary` | – |
//! | Secondary | `rf-surface-white` | `rf-text` | 1 px `rf-line` |
//! | Danger | `rf-danger` | `rf-on-danger` | – |
//! | Danger / Quiet | `rf-danger-bg` | `rf-danger` | – |
//! | Quiet (tonal) | `rf-surface` | `rf-text` | – |
//! | Text | none | `rf-text` | – |
//! | Disabled (any) | `rf-surface` | `rf-control` | – |
//!
//! Pointer feedback uses design variables too: the fill darkens to
//! `rf-accent` on a primary button, and lightens to `rf-selected` on the
//! light ones.
//!
//! Kit sizes a button's label from the button size (13.125 px at the 15 px
//! rem); [`DesignButton::design_label`] puts the label in at 14 px, medium
//! weight (the boards' label ink matches weight 500), instead.
//! Kit's custom variant tints its idle fill, so the solid fill is set on the
//! button and the variant only gives the pointer feedback; the button's own
//! colours also apply while disabled, so a design button is disabled with
//! [`DesignButton::design_disabled`] (or `gate::gated`), which paints the
//! design's disabled colours.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_kit::prelude::*;
use gpui_kit::{App, ElementId, Hsla, SharedString, div, px};
use ramflux_desktop_navigation::direction::DirectionalExt as _;
use ramflux_desktop_navigation::scale::{DesignText as _, design_px, space, style as text_style};

/// The design's button kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    Primary,
    Secondary,
    Danger,
    DangerQuiet,
    Quiet,
    Text,
}

/// The design height of a button.
const HEIGHT_PX: f32 = 32.0;
/// The design's inset before the label.
const INSET_PX: f32 = 12.0;

struct Colours {
    fill: Hsla,
    label: Hsla,
    hover: Hsla,
    edge: Option<Hsla>,
}

fn colours(kind: ButtonKind, cx: &App) -> Colours {
    let p = ramflux_desktop_navigation::palette(cx);
    let transparent = p.bg.opacity(0.);
    match kind {
        ButtonKind::Primary => {
            let hover = Hsla {
                l: if cx.theme().is_dark() {
                    (p.primary.l - 0.08).max(0.0)
                } else {
                    (p.primary.l + 0.08).min(1.0)
                },
                ..p.primary
            };
            Colours { fill: p.primary, label: p.on_primary, hover, edge: None }
        }
        // A hairline in the line colour, never the text colour: an ink edge
        // reads as an unstyled wireframe box (RVT-2 component rule 1).
        ButtonKind::Secondary => {
            Colours { fill: p.surface_white, label: p.text, hover: p.selected, edge: Some(p.line) }
        }
        ButtonKind::Danger => {
            let hover = Hsla {
                l: if cx.theme().is_dark() {
                    (p.danger.l + 0.06).min(1.0)
                } else {
                    (p.danger.l - 0.06).max(0.0)
                },
                ..p.danger
            };
            Colours { fill: p.danger, label: p.on_danger, hover, edge: None }
        }
        ButtonKind::DangerQuiet => {
            let hover = Hsla {
                l: if cx.theme().is_dark() {
                    (p.danger_bg.l + 0.05).min(1.0)
                } else {
                    (p.danger_bg.l - 0.05).max(0.0)
                },
                ..p.danger_bg
            };
            Colours { fill: p.danger_bg, label: p.danger, hover, edge: None }
        }
        ButtonKind::Quiet => {
            Colours { fill: p.surface, label: p.text, hover: p.selected, edge: None }
        }
        ButtonKind::Text => {
            Colours { fill: transparent, label: p.text, hover: p.surface, edge: None }
        }
    }
}

/// A design button style prepared with the theme, for places that build
/// buttons where no `App` is at hand (inside a closure that borrows it).
#[derive(Clone)]
pub struct DesignStyle {
    variant: ButtonCustomVariant,
    fill: Hsla,
    label: Hsla,
    radius: f32,
    edge: Option<Hsla>,
}

impl DesignStyle {
    pub fn new(kind: ButtonKind, cx: &App) -> Self {
        let p = ramflux_desktop_navigation::palette(cx);
        let c = colours(kind, cx);
        let variant = ButtonCustomVariant::new(cx)
            .color(c.fill)
            .foreground(c.label)
            .hover(c.hover)
            .active(c.hover);
        Self { variant, fill: c.fill, label: c.label, radius: p.radius_button, edge: c.edge }
    }
}

/// The opacity of a retired agent's rows and groups (greyed out, D41–D43).
pub const RETIRED_OPACITY: f32 = 0.55;

/// The Grok Titanium primary accent used for active navigation pills,
/// selected list rows, unread emphasis, and inline progress highlights in both
/// light (`#0F1115`) and dark (`#F5F7FA`) themes.
pub fn active_accent(cx: &App) -> Hsla {
    ramflux_desktop_navigation::palette(cx).primary
}

/// Interactive fill/hover/press palette for navigation rail buttons
/// (Messages, Groups, Agents, Contacts, Settings).
pub fn rail_button_variant(selected: bool, cx: &App) -> ButtonCustomVariant {
    let p = ramflux_desktop_navigation::palette(cx);
    let accent = active_accent(cx);
    let dark = cx.theme().is_dark();
    if selected {
        let fill = p.rail_active;
        let hover = accent.opacity(if dark { 0.22 } else { 0.14 });
        ButtonCustomVariant::new(cx).color(fill).hover(hover).active(fill).foreground(accent)
    } else {
        ButtonCustomVariant::new(cx)
            .color(p.rail.opacity(0.0))
            .hover(p.text.opacity(if dark { 0.09 } else { 0.06 }))
            .active(p.text.opacity(if dark { 0.15 } else { 0.11 }))
            .foreground(p.secondary)
    }
}

/// Border color for a navigation rail button (smoked-glass hairline when
/// active, transparent when inactive so layout never shifts).
pub fn rail_button_border(selected: bool, cx: &App) -> Hsla {
    let p = ramflux_desktop_navigation::palette(cx);
    if selected {
        let dark = cx.theme().is_dark();
        active_accent(cx).opacity(if dark { 0.24 } else { 0.16 })
    } else {
        p.rail.opacity(0.0)
    }
}

/// Interactive fill/hover/press palette for selectable sidebar list rows
/// (DM chats, MLS groups, agents, contacts categories, settings sections).
pub fn list_row_variant(selected: bool, cx: &App) -> ButtonCustomVariant {
    let p = ramflux_desktop_navigation::palette(cx);
    let accent = active_accent(cx);
    let dark = cx.theme().is_dark();
    if selected {
        let fill = p.selected;
        let hover = accent.opacity(if dark { 0.20 } else { 0.13 });
        ButtonCustomVariant::new(cx).color(fill).hover(hover).active(fill).foreground(p.text)
    } else {
        ButtonCustomVariant::new(cx)
            .color(p.nav.opacity(0.0))
            .hover(p.text.opacity(if dark { 0.08 } else { 0.05 }))
            .active(p.text.opacity(if dark { 0.14 } else { 0.10 }))
            .foreground(p.text)
    }
}

/// Border color for a selectable list row (crisp smoked-titanium outline when
/// selected, transparent at rest so toggling selection never shifts text).
pub fn list_row_border(selected: bool, cx: &App) -> Hsla {
    let p = ramflux_desktop_navigation::palette(cx);
    if selected {
        let dark = cx.theme().is_dark();
        active_accent(cx).opacity(if dark { 0.22 } else { 0.15 })
    } else {
        p.nav.opacity(0.0)
    }
}

/// The design's button geometry and colours for a Kit [`Button`].
pub trait DesignButton: Sized {
    /// A prepared design style.
    fn design_style(self, style: &DesignStyle) -> Self;
    /// One of the design's buttons.
    fn design(self, kind: ButtonKind, cx: &App) -> Self;
    /// The label at the design's button size (`rf-size-button`).
    fn design_label(self, label: impl Into<SharedString>) -> Self;
    /// Disables the button in the design's disabled colours.
    fn design_disabled(self, disabled: bool, cx: &App) -> Self;

    /// The design's secondary button (outline on the white surface).
    fn design_secondary(self, cx: &App) -> Self {
        self.design(ButtonKind::Secondary, cx)
    }
    /// The design's primary button.
    fn design_primary(self, cx: &App) -> Self {
        self.design(ButtonKind::Primary, cx)
    }
    /// The design's quiet button: the surface fill, no outline.
    fn design_quiet(self, cx: &App) -> Self {
        self.design(ButtonKind::Quiet, cx)
    }
    /// The design's danger button (a solid `rf-danger` fill).
    fn design_danger(self, cx: &App) -> Self {
        self.design(ButtonKind::Danger, cx)
    }
    /// The design's quiet danger button (`rf-danger-bg` fill).
    fn design_danger_quiet(self, cx: &App) -> Self {
        self.design(ButtonKind::DangerQuiet, cx)
    }
    /// The design's text button (no fill).
    fn design_text(self, cx: &App) -> Self {
        self.design(ButtonKind::Text, cx)
    }
    /// The secondary button where no theme is at hand (a table cell): the
    /// design geometry with Kit's outline in the theme's colours.
    fn design_secondary_compact(self) -> Self;
}

impl DesignButton for Button {
    fn design(self, kind: ButtonKind, cx: &App) -> Self {
        self.design_style(&DesignStyle::new(kind, cx))
    }

    fn design_style(self, style: &DesignStyle) -> Self {
        // Kit's custom variant supplies the pointer feedback; its idle fill is
        // a tint, so the solid fill and label colour are set here.
        let edge = if style.edge.is_some() { 1.0 } else { 0.0 };
        self.custom(style.variant)
            .bg(style.fill)
            .text_color(style.label)
            .h(design_px(HEIGHT_PX))
            // The label's advance measures 1 px wider than the boards' (four
            // CJK glyphs at 14 px: 57 px against 56), which made every button
            // 81 px against the design's 80. The 12 px before the label is
            // kept (the label lands on a whole pixel) and the 1 px comes off
            // the inset after it; an outlined button's edge takes its own
            // pixel off both.
            .pad_start(design_px(INSET_PX - edge))
            .pad_end(design_px(INSET_PX - 1.0 - edge))
            .rounded(px(style.radius))
            .when_some(style.edge, |b, edge| b.border_1().border_color(edge))
    }

    fn design_secondary_compact(self) -> Self {
        // Kit's secondary outline draws its edge in the theme's border
        // colour, which the RF themes set to `rf-line`: the same hairline as
        // a secondary design button (the default outline takes the darker
        // input edge).
        self.secondary().outline().h(design_px(HEIGHT_PX)).px(space(3.))
    }

    fn design_label(self, label: impl Into<SharedString>) -> Self {
        let label = label.into();
        self.accessibility_label(label.clone()).child(
            // The button text style: 14 px medium on its 20 px line, centred
            // in the 32 px button (the boards' label ink sits 10–22 px down).
            div().design_text(text_style::button()).child(label),
        )
    }

    fn design_disabled(self, disabled: bool, cx: &App) -> Self {
        let p = ramflux_desktop_navigation::palette(cx);
        self.disabled(disabled)
            .when(disabled, |b| b.bg(p.surface).text_color(p.control).border_color(p.surface))
    }
}

/// The edge colour of a design button kind, if it draws one.
#[must_use]
pub fn button_edge(kind: ButtonKind, cx: &App) -> Option<Hsla> {
    colours(kind, cx).edge
}

/// The fill of a grouped settings card on the inspector drawer's overlay
/// surface: a soft tint of `rf-surface`, so tonal buttons inside it still
/// read as controls.
#[must_use]
pub fn grouped_card_fill(cx: &App) -> Hsla {
    let p = ramflux_desktop_navigation::palette(cx);
    if cx.theme().is_dark() { p.surface.opacity(0.7) } else { p.surface.opacity(0.55) }
}

/// A grouped settings card: the soft card fill, a `rf-line-soft` hairline
/// and the card radius.
pub fn grouped_card(cx: &App) -> gpui_kit::Div {
    let p = ramflux_desktop_navigation::palette(cx);
    div()
        .flex()
        .flex_col()
        .rounded(px(p.radius_card))
        .border_1()
        .border_color(p.line_soft)
        .bg(grouped_card_fill(cx))
}

/// The track of a segmented control: the tonal fill around equal segments.
pub fn segmented_track(cx: &App) -> gpui_kit::Div {
    let p = ramflux_desktop_navigation::palette(cx);
    ramflux_desktop_navigation::direction::h_flex()
        .w_full()
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(p.radius_button))
        .bg(p.surface)
}

/// One segment of a segmented control. The selected segment is a raised
/// `rf-surface-white` chip with the label in `rf-text` semibold; the others
/// are flat with the label in `rf-secondary`.
pub fn segment(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    cx: &App,
) -> gpui_kit::base::Button {
    let p = ramflux_desktop_navigation::palette(cx);
    let label = label.into();
    let hover = p.text.opacity(if cx.theme().is_dark() { 0.08 } else { 0.05 });
    gpui_kit::base::Button::new(id)
        .selected(selected)
        .flex()
        // Segments share the track by their labels' widths, so a long
        // label ("Mentions and replies") is not cut to fit a third.
        .flex_auto()
        .min_w_0()
        .items_center()
        .justify_center()
        .h(design_px(28.0))
        .px(design_px(8.0))
        .rounded(px((p.radius_button - 2.0).max(4.0)))
        .when(selected, |b| b.bg(p.surface_white).shadow_xs())
        .when(!selected, |b| b.hover(move |s| s.bg(hover)))
        .text_color(if selected { p.text } else { p.secondary })
        .focus_visible(|s| s.border_1().border_color(p.focus))
        .child(
            div()
                .truncate()
                .design_text(text_style::secondary().weight(if selected {
                    gpui_kit::FontWeight::SEMIBOLD
                } else {
                    gpui_kit::FontWeight::MEDIUM
                }))
                .child(label),
        )
}

/// A grouped settings row that opens something: an optional leading icon,
/// the label, and a trailing chevron. 40 px high, full width; the host adds
/// the click handler and accessibility label.
pub fn nav_row(
    id: impl Into<ElementId>,
    icon: Option<gpui_kit::assets::IconName>,
    label: impl Into<SharedString>,
    chevron: bool,
    cx: &App,
) -> gpui_kit::base::Button {
    use gpui_kit::component::{Icon, Sizable as _};
    let p = ramflux_desktop_navigation::palette(cx);
    let label = label.into();
    let hover = p.text.opacity(if cx.theme().is_dark() { 0.07 } else { 0.045 });
    use ramflux_desktop_navigation::direction::DirectionalExt as _;
    let row = gpui_kit::base::Button::new(id)
        .flex()
        .flex_row_start()
        .w_full()
        .items_center()
        .gap(space(2.5))
        .h(design_px(40.0))
        .px(space(3.))
        .rounded(px(p.radius_card - 2.0))
        .text_color(p.text)
        .hover(move |s| s.bg(hover))
        .focus_visible(|s| s.border_1().border_color(p.focus))
        .accessibility_label(label.clone());
    row.when_some(icon, |row, icon| row.child(Icon::new(icon).small().text_color(p.secondary)))
        .child(div().flex_1().min_w_0().truncate().design_text(text_style::button()).child(label))
        .when(chevron, |row| {
            row.child(
                Icon::new(ramflux_desktop_navigation::direction::forward_icon())
                    .small()
                    .text_color(p.control),
            )
        })
}

/// A hairline between grouped rows, inset to the label.
pub fn row_divider(cx: &App) -> gpui_kit::Div {
    let p = ramflux_desktop_navigation::palette(cx);
    div().h(px(1.)).mx(space(3.)).bg(p.line_soft)
}

/// A design primary button.
pub fn primary_button(id: impl Into<ElementId>, cx: &App) -> Button {
    Button::new(id).design_primary(cx)
}

/// A design secondary button.
pub fn secondary_button(id: impl Into<ElementId>, cx: &App) -> Button {
    Button::new(id).design_secondary(cx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;
    use gpui_kit::component::{Theme, ThemeMode};

    #[gpui_kit::test]
    fn secondary_buttons_take_a_line_hairline_never_the_text_colour(cx: &mut TestAppContext) {
        cx.update(gpui_kit::component::init);
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            cx.update(|cx| {
                Theme::change(mode, None, cx);
                let p = ramflux_desktop_navigation::palette(cx);
                let edge = button_edge(ButtonKind::Secondary, cx);
                assert_eq!(edge, Some(p.line), "{mode:?} secondary edge is rf-line");
                // Negative control: the black wireframe edge (R3) is the
                // text colour, which must differ from the line colour.
                assert_ne!(p.line, p.text, "{mode:?} line and text differ");
                assert_ne!(edge, Some(p.text), "{mode:?} no ink outline");
                // Tonal (quiet) and primary buttons carry no edge at all.
                assert_eq!(button_edge(ButtonKind::Quiet, cx), None);
                assert_eq!(button_edge(ButtonKind::Primary, cx), None);
                assert!((p.radius_button - 10.0).abs() < f32::EPSILON, "RVT-2 button radius");
            });
        }
    }

    #[gpui_kit::test]
    fn pill_selection_borders_and_surfaces_distinguish_active_state_in_both_themes(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::component::init);
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            cx.update(|cx| {
                Theme::change(mode, None, cx);
                let p = ramflux_desktop_navigation::palette(cx);

                assert_ne!(
                    p.selected, p.nav,
                    "selected list row pill must contrast with nav background in {mode:?}"
                );
                assert_ne!(
                    p.rail_active, p.rail,
                    "selected rail pill must contrast with rail background in {mode:?}"
                );

                assert!(
                    list_row_border(true, cx).a > 0.0,
                    "selected list row carries a visible hairline border in {mode:?}"
                );
                assert_eq!(
                    list_row_border(false, cx).a,
                    0.0,
                    "unselected list row border stays transparent in {mode:?}"
                );

                assert!(
                    rail_button_border(true, cx).a > 0.0,
                    "selected rail button carries a visible hairline border in {mode:?}"
                );
                assert_eq!(
                    rail_button_border(false, cx).a,
                    0.0,
                    "unselected rail button border stays transparent in {mode:?}"
                );
            });
        }
    }
}
