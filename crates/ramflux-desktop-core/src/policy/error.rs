// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Why an intent was refused.

use thiserror::Error;

use crate::ids::{
    AccountId, BackupJobId, CallId, ContextId, DeviceId, GrantId, MomentId, NodeId, ObjectId,
    ParticipantId, StandingApprovalId, TaskId,
};

/// Why an intent was refused.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IntentError {
    /// Acting agent is not a known agent participant.
    #[error("actor {0} is not a known agent")]
    UnknownAgent(ParticipantId),
    /// Agents may not perform this intent.
    #[error("agents may not {0}")]
    AgentForbidden(&'static str),
    /// Context not in the store.
    #[error("unknown context {0}")]
    UnknownContext(ContextId),
    /// Moment not in the store.
    #[error("unknown moment {0}")]
    UnknownMoment(MomentId),
    /// Grant not in the store.
    #[error("unknown grant {0}")]
    UnknownGrant(GrantId),
    /// The card changed since the user saw it: review it again first.
    #[error("the card on {0} changed, review it again")]
    CardChanged(MomentId),
    /// Task not in the store.
    #[error("unknown task {0}")]
    UnknownTask(TaskId),
    /// Account not in the store.
    #[error("unknown account {0}")]
    UnknownAccount(AccountId),
    /// Object not in the store.
    #[error("unknown object {0}")]
    UnknownObject(ObjectId),
    /// Node not in the store.
    #[error("unknown node {0}")]
    UnknownNode(NodeId),
    /// Device not in the store.
    #[error("unknown device {0}")]
    UnknownDevice(DeviceId),
    /// Standing approval not in the store.
    #[error("unknown standing approval {0}")]
    UnknownStandingApproval(StandingApprovalId),
    /// Text or path is empty.
    #[error("{0} must not be empty")]
    Empty(&'static str),
    /// The new local code of a restore is not six digits the daemon admits.
    #[error("the local code is not an acceptable six-digit code")]
    InvalidLocalCode,
    /// Grant already decided.
    #[error("grant {0} is not pending")]
    GrantNotPending(GrantId),
    /// Only approved grants can be revoked.
    #[error("grant {0} is not approved")]
    GrantNotApproved(GrantId),
    /// The standing approval is already revoked.
    #[error("standing approval {0} is already revoked")]
    StandingAlreadyRevoked(StandingApprovalId),
    /// The moment is not of the kind the intent targets.
    #[error("moment {moment} is not a {expected} moment")]
    WrongMomentKind {
        /// Moment.
        moment: MomentId,
        /// Expected kind name.
        expected: &'static str,
    },
    /// The moment no longer accepts this intent.
    #[error("moment {0} is not awaiting input")]
    NotActionable(MomentId),
    /// Surface or action not found on the moment.
    #[error("unknown action {action} on moment {moment}")]
    UnknownAction {
        /// Moment.
        moment: MomentId,
        /// Action id.
        action: String,
    },
    /// Action is disabled.
    #[error("action {action} is disabled: {reason}")]
    ActionDisabled {
        /// Action id.
        action: String,
        /// Reason shown to the user.
        reason: String,
    },
    /// The surface changed after the action was shown; the user reviews it again.
    #[error("surface of moment {0} changed since it was shown")]
    SurfaceChanged(MomentId),
    /// A patch left the surface out of date; it waits for a full copy.
    #[error("surface of moment {0} is out of date")]
    SurfaceConflict(MomentId),
    /// The surface exceeds a renderer limit and shows only its fallback.
    #[error("surface of moment {0} exceeds a renderer limit")]
    SurfaceOverLimit(MomentId),
    /// The surface is behind its author; nothing can be acted on until it
    /// catches up.
    #[error("surface of moment {0} is out of sync with its author")]
    SurfaceOutOfSync(MomentId),
    /// Only an out-of-sync surface needs the author's current state.
    #[error("surface of moment {0} is in sync")]
    SurfaceInSync(MomentId),
    /// The backend refused the grant; it is closed and never retried.
    #[error("grant {grant} failed: {failure:?}")]
    GrantFailed {
        /// Grant.
        grant: GrantId,
        /// Why.
        failure: crate::model::GrantFailure,
    },
    /// Task already finished.
    #[error("task {0} is already finished")]
    TaskFinished(TaskId),
    /// Only the task's requester may do this.
    #[error("only the requester of task {0} may do this")]
    NotRequester(TaskId),
    /// The task is not a proposal waiting for confirmation.
    #[error("task {0} is not a proposal")]
    NotAProposal(TaskId),
    /// No decision of the task waits to be sent again.
    #[error("task {0} has no undelivered decision")]
    NothingToRetry(TaskId),
    /// A task is asked of an AI participant only.
    #[error("{0} is not an AI participant")]
    NotAnAgent(ParticipantId),
    /// The surface was closed; it is a frozen record.
    #[error("surface of moment {0} is closed")]
    SurfaceClosed(MomentId),
    /// Context already in the requested pin state.
    #[error("context {0} is already in that pin state")]
    PinUnchanged(ContextId),
    /// Grant expiry is at or before the intent time.
    #[error("grant {0} has expired")]
    GrantExpired(GrantId),
    /// Participant not in the store.
    #[error("unknown participant {0}")]
    UnknownParticipant(ParticipantId),
    /// No contact request with this id.
    #[error("unknown contact request {0}")]
    UnknownContactRequest(String),
    /// The contact request was answered (or expired) already.
    #[error("contact request {0} is not waiting for an answer")]
    ContactRequestNotPending(String),
    /// No closed contact request entry can be forgotten now.
    #[error("there are no old contact request entries to forget")]
    NothingToForget,
    /// The contact request setting is not known yet; clearing keeps it.
    #[error("the contact request setting is not known yet")]
    ContactRequestSettingUnknown,
    /// The participant has no identity change waiting for a decision.
    #[error("participant {0} has no identity change to accept")]
    NoPendingIdentityChange(ParticipantId),
    /// The identity changed again since the sheet was rendered.
    #[error("the identity of {0} changed again; review it again")]
    IdentityChangedAgain(ParticipantId),
    /// Governance on a direct context.
    #[error("context {0} is not a group or space")]
    NotAGroup(ContextId),
    /// Target is not a member of the context.
    #[error("{participant} is not a member of {context}")]
    NotAMember {
        /// Context.
        context: ContextId,
        /// Participant.
        participant: ParticipantId,
    },
    /// Target is already a member of the context.
    #[error("{participant} is already a member of {context}")]
    AlreadyMember {
        /// Context.
        context: ContextId,
        /// Participant.
        participant: ParticipantId,
    },
    /// The object is not in a state that allows this transfer action.
    #[error("object {object} cannot {action} in its current state")]
    TransferState {
        /// Object.
        object: ObjectId,
        /// Attempted action.
        action: &'static str,
    },
    /// The node is already confirmed and pinned.
    #[error("node {0} is already confirmed")]
    NodeAlreadyConfirmed(NodeId),
    /// The node has not been confirmed yet.
    #[error("node {0} is not confirmed")]
    NodeNotConfirmed(NodeId),
    /// The confirmed pin source differs from the discovery.
    #[error("node {0} was discovered with a different pin source")]
    PinMismatch(NodeId),
    /// A node found over plain http is pinned only with its operator's key.
    #[error("node {0} was found over plain http: only an operator key can pin it")]
    HttpNeedsOperatorKey(NodeId),
    /// The operator key does not equal the node's discovered key.
    #[error("the operator key does not match node {0}")]
    OperatorKeyMismatch(NodeId),
    /// An account is bound to the node.
    #[error("node {0} has a bound account")]
    NodeBound(NodeId),
    /// A disabled node cannot be the default, and the default cannot be disabled.
    #[error("node {0} cannot be both default and disabled")]
    DefaultDisabled(NodeId),
    /// The device is already revoked.
    #[error("device {0} is already revoked")]
    DeviceRevoked(DeviceId),
    #[error("a device name is at most {max} bytes")]
    DeviceLabelTooLong {
        /// The limit, in UTF-8 bytes.
        max: usize,
    },
    /// An app lock timeout outside the daemon's range (0 through 86 400 000 ms).
    #[error("app lock timeout {0} ms is out of range")]
    AppLockTimeout(u64),
    /// The backend behind the source cannot perform the method.
    #[error("{method} is not available on this backend: {reason}")]
    UnsupportedByBackend {
        /// Contract method.
        method: &'static str,
        /// Reason shown to the user.
        reason: String,
    },
    /// The typed contact id cannot be used.
    #[error("contact id is not usable: {0:?}")]
    InvalidContactId(crate::intent::ContactIdProblem),
    /// The pasted or imported contact card cannot be used.
    #[error("contact card is not usable: {0:?}")]
    InvalidContactCard(crate::intent::ContactCardProblem),
    /// The contact is listed but this account cannot send to them yet (the
    /// daemon holds none of their verified devices).
    #[error("{0} is not reachable yet")]
    NotReachable(ParticipantId),
    /// The contact link is not in a state that allows the intent.
    #[error("contact {participant} is {link:?}")]
    ContactLinkState {
        /// Participant.
        participant: ParticipantId,
        /// Current link.
        link: crate::model::ContactLink,
    },
    /// A new conversation would reuse the id of a known context.
    #[error("context {0} already exists")]
    ContextExists(ContextId),
    /// The participant's identity changed and the user has not accepted the
    /// change; a new conversation, group or call waits until they review it.
    #[error("the new identity of {0} must be reviewed first")]
    IdentityUnresolved(ParticipantId),
    /// A conversation with this account's own identity.
    #[error("{0} is this account")]
    SelfParticipant(ParticipantId),
    /// The device running this client cannot revoke itself.
    #[error("device {0} is this device")]
    ThisDevice(DeviceId),
    /// Call not in the store.
    #[error("unknown call {0}")]
    UnknownCall(CallId),
    /// Voice calls are one-to-one: only in a direct conversation.
    #[error("context {0} is not a direct conversation")]
    CallNeedsDirect(ContextId),
    /// Another call is under way (one call at a time).
    #[error("another call is under way")]
    CallInProgress,
    /// The call is not in a state this intent applies to (answering or
    /// declining a call that no longer rings, hanging up an ended one).
    #[error("call {0} cannot do this in its current state")]
    CallState(CallId),
    /// The AI participant does not have realtime voice calls enabled and ready.
    #[error("{0} is not configured for voice calls")]
    AgentVoiceCallUnsupported(ParticipantId),
    /// Video calls are not offered for AI participants.
    #[error("video calls are not offered for AI participant {0}")]
    AgentVideoCallUnsupported(ParticipantId),
    /// Backup or restore job not in the store.
    #[error("unknown backup job {0}")]
    UnknownBackupJob(BackupJobId),
    /// Another backup or restore is running (one at a time).
    #[error("another backup or restore is running")]
    BackupInProgress,
    /// The job is not in a phase this intent applies to (installing a
    /// restore that is not verified, cancelling one that is installing or
    /// has ended, installing a backup).
    #[error("backup job {0} cannot do this in its current phase")]
    BackupJobPhase(BackupJobId),
    /// The install request of this restore got no answer, so whether it
    /// started is unknown: it is never sent again (only discarding the job
    /// and checking the backup again is left).
    #[error("whether restore {0} started is unknown; it is not installed again")]
    InstallOutcomeUnknown(BackupJobId),
    /// Too many restores of unknown install outcome are held: no other
    /// install starts until one of them ends or is discarded.
    #[error("too many restores of unknown outcome are held; discard one first")]
    TooManyUnknownInstalls,
    /// The daemon does not offer account creation with a recovery phrase.
    #[error("account creation with a recovery phrase is not offered")]
    CeremonyNotOffered,
    /// The ceremony is not in a phase this intent applies to (or none runs).
    #[error("the recovery phrase ceremony cannot do this now")]
    CeremonyPhase,
    /// The confirmation needs exactly three words, none empty.
    #[error("confirming needs exactly three words")]
    CeremonyWords,
    /// The account cannot own an agent (see [`crate::AgentCustodyProblem`]).
    #[error("this account cannot own an agent: {0:?}")]
    AgentCustody(crate::model::AgentCustodyProblem),
    /// The agent cannot be changed here: this build offers it only as a
    /// typed unavailable reason (see [`crate::AgentUnavailable`]).
    #[error("this agent action is not available: {0:?}")]
    AgentUnavailable(crate::model::AgentUnavailable),
    /// The agent is not in the roster the desktop holds.
    #[error("unknown agent {0}")]
    AgentRecordUnknown(String),
    /// The agent approval is not waiting for an answer (unknown, or
    /// already decided).
    #[error("agent approval {0} is not waiting for an answer")]
    AgentApprovalUnknown(String),
    /// The agent approval has expired.
    #[error("agent approval {0} has expired")]
    AgentApprovalExpired(String),
    /// The account answering is not the owner of the agent the approval names.
    #[error("agent approval {0} belongs to another account")]
    AgentApprovalOwner(String),
    /// The account named as the owner is not the active account.
    #[error("the owner is not the active account")]
    AgentOwnerNotActive,
    /// The agent is retired (state X): it is read only.
    #[error("agent {0} is retired")]
    AgentRecordRetired(String),
    /// The agent's record has no base to send back (read it again first).
    #[error("agent {0} has no base; read it again")]
    AgentRecordBase(String),
    /// The access policy is not one the daemon accepts.
    #[error("the agent access policy is invalid")]
    AgentAccessInvalid,
    /// The agent's persona or configuration is missing a required field.
    #[error("the agent {0} is missing a required field")]
    AgentFieldMissing(&'static str),
    /// The recovery is not in a phase this intent applies to (or none runs).
    #[error("the recovery cannot do this now")]
    RecoveryPhase,
    /// The fingerprint sent is not the one the daemon named.
    #[error("the fingerprint is not the one of the account being recovered")]
    RecoveryAnchor,
    /// The recovery phrase must be 24 recovery words.
    #[error("a recovery phrase has 24 recovery words")]
    RecoveryWords,
    /// An account can be removed from the lock page only while its app lock
    /// is closed with the code attempts used up.
    #[error("the account cannot be removed from this device now")]
    RemoveNotOffered,
    /// Only a person's account has a recovery phrase.
    #[error("only a person's account can be recovered with a phrase")]
    RecoveryNotForKind,
    /// The account is locked: MLS groups take no call.
    #[error("the account is locked")]
    MlsLocked,
    /// No such MLS group is known.
    #[error("unknown group")]
    MlsGroupUnknown,
    /// The group takes no posts and no refresh from this account.
    #[error("this group is read only")]
    MlsReadOnly,
    /// The link failed the local check.
    #[error("the invite link is not valid")]
    MlsLinkInvalid,
    /// A join call is in flight for this account.
    #[error("a join is in flight")]
    MlsJoinBusy,
    /// The join attempt is not the next one.
    #[error("the join attempt is not the next one")]
    MlsJoinAttempt,
    /// The group name is blank or too long.
    #[error("the group name must be 1 to 64 characters")]
    MlsNameInvalid,
    /// The text is blank, or has too many mentions.
    #[error("the post is empty or has too many mentions")]
    MlsPostInvalid,
    /// The bubble to retry is not one that was not sent.
    #[error("there is no unsent post to retry")]
    MlsNothingToRetry,
    /// The group was refreshed less than five seconds ago.
    #[error("the group was refreshed just now")]
    MlsRefreshCoalesced,
    /// The read position is there already.
    #[error("the group is read up to there already")]
    MlsAlreadyRead,
    /// Only an own post that is in the log can be deleted.
    #[error("only an own post in the log can be deleted")]
    MlsNotOwnPost,
    /// Group sending is temporarily busy: no send until the cooldown ends.
    #[error("group sending is temporarily busy")]
    MlsRateLocked,
    /// The invite settings are not offered.
    #[error("the invite settings are not valid")]
    MlsInviteInvalid,
    /// The role of this account does not allow the action.
    #[error("this role cannot do that in the group")]
    MlsNotAllowed,
    /// Another admin action holds the group.
    #[error("another change is in progress in the group")]
    MlsAdminBusy,
    /// Group commits are paced until later.
    #[error("group changes are paced until later")]
    MlsPaced,
    /// The same call is in flight already.
    #[error("that call is in flight already")]
    MlsInFlight,
    /// The group does not need approval.
    #[error("the group does not need approval")]
    MlsApprovalOff,
    /// The change to undo is not the head commit.
    #[error("only the latest change can be undone")]
    MlsVoidTarget,
    /// The setting is not valid or is not a change.
    #[error("the setting is not valid or does not change")]
    MlsSettingInvalid,
    /// The member or request is not one the loaded lists show.
    #[error("the target is not in the loaded list")]
    MlsTargetUnknown,
    /// Catch-up is not running, so there is nothing to skip.
    #[error("catch-up is not running")]
    MlsNotCatchingUp,
    /// The device has to rejoin, so a catch-up cannot be skipped.
    #[error("this device has to rejoin the group")]
    MlsRejoining,
}
