// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Live 1:1 video call H.264 AVCC transport over `rf daemon` local bus
//! (`call.transport.video_submit`, `call.transport.video_take`,
//! `call.transport.video_status`, and `call.media.set_video`).
//!
//! Wire framing matches Core `crates/ramflux-sdk/src/bus/media/video.rs`:
//! - `call.transport.video_submit`: `{ call_id, frame: { version: 1, frame_id: "<u64>",
//!   pts_us: "<u64>", track_revision, config_revision, rotation: 0..=3, flags: 0..=3,
//!   reserved: 0 }, au_base64 }` -> `{ code }`.
//! - `call.transport.video_take`: `{ call_id, capacity: 48000 }` ->
//!   `{ code, written, frame, au_base64 }`.
//! - `call.transport.video_status`: `{ call_id }` ->
//!   `{ code, video_target_bps, keyframe_request_revision, keyframe_ack_revision }`.
//! - `call.media.set_video`: `{ call_id, enabled }` -> live call row.
//!
//! Raw video payloads (`au_base64`) are never logged.
//!
//! Non-blocking rules (`VIDEO-MEDIA-PLANE-03` & `docs/voice-calls.md`):
//! - Core's video cadence expects consecutive input timestamps 25–80 ms apart
//!   (25,000–80,000 us, covering nominal 15–30 fps with capture-clock jitter).
//!   Local validation enforces the 25 ms minimum floor; sustained capture targets
//!   15–30 fps, and a pause exceeding 80 ms drops its final AU and restarts
//!   cadence via `set_video(false)` -> `set_video(true)` + SPS/PPS+IDR.
//! - Finalized numeric codes (`0` admitted, `9` / `not_ready`, `32` dropped -> IDR,
//!   `33` keyframeNeeded -> IDR, `34` tooFast, `35` invalidFrame, `36` notEnabled,
//!   `37` handleClosed -> retryable before first admission, stops pump once admitted,
//!   `38` busy, `39` bandwidthLimited -> IDR) never tear down voice transport.
//! - Advancing `keyframe_request_revision` or an IDR-requesting refusal (`32`, `33`, `39`)
//!   marks `status.keyframe_needed = true` so the encoder emits an immediate IDR+CONFIG frame.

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
/// Bounded startup retry window when `HandleClosed` (`37`) races with handle creation
/// on consecutive video calls before the first admitted status.
const STARTUP_RETRY_WINDOW: Duration = Duration::from_secs(10);
/// Initial backoff when retrying startup `HandleClosed` (`37`).
const STARTUP_RETRY_MIN: Duration = Duration::from_millis(50);
/// Maximum backoff when retrying startup `HandleClosed` (`37`).
const STARTUP_RETRY_MAX: Duration = Duration::from_millis(200);
/// Maximum outbound video frames submitted per pump tick.
const MAX_SUBMIT_PER_TICK: usize = 2;
/// Wire frame header version expected by Core (`RAMFLUX_V2_VIDEO_FRAME_VERSION`).
const VIDEO_FRAME_VERSION: u32 = 1;
/// Mask of known frame flags (bit 0 = IDR, bit 1 = CONFIG).
const VIDEO_KNOWN_FLAGS: u16 = CALL_VIDEO_FLAG_IDR | CALL_VIDEO_FLAG_CONFIG;
/// Maximum unpadded base64url length for a 48,000-byte access unit (`ceil(48_000 / 3) * 4`).
const MAX_AU_B64_LEN: usize = CALL_VIDEO_MAX_AU_BYTES.div_ceil(3) * 4;

/// Finalized numeric result code returned in `response.body.code` by
/// `call.transport.video_submit`, `call.transport.video_take`, and
/// `call.transport.video_status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoTransportCode {
    /// `0`: operation admitted (`video_take` may still report an empty queue).
    Admitted,
    /// `9`: transport or media not ready yet (`TransportUnavailable` / `not_ready`).
    NotReady,
    /// `32`: bounded send queue full; encoder should emit an IDR next.
    Dropped,
    /// `33`: prediction frame requires parameter sets and an IDR first.
    KeyframeNeeded,
    /// `34`: frame is closer than 25 ms to the last admitted input.
    TooFast,
    /// `35`: invalid AVCC, metadata, revision, or non-increasing identity/PTS.
    InvalidFrame,
    /// `36`: the owner has not enabled the requested video direction.
    NotEnabled,
    /// `37`: the media handle has been retired or superseded; stop the pump.
    HandleClosed,
    /// `38`: short control transition in progress; no frame was queued.
    Busy,
    /// `39`: access unit exceeds currently available media budget; emit an IDR next.
    BandwidthLimited,
    /// Any other numeric code (such as `1` for invalid argument / buffer too small).
    Other(i32),
}

impl VideoTransportCode {
    /// Maps a numeric wire code into [`VideoTransportCode`].
    #[must_use]
    pub const fn from_code(code: i32) -> Self {
        match code {
            0 => Self::Admitted,
            9 => Self::NotReady,
            32 => Self::Dropped,
            33 => Self::KeyframeNeeded,
            34 => Self::TooFast,
            35 => Self::InvalidFrame,
            36 => Self::NotEnabled,
            37 => Self::HandleClosed,
            38 => Self::Busy,
            39 => Self::BandwidthLimited,
            other => Self::Other(other),
        }
    }

    /// Whether this refusal asks the encoder to emit an immediate IDR+CONFIG frame.
    #[must_use]
    pub const fn requests_idr(self) -> bool {
        matches!(self, Self::Dropped | Self::KeyframeNeeded | Self::BandwidthLimited)
    }

    /// Whether this code means the media handle is closed and the video pump must stop.
    #[must_use]
    pub const fn stops_pump(self) -> bool {
        matches!(self, Self::HandleClosed)
    }

    /// Whether this code is a transient readiness refusal that should keep the pump alive.
    #[must_use]
    pub const fn is_transient_not_ready(self) -> bool {
        matches!(self, Self::NotReady | Self::NotEnabled | Self::Busy)
    }
}

/// Parses `response.body.code` from a `call.transport.video_*` reply.
#[must_use]
pub fn parse_video_code(answer: &Value) -> Option<VideoTransportCode> {
    let raw = answer.get("code")?.as_i64()?;
    let code = i32::try_from(raw).ok()?;
    Some(VideoTransportCode::from_code(code))
}

/// Local validation failure before submitting a video frame to the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoSubmitError {
    /// Access unit has zero bytes.
    AuEmpty,
    /// Access unit exceeds [`CALL_VIDEO_MAX_AU_BYTES`] (48,000 bytes).
    AuTooLarge(usize),
    /// Rotation is outside `0..=3`.
    InvalidRotation(u16),
    /// Flags contain bits outside `IDR | CONFIG` (`0..=3`).
    InvalidFlags(u16),
    /// Consecutive PTS spacing is shorter than [`CALL_VIDEO_MIN_PTS_SPACING_US`] (25 ms).
    PtsSpacingTooShort {
        /// Previously accepted frame PTS in microseconds.
        prev_pts_us: u64,
        /// Candidate frame PTS in microseconds.
        pts_us: u64,
    },
}

/// Validates frame bounds and enforces Core's 25 ms minimum PTS floor
/// (within Core's 25–80 ms nominal 15–30 fps cadence; pauses over 80 ms drop their
/// final AU and restart via `set_video(false)` -> `set_video(true)` + SPS/PPS+IDR).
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
    if frame.flags & !VIDEO_KNOWN_FLAGS != 0 {
        return Err(VideoSubmitError::InvalidFlags(frame.flags));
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
    let au_base64 = encode_base64url(&frame.au);
    Ok(BusRequest::new(
        account,
        "call",
        "call.transport.video_submit",
        json!({
            "call_id": call_id,
            "frame": {
                "version": VIDEO_FRAME_VERSION,
                "frame_id": frame.frame_id.to_string(),
                "pts_us": frame.pts_us.to_string(),
                "track_revision": frame.track_revision,
                "config_revision": frame.config_revision,
                "rotation": frame.rotation,
                "flags": frame.flags,
                "reserved": 0_u32,
            },
            "au_base64": au_base64,
        }),
    ))
}

/// Builds a `call.transport.video_take` request bounded by [`CALL_VIDEO_MAX_AU_BYTES`].
pub fn build_video_take_request(account: Option<&str>, call_id: &str) -> BusRequest {
    BusRequest::new(
        account,
        "call",
        "call.transport.video_take",
        json!({
            "call_id": call_id,
            "capacity": CALL_VIDEO_MAX_AU_BYTES,
        }),
    )
}

/// Builds a `call.transport.video_status` request.
pub fn build_video_status_request(account: Option<&str>, call_id: &str) -> BusRequest {
    BusRequest::new(account, "call", "call.transport.video_status", json!({ "call_id": call_id }))
}

/// Builds a `call.media.set_video` request.
pub fn build_set_video_request(account: Option<&str>, call_id: &str, enabled: bool) -> BusRequest {
    BusRequest::new(
        account,
        "call",
        "call.media.set_video",
        json!({ "call_id": call_id, "enabled": enabled }),
    )
}

fn parse_decimal_u64(value: &Value) -> Option<u64> {
    let text = value.as_str()?;
    if text.is_empty() || text.len() > 20 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse::<u64>().ok()
}

/// Decodes one inbound H.264 AVCC frame from a `call.transport.video_take` answer.
pub fn decode_video_take_answer(answer: &Value) -> Option<CallVideoFrame> {
    if parse_video_code(answer) != Some(VideoTransportCode::Admitted) {
        return None;
    }
    let frame_obj = answer.get("frame").and_then(Value::as_object)?;
    let version = frame_obj.get("version").and_then(Value::as_u64)?;
    if version != u64::from(VIDEO_FRAME_VERSION) {
        return None;
    }
    if frame_obj.get("reserved").and_then(Value::as_u64).unwrap_or(0) != 0 {
        return None;
    }
    let encoded = answer.get("au_base64").and_then(Value::as_str)?;
    if encoded.is_empty() || encoded.len() > MAX_AU_B64_LEN {
        return None;
    }
    let au = decode_base64url(encoded).ok()?;
    if au.is_empty() || au.len() > CALL_VIDEO_MAX_AU_BYTES {
        return None;
    }
    if let Some(written) = answer.get("written").and_then(Value::as_u64)
        && written != u64::try_from(au.len()).ok()?
    {
        return None;
    }
    let frame_id = parse_decimal_u64(frame_obj.get("frame_id")?)?;
    let pts_us = parse_decimal_u64(frame_obj.get("pts_us")?)?;
    let track_revision = u32::try_from(frame_obj.get("track_revision")?.as_u64()?).ok()?;
    let config_revision = u32::try_from(frame_obj.get("config_revision")?.as_u64()?).ok()?;
    let rotation = u16::try_from(frame_obj.get("rotation")?.as_u64()?).ok()?;
    if rotation > CALL_VIDEO_MAX_ROTATION {
        return None;
    }
    let flags = u16::try_from(frame_obj.get("flags")?.as_u64()?).ok()?;
    if flags & !VIDEO_KNOWN_FLAGS != 0 {
        return None;
    }
    Some(CallVideoFrame { frame_id, pts_us, track_revision, config_revision, rotation, flags, au })
}

/// Applies a `call.transport.video_status` response, tracking `keyframe_request_revision`
/// and returning the parsed [`VideoTransportCode`].
pub fn apply_video_status(
    status: &Mutex<CallVideoStatus>,
    answer: &Value,
    last_keyframe_req: &mut u32,
) -> VideoTransportCode {
    let code = parse_video_code(answer).unwrap_or(VideoTransportCode::Other(1));
    if code.stops_pump() {
        status.lock().closed = true;
        return code;
    }
    if code != VideoTransportCode::Admitted {
        return code;
    }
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
    code
}

/// Applies a `call.transport.video_submit` response code (`0`, `9`, `32..=39`) to the shared
/// video status and PTS tracker.
pub fn apply_video_submit_answer(
    status: &Mutex<CallVideoStatus>,
    frame: &CallVideoFrame,
    answer: &Value,
    last_pts_us: &mut Option<u64>,
) -> VideoTransportCode {
    let code = parse_video_code(answer).unwrap_or(VideoTransportCode::Other(1));
    if code == VideoTransportCode::Admitted {
        *last_pts_us = Some(frame.pts_us);
        let is_idr_config =
            (frame.flags & CALL_VIDEO_FLAG_IDR) != 0 && (frame.flags & CALL_VIDEO_FLAG_CONFIG) != 0;
        if is_idr_config {
            status.lock().keyframe_needed = false;
        }
    } else if code.requests_idr() {
        status.lock().keyframe_needed = true;
    } else if code.stops_pump() {
        status.lock().closed = true;
    }
    code
}

/// Whether a daemon-level `BusError` reports transient `not_ready` / `Unavailable` media state.
pub fn is_not_ready_error(error: &BusError) -> bool {
    match error {
        BusError::Daemon { code, message, reason_code, .. } => {
            let code_lc = code.to_ascii_lowercase();
            let msg_lc = message.to_ascii_lowercase();
            code_lc == "unavailable"
                || code_lc == "not_ready"
                || reason_code.as_deref().is_some_and(|r| r.eq_ignore_ascii_case("not_ready"))
                || msg_lc.contains("not_ready")
                || msg_lc.contains("not ready")
        }
        _ => false,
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
        self.run_with_startup_window(STARTUP_RETRY_WINDOW).await;
    }

    async fn run_with_startup_window(self, startup_window: Duration) {
        let Self { client, account, call_id, submit_rx, receive_tx, status, stop } = self;
        let mut last_keyframe_req = 0_u32;
        let mut last_track_revision: Option<u32> = None;
        let mut last_pts_us: Option<u64> = None;
        let startup_deadline = Instant::now() + startup_window;
        let mut startup_backoff = STARTUP_RETRY_MIN;
        let mut ever_admitted = false;

        let initial_req = build_video_status_request(Some(&account), &call_id);
        loop {
            if stop.load(Ordering::SeqCst) {
                status.lock().closed = true;
                return;
            }
            match client.call(&initial_req).await {
                Ok(answer) => {
                    let code = parse_video_code(&answer).unwrap_or(VideoTransportCode::Other(1));
                    if code == VideoTransportCode::HandleClosed {
                        if Instant::now() < startup_deadline {
                            tokio::time::sleep(startup_backoff).await;
                            startup_backoff = (startup_backoff * 2).min(STARTUP_RETRY_MAX);
                            continue;
                        }
                        status.lock().closed = true;
                        return;
                    }
                    let applied = apply_video_status(&status, &answer, &mut last_keyframe_req);
                    if applied == VideoTransportCode::Admitted {
                        ever_admitted = true;
                        break;
                    }
                    if applied.is_transient_not_ready() {
                        // Transient not_ready before media finishes opening: keep pump alive.
                        break;
                    }
                    status.lock().closed = true;
                    return;
                }
                Err(err) if is_not_ready_error(&err) => {
                    // Transient not_ready before media finishes opening: keep pump alive.
                    break;
                }
                Err(_) => {
                    status.lock().closed = true;
                    return;
                }
            }
        }
        let mut last_status_poll = Instant::now();

        while !stop.load(Ordering::SeqCst) {
            if last_status_poll.elapsed() >= STATUS_POLL_INTERVAL {
                let status_req = build_video_status_request(Some(&account), &call_id);
                match client.call(&status_req).await {
                    Ok(answer) => {
                        let code =
                            parse_video_code(&answer).unwrap_or(VideoTransportCode::Other(1));
                        if code == VideoTransportCode::HandleClosed
                            && !ever_admitted
                            && Instant::now() < startup_deadline
                        {
                            // Startup race before first admitted status: keep retrying.
                        } else {
                            let applied =
                                apply_video_status(&status, &answer, &mut last_keyframe_req);
                            if applied == VideoTransportCode::Admitted {
                                ever_admitted = true;
                            }
                            if applied.stops_pump() {
                                break;
                            }
                        }
                    }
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
                            Ok(answer) => {
                                let code = parse_video_code(&answer)
                                    .unwrap_or(VideoTransportCode::Other(1));
                                if code == VideoTransportCode::HandleClosed
                                    && !ever_admitted
                                    && Instant::now() < startup_deadline
                                {
                                    break;
                                }
                                let applied = apply_video_submit_answer(
                                    &status,
                                    &frame,
                                    &answer,
                                    &mut last_pts_us,
                                );
                                if applied == VideoTransportCode::Admitted {
                                    ever_admitted = true;
                                }
                                if applied.stops_pump() {
                                    disconnected = true;
                                    break;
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
                    let code = parse_video_code(&answer);
                    if code == Some(VideoTransportCode::Admitted) {
                        ever_admitted = true;
                    }
                    if code.is_some_and(VideoTransportCode::stops_pump)
                        && (ever_admitted || Instant::now() >= startup_deadline)
                    {
                        break;
                    }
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
    fn video_submit_matches_core_wire_schema_and_bounds() {
        let ok_frame = sample_frame(
            100_000,
            CALL_VIDEO_MAX_AU_BYTES,
            CALL_VIDEO_MAX_ROTATION,
            CALL_VIDEO_FLAG_IDR | CALL_VIDEO_FLAG_CONFIG,
        );
        let req = build_video_submit_request(Some("acct-1"), "call-1", &ok_frame)
            .expect("exact 48,000 byte AU and rotation 3 must succeed");
        assert_eq!(req.method, "call.transport.video_submit");
        assert_eq!(req.body["call_id"], "call-1");
        let frame_obj = req.body["frame"].as_object().expect("nested frame header");
        assert_eq!(frame_obj["version"], 1);
        assert_eq!(frame_obj["frame_id"], "7");
        assert_eq!(frame_obj["pts_us"], "100000");
        assert_eq!(frame_obj["track_revision"], 1);
        assert_eq!(frame_obj["config_revision"], 2);
        assert_eq!(frame_obj["rotation"], 3);
        assert_eq!(frame_obj["flags"], 3);
        assert_eq!(frame_obj["reserved"], 0);
        let au_base64 = req.body["au_base64"].as_str().expect("au_base64");
        assert!(!au_base64.contains('='), "must be unpadded base64url");
        assert!(req.body.get("au_b64").is_none(), "must use finalized au_base64 key");

        let take_req = build_video_take_request(Some("acct-1"), "call-1");
        assert_eq!(take_req.method, "call.transport.video_take");
        assert_eq!(take_req.body, json!({ "call_id": "call-1", "capacity": 48_000 }));

        let set_req = build_set_video_request(Some("acct-1"), "call-1", true);
        assert_eq!(set_req.method, "call.media.set_video");
        assert_eq!(set_req.body, json!({ "call_id": "call-1", "enabled": true }));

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

        let bad_flags = sample_frame(200_000, 64, 0, 4);
        assert_eq!(
            build_video_submit_request(Some("acct-1"), "call-1", &bad_flags).unwrap_err(),
            VideoSubmitError::InvalidFlags(4)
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

        let code = apply_video_status(
            &status,
            &json!({
                "code": 0,
                "video_target_bps": 1_200_000,
                "keyframe_request_revision": 1,
                "keyframe_ack_revision": 0
            }),
            &mut last_req,
        );
        assert_eq!(code, VideoTransportCode::Admitted);
        {
            let guard = status.lock();
            assert_eq!(guard.video_target_bps, 1_200_000);
            assert_eq!(guard.keyframe_request_revision, 1);
            assert!(guard.keyframe_needed);
        }

        // Clearing after encoder submits IDR+CONFIG; same revision does not re-trigger.
        status.lock().keyframe_needed = false;
        let code = apply_video_status(
            &status,
            &json!({
                "code": 0,
                "video_target_bps": 900_000,
                "keyframe_request_revision": 1,
                "keyframe_ack_revision": 1
            }),
            &mut last_req,
        );
        assert_eq!(code, VideoTransportCode::Admitted);
        assert!(!status.lock().keyframe_needed);

        // Next revision advances -> triggers keyframe_needed again.
        let code = apply_video_status(
            &status,
            &json!({
                "code": 0,
                "video_target_bps": 900_000,
                "keyframe_request_revision": 2,
                "keyframe_ack_revision": 1
            }),
            &mut last_req,
        );
        assert_eq!(code, VideoTransportCode::Admitted);
        assert!(status.lock().keyframe_needed);
        assert_eq!(last_req, 2);
    }

    #[test]
    fn video_status_handles_not_ready_and_refusal_codes() {
        let status = Mutex::new(CallVideoStatus::default());
        let mut last_req = 0_u32;

        // Code 9 (NotReady), 36 (NotEnabled), 38 (Busy) stay non-fatal and do not close the pump.
        for (raw, expected) in [
            (9, VideoTransportCode::NotReady),
            (36, VideoTransportCode::NotEnabled),
            (38, VideoTransportCode::Busy),
        ] {
            let code = apply_video_status(&status, &json!({ "code": raw }), &mut last_req);
            assert_eq!(code, expected);
            assert!(code.is_transient_not_ready());
            assert!(!code.stops_pump());
            assert!(!status.lock().closed);
        }

        // Daemon-level Unavailable / not_ready error is recognized as transient not_ready.
        let unavailable = BusError::Daemon {
            retry_after_ms: None,
            code: "Unavailable".to_owned(),
            message: "voice transport is not ready".to_owned(),
            reason_code: None,
            details: None,
            cause: None,
            code_attempts: None,
        };
        assert!(is_not_ready_error(&unavailable));
        let not_ready_code = BusError::Daemon {
            retry_after_ms: None,
            code: "not_ready".to_owned(),
            message: "media not ready".to_owned(),
            reason_code: Some("not_ready".to_owned()),
            details: None,
            cause: None,
            code_attempts: None,
        };
        assert!(is_not_ready_error(&not_ready_code));

        // Code 37 (HandleClosed) closes the pump cleanly.
        let closed_code = apply_video_status(&status, &json!({ "code": 37 }), &mut last_req);
        assert_eq!(closed_code, VideoTransportCode::HandleClosed);
        assert!(closed_code.stops_pump());
        assert!(status.lock().closed);
    }

    #[test]
    fn video_submit_handles_all_finalized_numeric_codes_0_9_and_32_to_39() {
        let idr_frame = sample_frame(100_000, 32, 0, CALL_VIDEO_FLAG_IDR | CALL_VIDEO_FLAG_CONFIG);
        let delta_frame = sample_frame(133_000, 32, 0, 0);

        // 0: Admitted updates last_pts_us and clears keyframe_needed on IDR+CONFIG.
        let status = Mutex::new(CallVideoStatus { keyframe_needed: true, ..Default::default() });
        let mut last_pts = None;
        let code =
            apply_video_submit_answer(&status, &idr_frame, &json!({ "code": 0 }), &mut last_pts);
        assert_eq!(code, VideoTransportCode::Admitted);
        assert_eq!(last_pts, Some(100_000));
        assert!(!status.lock().keyframe_needed);
        assert!(!status.lock().closed);

        // 32 (Dropped), 33 (KeyframeNeeded), 39 (BandwidthLimited) -> request IDR, keep pump open.
        for (raw, expected) in [
            (32, VideoTransportCode::Dropped),
            (33, VideoTransportCode::KeyframeNeeded),
            (39, VideoTransportCode::BandwidthLimited),
        ] {
            status.lock().keyframe_needed = false;
            let prev_pts = last_pts;
            let code = apply_video_submit_answer(
                &status,
                &delta_frame,
                &json!({ "code": raw }),
                &mut last_pts,
            );
            assert_eq!(code, expected);
            assert!(code.requests_idr());
            assert!(!code.stops_pump());
            assert!(status.lock().keyframe_needed, "code {raw} must request IDR");
            assert_eq!(last_pts, prev_pts, "refused frame must not advance last_pts_us");
            assert!(!status.lock().closed);
        }

        // 9 (NotReady), 34 (TooFast), 35 (InvalidFrame), 36 (NotEnabled), 38 (Busy) -> non-fatal.
        for (raw, expected) in [
            (9, VideoTransportCode::NotReady),
            (34, VideoTransportCode::TooFast),
            (35, VideoTransportCode::InvalidFrame),
            (36, VideoTransportCode::NotEnabled),
            (38, VideoTransportCode::Busy),
        ] {
            status.lock().keyframe_needed = false;
            let prev_pts = last_pts;
            let code = apply_video_submit_answer(
                &status,
                &delta_frame,
                &json!({ "code": raw }),
                &mut last_pts,
            );
            assert_eq!(code, expected);
            assert!(!code.requests_idr());
            assert!(!code.stops_pump());
            assert!(!status.lock().keyframe_needed, "code {raw} must not request IDR");
            assert_eq!(last_pts, prev_pts);
            assert!(!status.lock().closed);
        }

        // 37 (HandleClosed) -> marks closed and stops pump.
        let code =
            apply_video_submit_answer(&status, &delta_frame, &json!({ "code": 37 }), &mut last_pts);
        assert_eq!(code, VideoTransportCode::HandleClosed);
        assert!(code.stops_pump());
        assert!(status.lock().closed);
    }

    #[test]
    fn video_take_decoder_matches_core_wire_schema_and_bounds() {
        let valid_au = encode_base64url([0x00, 0x00, 0x00, 0x01, 0x65]);
        let decoded = decode_video_take_answer(&json!({
            "code": 0,
            "written": 5,
            "au_base64": valid_au,
            "frame": {
                "version": 1,
                "frame_id": "42",
                "pts_us": "250000",
                "track_revision": 2,
                "config_revision": 3,
                "rotation": 2,
                "flags": 3,
                "reserved": 0,
            }
        }))
        .expect("valid take answer");
        assert_eq!(decoded.frame_id, 42);
        assert_eq!(decoded.pts_us, 250_000);
        assert_eq!(decoded.track_revision, 2);
        assert_eq!(decoded.config_revision, 3);
        assert_eq!(decoded.rotation, 2);
        assert_eq!(decoded.flags, 3);
        assert_eq!(decoded.au, vec![0x00, 0x00, 0x00, 0x01, 0x65]);

        // Empty queue returns None.
        assert!(
            decode_video_take_answer(&json!({
                "code": 0,
                "written": 0,
                "frame": null,
                "au_base64": "",
            }))
            .is_none()
        );

        // Non-zero code returns None.
        assert!(decode_video_take_answer(&json!({ "code": 37, "written": 0 })).is_none());

        // Rotation > 3 rejected.
        assert!(
            decode_video_take_answer(&json!({
                "code": 0,
                "written": 4,
                "au_base64": encode_base64url([1, 2, 3, 4]),
                "frame": {
                    "version": 1,
                    "frame_id": "1",
                    "pts_us": "100",
                    "track_revision": 1,
                    "config_revision": 1,
                    "rotation": 4,
                    "flags": 1,
                    "reserved": 0,
                }
            }))
            .is_none()
        );

        // AU > 48,000 bytes rejected.
        let oversized = encode_base64url(vec![0xAA_u8; CALL_VIDEO_MAX_AU_BYTES + 1]);
        assert!(
            decode_video_take_answer(&json!({
                "code": 0,
                "written": CALL_VIDEO_MAX_AU_BYTES + 1,
                "au_base64": oversized,
                "frame": {
                    "version": 1,
                    "frame_id": "1",
                    "pts_us": "100",
                    "track_revision": 1,
                    "config_revision": 1,
                    "rotation": 0,
                    "flags": 1,
                    "reserved": 0,
                }
            }))
            .is_none()
        );

        // Encoded au_base64 > 64,000 chars rejected before decode.
        let huge_encoded = "A".repeat(MAX_AU_B64_LEN + 1);
        assert!(
            decode_video_take_answer(&json!({
                "code": 0,
                "au_base64": huge_encoded,
                "frame": {
                    "version": 1,
                    "frame_id": "1",
                    "pts_us": "100",
                    "track_revision": 1,
                    "config_revision": 1,
                    "rotation": 0,
                    "flags": 1,
                    "reserved": 0,
                }
            }))
            .is_none()
        );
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

    #[tokio::test]
    async fn pump_retries_handle_closed_before_first_admission_and_stops_once_admitted() {
        use std::sync::atomic::AtomicUsize;

        use ramflux_desktop_test::fake_bus::{FakeBus, Reply, socket_path};

        use crate::bus::deadline::Deadlines;

        let path = socket_path("video-pump-handle-closed");
        let status_attempts = Arc::new(AtomicUsize::new(0));
        let retire_now = Arc::new(AtomicBool::new(false));
        let attempts = status_attempts.clone();
        let retire = retire_now.clone();

        let fake = FakeBus::start(&path, move |method, _, _| match method {
            "call.transport.video_status" => {
                let n = attempts.fetch_add(1, Ordering::SeqCst);
                if n < 3 {
                    // Simulate 2nd video call handle race (stale HandleClosed = 37).
                    Reply::Ok(json!({ "code": 37 }))
                } else if retire.load(Ordering::SeqCst) {
                    // Genuine teardown after the handle was admitted.
                    Reply::Ok(json!({ "code": 37 }))
                } else {
                    Reply::Ok(json!({
                        "code": 0,
                        "video_target_bps": 750_000,
                        "keyframe_request_revision": 1,
                        "keyframe_ack_revision": 0,
                    }))
                }
            }
            "call.transport.video_take" => Reply::Ok(json!({
                "code": 0,
                "written": 0,
                "frame": Value::Null,
                "au_base64": "",
            })),
            _ => Reply::Ok(json!({ "code": 0 })),
        });

        let client = BusClient::new(
            path,
            Duration::from_secs(5),
            Deadlines::uniform(Duration::from_secs(5)),
        );
        let (transport, _stop) = spawn(client, "acct-1".to_owned(), CallId::new("call-vid-2"));

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            if transport.status.lock().video_target_bps == 750_000 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(transport.status.lock().video_target_bps, 750_000);
        assert!(!transport.status.lock().closed, "must survive startup HandleClosed race");
        assert!(status_attempts.load(Ordering::SeqCst) >= 4);

        // Once admitted, a subsequent HandleClosed (37) must stop the pump cleanly.
        retire_now.store(true, Ordering::SeqCst);
        let close_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < close_deadline && !transport.status.lock().closed {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(transport.status.lock().closed, "HandleClosed after admission must stop pump");
        drop(transport);
        fake.shutdown();
    }

    #[tokio::test]
    async fn pump_terminates_when_handle_closed_persists_past_startup_window() {
        use ramflux_desktop_test::fake_bus::{FakeBus, Reply, socket_path};

        use crate::bus::deadline::Deadlines;

        let path = socket_path("video-pump-handle-closed-timeout");
        let fake = FakeBus::start(&path, |_, _, _| Reply::Ok(json!({ "code": 37 })));
        let client = BusClient::new(
            path,
            Duration::from_secs(5),
            Deadlines::uniform(Duration::from_secs(5)),
        );
        let (_submit_tx, submit_rx) = sync_channel(CHANNEL_CAPACITY);
        let (receive_tx, _receive_rx) = sync_channel(CHANNEL_CAPACITY);
        let status = Arc::new(Mutex::new(CallVideoStatus::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let pump = Pump {
            client,
            account: "acct-1".to_owned(),
            call_id: "call-vid-dead".to_owned(),
            submit_rx,
            receive_tx,
            status: status.clone(),
            stop,
        };
        pump.run_with_startup_window(Duration::from_millis(180)).await;
        assert!(status.lock().closed, "persistent HandleClosed must close after startup window");
        fake.shutdown();
    }
}
