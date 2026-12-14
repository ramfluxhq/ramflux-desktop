// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Voice calls in the workspace.
//!
//! - [`IncomingCall`]: the card that appears over the workspace while a
//!   call rings here, with Decline and Answer. It never takes focus from
//!   what the user is typing; Tab reaches its buttons.
//! - [`CallBar`]: the bar above the conversation field while this device is
//!   placing or in a call: who, where the call is (calling, connecting, its
//!   running duration), how it sounds, Mute and Hang up; and why there is no
//!   audio when there is none (microphone access denied, devices or media
//!   failed). Calls are headset-only until echo cancellation lands, which
//!   the bar says while a call runs.
//! - [`call_blocked`]: why the call button of a direct conversation is
//!   disabled.
//!
//! Both views read the store and the store handle's audio view; they emit
//! call UI events through the root sink and never change the store.

use crate::style::DesignButton as _;
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary};
use std::time::Duration;

use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Context, Entity, IntoElement, Render, Role, SharedString, Subscription, Task, Window, div,
};
use ramflux_desktop_core::{
    Call, CallFailureReason, CallState, ContextId, IntentError, Store, UiEventKind,
    check_start_call, methods, selectors,
};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, h_flex};

use crate::app::{CallAudioView, CallQuality, StoreEvent, StoreHandle, wall_clock_now};
use crate::bubble::EventSink;
use crate::i18n::{self, tr, tr_args};
use crate::moments::call::duration_text;

/// System Settings, Privacy & Security, Microphone (macOS).
pub const MICROPHONE_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone";

/// System Settings, Privacy & Security, Camera (macOS).
pub const CAMERA_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Camera";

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
        _ => "call.blocked.unavailable",
    }))
}

fn peer_name(store: &Store, call: &Call) -> SharedString {
    store.participant(&call.peer).map_or_else(
        || SharedString::from(call.peer.to_string()),
        |p| SharedString::from(p.display.clone()),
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
                StoreEvent::CallAudio | StoreEvent::Inspected => false,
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
        let palette = ramflux_desktop_navigation::palette(cx);
        let more = incoming.more;
        let answer_blocked = i18n::unsupported(store, methods::CALL_ANSWER);
        let is_video = call.video_offered || call.video_negotiated;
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
        v_flex()
            .id("incoming-call")
            .role(Role::Alert)
            .aria_label(tr_args("call.incoming.a11y", &[("name", &name)]))
            .w_80()
            .gap(space(3.))
            .p(space(4.))
            .bg(cx.theme().popover)
            .text_color(cx.theme().popover_foreground)
            .border_1()
            .border_color(cx.theme().border)
            .rounded(cx.theme().radius_lg)
            .shadow_lg()
            .child(
                h_flex()
                    .gap(space(3.))
                    .items_center()
                    .child(crate::avatar::avatar_with_image(
                        ramflux_desktop_navigation::row::initial(&name),
                        ramflux_desktop_navigation::generated::catalog::AvatarKind::Person,
                        peer_avatar.as_deref(),
                        palette,
                    ))
                    .child(
                        Icon::new(if is_video { IconName::Video } else { IconName::PhoneIncoming })
                            .text_color(cx.theme().success),
                    )
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(text_caption())
                                    .text_color(cx.theme().muted_foreground)
                                    .child(tr(if is_video {
                                        "moment.call.incoming_video"
                                    } else {
                                        "moment.call.incoming"
                                    })),
                            )
                            .child(
                                div()
                                    .id("incoming-call-name")
                                    .font_semibold()
                                    .truncate()
                                    .child(name.clone())
                                    .test_support(),
                            )
                            .when_some(account_label, |col, label| {
                                col.child(
                                    div()
                                        .id("incoming-call-account")
                                        .text_size(text_caption())
                                        .text_color(cx.theme().muted_foreground)
                                        .truncate()
                                        .child(label)
                                        .test_support(),
                                )
                            }),
                    ),
            )
            .when(more > 0, |card| {
                card.child(
                    div()
                        .text_size(text_caption())
                        .text_color(cx.theme().muted_foreground)
                        .child(tr_args("call.incoming.more", &[("count", &more.to_string())])),
                )
            })
            .child(
                h_flex()
                    .flex_wrap()
                    .justify_row_end()
                    .gap(space(2.))
                    .child(
                        Button::new("incoming-decline")
                            .small()
                            .design_danger(cx)
                            .icon(IconName::PhoneOff)
                            .design_label(tr("call.decline"))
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
                            }),
                    )
                    .child(
                        Button::new("incoming-answer")
                            .small()
                            .success()
                            .icon(IconName::Phone)
                            .label(tr(if is_video {
                                "call.answer_audio_only"
                            } else {
                                "call.answer"
                            }))
                            .disabled(answer_blocked.is_some())
                            .when_some(answer_blocked.clone(), |button, reason| {
                                button.tooltip(reason)
                            })
                            .on_click(move |_, window, cx| {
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
                            }),
                    )
                    .when(is_video, |actions| {
                        actions.child(
                            Button::new("incoming-answer-video")
                                .small()
                                .success()
                                .icon(IconName::Video)
                                .label(tr("call.answer_with_video"))
                                .disabled(answer_blocked.is_some())
                                .when_some(answer_blocked.clone(), |button, reason| {
                                    button.tooltip(reason)
                                })
                                .on_click(move |_, window, cx| {
                                    if let Some(account) = answer_video_account.as_ref() {
                                        let switched =
                                            answer_video_store.update(cx, |handle, cx| {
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
                                }),
                        )
                    }),
            )
            .test_support()
            .into_any_element()
    }
}

/// The bar of the call this device is placing or in.
pub struct CallBar {
    store: Entity<StoreHandle>,
    sink: EventSink,
    /// The failed call whose notice the user closed.
    dismissed: Option<ramflux_desktop_core::CallId>,
    /// Re-renders every second while a call is under way (its duration).
    ticker: Option<Task<()>>,
    _subscription: Subscription,
    _visibility: Subscription,
    visible: bool,
}

impl CallBar {
    /// A bar reading `store`, emitting through `sink` (the root sink).
    pub fn new(
        store: Entity<StoreHandle>,
        sink: EventSink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscription = cx.subscribe(&store, |this, store, event: &StoreEvent, cx| {
            let relevant = match event {
                StoreEvent::Changed(changes) => changes.touches_calls(),
                StoreEvent::CallAudio => true,
                StoreEvent::BackgroundChanged(_) | StoreEvent::Inspected => false,
            };
            if relevant {
                let under_way = selectors::current_call(store.read(cx).store()).is_some();
                this.keep_ticking(under_way && this.visible, cx);
                cx.notify();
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
        let mut bar = Self {
            store,
            sink,
            dismissed: None,
            ticker: None,
            _subscription: subscription,
            _visibility: visibility,
            visible: window.is_visible(),
        };
        let under_way = selectors::current_call(bar.store.read(cx).store()).is_some();
        bar.keep_ticking(under_way && bar.visible, cx);
        bar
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

fn quality(view: &CallAudioView) -> Option<(IconName, &'static str)> {
    let live = view.live?;
    Some(match live.quality {
        CallQuality::Connecting => (IconName::SignalZero, "call.quality.waiting"),
        CallQuality::Good => (IconName::SignalHigh, "call.quality.good"),
        CallQuality::Fair => (IconName::SignalMedium, "call.quality.fair"),
        CallQuality::Poor => (IconName::SignalLow, "call.quality.poor"),
        CallQuality::Lost => (IconName::SignalZero, "call.quality.lost"),
    })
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

impl CallBar {
    /// The notice of a call that did not connect, with Call again (the
    /// same conversation, through the same policy) and Dismiss.
    fn failure_notice(&self, call: &Call, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        use ramflux_desktop_core::CallEndReason;
        let store = self.store.read(cx).store();
        let name = peer_name(store, call);
        let detail = match (call.state, call.failure_reason) {
            (CallState::Ended(CallEndReason::Busy), _) => "call_ui.busy",
            (CallState::Ended(CallEndReason::Declined), _) => "call_ui.declined",
            (CallState::Ended(CallEndReason::Timeout), _) => "call_ui.timeout",
            (_, Some(CallFailureReason::AuthorityUnavailable)) => {
                "call_ui.failure.authority_unavailable"
            }
            (_, Some(CallFailureReason::AuthorityRefused)) => "call_ui.failure.authority_refused",
            (_, Some(CallFailureReason::RelayUnavailable)) => "call_ui.failure.relay_unavailable",
            (_, Some(CallFailureReason::MediaLeaseExpired)) => {
                "call_ui.failure.media_lease_expired"
            }
            (_, Some(CallFailureReason::DaemonRestarted)) => "call_ui.failure.daemon_restarted",
            (_, Some(CallFailureReason::SignalingUnavailable)) => {
                "call_ui.failure.signaling_unavailable"
            }
            _ => "call_ui.failed_help",
        };
        let is_error = is_call_failure_outcome(call.state);
        let bg = if is_error { cx.theme().danger.opacity(0.08) } else { cx.theme().secondary };
        let icon_color = if is_error { cx.theme().danger } else { cx.theme().muted_foreground };
        let role = if is_error { Role::Alert } else { Role::Status };
        let again_reason = call_blocked(store, &call.context_id);
        let sink = self.sink.scoped(ramflux_desktop_core::Scope::Context(call.context_id.clone()));
        let id = call.id.clone();
        let video_again = call.video_negotiated;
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
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.dismissed = Some(id.clone());
                        cx.notify();
                    })),
            )
            .into_any_element()
    }
}

impl Render for CallBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let handle = self.store.read(cx);
        let store = handle.store();
        let Some(call) = selectors::current_call(store).cloned() else {
            let failed = failed_call(store)
                .filter(|call| self.dismissed.as_ref() != Some(&call.id))
                .cloned();
            return match failed {
                Some(call) => self.failure_notice(&call, cx),
                None => div().id("call-bar").into_any_element(),
            };
        };
        let audio = handle.call_audio().filter(|a| a.call_id == call.id);
        let name = peer_name(store, &call);
        let peer_avatar = store.contact_avatar_path(&call.peer).map(str::to_owned);
        let palette = ramflux_desktop_navigation::palette(cx);
        // The session clock: scenario time on the mock source (deterministic
        // captures and tests), the live clock otherwise.
        let now = handle.session().map_or_else(wall_clock_now, |session| session.now());
        let status = call_status(&call, now);
        let muted = audio.as_ref().is_some_and(|a| a.muted);
        let ringing = call.state == CallState::OutgoingRinging;
        let blocked = audio.as_ref().and_then(|a| a.live).is_some_and(|l| l.microphone_blocked);
        let camera_blocked = call.video_negotiated
            && call.state == CallState::Active
            && audio.as_ref().is_some_and(|a| a.camera_blocked);
        let error = audio.as_ref().and_then(|a| a.error.clone());
        let signal = audio.as_ref().and_then(quality);
        let headset_hint = audio.as_ref().is_some_and(|a| a.live.is_some()) && !blocked;
        let hang_up = self.sink.clone();
        let video_toggle_sink = self.sink.clone();
        let call_id = call.id.clone();
        let video_call_id = call.id.clone();
        let store_entity = self.store.clone();
        let video_offered = call.video_offered;
        let video_negotiated = call.video_negotiated;
        let local_video = call.local_video_enabled;
        let peer_video = call.peer_video_enabled;
        let video_transport_offered = store.offers_call_video_transport();
        let video_unsupported = i18n::unsupported(store, methods::CALL_SET_VIDEO)
            .or_else(|| (!video_transport_offered).then(|| tr("backend.gap.call_video_transport")));
        let video_toggle_disabled = call.state != CallState::Active || video_unsupported.is_some();
        let warn = |id: &'static str,
                    text: SharedString,
                    action: Option<gpui_kit::AnyElement>,
                    cx: &App| {
            h_flex()
                .id(id)
                .gap(space(2.))
                .px(space(4.))
                .py(space(1.))
                .text_size(text_secondary())
                .bg(cx.theme().warning.opacity(0.12))
                .child(Icon::new(IconName::TriangleAlert).small().text_color(cx.theme().warning))
                .child(div().flex_1().min_w_0().child(text))
                .children(action)
                .test_support()
        };
        let row = h_flex()
            .w_full()
            .gap(space(3.))
            .px(space(4.))
            .py(space(2.))
            .items_center()
            .child(crate::avatar::avatar_sized_with_image(
                ramflux_desktop_navigation::row::initial(&name),
                ramflux_desktop_navigation::generated::catalog::AvatarKind::Person,
                peer_avatar.as_deref(),
                28.0,
                palette,
            ))
            .child(Icon::new(IconName::PhoneCall).small().text_color(cx.theme().success))
            .child(
                div()
                    .id("call-bar-name")
                    .font_semibold()
                    .truncate()
                    .child(name.clone())
                    .test_support(),
            )
            .when(ringing, |row| {
                row.child(
                    div()
                        .text_size(text_caption())
                        .text_color(cx.theme().muted_foreground)
                        .child(tr("call_ui.waiting")),
                )
            })
            .child(
                div()
                    .id("call-bar-status")
                    .aria_label(status.clone())
                    .text_size(text_secondary())
                    .text_color(cx.theme().muted_foreground)
                    .child(status)
                    .test_support(),
            )
            .when_some(signal, |row, (icon, key)| {
                row.child(
                    h_flex()
                        .id("call-bar-quality")
                        .aria_label(tr(key))
                        .gap(space(1.))
                        .text_size(text_caption())
                        .text_color(cx.theme().muted_foreground)
                        .child(Icon::new(icon).xsmall())
                        .child(tr(key))
                        .test_support(),
                )
            })
            .child(div().flex_1())
            .when(headset_hint, |row| {
                row.child(
                    div()
                        .text_size(text_caption())
                        .text_color(cx.theme().muted_foreground)
                        .child(tr("call.headset")),
                )
            })
            .child(
                Button::new("call-mute")
                    .small()
                    .design_secondary(cx)
                    .selected(muted)
                    .icon(if muted { IconName::MicOff } else { IconName::Mic })
                    .design_label(tr(if muted { "call.unmute" } else { "call.mute" }))
                    .on_click(move |_, _, cx| {
                        store_entity.update(cx, |store, cx| store.set_call_muted(!muted, cx));
                    }),
            )
            .when(video_offered, |row| {
                row.child(
                    Button::new("call-video-toggle")
                        .small()
                        .design_secondary(cx)
                        .selected(local_video)
                        .icon(if local_video { IconName::Video } else { IconName::VideoOff })
                        .design_label(tr(if local_video {
                            "call.video.off"
                        } else {
                            "call.video.on"
                        }))
                        .disabled(video_toggle_disabled)
                        .when_some(video_unsupported.clone(), |button, reason| {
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
                Button::new("call-hang-up")
                    .small()
                    .design_danger(cx)
                    .icon(IconName::PhoneOff)
                    .design_label(tr(if ringing { "call.cancel" } else { "call.hang_up" }))
                    .on_click(move |_, window, cx| {
                        hang_up.emit(
                            UiEventKind::CallHangUpPressed { call_id: call_id.clone() },
                            window,
                            cx,
                        );
                    }),
            );
        let warning = if blocked {
            let open = cfg!(target_os = "macos").then(|| {
                Button::new("call-open-settings")
                    .small()
                    .design_secondary(cx)
                    .design_label(tr("call.microphone.open_settings"))
                    .on_click(|_, _, cx| cx.open_url(MICROPHONE_SETTINGS))
                    .into_any_element()
            });
            Some(
                warn("call-bar-warning", tr("call.microphone.blocked"), open, cx)
                    .into_any_element(),
            )
        } else {
            error.map(|reason| {
                let reason = audio_reason(&reason);
                warn(
                    "call-bar-warning",
                    tr_args("call.audio.failed", &[("reason", &reason)]),
                    None,
                    cx,
                )
                .into_any_element()
            })
        };
        let camera_warning = camera_blocked.then(|| {
            let open = cfg!(target_os = "macos").then(|| {
                Button::new("call-open-camera-settings")
                    .small()
                    .design_secondary(cx)
                    .design_label(tr("call.camera.open_settings"))
                    .on_click(|_, _, cx| cx.open_url(CAMERA_SETTINGS))
                    .into_any_element()
            });
            warn("call-bar-camera-warning", tr("call.camera.blocked"), open, cx).into_any_element()
        });
        let video_stage = (video_negotiated && call.state == CallState::Active).then(|| {
            let remote_surface = if peer_video {
                v_flex()
                    .id("call-remote-video")
                    .flex_1()
                    .min_h(gpui_kit::px(140.0))
                    .items_center()
                    .justify_center()
                    .gap(space(2.))
                    .rounded(cx.theme().radius)
                    .bg(cx.theme().secondary)
                    .child(Icon::new(IconName::Video).text_color(cx.theme().success))
                    .child(div().text_size(text_secondary()).font_semibold().child(name.clone()))
                    .child(
                        div()
                            .text_size(text_caption())
                            .text_color(cx.theme().muted_foreground)
                            .child(tr("call.video.peer_on")),
                    )
                    .test_support()
                    .into_any_element()
            } else {
                v_flex()
                    .id("call-remote-avatar-fallback")
                    .flex_1()
                    .min_h(gpui_kit::px(140.0))
                    .items_center()
                    .justify_center()
                    .gap(space(2.))
                    .rounded(cx.theme().radius)
                    .bg(cx.theme().secondary)
                    .child(crate::avatar::avatar_sized_with_image(
                        ramflux_desktop_navigation::row::initial(&name),
                        ramflux_desktop_navigation::generated::catalog::AvatarKind::Person,
                        peer_avatar.as_deref(),
                        48.0,
                        palette,
                    ))
                    .child(
                        div()
                            .text_size(text_caption())
                            .text_color(cx.theme().muted_foreground)
                            .child(tr("call.video.peer_off")),
                    )
                    .test_support()
                    .into_any_element()
            };
            let local_pip = local_video.then(|| {
                v_flex()
                    .id("call-local-preview")
                    .w(gpui_kit::px(120.0))
                    .h(gpui_kit::px(80.0))
                    .items_center()
                    .justify_center()
                    .gap(space(1.))
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().popover)
                    .child(Icon::new(IconName::Video).small().text_color(cx.theme().success))
                    .child(div().text_size(text_caption()).child(tr("call.video.local_preview")))
                    .test_support()
            });
            h_flex()
                .id("call-video-stage")
                .w_full()
                .gap(space(3.))
                .px(space(4.))
                .pb(space(3.))
                .items_end()
                .child(remote_surface)
                .children(local_pip)
                .test_support()
                .into_any_element()
        });
        let video_notice = ((video_offered || video_negotiated)
            && call.state == CallState::Active
            && !video_transport_offered)
            .then(|| {
                h_flex()
                    .id("call-video-unavailable")
                    .gap(space(2.))
                    .px(space(4.))
                    .py(space(1.))
                    .text_size(text_secondary())
                    .bg(cx.theme().warning.opacity(0.12))
                    .child(Icon::new(IconName::VideoOff).small().text_color(cx.theme().warning))
                    .child(div().flex_1().min_w_0().child(tr("backend.gap.call_video_transport")))
                    .test_support()
                    .into_any_element()
            });
        v_flex()
            .id("call-bar")
            .role(Role::Region)
            .aria_label(tr_args("call.bar.a11y", &[("name", &name)]))
            .w_full()
            .bg(cx.theme().success.opacity(0.08))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(row)
            .children(video_stage)
            .children(video_notice)
            .children(camera_warning)
            .children(warning)
            .test_support()
            .into_any_element()
    }
}
