// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! What one applied envelope changed, and why an envelope was rejected.

use std::collections::BTreeSet;

use thiserror::Error;

use crate::ids::{
    AccountId, BackupJobId, BlockId, CallId, ContextId, DeviceId, GrantId, MomentId, NodeId,
    ObjectId, ParticipantId, StepId, SurfaceId, TaskId,
};
use crate::model::{
    BackupJobKind, BackupPhase, CallState, CeremonyPhase, Lifecycle, RecoveryPhase, StepState,
    TaskState,
};

/// Why an envelope was not applied.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ApplyError {
    /// The envelope carries a different schema.
    #[error("schema mismatch: expected {expected}, found {found}")]
    SchemaMismatch {
        /// Supported schema.
        expected: &'static str,
        /// Received schema.
        found: String,
    },
    /// Account not in the store.
    #[error("unknown account {0}")]
    UnknownAccount(AccountId),
    /// Node not in the store.
    #[error("unknown node {0}")]
    UnknownNode(NodeId),
    /// Context not in the store.
    #[error("unknown context {0}")]
    UnknownContext(ContextId),
    /// Participant not in the store.
    #[error("unknown participant {0}")]
    UnknownParticipant(ParticipantId),
    /// Moment not in the store.
    #[error("unknown moment {0}")]
    UnknownMoment(MomentId),
    /// Grant not in the store.
    #[error("unknown grant {0}")]
    UnknownGrant(GrantId),
    /// Task not in the store.
    #[error("unknown task {0}")]
    UnknownTask(TaskId),
    /// A moment with this id already exists.
    #[error("moment {0} already exists")]
    DuplicateMoment(MomentId),
    /// A grant with this id already exists.
    #[error("grant {0} already exists")]
    DuplicateGrant(GrantId),
    /// Lifecycle transition not allowed by [`Lifecycle::can_transition`].
    #[error("illegal lifecycle transition for {entity}: {from:?} -> {to:?}")]
    IllegalTransition {
        /// Moment, task, or task step identifier.
        entity: String,
        /// Current lifecycle.
        from: Lifecycle,
        /// Requested lifecycle.
        to: Lifecycle,
    },
    /// Grant already decided.
    #[error("grant {0} is not pending")]
    GrantNotPending(GrantId),
    /// A grant cannot be resolved back to pending.
    #[error("grant {0} cannot be resolved to pending")]
    InvalidGrantResolution(GrantId),
    /// Only approved grants can be revoked.
    #[error("grant {0} is not approved")]
    GrantNotApproved(GrantId),
    /// A payload update tried to change the moment kind.
    #[error("moment {0} cannot change kind")]
    KindMismatch(MomentId),
    /// The moment does not hold the referenced surface.
    #[error("moment {moment} does not hold surface {surface}")]
    SurfaceMismatch {
        /// Moment.
        moment: MomentId,
        /// Surface.
        surface: SurfaceId,
    },
    /// Block not in the surface.
    #[error("unknown block {0}")]
    UnknownBlock(BlockId),
    /// Text was appended to a block without a string `text` field.
    #[error("block {0} has no text field")]
    NotTextBlock(BlockId),
    /// Surface not in the store.
    #[error("unknown surface {0}")]
    UnknownSurface(SurfaceId),
    /// A surface with this id already exists.
    #[error("surface {0} already exists")]
    DuplicateSurface(SurfaceId),
    /// A surface event that is not the next version.
    #[error("surface {surface}: expected version {expected}, found {found}")]
    SurfaceVersion {
        /// Surface.
        surface: SurfaceId,
        /// The version the store accepts next.
        expected: u64,
        /// The version the event carries.
        found: u64,
    },
    /// The surface was closed; it is a frozen record.
    #[error("surface {0} is closed")]
    SurfaceClosed(SurfaceId),
    /// The surface exceeded a renderer limit and shows only its fallback.
    #[error("surface {0} is over a renderer limit")]
    SurfaceOverLimit(SurfaceId),
    /// A surface without a fallback text.
    #[error("surface {0} has no fallback text")]
    MissingFallback(SurfaceId),
    /// Two blocks with one id in a surface.
    #[error("block {0} appears twice")]
    DuplicateBlock(BlockId),
    /// A block inserted past the end of the surface.
    #[error("block {block} cannot be inserted at {index}")]
    InsertOutOfRange {
        /// Block.
        block: BlockId,
        /// Requested position.
        index: usize,
    },
    /// Text was streamed into a block whose stream ended.
    #[error("the stream of block {0} has ended")]
    StreamFinished(BlockId),
    /// A task update whose version does not rise.
    #[error("task {task}: version {found} is not after {current}")]
    StaleTaskVersion {
        /// Task.
        task: TaskId,
        /// Version in the store.
        current: u64,
        /// Version of the update.
        found: u64,
    },
    /// A task update changed who the task belongs to.
    #[error("task {0} cannot change its conversation, requester or assignee")]
    TaskIdentityChanged(TaskId),
    /// Task state transition not allowed by [`TaskState::can_transition`].
    #[error("illegal task transition for {task}: {from:?} -> {to:?}")]
    IllegalTaskTransition {
        /// Task.
        task: TaskId,
        /// Current state.
        from: TaskState,
        /// Requested state.
        to: TaskState,
    },
    /// Step state transition not allowed by [`StepState::can_transition`].
    #[error("illegal step transition for {task}/{step}: {from:?} -> {to:?}")]
    IllegalStepTransition {
        /// Task.
        task: TaskId,
        /// Step.
        step: StepId,
        /// Current state.
        from: StepState,
        /// Requested state.
        to: StepState,
    },
    /// Step not in the task.
    #[error("task {task} has no step {step}")]
    UnknownStep {
        /// Task.
        task: TaskId,
        /// Requested step.
        step: StepId,
    },
    /// A call update whose version does not rise.
    #[error("call {call}: version {found} is not after {current}")]
    StaleCallVersion {
        /// Call.
        call: CallId,
        /// Version in the store.
        current: u64,
        /// Version of the update.
        found: u64,
    },
    /// A call update changed its conversation, peer, caller or direction.
    #[error("call {0} cannot change its conversation, peer, caller or direction")]
    CallIdentityChanged(CallId),
    /// Call state transition not allowed by [`CallState::can_transition`].
    #[error("illegal call transition for {call}: {from:?} -> {to:?}")]
    IllegalCallTransition {
        /// Call.
        call: CallId,
        /// Current state.
        from: CallState,
        /// Requested state.
        to: CallState,
    },
    /// A backup job update whose version does not rise.
    #[error("backup job {job}: version {found} is not after {current}")]
    StaleBackupVersion {
        /// Job.
        job: BackupJobId,
        /// Version in the store.
        current: u64,
        /// Version of the update.
        found: u64,
    },
    /// A ceremony update the ceremony may not make from where it is.
    #[error("illegal ceremony transition: {from:?} -> {to:?}")]
    IllegalCeremonyTransition {
        /// Current phase (none when no ceremony runs).
        from: Option<CeremonyPhase>,
        /// Requested phase.
        to: CeremonyPhase,
    },
    /// A ceremony update changed its ceremony_id or expiry.
    #[error("a running ceremony cannot change its ceremony_id or expiry")]
    CeremonyChanged,
    /// A recovery update the recovery may not make from where it is.
    #[error("illegal recovery transition: {from:?} -> {to:?}")]
    IllegalRecoveryTransition {
        /// Current phase (none when no recovery runs).
        from: Option<RecoveryPhase>,
        /// Requested phase.
        to: RecoveryPhase,
    },
    /// A recovery update changed its account, id or expiry.
    #[error("a running recovery cannot change its account, id or expiry")]
    RecoveryChanged,
    /// A backup job update changed its kind or file.
    #[error("backup job {0} cannot change its kind or file")]
    BackupJobChanged(BackupJobId),
    /// A job phase change not allowed by [`BackupPhase::can_transition`],
    /// or a first report in a phase the job's kind does not start in.
    #[error("illegal {kind:?} job transition for {job}: {from:?} -> {to:?}")]
    IllegalBackupTransition {
        /// Job.
        job: BackupJobId,
        /// Its kind.
        kind: BackupJobKind,
        /// Current phase (the requested one for a first report).
        from: BackupPhase,
        /// Requested phase.
        to: BackupPhase,
    },
    /// A task whose steps and state disagree (who needs the requester,
    /// where, whether a proposal started).
    #[error("task {task}: {problem}")]
    InvalidTask {
        /// Task.
        task: TaskId,
        /// What is wrong.
        problem: &'static str,
    },
}

/// A rejected envelope, kept for the event inspector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    /// Envelope sequence.
    pub seq: u64,
    /// Reason.
    pub error: ApplyError,
}

/// Ids changed by one applied envelope, per collection, so views can notify precisely.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    /// Changed accounts.
    pub accounts: BTreeSet<AccountId>,
    /// Accounts whose app lock answer arrived (state, policy or refusal).
    pub app_locks: BTreeSet<AccountId>,
    /// Accounts whose account code sheet or refusal changed.
    pub app_lock_codes: BTreeSet<AccountId>,
    /// Per account, how many foreground lifecycle reports the daemon
    /// answered (a background answer is not counted).
    pub foreground_answers: std::collections::BTreeMap<AccountId, u32>,
    /// Per account, the phase of the last lifecycle report the daemon
    /// answered (what the daemon has now).
    pub lifecycle_phases: std::collections::BTreeMap<AccountId, crate::intent::AppLockPhase>,
    /// Changed or removed nodes.
    pub nodes: BTreeSet<NodeId>,
    /// Changed devices.
    pub devices: BTreeSet<DeviceId>,
    /// Changed participants.
    pub participants: BTreeSet<ParticipantId>,
    /// Changed or removed contexts.
    pub contexts: BTreeSet<ContextId>,
    /// Changed or removed moments.
    pub moments: BTreeSet<MomentId>,
    /// Messages the daemon announced as received in this batch, with the
    /// journal sequence of the announcement (see
    /// [`crate::DomainEvent::MessageAnnounced`]).
    pub announced: std::collections::BTreeMap<MomentId, u64>,
    /// Surface moments on which the authority refused an action because the
    /// surface had changed: the user reviews them again.
    pub surface_refusals: BTreeSet<MomentId>,
    /// Surfaces whose card runtime state changed (tree, status, session).
    pub cards: BTreeSet<SurfaceId>,
    /// Changed objects.
    pub objects: BTreeSet<ObjectId>,
    /// Changed grants.
    pub grants: BTreeSet<GrantId>,
    /// Changed tasks.
    pub tasks: BTreeSet<TaskId>,
    /// Changed calls.
    pub calls: BTreeSet<CallId>,
    /// Calls whose live bidirectional translation state or subtitles changed.
    pub call_translation: BTreeSet<CallId>,
    /// Contact requests or the request setting changed.
    pub contact_requests: bool,
    /// Changed backup and restore jobs.
    pub backup_jobs: BTreeSet<BackupJobId>,
    /// The creation ceremony changed.
    pub ceremony: bool,
    /// Agents changed: the roster, a record, a creation, the runtime status,
    /// jobs or approvals.
    pub agents: bool,
    /// Standing approvals changed.
    pub standing_approvals: bool,
    /// The audit trail grew.
    pub audit: bool,
    /// The integrations snapshot changed.
    pub integrations: bool,
    /// The pinned order changed.
    pub pin_order: bool,
    /// A collection was listed for the first time.
    pub listings: bool,
    /// Every message body was dropped (an account locked); rows that show
    /// bodies must refresh.
    pub bodies_cleared: bool,
    /// The source status, backend capabilities, daemon info or the failed
    /// effects changed.
    pub source_status: bool,
    /// MLS group state changed: the groups touched (the empty string stands
    /// for account-level state such as the group list and the join owner).
    pub mls: BTreeSet<String>,
    /// MLS groups whose read position was confirmed (`group_id -> read_log_seq`).
    pub mls_marked_read: std::collections::BTreeMap<String, u64>,
    /// MLS groups whose `group.mark_read` RPC failed in this batch.
    pub mls_mark_read_failed: BTreeSet<String>,
    /// Own or contact avatar state changed.
    pub avatars: bool,
    /// Account call settings (`always_relay`) changed.
    pub call_settings: bool,
    /// Effect methods that succeeded in this batch.
    pub succeeded_methods: BTreeSet<String>,
}

impl Changes {
    /// Returns true when nothing changed.
    pub fn is_empty(&self) -> bool {
        self.accounts.is_empty()
            && self.app_locks.is_empty()
            && self.app_lock_codes.is_empty()
            && self.foreground_answers.is_empty()
            && self.lifecycle_phases.is_empty()
            && self.nodes.is_empty()
            && self.devices.is_empty()
            && self.participants.is_empty()
            && self.contexts.is_empty()
            && self.moments.is_empty()
            && self.announced.is_empty()
            && self.surface_refusals.is_empty()
            && self.cards.is_empty()
            && self.objects.is_empty()
            && self.grants.is_empty()
            && self.tasks.is_empty()
            && self.calls.is_empty()
            && self.call_translation.is_empty()
            && !self.contact_requests
            && self.backup_jobs.is_empty()
            && !self.ceremony
            && !self.agents
            && !self.standing_approvals
            && !self.audit
            && !self.integrations
            && !self.pin_order
            && !self.listings
            && !self.bodies_cleared
            && !self.source_status
            && self.mls.is_empty()
            && self.mls_marked_read.is_empty()
            && self.mls_mark_read_failed.is_empty()
            && !self.avatars
            && !self.call_settings
            && self.succeeded_methods.is_empty()
    }

    /// Adds every change of `other` to `self`.
    pub fn merge(&mut self, other: Changes) {
        let Changes {
            accounts,
            app_locks,
            app_lock_codes,
            foreground_answers,
            lifecycle_phases,
            nodes,
            devices,
            participants,
            contexts,
            moments,
            announced,
            surface_refusals,
            cards,
            objects,
            grants,
            tasks,
            calls,
            call_translation,
            contact_requests,
            backup_jobs,
            ceremony,
            agents,
            standing_approvals,
            audit,
            integrations,
            pin_order,
            listings,
            bodies_cleared,
            source_status,
            mls,
            mls_marked_read,
            mls_mark_read_failed,
            avatars,
            call_settings,
            succeeded_methods,
        } = other;
        self.accounts.extend(accounts);
        self.app_locks.extend(app_locks);
        self.app_lock_codes.extend(app_lock_codes);
        for (account, count) in foreground_answers {
            *self.foreground_answers.entry(account).or_default() += count;
        }
        self.lifecycle_phases.extend(lifecycle_phases);
        self.nodes.extend(nodes);
        self.devices.extend(devices);
        self.participants.extend(participants);
        self.contexts.extend(contexts);
        self.moments.extend(moments);
        for (moment, sequence) in announced {
            self.announced.entry(moment).or_insert(sequence);
        }
        self.surface_refusals.extend(surface_refusals);
        self.cards.extend(cards);
        self.objects.extend(objects);
        self.grants.extend(grants);
        self.tasks.extend(tasks);
        self.calls.extend(calls);
        self.call_translation.extend(call_translation);
        self.contact_requests |= contact_requests;
        self.backup_jobs.extend(backup_jobs);
        self.ceremony |= ceremony;
        self.agents |= agents;
        self.standing_approvals |= standing_approvals;
        self.audit |= audit;
        self.integrations |= integrations;
        self.pin_order |= pin_order;
        self.listings |= listings;
        self.bodies_cleared |= bodies_cleared;
        self.source_status |= source_status;
        self.mls.extend(mls);
        for (group, seq) in mls_marked_read {
            let entry = self.mls_marked_read.entry(group).or_insert(0);
            *entry = (*entry).max(seq);
        }
        self.mls_mark_read_failed.extend(mls_mark_read_failed);
        self.avatars |= avatars;
        self.call_settings |= call_settings;
        self.succeeded_methods.extend(succeeded_methods);
    }
}
