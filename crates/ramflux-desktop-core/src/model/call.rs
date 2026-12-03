// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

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
            (OutgoingRinging | IncomingRinging, Connecting | Ended(_))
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
            (OutgoingRinging, ended),
            (IncomingRinging, Connecting),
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
