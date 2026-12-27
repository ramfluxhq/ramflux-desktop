// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Telegram-style Desktop Voice Recording Bar inside the composer.
//!
//! Clicking the Microphone icon when the composer is empty transitions the
//! composer into an interactive recording bar:
//! - Cancel (`Esc` / Trash vector icon) wiping temp audio buffers and files;
//! - Live pulsing red indicator dot + tabular `0:00` timer;
//! - Real-time 64-bar microphone amplitude waveform (scrubbable during preview);
//! - Pause / Resume recording + pre-send Preview Play/Pause;
//! - Send (`Enter` / `ArrowUp`), enforcing `< 500 ms` accidental-tap discard
//!   with zero file residue and clear typed microphone error states.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _};
use gpui_kit::prelude::*;
use gpui_kit::{
    Bounds, Context, IntoElement, MouseButton, Pixels, Role, SharedString, Task, Window, div, px,
};
use ramflux_desktop_core::{UiEventKind, format_voice_duration};
use ramflux_desktop_media::voice_note::{
    RecorderPhase, RecorderSnapshot, VoiceNoteError, VoiceRecorder,
};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::{DesignText as _, design_px, space, style};

use super::{Composer, MessageAction};
use crate::i18n::{tr, tr_args};
use crate::style::DesignButton as _;
use crate::voice_playback::{audio_backend, has_live_call, playback_entity};

const RECORDER_POLL_INTERVAL: Duration = Duration::from_millis(40);
const HINT_CLEAR_AFTER: Duration = Duration::from_millis(3_500);
const WAVEFORM_HEIGHT_PX: f32 = 24.0;

static DRAFT_NONCE: AtomicU64 = AtomicU64::new(1);

/// Non-blocking status or typed microphone failure shown above the composer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceNotice {
    /// `< 500 ms` recording discarded cleanly.
    TooShort,
    /// Microphone permission denied / blocked.
    MicrophoneBlocked,
    /// No microphone input hardware detected.
    NoMicrophone,
    /// Cannot record during an active 1:1 voice/video call.
    InCall,
    /// Other audio device error.
    DeviceError(String),
}

impl VoiceNotice {
    /// Localized text of this notice.
    #[must_use]
    pub fn text(&self) -> SharedString {
        match self {
            Self::TooShort => tr("composer.voice.too_short"),
            Self::MicrophoneBlocked => tr("composer.voice.mic_blocked"),
            Self::NoMicrophone => tr("composer.voice.no_mic"),
            Self::InCall => tr("composer.voice.in_call"),
            Self::DeviceError(reason) => {
                tr_args("composer.voice.device_error", &[("reason", reason)])
            }
        }
    }

    /// True if this notice represents an error alert rather than a subtle hint.
    #[must_use]
    pub const fn is_error(&self) -> bool {
        !matches!(self, Self::TooShort)
    }
}

/// Recording bar state owned by [`Composer`].
#[derive(Default)]
pub struct ComposerVoice {
    recorder: Option<VoiceRecorder>,
    tick_count: u64,
    poll_task: Option<Task<()>>,
    notice: Option<VoiceNotice>,
    notice_task: Option<Task<()>>,
    preview_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

fn fresh_draft_dir() -> PathBuf {
    let seq = DRAFT_NONCE.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    std::env::temp_dir().join(format!("ramflux-voice-rec-{pid}-{seq}"))
}

impl Composer {
    /// Whether the composer is currently in the Voice Recording Bar mode.
    #[must_use]
    pub fn is_recording_voice(&self) -> bool {
        self.voice.recorder.is_some()
    }

    /// Active voice recording snapshot, if recording/paused/previewing.
    pub fn voice_snapshot(&mut self) -> Option<RecorderSnapshot> {
        self.voice.recorder.as_mut().map(VoiceRecorder::snapshot)
    }

    /// Current voice notice/error message, if any.
    #[must_use]
    pub fn voice_notice(&self) -> Option<&VoiceNotice> {
        self.voice.notice.as_ref()
    }

    /// Clears any transient voice notice.
    pub fn clear_voice_notice(&mut self) {
        self.voice.notice = None;
        self.voice.notice_task = None;
    }

    fn set_voice_notice(&mut self, notice: VoiceNotice, auto_clear: bool, cx: &mut Context<Self>) {
        self.voice.notice = Some(notice);
        self.voice.notice_task = if auto_clear {
            Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(HINT_CLEAR_AFTER).await;
                let _ = this.update(cx, |composer, cx| {
                    if matches!(composer.voice.notice, Some(VoiceNotice::TooShort)) {
                        composer.voice.notice = None;
                        composer.voice.notice_task = None;
                        cx.notify();
                    }
                });
            }))
        } else {
            None
        };
    }

    /// Enters the Voice Recording Bar and starts capturing microphone audio.
    pub fn start_voice_recording(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.sink.is_none()
            || self.unavailable_reason().is_some()
            || self.voice.recorder.is_some()
        {
            return;
        }
        if has_live_call(self.store.read(cx).store()) {
            self.set_voice_notice(VoiceNotice::InCall, false, cx);
            cx.notify();
            return;
        }
        self.expression.open = false;
        self.clear_voice_notice();

        // Pause any playing voice note so speaker output never bleeds into the mic.
        let playback = playback_entity(cx);
        playback.update(cx, |p, cx| p.pause_active(cx));

        let backend = audio_backend(cx);
        let scratch = fresh_draft_dir();
        match VoiceRecorder::start(backend, scratch) {
            Ok(recorder) => {
                self.voice.recorder = Some(recorder);
                self.voice.tick_count = 0;
                self.arm_voice_poll(cx);
                cx.notify();
            }
            Err(VoiceNoteError::NoMicrophone) => {
                self.set_voice_notice(VoiceNotice::NoMicrophone, false, cx);
                cx.notify();
            }
            Err(VoiceNoteError::MicrophoneBlocked) => {
                self.set_voice_notice(VoiceNotice::MicrophoneBlocked, false, cx);
                cx.notify();
            }
            Err(other) => {
                self.set_voice_notice(VoiceNotice::DeviceError(other.to_string()), false, cx);
                cx.notify();
            }
        }
    }

    /// Cancels active voice recording, wiping memory buffers and deleting temp files.
    pub fn cancel_voice_recording(&mut self, cx: &mut Context<Self>) {
        self.voice.poll_task = None;
        if let Some(recorder) = self.voice.recorder.take() {
            recorder.cancel();
            cx.notify();
        }
    }

    /// Toggles Pause / Resume on the active voice recorder.
    pub fn toggle_pause_voice_recording(&mut self, cx: &mut Context<Self>) {
        let Some(recorder) = self.voice.recorder.as_mut() else { return };
        let phase = recorder.snapshot().phase;
        if phase == RecorderPhase::Recording {
            recorder.pause();
            cx.notify();
        } else {
            match recorder.resume() {
                Ok(()) => cx.notify(),
                Err(VoiceNoteError::NoMicrophone) => {
                    self.set_voice_notice(VoiceNotice::NoMicrophone, false, cx);
                    cx.notify();
                }
                Err(VoiceNoteError::MicrophoneBlocked) => {
                    self.set_voice_notice(VoiceNotice::MicrophoneBlocked, false, cx);
                    cx.notify();
                }
                Err(other) => {
                    self.set_voice_notice(VoiceNotice::DeviceError(other.to_string()), false, cx);
                    cx.notify();
                }
            }
        }
    }

    /// Toggles pre-send preview playback of the recorded draft.
    pub fn toggle_preview_voice_recording(&mut self, cx: &mut Context<Self>) {
        let Some(recorder) = self.voice.recorder.as_mut() else { return };
        let snap = recorder.snapshot();
        if snap.duration_ms == 0 {
            return;
        }
        if snap.phase == RecorderPhase::PreviewPlaying {
            recorder.pause_preview();
            cx.notify();
        } else if let Err(err) = recorder.play_preview() {
            self.set_voice_notice(VoiceNotice::DeviceError(err.to_string()), false, cx);
            cx.notify();
        } else {
            cx.notify();
        }
    }

    /// Scrubs the pre-send preview playhead to `fraction` (`0.0..=1.0`).
    pub fn seek_voice_preview(&mut self, fraction: f32, cx: &mut Context<Self>) {
        if let Some(recorder) = self.voice.recorder.as_mut() {
            recorder.seek_preview(fraction);
            cx.notify();
        }
    }

    /// Finalizes the voice recording: discards `< 500 ms` clips with zero file
    /// residue and shows a subtle hint, or encodes `.m4a`/`.ogg` and emits
    /// [`UiEventKind::SendVoiceNote`].
    pub fn submit_voice_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.voice.poll_task = None;
        let Some(recorder) = self.voice.recorder.take() else { return };
        let Some(sink) = self.sink.clone() else {
            recorder.cancel();
            cx.notify();
            return;
        };

        let unix_ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let stem = format!("voice-{unix_ts}");

        match recorder.finish(&stem) {
            Ok(encoded) => {
                let reply_to = match self.action.take() {
                    Some(MessageAction::Reply { target, .. }) => Some(target),
                    other => {
                        self.action = other;
                        None
                    }
                };
                self.clear_voice_notice();
                let target_sink = if let Some(draft) = &self.draft {
                    sink.scoped(ramflux_desktop_core::Scope::Context(
                        ramflux_desktop_core::ContextId::new(format!(
                            "dm:{}",
                            draft.participant_id.as_str()
                        )),
                    ))
                } else {
                    sink
                };
                target_sink.emit(
                    UiEventKind::SendVoiceNote {
                        path: encoded.path.to_string_lossy().into_owned(),
                        mime_type: encoded.mime_type,
                        duration_ms: encoded.duration_ms,
                        waveform: encoded.waveform,
                        caption: String::new(),
                        reply_to,
                    },
                    window,
                    cx,
                );
                cx.notify();
            }
            Err(VoiceNoteError::TooShort { .. }) => {
                self.set_voice_notice(VoiceNotice::TooShort, true, cx);
                cx.notify();
            }
            Err(other) => {
                self.set_voice_notice(VoiceNotice::DeviceError(other.to_string()), false, cx);
                cx.notify();
            }
        }
    }

    fn arm_voice_poll(&mut self, cx: &mut Context<Self>) {
        let task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(RECORDER_POLL_INTERVAL).await;
                let active = this
                    .update(cx, |composer, cx| {
                        if has_live_call(composer.store.read(cx).store()) {
                            if let Some(rec) = composer.voice.recorder.as_mut()
                                && rec.snapshot().phase == RecorderPhase::Recording
                            {
                                rec.pause();
                            }
                            cx.notify();
                            return composer.voice.recorder.is_some();
                        }
                        if let Some(rec) = composer.voice.recorder.as_mut() {
                            composer.voice.tick_count = composer.voice.tick_count.wrapping_add(1);
                            if rec.snapshot().microphone_blocked {
                                composer.voice.notice = Some(VoiceNotice::MicrophoneBlocked);
                            }
                            cx.notify();
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if !active {
                    break;
                }
            }
        });
        self.voice.poll_task = Some(task);
    }

    /// Renders the Voice Recording Bar replacing the normal text input row.
    pub(super) fn render_voice_recording_bar(
        &mut self,
        can_send: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let palette = ramflux_desktop_navigation::palette(cx);
        let snap =
            self.voice.recorder.as_mut().map(VoiceRecorder::snapshot).unwrap_or(RecorderSnapshot {
                phase: RecorderPhase::Paused,
                duration_ms: 0,
                preview_position_ms: 0,
                preview_progress: 0.0,
                bars: vec![0; 64],
                microphone_blocked: false,
                can_send: false,
            });

        // Pulse every ~480 ms (12 * 40 ms ticks) while actively recording.
        let pulse_dim =
            snap.phase == RecorderPhase::Recording && ((self.voice.tick_count / 12) % 2 == 1);
        let dot_color = if snap.phase == RecorderPhase::Recording {
            if pulse_dim { palette.danger.opacity(0.35) } else { palette.danger }
        } else {
            palette.secondary.opacity(0.55)
        };

        let total_str = format_voice_duration(snap.duration_ms);
        let timer_text: SharedString = if snap.phase == RecorderPhase::PreviewPlaying
            || (snap.phase == RecorderPhase::Paused && snap.preview_position_ms > 0)
        {
            let elapsed = format_voice_duration(snap.preview_position_ms);
            tr_args("moment.voice_note.progress", &[("elapsed", &elapsed), ("total", &total_str)])
        } else {
            SharedString::from(total_str)
        };

        let bounds_cell = self.voice.preview_bounds.clone();
        let bounds_capture = bounds_cell.clone();
        let bounds_down = bounds_cell.clone();
        let bounds_drag = bounds_cell;
        let this_down = cx.weak_entity();
        let this_drag = cx.weak_entity();

        let fraction_at = |x: Pixels, bounds: Option<Bounds<Pixels>>| -> Option<f32> {
            let b = bounds?;
            let w = f32::from(b.size.width);
            if w <= 1.0 {
                return None;
            }
            Some(((f32::from(x - b.origin.x)) / w).clamp(0.0, 1.0))
        };

        let waveform = div()
            .id("composer-voice-waveform")
            .role(Role::Group)
            .aria_label(tr("moment.voice_note.waveform"))
            .test_support()
            .relative()
            .flex_1()
            .min_w_0()
            .h(design_px(WAVEFORM_HEIGHT_PX))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, move |event, _, cx| {
                if snap.duration_ms > 0
                    && let Some(frac) = fraction_at(event.position.x, bounds_down.get())
                {
                    let _ = this_down.update(cx, |composer, cx| {
                        composer.seek_voice_preview(frac, cx);
                    });
                }
            })
            .on_mouse_move(move |event, _, cx| {
                if event.pressed_button == Some(MouseButton::Left)
                    && snap.duration_ms > 0
                    && let Some(frac) = fraction_at(event.position.x, bounds_drag.get())
                {
                    let _ = this_drag.update(cx, |composer, cx| {
                        composer.seek_voice_preview(frac, cx);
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
            .child(h_flex().size_full().items_center().justify_between().gap(px(1.5)).children(
                snap.bars.iter().copied().enumerate().map(|(ix, amp)| {
                    let bar_pos = (ix as f32 + 0.5) / 64.0;
                    let highlighted = if snap.phase == RecorderPhase::Recording {
                        amp > 0
                    } else {
                        snap.preview_progress > 0.0 && bar_pos <= snap.preview_progress
                    };
                    let h = 3.0 + (f32::from(amp) / 100.0) * 19.0;
                    div().w(px(2.0)).h(design_px(h)).rounded_full().bg(if highlighted {
                        palette.primary
                    } else {
                        palette.secondary.opacity(0.42)
                    })
                }),
            ));

        let is_recording = snap.phase == RecorderPhase::Recording;
        let pause_label =
            tr(if is_recording { "composer.voice.pause" } else { "composer.voice.resume" });
        let pause_icon = if is_recording { IconName::Pause } else { IconName::Mic };

        let is_previewing = snap.phase == RecorderPhase::PreviewPlaying;
        let preview_label = tr(if is_previewing {
            "composer.voice.preview_pause"
        } else {
            "composer.voice.preview_play"
        });
        let preview_icon = if is_previewing { IconName::Pause } else { IconName::Play };

        h_flex()
            .id("composer-voice-bar")
            .test_support()
            .items_center()
            .w_full()
            .gap(space(2.))
            .child(
                Button::new("composer-voice-cancel")
                    .ghost()
                    .small()
                    .icon(
                        Icon::new(gpui_kit::assets::IconName::Trash)
                            .small()
                            .text_color(crate::tone::text(cx.theme().danger, cx)),
                    )
                    .accessibility_label(tr("composer.voice.cancel"))
                    .tooltip(tr("composer.voice.cancel"))
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_voice_recording(cx))),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(space(1.5))
                    .flex_none()
                    .child(
                        div()
                            .id("composer-voice-dot")
                            .test_support()
                            .size(design_px(8.0))
                            .rounded_full()
                            .bg(dot_color),
                    )
                    .child(
                        div()
                            .id("composer-voice-timer")
                            .test_support()
                            .font_family(palette.font_mono)
                            .design_text(style::secondary().line(20.0))
                            .text_color(palette.text)
                            .child(timer_text),
                    ),
            )
            .child(waveform)
            .child(
                Button::new("composer-voice-pause")
                    .ghost()
                    .small()
                    .icon(pause_icon)
                    .accessibility_label(pause_label.clone())
                    .tooltip(pause_label)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_pause_voice_recording(cx))),
            )
            .child(
                Button::new("composer-voice-preview")
                    .ghost()
                    .small()
                    .icon(preview_icon)
                    .accessibility_label(preview_label.clone())
                    .tooltip(preview_label)
                    .disabled(snap.duration_ms == 0)
                    .on_click(
                        cx.listener(|this, _, _, cx| this.toggle_preview_voice_recording(cx)),
                    ),
            )
            .child(
                Button::new("composer-voice-send")
                    .design_primary(cx)
                    .small()
                    .icon(Icon::new(IconName::ArrowUp).small().text_color(palette.on_primary))
                    .rounded(px(palette.radius_xl))
                    .accessibility_label(tr("composer.voice.send"))
                    .tooltip(tr("composer.voice.send"))
                    .disabled(!can_send)
                    .on_click(
                        cx.listener(|this, _, window, cx| this.submit_voice_recording(window, cx)),
                    ),
            )
    }
}
