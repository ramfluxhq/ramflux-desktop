// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! One-to-one voice calls (CALL-01 §2 and §6).
//!
//! The daemon owns a call's signaling and WebRTC/ICE/DTLS/SFrame transport and
//! reports each state change as the whole call (`call.changed`), with a
//! per-call sequence number that rises. The store keeps the call and derives
//! its record in the conversation timeline (one [`super::MomentKind::Call`]
//! moment per call), so a call is never shown twice and its record always
//! matches its state.
//!
//! Live audio travels through [`CallTransport`], a PCM pipe between the
//! desktop audio device and the daemon's `call.transport.*` local bus methods.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use super::moment::Lifecycle;
use crate::ids::{CallId, ContextId, ParticipantId, Timestamp};

/// Samples in one 20 ms 48 kHz mono PCM frame.
pub const CALL_PCM_SAMPLES: usize = 960;

/// One 20 ms 48 kHz mono signed 16-bit PCM frame.
pub type PcmFrame = [i16; CALL_PCM_SAMPLES];

/// Maximum H.264 AVCC access unit size accepted by `call.transport.video_submit`
/// and returned by `call.transport.video_take` (matches `RamfluxV2VideoFrame`).
pub const CALL_VIDEO_MAX_AU_BYTES: usize = 48_000;

/// Minimum PTS spacing in microseconds between consecutive submitted video frames
/// (Core's 25–80 ms cadence floor; sustained capture targets 15–30 fps).
pub const CALL_VIDEO_MIN_PTS_SPACING_US: u64 = 25_000;

/// Maximum valid quarter-turn clockwise rotation value (`0..=3`: 0°, 90°, 180°, 270°).
pub const CALL_VIDEO_MAX_ROTATION: u16 = 3;

/// Video frame flag indicating an IDR keyframe (`RamfluxV2VideoFrame::flags`).
pub const CALL_VIDEO_FLAG_IDR: u16 = 1;

/// Video frame flag indicating SPS/PPS configuration data is included
/// (`RamfluxV2VideoFrame::flags`).
pub const CALL_VIDEO_FLAG_CONFIG: u16 = 2;

/// Why a failed call failed, as reported by the daemon (`failure_reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CallFailureReason {
    /// Identity authority was unavailable.
    AuthorityUnavailable,
    /// Identity authority refused the call.
    AuthorityRefused,
    /// Media relay was unavailable.
    RelayUnavailable,
    /// Media lease expired.
    MediaLeaseExpired,
    /// Daemon restarted during the call.
    DaemonRestarted,
    /// Signaling channel was unavailable.
    SignalingUnavailable,
}

/// Who placed the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CallDirection {
    /// This account called.
    Outgoing,
    /// The peer called.
    Incoming,
}

/// Why a call ended, as the daemon reports it from this account's side
/// (`end_reason`: `completed`, `cancelled`, `declined`, `busy`, `timeout`,
/// `answered_elsewhere`, `failed`, `missed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CallEndReason {
    /// An answered call was hung up (either side).
    Completed,
    /// The caller hung up before an answer (the caller's view).
    Cancelled,
    /// The callee declined.
    Declined,
    /// The callee was in another call.
    Busy,
    /// Nobody answered within the ring timeout, 45 s (the caller's view).
    Timeout,
    /// Another device of this account answered.
    AnsweredElsewhere,
    /// Signaling or media failed, or the daemon restarted, or a device or
    /// key changed during the call.
    Failed,
    /// The callee's view of a call that timed out or was cancelled.
    Missed,
}

/// Where a call is (CALL-01 §6: `outgoing_ringing`, `incoming_ringing`,
/// `connecting`, `active`, `ended{reason}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CallState {
    /// This account is calling; the peer's devices ring.
    OutgoingRinging,
    /// The peer is calling; this device rings.
    IncomingRinging,
    /// Answered; media is being set up.
    Connecting,
    /// Media flows.
    Active,
    /// Over. Terminal.
    Ended(CallEndReason),
}

impl CallState {
    /// Whether the call is over.
    pub const fn is_ended(self) -> bool {
        matches!(self, Self::Ended(_))
    }

    /// Whether `from -> to` is a legal transition. Self-transitions are not
    /// transitions and return false.
    pub const fn can_transition(from: Self, to: Self) -> bool {
        use CallState::{Active, Connecting, Ended, IncomingRinging, OutgoingRinging};
        matches!(
            (from, to),
            (OutgoingRinging | IncomingRinging, Connecting | Active | Ended(_))
                | (Connecting, Active | Ended(_))
                | (Active, Ended(_))
        )
    }

    /// The lifecycle of the call's timeline record: a ringing incoming call
    /// needs the user, a call under way is in progress, an ended one done.
    pub const fn moment_lifecycle(self) -> Lifecycle {
        match self {
            Self::IncomingRinging => Lifecycle::NeedsMe,
            Self::OutgoingRinging | Self::Connecting | Self::Active => Lifecycle::InProgress,
            Self::Ended(_) => Lifecycle::Done,
        }
    }
}

/// How an ended call reads in the timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallOutcome {
    /// It was answered; how long it lasted.
    Answered {
        /// Milliseconds from answer to end.
        duration_ms: u64,
    },
    /// An incoming call nobody answered here (cancelled, timed out, or
    /// this account was busy).
    Missed,
    /// Declined (by the user here, or by the peer).
    Declined,
    /// The peer did not answer an outgoing call.
    NoAnswer,
    /// The peer was in another call.
    Busy,
    /// This account cancelled its own call before an answer.
    Cancelled,
    /// Another device of this account took it.
    AnsweredElsewhere,
    /// It failed.
    Failed,
}

/// One voice call, as the daemon last reported it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Call {
    /// The call id (the daemon's, fresh per call).
    pub id: CallId,
    /// The direct conversation it belongs to.
    pub context_id: ContextId,
    /// The other participant.
    pub peer: ParticipantId,
    /// Who placed it (the moment's origin): this account or the peer.
    pub caller: ParticipantId,
    /// Who placed it.
    pub direction: CallDirection,
    /// Where it is.
    pub state: CallState,
    /// The daemon's per-call sequence number; rises with every change.
    pub version: u64,
    /// When it was placed.
    pub started_at: Timestamp,
    /// When it was answered.
    #[serde(default)]
    pub answered_at: Option<Timestamp>,
    /// When it ended.
    #[serde(default)]
    pub ended_at: Option<Timestamp>,
    /// Why a failed call failed, when reported by the daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<CallFailureReason>,
    /// Whether 1:1 video was offered in the call invite (`call.changed.video.offered`).
    #[serde(default)]
    pub video_offered: bool,
    /// Whether 1:1 video was negotiated for this call (`call.changed.video.negotiated`).
    #[serde(default)]
    pub video_negotiated: bool,
    /// Whether the local camera is enabled (`call.changed.video.local_enabled`).
    /// Never enabled automatically by peer signaling.
    #[serde(default)]
    pub local_video_enabled: bool,
    /// Whether the peer's video is enabled (`call.changed.video.peer_enabled`).
    #[serde(default)]
    pub peer_video_enabled: bool,
    /// Whether this side consented to receive peer video (`call.changed.video.local_receive_enabled`).
    #[serde(default)]
    pub local_receive_enabled: bool,
    /// Whether the peer consented to receive local video (`call.changed.video.peer_receive_enabled`).
    #[serde(default)]
    pub peer_receive_enabled: bool,
    /// Monotonic local video track revision (`call.changed.video.local_revision`, `1..=32`).
    #[serde(default)]
    pub local_revision: u32,
    /// Monotonic peer video track revision (`call.changed.video.peer_revision`, `1..=32`).
    #[serde(default)]
    pub peer_revision: u32,
    /// Maximum negotiated video quality rung (`call.changed.video.max_rung`).
    #[serde(default)]
    pub max_rung: u32,
    /// Where the call's record sits in the conversation stream (D4), when
    /// the source knows it; it only matters when the call is first reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<super::OrderKey>,
}

impl Call {
    /// The timeline record's moment id (one per call).
    pub fn moment_id(id: &CallId) -> crate::ids::MomentId {
        crate::ids::MomentId::new(format!("call:{id}"))
    }

    /// Whether 1:1 video was explicitly declined for this call (video was
    /// offered in the invite, but was not negotiated once active).
    ///
    /// Voice-initiated calls (`video_offered == false`) may still upgrade to
    /// video mid-call once active; only an explicitly video-declined call
    /// keeps video disabled.
    pub const fn video_declined(&self) -> bool {
        self.video_offered && !self.video_negotiated
    }

    /// Whether this call permits toggling local video right now: the call is
    /// [`CallState::Active`] and video was not explicitly declined.
    pub const fn allows_video_toggle(&self) -> bool {
        matches!(self.state, CallState::Active) && !self.video_declined()
    }

    /// How the call reads once ended; `None` while it is under way.
    pub fn outcome(&self) -> Option<CallOutcome> {
        let CallState::Ended(reason) = self.state else { return None };
        if let (Some(answered), Some(ended)) = (self.answered_at, self.ended_at) {
            return Some(CallOutcome::Answered { duration_ms: ended.saturating_since(answered) });
        }
        if self.answered_at.is_some() {
            return Some(CallOutcome::Answered { duration_ms: 0 });
        }
        let incoming = self.direction == CallDirection::Incoming;
        Some(match reason {
            CallEndReason::AnsweredElsewhere => CallOutcome::AnsweredElsewhere,
            CallEndReason::Declined => CallOutcome::Declined,
            CallEndReason::Failed => CallOutcome::Failed,
            CallEndReason::Missed => CallOutcome::Missed,
            CallEndReason::Completed
            | CallEndReason::Cancelled
            | CallEndReason::Timeout
            | CallEndReason::Busy
                if incoming =>
            {
                CallOutcome::Missed
            }
            CallEndReason::Completed | CallEndReason::Cancelled => CallOutcome::Cancelled,
            CallEndReason::Timeout => CallOutcome::NoAnswer,
            CallEndReason::Busy => CallOutcome::Busy,
        })
    }
}

/// Public transport diagnostics reported by `call.transport.*`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallTransportStats {
    /// Connection state reported by the daemon (e.g. `"connected"`, `"connecting"`, `"failed"`).
    pub connection: String,
    /// Current key epoch.
    pub epoch: u64,
    /// Frames sent to the peer.
    pub sent: u64,
    /// Frames decoded from the peer.
    pub decoded: u64,
    /// ICE round-trip time in milliseconds, when available.
    pub ice_rtt_ms: Option<u64>,
    /// Packets lost reported by the peer/transport.
    pub packets_lost: u64,
    /// Concealed frames.
    pub concealed: u64,
    /// Overflow frames.
    pub overflow: u64,
    /// Whether the transport has been closed or failed.
    pub closed: bool,
}

/// A live PCM pipe to the daemon's voice transport (`call.transport.*`).
///
/// The audio device pushes 20 ms 48 kHz mono `i16` frames into `capture_tx`
/// and reads received peer frames from `playback_rx`. Dropping `CallTransport`
/// signals the bridge transport pump to stop and invoke `call.transport.close`.
pub struct CallTransport {
    /// The call.
    pub call_id: CallId,
    /// Outbound 20 ms PCM frames (capture -> `call.transport.push_pcm`).
    pub capture_tx: SyncSender<PcmFrame>,
    /// Inbound 20 ms PCM frames (`call.transport.take_pcm` -> playback).
    pub playback_rx: Receiver<PcmFrame>,
    /// Latest transport diagnostics updated by the bridge pump.
    pub stats: Arc<Mutex<CallTransportStats>>,
    /// Cooperative stop flag; set to `true` on drop to close the transport.
    pub stop: Arc<AtomicBool>,
}

impl Drop for CallTransport {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl std::fmt::Debug for CallTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallTransport")
            .field("call_id", &self.call_id)
            .field("stats", &*self.stats.lock())
            .finish_non_exhaustive()
    }
}

/// One H.264 AVCC video access unit with `RamfluxV2VideoFrame` metadata.
///
/// Raw encoded bytes (`au`) are never printed by [`std::fmt::Debug`].
#[derive(Clone, PartialEq, Eq)]
pub struct CallVideoFrame {
    /// Monotonic frame id per track.
    pub frame_id: u64,
    /// Capture timestamp in microseconds.
    pub pts_us: u64,
    /// Increments when camera or track restarts.
    pub track_revision: u32,
    /// Increments when SPS/PPS or resolution changes.
    pub config_revision: u32,
    /// Quarter-turn clockwise rotation (`0..=3`).
    pub rotation: u16,
    /// Bitmask (`CALL_VIDEO_FLAG_IDR = 1`, `CALL_VIDEO_FLAG_CONFIG = 2`).
    pub flags: u16,
    /// H.264 AVCC access unit bytes (max [`CALL_VIDEO_MAX_AU_BYTES`]).
    pub au: Vec<u8>,
}

impl std::fmt::Debug for CallVideoFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallVideoFrame")
            .field("frame_id", &self.frame_id)
            .field("pts_us", &self.pts_us)
            .field("track_revision", &self.track_revision)
            .field("config_revision", &self.config_revision)
            .field("rotation", &self.rotation)
            .field("flags", &self.flags)
            .field("au_len", &self.au.len())
            .finish()
    }
}

/// Public video transport status reported by `call.transport.video_status`
/// (matching `RamfluxV2VideoStatus`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallVideoStatus {
    /// Target encoder bitrate in bits per second.
    pub video_target_bps: u32,
    /// Monotonic peer keyframe request revision.
    pub keyframe_request_revision: u32,
    /// Last keyframe request revision acknowledged by the encoder.
    pub keyframe_ack_revision: u32,
    /// True when the encoder must emit an immediate IDR+CONFIG frame next.
    pub keyframe_needed: bool,
    /// Whether the video transport has been closed or is unavailable.
    pub closed: bool,
}

/// A live H.264 AVCC video pipe to the daemon's local-bus video transport
/// (`call.transport.video_submit`, `video_take`, `video_status`).
///
/// Dropping `CallVideoTransport` signals the bridge video pump to stop
/// immediately without affecting voice transport.
pub struct CallVideoTransport {
    /// The call.
    pub call_id: CallId,
    /// Outbound encoded H.264 AVCC frames (`call.transport.video_submit`).
    pub submit_tx: SyncSender<CallVideoFrame>,
    /// Inbound encoded H.264 AVCC frames (`call.transport.video_take`).
    pub receive_rx: Receiver<CallVideoFrame>,
    /// Latest video transport status updated by the bridge pump.
    pub status: Arc<Mutex<CallVideoStatus>>,
    /// Cooperative stop flag; set to `true` on drop.
    pub stop: Arc<AtomicBool>,
}

impl Drop for CallVideoTransport {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl std::fmt::Debug for CallVideoTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallVideoTransport")
            .field("call_id", &self.call_id)
            .field("status", &*self.status.lock())
            .finish_non_exhaustive()
    }
}

/// Bounded sliding window of live `"call.translation"` clauses retained per call.
pub const MAX_CALL_TRANSLATION_CLAUSES: usize = 6;

/// Audio mix policy for bidirectional 1:1 call translation (`call.media.set_translation`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallTranslationMixPolicy {
    /// Play only synthesized translated speech.
    TranslationOnly,
    /// Duck original voice underneath synthesized translated speech.
    #[default]
    DuckOriginal,
    /// Pass original voice through alongside subtitles.
    PassthroughOriginal,
}

impl CallTranslationMixPolicy {
    /// All supported mix policies in UI selector order.
    pub const ALL: [Self; 3] =
        [Self::TranslationOnly, Self::DuckOriginal, Self::PassthroughOriginal];

    /// Canonical wire string.
    #[must_use]
    pub const fn wire(self) -> &'static str {
        match self {
            Self::TranslationOnly => "translation_only",
            Self::DuckOriginal => "duck_original",
            Self::PassthroughOriginal => "passthrough_original",
        }
    }

    /// Parses a wire mix-policy token.
    #[must_use]
    pub fn from_wire(value: &str) -> Option<Self> {
        match value {
            "translation_only" => Some(Self::TranslationOnly),
            "duck_original" => Some(Self::DuckOriginal),
            "passthrough_original" => Some(Self::PassthroughOriginal),
            _ => None,
        }
    }
}

/// Audio lane direction in `"call.translation"` subtitle events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallTranslationLane {
    /// Local microphone / near-end speaker.
    Near,
    /// Remote peer / far-end speaker.
    Far,
}

impl CallTranslationLane {
    /// Canonical wire string.
    #[must_use]
    pub const fn wire(self) -> &'static str {
        match self {
            Self::Near => "near",
            Self::Far => "far",
        }
    }

    /// Parses a wire lane string.
    #[must_use]
    pub fn from_wire(value: &str) -> Option<Self> {
        match value {
            "near" => Some(Self::Near),
            "far" => Some(Self::Far),
            _ => None,
        }
    }
}

/// Live translation state for an active 1:1 call (`call.media.set_translation`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallTranslationState {
    /// Target active call id.
    pub call_id: CallId,
    /// True only after a positive `{"enabled": true}` daemon response (fail-closed).
    pub enabled: bool,
    /// Active translation session id when enabled.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Near-end language code (e.g. `"zh"`).
    #[serde(default)]
    pub near_lang: Option<String>,
    /// Far-end language code (e.g. `"en"`).
    #[serde(default)]
    pub far_lang: Option<String>,
    /// Near-end mix policy.
    #[serde(default)]
    pub near_mix_policy: CallTranslationMixPolicy,
    /// Far-end mix policy.
    #[serde(default)]
    pub far_mix_policy: CallTranslationMixPolicy,
    /// Optional synthesis voice preset id.
    #[serde(default)]
    pub voice_id: Option<String>,
    /// Optional peer voice cloning opt-in.
    #[serde(default)]
    pub peer_voice_cloning: bool,
    /// User-visible error message when `call.media.set_translation` is refused.
    #[serde(default)]
    pub last_error: Option<String>,
}

/// One bilingual subtitle clause emitted on stream topic `"call.translation"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallTranslationSubtitle {
    /// Active call id.
    pub call_id: CallId,
    /// Translation session id.
    pub session_id: String,
    /// Speaker lane (`"near"` or `"far"`).
    pub source_lane: CallTranslationLane,
    /// Target listener lane (`"far"` or `"near"`).
    pub target_lane: CallTranslationLane,
    /// Near-end language code.
    pub near_lang: String,
    /// Far-end language code.
    pub far_lang: String,
    /// Monotonic utterance segment id within the lane.
    pub segment_id: u64,
    /// Clause index within `segment_id`.
    pub clause_index: u32,
    /// Source-language transcript text.
    pub src_text: String,
    /// Target-language translated text.
    pub dst_text: String,
    /// True while streaming provisional ASR/MT hypothesis; false once sealed.
    pub provisional: bool,
}

impl CallTranslationSubtitle {
    /// In-place deduplication key within `call_id`: `(source_lane, segment_id, clause_index)`.
    #[must_use]
    pub const fn clause_key(&self) -> (CallTranslationLane, u64, u32) {
        (self.source_lane, self.segment_id, self.clause_index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transition_table() {
        use CallState::*;
        let ended = Ended(CallEndReason::Completed);
        let all = [OutgoingRinging, IncomingRinging, Connecting, Active, ended];
        let allowed = [
            (OutgoingRinging, Connecting),
            (OutgoingRinging, Active),
            (OutgoingRinging, ended),
            (IncomingRinging, Connecting),
            (IncomingRinging, Active),
            (IncomingRinging, ended),
            (Connecting, Active),
            (Connecting, ended),
            (Active, ended),
        ];
        for from in all {
            for to in all {
                assert_eq!(
                    CallState::can_transition(from, to),
                    allowed.contains(&(from, to)),
                    "{from:?} -> {to:?}"
                );
            }
        }
        assert!(!CallState::can_transition(ended, Ended(CallEndReason::Busy)));
    }

    fn call(direction: CallDirection, reason: CallEndReason, answered: bool) -> Call {
        Call {
            id: CallId::new("c"),
            context_id: ContextId::new("ctx"),
            peer: ParticipantId::new("p"),
            caller: ParticipantId::new("p"),
            direction,
            state: CallState::Ended(reason),
            version: 3,
            started_at: Timestamp(1_000),
            answered_at: answered.then_some(Timestamp(2_000)),
            ended_at: Some(Timestamp(65_000)),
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
        }
    }

    #[test]
    fn outcomes_read_from_the_side_of_this_account() {
        use CallDirection::{Incoming, Outgoing};
        use CallEndReason::*;
        let answered = CallOutcome::Answered { duration_ms: 63_000 };
        assert_eq!(call(Outgoing, Completed, true).outcome(), Some(answered));
        assert_eq!(call(Incoming, Failed, true).outcome(), Some(answered));
        assert_eq!(call(Incoming, Missed, false).outcome(), Some(CallOutcome::Missed));
        assert_eq!(call(Incoming, Cancelled, false).outcome(), Some(CallOutcome::Missed));
        assert_eq!(call(Incoming, Timeout, false).outcome(), Some(CallOutcome::Missed));
        assert_eq!(call(Incoming, Declined, false).outcome(), Some(CallOutcome::Declined));
        assert_eq!(call(Incoming, Failed, false).outcome(), Some(CallOutcome::Failed));
        assert_eq!(
            call(Incoming, AnsweredElsewhere, false).outcome(),
            Some(CallOutcome::AnsweredElsewhere)
        );
        assert_eq!(call(Outgoing, Cancelled, false).outcome(), Some(CallOutcome::Cancelled));
        assert_eq!(call(Outgoing, Timeout, false).outcome(), Some(CallOutcome::NoAnswer));
        assert_eq!(call(Outgoing, Busy, false).outcome(), Some(CallOutcome::Busy));
        assert_eq!(call(Outgoing, Declined, false).outcome(), Some(CallOutcome::Declined));
        let mut ringing = call(Outgoing, Cancelled, false);
        ringing.state = CallState::OutgoingRinging;
        assert_eq!(ringing.outcome(), None);
    }

    #[test]
    fn video_toggle_and_declined_rules_allow_midcall_voice_upgrade() {
        let mut c = call(CallDirection::Incoming, CallEndReason::Completed, true);
        // Ended call never allows toggling video.
        assert!(!c.video_declined());
        assert!(!c.allows_video_toggle());

        // Ringing / connecting calls never allow toggling video.
        for state in [CallState::IncomingRinging, CallState::OutgoingRinging, CallState::Connecting]
        {
            c.state = state;
            c.video_offered = false;
            c.video_negotiated = false;
            assert!(!c.allows_video_toggle(), "{state:?} voice");
            c.video_offered = true;
            c.video_negotiated = true;
            assert!(!c.allows_video_toggle(), "{state:?} video");
        }

        // Active voice-initiated call (`!video_offered && !video_negotiated`) allows mid-call upgrade.
        c.state = CallState::Active;
        c.video_offered = false;
        c.video_negotiated = false;
        assert!(!c.video_declined());
        assert!(c.allows_video_toggle());

        // Active voice-initiated call upgraded mid-call (`!video_offered && video_negotiated`) allows toggle.
        c.video_negotiated = true;
        assert!(!c.video_declined());
        assert!(c.allows_video_toggle());

        // Active video-offered call with video negotiated allows toggle.
        c.video_offered = true;
        c.video_negotiated = true;
        assert!(!c.video_declined());
        assert!(c.allows_video_toggle());

        // Active video-offered call where callee answered audio-only (`video_offered && !video_negotiated`)
        // is explicitly video-declined and keeps video disabled.
        c.video_offered = true;
        c.video_negotiated = false;
        assert!(c.video_declined());
        assert!(!c.allows_video_toggle());
    }

    #[test]
    fn transport_sets_stop_flag_on_drop() {
        let (capture_tx, _capture_rx) = std::sync::mpsc::sync_channel(4);
        let (_playback_tx, playback_rx) = std::sync::mpsc::sync_channel(4);
        let stop = Arc::new(AtomicBool::new(false));
        let transport = CallTransport {
            call_id: CallId::new("c"),
            capture_tx,
            playback_rx,
            stats: Arc::new(Mutex::new(CallTransportStats::default())),
            stop: stop.clone(),
        };
        assert!(!stop.load(Ordering::SeqCst));
        let printed = format!("{transport:?}");
        assert!(printed.contains("CallTransport"));
        drop(transport);
        assert!(stop.load(Ordering::SeqCst));
    }
}
