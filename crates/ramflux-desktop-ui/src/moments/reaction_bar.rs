// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Floating quick-reaction stadium pill (`👍 ❤️ 😂 😮 😢 🙏 🎉 [+]`),
//! expandable full categorized and searchable Emoji Picker, circular message hover triggers,
//! context-menu top reaction row, and bubble reaction chips with reactor attribution.

use std::collections::BTreeMap;
use std::rc::Rc;

use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::popover::{Popover, PopoverState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    Anchor, AnyElement, App, Context, DismissEvent, Entity, Global, IntoElement, MouseButton,
    SharedString, Subscription, Window, div, px,
};
use ramflux_desktop_core::{MomentId, ReactionCount, UiEventKind};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::{design_px, space, text_caption, text_secondary};

use crate::bubble::EventSink;
use crate::emoji::{EmojiCategory, QUICK_REACTIONS, emoji_matches_query};
use crate::i18n::{self, tr, tr_args};
use crate::stickers::RecentList;

const PICKER_WIDTH_PX: f32 = 340.0;
const PICKER_HEIGHT_PX: f32 = 340.0;
const PICKER_CELL_PX: f32 = 36.0;
/// One button of the message hover action bar.
pub const TRIGGER_CIRCLE_PX: f32 = 28.0;
const QUICK_CELL_PX: f32 = 34.0;
const QUICK_PLUS_PX: f32 = 30.0;

/// Target message or MLS post receiving a reaction toggle.
#[derive(Clone)]
pub struct ReactionTarget {
    /// Moment identifier in the conversation view.
    pub moment_id: MomentId,
    ///Scoped event sink for this moment.
    pub sink: EventSink,
    /// MLS `(group_id, post_id)` when reacting in an MLS group; `None` for 1:1 / Agent DM / Notepad.
    pub mls: Option<(String, String)>,
    /// Emoji tokens already applied by the local user (`mine == true`).
    pub mine_reactions: Vec<String>,
    /// Whether the bubble is right-aligned (`outbound`).
    pub outbound: bool,
}

impl ReactionTarget {
    /// Emits a validated single-grapheme reaction toggle (`remove: true` if already `mine`).
    pub fn toggle(&self, token: &str, window: &mut Window, cx: &mut App) -> bool {
        if !ramflux_desktop_core::is_valid_reaction_token(token) {
            return false;
        }
        let remove = self.mine_reactions.iter().any(|t| t == token);
        let event = match &self.mls {
            Some((group_id, post_id)) => UiEventKind::MlsMessageReactPressed {
                group_id: group_id.clone(),
                post_id: post_id.clone(),
                token: token.to_owned(),
                remove,
            },
            None => UiEventKind::MessageReactPressed { token: token.to_owned(), remove },
        };
        self.sink.emit(event, window, cx);
        true
    }
}

/// Session-wide view state for the floating reaction pill and `+` full emoji picker.
pub struct ReactionOverlayState {
    /// When `Some(moment_id)`, the popover for `moment_id` expands into the full emoji picker.
    expanded_moment: Option<MomentId>,
    /// Standalone modal picker opened when the user clicks `+` inside a right-click context menu.
    modal_target: Option<ReactionTarget>,
    /// Active category (`None` = Recents when non-empty).
    category: Option<EmojiCategory>,
    /// Retained search input for filtering all bundled emojis.
    search: Option<Entity<InputState>>,
    /// Recently selected custom reaction emojis (max 16).
    recents: RecentList<String>,
    _subscriptions: Vec<Subscription>,
}

impl Default for ReactionOverlayState {
    fn default() -> Self {
        Self {
            expanded_moment: None,
            modal_target: None,
            category: Some(EmojiCategory::Smileys),
            search: None,
            recents: RecentList::default(),
            _subscriptions: Vec::new(),
        }
    }
}

struct GlobalReactionOverlay(Entity<ReactionOverlayState>);
impl Global for GlobalReactionOverlay {}

/// Returns (creating if needed) the window/app reaction picker controller entity.
pub fn overlay_entity(cx: &mut App) -> Entity<ReactionOverlayState> {
    if let Some(global) = cx.try_global::<GlobalReactionOverlay>() {
        return global.0.clone();
    }
    let entity = cx.new(|_| ReactionOverlayState::default());
    cx.set_global(GlobalReactionOverlay(entity.clone()));
    entity
}

impl ReactionOverlayState {
    fn ensure_search(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some(existing) = &self.search {
            return existing.clone();
        }
        let input =
            i18n::localized_input("reaction.picker.search", window, cx, |s| s.clean_on_escape());
        let sub = cx.subscribe(&input, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        self._subscriptions.push(sub);
        self.search = Some(input.clone());
        input
    }

    fn reset_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(search) = &self.search {
            search.update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    /// Expands the quick-reaction pill for `moment_id` into the full emoji picker.
    pub fn expand_in_popover(
        &mut self,
        moment_id: MomentId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.expanded_moment = Some(moment_id);
        self.category = Some(EmojiCategory::Smileys);
        let search = self.ensure_search(window, cx);
        search.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// Collapses popover expansion when closed.
    pub fn collapse_popover(&mut self, moment_id: &MomentId, cx: &mut Context<Self>) {
        if self.expanded_moment.as_ref() == Some(moment_id) {
            self.expanded_moment = None;
            cx.notify();
        }
    }

    /// Opens the standalone modal full emoji picker (triggered by `+` inside a context menu).
    pub fn open_modal(
        &mut self,
        target: ReactionTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.modal_target = Some(target);
        self.category = Some(EmojiCategory::Smileys);
        let search = self.ensure_search(window, cx);
        search.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// Closes the standalone modal full emoji picker if open.
    pub fn close_modal(&mut self, cx: &mut Context<Self>) {
        if self.modal_target.take().is_some() {
            cx.notify();
        }
    }

    /// Whether a standalone modal emoji picker is currently open.
    pub fn has_modal(&self) -> bool {
        self.modal_target.is_some()
    }

    fn record_recent(&mut self, token: &str) {
        if !QUICK_REACTIONS.contains(&token) {
            self.recents.record(token.to_owned());
        }
    }
}

/// The pointer tint of a hover action button.
pub fn hover_action_tint(cx: &App) -> gpui_kit::Hsla {
    let palette = ramflux_desktop_navigation::palette(cx);
    palette.text.opacity(if cx.theme().is_dark() { 0.10 } else { 0.06 })
}

/// The message hover action bar (D4): one elevated capsule on the overlay
/// surface with a hairline and a soft shadow that holds the react, save and
/// menu buttons side by side, instead of separate floating circles.
pub fn hover_action_bar(cx: &App) -> gpui_kit::Div {
    let palette = ramflux_desktop_navigation::palette(cx);
    h_flex()
        .flex_none()
        .items_center()
        .gap(px(2.0))
        .p(px(2.0))
        .rounded_full()
        .bg(palette.overlay)
        .border_1()
        .border_color(palette.overlay_border)
        .shadow_sm()
}

/// A 28 px borderless button inside the hover action bar; the bar carries
/// the edge and the elevation.
pub fn hover_circle_button(
    id: impl Into<gpui_kit::ElementId>,
    label: SharedString,
    child: impl IntoElement,
    cx: &App,
) -> gpui_kit::base::Button {
    let palette = ramflux_desktop_navigation::palette(cx);
    let tip = label.clone();
    let tint = hover_action_tint(cx);
    gpui_kit::base::Button::new(id)
        .flex()
        .items_center()
        .justify_center()
        .flex_none()
        .size(design_px(TRIGGER_CIRCLE_PX))
        .rounded_full()
        .hover(move |style| style.bg(tint))
        .focus_visible(move |style| style.border_1().border_color(palette.focus))
        .accessibility_label(label)
        .tooltip(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
        })
        .child(child)
}

/// Builds the `☺` circular hover React trigger wrapped in a floating stadium pill
/// popover (`👍 ❤️ 😂 😮 😢 🙏 🎉 [+]`) that expands into the full searchable Emoji Picker.
pub fn hover_react_popover(
    trigger_id: impl Into<gpui_kit::ElementId>,
    popover_id: impl Into<gpui_kit::ElementId>,
    target: ReactionTarget,
    cx: &App,
) -> impl IntoElement {
    let palette = ramflux_desktop_navigation::palette(cx);
    let has_mine = !target.mine_reactions.is_empty();
    let label = tr("group.message.react");
    let trigger = Button::new(trigger_id)
        .ghost()
        .small()
        .p_0()
        .size(design_px(TRIGGER_CIRCLE_PX))
        .rounded_full()
        .when(has_mine, |b| b.bg(palette.selected))
        .accessibility_label(label.clone())
        .tooltip(label)
        .child(Icon::new(IconName::FaceSlightlySmiling).small().text_color(if has_mine {
            crate::style::active_accent(cx)
        } else {
            cx.theme().muted_foreground
        }));
    let anchor = if target.outbound { Anchor::TopRight } else { Anchor::TopLeft };
    let close_moment = target.moment_id.clone();
    Popover::new(popover_id)
        .anchor(anchor)
        .offset(px(6.0))
        .p_0()
        .rounded(px(22.0))
        .on_open_change(move |open, _, cx| {
            if !open {
                let entity = overlay_entity(cx);
                entity.update(cx, |state, cx| state.collapse_popover(&close_moment, cx));
            }
        })
        .trigger(trigger)
        .content(move |_, window, cx| {
            let entity = overlay_entity(cx);
            let expanded = entity.read(cx).expanded_moment.as_ref() == Some(&target.moment_id);
            if expanded {
                render_full_picker_in_popover(&entity, &target, window, cx)
            } else {
                render_quick_pill_in_popover(&entity, &target, cx)
            }
        })
}

/// Quick-reaction emojis shown in the stadium pill: the 7 canonical defaults
/// plus any custom emojis the current user already applied to this message.
pub fn quick_pill_emojis(mine_reactions: &[String]) -> Vec<String> {
    let mut out: Vec<String> = QUICK_REACTIONS.iter().map(|s| (*s).to_owned()).collect();
    for mine in mine_reactions {
        if !out.iter().any(|e| e == mine) {
            out.push(mine.clone());
        }
    }
    out
}

fn render_quick_pill_in_popover(
    overlay: &Entity<ReactionOverlayState>,
    target: &ReactionTarget,
    cx: &mut Context<PopoverState>,
) -> AnyElement {
    let palette = ramflux_desktop_navigation::palette(cx);
    let hover_bg = cx.theme().secondary_hover;
    let emojis = quick_pill_emojis(&target.mine_reactions);
    let more_overlay = overlay.clone();
    let more_moment = target.moment_id.clone();
    let more_label = tr("reaction.more_emojis");
    let more_tip = more_label.clone();

    h_flex()
        .id("reaction-quick-pill")
        .test_support()
        .items_center()
        .gap(design_px(4.0))
        .px(design_px(8.0))
        .py(design_px(5.0))
        .rounded_full()
        .bg(palette.overlay)
        .children(emojis.into_iter().map(|emoji| {
            let active = target.mine_reactions.iter().any(|t| t == &emoji);
            let target = target.clone();
            let token = emoji.clone();
            div()
                .id(SharedString::from(format!("reaction-quick-{emoji}")))
                .test_support()
                .aria_label(SharedString::from(emoji.clone()))
                .cursor_pointer()
                .size(design_px(QUICK_CELL_PX))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .when(active, |el| {
                    el.bg(palette.selected).border_1().border_color(palette.line_strong)
                })
                .hover(move |s| s.bg(hover_bg))
                .text_size(px(20.0))
                .child(SharedString::from(emoji))
                .on_click(cx.listener(move |_, _, window, cx| {
                    if target.toggle(&token, window, cx) {
                        cx.emit(DismissEvent);
                    }
                }))
        }))
        .child(
            div()
                .id("reaction-quick-more")
                .test_support()
                .aria_label(more_label)
                .cursor_pointer()
                .size(design_px(QUICK_PLUS_PX))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(palette.surface)
                .border_1()
                .border_color(palette.line)
                .hover(move |s| s.bg(hover_bg))
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(more_tip.clone()).build(window, cx)
                })
                .child(Icon::new(IconName::Plus).small().text_color(palette.secondary))
                .on_click(move |_, window, cx| {
                    more_overlay.update(cx, |state, cx| {
                        state.expand_in_popover(more_moment.clone(), window, cx);
                    });
                }),
        )
        .into_any_element()
}

type ReactionPickFn = Rc<dyn Fn(&String, &mut Window, &mut App)>;

fn render_full_picker_in_popover(
    overlay: &Entity<ReactionOverlayState>,
    target: &ReactionTarget,
    window: &mut Window,
    cx: &mut Context<PopoverState>,
) -> AnyElement {
    let search = overlay.update(cx, |state, cx| state.ensure_search(window, cx));
    let target_for_pick = target.clone();
    let overlay_for_pick = overlay.clone();
    let on_pick: ReactionPickFn = Rc::new(cx.listener(move |_, token: &String, window, cx| {
        if target_for_pick.toggle(token, window, cx) {
            overlay_for_pick.update(cx, |state, _| state.record_recent(token));
            overlay_for_pick.update(cx, |state, cx| {
                state.reset_search(window, cx);
                state.expanded_moment = None;
                cx.notify();
            });
            cx.emit(DismissEvent);
        }
    }));
    render_picker_body(overlay, &search, target, on_pick, cx)
}

/// Renders the standalone modal full emoji picker (opened when clicking `+` inside a
/// right-click message context menu) if currently active.
pub fn render_modal_picker(window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let overlay = overlay_entity(cx);
    let target = overlay.read(cx).modal_target.clone()?;
    let search = overlay.update(cx, |state, cx| state.ensure_search(window, cx));
    let palette = ramflux_desktop_navigation::palette(cx);
    let close_overlay = overlay.clone();
    let pick_overlay = overlay.clone();
    let pick_target = target.clone();
    let on_pick: ReactionPickFn =
        Rc::new(move |token: &String, window: &mut Window, cx: &mut App| {
            if pick_target.toggle(token, window, cx) {
                pick_overlay.update(cx, |state, cx| {
                    state.record_recent(token);
                    state.reset_search(window, cx);
                    state.close_modal(cx);
                });
            }
        });
    let body = render_picker_body(&overlay, &search, &target, on_pick, cx);
    Some(
        div()
            .id("reaction-picker-scrim")
            .test_support()
            .absolute()
            .inset_0()
            .bg(palette.scrim)
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                close_overlay.update(cx, |state, cx| state.close_modal(cx));
            })
            .child(
                div()
                    .p(space(2.))
                    .rounded(px(palette.radius_lg))
                    .bg(palette.overlay)
                    .border_1()
                    .border_color(palette.overlay_border)
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(body),
            )
            .into_any_element(),
    )
}

fn render_picker_body(
    overlay: &Entity<ReactionOverlayState>,
    search: &Entity<InputState>,
    target: &ReactionTarget,
    on_pick: ReactionPickFn,
    cx: &App,
) -> AnyElement {
    let palette = ramflux_desktop_navigation::palette(cx);
    let hover_bg = cx.theme().secondary_hover;
    let state = overlay.read(cx);
    let has_recents = !state.recents.is_empty();
    let active_cat = state.category;
    let query = search.read(cx).value().trim().to_owned();
    let searching = !query.is_empty();

    let mut strip = h_flex()
        .id("reaction-emoji-cat-strip")
        .test_support()
        .w_full()
        .gap(space(1.))
        .pb(space(1.))
        .border_b_1()
        .border_color(palette.line);

    if has_recents {
        let selected = !searching && active_cat.is_none();
        let overlay = overlay.clone();
        let label = tr("composer.expression.recents");
        strip = strip.child(
            Button::new("reaction-cat-recents")
                .ghost()
                .xsmall()
                .rounded(px(palette.radius_sm))
                .bg(if selected { palette.selected } else { cx.theme().transparent })
                .icon(Icon::new(IconName::Clock).small())
                .accessibility_label(label.clone())
                .tooltip(label)
                .on_click(move |_, _, cx| {
                    overlay.update(cx, |s, cx| {
                        s.category = None;
                        cx.notify();
                    });
                }),
        );
    }

    for (index, category) in EmojiCategory::ALL.into_iter().enumerate() {
        let selected = !searching && active_cat == Some(category);
        let label = tr(category.label_key());
        let tip = label.clone();
        let glyph = SharedString::from(category.icon_emoji());
        let overlay = overlay.clone();
        strip = strip.child(
            div()
                .id(SharedString::from(format!("reaction-cat-{index}")))
                .test_support()
                .aria_label(label)
                .cursor_pointer()
                .w(px(32.0))
                .h(px(28.0))
                .rounded(px(palette.radius_sm))
                .flex()
                .items_center()
                .justify_center()
                .bg(if selected { palette.selected } else { cx.theme().transparent })
                .hover(move |s| s.bg(hover_bg))
                .text_size(px(16.0))
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                })
                .child(glyph)
                .on_click(move |_, _, cx| {
                    overlay.update(cx, |s, cx| {
                        s.category = Some(category);
                        cx.notify();
                    });
                }),
        );
    }

    let mut emojis: Vec<String> = if searching {
        let mut matches = Vec::new();
        for category in EmojiCategory::ALL {
            let cat_label = tr(category.label_key());
            for &emoji in category.emojis() {
                if emoji_matches_query(emoji, cat_label.as_ref(), &query)
                    && !matches.iter().any(|e| e == emoji)
                {
                    matches.push(emoji.to_owned());
                }
            }
        }
        if ramflux_desktop_core::is_valid_reaction_token(&query)
            && !matches.iter().any(|e| e == &query)
        {
            matches.insert(0, query.clone());
        }
        matches
    } else {
        match active_cat {
            None if has_recents => state.recents.items().to_vec(),
            other => other
                .unwrap_or(EmojiCategory::Smileys)
                .emojis()
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
        }
    };
    for mine in &target.mine_reactions {
        if !searching && active_cat.is_none() && !emojis.contains(mine) {
            emojis.push(mine.clone());
        }
    }

    let grid_body: AnyElement = if emojis.is_empty() {
        div()
            .id("reaction-emoji-empty")
            .test_support()
            .w_full()
            .py(space(4.))
            .flex()
            .items_center()
            .justify_center()
            .text_size(text_secondary())
            .text_color(palette.secondary)
            .child(tr("navigation.no_matches"))
            .into_any_element()
    } else {
        h_flex()
            .w_full()
            .flex_wrap()
            .gap(px(4.0))
            .children(emojis.into_iter().map(|emoji| {
                let active = target.mine_reactions.iter().any(|t| t == &emoji);
                let token = emoji.clone();
                let on_pick = on_pick.clone();
                div()
                    .id(SharedString::from(format!("reaction-picker-emoji-{emoji}")))
                    .test_support()
                    .aria_label(SharedString::from(emoji.clone()))
                    .cursor_pointer()
                    .size(px(PICKER_CELL_PX))
                    .rounded(px(palette.radius_sm))
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(active, |el| {
                        el.bg(palette.selected).border_1().border_color(palette.line_strong)
                    })
                    .hover(move |s| s.bg(hover_bg))
                    .text_size(px(20.0))
                    .child(SharedString::from(emoji))
                    .on_click(move |_, window, cx| {
                        on_pick(&token, window, cx);
                    })
            }))
            .into_any_element()
    };

    v_flex()
        .id("reaction-emoji-picker")
        .test_support()
        .w(px(PICKER_WIDTH_PX))
        .h(px(PICKER_HEIGHT_PX))
        .p(space(2.))
        .gap(space(2.))
        .text_color(palette.text)
        .child(crate::workspace::sections::directory::search_input(
            "reaction-emoji-search",
            search,
            tr("reaction.picker.search"),
            None,
            cx,
        ))
        .child(strip)
        .child(
            div()
                .id("reaction-emoji-grid")
                .test_support()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .child(grid_body),
        )
        .into_any_element()
}

/// Inserts the WhatsApp / Telegram quick-reaction pill row (`👍 ❤️ 😂 😮 😢 🙏 🎉 [+]`)
/// at the top of a message or card right-click `PopupMenu`.
pub fn prepend_menu_reaction_row(
    menu: PopupMenu,
    target: ReactionTarget,
    menu_cx: &Context<PopupMenu>,
) -> PopupMenu {
    let emojis = quick_pill_emojis(&target.mine_reactions);
    let weak_menu = menu_cx.weak_entity();
    menu.item(PopupMenuItem::element(move |_, cx| {
        let palette = ramflux_desktop_navigation::palette(cx);
        let hover_bg = cx.theme().secondary_hover;
        let more_target = target.clone();
        let row_target = target.clone();
        let more_menu = weak_menu.clone();
        let item_menu = weak_menu.clone();
        let more_label = tr("reaction.more_emojis");
        h_flex()
            .id("menu-reaction-pill")
            .test_support()
            .items_center()
            .gap(design_px(3.0))
            .px(design_px(4.0))
            .py(design_px(2.0))
            .rounded_full()
            .children(emojis.iter().cloned().map(move |emoji| {
                let active = row_target.mine_reactions.iter().any(|t| t == &emoji);
                let click_target = row_target.clone();
                let dismiss_menu = item_menu.clone();
                let token = emoji.clone();
                div()
                    .id(SharedString::from(format!("menu-reaction-quick-{emoji}")))
                    .test_support()
                    .aria_label(SharedString::from(emoji.clone()))
                    .cursor_pointer()
                    .size(design_px(30.0))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(active, |el| {
                        el.bg(palette.selected).border_1().border_color(palette.line_strong)
                    })
                    .hover(move |s| s.bg(hover_bg))
                    .text_size(px(18.0))
                    .child(SharedString::from(emoji))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        if click_target.toggle(&token, window, cx) {
                            dismiss_menu.update(cx, |_, cx| cx.emit(DismissEvent)).ok();
                        }
                    })
            }))
            .child(
                div()
                    .id("menu-reaction-more")
                    .test_support()
                    .aria_label(more_label)
                    .cursor_pointer()
                    .size(design_px(28.0))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.line)
                    .hover(move |s| s.bg(hover_bg))
                    .child(Icon::new(IconName::Plus).xsmall().text_color(palette.secondary))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        let entity = overlay_entity(cx);
                        let target = more_target.clone();
                        more_menu.update(cx, |_, cx| cx.emit(DismissEvent)).ok();
                        entity.update(cx, |state, cx| state.open_modal(target, window, cx));
                    }),
            )
    }))
    .separator()
}

/// The height of a reaction chip.
pub const CHIP_HEIGHT_PX: f32 = 24.0;

/// The colours of a reaction chip (RVT-2 component rule 2).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChipColours {
    /// Chip fill.
    pub fill: gpui_kit::Hsla,
    /// Hairline edge.
    pub edge: gpui_kit::Hsla,
    /// Emoji and count ink.
    pub count: gpui_kit::Hsla,
}

/// Not mine: `rf-surface-white` with a `rf-line-soft` hairline and the count
/// in `rf-secondary`. Mine: `rf-selected` with a `rf-line-strong` hairline
/// and the count in `rf-text` (semibold). Never an ink outline.
pub fn chip_colours(mine: bool, cx: &App) -> ChipColours {
    let p = ramflux_desktop_navigation::palette(cx);
    if mine {
        ChipColours { fill: p.selected, edge: p.line_strong, count: p.text }
    } else {
        ChipColours { fill: p.surface_white, edge: p.line_soft, count: p.secondary }
    }
}

/// Parameters for rendering reaction chips beneath a message bubble or surface card.
pub struct ReactionChipsSpec<'a> {
    pub container_id: &'static str,
    pub chip_prefix: &'static str,
    pub reactions: &'a [ReactionCount],
    pub reactors: &'a BTreeMap<String, Vec<String>>,
    pub can_toggle: bool,
    pub target: Option<ReactionTarget>,
}

/// Renders compact rounded reaction pills (`<emoji> <count>`) beneath a message
/// or surface card, highlighted when `mine == true` and showing reactor
/// attribution on hover / accessibility label.
pub fn render_reaction_chips(spec: ReactionChipsSpec<'_>, cx: &App) -> impl IntoElement + use<> {
    let ReactionChipsSpec { container_id, chip_prefix, reactions, reactors, can_toggle, target } =
        spec;
    let hover_bg = hover_action_tint(cx);
    h_flex().id(container_id).test_support().flex_wrap().gap(design_px(4.0)).children(
        reactions.iter().map(|chip| {
            let count = chip.count.to_string();
            let base_key =
                if chip.mine { "moment.message.reaction_mine" } else { "moment.message.reaction" };
            let base_label = i18n::tr_args(base_key, &[("token", &chip.token), ("count", &count)]);
            let attribution =
                reactors.get(&chip.token).filter(|names| !names.is_empty()).map(|names| {
                    let joined = i18n::join_all(names);
                    tr_args(
                        "reaction.attribution",
                        &[("token", &chip.token), ("names", joined.as_ref())],
                    )
                });
            let a11y_label = match &attribution {
                Some(attr) => i18n::join(&base_label, attr),
                None => base_label.clone(),
            };
            let tooltip_text = attribution.unwrap_or_else(|| base_label.clone());
            let pill_text = SharedString::from(format!("{} {}", chip.token, chip.count));
            let click_target = target.clone().filter(|_| can_toggle);
            let token = chip.token.clone();
            let colours = chip_colours(chip.mine, cx);
            div()
                .id(SharedString::from(format!("{chip_prefix}-{}", chip.token)))
                .test_support()
                .aria_label(a11y_label)
                .flex()
                .items_center()
                .h(design_px(CHIP_HEIGHT_PX))
                .px(design_px(8.0))
                .rounded_full()
                .border_1()
                .border_color(colours.edge)
                .bg(colours.fill)
                .text_size(text_caption())
                .text_color(colours.count)
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(tooltip_text.clone())
                        .build(window, cx)
                })
                .when_some(click_target, |el, target| {
                    el.cursor_pointer().hover(move |s| s.bg(hover_bg)).on_click(
                        move |_, window, cx| {
                            target.toggle(&token, window, cx);
                        },
                    )
                })
                .child(
                    h_flex()
                        .id(SharedString::from(format!("{chip_prefix}-text-{}", chip.token)))
                        .test_support()
                        .aria_label(pill_text)
                        .items_center()
                        .gap(design_px(4.0))
                        .child(div().child(chip.token.clone()))
                        .child(
                            div()
                                .when(chip.mine, |count| {
                                    count.font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                })
                                .child(chip.count.to_string()),
                        ),
                )
        }),
    )
}

#[cfg(test)]
mod chip_tests {
    use super::*;
    use gpui_kit::TestAppContext;
    use gpui_kit::component::{Theme, ThemeMode};

    #[gpui_kit::test]
    fn reaction_chips_tint_mine_and_never_draw_an_ink_outline(cx: &mut TestAppContext) {
        cx.update(gpui_kit::component::init);
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            cx.update(|cx| {
                Theme::change(mode, None, cx);
                let p = ramflux_desktop_navigation::palette(cx);
                let mine = chip_colours(true, cx);
                let other = chip_colours(false, cx);
                assert_eq!(mine.fill, p.selected, "{mode:?} mine fill");
                assert_eq!(mine.edge, p.line_strong, "{mode:?} mine hairline");
                assert_eq!(mine.count, p.text, "{mode:?} mine count ink");
                assert_eq!(other.fill, p.surface_white, "{mode:?} other fill");
                assert_eq!(other.edge, p.line_soft, "{mode:?} other hairline");
                assert_eq!(other.count, p.secondary, "{mode:?} other count ink");
                // Negative controls: mine must read differently from not-mine,
                // and neither edge may be the ink/accent outline of R4.
                assert_ne!(mine.fill, other.fill, "{mode:?} mine is tinted");
                assert_ne!(mine.edge, p.primary, "{mode:?} no ink outline on mine");
                assert_ne!(other.edge, p.primary, "{mode:?} no ink outline");
            });
        }
    }
}
