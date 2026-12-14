// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Anchored Expression Popover (Stickers + Emoji) above the composer
//! (`STICKER-MEDIA-SPEC-01`).

use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ObjectFit, SharedString, WeakEntity, div, px};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary};

use super::Composer;
use crate::emoji::EmojiCategory;
use crate::i18n::{self, tr};
use crate::stickers::{RecentList, StickerCatalog, StickerEntry};

/// Width of the Expression Popover panel, sized for 5 sticker columns (60 px each + 4 px gaps + 12 px padding).
const POPOVER_WIDTH_PX: f32 = 344.0;
/// Height of the Expression Popover panel.
const POPOVER_HEIGHT_PX: f32 = 368.0;
/// Size of each sticker button in the 5-column grid.
const STICKER_CELL_PX: f32 = 60.0;
/// Size of the transparent WebP sticker preview inside each grid cell.
const STICKER_PREVIEW_PX: f32 = 48.0;
/// Size of each emoji button in the emoji grid.
const EMOJI_CELL_PX: f32 = 36.0;

/// Active top-level tab of the composer Expression Popover.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExpressionTab {
    /// Curated offline open-source sticker packs.
    #[default]
    Stickers,
    /// Categorized Unicode emoji picker.
    Emoji,
}

/// Active sticker pack selector tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StickerPackSelection {
    /// Recently sent stickers (shown only when non-empty).
    Recents,
    /// Specific bundled pack id (`fluent3d`, `blobs`).
    Pack(String),
}

impl Default for StickerPackSelection {
    fn default() -> Self {
        let first = StickerCatalog::bundled()
            .packs()
            .first()
            .map_or_else(|| "fluent3d".to_owned(), |p| p.id.clone());
        Self::Pack(first)
    }
}

/// Active emoji category selector tab.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EmojiCategorySelection {
    /// Recently inserted emojis (shown only when non-empty).
    Recents,
    /// Specific bundled Unicode emoji category.
    #[default]
    Smileys,
    /// Selected category.
    Category(EmojiCategory),
}

impl EmojiCategorySelection {
    fn resolved_category(self) -> Option<EmojiCategory> {
        match self {
            Self::Recents => None,
            Self::Smileys => Some(EmojiCategory::Smileys),
            Self::Category(cat) => Some(cat),
        }
    }
}

/// View-local state of the composer Expression Popover.
#[derive(Debug, Clone, Default)]
pub struct ExpressionState {
    /// Whether the popover is currently open.
    pub open: bool,
    /// Active tab (`Stickers` or `Emoji`).
    pub tab: ExpressionTab,
    /// Selected sticker pack or `Recents`.
    pub sticker_pack: StickerPackSelection,
    /// Selected emoji category or `Recents`.
    pub emoji_category: EmojiCategorySelection,
    /// Most recently sent `(pack_id, sticker_id)` pairs (max 16).
    pub recent_stickers: RecentList<(String, String)>,
    /// Most recently inserted Unicode emojis (max 16).
    pub recent_emojis: RecentList<String>,
}

/// Renders the Expression Popover panel content (tab bar, pack/category strip, and grid).
pub(super) fn render_panel(
    composer: &WeakEntity<Composer>,
    state: &ExpressionState,
    can_send_sticker: bool,
    sticker_disabled_reason: Option<SharedString>,
    cx: &App,
) -> AnyElement {
    let palette = ramflux_desktop_navigation::palette(cx);
    let locale = i18n::locale();
    let header = tab_bar(composer, state.tab, cx);
    let body = match state.tab {
        ExpressionTab::Stickers => {
            stickers_tab(composer, state, &locale, can_send_sticker, sticker_disabled_reason, cx)
        }
        ExpressionTab::Emoji => emoji_tab(composer, state, cx),
    };
    v_flex()
        .id("composer-expression-panel")
        .test_support()
        .w(px(POPOVER_WIDTH_PX))
        .h(px(POPOVER_HEIGHT_PX))
        .gap(space(2.))
        .text_color(palette.text)
        .child(header)
        .child(body)
        .into_any_element()
}

fn tab_bar(composer: &WeakEntity<Composer>, active: ExpressionTab, cx: &App) -> impl IntoElement {
    let palette = ramflux_desktop_navigation::palette(cx);
    let make_tab = |id: &'static str, label_key: &'static str, tab: ExpressionTab| {
        let selected = active == tab;
        let composer = composer.clone();
        let label = tr(label_key);
        Button::new(id)
            .ghost()
            .small()
            .flex_1()
            .rounded(px(palette.radius_md))
            .bg(if selected { palette.selected } else { cx.theme().transparent })
            .text_color(if selected { palette.text } else { palette.secondary })
            .accessibility_label(label.clone())
            .label(label)
            .on_click(move |_, _, cx| {
                composer.update(cx, |c, cx| c.set_expression_tab(tab, cx)).ok();
            })
    };
    h_flex()
        .w_full()
        .gap(space(1.))
        .p(px(2.0))
        .rounded(px(palette.radius_md))
        .bg(palette.surface)
        .child(make_tab(
            "expression-tab-stickers",
            "composer.expression.stickers",
            ExpressionTab::Stickers,
        ))
        .child(make_tab("expression-tab-emoji", "composer.expression.emoji", ExpressionTab::Emoji))
}

fn stickers_tab(
    composer: &WeakEntity<Composer>,
    state: &ExpressionState,
    locale: &str,
    can_send_sticker: bool,
    disabled_reason: Option<SharedString>,
    cx: &App,
) -> AnyElement {
    let catalog = StickerCatalog::bundled();
    let palette = ramflux_desktop_navigation::palette(cx);
    let hover_bg = cx.theme().secondary_hover;
    let border_color = cx.theme().border;
    let has_recents = !state.recent_stickers.is_empty();

    let mut strip = h_flex()
        .id("expression-pack-strip")
        .test_support()
        .w_full()
        .gap(space(1.))
        .pb(space(1.))
        .border_b_1()
        .border_color(border_color);

    if has_recents {
        let selected = state.sticker_pack == StickerPackSelection::Recents;
        let composer = composer.clone();
        let label = tr("composer.expression.recents");
        strip = strip.child(
            Button::new("expression-pack-recents")
                .ghost()
                .xsmall()
                .rounded(px(palette.radius_sm))
                .bg(if selected { palette.selected } else { cx.theme().transparent })
                .icon(Icon::new(IconName::Clock).small())
                .accessibility_label(label.clone())
                .tooltip(label)
                .on_click(move |_, _, cx| {
                    composer
                        .update(cx, |c, cx| {
                            c.set_sticker_pack(StickerPackSelection::Recents, cx);
                        })
                        .ok();
                }),
        );
    }

    for pack in catalog.packs() {
        let pack_id = pack.id.clone();
        let selected = state.sticker_pack == StickerPackSelection::Pack(pack_id.clone());
        let pack_name = SharedString::from(pack.name(locale).to_owned());
        let composer = composer.clone();
        let icon = pack.icon_sticker().map(|s| {
            gpui_kit::img(s.preview_image())
                .size(px(18.0))
                .object_fit(ObjectFit::Contain)
                .flex_none()
        });
        strip = strip.child(
            div()
                .id(SharedString::from(format!("expression-pack-{pack_id}")))
                .test_support()
                .aria_label(pack_name.clone())
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(space(1.))
                .px(space(2.))
                .py(px(4.0))
                .rounded(px(palette.radius_sm))
                .bg(if selected { palette.selected } else { cx.theme().transparent })
                .hover(move |s| s.bg(hover_bg))
                .text_size(text_secondary())
                .text_color(if selected { palette.text } else { palette.secondary })
                .children(icon)
                .child(pack_name)
                .on_click(move |_, _, cx| {
                    let target = StickerPackSelection::Pack(pack_id.clone());
                    composer.update(cx, |c, cx| c.set_sticker_pack(target, cx)).ok();
                }),
        );
    }

    let entries: Vec<&StickerEntry> = match &state.sticker_pack {
        StickerPackSelection::Recents if has_recents => state
            .recent_stickers
            .items()
            .iter()
            .filter_map(|(pack_id, sticker_id)| catalog.sticker(pack_id, sticker_id))
            .collect(),
        StickerPackSelection::Pack(pack_id) => catalog
            .pack(pack_id)
            .or_else(|| catalog.packs().first())
            .map(|p| p.stickers.iter().collect())
            .unwrap_or_default(),
        StickerPackSelection::Recents => {
            catalog.packs().first().map(|p| p.stickers.iter().collect()).unwrap_or_default()
        }
    };

    let notice = (!can_send_sticker).then(|| {
        let text =
            disabled_reason.unwrap_or_else(|| tr("composer.expression.stickers_unavailable"));
        div()
            .id("expression-stickers-disabled")
            .test_support()
            .text_size(text_caption())
            .text_color(palette.secondary)
            .child(text)
    });

    let cells = entries.into_iter().map(|entry| {
        let pack_id = entry.pack_id.clone();
        let sticker_id = entry.id.clone();
        let label = SharedString::from(entry.label(locale).to_owned());
        let tooltip_label = label.clone();
        let composer = composer.clone();
        div()
            .id(SharedString::from(format!("expression-sticker-{pack_id}-{sticker_id}")))
            .test_support()
            .aria_label(label)
            .w(px(STICKER_CELL_PX))
            .h(px(STICKER_CELL_PX))
            .rounded(px(palette.radius_md))
            .flex()
            .items_center()
            .justify_center()
            .when(can_send_sticker, |cell| {
                cell.cursor_pointer().hover(move |s| s.bg(hover_bg)).on_click(
                    move |_, window, cx| {
                        composer
                            .update(cx, |c, cx| c.send_sticker(&pack_id, &sticker_id, window, cx))
                            .ok();
                    },
                )
            })
            .when(!can_send_sticker, |cell| cell.opacity(0.45))
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(tooltip_label.clone()).build(window, cx)
            })
            .child(
                gpui_kit::img(entry.preview_image())
                    .size(px(STICKER_PREVIEW_PX))
                    .object_fit(ObjectFit::Contain),
            )
    });

    let grid = div()
        .id("expression-sticker-grid")
        .test_support()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .child(h_flex().w_full().flex_wrap().gap(px(4.0)).children(cells));

    v_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .gap(space(1.))
        .child(strip)
        .children(notice)
        .child(grid)
        .into_any_element()
}

fn emoji_tab(composer: &WeakEntity<Composer>, state: &ExpressionState, cx: &App) -> AnyElement {
    let palette = ramflux_desktop_navigation::palette(cx);
    let hover_bg = cx.theme().secondary_hover;
    let border_color = cx.theme().border;
    let has_recents = !state.recent_emojis.is_empty();

    let mut strip = h_flex()
        .id("expression-emoji-strip")
        .test_support()
        .w_full()
        .gap(space(1.))
        .pb(space(1.))
        .border_b_1()
        .border_color(border_color);

    if has_recents {
        let selected = state.emoji_category == EmojiCategorySelection::Recents;
        let composer = composer.clone();
        let label = tr("composer.expression.recents");
        strip = strip.child(
            Button::new("expression-emoji-cat-recents")
                .ghost()
                .xsmall()
                .rounded(px(palette.radius_sm))
                .bg(if selected { palette.selected } else { cx.theme().transparent })
                .icon(Icon::new(IconName::Clock).small())
                .accessibility_label(label.clone())
                .tooltip(label)
                .on_click(move |_, _, cx| {
                    composer
                        .update(cx, |c, cx| {
                            c.set_emoji_category(EmojiCategorySelection::Recents, cx);
                        })
                        .ok();
                }),
        );
    }

    let active_cat = state.emoji_category.resolved_category();
    for (index, category) in EmojiCategory::ALL.into_iter().enumerate() {
        let selected = active_cat == Some(category)
            && (state.emoji_category != EmojiCategorySelection::Recents || !has_recents);
        let label = tr(category.label_key());
        let tooltip_label = label.clone();
        let glyph = SharedString::from(category.icon_emoji());
        let composer = composer.clone();
        strip = strip.child(
            div()
                .id(SharedString::from(format!("expression-emoji-cat-{index}")))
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
                    gpui_kit::component::tooltip::Tooltip::new(tooltip_label.clone())
                        .build(window, cx)
                })
                .child(glyph)
                .on_click(move |_, _, cx| {
                    composer
                        .update(cx, |c, cx| {
                            c.set_emoji_category(EmojiCategorySelection::Category(category), cx);
                        })
                        .ok();
                }),
        );
    }

    let emojis: Vec<SharedString> = match state.emoji_category {
        EmojiCategorySelection::Recents if has_recents => {
            state.recent_emojis.items().iter().cloned().map(SharedString::from).collect()
        }
        other => other
            .resolved_category()
            .unwrap_or(EmojiCategory::Smileys)
            .emojis()
            .iter()
            .copied()
            .map(SharedString::from)
            .collect(),
    };

    let cells = emojis.into_iter().enumerate().map(|(index, emoji)| {
        let click_emoji = emoji.clone();
        let composer = composer.clone();
        div()
            .id(SharedString::from(format!("expression-emoji-{index}")))
            .test_support()
            .aria_label(emoji.clone())
            .cursor_pointer()
            .w(px(EMOJI_CELL_PX))
            .h(px(EMOJI_CELL_PX))
            .rounded(px(palette.radius_sm))
            .flex()
            .items_center()
            .justify_center()
            .hover(move |s| s.bg(hover_bg))
            .text_size(px(20.0))
            .child(emoji)
            .on_click(move |_, window, cx| {
                composer.update(cx, |c, cx| c.insert_emoji(&click_emoji, window, cx)).ok();
            })
    });

    let grid = div()
        .id("expression-emoji-grid")
        .test_support()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .child(h_flex().w_full().flex_wrap().gap(px(4.0)).children(cells));

    v_flex().flex_1().min_h_0().w_full().gap(space(1.)).child(strip).child(grid).into_any_element()
}
