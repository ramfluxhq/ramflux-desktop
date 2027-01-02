// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Dedicated Telegram-style Voice Message Bubble renderer.
//!
//! Renders inside `MessageBubble` when `MessagePayload::voice_note` is present:
//! - Circular Play / Pause / Download-spinner button (`#voice-note-play`);
//! - 64-bar interactive click & drag waveform scrubber (`#voice-note-waveform`)
//!   with WCAG-AA played vs unplayed bar contrast in Light and Dark themes;
//! - Tabular-numeral duration / elapsed counter (`#voice-note-duration`);
//! - Unheard accent indicator dot on unplayed incoming voice messages
//!   (`#voice-note-unheard`);
//! - Global `1x / 1.5x / 2x` speed toggle pill (`#voice-note-speed`).

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{App, Bounds, IntoElement, MouseButton, Pixels, Role, SharedString, div, px};
use ramflux_desktop_core::{
    BlockId, MessagePayload, ObjectAction, Scope, TransferState, UiEventKind, VoiceNoteView,
    VoiceTranscriptPhase, VoiceTranscriptView, format_voice_duration, normalize_waveform_bars,
};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, h_flex};
use ramflux_desktop_navigation::scale::{DesignText as _, design_px, space, style, text_caption};

use super::MomentRow;
use crate::bubble::EventSink;
use crate::i18n::{tr, tr_args};
use crate::voice_playback::{
    PlayRequest, SeekRequest, ToggleOutcome, VoicePlayFailure, has_live_call, playback_entity,
};

/// Minimum intrinsic bubble body width reserved for voice messages.
pub const VOICE_BUBBLE_WIDTH_PX: f32 = 284.0;
const PLAY_BUTTON_PX: f32 = 40.0;
const WAVEFORM_HEIGHT_PX: f32 = 24.0;
const BAR_MIN_HEIGHT_PX: f32 = 3.0;
const BAR_SPAN_HEIGHT_PX: f32 = 19.0;
/// RVT-2 rule 5: 2.5 px bars, 2 px apart, fully rounded.
const BAR_WIDTH_PX: f32 = 2.5;
const BAR_GAP_PX: f32 = 2.0;
/// The bars drawn: the 64 stored amplitudes pooled down so 2.5 px bars with
/// 2 px gaps fit the bubble's waveform track.
pub(crate) const DISPLAY_BARS: usize = 44;
/// The height of the speed and transcription pills.
const PILL_PX: f32 = 24.0;
const UNHEARD_DOT_PX: f32 = 7.0;

fn is_offline_transfer_reason(reason: &str) -> bool {
    let trimmed = reason.trim();
    if matches!(
        trimmed,
        "backend.media.waiting" | "backend.failure.networking_pending" | "backend.failure.network"
    ) {
        return true;
    }
    let head = trimmed.split([':', ' ']).next().unwrap_or_default().to_ascii_lowercase();
    matches!(
        head.as_str(),
        "networking_pending"
            | "networkingpending"
            | "offline"
            | "authority_unavailable"
            | "authorityunavailable"
            | "attachment_unavailable_offline"
            | "unavailable"
            | "host_unreachable"
            | "home_node_unreachable"
            | "not_ready"
            | "stream_closed"
    )
}

fn is_transcribe_expired_code(code: Option<&str>) -> bool {
    let Some(raw) = code.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let head = raw.split([':', ' ']).next().unwrap_or_default().to_ascii_lowercase();
    matches!(head.as_str(), "expired" | "attachment_expired" | "backend.media.expired")
}

fn is_transcribe_offline_code(code: Option<&str>) -> bool {
    let Some(raw) = code.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    if matches!(
        raw,
        "backend.media.waiting" | "backend.failure.networking_pending" | "backend.failure.network"
    ) {
        return true;
    }
    let head = raw.split([':', ' ']).next().unwrap_or_default().to_ascii_lowercase();
    matches!(
        head.as_str(),
        "attachment_unavailable_offline"
            | "networking_pending"
            | "networkingpending"
            | "offline"
            | "authority_unavailable"
            | "authorityunavailable"
            | "unavailable"
            | "host_unreachable"
            | "home_node_unreachable"
            | "transport"
            | "not_ready"
            | "stream_closed"
    )
}

/// Pools `bars` (amplitudes `0..=100` on an absolute scale) into `count`
/// display bars, each the loudest of its slice. The scale is kept: a quiet
/// clip stays a row of low dots and is never stretched to the clip's own
/// peak (the R2 brick).
pub(crate) fn display_bars(bars: &[u8], count: usize) -> Vec<u8> {
    if count == 0 {
        return Vec::new();
    }
    if bars.is_empty() {
        return vec![0; count];
    }
    (0..count)
        .map(|i| {
            let start = i * bars.len() / count;
            let end = ((i + 1) * bars.len() / count).max(start + 1).min(bars.len());
            bars[start..end].iter().copied().max().unwrap_or(0).min(100)
        })
        .collect()
}

/// Renders the dedicated voice message control block for `vn`.
pub fn render(
    payload: &MessagePayload,
    vn: &VoiceNoteView,
    row: &MomentRow,
    sink: &EventSink,
    in_active_call: bool,
    cx: &mut App,
) -> impl IntoElement {
    let outbound = row.outbound;
    let palette = ramflux_desktop_navigation::palette(cx);
    let playback = playback_entity(cx);
    let snap = playback.update(cx, |p, _| p.bubble_state(&row.moment.id, &vn.object_id));

    let object = row.refs.objects.get(&vn.object_id);
    let local_path =
        object.and_then(|o| o.local_path.clone()).filter(|p| std::path::Path::new(p).is_file());
    let has_local_file = local_path.is_some();
    let transfer_in_flight = object.is_some_and(|o| {
        matches!(o.transfer, TransferState::Preparing { .. } | TransferState::Transferring { .. })
    });
    let transfer_moving =
        transfer_in_flight || object.is_some_and(|o| matches!(o.transfer, TransferState::Waiting));
    let transfer_paused =
        object.is_some_and(|o| matches!(o.transfer, TransferState::Paused { .. }));
    let transfer_failed =
        object.is_some_and(|o| matches!(o.transfer, TransferState::Failed { .. }));
    let uncached_expired =
        !has_local_file && object.is_some_and(|o| matches!(o.transfer, TransferState::Expired));
    let uncached_terminal = !has_local_file
        && object.is_some_and(|o| {
            matches!(
                o.transfer,
                TransferState::Expired | TransferState::Removed | TransferState::NotOnThisDevice
            )
        });
    let loading =
        !uncached_terminal && (snap.awaiting_download || (transfer_moving && local_path.is_none()));

    // Contrast-verified semantic tokens for Light and Dark themes on both
    // outgoing (`palette.outgoing`, dark slate) and incoming (`palette.incoming`) shells:
    // The pills are tonal (no edge): the quote tint of the bubble side.
    let (play_bg, play_fg, bar_played, bar_unplayed, meta_fg, pill_bg, pill_fg) = if outbound {
        (
            palette.outgoing_text,
            palette.outgoing,
            palette.outgoing_text,
            palette.outgoing_meta.opacity(0.62),
            palette.outgoing_meta,
            palette.outgoing_quote,
            palette.outgoing_text,
        )
    } else {
        (
            palette.primary,
            palette.on_primary,
            palette.primary,
            palette.incoming_meta.opacity(0.55),
            palette.incoming_meta,
            palette.incoming_quote,
            palette.text,
        )
    };

    let pill_hover = if outbound { palette.outgoing_quote.opacity(0.82) } else { palette.selected };
    let play_a11y = if uncached_expired {
        tr("moment.voice_note.expired")
    } else if uncached_terminal {
        object.map_or_else(|| tr("moment.voice_note.play"), |o| crate::i18n::transfer(&o.transfer))
    } else if loading {
        tr("moment.voice_note.loading")
    } else if snap.playing {
        tr("moment.voice_note.pause")
    } else {
        tr("moment.voice_note.play")
    };
    let play_icon = if loading {
        IconName::LoaderCircle
    } else if snap.playing {
        IconName::Pause
    } else {
        IconName::Play
    };

    let context_id = row.moment.context_id.clone();
    let moment_id = row.moment.id.clone();
    let object_id = vn.object_id.clone();
    let unplayed_incoming = !outbound && !payload.voice_played;

    let play_button = {
        let playback = playback.clone();
        let sink = sink.clone();
        let context_id = context_id.clone();
        let moment_id = moment_id.clone();
        let object_id = object_id.clone();
        let local_path = local_path.clone();
        let disc_bg = if uncached_terminal { play_bg.opacity(0.45) } else { play_bg };
        let disc_fg = if uncached_terminal { play_fg.opacity(0.75) } else { play_fg };
        let btn = gpui_kit::base::Button::new("voice-note-play")
            .disabled(uncached_terminal)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(design_px(PLAY_BUTTON_PX))
            .rounded_full()
            .bg(disc_bg)
            .text_color(disc_fg)
            .when(!uncached_terminal, |b| {
                b.cursor_pointer().hover(move |s| s.bg(play_bg.opacity(0.88)))
            })
            .focus_visible(|s| s.border_2().border_color(palette.focus))
            .accessibility_label(play_a11y.clone())
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(play_a11y.clone()).build(window, cx)
            });
        let btn = if uncached_terminal {
            btn
        } else {
            btn.on_click(move |_, window, cx| {
                let outcome = playback.update(cx, |p, cx| {
                    p.toggle_play(
                        PlayRequest {
                            context_id: context_id.clone(),
                            moment_id: moment_id.clone(),
                            object_id: object_id.clone(),
                            local_path: local_path.clone(),
                            in_active_call,
                            already_in_flight: transfer_in_flight,
                        },
                        cx,
                    )
                });
                if outcome == ToggleOutcome::Playing && unplayed_incoming {
                    sink.emit(UiEventKind::VoiceNotePlayed, window, cx);
                }
                if outcome == ToggleOutcome::AwaitingDownload && !transfer_in_flight {
                    let action = if transfer_failed {
                        ObjectAction::Retry
                    } else if transfer_paused {
                        ObjectAction::Resume
                    } else {
                        ObjectAction::Pull
                    };
                    sink.scoped(Scope::Block(BlockId::new("object-actions"))).emit(
                        UiEventKind::ObjectActionPressed { object_id: object_id.clone(), action },
                        window,
                        cx,
                    );
                }
            })
        };
        // The play triangle's mass sits left of its box: nudge it so it
        // reads centred in the disc.
        btn.child(
            div()
                .when(matches!(play_icon, IconName::Play), |glyph| glyph.pad_start(px(2.0)))
                .child(Icon::new(play_icon).small().text_color(disc_fg)),
        )
    };

    let bars = display_bars(&normalize_waveform_bars(&vn.waveform), DISPLAY_BARS);
    let bar_count = bars.len().max(1) as f32;
    let progress = snap.progress.clamp(0.0, 1.0);
    let bounds_cell: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::new(Cell::new(None));
    let bounds_capture = bounds_cell.clone();
    let bounds_down = bounds_cell.clone();
    let bounds_drag = bounds_cell;

    let seek_playback_down = playback.clone();
    let seek_ctx_down = context_id.clone();
    let seek_mid_down = moment_id.clone();
    let seek_oid_down = object_id.clone();
    let seek_path_down = local_path.clone();

    let seek_playback_drag = playback.clone();
    let seek_ctx_drag = context_id;
    let seek_mid_drag = moment_id;
    let seek_oid_drag = object_id;
    let seek_path_drag = local_path;

    let fraction_at = |x: Pixels, bounds: Option<Bounds<Pixels>>| -> Option<f32> {
        let b = bounds?;
        let w = f32::from(b.size.width);
        if w <= 1.0 {
            return None;
        }
        Some(((f32::from(x - b.origin.x)) / w).clamp(0.0, 1.0))
    };

    let waveform_scrubber = div()
        .id("voice-note-waveform")
        .role(Role::Group)
        .aria_label(tr("moment.voice_note.waveform"))
        .test_support()
        .relative()
        .w_full()
        .h(design_px(WAVEFORM_HEIGHT_PX))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |event, _, cx| {
            cx.stop_propagation();
            if let Some(frac) = fraction_at(event.position.x, bounds_down.get()) {
                seek_playback_down.update(cx, |p, cx| {
                    p.seek_clip(
                        SeekRequest {
                            context_id: seek_ctx_down.clone(),
                            moment_id: seek_mid_down.clone(),
                            object_id: seek_oid_down.clone(),
                            local_path: seek_path_down.as_deref(),
                            fraction: frac,
                        },
                        cx,
                    );
                });
            }
        })
        .on_mouse_move(move |event, _, cx| {
            if event.pressed_button == Some(MouseButton::Left)
                && let Some(frac) = fraction_at(event.position.x, bounds_drag.get())
            {
                seek_playback_drag.update(cx, |p, cx| {
                    p.seek_clip(
                        SeekRequest {
                            context_id: seek_ctx_drag.clone(),
                            moment_id: seek_mid_drag.clone(),
                            object_id: seek_oid_drag.clone(),
                            local_path: seek_path_drag.as_deref(),
                            fraction: frac,
                        },
                        cx,
                    );
                });
            }
        })
        .child(
            gpui_kit::canvas(
                move |bounds, _, _| {
                    bounds_capture.set(Some(bounds));
                },
                |_, (), _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .child(h_flex().size_full().items_center().justify_between().gap(px(BAR_GAP_PX)).children(
            bars.into_iter().enumerate().map(|(ix, amp)| {
                let bar_pos = (ix as f32 + 0.5) / bar_count;
                let played = snap.is_current && progress > 0.0 && bar_pos <= progress;
                let h = BAR_MIN_HEIGHT_PX + (f32::from(amp) / 100.0) * BAR_SPAN_HEIGHT_PX;
                div().w(px(BAR_WIDTH_PX)).h(design_px(h)).rounded_full().bg(if played {
                    bar_played
                } else {
                    bar_unplayed
                })
            }),
        ));

    let total_str = vn
        .duration_text
        .clone()
        .filter(|s| !s.trim().is_empty() && vn.duration_ms == 0)
        .unwrap_or_else(|| format_voice_duration(vn.duration_ms));
    let duration_display: SharedString =
        if snap.is_current && (snap.playing || snap.position_ms > 0) {
            let elapsed = format_voice_duration(snap.position_ms);
            tr_args("moment.voice_note.progress", &[("elapsed", &elapsed), ("total", &total_str)])
        } else {
            SharedString::from(total_str)
        };

    let speed_a11y = tr_args("moment.voice_note.speed", &[("rate", snap.rate.label())]);
    let speed_label = SharedString::from(snap.rate.label().to_owned());
    let speed_playback = playback;
    let speed_pill = gpui_kit::base::Button::new("voice-note-speed")
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(design_px(PILL_PX))
        .min_w(design_px(30.0))
        .px(design_px(7.0))
        .rounded_full()
        .bg(pill_bg)
        .text_color(pill_fg)
        .design_text(style::caption().weight(gpui_kit::FontWeight::MEDIUM).line(16.0))
        .hover(move |s| s.bg(pill_hover))
        .cursor_pointer()
        .accessibility_label(speed_a11y.clone())
        .tooltip(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(speed_a11y.clone()).build(window, cx)
        })
        .on_click(move |_, _, cx| {
            speed_playback.update(cx, |p, cx| {
                p.cycle_rate(cx);
            });
        })
        .child(speed_label);

    let transcript_collapsed = row.refs.voice_transcript_collapsed;
    let transcribe_control = match payload.voice_transcript.as_deref() {
        None | Some(VoiceTranscriptView::NoSpeech) | Some(VoiceTranscriptView::Failed { .. }) => {
            let force = matches!(
                payload.voice_transcript.as_deref(),
                Some(VoiceTranscriptView::NoSpeech | VoiceTranscriptView::Failed { .. })
            );
            let transcribe_a11y = tr("moment.voice_note.transcribe");
            let transcribe_sink = sink.clone();
            gpui_kit::base::Button::new("voice-note-transcribe")
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .h(design_px(PILL_PX))
                .min_w(design_px(30.0))
                .px(design_px(7.0))
                .rounded_full()
                .bg(pill_bg)
                .text_color(pill_fg)
                .cursor_pointer()
                .hover(move |s| s.bg(pill_hover))
                .focus_visible(|s| s.border_2().border_color(palette.focus))
                .accessibility_label(transcribe_a11y.clone())
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(transcribe_a11y.clone())
                        .build(window, cx)
                })
                .on_click(move |_, window, cx| {
                    transcribe_sink.emit(UiEventKind::TranscribeVoice { force }, window, cx);
                })
                .child(crate::assets::transcribe_svg(16.0, 11.5, pill_fg))
                .into_any_element()
        }
        Some(VoiceTranscriptView::Loading { phase, .. }) => {
            let loading_a11y = if *phase == VoiceTranscriptPhase::DownloadingModel {
                tr("moment.voice_note.preparing_model")
            } else {
                tr("moment.voice_note.transcribing")
            };
            gpui_kit::base::Button::new("voice-note-transcribe")
                .disabled(true)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .h(design_px(PILL_PX))
                .min_w(design_px(30.0))
                .px(design_px(7.0))
                .rounded_full()
                .bg(pill_bg)
                .text_color(pill_fg)
                .accessibility_label(loading_a11y.clone())
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(loading_a11y.clone())
                        .build(window, cx)
                })
                .child(Icon::new(IconName::LoaderCircle).xsmall().text_color(pill_fg))
                .into_any_element()
        }
        Some(VoiceTranscriptView::Ready { .. }) => {
            let toggle_a11y = if transcript_collapsed {
                tr("moment.voice_note.show_transcript")
            } else {
                tr("moment.voice_note.hide_transcript")
            };
            let toggle_sink = sink.clone();
            gpui_kit::base::Button::new("voice-note-transcript-toggle")
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .h(design_px(PILL_PX))
                .min_w(design_px(30.0))
                .px(design_px(7.0))
                .rounded_full()
                .bg(pill_bg)
                .text_color(pill_fg)
                .cursor_pointer()
                .hover(move |s| s.bg(pill_hover))
                .focus_visible(|s| s.border_2().border_color(palette.focus))
                .accessibility_label(toggle_a11y.clone())
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(toggle_a11y.clone())
                        .build(window, cx)
                })
                .on_click(move |_, window, cx| {
                    toggle_sink.emit(UiEventKind::ToggleVoiceTranscript, window, cx);
                })
                .child(if transcript_collapsed {
                    h_flex()
                        .items_center()
                        .gap(px(2.0))
                        .child(
                            Icon::new(gpui_kit::assets::IconName::ChevronDown)
                                .xsmall()
                                .text_color(pill_fg),
                        )
                        .child(crate::assets::transcribe_a_svg(8.5, 11.0, pill_fg))
                        .into_any_element()
                } else {
                    Icon::new(gpui_kit::assets::IconName::ChevronUp)
                        .xsmall()
                        .text_color(pill_fg)
                        .into_any_element()
                })
                .into_any_element()
        }
    };

    let transcript_block = match payload.voice_transcript.as_deref() {
        None => None,
        Some(VoiceTranscriptView::Ready { .. }) if transcript_collapsed => None,
        Some(VoiceTranscriptView::Loading { phase, .. }) => {
            let caption = if *phase == VoiceTranscriptPhase::DownloadingModel {
                tr("moment.voice_note.preparing_model")
            } else {
                tr("moment.voice_note.transcribing")
            };
            Some(
                div()
                    .id("voice-note-transcript-loading")
                    .role(Role::Status)
                    .aria_label(caption.clone())
                    .test_support()
                    .w_full()
                    .min_w_0()
                    .text_size(text_caption())
                    .text_color(meta_fg)
                    .child(caption)
                    .into_any_element(),
            )
        }
        Some(VoiceTranscriptView::Ready { text, language, .. }) => {
            let transcript_fg = if outbound { palette.outgoing_text } else { palette.text };
            let transcript_copy = SharedString::from(text.clone());
            let lang_tag = language
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|s| s.split(['-', '_']).next())
                .filter(|s| !s.is_empty())
                .map(|s| SharedString::from(s.to_ascii_uppercase()));
            Some(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(space(1.))
                    .when_some(lang_tag, |col, code| {
                        col.child(
                            h_flex().items_center().child(
                                div()
                                    .px(design_px(6.0))
                                    .py(design_px(1.0))
                                    .rounded_full()
                                    .bg(pill_bg)
                                    .design_text(
                                        style::caption()
                                            .weight(gpui_kit::FontWeight::SEMIBOLD)
                                            .line(14.0),
                                    )
                                    .text_color(meta_fg)
                                    .child(code),
                            ),
                        )
                    })
                    .child(
                        div()
                            .id("voice-note-transcript-text")
                            .aria_label(transcript_copy.clone())
                            .test_support()
                            .w_full()
                            .min_w_0()
                            .design_text(style::body().line(21.0))
                            .text_color(transcript_fg)
                            .child(transcript_copy),
                    )
                    .into_any_element(),
            )
        }
        Some(VoiceTranscriptView::NoSpeech) => {
            let empty_copy = tr("moment.voice_note.no_speech");
            let retry_copy = tr("moment.voice_note.retry");
            let retry_sink = sink.clone();
            Some(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(space(2.))
                    .child(
                        div()
                            .id("voice-note-transcript-empty")
                            .role(Role::Status)
                            .aria_label(empty_copy.clone())
                            .test_support()
                            .min_w_0()
                            .text_size(text_caption())
                            .text_color(meta_fg)
                            .child(empty_copy),
                    )
                    .child(
                        gpui_kit::base::Button::new("voice-note-transcript-retry")
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .px(design_px(7.0))
                            .py(design_px(1.5))
                            .rounded_full()
                            .bg(pill_bg)
                            .text_color(pill_fg)
                            .design_text(style::caption().line(16.0))
                            .cursor_pointer()
                            .hover(move |s| s.bg(pill_hover))
                            .focus_visible(|s| s.border_2().border_color(palette.focus))
                            .accessibility_label(retry_copy.clone())
                            .on_click(move |_, window, cx| {
                                retry_sink.emit(
                                    UiEventKind::TranscribeVoice { force: true },
                                    window,
                                    cx,
                                );
                            })
                            .child(retry_copy),
                    )
                    .into_any_element(),
            )
        }
        Some(VoiceTranscriptView::Failed { error_code }) => {
            let expired_err = is_transcribe_expired_code(error_code.as_deref());
            let offline_err = !expired_err && is_transcribe_offline_code(error_code.as_deref());
            let failed_copy = if expired_err {
                tr("moment.voice_note.transcribe_expired")
            } else if offline_err {
                tr("moment.voice_note.transcribe_offline")
            } else {
                tr("moment.voice_note.transcribe_failed")
            };
            let retry_copy = tr("moment.voice_note.retry");
            let failed_fg = if expired_err {
                meta_fg
            } else if outbound {
                palette.outgoing_text
            } else {
                crate::tone::text(cx.theme().danger, cx)
            };
            let retry_sink = sink.clone();
            Some(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(space(2.))
                    .child(
                        div()
                            .id("voice-note-transcript-error")
                            .role(Role::Alert)
                            .aria_label(failed_copy.clone())
                            .test_support()
                            .min_w_0()
                            .text_size(text_caption())
                            .text_color(failed_fg)
                            .child(failed_copy),
                    )
                    .when(!expired_err, |row_el| {
                        row_el.child(
                            gpui_kit::base::Button::new("voice-note-transcript-retry")
                                .flex()
                                .flex_none()
                                .items_center()
                                .justify_center()
                                .px(design_px(7.0))
                                .py(design_px(1.5))
                                .rounded_full()
                                .bg(pill_bg)
                                .text_color(pill_fg)
                                .design_text(style::caption().line(16.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(pill_hover))
                                .focus_visible(|s| s.border_2().border_color(palette.focus))
                                .accessibility_label(retry_copy.clone())
                                .on_click(move |_, window, cx| {
                                    retry_sink.emit(
                                        UiEventKind::TranscribeVoice { force: true },
                                        window,
                                        cx,
                                    );
                                })
                                .child(retry_copy),
                        )
                    })
                    .into_any_element(),
            )
        }
    };

    let transfer_status_reason = object.and_then(|o| {
        if has_local_file {
            return None;
        }
        match &o.transfer {
            TransferState::Expired => Some((tr("moment.voice_note.expired"), true)),
            TransferState::Removed => Some((crate::i18n::transfer(&TransferState::Removed), true)),
            TransferState::NotOnThisDevice => {
                Some((crate::i18n::transfer(&TransferState::NotOnThisDevice), true))
            }
            TransferState::Failed { reason } => {
                if reason.trim().is_empty() {
                    Some((tr("moment.voice_note.decode_failed"), false))
                } else {
                    let is_send_fail =
                        matches!(payload.receipt, ramflux_desktop_core::Receipt::Failed { .. });
                    if !is_send_fail && is_offline_transfer_reason(reason) {
                        Some((tr("moment.voice_note.offline_uncached"), false))
                    } else {
                        Some((crate::i18n::backend_text(reason), false))
                    }
                }
            }
            _ => None,
        }
    });
    let error_state = match snap.failure {
        Some(VoicePlayFailure::InCall) => Some((tr("moment.voice_note.in_call"), false)),
        Some(VoicePlayFailure::DecodeOrDevice) => {
            Some((tr("moment.voice_note.decode_failed"), false))
        }
        Some(VoicePlayFailure::TransferFailed) => {
            transfer_status_reason.or_else(|| Some((tr("moment.voice_note.decode_failed"), false)))
        }
        None => transfer_status_reason,
    };

    let spoken_summary = tr_args(
        "moment.voice_note.with_duration",
        &[("duration", &format_voice_duration(vn.duration_ms))],
    );

    v_flex()
        .id("message-voice-note")
        .aria_label(spoken_summary)
        .test_support()
        .w_full()
        .min_w(design_px(220.0))
        .gap(space(1.))
        .child(
            h_flex().w_full().items_center().gap(space(2.5)).child(play_button).child(
                v_flex().flex_1().min_w_0().gap(space(1.5)).child(waveform_scrubber).child(
                    h_flex()
                        .w_full()
                        .h(design_px(PILL_PX))
                        .items_center()
                        .justify_between()
                        .gap(space(2.))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(space(1.5))
                                .child(
                                    div()
                                        .id("voice-note-duration")
                                        .test_support()
                                        .font_family(palette.font_mono)
                                        .design_text(style::caption().line(16.0))
                                        .text_color(meta_fg)
                                        .child(duration_display),
                                )
                                .when(unplayed_incoming, |row| {
                                    row.child(
                                        div()
                                            .id("voice-note-unheard")
                                            .role(Role::Status)
                                            .aria_label(tr("moment.voice_note.unheard"))
                                            .test_support()
                                            .size(design_px(UNHEARD_DOT_PX))
                                            .rounded_full()
                                            .bg(palette.chart_1),
                                    )
                                }),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap(space(1.5))
                                .child(speed_pill)
                                .child(transcribe_control),
                        ),
                ),
            ),
        )
        .when_some(transcript_block, |col, block| {
            let divider_color =
                if outbound { palette.outgoing_text.opacity(0.22) } else { palette.line };
            col.child(div().w_full().h(px(1.0)).my(design_px(6.0)).bg(divider_color)).child(block)
        })
        .when_some(error_state, |col, (err, muted_notice)| {
            let err_fg = if muted_notice {
                meta_fg
            } else if outbound {
                palette.outgoing_text
            } else {
                crate::tone::text(cx.theme().danger, cx)
            };
            col.child(
                div()
                    .id("voice-note-error")
                    .role(Role::Alert)
                    .aria_label(err.clone())
                    .test_support()
                    .text_size(text_caption())
                    .text_color(err_fg)
                    .child(err),
            )
        })
}

/// Checks whether a live call is active in `store` for voice note rendering.
#[must_use]
pub fn store_has_live_call(store: &ramflux_desktop_core::Store) -> bool {
    has_live_call(store)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The R2 failure mode: stretching a clip to its own peak.
    fn peak_normalised(bars: &[u8]) -> Vec<u8> {
        let peak = bars.iter().copied().max().unwrap_or(0).max(1);
        bars.iter().map(|&b| (u32::from(b) * 100 / u32::from(peak)) as u8).collect()
    }

    #[test]
    fn quiet_clips_stay_low_and_loud_clips_reach_the_top() {
        // Near silence (room noise at 2..6 %) and speech (60..95 %).
        let quiet: Vec<u8> = (0..64).map(|i| 2 + (i % 5) as u8).collect();
        let loud: Vec<u8> = (0..64).map(|i| 60 + ((i * 7) % 36) as u8).collect();
        let quiet_bars = display_bars(&normalize_waveform_bars(&quiet), DISPLAY_BARS);
        let loud_bars = display_bars(&normalize_waveform_bars(&loud), DISPLAY_BARS);
        assert_eq!(quiet_bars.len(), DISPLAY_BARS);
        assert!(quiet_bars.iter().all(|&b| b < 15), "quiet stays below 15 %: {quiet_bars:?}");
        assert!(loud_bars.iter().copied().max().unwrap_or(0) >= 70, "loud reaches 70 %");
        // Negative control: the peak-normalised rendering this guards against
        // turns the same silence into a full-height brick, so the bound above
        // does discriminate.
        let brick = peak_normalised(&quiet);
        assert!(brick.iter().copied().max().unwrap_or(0) >= 70, "control must fail the bound");
    }

    #[test]
    fn pooling_keeps_peaks_and_handles_edges() {
        assert_eq!(display_bars(&[], 4), vec![0, 0, 0, 0]);
        assert!(display_bars(&[10, 20], 0).is_empty());
        let mut spiky = vec![1u8; 64];
        spiky[33] = 90;
        let pooled = display_bars(&spiky, DISPLAY_BARS);
        assert_eq!(pooled.iter().filter(|&&b| b == 90).count(), 1, "a peak survives once");
        assert_eq!(display_bars(&[200, 0], 2), vec![100, 0], "amplitudes clamp to 100");
    }
}
