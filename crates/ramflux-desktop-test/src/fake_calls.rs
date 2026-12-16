// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The fake daemon's voice calls: the CALL-01 bus API as the daemon
//! implements it (product `docs/voice-calls.md`).
//!
//! Requests (account scoped):
//!
//! - `call.invite {conversation_id}` → the call row, `outgoing_ringing`.
//!   Refused (`Busy`) while this account has a call under way, and
//!   (`NotFound`) for a conversation the fake does not know.
//! - `call.answer {call_id}` → `connecting` (a call ringing here only);
//!   signaling then completes at once and the call becomes `active` (an
//!   event after the answer).
//! - `call.reject {call_id}` → `ended`, reason `declined`.
//! - `call.hangup {call_id}` → `ended`: `completed` once answered,
//!   `cancelled` by the caller before, `missed` by a ringing callee.
//! - `call.list {}` → `{calls: [rows]}`, newest first.
//! - `call.transport.push_pcm {call_id, pcm_b64}` → accepts a 20 ms PCM frame
//!   while active and returns transport diagnostics;
//! - `call.transport.take_pcm {call_id}` → returns transport diagnostics and
//!   optional `pcm_b64`;
//! - `call.transport.status {call_id}` → transport diagnostics;
//! - `call.transport.close {call_id}` → closes the transport.
//!
//! The call row (also the `call.changed` event body): `call_id`,
//! `conversation_id`, `peer_id`, `direction` (`outgoing` / `incoming`),
//! `state` (`outgoing_ringing`, `incoming_ringing`, `connecting`, `active`,
//! `ended`), `end_reason` (`completed`, `cancelled`, `declined`, `busy`,
//! `timeout`, `answered_elsewhere`, `failed`, `missed`; null until ended),
//! `seq` (per call, rising), `created_at`, `answered_at` (when it became
//! active), `ended_at` (Unix seconds), `media_generation` (0).
//!
//! The other side is simulated: a test rings this account
//! ([`FakeCalls::incoming`]), answers, declines or hangs up as the peer, has
//! another device answer, and moves the fake clock past the 45-second ring
//! timeout ([`FakeCalls::advance`]). Every change is published as
//! `call.changed` through the publisher the test installs (the bus's event
//! journal and push subscribers).

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Value, json};

use crate::fake_bus::Reply;

/// Ring timeout (CALL-01 §2).
pub const RING_TIMEOUT: Duration = Duration::from_secs(45);
/// The fake clock's start: the wall clock when the fake was made (Unix
/// seconds), so durations a window measures against its own clock read as
/// they would with a daemon on the same machine.
fn first_call_time() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}
/// The SFrame suite the fake hands out (AES_256_GCM_SHA512_128).
pub const SUITE: u16 = 0x0005;

/// Delivers one event: `(account, topic, body)`.
pub type Publisher = Box<dyn Fn(&str, &str, Value) + Send + Sync>;

#[derive(Debug, Clone)]
struct Held {
    account: String,
    conversation: String,
    peer: String,
    outgoing: bool,
    state: &'static str,
    end_reason: Option<&'static str>,
    seq: u64,
    created_at: i64,
    answered_at: Option<i64>,
    ended_at: Option<i64>,
    /// Fake clock when it started ringing.
    rang_at: Duration,
    video_offered: bool,
    video_negotiated: bool,
    local_video_enabled: bool,
    peer_video_enabled: bool,
}

impl Held {
    fn ended(&self) -> bool {
        self.state == "ended"
    }

    fn video_declined(&self) -> bool {
        self.video_offered && !self.video_negotiated
    }

    fn row(&self, id: &str) -> Value {
        json!({
            "call_id": id,
            "conversation_id": self.conversation,
            "peer_id": self.peer,
            "direction": if self.outgoing { "outgoing" } else { "incoming" },
            "state": self.state,
            "end_reason": self.end_reason,
            "seq": self.seq,
            "created_at": self.created_at,
            "answered_at": self.answered_at,
            "ended_at": self.ended_at,
            "media_generation": 0,
            "video_offered": self.video_offered,
            "video_negotiated": self.video_negotiated,
            "local_video_enabled": self.local_video_enabled,
            "peer_video_enabled": self.peer_video_enabled,
        })
    }
}

#[derive(Default)]
struct Inner {
    calls: BTreeMap<String, Held>,
    /// Conversation id to the peer's principal.
    conversations: BTreeMap<String, String>,
    clock: Duration,
    start: i64,
    next: u64,
    _relay: String,
    media_sessions: Vec<String>,
    /// Calls whose media session was handed out (once per call).
    media_taken: std::collections::BTreeSet<String>,
}

impl Inner {
    fn now(&self) -> i64 {
        self.start + i64::try_from(self.clock.as_secs()).unwrap_or(0)
    }

    fn fresh_id(&mut self) -> String {
        self.next += 1;
        // Base64url of 16 bytes, as the daemon's (never starting with '-').
        let mut bytes = [0_u8; 16];
        bytes[8..].copy_from_slice(&self.next.to_be_bytes());
        bytes[0] = 0xc4;
        ramflux_protocol::encode_base64url(bytes)
    }

    fn under_way(&self, account: &str) -> bool {
        self.calls.values().any(|c| c.account == account && !c.ended())
    }

    /// Moves `id` to `state` (and `reason`); returns the event to publish.
    fn set(&mut self, id: &str, state: &'static str, reason: Option<&'static str>) -> Event {
        let now = self.now();
        let held = self.calls.get_mut(id).expect("known call");
        held.state = state;
        held.end_reason = reason;
        held.seq += 1;
        if state == "active" && held.answered_at.is_none() {
            held.answered_at = Some(now);
        }
        if state == "ended" {
            held.ended_at = Some(now);
        }
        (held.account.clone(), held.row(id))
    }
}

type Event = (String, Value);

/// Voice calls of the fake daemon (any number of accounts).
pub struct FakeCalls {
    inner: Mutex<Inner>,
    publisher: Mutex<Option<Publisher>>,
    /// Off: a daemon without the call API (every `call.*` is unknown).
    available: std::sync::atomic::AtomicBool,
}

impl std::fmt::Debug for FakeCalls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeCalls").finish_non_exhaustive()
    }
}

impl Default for FakeCalls {
    fn default() -> Self {
        Self::new("203.0.113.7:3478")
    }
}

fn refused(code: &'static str, message: &str) -> Reply {
    Reply::Error(code, message.to_owned())
}

/// Why a hangup ends `held`, as the daemon records it on this side: by
/// this account (`local`) or by the peer.
fn hangup_reason(held: &Held, local: bool) -> &'static str {
    match (held.answered_at.is_some(), held.outgoing, local) {
        (true, ..) => "completed",
        // This account cancelled its own call.
        (false, true, true) => "cancelled",
        // The callee hung up a call it had not answered.
        (false, true, false) => "declined",
        // A ringing call cancelled by its caller, or ignored here.
        (false, false, _) => "missed",
    }
}

impl FakeCalls {
    /// Calls whose media goes to `relay` (`host:port`).
    pub fn new(relay: impl Into<String>) -> Self {
        let inner = Inner { _relay: relay.into(), start: first_call_time(), ..Inner::default() };
        Self {
            inner: Mutex::new(inner),
            publisher: Mutex::new(None),
            available: std::sync::atomic::AtomicBool::new(true),
        }
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().expect("fake calls")
    }

    /// Installs where `call.changed` events go.
    pub fn set_publisher(&self, publisher: Publisher) {
        *self.publisher.lock().expect("publisher") = Some(publisher);
    }

    fn publish(&self, events: Vec<Event>) {
        if let Some(publish) = self.publisher.lock().expect("publisher").as_ref() {
            for (account, row) in events {
                publish(&account, "call.changed", row);
            }
        }
    }

    /// Declares a direct conversation and its peer (calls are placed only
    /// in conversations the fake knows).
    pub fn conversation(&self, conversation: &str, peer: &str) {
        self.inner().conversations.insert(conversation.to_owned(), peer.to_owned());
    }

    /// The call row of `id`.
    pub fn row(&self, id: &str) -> Option<Value> {
        self.inner().calls.get(id).map(|held| held.row(id))
    }

    /// The newest call of `account`.
    pub fn last(&self, account: &str) -> Option<String> {
        let inner = self.inner();
        inner
            .calls
            .iter()
            .filter(|(_, c)| c.account == account)
            .max_by_key(|(id, c)| (c.created_at, (*id).clone()))
            .map(|(id, _)| id.clone())
    }

    /// Calls whose media session was asked for, in order.
    pub fn media_sessions(&self) -> Vec<String> {
        self.inner().media_sessions.clone()
    }

    /// Makes the daemon one without the call API (`false`), or with it.
    pub fn set_available(&self, available: bool) {
        self.available.store(available, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether the daemon has the call API.
    pub fn available(&self) -> bool {
        self.available.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Answers a call request; `None` for any other method.
    pub fn handle(&self, method: &str, account: Option<&str>, body: &Value) -> Option<Reply> {
        if !method.starts_with("call.") {
            return None;
        }
        if !self.available.load(std::sync::atomic::Ordering::SeqCst) {
            let message = format!("unsupported local bus method: {method}");
            return Some(refused("LocalBus", &message));
        }
        let account = account.unwrap_or_default();
        let call_id = body["call_id"].as_str().unwrap_or_default();
        let (reply, events) = {
            let mut inner = self.inner();
            match method {
                "call.invite" => Self::invite(&mut inner, account, body),
                "call.transport.status" => Self::transport_status(&mut inner, account, call_id),
                "call.transport.push_pcm" => {
                    Self::transport_push_pcm(&mut inner, account, call_id, body)
                }
                "call.transport.take_pcm" => Self::transport_take_pcm(&mut inner, account, call_id),
                "call.transport.close" => Self::transport_close(&mut inner, account, call_id),
                "call.transport.video_status" => {
                    Self::transport_video_status(&inner, account, call_id)
                }
                "call.transport.video_take" => Self::transport_video_take(&inner, account, call_id),
                "call.media.set_video" => {
                    Self::transport_set_video(&mut inner, account, call_id, body)
                }
                "call.list" => (Self::list(&inner, account), Vec::new()),
                "call.answer" | "call.reject" | "call.hangup" => {
                    Self::local(&mut inner, account, method, call_id, body)
                }
                _ => (refused("Unsupported", &format!("unsupported method {method}")), Vec::new()),
            }
        };
        self.publish(events);
        Some(reply)
    }

    fn invite(inner: &mut Inner, account: &str, body: &Value) -> (Reply, Vec<Event>) {
        let conversation = body["conversation_id"].as_str().unwrap_or_default();
        let Some(peer) = inner.conversations.get(conversation).cloned() else {
            return (refused("NotFound", "conversation not found"), Vec::new());
        };
        if inner.under_way(account) {
            return (refused("Busy", "another call is under way"), Vec::new());
        }
        let id = inner.fresh_id();
        let video = body["video"].as_bool().unwrap_or(false);
        let held = Held {
            account: account.to_owned(),
            conversation: conversation.to_owned(),
            peer,
            outgoing: true,
            state: "outgoing_ringing",
            end_reason: None,
            seq: 1,
            created_at: inner.now(),
            answered_at: None,
            ended_at: None,
            rang_at: inner.clock,
            video_offered: video,
            video_negotiated: video,
            local_video_enabled: false,
            peer_video_enabled: false,
        };
        let row = held.row(&id);
        inner.calls.insert(id, held);
        (Reply::Ok(row.clone()), vec![(account.to_owned(), row)])
    }

    fn local(
        inner: &mut Inner,
        account: &str,
        method: &str,
        id: &str,
        body: &Value,
    ) -> (Reply, Vec<Event>) {
        let Some(held) = inner.calls.get(id).filter(|c| c.account == account) else {
            return (refused("NotFound", "call not found"), Vec::new());
        };
        let ringing_here = held.state == "incoming_ringing";
        let reason = hangup_reason(held, true);
        let answer_video = body["video"].as_bool().unwrap_or(false) && held.video_negotiated;
        let event = match method {
            "call.answer" if ringing_here => inner.set(id, "connecting", None),
            "call.reject" if ringing_here => inner.set(id, "ended", Some("declined")),
            "call.hangup" if !held.ended() => inner.set(id, "ended", Some(reason)),
            _ => return (refused("InvalidState", "the call is not in that state"), Vec::new()),
        };
        let reply = Reply::Ok(event.1.clone());
        let mut events = vec![event];
        if method == "call.answer" {
            // Signaling completes: the caller's ack reached this side.
            if let Some(held) = inner.calls.get_mut(id) {
                held.local_video_enabled = answer_video;
            }
            events.push(inner.set(id, "active", None));
        }
        (reply, events)
    }

    fn transport_set_video(
        inner: &mut Inner,
        account: &str,
        id: &str,
        body: &Value,
    ) -> (Reply, Vec<Event>) {
        let Some(held) = inner.calls.get_mut(id).filter(|c| c.account == account) else {
            return (refused("NotFound", "call not found"), Vec::new());
        };
        let enabled = body["enabled"].as_bool().unwrap_or(false);
        if enabled {
            if held.state != "active" || held.video_declined() {
                return (refused("InvalidState", "video not active"), Vec::new());
            }
            held.video_negotiated = true;
        } else if held.ended() {
            return (refused("InvalidState", "call already ended"), Vec::new());
        }
        held.local_video_enabled = enabled;
        held.seq += 1;
        let row = held.row(id);
        (Reply::Ok(row.clone()), vec![(held.account.clone(), row)])
    }

    fn transport_video_status(inner: &Inner, account: &str, id: &str) -> (Reply, Vec<Event>) {
        let Some(held) = inner.calls.get(id).filter(|c| c.account == account) else {
            return (refused("NotFound", "call not found"), Vec::new());
        };
        if held.state != "active" {
            return (Reply::Ok(json!({ "code": 37 })), Vec::new());
        }
        if !held.video_negotiated {
            return (Reply::Ok(json!({ "code": 36 })), Vec::new());
        }
        (
            Reply::Ok(json!({
                "code": 0,
                "video_target_bps": 1_200_000,
                "keyframe_request_revision": 0,
                "keyframe_ack_revision": 0,
            })),
            Vec::new(),
        )
    }

    fn transport_video_take(inner: &Inner, account: &str, id: &str) -> (Reply, Vec<Event>) {
        let Some(held) = inner.calls.get(id).filter(|c| c.account == account) else {
            return (refused("NotFound", "call not found"), Vec::new());
        };
        if held.state != "active" {
            return (Reply::Ok(json!({ "code": 37 })), Vec::new());
        }
        if !held.video_negotiated {
            return (Reply::Ok(json!({ "code": 36 })), Vec::new());
        }
        (Reply::Ok(json!({ "code": 0, "written": 0 })), Vec::new())
    }

    fn transport_status_body(id: &str, sent: u64, decoded: u64) -> Value {
        json!({
            "call_id": id,
            "connection": "connected",
            "gathering": "complete",
            "epoch": 1,
            "send_kid": 0,
            "target_bitrate_bps": 32000,
            "sent": sent,
            "authenticated": decoded,
            "decrypted": decoded,
            "decoded": decoded,
            "ice": "connected",
            "ice_rtt_ms": 25,
            "packets_lost": 0,
            "auth_failed": 0,
            "replay_rejected": 0,
            "unknown_kid": 0,
            "concealed": 0,
            "overflow": 0,
            "last_sent_frame_b64": Value::Null,
        })
    }

    fn transport_status(inner: &mut Inner, account: &str, id: &str) -> (Reply, Vec<Event>) {
        let Some(held) = inner.calls.get(id).filter(|c| c.account == account) else {
            return (refused("NotFound", "call not found"), Vec::new());
        };
        if held.state != "active" {
            return (refused("LocalBus", "voice transport: call is not active"), Vec::new());
        }
        inner.media_sessions.push(id.to_owned());
        (Reply::Ok(Self::transport_status_body(id, 0, 1)), Vec::new())
    }

    fn transport_push_pcm(
        inner: &mut Inner,
        account: &str,
        id: &str,
        body: &Value,
    ) -> (Reply, Vec<Event>) {
        let Some(held) = inner.calls.get(id).filter(|c| c.account == account) else {
            return (refused("NotFound", "call not found"), Vec::new());
        };
        if held.state != "active" {
            return (refused("LocalBus", "voice transport: call is not active"), Vec::new());
        }
        let Some(pcm) = body.get("pcm_b64").and_then(Value::as_str).filter(|s| !s.is_empty())
        else {
            return (refused("LocalBus", "voice transport: missing argument"), Vec::new());
        };
        let Ok(bytes) = ramflux_protocol::decode_base64url(pcm) else {
            return (refused("LocalBus", "voice transport: pcm"), Vec::new());
        };
        if bytes.len() != 1920 {
            return (refused("LocalBus", "voice transport: pcm"), Vec::new());
        }
        (Reply::Ok(Self::transport_status_body(id, 1, 1)), Vec::new())
    }

    fn transport_take_pcm(inner: &mut Inner, account: &str, id: &str) -> (Reply, Vec<Event>) {
        let Some(held) = inner.calls.get(id).filter(|c| c.account == account) else {
            return (refused("NotFound", "call not found"), Vec::new());
        };
        if held.state != "active" {
            return (refused("LocalBus", "voice transport: call is not active"), Vec::new());
        }
        let mut status = Self::transport_status_body(id, 1, 1);
        status["pcm_b64"] = Value::Null;
        (Reply::Ok(status), Vec::new())
    }

    fn transport_close(inner: &mut Inner, account: &str, id: &str) -> (Reply, Vec<Event>) {
        if !inner.calls.get(id).is_some_and(|c| c.account == account) {
            return (refused("NotFound", "call not found"), Vec::new());
        }
        inner.media_taken.insert(id.to_owned());
        (Reply::Ok(json!({ "call_id": id, "closed": true })), Vec::new())
    }

    fn list(inner: &Inner, account: &str) -> Reply {
        let mut calls: Vec<(&String, &Held)> =
            inner.calls.iter().filter(|(_, c)| c.account == account).collect();
        calls.sort_by_key(|(id, c)| std::cmp::Reverse((c.created_at, (*id).clone())));
        let rows: Vec<Value> = calls.iter().take(128).map(|(id, c)| c.row(id)).collect();
        Reply::Ok(json!({ "calls": rows }))
    }

    /// The peer of `conversation` calls `account`. While `account` has a
    /// call under way the daemon answers the peer busy: the call is
    /// recorded here as ended (`busy`), a missed call. Returns the call id.
    pub fn incoming(&self, account: &str, conversation: &str) -> String {
        self.incoming_with_video(account, conversation, false, false)
    }

    /// The peer of `conversation` places an incoming video call to `account`.
    pub fn incoming_video(
        &self,
        account: &str,
        conversation: &str,
        peer_video_enabled: bool,
    ) -> String {
        self.incoming_with_video(account, conversation, true, peer_video_enabled)
    }

    fn incoming_with_video(
        &self,
        account: &str,
        conversation: &str,
        video_negotiated: bool,
        peer_video_enabled: bool,
    ) -> String {
        let (id, events) = {
            let mut inner = self.inner();
            let peer = inner.conversations.get(conversation).cloned().unwrap_or_default();
            let busy = inner.under_way(account);
            let id = inner.fresh_id();
            let now = inner.now();
            let held = Held {
                account: account.to_owned(),
                conversation: conversation.to_owned(),
                peer,
                outgoing: false,
                state: if busy { "ended" } else { "incoming_ringing" },
                end_reason: busy.then_some("busy"),
                seq: 1,
                created_at: now,
                answered_at: None,
                ended_at: busy.then_some(now),
                rang_at: inner.clock,
                video_offered: video_negotiated,
                video_negotiated,
                local_video_enabled: false,
                peer_video_enabled: !busy && peer_video_enabled,
            };
            let row = held.row(&id);
            inner.calls.insert(id.clone(), held);
            (id, vec![(account.to_owned(), row)])
        };
        self.publish(events);
        id
    }

    /// Toggles the peer's video stream on a live call and publishes `call.changed`.
    ///
    /// On an active voice-initiated call (`video_offered == false`), enabling peer
    /// video promotes `video_negotiated` to `true` while leaving `video_offered`
    /// and `local_video_enabled` untouched.
    pub fn set_peer_video(&self, id: &str, enabled: bool) {
        let events = {
            let mut inner = self.inner();
            if let Some(held) = inner.calls.get_mut(id) {
                if enabled && !held.video_declined() {
                    held.video_negotiated = true;
                }
                held.peer_video_enabled = enabled && held.video_negotiated;
                held.seq += 1;
                vec![(held.account.clone(), held.row(id))]
            } else {
                Vec::new()
            }
        };
        self.publish(events);
    }

    fn peer(&self, id: &str, allowed: &[&str], state: &'static str, reason: Option<&'static str>) {
        let events = {
            let mut inner = self.inner();
            let current = inner.calls.get(id).map(|c| c.state);
            match current {
                Some(current) if allowed.contains(&current) => vec![inner.set(id, state, reason)],
                _ => Vec::new(),
            }
        };
        self.publish(events);
    }

    /// The peer answers an outgoing call; signaling completes and the call
    /// becomes active.
    pub fn peer_answers(&self, id: &str) {
        self.peer(id, &["outgoing_ringing"], "connecting", None);
        self.peer(id, &["connecting"], "active", None);
    }

    /// The peer explicitly answers an outgoing call audio-only (declining any
    /// offered video so `video_offered` stays as invited while `video_negotiated`
    /// becomes `false`).
    pub fn peer_answers_audio_only(&self, id: &str) {
        {
            let mut inner = self.inner();
            if let Some(held) = inner.calls.get_mut(id)
                && held.state == "outgoing_ringing"
            {
                held.video_negotiated = false;
                held.local_video_enabled = false;
                held.peer_video_enabled = false;
            }
        }
        self.peer(id, &["outgoing_ringing"], "connecting", None);
        self.peer(id, &["connecting"], "active", None);
    }

    /// The peer declines an outgoing call.
    pub fn peer_rejects(&self, id: &str) {
        self.peer(id, &["outgoing_ringing"], "ended", Some("declined"));
    }

    /// The peer is in another call.
    pub fn peer_busy(&self, id: &str) {
        self.peer(id, &["outgoing_ringing"], "ended", Some("busy"));
    }

    /// The peer hangs up (or cancels its ringing call: a missed call here).
    pub fn peer_hangs_up(&self, id: &str) {
        let live = ["outgoing_ringing", "incoming_ringing", "connecting", "active"];
        let reason = self.inner().calls.get(id).map(|c| hangup_reason(c, false));
        self.peer(id, &live, "ended", reason);
    }

    /// Another device of this account answered the call ringing here.
    pub fn answered_elsewhere(&self, id: &str) {
        self.peer(id, &["incoming_ringing"], "ended", Some("answered_elsewhere"));
    }

    /// Signaling or media failed.
    pub fn fail(&self, id: &str) {
        let live = ["outgoing_ringing", "incoming_ringing", "connecting", "active"];
        self.peer(id, &live, "ended", Some("failed"));
    }

    /// Moves the fake clock; calls that rang for [`RING_TIMEOUT`] end
    /// (`timeout`).
    pub fn advance(&self, by: Duration) {
        let events = {
            let mut inner = self.inner();
            inner.clock += by;
            let clock = inner.clock;
            let due: Vec<String> = inner
                .calls
                .iter()
                .filter(|(_, c)| c.state.ends_with("_ringing") && clock - c.rang_at >= RING_TIMEOUT)
                .map(|(id, _)| id.clone())
                .collect();
            due.iter()
                .map(|id| {
                    let outgoing = inner.calls.get(id).is_some_and(|c| c.outgoing);
                    inner.set(id, "ended", Some(if outgoing { "timeout" } else { "missed" }))
                })
                .collect()
        };
        self.publish(events);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    type Seen = Arc<Mutex<Vec<(String, Value)>>>;

    fn calls() -> (FakeCalls, Seen) {
        let calls = FakeCalls::default();
        calls.conversation("dm-ana", "p-ana");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        calls.set_publisher(Box::new(move |account, topic, body| {
            assert_eq!(topic, "call.changed");
            sink.lock().unwrap().push((account.to_owned(), body));
        }));
        (calls, seen)
    }

    fn ok(reply: Option<Reply>) -> Value {
        match reply {
            Some(Reply::Ok(value)) => value,
            other => panic!("expected an answer, got {other:?}"),
        }
    }

    #[test]
    fn an_outgoing_call_rings_connects_and_hangs_up() {
        let (calls, seen) = calls();
        let invite = json!({ "conversation_id": "dm-ana" });
        let row = ok(calls.handle("call.invite", Some("a"), &invite));
        let id = row["call_id"].as_str().unwrap().to_owned();
        assert_eq!(row["state"], "outgoing_ringing");
        assert!(matches!(
            calls.handle("call.invite", Some("a"), &invite),
            Some(Reply::Error("Busy", _))
        ));
        calls.peer_answers(&id);
        let status =
            ok(calls.handle("call.transport.status", Some("a"), &json!({ "call_id": id })));
        assert_eq!(status["connection"], "connected");
        let silence = ramflux_protocol::encode_base64url([0_u8; 1920]);
        let pushed = ok(calls.handle(
            "call.transport.push_pcm",
            Some("a"),
            &json!({ "call_id": id, "pcm_b64": silence }),
        ));
        assert_eq!(pushed["sent"], 1);
        let taken =
            ok(calls.handle("call.transport.take_pcm", Some("a"), &json!({ "call_id": id })));
        assert!(taken["pcm_b64"].is_null());
        let closed = ok(calls.handle("call.transport.close", Some("a"), &json!({ "call_id": id })));
        assert_eq!(closed["closed"], true);
        let listed = ok(calls.handle("call.list", Some("a"), &json!({})));
        assert_eq!(listed["calls"][0]["state"], "active");
        let hung = ok(calls.handle("call.hangup", Some("a"), &json!({ "call_id": id })));
        assert_eq!(
            (hung["state"].as_str(), hung["end_reason"].as_str()),
            (Some("ended"), Some("completed"))
        );
        let states: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .map(|(_, r)| r["state"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(states, ["outgoing_ringing", "connecting", "active", "ended"]);
        let seqs: Vec<u64> =
            seen.lock().unwrap().iter().map(|(_, r)| r["seq"].as_u64().unwrap()).collect();
        assert_eq!(seqs, [1, 2, 3, 4]);
    }

    #[test]
    fn ringing_times_out_after_45_seconds_and_busy_is_a_missed_call() {
        let (calls, _) = calls();
        let id = calls.incoming("a", "dm-ana");
        calls.advance(Duration::from_secs(44));
        assert_eq!(calls.row(&id).unwrap()["state"], "incoming_ringing");
        calls.advance(Duration::from_secs(1));
        assert_eq!(calls.row(&id).unwrap()["end_reason"], "missed");
        let first = calls.incoming("a", "dm-ana");
        let second = calls.incoming("a", "dm-ana");
        assert_eq!(calls.row(&first).unwrap()["state"], "incoming_ringing");
        assert_eq!(calls.row(&second).unwrap()["end_reason"], "busy");
        calls.answered_elsewhere(&first);
        assert_eq!(calls.row(&first).unwrap()["end_reason"], "answered_elsewhere");
        assert!(matches!(
            calls.handle("call.answer", Some("a"), &json!({ "call_id": first })),
            Some(Reply::Error("InvalidState", _))
        ));
    }

    #[test]
    fn midcall_voice_upgrade_and_video_declined_rules() {
        let (calls, _) = calls();
        // Voice-initiated call upgrades cleanly once active.
        let voice =
            ok(calls.handle("call.invite", Some("a"), &json!({ "conversation_id": "dm-ana" })));
        let voice_id = voice["call_id"].as_str().unwrap().to_owned();
        assert_eq!(voice["video_offered"], false);
        assert_eq!(voice["video_negotiated"], false);
        calls.peer_answers(&voice_id);
        let upgraded = ok(calls.handle(
            "call.media.set_video",
            Some("a"),
            &json!({ "call_id": voice_id, "enabled": true }),
        ));
        assert_eq!(upgraded["video_offered"], false);
        assert_eq!(upgraded["video_negotiated"], true);
        assert_eq!(upgraded["local_video_enabled"], true);
        let status = ok(calls.handle(
            "call.transport.video_status",
            Some("a"),
            &json!({ "call_id": voice_id }),
        ));
        assert_eq!(status["code"], 0);
        ok(calls.handle("call.hangup", Some("a"), &json!({ "call_id": voice_id })));

        // Video-offered call answered audio-only refuses set_video(true).
        let declined = ok(calls.handle(
            "call.invite",
            Some("a"),
            &json!({ "conversation_id": "dm-ana", "video": true }),
        ));
        let declined_id = declined["call_id"].as_str().unwrap().to_owned();
        calls.peer_answers_audio_only(&declined_id);
        let active = calls.row(&declined_id).unwrap();
        assert_eq!(active["video_offered"], true);
        assert_eq!(active["video_negotiated"], false);
        assert!(matches!(
            calls.handle(
                "call.media.set_video",
                Some("a"),
                &json!({ "call_id": declined_id, "enabled": true }),
            ),
            Some(Reply::Error("InvalidState", _))
        ));
    }
}
