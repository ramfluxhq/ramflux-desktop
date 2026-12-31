// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Moments: the inline items of a context timeline, their lifecycle, and
//! every payload kind.

use serde::{Deserialize, Serialize};

use super::conversation::PeerKind;
use super::grant::Risk;
use super::message_v1::{
    DeleteScope, ForwardRef, MediaView, ReactionCount, ReplyRef, TextSpan, UnsupportedInfo,
};
use super::order::OrderKey;
use super::protected::Protected;
use super::surface::SurfaceAction;
use crate::ids::{
    CallId, ContextId, GrantId, MomentId, ObjectId, ParticipantId, SurfaceId, TaskId, Timestamp,
};

/// Moment lifecycle. "Needs me" and "in flight" views derive from it.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub enum Lifecycle {
    /// Created, not started (also used for optimistic local moments, R5).
    #[default]
    Pending,
    /// Work is running.
    InProgress,
    /// Waiting on the user.
    NeedsMe,
    /// Finished successfully. Terminal.
    Done,
    /// Finished with failure. Terminal.
    Failed,
    /// Dismissed by the user. Terminal.
    Dismissed,
}

impl Lifecycle {
    /// Returns true for `Done`, `Failed` and `Dismissed`.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Dismissed)
    }

    /// Returns whether `from -> to` is a legal transition.
    ///
    /// Self-transitions are not transitions and return false.
    pub const fn can_transition(from: Self, to: Self) -> bool {
        use Lifecycle::{Dismissed, Done, Failed, InProgress, NeedsMe, Pending};
        matches!(
            (from, to),
            (Pending, InProgress | NeedsMe | Done | Failed)
                | (InProgress, NeedsMe | Done | Failed)
                | (NeedsMe, InProgress | Done | Failed | Dismissed)
        )
    }
}

/// Payload of a [`MomentKind::Message`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MessagePayload {
    /// Body text.
    pub text: String,
    /// Delivery receipt.
    #[serde(default)]
    pub receipt: Receipt,
    /// The message was deleted; render a tombstone.
    #[serde(default)]
    pub tombstone: bool,
    /// Attached object, shown as an attachment row.
    #[serde(default)]
    pub attachment: Option<ObjectId>,
    /// Franking commitment, shown read-only in the evidence dock.
    #[serde(default)]
    pub franking: Option<String>,
    /// Message this one replies to.
    #[serde(default)]
    pub reply_to: Option<ReplyRef>,
    /// Origin when the message was forwarded.
    #[serde(default)]
    pub forward: Option<ForwardRef>,
    /// Edit revision; 0 for an unedited message.
    #[serde(default)]
    pub revision: u64,
    /// Reaction chips.
    #[serde(default)]
    pub reactions: Vec<ReactionCount>,
    /// Formatted ranges of `text` (Unicode scalar offsets).
    #[serde(default)]
    pub spans: Vec<TextSpan>,
    /// Media rows.
    #[serde(default)]
    pub media: Vec<MediaView>,
    /// Voice message metadata, when this message is a voice note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_note: Option<Box<super::voice_note::VoiceNoteView>>,
    /// Monotonic played flag for voice messages (`true` once played on any device).
    #[serde(default, skip_serializing_if = "is_false")]
    pub voice_played: bool,
    /// On-device speech-to-text transcript state for a voice message, when hydrated or in progress.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_transcript: Option<Box<super::voice_note::VoiceTranscriptView>>,
    /// Scope of the delete that produced the tombstone.
    #[serde(default)]
    pub delete_scope: Option<DeleteScope>,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(flag: &bool) -> bool {
    !*flag
}

/// An unfinished `conversation.send` operation reported by
/// `conversation.send.pending` and reconciled via `conversation.send.status`
/// after reconnect or unlock.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingSend {
    /// Operation id of the send.
    pub operation_id: String,
    /// Client message id allocated by the daemon.
    pub client_message_id: String,
    /// Conversation the send belongs to.
    pub context_id: ContextId,
    /// Group id, when the send targets a group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    /// Current send phase (`reserved`, `preparing`, `submitting`, `delivering`,
    /// `uncommitted`, `committed`, `granted`, `admitted`, `cleaning`, `failed`,
    /// `completed`).
    pub phase: String,
    /// Whether the daemon paused draining this send.
    #[serde(default)]
    pub drain_paused: bool,
    /// Whether an upload worker is actively running for this operation.
    #[serde(default)]
    pub live: bool,
    /// Unix timestamp (seconds) when the pending send expires.
    #[serde(default)]
    pub expires_at: u64,
    /// Delivery status from `conversation.send.status`: `Some(true)` once
    /// submitted, `Some(false)` when not delivered/fenced, `None` when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered: Option<bool>,
    /// Allocated message id once known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
}

/// Delivery receipt of an outbound message.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Receipt {
    /// Not yet accepted by the node.
    Sending,
    /// Pre-acceptance networking refusal; retry at this projected monotonic deadline.
    WaitingForNode { retry_at: Timestamp },
    /// Send failed; only a known pre-acceptance expiry permits manual retry.
    Failed { retryable: bool },
    /// Accepted by the node.
    #[default]
    Sent,
    /// Delivered to the recipient device.
    Delivered,
    /// Read by the recipient.
    Read,
    /// An MLS group post the SDK holds and sends by itself.
    Queued {
        /// Why it waits.
        reason: super::mls_group::QueueReason,
    },
    /// An MLS group post the SDK delays for privacy.
    Delayed {
        /// When it is sent, around.
        send_after: Timestamp,
    },
    /// An MLS group post that was not sent; only Retry sends it again.
    NotSent {
        /// Why.
        reason: super::mls_group::NotSentReason,
    },
}

/// Payload of a [`MomentKind::AgentSurface`]: the card's fallback text and
/// the actions the author offers. The card itself is held by the store.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AgentSurfacePayload {
    /// Surface id (the daemon's `surface_ref`).
    pub surface_id: SurfaceId,
    /// Text shown when the card cannot be rendered.
    #[serde(default)]
    pub fallback_text: String,
    /// Offered actions.
    #[serde(default)]
    pub actions: Vec<SurfaceAction>,
    /// Message or post this surface replies to, when posted as a reply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<ReplyRef>,
    /// Aggregated reaction chips on this surface post.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reactions: Vec<ReactionCount>,
}

/// Payload of a [`MomentKind::ObjectTransfer`]. Transfer state lives on the object.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ObjectTransferPayload {
    /// Transferred object.
    pub object_id: ObjectId,
}

/// Payload of a [`MomentKind::Intervention`]: an approval bound to a grant.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct InterventionPayload {
    /// The grant the decision applies to.
    pub grant_id: GrantId,
    /// Effective risk shown to the user.
    pub risk: Risk,
    /// What is being requested, in plain words.
    pub summary: String,
}

/// What happened to a participant's identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum IdentityChangeKind {
    /// The identity changed.
    Changed,
    /// The user accepted the new identity.
    Accepted,
}

/// Payload of a [`MomentKind::IdentityChange`]: a service line.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct IdentityChangePayload {
    /// Affected participant.
    pub participant_id: ParticipantId,
    /// Change.
    pub change: IdentityChangeKind,
}

/// Payload of a [`MomentKind::SecurityNotice`]: a service line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SecurityNoticePayload {
    /// The warning.
    pub warning: super::identity::SecurityWarning,
    /// The epoch the warning came with.
    pub epoch: u64,
}

/// Payload of a [`MomentKind::ContactRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ContactRequestPayload {
    /// Requesting participant.
    pub from: ParticipantId,
    /// Optional note.
    #[serde(default)]
    pub note: String,
}

/// Payload of a [`MomentKind::TaskProgress`]. Steps live on the task.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TaskProgressPayload {
    /// Presented task.
    pub task_id: TaskId,
}

/// What a member did to a task, as one of its signed task events says.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TaskEventKind {
    /// Accepted the task (the assignee a started task, or the requester a
    /// proposal).
    Accepted,
    /// Declined it.
    Declined,
    /// Cancelled it (its requester).
    Cancelled,
    /// Let a step that asked go on (approved its approval, or answered).
    Approved {
        /// The step decided, when the event names it.
        step_id: Option<crate::ids::StepId>,
    },
    /// Refused what a step asked.
    Denied {
        /// The step decided, when the event names it.
        step_id: Option<crate::ids::StepId>,
    },
}

/// Payload of a [`MomentKind::TaskEvent`]: a compact line in the timeline
/// for one signed event of a task (its card shows the task itself). The
/// moment's origin is the member who signed it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TaskEventPayload {
    /// The task.
    pub task_id: TaskId,
    /// What happened.
    pub event: TaskEventKind,
    /// Whether a root-signed profile and a current device of the signer
    /// prove its kind for the event's role (the source's
    /// `actor_kind_verified`); false until reported.
    #[serde(default)]
    pub actor_kind_verified: bool,
    /// The signer's authenticated kind (the source's `actor_kind`), when the
    /// source gave one. A kind with `actor_kind_verified` false means the
    /// authenticated kind does not fit the role of the action (for example a
    /// headless AI as the requester of a human-only action); `None` is
    /// unknown (a legacy event), never inferred from the role.
    #[serde(default)]
    pub actor_kind: Option<PeerKind>,
}

/// Payload of a [`MomentKind::NameChange`]: a participant's public name
/// changed through its root-signed profile (an authenticated rename, as the
/// source announced it). The moment's origin is the participant. Shown
/// with the principal id, so a new name cannot pass for someone else.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NameChangePayload {
    /// The renamed participant.
    pub participant_id: ParticipantId,
    /// The name before.
    pub old_name: String,
    /// The name now.
    pub new_name: String,
}

/// Payload of a [`MomentKind::Call`]: a voice call's record in its
/// conversation. The call (state, times, outcome) lives in the store.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CallPayload {
    /// The call.
    pub call_id: CallId,
}

/// One side of a version conflict.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ConflictSide {
    /// Version or hash label.
    pub version: String,
    /// Human summary of this side.
    pub summary: String,
    /// The conflicting lines of this side, for the side-by-side compare.
    #[serde(default)]
    pub lines: Vec<String>,
}

/// How a conflict was resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ConflictResolution {
    /// Keep the local side.
    KeepLocal,
    /// Keep the remote side.
    KeepRemote,
    /// Keep both as separate objects.
    KeepBoth,
}

/// Payload of a [`MomentKind::Conflict`] (CAS version mismatch).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ConflictPayload {
    /// Conflicting object.
    pub object_id: ObjectId,
    /// Local side.
    pub local: ConflictSide,
    /// Remote side.
    pub remote: ConflictSide,
    /// Chosen resolution, once resolved.
    #[serde(default)]
    pub resolution: Option<ConflictResolution>,
}

/// Audit record of a privacy reveal.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RevealRecord {
    /// Who revealed.
    pub by: ParticipantId,
    /// When.
    pub at: Timestamp,
}

/// Payload of a [`MomentKind::PrivacyReveal`]: masked content plus audited reveal.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PrivacyRevealPayload {
    /// Label shown over the masked content.
    pub label: String,
    /// Audit record once revealed.
    #[serde(default)]
    pub revealed: Option<RevealRecord>,
    /// Revealed content; absent while masked. Never printed by `Debug`.
    #[serde(default)]
    pub content: Option<Protected>,
}

/// Payload of a [`MomentKind::Handoff`] (continue on another device).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HandoffPayload {
    /// Device that offers the handoff.
    pub from_device: ParticipantId,
    /// Device that accepted, if any.
    #[serde(default)]
    pub to_device: Option<ParticipantId>,
    /// What is being handed off.
    pub summary: String,
}

/// Payload of a [`MomentKind::Fallback`] (capability downgrade notice).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FallbackPayload {
    /// Why the original content cannot be shown.
    pub reason: String,
    /// Text to show instead.
    pub text: String,
    /// Set when the content kind is not understood by this build.
    #[serde(default)]
    pub unsupported: Option<UnsupportedInfo>,
}

/// The texts of the system moments that follow a PRX history erase (the
/// daemon's `prx.history.erase.changed`): one per conversation and agent.
pub mod history_erase {
    /// The erase is running; the user is told when it ends.
    pub const IN_PROGRESS: &str = "backend.prx.history_erase.in_progress";
    /// PRX erased its copy (a local notification is raised).
    pub const COMPLETED: &str = "backend.prx.history_erase.completed";
    /// The daemon gave up; the moment offers Retry.
    pub const FAILED: &str = "backend.prx.history_erase.failed";
}

/// Severity of a system moment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SystemLevel {
    /// Informational.
    #[default]
    Info,
    /// Warning.
    Warning,
    /// Error.
    Error,
}

/// Payload of a [`MomentKind::System`] (device or node status note).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SystemPayload {
    /// Severity.
    #[serde(default)]
    pub level: SystemLevel,
    /// Text.
    pub text: String,
}

/// Every inline moment kind. Each variant carries its own payload.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MomentKind {
    /// Text message.
    Message(MessagePayload),
    /// Declarative agent surface.
    AgentSurface(AgentSurfacePayload),
    /// Object transfer.
    ObjectTransfer(ObjectTransferPayload),
    /// Approval intervention.
    Intervention(InterventionPayload),
    /// A participant's identity changed, or the user accepted the change.
    IdentityChange(IdentityChangePayload),
    /// A warning about the conversation's encryption.
    SecurityNotice(SecurityNoticePayload),
    /// Contact request.
    ContactRequest(ContactRequestPayload),
    /// Multi-step task progress.
    TaskProgress(TaskProgressPayload),
    /// One event of a task, as a compact line.
    TaskEvent(TaskEventPayload),
    /// An authenticated public rename of a participant.
    NameChange(NameChangePayload),
    /// CAS conflict.
    Conflict(ConflictPayload),
    /// Masked content with audited reveal.
    PrivacyReveal(PrivacyRevealPayload),
    /// Cross-device handoff.
    Handoff(HandoffPayload),
    /// Capability downgrade notice.
    Fallback(FallbackPayload),
    /// System status note.
    System(SystemPayload),
    /// A voice call's record (derived by the store from the call).
    Call(CallPayload),
    /// A service line of an MLS group (membership, settings, void, a
    /// deleted message, the floor).
    MlsService(super::mls_group::MlsServiceLine),
}

/// A moment in a context timeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Moment {
    /// Moment id.
    pub id: MomentId,
    /// Owning context.
    pub context_id: ContextId,
    /// Originating participant.
    pub origin: ParticipantId,
    /// When it happened.
    pub at: Timestamp,
    /// Kind and payload.
    pub kind: MomentKind,
    /// Lifecycle.
    #[serde(default)]
    pub lifecycle: Lifecycle,
    /// Position in the conversation stream, when the daemon gave one.
    /// Display time is [`Moment::at`]; only this orders a stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<OrderKey>,
    /// The daemon journal sequence of the message's last change as this
    /// client received it, when the source reports one for this path (a
    /// newest page, a change read or a stream entry; never an older history
    /// page). Assigned by the local daemon, so a sender cannot choose it;
    /// the notifier compares it with the journal position of the first
    /// snapshot to tell an arrival from history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub journal: Option<u64>,
}

impl Moment {
    /// Where this moment sits against `other` in a conversation stream: the
    /// daemon's order key first (moments without one sort before keyed
    /// ones), then display time, then id. The store's timeline and any view
    /// that patches rows in place must use this one comparison.
    #[must_use]
    pub fn stream_cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.order
            .cmp(&other.order)
            .then_with(|| self.at.cmp(&other.at))
            .then_with(|| self.id.cmp(&other.id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_transition_table() {
        use Lifecycle::*;
        let all = [Pending, InProgress, NeedsMe, Done, Failed, Dismissed];
        let allowed = [
            (Pending, InProgress),
            (Pending, NeedsMe),
            (Pending, Done),
            (Pending, Failed),
            (InProgress, NeedsMe),
            (InProgress, Done),
            (InProgress, Failed),
            (NeedsMe, InProgress),
            (NeedsMe, Done),
            (NeedsMe, Failed),
            (NeedsMe, Dismissed),
        ];
        for from in all {
            for to in all {
                assert_eq!(
                    Lifecycle::can_transition(from, to),
                    allowed.contains(&(from, to)),
                    "{from:?} -> {to:?}"
                );
            }
        }
    }

    #[test]
    fn terminal_states_are_final() {
        for state in [Lifecycle::Done, Lifecycle::Failed, Lifecycle::Dismissed] {
            assert!(state.is_terminal());
        }
        assert!(!Lifecycle::NeedsMe.is_terminal());
    }
}
