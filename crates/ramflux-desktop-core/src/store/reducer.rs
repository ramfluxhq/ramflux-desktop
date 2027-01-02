// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The reducer: one arm per domain event.
//!
//! Each arm validates fully before its first mutation, so a rejected event
//! leaves the store untouched. Every mutation of moments, contexts and tasks
//! updates the secondary indexes in the same arm, and message text moves
//! into the body cache.

use std::mem;

use super::bodies::BodyCache;
use super::changes::{ApplyError, Changes};
use super::tasks::{StateChange, StepChange};
use super::{MAX_AUDIT, Store};
use crate::event::DomainEvent;
use crate::ids::{AccountId, ContextId, GrantId, MomentId, NodeId, Timestamp};
use crate::model::{
    AgentHostState, AgentHostStatus, AgentRecord, AgentRefusal, AgentRosterState, AppLock,
    AppLockState, Context, Disappearing, GrantState, Lifecycle, LockState, Moment, MomentKind,
    NodeHealth, NodeProbe,
};

impl Store {
    /// Replaces the record of its anchor when it changed. A record is a
    /// whole record: the daemon never sends part of one.
    fn upsert_agent(&mut self, record: &AgentRecord, changes: &mut Changes) {
        if self.agents.get(&record.agent_anchor) != Some(record) {
            self.agents.insert(record.agent_anchor.clone(), record.clone());
            changes.agents = true;
        }
    }

    /// Keeps a numbered runtime answer by its number: as the newest answer,
    /// as the newest adoptable answer, and as the newest runtime change, each
    /// only when it is higher than the one held.
    fn record_host_answer(&mut self, status: &AgentHostStatus, changes: &mut Changes) {
        if self.host_newest.as_ref().is_none_or(|held| status.nonce > held.nonce) {
            self.host_newest = Some(status.clone());
            changes.agents = true;
        }
        if let Some(dir) = status.adoptable()
            && self.host_adoptable.as_ref().is_none_or(|(held, _)| status.nonce > *held)
        {
            self.host_adoptable = Some((status.nonce, dir.to_path_buf()));
            changes.agents = true;
        }
        if status.changes_runtime && status.nonce > self.host_floor {
            self.host_floor = status.nonce;
            changes.agents = true;
        }
    }

    pub(super) fn reduce(
        &mut self,
        at: Timestamp,
        event: &DomainEvent,
        changes: &mut Changes,
    ) -> Result<(), ApplyError> {
        match event {
            DomainEvent::AccountUpdated(account) => {
                changes.accounts.insert(account.id.clone());
                let mut merged = account.clone();
                if let Some(previous) = self.accounts.get(&account.id) {
                    if merged.account_anchor.is_none() {
                        merged.account_anchor.clone_from(&previous.account_anchor);
                    }
                    if merged.custodian_account_id.is_none() {
                        merged.custodian_account_id.clone_from(&previous.custodian_account_id);
                    }
                    if merged.networking_session.is_none() {
                        merged.networking_session = previous.networking_session;
                        if !merged
                            .networking_reason
                            .as_ref()
                            .is_some_and(crate::NetworkingReason::requires_action)
                        {
                            merged.networking_reason.clone_from(&previous.networking_reason);
                        }
                        merged.refresh_networking();
                    }
                    merged.networking_failure.clone_from(&previous.networking_failure);
                    if merged.networking == crate::Networking::Live
                        && account.networking_session == Some(crate::Networking::Live)
                    {
                        merged.networking_failure = None;
                    }
                }
                let was = self.accounts.insert(account.id.clone(), merged);
                self.restored_account_seen(&account.id);
                if account.lock_state == LockState::Unlocked
                    && account.kind != crate::model::AccountKind::HeadlessAi
                {
                    self.last_session_ended = None;
                }
                let was_unlocked = was.is_some_and(|a| a.lock_state == LockState::Unlocked);
                if was_unlocked && account.lock_state == LockState::Locked {
                    self.drop_bodies(changes);
                    self.mls_clear(changes);
                }
            }
            DomainEvent::AccountRemoved { account_id } => {
                self.accounts.remove(account_id);
                self.app_locks.remove(account_id);
                self.app_lock_sheets.remove(account_id);
                self.app_lock_refusals.remove(account_id);
                self.app_lock_reports.remove(account_id);
                self.schema.remove(account_id);
                self.username_claims.remove(account_id);
                self.username_lookups.remove(&Some(account_id.clone()));
                changes.accounts.insert(account_id.clone());
                changes.app_locks.insert(account_id.clone());
                changes.app_lock_codes.insert(account_id.clone());
                self.drop_bodies(changes);
                self.mls_clear(changes);
            }
            DomainEvent::AccountSessionEnded { account_id, reason } => {
                self.last_session_ended = Some((account_id.clone(), *reason));
                changes.accounts.insert(account_id.clone());
            }
            DomainEvent::AccountLockChanged { account_id, lock_state } => {
                // An unlock that succeeded leaves no refusal of its code on screen.
                if *lock_state == LockState::Unlocked {
                    self.app_lock_refusals.remove(account_id);
                    changes.app_lock_codes.insert(account_id.clone());
                }
                self.set_lock(account_id, *lock_state, changes)?;
            }
            DomainEvent::AppLockLifecycleAnswered { account_id, phase } => {
                changes.lifecycle_phases.insert(account_id.clone(), *phase);
                if *phase == crate::intent::AppLockPhase::Foreground {
                    *changes.foreground_answers.entry(account_id.clone()).or_default() += 1;
                }
            }
            DomainEvent::AppLockChanged { account_id, lock } => {
                self.app_lock_changed(account_id, lock, changes);
            }
            DomainEvent::AppLockReported { account_id, report } => {
                // Only a report received on the current connection counts:
                // one that arrives while disconnected is not kept.
                if self.source_status == crate::event::SourceStatus::Connected {
                    self.app_lock_reports.insert(account_id.clone(), report.clone());
                    changes.accounts.insert(account_id.clone());
                }
            }
            DomainEvent::PendingSendsReplaced(rows) => {
                let next: std::collections::BTreeMap<String, crate::model::PendingSend> =
                    rows.iter().cloned().map(|row| (row.operation_id.clone(), row)).collect();
                if self.pending_sends != next {
                    for row in self.pending_sends.values().chain(next.values()) {
                        changes.contexts.insert(row.context_id.clone());
                    }
                    self.pending_sends = next;
                }
            }
            DomainEvent::PendingSendStatusUpdated {
                operation_id,
                phase,
                delivered,
                message_id,
            } => {
                if *delivered == Some(true) || phase == "completed" {
                    if let Some(removed) = self.pending_sends.remove(operation_id) {
                        changes.contexts.insert(removed.context_id);
                    }
                } else if let Some(entry) = self.pending_sends.get_mut(operation_id) {
                    let changed = entry.phase != *phase
                        || entry.delivered != *delivered
                        || entry.message_id != *message_id;
                    if changed {
                        entry.phase.clone_from(phase);
                        entry.delivered = *delivered;
                        entry.message_id.clone_from(message_id);
                        changes.contexts.insert(entry.context_id.clone());
                    }
                }
            }
            DomainEvent::AppLockCodeSheet { account_id, open } => {
                if *open {
                    self.app_lock_sheets.insert(account_id.clone());
                    // A new code request starts with no refusal on screen.
                    self.app_lock_refusals.remove(account_id);
                } else {
                    self.app_lock_sheets.remove(account_id);
                    self.app_lock_refusals.remove(account_id);
                }
                changes.app_lock_codes.insert(account_id.clone());
            }
            DomainEvent::AppLockCodeRefused { account_id, refusal } => {
                self.app_lock_refusals.insert(account_id.clone(), *refusal);
                changes.app_lock_codes.insert(account_id.clone());
                // The count read before this attempt is one too high: it is
                // left unsaid until the lock is read again.
                if let Some(lock) = self.app_locks.get_mut(account_id)
                    && lock.code_attempts_left.take().is_some()
                {
                    changes.app_locks.insert(account_id.clone());
                }
            }
            DomainEvent::NodeUpserted(node) => {
                changes.nodes.insert(node.id.clone());
                self.nodes.insert(node.id.clone(), node.clone());
            }
            DomainEvent::NodeHealthChanged { node_id, health } => {
                self.node_mut(node_id)?.health = *health;
                changes.nodes.insert(node_id.clone());
            }
            DomainEvent::NodeSettingsChanged { node_id, enabled, is_default } => {
                self.node_settings(node_id, *enabled, *is_default, changes)?;
            }
            DomainEvent::NodeProbed { node_id, probe } => {
                let node = self.node_mut(node_id)?;
                node.health = probe_health(probe);
                node.probe = Some(probe.clone());
                changes.nodes.insert(node_id.clone());
            }
            DomainEvent::NodeRemoved { node_id } => {
                if self.nodes.remove(node_id).is_none() {
                    return Err(ApplyError::UnknownNode(node_id.clone()));
                }
                changes.nodes.insert(node_id.clone());
            }
            DomainEvent::DeviceUpserted(device) => {
                changes.devices.insert(device.id.clone());
                self.devices.insert(device.id.clone(), device.clone());
            }
            DomainEvent::ParticipantUpserted(participant) => {
                let identity_mutated = self.participants.get(&participant.id).is_some_and(|prev| {
                    prev.identity != participant.identity
                        || prev.pending_change != participant.pending_change
                        || prev.root_commitment != participant.root_commitment
                        || prev.root_source != participant.root_source
                });
                if identity_mutated {
                    self.bump_identity_change_gen(&participant.id);
                }
                changes.participants.insert(participant.id.clone());
                self.participants.insert(participant.id.clone(), participant.clone());
            }
            DomainEvent::IdentityChanged {
                participant,
                username,
                previous_anchor,
                new_anchor,
                ai_flag,
            } => {
                let change = crate::model::IdentityChange {
                    previous_anchor: previous_anchor.clone(),
                    new_anchor: new_anchor.clone(),
                    username: username.clone(),
                    seen_at: at,
                };
                self.identity_changed(at, participant, change, *ai_flag, changes)?;
            }
            DomainEvent::IdentityStateRead { participant, state } => {
                self.identity_state_read(participant, *state, changes)?;
            }
            DomainEvent::IdentityAccepted { participant, new_anchor } => {
                self.identity_accepted(at, participant, new_anchor.as_deref(), changes)?;
            }
            DomainEvent::IdentityAcceptFailed { participant, reason, attempted_anchor } => {
                self.identity_accept_failed(
                    participant,
                    *reason,
                    attempted_anchor.as_deref(),
                    changes,
                )?;
            }
            DomainEvent::ConversationSecurityRead { context, security } => {
                self.conversation_security(at, context, security, changes)?;
            }
            DomainEvent::SendBlockedByIdentity { context, participant, moment } => {
                self.send_blocked_by_identity(context, participant, moment, changes)?;
            }
            DomainEvent::MlsStarted(_)
            | DomainEvent::MlsGroupsListed { .. }
            | DomainEvent::MlsFailed { .. }
            | DomainEvent::MlsGroupInfoRead { .. }
            | DomainEvent::MlsMembersPage { .. }
            | DomainEvent::MlsHistoryPage { .. }
            | DomainEvent::MlsGroupEvent { .. }
            | DomainEvent::MlsCreated { .. }
            | DomainEvent::MlsCreateFailed { .. }
            | DomainEvent::MlsInviteCreated { .. }
            | DomainEvent::MlsInvitesListed { .. }
            | DomainEvent::MlsInviteRevoked { .. }
            | DomainEvent::MlsJoinOutcome { .. }
            | DomainEvent::MlsJoinPendingListed { .. }
            | DomainEvent::MlsSendOutcome { .. }
            | DomainEvent::MlsDeleteOutcome { .. }
            | DomainEvent::MlsLeft { .. }
            | DomainEvent::MlsRefreshed { .. }
            | DomainEvent::MlsMarkedRead { .. }
            | DomainEvent::MlsRequestsPage { .. }
            | DomainEvent::MlsAdminOutcome { .. }
            | DomainEvent::MlsDeclineOutcome { .. }
            | DomainEvent::MlsPushOutcome { .. }
            | DomainEvent::MlsSkipOutcome { .. }
            | DomainEvent::MlsUnavailable { .. }
            | DomainEvent::MlsJoinCancelled { .. }
            | DomainEvent::MlsBansPage { .. }
            | DomainEvent::MlsAvatarOutcome { .. }
            | DomainEvent::MlsEditOutcome { .. }
            | DomainEvent::MlsReactOutcome { .. }
            | DomainEvent::AgentGroupOutcome { .. } => self.mls_reduce(at, event, changes)?,
            DomainEvent::ContextUpserted(context) => self.upsert_context(context, changes),
            DomainEvent::ContextSettingsChanged {
                context_id,
                pinned,
                muted,
                disappearing,
                archived,
                hidden,
            } => {
                self.context_settings(
                    context_id,
                    *pinned,
                    *muted,
                    *disappearing,
                    *archived,
                    *hidden,
                    changes,
                )?;
            }
            DomainEvent::ContextPurged { context_id } => {
                self.purge_context(context_id, changes)?;
            }
            DomainEvent::ContextRemoved { context_id } => {
                self.remove_context(context_id, changes)?;
            }
            DomainEvent::MomentAdded(moment) => self.add_moment(at, moment, changes)?,
            DomainEvent::MomentRemoved { moment_id } => self.remove_moment(moment_id, changes),
            DomainEvent::MomentUpdated { moment_id, lifecycle, kind } => {
                self.update_moment(at, moment_id, *lifecycle, kind.as_ref(), changes)?;
            }
            DomainEvent::MomentReactionToggled { moment_id, token, remove } => {
                self.toggle_moment_reaction(moment_id, token, *remove, changes);
            }
            DomainEvent::SurfaceReactionsUpdated { moment_id, reactions } => {
                self.update_surface_reactions(moment_id, reactions, changes);
            }
            DomainEvent::ReactionActorsUpdated { moment_id, actors } => {
                let changed = if actors.is_empty() {
                    self.reaction_actors.remove(moment_id).is_some()
                } else if self.reaction_actors.get(moment_id) != Some(actors) {
                    self.reaction_actors.insert(moment_id.clone(), actors.clone());
                    true
                } else {
                    false
                };
                if changed {
                    changes.moments.insert(moment_id.clone());
                }
            }
            DomainEvent::VoiceNotePlayed { context_id, moment_id } => {
                self.mark_voice_note_played(context_id, moment_id, changes);
            }
            DomainEvent::VoiceTranscriptUpdated { context_id, message_id, transcript } => {
                self.update_voice_transcript(context_id, message_id, transcript, changes);
            }
            DomainEvent::VoiceTranscriptToggled { context_id, moment_id } => {
                self.toggle_voice_transcript(context_id, moment_id, changes);
            }
            DomainEvent::Surface(event) => self.surface_event(at, event, changes)?,
            DomainEvent::Card(event) => self.card_event(event, changes),
            DomainEvent::ObjectUpserted(object) => {
                changes.objects.insert(object.id.clone());
                self.objects.insert(object.id.clone(), object.clone());
            }
            DomainEvent::ObjectRemoved { object_id } => {
                if self.objects.remove(object_id).is_some() {
                    changes.objects.insert(object_id.clone());
                }
            }
            DomainEvent::GrantRequested(grant) => {
                if self.grants.contains_key(&grant.id) {
                    return Err(ApplyError::DuplicateGrant(grant.id.clone()));
                }
                let mut grant = grant.clone();
                grant.state = GrantState::Pending;
                changes.grants.insert(grant.id.clone());
                self.grants.insert(grant.id.clone(), grant);
            }
            DomainEvent::GrantResolved { grant_id, state } => {
                self.resolve_grant(grant_id, *state, changes)?;
            }
            DomainEvent::GrantFailed { grant_id, failure } => {
                let grant = self
                    .grants
                    .get_mut(grant_id)
                    .ok_or_else(|| ApplyError::UnknownGrant(grant_id.clone()))?;
                grant.failure.get_or_insert(*failure);
                changes.grants.insert(grant_id.clone());
            }
            DomainEvent::GrantRevoked { grant_id } => {
                let grant = self
                    .grants
                    .get_mut(grant_id)
                    .ok_or_else(|| ApplyError::UnknownGrant(grant_id.clone()))?;
                if grant.state != GrantState::Approved {
                    return Err(ApplyError::GrantNotApproved(grant_id.clone()));
                }
                grant.state = GrantState::Revoked;
                changes.grants.insert(grant_id.clone());
            }
            DomainEvent::StandingApprovalUpserted(approval) => {
                changes.standing_approvals = true;
                self.standing_approvals.insert(approval.id.clone(), approval.clone());
            }
            DomainEvent::AuditAppended(entry) => {
                if self.audit.len() == MAX_AUDIT {
                    self.audit.remove(0);
                }
                self.audit.push(entry.clone());
                changes.audit = true;
            }
            DomainEvent::CapabilitiesUpdated(capabilities) => {
                self.capabilities = capabilities.clone();
                changes.source_status = true;
            }
            DomainEvent::DaemonInfoUpdated(info) => {
                self.daemon = Some(info.clone());
                changes.source_status = true;
            }
            DomainEvent::SyncStatusChanged(status) => {
                if self.sync.as_ref() != Some(status) {
                    self.sync = Some(status.clone());
                    changes.source_status = true;
                }
            }
            DomainEvent::AccountNetworkingFailed { account_id, code } => {
                if let Some(account) = self.accounts.get_mut(account_id) {
                    account.networking_failure = Some(code.clone());
                    changes.accounts.insert(account_id.clone());
                }
            }
            DomainEvent::SchemaGateChanged { account_id, gate, generation } => {
                let verdict = (*gate, *generation);
                if self.schema.get(account_id).copied().unwrap_or((crate::SchemaGate::Open, None))
                    != verdict
                {
                    if verdict.0.is_open() && verdict.1.is_none() {
                        self.schema.remove(account_id);
                    } else {
                        self.schema.insert(account_id.clone(), verdict);
                    }
                    changes.accounts.insert(account_id.clone());
                    changes.source_status = true;
                }
            }
            DomainEvent::EffectFailed(failure) => {
                if self.failures.len() == super::MAX_FAILURES {
                    self.failures.remove(0);
                    self.failure_seqs.remove(0);
                }
                self.failures_total += 1;
                self.failures.push(failure.clone());
                self.failure_seqs.push(self.failures_total);
                self.install_failed(failure);
                changes.source_status = true;
            }
            DomainEvent::EffectSucceeded { method } => {
                changes.succeeded_methods.insert(method.clone());
                self.install_answered(method);
                // A node confirmed or added clears what its earlier steps
                // reported (a probe, the first add before the key check).
                let node = method.starts_with("node.");
                let before = self.failures.len();
                let mut i = 0;
                while i < self.failures.len() {
                    let remove = self.failures[i].method == *method
                        || (node && self.failures[i].method.starts_with("node."));
                    if remove {
                        self.failures.remove(i);
                        self.failure_seqs.remove(i);
                    } else {
                        i += 1;
                    }
                }
                if self.failures.len() != before {
                    changes.source_status = true;
                }
            }
            DomainEvent::UsernameStatusUpdated(status) => {
                if self.username.as_ref() != Some(status) {
                    self.username = Some(status.clone());
                    changes.source_status = true;
                }
            }
            DomainEvent::UsernameLookupUpdated { account, lookup } => {
                let changed = match lookup {
                    // An answer for an account the daemon reports locked is
                    // a late one: its scope ended.
                    Some(lookup) if !account.as_ref().is_some_and(|a| self.is_locked(a)) => {
                        self.username_lookups.insert(account.clone(), lookup.clone()).as_ref()
                            != Some(lookup)
                    }
                    Some(_) => false,
                    None => self.username_lookups.remove(account).is_some(),
                };
                changes.source_status |= changed;
            }
            DomainEvent::UsernameClaimUpdated { account, claim } => {
                let changed = match claim {
                    Some(claim) if !self.is_locked(account) => {
                        self.username_claims.insert(account.clone(), claim.clone()).as_ref()
                            != Some(claim)
                    }
                    Some(_) => false,
                    None => self.username_claims.remove(account).is_some(),
                };
                changes.source_status |= changed;
            }
            DomainEvent::UsernameClaimSettled { account, operation_id, committed } => {
                // Only the claim this operation is: a claim replaced since is
                // left alone.
                if let Some(claim) = self.username_claims.get_mut(account)
                    && let crate::UsernameClaim::StillPublishing { name, operation_id: Some(id) } =
                        claim
                    && id.as_str() == operation_id.as_str()
                {
                    let name = std::mem::take(name);
                    *claim = if *committed {
                        crate::UsernameClaim::Committed { name }
                    } else {
                        crate::UsernameClaim::Failed {
                            name,
                            code: "aborted".to_owned(),
                            retry_after_ms: None,
                        }
                    };
                    changes.source_status = true;
                }
            }
            DomainEvent::OwnContactCardUpdated(card) => {
                if self.own_card.as_ref() != Some(card) {
                    self.own_card = Some(card.clone());
                    changes.source_status = true;
                }
            }
            DomainEvent::ListingsLoaded(listings) => {
                for listing in listings {
                    changes.listings |= self.listed.insert(*listing);
                }
            }
            DomainEvent::IntegrationsUpdated(integrations) => {
                self.integrations = integrations.clone();
                changes.integrations = true;
            }
            DomainEvent::TaskUpserted(task) => self.upsert_task(at, task, changes)?,
            DomainEvent::CallUpserted(call) => self.upsert_call(at, call, changes)?,
            DomainEvent::CallTranslationUpdated(state) => {
                if self.calls.get(&state.call_id).is_none_or(|c| c.state.is_ended()) {
                    if self.call_translations.remove(&state.call_id).is_some() {
                        changes.call_translation.insert(state.call_id.clone());
                    }
                } else {
                    let mut normalized = state.clone();
                    if !normalized.enabled {
                        normalized.session_id = None;
                    }
                    if self.call_translations.get(&normalized.call_id) != Some(&normalized) {
                        changes.call_translation.insert(normalized.call_id.clone());
                        self.call_translations.insert(normalized.call_id.clone(), normalized);
                    }
                }
            }
            DomainEvent::CallTranslationSubtitleReceived(subtitle) => {
                if self.calls.get(&subtitle.call_id).is_some_and(|c| !c.state.is_ended()) {
                    let clauses = self
                        .call_translation_subtitles
                        .entry(subtitle.call_id.clone())
                        .or_default();
                    let key = subtitle.clause_key();
                    if let Some(existing) = clauses.iter_mut().find(|c| c.clause_key() == key) {
                        // Never downgrade an already-sealed final clause back to provisional.
                        if (existing.provisional || !subtitle.provisional) && existing != subtitle {
                            *existing = subtitle.clone();
                            changes.call_translation.insert(subtitle.call_id.clone());
                        }
                    } else {
                        clauses.push(subtitle.clone());
                        if clauses.len() > crate::model::MAX_CALL_TRANSLATION_CLAUSES {
                            let overflow =
                                clauses.len() - crate::model::MAX_CALL_TRANSLATION_CLAUSES;
                            clauses.drain(0..overflow);
                        }
                        changes.call_translation.insert(subtitle.call_id.clone());
                    }
                }
            }
            DomainEvent::ContactRequestsListed(requests) => {
                self.list_contact_requests(requests, changes);
            }
            DomainEvent::ContactRequestUpserted(request) => {
                self.upsert_contact_request(request, changes);
            }
            DomainEvent::ContactRequestsReadFailed(message) => {
                if self.request_read_error.as_ref() != Some(message) {
                    self.request_read_error = Some(message.clone());
                    changes.contact_requests = true;
                }
            }
            DomainEvent::ContactRequestPolicyUpdated(policy) => {
                if self.request_policy != Some(*policy) {
                    self.request_policy = Some(*policy);
                    changes.contact_requests = true;
                }
            }
            DomainEvent::AccountReachUpdated(reach) => {
                if self.account_reach != *reach {
                    self.account_reach = *reach;
                    changes.contact_requests = true;
                }
            }
            DomainEvent::CallAlwaysRelayUpdated(always_relay) => {
                if self.call_always_relay != *always_relay {
                    self.call_always_relay = *always_relay;
                    changes.call_settings = true;
                }
            }
            DomainEvent::ContactRequestFloorsUpdated(floors) => {
                if self.request_floors != Some(*floors) {
                    self.request_floors = Some(*floors);
                    changes.contact_requests = true;
                }
            }
            DomainEvent::BackupJobUpdated(job) => self.upsert_backup_job(job, changes)?,
            DomainEvent::CeremonyUpdated(ceremony) => self.update_ceremony(ceremony, changes)?,
            DomainEvent::RecoveryUpdated(recovery) => self.update_recovery(recovery, changes)?,
            DomainEvent::AgentsListed { records, journal_cursor } => {
                for record in records {
                    self.upsert_agent(record, changes);
                }
                self.agent_roster = Some(AgentRosterState::Ready);
                // A listing keeps the cursor of its first page (the later
                // pages carry none), and a watch answer advances it.
                if !journal_cursor.is_empty() {
                    self.agent_cursor = Some(journal_cursor.clone());
                }
                changes.agents = true;
            }
            DomainEvent::AgentCursorReset => {
                // The daemon does not know the cursor: the next read is a
                // fresh listing, which brings a new one.
                self.agent_cursor = None;
                changes.agents = true;
            }
            DomainEvent::AgentRecordUpdated(record) => self.upsert_agent(record, changes),
            DomainEvent::AgentRosterStateChanged(state) => {
                if self.agent_roster.as_ref() != Some(state) {
                    self.agent_roster = Some(state.clone());
                    changes.agents = true;
                }
            }
            DomainEvent::AgentCreationUpdated(creation) => {
                if self.agent_creations.get(&creation.request_id) != Some(creation) {
                    self.agent_creations.insert(creation.request_id.clone(), creation.clone());
                    changes.agents = true;
                }
            }
            DomainEvent::AgentCatalogLoaded(catalog) => {
                if self.agent_catalog.as_ref() != Some(catalog) {
                    self.agent_catalog = Some(catalog.clone());
                    changes.agents = true;
                }
            }
            DomainEvent::AgentSettingsChanged { agent_anchor, settings, voice_call_capable } => {
                if let Some(record) = self.agents.get_mut(agent_anchor) {
                    let settings_allow_voice = settings.enabled
                        && settings.voice_enabled
                        && record.lifecycle == crate::model::AgentLifecycle::Active;
                    let next_capable = match voice_call_capable {
                        Some(capable) => *capable && settings_allow_voice,
                        None => settings_allow_voice,
                    };
                    if record.settings.as_ref() != Some(settings)
                        || record.voice_call_capable != next_capable
                    {
                        record.settings = Some(settings.clone());
                        record.voice_call_capable = next_capable;
                        changes.agents = true;
                    }
                }
            }
            DomainEvent::AuraHostUpdated(status) => {
                if self.aura_host.as_ref() != Some(status) {
                    self.aura_host = Some(status.clone());
                    changes.agents = true;
                }
            }
            DomainEvent::AuraModelsChecked(report) => {
                if self.aura_models_report.as_ref() != Some(report) {
                    self.aura_models_report = Some(report.clone());
                    changes.agents = true;
                }
            }
            DomainEvent::AgentHostUpdated(status) => {
                // A numbered answer is also kept by its number: the newest
                // answer, the newest adoptable one and the newest runtime
                // change, whatever arrives after them in the same batch. An
                // answer older than the newest runtime change is stale and
                // does not touch the shown status.
                let stale = status.nonce != 0 && status.nonce < self.host_floor;
                if status.nonce != 0 {
                    self.record_host_answer(status, changes);
                }
                if stale {
                    return Ok(());
                }
                // A refused action reports no state of its own: the runtime
                // stays as it was last seen, with the refusal and the number.
                let next = match (&self.agent_host, &status.refusal) {
                    (Some(held), Some(refusal)) => AgentHostStatus {
                        // A runtime that was running (or starting) and did not
                        // answer is unreachable until a request reaches it
                        // again. A stopped or stale one keeps its state: the
                        // refusal is shown beside it.
                        state: if matches!(
                            held.state,
                            AgentHostState::Running | AgentHostState::Starting
                        ) && matches!(
                            refusal,
                            AgentRefusal::PrxUnavailable | AgentRefusal::PrxSpawn
                        ) {
                            AgentHostState::Unreachable
                        } else {
                            held.state
                        },
                        refusal: status.refusal.clone(),
                        applied: false,
                        nonce: status.nonce,
                        changes_runtime: status.changes_runtime,
                        ..held.clone()
                    },
                    _ => status.clone(),
                };
                if self.agent_host.as_ref() != Some(&next) {
                    self.agent_host = Some(next);
                    changes.agents = true;
                }
            }
            DomainEvent::AgentJobsUpdated { agent, jobs } => {
                if self.agent_jobs.get(agent) != Some(jobs) {
                    self.agent_jobs.insert(agent.clone(), jobs.clone());
                    changes.agents = true;
                }
            }
            DomainEvent::AgentApprovalsUpdated(approvals) => {
                if self.agent_approvals != *approvals {
                    self.agent_approvals = approvals.clone();
                    changes.agents = true;
                }
            }
            DomainEvent::AgentApprovalEvicted { approval_id } => {
                let before = self.agent_approvals.len();
                self.agent_approvals.retain(|a| &a.approval_id != approval_id);
                if self.agent_approvals.len() != before {
                    changes.agents = true;
                }
            }
            DomainEvent::AgentProgressUpdated(progress) => {
                if self
                    .agent_progress
                    .get(&progress.context_id)
                    .is_some_and(|cur| cur.run_id == progress.run_id && cur.idx > progress.idx)
                {
                    return Ok(());
                }
                if progress.is_terminal() {
                    let matches_current =
                        self.agent_progress.get(&progress.context_id).is_some_and(|cur| {
                            cur.run_id == progress.run_id || progress.updated_at >= cur.updated_at
                        });
                    if matches_current && self.agent_progress.remove(&progress.context_id).is_some()
                    {
                        changes.contexts.insert(progress.context_id.clone());
                        changes.agents = true;
                    }
                } else if self.agent_progress.get(&progress.context_id) != Some(progress) {
                    self.agent_progress.insert(progress.context_id.clone(), progress.clone());
                    changes.contexts.insert(progress.context_id.clone());
                    changes.agents = true;
                }
            }
            DomainEvent::TaskStepChanged { task_id, version, step_id, state, needs_me } => {
                let step = StepChange {
                    task_id,
                    version: *version,
                    step_id,
                    state: *state,
                    needs_me: needs_me.as_ref(),
                };
                self.change_step(at, step, changes)?;
            }
            DomainEvent::TaskStateChanged { task_id, version, state, result } => {
                let update = StateChange {
                    task_id,
                    version: *version,
                    state: *state,
                    result: result.as_ref(),
                };
                self.change_task_state(at, update, changes)?;
            }
            DomainEvent::TaskSnapshot(task) => self.snapshot_task(at, task, changes)?,
            DomainEvent::TaskAnswered { task_id, answer } => {
                self.answer_task(task_id, answer, changes)?;
            }
            DomainEvent::TaskRemoved { task_id } => self.remove_task(task_id, changes)?,
            DomainEvent::JournalSnapshot { sequence } => {
                // The first answer is the snapshot the session started from.
                self.journal_snapshot.get_or_insert(*sequence);
            }
            DomainEvent::MessageAnnounced { moment_id, sequence } => {
                // Nothing is stored: the notifier reads it from the batch.
                changes.announced.entry(moment_id.clone()).or_insert(*sequence);
            }
            DomainEvent::SourceStatusChanged(status) => {
                if self.source_status != *status {
                    self.source_status = *status;
                    changes.source_status = true;
                }
                // A lost connection (a daemon restart included) or a closed
                // account takes the runtime's card sessions with it.
                if *status != crate::event::SourceStatus::Connected {
                    self.cards_reset(changes);
                    // No report of an app lock outlives its connection: until
                    // a lock is read again, nothing vouches for it. The lock
                    // states the lock screen reads stay as they are.
                    self.app_lock_reports.clear();
                    self.pending_sends.clear();
                    if !self.agent_progress.is_empty() {
                        for ctx in self.agent_progress.keys() {
                            changes.contexts.insert(ctx.clone());
                        }
                        self.agent_progress.clear();
                        changes.agents = true;
                    }
                    self.clear_call_translations(changes);
                }
            }
            DomainEvent::OwnAvatarUpdated(state) => {
                self.own_avatar = state.clone();
                changes.avatars = true;
            }
            DomainEvent::OwnAvatarFailed { error } => {
                self.own_avatar.busy = false;
                self.own_avatar.error = Some(error.clone());
                changes.avatars = true;
            }
            DomainEvent::ContactAvatarUpdated(state) => {
                self.contact_avatars.insert(state.contact.clone(), state.clone());
                changes.participants.insert(state.contact.clone());
                changes.avatars = true;
            }
            DomainEvent::ContactAvatarEvicted { contact } => {
                if self.contact_avatars.remove(contact).is_some() {
                    changes.participants.insert(contact.clone());
                    changes.avatars = true;
                }
            }
        }
        Ok(())
    }

    fn node_mut(&mut self, node_id: &NodeId) -> Result<&mut crate::model::Node, ApplyError> {
        self.nodes.get_mut(node_id).ok_or_else(|| ApplyError::UnknownNode(node_id.clone()))
    }

    fn app_lock_changed(&mut self, account_id: &AccountId, lock: &AppLock, changes: &mut Changes) {
        let before = self.app_locks.insert(account_id.clone(), lock.clone());
        changes.accounts.insert(account_id.clone());
        changes.app_locks.insert(account_id.clone());
        // A new policy or state (the daemon's change counter moved) ends the
        // refusal shown for the previous one. A re-read of the same lock keeps it.
        let changed = before.as_ref().is_none_or(|b| {
            b.generation != lock.generation
                || b.enabled != lock.enabled
                || b.timeout_ms != lock.timeout_ms
                || b.state != lock.state
        });
        if changed && self.app_lock_refusals.remove(account_id).is_some() {
            changes.app_lock_codes.insert(account_id.clone());
        }
        // Closing the lock drops what was on screen, as locking the account does.
        let closed = lock.state == AppLockState::Locked;
        if closed && before.is_none_or(|b| b.state != AppLockState::Locked) {
            self.drop_bodies(changes);
            self.mls_clear(changes);
            self.clear_call_video(changes);
        }
    }

    fn set_lock(
        &mut self,
        account_id: &AccountId,
        lock_state: LockState,
        changes: &mut Changes,
    ) -> Result<(), ApplyError> {
        let account = self
            .accounts
            .get_mut(account_id)
            .ok_or_else(|| ApplyError::UnknownAccount(account_id.clone()))?;
        let locking = account.lock_state == LockState::Unlocked && lock_state == LockState::Locked;
        account.lock_state = lock_state;
        changes.accounts.insert(account_id.clone());
        if locking {
            self.drop_bodies(changes);
            self.mls_clear(changes);
            self.clear_call_video(changes);
        }
        Ok(())
    }

    /// Clears active local and remote video flags on every call when the
    /// account or app lock engages so camera/video state never survives lock.
    fn clear_call_video(&mut self, changes: &mut Changes) {
        for (id, call) in &mut self.calls {
            if call.local_video_enabled || call.peer_video_enabled {
                call.local_video_enabled = false;
                call.peer_video_enabled = false;
                changes.calls.insert(id.clone());
            }
        }
        self.clear_call_translations(changes);
    }

    fn clear_call_translations(&mut self, changes: &mut Changes) {
        for id in self
            .call_translations
            .keys()
            .chain(self.call_translation_subtitles.keys())
            .cloned()
            .collect::<Vec<_>>()
        {
            changes.call_translation.insert(id);
        }
        self.call_translations.clear();
        self.call_translation_subtitles.clear();
    }

    /// Message bodies (and what contact requesters wrote) never outlive
    /// an unlocked account in memory.
    fn drop_bodies(&mut self, changes: &mut Changes) {
        if self.bodies.clear() {
            changes.bodies_cleared = true;
        }
        if !self.agent_progress.is_empty() {
            for ctx in self.agent_progress.keys() {
                changes.contexts.insert(ctx.clone());
            }
            self.agent_progress.clear();
            changes.agents = true;
        }
        if self.own_avatar != crate::model::OwnAvatarState::default()
            || !self.contact_avatars.is_empty()
        {
            self.own_avatar = crate::model::OwnAvatarState::default();
            self.contact_avatars.clear();
            changes.avatars = true;
        }
        self.voice_played.clear();
        self.voice_transcripts.clear();
        self.collapsed_voice_transcripts.clear();
        self.pending_surface_reactions.clear();
        self.reaction_actors.clear();
        self.clear_call_translations(changes);
        self.drop_request_content(changes);
    }

    fn node_settings(
        &mut self,
        node_id: &NodeId,
        enabled: Option<bool>,
        is_default: Option<bool>,
        changes: &mut Changes,
    ) -> Result<(), ApplyError> {
        if !self.nodes.contains_key(node_id) {
            return Err(ApplyError::UnknownNode(node_id.clone()));
        }
        if is_default == Some(true) {
            for node in self.nodes.values_mut().filter(|n| n.is_default && &n.id != node_id) {
                node.is_default = false;
                changes.nodes.insert(node.id.clone());
            }
        }
        let node = self.node_mut(node_id)?;
        if let Some(enabled) = enabled {
            node.enabled = enabled;
        }
        if let Some(is_default) = is_default {
            node.is_default = is_default;
        }
        changes.nodes.insert(node_id.clone());
        Ok(())
    }

    fn resolve_grant(
        &mut self,
        grant_id: &GrantId,
        state: GrantState,
        changes: &mut Changes,
    ) -> Result<(), ApplyError> {
        let grant = self
            .grants
            .get_mut(grant_id)
            .ok_or_else(|| ApplyError::UnknownGrant(grant_id.clone()))?;
        if matches!(state, GrantState::Pending | GrantState::Revoked) {
            return Err(ApplyError::InvalidGrantResolution(grant_id.clone()));
        }
        if grant.state != GrantState::Pending {
            return Err(ApplyError::GrantNotPending(grant_id.clone()));
        }
        grant.state = state;
        changes.grants.insert(grant_id.clone());
        Ok(())
    }

    pub(super) fn upsert_context(&mut self, context: &Context, changes: &mut Changes) {
        let mut normalized = context.clone();
        if normalized.is_notepad() {
            normalized.unread = 0;
        }
        self.sync_pin_order(&normalized.id, normalized.pinned, changes);
        changes.contexts.insert(normalized.id.clone());
        let old = self.contexts.insert(normalized.id.clone(), normalized.clone());
        let old_members = old.map(|c| c.participants).unwrap_or_default();
        if old_members != normalized.participants {
            self.index.change_members(&normalized.id, &old_members, &normalized.participants);
        }
    }

    fn sync_pin_order(&mut self, id: &ContextId, pinned: bool, changes: &mut Changes) {
        let in_order = self.pin_order.contains(id);
        if pinned && !in_order {
            self.pin_order.push(id.clone());
            changes.pin_order = true;
        } else if !pinned && in_order {
            self.pin_order.retain(|other| other != id);
            changes.pin_order = true;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn context_settings(
        &mut self,
        context_id: &ContextId,
        pinned: Option<bool>,
        muted: Option<bool>,
        disappearing: Option<Disappearing>,
        archived: Option<bool>,
        hidden: Option<bool>,
        changes: &mut Changes,
    ) -> Result<(), ApplyError> {
        let context = self
            .contexts
            .get_mut(context_id)
            .ok_or_else(|| ApplyError::UnknownContext(context_id.clone()))?;
        if let Some(muted) = muted {
            context.muted = muted;
        }
        if let Some(disappearing) = disappearing {
            context.disappearing_secs = match disappearing {
                Disappearing::Off => None,
                Disappearing::After(secs) => Some(secs),
            };
        }
        if let Some(archived) = archived {
            context.archived = archived;
        }
        if let Some(hidden) = hidden {
            context.hidden = hidden;
        }
        if let Some(pinned) = pinned {
            context.pinned = pinned;
            if !pinned {
                context.pin_order = None;
            }
        }
        if context.is_notepad() {
            context.unread = 0;
        }
        if let Some(pinned) = pinned {
            self.sync_pin_order(context_id, pinned, changes);
        }
        if (archived.is_some() || hidden.is_some() || pinned.is_some())
            && let Some(group_id) = crate::model::mls_group::group_of(context_id)
        {
            self.mls_sync_list_flags(group_id, archived, hidden, pinned, changes);
        }
        changes.contexts.insert(context_id.clone());
        Ok(())
    }

    fn purge_context(
        &mut self,
        context_id: &ContextId,
        changes: &mut Changes,
    ) -> Result<(), ApplyError> {
        if !self.contexts.contains_key(context_id) {
            return Err(ApplyError::UnknownContext(context_id.clone()));
        }
        let removed: Vec<MomentId> = self
            .index
            .timeline
            .get(context_id)
            .into_iter()
            .flatten()
            .map(|(_, _, id)| id.clone())
            .collect();
        for id in removed {
            if let Some(moment) = self.moments.remove(&id) {
                let since = self.needs_me_since.remove(&id);
                self.index.remove_moment(&moment, since);
            }
            self.bodies.remove(&id);
            self.voice_played.remove(&id);
            self.scrub_moment_voice_transcript(context_id, &id);
            self.pending_surface_reactions.remove(&id);
            self.reaction_actors.remove(&id);
            self.forget_surface(&id);
            changes.moments.insert(id);
        }
        if self.agent_progress.remove(context_id).is_some() {
            changes.agents = true;
        }
        if let Some(group_id) = crate::model::mls_group::group_of(context_id) {
            self.mls_purge_group(group_id, changes);
        }
        let mut unpin = false;
        if let Some(context) = self.contexts.get_mut(context_id) {
            let is_notepad = context.is_notepad();
            context.unread = 0;
            context.preview = None;
            context.last_activity = None;
            context.archived = false;
            if is_notepad {
                // Purging ("Clear Notepad") erases all notes across devices while
                // keeping Notepad visible (`hidden = false`) and ready for new notes.
                context.hidden = false;
            } else {
                context.hidden = true;
                if context.pinned {
                    context.pinned = false;
                    context.pin_order = None;
                    unpin = true;
                }
            }
        }
        if unpin {
            self.sync_pin_order(context_id, false, changes);
        }
        changes.contexts.insert(context_id.clone());
        Ok(())
    }

    pub(super) fn remove_context(
        &mut self,
        context_id: &ContextId,
        changes: &mut Changes,
    ) -> Result<(), ApplyError> {
        let Some(context) = self.contexts.remove(context_id) else {
            return Err(ApplyError::UnknownContext(context_id.clone()));
        };
        changes.contexts.insert(context_id.clone());
        if self.pin_order.contains(context_id) {
            self.pin_order.retain(|id| id != context_id);
            changes.pin_order = true;
        }
        let removed: Vec<MomentId> = self
            .index
            .timeline
            .get(context_id)
            .into_iter()
            .flatten()
            .map(|(_, _, id)| id.clone())
            .collect();
        for id in removed {
            if let Some(moment) = self.moments.remove(&id) {
                let since = self.needs_me_since.remove(&id);
                self.index.remove_moment(&moment, since);
            }
            self.bodies.remove(&id);
            self.forget_surface(&id);
            changes.moments.insert(id);
        }
        self.index.remove_context(context_id, &context.participants);
        self.voice_transcripts.retain(|(cid, _), _| cid != context_id);
        self.collapsed_voice_transcripts.retain(|(cid, _)| cid != context_id);
        let calls: Vec<_> = self
            .calls
            .values()
            .filter(|c| &c.context_id == context_id)
            .map(|c| c.id.clone())
            .collect();
        for call in calls {
            self.calls.remove(&call);
            if self.call_translations.remove(&call).is_some()
                | self.call_translation_subtitles.remove(&call).is_some()
            {
                changes.call_translation.insert(call.clone());
            }
            changes.calls.insert(call);
        }
        if self.agent_progress.remove(context_id).is_some() {
            changes.agents = true;
        }
        Ok(())
    }

    /// Erases a moment from the store, its body, its indexes and its surface.
    fn remove_moment(&mut self, id: &MomentId, changes: &mut Changes) {
        if let Some(moment) = self.moments.remove(id) {
            let since = self.needs_me_since.remove(id);
            self.index.remove_moment(&moment, since);
            self.bodies.remove(id);
            self.scrub_moment_voice_transcript(&moment.context_id, id);
            self.forget_surface(id);
            changes.moments.insert(id.clone());
        }
    }

    fn toggle_moment_reaction(
        &mut self,
        moment_id: &MomentId,
        token: &str,
        remove: bool,
        changes: &mut Changes,
    ) {
        if token.is_empty() {
            return;
        }
        let Some(moment) = self.moments.get_mut(moment_id) else {
            return;
        };
        let reactions = match &mut moment.kind {
            MomentKind::Message(payload) if !payload.tombstone => &mut payload.reactions,
            MomentKind::AgentSurface(payload) => &mut payload.reactions,
            _ => return,
        };
        let mut changed = false;
        if remove {
            if let Some(pos) = reactions.iter().position(|r| r.token == token) {
                if reactions[pos].mine {
                    reactions[pos].mine = false;
                    reactions[pos].count = reactions[pos].count.saturating_sub(1);
                    changed = true;
                }
                if reactions[pos].count == 0 {
                    reactions.remove(pos);
                    changed = true;
                }
            }
        } else if let Some(existing) = reactions.iter_mut().find(|r| r.token == token) {
            if !existing.mine {
                existing.mine = true;
                existing.count = existing.count.saturating_add(1);
                changed = true;
            }
        } else {
            reactions.push(crate::ReactionCount { token: token.to_owned(), count: 1, mine: true });
            changed = true;
        }
        if changed {
            changes.moments.insert(moment_id.clone());
        }
    }

    fn update_surface_reactions(
        &mut self,
        moment_id: &MomentId,
        reactions: &[crate::ReactionCount],
        changes: &mut Changes,
    ) {
        if let Some(moment) = self.moments.get_mut(moment_id) {
            if let MomentKind::AgentSurface(payload) = &mut moment.kind
                && payload.reactions != reactions
            {
                payload.reactions = reactions.to_vec();
                changes.moments.insert(moment_id.clone());
            }
        } else if reactions.is_empty() {
            self.pending_surface_reactions.remove(moment_id);
        } else {
            self.pending_surface_reactions.insert(moment_id.clone(), reactions.to_vec());
        }
    }

    fn mark_voice_note_played(
        &mut self,
        context_id: &ContextId,
        moment_id: &MomentId,
        changes: &mut Changes,
    ) {
        self.voice_played.insert(moment_id.clone());
        if let Some(moment) = self.moments.get_mut(moment_id)
            && let MomentKind::Message(payload) = &mut moment.kind
            && !payload.voice_played
        {
            payload.voice_played = true;
            changes.moments.insert(moment_id.clone());
            changes.contexts.insert(context_id.clone());
        }
        if let Some(group_id) = crate::model::mls_group::group_of(context_id) {
            self.mls_mark_voice_played(group_id, moment_id, changes);
        }
    }

    pub(super) fn scrub_moment_voice_transcript(
        &mut self,
        context_id: &ContextId,
        moment_id: &MomentId,
    ) {
        self.collapsed_voice_transcripts.remove(&(context_id.clone(), moment_id.clone()));
        self.voice_transcripts.remove(&(context_id.clone(), moment_id.as_str().to_owned()));
        let dm_prefix = format!("msg:{}:", context_id.as_str());
        if let Some(wire_id) = moment_id.as_str().strip_prefix(&dm_prefix) {
            self.voice_transcripts.remove(&(context_id.clone(), wire_id.to_owned()));
        }
    }

    fn sync_payload_voice_transcript(
        &mut self,
        context_id: &ContextId,
        moment_id: &MomentId,
        payload: &mut crate::model::MessagePayload,
    ) {
        if payload.tombstone {
            payload.voice_transcript = None;
            self.scrub_moment_voice_transcript(context_id, moment_id);
            return;
        }
        if payload.voice_note.is_none() {
            return;
        }
        let dm_prefix = format!("msg:{}:", context_id.as_str());
        let wire_key = moment_id.as_str().strip_prefix(&dm_prefix).map(str::to_owned);
        if let Some(transcript) = payload.voice_transcript.as_deref() {
            self.voice_transcripts
                .insert((context_id.clone(), moment_id.as_str().to_owned()), transcript.clone());
            if let Some(wire) = wire_key {
                self.voice_transcripts.insert((context_id.clone(), wire), transcript.clone());
            }
        } else if let Some(cached) = self
            .voice_transcripts
            .get(&(context_id.clone(), moment_id.as_str().to_owned()))
            .or_else(|| {
                wire_key
                    .as_ref()
                    .and_then(|w| self.voice_transcripts.get(&(context_id.clone(), w.clone())))
            })
            .cloned()
        {
            payload.voice_transcript = Some(Box::new(cached));
        }
    }

    fn update_voice_transcript(
        &mut self,
        raw_context_id: &ContextId,
        message_id: &str,
        transcript: &crate::model::VoiceTranscriptView,
        changes: &mut Changes,
    ) {
        let trimmed_mid = message_id.trim();
        if raw_context_id.as_str().is_empty() || trimmed_mid.is_empty() {
            return;
        }
        let normalized_context = raw_context_id
            .as_str()
            .strip_prefix("group:")
            .map_or_else(|| raw_context_id.clone(), crate::model::mls_group::context_id);
        if let Some(group_id) = crate::model::mls_group::group_of(&normalized_context) {
            self.mls_update_voice_transcript(group_id, trimmed_mid, transcript, changes);
            return;
        }

        let direct_id = MomentId::new(trimmed_mid);
        let prefixed_id = MomentId::new(format!("msg:{}:{trimmed_mid}", normalized_context));
        let matched_id = if self.moments.contains_key(&direct_id) {
            Some(direct_id.clone())
        } else if self.moments.contains_key(&prefixed_id) {
            Some(prefixed_id.clone())
        } else {
            None
        };

        self.voice_transcripts
            .insert((normalized_context.clone(), trimmed_mid.to_owned()), transcript.clone());
        self.voice_transcripts.insert(
            (normalized_context.clone(), prefixed_id.as_str().to_owned()),
            transcript.clone(),
        );
        if let Some(mid) = &matched_id {
            self.voice_transcripts
                .insert((normalized_context.clone(), mid.as_str().to_owned()), transcript.clone());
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
                    && self
                        .collapsed_voice_transcripts
                        .remove(&(normalized_context.clone(), mid.clone()))
                {
                    changes.moments.insert(mid.clone());
                }
            }
        }
    }

    fn toggle_voice_transcript(
        &mut self,
        context_id: &ContextId,
        moment_id: &MomentId,
        changes: &mut Changes,
    ) {
        let Some(moment) = self.moments.get(moment_id) else {
            return;
        };
        if &moment.context_id != context_id {
            return;
        }
        let MomentKind::Message(payload) = &moment.kind else {
            return;
        };
        if payload.tombstone
            || !payload
                .voice_transcript
                .as_deref()
                .is_some_and(crate::model::VoiceTranscriptView::is_ready)
        {
            return;
        }
        let key = (context_id.clone(), moment_id.clone());
        if !self.collapsed_voice_transcripts.remove(&key) {
            self.collapsed_voice_transcripts.insert(key);
        }
        changes.moments.insert(moment_id.clone());
    }

    /// Bounded sliding-window eviction for inactive direct-message timelines:
    /// trims every non-MLS conversation other than `active` down to its newest
    /// `keep` moments (preserving `NeedsMe` and `InProgress` items).
    pub fn evict_inactive_dm_moments(
        &mut self,
        active: Option<&ContextId>,
        keep: usize,
    ) -> Vec<MomentId> {
        let mut to_evict = Vec::new();
        for (context_id, timeline) in &self.index.timeline {
            if Some(context_id) == active
                || context_id.as_str().starts_with(crate::mls_group::CONTEXT_PREFIX)
                || timeline.len() <= keep
            {
                continue;
            }
            let excess = timeline.len() - keep;
            let mut count = 0_usize;
            for (_, _, id) in timeline {
                if count >= excess {
                    break;
                }
                if self.moments.get(id).is_some_and(|m| {
                    !matches!(m.lifecycle, Lifecycle::NeedsMe | Lifecycle::InProgress)
                }) {
                    to_evict.push(id.clone());
                    count += 1;
                }
            }
        }
        let mut changes = Changes::default();
        for id in &to_evict {
            self.remove_moment(id, &mut changes);
        }
        to_evict
    }

    pub(super) fn add_moment(
        &mut self,
        at: Timestamp,
        moment: &Moment,
        changes: &mut Changes,
    ) -> Result<(), ApplyError> {
        if self.moments.contains_key(&moment.id) {
            return Err(ApplyError::DuplicateMoment(moment.id.clone()));
        }
        if !self.contexts.contains_key(&moment.context_id) {
            return Err(ApplyError::UnknownContext(moment.context_id.clone()));
        }
        if let MomentKind::AgentSurface(surface) = &moment.kind
            && self.surface_ids.contains_key(&surface.surface_id)
        {
            return Err(ApplyError::DuplicateSurface(surface.surface_id.clone()));
        }
        let mut stored = moment.clone();
        // A task moment follows its task.
        if let Some(lifecycle) = self.task_moment_lifecycle(&stored.kind) {
            stored.lifecycle = lifecycle;
        }
        let since = (stored.lifecycle == Lifecycle::NeedsMe).then_some(at);
        if let Some(since) = since {
            self.needs_me_since.insert(moment.id.clone(), since);
        }
        if let MomentKind::Message(payload) = &mut stored.kind {
            if self.voice_played.contains(&stored.id) {
                payload.voice_played = true;
            }
            let ctx_id = stored.context_id.clone();
            let mid = stored.id.clone();
            self.sync_payload_voice_transcript(&ctx_id, &mid, payload);
        }
        keep_body(&mut self.bodies, &stored.id, &mut stored.kind);
        self.track_surface(&moment.id, &stored.kind);
        self.index.add_moment(&stored, since);
        changes.moments.insert(moment.id.clone());
        if matches!(&stored.kind, MomentKind::Message(_) | MomentKind::AgentSurface(_))
            && self
                .participants
                .get(&stored.origin)
                .is_some_and(|p| p.kind == crate::model::ParticipantKind::Agent || p.ai_flag)
            && self
                .agent_progress
                .get(&stored.context_id)
                .is_some_and(|cur| cur.updated_at.0 <= 0 || stored.at >= cur.updated_at)
            && self.agent_progress.remove(&stored.context_id).is_some()
        {
            changes.contexts.insert(stored.context_id.clone());
            changes.agents = true;
        }
        if matches!(
            &stored.kind,
            MomentKind::Message(payload) if !payload.tombstone
        ) || matches!(&stored.kind, MomentKind::AgentSurface(_))
        {
            // New inbound or outbound content unhides a hidden thread while
            // strictly preserving `archived == true`.
            if let Some(ctx) = self.contexts.get_mut(&stored.context_id)
                && ctx.hidden
            {
                ctx.hidden = false;
                changes.contexts.insert(stored.context_id.clone());
            }
        }
        self.moments.insert(moment.id.clone(), stored);
        Ok(())
    }

    pub(super) fn update_moment(
        &mut self,
        at: Timestamp,
        moment_id: &MomentId,
        lifecycle: Option<Lifecycle>,
        kind: Option<&MomentKind>,
        changes: &mut Changes,
    ) -> Result<(), ApplyError> {
        let moment = self
            .moments
            .get_mut(moment_id)
            .ok_or_else(|| ApplyError::UnknownMoment(moment_id.clone()))?;
        // A task or call moment follows its task or call, not lifecycle
        // updates.
        let follows_task = match &moment.kind {
            MomentKind::TaskProgress(p) => self.tasks.contains_key(&p.task_id),
            MomentKind::Call(p) => self.calls.contains_key(&p.call_id),
            _ => false,
        };
        let next =
            if follows_task { moment.lifecycle } else { lifecycle.unwrap_or(moment.lifecycle) };
        // An outgoing message that failed may transition back to InProgress on
        // manual retry, or Done if a late delivery receipt confirms it.
        let message_retry = moment.lifecycle == Lifecycle::Failed
            && matches!(&moment.kind, MomentKind::Message(_))
            && match (next, kind) {
                (Lifecycle::InProgress, Some(MomentKind::Message(p))) => {
                    matches!(p.receipt, crate::Receipt::Sending)
                }
                (Lifecycle::Done, Some(MomentKind::Message(p))) => matches!(
                    p.receipt,
                    crate::Receipt::Sent | crate::Receipt::Delivered | crate::Receipt::Read
                ),
                _ => false,
            };
        if next != moment.lifecycle && !message_retry {
            check_transition(|| format!("moment {moment_id}"), moment.lifecycle, next)?;
        }
        if let Some(kind) = kind
            && mem::discriminant(kind) != mem::discriminant(&moment.kind)
            && !replaces_placeholder(&moment.kind, kind)
        {
            return Err(ApplyError::KindMismatch(moment_id.clone()));
        }
        if next != moment.lifecycle {
            let old_since = if next == Lifecycle::NeedsMe {
                self.needs_me_since.insert(moment_id.clone(), at)
            } else {
                self.needs_me_since.remove(moment_id)
            };
            let new_since = (next == Lifecycle::NeedsMe).then_some(at);
            self.index.change_lifecycle(moment, (moment.lifecycle, old_since), (next, new_since));
            moment.lifecycle = next;
        }
        if let Some(kind) = kind {
            let mut kind = kind.clone();
            let ctx_id = moment.context_id.clone();
            if let MomentKind::Message(payload) = &mut kind {
                if self.voice_played.contains(moment_id) {
                    payload.voice_played = true;
                }
                self.sync_payload_voice_transcript(&ctx_id, moment_id, payload);
            }
            keep_body(&mut self.bodies, moment_id, &mut kind);
            self.track_surface(moment_id, &kind);
            let moment = self
                .moments
                .get_mut(moment_id)
                .ok_or_else(|| ApplyError::UnknownMoment(moment_id.clone()))?;
            self.index.change_kind(moment_id, &moment.kind, &kind);
            moment.kind = kind;
        }
        changes.moments.insert(moment_id.clone());
        Ok(())
    }
}

/// Whether `new` is the message a stored "newer message type" placeholder
/// stands for (a supported reparse, or a delete): the one change of kind a
/// moment may make.
fn replaces_placeholder(old: &MomentKind, new: &MomentKind) -> bool {
    matches!(old, MomentKind::Fallback(p) if p.unsupported.is_some())
        && matches!(new, MomentKind::Message(_))
}

/// Moves a message's text into the body cache; the stored row keeps an
/// empty text (metadata only).
fn keep_body(bodies: &mut BodyCache, id: &MomentId, kind: &mut MomentKind) {
    if let MomentKind::Message(payload) = kind {
        bodies.insert(id, mem::take(&mut payload.text));
    }
}

/// Health implied by a probe: both services up is healthy, one is degraded.
fn probe_health(probe: &NodeProbe) -> NodeHealth {
    match (probe.gateway.ok, probe.relay.ok) {
        (true, true) => NodeHealth::Healthy,
        (true, false) | (false, true) => NodeHealth::Degraded,
        (false, false) => NodeHealth::Unreachable,
    }
}

fn check_transition(
    entity: impl FnOnce() -> String,
    from: Lifecycle,
    to: Lifecycle,
) -> Result<(), ApplyError> {
    if Lifecycle::can_transition(from, to) {
        Ok(())
    } else {
        Err(ApplyError::IllegalTransition { entity: entity(), from, to })
    }
}

#[cfg(test)]
mod evict_tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::event::EventEnvelope;
    use crate::ids::ParticipantId;
    use crate::model::{Context, ContextKind, MessagePayload};

    fn add_ctx(store: &mut Store, seq: &mut u64, id: &str, kind: ContextKind) {
        *seq += 1;
        store
            .apply(&EventEnvelope::new(
                *seq,
                Timestamp(1),
                DomainEvent::ContextUpserted(Context {
                    id: ContextId::new(id),
                    kind,
                    title: id.to_owned(),
                    participants: Vec::new(),
                    unread: 0,
                    last_activity: Some(Timestamp(1)),
                    muted: false,
                    archived: false,
                    hidden: false,
                    pinned: false,
                    pin_order: None,
                    disappearing_secs: None,
                    roles: BTreeMap::new(),
                    epoch: None,
                    preview: None,
                }),
            ))
            .expect("ctx");
    }

    fn add_msg(
        store: &mut Store,
        seq: &mut u64,
        ctx: &str,
        id: &str,
        at: i64,
        lifecycle: Lifecycle,
    ) {
        *seq += 1;
        store
            .apply(&EventEnvelope::new(
                *seq,
                Timestamp(at),
                DomainEvent::MomentAdded(Box::new(Moment {
                    journal: None,
                    order: None,
                    id: MomentId::new(id),
                    context_id: ContextId::new(ctx),
                    origin: ParticipantId::new("p-1"),
                    at: Timestamp(at),
                    kind: MomentKind::Message(MessagePayload {
                        text: format!("body-{id}"),
                        ..Default::default()
                    }),
                    lifecycle,
                })),
            ))
            .expect("msg");
    }

    #[test]
    fn evict_inactive_dm_moments_trims_inactive_dm_and_preserves_active_mls_and_in_progress() {
        let mut store = Store::new();
        let mut seq = 0;
        add_ctx(&mut store, &mut seq, "dm-active", ContextKind::Direct);
        add_ctx(&mut store, &mut seq, "dm-inactive", ContextKind::Direct);
        add_ctx(&mut store, &mut seq, "mls:g-1", ContextKind::MlsGroup);

        for i in 0..5_i64 {
            add_msg(&mut store, &mut seq, "dm-active", &format!("a-{i}"), i + 1, Lifecycle::Done);
            add_msg(&mut store, &mut seq, "mls:g-1", &format!("g-{i}"), i + 1, Lifecycle::Done);
        }
        // Inactive DM: oldest is InProgress (kept), next two are Done (evicted),
        // fourth is NeedsMe (kept), newest two are Done (kept when keep == 4? No, keep == 2).
        add_msg(&mut store, &mut seq, "dm-inactive", "i-0-prog", 1, Lifecycle::InProgress);
        add_msg(&mut store, &mut seq, "dm-inactive", "i-1-done", 2, Lifecycle::Done);
        add_msg(&mut store, &mut seq, "dm-inactive", "i-2-done", 3, Lifecycle::Done);
        add_msg(&mut store, &mut seq, "dm-inactive", "i-3-need", 4, Lifecycle::NeedsMe);
        add_msg(&mut store, &mut seq, "dm-inactive", "i-4-done", 5, Lifecycle::Done);
        add_msg(&mut store, &mut seq, "dm-inactive", "i-5-done", 6, Lifecycle::Done);

        let evicted = store.evict_inactive_dm_moments(Some(&ContextId::new("dm-active")), 3);
        assert_eq!(
            evicted,
            vec![MomentId::new("i-1-done"), MomentId::new("i-2-done"), MomentId::new("i-4-done")]
        );
        // Active DM and MLS group are completely untouched.
        assert_eq!(store.context_moments(&ContextId::new("dm-active")).count(), 5);
        assert_eq!(store.context_moments(&ContextId::new("mls:g-1")).count(), 5);
        // InProgress, NeedsMe, and newest Done survive in inactive DM.
        assert!(store.moment(&MomentId::new("i-0-prog")).is_some());
        assert!(store.moment(&MomentId::new("i-3-need")).is_some());
        assert!(store.moment(&MomentId::new("i-5-done")).is_some());
        assert!(store.moment(&MomentId::new("i-1-done")).is_none());
    }
}
