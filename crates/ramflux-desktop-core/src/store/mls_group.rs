// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The MLS groups of the account: the list, members, invites, the join
//! owner, the send owner and the timelines.
//!
//! Everything here is account-scoped, lives in memory only and outlives
//! every view. A locked account (and lock or removal itself) clears it, and
//! while the bound account is locked the reducer refuses every write. Each
//! outcome event carries the ids it applies to (the join attempt, the
//! `local_id` or `post_id`, the `group_id`); an event for another target
//! changes nothing. Nothing is sent or resent from here: the follow-ups
//! this module names (a gap fill, a list read, an info read) are reads, and
//! each is asked once per need.
//!
//! A timeline is projected into moments of an `mls:<group_id>` context, so
//! the conversation view and its bubbles are reused. A moment whose id
//! changes (a post that gets its log position, a collapsed run that grows)
//! is removed and added again in the same step, so two moments never exist
//! for one post. The AI marker is merged here (S8): once an SDK row said an
//! anchor is an AI in a group, it stays one for the session.

use std::collections::{BTreeMap, BTreeSet};

use super::Store;
use super::changes::{ApplyError, Changes};
use crate::event::{DomainEvent, MlsStart};
use crate::ids::{ContextId, MomentId, ParticipantId, SurfaceId, Timestamp};
use crate::intent::IntentKind;
use crate::model::mls_group::{
    self as mls, Author, CreateState, DeleteResult, GroupEventKind, HistoryDirection, JoinOutcome,
    JoinRecord, JoinRefusal, JoinState, LeaveResult, ListPhase, ListState, MemberPages, MemberRow,
    MembershipChange, MembershipKind, MlsGroupSummary, MlsName, MlsRole, MlsServiceLine,
    MlsTimeline, NotSentReason, OwnItem, Post, PostBody, PostKind, PostState, QueueReason,
    ReadOnly, SendState, UndoOffer, WarningCode,
};
use crate::model::{
    AgentSurfacePayload, Context, ContextKind, FallbackPayload, IdentityState, KindClaim,
    Lifecycle, MessagePayload, Moment, MomentKind, NameWarnings, OrderKey, Participant,
    ParticipantKind, ReactionCount, Receipt, ReplyRef,
};

/// Event frames remembered for deduplication by `seq`.
const SEEN_SEQ: usize = 512;
/// Smallest gap between two info reads of a group caused by events.
const INFO_COALESCE_MS: i64 = 1_000;

/// The MLS state of one account.
#[derive(Debug, Clone, Default)]
pub(crate) struct MlsState {
    pub(super) groups: BTreeMap<String, MlsGroupSummary>,
    list: ListState,
    stale: BTreeSet<String>,
    pub(super) members: BTreeMap<String, MemberPages>,
    invites: BTreeMap<String, Vec<mls::Invite>>,
    join: JoinState,
    pub(super) timelines: BTreeMap<String, MlsTimeline>,
    projected: BTreeMap<String, BTreeMap<MomentId, Moment>>,
    pub(super) ai_true: BTreeSet<(String, String)>,
    pub(super) read_only: BTreeMap<String, ReadOnly>,
    my_anchor: Option<String>,
    create: CreateState,
    failures: BTreeMap<(String, Option<String>), String>,
    refreshed_at: BTreeMap<String, Timestamp>,
    info_at: BTreeMap<String, Timestamp>,
    pub(super) info_wanted: BTreeSet<String>,
    list_wanted: bool,
    pending_wanted: bool,
    activity: BTreeMap<String, Timestamp>,
    seen_seq: BTreeSet<u64>,
    leave_failure: BTreeMap<String, LeaveResult>,
    leaving: BTreeSet<String>,
    delete_failure: BTreeMap<String, String>,
    unavailable: Option<String>,
    tick: u64,
    clock: Timestamp,
    /// Own posts of evicted timelines that are still submitting or were not
    /// sent: the send owner keeps them for the session (S4).
    parked: BTreeMap<String, Vec<OwnItem>>,
    /// Until when transient group send rate limiting is active.
    rate_locks: BTreeMap<String, Timestamp>,
    /// The members picked for the next post of each group (anchor and the
    /// name on the chip). Account-scoped: cleared with the rest on lock and
    /// removal.
    mentions: Picks,
    /// A `post_state` that named a post no item carried yet (it arrived
    /// before the send reply): applied when the reply gives the post id.
    early_states: BTreeMap<(String, String), SendState>,
    /// The admin owner (M3): the slot, requests, push, catch-up, warnings.
    pub(super) admin: super::mls_admin::AdminOwner,
    /// Banned members loaded per group (`group.bans.list`).
    bans: BTreeMap<String, Vec<mls::BannedRow>>,
    /// Cached local avatar paths per group (`group.avatar.get`).
    avatars: BTreeMap<String, String>,
    /// `avatar_id` matching the currently cached `avatars` entry per group.
    avatar_ids: BTreeMap<String, String>,
    /// `avatar_id` for which `group.avatar.get` already returned `path: None`,
    /// preventing repeated re-fetches on subsequent listings for the same id.
    avatar_checked_empty: BTreeMap<String, String>,
    /// Groups whose `group.avatar.get` needs to be fetched or re-fetched.
    avatar_wanted: BTreeSet<String>,
    /// Groups whose `group.avatar.get` request is currently in flight.
    avatar_in_flight: BTreeSet<String>,
    /// Last group avatar error code per group (`group.avatar.{get,set,clear}`).
    avatar_errors: BTreeMap<String, String>,
    /// Monotonic counter incremented when a group avatar mutation settles
    /// (`Set`, `Cleared`, or `Failed`), so views can clear busy state reliably.
    avatar_mutation_seq: BTreeMap<String, u64>,
    /// Queued or delayed edits awaiting ordered replay (`(group_id, post_id)`).
    pending_edits: BTreeSet<(String, String)>,
    /// Queued or delayed reactions awaiting ordered replay (`(group_id, post_id, token)`).
    pending_reactions: BTreeSet<(String, String, String)>,
    /// Subtle non-fatal notice when a queued edit or reaction is refused (`group_id -> reason`).
    mutation_notices: MutationNotices,
    /// Last retry hint recorded for a failure of `(method, group_id)`.
    retry_hints: BTreeMap<(String, Option<String>), mls::RetryHint>,
    /// Monotonic sequence number of settled `agent.group.{join,leave}` outcomes.
    agent_group_seq: u64,
    /// Most recent settled `agent.group.{join,leave}` outcome (including failures).
    agent_group_outcome: Option<mls::AgentGroupOutcomeRecord>,
    /// Monotonic per-group counter incremented on real MLS domain mutations and
    /// state-changing events (never on plain metadata reads), used by inspector
    /// views to invalidate cached-first freshness windows immediately.
    mutation_gen: BTreeMap<String, u64>,
}

/// Dismissible non-fatal mutation refusal notices (view-dismissible through `&Store`).
#[derive(Debug, Default)]
struct MutationNotices(parking_lot::Mutex<BTreeMap<String, String>>);

impl Clone for MutationNotices {
    fn clone(&self) -> Self {
        Self(parking_lot::Mutex::new(self.0.lock().clone()))
    }
}

/// Early post states kept at most.
const EARLY_STATES: usize = 64;

/// Mention picks, behind a lock so the view can change them through the
/// shared store (they are view input, not log facts).
#[derive(Debug, Default)]
struct Picks(parking_lot::Mutex<BTreeMap<String, Vec<(String, String)>>>);

impl Clone for Picks {
    fn clone(&self) -> Self {
        Self(parking_lot::Mutex::new(self.0.lock().clone()))
    }
}

/// The author of a post: its `author`, else the actor of a service row.
fn actor(post: &Post) -> Option<&Author> {
    post.author.as_ref().or(match &post.body {
        PostBody::Membership { by, .. }
        | PostBody::Settings { by, .. }
        | PostBody::Void { by, .. } => by.as_ref(),
        _ => None,
    })
}

fn name_of(author: &Author) -> MlsName {
    MlsName { display: author.display.clone(), is_me: author.is_me }
}

fn change_name(change: &MembershipChange, my: Option<&str>) -> MlsName {
    MlsName {
        display: change.display.clone(),
        is_me: change.is_me || my.is_some_and(|a| a == change.anchor),
    }
}

fn fnv(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn participant_of(group: &str, anchor: &str) -> ParticipantId {
    ParticipantId::new(format!(
        "{}{:016x}",
        mls::PARTICIPANT_PREFIX,
        fnv(&format!("{group}\0{anchor}"))
    ))
}

fn service_participant() -> ParticipantId {
    ParticipantId::new(format!("{}service", mls::PARTICIPANT_PREFIX))
}

fn mls_participant(id: ParticipantId, display: &str, ai: bool) -> Participant {
    Participant {
        id,
        kind: ParticipantKind::Human,
        display: display.to_owned(),
        identity: IdentityState::Tofu,
        pending_change: None,
        ai_flag: ai,
        contact: false,
        link: crate::model::ContactLink::None,
        reachable: None,
        kind_claim: KindClaim::None,
        name_warnings: NameWarnings::default(),
        root_source: None,
        root_commitment: None,
        voice_call_capable: false,
    }
}

fn key_posted(log_seq: u64) -> OrderKey {
    OrderKey { hlc: log_seq, author: String::new(), device_sequence: 0 }
}

fn key_own(order: u64) -> OrderKey {
    OrderKey { hlc: u64::MAX, author: String::new(), device_sequence: order }
}

/// What an unavailable refusal names.
#[derive(Clone, Copy)]
struct Unavailable<'a> {
    method: &'a str,
    group: Option<&'a str>,
    attempt: Option<u64>,
    local_id: Option<&'a str>,
}

/// A page of history, as the reducer takes it.
struct HistoryPage<'a> {
    group: &'a str,
    direction: HistoryDirection,
    posts: &'a [Post],
    floor: Option<u64>,
    last: u64,
    more: bool,
}

/// The row a membership line is made of: its position, its moment id, and
/// whether it must stand alone (the head commit, or one that was undone).
#[derive(Clone, Copy)]
struct CommitRow<'a> {
    ls: u64,
    id: &'a str,
    alone: bool,
}

/// A line the projection makes of a membership or settings row.
enum Line {
    Joined(Vec<MlsName>, u64),
    Left(Vec<MlsName>, u64),
    Single(MlsServiceLine, String, u64),
}

impl Store {
    // ---- reads ----------------------------------------------------------

    /// The MLS groups in list order: pinned first (honoring `pin_order`),
    /// then last activity (newest first), then id.
    pub fn mls_groups(&self) -> Vec<&MlsGroupSummary> {
        let mut rows: Vec<&MlsGroupSummary> = self.mls.groups.values().collect();
        rows.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| match (a.pinned, a.pin_order, b.pin_order) {
                    (true, Some(ao), Some(bo)) => ao.cmp(&bo),
                    _ => std::cmp::Ordering::Equal,
                })
                .then_with(|| b.last_activity_at.cmp(&a.last_activity_at))
                .then_with(|| a.group_id.cmp(&b.group_id))
        });
        rows
    }

    /// One MLS group.
    pub fn mls_group(&self, group_id: &str) -> Option<&MlsGroupSummary> {
        self.mls.groups.get(group_id)
    }

    /// Where the group list stands.
    pub fn mls_list(&self) -> &ListState {
        &self.mls.list
    }

    /// The members loaded of a group.
    pub fn mls_members(&self, group_id: &str) -> Option<&MemberPages> {
        self.mls.members.get(group_id)
    }

    /// The invites of a group this account created (held in memory only).
    pub fn mls_invites(&self, group_id: &str) -> &[mls::Invite] {
        self.mls.invites.get(group_id).map_or(&[], Vec::as_slice)
    }

    /// The banned members loaded of a group (`group.bans.list`).
    pub fn mls_bans(&self, group_id: &str) -> &[mls::BannedRow] {
        self.mls.bans.get(group_id).map_or(&[], Vec::as_slice)
    }

    /// The cached local avatar file path of a group (`group.avatar.get`).
    pub fn mls_avatar_path(&self, group_id: &str) -> Option<&str> {
        self.mls.avatars.get(group_id).map(String::as_str)
    }

    /// The `avatar_id` associated with the cached local avatar path of `group_id`.
    pub fn mls_avatar_id(&self, group_id: &str) -> Option<&str> {
        self.mls.avatar_ids.get(group_id).map(String::as_str)
    }

    /// Whether `group_id` has an active avatar whose cached path is missing or
    /// belongs to an older `avatar_id`.
    pub fn mls_avatar_needs_fetch(&self, group_id: &str) -> bool {
        let Some(expected) = self
            .mls
            .groups
            .get(group_id)
            .and_then(|g| g.avatar.as_ref())
            .map(|a| a.avatar_id.as_str())
            .filter(|id| !id.is_empty())
        else {
            return false;
        };
        if self.mls.avatar_checked_empty.get(group_id).map(String::as_str) == Some(expected) {
            return false;
        }
        self.mls_avatar_path(group_id).is_none() || self.mls_avatar_id(group_id) != Some(expected)
    }

    /// The last recorded group avatar error code for `group_id`, if any.
    pub fn mls_avatar_error(&self, group_id: &str) -> Option<&str> {
        self.mls.avatar_errors.get(group_id).map(String::as_str)
    }

    /// Monotonic sequence number of settled group avatar mutations for `group_id`.
    pub fn mls_avatar_mutation_seq(&self, group_id: &str) -> u64 {
        self.mls.avatar_mutation_seq.get(group_id).copied().unwrap_or(0)
    }

    /// Whether a `group.avatar.get` request is currently in flight for `group_id`.
    pub fn mls_avatar_in_flight(&self, group_id: &str) -> bool {
        self.mls.avatar_in_flight.contains(group_id)
    }

    /// Monotonic per-group mutation counter incremented on MLS domain mutations
    /// and state-changing group events (never on plain read responses).
    pub fn mls_mutation_gen(&self, group_id: &str) -> u64 {
        self.mls.mutation_gen.get(group_id).copied().unwrap_or(0)
    }

    pub(super) fn bump_mls_mutation_gen(&mut self, group_id: &str) {
        let seq = self.mls.mutation_gen.entry(group_id.to_owned()).or_insert(0);
        *seq = seq.wrapping_add(1);
    }

    /// Monotonic sequence number of settled `agent.group.{join,leave}` outcomes.
    pub fn mls_agent_group_seq(&self) -> u64 {
        self.mls.agent_group_seq
    }

    /// Most recent settled `agent.group.{join,leave}` outcome, if any.
    pub fn mls_agent_group_outcome(&self) -> Option<&mls::AgentGroupOutcomeRecord> {
        self.mls.agent_group_outcome.as_ref()
    }

    /// The verified display name of the owner who dissolved `group_id`.
    /// Returns `None` when `closer_unverified` is true, when `owner` is absent,
    /// or when no display name is known (never exposes a raw anchor).
    pub fn mls_dissolved_by(&self, group_id: &str) -> Option<String> {
        let summary = self.mls.groups.get(group_id)?;
        if !summary.dissolved || summary.closer_unverified {
            return None;
        }
        let owner = summary.owner.as_ref()?;
        let row = self.mls.members.get(group_id)?.rows.get(owner.expose())?;
        row.display.clone().filter(|d| !d.trim().is_empty())
    }

    /// The join owner.
    pub fn mls_join(&self) -> &JoinState {
        &self.mls.join
    }

    /// The attempt number the join sheet takes next.
    pub fn mls_next_attempt(&self) -> u64 {
        self.mls.join.last_attempt + 1
    }

    /// The timeline of a group, while it is kept.
    pub fn mls_timeline(&self, group_id: &str) -> Option<&MlsTimeline> {
        self.mls.timelines.get(group_id)
    }

    /// Why a group takes no posts from this account.
    pub fn mls_read_only(&self, group_id: &str) -> Option<ReadOnly> {
        self.mls.read_only.get(group_id).copied()
    }

    /// Whether the SDK said at some point that `anchor` is an AI in `group_id`.
    pub fn mls_is_ai(&self, group_id: &str, anchor: &str) -> bool {
        self.mls.ai_true.contains(&(group_id.to_owned(), anchor.to_owned()))
    }

    /// The create owner.
    pub fn mls_create(&self) -> &CreateState {
        &self.mls.create
    }

    /// The error code of the last failure of `method` for `group_id`.
    pub fn mls_failure(&self, method: &str, group_id: Option<&str>) -> Option<&str> {
        self.mls.failures.get(&(method.to_owned(), group_id.map(str::to_owned))).map(String::as_str)
    }

    /// Retry metadata of the last failure of `method` for `group_id`, when any.
    pub fn mls_retry_hint(&self, method: &str, group_id: Option<&str>) -> Option<mls::RetryHint> {
        self.mls.retry_hints.get(&(method.to_owned(), group_id.map(str::to_owned))).copied()
    }

    /// Whether a queued or delayed edit is pending for `(group_id, post_id)`.
    pub fn mls_edit_pending(&self, group_id: &str, post_id: &str) -> bool {
        self.mls.pending_edits.contains(&(group_id.to_owned(), post_id.to_owned()))
    }

    /// Whether a queued or delayed reaction is pending for `(group_id, post_id, token)`.
    pub fn mls_reaction_pending(&self, group_id: &str, post_id: &str, token: &str) -> bool {
        self.mls.pending_reactions.contains(&(
            group_id.to_owned(),
            post_id.to_owned(),
            token.to_owned(),
        ))
    }

    /// The subtle non-fatal notice for a refused queued mutation in `group_id`, if any.
    pub fn mls_mutation_notice(&self, group_id: &str) -> Option<String> {
        self.mls.mutation_notices.0.lock().get(group_id).cloned()
    }

    /// Dismisses the non-fatal mutation refusal notice for `group_id`.
    pub fn mls_dismiss_mutation_notice(&self, group_id: &str) {
        self.mls.mutation_notices.0.lock().remove(group_id);
    }

    pub(super) fn mls_mark_voice_played(
        &mut self,
        group_id: &str,
        moment_id: &MomentId,
        changes: &mut Changes,
    ) {
        let prefix = format!("mls:{group_id}:");
        let mut updated = false;
        if let Some(tl) = self.mls.timelines.get_mut(group_id) {
            if let Some(rest) = moment_id.as_str().strip_prefix(&prefix)
                && let Ok(ls) = rest.parse::<u64>()
                && let Some(post) = tl.posted.get_mut(&ls)
                && let PostBody::Attachment { attachments, .. } = &mut post.body
            {
                for att in attachments.iter_mut().filter(|a| a.voice_note) {
                    if !att.voice_played {
                        att.voice_played = true;
                        updated = true;
                    }
                }
            } else {
                for post in tl.posted.values_mut() {
                    if post.post_id == moment_id.as_str()
                        && let PostBody::Attachment { attachments, .. } = &mut post.body
                    {
                        for att in attachments.iter_mut().filter(|a| a.voice_note) {
                            if !att.voice_played {
                                att.voice_played = true;
                                updated = true;
                            }
                        }
                    }
                }
            }
        }
        if let Some(proj) = self.mls.projected.get_mut(group_id)
            && let Some(m) = proj.get_mut(moment_id)
            && let MomentKind::Message(p) = &mut m.kind
        {
            p.voice_played = true;
        }
        if updated {
            changes.mls.insert(group_id.to_owned());
        }
    }

    pub(super) fn mls_update_voice_transcript(
        &mut self,
        group_id: &str,
        message_id: &str,
        transcript: &crate::model::VoiceTranscriptView,
        changes: &mut Changes,
    ) {
        let context_id = mls::context_id(group_id);
        let prefix = format!("mls:{group_id}:");
        let mut matched_moment_ids: Vec<MomentId> = Vec::new();
        let mut matched_post_id: Option<String> = None;

        if let Some(tl) = self.mls.timelines.get_mut(group_id) {
            if let Some(rest) = message_id.strip_prefix(&prefix) {
                if let Some(pid) = rest.strip_prefix("p:") {
                    matched_post_id = Some(pid.to_owned());
                    for (ls, post) in &mut tl.posted {
                        if post.post_id == pid
                            && let PostBody::Attachment { attachments, .. } = &mut post.body
                        {
                            for att in attachments.iter_mut().filter(|a| a.voice_note) {
                                att.voice_transcript = Some(transcript.clone());
                            }
                            matched_moment_ids.push(MomentId::new(format!("mls:{group_id}:{ls}")));
                        }
                    }
                } else if let Ok(ls) = rest.parse::<u64>()
                    && let Some(post) = tl.posted.get_mut(&ls)
                {
                    matched_post_id = Some(post.post_id.clone());
                    if let PostBody::Attachment { attachments, .. } = &mut post.body {
                        for att in attachments.iter_mut().filter(|a| a.voice_note) {
                            att.voice_transcript = Some(transcript.clone());
                        }
                    }
                    matched_moment_ids.push(MomentId::new(format!("mls:{group_id}:{ls}")));
                }
            } else {
                matched_post_id = Some(message_id.to_owned());
                for (ls, post) in &mut tl.posted {
                    if post.post_id == message_id
                        && let PostBody::Attachment { attachments, .. } = &mut post.body
                    {
                        for att in attachments.iter_mut().filter(|a| a.voice_note) {
                            att.voice_transcript = Some(transcript.clone());
                        }
                        matched_moment_ids.push(MomentId::new(format!("mls:{group_id}:{ls}")));
                    }
                }
            }
        } else {
            matched_post_id = Some(message_id.to_owned());
        }

        self.voice_transcripts
            .insert((context_id.clone(), message_id.to_owned()), transcript.clone());
        if let Some(pid) = matched_post_id {
            self.voice_transcripts.insert((context_id.clone(), pid), transcript.clone());
        }
        for mid in &matched_moment_ids {
            self.voice_transcripts
                .insert((context_id.clone(), mid.as_str().to_owned()), transcript.clone());
            if let Some(proj) = self.mls.projected.get_mut(group_id)
                && let Some(m) = proj.get_mut(mid)
                && let MomentKind::Message(p) = &mut m.kind
            {
                p.voice_transcript = Some(Box::new(transcript.clone()));
            }
            if let Some(moment) = self.moments.get_mut(mid)
                && let MomentKind::Message(payload) = &mut moment.kind
                && !payload.tombstone
                && payload.voice_note.is_some()
            {
                let was_ready = payload
                    .voice_transcript
                    .as_deref()
                    .is_some_and(crate::model::VoiceTranscriptView::is_ready);
                if payload.voice_transcript.as_deref() != Some(transcript) {
                    payload.voice_transcript = Some(Box::new(transcript.clone()));
                    changes.moments.insert(mid.clone());
                }
                if (!was_ready || !transcript.is_ready())
                    && self.collapsed_voice_transcripts.remove(&(context_id.clone(), mid.clone()))
                {
                    changes.moments.insert(mid.clone());
                }
            }
        }
        if !matched_moment_ids.is_empty() {
            changes.mls.insert(group_id.to_owned());
        }
    }

    /// Why the last leave of a group did not take effect.
    pub fn mls_leave_failure(&self, group_id: &str) -> Option<&LeaveResult> {
        self.mls.leave_failure.get(group_id)
    }

    /// Whether a leave of the group is in flight.
    pub fn mls_leaving(&self, group_id: &str) -> bool {
        self.mls.leaving.contains(group_id)
    }

    /// The error code of the last delete of `post_id` that did not take effect.
    pub fn mls_delete_failure(&self, post_id: &str) -> Option<&str> {
        self.mls.delete_failure.get(post_id).map(String::as_str)
    }

    /// The method that was refused as unavailable last, when one was.
    pub fn mls_unavailable_method(&self) -> Option<&str> {
        self.mls.unavailable.as_deref()
    }

    /// The own post `local_id` of a group, while it is kept.
    pub fn mls_own_item(&self, group_id: &str, local_id: &str) -> Option<&OwnItem> {
        self.mls.timelines.get(group_id)?.own.iter().find(|i| i.local_id == local_id)
    }

    /// The own posts of a group that were not sent, oldest first.
    pub fn mls_not_sent(&self, group_id: &str) -> Vec<&OwnItem> {
        self.mls.timelines.get(group_id).map_or_else(Vec::new, |t| {
            t.own.iter().filter(|i| matches!(i.send, SendState::NotSent(_))).collect()
        })
    }

    /// Whether `group.refresh` may be sent for `group_id` at `now`.
    pub fn mls_refresh_due(&self, group_id: &str, now: Timestamp) -> bool {
        self.mls
            .refreshed_at
            .get(group_id)
            .is_none_or(|at| now.0.saturating_sub(at.0) >= mls::REFRESH_COALESCE_MS)
    }

    /// Until when transient send rate limiting holds for `group_id` at
    /// `now`: the composer is off (and Retry with it) until then. Reading it
    /// sends nothing; a timer that lifts the lock only redraws.
    pub fn mls_rate_locked_until(&self, group_id: &str, now: Timestamp) -> Option<Timestamp> {
        self.mls.rate_locks.get(group_id).copied().filter(|until| until.0 > now.0)
    }

    /// The mentions picked for the next post of `group_id`: anchor and chip
    /// name, in the order picked.
    pub fn mls_mentions(&self, group_id: &str) -> Vec<(String, String)> {
        self.mls.mentions.0.lock().get(group_id).cloned().unwrap_or_default()
    }

    /// Picks, or unpicks, a mention for the next post of `group_id`. Nothing
    /// is kept while the account is locked, for a group that is not open for
    /// posting, or beyond the mention limit.
    pub fn mls_toggle_mention(&self, group_id: &str, anchor: &str, name: &str) {
        if self.mls_locked() || self.mls.read_only.contains_key(group_id) {
            return;
        }
        let mut all = self.mls.mentions.0.lock();
        let picks = all.entry(group_id.to_owned()).or_default();
        if let Some(ix) = picks.iter().position(|(a, _)| a == anchor) {
            picks.remove(ix);
        } else if picks.len() < mls::MAX_MENTIONS {
            picks.push((anchor.to_owned(), name.to_owned()));
        }
        if picks.is_empty() {
            all.remove(group_id);
        }
    }

    /// Records a mention for the next post of `group_id` without toggling it
    /// off if `anchor` is already recorded.
    pub fn mls_add_mention(&self, group_id: &str, anchor: &str, name: &str) {
        if self.mls_locked() || self.mls.read_only.contains_key(group_id) {
            return;
        }
        let mut all = self.mls.mentions.0.lock();
        let picks = all.entry(group_id.to_owned()).or_default();
        if let Some((_, existing)) = picks.iter_mut().find(|(a, _)| a == anchor) {
            *existing = name.to_owned();
        } else if picks.len() < mls::MAX_MENTIONS {
            picks.push((anchor.to_owned(), name.to_owned()));
        }
    }

    /// Replaces the recorded mentions for `group_id` (deduplicated, capped at
    /// [`mls::MAX_MENTIONS`]).
    pub fn mls_set_mentions(&self, group_id: &str, next: Vec<(String, String)>) {
        if self.mls_locked() || self.mls.read_only.contains_key(group_id) {
            return;
        }
        let mut deduped: Vec<(String, String)> = Vec::new();
        for (anchor, name) in next {
            if deduped.len() >= mls::MAX_MENTIONS {
                break;
            }
            if !deduped.iter().any(|(a, _)| a == &anchor) {
                deduped.push((anchor, name));
            }
        }
        let mut all = self.mls.mentions.0.lock();
        if deduped.is_empty() {
            all.remove(group_id);
        } else {
            all.insert(group_id.to_owned(), deduped);
        }
    }

    /// Drops the picks of `group_id`: the send that carried them was accepted.
    pub fn mls_mentions_spent(&self, group_id: &str) {
        self.mls.mentions.0.lock().remove(group_id);
    }

    /// The account's own anchor, once any row said which one it is.
    pub fn mls_my_anchor(&self) -> Option<&str> {
        self.mls.my_anchor.as_deref()
    }

    /// The reads this state asks for, each once per need: a gap fill, the
    /// group list after a join, the info of a group after a membership or
    /// settings event (at most once a second). Marking them asked is the
    /// source's `MlsStarted` event.
    pub fn mls_followups(&self, now: Timestamp) -> Vec<IntentKind> {
        if self.mls_locked() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (group, tl) in &self.mls.timelines {
            if tl.loaded && tl.gap_pending && !tl.gap_in_flight && !tl.tail_cut {
                out.push(IntentKind::MlsGroupHistory {
                    group_id: group.clone(),
                    direction: HistoryDirection::After(tl.last_log_seq),
                });
            }
        }
        for group in &self.mls.admin.newest_wanted {
            out.push(IntentKind::MlsGroupHistory {
                group_id: group.clone(),
                direction: HistoryDirection::Newest,
            });
        }
        for group in &self.mls.admin.members_wanted {
            if self.mls.members.get(group).is_some_and(|p| p.loaded) {
                out.push(IntentKind::MlsGroupMembers { group_id: group.clone(), cursor: None });
            }
        }
        if self.mls.list_wanted {
            out.push(IntentKind::MlsGroupList { cursor: None });
        }
        if self.mls.pending_wanted {
            out.push(IntentKind::MlsJoinPending);
        }
        for group in &self.mls.info_wanted {
            let recent = self
                .mls
                .info_at
                .get(group)
                .is_some_and(|at| now.0.saturating_sub(at.0) < INFO_COALESCE_MS);
            if !recent {
                out.push(IntentKind::MlsGroupInfo { group_id: group.clone() });
            }
        }
        for group in &self.mls.avatar_wanted {
            if !self.mls.avatar_in_flight.contains(group) && !self.mls.read_only.contains_key(group)
            {
                out.push(IntentKind::MlsAvatarGet { group_id: group.clone() });
            }
        }
        out
    }

    pub(crate) fn mls_locked(&self) -> bool {
        self.bound_account
            .as_ref()
            .and_then(|id| self.accounts.get(id))
            .is_some_and(|a| a.lock_state == crate::model::LockState::Locked)
    }

    // ---- clearing -------------------------------------------------------

    /// Forgets every MLS record, its contexts, moments and participants.
    pub(super) fn mls_clear(&mut self, changes: &mut Changes) {
        if self.mls.groups.is_empty()
            && self.mls.timelines.is_empty()
            && self.mls.projected.is_empty()
            && self.mls.join.records.is_empty()
            && self.mls.join.last.is_none()
        {
            let admin = self.mls.admin.after_clear();
            self.mls = MlsState { admin, ..MlsState::default() };
            return;
        }
        let groups: BTreeSet<String> = self
            .contexts
            .keys()
            .filter_map(|c| mls::group_of(c).map(str::to_owned))
            .chain(self.mls.projected.keys().cloned())
            .collect();
        for group in &groups {
            if let Some(ids) = self.mls.projected.remove(group) {
                for id in ids.keys() {
                    self.remove_projected(id, changes);
                }
            }
            let context = mls::context_id(group);
            if self.contexts.contains_key(&context) {
                let _ = self.remove_context(&context, changes);
            }
        }
        let people: Vec<ParticipantId> = self
            .participants
            .keys()
            .filter(|p| p.as_str().starts_with(mls::PARTICIPANT_PREFIX))
            .cloned()
            .collect();
        for person in people {
            self.participants.remove(&person);
            changes.participants.insert(person);
        }
        let admin = self.mls.admin.after_clear();
        self.mls = MlsState { admin, ..MlsState::default() };
        changes.mls.insert(String::new());
        for group in groups {
            changes.mls.insert(group);
        }
    }

    fn remove_projected(&mut self, id: &MomentId, changes: &mut Changes) {
        if let Some(moment) = self.moments.remove(id) {
            let since = self.needs_me_since.remove(id);
            self.index.remove_moment(&moment, since);
            self.bodies.remove(id);
            self.forget_surface(id);
            changes.moments.insert(id.clone());
        }
    }

    // ---- reducer --------------------------------------------------------

    pub(super) fn mls_reduce(
        &mut self,
        at: Timestamp,
        event: &DomainEvent,
        changes: &mut Changes,
    ) -> Result<(), ApplyError> {
        if self.mls_locked() {
            // A locked account takes no MLS write (R4-F2).
            return Ok(());
        }
        self.mls.clock = at;
        match event {
            DomainEvent::MlsStarted(start) => self.mls_started(at, start, changes),
            DomainEvent::MlsGroupsListed { rows, cursor, first_page } => {
                self.mls_listed(rows, cursor.clone(), *first_page, changes);
            }
            DomainEvent::MlsFailed { method, group_id, code, retryable, retry_after_s, .. } => {
                self.mls_failed(
                    method,
                    group_id.as_deref(),
                    code,
                    mls::RetryHint { retryable: *retryable, retry_after_s: *retry_after_s },
                    changes,
                );
            }
            DomainEvent::MlsGroupInfoRead { summary, issued } => {
                self.mls.failures.remove(&(
                    crate::intent::methods::MLS_GROUP_INFO.to_owned(),
                    Some(summary.group_id.clone()),
                ));
                self.mls_upsert_group((**summary).clone(), changes);
                self.mls_info_merge(summary, *issued, changes);
                self.mls_reproject(&summary.group_id, changes);
            }
            DomainEvent::MlsRequestsPage {
                group_id,
                page_gen,
                first_page,
                rows,
                cursor,
                failed,
            } => {
                let page = super::mls_admin::RequestsPage {
                    group: group_id,
                    page_gen: *page_gen,
                    first_page: *first_page,
                    rows,
                    cursor: cursor.clone(),
                    failed: failed.clone(),
                };
                self.mls_requests_page(page, changes);
            }
            DomainEvent::MlsAdminOutcome { epoch, action_id, group_id, result, .. } => {
                self.bump_mls_mutation_gen(group_id);
                self.mls_admin_outcome(*epoch, *action_id, group_id, result, changes);
            }
            DomainEvent::MlsDeclineOutcome { epoch, group_id, request_id, result } => {
                self.bump_mls_mutation_gen(group_id);
                self.mls_decline_outcome(*epoch, group_id, request_id, result, changes);
            }
            DomainEvent::MlsPushOutcome { epoch, group_id, result } => {
                self.bump_mls_mutation_gen(group_id);
                self.mls_push_outcome(*epoch, group_id, result, changes);
            }
            DomainEvent::MlsSkipOutcome { epoch, group_id, from_seq, result } => {
                self.bump_mls_mutation_gen(group_id);
                self.mls_skip_outcome(*epoch, group_id, *from_seq, result, changes);
            }
            DomainEvent::MlsMembersPage { group_id, rows, cursor, failed } => {
                self.mls_members_page(group_id, rows, cursor.clone(), failed.clone(), changes);
            }
            DomainEvent::MlsHistoryPage {
                group_id,
                direction,
                posts,
                floor_log_seq,
                last_log_seq,
                more,
            } => {
                let page = HistoryPage {
                    group: group_id,
                    direction: *direction,
                    posts,
                    floor: *floor_log_seq,
                    last: *last_log_seq,
                    more: *more,
                };
                self.mls_history_page(&page, changes);
            }
            DomainEvent::MlsGroupEvent { seq, group_id, kind, .. } => {
                self.mls_group_event(at, *seq, group_id, kind, changes);
            }
            DomainEvent::MlsCreated { group_id, name, description, approval, invite } => {
                self.bump_mls_mutation_gen(group_id);
                self.mls.create.in_flight = false;
                self.mls.create.seq += 1;
                self.mls.create.outcome = Some(Ok(group_id.clone()));
                if !self.mls.groups.contains_key(group_id) {
                    let summary = placeholder_summary(group_id, name, description, *approval, at);
                    self.mls_upsert_group(summary, changes);
                }
                self.mls.invites.insert(group_id.clone(), vec![invite.clone()]);
                self.mls.my_anchor.get_or_insert_with(String::new);
                changes.mls.insert(String::new());
                changes.mls.insert(group_id.clone());
            }
            DomainEvent::MlsCreateFailed { code } => {
                self.mls.create.in_flight = false;
                self.mls.create.seq += 1;
                self.mls.create.outcome = Some(Err(code.clone()));
                changes.mls.insert(String::new());
            }
            DomainEvent::MlsInviteCreated { group_id, invite } => {
                self.bump_mls_mutation_gen(group_id);
                let list = self.mls.invites.entry(group_id.clone()).or_default();
                list.retain(|i| i.invite_id != invite.invite_id);
                list.insert(0, invite.clone());
                self.mls.failures.remove(&(
                    crate::intent::methods::MLS_GROUP_INVITE_CREATE.to_owned(),
                    Some(group_id.clone()),
                ));
                changes.mls.insert(group_id.clone());
            }
            DomainEvent::MlsInvitesListed { group_id, invites } => {
                self.mls.invites.insert(group_id.clone(), invites.clone());
                self.mls.failures.remove(&(
                    crate::intent::methods::MLS_GROUP_INVITE_LIST.to_owned(),
                    Some(group_id.clone()),
                ));
                changes.mls.insert(group_id.clone());
            }
            DomainEvent::MlsInviteRevoked { group_id, invite_id } => {
                self.bump_mls_mutation_gen(group_id);
                if let Some(invite) = self
                    .mls
                    .invites
                    .get_mut(group_id)
                    .and_then(|l| l.iter_mut().find(|i| &i.invite_id == invite_id))
                {
                    invite.revoked = true;
                }
                self.mls.failures.remove(&(
                    crate::intent::methods::MLS_GROUP_INVITE_REVOKE.to_owned(),
                    Some(group_id.clone()),
                ));
                changes.mls.insert(group_id.clone());
            }
            DomainEvent::MlsJoinOutcome { attempt, outcome } => {
                self.mls_join_outcome(*attempt, outcome, changes);
            }
            DomainEvent::MlsJoinPendingListed { records } => {
                let known: BTreeMap<String, u64> =
                    self.mls.join.records.iter().map(|(id, r)| (id.clone(), r.attempt)).collect();
                self.mls.join.records = records
                    .iter()
                    .map(|r| {
                        let mut record = r.clone();
                        record.attempt = known.get(&r.request_id).copied().unwrap_or(r.attempt);
                        (r.request_id.clone(), record)
                    })
                    .collect();
                self.mls.pending_wanted = false;
                changes.mls.insert(String::new());
            }
            DomainEvent::MlsSendOutcome { group_id, local_id, post_id, state } => {
                self.mls_send_outcome(group_id, local_id, post_id.as_deref(), *state, changes);
            }
            DomainEvent::MlsDeleteOutcome { group_id, post_id, result } => {
                self.mls_delete_outcome(group_id, post_id, result, changes);
            }
            DomainEvent::MlsLeft { group_id, result } => {
                self.bump_mls_mutation_gen(group_id);
                self.mls_left(group_id, result, changes);
            }
            DomainEvent::MlsRefreshed { group_id, last_log_seq, readiness } => {
                self.mls.refreshed_at.insert(group_id.clone(), at);
                if let Some(readiness) = readiness
                    && let Some(summary) = self.mls.groups.get_mut(group_id)
                {
                    summary.readiness = Some(readiness.clone());
                    if readiness.ready {
                        summary.roster_ready = true;
                    }
                    changes.mls.insert(group_id.clone());
                    changes.mls.insert(String::new());
                }
                if let Some(tl) = self.mls.timelines.get_mut(group_id)
                    && tl.loaded
                    && !tl.tail_cut
                    && *last_log_seq > tl.last_log_seq
                {
                    tl.gap_pending = true;
                    changes.mls.insert(group_id.clone());
                }
            }
            DomainEvent::MlsMarkedRead { group_id, read_log_seq, unread, unread_mentions } => {
                self.mls_set_read(group_id, *read_log_seq, *unread, *unread_mentions, changes);
            }
            DomainEvent::MlsUnavailable { method, group_id, attempt, local_id } => {
                let call = Unavailable {
                    method,
                    group: group_id.as_deref(),
                    attempt: *attempt,
                    local_id: local_id.as_deref(),
                };
                self.mls_unavailable(&call, changes);
            }
            DomainEvent::MlsJoinCancelled { request_id, result } => {
                if matches!(result, mls::JoinCancelResult::Cancelled) {
                    self.mls.join.records.remove(request_id.expose());
                }
                changes.mls.insert(String::new());
            }
            DomainEvent::MlsBansPage { group_id, rows, failed, .. } => {
                if failed.is_none() {
                    self.mls.bans.insert(group_id.clone(), rows.clone());
                }
                changes.mls.insert(group_id.clone());
            }
            DomainEvent::MlsAvatarOutcome { group_id, result } => {
                self.mls.avatar_in_flight.remove(group_id);
                match result {
                    mls::AvatarResult::Path { avatar_id, path: Some(path) } => {
                        self.mls.avatar_checked_empty.remove(group_id);
                        self.mls.avatars.insert(group_id.clone(), path.clone());
                        let resolved_id = avatar_id.clone().or_else(|| {
                            self.mls
                                .groups
                                .get(group_id)
                                .and_then(|g| g.avatar.as_ref())
                                .map(|a| a.avatar_id.clone())
                        });
                        if let Some(id) = resolved_id.filter(|id| !id.is_empty()) {
                            self.mls.avatar_ids.insert(group_id.clone(), id);
                        }
                        if !self.mls_avatar_needs_fetch(group_id) {
                            self.mls.avatar_wanted.remove(group_id);
                        }
                        self.mls.avatar_errors.remove(group_id);
                    }
                    mls::AvatarResult::Path { avatar_id, path: None } => {
                        let checked_id = avatar_id.clone().or_else(|| {
                            self.mls
                                .groups
                                .get(group_id)
                                .and_then(|g| g.avatar.as_ref())
                                .map(|a| a.avatar_id.clone())
                        });
                        if let Some(id) = checked_id.filter(|id| !id.is_empty()) {
                            self.mls.avatar_checked_empty.insert(group_id.clone(), id);
                        } else {
                            self.mls.avatar_checked_empty.remove(group_id);
                        }
                        self.mls.avatars.remove(group_id);
                        self.mls.avatar_ids.remove(group_id);
                        self.mls.avatar_wanted.remove(group_id);
                        self.mls.avatar_errors.remove(group_id);
                    }
                    mls::AvatarResult::Set { avatar, .. } => {
                        self.bump_mls_mutation_gen(group_id);
                        self.mls.avatar_checked_empty.remove(group_id);
                        if let Some(summary) = self.mls.groups.get_mut(group_id)
                            && avatar.is_some()
                        {
                            summary.avatar = avatar.clone();
                        }
                        if self.mls_avatar_needs_fetch(group_id) || avatar.as_ref().is_none() {
                            self.mls.avatar_wanted.insert(group_id.clone());
                        }
                        self.mls.info_wanted.insert(group_id.clone());
                        self.mls.avatar_errors.remove(group_id);
                        let seq = self.mls.avatar_mutation_seq.entry(group_id.clone()).or_insert(0);
                        *seq = seq.wrapping_add(1);
                    }
                    mls::AvatarResult::Cleared { .. } => {
                        self.bump_mls_mutation_gen(group_id);
                        self.mls.avatar_checked_empty.remove(group_id);
                        self.mls.avatars.remove(group_id);
                        self.mls.avatar_ids.remove(group_id);
                        self.mls.avatar_wanted.remove(group_id);
                        if let Some(summary) = self.mls.groups.get_mut(group_id) {
                            summary.avatar = None;
                        }
                        self.mls.avatar_errors.remove(group_id);
                        let seq = self.mls.avatar_mutation_seq.entry(group_id.clone()).or_insert(0);
                        *seq = seq.wrapping_add(1);
                    }
                    mls::AvatarResult::Failed { code } => {
                        self.mls.avatar_wanted.remove(group_id);
                        self.mls.avatar_errors.insert(group_id.clone(), code.clone());
                        let seq = self.mls.avatar_mutation_seq.entry(group_id.clone()).or_insert(0);
                        *seq = seq.wrapping_add(1);
                    }
                }
                changes.mls.insert(group_id.clone());
                changes.mls.insert(String::new());
            }
            DomainEvent::MlsEditOutcome { group_id, post_id, text, result } => {
                let key = (group_id.clone(), post_id.clone());
                match result {
                    mls::EditResult::Queued | mls::EditResult::Delayed => {
                        self.mls.pending_edits.insert(key);
                        self.mls.mutation_notices.0.lock().remove(group_id);
                    }
                    mls::EditResult::Committed { revision, edited_at, .. } => {
                        self.mls.pending_edits.remove(&key);
                        self.mls.mutation_notices.0.lock().remove(group_id);
                        if let Some(tl) = self.mls.timelines.get_mut(group_id) {
                            if tl.loaded && !tl.tail_cut {
                                if tl.gap_in_flight {
                                    tl.gap_dirty = true;
                                } else {
                                    tl.gap_pending = true;
                                }
                            }
                            if let Some(post) =
                                tl.posted.values_mut().find(|p| &p.post_id == post_id)
                            {
                                let next_rev = if *revision > post.revision {
                                    *revision
                                } else {
                                    post.revision.max(1).saturating_add(1)
                                };
                                if let Some(new_text) = text.as_ref().filter(|s| !s.is_empty())
                                    && matches!(post.body, PostBody::Text(_))
                                {
                                    post.body = PostBody::Text(new_text.clone());
                                }
                                post.revision = next_rev;
                                post.edited_at = (*edited_at).or(Some(at));
                                self.mls_reproject(group_id, changes);
                            }
                        }
                    }
                    mls::EditResult::Conflict { current_revision } => {
                        self.mls.pending_edits.remove(&key);
                        if let Some(tl) = self.mls.timelines.get_mut(group_id) {
                            if tl.loaded && !tl.tail_cut {
                                if tl.gap_in_flight {
                                    tl.gap_dirty = true;
                                } else {
                                    tl.gap_pending = true;
                                }
                            }
                            if let Some(cur) = current_revision
                                && *cur > 0
                                && let Some(post) =
                                    tl.posted.values_mut().find(|p| &p.post_id == post_id)
                            {
                                post.revision = *cur;
                            }
                        }
                    }
                    mls::EditResult::Failed { .. } => {
                        self.mls.pending_edits.remove(&key);
                    }
                }
                changes.mls.insert(group_id.clone());
            }
            DomainEvent::MlsReactOutcome { group_id, post_id, token, remove, result } => {
                let key = (group_id.clone(), post_id.clone(), token.clone());
                match result {
                    mls::ReactResult::Queued | mls::ReactResult::Delayed => {
                        self.mls.pending_reactions.insert(key);
                        self.mls.mutation_notices.0.lock().remove(group_id);
                    }
                    mls::ReactResult::Committed { .. } => {
                        self.mls.pending_reactions.remove(&key);
                        self.mls.mutation_notices.0.lock().remove(group_id);
                        let my_actor = self.mls.my_anchor.as_deref().map(mls::OpaqueId::new);
                        if let Some(tl) = self.mls.timelines.get_mut(group_id) {
                            if tl.loaded && !tl.tail_cut {
                                if tl.gap_in_flight {
                                    tl.gap_dirty = true;
                                } else {
                                    tl.gap_pending = true;
                                }
                            }
                            if let Some(post) =
                                tl.posted.values_mut().find(|p| &p.post_id == post_id)
                            {
                                apply_mls_reaction(post, token, *remove, my_actor.as_ref(), true);
                                self.mls_reproject(group_id, changes);
                            }
                        }
                    }
                    mls::ReactResult::Failed { .. } => {
                        self.mls.pending_reactions.remove(&key);
                    }
                }
                changes.mls.insert(group_id.clone());
            }
            DomainEvent::AgentGroupOutcome { agent_id, group_id, result } => {
                let resolved_group = match result {
                    mls::AgentGroupResult::Joined { group_id: joined_gid, .. } => {
                        joined_gid.clone().or_else(|| group_id.clone())
                    }
                    mls::AgentGroupResult::Left | mls::AgentGroupResult::Failed { .. } => {
                        group_id.clone()
                    }
                };
                self.mls.agent_group_seq = self.mls.agent_group_seq.wrapping_add(1);
                self.mls.agent_group_outcome = Some(mls::AgentGroupOutcomeRecord {
                    seq: self.mls.agent_group_seq,
                    group_id: resolved_group.clone(),
                    agent_id: agent_id.clone(),
                    result: result.clone(),
                });
                if matches!(
                    result,
                    mls::AgentGroupResult::Joined { .. } | mls::AgentGroupResult::Left
                ) {
                    self.mls.list_wanted = true;
                    if let Some(gid) = &resolved_group {
                        self.bump_mls_mutation_gen(gid);
                        self.mls.info_wanted.insert(gid.clone());
                    }
                }
                if let Some(gid) = &resolved_group {
                    changes.mls.insert(gid.clone());
                }
                changes.mls.insert(String::new());
            }
            _ => {}
        }
        Ok(())
    }

    fn mls_started(&mut self, at: Timestamp, start: &MlsStart, changes: &mut Changes) {
        match start {
            MlsStart::Join { attempt } => {
                self.mls.join.last_attempt = self.mls.join.last_attempt.max(*attempt);
                self.mls.join.in_flight = Some(*attempt);
                changes.mls.insert(String::new());
            }
            MlsStart::Send { group_id, local_id, text, reply_to, mentions, retry_of } => {
                if self.mls.read_only.contains_key(group_id) {
                    return;
                }
                if let Some(summary) = self.mls.groups.get_mut(group_id)
                    && summary.hidden
                {
                    summary.hidden = false;
                    changes.mls.insert(group_id.clone());
                    changes.mls.insert(String::new());
                }
                if let Some(context) = self.contexts.get_mut(&mls::context_id(group_id))
                    && context.hidden
                {
                    context.hidden = false;
                    changes.contexts.insert(context.id.clone());
                }
                self.mls_open_timeline(group_id);
                let tl = self.mls.timelines.entry(group_id.clone()).or_default();
                if let Some(old) = retry_of {
                    tl.own.retain(|i| &i.local_id != old);
                }
                if tl.own.iter().any(|i| &i.local_id == local_id) {
                    return;
                }
                let order = tl.next_order;
                tl.next_order += 1;
                tl.own.push(OwnItem {
                    local_id: local_id.clone(),
                    post_id: None,
                    text: text.clone(),
                    reply_to: reply_to.clone(),
                    mentions: mentions.clone(),
                    send: SendState::Submitting,
                    at,
                    order,
                });
                self.mls_reproject(group_id, changes);
            }
            MlsStart::History { group_id, direction } => {
                if matches!(direction, HistoryDirection::Newest) {
                    self.mls_open_timeline(group_id);
                    self.mls.admin.newest_wanted.remove(group_id);
                }
                if let Some(tl) = self.mls.timelines.get_mut(group_id) {
                    match direction {
                        HistoryDirection::After(_) => tl.gap_in_flight = true,
                        HistoryDirection::Before(_) => tl.older_in_flight = true,
                        HistoryDirection::Newest => {}
                    }
                    changes.mls.insert(group_id.clone());
                }
            }
            MlsStart::Refresh { group_id } => {
                self.mls.refreshed_at.insert(group_id.clone(), at);
            }
            MlsStart::Delete { group_id, post_id } => {
                if let Some(tl) = self.mls.timelines.get_mut(group_id) {
                    tl.deleting.insert(post_id.clone());
                }
                self.mls.delete_failure.remove(post_id);
                self.mls_reproject(group_id, changes);
            }
            MlsStart::Leave { group_id } => {
                self.mls.leaving.insert(group_id.clone());
                self.mls.leave_failure.remove(group_id);
                changes.mls.insert(group_id.clone());
            }
            MlsStart::Create => {
                self.mls.create.in_flight = true;
                changes.mls.insert(String::new());
            }
            MlsStart::List => {
                self.mls.list_wanted = false;
                if self.mls.list.phase == ListPhase::Idle {
                    self.mls.list.phase = ListPhase::Loading;
                }
                changes.mls.insert(String::new());
            }
            MlsStart::Info { group_id } => {
                self.mls.info_wanted.remove(group_id);
                self.mls.info_at.insert(group_id.clone(), at);
            }
            MlsStart::AvatarGet { group_id } => {
                self.mls.avatar_wanted.remove(group_id);
                self.mls.avatar_in_flight.insert(group_id.clone());
            }
            other => self.mls_admin_started(at, other, changes),
        }
    }

    fn mls_listed(
        &mut self,
        rows: &[MlsGroupSummary],
        cursor: Option<String>,
        first_page: bool,
        changes: &mut Changes,
    ) {
        if first_page {
            self.mls.stale = self.mls.groups.keys().cloned().collect();
        }
        self.mls.list_wanted = false;
        for row in rows {
            self.mls.stale.remove(&row.group_id);
            let mut row = row.clone();
            // A newer event wins over a list row (events are newer).
            if let Some(seen) = self.mls.activity.get(&row.group_id)
                && row.last_activity_at.is_none_or(|a| a < *seen)
            {
                row.last_activity_at = Some(*seen);
            }
            // A page later in the listing replaces a stored row only when it
            // is not older.
            if let Some(stored) = self.mls.groups.get(&row.group_id) {
                if !first_page && row.last_activity_at < stored.last_activity_at {
                    continue;
                }
                if stored.name != row.name
                    || stored.description != row.description
                    || stored.members != row.members
                    || stored.agents != row.agents
                    || stored.approval != row.approval
                    || stored.my_role != row.my_role
                    || stored.avatar != row.avatar
                    || stored.dissolved != row.dissolved
                    || stored.push != row.push
                {
                    self.bump_mls_mutation_gen(&row.group_id);
                }
            }
            self.mls_upsert_group(row, changes);
        }
        self.mls.list.cursor = cursor.clone();
        self.mls.list.phase = ListPhase::Ready;
        self.mls.list.complete = cursor.is_none();
        if cursor.is_none() {
            let stale: Vec<String> = std::mem::take(&mut self.mls.stale).into_iter().collect();
            for group in stale {
                self.mls_drop_from_list(&group, changes);
            }
        }
        changes.mls.insert(String::new());
    }

    /// Removes a group from the list (the context stays while a timeline of
    /// it is kept, so a read-only chat stays readable).
    fn mls_drop_from_list(&mut self, group: &str, changes: &mut Changes) {
        self.mls.groups.remove(group);
        self.mls.mentions.0.lock().remove(group);
        if !self.mls.timelines.contains_key(group) {
            let context = mls::context_id(group);
            if self.contexts.contains_key(&context) {
                let _ = self.remove_context(&context, changes);
            }
        }
        changes.mls.insert(group.to_owned());
        changes.mls.insert(String::new());
    }

    pub(super) fn mls_upsert_group(&mut self, mut summary: MlsGroupSummary, changes: &mut Changes) {
        let group = summary.group_id.clone();
        // A stale `group.info` or `group.list` arriving after `group.mark_read`
        // must never roll the confirmed read cursor backwards or resurrect a
        // cleared unread badge for posts already read.
        if let Some(prev) = self.mls.groups.get(&group)
            && prev.read_log_seq > summary.read_log_seq
        {
            summary.read_log_seq = prev.read_log_seq;
            if summary.last_log_seq <= prev.read_log_seq {
                summary.unread = prev.unread.min(summary.unread);
                summary.unread_mentions = prev.unread_mentions.min(summary.unread_mentions);
            } else {
                let max_new = u32::try_from(summary.last_log_seq.saturating_sub(prev.read_log_seq))
                    .unwrap_or(u32::MAX);
                summary.unread = summary.unread.min(prev.unread.saturating_add(max_new));
                summary.unread_mentions =
                    summary.unread_mentions.min(prev.unread_mentions.saturating_add(max_new));
            }
        }
        self.mls_warnings_seed(&summary);
        if summary.dissolved {
            self.mls.read_only.insert(group.clone(), ReadOnly::Dissolved);
            self.mls.mentions.0.lock().remove(&group);
            self.mls_admin_forget(&group);
        }
        let preview = match summary.last_post.as_ref() {
            Some(post) if post.voice_note || post.kind.eq_ignore_ascii_case("voice_note") => {
                Some(crate::model::ContextPreview::VoiceNote { duration_ms: post.duration_ms })
            }
            Some(post) => match post.snippet.as_deref().map(str::trim) {
                Some(snippet) if !snippet.is_empty() => {
                    Some(crate::model::ContextPreview::Text(snippet.to_owned()))
                }
                _ if post.kind.eq_ignore_ascii_case("attachment") => {
                    Some(crate::model::ContextPreview::Attachment)
                }
                _ => Some(crate::model::ContextPreview::Activity),
            },
            None if summary.last_activity_at.is_some() => {
                Some(crate::model::ContextPreview::Activity)
            }
            None => None,
        };
        let ctx_id = mls::context_id(&group);
        let pinned = summary.pinned || self.contexts.get(&ctx_id).is_some_and(|c| c.pinned);
        let pin_order =
            summary.pin_order.or_else(|| self.contexts.get(&ctx_id).and_then(|c| c.pin_order));
        let mut summary = summary;
        summary.pinned = pinned;
        summary.pin_order = pin_order;
        let context = Context {
            last_activity: summary.last_activity_at,
            id: ctx_id,
            kind: ContextKind::MlsGroup,
            title: summary.name.clone(),
            participants: Vec::new(),
            pinned,
            pin_order,
            unread: summary.unread,
            muted: summary.push == mls::PushSetting::None,
            archived: summary.archived,
            hidden: summary.hidden,
            disappearing_secs: None,
            roles: BTreeMap::new(),
            epoch: None,
            preview,
        };
        if self.contexts.get(&context.id) != Some(&context) {
            self.upsert_context(&context, changes);
        }
        if let Some(author) = summary.last_post.as_ref().and_then(|p| p.author.as_ref()) {
            let author = author.clone();
            self.mls_learn_author(&group, &author);
        }
        match summary.avatar.as_ref().map(|a| a.avatar_id.as_str()).filter(|id| !id.is_empty()) {
            Some(expected_id) => {
                if self.mls.avatar_checked_empty.get(&group).map(String::as_str)
                    != Some(expected_id)
                {
                    self.mls.avatar_checked_empty.remove(&group);
                    let stale =
                        self.mls.avatar_ids.get(&group).map(String::as_str) != Some(expected_id);
                    if stale || !self.mls.avatars.contains_key(&group) {
                        if stale {
                            self.mls.avatar_in_flight.remove(&group);
                        }
                        if !self.mls.avatar_in_flight.contains(&group) {
                            self.mls.avatar_wanted.insert(group.clone());
                        }
                    }
                }
            }
            None => {
                self.mls.avatar_checked_empty.remove(&group);
                if self.mls.avatars.remove(&group).is_some() {
                    changes.mls.insert(group.clone());
                }
                self.mls.avatar_ids.remove(&group);
                self.mls.avatar_wanted.remove(&group);
            }
        }
        if self.mls.groups.get(&group) != Some(&summary) {
            self.mls.groups.insert(group.clone(), summary);
            changes.mls.insert(group.clone());
        }
    }

    pub(super) fn mls_sync_list_flags(
        &mut self,
        group: &str,
        archived: Option<bool>,
        hidden: Option<bool>,
        pinned: Option<bool>,
        changes: &mut Changes,
    ) {
        if let Some(summary) = self.mls.groups.get_mut(group) {
            let mut touched = false;
            if let Some(archived) = archived
                && summary.archived != archived
            {
                summary.archived = archived;
                touched = true;
            }
            if let Some(hidden) = hidden
                && summary.hidden != hidden
            {
                summary.hidden = hidden;
                touched = true;
            }
            if let Some(pinned) = pinned
                && summary.pinned != pinned
            {
                summary.pinned = pinned;
                if !pinned {
                    summary.pin_order = None;
                }
                touched = true;
            }
            if touched {
                changes.mls.insert(group.to_owned());
                changes.mls.insert(String::new());
            }
        }
    }

    pub(super) fn mls_purge_group(&mut self, group: &str, changes: &mut Changes) {
        if let Some(ids) = self.mls.projected.remove(group) {
            for id in ids.keys() {
                self.remove_projected(id, changes);
            }
        }
        let ctx = mls::context_id(group);
        self.voice_transcripts.retain(|(cid, _), _| cid != &ctx);
        self.collapsed_voice_transcripts.retain(|(cid, _)| cid != &ctx);
        self.mls.timelines.remove(group);
        self.mls.parked.remove(group);
        self.mls.activity.remove(group);
        self.mls.mentions.0.lock().remove(group);
        self.mls.pending_edits.retain(|(g, _)| g != group);
        self.mls.pending_reactions.retain(|(g, _, _)| g != group);
        if let Some(summary) = self.mls.groups.get_mut(group) {
            summary.unread = 0;
            summary.unread_mentions = 0;
            summary.read_log_seq = summary.read_log_seq.max(summary.last_log_seq);
            summary.last_post = None;
            summary.last_activity_at = None;
            summary.archived = false;
            summary.hidden = true;
        }
        changes.mls.insert(group.to_owned());
        changes.mls.insert(String::new());
    }

    fn mls_failed(
        &mut self,
        method: &str,
        group: Option<&str>,
        code: &str,
        hint: mls::RetryHint,
        changes: &mut Changes,
    ) {
        let key = (method.to_owned(), group.map(str::to_owned));
        self.mls.failures.insert(key.clone(), code.to_owned());
        if hint.retryable || hint.retry_after_s.is_some() {
            self.mls.retry_hints.insert(key, hint);
        } else {
            self.mls.retry_hints.remove(&key);
        }
        if method == crate::intent::methods::MLS_GROUP_LIST
            && !(mls::is_readiness_refusal(code) && !self.mls.groups.is_empty())
        {
            self.mls.list.phase = ListPhase::Failed(code.to_owned());
        }
        if let (Some(group), crate::intent::methods::MLS_GROUP_HISTORY) = (group, method)
            && let Some(tl) = self.mls.timelines.get_mut(group)
        {
            tl.older_in_flight = false;
            tl.gap_in_flight = false;
            // No automatic retry: the gap stays open until the next need.
            tl.gap_pending = false;
        }
        if method == crate::intent::methods::MLS_GROUP_JOIN_PENDING {
            self.mls.pending_wanted = false;
        }
        if method == crate::intent::methods::MLS_GROUP_MARK_READ
            && let Some(group) = group
        {
            changes.mls_mark_read_failed.insert(group.to_owned());
        }
        if method == crate::intent::methods::MLS_GROUP_AVATAR_GET
            && let Some(group) = group
        {
            self.mls.avatar_in_flight.remove(group);
        }
        changes.mls.insert(group.unwrap_or_default().to_owned());
        changes.mls.insert(String::new());
    }

    fn mls_members_page(
        &mut self,
        group: &str,
        rows: &[MemberRow],
        cursor: Option<String>,
        failed: Option<String>,
        changes: &mut Changes,
    ) {
        for row in rows {
            self.mls_learn_member(group, row);
        }
        let pages = self.mls.members.entry(group.to_owned()).or_default();
        match failed {
            Some(code) => pages.failed = Some(code),
            None => {
                pages.failed = None;
                pages.loaded = true;
                pages.cursor = cursor;
                for row in rows {
                    let mut row = row.clone();
                    if self.mls.ai_true.contains(&(group.to_owned(), row.anchor.clone())) {
                        row.ai_flag = true;
                    }
                    pages.rows.insert(row.anchor.clone(), row);
                }
            }
        }
        changes.mls.insert(group.to_owned());
    }

    fn mls_learn_member(&mut self, group: &str, row: &MemberRow) {
        if row.ai_flag {
            self.mls.ai_true.insert((group.to_owned(), row.anchor.clone()));
        }
        if row.is_me {
            self.mls.my_anchor = Some(row.anchor.clone());
        }
    }

    fn mls_learn_author(&mut self, group: &str, author: &Author) {
        if author.ai_flag {
            self.mls.ai_true.insert((group.to_owned(), author.anchor.clone()));
        }
        if author.is_me {
            self.mls.my_anchor = Some(author.anchor.clone());
        }
    }

    fn mls_learn_post(&mut self, group: &str, post: &Post) {
        if let Some(author) = &post.author {
            let author = author.clone();
            self.mls_learn_author(group, &author);
        }
        match &post.body {
            PostBody::Membership { changes, by } => {
                for change in changes {
                    if change.ai_flag {
                        self.mls.ai_true.insert((group.to_owned(), change.anchor.clone()));
                    }
                }
                if let Some(by) = by {
                    let by = by.clone();
                    self.mls_learn_author(group, &by);
                }
            }
            PostBody::Settings { by: Some(by), .. } | PostBody::Void { by: Some(by), .. } => {
                let by = by.clone();
                self.mls_learn_author(group, &by);
            }
            _ => {}
        }
    }

    // ---- timelines ------------------------------------------------------

    fn mls_open_timeline(&mut self, group: &str) {
        self.mls.tick += 1;
        let tick = self.mls.tick;
        if !self.mls.timelines.contains_key(group) {
            // The own posts kept while the timeline was gone come back.
            let own = self.mls.parked.remove(group).unwrap_or_default();
            let next_order = own.iter().map(|i| i.order + 1).max().unwrap_or(0);
            let tl = MlsTimeline { own, next_order, ..MlsTimeline::default() };
            self.mls.timelines.insert(group.to_owned(), tl);
        }
        if let Some(tl) = self.mls.timelines.get_mut(group) {
            tl.used = tick;
        }
    }

    /// Keeps the three most recently used timelines and drops the others
    /// with their moments.
    fn mls_trim_timelines(&mut self, keep: &str, changes: &mut Changes) {
        while self.mls.timelines.len() > mls::KEPT_TIMELINES {
            let Some(oldest) = self
                .mls
                .timelines
                .iter()
                .filter(|(g, _)| g.as_str() != keep)
                .min_by_key(|(_, t)| t.used)
                .map(|(g, _)| g.clone())
            else {
                break;
            };
            if let Some(tl) = self.mls.timelines.remove(&oldest) {
                // A post still being sent, or not sent, is not evicted with the
                // window; neither is a queued or delayed one that has a post id,
                // so a later `failed` still finds it. `merge_post` dedupes by
                // post id when the timeline is reopened.
                let kept: Vec<OwnItem> = tl
                    .own
                    .into_iter()
                    .filter(|i| match i.send {
                        SendState::Submitting | SendState::NotSent(_) => true,
                        _ => i.post_id.is_some(),
                    })
                    .collect();
                if !kept.is_empty() {
                    self.mls.parked.insert(oldest.clone(), kept);
                }
            }
            if let Some(ids) = self.mls.projected.remove(&oldest) {
                for id in ids.keys() {
                    self.remove_projected(id, changes);
                }
            }
            changes.mls.insert(oldest.clone());
            // A read-only chat of a group left the list: its context goes too.
            if !self.mls.groups.contains_key(&oldest) {
                let context = mls::context_id(&oldest);
                if self.contexts.contains_key(&context) {
                    let _ = self.remove_context(&context, changes);
                }
            }
        }
    }

    fn mls_history_page(&mut self, page: &HistoryPage<'_>, changes: &mut Changes) {
        let HistoryPage { group, direction, posts, floor, last, more } = *page;
        if !self.mls.groups.contains_key(group)
            && !self.contexts.contains_key(&mls::context_id(group))
        {
            return;
        }
        for post in posts {
            self.mls_learn_post(group, post);
            self.mls_admin_on_commit_row(group, post, false, changes);
        }
        self.mls_open_timeline(group);
        let known_anchor = self.mls.my_anchor.clone();
        let tl = self.mls.timelines.entry(group.to_owned()).or_default();
        tl.floor_log_seq = floor.or(tl.floor_log_seq);
        match direction {
            HistoryDirection::Newest => {
                tl.posted.clear();
                tl.tail_cut = false;
                tl.loaded = true;
                tl.more_older = more;
                tl.last_log_seq = last;
                tl.gap_pending = false;
                tl.gap_dirty = false;
            }
            HistoryDirection::Before(_) => {
                tl.older_in_flight = false;
                tl.more_older = more;
            }
            HistoryDirection::After(_) => {
                tl.gap_in_flight = false;
                tl.last_log_seq = tl.last_log_seq.max(last);
                if more {
                    tl.gap_pending = true;
                } else {
                    tl.gap_pending = tl.gap_dirty;
                    tl.gap_dirty = false;
                }
            }
        }
        let clock = self.mls.clock;
        for post in posts {
            merge_post(tl, post.clone(), known_anchor.as_deref(), clock);
        }
        trim_window(tl, direction);
        self.mls_trim_timelines(group, changes);
        self.mls_reproject(group, changes);
    }

    fn mls_group_event(
        &mut self,
        at: Timestamp,
        seq: u64,
        group: &str,
        kind: &GroupEventKind,
        changes: &mut Changes,
    ) {
        // Deduplicate by sequence number (an event with a log position is
        // also deduplicated by the timeline merge).
        if !self.mls.seen_seq.insert(seq) {
            return;
        }
        if self.mls.seen_seq.len() > SEEN_SEQ {
            self.mls.seen_seq.pop_first();
        }
        match kind {
            GroupEventKind::Post(post)
            | GroupEventKind::Membership(post)
            | GroupEventKind::Settings(post) => {
                if matches!(kind, GroupEventKind::Membership(_) | GroupEventKind::Settings(_))
                    || matches!(
                        post.body,
                        PostBody::Membership { .. }
                            | PostBody::Settings { .. }
                            | PostBody::Void { .. }
                    )
                {
                    self.bump_mls_mutation_gen(group);
                }
                self.mls_post_event(at, group, post, kind, changes);
            }
            GroupEventKind::PostState { post_id, state } => {
                self.mls_post_state(at, group, post_id, *state, changes);
            }
            GroupEventKind::PostDeleted { post_id, post_log_seq, .. } => {
                self.mls_tombstone(group, post_id, *post_log_seq, changes);
            }
            GroupEventKind::JoinResult { request_id, group_id, result } => {
                self.bump_mls_mutation_gen(group_id);
                self.mls_join_result(request_id, group_id, result, changes);
            }
            GroupEventKind::Read { read_log_seq, unread, unread_mentions } => {
                self.mls_set_read(group, *read_log_seq, *unread, *unread_mentions, changes);
            }
            GroupEventKind::PendingJoin(request) => {
                self.bump_mls_mutation_gen(group);
                self.mls_pending_join(group, request, changes);
            }
            GroupEventKind::CatchUp { state, done, total } => {
                self.bump_mls_mutation_gen(group);
                self.mls_catch_up_event(group, *state, *done, *total, changes);
            }
            GroupEventKind::Warning { code, cleared } => {
                self.bump_mls_mutation_gen(group);
                self.mls_warning_event(group, code, *cleared, changes);
            }
            GroupEventKind::Void(post) => {
                self.bump_mls_mutation_gen(group);
                self.mls_post_event(at, group, post, kind, changes);
            }
            GroupEventKind::PostEdited { post_id, text, revision, edited_at, log_seq } => {
                self.mls.pending_edits.remove(&(group.to_owned(), post_id.clone()));
                self.mls.mutation_notices.0.lock().remove(group);
                if let Some(ls) = *log_seq
                    && let Some(summary) = self.mls.groups.get_mut(group)
                {
                    summary.last_log_seq = summary.last_log_seq.max(ls);
                }
                if let Some(tl) = self.mls.timelines.get_mut(group) {
                    if let Some(ls) = *log_seq
                        && tl.loaded
                        && !tl.tail_cut
                    {
                        if ls > tl.last_log_seq + 1 {
                            if tl.gap_in_flight {
                                tl.gap_dirty = true;
                            } else {
                                tl.gap_pending = true;
                            }
                        } else {
                            tl.last_log_seq = tl.last_log_seq.max(ls);
                        }
                    }
                    if let Some(post) = tl.posted.values_mut().find(|p| &p.post_id == post_id) {
                        if *revision >= post.revision {
                            post.body = PostBody::Text(text.clone());
                            post.revision = *revision;
                            post.edited_at = *edited_at;
                        }
                        self.mls_reproject(group, changes);
                    }
                }
                changes.mls.insert(group.to_owned());
            }
            GroupEventKind::Reaction { post_id, token, remove, by, is_me, log_seq, reactions } => {
                self.mls.pending_reactions.remove(&(
                    group.to_owned(),
                    post_id.clone(),
                    token.clone(),
                ));
                self.mls.mutation_notices.0.lock().remove(group);
                if let Some(ls) = *log_seq
                    && let Some(summary) = self.mls.groups.get_mut(group)
                {
                    summary.last_log_seq = summary.last_log_seq.max(ls);
                }
                let actor_is_me = *is_me
                    || self
                        .mls
                        .my_anchor
                        .as_deref()
                        .is_some_and(|me| by.as_ref().map(|a| a.expose()) == Some(me));
                if let Some(tl) = self.mls.timelines.get_mut(group) {
                    if let Some(ls) = *log_seq
                        && tl.loaded
                        && !tl.tail_cut
                    {
                        if ls > tl.last_log_seq + 1 {
                            if tl.gap_in_flight {
                                tl.gap_dirty = true;
                            } else {
                                tl.gap_pending = true;
                            }
                        } else {
                            tl.last_log_seq = tl.last_log_seq.max(ls);
                        }
                    }
                    if let Some(post) = tl.posted.values_mut().find(|p| &p.post_id == post_id) {
                        if let Some(summary) = reactions {
                            post.reactions = summary.clone();
                        } else {
                            apply_mls_reaction(post, token, *remove, by.as_ref(), actor_is_me);
                        }
                        self.mls_reproject(group, changes);
                    }
                }
                changes.mls.insert(group.to_owned());
            }
            GroupEventKind::Dissolved { dissolved_at_log_seq, by, closer_unverified } => {
                self.bump_mls_mutation_gen(group);
                if let Some(by) = by {
                    self.mls_learn_author(group, by);
                }
                if let Some(summary) = self.mls.groups.get_mut(group) {
                    summary.dissolved = true;
                    summary.dissolved_at_log_seq = *dissolved_at_log_seq;
                    summary.closer_unverified = *closer_unverified;
                }
                self.mls.read_only.insert(group.to_owned(), ReadOnly::Dissolved);
                self.mls.mentions.0.lock().remove(group);
                self.mls_admin_forget(group);
                changes.mls.insert(group.to_owned());
                changes.mls.insert(String::new());
            }
            GroupEventKind::MutationRefused { post_id, reason, .. } => {
                self.mls.pending_edits.remove(&(group.to_owned(), post_id.clone()));
                self.mls.pending_reactions.retain(|(g, p, _)| !(g == group && p == post_id));
                self.mls.mutation_notices.0.lock().insert(group.to_owned(), reason.clone());
                self.mls_reproject(group, changes);
                changes.mls.insert(group.to_owned());
            }
        }
    }

    fn mls_post_event(
        &mut self,
        at: Timestamp,
        group: &str,
        post: &Post,
        kind: &GroupEventKind,
        changes: &mut Changes,
    ) {
        self.mls_learn_post(group, post);
        let activity = summary_activity(post, at);
        if let Some(activity) = activity {
            self.mls.activity.insert(group.to_owned(), activity);
        }
        let unhide_on_post = matches!(kind, GroupEventKind::Post(_))
            && matches!(post.kind, PostKind::Text | PostKind::Attachment | PostKind::Card)
            && post.state != PostState::Deleted;
        if let Some(summary) = self.mls.groups.get_mut(group) {
            if unhide_on_post && summary.hidden {
                summary.hidden = false;
            }
            if activity.is_some() {
                summary.last_activity_at = activity;
            }
            if let Some(ls) = post.log_seq {
                summary.last_log_seq = summary.last_log_seq.max(ls);
            }
            changes.mls.insert(group.to_owned());
            changes.mls.insert(String::new());
            if let Some(context) = self.contexts.get_mut(&mls::context_id(group)) {
                if unhide_on_post && context.hidden {
                    context.hidden = false;
                }
                if activity.is_some() {
                    context.last_activity = activity;
                }
                context.preview = Some(match &post.body {
                    PostBody::Text(text) if !text.trim().is_empty() => {
                        let snippet: String = text.trim().chars().take(100).collect();
                        crate::model::ContextPreview::Text(snippet)
                    }
                    PostBody::Attachment { text, .. } if !text.trim().is_empty() => {
                        let snippet: String = text.trim().chars().take(100).collect();
                        crate::model::ContextPreview::Text(snippet)
                    }
                    PostBody::Attachment { attachments, .. }
                        if attachments.iter().any(|a| a.voice_note) =>
                    {
                        crate::model::ContextPreview::VoiceNote {
                            duration_ms: attachments
                                .iter()
                                .find(|a| a.voice_note)
                                .and_then(|a| a.duration_ms),
                        }
                    }
                    PostBody::Attachment { .. } => crate::model::ContextPreview::Attachment,
                    _ => crate::model::ContextPreview::Activity,
                });
                changes.contexts.insert(context.id.clone());
            }
        }
        // A commit row counts the same whether it arrives as its dedicated
        // event or as a `post` event carrying that kind (common amendment 2.6).
        if matches!(
            kind,
            GroupEventKind::Membership(_) | GroupEventKind::Settings(_) | GroupEventKind::Void(_)
        ) || matches!(
            post.body,
            PostBody::Membership { .. } | PostBody::Settings { .. } | PostBody::Void { .. }
        ) {
            self.mls.info_wanted.insert(group.to_owned());
        }
        if matches!(kind, GroupEventKind::Membership(_) | GroupEventKind::Void(_))
            || matches!(post.body, PostBody::Membership { .. } | PostBody::Void { .. })
            || (matches!(kind, GroupEventKind::Settings(_)) && post.log_seq.is_none())
        {
            // Roster changes, undone commits, and empty-snapshot settings wakeups reload members.
            self.mls.admin.members_wanted.insert(group.to_owned());
        }
        if let PostBody::Settings { change, .. } = &post.body {
            if let Some(summary) = self.mls.groups.get_mut(group) {
                if let Some(name) = change.name.as_ref().filter(|n| !n.trim().is_empty()) {
                    summary.name = name.clone();
                }
                if let Some(description) = &change.description {
                    summary.description.clone_from(description);
                }
                if let Some(approval) = change.approval {
                    summary.approval = approval;
                }
                if let Some(avatar) = &change.avatar {
                    summary.avatar = avatar.clone();
                    match avatar.as_ref().map(|a| a.avatar_id.as_str()).filter(|id| !id.is_empty())
                    {
                        Some(new_id) => {
                            if self.mls.avatar_checked_empty.get(group).map(String::as_str)
                                != Some(new_id)
                            {
                                self.mls.avatar_checked_empty.remove(group);
                                if self.mls.avatar_ids.get(group).map(String::as_str)
                                    != Some(new_id)
                                    || !self.mls.avatars.contains_key(group)
                                {
                                    self.mls.avatar_in_flight.remove(group);
                                    self.mls.avatar_wanted.insert(group.to_owned());
                                }
                            }
                        }
                        None => {
                            self.mls.avatar_checked_empty.remove(group);
                            self.mls.avatars.remove(group);
                            self.mls.avatar_ids.remove(group);
                            self.mls.avatar_wanted.remove(group);
                        }
                    }
                }
                changes.mls.insert(group.to_owned());
                changes.mls.insert(String::new());
            }
            if let Some(name) = change.name.as_ref().filter(|n| !n.trim().is_empty())
                && let Some(context) = self.contexts.get_mut(&mls::context_id(group))
            {
                context.title = name.clone();
                changes.contexts.insert(context.id.clone());
            }
        }
        self.mls_admin_on_commit_row(group, post, true, changes);
        if let PostBody::Membership { changes: rows, .. } = &post.body {
            self.mls_membership_effects(group, rows, changes);
        }
        let clock = self.mls.clock;
        if let Some(tl) = self.mls.timelines.get_mut(group) {
            let my = self.mls.my_anchor.clone();
            if let Some(ls) = post.log_seq {
                if tl.loaded && !tl.tail_cut {
                    if ls > tl.last_log_seq + 1 {
                        if tl.gap_in_flight {
                            tl.gap_dirty = true;
                        } else {
                            tl.gap_pending = true;
                        }
                    } else {
                        tl.last_log_seq = tl.last_log_seq.max(ls);
                    }
                    merge_post(tl, post.clone(), my.as_deref(), clock);
                } else {
                    tl.last_log_seq = tl.last_log_seq.max(ls);
                }
            } else {
                merge_post(tl, post.clone(), my.as_deref(), clock);
            }
            trim_window(tl, HistoryDirection::After(0));
            self.mls_reproject(group, changes);
        }
    }

    /// What a membership row does to the roster and to this account's own
    /// standing in the group.
    fn mls_membership_effects(
        &mut self,
        group: &str,
        rows: &[MembershipChange],
        changes: &mut Changes,
    ) {
        let my = self.mls.my_anchor.clone();
        for change in rows {
            let me = change.is_me || my.as_deref().is_some_and(|a| a == change.anchor);
            if let Some(pages) = self.mls.members.get_mut(group) {
                match change.kind {
                    MembershipKind::Left | MembershipKind::Removed | MembershipKind::Banned => {
                        pages.rows.remove(&change.anchor);
                    }
                    MembershipKind::RoleChanged => {
                        if let (Some(row), Some(role)) =
                            (pages.rows.get_mut(&change.anchor), change.role.clone())
                        {
                            row.role = role;
                        }
                    }
                    _ => {}
                }
                changes.mls.insert(group.to_owned());
            }
            if !me {
                continue;
            }
            let reason = match change.kind {
                MembershipKind::Left => Some(ReadOnly::Left),
                MembershipKind::Removed => Some(ReadOnly::Removed),
                MembershipKind::Banned => Some(ReadOnly::Banned),
                _ => None,
            };
            if let Some(reason) = reason {
                self.mls.read_only.insert(group.to_owned(), reason);
                self.mls.groups.remove(group);
                self.mls.mentions.0.lock().remove(group);
                self.mls.info_wanted.remove(group);
                self.mls_admin_forget(group);
                changes.mls.insert(group.to_owned());
                changes.mls.insert(String::new());
            }
        }
    }

    /// Keeps a post state that arrived before the send reply named its post.
    fn mls_buffer_state(&mut self, group: &str, post_id: &str, state: SendState) {
        if self.mls.early_states.len() >= EARLY_STATES
            && let Some(oldest) = self.mls.early_states.keys().next().cloned()
        {
            self.mls.early_states.remove(&oldest);
        }
        self.mls.early_states.insert((group.to_owned(), post_id.to_owned()), state);
    }

    fn mls_post_state(
        &mut self,
        at: Timestamp,
        group: &str,
        post_id: &str,
        state: SendState,
        changes: &mut Changes,
    ) {
        let Some(tl) = self.mls.timelines.get_mut(group) else {
            if let Some(own) = self.mls.parked.get_mut(group) {
                match state {
                    SendState::Sent { .. } => own.retain(|i| i.post_id.as_deref() != Some(post_id)),
                    other => {
                        let mut found = false;
                        for item in own.iter_mut().filter(|i| i.post_id.as_deref() == Some(post_id))
                        {
                            item.send = other;
                            found = true;
                        }
                        if !found {
                            self.mls_buffer_state(group, post_id, other);
                        }
                    }
                }
            } else {
                self.mls_buffer_state(group, post_id, state);
            }
            return;
        };
        let Some(ix) = tl.own.iter().position(|i| i.post_id.as_deref() == Some(post_id)) else {
            // Before the send reply gave the post its id: keep it for then.
            self.mls_buffer_state(group, post_id, state);
            return;
        };
        let clock = self.mls.clock;
        match state {
            SendState::Sent { log_seq } => {
                let item = tl.own.remove(ix);
                // Any other row of the same post goes with it.
                tl.own.retain(|i| i.post_id.as_deref() != Some(post_id));
                if !tl.posted.contains_key(&log_seq)
                    && !tl.posted.values().any(|p| p.post_id == post_id)
                {
                    let my = self.mls.my_anchor.clone();
                    let post = own_as_post(&item, Some(log_seq), my.as_deref());
                    merge_post(tl, post, my.as_deref(), clock);
                }
                tl.last_log_seq = tl.last_log_seq.max(log_seq);
            }
            other => {
                if tl.posted.values().any(|p| p.post_id == post_id) {
                    tl.own.retain(|i| i.post_id.as_deref() != Some(post_id));
                } else {
                    for item in tl.own.iter_mut().filter(|i| i.post_id.as_deref() == Some(post_id))
                    {
                        item.send = other;
                    }
                }
            }
        }
        let _ = at;
        self.mls_reproject(group, changes);
    }

    fn mls_tombstone(
        &mut self,
        group: &str,
        post_id: &str,
        post_log_seq: Option<u64>,
        changes: &mut Changes,
    ) {
        let Some(tl) = self.mls.timelines.get_mut(group) else { return };
        tl.deleting.remove(post_id);
        let key = post_log_seq
            .filter(|ls| tl.posted.contains_key(ls))
            .or_else(|| tl.posted.iter().find(|(_, p)| p.post_id == post_id).map(|(ls, _)| *ls));
        if let Some(ls) = key
            && let Some(post) = tl.posted.get_mut(&ls)
        {
            post.state = PostState::Deleted;
            post.body = PostBody::Opaque;
            post.surface_ref = None;
            post.surface_id = None;
        }
        tl.own.retain(|i| i.post_id.as_deref() != Some(post_id));
        let ctx = mls::context_id(group);
        self.voice_transcripts.remove(&(ctx.clone(), post_id.to_owned()));
        if let Some(ls) = key {
            let mid = MomentId::new(format!("mls:{group}:{ls}"));
            self.scrub_moment_voice_transcript(&ctx, &mid);
        }
        self.mls_reproject(group, changes);
    }

    fn mls_delete_outcome(
        &mut self,
        group: &str,
        post_id: &str,
        result: &DeleteResult,
        changes: &mut Changes,
    ) {
        match result {
            DeleteResult::Started => {
                if let Some(tl) = self.mls.timelines.get_mut(group) {
                    tl.deleting.insert(post_id.to_owned());
                }
                self.mls_reproject(group, changes);
            }
            DeleteResult::Committed { .. } | DeleteResult::Queued | DeleteResult::Delayed => {
                // The local row turns deleted at once.
                self.mls_tombstone(group, post_id, None, changes);
            }
            DeleteResult::Failed { code } => {
                self.mls.delete_failure.insert(post_id.to_owned(), code.clone());
                if let Some(tl) = self.mls.timelines.get_mut(group) {
                    tl.deleting.remove(post_id);
                }
                self.mls_reproject(group, changes);
            }
        }
        changes.mls.insert(group.to_owned());
    }

    fn mls_left(&mut self, group: &str, result: &LeaveResult, changes: &mut Changes) {
        self.mls.leaving.remove(group);
        match result {
            LeaveResult::Committed => {
                self.mls.leave_failure.remove(group);
                self.mls.read_only.insert(group.to_owned(), ReadOnly::Left);
                self.mls.mentions.0.lock().remove(group);
                self.mls_admin_forget(group);
            }
            other => {
                self.mls.leave_failure.insert(group.to_owned(), other.clone());
            }
        }
        changes.mls.insert(group.to_owned());
        changes.mls.insert(String::new());
    }

    fn mls_set_read(
        &mut self,
        group: &str,
        read: u64,
        unread: u32,
        mentions: u32,
        changes: &mut Changes,
    ) {
        self.mls.failures.remove(&(
            crate::intent::methods::MLS_GROUP_MARK_READ.to_owned(),
            Some(group.to_owned()),
        ));
        if let Some(summary) = self.mls.groups.get_mut(group) {
            // The position only moves forward.
            if read >= summary.read_log_seq {
                summary.read_log_seq = read;
                summary.unread = unread;
                summary.unread_mentions = mentions;
                if let Some(context) = self.contexts.get_mut(&mls::context_id(group)) {
                    context.unread = unread;
                    changes.contexts.insert(context.id.clone());
                }
                changes.mls_marked_read.insert(group.to_owned(), read);
                changes.mls.insert(group.to_owned());
                changes.mls.insert(String::new());
            }
        }
    }

    fn mls_unavailable(&mut self, call: &Unavailable<'_>, changes: &mut Changes) {
        let Unavailable { method, group, attempt, local_id } = *call;
        self.mls.unavailable = Some(method.to_owned());
        if let Some(attempt) = attempt {
            self.mls_join_outcome(attempt, &JoinOutcome::Unavailable, changes);
        }
        if let (Some(group), Some(local_id)) = (group, local_id) {
            self.mls_send_outcome(
                group,
                local_id,
                None,
                SendState::NotSent(NotSentReason::Unknown),
                changes,
            );
        }
        match method {
            crate::intent::methods::MLS_GROUP_LIST => {
                self.mls.list.phase = ListPhase::Failed("unavailable".to_owned());
            }
            crate::intent::methods::MLS_GROUP_CREATE => {
                self.mls.create.in_flight = false;
                self.mls.create.seq += 1;
                self.mls.create.outcome = Some(Err("unavailable".to_owned()));
            }
            _ => {
                self.mls.failures.insert(
                    (method.to_owned(), group.map(str::to_owned)),
                    "unavailable".to_owned(),
                );
                if method == crate::intent::methods::MLS_GROUP_MARK_READ
                    && let Some(group) = group
                {
                    changes.mls_mark_read_failed.insert(group.to_owned());
                }
            }
        }
        changes.mls.insert(String::new());
        if let Some(group) = group {
            changes.mls.insert(group.to_owned());
        }
    }

    // ---- join -----------------------------------------------------------

    fn mls_join_outcome(&mut self, attempt: u64, outcome: &JoinOutcome, changes: &mut Changes) {
        let join = &mut self.mls.join;
        join.last_attempt = join.last_attempt.max(attempt);
        if join.in_flight.is_some_and(|a| a <= attempt) {
            join.in_flight = None;
        }
        match outcome {
            JoinOutcome::Pending { request_id, reason, expires_at, group_id } => {
                join.records.insert(
                    request_id.clone(),
                    JoinRecord {
                        request_id: request_id.clone(),
                        reason: reason.clone(),
                        expires_at: *expires_at,
                        group_id: group_id.clone(),
                        attempt,
                    },
                );
            }
            JoinOutcome::Joined { group_id } => {
                join.records.retain(|_, r| r.group_id.as_deref() != Some(group_id));
                self.mls.list_wanted = true;
            }
            JoinOutcome::Refused(JoinRefusal::AlreadyMember { .. }) => {
                self.mls.list_wanted = true;
            }
            _ => {}
        }
        let join = &mut self.mls.join;
        // A late outcome of an older attempt never replaces a newer one.
        if join.last.as_ref().is_none_or(|(a, _)| attempt >= *a) {
            join.last = Some((attempt, outcome.clone()));
        }
        changes.mls.insert(String::new());
    }

    fn mls_join_result(
        &mut self,
        request_id: &str,
        group_id: &str,
        result: &Result<(), JoinRefusal>,
        changes: &mut Changes,
    ) {
        // Applied to the pending request with this id only. An unknown id
        // changes no record; it only asks for a list read.
        self.mls.list_wanted = true;
        let Some(record) = self.mls.join.records.remove(request_id) else {
            changes.mls.insert(String::new());
            return;
        };
        if record.attempt > 0
            && self.mls.join.last.as_ref().is_none_or(|(a, _)| record.attempt >= *a)
        {
            let outcome = match result {
                Ok(()) => JoinOutcome::Joined { group_id: group_id.to_owned() },
                Err(refusal) => JoinOutcome::Refused(refusal.clone()),
            };
            self.mls.join.last = Some((record.attempt, outcome));
        }
        changes.mls.insert(String::new());
    }

    // ---- send -----------------------------------------------------------

    fn mls_send_outcome(
        &mut self,
        group: &str,
        local_id: &str,
        post_id: Option<&str>,
        state: SendState,
        changes: &mut Changes,
    ) {
        let my = self.mls.my_anchor.clone();
        // Refresh group metadata after a settled send (coalescing applies).
        if !matches!(state, SendState::Submitting)
            && self.mls.groups.contains_key(group)
            && !self.mls.read_only.contains_key(group)
        {
            self.mls.info_wanted.insert(group.to_owned());
        }
        // A state that came by event before this reply is the newer one.
        let state = post_id
            .and_then(|id| self.mls.early_states.remove(&(group.to_owned(), id.to_owned())))
            .unwrap_or(state);
        // A transient server rate limit pauses sends until the indicated time.
        if let SendState::NotSent(NotSentReason::RateLimited {
            resets_at: Some(at),
            remaining: 0,
            ..
        }) = state
        {
            self.mls.rate_locks.insert(group.to_owned(), at);
            changes.mls.insert(group.to_owned());
        }
        // The outcome of a send lands even when the timeline was evicted.
        let Some(tl) = self.mls.timelines.get_mut(group) else {
            if let Some(own) = self.mls.parked.get_mut(group)
                && let Some(ix) = own.iter().position(|i| i.local_id == local_id)
            {
                match state {
                    // It comes back through history.
                    SendState::Sent { .. } => {
                        own.remove(ix);
                    }
                    other => {
                        own[ix].post_id = post_id.map(str::to_owned).or(own[ix].post_id.take());
                        own[ix].send = other;
                    }
                }
            }
            return;
        };
        let Some(ix) = tl.own.iter().position(|i| i.local_id == local_id) else {
            // Merged already by an event, or cleared: nothing to apply.
            return;
        };
        let clock = self.mls.clock;
        if let Some(post_id) = post_id {
            tl.own[ix].post_id = Some(post_id.to_owned());
            // The SDK's own unsent row may have arrived while the call ran:
            // one post, one bubble (dedupe by `post_id`).
            tl.own.retain(|i| i.local_id == local_id || i.post_id.as_deref() != Some(post_id));
        }
        let Some(ix) = tl.own.iter().position(|i| i.local_id == local_id) else { return };
        if post_id.is_some_and(|pid| tl.posted.values().any(|p| p.post_id == pid)) {
            tl.own.remove(ix);
            if let SendState::Sent { log_seq } = state {
                tl.last_log_seq = tl.last_log_seq.max(log_seq);
            }
            self.mls_reproject(group, changes);
            return;
        }
        match state {
            SendState::Sent { log_seq } => {
                let item = tl.own.remove(ix);
                if !tl.posted.contains_key(&log_seq) {
                    let post = own_as_post(&item, Some(log_seq), my.as_deref());
                    merge_post(tl, post, my.as_deref(), clock);
                }
                tl.last_log_seq = tl.last_log_seq.max(log_seq);
            }
            other => tl.own[ix].send = other,
        }
        self.mls_reproject(group, changes);
    }

    // ---- projection -----------------------------------------------------

    /// Brings the moments of a group's context in line with its timeline.
    pub(super) fn mls_reproject(&mut self, group: &str, changes: &mut Changes) {
        changes.mls.insert(group.to_owned());
        let context = mls::context_id(group);
        if !self.contexts.contains_key(&context) {
            // A read-only chat whose context was dropped has nothing to show.
            return;
        }
        let Some(tl) = self.mls.timelines.get(group) else { return };
        let me = crate::selectors::self_participant(self)
            .unwrap_or_else(|| ParticipantId::new(format!("{}me", mls::PARTICIPANT_PREFIX)));
        let wanted = self.mls_project(group, tl, &context, &me);
        // Participants of the authors.
        let mut people: BTreeMap<ParticipantId, (String, bool)> = BTreeMap::new();
        for post in tl.posted.values() {
            if let Some(author) = actor(post).filter(|_| post.author.is_some()) {
                if author.is_me {
                    continue;
                }
                let id = participant_of(group, &author.anchor);
                let ai = author.ai_flag
                    || self.mls.ai_true.contains(&(group.to_owned(), author.anchor.clone()));
                people.insert(id, (author.display.clone().unwrap_or_default(), ai));
            }
        }
        for (id, (display, ai)) in people {
            let next = mls_participant(id.clone(), &display, ai);
            if self.participants.get(&id) != Some(&next) {
                self.participants.insert(id.clone(), next);
                changes.participants.insert(id);
            }
        }
        let had = self.mls.projected.remove(group).unwrap_or_default();
        let wanted_by_id: BTreeMap<&MomentId, &Moment> =
            wanted.iter().map(|m| (&m.id, m)).collect();
        let can_update_in_place = |old: &Moment, next: &Moment, exists: bool| -> bool {
            let same_surface = match (&old.kind, &next.kind) {
                (MomentKind::AgentSurface(a), MomentKind::AgentSurface(b)) => {
                    a.surface_id == b.surface_id
                }
                _ => true,
            };
            std::mem::discriminant(&old.kind) == std::mem::discriminant(&next.kind)
                && same_surface
                && old.lifecycle == next.lifecycle
                && old.order == next.order
                && exists
        };
        // Remove dropped or replaced moments first so surface references moving
        // between log positions are forgotten before the new owner is added.
        for (id, old) in &had {
            let exists = self.moments.contains_key(id);
            match wanted_by_id.get(id) {
                Some(next) if old == *next || can_update_in_place(old, next, exists) => {}
                _ => self.remove_projected(id, changes),
            }
        }
        let mut now: BTreeMap<MomentId, Moment> = BTreeMap::new();
        let at = self.mls.clock;
        for moment in wanted {
            let exists = self.moments.contains_key(&moment.id);
            match had.get(&moment.id) {
                Some(old) if old == &moment => {}
                Some(old) if can_update_in_place(old, &moment, exists) => {
                    let id = moment.id.clone();
                    let kind = moment.kind.clone();
                    let _ = self.update_moment(at, &id, None, Some(&kind), changes);
                    if let Some(stored) = self.moments.get_mut(&id) {
                        stored.at = moment.at;
                    }
                }
                Some(_) | None => {
                    // A moment that exists under this id (a stale one) is replaced.
                    self.remove_projected(&moment.id, changes);
                    let _ = self.add_moment(at, &moment, changes);
                }
            }
            now.insert(moment.id.clone(), moment);
        }
        self.mls.projected.insert(group.to_owned(), now);
    }

    fn mls_project(
        &self,
        group: &str,
        tl: &MlsTimeline,
        context: &ContextId,
        me: &ParticipantId,
    ) -> Vec<Moment> {
        let my = self.mls.my_anchor.as_deref();
        let mut out: Vec<Moment> = Vec::new();
        let mut last_at = self.mls.clock;
        let id_of = |ls: u64| MomentId::new(format!("mls:{group}:{ls}"));
        let by_post: BTreeMap<&str, MomentId> = tl
            .posted
            .iter()
            .map(|(ls, p)| (p.post_id.as_str(), id_of(*ls)))
            .chain(tl.own.iter().filter_map(|i| {
                i.post_id.as_deref().map(|p| (p, MomentId::new(format!("mls:{group}:p:{p}"))))
            }))
            .collect();
        let reply = |target: &Option<String>| {
            target
                .as_deref()
                .and_then(|t| by_post.get(t))
                .map(|id| ReplyRef { message_id: id.clone() })
        };
        let make =
            |id: MomentId, origin: ParticipantId, at: Timestamp, kind, lifecycle, order| Moment {
                id,
                context_id: context.clone(),
                origin,
                at,
                kind,
                lifecycle,
                order,
                journal: None,
            };
        if tl.floor_log_seq.is_some() && !tl.more_older && tl.loaded {
            out.push(make(
                MomentId::new(format!("mls:{group}:floor")),
                service_participant(),
                Timestamp(0),
                MomentKind::MlsService(MlsServiceLine::Floor),
                Lifecycle::Done,
                Some(OrderKey { hlc: 0, author: String::new(), device_sequence: 0 }),
            ));
        }
        let mut lines: Vec<Line> = Vec::new();
        let head = self.mls_head_commit(group);
        let voided = self.mls_voided(group);
        // A deterministic surface_ref belongs to the newest live card post that
        // references it so `Store::surface_ids` stays unique when a card updates.
        let mut latest_card_by_surface: BTreeMap<&str, u64> = BTreeMap::new();
        for (ls, post) in &tl.posted {
            if post.state != PostState::Deleted
                && post.kind == PostKind::Card
                && let Some(surface_ref) =
                    post.surface_ref.as_deref().filter(|s| !s.trim().is_empty())
            {
                latest_card_by_surface.insert(surface_ref, *ls);
            }
        }
        for (ls, post) in &tl.posted {
            let at = post.appended_at.filter(|ts| ts.0 > 0).unwrap_or(last_at);
            last_at = at;
            let id = id_of(*ls);
            if post.state == PostState::Deleted {
                lines.push(Line::Single(MlsServiceLine::Deleted, id.as_str().to_owned(), *ls));
                continue;
            }
            match (&post.kind, &post.body) {
                (PostKind::Text, PostBody::Text(text)) => {
                    let (origin, mine) = match &post.author {
                        Some(a) if a.is_me || my == Some(a.anchor.as_str()) => (me.clone(), true),
                        Some(a) => (participant_of(group, &a.anchor), false),
                        None => (service_participant(), false),
                    };
                    let _ = mine;
                    let reactions = post
                        .reactions
                        .iter()
                        .map(|r| ReactionCount {
                            token: r.token.clone(),
                            count: r.count,
                            mine: r.mine,
                        })
                        .collect();
                    let ui_revision = if post.edited_at.is_some() || post.revision > 1 {
                        u64::from(post.revision.saturating_sub(1).max(1))
                    } else {
                        0
                    };
                    out.push(make(
                        id,
                        origin,
                        at,
                        MomentKind::Message(MessagePayload {
                            text: text.clone(),
                            receipt: Receipt::Sent,
                            reply_to: reply(&post.reply_to),
                            revision: ui_revision,
                            reactions,
                            ..Default::default()
                        }),
                        Lifecycle::Done,
                        Some(key_posted(*ls)),
                    ));
                }
                (PostKind::Card, _) => {
                    let origin = match &post.author {
                        Some(a) if a.is_me || my == Some(a.anchor.as_str()) => me.clone(),
                        Some(a) => participant_of(group, &a.anchor),
                        None => service_participant(),
                    };
                    if let Some(surface_ref) =
                        post.surface_ref.as_deref().filter(|s| !s.trim().is_empty())
                        && latest_card_by_surface.get(surface_ref) == Some(ls)
                    {
                        let reactions = post
                            .reactions
                            .iter()
                            .map(|r| ReactionCount {
                                token: r.token.clone(),
                                count: r.count,
                                mine: r.mine,
                            })
                            .collect();
                        out.push(make(
                            id,
                            origin,
                            at,
                            MomentKind::AgentSurface(AgentSurfacePayload {
                                surface_id: SurfaceId::new(surface_ref),
                                fallback_text: String::new(),
                                actions: Vec::new(),
                                reply_to: reply(&post.reply_to),
                                reactions,
                            }),
                            Lifecycle::Done,
                            Some(key_posted(*ls)),
                        ));
                    } else {
                        out.push(make(
                            id,
                            origin,
                            at,
                            MomentKind::Fallback(FallbackPayload {
                                reason: "mls.opaque".to_owned(),
                                text: String::new(),
                                unsupported: None,
                            }),
                            Lifecycle::Done,
                            Some(key_posted(*ls)),
                        ));
                    }
                }
                (PostKind::Attachment, PostBody::Attachment { text, attachments })
                    if !attachments.is_empty() =>
                {
                    let origin = match &post.author {
                        Some(a) if a.is_me || my == Some(a.anchor.as_str()) => me.clone(),
                        Some(a) => participant_of(group, &a.anchor),
                        None => service_participant(),
                    };
                    let voice_item =
                        attachments.iter().enumerate().find(|(_, item)| item.voice_note);
                    let voice_note = voice_item.map(|(index, item)| {
                        let duration_ms = item
                            .duration_ms
                            .or_else(|| {
                                item.duration_text
                                    .as_deref()
                                    .and_then(crate::model::parse_duration_text_ms)
                            })
                            .unwrap_or(0);
                        Box::new(crate::model::VoiceNoteView {
                            object_id: mls::attachment_object_id(group, &post.post_id, index),
                            mime_type: item.mime.to_ascii_lowercase(),
                            size: item.size,
                            duration_ms,
                            duration_text: item.duration_text.clone(),
                            waveform: crate::model::normalize_waveform_bars(&item.waveform),
                        })
                    });
                    let voice_played = voice_item.is_some_and(|(_, item)| item.voice_played)
                        || self.voice_played.contains(&id);
                    let group_ctx = mls::context_id(group);
                    let voice_transcript = voice_item
                        .and_then(|(_, item)| item.voice_transcript.clone())
                        .or_else(|| {
                            self.voice_transcripts
                                .get(&(group_ctx.clone(), post.post_id.clone()))
                                .cloned()
                        })
                        .or_else(|| {
                            self.voice_transcripts
                                .get(&(group_ctx, id.as_str().to_owned()))
                                .cloned()
                        });
                    let media = if voice_note.is_some() && attachments.len() == 1 {
                        Vec::new()
                    } else {
                        attachments
                            .iter()
                            .enumerate()
                            .map(|(index, item)| crate::model::MediaView {
                                object_id: mls::attachment_object_id(group, &post.post_id, index),
                                name: item.name.clone(),
                                mime: item.mime.to_ascii_lowercase(),
                                size: item.size,
                                state: if item.state == "expired" {
                                    crate::model::MediaState::Unavailable
                                } else {
                                    crate::model::MediaState::Available
                                },
                                thumbnail: item.thumbnail.clone(),
                                facts: crate::model::MediaFacts::default(),
                            })
                            .collect()
                    };
                    let reactions = post
                        .reactions
                        .iter()
                        .map(|r| ReactionCount {
                            token: r.token.clone(),
                            count: r.count,
                            mine: r.mine,
                        })
                        .collect();
                    let ui_revision = if post.edited_at.is_some() || post.revision > 1 {
                        u64::from(post.revision.saturating_sub(1).max(1))
                    } else {
                        0
                    };
                    out.push(make(
                        id,
                        origin,
                        at,
                        MomentKind::Message(MessagePayload {
                            text: text.clone(),
                            receipt: Receipt::Sent,
                            reply_to: reply(&post.reply_to),
                            media,
                            voice_note,
                            voice_played,
                            voice_transcript: voice_transcript.map(Box::new),
                            revision: ui_revision,
                            reactions,
                            ..Default::default()
                        }),
                        Lifecycle::Done,
                        Some(key_posted(*ls)),
                    ));
                }
                (PostKind::Attachment, _) => {
                    let origin = match &post.author {
                        Some(a) if a.is_me || my == Some(a.anchor.as_str()) => me.clone(),
                        Some(a) => participant_of(group, &a.anchor),
                        None => service_participant(),
                    };
                    out.push(make(
                        id,
                        origin,
                        at,
                        MomentKind::Fallback(FallbackPayload {
                            reason: "mls.opaque".to_owned(),
                            text: String::new(),
                            unsupported: None,
                        }),
                        Lifecycle::Done,
                        Some(key_posted(*ls)),
                    ));
                }
                (_, PostBody::Membership { changes: rows, by }) => {
                    // A row that is the head commit or was undone stands alone,
                    // so its mark and its entry belong to it only.
                    let alone = head == Some(*ls) || voided.contains(ls);
                    Self::mls_membership_lines(
                        &mut lines,
                        CommitRow { ls: *ls, id: id.as_str(), alone },
                        rows,
                        by.as_ref(),
                        my,
                    );
                }
                (_, PostBody::Settings { change, by }) => {
                    let by_name = by.as_ref().map(name_of);
                    let mut any = false;
                    if let Some(name) = &change.name {
                        any = true;
                        lines.push(Line::Single(
                            MlsServiceLine::Renamed { by: by_name.clone(), name: name.clone() },
                            format!("{}:n", id.as_str()),
                            *ls,
                        ));
                    }
                    if let Some(on) = change.approval {
                        any = true;
                        lines.push(Line::Single(
                            MlsServiceLine::Approval { by: by_name.clone(), on },
                            format!("{}:a", id.as_str()),
                            *ls,
                        ));
                    }
                    if !any {
                        lines.push(Line::Single(
                            MlsServiceLine::Updated,
                            id.as_str().to_owned(),
                            *ls,
                        ));
                    }
                }
                (_, PostBody::Void { by, .. }) => {
                    lines.push(Line::Single(
                        MlsServiceLine::Void { by: by.as_ref().map(name_of) },
                        id.as_str().to_owned(),
                        *ls,
                    ));
                }
                _ => {
                    lines.push(Line::Single(MlsServiceLine::Updated, id.as_str().to_owned(), *ls));
                }
            }
        }
        // The placeholder of messages this device could not read.
        for code in self.mls_warnings(group) {
            if let WarningCode::Undecryptable { count, from_log_seq: Some(from) } = code {
                lines.push(Line::Single(
                    MlsServiceLine::Undecryptable { count: *count },
                    format!("mls:{group}:undecryptable"),
                    *from,
                ));
            }
        }
        let at_for_line = |ls: u64| {
            tl.posted
                .get(&ls)
                .and_then(|p| p.appended_at)
                .filter(|ts| ts.0 > 0)
                .unwrap_or(self.mls.clock)
        };
        for line in lines {
            let (service, id, ls) = match line {
                Line::Joined(who, ls) => {
                    (MlsServiceLine::Joined { who }, format!("mls:{group}:{ls}"), ls)
                }
                Line::Left(who, ls) => {
                    (MlsServiceLine::Left { who }, format!("mls:{group}:{ls}"), ls)
                }
                Line::Single(service, id, ls) => (service, id, ls),
            };
            // A commit row that was undone, or that may be undone now, carries
            // the mark or the entry.
            let is_commit = tl.posted.get(&ls).is_some_and(|p| {
                matches!(
                    p.body,
                    PostBody::Membership { .. } | PostBody::Settings { .. } | PostBody::Void { .. }
                )
            }) && !matches!(service, MlsServiceLine::Undecryptable { .. });
            let service = if is_commit {
                let undo = self.mls_undo_offer(group, head, ls);
                let undone = voided.contains(&ls);
                if undone || undo != UndoOffer::No {
                    MlsServiceLine::Commit { line: Box::new(service), voided: undone, undo }
                } else {
                    service
                }
            } else {
                service
            };
            out.push(make(
                MomentId::new(id),
                service_participant(),
                at_for_line(ls),
                MomentKind::MlsService(service),
                Lifecycle::Done,
                Some(key_posted(ls)),
            ));
        }
        for item in &tl.own {
            let (receipt, lifecycle) = match item.send {
                SendState::Submitting => (Receipt::Sending, Lifecycle::Pending),
                SendState::Sent { .. } => (Receipt::Sent, Lifecycle::Done),
                SendState::Queued(reason) => (Receipt::Queued { reason }, Lifecycle::Pending),
                SendState::Delayed { send_after } => {
                    (Receipt::Delayed { send_after }, Lifecycle::Pending)
                }
                SendState::NotSent(reason) => (Receipt::NotSent { reason }, Lifecycle::Failed),
            };
            let id = match &item.post_id {
                Some(p) => format!("mls:{group}:p:{p}"),
                None => format!("mls:{group}:l:{}", item.local_id),
            };
            let item_at = if item.at.0 > 0 { item.at } else { last_at };
            out.push(make(
                MomentId::new(id),
                me.clone(),
                item_at,
                MomentKind::Message(MessagePayload {
                    text: item.text.clone(),
                    receipt,
                    reply_to: reply(&item.reply_to),
                    ..Default::default()
                }),
                lifecycle,
                Some(key_own(item.order)),
            ));
        }
        out
    }

    fn mls_membership_lines(
        lines: &mut Vec<Line>,
        row: CommitRow<'_>,
        rows: &[MembershipChange],
        by: Option<&Author>,
        my: Option<&str>,
    ) {
        let CommitRow { ls, id, alone } = row;
        let shown: Vec<&MembershipChange> = rows
            .iter()
            .filter(|c| {
                !matches!(c.kind, MembershipKind::DeviceAdded | MembershipKind::DeviceRemoved)
            })
            .collect();
        if shown.is_empty() {
            return;
        }
        let by_name = by.map(name_of);
        let joined: Vec<MlsName> = shown
            .iter()
            .filter(|c| c.kind == MembershipKind::Joined)
            .map(|c| change_name(c, my))
            .collect();
        let left: Vec<MlsName> = shown
            .iter()
            .filter(|c| c.kind == MembershipKind::Left)
            .map(|c| change_name(c, my))
            .collect();
        let only_joined = joined.len() == shown.len();
        let only_left = left.len() == shown.len();
        if alone && (only_joined || only_left) {
            let service = if only_joined {
                MlsServiceLine::Joined { who: joined.into_iter().take(mls::MAX_NAMES).collect() }
            } else {
                MlsServiceLine::Left { who: left.into_iter().take(mls::MAX_NAMES).collect() }
            };
            lines.push(Line::Single(service, id.to_owned(), ls));
            return;
        }
        if only_joined {
            if let Some(Line::Joined(names, _)) = lines.last_mut() {
                let room = mls::MAX_NAMES.saturating_sub(names.len());
                names.extend(joined.into_iter().take(room));
            } else {
                lines.push(Line::Joined(joined.into_iter().take(mls::MAX_NAMES).collect(), ls));
            }
            return;
        }
        if only_left {
            if let Some(Line::Left(names, _)) = lines.last_mut() {
                let room = mls::MAX_NAMES.saturating_sub(names.len());
                names.extend(left.into_iter().take(room));
            } else {
                lines.push(Line::Left(left.into_iter().take(mls::MAX_NAMES).collect(), ls));
            }
            return;
        }
        if !joined.is_empty() {
            lines.push(Line::Single(
                MlsServiceLine::Joined { who: joined.into_iter().take(mls::MAX_NAMES).collect() },
                format!("{id}:j"),
                ls,
            ));
        }
        if !left.is_empty() {
            lines.push(Line::Single(
                MlsServiceLine::Left { who: left.into_iter().take(mls::MAX_NAMES).collect() },
                format!("{id}:l"),
                ls,
            ));
        }
        for (ix, change) in shown.iter().enumerate() {
            let target = change_name(change, my);
            let service = match &change.kind {
                MembershipKind::Removed => MlsServiceLine::Removed { by: by_name.clone(), target },
                MembershipKind::Banned => MlsServiceLine::Banned { by: by_name.clone(), target },
                MembershipKind::RoleChanged => match &change.role {
                    Some(MlsRole::Admin) => {
                        MlsServiceLine::RoleChanged { by: by_name.clone(), target, admin: true }
                    }
                    Some(MlsRole::Member) => {
                        MlsServiceLine::RoleChanged { by: by_name.clone(), target, admin: false }
                    }
                    _ => MlsServiceLine::Updated,
                },
                MembershipKind::Unknown(_) => MlsServiceLine::Updated,
                _ => continue,
            };
            lines.push(Line::Single(service, format!("{id}:{ix}"), ls));
        }
    }
}

fn summary_activity(post: &Post, at: Timestamp) -> Option<Timestamp> {
    post.appended_at.filter(|ts| ts.0 > 0).or_else(|| (at.0 > 0).then_some(at))
}

fn placeholder_summary(
    group: &str,
    name: &str,
    description: &str,
    approval: bool,
    at: Timestamp,
) -> MlsGroupSummary {
    MlsGroupSummary {
        group_id: group.to_owned(),
        name: name.to_owned(),
        description: description.to_owned(),
        tier: 1000,
        members: 1,
        leaves: 0,
        agents: 0,
        approval,
        my_role: MlsRole::Owner,
        host_node: String::new(),
        push: mls::PushSetting::MentionsReplies,
        catch_up: None,
        privacy_delay: mls::PrivacyDelay::None,
        quota_post: None,
        quota_commit: None,
        last_log_seq: 0,
        warnings: Vec::new(),
        last_activity_at: (at.0 > 0).then_some(at),
        unread: 0,
        unread_mentions: 0,
        read_log_seq: 0,
        last_post: None,
        dissolved: false,
        dissolved_at_log_seq: None,
        owner: None,
        closer_unverified: false,
        avatar: None,
        pending_requests: None,
        head_commit_log_seq: None,
        roster_ready: true,
        readiness: None,
        archived: false,
        hidden: false,
        pinned: false,
        pin_order: None,
    }
}

/// Builds the post an own item becomes once it has a log position.
fn own_as_post(item: &OwnItem, log_seq: Option<u64>, my: Option<&str>) -> Post {
    Post {
        log_seq,
        post_id: item.post_id.clone().unwrap_or_else(|| item.local_id.clone()),
        author: Some(Author {
            anchor: my.unwrap_or_default().to_owned(),
            display: None,
            ai_flag: false,
            is_me: true,
        }),
        appended_at: Some(item.at),
        kind: PostKind::Text,
        body: PostBody::Text(item.text.clone()),
        reply_to: item.reply_to.clone(),
        mentions: item.mentions.clone(),
        state: PostState::Sent,
        send: None,
        revision: 1,
        edited_at: None,
        reactions: Vec::new(),
        surface_ref: None,
        surface_id: None,
    }
}

/// Applies a reaction add/remove idempotently so overlapping `MlsReactOutcome`
/// and `GroupEventKind::Reaction` or history snapshots never double-count or
/// underflow a post's reactions.
fn apply_mls_reaction(
    post: &mut Post,
    token: &str,
    remove: bool,
    by: Option<&mls::OpaqueId>,
    is_me: bool,
) {
    if remove {
        if let Some(existing) = post.reactions.iter_mut().find(|r| r.token == token) {
            let mut changed = false;
            if let Some(actor) = by {
                if existing.by.contains(actor) {
                    existing.by.retain(|a| a != actor);
                    changed = true;
                } else if existing.by.is_empty() && !is_me {
                    changed = true;
                }
            }
            if is_me && existing.mine {
                existing.mine = false;
                changed = true;
            }
            if by.is_none() && !is_me {
                changed = true;
            }
            if changed {
                existing.count = existing.count.saturating_sub(1);
            }
        }
        post.reactions.retain(|r| r.count > 0);
    } else if let Some(existing) = post.reactions.iter_mut().find(|r| r.token == token) {
        let already = (is_me && existing.mine) || by.is_some_and(|a| existing.by.contains(a));
        if let Some(actor) = by
            && !existing.by.contains(actor)
        {
            existing.by.push(actor.clone());
        }
        if is_me {
            existing.mine = true;
        }
        if !already {
            existing.count = existing.count.saturating_add(1);
        }
    } else {
        post.reactions.push(mls::MlsReaction {
            token: token.to_owned(),
            count: 1,
            mine: is_me,
            by: by.cloned().into_iter().collect(),
        });
    }
}

/// Merges a post into a timeline: by log position when it has one (a
/// deleted slot stays deleted), else as an own post by `post_id`.
fn merge_post(tl: &mut MlsTimeline, post: Post, my: Option<&str>, clock: Timestamp) {
    if let Some(ls) = post.log_seq {
        // An own item for this post (by id, or the single submitting item
        // with the same text) is the same post.
        let is_mine =
            post.author.as_ref().is_some_and(|a| a.is_me || my == Some(a.anchor.as_str()));
        if let Some(ix) =
            tl.own.iter().position(|i| i.post_id.as_deref() == Some(post.post_id.as_str()))
        {
            tl.own.remove(ix);
        } else if is_mine && let PostBody::Text(text) = &post.body {
            let candidates: Vec<usize> = tl
                .own
                .iter()
                .enumerate()
                .filter(|(_, i)| {
                    i.post_id.is_none() && i.send == SendState::Submitting && &i.text == text
                })
                .map(|(ix, _)| ix)
                .collect();
            if candidates.len() == 1 {
                tl.own.remove(candidates[0]);
            }
        }
        match tl.posted.get_mut(&ls) {
            Some(existing) if existing.state == PostState::Deleted => {}
            Some(existing) => {
                let mut post = post;
                let keep_deleted = post.state == PostState::Deleted;
                if !keep_deleted
                    && let (
                        PostBody::Attachment { attachments: old_atts, .. },
                        PostBody::Attachment { attachments: new_atts, .. },
                    ) = (&existing.body, &mut post.body)
                {
                    for (old_att, new_att) in old_atts.iter().zip(new_atts.iter_mut()) {
                        if new_att.voice_transcript.is_none() {
                            new_att.voice_transcript = old_att.voice_transcript.clone();
                        }
                    }
                }
                *existing = post;
                if keep_deleted {
                    existing.body = PostBody::Opaque;
                    existing.surface_ref = None;
                    existing.surface_id = None;
                }
            }
            None => {
                let mut post = post;
                if post.state == PostState::Deleted {
                    post.body = PostBody::Opaque;
                    post.surface_ref = None;
                    post.surface_id = None;
                }
                tl.posted.insert(ls, post);
            }
        }
        return;
    }
    // An own post that is not in the log (history: `state: pending`).
    let send = post.send.unwrap_or(SendState::Queued(QueueReason::Unknown));
    if let Some(item) =
        tl.own.iter_mut().find(|i| i.post_id.as_deref() == Some(post.post_id.as_str()))
    {
        item.send = send;
        return;
    }
    if tl.posted.values().any(|p| p.post_id == post.post_id) {
        return;
    }
    let PostBody::Text(text) = &post.body else { return };
    let order = tl.next_order;
    tl.next_order += 1;
    tl.own.push(OwnItem {
        local_id: format!("p-{}", post.post_id),
        post_id: Some(post.post_id.clone()),
        text: text.clone(),
        reply_to: post.reply_to.clone(),
        mentions: post.mentions.clone(),
        send,
        at: post.appended_at.filter(|ts| ts.0 > 0).unwrap_or(clock),
        order,
    });
}

/// Drops rows from the end that was not scrolled to, keeping the window.
fn trim_window(tl: &mut MlsTimeline, direction: HistoryDirection) {
    while tl.posted.len() > mls::WINDOW {
        match direction {
            HistoryDirection::Before(_) => {
                // Scrolling up: the newest rows go.
                if tl.posted.pop_last().is_some() {
                    tl.tail_cut = true;
                }
            }
            _ => {
                if tl.posted.pop_first().is_some() {
                    tl.more_older = true;
                }
            }
        }
    }
}
