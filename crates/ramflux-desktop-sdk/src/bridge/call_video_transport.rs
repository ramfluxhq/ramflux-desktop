// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! Live 1:1 video call H.264 AVCC transport over `rf daemon` local bus
//! (`call.transport.video_submit`, `call.transport.video_take`,
//! `call.transport.video_status`, and `call.transport.set_video`).
//!
//! Frame metadata matches `RamfluxV2VideoFrame` (`frame_id`, `pts_us`,
//! `track_revision`, `config_revision`, `rotation` 0..=3, `flags` IDR=1/CONFIG=2).
//! Access units are encoded as unpadded base64url (`au_b64`), capped at
//! [`CALL_VIDEO_MAX_AU_BYTES`] (48,000 bytes). Raw video payloads are never logged.
//!
//! Non-blocking rules (`VIDEO-MEDIA-PLANE-03`):
//! - Minimum 25 ms PTS spacing between consecutive submitted frames; no 80 ms upper bound.
//! - Queue-full and keyframe-needed refusals never tear down voice transport.
//! - Advancing `keyframe_request_revision` or a keyframe-needed refusal marks
//!   `status.keyframe_needed = true` so the encoder emits an immediate IDR+CONFIG frame.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::time::Duration;

use parking_lot::Mutex;
use ramflux_desktop_core::{
    CALL_VIDEO_FLAG_CONFIG, CALL_VIDEO_FLAG_IDR, CALL_VIDEO_MAX_AU_BYTES, CALL_VIDEO_MAX_ROTATION,
    CALL_VIDEO_MIN_PTS_SPACING_US, CallId, CallVideoFrame, CallVideoStatus, CallVideoTransport,
};
use ramflux_protocol::{decode_base64url, encode_base64url};
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::bus::client::BusClient;
use crate::bus::{BusError, BusRequest};

/// Number of encoded video frames buffered in each direction.
const CHANNEL_CAPACITY: usize = 4;
/// Pump tick interval while video transport is active.
const PUMP_INTERVAL: Duration = Duration::from_millis(16);
/// Periodic `call.transport.video_status` poll cadence (100–250 ms).
const STATUS_POLL_INTERVAL: Duration = Duration::from_millis(150);
/// Maximum outbound video frames submitted per pump tick.
const MAX_SUBMIT_PER_TICK: usize = 2;

/// Local validation failure before submitting a video frame to the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoSubmitError {
    /// Access unit has zero bytes.
    AuEmpty,
    /// Access unit exceeds [`CALL_VIDEO_MAX_AU_BYTES`] (48,000 bytes).
    AuTooLarge(usize),
    /// Rotation is outside `0..=3`.
    InvalidRotation(u16),
    /// Consecutive PTS spacing is shorter than [`CALL_VIDEO_MIN_PTS_SPACING_US`] (25 ms).
    PtsSpacingTooShort {
        /// Previously accepted frame PTS in microseconds.
        prev_pts_us: u64,
        /// Candidate frame PTS in microseconds.
        pts_us: u64,
    },
}

/// Validates frame bounds and `VIDEO-MEDIA-PLANE-03` PTS lower bound (25 ms, no upper bound).
pub fn validate_video_frame(
    frame: &CallVideoFrame,
    last_pts_us: Option<u64>,
) -> Result<(), VideoSubmitError> {
    if frame.au.is_empty() {
        return Err(VideoSubmitError::AuEmpty);
    }
    if frame.au.len() > CALL_VIDEO_MAX_AU_BYTES {
        return Err(VideoSubmitError::AuTooLarge(frame.au.len()));
    }
    if frame.rotation > CALL_VIDEO_MAX_ROTATION {
        return Err(VideoSubmitError::InvalidRotation(frame.rotation));
    }
    if let Some(prev) = last_pts_us
        && (frame.pts_us < prev
            || frame.pts_us.saturating_sub(prev) < CALL_VIDEO_MIN_PTS_SPACING_US)
    {
        return Err(VideoSubmitError::PtsSpacingTooShort {
            prev_pts_us: prev,
            pts_us: frame.pts_us,
        });
    }
    Ok(())
}

/// Builds a `call.transport.video_submit` request for one H.264 AVCC access unit.
pub fn build_video_submit_request(
    account: Option<&str>,
    call_id: &str,
    frame: &CallVideoFrame,
) -> Result<BusRequest, VideoSubmitError> {
    validate_video_frame(frame, None)?;
    let au_b64 = encode_base64url(&frame.au);
    Ok(BusRequest::new(
        account,
        "call",
        "call.transport.video_submit",
        json!({
            "call_id": call_id,
            "frame_id": frame.frame_id,
            "pts_us": frame.pts_us,
            "track_revision": frame.track_revision,
            "config_revision": frame.config_revision,
            "rotation": frame.rotation,
            "flags": frame.flags,
            "au_b64": au_b64,
        }),
    ))
}

/// Builds a `call.transport.video_take` request.
pub fn build_video_take_request(account: Option<&str>, call_id: &str) -> BusRequest {
    BusRequest::new(account, "call", "call.transport.video_take", json!({ "call_id": call_id }))
}

/// Builds a `call.transport.video_status` request.
pub fn build_video_status_request(account: Option<&str>, call_id: &str) -> BusRequest {
    BusRequest::new(account, "call", "call.transport.video_status", json!({ "call_id": call_id }))
}

/// Builds a `call.transport.set_video` request.
pub fn build_set_video_request(account: Option<&str>, call_id: &str, enabled: bool) -> BusRequest {
    BusRequest::new(
        account,
        "call",
        "call.transport.set_video",
        json!({ "call_id": call_id, "enabled": enabled }),
    )
}

/// Maximum unpadded base64url length for a 48,000-byte access unit (`ceil(48_000 * 4 / 3)`).
const MAX_AU_B64_LEN: usize = 64_000;

/// Decodes one inbound H.264 AVCC frame from a `call.transport.video_take` answer.
pub fn decode_video_take_answer(answer: &Value) -> Option<CallVideoFrame> {
    let encoded = answer.get("au_b64").and_then(Value::as_str)?;
    if encoded.is_empty() || encoded.len() > MAX_AU_B64_LEN {
        return None;
    }
    let au = decode_base64url(encoded).ok()?;
    if au.is_empty() || au.len() > CALL_VIDEO_MAX_AU_BYTES {
        return None;
    }
    let rotation_u64 = answer.get("rotation").and_then(Value::as_u64).unwrap_or(0);
    let rotation = u16::try_from(rotation_u64).ok()?;
    if rotation > CALL_VIDEO_MAX_ROTATION {
        return None;
    }
    let flags = u16::try_from(answer.get("flags").and_then(Value::as_u64).unwrap_or(0)).ok()?;
    let track_revision =
        u32::try_from(answer.get("track_revision").and_then(Value::as_u64).unwrap_or(0)).ok()?;
    let config_revision =
        u32::try_from(answer.get("config_revision").and_then(Value::as_u64).unwrap_or(0)).ok()?;
    Some(CallVideoFrame {
        frame_id: answer.get("frame_id").and_then(Value::as_u64).unwrap_or(0),
        pts_us: answer.get("pts_us").and_then(Value::as_u64).unwrap_or(0),
        track_revision,
        config_revision,
        rotation,
        flags,
        au,
    })
}

/// Applies a `call.transport.video_status` response and tracks `keyframe_request_revision`.
pub fn apply_video_status(
    status: &Mutex<CallVideoStatus>,
    answer: &Value,
    last_keyframe_req: &mut u32,
) {
    let mut guard = status.lock();
    if let Some(bps) =
        answer.get("video_target_bps").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok())
    {
        guard.video_target_bps = bps;
    }
    if let Some(req_rev) = answer
        .get("keyframe_request_revision")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
    {
        if req_rev > *last_keyframe_req {
            *last_keyframe_req = req_rev;
            guard.keyframe_needed = true;
        }
        guard.keyframe_request_revision = req_rev;
    }
    if let Some(ack_rev) = answer
        .get("keyframe_ack_revision")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
    {
        guard.keyframe_ack_revision = ack_rev;
    }
}

fn is_keyframe_needed_error(error: &BusError) -> bool {
    match error {
        BusError::Daemon { code, message, .. } => {
            let code_lc = code.to_ascii_lowercase();
            let msg_lc = message.to_ascii_lowercase();
            code_lc.contains("keyframe") || msg_lc.contains("keyframe")
        }
        _ => false,
    }
}

fn is_queue_full_error(error: &BusError) -> bool {
    match error {
        BusError::Daemon { code, message, .. } => {
            let code_lc = code.to_ascii_lowercase();
            let msg_lc = message.to_ascii_lowercase();
            code_lc.contains("queue")
                || code_lc.contains("full")
                || code_lc.contains("backpressure")
                || msg_lc.contains("queue full")
                || msg_lc.contains("backpressure")
        }
        _ => false,
    }
}

/// Spawns the local-bus H.264 AVCC video transport pump for `call_id` on `account`.
///
/// Returns the [`CallVideoTransport`] handle and a shared stop flag so the scope
/// task can immediately tear down video transport on call end, lock, or switch.
pub(super) fn spawn(
    client: BusClient,
    account: String,
    call_id: CallId,
) -> (CallVideoTransport, Arc<AtomicBool>) {
    let (submit_tx, submit_rx) = sync_channel(CHANNEL_CAPACITY);
    let (receive_tx, receive_rx) = sync_channel(CHANNEL_CAPACITY);
    let status = Arc::new(Mutex::new(CallVideoStatus::default()));
    let stop = Arc::new(AtomicBool::new(false));

    let pump = Pump {
        client,
        account,
        call_id: call_id.as_str().to_owned(),
        submit_rx,
        receive_tx,
        status: status.clone(),
        stop: stop.clone(),
    };
    tokio::spawn(async move {
        pump.run().await;
    });

    let transport =
        CallVideoTransport { call_id, submit_tx, receive_rx, status, stop: stop.clone() };
    (transport, stop)
}

struct Pump {
    client: BusClient,
    account: String,
    call_id: String,
    submit_rx: Receiver<CallVideoFrame>,
    receive_tx: SyncSender<CallVideoFrame>,
    status: Arc<Mutex<CallVideoStatus>>,
    stop: Arc<AtomicBool>,
}

/// Validates `frame` against the previous accepted PTS on the same track,
/// resetting `last_pts_us` whenever `frame.track_revision` changes.
pub fn validate_video_frame_for_track(
    frame: &CallVideoFrame,
    last_track_revision: &mut Option<u32>,
    last_pts_us: &mut Option<u64>,
) -> Result<(), VideoSubmitError> {
    if *last_track_revision != Some(frame.track_revision) {
        *last_track_revision = Some(frame.track_revision);
        *last_pts_us = None;
    }
    validate_video_frame(frame, *last_pts_us)
}

impl Pump {
    async fn run(self) {
        let Self { client, account, call_id, submit_rx, receive_tx, status, stop } = self;
        let mut last_keyframe_req = 0_u32;
        let mut last_track_revision: Option<u32> = None;
        let mut last_pts_us: Option<u64> = None;

        let initial_req = build_video_status_request(Some(&account), &call_id);
        match client.call(&initial_req).await {
            Ok(answer) => apply_video_status(&status, &answer, &mut last_keyframe_req),
            Err(_) => {
                status.lock().closed = true;
                return;
            }
        }
        let mut last_status_poll = Instant::now();

        while !stop.load(Ordering::SeqCst) {
            if last_status_poll.elapsed() >= STATUS_POLL_INTERVAL {
                let status_req = build_video_status_request(Some(&account), &call_id);
                match client.call(&status_req).await {
                    Ok(answer) => apply_video_status(&status, &answer, &mut last_keyframe_req),
                    Err(err) if err.is_unknown_method() || err.is_connection_lost() => break,
                    Err(_) => {}
                }
                last_status_poll = Instant::now();
            }

            let mut disconnected = false;
            for _ in 0..MAX_SUBMIT_PER_TICK {
                match submit_rx.try_recv() {
                    Ok(frame) => {
                        if validate_video_frame_for_track(
                            &frame,
                            &mut last_track_revision,
                            &mut last_pts_us,
                        )
                        .is_err()
                        {
                            continue;
                        }
                        let Ok(req) = build_video_submit_request(Some(&account), &call_id, &frame)
                        else {
                            continue;
                        };
                        match client.call(&req).await {
                            Ok(_) => {
                                last_pts_us = Some(frame.pts_us);
                                let is_idr_config = (frame.flags & CALL_VIDEO_FLAG_IDR) != 0
                                    && (frame.flags & CALL_VIDEO_FLAG_CONFIG) != 0;
                                if is_idr_config {
                                    status.lock().keyframe_needed = false;
                                }
                            }
                            Err(err) if is_keyframe_needed_error(&err) => {
                                status.lock().keyframe_needed = true;
                            }
                            Err(err) if is_queue_full_error(&err) => {
                                // Non-blocking queue full refusal: drop frame without affecting voice.
                            }
                            Err(err) if err.is_unknown_method() || err.is_connection_lost() => {
                                disconnected = true;
                                break;
                            }
                            Err(_) => {}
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

            let take_req = build_video_take_request(Some(&account), &call_id);
            match client.call(&take_req).await {
                Ok(answer) => {
                    if let Some(frame) = decode_video_take_answer(&answer) {
                        let _ = receive_tx.try_send(frame);
                    }
                }
                Err(err) if err.is_unknown_method() || err.is_connection_lost() => break,
                Err(_) => {}
            }

            tokio::time::sleep(PUMP_INTERVAL).await;
        }

        status.lock().closed = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_frame(pts_us: u64, au_len: usize, rotation: u16, flags: u16) -> CallVideoFrame {
        CallVideoFrame {
            frame_id: 7,
            pts_us,
            track_revision: 1,
            config_revision: 2,
            rotation,
            flags,
            au: vec![0x00, 0x00, 0x00, 0x02, 0x65, 0x88].into_iter().cycle().take(au_len).collect(),
        }
    }

    #[test]
    fn video_submit_validates_48000_byte_cap_and_rotation_bounds() {
        let ok_frame = sample_frame(
            100_000,
            CALL_VIDEO_MAX_AU_BYTES,
            CALL_VIDEO_MAX_ROTATION,
            CALL_VIDEO_FLAG_IDR | CALL_VIDEO_FLAG_CONFIG,
        );
        let req = build_video_submit_request(Some("acct-1"), "call-1", &ok_frame)
            .expect("exact 48,000 byte AU and rotation 3 must succeed");
        assert_eq!(req.method, "call.transport.video_submit");
        assert_eq!(req.body["rotation"], 3);
        assert_eq!(req.body["flags"], 3);
        let au_b64 = req.body["au_b64"].as_str().expect("au_b64");
        assert!(!au_b64.contains('='), "must be unpadded base64url");

        let too_large = sample_frame(200_000, CALL_VIDEO_MAX_AU_BYTES + 1, 0, CALL_VIDEO_FLAG_IDR);
        assert_eq!(
            build_video_submit_request(Some("acct-1"), "call-1", &too_large).unwrap_err(),
            VideoSubmitError::AuTooLarge(CALL_VIDEO_MAX_AU_BYTES + 1)
        );

        let bad_rot = sample_frame(200_000, 64, 4, CALL_VIDEO_FLAG_IDR);
        assert_eq!(
            build_video_submit_request(Some("acct-1"), "call-1", &bad_rot).unwrap_err(),
            VideoSubmitError::InvalidRotation(4)
        );
    }

    #[test]
    fn pts_enforces_25ms_lower_bound_with_no_80ms_upper_bound() {
        let f1 = sample_frame(1_000_000, 32, 0, CALL_VIDEO_FLAG_IDR);
        assert!(validate_video_frame(&f1, None).is_ok());

        // 24.999 ms spacing must be rejected.
        let too_soon = sample_frame(1_024_999, 32, 0, 0);
        assert_eq!(
            validate_video_frame(&too_soon, Some(1_000_000)),
            Err(VideoSubmitError::PtsSpacingTooShort { prev_pts_us: 1_000_000, pts_us: 1_024_999 })
        );

        // Exact 25 ms spacing must be accepted.
        let exact_25ms = sample_frame(1_025_000, 32, 0, 0);
        assert!(validate_video_frame(&exact_25ms, Some(1_000_000)).is_ok());

        // Long pause (e.g. 5 seconds >> 80 ms) must be accepted (no upper bound).
        let after_pause =
            sample_frame(6_000_000, 32, 0, CALL_VIDEO_FLAG_IDR | CALL_VIDEO_FLAG_CONFIG);
        assert!(validate_video_frame(&after_pause, Some(1_000_000)).is_ok());
    }

    #[test]
    fn keyframe_request_revision_advancing_sets_keyframe_needed() {
        let status = Mutex::new(CallVideoStatus::default());
        let mut last_req = 0_u32;

        apply_video_status(
            &status,
            &json!({
                "video_target_bps": 1_200_000,
                "keyframe_request_revision": 1,
                "keyframe_ack_revision": 0
            }),
            &mut last_req,
        );
        {
            let guard = status.lock();
            assert_eq!(guard.video_target_bps, 1_200_000);
            assert_eq!(guard.keyframe_request_revision, 1);
            assert!(guard.keyframe_needed);
        }

        // Clearing after encoder submits IDR+CONFIG; same revision does not re-trigger.
        status.lock().keyframe_needed = false;
        apply_video_status(
            &status,
            &json!({
                "video_target_bps": 900_000,
                "keyframe_request_revision": 1,
                "keyframe_ack_revision": 1
            }),
            &mut last_req,
        );
        assert!(!status.lock().keyframe_needed);

        // Next revision advances -> triggers keyframe_needed again.
        apply_video_status(
            &status,
            &json!({
                "video_target_bps": 900_000,
                "keyframe_request_revision": 2,
                "keyframe_ack_revision": 1
            }),
            &mut last_req,
        );
        assert!(status.lock().keyframe_needed);
        assert_eq!(last_req, 2);
    }

    #[test]
    fn video_take_decoder_enforces_size_and_rotation_bounds() {
        let valid_au = encode_base64url([0x00, 0x00, 0x00, 0x01, 0x65]);
        let decoded = decode_video_take_answer(&json!({
            "frame_id": 42,
            "pts_us": 250_000,
            "track_revision": 2,
            "config_revision": 3,
            "rotation": 2,
            "flags": 3,
            "au_b64": valid_au,
        }))
        .expect("valid take answer");
        assert_eq!(decoded.frame_id, 42);
        assert_eq!(decoded.rotation, 2);
        assert_eq!(decoded.flags, 3);
        assert_eq!(decoded.au, vec![0x00, 0x00, 0x00, 0x01, 0x65]);

        // Rotation > 3 rejected.
        assert!(
            decode_video_take_answer(&json!({
                "rotation": 4,
                "au_b64": encode_base64url([1, 2, 3, 4]),
            }))
            .is_none()
        );

        // AU > 48,000 bytes rejected.
        let oversized = encode_base64url(vec![0xAA_u8; CALL_VIDEO_MAX_AU_BYTES + 1]);
        assert!(decode_video_take_answer(&json!({ "rotation": 0, "au_b64": oversized })).is_none());

        // Encoded au_b64 > 64,000 chars rejected before decode.
        let huge_encoded = "A".repeat(MAX_AU_B64_LEN + 1);
        assert!(
            decode_video_take_answer(&json!({ "rotation": 0, "au_b64": huge_encoded })).is_none()
        );
        assert!(decode_video_take_answer(&json!({ "rotation": 0, "au_b64": "" })).is_none());
    }

    #[test]
    fn track_revision_change_resets_pts_spacing_guard() {
        let mut last_track: Option<u32> = None;
        let mut last_pts: Option<u64> = None;

        // Track 1: accept PTS 1_000_000, reject PTS 1_010_000 (< 25 ms).
        let f1 = sample_frame(1_000_000, 32, 0, CALL_VIDEO_FLAG_IDR | CALL_VIDEO_FLAG_CONFIG);
        assert!(validate_video_frame_for_track(&f1, &mut last_track, &mut last_pts).is_ok());
        last_pts = Some(f1.pts_us);

        let too_soon = sample_frame(1_010_000, 32, 0, 0);
        assert!(matches!(
            validate_video_frame_for_track(&too_soon, &mut last_track, &mut last_pts),
            Err(VideoSubmitError::PtsSpacingTooShort { .. })
        ));

        // Track restarts (track_revision advances 1 -> 2) with PTS reset to 0: must succeed!
        let mut restarted = sample_frame(0, 32, 0, CALL_VIDEO_FLAG_IDR | CALL_VIDEO_FLAG_CONFIG);
        restarted.track_revision = 2;
        assert!(validate_video_frame_for_track(&restarted, &mut last_track, &mut last_pts).is_ok());
        assert_eq!(last_track, Some(2));
        assert_eq!(last_pts, None);
    }
}
