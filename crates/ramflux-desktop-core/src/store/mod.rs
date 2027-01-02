// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The single-writer store (rule R1).
//!
//! [`Store::apply`] is the only way to change domain state. Every other
//! public method borrows immutably.
//!
//! - [`changes`]: [`Changes`], [`ApplyError`] and [`Rejection`].
//! - `reducer`: one validated arm per domain event.
//! - `surfaces`: surface versions, content hashes and states.
//! - `surface_events`: the surface facts the authority reports (snapshot,
//!   action and update answers, removal).
//! - `cards`: the card runtime's facts per surface and the session pool
//!   (two resumed, twenty-four open) with its queued bus steps.
//! - `tasks`: task updates, step changes and where a step needs the
//!   requester; task moments follow their task's state.
//! - `calls`: voice calls and their timeline records.
//! - `identity`: contact identity changes and the security of direct
//!   conversations.
//! - `mls_group`: the MLS groups of the account, their timelines and the
//!   join and send owners.
//! - `contact_requests`: contact requests both ways.
//! - `backup`: full backup and restore jobs.
//! - `ceremony`: the creation ceremony of a born-v3 account.
//! - `recovery`: the recovery ceremony of a born-v3 account.
//! - [`bodies`]: the bounded message-body cache.
//! - `index`: secondary indexes the reducer maintains (timelines, needs-me,
//!   in progress, members, grant and task presenters).

mod backup;
pub mod bodies;
mod calls;
mod cards;
mod ceremony;
mod changes;
mod contact_requests;
mod identity;
mod index;
mod install_marks;
mod mls_admin;
mod mls_group;
pub mod private_file;
mod recovery;
mod reducer;
mod surface_events;
mod surfaces;
mod tasks;

use std::collections::{BTreeMap, BTreeSet};

use crate::event::{EVENT_SCHEMA, EventEnvelope, SourceStatus};
use crate::ids::{
    AccountId, BackupJobId, CallId, ContextId, DeviceId, GrantId, MomentId, NodeId, ObjectId,
    ParticipantId, StandingApprovalId, SurfaceId, TaskId, Timestamp,
};
use crate::model::{
    Account, AccountRemovalReason, AgentApproval, AgentCreation, AgentHostStatus, AgentJob,
    AgentLifecycle, AgentProgress, AgentRecord, AgentRosterState, AppLock, AppLockState,
    AuditEntry, AuraHostStatus, AuraModelsReport, BackupJob, Call, CallTranslationState,
    CallTranslationSubtitle, Capabilities, Ceremony, ContactCard, ContactRequest, Context,
    DaemonInfo, Device, EffectFailure, Grant, Integrations, Listing, Moment, Node, Object,
    Participant, ParticipantKind, PeerKind, RecoveryCeremony, RequestDirection, RequestFloors,
    RequestPolicy, StandingApproval, SyncStatus, Task,
};

pub use bodies::{BodyCache, MAX_BODIES};
pub use cards::{
    CardDue, CardEntry, CardPool, CardRecord, MAX_OPEN, MAX_RESUMED, PoolPlan, ResumedBudget,
};
pub use changes::{ApplyError, Changes, Rejection};
pub use surfaces::{SurfaceRecord, SurfaceState, UpdateRequest};

use index::Indexes;
pub use install_marks::{INSTALL_MARK_SECS, INSTALL_MARKS_FILE, InstallMarks, MAX_INSTALL_MARKS};

/// Maximum number of rejections kept for inspection.
pub const MAX_REJECTIONS: usize = 64;

/// Maximum number of audit records kept in memory.
pub const MAX_AUDIT: usize = 512;

/// Maximum number of failed effects kept for display.
pub const MAX_FAILURES: usize = 32;

/// Maximum number of moments kept in memory per inactive direct-message
/// conversation (sliding window; `NeedsMe` and `InProgress` moments are kept).
pub const MAX_INACTIVE_DM_MOMENTS: usize = 1_000;

/// Normalized domain state.
///
/// Moment rows hold metadata; message text lives in a bounded body cache
/// ([`Store::body`]). Secondary indexes keep every selector proportional to
/// its result.
#[derive(Debug, Clone, Default)]
pub struct Store {
    accounts: BTreeMap<AccountId, Account>,
    /// The account this store belongs to (the one its session shows), when
    /// it was named; agent decisions are refused for any other owner.
    bound_account: Option<AccountId>,
    /// The app lock of each account, once the daemon reported it.
    app_locks: BTreeMap<AccountId, AppLock>,
    /// Accounts whose app lock asks for the account code now (in memory only).
    app_lock_sheets: BTreeSet<AccountId>,
    /// The last refused account code per account (in memory only).
    app_lock_refusals: BTreeMap<AccountId, crate::model::AppLockCodeRefusal>,
    /// The latest daemon report of each account's app lock received on the
    /// current connection (none while disconnected). Only the show gate
    /// for notifications reads it; the lock screen reads `app_locks`.
    app_lock_reports: BTreeMap<AccountId, crate::model::LockReport>,
    nodes: BTreeMap<NodeId, Node>,
    devices: BTreeMap<DeviceId, Device>,
    participants: BTreeMap<ParticipantId, Participant>,
    /// The latest security read of each direct conversation (in memory only).
    security: BTreeMap<ContextId, crate::model::ConversationSecurity>,
    /// Why the last acceptance of a contact's identity change failed.
    identity_failures: BTreeMap<ParticipantId, (crate::model::AcceptFailure, u64, Option<String>)>,
    /// How many acceptance failures were recorded (numbers each one).
    identity_failure_seq: u64,
    /// Direct conversations whose last send an identity change refused.
    send_blocked: BTreeMap<ContextId, (ParticipantId, Option<MomentId>)>,
    /// Monotonic counter incremented when a participant's identity state,
    /// root commitment, or trust acceptance changes.
    identity_change_gen: BTreeMap<ParticipantId, u64>,
    /// Unfinished `conversation.send` operations reconciled on reconnect/unlock.
    pending_sends: BTreeMap<String, crate::model::PendingSend>,
    contexts: BTreeMap<ContextId, Context>,
    moments: BTreeMap<MomentId, Moment>,
    objects: BTreeMap<ObjectId, Object>,
    grants: BTreeMap<GrantId, Grant>,
    standing_approvals: BTreeMap<StandingApprovalId, StandingApproval>,
    tasks: BTreeMap<TaskId, Task>,
    calls: BTreeMap<CallId, Call>,
    call_translations: BTreeMap<CallId, CallTranslationState>,
    call_translation_subtitles: BTreeMap<CallId, Vec<CallTranslationSubtitle>>,
    backup_jobs: BTreeMap<BackupJobId, BackupJob>,
    /// The order in which each job was first seen (the daemon's times are
    /// whole seconds, so two jobs can start in the same one).
    backup_order: BTreeMap<BackupJobId, u64>,
    /// Restores whose install outcome is unknown, shared by every store of
    /// the process (see [`InstallMarks`]).
    install_marks: InstallMarks,
    /// The install requests this store's session sent that have no answer
    /// yet, in sending order (see [`Store::before_send`]).
    installs_in_flight: Vec<BackupJobId>,
    ceremony: Option<Ceremony>,
    ceremony_revision: u64,
    recovery: Option<RecoveryCeremony>,
    recovery_revision: u64,
    /// Named agents by anchor, as the daemon last reported them.
    agents: BTreeMap<String, AgentRecord>,
    /// The roster's read state; `None` until the first read.
    agent_roster: Option<AgentRosterState>,
    /// Creation requests this desktop started, by request id.
    agent_creations: BTreeMap<String, AgentCreation>,
    /// The PRX catalog of models, tools and reserved names; `None` until read.
    agent_catalog: Option<crate::model::AgentCatalog>,
    /// The PRX runtime status; `None` until it is read.
    agent_host: Option<AgentHostStatus>,
    /// The local Aura voice runtime status (`aura.host.manage`); `None` until read.
    aura_host: Option<AuraHostStatus>,
    /// Last model verification report from `aura.host.manage` `models`.
    aura_models_report: Option<AuraModelsReport>,
    /// The numbered runtime answer with the highest number, as it arrived
    /// (before a refusal is merged into the shown status).
    host_newest: Option<AgentHostStatus>,
    /// The adoptable runtime answer with the highest number, and the state
    /// directory it names.
    host_adoptable: Option<(u64, std::path::PathBuf)>,
    /// The highest number of an answered runtime change (install, restart,
    /// stop, uninstall; answered or refused): an older answer is stale.
    host_floor: u64,
    /// PRX jobs by agent anchor.
    agent_jobs: BTreeMap<String, Vec<AgentJob>>,
    /// Approvals of agents waiting for an answer.
    agent_approvals: Vec<AgentApproval>,
    /// Transient live `agent.progress` per conversation (in memory only).
    agent_progress: BTreeMap<ContextId, AgentProgress>,
    /// The journal cursor of the last agent read.
    agent_cursor: Option<String>,
    audit: Vec<AuditEntry>,
    integrations: Integrations,
    capabilities: Capabilities,
    daemon: Option<DaemonInfo>,
    sync: Option<SyncStatus>,
    /// Message gate verdicts and reported schema generations by account;
    /// an account without one is open.
    schema: BTreeMap<AccountId, (crate::SchemaGate, Option<i64>)>,
    own_card: Option<ContactCard>,
    contact_requests: BTreeMap<(ParticipantId, RequestDirection), ContactRequest>,
    request_policy: Option<RequestPolicy>,
    request_floors: Option<RequestFloors>,
    request_read_error: Option<String>,
    username: Option<crate::UsernameStatus>,
    account_reach: Option<crate::AccountReachState>,
    call_always_relay: Option<bool>,
    /// The last `@name` lookup's answer of each account (`None`: a lookup
    /// made with no account open).
    username_lookups: BTreeMap<Option<AccountId>, crate::UsernameLookup>,
    /// Progress of the last username claim or change of each account.
    username_claims: BTreeMap<AccountId, crate::UsernameClaim>,
    /// Own profile avatar state for this account.
    own_avatar: crate::model::OwnAvatarState,
    /// Contact avatars keyed by participant id.
    contact_avatars: BTreeMap<ParticipantId, crate::model::ContactAvatarState>,
    failures: Vec<EffectFailure>,
    /// Monotonic 1-based sequence number of each retained entry in `failures`.
    failure_seqs: Vec<u64>,
    failures_total: u64,
    pin_order: Vec<ContextId>,
    listed: BTreeSet<Listing>,
    needs_me_since: BTreeMap<MomentId, Timestamp>,
    surfaces: BTreeMap<MomentId, SurfaceRecord>,
    surface_ids: BTreeMap<SurfaceId, MomentId>,
    cards: CardPool,
    card_records: BTreeMap<SurfaceId, CardRecord>,
    card_due: Vec<CardDue>,
    source_status: SourceStatus,
    last_seq: u64,
    last_at: Timestamp,
    rejections: Vec<Rejection>,
    index: Indexes,
    bodies: BodyCache,
    /// MLS groups of the account (in memory only).
    mls: mls_group::MlsState,
    /// The most recent account session termination reported by the daemon
    /// (`deleted`, `remote_deleted`, `unlinked`, or `removed`), shown on the
    /// account picker or onboarding screen until another account opens.
    last_session_ended: Option<(AccountId, AccountRemovalReason)>,
    /// The journal position of the first read-model answer this store saw.
    journal_snapshot: Option<u64>,
    /// Moments whose voice messages have been marked played monotonically in this session.
    voice_played: BTreeSet<MomentId>,
    /// Hydrated or live-updated voice message transcripts keyed by `(context_id, key)`,
    /// where `key` is the moment id (`msg:<cid>:<mid>`, `<mid>`) or MLS `post_id`.
    voice_transcripts: BTreeMap<(ContextId, String), crate::model::VoiceTranscriptView>,
    /// Local UI collapse toggle for `Ready` voice message transcripts (`(context_id, moment_id)`).
    collapsed_voice_transcripts: BTreeSet<(ContextId, MomentId)>,
    /// Authoritative surface card reactions received via `message.read` before `surface.get` creates the moment.
    pending_surface_reactions: BTreeMap<MomentId, Vec<crate::model::ReactionCount>>,
    /// Reactor identifiers or display labels per emoji token on direct moments (`message.read` `actors`/`by`).
    reaction_actors: BTreeMap<MomentId, BTreeMap<String, Vec<String>>>,
}

impl Store {
    /// The restores whose install outcome is unknown.
    pub fn install_marks(&self) -> &InstallMarks {
        &self.install_marks
    }

    /// Uses `marks`, the handle every store of the process shares.
    pub fn share_install_marks(&mut self, marks: InstallMarks) {
        self.install_marks = marks;
    }

    /// Returns any explicit reactor identifiers or display labels recorded for
    /// `token` on `moment_id`.
    #[must_use]
    pub fn reaction_actors(&self, moment_id: &MomentId, token: &str) -> Option<&[String]> {
        self.reaction_actors.get(moment_id).and_then(|m| m.get(token)).map(Vec::as_slice)
    }

    /// Returns whether the `Ready` voice message transcript of `(context_id, moment_id)`
    /// is currently collapsed by the user in this session.
    #[must_use]
    pub fn is_voice_transcript_collapsed(
        &self,
        context_id: &ContextId,
        moment_id: &MomentId,
    ) -> bool {
        self.collapsed_voice_transcripts.contains(&(context_id.clone(), moment_id.clone()))
    }

    /// Creates an empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an empty store keeping at most `capacity` message bodies.
    pub fn with_body_capacity(capacity: usize) -> Self {
        Self { bodies: BodyCache::with_capacity(capacity), ..Self::default() }
    }

    /// Applies one envelope.
    ///
    /// Envelopes with `seq <= last_seq` are ignored and return empty changes.
    /// A rejected envelope changes no domain state; its `seq` is still
    /// consumed (except on schema mismatch) so redelivery stays idempotent,
    /// and the error is recorded in [`Store::rejections`].
    ///
    /// # Errors
    ///
    /// Returns [`ApplyError`] when the schema differs or the event is not
    /// valid against the current state (unknown ids, illegal lifecycle
    /// transitions, kind changes).
    pub fn apply(&mut self, env: &EventEnvelope) -> Result<Changes, ApplyError> {
        if env.schema != EVENT_SCHEMA {
            let error =
                ApplyError::SchemaMismatch { expected: EVENT_SCHEMA, found: env.schema.clone() };
            self.record(env.seq, error.clone());
            return Err(error);
        }
        if env.seq <= self.last_seq {
            return Ok(Changes::default());
        }
        self.last_seq = env.seq;
        let mut changes = Changes::default();
        match self.reduce(env.at, &env.event, &mut changes) {
            Ok(()) => {
                if env.at.0 > self.last_at.0 {
                    self.last_at = env.at;
                }
                Ok(changes)
            }
            Err(error) => {
                self.record(env.seq, error.clone());
                Err(error)
            }
        }
    }

    fn record(&mut self, seq: u64, error: ApplyError) {
        if self.rejections.len() == MAX_REJECTIONS {
            self.rejections.remove(0);
        }
        self.rejections.push(Rejection { seq, error });
    }

    /// Last applied sequence number (0 before any envelope).
    pub fn last_seq(&self) -> u64 {
        self.last_seq
    }

    /// Monotonic timestamp of the most recently applied valid envelope (`Timestamp(0)` before any).
    #[must_use]
    pub fn last_at(&self) -> Timestamp {
        self.last_at
    }

    /// Current source status.
    pub fn source_status(&self) -> SourceStatus {
        self.source_status
    }

    /// Unfinished `conversation.send` operations reconciled via
    /// `conversation.send.pending` / `conversation.send.status`.
    pub fn pending_sends(&self) -> impl Iterator<Item = &crate::model::PendingSend> {
        self.pending_sends.values()
    }

    /// One unfinished `conversation.send` operation by `operation_id`.
    pub fn pending_send(&self, operation_id: &str) -> Option<&crate::model::PendingSend> {
        self.pending_sends.get(operation_id)
    }

    /// Most recent rejections, oldest first, at most [`MAX_REJECTIONS`].
    pub fn rejections(&self) -> &[Rejection] {
        &self.rejections
    }

    /// Whether the source has listed `listing` (so an empty collection is
    /// empty, not still loading).
    pub fn is_listed(&self, listing: Listing) -> bool {
        self.listed.contains(&listing)
    }

    /// Pinned contexts in the order they were pinned.
    pub fn pin_order(&self) -> &[ContextId] {
        &self.pin_order
    }

    /// When a `NeedsMe` moment entered that state.
    pub fn needs_me_since(&self, id: &MomentId) -> Option<Timestamp> {
        self.needs_me_since.get(id).copied()
    }

    /// Names the account this store belongs to (the session's account).
    pub fn bind_account(&mut self, id: AccountId) {
        self.bound_account = Some(id);
    }

    /// The account this store belongs to, when it was named.
    pub fn bound_account(&self) -> Option<&AccountId> {
        self.bound_account.as_ref()
    }

    /// Account by id.
    pub fn account(&self, id: &AccountId) -> Option<&Account> {
        self.accounts.get(id)
    }

    /// The most recent account session termination notice, if any.
    pub fn last_session_ended(&self) -> Option<&(AccountId, AccountRemovalReason)> {
        self.last_session_ended.as_ref()
    }

    /// Records a terminal session-ended notice mirrored from a closing account
    /// scope into the daemon/entry store so the onboarding page can display it.
    pub fn record_session_ended(&mut self, account_id: AccountId, reason: AccountRemovalReason) {
        self.last_session_ended = Some((account_id, reason));
    }

    /// The app lock of an account, once the daemon has reported it (`None`
    /// while it is loading).
    pub fn app_lock(&self, id: &AccountId) -> Option<&AppLock> {
        self.app_locks.get(id)
    }

    /// The latest daemon report of an account's app lock received on the
    /// current connection (`None` before the first one, and after the
    /// connection went until the lock is read again). The lock screen does
    /// not read it.
    pub fn app_lock_report(&self, id: &AccountId) -> Option<&crate::model::LockReport> {
        self.app_lock_reports.get(id)
    }

    /// Whether the daemon asked for the account code of this account's app lock change.
    pub fn app_lock_sheet_open(&self, id: &AccountId) -> bool {
        self.app_lock_sheets.contains(id)
    }

    /// The accounts whose app lock asks for the account code now.
    pub fn app_lock_sheets(&self) -> impl Iterator<Item = &AccountId> {
        self.app_lock_sheets.iter()
    }

    /// The last account code refusal of this account's app lock or unlock.
    pub fn app_lock_refusal(&self, id: &AccountId) -> Option<crate::model::AppLockCodeRefusal> {
        self.app_lock_refusals.get(id).copied()
    }

    /// Whether the app lock holds any account of this store closed now (an
    /// account session's store holds its own account's lock only).
    pub fn any_app_locked(&self) -> bool {
        self.app_locks.keys().any(|id| self.app_locked(id))
    }

    /// Whether the app lock holds the account closed now: the lock screen
    /// stands in for it until the account code opens it. This is the broad
    /// reading used to cover content (it also counts a session-locked
    /// account whose app lock is on); which account a lock page binds to,
    /// and whether the picker is offered, follow [`Store::app_lock_holds`]
    /// and the window's rule (lead decision 10.17).
    pub fn app_locked(&self, id: &AccountId) -> bool {
        self.app_lock(id).is_some_and(|lock| {
            // A lock on an account the daemon reports locked holds it closed too.
            lock.state == AppLockState::Locked
                || (lock.enabled
                    && self
                        .account(id)
                        .is_some_and(|a| a.lock_state == crate::model::LockState::Locked))
        })
    }

    /// Whether the account is held by its app lock (lead decision 10.17,
    /// "H"): the broad reading of [`Store::app_locked`], except for an
    /// account the daemon merely never opened since it started (it reports
    /// the lock not `engaged`). Every engagement and every unknown or
    /// unreadable lock counts (fail closed).
    pub fn app_lock_holds(&self, id: &AccountId) -> bool {
        self.app_locked(id) && self.app_lock(id).is_none_or(|lock| lock.engaged != Some(false))
    }

    /// Whether the daemon reports the account locked (an account the store
    /// does not know is not).
    fn is_locked(&self, id: &AccountId) -> bool {
        self.account(id).is_some_and(|a| a.lock_state == crate::model::LockState::Locked)
    }

    /// All accounts ordered by id.
    pub fn accounts(&self) -> impl Iterator<Item = &Account> {
        self.accounts.values()
    }

    /// Resolves the local `account_id` of a hosted agent owned by `owner`
    /// matching `agent_anchor` from `account.list` `account_details`.
    ///
    /// Returns `None` when no local `HeadlessAi` account matches both the
    /// custodian `owner` and `agent_anchor` (never falls back to returning
    /// `agent_anchor`).
    pub fn hosted_agent_account_id(
        &self,
        owner: &AccountId,
        agent_anchor: &str,
    ) -> Option<&AccountId> {
        if agent_anchor.trim().is_empty() {
            return None;
        }
        self.accounts
            .values()
            .find(|account| {
                account.kind == crate::model::AccountKind::HeadlessAi
                    && account.account_anchor.as_deref() == Some(agent_anchor)
                    && account.custodian_account_id.as_ref() == Some(owner)
            })
            .map(|account| &account.id)
    }

    /// Node by id.
    pub fn node(&self, id: &NodeId) -> Option<&Node> {
        self.nodes.get(id)
    }

    /// All nodes ordered by id.
    pub fn nodes(&self) -> impl Iterator<Item = &Node> {
        self.nodes.values()
    }

    /// Device by id.
    pub fn device(&self, id: &DeviceId) -> Option<&Device> {
        self.devices.get(id)
    }

    /// All devices ordered by id.
    pub fn devices(&self) -> impl Iterator<Item = &Device> {
        self.devices.values()
    }

    /// Participant by id.
    pub fn participant(&self, id: &ParticipantId) -> Option<&Participant> {
        self.participants.get(id)
    }

    /// All participants ordered by id.
    pub fn participants(&self) -> impl Iterator<Item = &Participant> {
        self.participants.values()
    }

    /// Context by id.
    pub fn context(&self, id: &ContextId) -> Option<&Context> {
        self.contexts.get(id)
    }

    /// All contexts ordered by id.
    pub fn contexts(&self) -> impl Iterator<Item = &Context> {
        self.contexts.values()
    }

    /// Moment by id.
    pub fn moment(&self, id: &MomentId) -> Option<&Moment> {
        self.moments.get(id)
    }

    /// All moments ordered by id.
    pub fn moments(&self) -> impl Iterator<Item = &Moment> {
        self.moments.values()
    }

    /// Object by id.
    pub fn object(&self, id: &ObjectId) -> Option<&Object> {
        self.objects.get(id)
    }

    /// All objects ordered by id.
    pub fn objects(&self) -> impl Iterator<Item = &Object> {
        self.objects.values()
    }

    /// Grant by id.
    pub fn grant(&self, id: &GrantId) -> Option<&Grant> {
        self.grants.get(id)
    }

    /// All grants ordered by id.
    pub fn grants(&self) -> impl Iterator<Item = &Grant> {
        self.grants.values()
    }

    /// Standing approval by id.
    pub fn standing_approval(&self, id: &StandingApprovalId) -> Option<&StandingApproval> {
        self.standing_approvals.get(id)
    }

    /// All standing approvals ordered by id.
    pub fn standing_approvals(&self) -> impl Iterator<Item = &StandingApproval> {
        self.standing_approvals.values()
    }

    /// Audit records, oldest first, at most [`MAX_AUDIT`].
    pub fn audit(&self) -> &[AuditEntry] {
        &self.audit
    }

    /// The read-only integrations snapshot.
    pub fn integrations(&self) -> &Integrations {
        &self.integrations
    }

    /// What the backend cannot do, with reasons.
    pub fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    /// Why `method` is unavailable on this backend, if it is.
    pub fn unsupported_reason(&self, method: &str) -> Option<&str> {
        self.capabilities.unsupported_reason(method)
    }

    /// What the local daemon last reported about itself.
    pub fn daemon(&self) -> Option<&DaemonInfo> {
        self.daemon.as_ref()
    }

    /// Whether `account`'s message traffic may flow (open unless the source
    /// said otherwise).
    pub fn schema_gate(&self, account: &AccountId) -> crate::SchemaGate {
        self.schema.get(account).map_or(crate::SchemaGate::Open, |(gate, _)| *gate)
    }

    /// The schema generation the daemon reported for `account`, if it did.
    pub fn schema_generation(&self, account: &AccountId) -> Option<i64> {
        self.schema.get(account).and_then(|(_, generation)| *generation)
    }

    /// How the source is kept up to date, once it said so.
    pub fn sync_status(&self) -> Option<&SyncStatus> {
        self.sync.as_ref()
    }

    /// This account's contact card, once the backend exported it.
    pub fn own_contact_card(&self) -> Option<&ContactCard> {
        self.own_card.as_ref()
    }

    /// Contact requests both ways, by peer then direction.
    pub fn contact_requests(&self) -> impl Iterator<Item = &ContactRequest> {
        self.contact_requests.values()
    }

    /// The request with `peer` in `direction`, if there is one.
    pub fn contact_request(
        &self,
        peer: &ParticipantId,
        direction: RequestDirection,
    ) -> Option<&ContactRequest> {
        self.contact_requests.get(&(peer.clone(), direction))
    }

    /// The incoming request with id `id`, if there is one.
    pub fn contact_request_by_id(&self, id: &str) -> Option<&ContactRequest> {
        self.contact_requests.values().find(|r| r.id == id)
    }

    /// This account's username as last reported.
    pub fn username(&self) -> Option<&crate::UsernameStatus> {
        self.username.as_ref()
    }

    /// This account's open-account messaging reach state, once reported.
    pub fn account_reach(&self) -> Option<crate::AccountReachState> {
        self.account_reach
    }

    /// This account's call relay-only ICE policy (`call.settings.get` / `set`).
    pub fn call_always_relay(&self) -> Option<bool> {
        self.call_always_relay
    }

    /// The answer to the last `@name` lookup, when it was made for
    /// `account` (the account now active). Another account's answer is not
    /// shown.
    pub fn username_lookup(&self, account: Option<&AccountId>) -> Option<&crate::UsernameLookup> {
        self.username_lookups.get(&account.cloned())
    }

    /// Progress of the last username claim or change of `account`. Another
    /// account's claim is not shown.
    pub fn username_claim(&self, account: &AccountId) -> Option<&crate::UsernameClaim> {
        self.username_claims.get(account)
    }

    /// Why the contact requests could not be read just now, until they are
    /// listed again (the daemon has them; the known ones may be stale).
    pub fn contact_requests_read_error(&self) -> Option<&str> {
        self.request_read_error.as_deref()
    }

    /// The account's contact request setting, once the source reported it.
    pub fn request_policy(&self) -> Option<RequestPolicy> {
        self.request_policy
    }

    /// The daemon's bound on remembered requester identities, when it
    /// reports one.
    pub fn request_floors(&self) -> Option<RequestFloors> {
        self.request_floors
    }

    /// Effects that failed, oldest first, at most [`MAX_FAILURES`].
    pub fn failures(&self) -> &[EffectFailure] {
        &self.failures
    }

    /// Effects that failed alongside their immutable 1-based sequence numbers,
    /// oldest first. Sequence numbers stay stable when earlier entries are
    /// removed by `EffectSucceeded`.
    pub fn failures_with_seq(&self) -> impl DoubleEndedIterator<Item = (u64, &EffectFailure)> {
        self.failure_seqs.iter().copied().zip(self.failures.iter())
    }

    /// How many effects failed since the store was created (keeps counting
    /// past [`MAX_FAILURES`]), so a view can tell which failures are new.
    pub fn failures_total(&self) -> u64 {
        self.failures_total
    }

    /// The failures recorded after the count was `since`, oldest first
    /// (those still kept).
    pub fn failures_since(&self, since: u64) -> &[EffectFailure] {
        let start = self.failure_seqs.partition_point(|&seq| seq <= since);
        &self.failures[start..]
    }

    /// Task by id.
    pub fn task(&self, id: &TaskId) -> Option<&Task> {
        self.tasks.get(id)
    }

    /// The daemon journal position of the first read-model answer this
    /// store saw (see [`crate::DomainEvent::JournalSnapshot`]), once one
    /// arrived.
    pub fn journal_snapshot(&self) -> Option<u64> {
        self.journal_snapshot
    }

    /// The text of a message moment, while its body is in memory. `None`
    /// for other kinds and for bodies evicted or dropped on lock; the view
    /// then asks the source to deliver it again.
    pub fn body(&self, id: &MomentId) -> Option<&str> {
        self.bodies.get(id).map(|text| &**text)
    }

    /// The message-body cache (size and capacity).
    pub fn bodies(&self) -> &BodyCache {
        &self.bodies
    }

    /// Moments of one context in stream order (order key, then `(at, id)`); O(k).
    pub fn context_moments(&self, id: &ContextId) -> impl DoubleEndedIterator<Item = &Moment> {
        self.index
            .timeline
            .get(id)
            .into_iter()
            .flatten()
            .filter_map(|(_, _, moment)| self.moments.get(moment))
    }

    /// Number of moments in one context.
    pub fn context_moment_count(&self, id: &ContextId) -> usize {
        self.index.timeline.get(id).map_or(0, std::collections::BTreeSet::len)
    }

    /// `NeedsMe` moments with the time they entered it, oldest first (then
    /// by id); O(k).
    pub fn needs_me(&self) -> impl Iterator<Item = (Timestamp, &Moment)> {
        self.index
            .needs_me
            .iter()
            .filter_map(|(since, id)| self.moments.get(id).map(|m| (*since, m)))
    }

    /// `NeedsMe` moments of one context, by id.
    pub fn needs_me_in(&self, context: &ContextId) -> impl Iterator<Item = &Moment> {
        self.index
            .needs_me_by_context
            .get(context)
            .into_iter()
            .flatten()
            .filter_map(|id| self.moments.get(id))
    }

    /// `InProgress` moments, by id.
    pub fn in_progress(&self) -> impl Iterator<Item = &Moment> {
        self.index.in_progress.iter().filter_map(|id| self.moments.get(id))
    }

    /// Contexts `participant` is a member of, by id.
    pub fn contexts_of(&self, participant: &ParticipantId) -> impl Iterator<Item = &Context> {
        self.index
            .contexts_by_participant
            .get(participant)
            .into_iter()
            .flatten()
            .filter_map(|id| self.contexts.get(id))
    }

    /// Moments presenting `grant` (interventions, approval blocks), by id.
    pub fn grant_presenters(&self, grant: &GrantId) -> impl Iterator<Item = &Moment> {
        self.index
            .grant_presenters
            .get(grant)
            .into_iter()
            .flatten()
            .filter_map(|id| self.moments.get(id))
    }

    /// Task progress moments presenting `task`, by id.
    pub fn task_presenters(&self, task: &TaskId) -> impl Iterator<Item = &Moment> {
        self.index
            .task_presenters
            .get(task)
            .into_iter()
            .flatten()
            .filter_map(|id| self.moments.get(id))
    }

    /// Tasks with a step waiting on `grant`, by id.
    pub fn step_owners(&self, grant: &GrantId) -> impl Iterator<Item = &Task> {
        self.index.step_owners.get(grant).into_iter().flatten().filter_map(|id| self.tasks.get(id))
    }

    /// All tasks ordered by id.
    pub fn tasks(&self) -> impl Iterator<Item = &Task> {
        self.tasks.values()
    }

    /// Call by id.
    pub fn call(&self, id: &CallId) -> Option<&Call> {
        self.calls.get(id)
    }

    /// All calls ordered by id.
    pub fn calls(&self) -> impl Iterator<Item = &Call> {
        self.calls.values()
    }

    /// Live bidirectional translation state for `call_id`, if any.
    pub fn call_translation(&self, call_id: &CallId) -> Option<&CallTranslationState> {
        self.call_translations.get(call_id)
    }

    /// Bounded live bilingual subtitle clauses for `call_id`, oldest first.
    pub fn call_translation_subtitles(&self, call_id: &CallId) -> &[CallTranslationSubtitle] {
        self.call_translation_subtitles.get(call_id).map_or(&[], Vec::as_slice)
    }

    /// Backup or restore job by id.
    pub fn backup_job(&self, id: &BackupJobId) -> Option<&BackupJob> {
        self.backup_jobs.get(id)
    }

    /// All backup and restore jobs ordered by id.
    pub fn backup_jobs(&self) -> impl Iterator<Item = &BackupJob> {
        self.backup_jobs.values()
    }

    /// The creation ceremony of a born-v3 account: the running one, or
    /// the last one that ended. Never holds the recovery phrase.
    pub fn ceremony(&self) -> Option<&Ceremony> {
        self.ceremony.as_ref()
    }

    /// How many ceremony updates were applied. A view that opens while an
    /// ended ceremony is on record compares revisions to tell the next
    /// ceremony's news from the old record.
    pub fn ceremony_revision(&self) -> u64 {
        self.ceremony_revision
    }

    /// The agent with `anchor`, when the daemon reported it.
    pub fn agent(&self, anchor: &str) -> Option<&AgentRecord> {
        self.agents.get(anchor)
    }

    /// The agents, in anchor order.
    pub fn agents(&self) -> impl Iterator<Item = &AgentRecord> {
        self.agents.values()
    }

    /// The roster agent an approval names: by anchor, principal id, runtime name,
    /// or the verified AI participant of `approval.conversation_id` when `approval.agent` is omitted.
    pub fn agent_of_approval(&self, approval: &AgentApproval) -> Option<&AgentRecord> {
        if let Some(found) = self.agents.values().find(|record| record.is_named(&approval.agent)) {
            return Some(found);
        }
        if approval.conversation_id.is_empty() {
            return None;
        }
        let cid = crate::ids::ContextId::new(&approval.conversation_id);
        let ctx = self.contexts.get(&cid)?;
        for pid in &ctx.participants {
            if let Some(found) = self.agents.values().find(|record| record.is_named(pid.as_str())) {
                return Some(found);
            }
        }
        let ai_participants: Vec<_> = ctx
            .participants
            .iter()
            .filter_map(|pid| self.participants.get(pid))
            .filter(|p| p.kind == crate::model::ParticipantKind::Agent || p.ai_flag)
            .collect();
        if ai_participants.len() == 1 {
            let ai_name = ai_participants[0].display.trim();
            if !ai_name.is_empty() {
                let mut by_name = self.agents.values().filter(|record| {
                    record.lifecycle == crate::model::AgentLifecycle::Active
                        && record.persona.name.trim() == ai_name
                });
                if let (Some(only), None) = (by_name.next(), by_name.next()) {
                    return Some(only);
                }
            }
        }
        None
    }

    /// The roster's read state (loading until the first read).
    pub fn agent_roster(&self) -> AgentRosterState {
        self.agent_roster.clone().unwrap_or(AgentRosterState::Loading)
    }

    /// The creation request with `request_id`, if this desktop started it.
    pub fn agent_creation(&self, request_id: &str) -> Option<&AgentCreation> {
        self.agent_creations.get(request_id)
    }

    /// The creation requests this desktop started, in request-id order.
    pub fn agent_creations(&self) -> impl Iterator<Item = &AgentCreation> {
        self.agent_creations.values()
    }

    /// The PRX runtime status, when it was read.
    pub fn agent_host(&self) -> Option<&AgentHostStatus> {
        self.agent_host.as_ref()
    }

    /// The local Aura voice runtime status (`aura.host.manage`), when read.
    pub fn aura_host(&self) -> Option<&AuraHostStatus> {
        self.aura_host.as_ref()
    }

    /// The last model readiness report from `aura.host.manage` `models`, when read.
    pub fn aura_models_report(&self) -> Option<&AuraModelsReport> {
        self.aura_models_report.as_ref()
    }

    /// Owned [`AgentRecord`] corresponding to conversation participant `id`
    /// (matching anchor, `principal-<anchor>`, runtime name, participant
    /// `root_commitment`, or local hosted `HeadlessAi` account mapping).
    pub fn agent_for_participant(&self, id: &ParticipantId) -> Option<&AgentRecord> {
        if let Some(found) = self.agents.values().find(|record| record.is_named(id.as_str())) {
            return Some(found);
        }
        if let Some(root) =
            self.participants.get(id).and_then(|participant| participant.root_commitment.as_deref())
            && !root.is_empty()
            && let Some(found) =
                self.agents.get(root).or_else(|| self.agents.values().find(|r| r.is_named(root)))
        {
            return Some(found);
        }
        let anchor = self.accounts.values().find_map(|account| {
            let matches_id = account.self_participant_id.as_ref() == Some(id)
                || account.id.as_str() == id.as_str();
            matches_id.then_some(account.account_anchor.as_deref()).flatten()
        })?;
        self.agents.get(anchor)
    }

    /// Whether `id` is known to be an AI agent (from its participant row,
    /// root-signed/asserted peer kind, or the owned agent roster).
    pub fn participant_is_agent(&self, id: &ParticipantId) -> bool {
        self.participants.get(id).is_some_and(|p| {
            p.kind == ParticipantKind::Agent
                || p.ai_flag
                || matches!(p.kind_claim.kind(), Some(PeerKind::HeadlessAi | PeerKind::Bot))
        }) || self.agent_for_participant(id).is_some()
    }

    /// Whether `id` is an AI participant capable of 1:1 realtime voice calls,
    /// unioning `Participant::voice_call_capable` (`contact.list` /
    /// `identity.directory`) with the owned `AgentRecord` roster (`agent.list`
    /// / `agent.get` / `agent.update`) while failing closed when an owned
    /// agent is retired, paused, or has `voice_enabled == false` in loaded settings.
    pub fn participant_voice_call_capable(&self, id: &ParticipantId) -> bool {
        let contact_capable = self.participants.get(id).is_some_and(|p| p.voice_call_capable);
        if let Some(record) = self.agent_for_participant(id) {
            if record.lifecycle != AgentLifecycle::Active {
                return false;
            }
            if let Some(settings) = &record.settings
                && (!settings.enabled || !settings.voice_enabled)
            {
                return false;
            }
            return record.voice_call_capable || contact_capable;
        }
        contact_capable
    }

    /// The numbered runtime answer with the highest number, whatever was
    /// applied after it.
    pub fn host_newest(&self) -> Option<&AgentHostStatus> {
        self.host_newest.as_ref()
    }

    /// The number and state directory of the adoptable runtime answer with
    /// the highest number (see [`AgentHostStatus::adoptable`]).
    pub fn host_adoptable(&self) -> Option<&(u64, std::path::PathBuf)> {
        self.host_adoptable.as_ref()
    }

    /// The highest number of an answered runtime change.
    pub fn host_floor(&self) -> u64 {
        self.host_floor
    }

    /// The PRX jobs of the agent `anchor`, as the runtime last listed them.
    pub fn agent_jobs(&self, anchor: &str) -> &[AgentJob] {
        self.agent_jobs.get(anchor).map_or(&[], Vec::as_slice)
    }

    /// The approvals of agents waiting for an answer.
    pub fn agent_approvals(&self) -> &[AgentApproval] {
        &self.agent_approvals
    }

    /// Transient live `agent.progress` recorded for `context_id`, if any.
    pub fn agent_progress(&self, context_id: &ContextId) -> Option<&AgentProgress> {
        self.agent_progress.get(context_id)
    }

    /// Transient live `agent.progress` for `context_id` that has not expired at `now`.
    pub fn live_agent_progress(
        &self,
        context_id: &ContextId,
        now: Timestamp,
    ) -> Option<&AgentProgress> {
        self.agent_progress.get(context_id).filter(|p| p.is_live_at(now))
    }

    /// The PRX catalog, once it was read.
    pub fn agent_catalog(&self) -> Option<&crate::model::AgentCatalog> {
        self.agent_catalog.as_ref()
    }

    /// The journal cursor of the last agent read, for the next watch.
    pub fn agent_cursor(&self) -> Option<&str> {
        self.agent_cursor.as_deref()
    }

    /// The recovery ceremony of a born-v3 account: the running one, or
    /// the last that ended.
    pub fn recovery(&self) -> Option<&RecoveryCeremony> {
        self.recovery.as_ref()
    }

    /// How many recovery updates were applied (see [`Store::ceremony_revision`]).
    pub fn recovery_revision(&self) -> u64 {
        self.recovery_revision
    }

    /// Whether the daemon offers account creation with a recovery phrase.
    pub fn offers_born_v3_creation(&self) -> bool {
        self.capabilities.born_v3_creation
    }

    /// Whether the daemon offers local-bus 1:1 video transport methods.
    pub fn offers_call_video_transport(&self) -> bool {
        self.capabilities.call_video_transport
    }

    /// When a job was first seen, relative to the others (0 if unknown):
    /// orders jobs started within the same second.
    pub fn backup_job_order(&self, id: &BackupJobId) -> u64 {
        self.backup_order.get(id).copied().unwrap_or(0)
    }

    /// This account's own profile avatar state.
    pub fn own_avatar(&self) -> &crate::model::OwnAvatarState {
        &self.own_avatar
    }

    /// Cached avatar state for `contact`, if loaded.
    pub fn contact_avatar(
        &self,
        contact: &ParticipantId,
    ) -> Option<&crate::model::ContactAvatarState> {
        self.contact_avatars.get(contact)
    }

    /// Cached local PNG path for `contact`, when `has_avatar` and `availability == "ready"`.
    pub fn contact_avatar_path(&self, contact: &ParticipantId) -> Option<&str> {
        self.contact_avatars
            .get(contact)
            .filter(|a| a.has_avatar && a.availability == "ready")
            .and_then(|a| a.local_path.as_deref())
    }
}
