// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The conversation field's row list: presentation snapshots of the shown
//! context's moments, in timeline order, with local-day headers.
//!
//! A change set that only adds or changes moments of the shown context is
//! patched in place: changed rows are rebuilt and rows after the last one
//! are appended, so a new message costs one row, not the whole context.
//! Anything else (a reset, a removed or out-of-order moment, a change to
//! what rows reference) rebuilds the list from the store's timeline index.

use std::collections::HashMap;
use std::rc::Rc;

use ramflux_desktop_core::{ContextId, Moment, MomentId, MomentKind, Store, Timestamp, selectors};

use crate::app::{ChangeSet, StoreHandle};
use crate::i18n;
use crate::moments::{AuditIndex, MomentRow};

/// How the virtual list must follow a row update.
#[derive(Debug, Default, PartialEq, Eq)]
pub enum RowUpdate {
    /// Nothing changed.
    #[default]
    None,
    /// The whole list was replaced.
    Reset,
    /// Rows at these indexes changed and `appended` rows were added at the end.
    Patched {
        /// Changed row indexes.
        changed: Vec<usize>,
        /// Rows added at the end.
        appended: usize,
    },
}

/// The rows of one context plus the lookups that keep updates local.
#[derive(Default)]
pub struct Rows {
    rows: Rc<Vec<MomentRow>>,
    index: HashMap<MomentId, usize>,
    stateful: Vec<usize>,
}

/// Rows that need retained view state (surface inputs, conflict compare).
fn is_stateful(row: &MomentRow) -> bool {
    matches!(row.moment.kind, MomentKind::AgentSurface(_) | MomentKind::Conflict(_))
}

impl Rows {
    /// The rows, shareable with the row renderer.
    pub fn shared(&self) -> Rc<Vec<MomentRow>> {
        Rc::clone(&self.rows)
    }

    /// The rows.
    pub fn as_slice(&self) -> &[MomentRow] {
        &self.rows
    }

    /// Index of a moment's row.
    pub fn position(&self, id: &MomentId) -> Option<usize> {
        self.index.get(id).copied()
    }

    /// Rows that need retained view state.
    pub fn stateful(&self) -> impl Iterator<Item = &MomentRow> {
        self.stateful.iter().filter_map(|ix| self.rows.get(*ix))
    }

    /// Drops every row.
    pub fn clear(&mut self) -> RowUpdate {
        *self = Self::default();
        RowUpdate::Reset
    }

    /// Brings the rows of `context` up to date with `changes` (a full
    /// rebuild when `changes` is `None` or cannot be patched).
    pub fn sync(
        &mut self,
        handle: &StoreHandle,
        context: &ContextId,
        changes: Option<&ChangeSet>,
    ) -> RowUpdate {
        let now = handle.session().map(|s| s.now()).unwrap_or_default();
        self.sync_store(handle.store(), now, context, changes)
    }

    fn sync_store(
        &mut self,
        store: &Store,
        now: Timestamp,
        context: &ContextId,
        changes: Option<&ChangeSet>,
    ) -> RowUpdate {
        if let Some(changes) = changes.filter(|c| !c.touches_row_refs(store, context))
            && let Some(update) = self.patch_store(store, now, context, changes)
        {
            return update;
        }
        self.rebuild_store(store, now, context);
        RowUpdate::Reset
    }

    fn rebuild_store(&mut self, store: &Store, now: Timestamp, context: &ContextId) {
        let me = selectors::self_participant(store);
        let audit = AuditIndex::new(store);
        let mut rows = Vec::with_capacity(store.context_moment_count(context));
        let mut last_day = None;
        for moment in store.context_moments(context) {
            rows.push(day_row(store, moment, me.as_ref(), &audit, now, &mut last_day));
        }
        rows = coalesce_mls_settings_events(rows);
        self.index = rows.iter().enumerate().map(|(ix, r)| (r.moment.id.clone(), ix)).collect();
        self.stateful =
            rows.iter().enumerate().filter(|(_, r)| is_stateful(r)).map(|(ix, _)| ix).collect();
        self.rows = Rc::new(rows);
    }

    /// Patches changed and appended rows; `None` when the change cannot be
    /// expressed that way.
    fn patch_store(
        &mut self,
        store: &Store,
        now: Timestamp,
        context: &ContextId,
        changes: &ChangeSet,
    ) -> Option<RowUpdate> {
        let mut changed = Vec::new();
        let mut added: Vec<&Moment> = Vec::new();
        for id in changes.moments() {
            match store.moment(id) {
                // A removed row shifts every index after it: rebuild.
                None if self.index.contains_key(id) => return None,
                None => {}
                Some(moment) if &moment.context_id != context => {}
                Some(moment) => match self.index.get(id) {
                    Some(ix) => changed.push((*ix, moment)),
                    None => added.push(moment),
                },
            }
        }
        self.add_surface_dependents(store, context, changes, &mut changed);
        // Quoted text is live content: editing/deleting its target must rebuild
        // the dependent row before an old excerpt can be painted again.
        for (ix, row) in self.rows.iter().enumerate() {
            let reply_target = match &row.moment.kind {
                MomentKind::Message(p) => p.reply_to.as_ref(),
                MomentKind::AgentSurface(p) => p.reply_to.as_ref(),
                _ => None,
            };
            if reply_target.is_some_and(|reply| changes.moments().any(|id| id == &reply.message_id))
                && !changed.iter().any(|(at, _)| *at == ix)
                && let Some(moment) = store.moment(&row.moment.id)
            {
                changed.push((ix, moment));
            }
        }
        if changes.is_clock_moved() {
            for (ix, row) in self.rows.iter().enumerate() {
                if matches!(&row.moment.kind, MomentKind::Message(p) if matches!(p.receipt, ramflux_desktop_core::Receipt::WaitingForNode { .. }))
                    && !changed.iter().any(|(at, _)| *at == ix)
                    && let Some(moment) = store.moment(&row.moment.id)
                {
                    changed.push((ix, moment));
                }
            }
        }
        if changed.iter().any(|(_, moment)| is_mls_settings_event(&moment.kind))
            || added.iter().any(|moment| is_mls_settings_event(&moment.kind))
        {
            return None;
        }
        if changed
            .iter()
            .any(|(ix, moment)| moment_day(self.rows[*ix].moment.at) != moment_day(moment.at))
        {
            return None;
        }
        added.sort_by(|a, b| a.stream_cmp(b));
        if let (Some(first), Some(last)) = (added.first(), self.rows.last())
            && first.stream_cmp(&last.moment).is_lt()
        {
            return None;
        }
        if changed.is_empty() && added.is_empty() {
            return Some(RowUpdate::None);
        }
        let me = selectors::self_participant(store);
        let audit = AuditIndex::new(store);
        let rows = Rc::make_mut(&mut self.rows);
        let mut touched = Vec::new();
        for (ix, moment) in changed {
            let mut row = MomentRow::build_with(store, moment, me.as_ref(), &audit);
            countdown(&mut row, now);
            mls_lock(store, &mut row, now);
            row.day_header = rows[ix].day_header.clone();
            if row != rows[ix] {
                rows[ix] = row;
                touched.push(ix);
            }
        }
        let mut last_day = rows.iter().rev().find_map(|r| moment_day(r.moment.at));
        let appended = added.len();
        for moment in added {
            let row = day_row(store, moment, me.as_ref(), &audit, now, &mut last_day);
            let ix = rows.len();
            self.index.insert(row.moment.id.clone(), ix);
            if is_stateful(&row) {
                self.stateful.push(ix);
            }
            rows.push(row);
        }
        touched.sort_unstable();
        Some(RowUpdate::Patched { changed: touched, appended })
    }
}

impl Rows {
    /// Adds the task cards that point at a surface moment changed in this
    /// batch to `changed`. A card carries "Show result" and the decision
    /// pointer only once the surface moment exists, and the surface can be
    /// projected after the task change, so the card is rebuilt then. Surfaces
    /// update often, so only the dependent task rows are rebuilt, not the
    /// whole list.
    fn add_surface_dependents<'a>(
        &self,
        store: &'a Store,
        context: &ContextId,
        changes: &ChangeSet,
        changed: &mut Vec<(usize, &'a Moment)>,
    ) {
        let surfaces: Vec<&MomentId> = changes
            .moments()
            .filter(|id| {
                store.moment(id).is_some_and(|m| {
                    &m.context_id == context && matches!(m.kind, MomentKind::AgentSurface(_))
                })
            })
            .collect();
        if surfaces.is_empty() {
            return;
        }
        for (ix, row) in self.rows.iter().enumerate() {
            if !matches!(row.moment.kind, MomentKind::TaskProgress(_))
                || changed.iter().any(|(at, _)| *at == ix)
            {
                continue;
            }
            let Some(moment) = store.moment(&row.moment.id) else { continue };
            let MomentKind::TaskProgress(p) = &moment.kind else { continue };
            let result = store
                .task(&p.task_id)
                .and_then(|t| t.result_ref.as_ref())
                .and_then(|s| store.surface_moment(s));
            let decision = selectors::task_decision_surface(store, moment);
            if [result, decision].into_iter().flatten().any(|id| surfaces.contains(&id)) {
                changed.push((ix, moment));
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum MlsSettingsDimension {
    Renamed,
    Approval,
    Updated,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MlsSettingsSignature {
    dimension: MlsSettingsDimension,
    actor: Option<(bool, Option<String>)>,
    value: String,
}

fn is_mls_settings_event(kind: &MomentKind) -> bool {
    mls_settings_signature(kind).is_some()
}

fn mls_settings_signature(kind: &MomentKind) -> Option<MlsSettingsSignature> {
    use ramflux_desktop_core::mls_group::MlsServiceLine;
    let MomentKind::MlsService(line) = kind else { return None };
    let inner = match line {
        MlsServiceLine::Commit { line, voided, .. } => {
            if *voided {
                return None;
            }
            line.as_ref()
        }
        other => other,
    };
    let actor_of = |by: Option<&ramflux_desktop_core::mls_group::MlsName>| {
        by.map(|who| (who.is_me, who.display.clone()))
    };
    match inner {
        MlsServiceLine::Renamed { by, name } => Some(MlsSettingsSignature {
            dimension: MlsSettingsDimension::Renamed,
            actor: actor_of(by.as_ref()),
            value: name.clone(),
        }),
        MlsServiceLine::Approval { by, on } => Some(MlsSettingsSignature {
            dimension: MlsSettingsDimension::Approval,
            actor: actor_of(by.as_ref()),
            value: if *on { "1".to_owned() } else { "0".to_owned() },
        }),
        MlsServiceLine::Updated => Some(MlsSettingsSignature {
            dimension: MlsSettingsDimension::Updated,
            actor: None,
            value: String::new(),
        }),
        _ => None,
    }
}

fn undo_offer_seq(kind: &MomentKind) -> Option<u64> {
    use ramflux_desktop_core::mls_group::{MlsServiceLine, UndoOffer};
    let MomentKind::MlsService(MlsServiceLine::Commit { undo, .. }) = kind else {
        return None;
    };
    match *undo {
        UndoOffer::No => None,
        UndoOffer::Offer { log_seq }
        | UndoOffer::Busy { log_seq }
        | UndoOffer::Undoing { log_seq } => Some(log_seq),
    }
}

fn clear_undo_offer(kind: &mut MomentKind) {
    use ramflux_desktop_core::mls_group::{MlsServiceLine, UndoOffer};
    if let MomentKind::MlsService(MlsServiceLine::Commit { undo, .. }) = kind {
        *undo = UndoOffer::No;
    }
}

/// Coalesces consecutive identical same-day MLS group settings service lines
/// (including alternating dual-field `Renamed` + `Approval` repeats from the
/// same settings commit family) while preserving every distinct state change,
/// voided history, and the latest `UndoOffer` (shown at most once per commit).
fn coalesce_mls_settings_events(rows: Vec<MomentRow>) -> Vec<MomentRow> {
    let mut slots: Vec<Option<MomentRow>> = rows.into_iter().map(Some).collect();
    let mut run_seen: HashMap<MlsSettingsDimension, (usize, MlsSettingsSignature)> = HashMap::new();
    let mut dropped_day_headers: Vec<(usize, gpui_kit::SharedString)> = Vec::new();

    for ix in 0..slots.len() {
        let Some(row) = slots[ix].as_ref() else { continue };
        if row.day_header.is_some() {
            run_seen.clear();
        }
        let Some(sig) = mls_settings_signature(&row.moment.kind) else {
            run_seen.clear();
            continue;
        };
        if let Some((prev_ix, prev_sig)) = run_seen.get(&sig.dimension)
            && *prev_sig == sig
        {
            let prev_ix = *prev_ix;
            if let Some(dropped) = slots[prev_ix].take()
                && let Some(header) = dropped.day_header
            {
                dropped_day_headers.push((prev_ix, header));
            }
        }
        run_seen.insert(sig.dimension, (ix, sig));
    }

    // Re-attach any day header carried by a coalesced row to the earliest
    // surviving row after it (same local day).
    for (from_ix, header) in dropped_day_headers {
        if let Some(target) = slots[from_ix + 1..].iter_mut().find_map(Option::as_mut)
            && target.day_header.is_none()
        {
            target.day_header = Some(header);
        }
    }

    let mut out: Vec<MomentRow> = slots.into_iter().flatten().collect();

    // When a single settings commit emits multiple surviving lines (e.g. name +
    // approval at the same `log_seq`), keep the undo action only on the last
    // surviving line of that commit.
    let mut seen_undo_seq = std::collections::BTreeSet::new();
    for row in out.iter_mut().rev() {
        if let Some(seq) = undo_offer_seq(&row.moment.kind)
            && !seen_undo_seq.insert(seq)
        {
            clear_undo_offer(&mut row.moment.kind);
        }
    }
    out
}

/// Local calendar day of a real (positive) timestamp.
///
/// Synthetic or unset timestamps (`<= 0`, such as `MlsServiceLine::Floor`)
/// carry no calendar day and must never emit a `"Jan 1, 1970"` header or
/// overwrite `last_day`.
fn moment_day(at: Timestamp) -> Option<chrono::NaiveDate> {
    (at.0 > 0).then(|| i18n::format::local_day(at)).flatten()
}

/// A row with its day header when it opens a new local day.
fn day_row(
    store: &Store,
    moment: &Moment,
    me: Option<&ramflux_desktop_core::ParticipantId>,
    audit: &AuditIndex<'_>,
    now: Timestamp,
    last_day: &mut Option<chrono::NaiveDate>,
) -> MomentRow {
    let mut row = MomentRow::build_with(store, moment, me, audit);
    countdown(&mut row, now);
    mls_lock(store, &mut row, now);
    if let Some(day) = moment_day(moment.at)
        && *last_day != Some(day)
    {
        row.day_header = Some(i18n::day_label(moment.at, now));
        *last_day = Some(day);
    }
    row
}

/// Marks the rows of an MLS group under a transient send rate limit, so Retry
/// is off until the cooldown ends (the policy refuses it as well).
fn mls_lock(store: &Store, row: &mut MomentRow, now: Timestamp) {
    if let Some(group) = ramflux_desktop_core::mls_group::group_of(&row.moment.context_id) {
        row.refs.mls_locked = store.mls_rate_locked_until(group, now).is_some();
    }
}

fn countdown(row: &mut MomentRow, now: Timestamp) {
    if let MomentKind::Message(p) = &row.moment.kind
        && let ramflux_desktop_core::Receipt::WaitingForNode { retry_at } = p.receipt
    {
        row.refs.send_retry_ms = Some(retry_at.saturating_since(now));
    }
}

#[cfg(test)]
mod tests {
    use chrono::{Duration as ChronoDuration, Local, NaiveDate, TimeZone as _};
    use ramflux_desktop_core::mls_group::{
        Author, HistoryDirection, MlsGroupSummary, MlsRole, MlsServiceLine, Post, PostBody,
        PostKind, PostState, PrivacyDelay, PushSetting, context_id,
    };
    use ramflux_desktop_core::{
        Context, ContextKind, DomainEvent, EventEnvelope, Lifecycle, MessagePayload, OrderKey,
        ParticipantId, Receipt,
    };
    use std::collections::BTreeMap;

    use super::*;

    fn local_noon(day: NaiveDate) -> Timestamp {
        let naive = day.and_hms_opt(12, 0, 0).expect("noon");
        let ms = Local
            .from_local_datetime(&naive)
            .earliest()
            .expect("valid local noon")
            .timestamp_millis();
        Timestamp(ms)
    }

    fn day_headers(rows: &Rows) -> Vec<Option<String>> {
        rows.as_slice().iter().map(|r| r.day_header.as_ref().map(ToString::to_string)).collect()
    }

    fn test_context(id: &str) -> Context {
        Context {
            id: ContextId::new(id),
            kind: ContextKind::Direct,
            title: id.to_owned(),
            participants: Vec::new(),
            pinned: false,
            pin_order: None,
            unread: 0,
            muted: false,
            archived: false,
            hidden: false,
            disappearing_secs: None,
            roles: BTreeMap::new(),
            epoch: None,
            last_activity: None,
            preview: None,
        }
    }

    fn text_moment(id: &str, context: &ContextId, at: Timestamp, order_hlc: u64) -> Moment {
        Moment {
            journal: None,
            order: Some(OrderKey {
                hlc: order_hlc,
                author: "peer".to_owned(),
                device_sequence: order_hlc,
            }),
            id: MomentId::new(id),
            context_id: context.clone(),
            origin: ParticipantId::new("p-alice"),
            at,
            kind: MomentKind::Message(MessagePayload {
                text: format!("msg-{id}"),
                receipt: Receipt::Sent,
                ..Default::default()
            }),
            lifecycle: Lifecycle::Done,
        }
    }

    fn floor_moment(context: &ContextId) -> Moment {
        Moment {
            journal: None,
            order: Some(OrderKey { hlc: 0, author: String::new(), device_sequence: 0 }),
            id: MomentId::new("mls:g-test:floor"),
            context_id: context.clone(),
            origin: ParticipantId::new("mls-service"),
            at: Timestamp(0),
            kind: MomentKind::MlsService(MlsServiceLine::Floor),
            lifecycle: Lifecycle::Done,
        }
    }

    fn apply_with_changes(
        store: &mut Store,
        seq: &mut u64,
        at: Timestamp,
        event: DomainEvent,
    ) -> ChangeSet {
        *seq += 1;
        let changes = store.apply(&EventEnvelope::new(*seq, at, event)).expect("apply");
        let mut set = ChangeSet::default();
        set.merge(changes);
        set
    }

    #[test]
    fn mls_floor_line_omits_day_header_and_real_post_emits_day_on_rebuild_and_patch() {
        let base_day = NaiveDate::from_ymd_opt(2026, 12, 24).expect("date");
        let now = local_noon(base_day);
        let post_at = Timestamp(now.0 - 60_000);
        let group = "g-floor";
        let ctx = context_id(group);

        // 1. Full rebuild from real Store MLS projection (`MlsHistoryPage` with
        //    `floor_log_seq: Some(1)` and `more: false`).
        let mut store = Store::new();
        let mut seq = 0_u64;
        let summary = MlsGroupSummary {
            group_id: group.to_owned(),
            name: "Floor Group".to_owned(),
            description: String::new(),
            tier: 1000,
            members: 2,
            leaves: 0,
            agents: 0,
            approval: false,
            my_role: MlsRole::Owner,
            host_node: "example-node".to_owned(),
            push: PushSetting::MentionsReplies,
            catch_up: None,
            privacy_delay: PrivacyDelay::None,
            quota_post: None,
            quota_commit: None,
            last_log_seq: 1,
            warnings: Vec::new(),
            last_activity_at: Some(post_at),
            unread: 0,
            unread_mentions: 0,
            read_log_seq: 1,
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
            pinned: false,
            pin_order: None,
            archived: false,
            hidden: false,
        };
        apply_with_changes(
            &mut store,
            &mut seq,
            now,
            DomainEvent::MlsGroupsListed { rows: vec![summary], cursor: None, first_page: true },
        );
        apply_with_changes(
            &mut store,
            &mut seq,
            now,
            DomainEvent::MlsHistoryPage {
                group_id: group.to_owned(),
                direction: HistoryDirection::Newest,
                posts: vec![Post {
                    log_seq: Some(1),
                    post_id: "p-1".to_owned(),
                    author: Some(Author {
                        anchor: "anchor-alice".to_owned(),
                        display: Some("Alice".to_owned()),
                        ai_flag: false,
                        is_me: false,
                    }),
                    appended_at: Some(post_at),
                    kind: PostKind::Text,
                    body: PostBody::Text("First real message".to_owned()),
                    reply_to: None,
                    mentions: Vec::new(),
                    state: PostState::Sent,
                    send: None,
                    revision: 0,
                    edited_at: None,
                    reactions: Vec::new(),
                    surface_ref: None,
                    surface_id: None,
                }],
                floor_log_seq: Some(1),
                last_log_seq: 1,
                more: false,
            },
        );

        let mut rows = Rows::default();
        assert_eq!(rows.sync_store(&store, now, &ctx, None), RowUpdate::Reset);
        assert_eq!(rows.as_slice().len(), 2, "Floor + real post");
        assert!(matches!(
            rows.as_slice()[0].moment.kind,
            MomentKind::MlsService(MlsServiceLine::Floor)
        ));
        assert_eq!(rows.as_slice()[0].moment.at, Timestamp(0));
        let expected_today = i18n::day_label(post_at, now).to_string();
        assert!(!expected_today.is_empty() && !expected_today.contains("1970"));
        assert_eq!(
            day_headers(&rows),
            vec![None, Some(expected_today.clone())],
            "Floor must never emit Jan 1, 1970 and first real post must still emit its day header"
        );

        // 2. Incremental `patch` append: start with Floor-only rebuild, then
        //    patch-append the first real post.
        let mut patch_store = Store::new();
        let mut pseq = 0_u64;
        let patch_ctx = ContextId::new("c-floor-patch");
        apply_with_changes(
            &mut patch_store,
            &mut pseq,
            now,
            DomainEvent::ContextUpserted(test_context(patch_ctx.as_str())),
        );
        apply_with_changes(
            &mut patch_store,
            &mut pseq,
            now,
            DomainEvent::MomentAdded(Box::new(floor_moment(&patch_ctx))),
        );
        let mut patched_rows = Rows::default();
        assert_eq!(patched_rows.sync_store(&patch_store, now, &patch_ctx, None), RowUpdate::Reset);
        assert_eq!(
            day_headers(&patched_rows),
            vec![None],
            "Floor-only rebuild must emit no day header"
        );

        let changes = apply_with_changes(
            &mut patch_store,
            &mut pseq,
            now,
            DomainEvent::MomentAdded(Box::new(text_moment("m-real-1", &patch_ctx, post_at, 10))),
        );
        assert_eq!(
            patched_rows.sync_store(&patch_store, now, &patch_ctx, Some(&changes)),
            RowUpdate::Patched { changed: Vec::new(), appended: 1 },
            "appending a real post after Floor must take the incremental patch path"
        );
        assert_eq!(
            day_headers(&patched_rows),
            vec![None, Some(expected_today)],
            "incremental patch append after Floor must emit the real day header"
        );
    }

    #[test]
    fn patch_skips_synthetic_zero_and_negative_timestamps_when_resolving_last_day() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 24).expect("date");
        let yesterday = today - ChronoDuration::days(1);
        let now = local_noon(today);
        let day1_a = local_noon(yesterday);
        let day1_b = Timestamp(day1_a.0 + 120_000);
        let day2 = local_noon(today);
        let ctx = ContextId::new("c-synth");

        let mut store = Store::new();
        let mut seq = 0_u64;
        apply_with_changes(
            &mut store,
            &mut seq,
            now,
            DomainEvent::ContextUpserted(test_context(ctx.as_str())),
        );
        apply_with_changes(
            &mut store,
            &mut seq,
            now,
            DomainEvent::MomentAdded(Box::new(text_moment("m-1", &ctx, day1_a, 10))),
        );
        // Synthetic zero and negative timestamps trailing a real Day 1 post.
        apply_with_changes(
            &mut store,
            &mut seq,
            now,
            DomainEvent::MomentAdded(Box::new(text_moment("m-zero", &ctx, Timestamp(0), 20))),
        );
        apply_with_changes(
            &mut store,
            &mut seq,
            now,
            DomainEvent::MomentAdded(Box::new(text_moment("m-neg", &ctx, Timestamp(-500), 30))),
        );

        let mut rows = Rows::default();
        assert_eq!(rows.sync_store(&store, now, &ctx, None), RowUpdate::Reset);
        let expected_day1 = i18n::day_label(day1_a, now).to_string();
        assert_eq!(day_headers(&rows), vec![Some(expected_day1.clone()), None, None]);

        // Patch-append a same-day post: last_day must walk back past <= 0 rows
        // to day1_a so no duplicate day header is emitted.
        let same_day_changes = apply_with_changes(
            &mut store,
            &mut seq,
            now,
            DomainEvent::MomentAdded(Box::new(text_moment("m-2", &ctx, day1_b, 40))),
        );
        assert_eq!(
            rows.sync_store(&store, now, &ctx, Some(&same_day_changes)),
            RowUpdate::Patched { changed: Vec::new(), appended: 1 }
        );
        assert_eq!(
            day_headers(&rows),
            vec![Some(expected_day1.clone()), None, None, None],
            "same-day post after synthetic <= 0 rows must collapse into Day 1"
        );

        // Patch-append a next-day post: must emit the new day header.
        let next_day_changes = apply_with_changes(
            &mut store,
            &mut seq,
            now,
            DomainEvent::MomentAdded(Box::new(text_moment("m-3", &ctx, day2, 50))),
        );
        assert_eq!(
            rows.sync_store(&store, now, &ctx, Some(&next_day_changes)),
            RowUpdate::Patched { changed: Vec::new(), appended: 1 }
        );
        let expected_day2 = i18n::day_label(day2, now).to_string();
        assert_ne!(expected_day1, expected_day2);
        assert_eq!(
            day_headers(&rows),
            vec![Some(expected_day1), None, None, None, Some(expected_day2)]
        );
    }

    #[test]
    fn negative_control_distinct_and_same_calendar_days_emit_and_collapse_headers() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 24).expect("date");
        let yesterday = today - ChronoDuration::days(1);
        let now = local_noon(today);
        let day1_first = local_noon(yesterday);
        let day1_second = Timestamp(day1_first.0 + 300_000);
        let day2_first = local_noon(today);
        let ctx = ContextId::new("c-days");

        let mut store = Store::new();
        let mut seq = 0_u64;
        apply_with_changes(
            &mut store,
            &mut seq,
            now,
            DomainEvent::ContextUpserted(test_context(ctx.as_str())),
        );
        apply_with_changes(
            &mut store,
            &mut seq,
            now,
            DomainEvent::MomentAdded(Box::new(text_moment("m-d1-a", &ctx, day1_first, 10))),
        );
        apply_with_changes(
            &mut store,
            &mut seq,
            now,
            DomainEvent::MomentAdded(Box::new(text_moment("m-d1-b", &ctx, day1_second, 20))),
        );
        apply_with_changes(
            &mut store,
            &mut seq,
            now,
            DomainEvent::MomentAdded(Box::new(text_moment("m-d2-a", &ctx, day2_first, 30))),
        );

        // Full rebuild: Day 1 collapses two same-day posts; Day 2 opens a distinct header.
        let mut rebuilt = Rows::default();
        assert_eq!(rebuilt.sync_store(&store, now, &ctx, None), RowUpdate::Reset);
        let expected_day1 = i18n::day_label(day1_first, now).to_string();
        let expected_day2 = i18n::day_label(day2_first, now).to_string();
        assert!(!expected_day1.is_empty() && !expected_day2.is_empty());
        assert_ne!(expected_day1, expected_day2);
        assert_eq!(
            day_headers(&rebuilt),
            vec![Some(expected_day1.clone()), None, Some(expected_day2.clone())]
        );

        // Incremental patch parity: add the exact same sequence one by one.
        let mut pstore = Store::new();
        let mut pseq = 0_u64;
        apply_with_changes(
            &mut pstore,
            &mut pseq,
            now,
            DomainEvent::ContextUpserted(test_context(ctx.as_str())),
        );
        let mut patched = Rows::default();
        assert_eq!(patched.sync_store(&pstore, now, &ctx, None), RowUpdate::Reset);

        let c1 = apply_with_changes(
            &mut pstore,
            &mut pseq,
            now,
            DomainEvent::MomentAdded(Box::new(text_moment("m-d1-a", &ctx, day1_first, 10))),
        );
        assert_eq!(
            patched.sync_store(&pstore, now, &ctx, Some(&c1)),
            RowUpdate::Patched { changed: Vec::new(), appended: 1 }
        );
        let c2 = apply_with_changes(
            &mut pstore,
            &mut pseq,
            now,
            DomainEvent::MomentAdded(Box::new(text_moment("m-d1-b", &ctx, day1_second, 20))),
        );
        assert_eq!(
            patched.sync_store(&pstore, now, &ctx, Some(&c2)),
            RowUpdate::Patched { changed: Vec::new(), appended: 1 }
        );
        let c3 = apply_with_changes(
            &mut pstore,
            &mut pseq,
            now,
            DomainEvent::MomentAdded(Box::new(text_moment("m-d2-a", &ctx, day2_first, 30))),
        );
        assert_eq!(
            patched.sync_store(&pstore, now, &ctx, Some(&c3)),
            RowUpdate::Patched { changed: Vec::new(), appended: 1 }
        );
        assert_eq!(day_headers(&patched), vec![Some(expected_day1), None, Some(expected_day2)]);
    }

    #[test]
    fn in_place_timestamp_promotion_from_zero_to_real_rebuilds_day_header() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 24).expect("date");
        let now = local_noon(today);
        let group = "g-promote";
        let ctx = context_id(group);
        let mut store = Store::new();
        let mut seq = 0_u64;
        let summary = MlsGroupSummary {
            group_id: group.to_owned(),
            name: "Promote Group".to_owned(),
            description: String::new(),
            tier: 1000,
            members: 2,
            leaves: 0,
            agents: 0,
            approval: false,
            my_role: MlsRole::Owner,
            host_node: "example-node".to_owned(),
            push: PushSetting::MentionsReplies,
            catch_up: None,
            privacy_delay: PrivacyDelay::None,
            quota_post: None,
            quota_commit: None,
            last_log_seq: 1,
            warnings: Vec::new(),
            last_activity_at: None,
            unread: 0,
            unread_mentions: 0,
            read_log_seq: 1,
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
            pinned: false,
            pin_order: None,
            archived: false,
            hidden: false,
        };
        apply_with_changes(
            &mut store,
            &mut seq,
            Timestamp(0),
            DomainEvent::MlsGroupsListed { rows: vec![summary], cursor: None, first_page: true },
        );
        let make_post = |appended_at: Option<Timestamp>| Post {
            log_seq: Some(1),
            post_id: "p-1".to_owned(),
            author: Some(Author {
                anchor: "anchor-alice".to_owned(),
                display: Some("Alice".to_owned()),
                ai_flag: false,
                is_me: false,
            }),
            appended_at,
            kind: PostKind::Text,
            body: PostBody::Text("Promoted post".to_owned()),
            reply_to: None,
            mentions: Vec::new(),
            state: PostState::Sent,
            send: None,
            revision: 0,
            edited_at: None,
            reactions: Vec::new(),
            surface_ref: None,
            surface_id: None,
        };
        apply_with_changes(
            &mut store,
            &mut seq,
            Timestamp(0),
            DomainEvent::MlsHistoryPage {
                group_id: group.to_owned(),
                direction: HistoryDirection::Newest,
                posts: vec![make_post(None)],
                floor_log_seq: Some(1),
                last_log_seq: 1,
                more: false,
            },
        );
        let mut rows = Rows::default();
        assert_eq!(rows.sync_store(&store, now, &ctx, None), RowUpdate::Reset);
        assert_eq!(
            day_headers(&rows),
            vec![None, None],
            "unset Timestamp(0) post must not show Jan 1, 1970"
        );

        // Now the post gains its real timestamp in place -> patch sees day
        // change and falls back to rebuild so the real day header appears.
        let promoted = apply_with_changes(
            &mut store,
            &mut seq,
            now,
            DomainEvent::MlsHistoryPage {
                group_id: group.to_owned(),
                direction: HistoryDirection::Newest,
                posts: vec![make_post(Some(now))],
                floor_log_seq: Some(1),
                last_log_seq: 1,
                more: false,
            },
        );
        assert_eq!(rows.sync_store(&store, now, &ctx, Some(&promoted)), RowUpdate::Reset);
        let expected_today = i18n::day_label(now, now).to_string();
        assert_eq!(day_headers(&rows), vec![None, Some(expected_today)]);
    }

    #[test]
    fn mls_settings_events_coalesce_consecutive_duplicates_and_preserve_distinct_history() {
        use ramflux_desktop_core::mls_group::{MlsName, UndoOffer};

        let today = NaiveDate::from_ymd_opt(2026, 12, 24).expect("date");
        let now = local_noon(today);
        let ctx = context_id("g-settings");
        let mut store = Store::new();
        let mut seq = 0_u64;
        apply_with_changes(
            &mut store,
            &mut seq,
            now,
            DomainEvent::ContextUpserted(test_context(ctx.as_str())),
        );
        let me = || Some(MlsName { display: Some("You".to_owned()), is_me: true });
        let settings_moment = |id: &str, hlc: u64, line: MlsServiceLine| Moment {
            journal: None,
            order: Some(OrderKey { hlc, author: "mls".to_owned(), device_sequence: hlc }),
            id: MomentId::new(id),
            context_id: ctx.clone(),
            origin: ParticipantId::new("mls-service"),
            at: Timestamp(now.0 + (hlc as i64) * 1_000),
            kind: MomentKind::MlsService(line),
            lifecycle: Lifecycle::Done,
        };
        let commit = |inner: MlsServiceLine, voided: bool, undo: UndoOffer| {
            MlsServiceLine::Commit { line: Box::new(inner), voided, undo }
        };

        // 3 consecutive identical dual-field settings commits (Approval=off + Renamed="QA-Group-R4")
        // -> must coalesce 6 alternating spam lines down to 2 latest lines with ONE UndoOffer!
        for (i, log_seq) in [10_u64, 11, 12].into_iter().enumerate() {
            let base = (i as u64 + 1) * 10;
            let undo = if log_seq == 12 { UndoOffer::Offer { log_seq } } else { UndoOffer::No };
            apply_with_changes(
                &mut store,
                &mut seq,
                now,
                DomainEvent::MomentAdded(Box::new(settings_moment(
                    &format!("mls:g-settings:{log_seq}:a"),
                    base,
                    commit(MlsServiceLine::Approval { by: me(), on: false }, false, undo),
                ))),
            );
            apply_with_changes(
                &mut store,
                &mut seq,
                now,
                DomainEvent::MomentAdded(Box::new(settings_moment(
                    &format!("mls:g-settings:{log_seq}:n"),
                    base + 1,
                    commit(
                        MlsServiceLine::Renamed { by: me(), name: "QA-Group-R4".to_owned() },
                        false,
                        undo,
                    ),
                ))),
            );
        }

        let mut rows = Rows::default();
        assert_eq!(rows.sync_store(&store, now, &ctx, None), RowUpdate::Reset);
        let ids: Vec<&str> = rows.as_slice().iter().map(|r| r.moment.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["mls:g-settings:12:a", "mls:g-settings:12:n"],
            "6 alternating duplicate settings events must coalesce to the latest pair"
        );
        // Day header dropped from seq 10 must transfer to first surviving row (12:a).
        let expected_today = i18n::day_label(now, now).to_string();
        assert_eq!(day_headers(&rows), vec![Some(expected_today.clone()), None]);
        // Same-commit UndoOffer must appear ONLY on the final surviving line of seq 12.
        assert_eq!(undo_offer_seq(&rows.as_slice()[0].moment.kind), None);
        assert_eq!(undo_offer_seq(&rows.as_slice()[1].moment.kind), Some(12));

        // Negative control 1: a distinct value (approval turned ON) MUST NOT coalesce away the OFF line.
        let c_on = apply_with_changes(
            &mut store,
            &mut seq,
            now,
            DomainEvent::MomentAdded(Box::new(settings_moment(
                "mls:g-settings:13:a",
                40,
                commit(
                    MlsServiceLine::Approval { by: me(), on: true },
                    false,
                    UndoOffer::Offer { log_seq: 13 },
                ),
            ))),
        );
        assert_eq!(rows.sync_store(&store, now, &ctx, Some(&c_on)), RowUpdate::Reset);
        let ids_after_distinct: Vec<&str> =
            rows.as_slice().iter().map(|r| r.moment.id.as_str()).collect();
        assert_eq!(
            ids_after_distinct,
            vec!["mls:g-settings:12:a", "mls:g-settings:12:n", "mls:g-settings:13:a"],
            "distinct setting value must be preserved"
        );

        // Negative control 2: an intervening chat message breaks the run so a later
        // identical approval=true is preserved as a separate historical event.
        apply_with_changes(
            &mut store,
            &mut seq,
            now,
            DomainEvent::MomentAdded(Box::new(text_moment("m-between", &ctx, now, 50))),
        );
        let c_after_msg = apply_with_changes(
            &mut store,
            &mut seq,
            now,
            DomainEvent::MomentAdded(Box::new(settings_moment(
                "mls:g-settings:14:a",
                60,
                commit(MlsServiceLine::Approval { by: me(), on: true }, false, UndoOffer::No),
            ))),
        );
        assert_eq!(rows.sync_store(&store, now, &ctx, Some(&c_after_msg)), RowUpdate::Reset);
        let ids_after_msg: Vec<&str> =
            rows.as_slice().iter().map(|r| r.moment.id.as_str()).collect();
        assert_eq!(
            ids_after_msg,
            vec![
                "mls:g-settings:12:a",
                "mls:g-settings:12:n",
                "mls:g-settings:13:a",
                "m-between",
                "mls:g-settings:14:a",
            ],
            "intervening non-settings message must break coalescing run"
        );
    }
}
