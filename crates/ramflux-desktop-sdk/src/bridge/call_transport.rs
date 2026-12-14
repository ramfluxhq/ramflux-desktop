// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Live 1:1 voice call PCM transport over `rf daemon` local bus
//! (`call.transport.push_pcm`, `call.transport.take_pcm`,
//! `call.transport.status`, and `call.transport.close`).
//!
//! Each frame is 960 signed native-endian `i16` mono samples at 48 kHz
//! (20 ms = 1,920 bytes), encoded as unpadded base64url (`pcm_b64`).
//! PCM payloads are never logged.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::time::Duration;

use parking_lot::Mutex;
use ramflux_desktop_core::{CALL_PCM_SAMPLES, CallId, CallTransport, CallTransportStats, PcmFrame};
use ramflux_protocol::{decode_base64url, encode_base64url};
use serde_json::{Value, json};

use crate::bus::client::BusClient;
use crate::bus::{BusError, BusRequest};

/// Number of 20 ms frames buffered in each direction (160 ms).
const CHANNEL_CAPACITY: usize = 8;
/// Pump tick interval while a call is active.
const PUMP_INTERVAL: Duration = Duration::from_millis(10);
/// Initial backoff while waiting for voice transport readiness or gateway hold.
const HOLD_BACKOFF_MIN: Duration = Duration::from_millis(50);
/// Maximum backoff while waiting for voice transport readiness or gateway hold.
const HOLD_BACKOFF_MAX: Duration = Duration::from_millis(200);
/// Maximum outbound frames sent per pump tick so playback is never starved.
const MAX_PUSH_PER_TICK: usize = 4;
/// Maximum inbound frames drained per pump tick to prevent receive queue buildup.
const MAX_TAKE_PER_TICK: usize = 4;
/// Exact byte length of one 20 ms 48 kHz mono `i16` PCM frame.
const FRAME_BYTES: usize = CALL_PCM_SAMPLES * 2;

/// Whether a bus error represents a transient voice transport hold or readiness gap
/// (`not_ready`, `Unavailable`, `InboundPending`, `call is not active`, `gateway_hold`,
/// `media_held`, or a single request timeout) where the pump must pause and poll
/// `call.transport.status` instead of closing the transport.
pub(crate) fn is_transient_voice_error(error: &BusError) -> bool {
    match error {
        BusError::Timeout => true,
        BusError::Daemon { code, message, reason_code, .. } => {
            let code_lc = code.to_ascii_lowercase();
            let msg_lc = message.to_ascii_lowercase();
            let reason_lc = reason_code.as_deref().map(str::to_ascii_lowercase);
            let is_transient_token = |token: &str| {
                matches!(
                    token,
                    "unavailable"
                        | "not_ready"
                        | "inboundpending"
                        | "inbound_pending"
                        | "gateway_hold"
                        | "media_held"
                )
            };
            is_transient_token(&code_lc)
                || reason_lc.as_deref().is_some_and(is_transient_token)
                || msg_lc.contains("not_ready")
                || msg_lc.contains("not ready")
                || msg_lc.contains("inboundpending")
                || msg_lc.contains("inbound_pending")
                || msg_lc.contains("inbound pending")
                || msg_lc.contains("call is not active")
                || msg_lc.contains("gateway_hold")
                || msg_lc.contains("gateway hold")
                || msg_lc.contains("media_held")
                || msg_lc.contains("media held")
                || msg_lc.contains("unavailable")
        }
        BusError::Transport(_) => false,
    }
}

/// Encodes one 20 ms mono PCM frame into unpadded base64url native-endian bytes.
pub(crate) fn encode_pcm_b64(frame: &PcmFrame) -> String {
    let mut bytes = Vec::with_capacity(FRAME_BYTES);
    for sample in frame {
        bytes.extend_from_slice(&sample.to_ne_bytes());
    }
    encode_base64url(bytes)
}

/// Decodes an unpadded base64url native-endian PCM payload into one 20 ms frame.
pub(crate) fn decode_pcm_b64(encoded: &str) -> Option<PcmFrame> {
    let bytes = decode_base64url(encoded).ok()?;
    if bytes.len() != FRAME_BYTES {
        return None;
    }
    let mut frame = [0_i16; CALL_PCM_SAMPLES];
    for (index, sample) in frame.iter_mut().enumerate() {
        let start = index * 2;
        let pair: [u8; 2] = bytes.get(start..start + 2)?.try_into().ok()?;
        *sample = i16::from_ne_bytes(pair);
    }
    Some(frame)
}

fn update_stats(stats: &Mutex<CallTransportStats>, answer: &Value) {
    let mut guard = stats.lock();
    if let Some(connection) = answer.get("connection").and_then(Value::as_str) {
        guard.connection = connection.to_owned();
    }
    if let Some(epoch) = answer.get("epoch").and_then(Value::as_u64) {
        guard.epoch = epoch;
    }
    if let Some(sent) = answer.get("sent").and_then(Value::as_u64) {
        guard.sent = sent;
    }
    if let Some(decoded) = answer.get("decoded").and_then(Value::as_u64) {
        guard.decoded = decoded;
    }
    if let Some(rtt) = answer.get("ice_rtt_ms").and_then(Value::as_u64) {
        guard.ice_rtt_ms = Some(rtt);
    }
    if let Some(lost) = answer.get("packets_lost").and_then(Value::as_u64) {
        guard.packets_lost = lost;
    }
    if let Some(concealed) = answer.get("concealed").and_then(Value::as_u64) {
        guard.concealed = concealed;
    }
    if let Some(overflow) = answer.get("overflow").and_then(Value::as_u64) {
        guard.overflow = overflow;
    }
}

/// Spawns the local-bus PCM transport pump for `call_id` on `account`.
///
/// Returns the [`CallTransport`] handle for the audio driver and a shared
/// stop flag so the scope task can also tear down the transport when the
/// call ends or the account locks/switches.
pub(super) fn spawn(
    client: BusClient,
    account: String,
    call_id: CallId,
) -> (CallTransport, Arc<AtomicBool>) {
    let (capture_tx, capture_rx) = sync_channel(CHANNEL_CAPACITY);
    let (playback_tx, playback_rx) = sync_channel(CHANNEL_CAPACITY);
    let stats = Arc::new(Mutex::new(CallTransportStats::default()));
    let stop = Arc::new(AtomicBool::new(false));

    let pump = Pump {
        client,
        account,
        call_id: call_id.as_str().to_owned(),
        capture_rx,
        playback_tx,
        stats: stats.clone(),
        stop: stop.clone(),
    };
    tokio::spawn(async move {
        pump.run().await;
    });

    let transport = CallTransport { call_id, capture_tx, playback_rx, stats, stop: stop.clone() };
    (transport, stop)
}

struct Pump {
    client: BusClient,
    account: String,
    call_id: String,
    capture_rx: Receiver<PcmFrame>,
    playback_tx: SyncSender<PcmFrame>,
    stats: Arc<Mutex<CallTransportStats>>,
    stop: Arc<AtomicBool>,
}

impl Pump {
    async fn run(self) {
        let Self { client, account, call_id, capture_rx, playback_tx, stats, stop } = self;
        let status_req = BusRequest::new(
            Some(&account),
            "call",
            "call.transport.status",
            json!({ "call_id": call_id }),
        );
        let take_req = BusRequest::new(
            Some(&account),
            "call",
            "call.transport.take_pcm",
            json!({ "call_id": call_id }),
        );
        let mut held = true;
        let mut hold_backoff = HOLD_BACKOFF_MIN;
        let mut close_on_exit = false;

        while !stop.load(Ordering::SeqCst) {
            if held {
                match client.call(&status_req).await {
                    Ok(answer) => {
                        update_stats(&stats, &answer);
                        held = false;
                        hold_backoff = HOLD_BACKOFF_MIN;
                    }
                    Err(err) if is_transient_voice_error(&err) => {
                        tokio::time::sleep(hold_backoff).await;
                        hold_backoff = (hold_backoff * 2).min(HOLD_BACKOFF_MAX);
                        continue;
                    }
                    Err(_) => break,
                }
            }

            let mut fatal = false;
            for _ in 0..MAX_PUSH_PER_TICK {
                match capture_rx.try_recv() {
                    Ok(frame) => {
                        let pcm_b64 = encode_pcm_b64(&frame);
                        let req = BusRequest::new(
                            Some(&account),
                            "call",
                            "call.transport.push_pcm",
                            json!({ "call_id": call_id, "pcm_b64": pcm_b64 }),
                        );
                        match client.call(&req).await {
                            Ok(answer) => update_stats(&stats, &answer),
                            Err(err) if is_transient_voice_error(&err) => {
                                held = true;
                                hold_backoff = HOLD_BACKOFF_MIN;
                                break;
                            }
                            Err(_) => {
                                fatal = true;
                                break;
                            }
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        close_on_exit = true;
                        fatal = true;
                        break;
                    }
                }
            }
            if fatal || stop.load(Ordering::SeqCst) {
                break;
            }
            if held {
                tokio::time::sleep(hold_backoff).await;
                hold_backoff = (hold_backoff * 2).min(HOLD_BACKOFF_MAX);
                continue;
            }

            for _ in 0..MAX_TAKE_PER_TICK {
                match client.call(&take_req).await {
                    Ok(answer) => {
                        update_stats(&stats, &answer);
                        if let Some(encoded) = answer.get("pcm_b64").and_then(Value::as_str) {
                            if let Some(frame) = decode_pcm_b64(encoded) {
                                let _ = playback_tx.try_send(frame);
                            }
                        } else {
                            break;
                        }
                    }
                    Err(err) if is_transient_voice_error(&err) => {
                        held = true;
                        hold_backoff = HOLD_BACKOFF_MIN;
                        break;
                    }
                    Err(_) => {
                        fatal = true;
                        break;
                    }
                }
            }
            if fatal || stop.load(Ordering::SeqCst) {
                break;
            }
            if held {
                tokio::time::sleep(hold_backoff).await;
                hold_backoff = (hold_backoff * 2).min(HOLD_BACKOFF_MAX);
                continue;
            }

            tokio::time::sleep(PUMP_INTERVAL).await;
        }

        stats.lock().closed = true;
        if stop.load(Ordering::SeqCst) || close_on_exit {
            let close_req = BusRequest::new(
                Some(&account),
                "call",
                "call.transport.close",
                json!({ "call_id": call_id }),
            );
            let _ = client.call(&close_req).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_base64url_round_trips_exact_960_samples() {
        let mut frame = [0_i16; CALL_PCM_SAMPLES];
        for (i, sample) in frame.iter_mut().enumerate() {
            *sample = (i as i16).wrapping_mul(31).wrapping_sub(12_000);
        }
        let encoded = encode_pcm_b64(&frame);
        assert!(!encoded.contains('='), "must be unpadded base64url");
        assert!(!encoded.contains('+') && !encoded.contains('/'), "must be base64url");
        let decoded = decode_pcm_b64(&encoded).expect("decode valid frame");
        assert_eq!(decoded, frame);
    }

    #[test]
    fn decode_rejects_short_pcm_payload() {
        let short = encode_base64url([0_u8; 100]);
        assert!(decode_pcm_b64(&short).is_none());
    }

    #[test]
    fn update_stats_accepts_additive_candidate_type_fields() {
        let stats = Mutex::new(CallTransportStats::default());
        update_stats(
            &stats,
            &json!({
                "connection": "connected",
                "epoch": 2,
                "sent": 40,
                "decoded": 38,
                "ice_rtt_ms": 24,
                "packets_lost": 1,
                "concealed": 0,
                "overflow": 0,
                "local_candidate_type": "srflx",
                "remote_candidate_type": "relay",
            }),
        );
        {
            let guard = stats.lock();
            assert_eq!(guard.connection, "connected");
            assert_eq!(guard.epoch, 2);
            assert_eq!(guard.sent, 40);
            assert_eq!(guard.decoded, 38);
            assert_eq!(guard.ice_rtt_ms, Some(24));
            assert_eq!(guard.packets_lost, 1);
        }
        update_stats(
            &stats,
            &json!({
                "connection": "connecting",
                "local_candidate_type": null,
                "remote_candidate_type": null,
            }),
        );
        assert_eq!(stats.lock().connection, "connecting");
    }

    #[test]
    fn transient_voice_error_classifier_matches_hold_and_not_ready_variants() {
        for err in [
            BusError::Timeout,
            BusError::daemon("Unavailable", "media gateway temporarily unavailable"),
            BusError::daemon("not_ready", "transport not_ready"),
            BusError::daemon("InboundPending", "inbound call pending"),
            BusError::daemon("LocalBus", "voice transport: call is not active"),
            BusError::daemon("LocalBus", "voice transport: gateway_hold"),
            BusError::daemon("LocalBus", "voice transport: media_held"),
        ] {
            assert!(is_transient_voice_error(&err), "must be transient: {err:?}");
        }
        assert!(!is_transient_voice_error(&BusError::Transport("broken pipe".to_owned())));
        assert!(!is_transient_voice_error(&BusError::daemon("NotFound", "call not found")));
    }

    #[tokio::test]
    async fn pump_survives_initial_not_ready_and_mid_call_gateway_hold_without_closing() {
        use std::sync::atomic::AtomicUsize;

        use ramflux_desktop_test::fake_bus::{FakeBus, Reply, socket_path};

        use crate::bus::deadline::Deadlines;

        let path = socket_path("voice-pump-hold");
        let status_calls = Arc::new(AtomicUsize::new(0));
        let push_calls = Arc::new(AtomicUsize::new(0));
        let close_calls = Arc::new(AtomicUsize::new(0));
        let phase = Arc::new(AtomicUsize::new(0));
        // Phase 0: initial status returns not_ready twice, then ready (moves to phase 1).
        // Phase 1: first push_pcm succeeds, second push_pcm hits gateway_hold (moves to phase 2).
        // Phase 2: status returns gateway_hold once, then ready (moves to phase 3).
        // Phase 3: push_pcm and take_pcm succeed normally.
        let s_calls = status_calls.clone();
        let p_calls = push_calls.clone();
        let c_calls = close_calls.clone();
        let ph = phase.clone();
        let sample_reply_b64 = encode_pcm_b64(&[7_i16; CALL_PCM_SAMPLES]);

        let fake = FakeBus::start(&path, move |method, _, _| match method {
            "call.transport.status" => {
                let n = s_calls.fetch_add(1, Ordering::SeqCst);
                let cur = ph.load(Ordering::SeqCst);
                if cur == 0 && n < 2 {
                    Reply::Error("Unavailable", "not_ready".to_owned())
                } else if cur == 0 {
                    ph.store(1, Ordering::SeqCst);
                    Reply::Ok(json!({ "connection": "connected", "epoch": 1 }))
                } else if cur == 2 && n < 4 {
                    Reply::Error("LocalBus", "voice transport: gateway_hold".to_owned())
                } else {
                    if cur == 2 {
                        ph.store(3, Ordering::SeqCst);
                    }
                    Reply::Ok(json!({ "connection": "connected", "epoch": 2 }))
                }
            }
            "call.transport.push_pcm" => {
                let n = p_calls.fetch_add(1, Ordering::SeqCst);
                if n == 1 && ph.load(Ordering::SeqCst) == 1 {
                    ph.store(2, Ordering::SeqCst);
                    Reply::Error("LocalBus", "voice transport: gateway_hold".to_owned())
                } else {
                    Reply::Ok(json!({ "connection": "connected", "sent": n + 1 }))
                }
            }
            "call.transport.take_pcm" => {
                if ph.load(Ordering::SeqCst) == 3 {
                    Reply::Ok(json!({
                        "connection": "connected",
                        "decoded": 1,
                        "pcm_b64": sample_reply_b64,
                    }))
                } else {
                    Reply::Ok(json!({ "connection": "connected", "pcm_b64": Value::Null }))
                }
            }
            "call.transport.close" => {
                c_calls.fetch_add(1, Ordering::SeqCst);
                Reply::Ok(json!({ "closed": true }))
            }
            _ => Reply::Ok(json!({})),
        });

        let client = BusClient::new(
            path,
            Duration::from_secs(5),
            Deadlines::uniform(Duration::from_secs(5)),
        );
        let (transport, stop) = spawn(client, "acct-1".to_owned(), CallId::new("call-hold"));

        // Send 3 outbound frames: #1 succeeds, #2 triggers mid-call gateway_hold,
        // #3 succeeds after recovery.
        transport.capture_tx.send([1_i16; CALL_PCM_SAMPLES]).expect("frame 1");
        transport.capture_tx.send([2_i16; CALL_PCM_SAMPLES]).expect("frame 2");
        transport.capture_tx.send([3_i16; CALL_PCM_SAMPLES]).expect("frame 3");

        // Wait for recovery into phase 3 and inbound PCM delivery.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut received = None;
        while tokio::time::Instant::now() < deadline {
            if let Ok(frame) = transport.playback_rx.try_recv() {
                received = Some(frame);
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(received, Some([7_i16; CALL_PCM_SAMPLES]), "PCM resumed after transient holds");
        assert!(!transport.stats.lock().closed, "pump stayed open across holds");
        assert_eq!(
            close_calls.load(Ordering::SeqCst),
            0,
            "call.transport.close must NEVER be called on transient errors"
        );
        assert!(push_calls.load(Ordering::SeqCst) >= 3);

        // Explicit stop triggers call.transport.close.
        stop.store(true, Ordering::SeqCst);
        drop(transport);
        let close_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < close_deadline
            && close_calls.load(Ordering::SeqCst) == 0
        {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(close_calls.load(Ordering::SeqCst), 1, "explicit stop closes transport");
        fake.shutdown();
    }

    #[tokio::test]
    async fn pump_drains_multiple_inbound_pcm_frames_per_tick() {
        use std::sync::atomic::AtomicUsize;

        use ramflux_desktop_test::fake_bus::{FakeBus, Reply, socket_path};

        use crate::bus::deadline::Deadlines;

        let path = socket_path("voice-pump-drain");
        let queued = Arc::new(AtomicUsize::new(3));
        let q = queued.clone();
        let fake = FakeBus::start(&path, move |method, _, _| match method {
            "call.transport.status" => Reply::Ok(json!({ "connection": "connected" })),
            "call.transport.take_pcm" => {
                let remaining = q.load(Ordering::SeqCst);
                if remaining > 0
                    && q.compare_exchange(
                        remaining,
                        remaining - 1,
                        Ordering::SeqCst,
                        Ordering::SeqCst,
                    )
                    .is_ok()
                {
                    let sample = i16::try_from(remaining).unwrap_or(1);
                    Reply::Ok(json!({
                        "connection": "connected",
                        "pcm_b64": encode_pcm_b64(&[sample; CALL_PCM_SAMPLES]),
                    }))
                } else {
                    Reply::Ok(json!({ "connection": "connected", "pcm_b64": Value::Null }))
                }
            }
            "call.transport.close" => Reply::Ok(json!({ "closed": true })),
            _ => Reply::Ok(json!({})),
        });

        let client = BusClient::new(
            path,
            Duration::from_secs(5),
            Deadlines::uniform(Duration::from_secs(5)),
        );
        let (transport, stop) = spawn(client, "acct-1".to_owned(), CallId::new("call-drain"));

        let mut got = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while got.len() < 3 && tokio::time::Instant::now() < deadline {
            if let Ok(frame) = transport.playback_rx.try_recv() {
                got.push(frame[0]);
            } else {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        assert_eq!(got, vec![3, 2, 1], "all 3 queued frames drained in order");
        stop.store(true, Ordering::SeqCst);
        drop(transport);
        fake.shutdown();
    }
}
