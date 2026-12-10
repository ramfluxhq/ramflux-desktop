// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Content nodes: Text (plain), Icon, Image (never loaded), Chart with its
//! table alternative, Table and Task. Values are untrusted and drawn as text.

use std::cmp::Ordering;
use std::time::Duration;

use gpui_kit::component::StyledExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Bounds, ClipboardItem, Corners, Hsla, IntoElement, PathBuilder, SharedString,
    Window, canvas, div, fill, point, px, size,
};
use ramflux_desktop_core::{CardImage, CardNode, JsonValue};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, h_flex, h_flex_ltr};
use ramflux_desktop_navigation::palette;
use ramflux_desktop_navigation::scale::{design_px, space, text_caption, text_secondary};

use super::images::{self, Decoded};
use super::{View, attr_bool, attr_f64, attr_str, attr_text, shown};
use crate::i18n::{tr, tr_args};
use crate::ids::domain_id;
use crate::style::DesignButton as _;

/// A Text node: its `text` with simple inline Markdown (`CARD-RENDER-SPEC-01 §4.1`).
/// Empty text draws nothing.
pub fn text(view: &View<'_>, node: &CardNode, cx: &App) -> AnyElement {
    let _ = view;
    let text = attr_text(node, "text");
    if text.is_empty() {
        return div().into_any_element();
    }
    let caption = attr_str(node, "variant") == Some("caption");
    crate::moments::markdown::render_card_text(&text, caption, cx)
}

/// An Icon by its name (the platform set's common names); unknown names draw
/// the generic info glyph, with the node's label as its accessible name. No
/// name maps to a glyph the host frame or a security notice uses (the shield,
/// the warning triangle), so a card cannot imitate them.
pub fn icon(node: &CardNode, cx: &App) -> AnyElement {
    let name = match attr_str(node, "name").unwrap_or_default() {
        "check" => IconName::Check,
        "close" | "x" => IconName::Close,
        "error" => IconName::CircleX,
        "success" => IconName::CircleCheck,
        "bot" | "agent" => IconName::Bot,
        "user" | "person" => IconName::User,
        "plus" | "add" => IconName::Plus,
        _ => IconName::Info,
    };
    Icon::new(name).small().text_color(cx.theme().muted_foreground).into_any_element()
}

/// An Image (spec 4.15): the box of its variant with the picture the host
/// read through the object API, drawn with `fit`; while the bytes arrive, or
/// when there are none to show, the placeholder box ("Image unavailable" on
/// failure). `description` is the accessible name and the tooltip; a click
/// opens the full view. Nothing is read from the node but its own
/// attributes: no URL, path or data URI.
pub fn image(view: &View<'_>, node: &CardNode, window: &mut Window, cx: &mut App) -> AnyElement {
    let description = attr_text(node, "description");
    let shown = shown_of(view, node, window, cx);
    let (frame, round) = frame(node, cx);
    let frame = frame.id(domain_id("card-image", &node.key)).aria_label(description.clone());
    let frame = if description.is_empty() {
        frame
    } else {
        let tip = SharedString::from(description.clone());
        frame.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
    };
    match shown {
        Shown::Picture(image) => {
            let (local, key) = (view.local.clone(), node.key.clone());
            frame
                .cursor_pointer()
                .child(
                    gpui_kit::img(image.clone())
                        .size_full()
                        .when(round, |picture| picture.rounded_full())
                        .object_fit(fit(node)),
                )
                .on_click(move |_, window, _| {
                    local.borrow_mut().image = Some(key.clone());
                    window.refresh();
                })
                .into_any_element()
        }
        Shown::Waiting => frame
            .bg(cx.theme().muted)
            .child(Icon::new(IconName::Info).small().text_color(cx.theme().muted_foreground))
            .into_any_element(),
        Shown::Unavailable => frame
            .bg(cx.theme().muted)
            .flex_col()
            .gap(space(1.))
            .text_size(text_caption())
            .text_color(cx.theme().muted_foreground)
            .child(Icon::new(IconName::Info).small())
            .child(tr("moment.card.image_unavailable"))
            .into_any_element(),
    }
}

/// The full view of an image (spec 4.15): a dialog over a scrim with the
/// picture fitted with `contain` and its description below. Escape, the close
/// button or a click outside it closes the view.
pub fn image_sheet(view: &View<'_>, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let key = view.local.borrow().image.clone()?;
    let node = view.node(&key)?;
    let description = attr_text(node, "description");
    let Shown::Picture(image) = shown_of(view, node, window, cx) else {
        // The picture is gone (released or not decodable): nothing to show.
        view.local.borrow_mut().image = None;
        return None;
    };
    let focus = window
        .use_keyed_state(domain_id("card-image-view", &key), cx, |_, cx| cx.focus_handle())
        .read(cx)
        .clone();
    let (first, local) = {
        let mut local = view.local.borrow_mut();
        let first = !local.image_focused;
        local.image_focused = true;
        (first, view.local.clone())
    };
    if first {
        let focus = focus.clone();
        window.defer(cx, move |window, cx| window.focus(&focus, cx));
    }
    let close = {
        let local = local.clone();
        move |window: &mut Window| {
            let mut local = local.borrow_mut();
            local.image = None;
            local.image_focused = false;
            window.refresh();
        }
    };
    let (escape, outside, button) = (close.clone(), close.clone(), close);
    Some(
        div()
            .id(domain_id("card-image-sheet", &key))
            .absolute()
            .inset_0()
            .bg(cx.theme().overlay)
            .flex()
            .items_center()
            .justify_center()
            .track_focus(&focus)
            .on_key_down(move |event, window, _| {
                if event.keystroke.key == "escape" {
                    escape(window);
                }
            })
            .on_mouse_down(gpui_kit::MouseButton::Left, move |_, window, _| outside(window))
            .child(
                v_flex()
                    .w(px(480.))
                    .max_w_full()
                    .max_h_full()
                    .gap(space(3.))
                    .p(space(4.))
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().background)
                    .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        // The close button sits at the inline end (a spacer
                        // first, so the row mirrors under a right-to-left locale).
                        h_flex().child(div().flex_1()).child(
                            gpui_kit::component::button::Button::new(domain_id(
                                "card-image-close",
                                &key,
                            ))
                            .small()
                            .label(tr("moment.card.modal_close"))
                            .on_click(move |_, window, _| button(window)),
                        ),
                    )
                    .child(div().w_full().h(px(320.)).child(
                        gpui_kit::img(image).size_full().object_fit(gpui_kit::ObjectFit::Contain),
                    ))
                    .when(!description.is_empty(), |col| {
                        col.child(
                            div()
                                .text_size(text_secondary())
                                .text_color(cx.theme().muted_foreground)
                                .child(description),
                        )
                    }),
            )
            .into_any_element(),
    )
}

/// What `node` draws now (see [`Shown`]): its slot's object, where the bridge
/// has its bytes, and whether they are decoded.
fn shown_of(view: &View<'_>, node: &CardNode, window: &mut Window, cx: &mut App) -> Shown {
    let object = view.tree.host_slots().iter().find_map(|slot| {
        let image = slot.request.get("kind").and_then(JsonValue::as_str) == Some("image")
            && slot.key == node.key;
        let attachment = slot.request.get("attachment")?;
        (image && attachment.get("retrieval").and_then(JsonValue::as_str) == Some("object"))
            .then(|| attachment.get("object_id").and_then(JsonValue::as_str))
            .flatten()
    });
    // A slot with no object selector never has a picture.
    match object {
        None => Shown::Unavailable,
        Some(object) => match view.images.get(object) {
            None | Some(CardImage::Loading) => Shown::Waiting,
            Some(CardImage::Unavailable) => Shown::Unavailable,
            Some(CardImage::Ready { path, width, height }) => {
                match images::lookup(path, *width, *height, window, cx) {
                    Decoded::Ready(image) => Shown::Picture(image),
                    Decoded::Pending => Shown::Waiting,
                    Decoded::Failed => Shown::Unavailable,
                }
            }
        },
    }
}

/// What an Image node draws.
enum Shown {
    /// The decoded picture.
    Picture(std::sync::Arc<gpui_kit::RenderImage>),
    /// The bytes are on their way or being decoded.
    Waiting,
    /// "Image unavailable".
    Unavailable,
}

/// The box of an image variant (spec 4.15) and whether it is a circle.
fn frame(node: &CardNode, cx: &App) -> (gpui_kit::Div, bool) {
    let radius = cx.theme().radius;
    let base = div().flex().items_center().justify_center().overflow_hidden();
    match attr_str(node, "variant").unwrap_or("mediumFeature") {
        "icon" => (base.size(px(24.)).rounded(px(4.)), false),
        "avatar" => (base.size(px(40.)).rounded_full(), true),
        "smallFeature" => (base.size(px(96.)).rounded(radius), false),
        "largeFeature" => {
            (base.w_full().max_h(px(420.)).aspect_ratio(4.0 / 3.0).rounded(radius), false)
        }
        "header" => (base.w_full().max_h(px(240.)).aspect_ratio(2.0).rounded(radius), false),
        _ => (base.w_full().max_h(px(280.)).aspect_ratio(16.0 / 9.0).rounded(radius), false),
    }
}

/// The node's `fit` (default `fill`).
fn fit(node: &CardNode) -> gpui_kit::ObjectFit {
    match attr_str(node, "fit") {
        Some("contain") => gpui_kit::ObjectFit::Contain,
        Some("cover") => gpui_kit::ObjectFit::Cover,
        Some("scaleDown" | "scale-down") => gpui_kit::ObjectFit::ScaleDown,
        Some("none") => gpui_kit::ObjectFit::None,
        _ => gpui_kit::ObjectFit::Fill,
    }
}

/// Computes a clean upper bound for a chart Y-axis (4 intervals).
fn nice_axis_upper(raw_max: f64) -> f64 {
    if !raw_max.is_finite() || raw_max <= 0.0 {
        return 1.0;
    }
    let rough_step = raw_max / 4.0;
    let pow = 10_f64.powf(rough_step.log10().floor());
    let frac = rough_step / pow;
    let nice_frac = if frac <= 1.0 {
        1.0
    } else if frac <= 2.0 {
        2.0
    } else if frac <= 2.5 {
        2.5
    } else if frac <= 5.0 {
        5.0
    } else {
        10.0
    };
    nice_frac * pow * 4.0
}

/// Formats a numeric axis tick with compact `K` / `M` suffixes.
fn format_axis_number(value: f64) -> String {
    if !value.is_finite() {
        return "0".to_owned();
    }
    let abs = value.abs();
    if abs >= 1_000_000.0 {
        let s = format!("{:.1}", value / 1_000_000.0);
        return format!("{}M", s.strip_suffix(".0").unwrap_or(&s));
    }
    if abs >= 1_000.0 {
        let s = format!("{:.1}", value / 1_000.0);
        return format!("{}K", s.strip_suffix(".0").unwrap_or(&s));
    }
    if (value - value.round()).abs() < 1e-6 {
        return format!("{}", value.round() as i64);
    }
    let s = format!("{value:.1}");
    s.strip_suffix(".0").unwrap_or(&s).to_owned()
}

/// Formats a scaled chart value with its optional `unit`.
fn format_chart_value(value: f64, unit: &str) -> String {
    let num = if !value.is_finite() {
        "0".to_owned()
    } else if (value - value.round()).abs() < 1e-6 {
        format!("{}", value.round() as i64)
    } else {
        let s = format!("{value:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    };
    if unit.is_empty() { num } else { format!("{num} {unit}") }
}

/// Palette of six chart colors from the active theme.
fn chart_palette(p: &ramflux_desktop_navigation::generated::rf_tokens::RFTheme) -> [Hsla; 6] {
    [p.chart_1, p.chart_2, p.chart_3, p.chart_4, p.chart_5, p.chart_6]
}

/// Resolves a series's 0-based palette slot (`0..6`) from its optional 1-based
/// `tone` (`1..=6`), falling back to `idx % 6`.
fn resolve_series_tone(tone: Option<u64>, idx: usize) -> usize {
    match tone {
        Some(t) if (1..=6).contains(&t) => (t - 1) as usize,
        _ => idx % 6,
    }
}

/// One parsed series in a card `Chart`.
#[derive(Debug, Clone, PartialEq)]
struct ChartSeries {
    label: String,
    tone: Option<u64>,
    points: Vec<(String, f64)>,
}

/// One slice of a `pie` or `donut` chart.
#[derive(Debug, Clone, PartialEq)]
struct PieSlice {
    index: usize,
    label: String,
    value: f64,
    share: f64,
    start_angle: f64,
    sweep_angle: f64,
}

/// Computes normalized pie/donut slices and their total from non-negative values.
fn compute_pie_slices(points: &[(String, f64)]) -> (f64, Vec<PieSlice>) {
    let total: f64 =
        points.iter().map(|(_, v)| if v.is_finite() && *v > 0.0 { *v } else { 0.0 }).sum();
    if !total.is_finite() || total <= 0.0 {
        return (0.0, Vec::new());
    }
    let mut start = 0.0_f64;
    let mut slices = Vec::with_capacity(points.len());
    for (index, (label, raw)) in points.iter().enumerate() {
        let value = if raw.is_finite() && *raw > 0.0 { *raw } else { 0.0 };
        let share = value / total;
        let sweep = share * std::f64::consts::TAU;
        slices.push(PieSlice {
            index,
            label: label.clone(),
            value,
            share,
            start_angle: start,
            sweep_angle: sweep,
        });
        start += sweep;
    }
    (total, slices)
}

/// Formats a `0..=1` share as a compact percentage string.
fn format_share_pct(share: f64) -> String {
    let pct = if share.is_finite() { (share * 100.0).clamp(0.0, 100.0) } else { 0.0 };
    if (pct - pct.round()).abs() < 0.05 {
        format!("{}%", pct.round() as i64)
    } else {
        format!("{pct:.1}%")
    }
}

/// Builds a filled arc wedge (pie) or annular sector (donut) path.
fn build_arc_sector_path(
    cx: f32,
    cy: f32,
    outer_r: f32,
    inner_r: f32,
    start_angle: f64,
    sweep_angle: f64,
) -> Option<gpui_kit::Path<gpui_kit::Pixels>> {
    if sweep_angle <= 1e-6 || outer_r <= 0.0 {
        return None;
    }
    let steps = ((sweep_angle / std::f64::consts::TAU) * 64.0).ceil().clamp(6.0, 64.0) as usize;
    let pt = |angle: f64, r: f32| {
        let x = cx + r * (angle.sin() as f32);
        let y = cy - r * (angle.cos() as f32);
        point(px(x), px(y))
    };
    let mut pb = PathBuilder::fill();
    if inner_r <= 0.5 {
        if sweep_angle >= std::f64::consts::TAU - 1e-5 {
            pb.move_to(pt(0.0, outer_r));
            for step in 1..=steps {
                let a = std::f64::consts::TAU * (step as f64 / steps as f64);
                pb.line_to(pt(a, outer_r));
            }
        } else {
            pb.move_to(point(px(cx), px(cy)));
            for step in 0..=steps {
                let a = start_angle + sweep_angle * (step as f64 / steps as f64);
                pb.line_to(pt(a, outer_r));
            }
        }
        pb.close();
    } else {
        pb.move_to(pt(start_angle, outer_r));
        for step in 1..=steps {
            let a = start_angle + sweep_angle * (step as f64 / steps as f64);
            pb.line_to(pt(a, outer_r));
        }
        for step in (0..=steps).rev() {
            let a = start_angle + sweep_angle * (step as f64 / steps as f64);
            pb.line_to(pt(a, inner_r));
        }
        pb.close();
    }
    pb.build().ok()
}

/// Computes `(y_min, y_max)` for the chart series values.
fn chart_bounds(series: &[ChartSeries]) -> (f64, f64) {
    let mut min_val = 0.0_f64;
    let mut max_val = 0.0_f64;
    for row in series {
        for (_, v) in &row.points {
            if v.is_finite() {
                if *v > max_val {
                    max_val = *v;
                }
                if *v < min_val {
                    min_val = *v;
                }
            }
        }
    }
    if (max_val - min_val).abs() < f64::EPSILON {
        max_val = min_val + 1.0;
    }
    if min_val >= 0.0 {
        let upper = nice_axis_upper(max_val * 1.08);
        (0.0, if upper > 0.0 { upper } else { 1.0 })
    } else {
        let upper = if max_val > 0.0 { nice_axis_upper(max_val * 1.08) } else { 0.0 };
        let lower = -nice_axis_upper(min_val.abs() * 1.08);
        (lower, if upper > lower { upper } else { lower + 1.0 })
    }
}

/// A Chart (`CARD-RENDER-SPEC-01 §4.18` + `rf-card-v1` 1:4): real `line`,
/// grouped `bar`, `pie`, or `donut` plot with 6-tone `chart_1`..`chart_6`
/// palette, up to 6 series / 32 points, `value / scale` divisor, nice Y-axis
/// ticks + gridlines, hover/click readout strip, and a Chart / Table toggle.
pub fn chart(view: &View<'_>, node: &CardNode, window: &mut Window, cx: &mut App) -> AnyElement {
    let _ = window;
    let p = palette(cx);
    let kind = attr_str(node, "kind").unwrap_or("bar");
    let is_line = kind == "line";
    let is_pie = kind == "pie" || kind == "donut";
    let is_donut = kind == "donut";
    let unit = attr_text(node, "unit");
    let raw_scale = attr_f64(node, "scale").unwrap_or(1.0);
    let scale = if raw_scale.is_finite() && raw_scale > 0.0 { raw_scale } else { 1.0 };

    let series: Vec<ChartSeries> = node
        .attrs
        .get("series")
        .and_then(JsonValue::as_array)
        .map(|rows| {
            rows.iter()
                .map(|row| {
                    let label =
                        shown(row.get("label").and_then(JsonValue::as_str).unwrap_or_default());
                    let tone = row.get("tone").and_then(JsonValue::as_u64);
                    let points = row
                        .get("points")
                        .and_then(JsonValue::as_array)
                        .map(|ps| {
                            ps.iter()
                                .filter_map(|pt| {
                                    let name = shown(pt.get("label")?.as_str()?);
                                    let raw = pt.get("value")?.as_f64()?;
                                    Some((name, raw / scale))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    ChartSeries { label, tone, points }
                })
                .collect()
        })
        .unwrap_or_default();

    let labels: Vec<String> = series
        .iter()
        .max_by_key(|row| row.points.len())
        .map(|row| row.points.iter().map(|(name, _)| name.clone()).collect())
        .unwrap_or_default();

    if series.is_empty() || labels.is_empty() {
        return div()
            .w_full()
            .h(px(96.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(design_px(p.radius_md))
            .bg(p.surface)
            .text_size(text_caption())
            .text_color(p.secondary)
            .child(tr("moment.card.chart_empty"))
            .into_any_element();
    }

    let palette_colors = chart_palette(&p);
    let color_of = |s_idx: usize| -> Hsla {
        let tone = series.get(s_idx).and_then(|s| s.tone);
        palette_colors[resolve_series_tone(tone, s_idx)]
    };

    let table_mode = view.local.borrow().chart_table.contains(&node.key);
    let hovered =
        view.local.borrow().chart_hover.get(&node.key).copied().filter(|&i| i < labels.len());

    let toggle_local = view.local.clone();
    let toggle_key = node.key.clone();
    let toggle_btn = Button::new(domain_id("card-chart-toggle", &node.key))
        .xsmall()
        .design_secondary(cx)
        .design_label(if table_mode {
            tr("moment.card.chart_show_chart")
        } else {
            tr("moment.card.chart_show_table")
        })
        .on_click(move |_, window, _| {
            let mut local = toggle_local.borrow_mut();
            if local.chart_table.contains(&toggle_key) {
                local.chart_table.remove(&toggle_key);
            } else {
                local.chart_table.insert(toggle_key.clone());
            }
            window.refresh();
        });

    if is_pie {
        let points = series.first().map(|s| s.points.as_slice()).unwrap_or(&[]);
        let (total, slices) = compute_pie_slices(points);
        if slices.is_empty() {
            return div()
                .w_full()
                .h(px(96.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(design_px(p.radius_md))
                .bg(p.surface)
                .text_size(text_caption())
                .text_color(p.secondary)
                .child(tr("moment.card.chart_empty"))
                .into_any_element();
        }

        let active_slice = hovered.and_then(|idx| slices.get(idx));
        let pie_header_left: AnyElement = if let Some(slice) = active_slice {
            let color = palette_colors[slice.index % 6];
            h_flex()
                .flex_wrap()
                .items_center()
                .gap(space(2.))
                .px(space(2.))
                .py(space(0.5))
                .rounded(design_px(p.radius_chip))
                .border_1()
                .border_color(p.line)
                .bg(p.surface)
                .text_size(text_caption())
                .child(div().size(px(8.)).rounded_full().bg(color))
                .child(div().font_semibold().text_color(p.text).child(slice.label.clone()))
                .child(
                    div()
                        .font_family(p.font_mono)
                        .font_semibold()
                        .text_color(p.text)
                        .child(format_chart_value(slice.value, &unit)),
                )
                .child(
                    div()
                        .font_family(p.font_mono)
                        .text_color(p.secondary)
                        .child(format_share_pct(slice.share)),
                )
                .into_any_element()
        } else {
            let title = series.first().map(|s| s.label.clone()).unwrap_or_default();
            h_flex()
                .flex_wrap()
                .items_center()
                .gap(space(2.))
                .text_size(text_caption())
                .when(!title.is_empty(), |row| {
                    row.child(div().font_semibold().text_color(p.text).child(title))
                })
                .child(
                    div()
                        .font_family(p.font_mono)
                        .text_color(p.secondary)
                        .child(format_chart_value(total, &unit)),
                )
                .into_any_element()
        };

        let header = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap(space(2.))
            .child(div().flex_1().min_w_0().child(pie_header_left))
            .child(toggle_btn);

        if table_mode {
            let header_row = h_flex()
                .w_full()
                .gap(space(2.))
                .px(space(2.))
                .py(space(1.5))
                .bg(p.surface)
                .border_b_1()
                .border_color(p.line)
                .text_size(text_caption())
                .font_semibold()
                .text_color(p.secondary)
                .child(div().flex_1().child(tr("moment.card.chart_point")))
                .child(div().flex_1().text_end().child(if unit.is_empty() {
                    series.first().map(|s| s.label.clone()).unwrap_or_default()
                } else {
                    unit.clone()
                }))
                .child(div().w(design_px(56.0)).text_end().child(tr("moment.card.chart_share")));

            let body_rows = slices.iter().enumerate().map(|(row_idx, slice)| {
                let is_last = row_idx + 1 == slices.len();
                let color = palette_colors[slice.index % 6];
                h_flex()
                    .w_full()
                    .gap(space(2.))
                    .px(space(2.))
                    .py(space(1.5))
                    .when(!is_last, |r| r.border_b_1().border_color(p.line_soft))
                    .text_size(text_caption())
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(space(1.5))
                            .child(div().size(px(8.)).rounded_full().bg(color))
                            .child(div().text_color(p.text).child(slice.label.clone())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_end()
                            .font_family(p.font_mono)
                            .text_color(p.text)
                            .child(format_chart_value(slice.value, &unit)),
                    )
                    .child(
                        div()
                            .w(design_px(56.0))
                            .text_end()
                            .font_family(p.font_mono)
                            .text_color(p.secondary)
                            .child(format_share_pct(slice.share)),
                    )
            });

            return v_flex()
                .w_full()
                .gap(space(2.))
                .child(header)
                .child(
                    v_flex()
                        .w_full()
                        .overflow_hidden()
                        .rounded(design_px(p.radius_md))
                        .border_1()
                        .border_color(p.line)
                        .child(header_row)
                        .children(body_rows),
                )
                .into_any_element();
        }

        let slices_for_paint = slices.clone();
        let pie_canvas = canvas(
            move |_, _, _| (),
            move |bounds: Bounds<gpui_kit::Pixels>, (), window, _| {
                let w = f32::from(bounds.size.width);
                let h = f32::from(bounds.size.height);
                let side = w.min(h);
                if side <= 8.0 {
                    return;
                }
                let cx_pos = f32::from(bounds.origin.x) + w / 2.0;
                let cy_pos = f32::from(bounds.origin.y) + h / 2.0;
                let outer_r = (side / 2.0) - 4.0;
                let inner_r = if is_donut { outer_r * 0.58 } else { 0.0 };

                for slice in &slices_for_paint {
                    if slice.sweep_angle <= 1e-6 {
                        continue;
                    }
                    let mut color = palette_colors[slice.index % 6];
                    if hovered.is_some() && hovered != Some(slice.index) {
                        color = color.opacity(0.42);
                    }
                    let slice_outer =
                        if hovered == Some(slice.index) { outer_r + 2.0 } else { outer_r };
                    if is_donut && slice.sweep_angle >= std::f64::consts::TAU - 1e-5 {
                        // Two half-rings keep the polygon non-self-intersecting.
                        if let Some(p1) = build_arc_sector_path(
                            cx_pos,
                            cy_pos,
                            slice_outer,
                            inner_r,
                            0.0,
                            std::f64::consts::PI,
                        ) {
                            window.paint_path(p1, color);
                        }
                        if let Some(p2) = build_arc_sector_path(
                            cx_pos,
                            cy_pos,
                            slice_outer,
                            inner_r,
                            std::f64::consts::PI,
                            std::f64::consts::PI,
                        ) {
                            window.paint_path(p2, color);
                        }
                    } else if let Some(path) = build_arc_sector_path(
                        cx_pos,
                        cy_pos,
                        slice_outer,
                        inner_r,
                        slice.start_angle,
                        slice.sweep_angle,
                    ) {
                        window.paint_path(path, color);
                    }
                }
            },
        )
        .size_full();

        let center_overlay = is_donut.then(|| {
            let (primary_text, secondary_text) = if let Some(slice) = active_slice {
                (format_share_pct(slice.share), format_chart_value(slice.value, &unit))
            } else {
                let total_num = format_chart_value(total, "");
                let sub = if unit.is_empty() {
                    tr("moment.card.chart_total").to_string()
                } else {
                    unit.clone()
                };
                (total_num, sub)
            };
            v_flex()
                .absolute()
                .inset_0()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .font_family(p.font_mono)
                        .font_semibold()
                        .text_size(text_secondary())
                        .text_color(p.text)
                        .child(primary_text),
                )
                .child(
                    div().text_size(text_caption()).text_color(p.secondary).child(secondary_text),
                )
        });

        let pie_box =
            div().relative().flex_none().size(px(148.)).child(pie_canvas).children(center_overlay);

        let legend =
            v_flex().flex_1().min_w_0().gap(space(1.)).children(slices.iter().map(|slice| {
                let idx = slice.index;
                let color = palette_colors[idx % 6];
                let is_active = hovered == Some(idx);
                let hover_local = view.local.clone();
                let click_local = view.local.clone();
                let hover_key = node.key.clone();
                let click_key = node.key.clone();
                let a11y: SharedString = format!(
                    "{}: {} ({})",
                    slice.label,
                    format_chart_value(slice.value, &unit),
                    format_share_pct(slice.share)
                )
                .into();
                h_flex()
                    .id(domain_id("card-chart-slice", &format!("{}-{idx}", node.key)))
                    .aria_label(a11y)
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(space(2.))
                    .px(space(1.5))
                    .py(space(0.5))
                    .rounded(design_px(p.radius_chip))
                    .when(is_active, |row| row.bg(p.surface))
                    .cursor_pointer()
                    .text_size(text_caption())
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(space(1.5))
                            .child(div().flex_none().size(px(8.)).rounded_full().bg(color))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_color(if is_active { p.text } else { p.secondary })
                                    .child(slice.label.clone()),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_none()
                            .items_center()
                            .gap(space(1.5))
                            .child(
                                div()
                                    .font_family(p.font_mono)
                                    .font_semibold()
                                    .text_color(p.text)
                                    .child(format_chart_value(slice.value, &unit)),
                            )
                            .child(
                                div()
                                    .w(design_px(40.0))
                                    .text_end()
                                    .font_family(p.font_mono)
                                    .text_color(p.secondary)
                                    .child(format_share_pct(slice.share)),
                            ),
                    )
                    .on_hover(move |entering, window, _| {
                        let mut local = hover_local.borrow_mut();
                        if *entering {
                            local.chart_hover.insert(hover_key.clone(), idx);
                        } else if local.chart_hover.get(&hover_key) == Some(&idx) {
                            local.chart_hover.remove(&hover_key);
                        }
                        window.refresh();
                    })
                    .on_click(move |_, window, _| {
                        let mut local = click_local.borrow_mut();
                        if local.chart_hover.get(&click_key) == Some(&idx) {
                            local.chart_hover.remove(&click_key);
                        } else {
                            local.chart_hover.insert(click_key.clone(), idx);
                        }
                        window.refresh();
                    })
            }));

        return v_flex()
            .w_full()
            .gap(space(2.))
            .child(header)
            .child(h_flex().w_full().items_center().gap(space(3.)).child(pie_box).child(legend))
            .into_any_element();
    }

    // Header row: legend (or active hover/click readout) + Chart/Table toggle.
    let readout_or_legend: AnyElement = if let Some(idx) = hovered {
        let point_label = labels.get(idx).cloned().unwrap_or_default();
        h_flex()
            .flex_wrap()
            .items_center()
            .gap(space(2.))
            .px(space(2.))
            .py(space(0.5))
            .rounded(design_px(p.radius_chip))
            .border_1()
            .border_color(p.line)
            .bg(p.surface)
            .text_size(text_caption())
            .child(div().font_semibold().text_color(p.text).child(point_label))
            .children(series.iter().enumerate().filter_map(|(s_idx, s)| {
                let (_, val) = s.points.get(idx)?;
                let color = color_of(s_idx);
                Some(
                    h_flex()
                        .items_center()
                        .gap(space(1.))
                        .child(div().size(px(8.)).rounded_full().bg(color))
                        .when(series.len() > 1, |row| {
                            row.child(div().text_color(p.secondary).child(s.label.clone()))
                        })
                        .child(
                            div()
                                .font_family(p.font_mono)
                                .font_semibold()
                                .text_color(p.text)
                                .child(format_chart_value(*val, &unit)),
                        ),
                )
            }))
            .into_any_element()
    } else {
        h_flex()
            .flex_wrap()
            .items_center()
            .gap(space(3.))
            .text_size(text_caption())
            .children(series.iter().enumerate().map(|(s_idx, s)| {
                let latest = s.points.last().map(|(_, v)| format_chart_value(*v, &unit));
                h_flex()
                    .items_center()
                    .gap(space(1.5))
                    .child(div().size(px(8.)).rounded_full().bg(color_of(s_idx)))
                    .child(div().text_color(p.secondary).child(s.label.clone()))
                    .when_some(latest, |row, val| {
                        row.child(
                            div()
                                .font_family(p.font_mono)
                                .font_semibold()
                                .text_color(p.text)
                                .child(val),
                        )
                    })
            }))
            .into_any_element()
    };

    let header = h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap(space(2.))
        .child(div().flex_1().min_w_0().child(readout_or_legend))
        .child(toggle_btn);

    if table_mode {
        let header_row = h_flex()
            .w_full()
            .gap(space(2.))
            .px(space(2.))
            .py(space(1.5))
            .bg(p.surface)
            .border_b_1()
            .border_color(p.line)
            .text_size(text_caption())
            .font_semibold()
            .text_color(p.secondary)
            .child(div().flex_1().child(if unit.is_empty() {
                tr("moment.card.chart_point")
            } else {
                unit.clone().into()
            }))
            .children(series.iter().enumerate().map(|(s_idx, s)| {
                h_flex()
                    .flex_1()
                    .justify_row_end()
                    .items_center()
                    .gap(space(1.))
                    .child(div().size(px(8.)).rounded_full().bg(color_of(s_idx)))
                    .child(s.label.clone())
            }));

        let body_rows = labels.iter().enumerate().map(|(row_idx, point_name)| {
            let is_last = row_idx + 1 == labels.len();
            h_flex()
                .w_full()
                .gap(space(2.))
                .px(space(2.))
                .py(space(1.5))
                .when(!is_last, |r| r.border_b_1().border_color(p.line_soft))
                .text_size(text_caption())
                .child(div().flex_1().text_color(p.text).child(point_name.clone()))
                .children(series.iter().map(|s| {
                    let val = s
                        .points
                        .get(row_idx)
                        .map(|(_, v)| format_chart_value(*v, &unit))
                        .unwrap_or_default();
                    div().flex_1().text_end().font_family(p.font_mono).text_color(p.text).child(val)
                }))
        });

        return v_flex()
            .w_full()
            .gap(space(2.))
            .child(header)
            .child(
                v_flex()
                    .w_full()
                    .overflow_hidden()
                    .rounded(design_px(p.radius_md))
                    .border_1()
                    .border_color(p.line)
                    .child(header_row)
                    .children(body_rows),
            )
            .into_any_element();
    }

    // Visual chart plot.
    let (y_min, y_max) = chart_bounds(&series);
    let ticks: Vec<f64> =
        (0..=4).rev().map(|i| y_min + (y_max - y_min) * (i as f64 / 4.0)).collect();

    let plot_series: Vec<Vec<f64>> =
        series.iter().map(|s| s.points.iter().map(|(_, v)| *v).collect()).collect();
    let count = labels.len();
    let line_color = p.line;
    let baseline_color = p.line_strong;
    let card_bg = p.surface_white;
    let colors_vec: Vec<Hsla> = (0..series.len()).map(color_of).collect();

    let plot_canvas = canvas(
        move |_, _, _| (),
        move |bounds: Bounds<gpui_kit::Pixels>, (), window, _| {
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            if w <= 4.0 || h <= 4.0 || count == 0 {
                return;
            }
            let pad_top = 8.0_f32;
            let pad_bottom = 8.0_f32;
            let plot_h = (h - pad_top - pad_bottom).max(1.0);
            let y_for = |val: f64| -> f32 {
                let ratio = ((val - y_min) / (y_max - y_min)).clamp(0.0, 1.0) as f32;
                f32::from(bounds.origin.y) + pad_top + plot_h * (1.0 - ratio)
            };

            // Horizontal gridlines (4 intervals).
            for i in 0..=4 {
                let val = y_min + (y_max - y_min) * (i as f64 / 4.0);
                let y = y_for(val);
                let is_zero = val.abs() < 1e-6 || i == 0;
                if is_zero {
                    window.paint_quad(fill(
                        Bounds::new(point(bounds.origin.x, px(y)), size(px(w), px(1.0))),
                        baseline_color,
                    ));
                } else {
                    let mut pb = PathBuilder::stroke(px(1.0)).dash_array(&[px(3.0), px(3.0)]);
                    pb.move_to(point(bounds.origin.x, px(y)));
                    pb.line_to(point(bounds.origin.x + px(w), px(y)));
                    if let Ok(path) = pb.build() {
                        window.paint_path(path, line_color);
                    }
                }
            }

            // Vertical hover guide.
            if let Some(h_idx) = hovered {
                let guide_x = if is_line {
                    if count == 1 {
                        f32::from(bounds.origin.x) + w / 2.0
                    } else {
                        f32::from(bounds.origin.x) + (h_idx as f32 / (count - 1) as f32) * w
                    }
                } else {
                    f32::from(bounds.origin.x) + (h_idx as f32 + 0.5) * (w / count as f32)
                };
                window.paint_quad(fill(
                    Bounds::new(
                        point(px(guide_x), bounds.origin.y + px(pad_top)),
                        size(px(1.0), px(plot_h)),
                    ),
                    baseline_color.opacity(0.45),
                ));
            }

            if is_line {
                let x_at = |idx: usize| -> f32 {
                    if count == 1 {
                        f32::from(bounds.origin.x) + w / 2.0
                    } else {
                        f32::from(bounds.origin.x) + (idx as f32 / (count - 1) as f32) * w
                    }
                };
                for (s_idx, vals) in plot_series.iter().enumerate() {
                    let color = colors_vec.get(s_idx).copied().unwrap_or(line_color);
                    if vals.len() >= 2 {
                        let mut pb = PathBuilder::stroke(px(2.0));
                        if s_idx % 2 == 1 {
                            pb = pb.dash_array(&[px(4.0), px(3.0)]);
                        }
                        for (idx, val) in vals.iter().enumerate() {
                            let pt = point(px(x_at(idx)), px(y_for(*val)));
                            if idx == 0 {
                                pb.move_to(pt);
                            } else {
                                pb.line_to(pt);
                            }
                        }
                        if let Ok(path) = pb.build() {
                            window.paint_path(path, color);
                        }
                    }
                    // Data-point markers.
                    for (idx, val) in vals.iter().enumerate() {
                        let cx_pos = x_at(idx);
                        let cy_pos = y_for(*val);
                        let active = hovered == Some(idx);
                        let r = if active { 4.5_f32 } else { 3.0_f32 };
                        let marker_bounds = Bounds::new(
                            point(px(cx_pos - r), px(cy_pos - r)),
                            size(px(r * 2.0), px(r * 2.0)),
                        );
                        let radii = if s_idx % 2 == 1 {
                            Corners::all(px(1.0))
                        } else {
                            Corners::all(px(r))
                        };
                        window.paint_quad(fill(marker_bounds, card_bg).corner_radii(radii));
                        let mut ring = fill(marker_bounds, gpui_kit::transparent_black());
                        ring.corner_radii = radii;
                        ring.border_widths = gpui_kit::Edges::all(px(2.0));
                        ring.border_color = color;
                        window.paint_quad(ring);
                    }
                }
            } else {
                // Grouped bar chart.
                let series_count = plot_series.len().max(1) as f32;
                let group_w = w / count as f32;
                let inner_w = (group_w * 0.72).min(series_count * 28.0);
                let gap = if series_count > 3.0 { 1.0_f32 } else { 2.0_f32 };
                let bar_w = ((inner_w - gap * (series_count - 1.0)) / series_count).max(2.0);
                let baseline_y = y_for(y_min.max(0.0));

                for idx in 0..count {
                    let group_start = f32::from(bounds.origin.x)
                        + idx as f32 * group_w
                        + (group_w - inner_w) / 2.0;
                    for (s_idx, vals) in plot_series.iter().enumerate() {
                        let Some(&val) = vals.get(idx) else { continue };
                        let mut color = colors_vec.get(s_idx).copied().unwrap_or(line_color);
                        if hovered.is_some() && hovered != Some(idx) {
                            color = color.opacity(0.5);
                        }
                        let val_y = y_for(val);
                        let top_y = val_y.min(baseline_y);
                        let bar_h = (baseline_y - val_y).abs().max(2.0);
                        let x = group_start + s_idx as f32 * (bar_w + gap);
                        let rect = Bounds::new(point(px(x), px(top_y)), size(px(bar_w), px(bar_h)));
                        let radii = if val >= 0.0 {
                            Corners {
                                top_left: px(3.0),
                                top_right: px(3.0),
                                bottom_right: px(0.0),
                                bottom_left: px(0.0),
                            }
                        } else {
                            Corners {
                                top_left: px(0.0),
                                top_right: px(0.0),
                                bottom_right: px(3.0),
                                bottom_left: px(3.0),
                            }
                        };
                        window.paint_quad(fill(rect, color).corner_radii(radii));
                    }
                }
            }
        },
    )
    .size_full();

    // Interactive hover/click hit zones overlaid on the plot.
    let hit_zones = (0..count).map(|idx| {
        let hover_local = view.local.clone();
        let click_local = view.local.clone();
        let hover_key = node.key.clone();
        let click_key = node.key.clone();
        let point_name = labels.get(idx).map(String::as_str).unwrap_or_default();
        let a11y: SharedString = series
            .iter()
            .filter_map(|s| {
                let (_, val) = s.points.get(idx)?;
                Some(
                    tr_args(
                        "moment.card.chart_value",
                        &[
                            ("series", &s.label),
                            ("point", point_name),
                            ("value", &format_chart_value(*val, &unit)),
                        ],
                    )
                    .to_string(),
                )
            })
            .fold(String::new(), |acc, item| {
                if acc.is_empty() { item } else { crate::i18n::join(&acc, &item).to_string() }
            })
            .into();
        div()
            .id(domain_id("card-chart-pt", &format!("{}-{idx}", node.key)))
            .aria_label(a11y)
            .flex_1()
            .h_full()
            .cursor_pointer()
            .on_hover(move |entering, window, _| {
                let mut local = hover_local.borrow_mut();
                if *entering {
                    local.chart_hover.insert(hover_key.clone(), idx);
                } else if local.chart_hover.get(&hover_key) == Some(&idx) {
                    local.chart_hover.remove(&hover_key);
                }
                window.refresh();
            })
            .on_click(move |_, window, _| {
                let mut local = click_local.borrow_mut();
                if local.chart_hover.get(&click_key) == Some(&idx) {
                    local.chart_hover.remove(&click_key);
                } else {
                    local.chart_hover.insert(click_key.clone(), idx);
                }
                window.refresh();
            })
    });

    let y_axis = v_flex()
        .flex_none()
        .w(design_px(44.0))
        .h(px(148.))
        .justify_between()
        .items_end()
        .pad_end(space(1.5))
        .children(ticks.into_iter().map(|val| {
            div()
                .font_family(p.font_mono)
                .text_size(text_caption())
                .text_color(p.secondary)
                .child(format_axis_number(val))
        }));

    let plot_area = div()
        .relative()
        .flex_1()
        .min_w_0()
        .h(px(148.))
        .child(plot_canvas)
        .child(h_flex_ltr().absolute().inset_0().children(hit_zones));

    // Thinned X-axis labels.
    let label_step = if count <= 6 { 1 } else { count.div_ceil(6) };
    let x_labels = h_flex_ltr().w_full().pad_start(design_px(44.0)).children(
        labels.iter().enumerate().map(|(idx, name)| {
            let show = idx % label_step == 0 || idx + 1 == count;
            let short = if name.chars().count() > 12 {
                let head: String = name.chars().take(11).collect();
                format!("{head}\u{2026}")
            } else {
                name.clone()
            };
            div()
                .flex_1()
                .min_w_0()
                .text_center()
                .text_size(text_caption())
                .text_color(if hovered == Some(idx) { p.text } else { p.secondary })
                .child(if show { short } else { String::new() })
        }),
    );

    v_flex()
        .w_full()
        .gap(space(1.5))
        .child(header)
        .child(h_flex().w_full().items_center().child(y_axis).child(plot_area))
        .child(x_labels)
        .into_any_element()
}

/// Typed cell value for a card `Table`.
#[derive(Debug, Clone, PartialEq)]
enum TableCell {
    Text(String),
    Number(f64, String),
    Bool(bool),
}

impl TableCell {
    fn from_json(value: &JsonValue) -> Self {
        match value {
            JsonValue::Bool(b) => Self::Bool(*b),
            JsonValue::Number(n) => {
                let f = n.as_f64().unwrap_or(0.0);
                Self::Number(f, shown(&n.to_string()))
            }
            JsonValue::String(s) => Self::Text(shown(s)),
            JsonValue::Null => Self::Text(String::new()),
            other => Self::Text(shown(&other.to_string())),
        }
    }

    fn as_plain(&self) -> String {
        match self {
            Self::Text(s) => s.clone(),
            Self::Number(_, s) => s.clone(),
            Self::Bool(b) => {
                if *b {
                    "true".to_owned()
                } else {
                    "false".to_owned()
                }
            }
        }
    }

    fn numeric_value(&self) -> Option<f64> {
        match self {
            Self::Number(n, _) => Some(*n),
            Self::Text(s) => {
                let trimmed = s.trim();
                if trimmed.is_empty() { None } else { trimmed.parse::<f64>().ok() }
            }
            Self::Bool(_) => None,
        }
    }
}

fn compare_cells(a: &TableCell, b: &TableCell) -> Ordering {
    if let (Some(na), Some(nb)) = (a.numeric_value(), b.numeric_value()) {
        return na.partial_cmp(&nb).unwrap_or(Ordering::Equal);
    }
    a.as_plain().to_lowercase().cmp(&b.as_plain().to_lowercase())
}

fn csv_escape(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_owned()
    }
}

/// Column alignment hint for a card `Table`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TableAlign {
    Start,
    Center,
    End,
}

fn parse_table_align(raw: Option<&str>) -> Option<TableAlign> {
    match raw {
        Some("start") => Some(TableAlign::Start),
        Some("center") => Some(TableAlign::Center),
        Some("end") => Some(TableAlign::End),
        _ => None,
    }
}

fn effective_column_align(explicit: Option<TableAlign>, is_numeric: bool) -> TableAlign {
    explicit.unwrap_or(if is_numeric { TableAlign::End } else { TableAlign::Start })
}

fn effective_cell_align(explicit: Option<TableAlign>, cell: &TableCell) -> TableAlign {
    explicit.unwrap_or(match cell {
        TableCell::Number(_, _) => TableAlign::End,
        TableCell::Bool(_) => TableAlign::Center,
        TableCell::Text(_) => TableAlign::Start,
    })
}

/// One column definition for a card `Table`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TableColumn {
    key: String,
    label: String,
    align: Option<TableAlign>,
}

/// Formats table columns and rows as RFC-4180 CSV.
fn table_to_csv(columns: &[TableColumn], rows: &[Vec<TableCell>]) -> String {
    let mut out = String::new();
    for (idx, col) in columns.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str(&csv_escape(&col.label));
    }
    for row in rows {
        out.push_str("\r\n");
        for col_idx in 0..columns.len() {
            if col_idx > 0 {
                out.push(',');
            }
            if let Some(cell) = row.get(col_idx) {
                out.push_str(&csv_escape(&cell.as_plain()));
            }
        }
    }
    out
}

/// An interactive Table (`CARD-RENDER-SPEC-01 §4.19` + `rf-card-v1` 1:4):
/// client-side column sorting, search filter when rows > 3, Copy CSV button
/// with brief `"Copied"` feedback, explicit `columns[].align` (`start` /
/// `center` / `end`), up to 6 columns with horizontal scroll when wide,
/// tabular right-aligned numbers, boolean check/dash rendering, empty state,
/// and row-count footer.
pub fn table(view: &View<'_>, node: &CardNode, window: &mut Window, cx: &mut App) -> AnyElement {
    let p = palette(cx);
    let columns: Vec<TableColumn> = node
        .attrs
        .get("columns")
        .and_then(JsonValue::as_array)
        .map(|cols| {
            cols.iter()
                .map(|c| {
                    let key = c.get("key").and_then(JsonValue::as_str).unwrap_or_default();
                    let label = c.get("label").and_then(JsonValue::as_str).unwrap_or(key);
                    let align = parse_table_align(c.get("align").and_then(JsonValue::as_str));
                    TableColumn { key: key.to_owned(), label: shown(label), align }
                })
                .collect()
        })
        .unwrap_or_default();
    let all_rows: Vec<Vec<TableCell>> = node
        .attrs
        .get("rows")
        .and_then(JsonValue::as_array)
        .map(|rs| {
            rs.iter()
                .map(|r| {
                    r.get("cells")
                        .and_then(JsonValue::as_array)
                        .map(|cells| cells.iter().map(TableCell::from_json).collect())
                        .unwrap_or_default()
                })
                .collect()
        })
        .unwrap_or_default();

    let total_rows = all_rows.len();
    let show_search = total_rows > 3;
    let search_input = show_search.then(|| {
        window.use_keyed_state(domain_id("card-table-search", &node.key), cx, |window, cx| {
            InputState::new(window, cx).placeholder(tr("moment.card.table_search"))
        })
    });
    let query = search_input
        .as_ref()
        .map(|input| input.read(cx).value().trim().to_lowercase())
        .unwrap_or_default();

    let sort_state = view.local.borrow().table_sort.get(&node.key).copied();
    let mut visible_rows: Vec<Vec<TableCell>> = if query.is_empty() {
        all_rows
    } else {
        all_rows
            .into_iter()
            .filter(|row| row.iter().any(|cell| cell.as_plain().to_lowercase().contains(&query)))
            .collect()
    };

    if let Some((col_idx, asc)) = sort_state {
        visible_rows.sort_by(|a, b| {
            let ca = a.get(col_idx);
            let cb = b.get(col_idx);
            let ord = match (ca, cb) {
                (Some(va), Some(vb)) => compare_cells(va, vb),
                (None, Some(_)) => Ordering::Less,
                (Some(_), None) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            };
            if asc { ord } else { ord.reverse() }
        });
    }

    // Detect numeric columns so headers align consistently with values.
    let col_numeric: Vec<bool> = (0..columns.len())
        .map(|col_idx| {
            !visible_rows.is_empty()
                && visible_rows
                    .iter()
                    .all(|r| matches!(r.get(col_idx), Some(TableCell::Number(_, _))))
        })
        .collect();

    // Copy CSV button with brief "Copied" feedback.
    let copied_state =
        window.use_keyed_state(domain_id("card-table-copied", &node.key), cx, |_, _| false);
    let is_copied = *copied_state.read(cx);
    let csv_text = table_to_csv(&columns, &visible_rows);
    let copied_for_click = copied_state.clone();
    let copy_csv_btn = (total_rows > 0).then(|| {
        Button::new(domain_id("card-table-csv", &node.key))
            .xsmall()
            .design_secondary(cx)
            .icon(if is_copied { IconName::Check } else { IconName::Copy })
            .design_label(if is_copied {
                tr("moment.card.table_copied")
            } else {
                tr("moment.card.table_copy_csv")
            })
            .on_click(move |_, window, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(csv_text.clone()));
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
            })
    });

    let toolbar = (show_search || copy_csv_btn.is_some()).then(|| {
        h_flex()
            .w_full()
            .items_center()
            .gap(space(2.))
            .when_some(search_input, |bar, input| {
                bar.child(
                    div().flex_1().min_w_0().child(
                        Input::new(&input)
                            .id(domain_id("card-table-search-input", &node.key))
                            .prefix(
                                Icon::new(IconName::Search)
                                    .xsmall()
                                    .text_color(cx.theme().muted_foreground),
                            )
                            .small(),
                    ),
                )
            })
            .when(!show_search, |bar| bar.child(div().flex_1()))
            .children(copy_csv_btn)
    });

    let header = h_flex()
        .w_full()
        .gap(space(2.))
        .px(space(2.))
        .py(space(1.5))
        .bg(p.surface)
        .border_b_1()
        .border_color(p.line)
        .children(columns.iter().enumerate().map(|(col_idx, col)| {
            let active_dir = sort_state.and_then(|(c, asc)| (c == col_idx).then_some(asc));
            let is_num = col_numeric.get(col_idx).copied().unwrap_or(false);
            let align = effective_column_align(col.align, is_num);
            let local = view.local.clone();
            let key = node.key.clone();
            let cell = h_flex()
                .id(domain_id("card-table-col", &format!("{}-{col_idx}", node.key)))
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(space(1.))
                .cursor_pointer()
                .font_semibold()
                .text_size(text_caption())
                .text_color(if active_dir.is_some() { p.text } else { p.secondary });
            let cell = match align {
                TableAlign::Start => cell.justify_row_start(),
                TableAlign::Center => cell.justify_center(),
                TableAlign::End => cell.justify_row_end(),
            };
            cell.child(col.label.clone())
                .when_some(active_dir, |c, asc| {
                    c.child(
                        Icon::new(if asc { IconName::ArrowUp } else { IconName::ArrowDown })
                            .xsmall()
                            .text_color(p.text),
                    )
                })
                .on_click(move |_, window, _| {
                    let mut st = local.borrow_mut();
                    let next = match st.table_sort.get(&key).copied() {
                        Some((c, true)) if c == col_idx => Some((col_idx, false)),
                        Some((c, false)) if c == col_idx => None,
                        _ => Some((col_idx, true)),
                    };
                    match next {
                        Some(v) => {
                            st.table_sort.insert(key.clone(), v);
                        }
                        None => {
                            st.table_sort.remove(&key);
                        }
                    }
                    window.refresh();
                })
        }));

    let shown_count = visible_rows.len();
    let body: AnyElement = if visible_rows.is_empty() {
        div()
            .w_full()
            .py(space(4.))
            .flex()
            .items_center()
            .justify_center()
            .text_size(text_caption())
            .text_color(p.secondary)
            .child(tr("moment.card.table_empty"))
            .into_any_element()
    } else {
        v_flex()
            .w_full()
            .children(visible_rows.into_iter().enumerate().map(|(row_idx, cells)| {
                let is_last = row_idx + 1 == shown_count;
                h_flex()
                    .w_full()
                    .gap(space(2.))
                    .px(space(2.))
                    .py(space(1.5))
                    .when(!is_last, |r| r.border_b_1().border_color(p.line_soft))
                    .children((0..columns.len()).map(|col_idx| {
                        let explicit = columns.get(col_idx).and_then(|c| c.align);
                        let cell = cells.get(col_idx);
                        match cell {
                            Some(tc @ TableCell::Number(_, formatted)) => {
                                let el = div()
                                    .flex_1()
                                    .min_w_0()
                                    .font_family(p.font_mono)
                                    .text_size(text_caption())
                                    .text_color(p.text);
                                let el = match effective_cell_align(explicit, tc) {
                                    TableAlign::Start => el.text_start(),
                                    TableAlign::Center => el.text_center(),
                                    TableAlign::End => el.text_end(),
                                };
                                el.child(formatted.clone()).into_any_element()
                            }
                            Some(tc @ TableCell::Bool(b)) => {
                                let el = div().flex_1().min_w_0().flex().items_center();
                                let el = match effective_cell_align(explicit, tc) {
                                    TableAlign::Start => el.justify_row_start(),
                                    TableAlign::Center => el.justify_center(),
                                    TableAlign::End => el.justify_row_end(),
                                };
                                el.child(if *b {
                                    Icon::new(IconName::Check)
                                        .xsmall()
                                        .text_color(p.text)
                                        .into_any_element()
                                } else {
                                    Icon::new(IconName::Dash)
                                        .xsmall()
                                        .text_color(p.control)
                                        .into_any_element()
                                })
                                .into_any_element()
                            }
                            Some(tc @ TableCell::Text(text)) => {
                                let el = div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(text_caption())
                                    .text_color(p.text);
                                let el = match effective_cell_align(explicit, tc) {
                                    TableAlign::Start => el.text_start(),
                                    TableAlign::Center => el.text_center(),
                                    TableAlign::End => el.text_end(),
                                };
                                el.child(text.clone()).into_any_element()
                            }
                            None => div().flex_1().min_w_0().into_any_element(),
                        }
                    }))
            }))
            .into_any_element()
    };

    let footer = h_flex()
        .w_full()
        .justify_between()
        .text_size(text_caption())
        .text_color(p.secondary)
        .child(tr_args(
            "moment.card.table_rows_count",
            &[("shown", &shown_count.to_string()), ("total", &total_rows.to_string())],
        ));

    let wide = columns.len() > 4;
    let table_inner = v_flex()
        .w_full()
        .when(wide, |inner| inner.min_w(design_px((columns.len() as f32) * 96.0)))
        .child(header)
        .child(body);
    let table_box: AnyElement = if wide {
        div()
            .id(domain_id("card-table-scroll", &node.key))
            .w_full()
            .overflow_x_scroll()
            .border_1()
            .border_color(p.line)
            .rounded(design_px(p.radius_md))
            .child(table_inner)
            .into_any_element()
    } else {
        table_inner
            .overflow_hidden()
            .border_1()
            .border_color(p.line)
            .rounded(design_px(p.radius_md))
            .into_any_element()
    };

    v_flex()
        .w_full()
        .gap(space(2.))
        .children(toolbar)
        .child(table_box)
        .child(footer)
        .into_any_element()
}

/// One step in a card `Task`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TaskStep {
    text: String,
    status: String,
    detail: Option<String>,
}

fn parse_task_steps(node: &CardNode) -> Vec<TaskStep> {
    node.attrs
        .get("steps")
        .and_then(JsonValue::as_array)
        .map(|rows| {
            rows.iter()
                .map(|s| {
                    let text = s.get("text").and_then(JsonValue::as_str).unwrap_or_default();
                    let status = s.get("status").and_then(JsonValue::as_str).unwrap_or_default();
                    let detail = s
                        .get("detail")
                        .and_then(JsonValue::as_str)
                        .map(shown)
                        .filter(|d| !d.is_empty());
                    TaskStep { text: shown(text), status: shown(status), detail }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A Task: its owner, requester, status, progress and steps (plain text,
/// with optional muted `steps[].detail` secondary lines).
pub fn task(node: &CardNode, cx: &App) -> AnyElement {
    let p = palette(cx);
    let owner = attr_text(node, "owner");
    let requester = attr_text(node, "requester");
    let status = attr_text(node, "status");
    let progress = attr_f64(node, "progress").unwrap_or(0.0).clamp(0.0, 100.0);
    let steps = parse_task_steps(node);
    let _ = attr_bool(node, "disabled");
    v_flex()
        .w_full()
        .gap(space(2.))
        .child(
            div().text_size(text_caption()).text_color(cx.theme().muted_foreground).child(tr_args(
                "moment.card.task_by",
                &[("requester", &requester), ("owner", &owner)],
            )),
        )
        .child(div().text_size(text_secondary()).font_semibold().child(status))
        .child(div().w_full().h(px(6.)).rounded(cx.theme().radius).bg(cx.theme().muted).child(
            div().h_full().w(gpui_kit::relative(progress as f32 / 100.0)).bg(cx.theme().primary),
        ))
        .children(steps.into_iter().map(|step| {
            v_flex()
                .w_full()
                .gap(space(0.5))
                .child(
                    h_flex()
                        .gap(space(2.))
                        .text_size(text_caption())
                        .child(div().child(step.text))
                        .child(div().text_color(cx.theme().muted_foreground).child(step.status)),
                )
                .when_some(step.detail, |col, detail| {
                    col.child(div().text_size(text_caption()).text_color(p.secondary).child(detail))
                })
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nice_axis_upper_rounds_to_clean_intervals() {
        assert_eq!(nice_axis_upper(0.0), 1.0);
        assert_eq!(nice_axis_upper(8.0), 8.0);
        assert_eq!(nice_axis_upper(9.5), 10.0);
        assert_eq!(nice_axis_upper(37.0), 40.0);
        assert_eq!(nice_axis_upper(850.0), 1000.0);
    }

    #[test]
    fn format_axis_and_chart_values_handle_units_and_suffixes() {
        assert_eq!(format_axis_number(0.0), "0");
        assert_eq!(format_axis_number(1500.0), "1.5K");
        assert_eq!(format_axis_number(2_000_000.0), "2M");
        assert_eq!(format_chart_value(1234.0 / 100.0, "ms"), "12.34 ms");
        assert_eq!(format_chart_value(42.0, ""), "42");
    }

    #[test]
    fn resolve_series_tone_maps_six_tone_palette_and_falls_back() {
        assert_eq!(resolve_series_tone(Some(1), 4), 0);
        assert_eq!(resolve_series_tone(Some(6), 0), 5);
        assert_eq!(resolve_series_tone(Some(0), 2), 2);
        assert_eq!(resolve_series_tone(Some(7), 3), 3);
        assert_eq!(resolve_series_tone(None, 0), 0);
        assert_eq!(resolve_series_tone(None, 5), 5);
        assert_eq!(resolve_series_tone(None, 6), 0);
        let light = ramflux_desktop_navigation::generated::rf_tokens::RFTheme::light();
        let pal = chart_palette(&light);
        assert_eq!(pal[0], light.chart_1);
        assert_eq!(pal[2], light.chart_3);
        assert_eq!(pal[5], light.chart_6);
    }

    #[test]
    fn compute_pie_slices_normalizes_angles_and_shares() {
        let (total, slices) = compute_pie_slices(&[
            ("Compute".into(), 60.0),
            ("Storage".into(), 30.0),
            ("Network".into(), 10.0),
        ]);
        assert!((total - 100.0).abs() < 1e-6);
        assert_eq!(slices.len(), 3);
        assert!((slices[0].share - 0.6).abs() < 1e-6);
        assert!((slices[1].share - 0.3).abs() < 1e-6);
        assert!((slices[2].share - 0.1).abs() < 1e-6);
        let sweep_sum: f64 = slices.iter().map(|s| s.sweep_angle).sum();
        assert!((sweep_sum - std::f64::consts::TAU).abs() < 1e-6);
        assert_eq!(format_share_pct(slices[0].share), "60%");
        assert_eq!(format_share_pct(0.125), "12.5%");

        let (zero_total, zero_slices) =
            compute_pie_slices(&[("A".into(), 0.0), ("B".into(), -5.0)]);
        assert_eq!(zero_total, 0.0);
        assert!(zero_slices.is_empty());
    }

    #[test]
    fn table_align_parses_explicit_and_falls_back_by_cell_type() {
        assert_eq!(parse_table_align(Some("start")), Some(TableAlign::Start));
        assert_eq!(parse_table_align(Some("center")), Some(TableAlign::Center));
        assert_eq!(parse_table_align(Some("end")), Some(TableAlign::End));
        assert_eq!(parse_table_align(Some("unknown")), None);
        assert_eq!(effective_column_align(None, true), TableAlign::End);
        assert_eq!(effective_column_align(None, false), TableAlign::Start);
        assert_eq!(effective_column_align(Some(TableAlign::Center), true), TableAlign::Center);
        assert_eq!(
            effective_cell_align(None, &TableCell::Number(5.0, "5".into())),
            TableAlign::End
        );
        assert_eq!(effective_cell_align(None, &TableCell::Bool(true)), TableAlign::Center);
        assert_eq!(
            effective_cell_align(Some(TableAlign::End), &TableCell::Text("hi".into())),
            TableAlign::End
        );
    }

    #[test]
    fn parse_task_steps_reads_optional_detail() {
        let mut attrs = serde_json::Map::new();
        attrs.insert(
            "steps".into(),
            serde_json::json!([
                {"text": "Build", "status": "completed", "detail": "Finished in 12s"},
                {"text": "Deploy", "status": "running", "detail": ""},
                {"text": "Verify", "status": "pending"}
            ]),
        );
        let node = CardNode {
            key: "t1".into(),
            component_id: "t1".into(),
            source_instance: Vec::new(),
            scope: String::new(),
            parent_key: None,
            slot: JsonValue::Null,
            children: Vec::new(),
            kind: "Task".into(),
            attrs,
        };
        let steps = parse_task_steps(&node);
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0].detail.as_deref(), Some("Finished in 12s"));
        assert_eq!(steps[1].detail, None);
        assert_eq!(steps[2].detail, None);
    }

    #[test]
    fn table_csv_escapes_rfc_4180_special_characters() {
        let cols = vec![
            TableColumn { key: "name".into(), label: "Name".into(), align: None },
            TableColumn { key: "note".into(), label: "Note, \"Quoted\"".into(), align: None },
            TableColumn {
                key: "count".into(),
                label: "Count".into(),
                align: Some(TableAlign::End),
            },
        ];
        let rows = vec![vec![
            TableCell::Text("Alpha, Inc.".into()),
            TableCell::Text("Says \"hi\"".into()),
            TableCell::Number(12.0, "12".into()),
        ]];
        assert_eq!(
            table_to_csv(&cols, &rows),
            "Name,\"Note, \"\"Quoted\"\"\",Count\r\n\"Alpha, Inc.\",\"Says \"\"hi\"\"\",12"
        );
    }

    #[test]
    fn compare_cells_sorts_numbers_numerically() {
        let a = TableCell::Number(2.0, "2".into());
        let b = TableCell::Number(10.0, "10".into());
        assert_eq!(compare_cells(&a, &b), Ordering::Less);
        let sa = TableCell::Text("2".into());
        let sb = TableCell::Text("10".into());
        assert_eq!(compare_cells(&sa, &sb), Ordering::Less);
    }
}
