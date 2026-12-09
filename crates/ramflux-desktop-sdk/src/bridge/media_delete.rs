// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Delete for everyone of a media send that has not finished.
//!
//! One procedure decides every case, and it decides only from what the
//! daemon reports after the engine's own cancel:
//!
//! 1. With the message id already known (the send's own answer carried
//!    it), the message is deleted with it (step 5).
//! 2. Each prepare's state is read. A `cleaning` or `fenced` prepare is
//!    never cancelled again (a second cancel would turn `cleaning` into
//!    `fenced` and fake the proof below); every other prepare is cancelled
//!    with its generation (a stale generation is read again once).
//! 3. From the states after the cancel: any result unknown stops here (the
//!    delete waits and runs again at the next open); a prepare the daemon
//!    does not know leaves it undecided; any `fenced` prepare proves the
//!    message was never delivered, so it is removed with no further call;
//!    every prepare `cleaning` goes on.
//! 4. The send is replayed under its own operation with the identical
//!    body. With every prepare `cleaning` or `fenced` this cannot deliver:
//!    the daemon answers a completed operation from its journal (with the
//!    message id) and refuses any other with `cancelled` before anything is
//!    uploaded or delivered. An id goes on to step 5; anything else leaves
//!    it undecided. Without the body (after a restart of the desktop) this
//!    step is skipped and the delete is undecided.
//! 5. `conversation.delete` for everyone with that id, under the key
//!    `delete:<operation>`, then `attachment.revoke` (asked again at the
//!    next open while it reports a retirement pending). No prepare is ever
//!    cancelled after this step.
//!
//! A cancel only stops the upload; nothing here assumes it took away
//! access to the file.
//!
//! The message id comes only from the daemon's own answer, never from a
//! guess. Every call and every await goes through the account's gate.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::media::Prepare;
use super::media_gate::MediaGate;
use crate::bus::client::BusClient;
use crate::bus::{BusError, BusRequest};
use crate::translate::objects::media_code;

/// The error a step gets when the account closed under it.
pub(super) const CLOSED: &str = "media_closed";

/// The waits before each further replay that the daemon refused because a
/// copy of the operation is still running.
pub(super) const REPLAY_WAITS: [Duration; 3] =
    [Duration::from_secs(2), Duration::from_secs(4), Duration::from_secs(8)];

/// Calls for one account under one open epoch.
#[derive(Clone)]
pub(super) struct Gated {
    pub(super) client: BusClient,
    pub(super) gate: Arc<MediaGate>,
    pub(super) account: String,
    pub(super) epoch: u64,
}

impl Gated {
    /// Whether the account is still open under this epoch.
    pub(super) fn open(&self) -> bool {
        self.gate.is_open(&self.account, self.epoch)
    }

    /// Calls `request` if the account is open, and answers only if it still
    /// is afterwards.
    pub(super) async fn call(&self, request: &BusRequest) -> Result<Value, BusError> {
        let answer = self.call_keeping(request).await?;
        if !self.open() {
            return Err(closed());
        }
        Ok(answer)
    }

    /// Calls `request` if the account is open; the answer is kept whatever
    /// the gate says afterwards (a send's success is applied at the next
    /// open, never lost).
    pub(super) async fn call_keeping(&self, request: &BusRequest) -> Result<Value, BusError> {
        if !self.open() {
            return Err(closed());
        }
        self.client.call(request).await
    }

    /// Sleeps `wait`, then answers whether the account is still open.
    pub(super) async fn sleep(&self, wait: Duration) -> bool {
        tokio::time::sleep(wait).await;
        self.open()
    }

    pub(super) fn request(&self, method: &str, body: Value) -> BusRequest {
        BusRequest::new(Some(&self.account), "attachment", method.to_owned(), body)
    }
}

/// The refusal of a step whose account closed.
pub(super) fn closed() -> BusError {
    BusError::daemon(CLOSED, "the account is closed")
}

/// Whether `error` says nothing about the operation: the daemon or the
/// account went away, or the account closed (the step runs again later).
pub(super) fn transient(error: &BusError) -> bool {
    if matches!(error, BusError::Transport(_) | BusError::Timeout) || error.is_connection_lost() {
        return true;
    }
    let BusError::Daemon { code, message, reason_code, .. } = error else { return false };
    matches!(code.as_str(), CLOSED | "Unavailable" | "app_locked" | "account_unavailable")
        || reason_code.as_deref() == Some("app_locked")
        || message.contains("account not open")
        || message.contains("shutdown draining")
        || message.contains("shutdown_draining")
}

/// Whether the daemon refused `error` because a copy of the operation is
/// still admitted.
pub(super) fn reconciling(error: &BusError) -> bool {
    matches!(error, BusError::Daemon { code, .. } if code == "OperationReconciliationRequired")
}

/// What the engine holds for the send being deleted.
#[derive(Debug, Clone)]
pub(super) struct DeleteInput {
    /// The send's operation id.
    pub(super) operation: String,
    /// The exact `conversation.send` body, while it is in memory.
    pub(super) body: Option<Value>,
    /// The prepares of the send, in order (the ones known).
    pub(super) prepares: Vec<Prepare>,
    /// The message id, when the daemon already gave it.
    pub(super) message_id: Option<String>,
    /// The waits between replays refused because a copy still runs
    /// ([`REPLAY_WAITS`]).
    pub(super) waits: Vec<Duration>,
}

/// Where the procedure ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Outcome {
    /// Deleted for everyone with the daemon's id; with `revoke_pending`,
    /// the revoke reported a retirement still pending (it is asked again at
    /// the next open).
    Deleted {
        /// The message id.
        message_id: String,
        /// The revoke reported `retirement_pending`.
        revoke_pending: bool,
    },
    /// Proven never delivered: removed with no delete.
    NeverDelivered,
    /// Nothing proves whether it reached the chat.
    Undecided,
    /// The id is known; the delete itself was refused.
    NotDeleted {
        /// The message id.
        message_id: String,
    },
    /// A step's result is unknown (the daemon or the account went away):
    /// it runs again at the next open.
    Stopped {
        /// The message id, when one was learned on the way.
        message_id: Option<String>,
    },
}

/// The state of one prepare after the cancel.
pub(super) enum After {
    State(String),
    Unknown,
    Missing,
}

/// Runs the procedure.
pub(super) async fn resolve(gated: &Gated, input: &DeleteInput) -> Outcome {
    if let Some(id) = &input.message_id {
        return delete(gated, input, id).await;
    }
    if input.prepares.is_empty() {
        // No prepare to settle while the send may have been issued.
        return Outcome::Undecided;
    }
    let mut states = Vec::with_capacity(input.prepares.len());
    for prepare in &input.prepares {
        states.push(cancel_unless_cancelled(gated, prepare).await);
    }
    if states.iter().any(|s| matches!(s, After::Unknown)) {
        return Outcome::Stopped { message_id: None };
    }
    if states.iter().any(|s| matches!(s, After::Missing)) {
        return Outcome::Undecided;
    }
    let names: Vec<&str> = states
        .iter()
        .filter_map(|s| match s {
            After::State(name) => Some(name.as_str()),
            _ => None,
        })
        .collect();
    if names.contains(&"fenced") {
        return Outcome::NeverDelivered;
    }
    if !names.iter().all(|name| *name == "cleaning") {
        return Outcome::Undecided;
    }
    let Some(body) = &input.body else { return Outcome::Undecided };
    match replay(gated, input, body).await {
        Replayed::Id(id) => delete(gated, input, &id).await,
        Replayed::Undecided => Outcome::Undecided,
        Replayed::Unknown => Outcome::Stopped { message_id: None },
    }
}

/// Reads `prepare` and cancels it unless it is already `cleaning` or
/// `fenced`; answers its state after the cancel.
///
/// Every cancel of an outgoing prepare goes through here (the purge of a
/// removed account excepted).
pub(super) async fn cancel_unless_cancelled(gated: &Gated, prepare: &Prepare) -> After {
    let mut generation = prepare.generation;
    for attempt in 0..2 {
        let status = gated
            .call(&gated.request("attachment.prepare.status", json!({ "prepare_id": prepare.id })))
            .await;
        let status = match status {
            Ok(status) => status,
            Err(error) => return failed(&error),
        };
        let state = status["state"].as_str().unwrap_or_default().to_owned();
        generation = status["generation"].as_u64().unwrap_or(generation);
        if state == "cleaning" || state == "fenced" {
            return After::State(state);
        }
        let cancelled = gated
            .call(&gated.request(
                "attachment.prepare.cancel",
                json!({ "prepare_id": prepare.id, "generation": generation }),
            ))
            .await;
        match cancelled {
            Ok(reply) => {
                return After::State(reply["state"].as_str().unwrap_or_default().to_owned());
            }
            Err(error) if media_code(&error).as_deref() == Some("stale_generation") => {
                // Read again and cancel once more with the new generation.
                if attempt == 1 {
                    return After::Unknown;
                }
            }
            Err(error) => return failed(&error),
        }
    }
    After::Unknown
}

fn failed(error: &BusError) -> After {
    if media_code(error).as_deref() == Some("not_owner") {
        After::Missing
    } else {
        log_code(error);
        After::Unknown
    }
}

enum Replayed {
    Id(String),
    Undecided,
    Unknown,
}

/// The replay that only reads the daemon's stored answer.
async fn replay(gated: &Gated, input: &DeleteInput, body: &Value) -> Replayed {
    let operation_id = format!("{}:send", input.operation);
    let mut waits = input.waits.iter();
    loop {
        let request = BusRequest::new(
            Some(&gated.account),
            "conversation",
            "conversation.send",
            body.clone(),
        )
        .with_operation_id(operation_id.clone());
        let answer = gated.call_keeping(&request).await;
        crate::bus::wipe(request.body);
        match answer {
            Ok(answer) => {
                if let Some(id) = answer["message_id"].as_str().filter(|id| !id.is_empty()) {
                    return Replayed::Id(id.to_owned());
                }
                if answer["delivery_state"].as_str() == Some("pending") {
                    return poll_send_status(gated, &operation_id, &input.waits).await;
                }
                return Replayed::Undecided;
            }
            Err(error) if reconciling(&error) => match waits.next() {
                Some(wait) if gated.sleep(*wait).await => {}
                Some(_) => return Replayed::Unknown,
                None => return Replayed::Undecided,
            },
            Err(error) if transient(&error) => return Replayed::Unknown,
            Err(error) => {
                // A refusal (`cancelled` above all) proves nothing about an
                // earlier execution.
                log_code(&error);
                return Replayed::Undecided;
            }
        }
    }
}

/// Resolves an async `SDK-LAT-SEND-02` `delivery_state: "pending"` replay by
/// polling `conversation.send.status` until a message id or terminal phase is
/// reported, honoring gate cancellation on every call and wait.
async fn poll_send_status(gated: &Gated, operation_id: &str, waits: &[Duration]) -> Replayed {
    let mut waits = waits.iter();
    loop {
        let request = BusRequest::new(
            Some(&gated.account),
            "message",
            "conversation.send.status",
            json!({ "operation_id": operation_id }),
        );
        match gated.call(&request).await {
            Ok(status) => {
                if let Some(id) = status["message_id"].as_str().filter(|id| !id.is_empty()) {
                    return Replayed::Id(id.to_owned());
                }
                let phase = status["phase"].as_str().unwrap_or_default();
                if matches!(phase, "completed" | "failed")
                    || status["cancelled"].as_bool() == Some(true)
                {
                    return Replayed::Undecided;
                }
                match waits.next() {
                    Some(wait) if gated.sleep(*wait).await => {}
                    Some(_) => return Replayed::Unknown,
                    None => return Replayed::Undecided,
                }
            }
            Err(error) if transient(&error) => return Replayed::Unknown,
            Err(error) => {
                log_code(&error);
                return Replayed::Undecided;
            }
        }
    }
}

/// Deletes the message `id` for everyone, then retires its grants.
async fn delete(gated: &Gated, input: &DeleteInput, id: &str) -> Outcome {
    let Some(conversation) =
        input.body.as_ref().and_then(|b| b["conversation_id"].as_str()).map(str::to_owned)
    else {
        return Outcome::NotDeleted { message_id: id.to_owned() };
    };
    let request = BusRequest::new(
        Some(&gated.account),
        "message",
        "conversation.delete",
        json!({ "conversation_id": conversation, "message_id": id, "scope": "everyone" }),
    )
    .with_operation_id(format!("delete:{}", input.operation));
    match gated.call(&request).await {
        Ok(_) => {}
        Err(error) if gone(&error) => {}
        Err(error) if transient(&error) => {
            return Outcome::Stopped { message_id: Some(id.to_owned()) };
        }
        Err(error) => {
            log_code(&error);
            return Outcome::NotDeleted { message_id: id.to_owned() };
        }
    }
    let revoke_pending = !revoke(gated, id).await;
    Outcome::Deleted { message_id: id.to_owned(), revoke_pending }
}

/// Asks the daemon to retire the grants of message `id` (idempotent after
/// the delete); answers whether nothing is left pending.
pub(super) async fn revoke(gated: &Gated, id: &str) -> bool {
    match gated.call(&gated.request("attachment.revoke", json!({ "message_id": id }))).await {
        Ok(answer) => {
            answer["retirement_pending"].as_bool() != Some(true)
                && answer["state"].as_str() != Some("retirement_pending")
        }
        Err(error) => {
            log_code(&error);
            media_code(&error).as_deref() != Some("retirement_pending") && !transient(&error)
        }
    }
}

/// Whether a delete refusal says the target is gone already.
fn gone(error: &BusError) -> bool {
    let BusError::Daemon { code, message, reason_code, .. } = error else { return false };
    [code.as_str(), reason_code.as_deref().unwrap_or_default(), message.as_str()]
        .iter()
        .any(|text| text.contains("target_deleted") || text.contains("target_not_found"))
}

/// Records a refusal in the application log: its code only.
fn log_code(error: &BusError) {
    let code = match error {
        BusError::Daemon { code, .. } => media_code(error).unwrap_or_else(|| code.clone()),
        BusError::Transport(_) => "transport".to_owned(),
        BusError::Timeout => "timeout".to_owned(),
    };
    crate::local::app_log::warn(&format!("attachment delete step failed: {code}"));
}
