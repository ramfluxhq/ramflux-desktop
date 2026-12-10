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

use crate::bus::BusRequest;
use crate::bus::client::BusClient;

/// Number of 20 ms frames buffered in each direction (160 ms).
const CHANNEL_CAPACITY: usize = 8;
/// Pump tick interval while a call is active.
const PUMP_INTERVAL: Duration = Duration::from_millis(10);
/// Maximum outbound frames sent per pump tick so playback is never starved.
const MAX_PUSH_PER_TICK: usize = 4;
/// Exact byte length of one 20 ms 48 kHz mono `i16` PCM frame.
const FRAME_BYTES: usize = CALL_PCM_SAMPLES * 2;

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
        match client.call(&status_req).await {
            Ok(answer) => update_stats(&stats, &answer),
            Err(_) => {
                stats.lock().closed = true;
                return;
            }
        }

        while !stop.load(Ordering::SeqCst) {
            let mut disconnected = false;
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
                            Err(_) => {
                                disconnected = true;
                                break;
                            }
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
            if disconnected || stop.load(Ordering::SeqCst) {
                break;
            }

            let take_req = BusRequest::new(
                Some(&account),
                "call",
                "call.transport.take_pcm",
                json!({ "call_id": call_id }),
            );
            match client.call(&take_req).await {
                Ok(answer) => {
                    update_stats(&stats, &answer);
                    if let Some(encoded) = answer.get("pcm_b64").and_then(Value::as_str)
                        && let Some(frame) = decode_pcm_b64(encoded)
                    {
                        let _ = playback_tx.try_send(frame);
                    }
                }
                Err(_) => break,
            }

            tokio::time::sleep(PUMP_INTERVAL).await;
        }

        stats.lock().closed = true;
        let close_req = BusRequest::new(
            Some(&account),
            "call",
            "call.transport.close",
            json!({ "call_id": call_id }),
        );
        let _ = client.call(&close_req).await;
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
}
