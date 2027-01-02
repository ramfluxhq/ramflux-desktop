// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Performing a scope's effects.
//!
//! Each effect is planned against the translator, then its requests run as
//! spawned futures on the scope's connection and the answer comes back to
//! the task, which translates it. A plan of several requests runs them in
//! order and stops at the first failure, reporting how many were applied.
//! Attachment jobs run step by step on their own (see `media`).
//! Request bodies are wiped after sending. A node lookup
//! that macOS Local Network privacy may have blocked is repeated a moment
//! later (see [`node_lookup`]).

use std::time::Duration;

use ramflux_desktop_core::{DomainEvent, Effect, EffectFailure, FailureCode, methods};
use serde_json::{Value, json};

use super::now;
use super::scope::{Internal, Link, Task};
use crate::bus::client::BusClient;
use crate::bus::{BusError, BusRequest, idempotency, wipe};
use crate::capabilities;
use crate::plan::fetch::Fetch;
use crate::plan::{Plan, plan, text};
use crate::translate::node_failures;
use crate::translate::reason::{key, keyed};

/// The creation requests whose `agent.operation.get` is in flight.
#[derive(Debug, Default)]
pub(super) struct ReadsInFlight(std::collections::HashSet<String>);

/// The card runtime calls in flight (at most one) and waiting behind it.
#[derive(Default)]
pub(super) struct CardCalls {
    pub(super) busy: bool,
    pub(super) queue: std::collections::VecDeque<(String, Value, Plan)>,
}

impl ReadsInFlight {
    /// Marks a read of `request_id` in flight. `false` when one already is:
    /// the new read is not sent.
    pub(super) fn start(&mut self, request_id: &str) -> bool {
        self.0.insert(request_id.to_owned())
    }

    /// Clears the mark once the read has answered (or failed).
    pub(super) fn finish(&mut self, request_id: &str) {
        self.0.remove(request_id);
    }
}

impl Task {
    pub(super) fn effect(&mut self, effect: Effect) {
        // The window's answer to the account code sheet never reaches the
        // daemon as a call: the code goes straight to the prompt in flight.
        let effect = match effect {
            Effect::SecretCall { method, secrets, .. }
                if method == ramflux_desktop_core::methods::APP_LOCK_CODE_ANSWER =>
            {
                self.answer_code(secrets);
                return;
            }
            other => other,
        };
        // Creation and recovery ceremonies run on a connection of their own
        // (the daemon ties a ceremony to its connection), never through the
        // multiplexed request connection.
        let effect = match super::custody::Step::of(effect) {
            Ok(step) => {
                let context = super::custody::Context {
                    #[cfg(feature = "test-support")]
                    phrase_handoff_gate: self.config.phrase_handoff_gate.clone(),
                    socket: self.config.socket_path.clone(),
                    credentials: self.config.credentials.clone(),
                    budget: self.config.deadlines.network,
                    internal: self.internal.clone(),
                    phrases: self.ceremonies.phrases.clone(),
                    audit: self.ceremonies.audit.clone(),
                };
                self.custody.send(step, &context);
                return;
            }
            Err(effect) => effect,
        };
        if let Some(method) = effect.method().filter(|m| super::gate::is_message_method(m))
            && !self.gate.is_open()
        {
            let context_id =
                effect.body().and_then(|body| self.translator.effect_context_id(method, body));
            let failure = EffectFailure {
                method: method.to_owned(),
                code: FailureCode::Daemon("SchemaGateClosed".to_owned()),
                message: key::SCHEMA_GATE_CLOSED.to_owned(),
                context_id,
            };
            self.emit(vec![DomainEvent::EffectFailed(failure)]);
            return;
        }
        if !self.found.calls
            && let Some(method) = effect.method().filter(|m| {
                capabilities::CALL_METHODS.contains(m)
                    || *m == ramflux_desktop_core::methods::CALL_SET_VIDEO
                    || *m == ramflux_desktop_core::methods::CALL_SET_TRANSLATION
            })
        {
            let context_id =
                effect.body().and_then(|body| self.translator.effect_context_id(method, body));
            let failure = EffectFailure {
                method: method.to_owned(),
                code: FailureCode::UnsupportedByBackend,
                message: capabilities::reason::CALLS.to_owned(),
                context_id,
            };
            self.emit(vec![DomainEvent::EffectFailed(failure)]);
            return;
        }
        if !self.found.call_video_transport
            && effect.method() == Some(ramflux_desktop_core::methods::CALL_SET_VIDEO)
        {
            let context_id = effect.body().and_then(|body| {
                self.translator
                    .effect_context_id(ramflux_desktop_core::methods::CALL_SET_VIDEO, body)
            });
            let failure = EffectFailure {
                method: ramflux_desktop_core::methods::CALL_SET_VIDEO.to_owned(),
                code: FailureCode::UnsupportedByBackend,
                message: capabilities::reason::CALL_VIDEO_TRANSPORT.to_owned(),
                context_id,
            };
            self.emit(vec![DomainEvent::EffectFailed(failure)]);
            return;
        }
        if self.found.requests_missing
            && let Some(method) =
                effect.method().filter(|m| capabilities::REQUEST_METHODS.contains(m))
        {
            let failure = EffectFailure {
                method: method.to_owned(),
                code: FailureCode::UnsupportedByBackend,
                message: capabilities::reason::CONTACT_REQUESTS.to_owned(),
                context_id: None,
            };
            self.emit(vec![DomainEvent::EffectFailed(failure)]);
            return;
        }
        if !self.found.backup
            && let Some(method) =
                effect.method().filter(|m| capabilities::BACKUP_METHODS.contains(m))
        {
            let failure = EffectFailure {
                method: method.to_owned(),
                code: FailureCode::UnsupportedByBackend,
                message: capabilities::reason::FULL_BACKUP.to_owned(),
                context_id: None,
            };
            self.emit(vec![DomainEvent::EffectFailed(failure)]);
            return;
        }
        if effect.method() == Some(methods::USERNAME_STATUS) {
            // A status read of this account's username: its answer settles a
            // claim that was still publishing (see `translate::username`).
            let operation_id =
                effect.body().and_then(|body| body["operation_id"].as_str()).map(str::to_owned);
            self.spawn_fetches(vec![Fetch::UsernameStatus(operation_id)]);
            return;
        }
        let planned = plan(self.scope.account(), effect, &self.translator);
        let (method, body) = (planned.method.clone(), planned.body.clone());
        if method == methods::APP_LOCK_CONFIGURE {
            // One configure at a time: a second one is refused while the first runs.
            let account = body["account_id"].as_str().map(ramflux_desktop_core::AccountId::new);
            if self.client.code_busy() {
                let failure = EffectFailure {
                    method: method.clone(),
                    code: FailureCode::Daemon("app_lock_busy".to_owned()),
                    message: key::APP_LOCK_BUSY.to_owned(),
                    context_id: None,
                };
                self.emit(vec![DomainEvent::EffectFailed(failure)]);
                return;
            }
            self.app_lock_code.begin(account);
        }
        self.translator.decision_sent(&method, &body);
        // A delete for everyone starts the daemon's PRX history erase; it is
        // kept so a failed erase can be retried under the same retry key.
        if method == methods::MESSAGE_DELETE
            && let Plan::Call { request, .. } = &planned.plan
            && let Some(erase) = crate::plan::message::EraseRequest::of(request)
        {
            self.translator.erase_sent(erase);
        }
        if method == ramflux_desktop_core::methods::USERNAME_RESOLVE {
            let events = crate::translate::username::lookup_started(self.scope.account());
            self.emit(events);
        }
        if matches!(
            method.as_str(),
            ramflux_desktop_core::methods::MESSAGE_VOICE_PLAYED
                | ramflux_desktop_core::methods::GROUP_VOICE_PLAYED
        ) {
            let events = self.translator.optimistic_voice_played(&body);
            self.emit(events);
        }
        if method == ramflux_desktop_core::methods::CONVERSATION_TRANSCRIBE_VOICE
            && !matches!(planned.plan, Plan::Refuse { .. })
        {
            let events = self.translator.optimistic_voice_transcribe(&body);
            self.emit(events);
        }
        let operation = match planned.plan {
            // A direct send is tracked by a local id (shown at once, resent
            // after a pre-acceptance refusal); an MLS `group.send` runs as a
            // plain call whose post comes back with the history.
            Plan::Call { request, refresh }
                if method == methods::SEND_MESSAGE
                    && (request.method == "conversation.send"
                        || request.body["message_id"].is_string()) =>
            {
                let tracking_id = match request.body["message_id"].as_str().map(str::to_owned) {
                    Some(id) => id,
                    None => match crate::plan::message::fresh_id("desk-msg-") {
                        Ok(id) => id,
                        Err(error) => {
                            let context_id = self.translator.effect_context_id(&method, &body);
                            self.emit(vec![DomainEvent::EffectFailed(EffectFailure {
                                method,
                                code: FailureCode::Daemon("InvalidArgument".to_owned()),
                                message: error,
                                context_id,
                            })]);
                            return;
                        }
                    },
                };
                if let Some(retry_moment) = body["retry_moment"].as_str() {
                    let context = ramflux_desktop_core::ContextId::new(text(&body, "context_id"));
                    self.translator.begin_retry(&context, retry_moment, &tracking_id);
                }
                self.start_send_with_id(tracking_id, body, request, refresh);
                return;
            }
            other => other,
        };
        match operation {
            Plan::Local => {
                let events = self.translator.local(&method, &body);
                if matches!(method.as_str(), methods::CONTEXT_PIN | methods::CONTEXT_UNPIN) {
                    self.persist_pins();
                }
                self.emit(events);
            }
            Plan::Refuse { .. } if crate::plan::card_session::is_card_method(&method) => {
                // A card call that cannot be sent is the card's own refusal;
                // a host event call is settled, so the card is not held.
                self.emit(crate::translate::card_session::not_sent(&method, &body));
            }
            Plan::Refuse { code, message } => {
                if method == ramflux_desktop_core::methods::CONVERSATION_TRANSCRIBE_VOICE {
                    let error_code = match &code {
                        FailureCode::Daemon(c) if !c.is_empty() => Some(c.clone()),
                        _ => Some(message),
                    };
                    let events = self.translator.voice_transcribe_failed_code(&body, error_code);
                    self.emit(events);
                } else {
                    let context_id = self.translator.effect_context_id(&method, &body);
                    self.emit(vec![DomainEvent::EffectFailed(EffectFailure {
                        method,
                        code,
                        message,
                        context_id,
                    })]);
                }
            }
            Plan::Media(job) => {
                if let crate::plan::media::Job::Import(ref import_job) = job {
                    // Explicit user Pull/Retry/Save promotes any silent auto-precache.
                    self.media_jobs.auto_precaching.remove(&import_job.object);
                }
                self.media(job);
            }
            Plan::CardImage(mut job) => {
                // The verified bytes are kept in the account's private media
                // folder; without one there is no image to show.
                match super::media::media_folder(&self.config, &job.account) {
                    Some(folder) => {
                        job.folder = folder;
                        self.spawn_operation(method, body, Plan::CardImage(job));
                    }
                    None => {
                        let failed = Err(BusError::daemon("card_image_unavailable", "no folder"));
                        self.emit(crate::translate::card_session::image_outcome(&body, &failed));
                    }
                }
            }
            Plan::Username(job) => {
                let events = crate::translate::username::claim_started(&job.account, &job.name);
                self.emit(events);
                // One claim runs at a time: a new one replaces the one before.
                self.cancel_username_claim();
                self.claim_job = self.spawn_operation(method, body, Plan::Username(job));
            }
            other if method == methods::USERNAME_RESOLVE => {
                // One lookup runs at a time: a new one replaces the one before.
                if let Some(job) = self.resolve_job.take() {
                    job.abort();
                }
                self.resolve_job = self.spawn_operation(method, body, other);
            }
            other => {
                // Card runtime calls run one at a time (a draft sent before a
                // press must land before the press), in the order they were made.
                if crate::plan::card_session::is_card_method(&method) {
                    if self.card_calls.busy {
                        self.card_calls.queue.push_back((method, body, other));
                        return;
                    }
                    self.card_calls.busy = true;
                }
                // The account's media (downloads, the outbox) is erased before
                // the daemon closes and removes the account: its downloads and
                // prepares are cancelled and its folder is marked so nothing
                // writes into it; it is erased again after a removal succeeds.
                if method == methods::ACCOUNT_REMOVE_LOCAL
                    && let Some(id) = body["account_id"].as_str().map(str::to_owned)
                {
                    self.remove_after_erasing(&id, method, body, other);
                    return;
                }
                if methods::is_mls_group(&method)
                    && let Some(started) = DomainEvent::mls_started(&method, &body)
                {
                    self.emit(vec![started]);
                }
                if method == methods::MLS_GROUP_AVATAR_GET
                    && let Some(group_id) = body["group_id"].as_str().filter(|s| !s.is_empty())
                {
                    let fetch = Fetch::GroupAvatar(group_id.to_owned());
                    if !self.read_recovery.running.contains_key(&fetch)
                        && !self.read_recovery.queued.contains(&fetch)
                    {
                        self.spawn_fetches(vec![fetch]);
                    }
                    return;
                }
                if method == methods::AGENT_APPROVAL_DECIDE {
                    let approval_id = text(&body, "approval_id");
                    if !approval_id.is_empty() {
                        self.translator.mark_approval_evicted(approval_id);
                        self.emit(vec![DomainEvent::AgentApprovalEvicted {
                            approval_id: approval_id.to_owned(),
                        }]);
                    }
                }
                self.spawn_operation(method, body, other);
            }
        }
    }

    /// The answer to an effect. `named` is the account the request's header
    /// named (`None` for a device-level request).
    pub(super) fn on_effect_done(
        &mut self,
        method: &str,
        body: &Value,
        named: Option<&ramflux_desktop_core::AccountId>,
        result: Result<Value, BusError>,
        refresh: Vec<Fetch>,
    ) {
        self.on_effect_done_with_op(method, body, (named, None), result, refresh);
    }

    pub(super) fn on_effect_done_with_op(
        &mut self,
        method: &str,
        body: &Value,
        (named, operation_id): (Option<&ramflux_desktop_core::AccountId>, Option<String>),
        result: Result<Value, BusError>,
        refresh: Vec<Fetch>,
    ) {
        if methods::is_mls_group(method) {
            let mut events = crate::translate::mls_group::outcome(method, body, &result);
            let avatar_fetches =
                self.translator.process_mls_avatar_events(&mut events, result.as_ref().ok());
            let media_events = self.translator.register_mls_events(&events);
            if !media_events.is_empty() {
                let mut combined = media_events;
                combined.append(&mut events);
                events = combined;
            }
            let lost = matches!(&result, Err(error) if error.is_connection_lost());
            self.emit(events);
            if !lost && !avatar_fetches.is_empty() {
                self.spawn_fetches(avatar_fetches);
            }
            if lost {
                self.lost();
            }
            return;
        }
        if method == methods::CARD_IMAGE_LOAD {
            // An image read runs beside the card calls (it may wait for a
            // fetch) and ends as the image, or as "Image unavailable".
            let events = crate::translate::card_session::image_outcome(body, &result);
            self.emit(events);
            return;
        }
        if crate::plan::card_session::is_card_method(method) {
            // Card replies are read as the runtime's own facts; a card call
            // never reads back and is never retried. The next queued card call
            // starts only now, so calls land in the order they were made.
            let events = crate::translate::card_session::outcome(method, body, &result);
            let lost = matches!(&result, Err(error) if error.is_connection_lost());
            self.emit(events);
            // A finished or refused approval reads the grants and the task
            // again, so the card follows what the daemon holds.
            if method == methods::CARD_APPROVAL_FINISH {
                self.spawn_fetches(refresh);
            }
            if lost {
                self.drop_card_calls();
            }
            self.next_card_call();
            if lost {
                self.lost();
            }
            return;
        }
        if method == methods::AGENT_OPERATION_GET {
            self.operations_in_flight.finish(text(body, "operation_id"));
        }
        // A removal that failed leaves the account's media folder writable.
        if method == methods::ACCOUNT_REMOVE_LOCAL
            && result.is_err()
            && let Some(id) = body["account_id"].as_str()
        {
            self.removal_ended(id, false);
        }
        if matches!(
            method,
            ramflux_desktop_core::methods::USERNAME_RESOLVE
                | ramflux_desktop_core::methods::USERNAME_CLAIM
        ) {
            // A username answer is shown where it was asked for; a claim that
            // was committed reads the username in force again.
            let committed =
                method == ramflux_desktop_core::methods::USERNAME_CLAIM && result.is_ok();
            if method == ramflux_desktop_core::methods::USERNAME_CLAIM {
                self.claim_job = None;
            } else {
                self.resolve_job = None;
            }
            // An answer queued before the lock lands after it: nothing is
            // published for a locked or lost account.
            if matches!(self.link, Link::Locked | Link::Lost) {
                return;
            }
            let events =
                crate::translate::username::outcome(self.scope.account(), method, body, &result);
            self.emit(events);
            if committed {
                self.spawn_fetches(vec![Fetch::UsernameStatus(None)]);
            }
            return;
        }
        if method.starts_with("account.") || method == methods::DEVICE_UNLINK_SELF {
            self.refresh_daemon();
        }
        match result {
            Ok(answer) => {
                let mut events = self.translator.effect_done(method, body, &answer, now());
                if matches!(method, methods::CONTEXT_PIN | methods::CONTEXT_UNPIN) {
                    self.persist_pins();
                }
                let mut refresh = refresh;
                if matches!(
                    method,
                    methods::CONVERSATION_NOTEPAD_GET | methods::CONVERSATION_SAVE_TO_NOTEPAD
                ) {
                    let notepad_cid =
                        answer["conversation_id"].as_str().filter(|s| !s.is_empty()).or_else(
                            || answer["conversation"]["id"].as_str().filter(|s| !s.is_empty()),
                        );
                    if let Some(cid) = notepad_cid {
                        let fetch_msgs = Fetch::Messages(ramflux_desktop_core::ContextId::new(cid));
                        if !refresh.contains(&fetch_msgs) {
                            refresh.push(fetch_msgs);
                        }
                    }
                }
                events.push(DomainEvent::EffectSucceeded { method: method.to_owned() });
                let pending_start = method == methods::CONVERSATION_START
                    && answer["delivery_state"].as_str() == Some("pending");
                if method == ramflux_desktop_core::methods::APP_LOCK_CONFIGURE {
                    let verified_code = self.app_lock_code.take_answer();
                    self.app_lock_code.finish();
                    if let Some(id) = body["account_id"].as_str() {
                        events.push(DomainEvent::AppLockCodeSheet {
                            account_id: ramflux_desktop_core::AccountId::new(id),
                            open: false,
                        });
                        let enabled =
                            answer["enabled"].as_bool().or_else(|| body["enabled"].as_bool());
                        let credentials = self.config.credentials.clone();
                        let scope = crate::local::scope_for_socket(&self.config.socket_path);
                        let account_id = id.to_owned();
                        if enabled == Some(true) {
                            if credentials.is_in_memory() {
                                let _ = credentials.delete(&scope, &account_id);
                            } else {
                                tokio::task::spawn_blocking(move || {
                                    if let Err(err) = credentials.delete(&scope, &account_id) {
                                        crate::local::app_log::warn(&format!(
                                            "stored account code not deleted when enabling app lock: {err}"
                                        ));
                                    }
                                });
                            }
                        } else if enabled == Some(false)
                            && let Some(secret) = verified_code
                        {
                            if credentials.is_in_memory() {
                                let _ = credentials.store(&scope, &account_id, &secret);
                            } else {
                                tokio::task::spawn_blocking(move || {
                                    if let Err(err) =
                                        credentials.store(&scope, &account_id, &secret)
                                    {
                                        crate::local::app_log::warn(&format!(
                                            "account code not saved when disabling app lock: {err}"
                                        ));
                                    }
                                });
                            }
                        }
                    }
                }
                if matches!(
                    method,
                    ramflux_desktop_core::methods::APP_LOCK_STATE
                        | ramflux_desktop_core::methods::APP_LOCK_CONFIGURE
                        | ramflux_desktop_core::methods::APP_LOCK_LOCK
                        | ramflux_desktop_core::methods::APP_LOCK_LIFECYCLE
                ) && let Some(id) = body["account_id"].as_str()
                {
                    let account_id = ramflux_desktop_core::AccountId::new(id);
                    let report = self.app_lock_watch.observe(
                        &account_id,
                        &answer,
                        tokio::time::Instant::now(),
                        crate::clock::since_boot(),
                    );
                    events.push(DomainEvent::AppLockReported { account_id, report });
                }
                if method == ramflux_desktop_core::methods::ACCOUNT_REMOVE_LOCAL
                    && let Some(id) = body["account_id"].as_str()
                {
                    let removed = answer["removed"].as_bool() == Some(true);
                    if removed {
                        self.account_removed(id);
                    }
                    self.removal_ended(id, removed);
                }
                if method == ramflux_desktop_core::methods::DEVICE_UNLINK_SELF
                    && let Some(id) = body["account_id"].as_str()
                    && (answer["unlinked"].as_bool() == Some(true)
                        || answer["local_erased"].as_bool() == Some(true))
                {
                    self.account_removed(id);
                }
                self.emit(events);
                if pending_start {
                    self.track_accepted_conversation_start(
                        body,
                        &answer,
                        operation_id,
                        refresh.clone(),
                    );
                }
                self.spawn_fetches(refresh);
                self.resolve_task_step(method, body, &answer);
                if method == ramflux_desktop_core::methods::ACCOUNT_LOCK
                    && self.scope.account().is_some()
                {
                    self.locked();
                }
            }
            // A refused acceptance of an identity change is the sheet's own
            // answer, never a status-strip failure; the status is read again.
            Err(error) if method == methods::IDENTITY_ACCEPT_CHANGE => {
                let participant =
                    ramflux_desktop_core::ParticipantId::new(text(body, "participant_id"));
                let attempted = Some(text(body, "new_anchor")).filter(|a| !a.is_empty());
                let events =
                    self.translator.identity_accept_refused(&participant, attempted, &error);
                self.emit(events);
                self.spawn_fetches(refresh);
                if error.is_connection_lost() {
                    self.lost();
                }
            }
            // The daemon does not know the watch's cursor: drop it and list
            // the roster again (no failure record; the listing brings a new
            // cursor, so the next watch is a fresh start, not a retry).
            Err(error) if crate::translate::agents::is_stale_cursor(method, &error) => {
                self.emit(vec![DomainEvent::AgentCursorReset]);
                self.spawn_fetches(vec![Fetch::AgentList]);
            }
            Err(error)
                if matches!(
                    method,
                    methods::PROFILE_AVATAR_SET | methods::PROFILE_AVATAR_REMOVE
                ) =>
            {
                let code = match &error {
                    crate::bus::BusError::Daemon { code, .. } => code.as_str(),
                    _ => "",
                };
                let key = ramflux_desktop_core::avatar_error_key(code).to_owned();
                self.emit(vec![DomainEvent::OwnAvatarFailed { error: key }]);
                if matches!(
                    code,
                    "avatar_conflict" | "avatar_operation_conflict" | "avatar_stale_authority"
                ) {
                    self.spawn_fetches(vec![Fetch::OwnAvatar]);
                }
                if error.is_connection_lost() {
                    self.lost();
                }
            }
            Err(error) => {
                if method == methods::AGENT_CATALOG && !error.is_connection_lost() {
                    // Still settle the agent roster even if PRX catalog lookup
                    // failed or hit backpressure so the roster does not stay stuck loading.
                    self.spawn_fetches(vec![Fetch::AgentList]);
                }
                if method == methods::AGENT_APPROVAL_DECIDE && !error.is_connection_lost() {
                    // If the approval or its backing task is already decided,
                    // expired, cancelled, or missing/orphaned, immediately evict
                    // it from the store and refresh approvals + grants so no
                    // zombie yellow banner ever stays stuck on screen.
                    if crate::translate::agents::should_evict_approval_on_error(&error) {
                        let approval_id = text(body, "approval_id");
                        if !approval_id.is_empty() {
                            self.translator.mark_approval_evicted(approval_id);
                            self.emit(vec![DomainEvent::AgentApprovalEvicted {
                                approval_id: approval_id.to_owned(),
                            }]);
                        }
                    }
                    self.spawn_fetches(vec![Fetch::AgentApprovals, Fetch::Grants]);
                }
                // On `account.reach.set` revision conflict, adopt the server's
                // reported mode & revision from `details` (or re-fetch).
                if method == methods::ACCOUNT_REACH_SET
                    && let BusError::Daemon { reason_code, details, .. } = &error
                    && reason_code.as_deref() == Some("reach_revision_conflict")
                {
                    if let Some(details) = details {
                        let synced = crate::translate::account::account_reach(details);
                        if !synced.is_empty() {
                            self.emit(synced);
                        } else {
                            self.spawn_fetches(vec![Fetch::AccountReach]);
                        }
                    } else {
                        self.spawn_fetches(vec![Fetch::AccountReach]);
                    }
                }
                // The typed refusal is read before the configure's sheet state
                // is reset: a dismissed sheet is a cancellation.
                let refusal = error
                    .code_refusal()
                    .filter(|_| {
                        matches!(
                            method,
                            ramflux_desktop_core::methods::APP_LOCK_CONFIGURE
                                | ramflux_desktop_core::methods::ACCOUNT_UNLOCK
                        )
                    })
                    .map(|refusal| self.code_refusal(refusal));
                // A configure that ends closes its code sheet, whatever the reason.
                if method == ramflux_desktop_core::methods::APP_LOCK_CONFIGURE {
                    self.app_lock_code.finish();
                    if let Some(id) = body["account_id"].as_str() {
                        self.emit(vec![DomainEvent::AppLockCodeSheet {
                            account_id: ramflux_desktop_core::AccountId::new(id),
                            open: false,
                        }]);
                    }
                }
                // A refused account code is shown as its typed refusal, never as a failure text.
                if let Some(refusal) = refusal
                    && let Some(id) = body["account_id"].as_str()
                {
                    let account = ramflux_desktop_core::AccountId::new(id);
                    let counted = matches!(
                        refusal,
                        ramflux_desktop_core::AppLockCodeRefusal::Wrong
                            | ramflux_desktop_core::AppLockCodeRefusal::RetryLater
                            | ramflux_desktop_core::AppLockCodeRefusal::Exhausted
                    );
                    let mut events = vec![DomainEvent::AppLockCodeRefused {
                        account_id: account.clone(),
                        refusal,
                    }];
                    // A wrong code's refusal carries the attempts left, counted
                    // after this attempt: shown at once, in place of the count
                    // read before it (which is dropped in any case).
                    let attempts = error.code_attempts();
                    if counted {
                        events.extend(self.translator.app_lock_code_refused(
                            &account,
                            attempts.map(|attempts| attempts.before_exhausted),
                        ));
                    }
                    self.emit(events);
                    // A wait or exhaustion the attempt started is not in the
                    // refusal: the lock state is read for it (it consumes no
                    // attempt). A wrong code with the counts and neither is
                    // complete as it is.
                    if counted
                        && !(refusal == ramflux_desktop_core::AppLockCodeRefusal::Wrong
                            && attempts.is_some_and(crate::bus::CodeAttempts::free))
                    {
                        self.spawn_fetches(vec![Fetch::AppLock(account)]);
                    }
                    self.spawn_fetches(refresh);
                    return;
                }
                // The app lock holds the account the request named closed: the
                // lock screen takes over, and the refusal is no failure to
                // report. A device-level request (restore from a backup) names
                // no account: the daemon refuses it while any account is
                // locked, which says nothing about this window's account, so
                // it is a failure shown where it was asked for.
                if let BusError::Daemon { code: refusal, .. } = &error
                    && refusal == "app_locked"
                {
                    let account = named.cloned().or_else(|| {
                        body["account_id"].as_str().map(ramflux_desktop_core::AccountId::new)
                    });
                    let attributed = account.is_some();
                    self.app_lock_refused(account);
                    if attributed {
                        return;
                    }
                }
                // A lifecycle the daemon did not answer leaves the account's lock
                // unknown: it stays closed until the account code opens it.
                if method == ramflux_desktop_core::methods::APP_LOCK_LIFECYCLE {
                    if let Some(id) = body["account_id"].as_str() {
                        let account = ramflux_desktop_core::AccountId::new(id);
                        self.app_lock_watch.unreadable(
                            &account,
                            self.config.reconnect_backoff,
                            tokio::time::Instant::now(),
                        );
                        let events = self.translator.app_lock_unreadable(&account);
                        self.emit(events);
                    }
                    if error.is_connection_lost() {
                        self.lost();
                    }
                    return;
                }
                let code = match &error {
                    BusError::Daemon { code, .. } => FailureCode::Daemon(code.clone()),
                    BusError::Transport(_) => FailureCode::Transport,
                    BusError::Timeout => FailureCode::Timeout,
                };
                // A refused configure is shown with the daemon's reason code.
                // An unlock the daemon refuses for the account code is marked with
                // its reason (`invalid_argument`); other refusals keep their text.
                let message = match &error {
                    // The account code (or another local credential) was not
                    // given: cancelled or refused at the prompt.
                    error if crate::translate::credential_input_refused(error) => {
                        crate::translate::reason::key::CREDENTIAL_INPUT_REFUSED.to_owned()
                    }
                    BusError::Daemon { reason_code: Some(reason), .. }
                        if method == ramflux_desktop_core::methods::APP_LOCK_CONFIGURE
                            || method == ramflux_desktop_core::methods::DEVICE_UNLINK_SELF
                            || (method == ramflux_desktop_core::methods::ACCOUNT_UNLOCK
                                && reason == "invalid_argument") =>
                    {
                        reason.clone()
                    }
                    _ => self
                        .translator
                        .request_failure(method, body, &error)
                        .unwrap_or_else(|| self.translator.failure_message(method, &error)),
                };
                let mut refresh = refresh;
                let closed = self.translator.effect_failed(method, body, &code, &message, now());
                if !closed.is_empty()
                    && matches!(method, methods::GRANT_APPROVE | methods::GRANT_DENY)
                {
                    let approvals =
                        crate::plan::fetch::Fetch::first(crate::plan::fetch::Paged::Approvals);
                    if !refresh.contains(&approvals) {
                        refresh.push(approvals);
                    }
                    let grant_id = ramflux_desktop_core::GrantId::new(text(body, "grant_id"));
                    if let Some((ctx, task_id)) = self.translator.grant_task_target(&grant_id) {
                        let task_fetch = crate::plan::fetch::Fetch::Task(ctx, task_id);
                        if !refresh.contains(&task_fetch) {
                            refresh.push(task_fetch);
                        }
                    }
                }
                if is_home_profile_stale(&error, &message) {
                    self.auto_probe_home_node();
                }
                // A refused update request is answered in its surface, next
                // to the button, and a refused task request on its task, next
                // to the controls that sent it; neither is a status-strip
                // error as well.
                let on_task = self.translator.task_refused(method, body, &code, &message);
                let on_voice =
                    if method == ramflux_desktop_core::methods::CONVERSATION_TRANSCRIBE_VOICE {
                        self.translator.voice_transcribe_refused(body, &error)
                    } else {
                        Vec::new()
                    };
                let mut events = if method == ramflux_desktop_core::methods::SURFACE_REQUEST_RESYNC
                    || (method == ramflux_desktop_core::methods::AGENT_CATALOG
                        && is_account_backpressure(&error))
                    || (method == ramflux_desktop_core::methods::AURA_HOST_MANAGE
                        && crate::translate::text(body, "action") == "status"
                        && is_unknown_method(&error))
                    || (matches!(
                        method,
                        ramflux_desktop_core::methods::MESSAGE_VOICE_PLAYED
                            | ramflux_desktop_core::methods::GROUP_VOICE_PLAYED
                    ) && is_unknown_method(&error))
                {
                    Vec::new()
                } else if !on_voice.is_empty() {
                    on_voice
                } else if on_task.is_empty() {
                    let context_id = self.translator.effect_context_id(method, body);
                    let failure =
                        EffectFailure { method: method.to_owned(), code, message, context_id };
                    vec![DomainEvent::EffectFailed(failure)]
                } else {
                    on_task
                };
                if method == ramflux_desktop_core::methods::AURA_HOST_MANAGE {
                    if crate::translate::text(body, "action") == "models" {
                        events.push(DomainEvent::AuraModelsChecked(
                            crate::translate::agents::aura_models_refusal(body, &error),
                        ));
                    } else {
                        events.push(DomainEvent::AuraHostUpdated(
                            crate::translate::agents::aura_host_refusal(&error),
                        ));
                    }
                }
                if method == ramflux_desktop_core::methods::CALL_SET_TRANSLATION {
                    events.extend(crate::translate::calls::call_translation_refused(body, &error));
                }
                // A failed runtime action ends in the status the panel
                // follows: the refusal, carrying the action's number.
                if method == crate::plan::agents::RUNTIME_METHOD {
                    let nonce = body["nonce"].as_u64().unwrap_or_default();
                    events.push(DomainEvent::AgentHostUpdated(
                        crate::translate::agents::host_refusal(
                            &error,
                            crate::translate::text(body, "action"),
                            nonce,
                        ),
                    ));
                }
                if self.scope.account().is_none()
                    && let Some(id) = body["local_account_id"].as_str()
                {
                    events.extend(Self::networking_failures(
                        &events,
                        &ramflux_desktop_core::AccountId::new(id),
                    ));
                }
                events.extend(closed);
                self.emit(events);
                // What applied before a failure is read back.
                self.spawn_fetches(refresh);
                if error.is_connection_lost() {
                    self.lost();
                }
            }
        }
    }
}

impl Task {
    /// After the grant flow decided an approval a task step waits on, sends
    /// the requester's resolution of that step (the task records the
    /// decision; the grant alone authorizes the tool). It names the
    /// decision id the grant flow answered (the original MCP decision);
    /// the approval id when the answer names none (the daemon accepts a
    /// scoped approval id and canonicalizes it).
    fn resolve_task_step(&mut self, method: &str, body: &Value, answer: &Value) {
        if body["retry"] == true {
            // The same decision sent again: the step was resolved with it.
            return;
        }
        let approved = match method {
            ramflux_desktop_core::methods::GRANT_APPROVE => true,
            ramflux_desktop_core::methods::GRANT_DENY => false,
            _ => return,
        };
        let grant = ramflux_desktop_core::GrantId::new(crate::plan::text(body, "grant_id"));
        let decision = answer["decision_id"].as_str().filter(|d| !d.is_empty());
        if let Some(resolution) = self.translator.task_resolution(&grant, approved, decision) {
            self.effect(Effect::Call {
                method: ramflux_desktop_core::methods::TASK_RESOLVE.to_owned(),
                body: resolution,
            });
        }
    }
}

/// Performs a plan that talks to the daemon; returns its result and the
/// reads that follow it.
async fn perform(
    client: &BusClient,
    plan: Plan,
    local_network_retries: &[Duration],
    has_account: bool,
) -> (Result<Value, BusError>, Vec<Fetch>) {
    match plan {
        Plan::Call { request, refresh } if is_node_lookup(&request.method) => {
            (node_lookup(client, request, local_network_retries).await, refresh)
        }
        Plan::Call { request, refresh } => {
            const BACKOFF: [Duration; 3] = [
                Duration::from_millis(350),
                Duration::from_millis(700),
                Duration::from_millis(1_400),
            ];
            let retry_backpressure = request.method == methods::AGENT_CATALOG;
            let mut attempt = 0;
            let mut result = loop {
                let res = client.call(&request).await;
                if retry_backpressure
                    && res.as_ref().is_err_and(is_account_backpressure)
                    && let Some(&wait) = BACKOFF.get(attempt)
                {
                    attempt += 1;
                    tokio::time::sleep(wait).await;
                    continue;
                }
                break res;
            };
            if result.as_ref().is_err_and(is_presence_required)
                && let Some(reference) = presence_reference_of(&request)
            {
                let note_req = BusRequest::new(
                    request.account.as_deref(),
                    "account",
                    "account.presence.note",
                    json!({ "reference": reference }),
                );
                if let Ok(note) = client.call(&note_req).await
                    && let Some(proof) =
                        note.get("presence_proof").and_then(Value::as_str).filter(|s| !s.is_empty())
                {
                    let mut with_proof = request.body.clone();
                    with_proof["presence_proof"] = json!(proof);
                    let mut retry_req = BusRequest::new(
                        request.account.as_deref(),
                        request.sdk_api,
                        request.method.clone(),
                        with_proof,
                    );
                    if request.operation_id.is_some()
                        && let Ok(key) = idempotency::fresh_key()
                    {
                        retry_req = retry_req.with_operation_id(key);
                    }
                    result = client.call(&retry_req).await;
                    wipe(retry_req.body);
                }
            }
            wipe(request.body);
            (result, refresh)
        }
        Plan::Calls { requests, refresh } => (in_order(client, requests).await, refresh),
        Plan::CardImage(job) => (super::card_image::load(client, &job).await, Vec::new()),
        Plan::GroupAvatarSet(job) => (perform_group_avatar_set(client, *job).await, Vec::new()),
        Plan::PrxHost { action, provider, model, key, confirmed_path } => {
            let result =
                crate::prx_host::run(action, &provider, &model, key, confirmed_path.as_deref())
                    .await;
            let refresh =
                if action == ramflux_desktop_core::AgentRuntimeAction::Status && has_account {
                    vec![Fetch::AgentCatalog]
                } else {
                    Vec::new()
                };
            (result, refresh)
        }
        Plan::Diagnostics { path } => (write_diagnostics(client, &path).await, Vec::new()),
        Plan::Username(job) => (super::username::claim(client, *job).await, Vec::new()),
        Plan::Local | Plan::Refuse { .. } | Plan::Media(_) => (Ok(Value::Null), Vec::new()),
    }
}

/// The account a plan's request header names; `None` for a device-level
/// request, or a plan that sends none.
fn header_account(plan: &Plan) -> Option<ramflux_desktop_core::AccountId> {
    let account = match plan {
        Plan::Call { request, .. } => request.account.clone(),
        Plan::Calls { requests, .. } => requests.first().and_then(|r| r.account.clone()),
        Plan::Username(job) => Some(job.account.clone()),
        Plan::GroupAvatarSet(job) => Some(job.account.clone()),
        _ => None,
    };
    account.map(ramflux_desktop_core::AccountId::new)
}

fn is_node_lookup(method: &str) -> bool {
    matches!(method, methods::NODE_ADD | methods::NODE_PROBE)
}

fn is_account_backpressure(error: &BusError) -> bool {
    matches!(
        error,
        BusError::Daemon { code, reason_code, .. }
            if code == "AccountCommandBackpressure"
                || code == "account_command_backpressure"
                || reason_code.as_deref() == Some("account_command_backpressure")
    )
}

fn is_unknown_method(error: &BusError) -> bool {
    matches!(
        error,
        BusError::Daemon { code, reason_code, message, .. }
            if code == "UnknownMethod"
                || code == "unknown_method"
                || reason_code.as_deref() == Some("unknown_method")
                || message.contains("unknown method")
                || message.contains("unknown_method")
    )
}

fn is_presence_required(error: &BusError) -> bool {
    matches!(
        error,
        BusError::Daemon { code, reason_code, message, .. }
            if code == "presence_required"
                || reason_code.as_deref() == Some("presence_required")
                || message.contains("presence_required")
    )
}

fn presence_reference_of(request: &BusRequest) -> Option<String> {
    match request.method.as_str() {
        "agent.approval.decide" if request.body["decision"].as_str() == Some("approved") => {
            request.body["approval_id"].as_str().filter(|s| !s.is_empty()).map(str::to_owned)
        }
        "grant.approve" | "mcp.approval.decide" => request.body["approval_id"]
            .as_str()
            .or_else(|| request.body["grant_id"].as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        "task.accept" => {
            request.body["task_id"].as_str().filter(|s| !s.is_empty()).map(str::to_owned)
        }
        _ => None,
    }
}

fn is_home_profile_stale(error: &BusError, mapped_message: &str) -> bool {
    mapped_message == crate::translate::reason::key::CONTACT_HOME_STALE
        || matches!(
            error,
            BusError::Daemon { code, reason_code, message, .. }
                if code == "home_profile_stale"
                    || reason_code.as_deref() == Some("home_profile_stale")
                    || message.contains("home_profile_stale")
        )
}

impl Task {
    fn auto_probe_home_node(&mut self) {
        let Some(node_id) = self
            .scope
            .account()
            .and_then(|id| self.translator.home_node_id(id))
            .filter(|n| !n.is_empty())
        else {
            return;
        };
        let client = self.client.clone();
        let internal = self.internal.clone();
        let retries: Vec<Duration> = self
            .config
            .local_network_retry_ms
            .iter()
            .take_while(|ms| **ms > 0)
            .map(|ms| Duration::from_millis(u64::from(*ms)))
            .collect();
        tokio::spawn(async move {
            let body = json!({ "node_id": node_id });
            let req = BusRequest::new(None, "node", "node.probe", body.clone());
            let result = node_lookup(&client, req, &retries).await;
            let _ = internal.send(Internal::EffectDone {
                method: methods::NODE_PROBE.to_owned(),
                body,
                named: None,
                operation_id: None,
                result,
                refresh: vec![Fetch::NodeList],
                code_arm: None,
            });
        });
    }
}

/// A node lookup, repeated after each of `retries` while it fails the way
/// a macOS Local Network privacy block does (see
/// [`node_failures::may_be_local_network_block`]): the blocked attempt is
/// what makes the system refresh its record of the app or show its prompt,
/// so the next one goes through. A repeat is a new attempt, so a mutating
/// lookup gets a fresh retry key (the failed one is never replayed). A node
/// lookup carries no secrets.
async fn node_lookup(
    client: &BusClient,
    request: BusRequest,
    retries: &[Duration],
) -> Result<Value, BusError> {
    let mut result = client.call(&request).await;
    for wait in retries {
        match &result {
            Err(error) if node_failures::may_be_local_network_block(&error.message()) => {}
            _ => break,
        }
        tokio::time::sleep(*wait).await;
        let mut again = BusRequest::new(
            request.account.as_deref(),
            request.sdk_api,
            request.method.clone(),
            request.body.clone(),
        );
        if request.operation_id.is_some() {
            match idempotency::fresh_key() {
                Ok(key) => again = again.with_operation_id(key),
                Err(_) => break,
            }
        }
        result = client.call(&again).await;
    }
    wipe(request.body);
    result
}

/// Runs `requests` in order; the first failure stops the rest. A failure
/// after some applied says how many.
async fn in_order(client: &BusClient, requests: Vec<BusRequest>) -> Result<Value, BusError> {
    let total = requests.len();
    let mut last = Value::Null;
    for (done, request) in requests.into_iter().enumerate() {
        let result = client.call(&request).await;
        wipe(request.body);
        match result {
            Ok(answer) => last = answer,
            Err(BusError::Daemon {
                code,
                message,
                reason_code,
                details,
                cause,
                code_attempts,
                retry_after_ms,
            }) if done > 0 => {
                let (done, total) = (done.to_string(), total.to_string());
                let message = keyed(
                    key::PARTIAL,
                    &[("done", &done), ("total", &total), ("reason", &message)],
                );
                return Err(BusError::Daemon {
                    code,
                    message,
                    reason_code,
                    details,
                    cause,
                    code_attempts,
                    retry_after_ms,
                });
            }
            Err(error) => return Err(error),
        }
    }
    Ok(last)
}

async fn write_diagnostics(client: &BusClient, path: &str) -> Result<Value, BusError> {
    let status = client.call(&Fetch::DaemonStatus.request(None)).await?;
    let nodes = client.call(&Fetch::NodeList.request(None)).await?;
    let text = crate::diagnostics::bundle(&status, &nodes);
    std::fs::write(path, text).map_err(|error| BusError::daemon("io", error.to_string()))?;
    Ok(json!({ "path": path }))
}

fn hex_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Center-crops & downscales `job.path` to a static square sRGB PNG (`64..=512 px`,
/// `<= 40,960 B`, EXIF/metadata stripped), stages it via `attachment.prepare.*`
/// (`kind: "group"`), and calls `group.avatar.set { "group_id", "image": "<prepare_id>" }`.
async fn perform_group_avatar_set(
    client: &BusClient,
    job: crate::plan::mls_group::GroupAvatarJob,
) -> Result<Value, BusError> {
    let source_path = std::path::PathBuf::from(&job.path);
    let encoded = tokio::task::spawn_blocking(move || {
        crate::importer::avatar::encode_square_avatar_png_with_edge(&source_path)
    })
    .await
    .map_err(|e| BusError::daemon("avatar_invalid_image", e.to_string()))?;
    let (png_bytes, edge) = match encoded {
        Ok(pair) => pair,
        Err(err) => {
            let code = if err.contains("maximum size") {
                "avatar_too_large"
            } else {
                "avatar_invalid_image"
            };
            return Err(BusError::daemon(code, err));
        }
    };

    // Pin attachment authority if not already pinned (`duplicate_operation` or
    // unmocked `UnknownMethod` in minimal FakeBus harnesses is non-fatal).
    let enable_req = BusRequest::new(
        Some(&job.account),
        "account",
        "attachment.enable",
        json!({ "from_node": true }),
    );
    match client.call(&enable_req).await {
        Ok(_) => {}
        Err(error)
            if error.reason_code() == Some("duplicate_operation")
                || error.message().contains("duplicate_operation")
                || is_unknown_method(&error) => {}
        Err(error) => return Err(error),
    }

    let op_id = idempotency::fresh_key().map_err(|e| BusError::daemon("internal", e))?;
    let begin_req = BusRequest::new(
        Some(&job.account),
        "account",
        "attachment.prepare.begin",
        json!({
            "operation_id": format!("{op_id}:avatar"),
            "kind": "group",
            "group_id": job.group_id,
            "file_name": "group-avatar.png",
            "mime": "image/png",
        }),
    );
    let begun = client.call(&begin_req).await?;
    let prepare_id = begun["prepare_id"].as_str().unwrap_or_default().to_owned();
    if prepare_id.is_empty() {
        return Err(BusError::daemon("layout_invalid", "prepare_id missing"));
    }
    let generation = begun["generation"].as_u64().unwrap_or(1);
    let max_chunk = begun["max_chunk"]
        .as_u64()
        .and_then(|c| usize::try_from(c).ok())
        .filter(|&c| c > 0)
        .map_or(crate::plan::media::CHUNK, |c| c.min(crate::plan::media::CHUNK));

    if begun["state"].as_str().unwrap_or("accepting") == "accepting" {
        let accepted = begun["accepted_through"].as_u64().unwrap_or(0);
        let mut digester = ramflux_sdk::PlaintextDigester::new();
        let mut offset = 0_u64;
        for slice in png_bytes.chunks(max_chunk) {
            digester.update(slice);
            let end = offset + slice.len() as u64;
            if end > accepted {
                let skip = usize::try_from(accepted.saturating_sub(offset)).unwrap_or(0);
                let start = offset + skip as u64;
                let chunk_req = BusRequest::new(
                    Some(&job.account),
                    "account",
                    "attachment.prepare.chunk",
                    json!({
                        "prepare_id": prepare_id,
                        "generation": generation,
                        "offset": start,
                        "data_base64": ramflux_protocol::encode_base64url(&slice[skip..]),
                    }),
                );
                let res = client.call(&chunk_req).await;
                wipe(chunk_req.body);
                if let Err(err) = res {
                    let cancel_req = BusRequest::new(
                        Some(&job.account),
                        "account",
                        "attachment.prepare.cancel",
                        json!({ "prepare_id": prepare_id, "generation": generation }),
                    );
                    let _ = client.call(&cancel_req).await;
                    return Err(err);
                }
            }
            offset = end;
        }

        let finish_req = BusRequest::new(
            Some(&job.account),
            "account",
            "attachment.prepare.finish",
            json!({
                "prepare_id": prepare_id,
                "generation": generation,
                "plaintext_length": png_bytes.len() as u64,
                "plaintext_digest": hex_bytes(&digester.finalize()),
                "width": edge,
                "height": edge,
            }),
        );
        if let Err(err) = client.call(&finish_req).await {
            let cancel_req = BusRequest::new(
                Some(&job.account),
                "account",
                "attachment.prepare.cancel",
                json!({ "prepare_id": prepare_id, "generation": generation }),
            );
            let _ = client.call(&cancel_req).await;
            return Err(err);
        }
    }

    let mut set_req = BusRequest::new(
        Some(&job.account),
        "group",
        "group.avatar.set",
        json!({
            "group_id": job.group_id,
            "image": prepare_id,
        }),
    );
    if let Ok(set_op) = idempotency::fresh_key() {
        set_req = set_req.with_operation_id(set_op);
    }
    let res = client.call(&set_req).await;
    wipe(set_req.body);
    res
}

impl Task {
    /// What a creation or recovery step came to: the account it opened is
    /// recorded first (so the account list the translator keeps agrees with
    /// the ceremony's end), then the ceremony's events.
    /// The daemon removed `id` from this device: its read plan ends and the
    /// desktop's private media folder, stored credential, settings entries
    /// (pins, stream cursors, name changes, agent creations), and local PRX
    /// runtime are torn down (best effort, off the bridge task).
    pub(super) fn account_removed(&mut self, id: &str) {
        let account = ramflux_desktop_core::AccountId::new(id);
        self.app_lock_watch.forget(&account);
        let credentials = self.config.credentials.clone();
        let in_memory = credentials.is_in_memory();
        let scope = crate::local::scope_for_socket(&self.config.socket_path);
        let removed_id = id.to_owned();
        if in_memory {
            let _ = credentials.delete(&scope, &removed_id);
        } else {
            tokio::task::spawn_blocking(move || {
                if let Err(err) = credentials.delete(&scope, &removed_id) {
                    crate::local::app_log::warn(&format!(
                        "stored account code of a removed account not erased: {err}"
                    ));
                }
            });
            // Stop only the Ramflux-managed PRX runtime when a custodian
            // account is removed, unlinked, or remotely deleted so hosted
            // agents do not keep running for a wiped account without touching
            // an external standalone `~/.openprx` daemon.
            tokio::spawn(async {
                let _ = crate::prx_host::stop_managed().await;
            });
        }
        if let Some(path) = self.config.settings_path.clone() {
            tokio::task::spawn_blocking(move || {
                let dropped = crate::local::settings_file::update(&path, |settings| {
                    settings.pinned.remove(&account);
                    settings.agent_creations.remove(&account);
                    for cursors in settings.stream_cursors.values_mut() {
                        cursors.remove(&account);
                    }
                    for names in settings.name_changes.values_mut() {
                        names.remove(&account);
                    }
                    settings.stream_cursors.retain(|_, cursors| !cursors.is_empty());
                    settings.name_changes.retain(|_, names| !names.is_empty());
                });
                if dropped.is_err() {
                    crate::local::app_log::warn("settings of a removed account not erased");
                }
            });
        }
        if let Some(folder) = super::media::media_folder(&self.config, id) {
            tokio::task::spawn_blocking(move || {
                if let Err(error) = std::fs::remove_dir_all(&folder)
                    && error.kind() != std::io::ErrorKind::NotFound
                {
                    crate::local::app_log::warn("media folder of a removed account not erased");
                }
            });
        }
    }

    pub(super) fn on_custody(&mut self, outcome: super::custody::Outcome) {
        let super::custody::Outcome { events, account, refresh } = outcome;
        let mut all = account
            .map(|opened| self.translator.native_account_opened(&opened))
            .unwrap_or_default();
        all.extend(events);
        self.emit(all);
        self.spawn_fetches(refresh);
    }
}

impl Task {
    /// Runs one planned call off the bridge task; its answer comes back as
    /// `EffectDone`.
    /// Starts a removal whose account's media was erased first.
    pub(super) fn spawn_removal(&mut self, method: String, body: Value, other: Plan) {
        self.spawn_operation(method, body, other);
    }

    fn spawn_operation(
        &mut self,
        method: String,
        body: Value,
        other: Plan,
    ) -> Option<tokio::task::AbortHandle> {
        // One creation's status is read at a time: a read due while
        // the previous one is in flight waits for its answer (the next tick).
        if method == methods::AGENT_OPERATION_GET
            && !self.operations_in_flight.start(text(&body, "operation_id"))
        {
            return None;
        }
        let client = self.client.clone();
        // A configure holds the gate while it runs; only a weakening one may
        // be answered with the account code. A refused arm (another configure
        // holds the gate) leaves the prompt refused.
        let code_arm = (method == methods::APP_LOCK_CONFIGURE)
            .then(|| {
                let account =
                    body["account_id"].as_str().map(ramflux_desktop_core::AccountId::new)?;
                let prompt = self.translator.app_lock_weakens(
                    &account,
                    body["enabled"].as_bool().unwrap_or(false),
                    body["timeout_ms"].as_u64().unwrap_or(0),
                );
                client.arm_code(account, prompt).ok().flatten()
            })
            .flatten();
        let named = header_account(&other);
        let operation_id = match &other {
            Plan::Call { request, .. } => request.operation_id.clone(),
            _ => None,
        };
        let credential_save = self.pending_credential_save(&method, &body, &other);
        let credentials = self.config.credentials.clone();
        let credential_scope = crate::local::scope_for_socket(&self.config.socket_path);
        let job_link = self.job_link.clone();
        let internal = self.internal.clone();
        let retries: Vec<Duration> = self
            .config
            .local_network_retry_ms
            .iter()
            .take_while(|ms| **ms > 0)
            .map(|ms| Duration::from_millis(u64::from(*ms)))
            .collect();
        let has_account = self.scope.account().is_some();
        let task = tokio::spawn(async move {
            // Disarmed when the configure ends, however it ends: with its
            // answer, once the bridge has handled it (so a configure that
            // follows finds the gate free only after the record is reset),
            // or with this future if it is aborted or never answered.
            let code_arm = code_arm;
            let (result, refresh) = match other {
                // Taken only from the attended job connection.
                Plan::Call { request, refresh }
                    if crate::bus::jobs::REQUESTS.contains(&request.method.as_str()) =>
                {
                    (job_link.call(&request).await, refresh)
                }
                other => perform(&client, other, &retries, has_account).await,
            };
            if result.is_ok()
                && let Some((account_id, secret)) = credential_save
            {
                let _ = tokio::task::spawn_blocking(move || {
                    if let Err(err) = credentials.store(&credential_scope, &account_id, &secret) {
                        crate::local::app_log::warn(&format!(
                            "account code not saved to credential store: {err}"
                        ));
                    }
                })
                .await;
            }
            let _ = internal.send(Internal::EffectDone {
                method,
                body,
                named,
                operation_id,
                result,
                refresh,
                code_arm,
            });
        });
        Some(task.abort_handle())
    }

    /// Extracts a zeroizing credential update to persist to [`CredentialStore`]
    /// only if the corresponding request succeeds.
    ///
    /// - On `account.unlock` with App Lock explicitly off and no cached entry,
    ///   saves the verified code so future launches auto-unlock cleanly.
    /// - On `account.passphrase.rotate` while App Lock is off and a stored
    ///   credential exists, updates the stored code to the rotated value.
    fn pending_credential_save(
        &self,
        method: &str,
        body: &Value,
        plan: &Plan,
    ) -> Option<(String, ramflux_desktop_core::SecretInput)> {
        let Plan::Call { request, .. } = plan else { return None };
        let scope = crate::local::scope_for_socket(&self.config.socket_path);
        let find_secret = |field: &str| {
            request.secrets.iter().find_map(|(name, value)| match value {
                crate::bus::SecretField::Text(secret) if *name == field && !secret.is_empty() => {
                    Some(ramflux_desktop_core::SecretInput::new(secret.expose().to_owned()))
                }
                _ => None,
            })
        };
        if method == methods::ACCOUNT_UNLOCK {
            let id = body["account_id"].as_str()?;
            let account = ramflux_desktop_core::AccountId::new(id);
            if self.translator.app_lock_enabled(&account) == Some(false)
                && self.config.credentials.cached_present(&scope, id) != Some(true)
            {
                return find_secret("passphrase").map(|secret| (id.to_owned(), secret));
            }
        } else if method == methods::ACCOUNT_ROTATE_PASSPHRASE {
            let id = body["account_id"]
                .as_str()
                .or_else(|| self.scope.account().map(ramflux_desktop_core::AccountId::as_str))?;
            let account = ramflux_desktop_core::AccountId::new(id);
            if self.translator.app_lock_enabled(&account) != Some(true)
                && self.config.credentials.cached_present(&scope, id) == Some(true)
            {
                return find_secret("new_passphrase").map(|secret| (id.to_owned(), secret));
            }
        }
        None
    }

    /// The scope is ending (its source was dropped): the card sessions the
    /// account released are disposed anyway. Every queued dispose is sent at
    /// once, past the one-at-a-time gate (its answer is not awaited); any
    /// other queued card call is dropped with the scope.
    pub(super) fn flush_card_disposes(&mut self) {
        let queued = std::mem::take(&mut self.card_calls.queue);
        for (method, body, plan) in queued {
            if method == methods::CARD_SESSION_DISPOSE {
                self.spawn_operation(method, body, plan);
            }
        }
    }

    /// The connection was lost: the daemon may no longer hold the card
    /// sessions, so the card calls waiting for it are dropped (the store
    /// forgets the cards and opens them again once the connection is back).
    pub(super) fn drop_card_calls(&mut self) {
        self.card_calls.queue.clear();
    }

    /// Starts the next queued card call, once the previous one answered.
    fn next_card_call(&mut self) {
        if let Some((method, body, plan)) = self.card_calls.queue.pop_front() {
            self.card_calls.busy = true;
            self.spawn_operation(method, body, plan);
        } else {
            self.card_calls.busy = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ReadsInFlight, header_account};
    use crate::bus::BusRequest;
    use crate::plan::Plan;
    use serde_json::json;

    /// An app lock refusal is tied to the account a request's header named,
    /// never to the window's account when the request named none.
    #[test]
    fn the_account_of_a_refusal_is_the_one_the_header_named() {
        let call = |account: Option<&str>| Plan::Call {
            request: BusRequest::new(account, "account", "account.restore.verify", json!({})),
            refresh: Vec::new(),
        };
        assert_eq!(header_account(&call(None)), None);
        assert_eq!(
            header_account(&call(Some("acct-main"))),
            Some(ramflux_desktop_core::AccountId::new("acct-main"))
        );
        assert_eq!(header_account(&Plan::Local), None);
    }

    #[test]
    fn one_creation_read_is_in_flight_at_a_time() {
        let mut reads = ReadsInFlight::default();
        assert!(reads.start("req-1"), "the first read is sent");
        assert!(!reads.start("req-1"), "a read due while it is in flight is not sent");
        assert!(reads.start("req-2"), "another creation is read at its own pace");
        reads.finish("req-1");
        assert!(reads.start("req-1"), "after the answer the next tick reads again");
    }
}
