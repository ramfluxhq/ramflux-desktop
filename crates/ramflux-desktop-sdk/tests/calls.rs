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
    AccountId, AttentionReason, CALL_PCM_SAMPLES, Call, CallEndReason, CallId, CallOutcome,
    CallState, CallTransport, ContextId, EventEnvelope, FailureCode, Intent, IntentError,
    IntentKind, MomentKind, Source, Store, SyncMode, Timestamp, handle_intent, methods, selectors,
};
use ramflux_desktop_sdk::{SdkConfig, capabilities};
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
                    && (!available || s.unsupported_reason(methods::CALL_HANGUP).is_none())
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

/// Asks the source for the live PCM transport of `call` and waits for it.
fn transport(account: &mut Fed, call: &CallId) -> Result<CallTransport, String> {
    account.source.request_call_transport(call);
    let deadline = Instant::now() + WAIT_LIMIT;
    loop {
        account.pump();
        if let Some((id, answer)) = account.source.take_call_transport() {
            assert_eq!(&id, call);
            return answer;
        }
        assert!(Instant::now() < deadline, "timed out waiting for the call transport");
        account.idle();
    }
}

#[test]
fn starting_a_call_opens_local_bus_pcm_transport_and_closes_on_hangup() {
    let world = World::start("outgoing", true);
    let mut account = live(&world, true, true);
    for method in capabilities::CALL_METHODS {
        assert!(account.store.unsupported_reason(method).is_none(), "{method} supported");
    }
    dispatch(&mut account, IntentKind::StartCall { context_id: ContextId::new(DM), video: false });
    account.until("ringing out", state_is(CallState::OutgoingRinging));
    let call_id = account.store.calls().next().expect("call").id.clone();
    world.calls.peer_answers(call_id.as_str());
    account.until("active", state_is(CallState::Active));

    let pipe = transport(&mut account, &call_id).expect("live call transport");
    pipe.capture_tx.send([42_i16; CALL_PCM_SAMPLES]).expect("send pcm frame");
    let deadline = Instant::now() + WAIT_LIMIT;
    while world.requests("call.transport.push_pcm").is_empty()
        || world.requests("call.transport.take_pcm").is_empty()
    {
        assert!(Instant::now() < deadline, "timed out waiting for push_pcm/take_pcm");
        account.pump();
        account.idle();
    }
    assert!(!world.requests("call.transport.status").is_empty());
    drop(pipe);

    dispatch(&mut account, IntentKind::HangUpCall { call_id: call_id.clone() });
    account.until("ended", state_is(CallState::Ended(CallEndReason::Completed)));
    let deadline = Instant::now() + WAIT_LIMIT;
    while world.requests("call.transport.close").is_empty() {
        assert!(Instant::now() < deadline, "timed out waiting for call.transport.close");
        account.pump();
        account.idle();
    }
    world.stop();
}

#[test]
fn an_incoming_call_rings_here_and_is_declined() {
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
    world.calls.peer_hangs_up(first.as_str());
    account.until("ended", |s, _| {
        s.call(&first).is_some_and(|c| matches!(c.state, CallState::Ended(_)))
    });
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
/// answered only once that recovery has started (its `identity.directory`).
/// That one read is the first answer to say the daemon has the call API, so
/// until it is back the calls are not yet supported. A call that rang before
/// the stream's head is still listed.
#[test]
fn a_head_recovery_that_joins_the_waiting_calls_read_reads_them_once() {
    let world = World::start("joined", true);
    let ringing = CallId::new(world.calls.incoming(ACCOUNT, DM));
    world.fake.hold_next_answer("daemon.status");
    world.fake.hold_next_answer("call.list");
    let mut account = attach(&world, true);
    account.until("the head recovery started", |_, _| {
        let seen = world.fake.seen();
        seen.iter()
            .position(|s| s.method == "bus.subscribe" && s.account.as_deref() == Some(ACCOUNT))
            .is_some_and(|at| seen[at..].iter().any(|s| s.method == "identity.directory"))
    });
    assert!(world.fake.answer_held(), "the schema read waits");
    world.fake.release_held_answer();
    account.until("the calls read sent", |_, _| world.fake.answer_held());
    assert!(world.calls_read_at_head());
    account.pump();
    assert!(account.store.unsupported_reason(methods::CALL_HANGUP).is_some(), "not answered yet");
    world.fake.release_held_answer();
    until_live(&world, &mut account, true, true);
    assert!(account.store.unsupported_reason(methods::CALL_HANGUP).is_none());
    account.until("listed and ringing", |s, _| {
        s.call(&ringing).is_some_and(|c| c.state == CallState::IncomingRinging)
    });
    assert_eq!(world.requests("call.list").len(), 1, "one calls read, joined");
    assert!(account.store.failures().is_empty(), "{:?}", account.store.failures());
    world.stop();
}

#[test]
fn missed_and_answered_elsewhere_end_calls_with_their_reason() {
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
        s.unsupported_reason(methods::CALL_HANGUP)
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
        account.store.unsupported_reason(methods::CALL_HANGUP),
        Some(ramflux_desktop_sdk::capabilities::reason::CALLS)
    );
    for method in [methods::CALL_ANSWER, methods::CALL_REJECT, methods::CALL_HANGUP] {
        assert!(account.store.unsupported_reason(method).is_some(), "{method}");
    }
    assert!(matches!(
        handle_intent(
            &account.store,
            Intent::human(IntentKind::StartCall { context_id: ContextId::new(DM), video: false }),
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
        transport(&mut account, &CallId::new("call-x")).unwrap_err(),
        ramflux_desktop_sdk::capabilities::reason::CALLS
    );
    assert!(world.requests("call.invite").is_empty());
    assert!(world.requests("call.transport.status").is_empty());
    // The stream does not ask a daemon without calls for call events.
    let subscribed = world.requests("bus.subscribe").pop().expect("subscribed");
    assert!(!subscribed["topics"].as_array().unwrap().iter().any(|t| t == "call.changed"));
    world.stop();
}
