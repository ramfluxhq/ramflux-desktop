// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Daemon answers and pushed events to domain events.
//!
//! The translator owns what the source already told the store (known nodes,
//! contexts, messages, grants), so it emits only differences: a re-snapshot
//! after a reconnect upserts what changed and removes what disappeared, and
//! a poll that returns the same messages emits nothing. It never invents
//! data the daemon did not report: a field the daemon reports as null stays
//! unknown (see the gap ledger), and ids are never derived from one another.
//!
//! - `pages`: collecting the pages of a paged list.
//! - `daemon`: daemon status, nodes, accounts.
//! - `account`: account status, devices, integrations.
//! - `agents`: named agents, their creation, records, jobs and approvals, and
//!   the PRX runtime status.
//! - `identity`: identities (participants and devices).
//! - `contacts`: participants and contact links.
//! - `conversation`: conversations and groups as contexts, pins, settings.
//! - `messages`: stored messages as message moments.
//! - `mls_group`: MLS groups: replies, error frames and `group.event` frames.
//! - `objects`: the object directory.
//! - `grants`: approvals, grants and standing approvals.
//! - `interventions`: approvals shown in their conversation.
//! - `grant_failures`: fail-closed grant errors.
//! - `node_failures`: why a node lookup failed (Local Network privacy).
//! - `send_failures`: why a send failed, in the user's terms.
//! - `outgoing`: a started conversation and an attachment on its way,
//!   before the daemon lists them.
//! - `stream`: the reads a pushed list-changing event calls for.
//! - `surfaces`: agent surfaces the daemon holds, as surface moments.
//! - `surface_answers`: the daemon's answers to surface effects.
//! - `tasks`: conversation tasks the daemon holds, as task moments.
//! - `task_answers`: the daemon's answers to task effects, on their task.
//! - `effects`: answers to effects, and the audit record of confirmed ones.
//! - `calls`: voice call rows, and the media session read for the engine.
//! - `backup`: full backup and restore job rows.
//! - `reason`: locale keys with arguments.
//! - `v1`: typed message schema v1 updates (dormant, see the module).

pub mod account;
pub mod agents;
mod app_lock;
pub mod avatar;
pub mod backup;
pub mod calls;
pub mod card_session;
mod contact_failures;
pub mod contact_requests;
mod contacts;
mod conversation;
mod daemon;
mod effects;
mod grant_failures;
mod grants;
pub mod history_erase;
mod identity;
mod identity_status;
mod interventions;
mod messages;
pub mod mls_group;
pub(crate) mod node_failures;
pub(crate) mod objects;
mod outgoing;
pub mod pages;
pub mod reason;
pub(crate) mod send_failures;
pub mod stream;
mod surface_answers;
mod surfaces;
pub mod task_answers;
mod task_decisions;
pub mod tasks;
pub mod username;
pub mod v1;

use std::collections::{BTreeMap, BTreeSet};

use ramflux_desktop_core::{
    Account, AccountId, BodyCache, Context, ContextId, ContextKind, DeviceId, DomainEvent, GrantId,
    GrantState, Listing, MomentId, NodeId, Object, ObjectId, Participant, ParticipantId,
    StandingApproval, StandingApprovalId, Timestamp,
};
use serde_json::Value;

use crate::directory::Directory;
use crate::plan::Known;
use crate::plan::fetch::{Fetch, Paged};
use pages::{Pages, Paging};

pub use app_lock::{app_lock_of, lock_report_of};

/// The source's scope.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scope {
    /// Daemon status, nodes and the account list (the entry page).
    Daemon,
    /// One unlocked account.
    Account(AccountId),
}

impl Scope {
    /// The account, for an account scope.
    pub fn account(&self) -> Option<&AccountId> {
        match self {
            Self::Daemon => None,
            Self::Account(id) => Some(id),
        }
    }
}

/// Events plus the reads they call for.
#[derive(Debug, Default, PartialEq)]
pub struct Translated {
    /// Domain events, in order.
    pub events: Vec<DomainEvent>,
    /// Reads to run next.
    pub follow: Vec<Fetch>,
}

impl Translated {
    fn events(events: Vec<DomainEvent>) -> Self {
        Self { events, follow: Vec::new() }
    }
}

/// Decrypted bodies kept for messages whose stored copy is ciphertext (a
/// group's), by daemon message id. Bounded like the store's body cache.
pub const PLAINTEXT_CAPACITY: usize = 16_384;

/// What the source told the store about one stored message: a digest of its
/// payload (to emit only differences) and whether it was shown as a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reported {
    digest: u64,
    message: bool,
    context_id: ContextId,
}

/// A stable structural digest of a payload, for change detection only
/// (zero heap allocations).
pub(crate) fn digest(kind: &ramflux_desktop_core::MomentKind) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::hash::DefaultHasher::new();
    kind.hash(&mut hasher);
    hasher.finish()
}

/// What the source already reported for one scope.
#[derive(Debug)]
pub struct Translator {
    scope: Scope,
    socket: String,
    nodes: BTreeMap<NodeId, ramflux_desktop_core::Node>,
    accounts: BTreeMap<AccountId, Account>,
    app_locks: BTreeMap<AccountId, ramflux_desktop_core::AppLock>,
    /// Per account held closed, the lowest lock `generation` an answer must
    /// carry to open it (see [`Translator::app_lock_answer`]).
    app_lock_floors: BTreeMap<AccountId, u64>,
    /// Accounts held closed whose display name was asked for already
    /// ([`Fetch::AccountName`]), so a nameless one is not asked on every list.
    names_asked: std::collections::BTreeSet<AccountId>,
    node_relays: BTreeMap<NodeId, String>,
    self_device: Option<String>,
    /// Whether `self_device` came from `account.status.device_id` (which
    /// `device.list` then does not override).
    status_device: bool,
    devices: BTreeMap<DeviceId, ramflux_desktop_core::Device>,
    directory: Directory,
    pages: Pages,
    people: BTreeMap<ParticipantId, contacts::Person>,
    reported_people: BTreeMap<ParticipantId, Participant>,
    links: BTreeMap<ParticipantId, crate::plan::KnownLink>,
    conversation_rows: Option<Vec<Value>>,
    /// The conversation rows of the listed MLS groups (`group.list`).
    group_rows: Vec<Value>,
    /// This account's role in each listed MLS group, by group id.
    group_roles: BTreeMap<String, String>,
    /// Active MLS large group ids known to this account (`group.list`, `group.create`, `group.join`, `group.info`).
    mls_groups: BTreeSet<String>,
    /// `avatar_id` last cached in `AvatarCache` per MLS `group_id`.
    mls_avatar_ids: BTreeMap<String, String>,
    /// MLS group `(group_id, post_id)` pairs already projected via `MlsHistoryPage` or `MlsGroupEvent::Post`.
    seen_mls_posts: BTreeSet<(String, String)>,
    /// Completed local MLS attachment staging jobs `(group_id, post_id) -> (context_id, local_message_id, staged_objects)`
    /// awaiting canonical MLS post projection before retiring their temporary `msg:mls:...` bubble and staged object rows.
    mls_staged_sends: BTreeMap<(String, String), (ContextId, String, Vec<ObjectId>)>,
    /// The delete for everyone that started a PRX history erase, per
    /// conversation (see `history_erase`).
    erase_requests: BTreeMap<ContextId, crate::plan::message::EraseRequest>,
    contexts: BTreeMap<ContextId, Context>,
    pins: Vec<ContextId>,
    pins_changed: bool,
    moments: BTreeMap<MomentId, Reported>,
    /// The `before` cursor of the `message.read` page each moment was last
    /// projected from (`None` = newest page, `Some(before)` = older page), so
    /// evicted bodies on older pages can be reloaded from their own page.
    moment_page_cursor: BTreeMap<MomentId, Option<String>>,
    resend: BTreeSet<MomentId>,
    plaintext: BodyCache,
    grants: BTreeMap<GrantId, GrantState>,
    paged_approvals: BTreeSet<GrantId>,
    bindings: BTreeMap<GrantId, grant_failures::Binding>,
    daemon_grants: BTreeMap<String, String>,
    interventions: BTreeMap<GrantId, interventions::Placement>,
    standing: BTreeMap<StandingApprovalId, StandingApproval>,
    objects: BTreeMap<ObjectId, Object>,
    /// The journal sequence each read conversation was read up to (the
    /// read model's change cursor).
    read_cursors: BTreeMap<ContextId, u64>,
    /// Where each conversation's older history continues (`next_before`
    /// as JSON text); `None` once its beginning was read.
    older: BTreeMap<ContextId, Option<String>>,
    /// Conversations whose older page is being read.
    older_reading: BTreeSet<ContextId>,
    /// What is known about each attachment (to send again or download).
    media: BTreeMap<ObjectId, crate::plan::media::MediaRef>,
    /// The private copy of each downloaded (or sent) attachment.
    media_files: BTreeMap<ObjectId, std::path::PathBuf>,
    /// Where this account's downloaded files are kept.
    media_folder: Option<std::path::PathBuf>,
    /// The upload share each sending object last showed, by generation (a
    /// share never goes back within one).
    upload_marks: BTreeMap<ObjectId, (u64, ramflux_desktop_core::Fraction)>,
    /// The id this device gave a message it sent, by the id the daemon
    /// answered with (the read model lists the message under the daemon's
    /// id, the shown moment keeps this device's).
    local_ids: BTreeMap<String, String>,
    /// Messages this device is sending whose daemon id is not known yet,
    /// mapped to the conversation they belong to.
    sending: BTreeMap<String, ContextId>,
    /// Failed outgoing sends `(context, local_id, text)` whose daemon id was
    /// not returned on error: when the local DM journal lists the same own row,
    /// reconcile it onto `local_id` as failed instead of showing a duplicate `✓` bubble.
    failed_sends: Vec<(ContextId, String, String)>,
    /// Local message ids whose send failed (never upgraded to `Receipt::Sent`
    /// unless the journal carries an actual `delivered` or `read` receipt).
    failed_ids: BTreeSet<String>,
    /// Old daemon or local message ids superseded by an in-place manual retry
    /// so stale failed journal rows never overwrite the retried moment.
    superseded_ids: BTreeSet<String>,
    /// Last authoritative reaction counts projected per DM moment, used as a
    /// baseline when recording optimistic DM reaction toggles.
    last_dm_reactions: BTreeMap<MomentId, Vec<ramflux_desktop_core::ReactionCount>>,
    /// In-flight or recently toggled optimistic DM reactions held briefly so
    /// an immediate pre-commit `Fetch::Messages` snapshot cannot wipe them.
    pending_dm_reactions: BTreeMap<(MomentId, String), messages::PendingDmReaction>,
    /// Mapping from wire `message_id` of a 1:1 `"kind": "surface"` row to `(surface_moment_id, surface_ref)`.
    surface_row_targets: BTreeMap<String, (MomentId, String)>,
    /// Last authoritative reactions emitted for each 1:1 surface moment.
    last_surface_reactions: BTreeMap<MomentId, Vec<ramflux_desktop_core::ReactionCount>>,
    /// Last explicit reactor identifiers/names emitted per moment.
    last_reaction_actors: BTreeMap<MomentId, BTreeMap<String, Vec<String>>>,
    /// Recently decided or evicted agent approval IDs held briefly so an
    /// in-flight `agent.approval.list` cannot resurrect a decided banner.
    evicted_agent_approvals: BTreeMap<String, std::time::Instant>,
    /// Voice note moments marked played monotonically in this session.
    voice_played: BTreeSet<MomentId>,
    /// Hydrated or live-updated voice transcripts keyed by `(context_id, id)`.
    voice_transcripts: BTreeMap<(ContextId, String), ramflux_desktop_core::VoiceTranscriptView>,
    /// Voice note targets currently awaiting an active `conversation.transcribe_voice` RPC reply.
    transcribing_in_flight: BTreeSet<(ContextId, String)>,
    /// Eligible voice-note object IDs (`<= 16 MiB`) tracked for offline-to-online precache re-arming.
    voice_precache_candidates: BTreeSet<ObjectId>,
    /// Voice-note object IDs already scheduled for background precache in the current connectivity epoch.
    voice_precache_attempted: BTreeSet<ObjectId>,
    /// Newly queued background voice-note precache import jobs waiting for the bridge task.
    pending_voice_precaches: Vec<crate::plan::media::ImportJob>,
    /// What a reply, edit or delete names of each listed message: the
    /// daemon's id and the revision shown.
    message_targets: BTreeMap<MomentId, crate::plan::message::MessageTarget>,
    /// The newest peer content row (message or call summary) listed in each
    /// conversation (the read mark a read receipt moves to; never this
    /// account's own).
    newest_peer: BTreeMap<ContextId, messages::PeerReadMark>,
    /// Non-deleted own `kind == "message"` rows per conversation
    /// (`message_id -> order_ms`), used as fallback anchors if Core refuses
    /// `message.receipt.read` on an `hlc = 0` incoming call summary.
    own_messages: BTreeMap<ContextId, BTreeMap<String, u64>>,
    /// The read mark last sent for each conversation.
    read_sent: BTreeMap<ContextId, String>,
    /// Conversations whose last `message.receipt.read` failed with a
    /// non-call-refused error; cleared on refocus so the user can retry cleanly
    /// without causing an immediate retry loop while staying in the thread.
    read_retry_on_focus: BTreeSet<ContextId>,
    /// Pending fallback own-message read marks queued after an incoming call
    /// summary read was refused with `authorization_rejected`.
    read_fallback: BTreeMap<ContextId, String>,
    /// Refused incoming call summary reads waiting for a subsequent own
    /// message row to arrive (`(call_order_ms, call_message_id)`).
    refused_call_reads: BTreeMap<ContextId, (u64, String)>,
    /// Group conversations this account left: the daemon keeps their
    /// record, the desktop no longer lists them.
    left: BTreeSet<ContextId>,
    /// Conversations this device started that the directory has not
    /// listed yet: a listing read before the start does not remove them.
    started: BTreeSet<ContextId>,
    /// Names this device gave group conversations that the directory does
    /// not list yet; group calls carry them meanwhile.
    renames: BTreeMap<ContextId, String>,
    /// Surfaces reported, by the daemon's scoped `surface_ref`.
    surfaces: BTreeMap<String, surfaces::KnownSurface>,
    /// Tasks reported, by desktop task id.
    tasks: BTreeMap<ramflux_desktop_core::TaskId, tasks::KnownTask>,
    /// The approval (desktop grant) that requested each daemon grant id.
    requested_grants: BTreeMap<String, String>,
    /// Tasks whose request was refused as changed: said again on the newer
    /// task read back.
    review_again: BTreeSet<ramflux_desktop_core::TaskId>,
    /// Surface actions answering a task step, waiting for the author's
    /// receipt.
    surface_decisions: Vec<task_decisions::SurfaceDecision>,
    /// Task resolutions to send, taken by the bridge after each read.
    resolutions: Vec<Value>,
    /// Action receipts a resolution already named.
    resolved_receipts: BTreeSet<String>,
    /// Surfaces read before the task step answered in them was shown: read
    /// again, so an action already listed there resolves the step.
    surface_rereads: Vec<String>,
    /// Tasks the daemon pruned (`task.changed` `kind: removed`).
    removed_tasks: BTreeSet<ramflux_desktop_core::TaskId>,
    mcp_tools: Option<BTreeMap<String, Vec<String>>>,
    mcp_servers: Option<Vec<Value>>,
    integrations: Option<ramflux_desktop_core::Integrations>,
    focus: Option<ContextId>,
    listed: BTreeSet<Listing>,
    completed: BTreeSet<Paged>,
    /// The sequence number and ended flag of each call last reported.
    reported_calls: BTreeMap<ramflux_desktop_core::CallId, (u64, bool)>,
    /// This account's own contact requests, by peer, as last reported.
    outgoing_requests: BTreeMap<ParticipantId, ramflux_desktop_core::ContactRequest>,
    /// Call rows waiting for their conversation to be listed.
    pending_calls: BTreeMap<ramflux_desktop_core::CallId, Value>,
    /// Each backup or restore job as last reported.
    reported_jobs: BTreeMap<ramflux_desktop_core::BackupJobId, ramflux_desktop_core::BackupJob>,
    /// Jobs reported as running when the job stream had to start over from
    /// the daemon's head (the daemon restarted): the next jobs listing says
    /// which of them are gone.
    lost_jobs: BTreeSet<ramflux_desktop_core::BackupJobId>,
    /// Authenticated renames, remembered (shown in their contexts).
    name_changes: Vec<crate::renames::RenameRecord>,
    /// Renames announced since the bridge last took them.
    new_name_changes: Vec<crate::renames::RenameRecord>,
    /// The local switch that shows inline media thumbnails from anyone
    /// (this account's own and contacts' are shown without it).
    inline_thumbnails: bool,
    /// Objects whose fetch was refused (revoked or unavailable).
    media_refused: v1::state::Bounded<ObjectId, ramflux_desktop_core::MediaState>,
    /// What the v1 projection remembers between updates.
    v1: v1::state::V1State,
    /// v1 calls (dormant projection).
    v1_calls: v1::call::Book,
    /// Thumbnails decoded (header-checked) so far.
    #[cfg(feature = "test-support")]
    thumbnail_decodes: usize,
}

impl Translator {
    /// Records `approval_id` as optimistically or terminally evicted so stale
    /// in-flight `agent.approval.list` snapshots do not resurrect it.
    pub(crate) fn mark_approval_evicted(&mut self, approval_id: &str) {
        if !approval_id.is_empty() {
            self.evicted_agent_approvals.insert(approval_id.to_owned(), std::time::Instant::now());
        }
    }
}

impl Translator {
    /// A translator for `scope`, attached to `socket` (shown as daemon info).
    pub fn new(scope: Scope, socket: impl Into<String>) -> Self {
        Self {
            scope,
            socket: socket.into(),
            nodes: BTreeMap::new(),
            accounts: BTreeMap::new(),
            app_locks: BTreeMap::new(),
            app_lock_floors: BTreeMap::new(),
            names_asked: std::collections::BTreeSet::new(),
            node_relays: BTreeMap::new(),
            self_device: None,
            status_device: false,
            devices: BTreeMap::new(),
            directory: Directory::default(),
            pages: Pages::default(),
            people: BTreeMap::new(),
            reported_people: BTreeMap::new(),
            links: BTreeMap::new(),
            conversation_rows: None,
            group_rows: Vec::new(),
            group_roles: BTreeMap::new(),
            mls_groups: BTreeSet::new(),
            mls_avatar_ids: BTreeMap::new(),
            seen_mls_posts: BTreeSet::new(),
            mls_staged_sends: BTreeMap::new(),
            erase_requests: BTreeMap::new(),
            contexts: BTreeMap::new(),
            pins: Vec::new(),
            pins_changed: false,
            moments: BTreeMap::new(),
            moment_page_cursor: BTreeMap::new(),
            resend: BTreeSet::new(),
            plaintext: BodyCache::with_capacity(PLAINTEXT_CAPACITY),
            grants: BTreeMap::new(),
            paged_approvals: BTreeSet::new(),
            bindings: BTreeMap::new(),
            daemon_grants: BTreeMap::new(),
            interventions: BTreeMap::new(),
            standing: BTreeMap::new(),
            objects: BTreeMap::new(),
            read_cursors: BTreeMap::new(),
            older: BTreeMap::new(),
            older_reading: BTreeSet::new(),
            media: BTreeMap::new(),
            media_files: BTreeMap::new(),
            media_folder: None,
            upload_marks: BTreeMap::new(),
            local_ids: BTreeMap::new(),
            sending: BTreeMap::new(),
            failed_sends: Vec::new(),
            failed_ids: BTreeSet::new(),
            superseded_ids: BTreeSet::new(),
            last_dm_reactions: BTreeMap::new(),
            last_reaction_actors: BTreeMap::new(),
            pending_dm_reactions: BTreeMap::new(),
            surface_row_targets: BTreeMap::new(),
            last_surface_reactions: BTreeMap::new(),
            evicted_agent_approvals: BTreeMap::new(),
            voice_played: BTreeSet::new(),
            voice_transcripts: BTreeMap::new(),
            transcribing_in_flight: BTreeSet::new(),
            voice_precache_candidates: BTreeSet::new(),
            voice_precache_attempted: BTreeSet::new(),
            pending_voice_precaches: Vec::new(),
            message_targets: BTreeMap::new(),
            newest_peer: BTreeMap::new(),
            own_messages: BTreeMap::new(),
            read_sent: BTreeMap::new(),
            read_retry_on_focus: BTreeSet::new(),
            read_fallback: BTreeMap::new(),
            refused_call_reads: BTreeMap::new(),
            left: BTreeSet::new(),
            started: BTreeSet::new(),
            renames: BTreeMap::new(),
            surfaces: BTreeMap::new(),
            tasks: BTreeMap::new(),
            requested_grants: BTreeMap::new(),
            review_again: BTreeSet::new(),
            surface_decisions: Vec::new(),
            resolutions: Vec::new(),
            resolved_receipts: BTreeSet::new(),
            surface_rereads: Vec::new(),
            removed_tasks: BTreeSet::new(),
            mcp_tools: None,
            mcp_servers: None,
            integrations: None,
            focus: None,
            listed: BTreeSet::new(),
            completed: BTreeSet::new(),
            reported_calls: BTreeMap::new(),
            pending_calls: BTreeMap::new(),
            name_changes: Vec::new(),
            new_name_changes: Vec::new(),
            inline_thumbnails: false,
            media_refused: v1::state::Bounded::default(),
            v1: v1::state::V1State::default(),
            v1_calls: v1::call::Book::default(),
            #[cfg(feature = "test-support")]
            thumbnail_decodes: 0,
            outgoing_requests: BTreeMap::new(),
            reported_jobs: BTreeMap::new(),
            lost_jobs: BTreeSet::new(),
        }
    }

    /// The scope.
    pub fn scope(&self) -> &Scope {
        &self.scope
    }

    /// Sets the local opt-in for inline media thumbnails.
    pub fn set_inline_thumbnails(&mut self, on: bool) {
        self.inline_thumbnails = on;
    }

    /// Whether `device` is this account's own device.
    pub(crate) fn is_own_device(&self, device: &str) -> bool {
        self.self_device.as_deref() == Some(device)
    }

    /// The name to show for a participant: its reported display name, else
    /// its id.
    pub(crate) fn display_of(&self, id: &ParticipantId) -> String {
        self.reported_people
            .get(id)
            .map(|p| p.display.clone())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| id.to_string())
    }

    /// The title of a known conversation.
    pub(crate) fn context_title(&self, context: &ContextId) -> Option<String> {
        self.contexts.get(context).map(|c| c.title.clone())
    }

    /// What the directories listed so far.
    pub fn directory(&self) -> &Directory {
        &self.directory
    }

    /// Records the context the user looks at.
    ///
    /// Re-focusing a conversation whose previous `message.receipt.read` failed
    /// clears its sent latch so `take_reads` retries cleanly without looping
    /// while the user stayed on the failed thread.
    pub fn set_focus(&mut self, context: Option<ContextId>) {
        if self.focus != context
            && let Some(target) = context.as_ref()
            && self.read_retry_on_focus.remove(target)
        {
            self.read_sent.remove(target);
        }
        self.focus = context;
    }

    /// Seeds the pins recorded in the desktop settings (pin order); the
    /// daemon reports none.
    pub fn set_pins(&mut self, pins: Vec<ContextId>) {
        self.pins = pins;
        self.pins_changed = false;
    }

    /// The pinned contexts in pin order.
    pub fn pins(&self) -> &[ContextId] {
        &self.pins
    }

    /// Whether the pins changed since the last call (they need saving).
    pub fn take_pins_changed(&mut self) -> bool {
        std::mem::take(&mut self.pins_changed)
    }

    /// Contexts to keep fresh: the focused one and the pinned ones.
    pub fn watched(&self) -> Vec<(ContextId, ContextKind)> {
        let mut ids: BTreeSet<&ContextId> = self.pins.iter().collect();
        ids.extend(self.focus.iter());
        ids.into_iter()
            .filter_map(|id| self.contexts.get(id).map(|c| (id.clone(), c.kind)))
            .collect()
    }

    /// The reads that refresh one context's messages, with its surfaces
    /// and tasks.
    /// The read that brings a conversation's messages up to date: once a
    /// page was read, only what changed after its cursor.
    fn message_read(&self, context: &ContextId) -> Fetch {
        match self.read_cursors.get(context) {
            Some(after) => Fetch::MessageChanges(context.clone(), *after),
            None => Fetch::Messages(context.clone()),
        }
    }

    fn messages_read(&self, context: &ContextId) -> Vec<Fetch> {
        vec![
            self.message_read(context),
            Self::surfaces_read(context),
            Fetch::Tasks(context.clone(), None),
        ]
    }

    /// Translates one read.
    pub fn fetched(&mut self, fetch: &Fetch, value: &Value, now: Timestamp) -> Translated {
        let mut out = self.translate(fetch, value, now);
        out.events.extend(self.listing_answered(fetch));
        out
    }

    /// The listings a read completes, the first time it is answered.
    fn listing_answered(&mut self, fetch: &Fetch) -> Option<DomainEvent> {
        let complete = |paged| self.completed.contains(&paged);
        let listing = match fetch {
            Fetch::DeviceList => Listing::Devices,
            Fetch::NodeList => Listing::Nodes,
            Fetch::AccountList => Listing::Accounts,
            // Contexts are conversations and groups: listed once both are.
            // Attachments are the files their messages carry, read with the
            // messages (no directory of their own).
            Fetch::Page(Paged::Conversations | Paged::Groups, _)
                if complete(Paged::Conversations) && complete(Paged::Groups) =>
            {
                return self.listed(&[Listing::Contexts, Listing::Objects]);
            }
            Fetch::ContactList => Listing::Contacts,
            Fetch::Page(Paged::Approvals, _) if complete(Paged::Approvals) => Listing::Approvals,
            Fetch::BackupJobs => Listing::BackupJobs,
            _ => return None,
        };
        self.listed(&[listing])
    }

    /// `ListingsLoaded` for those of `listings` not reported yet.
    fn listed(&mut self, listings: &[Listing]) -> Option<DomainEvent> {
        let fresh: Vec<Listing> =
            listings.iter().copied().filter(|l| self.listed.insert(*l)).collect();
        (!fresh.is_empty()).then_some(DomainEvent::ListingsLoaded(fresh))
    }

    fn translate(&mut self, fetch: &Fetch, value: &Value, now: Timestamp) -> Translated {
        match fetch {
            Fetch::DaemonStatus => Translated::events(self.daemon_status(value)),
            Fetch::SchemaStatus(_) => Translated::default(),
            Fetch::NodeList => Translated::events(self.node_list(value)),
            Fetch::AccountList => self.account_list(value),
            Fetch::AccountName(id) => Translated::events(self.account_name(id, value)),
            Fetch::AccountStatus(id) => Translated::events(self.account_status(id, value)),
            Fetch::AppLock(id) => Translated::events(self.app_lock_answer(id, value)),
            Fetch::DeviceList => Translated::events(self.device_list(value)),
            Fetch::Page(paged, cursor) => match self.pages.page(*paged, cursor.as_deref(), value) {
                Paging::More(next) => Translated { events: Vec::new(), follow: vec![next] },
                Paging::Dropped => Translated::default(),
                Paging::Complete(rows) => {
                    self.completed.insert(*paged);
                    self.listing(*paged, &rows, now)
                }
            },
            Fetch::ContactList => Translated::events(self.contact_list(value)),
            Fetch::Grants => Translated::events(self.grant_list(value, now)),
            Fetch::StandingApprovals => Translated::events(self.standing_list(value)),
            Fetch::McpTools => Translated::events(self.mcp_tools(value)),
            Fetch::Calls => self.call_list(value),
            Fetch::ContactRequests => Translated::events(self.contact_request_list(value)),
            Fetch::BackupJobs => self.backup_job_list(value),
            Fetch::GroupHistory(context) => {
                if let Some(group_id) = ramflux_desktop_core::mls_group::group_of(context) {
                    let mut events = mls_group::outcome(
                        ramflux_desktop_core::methods::MLS_GROUP_HISTORY,
                        &serde_json::json!({ "group_id": group_id }),
                        &Ok(value.clone()),
                    );
                    let extra = self.register_mls_events(&events);
                    events.extend(extra);
                    Translated::events(events)
                } else {
                    Translated::default()
                }
            }
            Fetch::GroupHistoryBefore(context, before) => {
                if let Some(group_id) = ramflux_desktop_core::mls_group::group_of(context) {
                    let mut events = mls_group::outcome(
                        ramflux_desktop_core::methods::MLS_GROUP_HISTORY,
                        &serde_json::json!({ "group_id": group_id, "before_log_seq": before }),
                        &Ok(value.clone()),
                    );
                    let extra = self.register_mls_events(&events);
                    events.extend(extra);
                    Translated::events(events)
                } else {
                    Translated::default()
                }
            }
            Fetch::GroupAvatar(group_id) => {
                Translated::events(self.mls_group_avatar_get_read(group_id, value))
            }
            Fetch::UsernameStatus(_) => {
                let mut events = account::username_status(value);
                if let Some(id) = self.scope.account() {
                    events.extend(username::settled(id, value));
                }
                Translated::events(events)
            }
            Fetch::AccountReach => Translated::events(account::account_reach(value)),
            Fetch::CallSettings => Translated::events(calls::call_settings(value)),
            Fetch::OwnAvatar => self.own_avatar_answer(value),
            Fetch::AgentList | Fetch::AgentListPage(_) => agents::list_page(fetch, value),
            Fetch::AgentApprovals => {
                let now_inst = std::time::Instant::now();
                self.evicted_agent_approvals
                    .retain(|_, evicted_at| now_inst.duration_since(*evicted_at).as_secs() < 15);
                let mut events = agents::read_events(fetch, value);
                for event in &mut events {
                    if let DomainEvent::AgentApprovalsUpdated(rows) = event {
                        rows.retain(|a| !self.evicted_agent_approvals.contains_key(&a.approval_id));
                    }
                }
                Translated::events(events)
            }
            Fetch::AgentJobs(_)
            | Fetch::AgentOperation(_)
            | Fetch::AgentCatalog
            | Fetch::AgentGet(_)
            | Fetch::AuraRuntimeStatus => Translated::events(agents::read_events(fetch, value)),
            Fetch::Messages(context) | Fetch::MessagesBefore(context, _) => {
                self.messages(context, fetch, value, now)
            }
            Fetch::MessageChanges(context, _) => self.message_changes(context, value, now),
            Fetch::PendingSends => {
                let mut rows = Vec::new();
                let mut follow = Vec::new();
                if let Some(sends) = value.get("sends").and_then(Value::as_array) {
                    for row in sends {
                        let Some(operation_id) = row
                            .get("operation_id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        else {
                            continue;
                        };
                        let client_message_id = row
                            .get("client_message_id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        let intent = row.get("intent");
                        let context_id = intent
                            .and_then(|i| i.get("conversation_id"))
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        if context_id.is_empty() {
                            continue;
                        }
                        let group_id = intent
                            .and_then(|i| i.get("group_id"))
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        let phase = row
                            .get("phase")
                            .and_then(Value::as_str)
                            .unwrap_or("reserved")
                            .to_owned();
                        let drain_paused =
                            row.get("drain_paused").and_then(Value::as_bool).unwrap_or(false);
                        let live = row.get("live").and_then(Value::as_bool).unwrap_or(false);
                        let expires_at = row.get("expires_at").and_then(Value::as_u64).unwrap_or(0);
                        if !live {
                            follow.push(Fetch::SendStatus(operation_id.to_owned()));
                        }
                        rows.push(ramflux_desktop_core::PendingSend {
                            operation_id: operation_id.to_owned(),
                            client_message_id,
                            context_id: ContextId::new(context_id),
                            group_id,
                            phase,
                            drain_paused,
                            live,
                            expires_at,
                            delivered: None,
                            message_id: None,
                        });
                    }
                }
                Translated { events: vec![DomainEvent::PendingSendsReplaced(rows)], follow }
            }
            Fetch::SendStatus(operation_id) => {
                let phase =
                    value.get("phase").and_then(Value::as_str).unwrap_or("uncommitted").to_owned();
                let delivered = value.get("delivered").and_then(Value::as_bool);
                let message_id = value
                    .get("message_id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned);
                Translated::events(vec![DomainEvent::PendingSendStatusUpdated {
                    operation_id: operation_id.clone(),
                    phase,
                    delivered,
                    message_id,
                }])
            }
            Fetch::Surfaces(context, _) => {
                Translated { events: Vec::new(), follow: self.surface_list(context, value) }
            }
            Fetch::Surface(reference) => Translated::events(self.surface_view(reference, value)),
            Fetch::Tasks(context, _) => {
                let mut translated = self.task_list(context, value);
                translated.follow.extend(self.take_surface_rereads());
                translated
            }
            Fetch::Task(..) => {
                Translated { events: self.task_view(value), follow: self.take_surface_rereads() }
            }
            Fetch::IdentityStatus { participant, .. } => Translated::events(
                self.identity_status_read(&ParticipantId::new(participant.as_str()), value),
            ),
            Fetch::ConversationSecurity(context) => {
                Translated::events(self.security_read(context, value))
            }
        }
    }

    /// Translates one complete paged listing.
    fn listing(&mut self, paged: Paged, rows: &[Value], now: Timestamp) -> Translated {
        match paged {
            Paged::Identities => Translated::events(self.identities(rows)),
            Paged::Groups => {
                let mut events = self.groups(rows, now);
                events.extend(self.all_rename_moments());
                let (cached_avatars, follow) = self.mls_avatar_sync(&events);
                events.extend(cached_avatars);
                Translated { events, follow }
            }
            Paged::Conversations => {
                let mut translated = self.conversations(rows);
                translated.events.extend(self.listed_calls());
                translated.events.extend(self.all_rename_moments());
                translated
            }
            Paged::Approvals => Translated::events(self.paged_approval_list(rows, now)),
            Paged::McpServers => Translated::events(self.mcp_servers(rows)),
        }
    }

    /// The message gate closed on this account: everything remembered of
    /// message content is dropped (it is read again once the gate opens).
    pub fn drop_message_state(&mut self) {
        self.plaintext.clear();
        self.voice_transcripts.clear();
        self.transcribing_in_flight.clear();
        self.v1.drop_text();
        self.media_refused.clear();
    }

    /// How many message plaintexts are cached (tests only).
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn plaintext_len(&self) -> usize {
        self.plaintext.len()
    }

    /// This scope's account was found locked: report it and forget what was
    /// shown (plaintext stays only in the daemon).
    pub fn own_account_locked(&mut self) -> Vec<DomainEvent> {
        let Some(id) = self.scope.account().cloned() else { return Vec::new() };
        self.plaintext.clear();
        self.v1.drop_text();
        self.media_refused.clear();
        self.v1_calls.clear();
        self.set_lock(&id, ramflux_desktop_core::LockState::Locked)
    }

    /// The view asked for these messages' bodies again (its store evicted
    /// them): they are re-emitted by the next read of their page (either the
    /// newest page or the older page cursor they came from), which this returns.
    pub fn request_bodies(&mut self, moments: &[MomentId]) -> Vec<Fetch> {
        let mut newest_contexts = BTreeSet::new();
        let mut older_pages: BTreeSet<(ContextId, String)> = BTreeSet::new();
        for id in moments {
            let Some(context) = self
                .contexts
                .keys()
                .find(|c| id.as_str().starts_with(conversation::message_moment_id(c, "").as_str()))
                .cloned()
            else {
                continue;
            };
            if self.moments.contains_key(id) {
                self.resend.insert(id.clone());
                match self.moment_page_cursor.get(id).and_then(Option::as_ref) {
                    Some(before) => {
                        older_pages.insert((context, before.clone()));
                    }
                    None => {
                        newest_contexts.insert(context);
                    }
                }
            }
        }
        let mut fetches = Vec::new();
        for (context, before) in older_pages {
            if self.contexts.contains_key(&context) {
                fetches.push(Fetch::MessagesBefore(context, before));
            }
        }
        for id in newest_contexts {
            if self.contexts.contains_key(&id) {
                // Bodies come again with a page, not with the changes.
                let mut reads = self.messages_read(&id);
                reads[0] = Fetch::Messages(id);
                fetches.extend(reads);
            }
        }
        fetches
    }

    /// Translates one pushed event.
    pub fn pushed(&mut self, topic: &str, body: &Value, now: Timestamp) -> Vec<DomainEvent> {
        match topic {
            "mcp.approval.request" => {
                let id = GrantId::new(text(body, "approval_id"));
                if self.grants.contains_key(&id) {
                    self.approval_changed(&id, body)
                } else {
                    self.approval(body, now)
                }
            }
            "mcp.approval.granted" => self.approval_decided(body, GrantState::Approved),
            "call.changed" => self.call_row(body).events,
            topic if contact_requests::TOPICS.contains(&topic) => {
                self.contact_request_event(topic, body).events
            }
            "mcp.approval.denied" => self.approval_decided(body, GrantState::Denied),
            // Tool starts and A2UI action records are not bound to a
            // conversation yet; they have no moment to land in (gap ledger).
            _ => Vec::new(),
        }
    }
}

impl Known for Translator {
    fn context_kind(&self, context: &ContextId) -> Option<ContextKind> {
        if ramflux_desktop_core::is_notepad_id(context) {
            return Some(ContextKind::Notepad);
        }
        if let Some(c) = self.contexts.get(context) {
            return Some(c.kind);
        }
        if let Some(group_id) = ramflux_desktop_core::mls_group::group_of(context)
            && !group_id.is_empty()
            && (self.directory.groups.contains_key(group_id) || self.mls_groups.contains(group_id))
        {
            return Some(ContextKind::MlsGroup);
        }
        None
    }

    fn self_device(&self) -> Option<&str> {
        self.self_device.as_deref()
    }

    fn daemon_grant_id(&self, approval: &str) -> Option<&str> {
        self.daemon_grants.get(approval).map(String::as_str)
    }

    fn self_principal(&self) -> Option<&str> {
        self.directory.self_principal.as_deref()
    }

    fn identity_contact(&self, participant: &str) -> Option<String> {
        let id = ParticipantId::new(participant);
        self.people
            .get(&id)
            .and_then(|p| p.identity.contact_ref.clone())
            .filter(|c| crate::plan::fetch::is_valid_commitment(c))
            .or_else(|| {
                self.directory
                    .identities
                    .get(participant)?
                    .commitment
                    .clone()
                    .filter(|c| crate::plan::fetch::is_valid_commitment(c))
            })
    }

    fn contact_link(&self, participant: &str) -> Option<&crate::plan::KnownLink> {
        self.known_link(participant)
    }

    fn directory(&self) -> Option<&Directory> {
        Some(&self.directory)
    }

    fn surface(&self, surface_ref: &str) -> Option<&crate::surface::SurfaceTarget> {
        self.surface_target(surface_ref)
    }

    fn kept_title(&self, context: &ContextId) -> Option<&str> {
        self.renames.get(context).map(String::as_str).or_else(|| self.directory.title_of(context))
    }

    fn task(&self, task_id: &str) -> Option<&crate::plan::task::TaskTarget> {
        self.task_target(task_id)
    }

    fn media(&self, object: &ObjectId) -> Option<&crate::plan::media::MediaRef> {
        self.media.get(object)
    }

    fn media_file(&self, object: &ObjectId) -> Option<&std::path::Path> {
        self.media_files.get(object).map(std::path::PathBuf::as_path).filter(|p| p.is_file())
    }

    fn media_meta(&self, object: &ObjectId) -> Option<(Option<&str>, Option<&str>)> {
        self.objects.get(object).map(|o| (o.name.as_deref(), o.mime.as_deref()))
    }

    fn media_folder(&self) -> Option<&std::path::Path> {
        self.media_folder.as_deref()
    }

    fn transfer_state(&self, object: &ObjectId) -> Option<&ramflux_desktop_core::TransferState> {
        self.transfer_of(object)
    }

    fn erase_request(&self, context: &ContextId) -> Option<&crate::plan::message::EraseRequest> {
        self.erase_request_of(context)
    }

    fn message_target(&self, moment: &MomentId) -> Option<&crate::plan::message::MessageTarget> {
        self.message_targets.get(moment)
    }

    fn is_started_context(&self, context: &ContextId) -> bool {
        self.started.contains(context)
    }

    fn is_local_failed_moment(&self, moment: &MomentId) -> bool {
        let Some(reported) = self.moments.get(moment).filter(|r| r.message) else {
            return false;
        };
        let prefix = conversation::message_moment_id(&reported.context_id, "");
        moment
            .as_str()
            .strip_prefix(prefix.as_str())
            .is_some_and(|local_id| self.failed_ids.contains(local_id))
    }
}

impl Translator {
    /// Resolves the conversation or MLS group context that a desktop effect
    /// belongs to, so context-scoped `EffectFailure` banners never leak across
    /// conversations. Account-wide, node, device, backup, contact, and daemon
    /// methods return `None`.
    pub(crate) fn effect_context_id(&self, method: &str, body: &Value) -> Option<String> {
        // Explicit context/conversation field on the effect body.
        for field in ["context_id", "conversation_id"] {
            if let Some(id) = body.get(field).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                return Some(id.to_owned());
            }
        }
        // MLS group actions carry `group_id`.
        if let Some(group_id) =
            body.get("group_id").and_then(Value::as_str).filter(|s| !s.is_empty())
            && (ramflux_desktop_core::methods::is_mls_group(method)
                || group_id.starts_with(ramflux_desktop_core::mls_group::CONTEXT_PREFIX))
        {
            let ctx = if group_id.starts_with(ramflux_desktop_core::mls_group::CONTEXT_PREFIX) {
                group_id.to_owned()
            } else {
                ramflux_desktop_core::mls_group::context_id(group_id).as_str().to_owned()
            };
            return Some(ctx);
        }
        // Approval / grant decisions belong to the intervention or task conversation.
        if let Some(grant_id) = body
            .get("grant_id")
            .or_else(|| body.get("approval_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            let id = GrantId::new(grant_id);
            if let Some(placement) = self.interventions.get(&id) {
                return Some(placement.context.as_str().to_owned());
            }
            if let Some((ctx, _)) = self.grant_task_target(&id) {
                return Some(ctx.as_str().to_owned());
            }
        }
        // Task effects belong to their task's conversation.
        if let Some(task_id) = body
            .get("task_id")
            .or_else(|| body.get("proposal_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            && let Some(target) = self.task_target(task_id)
        {
            return Some(target.conversation.as_str().to_owned());
        }
        // Surface effects belong to their surface's conversation.
        if let Some(surface_id) =
            body.get("surface_id").and_then(Value::as_str).filter(|s| !s.is_empty())
            && let Some(target) = self.surface_target(surface_id)
        {
            return Some(target.conversation_id.clone());
        }
        // Media object effects belong to the object's conversation.
        if let Some(object_id) =
            body.get("object_id").and_then(Value::as_str).filter(|s| !s.is_empty())
        {
            return self.object_context_id(&ObjectId::new(object_id));
        }
        // Moment-scoped actions (e.g. message reply/edit/delete without context_id).
        if let Some(moment_id) =
            body.get("moment_id").and_then(Value::as_str).filter(|s| !s.is_empty())
            && let Some(reported) = self.moments.get(&MomentId::new(moment_id))
        {
            return Some(reported.context_id.as_str().to_owned());
        }
        None
    }

    /// Returns `(conversation, task_id)` for a known task that has a step
    /// referencing `grant`, if any.
    pub(crate) fn grant_task_target(&self, grant: &GrantId) -> Option<(ContextId, String)> {
        self.tasks.values().find_map(|known| {
            let owns = known.shown.step_grants().any(|g| g == grant);
            owns.then(|| (known.target.conversation.clone(), known.target.task_id.clone()))
        })
    }
}

/// Unix seconds to contract milliseconds.
pub(crate) fn seconds(value: &Value) -> Option<Timestamp> {
    value.as_i64().map(|s| Timestamp(s.saturating_mul(1000)))
}

/// Whether a daemon refusal names `code`: as its error code, its typed
/// reason, or the business reason in its body (`details.reason_code`).
pub(crate) fn refused_as(error: &crate::bus::BusError, code: &str) -> bool {
    let crate::bus::BusError::Daemon { code: named, reason_code, details, .. } = error else {
        return false;
    };
    named == code
        || reason_code.as_deref() == Some(code)
        || details
            .as_ref()
            .is_some_and(|d| d.get("reason_code").and_then(Value::as_str) == Some(code))
}

/// Whether a refusal says a local credential input (the account code a
/// prompt asked for) was cancelled or refused by the provider
/// (`credential_input_refused`, also as the pairing token of its details).
pub(crate) fn credential_input_refused(error: &crate::bus::BusError) -> bool {
    const REFUSED: &str = "credential_input_refused";
    refused_as(error, REFUSED)
        || matches!(error, crate::bus::BusError::Daemon { details: Some(d), .. }
            if d.get("pairing").and_then(Value::as_str) == Some(REFUSED))
}

/// A string field, or empty.
pub(crate) fn text<'a>(value: &'a Value, field: &str) -> &'a str {
    value.get(field).and_then(Value::as_str).unwrap_or_default()
}

/// The array under `field`, or empty.
pub(crate) fn list<'a>(value: &'a Value, field: &str) -> &'a [Value] {
    value.get(field).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// Logs a non-secret, redaction-safe diagnostic warning to `desktop.log` when
/// `group.mark_read` or `message.receipt.read` fails.
///
/// Identifiers longer than 16 characters are compacted (`<prefix>..`) so they
/// stay identifiable in `desktop.log` without tripping `app_log::redact`'s
/// 24-character opaque-token scrubber or dumping full opaque keys. Error codes
/// use `err=` instead of `code=` because `app_log::redact` treats `code` as a
/// secret field name.
pub(crate) fn log_read_failure(
    method: &str,
    scope_kind: &str,
    scope_id: &str,
    error: &crate::bus::BusError,
) {
    let target = compact_log_id(scope_id);
    let (err_kind, reason, detail) = match error {
        crate::bus::BusError::Daemon { code, reason_code, message, .. } => {
            let reason = reason_code.as_deref().filter(|r| !r.is_empty() && *r != code.as_str());
            (code.as_str(), reason, sanitize_log_detail(message))
        }
        crate::bus::BusError::Timeout => ("Timeout", None, "request timed out".to_owned()),
        crate::bus::BusError::Transport(detail) => ("Transport", None, sanitize_log_detail(detail)),
    };
    let mut line = format!("{method} failed: {scope_kind}={target} err={err_kind}");
    if let Some(reason) = reason {
        line.push_str(&format!(" reason={}", sanitize_log_detail(reason)));
    }
    if !detail.is_empty() {
        line.push_str(&format!(" detail: {detail}"));
    }
    crate::local::app_log::warn(&line);
}

fn compact_log_id(raw: &str) -> String {
    let clean: String = raw
        .trim()
        .chars()
        .map(|c| if c.is_control() || c.is_whitespace() { '_' } else { c })
        .collect();
    if clean.is_empty() {
        return "unknown".to_owned();
    }
    // Preserve a short domain prefix such as `dm:` or `mls:` plus up to 14 chars
    // without compaction (keeping every bare `context=<id>` token strictly under
    // `app_log::redact`'s 24-char opaque-token threshold).
    let prefix_len = clean
        .split_once(':')
        .filter(|(p, _)| !p.is_empty() && p.chars().count() <= 4)
        .map_or(0, |(p, _)| p.chars().count() + 1);
    if clean.chars().count() <= prefix_len + 14 {
        return clean;
    }
    let head: String = clean.chars().take(prefix_len + 12).collect();
    format!("{head}..")
}

fn sanitize_log_detail(raw: &str) -> String {
    const MAX_CHARS: usize = 160;
    let mut out = String::new();
    let mut prev_space = true;
    let mut count = 0usize;
    for ch in raw.chars() {
        let mapped = if ch.is_control() || ch.is_whitespace() { ' ' } else { ch };
        if mapped == ' ' {
            if prev_space {
                continue;
            }
            prev_space = true;
        } else {
            prev_space = false;
        }
        if count >= MAX_CHARS {
            out.push_str("...");
            break;
        }
        out.push(mapped);
        count += 1;
    }
    out.trim_end().to_owned()
}

#[cfg(test)]
mod send_status_tests {
    use ramflux_desktop_core::{AccountId, DomainEvent, Timestamp};
    use serde_json::json;

    use super::{Scope, Translator};
    use crate::plan::fetch::Fetch;

    #[test]
    fn send_status_translates_completed_and_failed_phases() {
        let mut translator = Translator::new(Scope::Account(AccountId::new("a")), "s");

        let pending = translator.fetched(
            &Fetch::PendingSends,
            &json!({
                "sends": [{
                    "operation_id": "lat-a48e",
                    "client_message_id": "VT3bvEhz",
                    "intent": { "conversation_id": "dm:OXhDd7a" },
                    "phase": "submitting",
                    "drain_paused": false,
                    "live": false,
                    "expires_at": 1_796_825_999
                }]
            }),
            Timestamp(0),
        );
        assert_eq!(pending.follow, vec![Fetch::SendStatus("lat-a48e".to_owned())]);
        assert!(matches!(
            pending.events.as_slice(),
            [DomainEvent::PendingSendsReplaced(rows)]
                if rows.len() == 1 && rows[0].phase == "submitting"
        ));

        let completed = translator.fetched(
            &Fetch::SendStatus("lat-a48e".to_owned()),
            &json!({
                "phase": "completed",
                "delivered": true,
                "effects": "submitted",
                "message_id": "n7TX9YtG",
                "cancelled": false,
                "attachments": []
            }),
            Timestamp(1),
        );
        assert_eq!(
            completed.events,
            vec![DomainEvent::PendingSendStatusUpdated {
                operation_id: "lat-a48e".to_owned(),
                phase: "completed".to_owned(),
                delivered: Some(true),
                message_id: Some("n7TX9YtG".to_owned()),
            }]
        );

        let failed = translator.fetched(
            &Fetch::SendStatus("lat-fail".to_owned()),
            &json!({
                "phase": "failed",
                "delivered": false,
                "message_id": null,
                "cancelled": false,
                "attachments": []
            }),
            Timestamp(2),
        );
        assert_eq!(
            failed.events,
            vec![DomainEvent::PendingSendStatusUpdated {
                operation_id: "lat-fail".to_owned(),
                phase: "failed".to_owned(),
                delivered: Some(false),
                message_id: None,
            }]
        );
    }
}
