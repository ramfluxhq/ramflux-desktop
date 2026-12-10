// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Safe, pure-Rust Markdown block and inline parser + GPUI renderer for chat
//! messages and simple card `Text` nodes.
//!
//! All text is treated as untrusted data: no HTML is parsed, links are only
//! styled when they use `http://` or `https://` without embedded credentials,
//! and card `Text` nodes follow `CARD-RENDER-SPEC-01 §4.1` (bold, italic,
//! inline code, and bullet lists only — no headings, links, or images).

use std::ops::Range;
use std::time::Duration;

use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme as _, IconName, Sizable as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClipboardItem, FontStyle, FontWeight, HighlightStyle, Hsla, IntoElement,
    SharedString, StyledText, UnderlineStyle, Window, div, px,
};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, h_flex};
use ramflux_desktop_navigation::palette;
use ramflux_desktop_navigation::scale::{design_px, space, text_caption, text_secondary};

use crate::i18n::tr;
use crate::ids::domain_id;
use crate::style::DesignButton as _;

/// Column alignment in a GFM table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableAlign {
    Start,
    Center,
    End,
}

/// A parsed block-level Markdown node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Heading { level: u8, text: String },
    Paragraph { text: String },
    Quote { lines: Vec<String> },
    ListItem { marker: Option<String>, text: String },
    HorizontalRule,
    Table { headers: Vec<String>, aligns: Vec<TableAlign>, rows: Vec<Vec<String>> },
    Code { language: String, code: String },
}

/// Style kind for an inline Markdown run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InlineStyle {
    Bold,
    Italic,
    Code,
    Link,
}

/// Parsed inline text with byte ranges for styled runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineStyled {
    pub plain: String,
    pub runs: Vec<(Range<usize>, InlineStyle)>,
}

/// Returns `true` when `text` contains block-level Markdown syntax (headings,
/// fenced code blocks, GFM tables, blockquotes, lists, or horizontal rules).
pub fn has_block_markdown_syntax(text: &str) -> bool {
    let lines: Vec<&str> = text.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            return true;
        }
        if is_horizontal_rule(trimmed) {
            return true;
        }
        if parse_heading(line).is_some() {
            return true;
        }
        if trimmed.starts_with("> ") || trimmed == ">" {
            return true;
        }
        if parse_unordered_item(trimmed).is_some() || parse_ordered_item(trimmed).is_some() {
            return true;
        }
        if trimmed.contains('|')
            && i + 1 < lines.len()
            && parse_table_separator(lines[i + 1]).is_some()
        {
            return true;
        }
    }
    false
}

/// Returns `true` when `text` contains Markdown block or inline syntax that
/// benefits from rich rendering. Plain prose and expressions like `2 * 3 * 4`
/// return `false` so existing plain-message rendering is preserved.
pub fn has_markdown_syntax(text: &str) -> bool {
    has_block_markdown_syntax(text) || has_inline_markdown(text, true)
}

/// Returns `true` when a chat message should use the Markdown renderer:
/// always for block-level Markdown, and also for inline-only Markdown when
/// authored by an agent (so plain human messages with literal `**...**` keep
/// native `Textarea` selection).
pub fn should_render_markdown(text: &str, is_agent: bool) -> bool {
    if is_agent { has_markdown_syntax(text) } else { has_block_markdown_syntax(text) }
}

/// Returns `true` when `text` contains simple inline Markdown (`**bold**`,
/// `*italic*`, `` `code` ``, or bullet lists) supported in card `Text` nodes.
pub fn has_card_markdown(text: &str) -> bool {
    for line in text.lines() {
        if parse_unordered_item(line.trim()).is_some() {
            return true;
        }
    }
    has_inline_markdown(text, false)
}

fn has_inline_markdown(text: &str, allow_links: bool) -> bool {
    let parsed = parse_inline(text, allow_links);
    !parsed.runs.is_empty()
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !matches!(first, '-' | '*' | '_') {
        return false;
    }
    let mut count = 1usize;
    for ch in chars {
        if ch == first {
            count += 1;
        } else if !ch.is_whitespace() {
            return false;
        }
    }
    count >= 3
}

fn parse_heading(line: &str) -> Option<(u8, &str)> {
    let trimmed = line.trim_start();
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    let text = rest.strip_prefix(' ')?.trim();
    if text.is_empty() {
        return None;
    }
    Some((hashes as u8, text))
}

fn parse_unordered_item(trimmed: &str) -> Option<&str> {
    let rest = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))?;
    let text = rest.trim();
    if text.is_empty() { None } else { Some(text) }
}

fn parse_ordered_item(trimmed: &str) -> Option<(&str, &str)> {
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || digits > 4 {
        return None;
    }
    let after_digits = &trimmed[digits..];
    let rest = after_digits.strip_prefix(". ")?;
    let text = rest.trim();
    if text.is_empty() {
        return None;
    }
    Some((&trimmed[..=digits], text))
}

fn split_table_row(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let trimmed = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let trimmed = trimmed.strip_suffix('|').unwrap_or(trimmed);
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut chars = trimmed.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.peek() == Some(&'|') {
            current.push('|');
            let _ = chars.next();
        } else if ch == '|' {
            cells.push(current.trim().to_owned());
            current.clear();
        } else {
            current.push(ch);
        }
    }
    cells.push(current.trim().to_owned());
    cells
}

fn parse_table_separator(line: &str) -> Option<Vec<TableAlign>> {
    let trimmed = line.trim();
    if !trimmed.contains('|') && !trimmed.contains('-') {
        return None;
    }
    let cells = split_table_row(trimmed);
    if cells.is_empty() {
        return None;
    }
    let mut aligns = Vec::with_capacity(cells.len());
    for cell in cells {
        let left = cell.starts_with(':');
        let right = cell.ends_with(':');
        let inner = cell.trim_matches(':');
        if inner.len() < 3 || !inner.bytes().all(|b| b == b'-') {
            return None;
        }
        let align = match (left, right) {
            (true, true) => TableAlign::Center,
            (false, true) => TableAlign::End,
            _ => TableAlign::Start,
        };
        aligns.push(align);
    }
    Some(aligns)
}

/// Parses `text` into a list of Markdown blocks.
pub fn parse_blocks(text: &str) -> Vec<Block> {
    let normalized = text.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if let Some(fence) = trimmed.strip_prefix("```") {
            let language = fence.trim().to_ascii_lowercase();
            let mut code_lines = Vec::new();
            i += 1;
            while i < lines.len() && !lines[i].trim().starts_with("```") {
                code_lines.push(lines[i]);
                i += 1;
            }
            blocks.push(Block::Code { language, code: code_lines.join("\n") });
        } else if is_horizontal_rule(trimmed) {
            blocks.push(Block::HorizontalRule);
        } else if trimmed.contains('|')
            && i + 1 < lines.len()
            && let Some(aligns) = parse_table_separator(lines[i + 1])
        {
            let headers = split_table_row(trimmed);
            i += 1;
            let mut rows = Vec::new();
            while i + 1 < lines.len() {
                let next_trimmed = lines[i + 1].trim();
                if next_trimmed.is_empty() || !next_trimmed.contains('|') {
                    break;
                }
                i += 1;
                rows.push(split_table_row(next_trimmed));
            }
            blocks.push(Block::Table { headers, aligns, rows });
        } else if let Some((level, heading_text)) = parse_heading(line) {
            blocks.push(Block::Heading { level, text: heading_text.to_owned() });
        } else if trimmed.starts_with("> ") || trimmed == ">" {
            let mut quote_lines = Vec::new();
            loop {
                let cur = lines[i].trim();
                let stripped = cur
                    .strip_prefix("> ")
                    .or_else(|| cur.strip_prefix('>'))
                    .unwrap_or(cur)
                    .to_owned();
                quote_lines.push(stripped);
                if i + 1 < lines.len() {
                    let next = lines[i + 1].trim();
                    if next.starts_with("> ") || next == ">" {
                        i += 1;
                        continue;
                    }
                }
                break;
            }
            blocks.push(Block::Quote { lines: quote_lines });
        } else if let Some(item_text) = parse_unordered_item(trimmed) {
            blocks.push(Block::ListItem { marker: None, text: item_text.to_owned() });
        } else if let Some((marker, item_text)) = parse_ordered_item(trimmed) {
            blocks.push(Block::ListItem {
                marker: Some(marker.to_owned()),
                text: item_text.to_owned(),
            });
        } else if !trimmed.is_empty() {
            let mut para_lines = vec![line];
            while i + 1 < lines.len() {
                let next = lines[i + 1];
                let next_trimmed = next.trim();
                if next_trimmed.is_empty()
                    || next_trimmed.starts_with("```")
                    || is_horizontal_rule(next_trimmed)
                    || parse_heading(next).is_some()
                    || next_trimmed.starts_with("> ")
                    || next_trimmed == ">"
                    || parse_unordered_item(next_trimmed).is_some()
                    || parse_ordered_item(next_trimmed).is_some()
                    || (next_trimmed.contains('|')
                        && i + 2 < lines.len()
                        && parse_table_separator(lines[i + 2]).is_some())
                {
                    break;
                }
                i += 1;
                para_lines.push(next);
            }
            blocks.push(Block::Paragraph { text: para_lines.join("\n") });
        }
        i += 1;
    }
    blocks
}

fn is_safe_http_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")) else {
        return false;
    };
    if rest.is_empty() || rest.chars().any(char::is_whitespace) {
        return false;
    }
    let authority = rest.split('/').next().unwrap_or_default();
    !authority.is_empty() && !authority.contains('@')
}

/// Parses inline Markdown (`**bold**`, `*italic*`, `` `code` ``, and
/// optionally `[label](https://...)` links) into plain text + style runs.
pub fn parse_inline(text: &str, allow_links: bool) -> InlineStyled {
    let mut plain = String::with_capacity(text.len());
    let mut runs = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        // Inline code: `...`
        if bytes[i] == b'`'
            && let Some(rel_end) = text[i + 1..].find('`')
            && rel_end > 0
            && !text[i + 1..i + 1 + rel_end].contains('\n')
        {
            let content = &text[i + 1..i + 1 + rel_end];
            let start = plain.len();
            plain.push_str(content);
            runs.push((start..plain.len(), InlineStyle::Code));
            i += rel_end + 2;
            continue;
        }

        // Bold: **...**
        if bytes[i..].starts_with(b"**")
            && let Some(rel_end) = text[i + 2..].find("**")
            && rel_end > 0
            && !text[i + 2..i + 2 + rel_end].contains('\n')
        {
            let content = &text[i + 2..i + 2 + rel_end];
            let start = plain.len();
            plain.push_str(content);
            runs.push((start..plain.len(), InlineStyle::Bold));
            i += rel_end + 4;
            continue;
        }

        // Italic: *...* (not adjacent to spaces inside, not **)
        if bytes[i] == b'*'
            && !bytes[i..].starts_with(b"**")
            && let Some(rel_end) = text[i + 1..].find('*')
            && rel_end > 0
        {
            let content = &text[i + 1..i + 1 + rel_end];
            let valid_edges = !content.contains('\n')
                && content.chars().next().is_some_and(|c| !c.is_whitespace())
                && content.chars().last().is_some_and(|c| !c.is_whitespace());
            if valid_edges {
                let start = plain.len();
                plain.push_str(content);
                runs.push((start..plain.len(), InlineStyle::Italic));
                i += rel_end + 2;
                continue;
            }
        }

        // Markdown link: [label](url)
        if allow_links
            && bytes[i] == b'['
            && let Some(close_bracket) = text[i + 1..].find("](")
            && close_bracket > 0
        {
            let label = &text[i + 1..i + 1 + close_bracket];
            let url_start = i + 1 + close_bracket + 2;
            if !label.contains('\n')
                && let Some(close_paren) = text[url_start..].find(')')
            {
                let url = &text[url_start..url_start + close_paren];
                if is_safe_http_url(url) {
                    let start = plain.len();
                    plain.push_str(label);
                    runs.push((start..plain.len(), InlineStyle::Link));
                    i = url_start + close_paren + 1;
                    continue;
                }
            }
        }

        let Some(ch) = text[i..].chars().next() else {
            break;
        };
        plain.push(ch);
        i += ch.len_utf8();
    }

    InlineStyled { plain, runs }
}

fn inline_highlight(style: InlineStyle, foreground: Hsla, code_bg: Hsla) -> HighlightStyle {
    match style {
        InlineStyle::Bold => {
            HighlightStyle { font_weight: Some(FontWeight::SEMIBOLD), ..Default::default() }
        }
        InlineStyle::Italic => {
            HighlightStyle { font_style: Some(FontStyle::Italic), ..Default::default() }
        }
        InlineStyle::Code => HighlightStyle {
            color: Some(foreground),
            background_color: Some(code_bg),
            ..Default::default()
        },
        InlineStyle::Link => HighlightStyle {
            color: Some(foreground),
            underline: Some(UnderlineStyle {
                thickness: px(1.),
                color: Some(foreground),
                wavy: false,
            }),
            ..Default::default()
        },
    }
}

/// Renders inline Markdown into a `StyledText` element.
pub fn render_inline_text(
    text: &str,
    allow_links: bool,
    foreground: Hsla,
    code_bg: Hsla,
) -> AnyElement {
    let parsed = parse_inline(text, allow_links);
    if parsed.runs.is_empty() {
        return div().child(SharedString::from(parsed.plain)).into_any_element();
    }
    let highlights: Vec<(Range<usize>, HighlightStyle)> = parsed
        .runs
        .into_iter()
        .map(|(range, style)| (range, inline_highlight(style, foreground, code_bg)))
        .collect();
    StyledText::new(SharedString::from(parsed.plain)).with_highlights(highlights).into_any_element()
}

/// Visual palette context for rendering a chat Markdown message.
#[derive(Clone, Copy)]
pub struct ChatMarkdownStyle {
    pub foreground: Hsla,
    pub muted: Hsla,
    pub outbound: bool,
}

/// Renders a chat message containing Markdown blocks (headings, lists,
/// blockquotes, horizontal rules, GFM tables, and fenced code blocks with a
/// one-click Copy button).
pub fn render_chat_markdown(
    text: &str,
    moment_id: &str,
    style: ChatMarkdownStyle,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let ChatMarkdownStyle { foreground, muted, outbound } = style;
    let p = palette(cx);
    let code_bg = if outbound { p.outgoing_quote } else { p.surface };
    let border_color = if outbound { p.outgoing_meta.opacity(0.35) } else { p.line };
    let soft_border = if outbound { p.outgoing_meta.opacity(0.22) } else { p.line_soft };
    let blocks = parse_blocks(text);

    let mut children: Vec<AnyElement> = Vec::with_capacity(blocks.len());
    for (idx, block) in blocks.into_iter().enumerate() {
        let el = match block {
            Block::Heading { level, text } => {
                let size_px = match level {
                    1 => 18.0,
                    2 => 16.5,
                    _ => 15.0,
                };
                div()
                    .w_full()
                    .pt(space(0.5))
                    .text_size(design_px(size_px))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(foreground)
                    .child(render_inline_text(&text, true, foreground, code_bg))
                    .into_any_element()
            }
            Block::Paragraph { text } => div()
                .w_full()
                .text_color(foreground)
                .child(render_inline_text(&text, true, foreground, code_bg))
                .into_any_element(),
            Block::Quote { lines } => v_flex()
                .w_full()
                .gap(space(0.5))
                .border_start_1()
                .border_color(if outbound { p.outgoing_meta } else { p.line_strong })
                .pad_start(space(3.))
                .text_color(muted)
                .children(lines.into_iter().map(|line| {
                    div().w_full().child(render_inline_text(&line, true, muted, code_bg))
                }))
                .into_any_element(),
            Block::ListItem { marker, text } => {
                let bullet = match marker {
                    Some(m) => div()
                        .flex_none()
                        .font_family(p.font_mono)
                        .text_size(text_secondary())
                        .text_color(muted)
                        .child(m),
                    None => div().flex_none().mt(px(8.)).size(px(4.)).rounded_full().bg(muted),
                };
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_start()
                    .gap(space(2.))
                    .pad_start(space(2.))
                    .child(bullet)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(foreground)
                            .child(render_inline_text(&text, true, foreground, code_bg)),
                    )
                    .into_any_element()
            }
            Block::HorizontalRule => {
                div().w_full().h(px(1.)).my(space(1.)).bg(border_color).into_any_element()
            }
            Block::Table { headers, aligns, rows } => render_markdown_table(
                &format!("{moment_id}-md-table-{idx}"),
                &headers,
                &aligns,
                &rows,
                foreground,
                muted,
                code_bg,
                border_color,
                soft_border,
                cx,
            ),
            Block::Code { language, code } => render_code_block(
                &format!("{moment_id}-md-code-{idx}"),
                &language,
                &code,
                foreground,
                muted,
                code_bg,
                border_color,
                window,
                cx,
            ),
        };
        children.push(el);
    }

    v_flex()
        .id("message-text")
        .w_full()
        .min_w_0()
        .gap(space(2.))
        .children(children)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_markdown_table(
    key: &str,
    headers: &[String],
    aligns: &[TableAlign],
    rows: &[Vec<String>],
    foreground: Hsla,
    muted: Hsla,
    code_bg: Hsla,
    border_color: Hsla,
    soft_border: Hsla,
    cx: &App,
) -> AnyElement {
    let p = palette(cx);
    let col_count = headers.len().max(1);
    let align_cell = |col_idx: usize, cell: gpui_kit::Div| match aligns.get(col_idx) {
        Some(TableAlign::Center) => cell.text_center(),
        Some(TableAlign::End) => cell.text_end(),
        _ => cell.text_start(),
    };

    let header_row =
        h_flex().w_full().bg(code_bg).border_b_1().border_color(border_color).children(
            headers.iter().enumerate().map(|(col_idx, h)| {
                align_cell(
                    col_idx,
                    div()
                        .flex_1()
                        .min_w(design_px(72.0))
                        .px(space(2.))
                        .py(space(1.5))
                        .text_size(text_caption())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(muted)
                        .child(render_inline_text(h, true, muted, code_bg)),
                )
            }),
        );

    let body_rows = rows.iter().enumerate().map(|(row_idx, row)| {
        let is_last = row_idx + 1 == rows.len();
        h_flex().w_full().when(!is_last, |r| r.border_b_1().border_color(soft_border)).children(
            (0..col_count).map(|col_idx| {
                let cell_text = row.get(col_idx).map(String::as_str).unwrap_or_default();
                align_cell(
                    col_idx,
                    div()
                        .flex_1()
                        .min_w(design_px(72.0))
                        .px(space(2.))
                        .py(space(1.5))
                        .text_size(text_caption())
                        .text_color(foreground)
                        .child(render_inline_text(cell_text, true, foreground, code_bg)),
                )
            }),
        )
    });

    div()
        .id(domain_id("md-table", &key))
        .w_full()
        .min_w_0()
        .overflow_x_scroll()
        .rounded(design_px(p.radius_md))
        .border_1()
        .border_color(border_color)
        .child(v_flex().w_full().min_w_0().child(header_row).children(body_rows))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_code_block(
    key: &str,
    language: &str,
    code: &str,
    foreground: Hsla,
    muted: Hsla,
    code_bg: Hsla,
    border_color: Hsla,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let p = palette(cx);
    let copied_state = window.use_keyed_state(domain_id("md-code-copied", &key), cx, |_, _| false);
    let is_copied = *copied_state.read(cx);
    let lang_label: SharedString = if language.is_empty() {
        tr("moment.markdown.code_block")
    } else {
        language.to_owned().into()
    };
    let code_to_copy = code.to_owned();
    let copied_for_click = copied_state.clone();

    let copy_button = Button::new(domain_id("md-code-copy", &key))
        .xsmall()
        .design_quiet(cx)
        .icon(if is_copied { IconName::Check } else { IconName::Copy })
        .label(if is_copied { tr("moment.markdown.copied") } else { tr("moment.markdown.copy") })
        .on_click(move |_, window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(code_to_copy.clone()));
            copied_for_click.update(cx, |flag, cx| {
                *flag = true;
                cx.notify();
            });
            let reset = copied_for_click.clone();
            window
                .spawn(cx, async move |cx| {
                    cx.background_executor().timer(Duration::from_millis(1600)).await;
                    reset.update(cx, |flag, cx| {
                        *flag = false;
                        cx.notify();
                    });
                })
                .detach();
        });

    v_flex()
        .id(domain_id("md-code", &key))
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .rounded(design_px(p.radius_md))
        .border_1()
        .border_color(border_color)
        .bg(code_bg)
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap(space(2.))
                .px(space(3.))
                .py(space(1.))
                .border_b_1()
                .border_color(border_color)
                .child(
                    div()
                        .font_family(p.font_mono)
                        .text_size(text_caption())
                        .text_color(muted)
                        .child(lang_label),
                )
                .child(copy_button),
        )
        .child(
            div()
                .id(domain_id("md-code-body", &key))
                .w_full()
                .min_w_0()
                .overflow_x_scroll()
                .p(space(3.))
                .font_family(p.font_mono)
                .text_size(design_px(13.0))
                .text_color(foreground)
                .child(code.to_owned()),
        )
        .into_any_element()
}

/// Renders simple Markdown for a card `Text` node (`CARD-RENDER-SPEC-01 §4.1`):
/// bold, italic, inline code, and bullet lists; no headings, links, or images.
pub fn render_card_text(text: &str, caption: bool, cx: &App) -> AnyElement {
    let p = palette(cx);
    let size = if caption { text_caption() } else { text_secondary() };
    let color = if caption { cx.theme().muted_foreground } else { cx.theme().foreground };
    if !has_card_markdown(text) {
        return div()
            .w_full()
            .text_size(size)
            .text_color(color)
            .child(text.to_owned())
            .into_any_element();
    }

    let mut items: Vec<AnyElement> = Vec::new();
    for line in text.replace("\r\n", "\n").split('\n') {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(item_text) = parse_unordered_item(trimmed) {
            items.push(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_start()
                    .gap(space(2.))
                    .pad_start(space(2.))
                    .text_size(size)
                    .text_color(color)
                    .child(div().flex_none().mt(px(7.)).size(px(4.)).rounded_full().bg(p.secondary))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(render_inline_text(item_text, false, color, p.surface)),
                    )
                    .into_any_element(),
            );
        } else {
            items.push(
                div()
                    .w_full()
                    .text_size(size)
                    .text_color(color)
                    .child(render_inline_text(line, false, color, p.surface))
                    .into_any_element(),
            );
        }
    }

    v_flex().w_full().gap(space(1.)).children(items).into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_markdown_syntax_without_false_positives_on_plain_prose() {
        assert!(!has_markdown_syntax("Hello world"));
        assert!(!has_markdown_syntax("The answer is 2 * 3 * 4 = 24."));
        assert!(!has_markdown_syntax("#hashtag without space"));
        assert!(!has_markdown_syntax("a | b without separator"));

        assert!(has_markdown_syntax("# Heading"));
        assert!(has_markdown_syntax("```rust\nfn main() {}\n```"));
        assert!(has_markdown_syntax("> Quoted line"));
        assert!(has_markdown_syntax("- First item\n- Second item"));
        assert!(has_markdown_syntax("1. Step one"));
        assert!(has_markdown_syntax("---"));
        assert!(has_markdown_syntax("Use **bold** text"));
        assert!(has_markdown_syntax("Run `cargo test` now"));
        assert!(has_markdown_syntax("This is *italic* text"));
        assert!(has_markdown_syntax("| A | B |\n|---|---|\n| 1 | 2 |"));
    }

    #[test]
    fn parses_blocks_including_code_table_quote_and_lists() {
        let input = "\
# Release Summary

Here is **important** info.

> Verified by CI
> All checks green

- Item A
- Item B
1. Step one

---

| Service | Status | Count |
|:--------|:------:|------:|
| Auth | OK | 42 |

```rust
let x = 1;
```";
        let blocks = parse_blocks(input);
        assert_eq!(blocks.len(), 9);
        assert_eq!(blocks[0], Block::Heading { level: 1, text: "Release Summary".into() });
        assert_eq!(blocks[1], Block::Paragraph { text: "Here is **important** info.".into() });
        assert_eq!(
            blocks[2],
            Block::Quote { lines: vec!["Verified by CI".into(), "All checks green".into()] }
        );
        assert_eq!(blocks[3], Block::ListItem { marker: None, text: "Item A".into() });
        assert_eq!(blocks[4], Block::ListItem { marker: None, text: "Item B".into() });
        assert_eq!(
            blocks[5],
            Block::ListItem { marker: Some("1.".into()), text: "Step one".into() }
        );
        assert_eq!(blocks[6], Block::HorizontalRule);
        assert_eq!(
            blocks[7],
            Block::Table {
                headers: vec!["Service".into(), "Status".into(), "Count".into()],
                aligns: vec![TableAlign::Start, TableAlign::Center, TableAlign::End],
                rows: vec![vec!["Auth".into(), "OK".into(), "42".into()]],
            }
        );
        assert_eq!(blocks[8], Block::Code { language: "rust".into(), code: "let x = 1;".into() });
    }

    #[test]
    fn inline_parser_handles_styles_and_rejects_unsafe_links() {
        let styled = parse_inline(
            "See **bold**, *em*, `code`, [ok](https://example.com) and [bad](javascript:alert(1))",
            true,
        );
        assert_eq!(styled.plain, "See bold, em, code, ok and [bad](javascript:alert(1))");
        assert_eq!(styled.runs.len(), 4);
        assert_eq!(styled.runs[0].1, InlineStyle::Bold);
        assert_eq!(styled.runs[1].1, InlineStyle::Italic);
        assert_eq!(styled.runs[2].1, InlineStyle::Code);
        assert_eq!(styled.runs[3].1, InlineStyle::Link);

        let card_styled = parse_inline("Click [link](https://example.com) **now**", false);
        assert_eq!(card_styled.plain, "Click [link](https://example.com) now");
        assert_eq!(card_styled.runs.len(), 1);
        assert_eq!(card_styled.runs[0].1, InlineStyle::Bold);
    }
}
