// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Voice calls in the production window, on a fake daemon with the CALL-01
//! call API and stand-in audio (no devices): the call button of a direct
//! conversation places a call; the in-call bar shows calling, connecting
//! and the call's quality once the media engine runs with the daemon's
//! media session; Mute reaches the audio; a blocked microphone is
//! explained; Hang up ends the call and stops the audio; an incoming call
//! rings (the ring tone plays), shows its card, and is answered or
//! declined there; a call nobody answers becomes a missed call with Call
//! back; and without the call API the call button is disabled.

mod common;
mod sdk_fake;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use common::*;
use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use ramflux_desktop_core::{
    CallEndReason, CallId, CallOutcome, CallState, CallTransport, ContextId, SyncMode, selectors,
};
use ramflux_desktop_ui::app::{CallAudio, CallQuality, LiveCall, LiveStatus};
use ramflux_desktop_ui::i18n::tr_args;
use ramflux_desktop_ui::moments::call::duration_text;
use ramflux_desktop_ui::route::Page;
use ramflux_desktop_ui::shell::SourceChoice;
use ramflux_desktop_ui::workspace::{PipCorner, VideoRotation};

const ACCOUNT: &str = "acct-main";
const DM: &str = "dm-ana";

/// What the stand-in audio saw and reports.
#[derive(Default)]
struct Audio {
    started: Vec<CallId>,
    running: bool,
    muted: bool,
    status: Option<LiveStatus>,
    rings: usize,
    ringing: bool,
}

#[derive(Clone, Default)]
struct FakeAudio(Rc<RefCell<Audio>>);

struct FakeLive(Rc<RefCell<Audio>>);

impl LiveCall for FakeLive {
    fn set_muted(&mut self, muted: bool) {
        self.0.borrow_mut().muted = muted;
    }

    fn status(&self) -> LiveStatus {
        self.0
            .borrow()
            .status
            .unwrap_or(LiveStatus { quality: CallQuality::Good, microphone_blocked: false })
    }
}

impl Drop for FakeLive {
    fn drop(&mut self) {
        self.0.borrow_mut().running = false;
    }
}

struct Ring(Rc<RefCell<Audio>>);

impl Drop for Ring {
    fn drop(&mut self) {
        self.0.borrow_mut().ringing = false;
    }
}

impl CallAudio for FakeAudio {
    fn start(&self, transport: CallTransport) -> Result<Box<dyn LiveCall>, String> {
        let mut audio = self.0.borrow_mut();
        audio.started.push(transport.call_id.clone());
        audio.running = true;
        Ok(Box::new(FakeLive(self.0.clone())))
    }

    fn ring(&self) -> Option<Box<dyn std::any::Any>> {
        let mut audio = self.0.borrow_mut();
        audio.rings += 1;
        audio.ringing = true;
        Some(Box::new(Ring(self.0.clone())))
    }
}

struct World {
    fake: std::sync::Arc<ramflux_desktop_test::fake_bus::FakeBus>,
    calls: std::sync::Arc<ramflux_desktop_test::fake_calls::FakeCalls>,
    handle: gpui_kit::WindowHandle<gpui_kit::base::Root>,
    shell: gpui_kit::Entity<ramflux_desktop_ui::Shell>,
    audio: FakeAudio,
}

fn open_calls(cx: &mut TestAppContext, name: &str, call_api: bool) -> World {
    open_calls_opts(cx, name, call_api, false, &[])
}

/// As [`open_calls`], with an identity change of `changed` waiting.
fn open_calls_with(cx: &mut TestAppContext, name: &str, call_api: bool, changed: &[&str]) -> World {
    open_calls_opts(cx, name, call_api, false, changed)
}

fn open_calls_opts(
    cx: &mut TestAppContext,
    name: &str,
    call_api: bool,
    call_video_transport: bool,
    changed: &[&str],
) -> World {
    let (fake, state, path) = sdk_fake::start(name);
    {
        let mut guard = state.lock().expect("state");
        guard.changed.extend(changed.iter().map(|s| (*s).to_owned()));
        guard.call_video_transport = call_video_transport;
    }
    fake.enable_stream();
    let fake = std::sync::Arc::new(fake);
    let calls = state.lock().expect("state").calls.clone();
    let bus = std::sync::Arc::downgrade(&fake);
    calls.set_publisher(Box::new(move |account, topic, body| {
        if let Some(bus) = bus.upgrade() {
            bus.publish(account, topic, body);
        }
    }));
    let mut options = sdk_fake::options(&path);
    if let SourceChoice::Rfd(config) = &mut options.source {
        config.call_api = call_api;
    }
    let (handle, shell) = open_sized(cx, options, 900.);
    let audio = FakeAudio::default();
    let installed = audio.clone();
    store_handle(cx, &shell).update(cx, |store, _| store.set_call_audio(Rc::new(installed)));
    wait(cx, "workspace", |cx| page(cx, &shell) == Page::Workspace);
    wait(cx, "the stream", |cx| {
        with_store(cx, &shell, |s| s.sync_status().is_some_and(|x| x.mode == SyncMode::Stream))
    });
    show_context(cx, handle, &shell, DM);
    World { fake, calls, handle, shell, audio }
}

fn call_state(cx: &mut TestAppContext, world: &World, id: &CallId) -> Option<CallState> {
    with_store(cx, &world.shell, |s| s.call(id).map(|c| c.state))
}

/// Local bus voice transport: answering an incoming call transitions to
/// active, starts live audio, supports muting, and tears down cleanly on hangup.
#[gpui_kit::test]
fn answering_a_call_starts_live_audio_and_hangup_tears_down(cx: &mut TestAppContext) {
    let world = open_calls(cx, "ui-call-transport", true);
    let disabled =
        in_window(cx, world.handle, |window, _| window.find("conversation-call").disabled());
    assert_ne!(disabled, Some(true), "call button is enabled when call API is available");

    let id = CallId::new(world.calls.incoming(ACCOUNT, DM));
    wait(cx, "ringing", |cx| call_state(cx, &world, &id) == Some(CallState::IncomingRinging));
    advance(cx, 100);
    assert!(exists(cx, world.handle, "incoming-call"));
    click(cx, world.handle, "incoming-answer");
    wait(cx, "active", |cx| call_state(cx, &world, &id) == Some(CallState::Active));
    wait(cx, "audio running", |_| world.audio.0.borrow().running);
    assert_eq!(world.audio.0.borrow().started, vec![id.clone()]);

    click(cx, world.handle, "call-mute");
    advance(cx, 100);
    assert!(world.audio.0.borrow().muted);

    click(cx, world.handle, "call-hang-up");
    wait(cx, "ended", |cx| {
        call_state(cx, &world, &id) == Some(CallState::Ended(CallEndReason::Completed))
    });
    advance(cx, 100);
    assert!(!world.audio.0.borrow().running, "audio stops cleanly on hangup");
}

#[gpui_kit::test]
fn a_declined_or_unanswered_call_leaves_its_record(cx: &mut TestAppContext) {
    let world = open_calls(cx, "ui-call-decline", true);
    let declined = CallId::new(world.calls.incoming(ACCOUNT, DM));
    wait(cx, "ringing", |cx| call_state(cx, &world, &declined) == Some(CallState::IncomingRinging));
    advance(cx, 100);
    click(cx, world.handle, "incoming-decline");
    wait(cx, "declined", |cx| {
        call_state(cx, &world, &declined) == Some(CallState::Ended(CallEndReason::Declined))
    });
    advance(cx, 100);
    assert!(!exists(cx, world.handle, "incoming-call-name"));
    assert!(!world.audio.0.borrow().ringing);
    assert!(world.audio.0.borrow().started.is_empty(), "no audio for a declined call");

    world.calls.advance(Duration::from_secs(60));
    let missed = CallId::new(world.calls.incoming(ACCOUNT, DM));
    wait(cx, "ringing", |cx| call_state(cx, &world, &missed) == Some(CallState::IncomingRinging));
    world.calls.advance(Duration::from_secs(45));
    wait(cx, "missed", |cx| {
        call_state(cx, &world, &missed) == Some(CallState::Ended(CallEndReason::Missed))
    });
    let outcome = with_store(cx, &world.shell, |s| s.call(&missed).and_then(|c| c.outcome()));
    assert_eq!(outcome, Some(CallOutcome::Missed));
    advance(cx, 100);
    let records: Vec<String> =
        rows(cx, &world.shell).into_iter().filter(|r| r.starts_with("call:")).collect();
    assert_eq!(records.len(), 2);
    assert_eq!(world.audio.0.borrow().rings, 2);
    assert!(exists_in(cx, world.handle, &format!("moment-call:{missed}"), "call-back"));
    assert!(with_store(cx, &world.shell, |s| !selectors::call_under_way(s)));
    let context = with_store(cx, &world.shell, |s| s.call(&missed).map(|c| c.context_id.clone()));
    assert_eq!(context, Some(ContextId::new(DM)));
}

#[gpui_kit::test]
fn without_the_call_api_the_call_button_is_disabled(cx: &mut TestAppContext) {
    let world = open_calls(cx, "ui-call-off", false);
    let disabled =
        in_window(cx, world.handle, |window, _| window.find("conversation-call").disabled());
    assert_eq!(disabled, Some(true));
    click(cx, world.handle, "conversation-call");
    advance(cx, 300);
    assert!(world.fake.seen().iter().all(|s| s.method != "call.invite"));
    assert!(with_store(cx, &world.shell, |s| s.calls().next().is_none()));
}

#[gpui_kit::test]
fn a_call_to_a_changed_contact_opens_the_identity_sheet_and_places_nothing(
    cx: &mut TestAppContext,
) {
    let world = open_calls_with(cx, "ui-call-changed", true, &["principal-ana"]);
    let invites =
        |world: &World| world.fake.seen().into_iter().filter(|s| s.method == "call.invite").count();
    // The banner stays, in the header, with Review and no dismiss.
    wait(cx, "the banner", |cx| exists(cx, world.handle, "identity-banner-principal-ana"));
    let banner = in_window(cx, world.handle, |window, _| {
        window.find("identity-banner-principal-ana").label().map(str::to_owned)
    });
    let text = tr_args("identity.changed.banner", &[("name", "principal-ana")]);
    assert_eq!(banner.as_deref(), Some(text.as_ref()));
    let disabled =
        in_window(cx, world.handle, |window, _| window.find("conversation-call").disabled());
    assert_ne!(disabled, Some(true), "a changed identity does not disable Call");
    click(cx, world.handle, "conversation-call");
    advance(cx, 100);
    assert!(
        exists(cx, world.handle, "identity-sheet-text"),
        "Call opens the identity change sheet"
    );
    assert_eq!(invites(&world), 0, "no call is placed");
    // The change is not known yet (status only): nothing can be accepted.
    let accept =
        in_window(cx, world.handle, |window, _| window.find("identity-sheet-accept").disabled());
    assert_eq!(accept, Some(true));
    click(cx, world.handle, "identity-sheet-later");
    assert!(!exists(cx, world.handle, "identity-sheet-text"));
    assert!(
        !world.fake.seen().iter().any(|s| s.method == "contact.trust.accept_change"),
        "closing accepts nothing"
    );
}

#[gpui_kit::test]
fn video_call_button_is_disabled_without_video_transport_capability(cx: &mut TestAppContext) {
    let world = open_calls_opts(cx, "ui-video-cap-off", true, false, &[]);
    let voice_disabled =
        in_window(cx, world.handle, |window, _| window.find("conversation-call").disabled());
    let video_disabled =
        in_window(cx, world.handle, |window, _| window.find("conversation-video-call").disabled());
    assert_ne!(voice_disabled, Some(true), "voice call stays enabled without video transport");
    assert_eq!(
        video_disabled,
        Some(true),
        "video call button must be disabled when daemon lacks call_video_transport"
    );
}

#[gpui_kit::test]
fn video_call_header_button_incoming_options_and_iron_camera_rule(cx: &mut TestAppContext) {
    let world = open_calls_opts(cx, "ui-video-call", true, true, &[]);
    // DM header offers Video call alongside Call.
    assert!(exists(cx, world.handle, "conversation-call"));
    assert!(exists(cx, world.handle, "conversation-video-call"));

    // Clicking Video call sends call.invite with video: true.
    click(cx, world.handle, "conversation-video-call");
    wait(cx, "video outgoing", |cx| {
        with_store(cx, &world.shell, |s| {
            s.calls().any(|c| c.state == CallState::OutgoingRinging && c.video_negotiated)
        })
    });
    let invite = world
        .fake
        .seen()
        .into_iter()
        .find(|s| s.method == "call.invite")
        .expect("call.invite sent");
    assert_eq!(invite.body["video"], true);
    let out_id = with_store(cx, &world.shell, |s| s.calls().next().unwrap().id.clone());
    // Cancel outgoing call so we can test incoming video call flow.
    click(cx, world.handle, "call-hang-up");
    wait(cx, "cancelled", |cx| {
        call_state(cx, &world, &out_id) == Some(CallState::Ended(CallEndReason::Cancelled))
    });

    // Incoming video call offers Accept with video + Accept audio only + Decline.
    let incoming = CallId::new(world.calls.incoming_video(ACCOUNT, DM, true));
    wait(cx, "incoming video ringing", |cx| {
        call_state(cx, &world, &incoming) == Some(CallState::IncomingRinging)
    });
    advance(cx, 100);
    assert!(exists(cx, world.handle, "incoming-decline"));
    assert!(exists(cx, world.handle, "incoming-answer"));
    assert!(exists(cx, world.handle, "incoming-answer-video"));

    // Accept audio only: peer_video_enabled is true, local_video_enabled MUST stay false
    // (iron camera security rule: peer video NEVER activates local camera!).
    click(cx, world.handle, "incoming-answer");
    wait(cx, "active audio-only answer", |cx| {
        call_state(cx, &world, &incoming) == Some(CallState::Active)
    });
    advance(cx, 100);
    assert!(
        exists(cx, world.handle, "call-remote-video"),
        "peer video surface shown when peer_video_enabled is true"
    );
    assert!(
        !exists(cx, world.handle, "call-local-preview"),
        "local camera preview MUST NOT appear when peer_video_enabled is true and local did not opt in"
    );
    assert!(exists(cx, world.handle, "call-video-toggle"));

    // Peer turns camera off -> seamless avatar fallback.
    world.calls.set_peer_video(incoming.as_str(), false);
    wait(cx, "peer video off", |cx| {
        with_store(cx, &world.shell, |s| s.call(&incoming).is_some_and(|c| !c.peer_video_enabled))
    });
    advance(cx, 100);
    assert!(exists(cx, world.handle, "call-remote-avatar-fallback"));
    assert!(!exists(cx, world.handle, "call-local-preview"));

    // Hang up cleanly.
    click(cx, world.handle, "call-hang-up");
    wait(cx, "ended", |cx| {
        call_state(cx, &world, &incoming) == Some(CallState::Ended(CallEndReason::Completed))
    });

    // Second incoming video call: Accept with video explicitly opts in -> local preview appears.
    world.calls.advance(Duration::from_secs(5));
    let incoming_vid = CallId::new(world.calls.incoming_video(ACCOUNT, DM, true));
    wait(cx, "second incoming video", |cx| {
        call_state(cx, &world, &incoming_vid) == Some(CallState::IncomingRinging)
    });
    advance(cx, 100);
    click(cx, world.handle, "incoming-answer-video");
    wait(cx, "active with local video", |cx| {
        with_store(cx, &world.shell, |s| {
            s.call(&incoming_vid)
                .is_some_and(|c| c.state == CallState::Active && c.local_video_enabled)
        })
    });
    advance(cx, 100);
    assert!(exists(cx, world.handle, "call-remote-video"));
    assert!(exists(cx, world.handle, "call-local-preview"));
}

#[gpui_kit::test]
fn account_switch_tears_down_video_and_disables_local_camera(cx: &mut TestAppContext) {
    use ramflux_desktop_core::{
        Call, CallDirection, Capabilities, DomainEvent, ParticipantId, Timestamp, methods,
    };

    let _locale = locale_guard();
    let (handle, shell) = open(cx, "s09_multi_account_day");
    advance(cx, 500);
    let store = store_handle(cx, &shell);
    let (first, second, context_id, peer_id, me_id) = cx.update(|cx| {
        let h = store.read(cx);
        let first = h.active_account().cloned().expect("active account");
        let second = h.accounts().find(|id| *id != &first).cloned().expect("second account in s09");
        let ctx = h
            .store()
            .contexts()
            .find(|c| c.kind == ramflux_desktop_core::ContextKind::Direct)
            .expect("direct context")
            .clone();
        let me = selectors::self_participant(h.store()).expect("self participant");
        let peer = ctx
            .participants
            .iter()
            .find(|p| **p != me)
            .cloned()
            .unwrap_or_else(|| ParticipantId::new("p-peer"));
        (first, second, ctx.id, peer, me)
    });

    // Enable video transport capability and inject an active video call with local camera on.
    let call_id = CallId::new("call-switch-vid");
    let call = Call {
        id: call_id.clone(),
        context_id,
        peer: peer_id,
        caller: me_id,
        direction: CallDirection::Outgoing,
        state: CallState::Active,
        version: 1,
        started_at: Timestamp(1_000),
        answered_at: Some(Timestamp(2_000)),
        ended_at: None,
        failure_reason: None,
        video_offered: true,
        video_negotiated: true,
        local_video_enabled: true,
        peer_video_enabled: true,
        local_receive_enabled: true,
        peer_receive_enabled: true,
        local_revision: 1,
        peer_revision: 1,
        max_rung: 3,
        order: None,
    };
    cx.update(|cx| {
        store.update(cx, |h, _| {
            let mock = h.mock_mut().expect("mock source");
            mock.inject(
                0,
                DomainEvent::CapabilitiesUpdated(Capabilities {
                    call_video_transport: true,
                    ..Capabilities::default()
                }),
            );
            mock.inject(0, DomainEvent::CallUpserted(call));
        });
    });
    advance(cx, 100);
    assert!(exists(cx, handle, "call-local-preview"));

    // Switching to the second account must dispatch call.set_video(enabled: false)
    // on the backgrounded account.
    cx.update(|cx| store.update(cx, |h, cx| h.set_active_account(&second, cx)));
    advance(cx, 100);

    // Switch back to inspect the first account's recorded effects.
    cx.update(|cx| store.update(cx, |h, cx| h.set_active_account(&first, cx)));
    let disabled_sent = cx.update(|cx| {
        store.read(cx).session().expect("first session").effects().any(|(method, body)| {
            method == methods::CALL_SET_VIDEO
                && body["call_id"] == call_id.as_str()
                && body["enabled"] == false
        })
    });
    assert!(
        disabled_sent,
        "switching accounts must disable local camera via call.set_video(enabled: false)"
    );
}

#[gpui_kit::test]
fn expected_call_outcomes_use_neutral_status_and_camera_blocked_exposes_deep_link(
    cx: &mut TestAppContext,
) {
    use ramflux_desktop_core::{
        Call, CallDirection, CallFailureReason, Capabilities, DomainEvent, ParticipantId, Timestamp,
    };
    use ramflux_desktop_ui::workspace::{
        CAMERA_SETTINGS, MICROPHONE_SETTINGS, is_call_failure_outcome,
    };

    assert_eq!(
        MICROPHONE_SETTINGS,
        "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone"
    );
    assert_eq!(
        CAMERA_SETTINGS,
        "x-apple.systempreferences:com.apple.preference.security?Privacy_Camera"
    );
    assert!(!is_call_failure_outcome(CallState::Ended(CallEndReason::Busy)));
    assert!(!is_call_failure_outcome(CallState::Ended(CallEndReason::Declined)));
    assert!(!is_call_failure_outcome(CallState::Ended(CallEndReason::Timeout)));
    assert!(!is_call_failure_outcome(CallState::Ended(CallEndReason::Cancelled)));
    assert!(is_call_failure_outcome(CallState::Ended(CallEndReason::Failed)));

    let (handle, shell) = open(cx, "s02_daily");
    advance(cx, 3_000);
    let store = store_handle(cx, &shell);
    let (context_id, peer_id, me_id) = cx.update(|cx| {
        let h = store.read(cx);
        let ctx = h
            .store()
            .contexts()
            .find(|c| c.kind == ramflux_desktop_core::ContextKind::Direct)
            .expect("direct context")
            .clone();
        let me = selectors::self_participant(h.store()).expect("self participant");
        let peer = ctx
            .participants
            .iter()
            .find(|p| **p != me)
            .cloned()
            .unwrap_or_else(|| ParticipantId::new("p-peer"));
        (ctx.id, peer, me)
    });

    // Busy outgoing call renders with neutral Role::Status (not Role::Alert).
    let busy_call = Call {
        id: CallId::new("call-busy-neutral"),
        context_id: context_id.clone(),
        peer: peer_id.clone(),
        caller: me_id.clone(),
        direction: CallDirection::Outgoing,
        state: CallState::Ended(CallEndReason::Busy),
        version: 1,
        started_at: Timestamp(1_000),
        answered_at: None,
        ended_at: Some(Timestamp(2_000)),
        failure_reason: None,
        video_offered: false,
        video_negotiated: false,
        local_video_enabled: false,
        peer_video_enabled: false,
        local_receive_enabled: false,
        peer_receive_enabled: false,
        local_revision: 0,
        peer_revision: 0,
        max_rung: 0,
        order: None,
    };
    cx.update(|cx| {
        store.update(cx, |h, _| {
            h.mock_mut().expect("mock source").inject(0, DomainEvent::CallUpserted(busy_call));
        });
    });
    advance(cx, 100);
    let busy_role = in_window(cx, handle, |window, _| window.find("call-failed").role());
    assert_eq!(busy_role, Some(gpui_kit::Role::Status), "busy outcome should use neutral status");

    // Hard failure renders with Role::Alert.
    let failed_call = Call {
        id: CallId::new("call-failed-alert"),
        context_id: context_id.clone(),
        peer: peer_id.clone(),
        caller: me_id.clone(),
        direction: CallDirection::Outgoing,
        state: CallState::Ended(CallEndReason::Failed),
        version: 1,
        started_at: Timestamp(3_000),
        answered_at: None,
        ended_at: Some(Timestamp(4_000)),
        failure_reason: Some(CallFailureReason::RelayUnavailable),
        video_offered: false,
        video_negotiated: false,
        local_video_enabled: false,
        peer_video_enabled: false,
        local_receive_enabled: false,
        peer_receive_enabled: false,
        local_revision: 0,
        peer_revision: 0,
        max_rung: 0,
        order: None,
    };
    cx.update(|cx| {
        store.update(cx, |h, _| {
            h.mock_mut().expect("mock source").inject(0, DomainEvent::CallUpserted(failed_call));
        });
    });
    advance(cx, 100);
    let failed_role = in_window(cx, handle, |window, _| window.find("call-failed").role());
    assert_eq!(failed_role, Some(gpui_kit::Role::Alert), "actual call failure should use alert");

    // Active video call with camera access denied shows camera guidance (+ macOS deep-link button).
    let active_video = Call {
        id: CallId::new("call-active-cam-blocked"),
        context_id,
        peer: peer_id,
        caller: me_id,
        direction: CallDirection::Outgoing,
        state: CallState::Active,
        version: 1,
        started_at: Timestamp(5_000),
        answered_at: Some(Timestamp(6_000)),
        ended_at: None,
        failure_reason: None,
        video_offered: true,
        video_negotiated: true,
        local_video_enabled: true,
        peer_video_enabled: false,
        local_receive_enabled: true,
        peer_receive_enabled: true,
        local_revision: 1,
        peer_revision: 0,
        max_rung: 3,
        order: None,
    };
    cx.update(|cx| {
        store.update(cx, |h, _| {
            let mock = h.mock_mut().expect("mock source");
            mock.inject(
                0,
                DomainEvent::CapabilitiesUpdated(Capabilities {
                    call_video_transport: true,
                    ..Capabilities::default()
                }),
            );
            mock.inject(0, DomainEvent::CallUpserted(active_video));
        });
    });
    advance(cx, 100);
    cx.update(|cx| store.update(cx, |h, cx| h.set_call_camera_blocked(true, cx)));
    advance(cx, 100);
    assert!(exists(cx, handle, "call-bar-camera-warning"));
    if cfg!(target_os = "macos") {
        assert!(exists(cx, handle, "call-open-camera-settings"));
    }
}

#[gpui_kit::test]
fn unlocked_background_account_rings_while_another_account_is_active(cx: &mut TestAppContext) {
    use ramflux_desktop_core::{Call, CallDirection, DomainEvent, ParticipantId, Timestamp};

    let _locale = locale_guard();
    let (handle, shell) = open(cx, "s09_multi_account_day");
    let audio = FakeAudio::default();
    let installed = audio.clone();
    let store = store_handle(cx, &shell);
    store.update(cx, |h, _| h.set_call_audio(Rc::new(installed)));
    advance(cx, 500);

    let (first, second, context_id, peer_id) = cx.update(|cx| {
        let h = store.read(cx);
        let first = h.active_account().cloned().expect("active account");
        let second = h.accounts().find(|id| *id != &first).cloned().expect("second account in s09");
        let ctx = h
            .store()
            .contexts()
            .find(|c| c.kind == ramflux_desktop_core::ContextKind::Direct)
            .expect("direct context on first account")
            .clone();
        let me = selectors::self_participant(h.store()).expect("self participant");
        let peer = ctx
            .participants
            .iter()
            .find(|p| **p != me)
            .cloned()
            .unwrap_or_else(|| ParticipantId::new("p-peer"));
        (first, second, ctx.id, peer)
    });

    let ringing_call = Call {
        id: CallId::new("call-bg-ring"),
        context_id,
        peer: peer_id.clone(),
        caller: peer_id,
        direction: CallDirection::Incoming,
        state: CallState::IncomingRinging,
        version: 1,
        started_at: Timestamp(5_000),
        answered_at: None,
        ended_at: None,
        failure_reason: None,
        video_offered: false,
        video_negotiated: false,
        local_video_enabled: false,
        peer_video_enabled: false,
        local_receive_enabled: false,
        peer_receive_enabled: false,
        local_revision: 0,
        peer_revision: 0,
        max_rung: 0,
        order: None,
    };
    // Switch active account to `second`, keeping `first` open as an unlocked background session.
    cx.update(|cx| store.update(cx, |h, cx| h.set_active_account(&second, cx)));
    advance(cx, 100);
    assert!(!audio.0.borrow().ringing);

    // Inject an incoming ringing call into `first` while `second` stays the active account.
    cx.update(|cx| {
        store.update(cx, |h, cx| {
            h.set_active_account(&first, cx);
            h.mock_mut().expect("mock source").inject(0, DomainEvent::CallUpserted(ringing_call));
            h.set_active_account(&second, cx);
        });
    });
    advance(cx, 100);
    assert!(
        audio.0.borrow().ringing,
        "unlocked background account with IncomingRinging call must ring while another account is active"
    );
    // The IncomingCall card must also surface for the background unlocked account (no ghost ringing),
    // naming the background account and switching to it when the user clicks Decline.
    assert!(
        exists(cx, handle, "incoming-call"),
        "incoming call card visible for background account"
    );
    assert!(
        exists(cx, handle, "incoming-call-account"),
        "background account label shown on incoming call card"
    );
    click(cx, handle, "incoming-decline");
    advance(cx, 100);
    let active_after = cx.update(|cx| store.read(cx).active_account().cloned());
    assert_eq!(
        active_after.as_ref(),
        Some(&first),
        "declining a background account call switches active account to that account"
    );
}

fn synthetic_video_frame(r: u8, g: u8, b: u8) -> std::sync::Arc<gpui_kit::RenderImage> {
    let mut rgba = image::RgbaImage::new(4, 4);
    for pixel in rgba.pixels_mut() {
        *pixel = image::Rgba([r, g, b, 255]);
    }
    std::sync::Arc::new(gpui_kit::RenderImage::new([image::Frame::new(rgba)]))
}

#[gpui_kit::test]
fn expanded_stage_minimizes_to_emerald_bar_and_keyboard_shortcuts_work(cx: &mut TestAppContext) {
    let world = open_calls_opts(cx, "ui-stage-minimize-shortcuts", true, true, &[]);
    let call_ui = cx.update(|cx| world.shell.read(cx).workspace().read(cx).call_ui().clone());

    let id = CallId::new(world.calls.incoming(ACCOUNT, DM));
    wait(cx, "ringing", |cx| call_state(cx, &world, &id) == Some(CallState::IncomingRinging));
    advance(cx, 100);
    click(cx, world.handle, "incoming-answer");
    wait(cx, "active", |cx| call_state(cx, &world, &id) == Some(CallState::Active));
    wait(cx, "audio running", |_| world.audio.0.borrow().running);
    advance(cx, 100);

    // Stage opens expanded with TG dock + minimize button + headset tip closed.
    assert!(cx.update(|cx| call_ui.read(cx).is_expanded()));
    assert!(exists(cx, world.handle, "call-minimize"));
    assert!(!exists(cx, world.handle, "call-headset-tip"));

    // Clicking Audio toggles the headset guidance popover cleanly without cluttering main hero.
    click(cx, world.handle, "call-audio-info");
    advance(cx, 50);
    assert!(exists(cx, world.handle, "call-headset-tip"));
    click(cx, world.handle, "call-audio-info");
    advance(cx, 50);
    assert!(!exists(cx, world.handle, "call-headset-tip"));

    // Keyboard shortcut `m` toggles mute while stage holds focus.
    in_window(cx, world.handle, |window, cx| window.within("call-bar").press("m", cx));
    advance(cx, 50);
    assert!(world.audio.0.borrow().muted, "M shortcut must mute active call");
    in_window(cx, world.handle, |window, cx| window.within("call-bar").press("m", cx));
    advance(cx, 50);
    assert!(!world.audio.0.borrow().muted, "pressing M again must unmute active call");

    // Minimizing collapses to the solid emerald return strip with expand/mute/hangup controls.
    click(cx, world.handle, "call-minimize");
    advance(cx, 100);
    assert!(!cx.update(|cx| call_ui.read(cx).is_expanded()));
    assert!(!exists(cx, world.handle, "call-minimize"));
    assert!(exists(cx, world.handle, "call-expand"));
    assert!(exists(cx, world.handle, "call-bar-expand-area"));
    assert!(exists(cx, world.handle, "call-mute"));
    assert!(exists(cx, world.handle, "call-hang-up"));

    // Clicking the expand button re-opens the dark ambient stage.
    click(cx, world.handle, "call-expand");
    advance(cx, 100);
    assert!(cx.update(|cx| call_ui.read(cx).is_expanded()));
    assert!(exists(cx, world.handle, "call-minimize"));

    // Escape minimizes the stage back to the emerald strip, and clicking the bar area expands it.
    in_window(cx, world.handle, |window, cx| window.within("call-bar").press("escape", cx));
    advance(cx, 100);
    assert!(!cx.update(|cx| call_ui.read(cx).is_expanded()));
    click(cx, world.handle, "call-bar-expand-area");
    advance(cx, 100);
    assert!(cx.update(|cx| call_ui.read(cx).is_expanded()));

    click(cx, world.handle, "call-hang-up");
    wait(cx, "ended", |cx| {
        call_state(cx, &world, &id) == Some(CallState::Ended(CallEndReason::Completed))
    });
}

#[gpui_kit::test]
fn active_voice_call_enables_video_toggle_and_v_shortcut_for_midcall_upgrade(
    cx: &mut TestAppContext,
) {
    let world = open_calls_opts(cx, "ui-voice-midcall-upgrade", true, true, &[]);
    let call_ui = cx.update(|cx| world.shell.read(cx).workspace().read(cx).call_ui().clone());

    // 1. Incoming voice-initiated call keeps incoming card voice-only (`video_offered == false`).
    let id = CallId::new(world.calls.incoming(ACCOUNT, DM));
    wait(cx, "ringing", |cx| call_state(cx, &world, &id) == Some(CallState::IncomingRinging));
    advance(cx, 100);
    assert!(exists(cx, world.handle, "incoming-answer"));
    assert!(
        !exists(cx, world.handle, "incoming-answer-video"),
        "voice-initiated ringing call must stay voice-only"
    );
    assert!(with_store(cx, &world.shell, |s| {
        s.call(&id)
            .is_some_and(|c| !c.video_offered && !c.video_negotiated && !c.local_video_enabled)
    }));

    // 2. Once active, both the expanded dock and minimized bar enable `call-video-toggle`.
    click(cx, world.handle, "incoming-answer");
    wait(cx, "active", |cx| call_state(cx, &world, &id) == Some(CallState::Active));
    advance(cx, 100);
    assert!(!exists(cx, world.handle, "call-video-stage"));
    let expanded_disabled =
        in_window(cx, world.handle, |window, _| window.find("call-video-toggle").disabled());
    assert_ne!(
        expanded_disabled,
        Some(true),
        "active voice-initiated call must enable Video toggle on expanded dock"
    );

    click(cx, world.handle, "call-minimize");
    advance(cx, 100);
    assert!(!cx.update(|cx| call_ui.read(cx).is_expanded()));
    let bar_disabled =
        in_window(cx, world.handle, |window, _| window.find("call-video-toggle").disabled());
    assert_ne!(
        bar_disabled,
        Some(true),
        "active voice-initiated call must enable Video toggle on minimized bar"
    );
    click(cx, world.handle, "call-expand");
    advance(cx, 100);
    assert!(cx.update(|cx| call_ui.read(cx).is_expanded()));

    // 3. Clicking `call-video-toggle` invokes `call.media.set_video { enabled: true }` and upgrades
    //    into the video stage cleanly while keeping `video_offered == false`.
    click(cx, world.handle, "call-video-toggle");
    wait(cx, "midcall local video enabled", |cx| {
        with_store(cx, &world.shell, |s| {
            s.call(&id)
                .is_some_and(|c| !c.video_offered && c.video_negotiated && c.local_video_enabled)
        })
    });
    advance(cx, 100);
    assert!(
        world
            .fake
            .seen()
            .into_iter()
            .any(|s| s.method == "call.media.set_video" && s.body["enabled"] == true),
        "clicking Video toggle on active voice call must invoke call.media.set_video(true)"
    );
    assert!(exists(cx, world.handle, "call-video-stage"));
    assert!(exists(cx, world.handle, "call-local-preview"));

    // Pressing `v` toggles local camera back off.
    in_window(cx, world.handle, |window, cx| window.within("call-bar").press("v", cx));
    wait(cx, "midcall local video disabled", |cx| {
        with_store(cx, &world.shell, |s| s.call(&id).is_some_and(|c| !c.local_video_enabled))
    });
    advance(cx, 100);
    assert!(!exists(cx, world.handle, "call-local-preview"));

    click(cx, world.handle, "call-hang-up");
    wait(cx, "ended", |cx| {
        call_state(cx, &world, &id) == Some(CallState::Ended(CallEndReason::Completed))
    });

    // 4. Fresh active voice-initiated call also upgrades directly via the `V` keyboard shortcut.
    world.calls.advance(Duration::from_secs(5));
    let id_v = CallId::new(world.calls.incoming(ACCOUNT, DM));
    wait(cx, "second ringing", |cx| {
        call_state(cx, &world, &id_v) == Some(CallState::IncomingRinging)
    });
    advance(cx, 100);
    click(cx, world.handle, "incoming-answer");
    wait(cx, "second active", |cx| call_state(cx, &world, &id_v) == Some(CallState::Active));
    advance(cx, 100);
    assert!(!exists(cx, world.handle, "call-video-stage"));

    in_window(cx, world.handle, |window, cx| window.within("call-bar").press("v", cx));
    wait(cx, "V shortcut midcall upgrade", |cx| {
        with_store(cx, &world.shell, |s| {
            s.call(&id_v)
                .is_some_and(|c| !c.video_offered && c.video_negotiated && c.local_video_enabled)
        })
    });
    advance(cx, 100);
    assert!(exists(cx, world.handle, "call-video-stage"));
    assert!(exists(cx, world.handle, "call-local-preview"));
}

#[gpui_kit::test]
fn video_declined_call_keeps_video_toggle_disabled_and_ignores_v_shortcut(cx: &mut TestAppContext) {
    let world = open_calls_opts(cx, "ui-video-declined", true, true, &[]);

    // Place a video call (`video_offered == true`), then have the peer answer audio-only
    // (`video_offered == true`, `video_negotiated == false`).
    click(cx, world.handle, "conversation-video-call");
    wait(cx, "video outgoing ringing", |cx| {
        with_store(cx, &world.shell, |s| {
            s.calls().any(|c| c.state == CallState::OutgoingRinging && c.video_offered)
        })
    });
    let id = with_store(cx, &world.shell, |s| s.calls().next().unwrap().id.clone());
    advance(cx, 100);
    let ringing_disabled =
        in_window(cx, world.handle, |window, _| window.find("call-video-toggle").disabled());
    assert_eq!(ringing_disabled, Some(true), "Video toggle must stay disabled while ringing");

    world.calls.peer_answers_audio_only(id.as_str());
    wait(cx, "active audio-only declined", |cx| {
        with_store(cx, &world.shell, |s| {
            s.call(&id).is_some_and(|c| {
                c.state == CallState::Active && c.video_offered && !c.video_negotiated
            })
        })
    });
    advance(cx, 100);

    // Expanded stage keeps Video toggle disabled and ignores clicks + `V` shortcut.
    assert!(!exists(cx, world.handle, "call-video-stage"));
    let video_disabled =
        in_window(cx, world.handle, |window, _| window.find("call-video-toggle").disabled());
    assert_eq!(
        video_disabled,
        Some(true),
        "explicitly video-declined call must keep Video toggle disabled on expanded dock"
    );
    click(cx, world.handle, "call-video-toggle");
    in_window(cx, world.handle, |window, cx| window.within("call-bar").press("v", cx));
    advance(cx, 100);

    // Minimized bar also keeps Video toggle disabled.
    click(cx, world.handle, "call-minimize");
    advance(cx, 100);
    let bar_disabled =
        in_window(cx, world.handle, |window, _| window.find("call-video-toggle").disabled());
    assert_eq!(
        bar_disabled,
        Some(true),
        "explicitly video-declined call must keep Video toggle disabled on minimized bar"
    );
    click(cx, world.handle, "call-video-toggle");
    advance(cx, 100);

    assert!(
        world.fake.seen().into_iter().all(|s| s.method != "call.media.set_video"),
        "clicking Video toggle or pressing V on a video-declined call must send nothing"
    );
}

#[gpui_kit::test]
fn voice_call_peer_midcall_video_transitions_to_video_stage_without_local_camera(
    cx: &mut TestAppContext,
) {
    let world = open_calls_opts(cx, "ui-voice-peer-midcall-video", true, true, &[]);
    let call_ui = cx.update(|cx| world.shell.read(cx).workspace().read(cx).call_ui().clone());

    // Start and answer a voice-initiated call (`video_offered == false`, `video_negotiated == false`).
    let id = CallId::new(world.calls.incoming(ACCOUNT, DM));
    wait(cx, "ringing", |cx| call_state(cx, &world, &id) == Some(CallState::IncomingRinging));
    advance(cx, 100);
    click(cx, world.handle, "incoming-answer");
    wait(cx, "active voice", |cx| call_state(cx, &world, &id) == Some(CallState::Active));
    advance(cx, 100);
    assert!(!exists(cx, world.handle, "call-video-stage"));
    assert!(!exists(cx, world.handle, "call-remote-video"));
    assert!(!exists(cx, world.handle, "call-local-preview"));

    // Peer turns video on mid-call (`video_offered == false`, `video_negotiated == true`,
    // `peer_video_enabled == true`, `local_video_enabled == false`).
    world.calls.set_peer_video(id.as_str(), true);
    wait(cx, "peer midcall video active", |cx| {
        with_store(cx, &world.shell, |s| {
            s.call(&id).is_some_and(|c| {
                !c.video_offered
                    && c.video_negotiated
                    && c.peer_video_enabled
                    && !c.local_video_enabled
            })
        })
    });
    advance(cx, 100);

    // Stage transitions cleanly to video mode showing remote video without enabling local camera.
    assert!(exists(cx, world.handle, "call-video-stage"));
    assert!(exists(cx, world.handle, "call-remote-video"));
    assert!(
        !exists(cx, world.handle, "call-local-preview"),
        "peer mid-call video upgrade MUST NOT activate local camera"
    );
    let toggle_disabled =
        in_window(cx, world.handle, |window, _| window.find("call-video-toggle").disabled());
    assert_ne!(
        toggle_disabled,
        Some(true),
        "Video toggle stays enabled so local user can still opt in"
    );

    // Video transport attaches and polls `call.transport.video_status` & `video_take`
    // regardless of `video_offered == false`.
    wait(cx, "video transport polling", |_| {
        let seen = world.fake.seen();
        seen.iter().any(|s| s.method == "call.transport.video_status")
            && seen.iter().any(|s| s.method == "call.transport.video_take")
    });

    // Decoded remote video frame renders cleanly onto the stage without enabling local preview.
    let remote_frame = synthetic_video_frame(30, 160, 240);
    in_window(cx, world.handle, |window, cx| {
        call_ui.update(cx, |ui, cx| {
            ui.set_remote_video_frame(Some(remote_frame.clone()), VideoRotation::Deg0, window, cx);
        });
        window.render_frame(cx);
        assert!(
            window.has_image_atlas_entry(&remote_frame),
            "remote frame should paint into GPU atlas on voice-initiated mid-call upgrade"
        );
    });
    assert!(!exists(cx, world.handle, "call-local-preview"));

    click(cx, world.handle, "call-hang-up");
    wait(cx, "ended", |cx| {
        call_state(cx, &world, &id) == Some(CallState::Ended(CallEndReason::Completed))
    });
}

#[gpui_kit::test]
fn video_stage_hud_autohides_toggles_handles_v_shortcut_and_snaps_pip(cx: &mut TestAppContext) {
    let world = open_calls_opts(cx, "ui-video-hud-pip", true, true, &[]);
    let call_ui = cx.update(|cx| world.shell.read(cx).workspace().read(cx).call_ui().clone());

    let id = CallId::new(world.calls.incoming_video(ACCOUNT, DM, true));
    wait(cx, "ringing", |cx| call_state(cx, &world, &id) == Some(CallState::IncomingRinging));
    advance(cx, 100);
    click(cx, world.handle, "incoming-answer-video");
    wait(cx, "active video", |cx| {
        with_store(cx, &world.shell, |s| {
            s.call(&id).is_some_and(|c| c.state == CallState::Active && c.local_video_enabled)
        })
    });
    advance(cx, 100);

    assert!(exists(cx, world.handle, "call-video-stage"));
    assert!(exists(cx, world.handle, "call-remote-video"));
    assert!(exists(cx, world.handle, "call-local-preview"));
    assert!(exists(cx, world.handle, "call-video-capsule"));
    assert!(cx.update(|cx| call_ui.read(cx).is_hud_visible()));

    // 3.5 s inactivity auto-hides the top bar and bottom floating capsule while video stays visible.
    advance(cx, 3_600);
    assert!(!cx.update(|cx| call_ui.read(cx).is_hud_visible()));
    assert!(!exists(cx, world.handle, "call-video-capsule"));
    assert!(exists(cx, world.handle, "call-remote-video"));
    assert!(exists(cx, world.handle, "call-local-preview"));

    // Tapping the video backdrop reveals the HUD again; tapping again hides it.
    click(cx, world.handle, "call-video-backdrop");
    advance(cx, 50);
    assert!(cx.update(|cx| call_ui.read(cx).is_hud_visible()));
    assert!(exists(cx, world.handle, "call-video-capsule"));
    click(cx, world.handle, "call-video-backdrop");
    advance(cx, 50);
    assert!(!cx.update(|cx| call_ui.read(cx).is_hud_visible()));
    click(cx, world.handle, "call-video-backdrop");
    advance(cx, 50);
    assert!(cx.update(|cx| call_ui.read(cx).is_hud_visible()));

    // Dragging the local PiP preview to the top-start quadrant snaps it to TopStart.
    assert_eq!(cx.update(|cx| call_ui.read(cx).pip_corner()), PipCorner::BottomEnd);
    in_window(cx, world.handle, |window, cx| {
        let stage = window.find("call-video-stage").bounds();
        let from = window.find("call-local-preview").bounds().center();
        let to =
            gpui_kit::point(stage.left() + gpui_kit::px(60.0), stage.top() + gpui_kit::px(90.0));
        window.drag(from, to, cx);
    });
    advance(cx, 50);
    assert_eq!(cx.update(|cx| call_ui.read(cx).pip_corner()), PipCorner::TopStart);

    // Quadrant geometry respects RTL mirroring.
    let stage = gpui_kit::Bounds {
        origin: gpui_kit::point(gpui_kit::px(0.0), gpui_kit::px(0.0)),
        size: gpui_kit::size(gpui_kit::px(1000.0), gpui_kit::px(600.0)),
    };
    assert_eq!(
        PipCorner::nearest(gpui_kit::point(gpui_kit::px(120.0), gpui_kit::px(100.0)), stage, false),
        PipCorner::TopStart
    );
    assert_eq!(
        PipCorner::nearest(gpui_kit::point(gpui_kit::px(120.0), gpui_kit::px(100.0)), stage, true),
        PipCorner::TopEnd
    );

    // Pressing `v` toggles local camera off via call.media.set_video.
    in_window(cx, world.handle, |window, cx| window.within("call-bar").press("v", cx));
    wait(cx, "local video off", |cx| {
        with_store(cx, &world.shell, |s| s.call(&id).is_some_and(|c| !c.local_video_enabled))
    });
    advance(cx, 100);
    assert!(!exists(cx, world.handle, "call-local-preview"));
}

#[gpui_kit::test]
fn graceful_terminal_hold_and_immediate_answered_elsewhere_clear(cx: &mut TestAppContext) {
    let _locale = locale_guard();
    let world = open_calls_opts(cx, "ui-terminal-hold", true, false, &[]);
    let call_ui = cx.update(|cx| world.shell.read(cx).workspace().read(cx).call_ui().clone());

    let id = CallId::new(world.calls.incoming(ACCOUNT, DM));
    wait(cx, "ringing", |cx| call_state(cx, &world, &id) == Some(CallState::IncomingRinging));
    advance(cx, 100);
    click(cx, world.handle, "incoming-answer");
    wait(cx, "active", |cx| call_state(cx, &world, &id) == Some(CallState::Active));
    world.calls.advance(Duration::from_secs(2));

    click(cx, world.handle, "call-hang-up");
    wait(cx, "ended", |cx| {
        call_state(cx, &world, &id) == Some(CallState::Ended(CallEndReason::Completed))
    });
    advance(cx, 200);

    // Charcoal terminal state stays visible briefly (~1.2 s) showing "Call ended · ..." summary.
    assert!(cx.update(|cx| call_ui.read(cx).is_expanded()));
    let summary = in_window(cx, world.handle, |window, _| {
        window.find("call-bar-status").label().map(str::to_owned)
    })
    .expect("ended status label");
    let expected = tr_args("call.ended_duration", &[("time", &duration_text(2_000))]);
    assert_eq!(summary, expected.as_ref());

    // Dismisses automatically after 1.2 s.
    advance(cx, 1_200);
    assert!(!cx.update(|cx| call_ui.read(cx).is_expanded()));
    assert!(!exists(cx, world.handle, "call-bar-status"));

    // Incoming ringing answered on another device clears IncomingCall immediately with zero stage hold.
    world.calls.advance(Duration::from_secs(5));
    let other_dev = CallId::new(world.calls.incoming(ACCOUNT, DM));
    wait(cx, "incoming ringing", |cx| {
        call_state(cx, &world, &other_dev) == Some(CallState::IncomingRinging)
    });
    advance(cx, 100);
    assert!(exists(cx, world.handle, "incoming-call-name"));
    world.calls.answered_elsewhere(other_dev.as_str());
    wait(cx, "answered elsewhere", |cx| {
        call_state(cx, &world, &other_dev)
            == Some(CallState::Ended(CallEndReason::AnsweredElsewhere))
    });
    advance(cx, 100);
    assert!(!exists(cx, world.handle, "incoming-call-name"));
    assert!(!cx.update(|cx| call_ui.read(cx).is_expanded()));

    // Expanded active stage transitioning to AnsweredElsewhere clears immediately with 0 ms terminal hold.
    let (mock_handle, mock_shell) = open(cx, "s02_daily");
    advance(cx, 500);
    let mock_store = store_handle(cx, &mock_shell);
    let mock_ui = cx.update(|cx| mock_shell.read(cx).workspace().read(cx).call_ui().clone());
    let (ctx_id, peer_id, me_id) = cx.update(|cx| {
        let s = mock_store.read(cx).store();
        let me = selectors::self_participant(s).expect("self");
        let ctx = s
            .contexts()
            .find(|c| c.kind == ramflux_desktop_core::ContextKind::Direct)
            .expect("direct context");
        let peer = ctx.participants.iter().find(|p| **p != me).cloned().expect("peer");
        (ctx.id.clone(), peer, me)
    });
    let active_other = ramflux_desktop_core::Call {
        id: CallId::new("call-answered-elsewhere"),
        context_id: ctx_id,
        peer: peer_id,
        caller: me_id,
        direction: ramflux_desktop_core::CallDirection::Incoming,
        state: CallState::Connecting,
        version: 1,
        started_at: ramflux_desktop_core::Timestamp(10_000),
        answered_at: None,
        ended_at: None,
        failure_reason: None,
        video_offered: false,
        video_negotiated: false,
        local_video_enabled: false,
        peer_video_enabled: false,
        local_receive_enabled: false,
        peer_receive_enabled: false,
        local_revision: 0,
        peer_revision: 0,
        max_rung: 0,
        order: None,
    };
    let ended_other = ramflux_desktop_core::Call {
        state: CallState::Ended(CallEndReason::AnsweredElsewhere),
        version: 2,
        ended_at: Some(ramflux_desktop_core::Timestamp(11_000)),
        ..active_other.clone()
    };
    cx.update(|cx| {
        mock_store.update(cx, |h, _| {
            h.mock_mut()
                .expect("mock")
                .inject(0, ramflux_desktop_core::DomainEvent::CallUpserted(active_other));
        });
    });
    advance(cx, 100);
    assert!(cx.update(|cx| mock_ui.read(cx).is_expanded()));
    cx.update(|cx| {
        mock_store.update(cx, |h, _| {
            h.mock_mut()
                .expect("mock")
                .inject(0, ramflux_desktop_core::DomainEvent::CallUpserted(ended_other));
        });
    });
    advance(cx, 100);
    assert!(
        !cx.update(|cx| mock_ui.read(cx).is_expanded()),
        "AnsweredElsewhere must clear immediately without terminal hold"
    );
    assert!(!exists(cx, mock_handle, "call-bar-status"));
}

#[gpui_kit::test]
fn video_frame_slot_drops_superseded_and_ended_frames_from_gpu_atlas(cx: &mut TestAppContext) {
    let world = open_calls_opts(cx, "ui-video-gpu-drop", true, true, &[]);
    let call_ui = cx.update(|cx| world.shell.read(cx).workspace().read(cx).call_ui().clone());

    let id = CallId::new(world.calls.incoming_video(ACCOUNT, DM, true));
    wait(cx, "ringing", |cx| call_state(cx, &world, &id) == Some(CallState::IncomingRinging));
    advance(cx, 100);
    click(cx, world.handle, "incoming-answer-video");
    wait(cx, "active video", |cx| call_state(cx, &world, &id) == Some(CallState::Active));
    advance(cx, 100);

    let frame_a = synthetic_video_frame(20, 120, 220);
    let frame_b = synthetic_video_frame(40, 200, 140);
    let local_a = synthetic_video_frame(200, 80, 80);

    in_window(cx, world.handle, |window, cx| {
        call_ui.update(cx, |ui, cx| {
            ui.set_remote_video_frame(Some(frame_a.clone()), VideoRotation::Deg0, window, cx);
            ui.set_local_video_frame(Some(local_a.clone()), VideoRotation::Deg90, true, window, cx);
        });
        window.render_frame(cx);
        assert!(
            window.has_image_atlas_entry(&frame_a),
            "painted remote frame A should enter the GPU sprite atlas"
        );
        assert!(
            window.has_image_atlas_entry(&local_a),
            "painted local frame A should enter the GPU sprite atlas"
        );

        // Replacing frame A with frame B must immediately drop frame A from the GPU atlas.
        call_ui.update(cx, |ui, cx| {
            ui.set_remote_video_frame(Some(frame_b.clone()), VideoRotation::Deg0, window, cx);
        });
        window.render_frame(cx);
        assert!(
            !window.has_image_atlas_entry(&frame_a),
            "superseded frame A must be evicted via cx.drop_image"
        );
        assert!(
            window.has_image_atlas_entry(&frame_b),
            "replacement frame B should now be in the GPU atlas"
        );
    });

    // Ending the call must evict remaining remote & local frames from the GPU atlas.
    click(cx, world.handle, "call-hang-up");
    wait(cx, "ended", |cx| {
        call_state(cx, &world, &id) == Some(CallState::Ended(CallEndReason::Completed))
    });
    advance(cx, 100);
    in_window(cx, world.handle, |window, _| {
        assert!(
            !window.has_image_atlas_entry(&frame_b),
            "ending call must evict active remote video frame B from GPU atlas"
        );
        assert!(
            !window.has_image_atlas_entry(&local_a),
            "ending call must evict active local video frame from GPU atlas"
        );
    });
}
