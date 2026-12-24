// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Text sends: only a typed pre-acceptance refusal permits a fresh attempt.
use super::scope::{Internal, Link, Task};
use crate::bus::{BusError, BusRequest, idempotency, wipe};
use crate::plan::fetch::{Fetch, Paged};
use crate::translate::text;
use ramflux_desktop_core::{ContextId, Receipt, Timestamp, methods};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::Instant;

pub(super) struct PendingSend {
    body: Value,
    request: BusRequest,
    refresh: Vec<Fetch>,
    started: Instant,
    at: Timestamp,
    refusals: usize,
    due: Option<Instant>,
}

impl Drop for PendingSend {
    fn drop(&mut self) {
        wipe(std::mem::take(&mut self.body));
        wipe(std::mem::take(&mut self.request.body));
    }
}

/// An accepted asynchronous `conversation.send` (`delivery_state == "pending"`,
/// `message_id == null` or intermediate) awaiting its sealed wire `message_id`
/// and terminal `submitted` / `failed` outcome via `conversation.send.changed`
/// or `conversation.send.status`.
pub(super) struct AcceptedSend {
    body: Value,
    context_id: ContextId,
    at: Timestamp,
    operation_id: Option<String>,
    client_message_id: Option<String>,
    wire_message_id: Option<String>,
    refresh: Vec<Fetch>,
    /// True when accepted from `CONVERSATION_START` (no optimistic local bubble
    /// was emitted upfront; materializes a failed bubble only if async sealing
    /// fails without persisting a journal row).
    conversation_start: bool,
}

impl Drop for AcceptedSend {
    fn drop(&mut self) {
        wipe(std::mem::take(&mut self.body));
    }
}

/// The error code identifies the refusal; details confirm its networking context.
fn pending(error: &BusError) -> Option<Option<u64>> {
    match error {
        BusError::Daemon { code, details: Some(details), retry_after_ms, .. }
            if code == "NetworkingPending" && details["networking"].is_object() =>
        {
            Some(*retry_after_ms)
        }
        _ => None,
    }
}

impl Task {
    #[cfg(test)]
    pub(super) fn start_send(&mut self, body: Value, request: BusRequest, refresh: Vec<Fetch>) {
        let id = match request.body["message_id"].as_str().map(str::to_owned) {
            Some(id) => id,
            None => match crate::plan::message::fresh_id("desk-msg-") {
                Ok(id) => id,
                Err(_) => return,
            },
        };
        self.start_send_with_id(id, body, request, refresh);
    }

    pub(super) fn start_send_with_id(
        &mut self,
        id: String,
        body: Value,
        mut request: BusRequest,
        refresh: Vec<Fetch>,
    ) {
        if request.operation_id.is_none() {
            request.operation_id = idempotency::fresh_key().ok();
        }
        let canonical = self.translator.local_id(&id).to_owned();
        self.accepted_sends.remove(&id);
        self.accepted_sends.remove(&canonical);
        let at = self.next_outgoing_at();
        let events = self.translator.outgoing_message(&body, &id, Receipt::Sending, at);
        self.emit(events);
        self.sends.insert(
            id.clone(),
            PendingSend {
                body,
                request,
                refresh,
                started: Instant::now(),
                at,
                refusals: 0,
                due: None,
            },
        );
        self.dispatch_send(&id);
    }

    fn dispatch_send(&mut self, id: &str) {
        let Some(send) = self.sends.get(id) else { return };
        let request = BusRequest::new(
            send.request.account.as_deref(),
            send.request.sdk_api,
            send.request.method.clone(),
            send.request.body.clone(),
        );
        let request = match &send.request.operation_id {
            Some(key) => request.with_operation_id(key.clone()),
            None => request,
        };
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let prev = self.send_tail.replace(done_rx);
        let (client, internal, id) = (self.client.clone(), self.internal.clone(), id.to_owned());
        tokio::spawn(async move {
            if let Some(prev) = prev {
                let _ = prev.await;
            }
            let result = client.call(&request).await;
            let _ = done_tx.send(());
            wipe(request.body);
            let _ = internal.send(Internal::SendDone { id, result });
        });
    }

    pub(super) fn next_send_due(&self) -> Option<Instant> {
        self.sends
            .values()
            .filter_map(|s| {
                s.due.map(|due| {
                    let expiry = s.started + Duration::from_secs(600);
                    if self.link == Link::Live { due.min(expiry) } else { expiry }
                })
            })
            .min()
    }

    pub(super) fn send_done(&mut self, id: &str, result: Result<Value, BusError>) {
        let Some(send) = self.sends.get_mut(id) else { return };
        if let Err(error) = &result
            && let Some(hint) = pending(error)
        {
            const LADDER: [u64; 5] = [2_000, 5_000, 15_000, 30_000, 60_000];
            let delay = hint.unwrap_or(LADDER[send.refusals.min(4)]).clamp(1, 600_000);
            send.refusals = send.refusals.saturating_add(1);
            let due = (Instant::now() + Duration::from_millis(delay))
                .min(send.started + Duration::from_secs(600));
            send.due = Some(due.min(send.started + Duration::from_secs(600)));
            let retry_at = send.at.saturating_add_ms(
                u64::try_from(due.duration_since(send.started).as_millis()).unwrap_or(u64::MAX),
            );
            let events = self.translator.outgoing_message(
                &send.body,
                id,
                Receipt::WaitingForNode { retry_at },
                send.at,
            );
            self.emit(events);
            return;
        }
        let Some(send) = self.sends.remove(id) else { return };
        // A send held back by an identity change that is not accepted: the
        // message stays as a failed moment with its text, the composer says
        // why, and nothing is sent again by itself.
        if let Err(error) = &result
            && let Some((blocked, follow)) =
                self.translator.identity_send_blocked(&send.body, Some(id), error)
        {
            let mut events = self.translator.outgoing_message(
                &send.body,
                id,
                // Resending is the user's own retry; the send is not kept, so
                // nothing sends it again by itself.
                Receipt::Failed { retryable: true },
                send.at,
            );
            events.extend(blocked);
            self.emit(events);
            self.spawn_fetches(follow);
            return;
        }
        let context_id = ContextId::new(text(&send.body, "context_id"));
        if let Ok(answer) = &result {
            let cmi =
                answer["client_message_id"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
            let wire_id =
                answer["message_id"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
            if let Some(cmi) = cmi.as_deref() {
                self.translator.sent_as(id, cmi);
            }
            if let Some(wire) = wire_id.as_deref() {
                let (dedup_events, _) = self.translator.reconcile_wire_message_id(
                    &context_id,
                    id,
                    wire,
                    text(&send.body, "text"),
                );
                self.emit(dedup_events);
            }
            if answer["delivery_state"].as_str() == Some("pending") {
                let events =
                    self.translator.outgoing_message(&send.body, id, Receipt::Sending, send.at);
                self.emit(events);
                self.accepted_sends.insert(
                    id.to_owned(),
                    AcceptedSend {
                        body: send.body.clone(),
                        context_id,
                        at: send.at,
                        operation_id: send.request.operation_id.clone(),
                        client_message_id: cmi,
                        wire_message_id: wire_id,
                        refresh: send.refresh.clone(),
                        conversation_start: false,
                    },
                );
                let named = self.scope.account().cloned();
                self.on_effect_done(
                    methods::SEND_MESSAGE,
                    &send.body,
                    named.as_ref(),
                    result,
                    Vec::new(),
                );
                return;
            }
        }
        let receipt = match &result {
            Ok(answer) if answer["delivery_state"].as_str() == Some("failed") => {
                Receipt::Failed { retryable: true }
            }
            Ok(_) => Receipt::Sent,
            Err(BusError::Timeout | BusError::Transport(_)) => Receipt::Failed { retryable: false },
            Err(BusError::Daemon { message, .. })
                if crate::translate::send_failures::unreachable_members(message).is_some() =>
            {
                Receipt::Failed { retryable: false }
            }
            Err(_) => Receipt::Failed { retryable: true },
        };
        let events = self.translator.outgoing_message(&send.body, id, receipt, send.at);
        self.emit(events);
        let named = self.scope.account().cloned();
        self.on_effect_done(
            methods::SEND_MESSAGE,
            &send.body,
            named.as_ref(),
            result,
            send.refresh.clone(),
        );
    }

    /// Tracks an asynchronous `CONVERSATION_START` whose `conversation.send`
    /// answered `delivery_state == "pending"` so its first message and failure
    /// state settle cleanly when `conversation.send.changed` arrives.
    pub(super) fn track_accepted_conversation_start(
        &mut self,
        body: &Value,
        answer: &Value,
        operation_id: Option<String>,
        refresh: Vec<Fetch>,
    ) {
        let context_id = self.translator.resolved_started_context_id(body, answer);
        if context_id.as_str().is_empty() {
            return;
        }
        let cmi = answer["client_message_id"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let wire_id = answer["message_id"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let op = operation_id.or_else(|| {
            answer["operation_id"].as_str().filter(|s| !s.is_empty()).map(str::to_owned)
        });
        let key = cmi
            .clone()
            .or_else(|| op.clone())
            .or_else(|| crate::plan::message::fresh_id("desk-start-").ok());
        let Some(key) = key else { return };
        let temp_id =
            wire_id.clone().or_else(|| cmi.clone()).unwrap_or_else(|| format!("start:{key}"));
        let at = self.next_outgoing_at();
        let mut start_body = body.clone();
        if let Some(obj) = start_body.as_object_mut() {
            obj.insert("context_id".to_owned(), Value::String(context_id.as_str().to_owned()));
        }
        let events = self.translator.outgoing_message(&start_body, &temp_id, Receipt::Sending, at);
        self.emit(events);
        self.accepted_sends.insert(
            temp_id,
            AcceptedSend {
                body: start_body,
                context_id,
                at,
                operation_id: op,
                client_message_id: cmi,
                wire_message_id: wire_id,
                refresh,
                conversation_start: true,
            },
        );
    }

    /// Applies a `conversation.send.changed` frame (or synthesized status read)
    /// to any tracked asynchronous text or `CONVERSATION_START` send, binding
    /// its sealed wire `message_id`, removing any out-of-order duplicate moment,
    /// settling `submitted` / `failed` in place, and scheduling conversation reads.
    pub(super) fn text_send_changed(&mut self, body: &Value) {
        let operation_id = body["operation_id"].as_str().filter(|s| !s.is_empty());
        let cmi = body["client_message_id"].as_str().filter(|s| !s.is_empty());
        let wire_id = body["message_id"].as_str().filter(|s| !s.is_empty());
        let state = body["delivery_state"].as_str().unwrap_or_default();

        let matched_key = self
            .accepted_sends
            .iter()
            .find(|(_, send)| {
                (operation_id.is_some() && send.operation_id.as_deref() == operation_id)
                    || (cmi.is_some() && send.client_message_id.as_deref() == cmi)
            })
            .map(|(id, _)| id.clone());

        let mut scheduled_contexts: Vec<ContextId> = Vec::new();

        if let Some(local_id) = matched_key {
            let mut removed_duplicate = false;
            if let Some(send) = self.accepted_sends.get_mut(&local_id) {
                if send.operation_id.is_none()
                    && let Some(op) = operation_id
                {
                    send.operation_id = Some(op.to_owned());
                }
                if send.client_message_id.is_none()
                    && let Some(c) = cmi
                {
                    send.client_message_id = Some(c.to_owned());
                    if !send.conversation_start {
                        self.translator.sent_as(&local_id, c);
                    }
                }
                if let Some(wire) = wire_id {
                    send.wire_message_id = Some(wire.to_owned());
                    if send.conversation_start {
                        self.translator.remember_sent(wire, text(&send.body, "text"));
                    } else {
                        let (events, deduped) = self.translator.reconcile_wire_message_id(
                            &send.context_id,
                            &local_id,
                            wire,
                            text(&send.body, "text"),
                        );
                        removed_duplicate = deduped;
                        self.emit(events);
                    }
                }
            }

            match state {
                "submitted" => {
                    if let Some(send) = self.accepted_sends.remove(&local_id) {
                        if send.conversation_start {
                            let final_id =
                                send.wire_message_id.as_deref().unwrap_or(local_id.as_str());
                            let events = self.translator.replace_temp_start_moment(
                                &send.context_id,
                                &local_id,
                                final_id,
                                &send.body,
                                send.at,
                            );
                            self.emit(events);
                        } else {
                            let already_projected = !removed_duplicate
                                && send.wire_message_id.as_deref().is_some_and(|wire| {
                                    self.translator
                                        .has_projected_own_message(&send.context_id, wire)
                                });
                            if already_projected {
                                self.translator.clear_sending(&local_id);
                            } else {
                                let events = self.translator.outgoing_message(
                                    &send.body,
                                    &local_id,
                                    Receipt::Sent,
                                    send.at,
                                );
                                self.emit(events);
                            }
                        }
                        scheduled_contexts.push(send.context_id.clone());
                        self.spawn_fetches(send.refresh.clone());
                    }
                }
                "failed" => {
                    if let Some(send) = self.accepted_sends.remove(&local_id) {
                        let events = self.translator.outgoing_message(
                            &send.body,
                            &local_id,
                            Receipt::Failed { retryable: true },
                            send.at,
                        );
                        self.emit(events);
                        scheduled_contexts.push(send.context_id.clone());
                        self.spawn_fetches(send.refresh.clone());
                    }
                }
                _ => {}
            }
        }

        // Any terminal non-MLS `conversation.send.changed` naming a conversation
        // not already refreshed above refreshes its messages and directory row.
        if matches!(state, "submitted" | "failed")
            && let Some(conv_id) = body["conversation_id"].as_str().filter(|s| !s.is_empty())
            && !conv_id.starts_with(ramflux_desktop_core::mls_group::CONTEXT_PREFIX)
        {
            let ctx = ContextId::new(conv_id);
            if !scheduled_contexts.contains(&ctx) {
                self.spawn_fetches(vec![Fetch::Messages(ctx), Fetch::first(Paged::Conversations)]);
            }
        }
    }

    /// Reconciles tracked asynchronous text sends from a `conversation.send.status`
    /// answer after stream reconnect or unlock.
    pub(super) fn text_send_status(&mut self, operation_id: &str, value: &Value) {
        let phase = value.get("phase").and_then(Value::as_str).unwrap_or_default();
        let delivered = value.get("delivered").and_then(Value::as_bool);
        let cancelled = value.get("cancelled").and_then(Value::as_bool) == Some(true);
        let message_id = value.get("message_id").and_then(Value::as_str).filter(|s| !s.is_empty());
        let cmi = value.get("client_message_id").and_then(Value::as_str).filter(|s| !s.is_empty());
        let deliveries = value.get("deliveries").cloned().unwrap_or_else(|| json!([]));
        let delivery_state = if phase == "completed" || delivered == Some(true) {
            "submitted"
        } else if phase == "failed" || cancelled {
            "failed"
        } else if message_id.is_some() {
            "pending"
        } else {
            return;
        };
        let synthetic = json!({
            "operation_id": operation_id,
            "client_message_id": cmi,
            "message_id": message_id,
            "delivery_state": delivery_state,
            "deliveries": deliveries,
        });
        self.text_send_changed(&synthetic);
    }

    /// Queries `Fetch::SendStatus` for any tracked `AcceptedSend` that is no
    /// longer listed as `"live": true` in `conversation.send.pending` after a
    /// reconnect or resync.
    pub(super) fn reconcile_accepted_sends(&mut self, pending_value: &Value) {
        if self.accepted_sends.is_empty() {
            return;
        }
        let mut live_ops = std::collections::BTreeSet::new();
        let mut non_live_listed_ops = std::collections::BTreeSet::new();
        if let Some(rows) = pending_value.get("sends").and_then(Value::as_array) {
            for row in rows {
                let Some(op) = row.get("operation_id").and_then(Value::as_str) else {
                    continue;
                };
                if let Some(cmi) =
                    row.get("client_message_id").and_then(Value::as_str).filter(|s| !s.is_empty())
                {
                    for send in self.accepted_sends.values_mut() {
                        if send.operation_id.is_none()
                            && send.client_message_id.as_deref() == Some(cmi)
                        {
                            send.operation_id = Some(op.to_owned());
                        }
                    }
                }
                if row.get("live").and_then(Value::as_bool) == Some(true) {
                    live_ops.insert(op.to_owned());
                } else {
                    // `Translator::translate(Fetch::PendingSends)` already queued
                    // `Fetch::SendStatus(op)` for non-live listed rows.
                    non_live_listed_ops.insert(op.to_owned());
                }
            }
        }
        let to_check: Vec<Fetch> = self
            .accepted_sends
            .values()
            .filter_map(|send| send.operation_id.as_ref())
            .filter(|op| {
                !live_ops.contains(op.as_str()) && !non_live_listed_ops.contains(op.as_str())
            })
            .map(|op| Fetch::SendStatus(op.clone()))
            .collect();
        if !to_check.is_empty() {
            self.spawn_fetches(to_check);
        }
    }

    pub(super) fn retry_sends(&mut self, live: bool) {
        let now = Instant::now();
        let ids: Vec<_> = self
            .sends
            .iter()
            .filter(|(_, s)| s.due.is_some_and(|due| live || due <= now))
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            if self.sends.get(&id).is_some_and(|s| now >= s.started + Duration::from_secs(600)) {
                if let Some(send) = self.sends.remove(&id) {
                    let events = self.translator.outgoing_message(
                        &send.body,
                        &id,
                        Receipt::Failed { retryable: true },
                        send.at,
                    );
                    self.emit(events);
                }
                continue;
            }
            // Connection recovery must not turn a pre-acceptance wait into an
            // ambiguous transport failure. Expiry above runs in every state.
            // Nothing is sent while the schema gate is closed.
            if self.link != Link::Live || !self.gate.is_open() {
                continue;
            }
            let Some(send) = self.sends.get_mut(&id) else { continue };
            // Only entries waiting after a typed refusal can reach this path.
            let Ok(key) = idempotency::fresh_key() else { continue };
            send.request.operation_id = Some(key);
            send.due = None;
            let events =
                self.translator.outgoing_message(&send.body, &id, Receipt::Sending, send.at);
            self.emit(events);
            self.dispatch_send(&id);
        }
    }
}

#[cfg(test)]
#[path = "send_tests.rs"]
mod tests;
