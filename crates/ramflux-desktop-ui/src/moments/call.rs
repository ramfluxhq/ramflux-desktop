// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Voice call records in the timeline: one line per call that says which
//! way it went and how (its duration, or missed, declined, no answer...).
//! While a call rings or runs the line says so; answering and hanging up
//! live in the incoming-call sheet and the in-call bar, not here (one
//! call, one place to act on it). An ended call offers Call back.

use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _};
use gpui_kit::prelude::*;
use gpui_kit::{App, Hsla, IntoElement, SharedString, div};
use ramflux_desktop_core::{Call, CallDirection, CallOutcome, CallState};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::{DesignText as _, design_px, space, style};

use super::RowRefs;
use crate::bubble::EventSink;
use crate::i18n::tr;

/// `m:ss`, or `h:mm:ss` from an hour on.
pub fn duration_text(ms: u64) -> SharedString {
    let secs = ms / 1000;
    let (h, m, s) = (secs / 3600, (secs / 60) % 60, secs % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}").into() } else { format!("{m}:{s:02}").into() }
}

/// The record's title, detail, icon and whether it reads as a miss.
pub fn summary(call: &Call) -> (SharedString, Option<SharedString>, IconName, bool) {
    let outgoing = call.direction == CallDirection::Outgoing;
    let title = |missed: bool| {
        tr(if missed {
            if call.video_negotiated { "moment.call.missed_video" } else { "moment.call.missed" }
        } else if outgoing {
            if call.video_negotiated {
                "moment.call.outgoing_video"
            } else {
                "moment.call.outgoing"
            }
        } else if call.video_negotiated {
            "moment.call.incoming_video"
        } else {
            "moment.call.incoming"
        })
    };
    let way = if call.video_negotiated {
        IconName::Video
    } else if outgoing {
        IconName::PhoneOutgoing
    } else {
        IconName::PhoneIncoming
    };
    match (call.state, call.outcome()) {
        (_, Some(CallOutcome::Answered { duration_ms })) => {
            (title(false), Some(duration_text(duration_ms)), way, false)
        }
        (_, Some(CallOutcome::Missed)) => (title(true), None, IconName::PhoneMissed, true),
        (_, Some(outcome)) => {
            let detail = match outcome {
                CallOutcome::Declined => "moment.call.declined",
                CallOutcome::NoAnswer => "moment.call.no_answer",
                CallOutcome::Busy => "moment.call.busy",
                CallOutcome::Cancelled => "moment.call.cancelled",
                CallOutcome::AnsweredElsewhere => "moment.call.answered_elsewhere",
                _ => "moment.call.failed",
            };
            (title(false), Some(tr(detail)), IconName::PhoneOff, false)
        }
        (CallState::OutgoingRinging | CallState::IncomingRinging, None) => {
            (title(false), Some(tr("moment.call.ringing")), way, false)
        }
        (CallState::Connecting, None) => {
            (title(false), Some(tr("moment.call.connecting")), IconName::PhoneCall, false)
        }
        (_, None) => (title(false), Some(tr("moment.call.active")), IconName::PhoneCall, false),
    }
}

/// Renders a call record.
pub fn render(
    refs: &RowRefs,
    at: ramflux_desktop_core::Timestamp,
    sink: &EventSink,
    cx: &App,
) -> impl IntoElement {
    let Some(call) = refs.call.as_ref() else {
        return div().id("call-record").into_any_element();
    };
    let (title, detail, icon, missed) = summary(call);
    let spoken: SharedString = match &detail {
        Some(detail) => crate::i18n::clause(&title, detail),
        None => title.clone(),
    };
    let color: Hsla = if missed {
        crate::tone::text(cx.theme().danger, cx)
    } else {
        ramflux_desktop_navigation::palette(cx).secondary
    };
    let call_back = call.state.is_ended().then(|| {
        // The same gate as the header's Call button.
        let on_click = crate::identity::call_gate(refs.call_changed.clone(), sink.clone());
        Button::new("call-back")
            .xsmall()
            .ghost()
            .icon(IconName::Phone)
            .label(tr("moment.call.call_back"))
            .disabled(!refs.call_back)
            .on_click(on_click)
    });
    // RVT-2 rule 7: a compact centred chip on `rf-surface` with the
    // direction icon, the title, the detail and the time on one line; Call
    // back follows as a small text button.
    let palette = ramflux_desktop_navigation::palette(cx);
    let dot = || div().size(design_px(3.0)).rounded_full().bg(palette.secondary.opacity(0.65));
    let time: Option<SharedString> = (at.0 > 0).then(|| crate::i18n::time_of_day(at).into());
    h_flex()
        .w_full()
        .justify_center()
        .items_center()
        .gap(space(1.))
        .child(
            h_flex()
                .id("call-record")
                .aria_label(spoken)
                .flex_none()
                .items_center()
                .gap(space(1.5))
                .h(design_px(24.0))
                .px(space(2.5))
                .rounded_full()
                .bg(palette.surface)
                .design_text(style::meta())
                .child(Icon::new(icon).size(design_px(14.0)).text_color(color))
                .child(
                    div()
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(if missed { color } else { palette.text })
                        .child(title),
                )
                .when_some(detail, |row, detail| {
                    row.child(dot()).child(div().text_color(palette.secondary).child(detail))
                })
                .when_some(time, |row, time| {
                    row.child(dot()).child(div().text_color(palette.secondary).child(time))
                })
                .test_support(),
        )
        .when_some(call_back, |row, button| row.child(button))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_read_as_a_clock() {
        assert_eq!(duration_text(0), "0:00");
        assert_eq!(duration_text(63_400), "1:03");
        assert_eq!(duration_text(3_725_000), "1:02:05");
    }
}
