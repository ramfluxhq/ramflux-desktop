// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! 1:1 Voice & Video Calls in the workspace (`RF-Call-Dark`).
//!
//! - [`IncomingCall`]: non-focus-stealing dark ambient incoming call card
//!   with pulsing hero avatar, call-type badge, optional background-account
//!   tag, and circular Decline / Accept actions.
//! - [`CallUiState`]: shared presentation state driving the expanded dark
//!   cinema stage ([`CallStageOverlay`]) and minimized emerald return strip
//!   ([`CallBar`]) without ever mounting duplicate element IDs simultaneously.
//! - [`VideoFrameSlot`]: GPU-leak-free presenter for decoded `RenderImage`
//!   frames via `window.paint_image` + `cx.drop_image`.
//! - [`call_blocked`]: why the call button of a direct conversation is
//!   disabled.

#[path = "call_tokens.rs"]
mod call_tokens;

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{
    Button, ButtonCustomVariant, ButtonRounded, ButtonVariants as _,
};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, Size, StyledExt as _,
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    Animation, AnimationExt as _, App, Bounds, Context, Corners, ElementId, Entity, FocusHandle,
    Focusable, FontWeight, Hsla, IntoElement, KeyDownEvent, MouseButton, ObjectFit, Pixels, Point,
    Render, RenderImage, Role, SharedString, Subscription, Task, Window, canvas, div, ease_in_out,
    linear_color_stop, linear_gradient, px,
};
use ramflux_desktop_core::{
    AccountId, Call, CallEndReason, CallFailureReason, CallId, CallState, CallTranslationLane,
    CallTranslationMixPolicy, CallTranslationSubtitle, ContextId, IntentError, Store, Timestamp,
    UiEventKind, check_start_call, methods, selectors,
};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, h_flex, is_rtl};
use ramflux_desktop_navigation::scale::{
    DesignText as _, design_px, space, style as text_style, text_caption, text_meta, text_secondary,
};

use crate::app::{CallAudioView, CallQuality, StoreEvent, StoreHandle, wall_clock_now};
use crate::bubble::EventSink;
use crate::i18n::{self, tr, tr_args};
use crate::moments::call::duration_text;
use call_tokens::{
    AmbientTone, BAR_AVATAR_PX, BAR_BTN_PX, BAR_ICON_PX, BAR_MIN_H_PX, DOCK_BTN_PX, DOCK_ICON_PX,
    HERO_AVATAR_COMPACT_PX, HERO_AVATAR_PX, INCOMING_AVATAR_PX, INCOMING_BTN_PX,
    INCOMING_CARD_W_PX, INCOMING_ICON_PX, PIP_BOTTOM_HUD_INSET_PX, PIP_EDGE_INSET_PX, PIP_H_PX,
    PIP_RADIUS_PX, PIP_TOP_HUD_INSET_PX, PIP_W_PX, PULSE_DOT_PX, STAGE_TOP_BAR_PX,
    STAGE_TOP_BTN_PX, VIDEO_BTN_PX, VIDEO_CAPSULE_H_PX, VIDEO_ICON_PX, accept_emerald,
    accept_emerald_hover, avatar_ring_border, danger_red, danger_red_hover, emerald_strip_border,
    emerald_strip_bottom, emerald_strip_top, glass_active_fg, glass_active_fill,
    glass_active_hover, glass_disabled_fg, glass_disabled_fill, glass_idle_border, glass_idle_fill,
    glass_idle_hover, glass_pill_fill, hud_capsule_bg, hud_capsule_border, icon_camera_off,
    icon_maximize, icon_volume, icon_wifi_off, ink_muted, ink_primary, ink_secondary, ink_white,
    pip_bg, pip_border, scrim_bottom, scrim_clear, scrim_top, signal_fair, signal_poor,
    tabular_font, transparent_color, video_canvas_bg, warning_amber, warning_glass_bg,
    warning_glass_border,
};

/// System Settings, Privacy & Security, Microphone (macOS).
pub const MICROPHONE_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone";

/// System Settings, Privacy & Security, Camera (macOS).
pub const CAMERA_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Camera";

const HUD_AUTOHIDE_MS: u64 = 3_500;
const TERMINAL_HOLD_MS: u64 = 1_200;
const COMPACT_STAGE_HEIGHT_PX: f32 = 560.0;
const CALL_STAGE_KEY_CONTEXT: &str = "CallStage";

/// Quarter-turn clockwise rotation applied to decoded video frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoRotation {
    #[default]
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

impl VideoRotation {
    /// Converts a raw `0..=3` wire rotation into [`VideoRotation`].
    pub const fn from_quarter_turns(turns: u16) -> Self {
        match turns % 4 {
            1 => Self::Deg90,
            2 => Self::Deg180,
            3 => Self::Deg270,
            _ => Self::Deg0,
        }
    }
}

/// Presenter slot for live decoded video frames (`RenderImage`).
///
/// Tracks replaced frames in `pending_drops` and explicitly removes them from
/// GPUI's GPU sprite atlas via `cx.drop_image(old_frame, Some(window))` so
/// 30 fps frame replacement never leaks GPU atlas memory.
#[derive(Default)]
pub struct VideoFrameSlot {
    current: Option<Arc<RenderImage>>,
    rotation: VideoRotation,
    mirrored: bool,
    pending_drops: Vec<Arc<RenderImage>>,
}

impl VideoFrameSlot {
    /// Whether a decoded video frame is currently ready to paint.
    pub fn has_frame(&self) -> bool {
        self.current.is_some()
    }

    /// Current frame handle, if any.
    pub fn frame(&self) -> Option<&Arc<RenderImage>> {
        self.current.as_ref()
    }

    /// Current frame rotation.
    pub fn rotation(&self) -> VideoRotation {
        self.rotation
    }

    /// Whether horizontal self-view mirroring is requested.
    pub fn mirrored(&self) -> bool {
        self.mirrored
    }

    /// Number of superseded frames awaiting `cx.drop_image`.
    pub fn pending_drop_count(&self) -> usize {
        self.pending_drops.len()
    }

    /// Replaces the displayed frame, queueing the previous frame for GPU drop.
    pub fn set_frame(
        &mut self,
        next: Option<Arc<RenderImage>>,
        rotation: VideoRotation,
        mirrored: bool,
    ) {
        if let Some(old) = self.current.take() {
            let same_id = next.as_ref().is_some_and(|fresh| fresh.id == old.id);
            if !same_id {
                self.pending_drops.push(old);
            }
        }
        self.current = next;
        self.rotation = rotation;
        self.mirrored = mirrored;
    }

    /// Clears the displayed frame and queues it for GPU atlas eviction.
    pub fn clear(&mut self) {
        if let Some(old) = self.current.take() {
            self.pending_drops.push(old);
        }
        self.rotation = VideoRotation::Deg0;
        self.mirrored = false;
    }

    /// Releases every queued superseded frame from GPUI's GPU sprite atlas.
    pub fn flush_drops(&mut self, window: &mut Window, cx: &mut App) {
        for old in self.pending_drops.drain(..) {
            cx.drop_image(old, Some(window));
        }
    }
}

/// Computes `ObjectFit::Cover` aspect-fill bounds for painting a video frame
/// into `viewport`, accounting for quarter-turn rotation metadata.
pub fn cover_image_bounds(
    viewport: Bounds<Pixels>,
    image_size: gpui_kit::Size<gpui_kit::DevicePixels>,
    rotation: VideoRotation,
) -> Bounds<Pixels> {
    let effective = match rotation {
        VideoRotation::Deg90 | VideoRotation::Deg270 => {
            gpui_kit::size(image_size.height, image_size.width)
        }
        VideoRotation::Deg0 | VideoRotation::Deg180 => image_size,
    };
    if i32::from(effective.width) <= 0 || i32::from(effective.height) <= 0 {
        return viewport;
    }
    ObjectFit::Cover.get_bounds(viewport, effective)
}

fn paint_video_slot(slot: &VideoFrameSlot, corner_radius_px: f32) -> Option<gpui_kit::AnyElement> {
    let frame = slot.frame()?.clone();
    if frame.frame_count() == 0 {
        return None;
    }
    let rotation = slot.rotation();
    let corner_radius_rems = design_px(corner_radius_px);
    Some(
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let image_bounds = cover_image_bounds(bounds, frame.size(0), rotation);
                let radius = corner_radius_rems.to_pixels(window.rem_size());
                let _ =
                    window.paint_image(bounds, image_bounds, Corners::all(radius), frame, 0, false);
            },
        )
        .size_full()
        .into_any_element(),
    )
}

/// Snapped corner of the draggable local PiP camera preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PipCorner {
    TopStart,
    TopEnd,
    BottomStart,
    #[default]
    BottomEnd,
}

impl PipCorner {
    fn is_top(self) -> bool {
        matches!(self, Self::TopStart | Self::TopEnd)
    }

    fn is_start(self) -> bool {
        matches!(self, Self::TopStart | Self::BottomStart)
    }

    /// Determines the nearest corner to `pos` within `stage`.
    pub fn nearest(pos: Point<Pixels>, stage: Bounds<Pixels>, rtl: bool) -> Self {
        let mid_x = stage.origin.x + stage.size.width * 0.5;
        let mid_y = stage.origin.y + stage.size.height * 0.5;
        let is_start = if rtl { pos.x >= mid_x } else { pos.x < mid_x };
        let is_top = pos.y < mid_y;
        match (is_top, is_start) {
            (true, true) => Self::TopStart,
            (true, false) => Self::TopEnd,
            (false, true) => Self::BottomStart,
            (false, false) => Self::BottomEnd,
        }
    }
}

/// Whether an ended call's outcome represents an actual error (styled with
/// danger emphasis) rather than an expected non-error outcome (`Busy`,
/// `Declined`, `Timeout`, `Cancelled`), which uses neutral styling.
pub const fn is_call_failure_outcome(state: CallState) -> bool {
    use ramflux_desktop_core::CallEndReason;
    !matches!(
        state,
        CallState::Ended(
            CallEndReason::Busy
                | CallEndReason::Declined
                | CallEndReason::Timeout
                | CallEndReason::Cancelled
        )
    )
}

/// Why a call cannot be placed in `context` now, translated; `None` when
/// it can. Calls exist only in direct conversations (no button elsewhere).
/// A peer whose identity change is not accepted is not a block: the call
/// button then opens the identity change sheet (see
/// [`crate::identity::call_gate`]).
pub fn call_blocked(store: &Store, context: &ContextId) -> Option<SharedString> {
    if let Some(reason) = i18n::unsupported(store, methods::CALL_INVITE) {
        return Some(reason);
    }
    // Design K40: no call can be placed while the source is offline.
    if store.source_status() == ramflux_desktop_core::SourceStatus::Disconnected {
        return Some(tr("call_ui.offline"));
    }
    let error = check_start_call(store, context).err()?;
    Some(tr(match error {
        IntentError::IdentityUnresolved(_) => return None,
        IntentError::CallInProgress => "call.blocked.in_progress",
        IntentError::NotReachable(_) => "call.blocked.unreachable",
        IntentError::AgentVoiceCallUnsupported(_) => "call.blocked.agent_voice",
        _ => "call.blocked.unavailable",
    }))
}

const TRANSLATION_PAIRS: [(&str, &str, &str); 4] = [
    ("zh", "en", "call.translation.pair.zh_en"),
    ("ja", "en", "call.translation.pair.ja_en"),
    ("ko", "en", "call.translation.pair.ko_en"),
    ("es", "en", "call.translation.pair.es_en"),
];

fn translation_mix_key(policy: CallTranslationMixPolicy) -> &'static str {
    match policy {
        CallTranslationMixPolicy::TranslationOnly => "call.translation.mix.translation_only",
        CallTranslationMixPolicy::DuckOriginal => "call.translation.mix.duck_original",
        CallTranslationMixPolicy::PassthroughOriginal => {
            "call.translation.mix.passthrough_original"
        }
    }
}

fn format_translation_error(reason: &str) -> SharedString {
    let generic = tr("backend.failure.generic");
    let mapped = i18n::backend_text(reason);
    if reason.starts_with("backend.") || mapped != generic {
        mapped
    } else {
        SharedString::from(reason.to_owned())
    }
}

/// Live conversational phase shown on an Agent 1:1 voice call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AgentCallPhase {
    Dialing,
    Connecting,
    Listening,
    Thinking,
    Speaking,
}

impl AgentCallPhase {
    const fn label_key(self) -> &'static str {
        match self {
            Self::Dialing => "call.agent.phase.dialing",
            Self::Connecting => "call.agent.phase.connecting",
            Self::Listening => "call.agent.phase.listening",
            Self::Thinking => "call.agent.phase.thinking",
            Self::Speaking => "call.agent.phase.speaking",
        }
    }
}

fn derive_agent_call_phase(store: &Store, call: &Call, now: Timestamp) -> AgentCallPhase {
    match call.state {
        CallState::OutgoingRinging | CallState::IncomingRinging => AgentCallPhase::Dialing,
        CallState::Connecting => AgentCallPhase::Connecting,
        CallState::Ended(_) => AgentCallPhase::Listening,
        CallState::Active => {
            let progress = store.live_agent_progress(&call.context_id, now);
            let streaming_moment = store.in_progress().any(|m| {
                m.context_id == call.context_id
                    && matches!(m.kind, ramflux_desktop_core::MomentKind::Message(_))
                    && store.participant_is_agent(&m.origin)
            });
            let speaking_subtitle = store
                .call_translation_subtitles(&call.id)
                .last()
                .is_some_and(|s| s.source_lane == CallTranslationLane::Far && s.provisional);
            if progress.is_some_and(|p| p.kind == "delta" || p.state.as_deref() == Some("speaking"))
                || streaming_moment
                || speaking_subtitle
            {
                AgentCallPhase::Speaking
            } else if progress.is_some()
                || selectors::active_agent_turn_at(store, &call.context_id, now).is_some()
            {
                AgentCallPhase::Thinking
            } else {
                AgentCallPhase::Listening
            }
        }
    }
}

fn resolve_agent_interrupt_target(
    store: &Store,
    call: &Call,
    phase: AgentCallPhase,
    now: Timestamp,
) -> Option<(String, Option<String>)> {
    if call.state != CallState::Active {
        return None;
    }
    if let Some(target) = selectors::active_agent_turn_at(store, &call.context_id, now) {
        return Some(target);
    }
    if matches!(phase, AgentCallPhase::Thinking | AgentCallPhase::Speaking) {
        let agent_id = store
            .agent_for_participant(&call.peer)
            .map_or_else(|| call.peer.as_str().to_owned(), |rec| rec.agent_anchor.clone());
        return Some((agent_id, None));
    }
    None
}

fn active_agent_streaming_caption(store: &Store, context_id: &ContextId) -> Option<SharedString> {
    store
        .in_progress()
        .filter(|m| m.context_id == *context_id && store.participant_is_agent(&m.origin))
        .find_map(|m| store.body(&m.id))
        .map(ramflux_desktop_navigation::row::list_text)
        .filter(|s| !s.trim().is_empty())
}

#[derive(Clone)]
struct TranslationUiSnapshot {
    call_id: CallId,
    can_toggle: bool,
    unsupported: Option<SharedString>,
    enabled: bool,
    options_open: bool,
    pair_ix: usize,
    mix: CallTranslationMixPolicy,
    voice_id: Option<String>,
    last_error: Option<String>,
    subtitles: Vec<CallTranslationSubtitle>,
    peer_name: SharedString,
    agent_caption: Option<SharedString>,
}

impl TranslationUiSnapshot {
    fn toggle_event(&self, next_enabled: bool) -> UiEventKind {
        if next_enabled {
            let (near, far, _) = TRANSLATION_PAIRS[self.pair_ix.min(TRANSLATION_PAIRS.len() - 1)];
            UiEventKind::CallTranslationToggled {
                call_id: self.call_id.clone(),
                enabled: true,
                near_lang: Some(near.to_owned()),
                far_lang: Some(far.to_owned()),
                near_mix_policy: Some(self.mix),
                far_mix_policy: Some(self.mix),
                voice_id: self.voice_id.clone(),
                peer_voice_cloning: None,
            }
        } else {
            UiEventKind::CallTranslationToggled {
                call_id: self.call_id.clone(),
                enabled: false,
                near_lang: None,
                far_lang: None,
                near_mix_policy: None,
                far_mix_policy: None,
                voice_id: None,
                peer_voice_cloning: None,
            }
        }
    }
}

fn render_translation_strip(
    snap: &TranslationUiSnapshot,
    state_entity: &Entity<CallUiState>,
    sink: &EventSink,
    dark_stage: bool,
    cx: &App,
) -> Option<gpui_kit::AnyElement> {
    let show_controls = snap.can_toggle && (snap.enabled || snap.options_open);
    let has_error = snap.last_error.is_some();
    let has_subtitles = !snap.subtitles.is_empty();
    let has_agent_caption = !has_subtitles && snap.agent_caption.is_some();
    if !show_controls && !has_error && !has_subtitles && !has_agent_caption {
        return None;
    }

    let chip_btn = |id: ElementId, label: SharedString, selected: bool, cx: &App| {
        let (fill, hover, fg, border) = if selected {
            (glass_active_fill(), glass_active_hover(), glass_active_fg(), glass_active_fill())
        } else if dark_stage {
            (glass_idle_fill(), glass_idle_hover(), ink_white(), glass_idle_border())
        } else {
            (
                cx.theme().secondary,
                cx.theme().secondary.opacity(0.85),
                cx.theme().foreground,
                cx.theme().border,
            )
        };
        let variant =
            ButtonCustomVariant::new(cx).color(fill).hover(hover).active(hover).foreground(fg);
        Button::new(id)
            .xsmall()
            .custom(variant)
            .px(space(2.5))
            .py(space(0.5))
            .rounded(ButtonRounded::Size(px(12.0)))
            .bg(fill)
            .text_color(fg)
            .border_1()
            .border_color(border)
            .selected(selected)
            .toggled(selected)
            .accessibility_label(label.clone())
            .label(label)
    };

    let controls_row = show_controls.then(|| {
        let pair_buttons = TRANSLATION_PAIRS.iter().enumerate().map(|(ix, (near, far, key))| {
            let selected = snap.pair_ix == ix;
            let state_pair = state_entity.clone();
            let sink_pair = sink.clone();
            let call_id = snap.call_id.clone();
            let enabled = snap.enabled;
            let mix = snap.mix;
            let voice_id = snap.voice_id.clone();
            let near_code = (*near).to_owned();
            let far_code = (*far).to_owned();
            chip_btn(
                ElementId::from(format!("call-translation-pair-{near}-{far}")),
                tr(key),
                selected,
                cx,
            )
            .on_click(move |_, window, cx| {
                state_pair.update(cx, |s, cx| {
                    s.translation_pair_ix = ix;
                    s.bump_hud(cx);
                });
                if enabled {
                    sink_pair.emit(
                        UiEventKind::CallTranslationToggled {
                            call_id: call_id.clone(),
                            enabled: true,
                            near_lang: Some(near_code.clone()),
                            far_lang: Some(far_code.clone()),
                            near_mix_policy: Some(mix),
                            far_mix_policy: Some(mix),
                            voice_id: voice_id.clone(),
                            peer_voice_cloning: None,
                        },
                        window,
                        cx,
                    );
                }
            })
        });
        let mix_buttons = CallTranslationMixPolicy::ALL.into_iter().map(|policy| {
            let selected = snap.mix == policy;
            let state_mix = state_entity.clone();
            let sink_mix = sink.clone();
            let call_id = snap.call_id.clone();
            let enabled = snap.enabled;
            let (near, far, _) = TRANSLATION_PAIRS[snap.pair_ix.min(TRANSLATION_PAIRS.len() - 1)];
            let near_code = near.to_owned();
            let far_code = far.to_owned();
            let voice_id = snap.voice_id.clone();
            chip_btn(
                ElementId::from(format!("call-translation-mix-{}", policy.wire())),
                tr(translation_mix_key(policy)),
                selected,
                cx,
            )
            .on_click(move |_, window, cx| {
                state_mix.update(cx, |s, cx| {
                    s.translation_mix = policy;
                    s.bump_hud(cx);
                });
                if enabled {
                    sink_mix.emit(
                        UiEventKind::CallTranslationToggled {
                            call_id: call_id.clone(),
                            enabled: true,
                            near_lang: Some(near_code.clone()),
                            far_lang: Some(far_code.clone()),
                            near_mix_policy: Some(policy),
                            far_mix_policy: Some(policy),
                            voice_id: voice_id.clone(),
                            peer_voice_cloning: None,
                        },
                        window,
                        cx,
                    );
                }
            })
        });
        h_flex()
            .id("call-translation-controls")
            .test_support()
            .w_full()
            .gap(space(1.5))
            .flex_wrap()
            .items_center()
            .children(pair_buttons)
            .children(mix_buttons)
    });

    let error_banner = snap.last_error.as_deref().map(|err| {
        let rendered = format_translation_error(err);
        let text = tr_args("call.translation.error", &[("reason", &rendered)]);
        if dark_stage {
            glass_warning_banner("call-translation-error", text, None)
        } else {
            light_warning_banner("call-translation-error", text, None, cx)
        }
    });

    let subtitles_panel = has_subtitles.then(|| {
        let card_bg = if dark_stage { hud_capsule_bg() } else { cx.theme().secondary.opacity(0.6) };
        let card_border = if dark_stage { hud_capsule_border() } else { cx.theme().border };
        let primary_fg = if dark_stage { ink_white() } else { cx.theme().foreground };
        let secondary_fg = if dark_stage { ink_secondary() } else { cx.theme().muted_foreground };
        v_flex()
            .id("call-translation-subtitles")
            .role(Role::Log)
            .aria_label(tr("call.translation.toggle"))
            .test_support()
            .w_full()
            .gap(space(1.5))
            .px(space(3.))
            .py(space(2.))
            .rounded(design_px(12.0))
            .bg(card_bg)
            .border_1()
            .border_color(card_border)
            .children(snap.subtitles.iter().map(|clause| {
                let speaker = match clause.source_lane {
                    CallTranslationLane::Near => tr("call.translation.lane.near"),
                    CallTranslationLane::Far => snap.peer_name.clone(),
                };
                let mut a11y_parts: Vec<&str> = vec![speaker.as_ref()];
                if !clause.src_text.is_empty() {
                    a11y_parts.push(clause.src_text.as_str());
                }
                if !clause.dst_text.is_empty() {
                    a11y_parts.push(clause.dst_text.as_str());
                }
                let spoken = i18n::join_all(&a11y_parts);
                let row_opacity = if clause.provisional { 0.80 } else { 1.0 };
                v_flex()
                    .id(ElementId::from(format!(
                        "call-subtitle-{}-{}-{}",
                        clause.source_lane.wire(),
                        clause.segment_id,
                        clause.clause_index
                    )))
                    .role(Role::Status)
                    .aria_label(spoken)
                    .test_support()
                    .opacity(row_opacity)
                    .gap(space(0.5))
                    .child(
                        h_flex()
                            .gap(space(1.5))
                            .items_center()
                            .child(
                                div()
                                    .text_size(text_caption())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(secondary_fg)
                                    .child(speaker),
                            )
                            .when(clause.provisional, |hdr| {
                                hdr.child(
                                    div()
                                        .px(space(1.5))
                                        .rounded_full()
                                        .border_1()
                                        .border_color(card_border)
                                        .text_size(text_meta())
                                        .text_color(secondary_fg)
                                        .child(tr("call.translation.provisional")),
                                )
                            }),
                    )
                    .when(!clause.src_text.is_empty(), |col| {
                        col.child(
                            div()
                                .text_size(text_caption())
                                .text_color(secondary_fg)
                                .whitespace_normal()
                                .child(clause.src_text.clone()),
                        )
                    })
                    .when(!clause.dst_text.is_empty(), |col| {
                        col.child(
                            div()
                                .text_size(text_secondary())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(primary_fg)
                                .whitespace_normal()
                                .child(clause.dst_text.clone()),
                        )
                    })
            }))
    });

    let live_agent_caption =
        snap.agent_caption.as_ref().filter(|_| !has_subtitles).map(|caption| {
            let card_bg =
                if dark_stage { hud_capsule_bg() } else { cx.theme().secondary.opacity(0.6) };
            let card_border = if dark_stage { hud_capsule_border() } else { cx.theme().border };
            let primary_fg = if dark_stage { ink_white() } else { cx.theme().foreground };
            div()
                .id("agent-call-live-caption")
                .role(Role::Status)
                .aria_label(caption.clone())
                .test_support()
                .w_full()
                .px(space(3.))
                .py(space(1.5))
                .rounded(design_px(10.0))
                .bg(card_bg)
                .border_1()
                .border_color(card_border)
                .text_size(text_secondary())
                .text_color(primary_fg)
                .whitespace_normal()
                .child(caption.clone())
        });

    let mut container = v_flex().w_full().gap(space(2.));
    if dark_stage {
        container = container.max_w(design_px(600.0)).px(space(4.));
    } else {
        container = container
            .px(space(4.))
            .py(space(2.))
            .bg(cx.theme().background)
            .border_b_1()
            .border_color(cx.theme().border);
    }
    Some(
        container
            .children(controls_row)
            .children(error_banner)
            .children(subtitles_panel)
            .children(live_agent_caption)
            .into_any_element(),
    )
}

fn peer_name(store: &Store, call: &Call) -> SharedString {
    store.participant(&call.peer).map_or_else(
        || SharedString::from(call.peer.to_string()),
        |p| SharedString::from(p.display.clone()),
    )
}

fn failure_detail_key(call: &Call) -> &'static str {
    match (call.state, call.failure_reason) {
        (CallState::Ended(CallEndReason::Busy), _) => "call_ui.busy",
        (CallState::Ended(CallEndReason::Declined), _) => "call_ui.declined",
        (CallState::Ended(CallEndReason::Timeout), _) => "call_ui.timeout",
        (_, Some(CallFailureReason::AuthorityUnavailable)) => {
            "call_ui.failure.authority_unavailable"
        }
        (_, Some(CallFailureReason::AuthorityRefused)) => "call_ui.failure.authority_refused",
        (_, Some(CallFailureReason::RelayUnavailable)) => "call_ui.failure.relay_unavailable",
        (_, Some(CallFailureReason::MediaLeaseExpired)) => "call_ui.failure.media_lease_expired",
        (_, Some(CallFailureReason::DaemonRestarted)) => "call_ui.failure.daemon_restarted",
        (_, Some(CallFailureReason::SignalingUnavailable)) => {
            "call_ui.failure.signaling_unavailable"
        }
        _ => "call_ui.failed_help",
    }
}

/// Visual button kind for dark-ambient call controls.
#[derive(Debug, Clone, Copy)]
enum CallButtonTone {
    Glass { active: bool },
    Danger,
    Accept,
}

#[derive(Debug, Clone, Copy)]
struct CircleButtonSpec {
    diameter_px: f32,
    icon_px: f32,
    tone: CallButtonTone,
    disabled: bool,
}

fn call_circle_button(
    id: &'static str,
    icon: Icon,
    spec: CircleButtonSpec,
    a11y_label: SharedString,
    cx: &App,
) -> Button {
    let CircleButtonSpec { diameter_px, icon_px, tone, disabled } = spec;
    let (fill, hover, fg, border) = if disabled {
        (glass_disabled_fill(), glass_disabled_fill(), glass_disabled_fg(), transparent_color())
    } else {
        match tone {
            CallButtonTone::Glass { active: true } => {
                (glass_active_fill(), glass_active_hover(), glass_active_fg(), glass_active_fill())
            }
            CallButtonTone::Glass { active: false } => {
                (glass_idle_fill(), glass_idle_hover(), ink_white(), glass_idle_border())
            }
            CallButtonTone::Danger => (danger_red(), danger_red_hover(), ink_white(), danger_red()),
            CallButtonTone::Accept => {
                (accept_emerald(), accept_emerald_hover(), ink_white(), accept_emerald())
            }
        }
    };
    let variant =
        ButtonCustomVariant::new(cx).color(fill).hover(hover).active(hover).foreground(fg);
    let toggled = match tone {
        CallButtonTone::Glass { active } => Some(active),
        CallButtonTone::Danger | CallButtonTone::Accept => None,
    };
    let button = Button::new(id)
        .custom(variant)
        .with_size(Size::Size(px(diameter_px)))
        .w(design_px(diameter_px))
        .h(design_px(diameter_px))
        .p_0()
        .rounded(ButtonRounded::Size(px(diameter_px * 0.5)))
        .bg(fill)
        .text_color(fg)
        .border_1()
        .border_color(border)
        .disabled(disabled)
        .accessibility_label(a11y_label)
        .child(icon.size(design_px(icon_px)).text_color(fg));
    match toggled {
        Some(active) => button.selected(active).toggled(active),
        None => button,
    }
}

fn call_dock_item(button: Button, caption: SharedString, disabled: bool) -> gpui_kit::Div {
    v_flex().items_center().gap(space(1.5)).child(button).child(
        div()
            .text_size(text_meta())
            .font_weight(FontWeight::MEDIUM)
            .text_color(if disabled { glass_disabled_fg() } else { ink_secondary() })
            .max_w(design_px(80.0))
            .truncate()
            .child(caption),
    )
}

/// Pulsing concentric halo + circular peer avatar for the voice/incoming hero.
fn pulsing_hero_avatar(
    ring_id: &'static str,
    name: &SharedString,
    avatar_path: Option<&str>,
    avatar_px: f32,
    pulse_active: bool,
    gentle_breath: bool,
) -> gpui_kit::Div {
    let palette = ramflux_desktop_navigation::generated::rf_tokens::RFTheme::dark();
    let ring_max = if gentle_breath { avatar_px + 24.0 } else { avatar_px + 52.0 };
    let container_size = avatar_px + 56.0;
    let ring_layer = |id: &'static str, delay_ms: u64, base_alpha: f32| {
        let dur = Duration::from_millis(2200 + delay_ms);
        div()
            .absolute()
            .rounded_full()
            .border_1()
            .border_color(ink_white().opacity(base_alpha))
            .bg(ink_white().opacity(base_alpha * 0.25))
            .with_animation(
                id,
                Animation::new(dur).repeat().with_easing(ease_in_out),
                move |el, t| {
                    let phase = if gentle_breath {
                        // Calm sinusoidal breath between 0..1..0.
                        1.0 - (t * 2.0 - 1.0).abs()
                    } else {
                        t
                    };
                    let size = avatar_px + (ring_max - avatar_px) * phase;
                    let alpha = if gentle_breath {
                        base_alpha * (0.45 + 0.55 * phase)
                    } else {
                        base_alpha * (1.0 - phase)
                    };
                    el.size(design_px(size)).opacity(alpha)
                },
            )
    };

    div()
        .relative()
        .flex()
        .items_center()
        .justify_center()
        .size(design_px(container_size))
        .when(pulse_active, |wrap| {
            wrap.child(ring_layer(ring_id, 0, 0.30))
                .when(!gentle_breath, |wrap| wrap.child(ring_layer("call-pulse-outer", 650, 0.20)))
        })
        .when(!pulse_active, |wrap| {
            wrap.child(
                div()
                    .absolute()
                    .size(design_px(avatar_px + 12.0))
                    .rounded_full()
                    .border_1()
                    .border_color(avatar_ring_border()),
            )
        })
        .child(
            div()
                .rounded_full()
                .p(design_px(2.0))
                .border_2()
                .border_color(avatar_ring_border())
                .child(crate::avatar::avatar_sized_with_image(
                    ramflux_desktop_navigation::row::initial(name),
                    ramflux_desktop_navigation::generated::catalog::AvatarKind::Person,
                    avatar_path,
                    avatar_px,
                    palette,
                )),
        )
}

/// The card of a call ringing here.
pub struct IncomingCall {
    store: Entity<StoreHandle>,
    sink: EventSink,
    _subscription: Subscription,
}

impl IncomingCall {
    /// A card reading `store`, emitting through `sink` (the root sink).
    pub fn new(store: Entity<StoreHandle>, sink: EventSink, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(&store, |_, _, event: &StoreEvent, cx| {
            let relevant = match event {
                StoreEvent::Changed(changes) => changes.touches_calls(),
                StoreEvent::BackgroundChanged(_) => true,
                StoreEvent::CallAudio | StoreEvent::Inspected | StoreEvent::FocusChanged(_) => {
                    false
                }
            };
            if relevant {
                cx.notify();
            }
        });
        Self { store, sink, _subscription: subscription }
    }

    /// The call the card shows: the earliest ringing one, while this device
    /// is in no other call.
    pub fn shown(store: &Store) -> Option<&Call> {
        if selectors::current_call(store).is_some() {
            return None;
        }
        selectors::ringing_calls(store).into_iter().next()
    }
}

impl Render for IncomingCall {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let handle = self.store.read(cx);
        let Some(incoming) = handle.incoming_ringing_call() else {
            return div().id("incoming-call").into_any_element();
        };
        let store = incoming.store;
        let call = incoming.call;
        let name = peer_name(store, call);
        let peer_avatar = store.contact_avatar_path(&call.peer).map(str::to_owned);
        let more = incoming.more;
        let answer_blocked = i18n::unsupported(store, methods::CALL_ANSWER);
        let is_video = call.video_offered;
        let switch_account = incoming.is_background.then(|| incoming.account.cloned()).flatten();
        let account_label = incoming.account_label;
        let (decline, answer_audio, answer_video) =
            (self.sink.clone(), self.sink.clone(), self.sink.clone());
        let (decline_store, answer_audio_store, answer_video_store) =
            (self.store.clone(), self.store.clone(), self.store.clone());
        let (decline_account, answer_audio_account, answer_video_account) =
            (switch_account.clone(), switch_account.clone(), switch_account);
        let (decline_id, answer_audio_id, answer_video_id) =
            (call.id.clone(), call.id.clone(), call.id.clone());
        let ringing_palette = AmbientTone::Ringing.palette();
        let decline_btn = call_circle_button(
            "incoming-decline",
            Icon::new(IconName::PhoneOff),
            CircleButtonSpec {
                diameter_px: INCOMING_BTN_PX,
                icon_px: INCOMING_ICON_PX,
                tone: CallButtonTone::Danger,
                disabled: false,
            },
            tr("call.decline"),
            cx,
        )
        .on_click(move |_, window, cx| {
            if let Some(account) = decline_account.as_ref() {
                let switched = decline_store.update(cx, |handle, cx| {
                    handle.set_active_account(account, cx);
                    handle.active_account() == Some(account)
                });
                if !switched {
                    return;
                }
            }
            decline.emit(
                UiEventKind::CallAnswered {
                    call_id: decline_id.clone(),
                    accept: false,
                    video: false,
                },
                window,
                cx,
            );
        });
        let accept_audio_action =
            move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut App| {
                if let Some(account) = answer_audio_account.as_ref() {
                    let switched = answer_audio_store.update(cx, |handle, cx| {
                        handle.set_active_account(account, cx);
                        handle.active_account() == Some(account)
                    });
                    if !switched {
                        return;
                    }
                }
                answer_audio.emit(
                    UiEventKind::CallAnswered {
                        call_id: answer_audio_id.clone(),
                        accept: true,
                        video: false,
                    },
                    window,
                    cx,
                );
            };
        let accept_primary_btn = if is_video {
            call_circle_button(
                "incoming-answer-video",
                Icon::new(IconName::Video),
                CircleButtonSpec {
                    diameter_px: INCOMING_BTN_PX,
                    icon_px: INCOMING_ICON_PX,
                    tone: CallButtonTone::Accept,
                    disabled: answer_blocked.is_some(),
                },
                tr("call.answer_with_video"),
                cx,
            )
            .when_some(answer_blocked.clone(), |button, reason| button.tooltip(reason))
            .on_click(move |_, window, cx| {
                if let Some(account) = answer_video_account.as_ref() {
                    let switched = answer_video_store.update(cx, |handle, cx| {
                        handle.set_active_account(account, cx);
                        handle.active_account() == Some(account)
                    });
                    if !switched {
                        return;
                    }
                }
                answer_video.emit(
                    UiEventKind::CallAnswered {
                        call_id: answer_video_id.clone(),
                        accept: true,
                        video: true,
                    },
                    window,
                    cx,
                );
            })
        } else {
            call_circle_button(
                "incoming-answer",
                Icon::new(IconName::Phone),
                CircleButtonSpec {
                    diameter_px: INCOMING_BTN_PX,
                    icon_px: INCOMING_ICON_PX,
                    tone: CallButtonTone::Accept,
                    disabled: answer_blocked.is_some(),
                },
                tr("call.answer"),
                cx,
            )
            .when_some(answer_blocked.clone(), |button, reason| button.tooltip(reason))
            .on_click(accept_audio_action.clone())
        };
        let audio_only_pill = is_video.then(|| {
            let variant = ButtonCustomVariant::new(cx)
                .color(glass_idle_fill())
                .hover(glass_idle_hover())
                .active(glass_idle_hover())
                .foreground(ink_white());
            Button::new("incoming-answer")
                .small()
                .custom(variant)
                .h(design_px(32.0))
                .px(space(3.5))
                .rounded(ButtonRounded::Size(px(16.0)))
                .bg(glass_idle_fill())
                .text_color(ink_white())
                .border_1()
                .border_color(glass_idle_border())
                .disabled(answer_blocked.is_some())
                .when_some(answer_blocked.clone(), |button, reason| button.tooltip(reason))
                .accessibility_label(tr("call.answer_audio_only"))
                .child(
                    h_flex()
                        .gap(space(1.5))
                        .items_center()
                        .child(Icon::new(IconName::Phone).xsmall().text_color(ink_white()))
                        .child(
                            div()
                                .text_size(text_meta())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ink_white())
                                .child(tr("call.answer_audio_only")),
                        ),
                )
                .on_click(accept_audio_action)
        });

        v_flex()
            .id("incoming-call")
            .role(Role::Alert)
            .aria_label(tr_args("call.incoming.a11y", &[("name", &name)]))
            .w(design_px(INCOMING_CARD_W_PX))
            .max_w_full()
            .items_center()
            .gap(space(3.5))
            .p(space(5.))
            .bg(linear_gradient(
                155.0,
                linear_color_stop(ringing_palette.top, 0.0),
                linear_color_stop(ringing_palette.mid, 1.0),
            ))
            .text_color(ink_primary())
            .border_1()
            .border_color(glass_idle_border())
            .rounded(design_px(20.0))
            .shadow_lg()
            .child(
                h_flex()
                    .gap(space(1.5))
                    .px(space(3.))
                    .py(space(1.))
                    .rounded_full()
                    .bg(glass_pill_fill())
                    .border_1()
                    .border_color(glass_idle_border())
                    .items_center()
                    .child(
                        Icon::new(if is_video { IconName::Video } else { IconName::PhoneIncoming })
                            .xsmall()
                            .text_color(accept_emerald()),
                    )
                    .child(
                        div()
                            .text_size(text_meta())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ink_secondary())
                            .child(tr(if is_video {
                                "call.incoming.video"
                            } else {
                                "call.incoming.voice"
                            })),
                    ),
            )
            .child(pulsing_hero_avatar(
                "incoming-pulse-inner",
                &name,
                peer_avatar.as_deref(),
                INCOMING_AVATAR_PX,
                true,
                false,
            ))
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(space(1.5))
                    .child(
                        div()
                            .id("incoming-call-name")
                            .max_w_full()
                            .design_text(text_style::title())
                            .text_color(ink_white())
                            .truncate()
                            .child(name.clone())
                            .test_support(),
                    )
                    .when_some(account_label, |col, label| {
                        col.child(
                            div()
                                .id("incoming-call-account")
                                .px(space(2.5))
                                .py(space(0.5))
                                .rounded_full()
                                .bg(glass_pill_fill())
                                .text_size(text_caption())
                                .text_color(ink_secondary())
                                .truncate()
                                .child(tr_args("call.incoming.account", &[("account", &label)]))
                                .test_support(),
                        )
                    })
                    .when(more > 0, |col| {
                        col.child(
                            div().text_size(text_caption()).text_color(ink_muted()).child(tr_args(
                                "call.incoming.more",
                                &[("count", &more.to_string())],
                            )),
                        )
                    }),
            )
            .children(audio_only_pill)
            .child(
                h_flex()
                    .w_full()
                    .justify_center()
                    .gap(space(10.))
                    .pt(space(1.))
                    .child(call_dock_item(decline_btn, tr("call.decline"), false))
                    .child(call_dock_item(
                        accept_primary_btn,
                        tr(if is_video { "call.answer_with_video" } else { "call.answer" }),
                        answer_blocked.is_some(),
                    )),
            )
            .test_support()
            .into_any_element()
    }
}

/// Terminal summary shown briefly on [`CallStageOverlay`] or [`CallBar`] after
/// a live call ends.
#[derive(Clone)]
struct EndedOverlay {
    call: Call,
    peer_name: SharedString,
    peer_avatar: Option<String>,
    summary: SharedString,
    is_failure: bool,
}

type ReturnFocusHandler = Box<dyn Fn(&mut Window, &mut App)>;

/// Shared call presentation coordinator owned by [`Workspace`].
///
/// Tracks whether the dark ambient [`CallStageOverlay`] is expanded or
/// minimized into [`CallBar`], manages the `1.2 s` terminal hold, the `3.5 s`
/// video HUD auto-hide timer, draggable 4-corner PiP state, and live video
/// `RenderImage` slots.
pub struct CallUiState {
    store: Entity<StoreHandle>,
    sink: EventSink,
    expanded: bool,
    active_call_id: Option<CallId>,
    tracked_account: Option<AccountId>,
    last_live_call: Option<Call>,
    last_ended: Option<EndedOverlay>,
    dismissed: Option<CallId>,
    hud_visible: bool,
    hud_nonce: u64,
    hud_timer: Option<Task<()>>,
    ended_timer: Option<Task<()>>,
    ticker: Option<Task<()>>,
    visible: bool,
    pip_corner: PipCorner,
    pip_drag_anchor: Option<Point<Pixels>>,
    pip_drag_delta: Option<Point<Pixels>>,
    stage_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    headset_tip_open: bool,
    translation_pair_ix: usize,
    translation_mix: CallTranslationMixPolicy,
    translation_options_open: bool,
    remote_video: VideoFrameSlot,
    local_video: VideoFrameSlot,
    stage_focus: FocusHandle,
    return_focus: Option<ReturnFocusHandler>,
    _subscription: Subscription,
    _visibility: Subscription,
}

impl CallUiState {
    /// Creates the shared call presentation coordinator for `window`.
    pub fn new(
        store: Entity<StoreHandle>,
        sink: EventSink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscription =
            cx.subscribe_in(&store, window, |this, store, event: &StoreEvent, window, cx| {
                let relevant = match event {
                    StoreEvent::Changed(changes) => changes.touches_calls(),
                    StoreEvent::CallAudio => true,
                    StoreEvent::BackgroundChanged(_)
                    | StoreEvent::Inspected
                    | StoreEvent::FocusChanged(_) => false,
                };
                if relevant {
                    this.sync_from_store(store, window, cx);
                }
            });
        let visibility =
            cx.observe_window_visibility(window, |this: &mut Self, visibility, _, cx| {
                this.visible = visibility.is_visible();
                let under_way = selectors::current_call(this.store.read(cx).store()).is_some();
                this.keep_ticking(under_way && this.visible, cx);
                if this.visible {
                    cx.notify();
                }
            });
        let tracked_account = store.read(cx).active_account().cloned();
        let mut state = Self {
            store: store.clone(),
            sink,
            expanded: false,
            active_call_id: None,
            tracked_account,
            last_live_call: None,
            last_ended: None,
            dismissed: None,
            hud_visible: true,
            hud_nonce: 0,
            hud_timer: None,
            ended_timer: None,
            ticker: None,
            visible: window.is_visible(),
            pip_corner: PipCorner::BottomEnd,
            pip_drag_anchor: None,
            pip_drag_delta: None,
            stage_bounds: Rc::new(Cell::new(None)),
            headset_tip_open: false,
            translation_pair_ix: 0,
            translation_mix: CallTranslationMixPolicy::DuckOriginal,
            translation_options_open: false,
            remote_video: VideoFrameSlot::default(),
            local_video: VideoFrameSlot::default(),
            stage_focus: cx.focus_handle(),
            return_focus: None,
            _subscription: subscription,
            _visibility: visibility,
        };
        state.sync_from_store(&store, window, cx);
        state
    }

    /// Installs a callback invoked when the expanded stage minimizes so
    /// keyboard focus returns smoothly to the underlying workspace/composer.
    pub fn set_return_focus(&mut self, handler: impl Fn(&mut Window, &mut App) + 'static) {
        self.return_focus = Some(Box::new(handler));
    }

    /// Whether the dark ambient [`CallStageOverlay`] should currently be
    /// mounted over the workspace.
    pub fn stage_visible(&self, cx: &App) -> bool {
        let store = self.store.read(cx).store();
        self.expanded && (selectors::current_call(store).is_some() || self.last_ended.is_some())
    }

    /// Whether the expanded call stage is currently open.
    pub fn is_expanded(&self) -> bool {
        self.expanded
    }

    /// Whether the video HUD chrome is currently visible.
    pub fn is_hud_visible(&self) -> bool {
        self.hud_visible
    }

    /// Current snapped corner of the local PiP preview.
    pub fn pip_corner(&self) -> PipCorner {
        self.pip_corner
    }

    /// Supplies a decoded remote video frame to the stage presenter.
    pub fn set_remote_video_frame(
        &mut self,
        frame: Option<Arc<RenderImage>>,
        rotation: VideoRotation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remote_video.set_frame(frame, rotation, false);
        self.remote_video.flush_drops(window, cx);
        cx.notify();
    }

    /// Supplies a decoded local camera preview frame to the PiP presenter.
    pub fn set_local_video_frame(
        &mut self,
        frame: Option<Arc<RenderImage>>,
        rotation: VideoRotation,
        mirrored: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.local_video.set_frame(frame, rotation, mirrored);
        self.local_video.flush_drops(window, cx);
        cx.notify();
    }

    /// Expands the active call into the dark ambient [`CallStageOverlay`].
    pub fn expand(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.expanded {
            self.expanded = true;
            self.hud_visible = true;
            self.schedule_hud_autohide(cx);
            window.focus(&self.stage_focus, cx);
            cx.notify();
        }
    }

    /// Minimizes the expanded call stage into the persistent emerald [`CallBar`].
    pub fn minimize(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        if self.expanded {
            self.expanded = false;
            self.hud_timer = None;
            self.pip_drag_anchor = None;
            self.pip_drag_delta = None;
            self.headset_tip_open = false;
            if let Some(window) = window
                && let Some(restore) = self.return_focus.as_ref()
            {
                restore(window, cx);
            }
            cx.notify();
        }
    }

    /// Minimizes the expanded stage when workspace navigation switches away.
    pub fn minimize_for_navigation(&mut self, cx: &mut Context<Self>) {
        self.minimize(None, cx);
    }

    fn toggle_hud(&mut self, cx: &mut Context<Self>) {
        self.hud_visible = !self.hud_visible;
        if self.hud_visible {
            self.schedule_hud_autohide(cx);
        } else {
            self.hud_timer = None;
        }
        cx.notify();
    }

    fn bump_hud(&mut self, cx: &mut Context<Self>) {
        self.hud_visible = true;
        self.schedule_hud_autohide(cx);
        cx.notify();
    }

    fn schedule_hud_autohide(&mut self, cx: &mut Context<Self>) {
        let store_handle = self.store.read(cx);
        let store = store_handle.store();
        let Some(call) = selectors::current_call(store) else {
            self.hud_timer = None;
            return;
        };
        let audio = store_handle.call_audio().filter(|a| a.call_id == call.id);
        let blocked = audio.as_ref().and_then(|a| a.live).is_some_and(|l| l.microphone_blocked)
            || audio.as_ref().is_some_and(|a| a.error.is_some())
            || audio.as_ref().is_some_and(|a| a.camera_blocked);
        let is_video_active = call.video_negotiated && call.state == CallState::Active;
        if !self.expanded
            || !self.hud_visible
            || !is_video_active
            || blocked
            || self.headset_tip_open
        {
            self.hud_timer = None;
            return;
        }
        self.hud_nonce = self.hud_nonce.wrapping_add(1);
        let nonce = self.hud_nonce;
        self.hud_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(HUD_AUTOHIDE_MS)).await;
            let _ = this.update(cx, |state, cx| {
                if state.hud_nonce == nonce && state.expanded && state.hud_visible {
                    state.hud_visible = false;
                    cx.notify();
                }
            });
        }));
    }

    fn translation_snapshot(&self, store: &Store, call: &Call) -> TranslationUiSnapshot {
        let state = store.call_translation(&call.id);
        let enabled = state.is_some_and(|s| s.enabled);
        let pair_ix = state
            .and_then(|s| s.near_lang.as_deref().zip(s.far_lang.as_deref()))
            .and_then(|(near, far)| {
                TRANSLATION_PAIRS.iter().position(|(n, f, _)| *n == near && *f == far)
            })
            .unwrap_or(self.translation_pair_ix)
            .min(TRANSLATION_PAIRS.len() - 1);
        let mix = state.filter(|s| s.enabled).map_or(self.translation_mix, |s| s.near_mix_policy);
        let voice_id = store
            .agent_for_participant(&call.peer)
            .and_then(|rec| rec.settings.as_ref())
            .and_then(|cfg| cfg.voice_preset.clone());
        let unsupported = i18n::unsupported(store, methods::CALL_SET_TRANSLATION);
        let can_toggle = call.state == CallState::Active && unsupported.is_none();
        let is_agent = store.participant_is_agent(&call.peer);
        TranslationUiSnapshot {
            call_id: call.id.clone(),
            can_toggle,
            unsupported,
            enabled,
            options_open: self.translation_options_open,
            pair_ix,
            mix,
            voice_id,
            last_error: state.and_then(|s| s.last_error.clone()),
            subtitles: store.call_translation_subtitles(&call.id).to_vec(),
            peer_name: peer_name(store, call),
            agent_caption: is_agent
                .then(|| active_agent_streaming_caption(store, &call.context_id))
                .flatten(),
        }
    }

    fn sync_from_store(
        &mut self,
        store_entity: &Entity<StoreHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_account = store_entity.read(cx).active_account().cloned();
        if current_account != self.tracked_account {
            self.tracked_account = current_account;
            self.active_call_id = None;
            self.last_live_call = None;
            self.last_ended = None;
            self.ended_timer = None;
            self.hud_timer = None;
            self.expanded = false;
            self.headset_tip_open = false;
            self.translation_options_open = false;
            self.remote_video.clear();
            self.local_video.clear();
            self.flush_video_drops(window, cx);
        }

        let (current, incoming, has_warning, is_agent_audio_call, active_translation, now) = {
            let handle = store_entity.read(cx);
            let store = handle.store();
            let current = selectors::current_call(store).cloned();
            let incoming = handle.incoming_ringing_call().is_some();
            let has_warning = current.as_ref().is_some_and(|call| {
                handle.call_audio().filter(|a| a.call_id == call.id).is_some_and(|a| {
                    a.error.is_some()
                        || a.camera_blocked
                        || a.live.is_some_and(|l| l.microphone_blocked)
                })
            });
            let is_agent_audio_call = current.as_ref().is_some_and(|call| {
                store.participant_is_agent(&call.peer)
                    && !call.video_offered
                    && !call.video_negotiated
            });
            let active_translation =
                current.as_ref().and_then(|call| store.call_translation(&call.id).cloned());
            let now = handle.session().map_or_else(wall_clock_now, |s| s.now());
            (current, incoming, has_warning, is_agent_audio_call, active_translation, now)
        };

        if let Some(call) = current {
            let is_new_call = self.active_call_id.as_ref() != Some(&call.id);
            if !call.local_video_enabled {
                self.local_video.clear();
            }
            if !call.peer_video_enabled {
                self.remote_video.clear();
            }
            self.flush_video_drops(window, cx);
            self.last_ended = None;
            self.ended_timer = None;
            self.active_call_id = Some(call.id.clone());
            self.last_live_call = Some(call.clone());
            if let Some(trans) = active_translation.as_ref().filter(|t| t.enabled) {
                if let Some((near, far)) = trans.near_lang.as_deref().zip(trans.far_lang.as_deref())
                    && let Some(ix) =
                        TRANSLATION_PAIRS.iter().position(|(n, f, _)| *n == near && *f == far)
                {
                    self.translation_pair_ix = ix;
                }
                self.translation_mix = trans.near_mix_policy;
            }
            if is_new_call {
                // Agent 1:1 audio calls stay inline by default so the underlying
                // Agent DM stream and live tool approval cards remain visible and clickable.
                self.expanded = !is_agent_audio_call;
                self.hud_visible = true;
                self.headset_tip_open = false;
                self.translation_options_open = false;
                self.dismissed = None;
                if self.expanded {
                    window.focus(&self.stage_focus, cx);
                }
            }
            if has_warning {
                self.hud_visible = true;
                self.hud_timer = None;
            } else if call.video_negotiated
                && call.state == CallState::Active
                && self.hud_timer.is_none()
            {
                self.schedule_hud_autohide(cx);
            }
            self.keep_ticking(self.visible, cx);
            cx.notify();
            return;
        }

        // No current call on the active account.
        self.keep_ticking(false, cx);
        self.hud_timer = None;
        self.remote_video.clear();
        self.local_video.clear();
        self.flush_video_drops(window, cx);

        if incoming {
            self.last_live_call = None;
            self.active_call_id = None;
            self.last_ended = None;
            self.ended_timer = None;
            self.expanded = false;
            cx.notify();
            return;
        }

        if let Some(prev) = self.last_live_call.take() {
            self.active_call_id = None;
            let ended_info = {
                let handle = store_entity.read(cx);
                let store = handle.store();
                store.call(&prev.id).cloned().and_then(|ended| {
                    if let CallState::Ended(reason) = ended.state {
                        let name = peer_name(store, &ended);
                        let avatar = store.contact_avatar_path(&ended.peer).map(str::to_owned);
                        Some((ended, reason, name, avatar))
                    } else {
                        None
                    }
                })
            };
            if let Some((ended, reason, name, avatar)) = ended_info {
                if reason == CallEndReason::AnsweredElsewhere {
                    self.expanded = false;
                    self.last_ended = None;
                } else {
                    let is_failure = ended.answered_at.is_none() && reason == CallEndReason::Failed;
                    let summary = if let Some(answered_at) = ended.answered_at {
                        let ms = ended.ended_at.unwrap_or(now).saturating_since(answered_at);
                        let formatted = duration_text(ms);
                        tr_args("call.ended_duration", &[("time", &formatted)])
                    } else if is_failure {
                        tr("call_ui.failed")
                    } else {
                        tr(match reason {
                            CallEndReason::Busy => "moment.call.busy",
                            CallEndReason::Declined => "moment.call.declined",
                            CallEndReason::Timeout => "moment.call.no_answer",
                            CallEndReason::Cancelled => "moment.call.cancelled",
                            CallEndReason::Missed => "moment.call.missed",
                            _ => "call.ended",
                        })
                    };
                    if ended.answered_at.is_none() && !is_failure {
                        // Already summarized in the charcoal terminal state.
                        self.dismissed = Some(ended.id.clone());
                    }
                    self.last_ended = Some(EndedOverlay {
                        call: ended,
                        peer_name: name,
                        peer_avatar: avatar,
                        summary,
                        is_failure,
                    });
                    if !is_failure {
                        self.schedule_terminal_dismiss(cx);
                    }
                }
            } else {
                self.expanded = false;
            }
        }
        cx.notify();
    }

    fn schedule_terminal_dismiss(&mut self, cx: &mut Context<Self>) {
        let ended_id = self.last_ended.as_ref().map(|e| e.call.id.clone());
        self.ended_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(TERMINAL_HOLD_MS)).await;
            let _ = this.update(cx, |state, cx| {
                if state.last_ended.as_ref().map(|e| &e.call.id) == ended_id.as_ref() {
                    state.last_ended = None;
                    state.expanded = false;
                    state.headset_tip_open = false;
                    cx.notify();
                }
            });
        }));
    }

    fn dismiss_terminal(&mut self, id: &CallId, cx: &mut Context<Self>) {
        self.dismissed = Some(id.clone());
        self.last_ended = None;
        self.ended_timer = None;
        self.expanded = false;
        self.headset_tip_open = false;
        cx.notify();
    }

    fn has_pending_video_drops(&self) -> bool {
        self.remote_video.pending_drop_count() > 0 || self.local_video.pending_drop_count() > 0
    }

    fn flush_video_drops(&mut self, window: &mut Window, cx: &mut App) {
        self.remote_video.flush_drops(window, cx);
        self.local_video.flush_drops(window, cx);
    }

    fn keep_ticking(&mut self, on: bool, cx: &mut Context<Self>) {
        if !on {
            self.ticker = None;
        } else if self.ticker.is_none() {
            self.ticker = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }));
        }
    }
}

/// The bar's status text: calling, connecting, or the running duration.
pub fn call_status(call: &Call, now: ramflux_desktop_core::Timestamp) -> SharedString {
    match call.state {
        CallState::OutgoingRinging => tr("call.calling"),
        CallState::Connecting => tr("call.connecting"),
        CallState::Active => duration_text(now.saturating_since(call.answered_at.unwrap_or(now))),
        CallState::IncomingRinging => tr("moment.call.ringing"),
        CallState::Ended(_) => tr("call.ended"),
    }
}

/// Why there is no audio: a locale key (the desktop's or the backend's),
/// else the device's or engine's own words.
fn audio_reason(reason: &str) -> SharedString {
    if reason.starts_with("call.") { tr(reason) } else { i18n::backend_text(reason) }
}

fn quality(view: &CallAudioView) -> Option<(IconName, &'static str, CallQuality)> {
    let live = view.live?;
    let (icon, key) = match live.quality {
        CallQuality::Connecting => (IconName::SignalZero, "call.quality.waiting"),
        CallQuality::Good => (IconName::SignalHigh, "call.quality.good"),
        CallQuality::Fair => (IconName::SignalMedium, "call.quality.fair"),
        CallQuality::Poor => (IconName::SignalLow, "call.quality.poor"),
        CallQuality::Lost => (IconName::SignalZero, "call.quality.lost"),
    };
    Some((icon, key, live.quality))
}

fn quality_color(q: CallQuality) -> Hsla {
    match q {
        CallQuality::Good => ink_white(),
        CallQuality::Fair => signal_fair(),
        CallQuality::Poor | CallQuality::Lost => signal_poor(),
        CallQuality::Connecting => ink_muted(),
    }
}

fn signal_badge(
    signal: Option<(IconName, &'static str, CallQuality)>,
) -> Option<gpui_kit::AnyElement> {
    let (icon_name, key, q) = signal?;
    let color = quality_color(q);
    let glyph = if q == CallQuality::Lost { icon_wifi_off() } else { Icon::new(icon_name) };
    Some(
        h_flex()
            .id("call-bar-quality")
            .aria_label(tr(key))
            .px(space(2.5))
            .py(space(1.))
            .rounded_full()
            .bg(glass_pill_fill())
            .border_1()
            .border_color(glass_idle_border())
            .items_center()
            .justify_center()
            .tooltip(move |window, cx| Tooltip::new(tr(key)).build(window, cx))
            .child(glyph.size(design_px(16.0)).text_color(color))
            .test_support()
            .into_any_element(),
    )
}

/// This device's latest outgoing call when it ended without connecting
/// (design K41, B35): busy, declined, timed out or failed.
pub fn failed_call(store: &Store) -> Option<&Call> {
    use ramflux_desktop_core::{CallDirection, CallEndReason};
    store
        .calls()
        .filter(|call| call.direction == CallDirection::Outgoing)
        .max_by_key(|call| call.started_at)
        .filter(|call| {
            matches!(
                call.state,
                CallState::Ended(
                    CallEndReason::Failed
                        | CallEndReason::Timeout
                        | CallEndReason::Busy
                        | CallEndReason::Declined
                )
            ) && call.answered_at.is_none()
        })
}

fn glass_warning_banner(
    id: &'static str,
    text: SharedString,
    action: Option<gpui_kit::AnyElement>,
) -> gpui_kit::AnyElement {
    h_flex()
        .id(id)
        .w_full()
        .max_w(design_px(560.0))
        .gap(space(2.5))
        .px(space(3.5))
        .py(space(2.))
        .rounded(design_px(12.0))
        .bg(warning_glass_bg())
        .border_1()
        .border_color(warning_glass_border())
        .items_center()
        .child(Icon::new(IconName::TriangleAlert).small().text_color(warning_amber()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(text_secondary())
                .text_color(ink_primary())
                .child(text),
        )
        .children(action)
        .test_support()
        .into_any_element()
}

fn light_warning_banner(
    id: &'static str,
    text: SharedString,
    action: Option<gpui_kit::AnyElement>,
    cx: &App,
) -> gpui_kit::AnyElement {
    h_flex()
        .id(id)
        .gap(space(2.))
        .px(space(4.))
        .py(space(1.))
        .text_size(text_secondary())
        .bg(cx.theme().warning.opacity(0.12))
        .items_center()
        .child(Icon::new(IconName::TriangleAlert).small().text_color(cx.theme().warning))
        .child(div().flex_1().min_w_0().child(text))
        .children(action)
        .test_support()
        .into_any_element()
}

fn call_warnings(
    blocked: bool,
    camera_blocked: bool,
    error: Option<String>,
    video_unavailable: bool,
    dark_glass: bool,
    cx: &App,
) -> Vec<gpui_kit::AnyElement> {
    let mut banners = Vec::new();
    let settings_btn = |id: &'static str, url: &'static str, key: &'static str, cx: &App| {
        if dark_glass {
            let variant = ButtonCustomVariant::new(cx)
                .color(glass_idle_fill())
                .hover(glass_idle_hover())
                .active(glass_idle_hover())
                .foreground(ink_white());
            Button::new(id)
                .small()
                .custom(variant)
                .bg(glass_idle_fill())
                .text_color(ink_white())
                .border_1()
                .border_color(glass_idle_border())
                .accessibility_label(tr(key))
                .label(tr(key))
                .on_click(move |_, _, cx| cx.open_url(url))
                .into_any_element()
        } else {
            use crate::style::DesignButton as _;
            Button::new(id)
                .small()
                .design_secondary(cx)
                .design_label(tr(key))
                .on_click(move |_, _, cx| cx.open_url(url))
                .into_any_element()
        }
    };
    if blocked {
        let open = cfg!(target_os = "macos").then(|| {
            settings_btn(
                "call-open-settings",
                MICROPHONE_SETTINGS,
                "call.microphone.open_settings",
                cx,
            )
        });
        let text = tr("call.microphone.blocked");
        banners.push(if dark_glass {
            glass_warning_banner("call-bar-warning", text, open)
        } else {
            light_warning_banner("call-bar-warning", text, open, cx)
        });
    } else if let Some(reason) = error {
        let text = tr_args("call.audio.failed", &[("reason", &audio_reason(&reason))]);
        banners.push(if dark_glass {
            glass_warning_banner("call-bar-warning", text, None)
        } else {
            light_warning_banner("call-bar-warning", text, None, cx)
        });
    }
    if camera_blocked {
        let open = cfg!(target_os = "macos").then(|| {
            settings_btn(
                "call-open-camera-settings",
                CAMERA_SETTINGS,
                "call.camera.open_settings",
                cx,
            )
        });
        let text = tr("call.camera.blocked");
        banners.push(if dark_glass {
            glass_warning_banner("call-bar-camera-warning", text, open)
        } else {
            light_warning_banner("call-bar-camera-warning", text, open, cx)
        });
    }
    if video_unavailable {
        let text = tr("backend.gap.call_video_transport");
        banners.push(if dark_glass {
            glass_warning_banner("call-video-unavailable", text, None)
        } else {
            light_warning_banner("call-video-unavailable", text, None, cx)
        });
    }
    banners
}

/// Expanded Telegram-Desktop-grade dark ambient call stage overlay.
///
/// Sits over the workspace content area right of the navigation rail when
/// `CallUiState::stage_visible` is true. Never mounts alongside the minimized
/// [`CallBar`] strip, so element IDs remain unique in the active tree.
pub struct CallStageOverlay {
    state: Entity<CallUiState>,
    _subscription: Subscription,
}

impl Focusable for CallStageOverlay {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.state.read(cx).stage_focus.clone()
    }
}

impl CallStageOverlay {
    /// Creates the expanded stage view backed by `state`.
    pub fn new(state: Entity<CallUiState>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&state, |_, _, cx| cx.notify());
        Self { state, _subscription: subscription }
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mods = &event.keystroke.modifiers;
        if mods.control || mods.alt || mods.platform || mods.function {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" => {
                self.state.update(cx, |state, cx| state.minimize(Some(window), cx));
                cx.stop_propagation();
            }
            "m" => {
                let (store, muted) = {
                    let st = self.state.read(cx);
                    let handle = st.store.read(cx);
                    let muted = selectors::current_call(handle.store())
                        .and_then(|c| handle.call_audio().filter(|a| a.call_id == c.id))
                        .is_some_and(|a| a.muted);
                    (st.store.clone(), muted)
                };
                store.update(cx, |s, cx| s.set_call_muted(!muted, cx));
                self.state.update(cx, |state, cx| state.bump_hud(cx));
                cx.stop_propagation();
            }
            "v" => {
                let target = {
                    let st = self.state.read(cx);
                    let handle = st.store.read(cx);
                    let store = handle.store();
                    let offered = store.offers_call_video_transport();
                    let unsupported = i18n::unsupported(store, methods::CALL_SET_VIDEO);
                    selectors::current_call(store)
                        .filter(|c| c.allows_video_toggle() && offered && unsupported.is_none())
                        .map(|c| (st.sink.clone(), c.id.clone(), !c.local_video_enabled))
                };
                if let Some((sink, call_id, enabled)) = target {
                    sink.emit(UiEventKind::CallVideoToggled { call_id, enabled }, window, cx);
                    self.state.update(cx, |state, cx| state.bump_hud(cx));
                    cx.stop_propagation();
                }
            }
            _ => {}
        }
    }

    fn render_ended_stage(
        &self,
        ended: &EndedOverlay,
        compact_h: bool,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let palette = AmbientTone::Ended.palette();
        let avatar_px = if compact_h { HERO_AVATAR_COMPACT_PX } else { HERO_AVATAR_PX };
        let state_entity = self.state.clone();
        let name = ended.peer_name.clone();
        let detail_key = failure_detail_key(&ended.call);
        let store_handle = self.state.read(cx).store.read(cx);
        let again_reason = call_blocked(store_handle.store(), &ended.call.context_id);
        let sink = self
            .state
            .read(cx)
            .sink
            .scoped(ramflux_desktop_core::Scope::Context(ended.call.context_id.clone()));
        let video_again = ended.call.video_negotiated;
        let ended_id = ended.call.id.clone();
        let state_dismiss = self.state.clone();
        let state_retry = self.state.clone();
        let retry_id = ended.call.id.clone();

        v_flex()
            .id("call-bar")
            .role(Role::Region)
            .aria_label(tr_args("call.stage.a11y", &[("name", &name)]))
            .test_support()
            .key_context(CALL_STAGE_KEY_CONTEXT)
            .track_focus(&self.state.read(cx).stage_focus)
            .on_key_down(cx.listener(Self::handle_key_down))
            .size_full()
            .occlude()
            .bg(linear_gradient(
                155.0,
                linear_color_stop(palette.top, 0.0),
                linear_color_stop(palette.bottom, 1.0),
            ))
            .text_color(ink_primary())
            .child(
                h_flex()
                    .w_full()
                    .h(design_px(STAGE_TOP_BAR_PX))
                    .px(space(4.))
                    .items_center()
                    .child(
                        call_circle_button(
                            "call-minimize",
                            Icon::new(IconName::ChevronDown),
                            CircleButtonSpec {
                                diameter_px: STAGE_TOP_BTN_PX,
                                icon_px: 18.0,
                                tone: CallButtonTone::Glass { active: false },
                                disabled: false,
                            },
                            tr("call.minimize"),
                            cx,
                        )
                        .on_click(move |_, window, cx| {
                            state_entity.update(cx, |s, cx| s.minimize(Some(window), cx));
                        }),
                    )
                    .child(div().flex_1()),
            )
            .child(
                v_flex()
                    .flex_1()
                    .w_full()
                    .items_center()
                    .justify_center()
                    .gap(space(3.))
                    .px(space(6.))
                    .child(pulsing_hero_avatar(
                        "call-ended-ring",
                        &name,
                        ended.peer_avatar.as_deref(),
                        avatar_px,
                        false,
                        false,
                    ))
                    .child(
                        div()
                            .id("call-bar-name")
                            .design_text(text_style::page())
                            .text_color(ink_white())
                            .truncate()
                            .child(name.clone())
                            .test_support(),
                    )
                    .child(
                        div()
                            .id("call-bar-status")
                            .aria_label(ended.summary.clone())
                            .text_size(design_px(14.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ink_muted())
                            .child(ended.summary.clone())
                            .test_support(),
                    )
                    .when(ended.is_failure, |col| {
                        let again_disabled = again_reason.is_some();
                        col.child(
                            v_flex()
                                .id("call-failed")
                                .role(Role::Alert)
                                .aria_label(tr_args(
                                    "call_ui.failed_a11y",
                                    &[("name", &name), ("detail", &tr(detail_key))],
                                ))
                                .items_center()
                                .gap(space(3.))
                                .pt(space(2.))
                                .child(
                                    div()
                                        .text_size(text_secondary())
                                        .text_color(ink_secondary())
                                        .child(tr(detail_key)),
                                )
                                .child(
                                    h_flex()
                                        .gap(space(3.))
                                        .child(
                                            Button::new("call-again")
                                                .small()
                                                .custom(
                                                    ButtonCustomVariant::new(cx)
                                                        .color(accept_emerald())
                                                        .hover(accept_emerald_hover())
                                                        .active(accept_emerald_hover())
                                                        .foreground(ink_white()),
                                                )
                                                .bg(accept_emerald())
                                                .text_color(ink_white())
                                                .rounded(ButtonRounded::Size(px(16.0)))
                                                .icon(if video_again {
                                                    IconName::Video
                                                } else {
                                                    IconName::Phone
                                                })
                                                .disabled(again_disabled)
                                                .when_some(again_reason, |b, reason| {
                                                    b.tooltip(reason)
                                                })
                                                .accessibility_label(tr("call_ui.again"))
                                                .label(tr("call_ui.again"))
                                                .on_click(move |_, window, cx| {
                                                    state_retry.update(cx, |s, cx| {
                                                        s.dismiss_terminal(&retry_id, cx);
                                                    });
                                                    sink.emit(
                                                        UiEventKind::CallStartRequested {
                                                            video: video_again,
                                                        },
                                                        window,
                                                        cx,
                                                    );
                                                }),
                                        )
                                        .child(
                                            Button::new("call-failed-dismiss")
                                                .small()
                                                .custom(
                                                    ButtonCustomVariant::new(cx)
                                                        .color(glass_idle_fill())
                                                        .hover(glass_idle_hover())
                                                        .active(glass_idle_hover())
                                                        .foreground(ink_white()),
                                                )
                                                .bg(glass_idle_fill())
                                                .text_color(ink_white())
                                                .border_1()
                                                .border_color(glass_idle_border())
                                                .rounded(ButtonRounded::Size(px(16.0)))
                                                .accessibility_label(tr("call_ui.dismiss"))
                                                .label(tr("call_ui.dismiss"))
                                                .on_click(move |_, _, cx| {
                                                    state_dismiss.update(cx, |s, cx| {
                                                        s.dismiss_terminal(&ended_id, cx);
                                                    });
                                                }),
                                        ),
                                )
                                .test_support(),
                        )
                    }),
            )
            .when(!ended.is_failure, |stage| {
                stage.child(
                    h_flex()
                        .w_full()
                        .pb(space(6.))
                        .justify_center()
                        .gap(space(6.))
                        .child(call_dock_item(
                            call_circle_button(
                                "call-audio-info",
                                icon_volume(),
                                CircleButtonSpec {
                                    diameter_px: DOCK_BTN_PX,
                                    icon_px: DOCK_ICON_PX,
                                    tone: CallButtonTone::Glass { active: false },
                                    disabled: true,
                                },
                                tr("call.audio"),
                                cx,
                            ),
                            tr("call.audio"),
                            true,
                        ))
                        .child(call_dock_item(
                            call_circle_button(
                                "call-video-toggle",
                                Icon::new(IconName::VideoOff),
                                CircleButtonSpec {
                                    diameter_px: DOCK_BTN_PX,
                                    icon_px: DOCK_ICON_PX,
                                    tone: CallButtonTone::Glass { active: false },
                                    disabled: true,
                                },
                                tr("call.video.short"),
                                cx,
                            ),
                            tr("call.video.short"),
                            true,
                        ))
                        .child(call_dock_item(
                            call_circle_button(
                                "call-mute",
                                Icon::new(IconName::Mic),
                                CircleButtonSpec {
                                    diameter_px: DOCK_BTN_PX,
                                    icon_px: DOCK_ICON_PX,
                                    tone: CallButtonTone::Glass { active: false },
                                    disabled: true,
                                },
                                tr("call.mute"),
                                cx,
                            ),
                            tr("call.mute"),
                            true,
                        ))
                        .child(call_dock_item(
                            call_circle_button(
                                "call-hang-up",
                                Icon::new(IconName::PhoneOff),
                                CircleButtonSpec {
                                    diameter_px: DOCK_BTN_PX,
                                    icon_px: DOCK_ICON_PX,
                                    tone: CallButtonTone::Danger,
                                    disabled: true,
                                },
                                tr("call.end.short"),
                                cx,
                            ),
                            tr("call.end.short"),
                            true,
                        )),
                )
            })
            .into_any_element()
    }
}

impl Render for CallStageOverlay {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.state.read(cx).has_pending_video_drops() {
            self.state.update(cx, |state, cx| state.flush_video_drops(window, cx));
        }
        let stage_visible = self.state.read(cx).stage_visible(cx);
        if !stage_visible {
            return div().into_any_element();
        }

        let compact_h = f32::from(window.viewport_size().height) < COMPACT_STAGE_HEIGHT_PX;
        let state_read = self.state.read(cx);
        let handle = state_read.store.read(cx);
        let store = handle.store();
        let Some(call) = selectors::current_call(store).cloned() else {
            if let Some(ended) = state_read.last_ended.clone() {
                return self.render_ended_stage(&ended, compact_h, cx);
            }
            return div().into_any_element();
        };

        let audio = handle.call_audio().filter(|a| a.call_id == call.id);
        let name = peer_name(store, &call);
        let peer_avatar = store.contact_avatar_path(&call.peer).map(str::to_owned);
        let now = handle.session().map_or_else(wall_clock_now, |session| session.now());
        let status = call_status(&call, now);
        let is_agent_peer = store.participant_is_agent(&call.peer);
        let agent_phase = is_agent_peer.then(|| derive_agent_call_phase(store, &call, now));
        let agent_interrupt =
            agent_phase.and_then(|p| resolve_agent_interrupt_target(store, &call, p, now));
        let translation_snap = state_read.translation_snapshot(store, &call);
        let muted = audio.as_ref().is_some_and(|a| a.muted);
        let ringing = call.state == CallState::OutgoingRinging;
        let blocked = audio.as_ref().and_then(|a| a.live).is_some_and(|l| l.microphone_blocked);
        let camera_blocked = call.video_negotiated
            && call.state == CallState::Active
            && audio.as_ref().is_some_and(|a| a.camera_blocked);
        let error = audio.as_ref().and_then(|a| a.error.clone());
        let signal = audio.as_ref().and_then(quality);
        let reconnecting = signal.is_some_and(|(_, _, q)| q == CallQuality::Lost);
        let headset_hint = audio.as_ref().is_some_and(|a| a.live.is_some()) && !blocked;
        let headset_tip_open = state_read.headset_tip_open && headset_hint;
        let video_offered = call.video_offered;
        let video_negotiated = call.video_negotiated;
        let video_declined = call.video_declined();
        let local_video = call.local_video_enabled;
        let peer_video = call.peer_video_enabled;
        let video_transport_offered = store.offers_call_video_transport();
        let video_unsupported = i18n::unsupported(store, methods::CALL_SET_VIDEO)
            .or_else(|| (!video_transport_offered).then(|| tr("backend.gap.call_video_transport")));
        let video_toggle_disabled = !call.allows_video_toggle() || video_unsupported.is_some();
        let video_unavailable = (video_offered || video_negotiated)
            && call.state == CallState::Active
            && !video_transport_offered;
        let video_tooltip = if video_declined {
            Some(tr("call.video.voice_only_hint"))
        } else {
            video_unsupported.clone()
        };

        let warnings = call_warnings(blocked, camera_blocked, error, video_unavailable, true, cx);

        let store_entity = state_read.store.clone();
        let sink = state_read.sink.clone();
        let hud_visible = state_read.hud_visible;
        let pip_corner = state_read.pip_corner;
        let pip_drag_delta = state_read.pip_drag_delta;
        let stage_bounds_cell = state_read.stage_bounds.clone();
        let stage_focus = state_read.stage_focus.clone();

        let state_min = self.state.clone();
        let minimize_btn = call_circle_button(
            "call-minimize",
            Icon::new(IconName::ChevronDown),
            CircleButtonSpec {
                diameter_px: STAGE_TOP_BTN_PX,
                icon_px: 18.0,
                tone: CallButtonTone::Glass { active: false },
                disabled: false,
            },
            tr("call.minimize"),
            cx,
        )
        .tooltip(tr("call.minimize"))
        .on_click(move |_, window, cx| {
            state_min.update(cx, |s, cx| s.minimize(Some(window), cx));
        });

        let e2ee_pill = h_flex()
            .px(space(3.))
            .py(space(1.))
            .rounded_full()
            .bg(glass_pill_fill())
            .border_1()
            .border_color(glass_idle_border())
            .gap(space(1.5))
            .items_center()
            .child(Icon::new(IconName::ShieldCheck).xsmall().text_color(accept_emerald()))
            .child(
                div()
                    .text_size(text_meta())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ink_secondary())
                    .child(tr("call.encrypted")),
            );

        let call_id_hangup = call.id.clone();
        let call_id_video = call.id.clone();
        let sink_hangup = sink.clone();
        let sink_translation = sink.clone();
        let sink_interrupt =
            sink.scoped(ramflux_desktop_core::Scope::Context(call.context_id.clone()));
        let sink_video = sink;
        let state_mute = self.state.clone();
        let state_video = self.state.clone();
        let state_audio = self.state.clone();
        let state_translation = self.state.clone();
        let state_interrupt = self.state.clone();

        let make_audio_btn = |btn_px: f32, icon_px: f32| {
            let state_audio = state_audio.clone();
            call_circle_button(
                "call-audio-info",
                icon_volume(),
                CircleButtonSpec {
                    diameter_px: btn_px,
                    icon_px,
                    tone: CallButtonTone::Glass { active: headset_tip_open },
                    disabled: false,
                },
                tr("call.audio"),
                cx,
            )
            .when(headset_hint, |b| b.tooltip(tr("call.headset")))
            .on_click(move |_, _, cx| {
                state_audio.update(cx, |s, cx| {
                    s.headset_tip_open = !s.headset_tip_open;
                    s.bump_hud(cx);
                });
            })
        };
        let make_video_btn = |btn_px: f32, icon_px: f32| {
            let state_video = state_video.clone();
            let sink_video = sink_video.clone();
            let call_id_video = call_id_video.clone();
            call_circle_button(
                "call-video-toggle",
                Icon::new(if local_video { IconName::Video } else { IconName::VideoOff }),
                CircleButtonSpec {
                    diameter_px: btn_px,
                    icon_px,
                    tone: CallButtonTone::Glass { active: local_video },
                    disabled: video_toggle_disabled,
                },
                tr(if local_video { "call.video.off" } else { "call.video.on" }),
                cx,
            )
            .when_some(video_tooltip.clone(), |button, reason| button.tooltip(reason))
            .on_click(move |_, window, cx| {
                sink_video.emit(
                    UiEventKind::CallVideoToggled {
                        call_id: call_id_video.clone(),
                        enabled: !local_video,
                    },
                    window,
                    cx,
                );
                state_video.update(cx, |s, cx| s.bump_hud(cx));
            })
        };
        let make_mute_btn = |btn_px: f32, icon_px: f32| {
            let store_entity = store_entity.clone();
            let state_mute = state_mute.clone();
            call_circle_button(
                "call-mute",
                Icon::new(if muted { IconName::MicOff } else { IconName::Mic }),
                CircleButtonSpec {
                    diameter_px: btn_px,
                    icon_px,
                    tone: CallButtonTone::Glass { active: muted },
                    disabled: false,
                },
                tr(if muted { "call.unmute" } else { "call.mute" }),
                cx,
            )
            .tooltip(tr(if muted { "call.unmute" } else { "call.mute" }))
            .on_click(move |_, _, cx| {
                store_entity.update(cx, |store, cx| store.set_call_muted(!muted, cx));
                state_mute.update(cx, |s, cx| s.bump_hud(cx));
            })
        };
        let make_hangup_btn = |btn_px: f32, icon_px: f32| {
            let sink_hangup = sink_hangup.clone();
            let call_id_hangup = call_id_hangup.clone();
            call_circle_button(
                "call-hang-up",
                Icon::new(IconName::PhoneOff),
                CircleButtonSpec {
                    diameter_px: btn_px,
                    icon_px,
                    tone: CallButtonTone::Danger,
                    disabled: false,
                },
                tr(if ringing { "call.cancel" } else { "call.hang_up" }),
                cx,
            )
            .tooltip(tr(if ringing { "call.cancel" } else { "call.hang_up" }))
            .on_click(move |_, window, cx| {
                sink_hangup.emit(
                    UiEventKind::CallHangUpPressed { call_id: call_id_hangup.clone() },
                    window,
                    cx,
                );
            })
        };
        let make_translation_btn = |btn_px: f32, icon_px: f32| {
            let state_tr = state_translation.clone();
            let sink_tr = sink_translation.clone();
            let snap = translation_snap.clone();
            call_circle_button(
                "call-translation-toggle",
                Icon::new(IconName::Globe),
                CircleButtonSpec {
                    diameter_px: btn_px,
                    icon_px,
                    tone: CallButtonTone::Glass { active: snap.enabled },
                    disabled: !snap.can_toggle,
                },
                tr("call.translation.toggle"),
                cx,
            )
            .when_some(snap.unsupported.clone(), |b, reason| b.tooltip(reason))
            .when(snap.unsupported.is_none(), |b| b.tooltip(tr("call.translation.toggle")))
            .on_click(move |_, window, cx| {
                let next = !snap.enabled;
                state_tr.update(cx, |s, cx| {
                    s.translation_options_open = next;
                    s.bump_hud(cx);
                });
                sink_tr.emit(snap.toggle_event(next), window, cx);
            })
        };
        let make_interrupt_btn = |btn_px: f32, icon_px: f32| {
            let target = agent_interrupt.clone();
            let sink_int = sink_interrupt.clone();
            let state_int = state_interrupt.clone();
            call_circle_button(
                "call-agent-interrupt",
                Icon::new(IconName::Square),
                CircleButtonSpec {
                    diameter_px: btn_px,
                    icon_px,
                    tone: CallButtonTone::Glass { active: false },
                    disabled: target.is_none(),
                },
                tr("call.agent.interrupt_a11y"),
                cx,
            )
            .tooltip(tr("call.agent.interrupt_a11y"))
            .on_click(move |_, window, cx| {
                if let Some((agent_account_id, turn_id)) = target.clone() {
                    sink_int.emit(
                        UiEventKind::AgentTurnStopRequested { agent_account_id, turn_id },
                        window,
                        cx,
                    );
                    state_int.update(cx, |s, cx| s.bump_hud(cx));
                }
            })
        };

        let translation_stage_strip =
            render_translation_strip(&translation_snap, &self.state, &sink_translation, true, cx);

        let headset_popover = headset_tip_open.then(|| {
            h_flex()
                .id("call-headset-tip")
                .max_w(design_px(460.0))
                .gap(space(2.))
                .px(space(3.5))
                .py(space(2.))
                .rounded(design_px(12.0))
                .bg(hud_capsule_bg())
                .border_1()
                .border_color(hud_capsule_border())
                .items_center()
                .child(Icon::new(IconName::Info).small().text_color(ink_secondary()))
                .child(
                    div()
                        .text_size(text_secondary())
                        .text_color(ink_primary())
                        .child(tr("call.headset")),
                )
                .test_support()
        });

        let video_mode = video_negotiated && call.state == CallState::Active;
        if video_mode {
            let palette = ramflux_desktop_navigation::generated::rf_tokens::RFTheme::dark();
            let avatar_px = if compact_h { HERO_AVATAR_COMPACT_PX } else { HERO_AVATAR_PX };
            let remote_frame = paint_video_slot(&state_read.remote_video, 0.0);
            let local_frame = paint_video_slot(&state_read.local_video, PIP_RADIUS_PX);
            let remote_surface = if peer_video {
                v_flex()
                    .id("call-remote-video")
                    .relative()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .bg(video_canvas_bg())
                    .when_some(remote_frame, |box_el, painted| box_el.child(painted))
                    .when(!state_read.remote_video.has_frame(), |box_el| {
                        box_el
                            .gap(space(3.))
                            .child(pulsing_hero_avatar(
                                "call-video-remote-halo",
                                &name,
                                peer_avatar.as_deref(),
                                avatar_px,
                                false,
                                false,
                            ))
                            .child(
                                h_flex()
                                    .gap(space(1.5))
                                    .px(space(3.))
                                    .py(space(1.))
                                    .rounded_full()
                                    .bg(glass_pill_fill())
                                    .border_1()
                                    .border_color(glass_idle_border())
                                    .items_center()
                                    .child(
                                        Icon::new(IconName::Video)
                                            .xsmall()
                                            .text_color(accept_emerald()),
                                    )
                                    .child(
                                        div()
                                            .text_size(text_meta())
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(ink_secondary())
                                            .child(tr("call.video.encrypted_hd")),
                                    ),
                            )
                    })
                    .test_support()
                    .into_any_element()
            } else {
                v_flex()
                    .id("call-remote-avatar-fallback")
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap(space(3.))
                    .bg(linear_gradient(
                        155.0,
                        linear_color_stop(AmbientTone::ActiveVoice.palette().top, 0.0),
                        linear_color_stop(video_canvas_bg(), 1.0),
                    ))
                    .child(pulsing_hero_avatar(
                        "call-video-fallback-halo",
                        &name,
                        peer_avatar.as_deref(),
                        avatar_px,
                        false,
                        false,
                    ))
                    .child(
                        h_flex()
                            .gap(space(1.5))
                            .px(space(3.))
                            .py(space(1.))
                            .rounded_full()
                            .bg(glass_pill_fill())
                            .border_1()
                            .border_color(glass_idle_border())
                            .items_center()
                            .child(icon_camera_off().xsmall().text_color(ink_muted()))
                            .child(
                                div()
                                    .text_size(text_meta())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ink_secondary())
                                    .child(tr("call.video.peer_off")),
                            ),
                    )
                    .test_support()
                    .into_any_element()
            };

            let show_local_pip = local_video && !camera_blocked;
            let local_pip = show_local_pip.then(|| {
                let rtl = is_rtl();
                let (dx, dy) =
                    pip_drag_delta.map_or((0.0, 0.0), |d| (f32::from(d.x), f32::from(d.y)));
                let start_base = PIP_EDGE_INSET_PX;
                let top_base = if hud_visible { PIP_TOP_HUD_INSET_PX } else { PIP_EDGE_INSET_PX };
                let bottom_base =
                    if hud_visible { PIP_BOTTOM_HUD_INSET_PX } else { PIP_EDGE_INSET_PX };
                let state_pip_down = self.state.clone();
                let pip = v_flex()
                    .id("call-local-preview")
                    .role(Role::Image)
                    .aria_label(tr("call.video.pip_a11y"))
                    .absolute()
                    .w(design_px(PIP_W_PX))
                    .h(design_px(PIP_H_PX))
                    .rounded(design_px(PIP_RADIUS_PX))
                    .border_1()
                    .border_color(pip_border())
                    .bg(pip_bg())
                    .shadow_lg()
                    .overflow_hidden()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(MouseButton::Left, move |event, _, cx| {
                        state_pip_down.update(cx, |s, cx| {
                            s.pip_drag_anchor = Some(event.position);
                            s.pip_drag_delta = Some(Point::default());
                            s.bump_hud(cx);
                        });
                        cx.stop_propagation();
                    });
                let pip = if pip_corner.is_start() {
                    let offset = start_base + if rtl { -dx } else { dx };
                    pip.inset_start(px(offset.max(8.0)))
                } else {
                    let offset = start_base + if rtl { dx } else { -dx };
                    pip.inset_end(px(offset.max(8.0)))
                };
                let pip = if pip_corner.is_top() {
                    pip.top(px((top_base + dy).max(8.0)))
                } else {
                    pip.bottom(px((bottom_base - dy).max(8.0)))
                };
                let pip = if let Some(painted) = local_frame {
                    pip.child(painted)
                } else {
                    pip.gap(space(1.5))
                        .child(crate::avatar::avatar_sized_with_image(
                            ramflux_desktop_navigation::row::initial(&name),
                            ramflux_desktop_navigation::generated::catalog::AvatarKind::Person,
                            None,
                            36.0,
                            palette,
                        ))
                        .child(
                            h_flex()
                                .gap(space(1.))
                                .items_center()
                                .child(
                                    Icon::new(IconName::Video)
                                        .xsmall()
                                        .text_color(accept_emerald()),
                                )
                                .child(
                                    div()
                                        .text_size(text_caption())
                                        .text_color(ink_secondary())
                                        .child(tr("call.video.local_preview")),
                                ),
                        )
                };
                pip.test_support()
            });

            let state_toggle = self.state.clone();
            let state_move = self.state.clone();
            let state_up = self.state.clone();
            let state_bounds_capture = stage_bounds_cell;
            let bounds_tracker = canvas(
                move |bounds, _, _| {
                    state_bounds_capture.set(Some(bounds));
                },
                |_, (), _, _| {},
            )
            .absolute()
            .inset_0();

            let capsule = hud_visible.then(|| {
                v_flex()
                    .absolute()
                    .bottom_0()
                    .inset_start(px(0.0))
                    .inset_end(px(0.0))
                    .pb(space(4.))
                    .items_center()
                    .gap(space(2.5))
                    .children(translation_stage_strip)
                    .children(headset_popover)
                    .child(
                        h_flex()
                            .id("call-video-capsule")
                            .h(design_px(VIDEO_CAPSULE_H_PX))
                            .px(space(3.))
                            .gap(space(2.5))
                            .rounded(design_px(VIDEO_CAPSULE_H_PX * 0.5))
                            .bg(hud_capsule_bg())
                            .border_1()
                            .border_color(hud_capsule_border())
                            .shadow_lg()
                            .items_center()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(make_video_btn(VIDEO_BTN_PX, VIDEO_ICON_PX))
                            .child(make_mute_btn(VIDEO_BTN_PX, VIDEO_ICON_PX))
                            .child(make_translation_btn(VIDEO_BTN_PX, VIDEO_ICON_PX))
                            .child(make_audio_btn(VIDEO_BTN_PX, VIDEO_ICON_PX))
                            .child(make_hangup_btn(VIDEO_BTN_PX, VIDEO_ICON_PX))
                            .test_support(),
                    )
            });

            return div()
                .id("call-bar")
                .role(Role::Region)
                .aria_label(tr_args("call.stage.a11y", &[("name", &name)]))
                .test_support()
                .key_context(CALL_STAGE_KEY_CONTEXT)
                .track_focus(&stage_focus)
                .on_key_down(cx.listener(Self::handle_key_down))
                .relative()
                .size_full()
                .occlude()
                .bg(video_canvas_bg())
                .child(
                    div()
                        .id("call-video-stage")
                        .relative()
                        .size_full()
                        .overflow_hidden()
                        .on_mouse_move(move |event, _, cx| {
                            state_move.update(cx, |s, cx| {
                                if let Some(anchor) = s.pip_drag_anchor
                                    && event.pressed_button == Some(MouseButton::Left)
                                {
                                    s.pip_drag_delta = Some(event.position - anchor);
                                    cx.notify();
                                }
                            });
                        })
                        .on_mouse_up(MouseButton::Left, move |event, _, cx| {
                            state_up.update(cx, |s, cx| {
                                if s.pip_drag_anchor.take().is_some() {
                                    s.pip_drag_delta = None;
                                    if let Some(bounds) = s.stage_bounds.get() {
                                        s.pip_corner =
                                            PipCorner::nearest(event.position, bounds, is_rtl());
                                    }
                                    s.bump_hud(cx);
                                }
                            });
                        })
                        .child(bounds_tracker)
                        .child(
                            div()
                                .id("call-video-backdrop")
                                .role(Role::Button)
                                .aria_label(tr("call.video.hud_toggle"))
                                .absolute()
                                .inset_0()
                                .on_click(move |_, _, cx| {
                                    state_toggle.update(cx, |s, cx| s.toggle_hud(cx));
                                })
                                .child(remote_surface)
                                .test_support(),
                        )
                        .when(hud_visible, |stage| {
                            stage
                                .child(
                                    div()
                                        .absolute()
                                        .top_0()
                                        .inset_start(px(0.0))
                                        .inset_end(px(0.0))
                                        .h(design_px(108.0))
                                        .bg(linear_gradient(
                                            180.0,
                                            linear_color_stop(scrim_top(), 0.0),
                                            linear_color_stop(scrim_clear(), 1.0),
                                        )),
                                )
                                .child(
                                    div()
                                        .absolute()
                                        .bottom_0()
                                        .inset_start(px(0.0))
                                        .inset_end(px(0.0))
                                        .h(design_px(140.0))
                                        .bg(linear_gradient(
                                            180.0,
                                            linear_color_stop(scrim_clear(), 0.0),
                                            linear_color_stop(scrim_bottom(), 1.0),
                                        )),
                                )
                        })
                        .when(hud_visible, |stage| {
                            stage.child(
                                h_flex()
                                    .absolute()
                                    .top_0()
                                    .inset_start(px(0.0))
                                    .inset_end(px(0.0))
                                    .h(design_px(STAGE_TOP_BAR_PX))
                                    .px(space(4.))
                                    .gap(space(3.))
                                    .items_center()
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .child(minimize_btn)
                                    .child(
                                        h_flex()
                                            .px(space(3.))
                                            .py(space(1.))
                                            .gap(space(2.))
                                            .rounded_full()
                                            .bg(hud_capsule_bg())
                                            .border_1()
                                            .border_color(hud_capsule_border())
                                            .items_center()
                                            .child(
                                                Icon::new(IconName::ShieldCheck)
                                                    .xsmall()
                                                    .text_color(accept_emerald()),
                                            )
                                            .child(
                                                div()
                                                    .id("call-bar-name")
                                                    .max_w(design_px(220.0))
                                                    .text_size(text_secondary())
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(ink_white())
                                                    .truncate()
                                                    .child(name.clone())
                                                    .test_support(),
                                            )
                                            .child(
                                                div()
                                                    .id("call-bar-status")
                                                    .aria_label(status.clone())
                                                    .font(tabular_font(FontWeight::MEDIUM))
                                                    .text_size(text_secondary())
                                                    .text_color(ink_secondary())
                                                    .child(status.clone())
                                                    .test_support(),
                                            ),
                                    )
                                    .child(div().flex_1())
                                    .children(signal_badge(signal)),
                            )
                        })
                        .when(!warnings.is_empty(), |stage| {
                            stage.child(
                                v_flex()
                                    .absolute()
                                    .top(design_px(STAGE_TOP_BAR_PX + 8.0))
                                    .inset_start(px(0.0))
                                    .inset_end(px(0.0))
                                    .px(space(4.))
                                    .items_center()
                                    .gap(space(2.))
                                    .children(warnings),
                            )
                        })
                        .children(local_pip)
                        .children(capsule)
                        .test_support(),
                )
                .into_any_element();
        }

        // Voice / Ringing / Connecting / Reconnecting dark ambient stage.
        let tone = if reconnecting {
            AmbientTone::Reconnecting
        } else {
            match call.state {
                CallState::OutgoingRinging | CallState::IncomingRinging => AmbientTone::Ringing,
                CallState::Connecting => AmbientTone::Connecting,
                CallState::Active => AmbientTone::ActiveVoice,
                CallState::Ended(_) => AmbientTone::Ended,
            }
        };
        let palette = tone.palette();
        let avatar_px = if compact_h { HERO_AVATAR_COMPACT_PX } else { HERO_AVATAR_PX };
        let pulse_active = matches!(
            call.state,
            CallState::OutgoingRinging | CallState::Connecting | CallState::Active
        );
        let gentle_breath = call.state == CallState::Active;
        let outgoing_video_badge = (ringing && call.video_offered).then(|| {
            h_flex()
                .gap(space(1.5))
                .px(space(3.))
                .py(space(1.))
                .rounded_full()
                .bg(glass_pill_fill())
                .border_1()
                .border_color(glass_idle_border())
                .items_center()
                .child(Icon::new(IconName::Video).xsmall().text_color(accept_emerald()))
                .child(
                    div()
                        .text_size(text_meta())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ink_secondary())
                        .child(tr("call.video.badge")),
                )
        });

        v_flex()
            .id("call-bar")
            .role(Role::Region)
            .aria_label(tr_args("call.stage.a11y", &[("name", &name)]))
            .test_support()
            .key_context(CALL_STAGE_KEY_CONTEXT)
            .track_focus(&stage_focus)
            .on_key_down(cx.listener(Self::handle_key_down))
            .relative()
            .size_full()
            .occlude()
            .overflow_hidden()
            .bg(linear_gradient(
                148.0,
                linear_color_stop(palette.mid, 0.0),
                linear_color_stop(palette.bottom, 1.0),
            ))
            .text_color(ink_primary())
            // Velvety subtle breathing aura centered behind the hero.
            .child(div().absolute().inset_0().flex().items_center().justify_center().child(
                div().size(design_px(440.0)).rounded_full().bg(palette.orb).with_animation(
                    "call-ambient-orb",
                    Animation::new(Duration::from_secs(9)).repeat().with_easing(ease_in_out),
                    |orb, t| {
                        let breath = 1.0 - (t * 2.0 - 1.0).abs();
                        let s = 400.0 + 64.0 * breath;
                        orb.size(design_px(s)).opacity(0.50 + 0.50 * breath)
                    },
                ),
            ))
            // Top bar: Minimize · E2EE Pill · Signal Bars.
            .child(
                h_flex()
                    .w_full()
                    .h(design_px(STAGE_TOP_BAR_PX))
                    .px(space(4.))
                    .gap(space(3.))
                    .items_center()
                    .child(minimize_btn)
                    .child(div().flex_1())
                    .child(e2ee_pill)
                    .child(div().flex_1())
                    .children(signal_badge(signal)),
            )
            // Actionable warning banners (mic/camera permissions, media errors).
            .when(!warnings.is_empty(), |stage| {
                stage.child(
                    v_flex()
                        .w_full()
                        .px(space(4.))
                        .items_center()
                        .gap(space(2.))
                        .children(warnings),
                )
            })
            // Center hero with slight upward optical bias so the bottom dock breathes.
            .child(
                v_flex()
                    .flex_1()
                    .w_full()
                    .items_center()
                    .justify_center()
                    .pb(space(4.))
                    .gap(space(2.5))
                    .px(space(6.))
                    .children(outgoing_video_badge)
                    .child(pulsing_hero_avatar(
                        "call-voice-pulse-inner",
                        &name,
                        peer_avatar.as_deref(),
                        avatar_px,
                        pulse_active,
                        gentle_breath,
                    ))
                    .child(
                        div()
                            .id("call-bar-name")
                            .max_w(design_px(560.0))
                            .design_text(text_style::page())
                            .text_color(ink_white())
                            .truncate()
                            .child(name.clone())
                            .test_support(),
                    )
                    .child(
                        div()
                            .id("call-bar-status")
                            .aria_label(status.clone())
                            .min_h(design_px(22.0))
                            .font(tabular_font(FontWeight::MEDIUM))
                            .text_size(design_px(14.0))
                            .text_color(ink_secondary())
                            .child(status)
                            .test_support(),
                    )
                    .when_some(agent_phase, |hero, phase| {
                        let phase_label = tr(phase.label_key());
                        hero.child(
                            h_flex()
                                .id("agent-call-phase")
                                .role(Role::Status)
                                .aria_label(phase_label.clone())
                                .test_support()
                                .px(space(3.))
                                .py(space(1.))
                                .rounded_full()
                                .bg(glass_pill_fill())
                                .border_1()
                                .border_color(glass_idle_border())
                                .items_center()
                                .child(
                                    div()
                                        .text_size(text_meta())
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ink_white())
                                        .child(phase_label),
                                ),
                        )
                    })
                    .children(translation_stage_strip)
                    .when(reconnecting, |hero| {
                        hero.child(
                            h_flex()
                                .gap(space(1.5))
                                .px(space(3.))
                                .py(space(1.))
                                .rounded_full()
                                .bg(warning_glass_bg())
                                .border_1()
                                .border_color(warning_glass_border())
                                .items_center()
                                .child(icon_wifi_off().xsmall().text_color(warning_amber()))
                                .child(
                                    div()
                                        .text_size(text_meta())
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(warning_amber())
                                        .child(tr("call.reconnecting")),
                                ),
                        )
                    }),
            )
            // Collapsible headset/AEC guidance tooltip popover + Bottom TG 4-button dock.
            .child(
                v_flex()
                    .w_full()
                    .items_center()
                    .pb(space(6.))
                    .gap(space(3.))
                    .children(headset_popover)
                    .child(
                        h_flex()
                            .justify_center()
                            .gap(space(6.))
                            .child(call_dock_item(
                                make_audio_btn(DOCK_BTN_PX, DOCK_ICON_PX),
                                tr("call.audio"),
                                false,
                            ))
                            .when(!is_agent_peer, |dock| {
                                dock.child(call_dock_item(
                                    make_video_btn(DOCK_BTN_PX, DOCK_ICON_PX),
                                    tr("call.video.short"),
                                    video_toggle_disabled,
                                ))
                            })
                            .when(is_agent_peer, |dock| {
                                dock.child(call_dock_item(
                                    make_interrupt_btn(DOCK_BTN_PX, DOCK_ICON_PX),
                                    tr("call.agent.interrupt"),
                                    agent_interrupt.is_none(),
                                ))
                            })
                            .child(call_dock_item(
                                make_translation_btn(DOCK_BTN_PX, DOCK_ICON_PX),
                                tr("call.translation.short"),
                                !translation_snap.can_toggle,
                            ))
                            .child(call_dock_item(
                                make_mute_btn(DOCK_BTN_PX, DOCK_ICON_PX),
                                tr(if muted { "call.unmute" } else { "call.mute" }),
                                false,
                            ))
                            .child(call_dock_item(
                                make_hangup_btn(DOCK_BTN_PX, DOCK_ICON_PX),
                                tr(if ringing { "call.cancel" } else { "call.end.short" }),
                                false,
                            )),
                    ),
            )
            .into_any_element()
    }
}

/// The persistent emerald return-to-call strip (when minimized) and the
/// non-connected outgoing failure notice (`id("call-failed")`).
pub struct CallBar {
    state: Entity<CallUiState>,
    _subscription: Subscription,
}

impl CallBar {
    /// A bar reading `state`, emitting through the shared root sink.
    pub fn new(state: Entity<CallUiState>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&state, |_, _, cx| cx.notify());
        Self { state, _subscription: subscription }
    }

    /// The notice of a call that did not connect, with Call again (the
    /// same conversation, through the same policy) and Dismiss.
    fn failure_notice(&self, call: &Call, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        use crate::style::DesignButton as _;
        let state = self.state.read(cx);
        let store = state.store.read(cx).store();
        let name = peer_name(store, call);
        let detail = failure_detail_key(call);
        let is_error = is_call_failure_outcome(call.state);
        let bg = if is_error { cx.theme().danger.opacity(0.08) } else { cx.theme().secondary };
        let icon_color = if is_error { cx.theme().danger } else { cx.theme().muted_foreground };
        let role = if is_error { Role::Alert } else { Role::Status };
        let again_reason = call_blocked(store, &call.context_id);
        let sink = state.sink.scoped(ramflux_desktop_core::Scope::Context(call.context_id.clone()));
        let id = call.id.clone();
        let video_again = call.video_negotiated;
        let state_dismiss = self.state.clone();
        h_flex()
            .id("call-failed")
            .role(role)
            .aria_label(tr_args("call_ui.failed_a11y", &[("name", &name), ("detail", &tr(detail))]))
            .test_support()
            .w_full()
            .gap(space(3.))
            .px(space(4.))
            .py(space(2.))
            .bg(bg)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(Icon::new(IconName::PhoneMissed).small().text_color(icon_color))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().font_semibold().child(tr("call_ui.failed")))
                    .child(
                        div()
                            .text_size(text_secondary())
                            .text_color(cx.theme().muted_foreground)
                            .child(tr(detail)),
                    ),
            )
            .child(crate::gate::gated(
                Button::new("call-again")
                    .small()
                    .design_secondary(cx)
                    .icon(if video_again { IconName::Video } else { IconName::Phone })
                    .design_label(tr("call_ui.again"))
                    .on_click(move |_, window, cx| {
                        sink.emit(
                            UiEventKind::CallStartRequested { video: video_again },
                            window,
                            cx,
                        );
                    }),
                again_reason,
                cx,
            ))
            .child(
                Button::new("call-failed-dismiss")
                    .small()
                    .ghost()
                    .label(tr("call_ui.dismiss"))
                    .on_click(move |_, _, cx| {
                        state_dismiss.update(cx, |s, cx| s.dismiss_terminal(&id, cx));
                    }),
            )
            .into_any_element()
    }
}

impl Render for CallBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.state.read(cx).has_pending_video_drops() {
            self.state.update(cx, |state, cx| state.flush_video_drops(window, cx));
        }
        if self.state.read(cx).stage_visible(cx) {
            // Never mount duplicate element IDs while the expanded stage owns them.
            return div().into_any_element();
        }

        let state = self.state.read(cx);
        let handle = state.store.read(cx);
        let store = handle.store();
        let Some(call) = selectors::current_call(store).cloned() else {
            if let Some(ended) = state.last_ended.clone() {
                if ended.is_failure {
                    return self.failure_notice(&ended.call, cx);
                }
                let palette = AmbientTone::Ended.palette();
                let state_expand = self.state.clone();
                return h_flex()
                    .id("call-bar")
                    .role(Role::Status)
                    .aria_label(ended.summary.clone())
                    .w_full()
                    .min_h(design_px(BAR_MIN_H_PX))
                    .gap(space(3.))
                    .px(space(4.))
                    .py(space(1.5))
                    .bg(linear_gradient(
                        180.0,
                        linear_color_stop(palette.top, 0.0),
                        linear_color_stop(palette.bottom, 1.0),
                    ))
                    .text_color(ink_primary())
                    .items_center()
                    .on_click(move |_, window, cx| {
                        state_expand.update(cx, |s, cx| s.expand(window, cx));
                    })
                    .child(
                        div()
                            .id("call-bar-name")
                            .font_semibold()
                            .text_color(ink_white())
                            .truncate()
                            .child(ended.peer_name)
                            .test_support(),
                    )
                    .child(
                        div()
                            .id("call-bar-status")
                            .aria_label(ended.summary.clone())
                            .text_size(text_secondary())
                            .text_color(ink_secondary())
                            .child(ended.summary)
                            .test_support(),
                    )
                    .test_support()
                    .into_any_element();
            }
            let failed = failed_call(store)
                .filter(|call| state.dismissed.as_ref() != Some(&call.id))
                .cloned();
            return match failed {
                Some(call) => self.failure_notice(&call, cx),
                None => div().id("call-bar").into_any_element(),
            };
        };

        let audio = handle.call_audio().filter(|a| a.call_id == call.id);
        let name = peer_name(store, &call);
        let peer_avatar = store.contact_avatar_path(&call.peer).map(str::to_owned);
        let palette = ramflux_desktop_navigation::generated::rf_tokens::RFTheme::dark();
        let now = handle.session().map_or_else(wall_clock_now, |session| session.now());
        let status = call_status(&call, now);
        let is_agent_peer = store.participant_is_agent(&call.peer);
        let agent_phase = is_agent_peer.then(|| derive_agent_call_phase(store, &call, now));
        let agent_interrupt =
            agent_phase.and_then(|p| resolve_agent_interrupt_target(store, &call, p, now));
        let translation_snap = state.translation_snapshot(store, &call);
        let muted = audio.as_ref().is_some_and(|a| a.muted);
        let ringing = call.state == CallState::OutgoingRinging;
        let blocked = audio.as_ref().and_then(|a| a.live).is_some_and(|l| l.microphone_blocked);
        let camera_blocked = call.video_negotiated
            && call.state == CallState::Active
            && audio.as_ref().is_some_and(|a| a.camera_blocked);
        let error = audio.as_ref().and_then(|a| a.error.clone());
        let signal = audio.as_ref().and_then(quality);
        let video_offered = call.video_offered;
        let video_negotiated = call.video_negotiated;
        let video_declined = call.video_declined();
        let local_video = call.local_video_enabled;
        let video_transport_offered = store.offers_call_video_transport();
        let video_unsupported = i18n::unsupported(store, methods::CALL_SET_VIDEO)
            .or_else(|| (!video_transport_offered).then(|| tr("backend.gap.call_video_transport")));
        let video_toggle_disabled = !call.allows_video_toggle() || video_unsupported.is_some();
        let video_unavailable = (video_offered || video_negotiated)
            && call.state == CallState::Active
            && !video_transport_offered;
        let video_tooltip = if video_declined {
            Some(tr("call.video.voice_only_hint"))
        } else {
            video_unsupported.clone()
        };

        let store_entity = state.store.clone();
        let hang_up = state.sink.clone();
        let video_toggle_sink = state.sink.clone();
        let translation_sink = state.sink.clone();
        let interrupt_sink =
            state.sink.scoped(ramflux_desktop_core::Scope::Context(call.context_id.clone()));
        let call_id = call.id.clone();
        let video_call_id = call.id.clone();
        let state_expand_bar = self.state.clone();
        let state_expand_btn = self.state.clone();
        let state_translation_bar = self.state.clone();
        let state_options_bar = self.state.clone();

        let warnings = call_warnings(blocked, camera_blocked, error, video_unavailable, false, cx);
        let translation_bar_strip =
            render_translation_strip(&translation_snap, &self.state, &translation_sink, false, cx);

        let pulse_dot =
            div().size(design_px(PULSE_DOT_PX)).rounded_full().bg(ink_white()).with_animation(
                "call-bar-pulse-dot",
                Animation::new(Duration::from_millis(1600)).repeat().with_easing(ease_in_out),
                |dot, t| {
                    let breath = 1.0 - (t * 2.0 - 1.0).abs();
                    dot.opacity(0.45 + 0.55 * breath)
                },
            );

        let bar_row = h_flex()
            .w_full()
            .min_h(design_px(BAR_MIN_H_PX))
            .gap(space(2.5))
            .px(space(4.))
            .py(space(1.5))
            .bg(linear_gradient(
                180.0,
                linear_color_stop(emerald_strip_top(), 0.0),
                linear_color_stop(emerald_strip_bottom(), 1.0),
            ))
            .border_b_1()
            .border_color(emerald_strip_border())
            .text_color(ink_white())
            .items_center()
            .child(
                h_flex()
                    .id("call-bar-expand-area")
                    .role(Role::Button)
                    .aria_label(tr("call.expand"))
                    .flex_1()
                    .min_w_0()
                    .gap(space(2.5))
                    .items_center()
                    .cursor_pointer()
                    .on_click(move |_, window, cx| {
                        state_expand_bar.update(cx, |s, cx| s.expand(window, cx));
                    })
                    .test_support()
                    .child(pulse_dot)
                    .child(crate::avatar::avatar_sized_with_image(
                        ramflux_desktop_navigation::row::initial(&name),
                        if is_agent_peer {
                            ramflux_desktop_navigation::generated::catalog::AvatarKind::Agent
                        } else {
                            ramflux_desktop_navigation::generated::catalog::AvatarKind::Person
                        },
                        peer_avatar.as_deref(),
                        BAR_AVATAR_PX,
                        palette,
                    ))
                    .child(
                        Icon::new(if video_negotiated {
                            IconName::Video
                        } else {
                            IconName::PhoneCall
                        })
                        .small()
                        .text_color(ink_white()),
                    )
                    .child(
                        div()
                            .id("call-bar-name")
                            .font_semibold()
                            .text_color(ink_white())
                            .truncate()
                            .child(name.clone())
                            .test_support(),
                    )
                    .when_some(agent_phase, |area, phase| {
                        let phase_label = tr(phase.label_key());
                        area.child(
                            h_flex()
                                .id("agent-call-phase")
                                .role(Role::Status)
                                .aria_label(phase_label.clone())
                                .test_support()
                                .px(space(2.5))
                                .py(space(0.5))
                                .rounded_full()
                                .bg(glass_pill_fill())
                                .border_1()
                                .border_color(glass_idle_border())
                                .items_center()
                                .child(
                                    div()
                                        .text_size(text_meta())
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ink_white())
                                        .child(phase_label),
                                ),
                        )
                    })
                    .child(
                        div()
                            .id("call-bar-status")
                            .aria_label(status.clone())
                            .font(tabular_font(FontWeight::MEDIUM))
                            .text_size(text_secondary())
                            .text_color(ink_secondary())
                            .child(status)
                            .test_support(),
                    )
                    .children(signal_badge(signal))
                    .child(div().flex_1()),
            )
            .child(
                h_flex()
                    .gap(space(2.))
                    .items_center()
                    .child(
                        call_circle_button(
                            "call-expand",
                            icon_maximize(),
                            CircleButtonSpec {
                                diameter_px: BAR_BTN_PX,
                                icon_px: BAR_ICON_PX,
                                tone: CallButtonTone::Glass { active: false },
                                disabled: false,
                            },
                            tr("call.expand"),
                            cx,
                        )
                        .tooltip(tr("call.expand"))
                        .on_click(move |_, window, cx| {
                            state_expand_btn.update(cx, |s, cx| s.expand(window, cx));
                        }),
                    )
                    .when(is_agent_peer, |controls| {
                        let target = agent_interrupt.clone();
                        let sink_int = interrupt_sink.clone();
                        controls.child(
                            call_circle_button(
                                "call-agent-interrupt",
                                Icon::new(IconName::Square),
                                CircleButtonSpec {
                                    diameter_px: BAR_BTN_PX,
                                    icon_px: BAR_ICON_PX,
                                    tone: CallButtonTone::Glass { active: false },
                                    disabled: target.is_none(),
                                },
                                tr("call.agent.interrupt_a11y"),
                                cx,
                            )
                            .tooltip(tr("call.agent.interrupt_a11y"))
                            .on_click(move |_, window, cx| {
                                if let Some((agent_account_id, turn_id)) = target.clone() {
                                    sink_int.emit(
                                        UiEventKind::AgentTurnStopRequested {
                                            agent_account_id,
                                            turn_id,
                                        },
                                        window,
                                        cx,
                                    );
                                }
                            }),
                        )
                    })
                    .child({
                        let snap = translation_snap.clone();
                        let sink_tr = translation_sink.clone();
                        let state_tr = state_translation_bar.clone();
                        call_circle_button(
                            "call-translation-toggle",
                            Icon::new(IconName::Globe),
                            CircleButtonSpec {
                                diameter_px: BAR_BTN_PX,
                                icon_px: BAR_ICON_PX,
                                tone: CallButtonTone::Glass { active: snap.enabled },
                                disabled: !snap.can_toggle,
                            },
                            tr("call.translation.toggle"),
                            cx,
                        )
                        .when_some(snap.unsupported.clone(), |b, reason| b.tooltip(reason))
                        .when(snap.unsupported.is_none(), |b| {
                            b.tooltip(tr("call.translation.toggle"))
                        })
                        .on_click(move |_, window, cx| {
                            let next = !snap.enabled;
                            state_tr.update(cx, |s, cx| {
                                s.translation_options_open = next;
                                cx.notify();
                            });
                            sink_tr.emit(snap.toggle_event(next), window, cx);
                        })
                    })
                    .when(translation_snap.can_toggle, |controls| {
                        let open = translation_snap.options_open;
                        let state_opts = state_options_bar.clone();
                        controls.child(
                            call_circle_button(
                                "call-translation-options",
                                Icon::new(IconName::ChevronDown),
                                CircleButtonSpec {
                                    diameter_px: BAR_BTN_PX,
                                    icon_px: BAR_ICON_PX,
                                    tone: CallButtonTone::Glass { active: open },
                                    disabled: false,
                                },
                                tr("call.translation.options"),
                                cx,
                            )
                            .tooltip(tr("call.translation.options"))
                            .on_click(move |_, _, cx| {
                                state_opts.update(cx, |s, cx| {
                                    s.translation_options_open = !s.translation_options_open;
                                    cx.notify();
                                });
                            }),
                        )
                    })
                    .child(
                        call_circle_button(
                            "call-mute",
                            Icon::new(if muted { IconName::MicOff } else { IconName::Mic }),
                            CircleButtonSpec {
                                diameter_px: BAR_BTN_PX,
                                icon_px: BAR_ICON_PX,
                                tone: CallButtonTone::Glass { active: muted },
                                disabled: false,
                            },
                            tr(if muted { "call.unmute" } else { "call.mute" }),
                            cx,
                        )
                        .tooltip(tr(if muted { "call.unmute" } else { "call.mute" }))
                        .on_click(move |_, _, cx| {
                            store_entity.update(cx, |store, cx| store.set_call_muted(!muted, cx));
                        }),
                    )
                    .when(!is_agent_peer, |controls| {
                        controls.child(
                            call_circle_button(
                                "call-video-toggle",
                                Icon::new(if local_video {
                                    IconName::Video
                                } else {
                                    IconName::VideoOff
                                }),
                                CircleButtonSpec {
                                    diameter_px: BAR_BTN_PX,
                                    icon_px: BAR_ICON_PX,
                                    tone: CallButtonTone::Glass { active: local_video },
                                    disabled: video_toggle_disabled,
                                },
                                tr(if local_video { "call.video.off" } else { "call.video.on" }),
                                cx,
                            )
                            .when_some(video_tooltip.clone(), |button, reason| {
                                button.tooltip(reason)
                            })
                            .on_click(move |_, window, cx| {
                                video_toggle_sink.emit(
                                    UiEventKind::CallVideoToggled {
                                        call_id: video_call_id.clone(),
                                        enabled: !local_video,
                                    },
                                    window,
                                    cx,
                                );
                            }),
                        )
                    })
                    .child(
                        call_circle_button(
                            "call-hang-up",
                            Icon::new(IconName::PhoneOff),
                            CircleButtonSpec {
                                diameter_px: BAR_BTN_PX,
                                icon_px: BAR_ICON_PX,
                                tone: CallButtonTone::Danger,
                                disabled: false,
                            },
                            tr(if ringing { "call.cancel" } else { "call.hang_up" }),
                            cx,
                        )
                        .tooltip(tr(if ringing { "call.cancel" } else { "call.hang_up" }))
                        .on_click(move |_, window, cx| {
                            hang_up.emit(
                                UiEventKind::CallHangUpPressed { call_id: call_id.clone() },
                                window,
                                cx,
                            );
                        }),
                    ),
            );

        v_flex()
            .id("call-bar")
            .role(Role::Region)
            .aria_label(tr_args("call.bar.a11y", &[("name", &name)]))
            .w_full()
            .child(bar_row)
            .children(warnings)
            .children(translation_bar_strip)
            .test_support()
            .into_any_element()
    }
}
