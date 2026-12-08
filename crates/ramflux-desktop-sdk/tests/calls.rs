// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Voice calls through the SDK source and a fake daemon with the CALL-01
//! call API (as the daemon implements it): placing, answering, declining and hanging up
//! reach the daemon as `call.*` requests; `call.changed` events (stream or
//! push) drive the store's state machine (outgoing and incoming ringing,
//! connecting, active, ended with its reason, including timeout, busy and
//! answered elsewhere); the media session reaches the engine through the
//! source, never the store, once per call; calls come back with a reload
//! (`call.list`); and with a daemon without the call API, or calls turned
//! off, every call method is declared unsupported with its reason.

mod common;

use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use common::*;
use ramflux_desktop_core::{
    AccountId, AttentionReason, Call, CallEndReason, CallId, CallMedia, CallOutcome, CallState,
    ContextId, EventEnvelope, FailureCode, Intent, IntentError, IntentKind, Lifecycle, MomentKind,
    Source, Store, SyncMode, Timestamp, handle_intent, methods, selectors,
};
use ramflux_desktop_sdk::SdkConfig;
use ramflux_desktop_test::fake_calls::FakeCalls;
use serde_json::{Value, json};

const ACCOUNT: &str = "acct-main";
const DM: &str = "dm-ana";

struct World {
    fake: Arc<FakeBus>,
    calls: Arc<FakeCalls>,
    path: PathBuf,
}

impl World {
    fn start(name: &str, stream: bool) -> Self {
        let path = socket_path(&format!("calls-{name}"));
        let calls = Arc::new(FakeCalls::default());
        calls.conversation(DM, "principal-ana");
        let handler = calls.clone();
        let fake = Arc::new(FakeBus::start(&path, move |method, account, body| {
            handler.handle(method, account, body).unwrap_or_else(|| fixture(method))
        }));
        if stream {
            fake.enable_stream();
        }
        let bus: Weak<FakeBus> = Arc::downgrade(&fake);
        calls.set_publisher(Box::new(move |account, topic, body| {
            if let Some(bus) = bus.upgrade() {
                bus.publish(account, topic, body.clone());
                bus.push(account, topic, body);
            }
        }));
        Self { fake, calls, path }
    }

    fn config(&self, call_api: bool) -> SdkConfig {
        SdkConfig { call_api, ..config(&self.path) }
    }

    fn requests(&self, method: &str) -> Vec<Value> {
        self.fake.seen().into_iter().filter(|s| s.method == method).map(|s| s.body).collect()
    }

    /// Whether the calls were read after the account's stream subscription
    /// arrived: the head recovery, which reads once the stream is open.
    fn calls_read_at_head(&self) -> bool {
        let seen = self.fake.seen();
        seen.iter()
            .position(|s| s.method == "bus.subscribe" && s.account.as_deref() == Some(ACCOUNT))
            .is_some_and(|at| seen[at..].iter().any(|s| s.method == "call.list"))
    }

    fn stop(self) {
        if let Ok(fake) = Arc::try_unwrap(self.fake) {
            fake.shutdown();
        }
    }
}

/// An account source on `world`, live on the stream (or polling with the
/// push subscription open).
fn live(world: &World, call_api: bool, stream: bool) -> Fed {
    let mut account = attach(world, call_api);
    until_live(world, &mut account, call_api, stream);
    account
}

/// An account source on `world`, not waited for.
fn attach(world: &World, call_api: bool) -> Fed {
    let hub = ramflux_desktop_sdk::SdkHub::start(world.config(call_api)).expect("bridge");
    Fed::woken(hub.account_source(AccountId::new(ACCOUNT)), hub.wake())
}

/// Waits until `account` is live on the stream (or polling).
fn until_live(world: &World, account: &mut Fed, call_api: bool, stream: bool) {
    let mode = if stream { SyncMode::Stream } else { SyncMode::Off };
    account.until("the account is live", |s, _| {
        s.context(&ContextId::new(DM)).is_some()
            && s.sync_status().is_some_and(|sync| sync.mode == mode)
    });
    if stream {
        // The head recovery reads the calls once the stream is open. It is
        // not always a read of its own: while the snapshot's calls read
        // still waits for the schema gate, the recovery joins it, and that
        // one read is sent after the stream opened. So what is waited for
        // is a calls read after the subscription, never a number of reads,
        // and, from a daemon with the call API, an answer that declared the
        // calls supported (that one read may still be on its way back).
        if call_api {
            let available = world.calls.available();
            account.until("head recovery calls", |s, _| {
                world.calls_read_at_head()
                    && (!available || s.unsupported_reason(methods::CALL_INVITE).is_none())
            });
        }
        assert!(world.fake.streaming(ACCOUNT));
    }
}

fn dispatch(account: &mut Fed, kind: IntentKind) {
    let effects =
        handle_intent(&account.store, Intent::human(kind), Timestamp(0)).expect("allowed");
    for effect in effects {
        account.source.submit(effect);
    }
}

fn the_call(store: &Store) -> Option<&Call> {
    store.calls().max_by_key(|c| (c.started_at, c.id.clone()))
}

fn state_is(state: CallState) -> impl Fn(&Store, &[EventEnvelope]) -> bool {
    move |store, _| the_call(store).is_some_and(|c| c.state == state)
}

/// Asks the source for the media session of `call` and waits for it.
fn media(account: &mut Fed, call: &CallId) -> Result<CallMedia, String> {
    account.source.request_call_media(call);
    let deadline = Instant::now() + WAIT_LIMIT;
    loop {
        account.pump();
        if let Some((id, answer)) = account.source.take_call_media() {
            assert_eq!(&id, call);
            return answer;
        }
        assert!(Instant::now() < deadline, "timed out waiting for the media session");
        account.idle();
    }
}

#[test]
fn an_outgoing_call_rings_connects_carries_media_and_hangs_up() {
    let world = World::start("outgoing", true);
    let mut account = live(&world, true, true);
    assert!(account.store.unsupported_reason(methods::CALL_INVITE).is_none());

    dispatch(&mut account, IntentKind::StartCall { context_id: ContextId::new(DM) });
    account.until("ringing out", state_is(CallState::OutgoingRinging));
    assert_eq!(world.requests("call.invite")[0]["conversation_id"], DM);
    let call = the_call(&account.store).unwrap().clone();
    assert_eq!(call.peer.as_str(), "principal-ana");
    assert_eq!(call.caller.as_str(), "principal-me");
    let record = account.store.moment(&Call::moment_id(&call.id)).expect("record").clone();
    assert_eq!(record.context_id.as_str(), DM);
    assert_eq!(record.lifecycle, Lifecycle::InProgress);
    assert!(matches!(record.kind, MomentKind::Call(_)));
    // One call at a time.
    assert_eq!(
        handle_intent(
            &account.store,
            Intent::human(IntentKind::StartCall { context_id: ContextId::new(DM) }),
            Timestamp(0)
        )
        .unwrap_err(),
        IntentError::CallInProgress
    );

    // No media before the call is active.
    assert!(media(&mut account, &call.id).is_err());
    world.calls.peer_answers(call.id.as_str());
    account.until("active", state_is(CallState::Active));
    assert!(the_call(&account.store).unwrap().answered_at.is_some());

    let session = media(&mut account, &call.id).expect("media session");
    assert_eq!(session.endpoint, "203.0.113.7:3478");
    assert_eq!(session.suite, 0x0005);
    assert_eq!((session.send.kid(), session.receive.kid()), (0, 1));
    assert_eq!(session.send.base_key().len(), 32);
    assert_ne!(session.send.base_key(), session.receive.base_key());
    assert_eq!(session.token.len(), 32);
    let rebind = session.rebind.as_ref().expect("the caller's rebind credential");
    assert_eq!((rebind.side, rebind.key.len()), (0, 32));
    // Once per call: the keys start once, so they are never handed out again.
    assert!(media(&mut account, &call.id).is_err());
    assert_eq!(world.calls.media_sessions(), [call.id.as_str()]);
    // The keys never entered the store or an event.
    let printed = format!("{:?}", account.envelopes);
    for secret in [session.send.base_key(), &session.token, &rebind.key] {
        assert!(!printed.contains(&ramflux_protocol::encode_base64url(secret)));
    }

    dispatch(&mut account, IntentKind::HangUpCall { call_id: call.id.clone() });
    account.until("ended", state_is(CallState::Ended(CallEndReason::Completed)));
    let ended = the_call(&account.store).unwrap();
    assert!(matches!(ended.outcome(), Some(CallOutcome::Answered { .. })));
    assert_eq!(
        account.store.moment(&Call::moment_id(&call.id)).unwrap().lifecycle,
        Lifecycle::Done
    );
    world.stop();
}

#[test]
fn an_incoming_call_rings_here_and_is_answered_or_declined() {
    let world = World::start("incoming", true);
    let mut account = live(&world, true, true);

    let first = CallId::new(world.calls.incoming(ACCOUNT, DM));
    account.until("ringing in", state_is(CallState::IncomingRinging));
    let ringing_attention = |store: &Store| {
        selectors::attention(store)
            .into_iter()
            .filter(|item| item.reason == AttentionReason::IncomingCall)
            .count()
    };
    assert_eq!(ringing_attention(&account.store), 1);
    assert_eq!(selectors::ringing_calls(&account.store)[0].id, first);
    // No media before the call is answered.
    assert!(media(&mut account, &first).is_err());

    dispatch(&mut account, IntentKind::AnswerCall { call_id: first.clone() });
    account.until("active", state_is(CallState::Active));
    assert_eq!(world.requests("call.answer")[0]["call_id"], first.as_str());
    assert_eq!(ringing_attention(&account.store), 0);
    let session = media(&mut account, &first).expect("media");
    assert_eq!((session.send.kid(), session.receive.kid()), (1, 0));
    assert_eq!(session.rebind.as_ref().map(|r| r.side), Some(1));
    world.calls.peer_hangs_up(first.as_str());
    account.until("ended", state_is(CallState::Ended(CallEndReason::Completed)));

    world.calls.advance(Duration::from_secs(60));
    let second = CallId::new(world.calls.incoming(ACCOUNT, DM));
    account.until("ringing again", |s, _| {
        s.call(&second).is_some_and(|c| c.state == CallState::IncomingRinging)
    });
    dispatch(&mut account, IntentKind::RejectCall { call_id: second.clone() });
    account.until("declined", |s, _| {
        s.call(&second).is_some_and(|c| c.state == CallState::Ended(CallEndReason::Declined))
    });
    assert_eq!(account.store.call(&second).unwrap().outcome(), Some(CallOutcome::Declined));
    // Each call is one record in the conversation.
    let records = account
        .store
        .context_moments(&ContextId::new(DM))
        .filter(|m| matches!(m.kind, MomentKind::Call(_)))
        .count();
    assert_eq!(records, 2);
    world.stop();
}

/// The head recovery after the stream opened finds the snapshot's calls
/// read still waiting for the schema gate: it joins that read instead of
/// adding a second one, and the one read, sent after the stream opened, is
/// the head recovery. The gate's schema read (the first `daemon.status`) is
/// answered only once that recovery has started (its `node.list`). That one
/// read is the first answer to say the daemon has the call API, so until it
/// is back the calls are not yet supported. A call that rang before the
/// stream's head is still listed.
#[test]
fn a_head_recovery_that_joins_the_waiting_calls_read_reads_them_once() {
    let world = World::start("joined", true);
    let ringing = CallId::new(world.calls.incoming(ACCOUNT, DM));
    world.fake.hold_next_answer("daemon.status");
    world.fake.hold_next_answer("call.list");
    let mut account = attach(&world, true);
    account.until("the head recovery started", |_, _| world.requests("node.list").len() >= 2);
    assert!(world.fake.answer_held(), "the schema read waits");
    world.fake.release_held_answer();
    account.until("the calls read sent", |_, _| world.fake.answer_held());
    assert!(world.calls_read_at_head());
    account.pump();
    assert!(account.store.unsupported_reason(methods::CALL_INVITE).is_some(), "not answered yet");
    world.fake.release_held_answer();
    until_live(&world, &mut account, true, true);
    assert!(account.store.unsupported_reason(methods::CALL_INVITE).is_none());
    account.until("listed and ringing", |s, _| {
        s.call(&ringing).is_some_and(|c| c.state == CallState::IncomingRinging)
    });
    assert_eq!(world.requests("call.list").len(), 1, "one calls read, joined");
    assert!(account.store.failures().is_empty(), "{:?}", account.store.failures());
    world.stop();
}

#[test]
fn timeout_busy_and_answered_elsewhere_end_calls_with_their_reason() {
    let world = World::start("endings", true);
    let mut account = live(&world, true, true);
    let wait_end = |account: &mut Fed, id: &CallId, reason: CallEndReason| {
        let id = id.clone();
        account.until("ended", move |s, _| {
            s.call(&id).is_some_and(|c| c.state == CallState::Ended(reason))
        });
    };

    // Nobody answers an incoming call within 45 s: missed.
    let missed = CallId::new(world.calls.incoming(ACCOUNT, DM));
    account.until("ringing", state_is(CallState::IncomingRinging));
    world.calls.advance(Duration::from_secs(45));
    wait_end(&mut account, &missed, CallEndReason::Missed);
    assert_eq!(account.store.call(&missed).unwrap().outcome(), Some(CallOutcome::Missed));

    // Another device answers: not a missed call here.
    let elsewhere = CallId::new(world.calls.incoming(ACCOUNT, DM));
    account.until("ringing", state_is(CallState::IncomingRinging));
    world.calls.answered_elsewhere(elsewhere.as_str());
    wait_end(&mut account, &elsewhere, CallEndReason::AnsweredElsewhere);
    assert_eq!(
        account.store.call(&elsewhere).unwrap().outcome(),
        Some(CallOutcome::AnsweredElsewhere)
    );

    // The peer is busy.
    dispatch(&mut account, IntentKind::StartCall { context_id: ContextId::new(DM) });
    account.until("ringing out", state_is(CallState::OutgoingRinging));
    let busy = the_call(&account.store).unwrap().id.clone();
    world.calls.peer_busy(busy.as_str());
    wait_end(&mut account, &busy, CallEndReason::Busy);
    assert_eq!(account.store.call(&busy).unwrap().outcome(), Some(CallOutcome::Busy));

    // Nobody answers an outgoing call: no answer.
    world.calls.advance(Duration::from_secs(1));
    dispatch(&mut account, IntentKind::StartCall { context_id: ContextId::new(DM) });
    account.until("ringing out", |s, _| {
        s.calls().filter(|c| c.state == CallState::OutgoingRinging).count() == 1
    });
    let unanswered = selectors::current_call(&account.store).unwrap().id.clone();
    // While it rings, another incoming call finds this account busy.
    let while_busy = CallId::new(world.calls.incoming(ACCOUNT, DM));
    wait_end(&mut account, &while_busy, CallEndReason::Busy);
    assert_eq!(account.store.call(&while_busy).unwrap().outcome(), Some(CallOutcome::Missed));
    world.calls.advance(Duration::from_secs(45));
    wait_end(&mut account, &unanswered, CallEndReason::Timeout);
    assert_eq!(account.store.call(&unanswered).unwrap().outcome(), Some(CallOutcome::NoAnswer));
    assert!(!selectors::call_under_way(&account.store));
    world.stop();
}

#[test]
fn calls_resume_after_a_refused_stream_recovers() {
    let world = World::start("push", false);
    let mut account = live(&world, true, false);
    let id = CallId::new(world.calls.incoming(ACCOUNT, DM));
    world.fake.enable_stream();
    account.until("stream recovered", |s, _| {
        s.sync_status().is_some_and(|sync| sync.mode == SyncMode::Stream)
    });
    account.until("ringing", state_is(CallState::IncomingRinging));
    world.calls.peer_hangs_up(id.as_str());
    account.until("cancelled by the caller", state_is(CallState::Ended(CallEndReason::Missed)));
    assert_eq!(account.store.call(&id).unwrap().outcome(), Some(CallOutcome::Missed));
    world.stop();
}

#[test]
fn calls_come_back_with_a_reload() {
    let world = World::start("reload", true);
    let ringing = world.calls.incoming(ACCOUNT, DM);
    let mut feed = live(&world, true, true);
    let id = CallId::new(ringing.clone());
    feed.until("listed and ringing", |s, _| {
        s.call(&id).is_some_and(|c| c.state == CallState::IncomingRinging)
    });
    assert!(world.calls_read_at_head(), "the head-recovery snapshot");
    // A call record in the conversation's messages is the same call.
    world.calls.peer_hangs_up(&ringing);
    feed.until("missed", state_is(CallState::Ended(CallEndReason::Missed)));
    let records = feed
        .store
        .context_moments(&ContextId::new(DM))
        .filter(|m| matches!(m.kind, MomentKind::Call(_)))
        .count();
    assert_eq!(records, 1);
    world.stop();
}

#[test]
fn a_daemon_without_the_call_api_has_calls_unsupported() {
    let world = World::start("old-daemon", true);
    world.calls.set_available(false);
    let mut account = live(&world, true, true);
    assert!(world.calls_read_at_head(), "the head-recovery snapshot");
    account.until("calls declared unsupported", |s, _| {
        s.unsupported_reason(methods::CALL_INVITE)
            == Some(ramflux_desktop_sdk::capabilities::reason::CALLS)
    });
    world.stop();
}

#[test]
fn without_the_call_api_calls_are_unsupported_with_a_reason() {
    let world = World::start("no-api", true);
    let mut account = live(&world, false, true);
    assert!(world.requests("call.list").is_empty());
    assert_eq!(
        account.store.unsupported_reason(methods::CALL_INVITE),
        Some(ramflux_desktop_sdk::capabilities::reason::CALLS)
    );
    for method in [methods::CALL_ANSWER, methods::CALL_REJECT, methods::CALL_HANGUP] {
        assert!(account.store.unsupported_reason(method).is_some(), "{method}");
    }
    assert!(matches!(
        handle_intent(
            &account.store,
            Intent::human(IntentKind::StartCall { context_id: ContextId::new(DM) }),
            Timestamp(0)
        ),
        Err(IntentError::UnsupportedByBackend { method: "call.invite", .. })
    ));
    // An effect that reaches the source anyway fails without a request.
    account.source.submit(ramflux_desktop_core::Effect::Call {
        method: methods::CALL_INVITE.to_owned(),
        body: json!({ "context_id": DM, "proposed_by": "Human", "confirmed_by": null }),
    });
    account.until("refused", |s, _| {
        s.failures().iter().any(|f| {
            f.method == methods::CALL_INVITE && f.code == FailureCode::UnsupportedByBackend
        })
    });
    assert_eq!(
        media(&mut account, &CallId::new("call-x")).unwrap_err(),
        ramflux_desktop_sdk::capabilities::reason::CALLS
    );
    assert!(world.requests("call.invite").is_empty());
    assert!(world.requests("call.media.session").is_empty());
    // The stream does not ask a daemon without calls for call events.
    let subscribed = world.requests("bus.subscribe").pop().expect("subscribed");
    assert!(!subscribed["topics"].as_array().unwrap().iter().any(|t| t == "call.changed"));
    world.stop();
}
