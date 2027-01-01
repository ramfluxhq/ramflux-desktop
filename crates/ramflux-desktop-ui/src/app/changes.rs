// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Merged store changes and the per-area predicates views subscribe with.

use ramflux_desktop_core::{Changes, ContextId, MomentKind, Store};

/// Everything that changed in one batch of applied envelopes.
///
/// Views receive this through [`super::StoreEvent`] and notify themselves
/// only when their area is touched.
#[derive(Debug, Clone, Default)]
pub struct ChangeSet {
    changes: Changes,
    reset: bool,
    clock_moved: bool,
}

impl ChangeSet {
    /// The merged domain changes (empty for a reset).
    pub fn domain(&self) -> &Changes {
        &self.changes
    }

    /// A change set that invalidates every area (seek, scenario or account switch).
    pub fn reset() -> Self {
        Self { reset: true, ..Self::default() }
    }

    /// Merges the changes of one applied envelope.
    pub fn merge(&mut self, changes: Changes) {
        self.changes.merge(changes);
    }

    /// Marks that the session clock moved (only the developer panel cares).
    pub fn mark_clock(&mut self) {
        self.clock_moved = true;
    }

    /// What an account session's window needs of the daemon session's
    /// changes: the creation ceremony and the accounts it lists. `None` when
    /// neither changed.
    pub fn daemon_part(&self) -> Option<Self> {
        let changes = Changes {
            ceremony: self.changes.ceremony,
            accounts: self.changes.accounts.clone(),
            ..Changes::default()
        };
        if changes.is_empty() {
            return None;
        }
        let mut part = Self::default();
        part.merge(changes);
        Some(part)
    }

    /// Whether every area must refresh.
    pub fn is_reset(&self) -> bool {
        self.reset
    }

    /// Participants added or changed in this batch.
    pub fn participants(&self) -> impl Iterator<Item = &ramflux_desktop_core::ParticipantId> {
        self.changes.participants.iter()
    }

    /// Context metadata changed or removed in this batch.
    pub fn contexts(&self) -> impl Iterator<Item = &ContextId> {
        self.changes.contexts.iter()
    }

    /// Moments added, changed or removed in this batch.
    pub fn moments(&self) -> impl Iterator<Item = &ramflux_desktop_core::MomentId> {
        self.changes.moments.iter()
    }

    /// Surface moments on which the authority refused an action because the
    /// surface had changed since the user reviewed it.
    pub fn surface_refusals(&self) -> impl Iterator<Item = &ramflux_desktop_core::MomentId> {
        self.changes.surface_refusals.iter()
    }

    /// Whether what rows of `context_id` reference (participants, grants,
    /// objects, tasks, calls, the context itself, or task event lines of its
    /// timeline) or their bodies changed, so its rows must be rebuilt rather
    /// than patched. Scoped strictly to `context_id` so unrelated avatar,
    /// file-progress, or call updates elsewhere never wipe selection or rebuild
    /// the open conversation.
    pub fn touches_row_refs(&self, store: &Store, context_id: &ContextId) -> bool {
        self.reset
            || (self.clock_moved && store.context_moments(context_id).any(|m| matches!(&m.kind, MomentKind::Message(p) if matches!(p.receipt, ramflux_desktop_core::Receipt::WaitingForNode { .. }))))
            || self.changes.bodies_cleared
            || self.changes.contexts.contains(context_id)
            || self.touches_context_refs(store, context_id)
            || self.changes.moments.iter().any(|id| {
                store.moment(id).is_some_and(|m| {
                    &m.context_id == context_id && matches!(m.kind, MomentKind::TaskEvent(_))
                })
            })
    }

    /// Whether any changed participant, object, call, grant, or task in this
    /// batch actually belongs to `context_id`.
    fn touches_context_refs(&self, store: &Store, context_id: &ContextId) -> bool {
        let has_participants = !self.changes.participants.is_empty();
        let has_objects = !self.changes.objects.is_empty();
        let has_calls = !self.changes.calls.is_empty();
        let has_grants = !self.changes.grants.is_empty();
        let has_tasks = !self.changes.tasks.is_empty();
        if !has_participants && !has_objects && !has_calls && !has_grants && !has_tasks {
            return false;
        }
        if has_participants {
            if ramflux_desktop_core::selectors::self_participant(store)
                .is_some_and(|me| self.changes.participants.contains(&me))
            {
                return true;
            }
            if store.context(context_id).is_some_and(|ctx| {
                ctx.participants.iter().any(|p| self.changes.participants.contains(p))
            }) {
                return true;
            }
        }
        if has_calls
            && self
                .changes
                .calls
                .iter()
                .any(|id| store.call(id).is_some_and(|c| &c.context_id == context_id))
        {
            return true;
        }
        if has_tasks
            && self
                .changes
                .tasks
                .iter()
                .any(|id| store.task(id).is_some_and(|t| &t.context_id == context_id))
        {
            return true;
        }
        for moment in store.context_moments(context_id) {
            if has_participants && self.changes.participants.contains(&moment.origin) {
                return true;
            }
            match &moment.kind {
                MomentKind::Message(p) if has_objects => {
                    if p.attachment.as_ref().is_some_and(|id| self.changes.objects.contains(id))
                        || p.voice_note
                            .as_ref()
                            .is_some_and(|vn| self.changes.objects.contains(&vn.object_id))
                        || p.media.iter().any(|m| self.changes.objects.contains(&m.object_id))
                    {
                        return true;
                    }
                }
                MomentKind::ObjectTransfer(p)
                    if has_objects && self.changes.objects.contains(&p.object_id) =>
                {
                    return true;
                }
                MomentKind::Conflict(p)
                    if has_objects && self.changes.objects.contains(&p.object_id) =>
                {
                    return true;
                }
                MomentKind::Intervention(p)
                    if has_grants && self.changes.grants.contains(&p.grant_id) =>
                {
                    return true;
                }
                MomentKind::Call(p) => {
                    if has_calls && self.changes.calls.contains(&p.call_id) {
                        return true;
                    }
                    if has_participants
                        && store
                            .call(&p.call_id)
                            .is_some_and(|c| self.changes.participants.contains(&c.peer))
                    {
                        return true;
                    }
                }
                MomentKind::NameChange(p)
                    if has_participants
                        && self.changes.participants.contains(&p.participant_id) =>
                {
                    return true;
                }
                MomentKind::IdentityChange(p)
                    if has_participants
                        && self.changes.participants.contains(&p.participant_id) =>
                {
                    return true;
                }
                MomentKind::ContactRequest(p)
                    if has_participants && self.changes.participants.contains(&p.from) =>
                {
                    return true;
                }
                MomentKind::Handoff(p)
                    if has_participants
                        && (self.changes.participants.contains(&p.from_device)
                            || p.to_device
                                .as_ref()
                                .is_some_and(|id| self.changes.participants.contains(id))) =>
                {
                    return true;
                }
                MomentKind::PrivacyReveal(p)
                    if has_participants
                        && p.revealed.iter().any(|r| self.changes.participants.contains(&r.by)) =>
                {
                    return true;
                }
                MomentKind::TaskProgress(p) => {
                    if has_tasks && self.changes.tasks.contains(&p.task_id) {
                        return true;
                    }
                    if let Some(task) = store.task(&p.task_id) {
                        if has_grants && task.step_grants().any(|g| self.changes.grants.contains(g))
                        {
                            return true;
                        }
                        if has_participants
                            && (self.changes.participants.contains(&task.assignee)
                                || match &task.requester {
                                    ramflux_desktop_core::Actor::Agent(id)
                                    | ramflux_desktop_core::Actor::Member(id) => {
                                        self.changes.participants.contains(id)
                                    }
                                    ramflux_desktop_core::Actor::Human => false,
                                })
                        {
                            return true;
                        }
                    }
                }
                MomentKind::TaskEvent(p)
                    if has_tasks && self.changes.tasks.contains(&p.task_id) =>
                {
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    /// Directory rows affected by this batch. `None` requires a fresh account snapshot.
    pub fn directory_contexts(
        &self,
        store: &Store,
    ) -> Option<std::collections::BTreeSet<ContextId>> {
        if self.reset
            || self.changes.bodies_cleared
            || !self.changes.accounts.is_empty()
            || !self.changes.participants.is_empty()
            || self.changes.moments.iter().any(|id| store.moment(id).is_none())
        {
            return None;
        }
        Some(
            self.changes
                .contexts
                .iter()
                .cloned()
                .chain(
                    self.changes
                        .moments
                        .iter()
                        .filter_map(|id| store.moment(id).map(|m| m.context_id.clone())),
                )
                .collect(),
        )
    }

    /// Calls: the incoming-call card, the in-call bar and the call button
    /// (which also follows contexts, participants, agent state and translation).
    pub fn touches_calls(&self) -> bool {
        self.reset
            || !self.changes.calls.is_empty()
            || !self.changes.call_translation.is_empty()
            || self.changes.agents
            || !self.changes.contexts.is_empty()
            || !self.changes.participants.is_empty()
            || self.changes.source_status
    }

    /// Whether the session clock moved.
    pub fn is_clock_moved(&self) -> bool {
        self.clock_moved
    }

    /// Whether no domain data changed.
    pub fn is_domain_empty(&self) -> bool {
        !self.reset && self.changes.is_empty()
    }

    /// Whether nothing at all changed.
    pub fn is_empty(&self) -> bool {
        self.is_domain_empty() && !self.clock_moved
    }

    /// A collection was listed for the first time (loading became loaded).
    pub fn touches_listings(&self) -> bool {
        self.reset || self.changes.listings
    }

    /// The terminal status strip and page routing: accounts, nodes, source
    /// status, listings, and attention counts.
    pub fn touches_status(&self) -> bool {
        self.reset
            || self.changes.listings
            || !self.changes.accounts.is_empty()
            || !self.changes.nodes.is_empty()
            || !self.changes.moments.is_empty()
            || !self.changes.contexts.is_empty()
            || !self.changes.app_lock_codes.is_empty()
            || self.changes.source_status
    }

    /// The settings page: accounts, nodes, devices, integrations, backup
    /// and restore jobs, and the source status (diagnostics).
    pub fn touches_settings(&self) -> bool {
        self.reset
            || !self.changes.accounts.is_empty()
            || !self.changes.backup_jobs.is_empty()
            || self.changes.agents
            || !self.changes.nodes.is_empty()
            || !self.changes.devices.is_empty()
            || self.changes.integrations
            || self.changes.source_status
            || self.changes.call_settings
    }

    /// The context stack: contexts, pin order, listings, and moments
    /// (attention).
    pub fn touches_context_stack(&self) -> bool {
        self.reset
            || self.changes.listings
            || !self.changes.contexts.is_empty()
            || !self.changes.moments.is_empty()
    }

    /// One conversation field. A changed moment that is no longer in the
    /// store was removed and is treated as touching every context.
    pub fn touches_context(&self, store: &Store, context_id: &ContextId) -> bool {
        self.reset
            || self.changes.bodies_cleared
            || self.changes.contexts.contains(context_id)
            || self.touches_context_refs(store, context_id)
            || self
                .changes
                .moments
                .iter()
                .any(|id| store.moment(id).is_none_or(|moment| &moment.context_id == context_id))
    }

    /// The docks: objects, contacts, members, approvals and evidence.
    pub fn touches_docks(&self) -> bool {
        self.reset
            || self.changes.listings
            || !self.changes.objects.is_empty()
            || !self.changes.participants.is_empty()
            || self.changes.agents
            || !self.changes.grants.is_empty()
            || !self.changes.contexts.is_empty()
            || !self.changes.moments.is_empty()
            || !self.changes.devices.is_empty()
            || !self.changes.nodes.is_empty()
            || self.changes.standing_approvals
            || self.changes.audit
    }
}

#[cfg(test)]
mod tests {
    use ramflux_desktop_core::{
        Context, ContextKind, DomainEvent, EventEnvelope, Lifecycle, MessagePayload, Moment,
        MomentId, MomentKind, ParticipantId, Receipt, Timestamp,
    };
    use std::collections::BTreeMap;

    use super::*;

    fn context(id: &str) -> Context {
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

    fn message(id: &str, context: &str) -> DomainEvent {
        DomainEvent::MomentAdded(Box::new(Moment {
            journal: None,
            order: None,
            id: MomentId::new(id),
            context_id: ContextId::new(context),
            origin: ParticipantId::new("p-1"),
            at: Timestamp(1),
            kind: MomentKind::Message(MessagePayload {
                text: "hi".to_owned(),
                receipt: Receipt::Sent,
                tombstone: false,
                attachment: None,
                franking: None,
                ..Default::default()
            }),
            lifecycle: Lifecycle::Done,
        }))
    }

    #[test]
    fn a_moment_touches_only_its_own_context() {
        let mut store = Store::new();
        let mut set = ChangeSet::default();
        for (seq, event) in [
            DomainEvent::ContextUpserted(context("c-a")),
            DomainEvent::ContextUpserted(context("c-b")),
        ]
        .into_iter()
        .enumerate()
        {
            let seq = u64::try_from(seq).unwrap_or_default() + 1;
            store.apply(&EventEnvelope::new(seq, Timestamp(1), event)).expect("apply");
        }
        let changes =
            store.apply(&EventEnvelope::new(3, Timestamp(1), message("m-1", "c-a"))).expect("ok");
        set.merge(changes);

        assert!(set.touches_context(&store, &ContextId::new("c-a")));
        assert!(!set.touches_context(&store, &ContextId::new("c-b")));
        assert!(set.touches_context_stack());
        assert!(!set.touches_settings());
        assert!(ChangeSet::reset().touches_context(&store, &ContextId::new("c-b")));
        assert!(ChangeSet::default().is_empty());
    }

    #[test]
    fn a_task_event_line_changes_the_task_card_before_it_but_a_message_does_not() {
        let mut store = Store::new();
        store
            .apply(&EventEnvelope::new(
                1,
                Timestamp(1),
                DomainEvent::ContextUpserted(context("c-a")),
            ))
            .expect("apply");
        let event = DomainEvent::MomentAdded(Box::new(Moment {
            journal: None,
            order: None,
            id: MomentId::new("m-event"),
            context_id: ContextId::new("c-a"),
            origin: ParticipantId::new("p-1"),
            at: Timestamp(2),
            kind: MomentKind::TaskEvent(ramflux_desktop_core::TaskEventPayload {
                task_id: ramflux_desktop_core::TaskId::new("t-1"),
                event: ramflux_desktop_core::TaskEventKind::Declined,
                actor_kind_verified: false,
                actor_kind: None,
            }),
            lifecycle: Lifecycle::Done,
        }));
        let mut line = ChangeSet::default();
        line.merge(store.apply(&EventEnvelope::new(2, Timestamp(2), event)).expect("apply"));
        let mut text = ChangeSet::default();
        text.merge(
            store
                .apply(&EventEnvelope::new(3, Timestamp(3), message("m-text", "c-a")))
                .expect("apply"),
        );
        let here = ContextId::new("c-a");
        assert!(line.touches_row_refs(&store, &here), "who ended a task is read from its lines");
        assert!(!line.touches_row_refs(&store, &ContextId::new("c-b")));
        assert!(!text.touches_row_refs(&store, &here), "a message is patched in place");
    }

    #[test]
    fn touches_row_refs_ignores_unrelated_participant_object_and_call_changes() {
        use ramflux_desktop_core::{
            Call, CallDirection, CallId, CallState, Object, ObjectId, Participant,
        };

        let mut store = Store::new();
        let mut seq = 0_u64;
        let mut apply = |store: &mut Store, event: DomainEvent| {
            seq += 1;
            let at = i64::try_from(seq).unwrap_or(1);
            store.apply(&EventEnvelope::new(seq, Timestamp(at), event)).expect("apply")
        };
        let mut ctx_a = context("c-a");
        ctx_a.participants = vec![ParticipantId::new("p-a")];
        let mut ctx_b = context("c-b");
        ctx_b.participants = vec![ParticipantId::new("p-b")];
        apply(&mut store, DomainEvent::ContextUpserted(ctx_a));
        apply(&mut store, DomainEvent::ContextUpserted(ctx_b));

        // Participant change belonging only to c-b.
        let bob: Participant = serde_json::from_value(serde_json::json!({
            "id": "p-b",
            "kind": "Human",
            "display": "Bob",
        }))
        .expect("participant");
        let mut p_set = ChangeSet::default();
        p_set.merge(apply(&mut store, DomainEvent::ParticipantUpserted(bob)));
        assert!(!p_set.touches_row_refs(&store, &ContextId::new("c-a")));
        assert!(!p_set.touches_context(&store, &ContextId::new("c-a")));
        assert!(p_set.touches_row_refs(&store, &ContextId::new("c-b")));

        // Object change referenced only by a message in c-b.
        apply(
            &mut store,
            DomainEvent::MomentAdded(Box::new(Moment {
                journal: None,
                order: None,
                id: MomentId::new("m-b-obj"),
                context_id: ContextId::new("c-b"),
                origin: ParticipantId::new("p-b"),
                at: Timestamp(10),
                kind: MomentKind::Message(MessagePayload {
                    attachment: Some(ObjectId::new("obj-b")),
                    ..Default::default()
                }),
                lifecycle: Lifecycle::Done,
            })),
        );
        let obj: Object = serde_json::from_value(serde_json::json!({
            "id": "obj-b",
            "name": "file.png",
            "size": 12,
            "direction": "Inbound",
            "transfer": "Complete",
        }))
        .expect("object");
        let mut o_set = ChangeSet::default();
        o_set.merge(apply(&mut store, DomainEvent::ObjectUpserted(obj)));
        assert!(!o_set.touches_row_refs(&store, &ContextId::new("c-a")));
        assert!(o_set.touches_row_refs(&store, &ContextId::new("c-b")));

        // Voice-note object change referenced only by a voice message in c-b.
        apply(
            &mut store,
            DomainEvent::MomentAdded(Box::new(Moment {
                journal: None,
                order: None,
                id: MomentId::new("m-b-vn"),
                context_id: ContextId::new("c-b"),
                origin: ParticipantId::new("p-b"),
                at: Timestamp(11),
                kind: MomentKind::Message(MessagePayload {
                    voice_note: Some(Box::new(ramflux_desktop_core::VoiceNoteView {
                        object_id: ObjectId::new("obj-vn-b"),
                        mime_type: "audio/ogg".to_owned(),
                        size: 2048,
                        duration_ms: 2500,
                        waveform: vec![20, 50, 80],
                        duration_text: None,
                    })),
                    ..Default::default()
                }),
                lifecycle: Lifecycle::Done,
            })),
        );
        let vn_obj: Object = serde_json::from_value(serde_json::json!({
            "id": "obj-vn-b",
            "name": "voice-message.ogg",
            "size": 2048,
            "direction": "Inbound",
            "transfer": "Complete",
        }))
        .expect("voice object");
        let mut vn_set = ChangeSet::default();
        vn_set.merge(apply(&mut store, DomainEvent::ObjectUpserted(vn_obj)));
        assert!(!vn_set.touches_row_refs(&store, &ContextId::new("c-a")));
        assert!(!vn_set.touches_context(&store, &ContextId::new("c-a")));
        assert!(vn_set.touches_row_refs(&store, &ContextId::new("c-b")));
        assert!(vn_set.touches_context(&store, &ContextId::new("c-b")));

        // Call change belonging only to c-b.
        let mut c_set = ChangeSet::default();
        c_set.merge(apply(
            &mut store,
            DomainEvent::CallUpserted(Call {
                id: CallId::new("call-b"),
                context_id: ContextId::new("c-b"),
                peer: ParticipantId::new("p-b"),
                caller: ParticipantId::new("p-b"),
                direction: CallDirection::Incoming,
                state: CallState::IncomingRinging,
                version: 1,
                started_at: Timestamp(20),
                answered_at: None,
                ended_at: None,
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
            }),
        ));
        assert!(!c_set.touches_row_refs(&store, &ContextId::new("c-a")));
        assert!(c_set.touches_row_refs(&store, &ContextId::new("c-b")));
    }
}
