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
//! | Secondary | `rf-surface-white` | `rf-text` | 1 px `rf-text` |
//! | Danger | `rf-danger` | `rf-on-danger` | – |
//! | Danger / Quiet | `rf-danger-bg` | `rf-danger` | – |
//! | Quiet | `rf-surface` | `rf-text` | – |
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
        ButtonKind::Secondary => {
            Colours { fill: p.surface_white, label: p.text, hover: p.selected, edge: Some(p.text) }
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

/// Interactive fill/hover/press palette for compact filter chips (`All` / `Unread`).
pub fn filter_chip_variant(selected: bool, cx: &App) -> ButtonCustomVariant {
    let p = ramflux_desktop_navigation::palette(cx);
    let accent = active_accent(cx);
    let dark = cx.theme().is_dark();
    if selected {
        let fill = p.selected;
        let hover = accent.opacity(if dark { 0.22 } else { 0.14 });
        ButtonCustomVariant::new(cx).color(fill).hover(hover).active(fill).foreground(accent)
    } else {
        ButtonCustomVariant::new(cx)
            .color(p.nav.opacity(0.0))
            .hover(p.text.opacity(if dark { 0.08 } else { 0.05 }))
            .active(p.text.opacity(if dark { 0.14 } else { 0.10 }))
            .foreground(p.secondary)
    }
}

/// Border color for a compact filter chip.
pub fn filter_chip_border(selected: bool, cx: &App) -> Hsla {
    let p = ramflux_desktop_navigation::palette(cx);
    if selected {
        let dark = cx.theme().is_dark();
        active_accent(cx).opacity(if dark { 0.24 } else { 0.16 })
    } else {
        p.line.opacity(0.0)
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
        self.outline().h(design_px(HEIGHT_PX)).px(space(3.))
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

                assert!(
                    filter_chip_border(true, cx).a > 0.0,
                    "selected filter chip carries a visible hairline border in {mode:?}"
                );
                assert_eq!(
                    filter_chip_border(false, cx).a,
                    0.0,
                    "unselected filter chip border stays transparent in {mode:?}"
                );
            });
        }
    }
}
