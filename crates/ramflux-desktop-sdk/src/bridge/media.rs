// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The media transfer manager: running attachment jobs (see `plan::media`).
//! Each job runs as its own task on the scope's request connection and
//! reports what it reached; a running job can be paused, resumed and
//! cancelled.
//!
//! A send goes through three stages, each shown on its files:
//!
//! 1. Preparing: the importer re-encodes still images and reads the facts
//!    and thumbnails (off this task, cancellable); each file is staged with
//!    `attachment.prepare.begin`, `.chunk` and `.finish`, the share the
//!    daemon accepted shown as it goes.
//! 2. Sending (paused when the user paused it): one `conversation.send`
//!    names every prepare under the send's durable operation id. The daemon
//!    uploads and publishes `attachment.transfer.changed` snapshots on the
//!    account stream: their uploaded share is shown, never going back
//!    within a generation. Pause and resume are `attachment.transfer.pause`
//!    and `.resume` for each prepare; the upload stops before its next
//!    slice and the send waits (its budget is the daemon's own, 24 h).
//! 3. Sent, not sent (with the reason) or cancelled.
//!
//! Only the user's own pause holds a send: a pause the daemon reports for
//! a send the user did not pause (a lock or a daemon restart drained it) is
//! resumed. A send that loses the daemon or the account (the daemon went
//! away or is draining, the account locked) waits and goes again under the
//! same operation once the account's stream opens; one that finds a copy
//! of itself still running in the daemon resumes that copy's prepares and
//! asks again, with a bounded backoff, before it shows as not sent.
//!
//! The caption, the conversation, the thumbnails and the names of a send
//! stay in memory, with the exact body the message send went with (every
//! replay sends that object). The account's private media folder keeps an
//! outbox entry per send (owner only, see `bridge::outbox`) with no message
//! content: its operation, prepares, the copies and whether the user paused
//! or deleted it. The message send is issued only after the prepares were
//! written into that entry (a failed write sends nothing), and a delete is
//! recorded there before its first call. When the desktop restarts, a send it left cannot be sent again
//! (its body is gone) and has no conversation to be shown in. Once the
//! account opens, each entry is settled from the states after the cancel
//! only (a prepare already cancelled is not cancelled again): a `fenced`
//! prepare proves it never reached anyone, so the entry is erased (the user
//! is told it was not sent, unless they had deleted it); otherwise nothing
//! decides it, and its files are listed in Files as not deleted for
//! everyone, with Retry and Remove from this device, behind one notice. An
//! entry whose result stays unknown is settled again at the next open.
//!
//! Cancel before the message send was issued only stops the staging. Once
//! it was issued, Cancel is Delete for everyone (`bridge::media_delete`):
//! the send's own call is left to answer, and the message is deleted for
//! everyone with the daemon's own id, removed when the daemon proves it was
//! never delivered, or shown as not deleted when nothing decides it (with
//! Retry and Remove from this device).
//!
//! Everything here acts for the account only while it is open (see
//! `bridge::media_gate`): each automatic step checks the gate before every
//! call and after every await. When the account opens, one pass runs per
//! open: what was learned while it was closed is applied, the entries of an
//! earlier run are settled, paused uploads the user did not pause are
//! resumed, deletes continue, waiting sends go again and stopped downloads
//! start again.
//!
//! Prepare and import requests carry no retry key: the daemon makes them
//! idempotent by their own ids (`operation_id` in the body), and a replayed
//! answer would be stale. `conversation.send` carries the send's operation
//! id as its retry key, the same on every attempt.
//!
//! Downloaded files go to the private media folder too, named by their
//! object id; the sender's file name is never a path. A partial download is
//! a temporary file removed on failure. At most three downloads run at a
//! time; the others wait. Nothing here logs a file name, caption, path or
//! id: the application log gets refusal codes only.

use std::collections::{BTreeMap, VecDeque};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use ramflux_desktop_core::{DomainEvent, Fraction, ObjectId};
use serde_json::{Value, json};

use super::media_delete::{self, DeleteInput, Gated, Outcome, closed, reconciling, transient};
use super::media_gate::{self, MediaGate};
use super::now;
use super::outbox::{self, Entry};
use super::scope::{Internal, Link, Task};
use crate::bus::client::BusClient;
use crate::bus::{BusError, BusRequest};
use crate::importer::{self, Prepared};
use crate::plan::fetch::Fetch;
use crate::plan::media::{CHUNK, ImportJob, Job, MediaRef, SendJob};
use crate::translate::objects::media_code;
use crate::translate::reason::key;

/// Downloads that run at once per account; more wait their turn.
pub(super) const MAX_IMPORTS: usize = 3;

/// The waits between replays of a send whose operation the daemon still
/// runs (at most five minutes in all), before it shows as not sent.
const RECONCILE_WAITS: [Duration; 9] = [
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(16),
    Duration::from_secs(32),
    Duration::from_secs(60),
    Duration::from_secs(60),
    Duration::from_secs(60),
    Duration::from_secs(58),
];

/// How long a send refused for a missing attachment authority waits before
/// its one automatic retry while the account is connected.
const AUTHORITY_RETRY: Duration = Duration::from_millis(1_500);

/// The waits the engine uses (tests shorten them).
#[derive(Debug, Clone)]
pub(super) struct Timing {
    /// Between replays of a send whose operation the daemon still runs.
    pub(super) reconcile: Vec<Duration>,
    /// Between the delete's replays refused for the same reason.
    pub(super) replay: Vec<Duration>,
    /// Before the one retry of a send refused for a missing authority.
    pub(super) authority: Duration,
    /// Pauses the user did not make are resumed (a test switches it off to
    /// check the fake never resumes by itself).
    pub(super) auto_resume: bool,
    /// Holds each commit point once it has its turn, until a permit is
    /// given (a test seam).
    #[cfg(test)]
    pub(super) commit_hold: Option<Arc<tokio::sync::Semaphore>>,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            reconcile: RECONCILE_WAITS.to_vec(),
            replay: media_delete::REPLAY_WAITS.to_vec(),
            authority: AUTHORITY_RETRY,
            auto_resume: true,
            #[cfg(test)]
            commit_hold: None,
        }
    }
}

/// A prepare the daemon holds for one file of a send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Prepare {
    pub(super) id: String,
    pub(super) generation: u64,
}

/// Whether the message send of a run may still be issued, and whether it
/// was (both under one lock: a cancel and the send task decide in turn).
#[derive(Debug, Default)]
struct Issue {
    /// No `conversation.send` may be issued any more.
    stopped: bool,
    /// A `conversation.send` was issued under the current operation.
    issued: bool,
}

/// The one automatic retry of a send refused for a missing authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Authority {
    #[default]
    Untried,
    /// Refused once; it goes again once.
    Waiting,
    /// Its one retry was spent.
    Retried,
}

/// A delete for everyone of a send that has not finished.
struct DeleteRun {
    /// The procedure while it runs (until its result is applied).
    task: Option<tokio::task::AbortHandle>,
    /// Asked to run again while it ran (the send's own answer gave the id
    /// meanwhile): it runs again once the running one ended.
    again: bool,
    /// The message id, once the daemon gave it.
    message_id: Option<String>,
    /// What the user sees.
    shown: Shown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shown {
    /// Working, or waiting for the account to open.
    Working,
    /// Nothing decides whether it reached the chat.
    Undecided,
    /// The id is known; the delete was refused.
    NotDeleted,
}

/// A send the manager holds: running, paused or waiting for the daemon.
struct SendRun {
    job: Box<SendJob>,
    task: Option<tokio::task::AbortHandle>,
    cancel: Arc<AtomicBool>,
    /// The prepare of each file, once begun.
    prepares: Arc<Mutex<Vec<Option<Prepare>>>>,
    /// The prepared files (names, facts, thumbnails), in memory only.
    prepared: Arc<Mutex<Option<Vec<Prepared>>>>,
    issue: Arc<Mutex<Issue>>,
    /// The exact body the message send went with (in memory only): every
    /// replay sends this object, never one built again.
    body: Arc<Mutex<Option<Value>>>,
    /// Paused by the user.
    user_paused: Arc<AtomicBool>,
    /// Lost the daemon or the account; sent again when the account opens.
    waiting: bool,
    /// One more attempt was spent on a refusal that allows one.
    retried: bool,
    authority: Authority,
    /// Deleting for everyone.
    delete: Option<DeleteRun>,
    /// Stopped by the engine itself (the user did not delete it) with
    /// nothing proving it never left: shown as stopped; never sent again
    /// under a new operation.
    stopped: bool,
    /// A stop whose decision is not known yet (decided at the next open).
    stopping: Option<StopKind>,
    /// Held back by the daemon for an identity change the person has not
    /// accepted: no automatic path sends it again (see `spawn_send`); only
    /// the person's own Retry (`Job::Send`) clears it.
    blocked: bool,
    /// `conversation.send` answered `delivery_state: "pending"`: the daemon
    /// accepted the send and will settle it via `conversation.send.changed`
    /// (or `conversation.send.status` after reconnect/unlock).
    pending_submit: bool,
    /// The `client_message_id` allocated by `conversation.send` while pending.
    client_message_id: Option<String>,
    /// A terminal `"failed"` `conversation.send.changed` already settled the
    /// in-flight attempt before `send_answered` ran, so a late `pending`
    /// response must not move the send back to in-flight.
    settled_failed: bool,
}

/// Why the engine stopped a send it had issued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StopKind {
    /// The daemon refused it `cancelled`.
    Cancelled,
    /// Its prepares ran past their deadline (`expired`).
    Expired,
}

impl SendRun {
    fn new(job: Box<SendJob>) -> Self {
        let slots = vec![None; job.items.len()];
        Self {
            job,
            task: None,
            cancel: Arc::new(AtomicBool::new(false)),
            prepares: Arc::new(Mutex::new(slots)),
            prepared: Arc::new(Mutex::new(None)),
            issue: Arc::new(Mutex::new(Issue::default())),
            body: Arc::new(Mutex::new(None)),
            user_paused: Arc::new(AtomicBool::new(false)),
            waiting: false,
            retried: false,
            authority: Authority::Untried,
            delete: None,
            stopped: false,
            stopping: None,
            blocked: false,
            pending_submit: false,
            client_message_id: None,
            settled_failed: false,
        }
    }

    fn issued(&self) -> bool {
        self.issue.lock().issued
    }

    fn known_prepares(&self) -> Vec<Prepare> {
        self.prepares.lock().iter().flatten().cloned().collect()
    }
}

/// A download that is running.
struct ImportRun {
    job: ImportJob,
    task: tokio::task::AbortHandle,
    /// The daemon's import handle and its generation, once begun.
    handle: Arc<Mutex<Option<(String, u64)>>>,
    /// Paused by the user.
    paused: bool,
}

/// The attachment jobs of a scope.
#[derive(Default)]
pub(super) struct MediaJobs {
    /// When the engine may act for the account.
    gate: Arc<MediaGate>,
    sends: BTreeMap<String, SendRun>,
    imports: BTreeMap<ObjectId, ImportRun>,
    waiting_imports: VecDeque<ImportJob>,
    /// Downloads stopped when the account closed; they start again at the
    /// next open.
    stopped_imports: Vec<ImportJob>,
    /// Background automatic voice-note precache downloads (`<= 16 MiB`) that
    /// run silently unless promoted by an explicit user Pull/Retry action.
    pub(super) auto_precaching: std::collections::BTreeSet<ObjectId>,
    /// The object each prepare id stands for (transfer events name prepares).
    prepares: BTreeMap<String, ObjectId>,
    /// The epoch whose open pass ran.
    passed: Option<u64>,
    /// The entries an earlier run left that nothing decided: shown as files
    /// not deleted for everyone (no conversation is known for them), by
    /// operation, with their outbox folder.
    restored: BTreeMap<String, (PathBuf, Entry)>,
    /// Entries being settled now (by operation).
    settling: std::collections::BTreeSet<String>,
    /// Messages deleted for everyone whose revoke reported a retirement
    /// still pending; asked again at the next open.
    revokes: Vec<String>,
    /// Local hides (conversation, message id, operation) of sends removed
    /// from this device while the account was closed.
    hides: Vec<(String, String, String)>,
    /// What running jobs reported while the account was closed, applied at
    /// the next open (in memory only).
    deferred: Vec<Note>,
    /// Short calls in flight (pause, resume, cancel), stopped with the
    /// account.
    aux: Vec<tokio::task::AbortHandle>,
    /// The account's node connection is live.
    pub(super) node_live: bool,
    /// The waits the engine uses.
    pub(super) timing: Timing,
    /// Removals waiting for their media to be erased first.
    removals: BTreeMap<String, (String, Value, crate::plan::Plan)>,
    /// The media locks taken for removals (by account), held until the
    /// removal ends.
    removal_locks: BTreeMap<String, media_gate::MediaLock>,
    /// One turn per send operation: the commit point, a delete for
    /// everyone, the decision on a stop, the settling of an entry an
    /// earlier run left and a removal from this device each run in turn,
    /// never two at once, and none decides from what it read before its
    /// turn (the daemon's cancel does not move the generation, so a read
    /// and a cancel of two sequences must not interleave).
    turns: BTreeMap<String, Arc<tokio::sync::Mutex<()>>>,
    /// The exclusive lock on the account's media folder, held while the
    /// account is open.
    lock: Option<media_gate::MediaLock>,
    /// The person was told the account's media is open in another process.
    told_elsewhere: bool,
}

impl MediaJobs {
    fn send_of(&self, object: &ObjectId) -> Option<&String> {
        self.sends.iter().find(|(_, run)| run.job.item(object).is_some()).map(|(id, _)| id)
    }

    /// The turn of the send under `operation` (only keys are kept).
    fn turn(&mut self, operation: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.turns.retain(|_, turn| Arc::strong_count(turn) > 1);
        self.turns.entry(operation.to_owned()).or_default().clone()
    }
}

/// What a running job reports.
pub(super) enum Note {
    /// A file's share accepted by the daemon while staging.
    Staged {
        message: String,
        index: usize,
        fraction: Fraction,
    },
    /// A file's prepare began.
    Prepared {
        message: String,
        index: usize,
        prepare: Prepare,
        path: PathBuf,
    },
    /// Every file is staged; the message send was sent.
    Uploading {
        message: String,
    },
    /// The message send answered.
    Sent {
        message: String,
        result: Result<Value, BusError>,
    },
    /// A terminal `conversation.send.changed` event arrived while the account
    /// was closed; applied at the next open.
    SendChanged(Value),
    /// A resume of a running upload answered.
    Resumed {
        message: String,
        result: Result<(), BusError>,
    },
    /// A delete for everyone ended where it ended.
    Deleted {
        message: String,
        outcome: Outcome,
    },
    /// A send refused for a missing authority goes once more.
    Retry {
        message: String,
    },
    /// What a stop of an issued send came to (decided from the states
    /// after the engine's own cancel).
    StopDecided {
        message: String,
        kind: StopKind,
        outcome: Outcome,
    },

    /// The daemon's transfer listing, read by the open pass of `epoch`.
    Listed {
        epoch: u64,
        answer: Value,
    },
    /// Entries an earlier run left were settled.
    Settled(Vec<(PathBuf, Entry, Settled)>),
    /// A pending revoke was asked again (`done`: nothing is left pending).
    Revoked {
        message_id: String,
        done: bool,
    },
    /// An account's media was erased before its removal (`key` names the
    /// removal waiting for it).
    Erased {
        key: String,
    },
    Progress(ObjectId, u64),
    Imported(ObjectId, Result<(PathBuf, Option<String>), BusError>),
    Copied(ObjectId, Result<String, String>),
    Opened(ObjectId, Result<(), String>),
}

impl Note {
    /// Whether this note is a result to keep while the account is closed.
    fn keeps(&self) -> bool {
        matches!(
            self,
            Self::Sent { .. }
                | Self::SendChanged(_)
                | Self::Deleted { .. }
                | Self::Prepared { .. }
                | Self::Settled(_)
                | Self::StopDecided { .. }
        )
    }

    /// Whether this note may be applied while the account is closed (local
    /// file results only).
    fn local(&self) -> bool {
        matches!(self, Self::Copied(..) | Self::Opened(..) | Self::Erased { .. })
    }
}

impl Task {
    /// Starts (or pauses, resumes, cancels) an attachment job.
    pub(super) fn media(&mut self, job: Job) {
        let Some(account) = self.scope.account().map(|a| a.as_str().to_owned()) else { return };
        match job {
            Job::Send(job) => {
                if self.media_jobs.sends.get(&job.message).is_some_and(|run| {
                    run.task.is_some()
                        || run.pending_submit
                        || run.delete.is_some()
                        || run.stopped
                        || run.stopping.is_some()
                }) {
                    return;
                }
                let issued = self
                    .media_jobs
                    .sends
                    .get(&job.message)
                    .is_some_and(|run| run.job.operation == job.operation && run.issued());
                let send_at = self.next_outgoing_at();
                let mut events = self.translator.media_sending(&job, send_at);
                if issued {
                    // It may have been sent already: it never shows a
                    // plain (local) Cancel again, only Delete for everyone.
                    events.extend(self.translator.media_waiting(&job));
                }
                self.emit(events);
                if self.gated(&account).is_none()
                    && self.media_jobs.told_elsewhere
                    && self.link == Link::Live
                {
                    self.resume_media();
                }
                if self.gated(&account).is_none() && self.media_jobs.told_elsewhere {
                    let failed =
                        self.translator.media_send_failed(&job, key::MEDIA_OPEN_ELSEWHERE, now());
                    self.emit(failed);
                    return;
                }
                let mut run = self
                    .media_jobs
                    .sends
                    .remove(&job.message)
                    .unwrap_or_else(|| SendRun::new(job.clone()));
                if run.job.operation != job.operation {
                    // A new operation (after a cancel or an expired prepare):
                    // nothing of the old prepares is used again.
                    *run.prepares.lock() = vec![None; job.items.len()];
                    *run.issue.lock() = Issue::default();
                    *run.body.lock() = None;
                    run.client_message_id = None;
                }
                run.job = job;
                // The person's own Retry: the only act that lifts a block.
                run.blocked = false;
                run.pending_submit = false;
                run.settled_failed = false;
                run.user_paused.store(false, Ordering::SeqCst);
                run.retried = false;
                run.authority = Authority::Untried;
                run.issue.lock().stopped = false;
                // Best effort here: the commit point before the message send
                // checks the entry and stops the send when it is not there.
                let _ = self.persist_send(&account, &run);
                self.spawn_send(&account, &mut run);
                let message = run.job.message.clone();
                self.media_jobs.sends.insert(message, run);
            }
            Job::Pause { object } => self.pause_media(&account, &object),
            Job::Resume { object } => self.resume_media_job(&account, &object),
            Job::Import(job) => {
                let stale = self.translator.clear_missing_local_file(&job.object);
                if !stale.is_empty() {
                    self.emit(stale);
                }
                let is_auto = self.media_jobs.auto_precaching.contains(&job.object);
                if self.media_jobs.imports.contains_key(&job.object) {
                    if !is_auto {
                        let events = self.translator.media_progress(&job.object, 0);
                        if !events.is_empty() {
                            self.emit(events);
                        }
                    }
                    return;
                }
                if let Some(pos) =
                    self.media_jobs.waiting_imports.iter().position(|j| j.object == job.object)
                {
                    if !is_auto {
                        // Promote an explicit user click ahead of background auto-precaches.
                        if let Some(promoted) = self.media_jobs.waiting_imports.remove(pos) {
                            if self.media_jobs.imports.len() < MAX_IMPORTS {
                                self.start_import(&account, promoted);
                            } else {
                                self.media_jobs.waiting_imports.push_front(promoted);
                                let events = self.translator.media_import_waiting(&job.object);
                                if !events.is_empty() {
                                    self.emit(events);
                                }
                            }
                        }
                    }
                    return;
                }
                if let Some(pos) =
                    self.media_jobs.stopped_imports.iter().position(|j| j.object == job.object)
                {
                    if !is_auto {
                        let stopped = self.media_jobs.stopped_imports.remove(pos);
                        if self.gated(&account).is_some() {
                            if self.media_jobs.imports.len() < MAX_IMPORTS {
                                self.start_import(&account, stopped);
                            } else {
                                self.media_jobs.waiting_imports.push_front(stopped);
                                let events = self.translator.media_import_waiting(&job.object);
                                if !events.is_empty() {
                                    self.emit(events);
                                }
                            }
                        } else {
                            let events = self
                                .translator
                                .media_import_failed(&job.object, key::MEDIA_WAITING);
                            if !events.is_empty() {
                                self.emit(events);
                            }
                        }
                    }
                    return;
                }
                if self.media_jobs.imports.len() >= MAX_IMPORTS {
                    // Its turn comes when one of the running three ends.
                    if !is_auto {
                        let events = self.translator.media_import_waiting(&job.object);
                        self.emit(events);
                        self.media_jobs.waiting_imports.push_front(job);
                    } else {
                        self.media_jobs.waiting_imports.push_back(job);
                    }
                    return;
                }
                self.start_import(&account, job);
            }
            Job::Copy { object, from, to } => {
                let internal = self.internal.clone();
                tokio::spawn(async move {
                    let result = std::fs::copy(&from, &to)
                        .map(|_| to.display().to_string())
                        .map_err(|e| e.to_string());
                    let _ = internal.send(Internal::Media(Note::Copied(object, result)));
                });
            }
            Job::Open { object, path } => {
                let internal = self.internal.clone();
                tokio::task::spawn_blocking(move || {
                    let result = open_with_system(&path);
                    let _ = internal.send(Internal::Media(Note::Opened(object, result)));
                });
            }
            Job::Cancel { object } => self.cancel_media(&account, &object),
            Job::RetryDelete { object } => self.retry_delete(&account, &object),
            Job::RemoveLocally { object } => self.remove_locally(&account, &object),
        }
    }

    /// The account's calls under the epoch it is open in, if it is open.
    fn gated(&self, account: &str) -> Option<Gated> {
        let epoch = self.media_jobs.gate.epoch(account)?;
        Some(Gated {
            client: self.client.clone(),
            gate: self.media_jobs.gate.clone(),
            account: account.to_owned(),
            epoch,
        })
    }

    /// Runs the send task of `run`. With the account closed it waits for
    /// the next open.
    fn spawn_send(&mut self, account: &str, run: &mut SendRun) {
        // The one gate of every path that issues the message send: a send
        // held back for an identity change goes again only after the
        // person's own Retry (which clears the block before it gets here).
        if run.blocked {
            run.waiting = false;
            return;
        }
        let Some(folder) = self.media_folder(account) else {
            let reason = crate::translate::reason::keyed(
                key::FILE,
                &[("reason", "no folder for the outbox")],
            );
            let events = self.translator.media_send_failed(&run.job, &reason, now());
            self.emit(events);
            return;
        };
        let Some(gated) = self.gated(account) else {
            run.waiting = true;
            return;
        };
        run.waiting = false;
        run.pending_submit = false;
        run.settled_failed = false;
        run.cancel.store(false, Ordering::SeqCst);
        media_gate::watch_cancel(&folder, &run.cancel);
        let outbox = outbox::folder(&folder, &run.job.operation);
        let turn = self.media_jobs.turn(&run.job.operation);
        let context = SendContext {
            gated,
            turn,
            #[cfg(test)]
            commit_hold: self.media_jobs.timing.commit_hold.clone(),
            internal: self.internal.clone(),
            outbox,
            cancel: run.cancel.clone(),
            prepares: run.prepares.clone(),
            prepared: run.prepared.clone(),
            issue: run.issue.clone(),
            body: run.body.clone(),
            user_paused: run.user_paused.clone(),
            waits: self.media_jobs.timing.reconcile.clone(),
        };
        let job = run.job.clone();
        let task = tokio::spawn(async move {
            let message = job.message.clone();
            let result = send(&context, &job).await;
            let _ = context.internal.send(Internal::Media(Note::Sent { message, result }));
        });
        run.task = Some(task.abort_handle());
    }

    /// Writes the outbox entry of `run` (keeping what the entry holds: a
    /// prepare or the delete it recorded is never cleared here).
    fn persist_send(&self, account: &str, run: &SendRun) -> std::io::Result<()> {
        // Nothing of a closed account is written.
        if self.media_jobs.gate.epoch(account).is_none() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "the account is closed",
            ));
        }
        let Some(folder) = self.media_folder(account) else {
            return Err(std::io::Error::other("no media folder"));
        };
        let dir = outbox::folder(&folder, &run.job.operation);
        let prepares = run.prepares.lock().clone();
        let prepared = run.prepared.lock().clone();
        let paused = run.user_paused.load(Ordering::SeqCst);
        let deleting = run.delete.is_some();
        let blocked = run.blocked;
        let written = outbox::upsert(
            &dir,
            || Entry::of(&run.job, &prepares),
            |entry| {
                entry.update(&run.job, &prepares);
                entry.user_paused = paused;
                entry.deleting |= deleting;
                entry.blocked = blocked;
                if let Some(prepared) = prepared.as_deref() {
                    entry.set_prepared(&dir, prepared);
                }
            },
        );
        if written.is_err() {
            crate::local::app_log::warn("attachment outbox entry not written");
        }
        written
    }

    /// Runs `calls` for the account while it is open (short calls whose
    /// answers change nothing here).
    fn spawn_aux<F>(&mut self, account: &str, calls: impl FnOnce(Gated) -> F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let Some(gated) = self.gated(account) else { return };
        let task = tokio::spawn(calls(gated));
        self.media_jobs.aux.retain(|t| !t.is_finished());
        self.media_jobs.aux.push(task.abort_handle());
    }

    fn pause_media(&mut self, account: &str, object: &ObjectId) {
        if let Some(run) = self.media_jobs.imports.get_mut(object) {
            // A download pauses through the daemon's download form.
            let Some((id, generation)) = run.handle.lock().clone() else { return };
            run.paused = true;
            self.spawn_aux(account, move |gated| async move {
                let body = json!({ "import_id": id, "generation": generation });
                if let Err(error) =
                    gated.call(&gated.request("attachment.transfer.pause", body)).await
                {
                    tracing_code(&error);
                }
            });
            let fraction = self.translator.transfer_fraction(object);
            let events = self.translator.media_paused_at_share(object, fraction);
            self.emit(events);
            return;
        }
        let Some(message) = self.media_jobs.send_of(object).cloned() else { return };
        let Some(run) = self.media_jobs.sends.get_mut(&message) else { return };
        if !run.issued() || run.delete.is_some() {
            return;
        }
        run.user_paused.store(true, Ordering::SeqCst);
        let prepares = run.known_prepares();
        let job = run.job.clone();
        self.spawn_aux(account, move |gated| async move {
            for prepare in prepares {
                let body = json!({ "prepare_id": prepare.id });
                if let Err(error) =
                    gated.call(&gated.request("attachment.transfer.pause", body)).await
                {
                    tracing_code(&error);
                }
            }
        });
        if let Some(run) = self.media_jobs.sends.get(&message) {
            let _ = self.persist_send(account, run);
        }
        let events = self.translator.media_paused(&job);
        self.emit(events);
    }

    fn resume_media_job(&mut self, account: &str, object: &ObjectId) {
        if let Some(run) = self.media_jobs.imports.get_mut(object) {
            let Some((id, generation)) = run.handle.lock().clone() else { return };
            run.paused = false;
            self.spawn_aux(account, move |gated| async move {
                let body = json!({ "import_id": id, "generation": generation });
                if let Err(error) =
                    gated.call(&gated.request("attachment.transfer.resume", body)).await
                {
                    tracing_code(&error);
                }
            });
            let events = self.translator.media_resumed_object(object);
            self.emit(events);
            return;
        }
        let Some(message) = self.media_jobs.send_of(object).cloned() else {
            // A paused send not held here: send it again from what the
            // translator knows.
            if let Some(job) = self.translator_media(object) {
                self.media(Job::Send(job));
            }
            return;
        };
        let Some(mut run) = self.media_jobs.sends.remove(&message) else { return };
        if run.delete.is_some() {
            self.media_jobs.sends.insert(message, run);
            return;
        }
        run.user_paused.store(false, Ordering::SeqCst);
        let _ = self.persist_send(account, &run);
        let events = self.translator.media_resumed(&run.job);
        self.emit(events);
        if run.issued() {
            // The daemon may hold the upload paused (running, or drained and
            // started paused again): resume it first; a send with no upload
            // running goes again on `not_ready`.
            let prepares = run.known_prepares();
            let internal = self.internal.clone();
            let resumed = message.clone();
            self.spawn_aux(account, move |gated| async move {
                let mut result = Ok(());
                for prepare in prepares {
                    let body = json!({ "prepare_id": prepare.id });
                    if let Err(error) =
                        gated.call(&gated.request("attachment.transfer.resume", body)).await
                    {
                        result = Err(error);
                    }
                }
                let _ = internal.send(Internal::Media(Note::Resumed { message: resumed, result }));
            });
            if run.task.is_none() && !run.waiting && !run.pending_submit {
                run.waiting = true;
            }
        } else if run.task.is_none() {
            self.spawn_send(account, &mut run);
        }
        self.media_jobs.sends.insert(message, run);
    }

    /// The account's stream opened: the account is open (a new epoch) and
    /// the open pass runs once for it.
    pub(super) fn resume_media(&mut self) {
        let Some(account) = self.scope.account().map(|a| a.as_str().to_owned()) else { return };
        let folder = self.media_folder(&account);
        let epoch = match self.media_jobs.gate.epoch(&account) {
            Some(epoch) => epoch,
            None => {
                if let Some(folder) = &folder {
                    // Only one process acts for the account's media.
                    if !self.hold_media_lock(folder) {
                        return;
                    }
                    // An account opened again lifts the mark of a removal
                    // that happened, and its seal.
                    media_gate::reopened(folder);
                    media_gate::unseal(folder);
                }
                self.media_jobs.gate.open(&account, folder.clone())
            }
        };
        if self.media_jobs.passed == Some(epoch) {
            return;
        }
        self.media_jobs.passed = Some(epoch);
        // 1. What was learned while the account was closed.
        for note in std::mem::take(&mut self.media_jobs.deferred) {
            self.on_media(note);
        }
        // 2. Pending revokes, then the entries an earlier run of the
        // desktop left.
        for message_id in self.media_jobs.revokes.clone() {
            let internal = self.internal.clone();
            self.spawn_aux(&account, move |gated| async move {
                let done = media_delete::revoke(&gated, &message_id).await;
                let _ = internal.send(Internal::Media(Note::Revoked { message_id, done }));
            });
        }
        for (conversation, id, operation) in std::mem::take(&mut self.media_jobs.hides) {
            self.spawn_aux(&account, move |gated| async move {
                let request = BusRequest::new(
                    Some(&gated.account),
                    "message",
                    "conversation.delete",
                    json!({ "conversation_id": conversation, "message_id": id, "scope": "local" }),
                )
                .with_operation_id(format!("remove:{operation}"));
                if let Err(error) = gated.call(&request).await {
                    tracing_code(&error);
                }
            });
        }
        self.settle_entries(&account, None);
        // 3, 4. The daemon's transfers: paused uploads the user did not
        // pause are resumed.
        let internal = self.internal.clone();
        self.spawn_aux(&account, move |gated| async move {
            let listed = gated
                .call(&gated.request("attachment.transfer.list", json!({ "limit": 128 })))
                .await;
            if let Ok(answer) = listed {
                let _ = internal.send(Internal::Media(Note::Listed { epoch: gated.epoch, answer }));
            }
        });
        // 5. Deletes continue.
        let deleting: Vec<String> = self
            .media_jobs
            .sends
            .iter()
            .filter(|(_, run)| {
                run.delete.as_ref().is_some_and(|d| d.task.is_none() && d.shown == Shown::Working)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for message in deleting {
            self.spawn_delete(&account, &message);
        }
        // Stops whose decision was not known yet are decided again.
        let stopping: Vec<(String, StopKind)> = self
            .media_jobs
            .sends
            .iter()
            .filter_map(|(id, run)| run.stopping.map(|kind| (id.clone(), kind)))
            .collect();
        for (message, kind) in stopping {
            self.spawn_stop(&account, &message, kind);
        }
        // Async `SDK-LAT-SEND-02` sends still awaiting terminal settlement are
        // reconciled via `conversation.send.status` after reconnect or unlock.
        let reconcile: Vec<Fetch> = self
            .media_jobs
            .sends
            .values()
            .filter(|run| run.pending_submit && run.task.is_none() && run.delete.is_none())
            .map(|run| Fetch::SendStatus(format!("{}:send", run.job.operation)))
            .collect();
        if !reconcile.is_empty() {
            self.spawn_fetches(reconcile);
        }
        // 6. Waiting sends go again (not those the user paused).
        let waiting: Vec<String> = self
            .media_jobs
            .sends
            .iter()
            .filter(|(_, run)| {
                run.waiting
                    && run.task.is_none()
                    && run.delete.is_none()
                    && !run.user_paused.load(Ordering::SeqCst)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for message in waiting {
            if let Some(mut run) = self.media_jobs.sends.remove(&message) {
                self.spawn_send(&account, &mut run);
                self.media_jobs.sends.insert(message, run);
            }
        }
        // 7. Stopped downloads start again.
        for job in std::mem::take(&mut self.media_jobs.stopped_imports) {
            self.media(Job::Import(job));
        }
    }

    /// Takes (or keeps) the exclusive lock on the account's media folder.
    /// When another process holds it, the person is told once and the
    /// account's media stays shut in this one.
    fn hold_media_lock(&mut self, folder: &Path) -> bool {
        if self.media_jobs.lock.is_some() {
            return true;
        }
        match media_gate::take_lock(folder) {
            Ok(Some(lock)) => {
                self.media_jobs.lock = Some(lock);
                self.media_jobs.told_elsewhere = false;
                true
            }
            Ok(None) => {
                if !std::mem::replace(&mut self.media_jobs.told_elsewhere, true) {
                    self.emit(vec![media_notice(key::MEDIA_OPEN_ELSEWHERE)]);
                }
                false
            }
            Err(error) => {
                crate::local::app_log::warn(&format!(
                    "the media folder could not be locked: {:?}",
                    error.kind()
                ));
                false
            }
        }
    }

    /// The account left the open set (locked, timed out, its stream says it
    /// is not open, the daemon went away, its scope ended): its epoch ends
    /// at once, and its running jobs stop. Sends wait for the next open,
    /// deletes continue then, downloads start again then.
    pub(super) fn close_media(&mut self) {
        self.stop_all_call_transports();
        // Another process may act for the account's media now.
        self.media_jobs.lock = None;
        if let Some(account) = self.scope.account().map(|a| a.as_str().to_owned()) {
            self.media_jobs.gate.close(&account);
            // Its outbox and private folder are neither read nor written
            // until it opens again.
            if let Some(folder) = self.media_folder(&account) {
                crate::local::avatar_cache::evict_account(&folder);
                media_gate::seal(&folder);
            }
        }
        for run in self.media_jobs.sends.values_mut() {
            if let Some(task) = run.task.take() {
                task.abort();
                run.cancel.store(true, Ordering::SeqCst);
                run.waiting = true;
            }
            if let Some(delete) = &mut run.delete
                && let Some(task) = delete.task.take()
            {
                task.abort();
            }
        }
        let imports = std::mem::take(&mut self.media_jobs.imports);
        for (_, run) in imports {
            run.task.abort();
            self.media_jobs.stopped_imports.push(run.job);
        }
        self.media_jobs.stopped_imports.extend(self.media_jobs.waiting_imports.drain(..));
        for task in self.media_jobs.aux.drain(..) {
            task.abort();
        }
    }

    /// The node connection changed: a send refused for a missing authority
    /// goes once more when it is live, and pending voice-note precaches
    /// re-arm cleanly upon transition back to live connectivity.
    pub(super) fn media_networking(&mut self, live: bool) {
        let was_live = self.media_jobs.node_live;
        self.media_jobs.node_live = live;
        if !live {
            return;
        }
        let Some(account) = self.scope.account().map(|a| a.as_str().to_owned()) else { return };
        let retry: Vec<String> = self
            .media_jobs
            .sends
            .iter()
            .filter(|(_, run)| run.authority == Authority::Waiting && run.task.is_none())
            .map(|(id, _)| id.clone())
            .collect();
        for message in retry {
            self.retry_authority(&account, &message);
        }
        // Sends that waited for the relay go again too.
        let waiting: Vec<String> = self
            .media_jobs
            .sends
            .iter()
            .filter(|(_, run)| {
                run.waiting
                    && run.task.is_none()
                    && run.delete.is_none()
                    && !run.user_paused.load(Ordering::SeqCst)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for message in waiting {
            if let Some(mut run) = self.media_jobs.sends.remove(&message) {
                self.spawn_send(&account, &mut run);
                self.media_jobs.sends.insert(message, run);
            }
        }
        if !was_live {
            for job in self.translator.rearm_voice_precaches() {
                self.enqueue_auto_precache(job);
            }
        }
    }

    /// Schedules a background voice-note precache import without clobbering any
    /// active or explicit transfer state.
    pub(super) fn enqueue_auto_precache(&mut self, job: ImportJob) {
        if self.media_jobs.imports.contains_key(&job.object)
            || self.media_jobs.waiting_imports.iter().any(|j| j.object == job.object)
            || self.media_jobs.stopped_imports.iter().any(|j| j.object == job.object)
        {
            return;
        }
        self.media_jobs.auto_precaching.insert(job.object.clone());
        self.media(Job::Import(job));
    }

    /// Whether the account is connected: the stream is live and its node
    /// connection is too.
    fn connected(&self) -> bool {
        self.link == Link::Live && !self.transport_disconnected && self.media_jobs.node_live
    }

    fn retry_authority(&mut self, account: &str, message: &str) {
        let Some(mut run) = self.media_jobs.sends.remove(message) else { return };
        if run.authority == Authority::Waiting && run.task.is_none() && run.delete.is_none() {
            run.authority = Authority::Retried;
            self.spawn_send(account, &mut run);
        }
        self.media_jobs.sends.insert(message.to_owned(), run);
    }

    /// Settles the entries an earlier run of the desktop left (all those
    /// not held or shown, or only `only`), by cancelling what is not
    /// cancelled yet and reading the states after the cancel; an entry
    /// whose result stays unknown is settled again at the next open.
    fn settle_entries(&mut self, account: &str, only: Option<&str>) {
        let Some(folder) = self.media_folder(account) else { return };
        let held: Vec<String> =
            self.media_jobs.sends.values().map(|run| run.job.operation.clone()).collect();
        let entries: Vec<(PathBuf, Entry)> = outbox::list(&folder)
            .into_iter()
            .filter(|(_, entry)| match only {
                Some(operation) => entry.operation == operation,
                None => !self.media_jobs.restored.contains_key(&entry.operation),
            })
            .filter(|(_, entry)| {
                !held.contains(&entry.operation)
                    && !self.media_jobs.settling.contains(&entry.operation)
            })
            .collect();
        if entries.is_empty() || self.media_jobs.gate.epoch(account).is_none() {
            return;
        }
        let mut turns = Vec::with_capacity(entries.len());
        for (_, entry) in &entries {
            self.media_jobs.settling.insert(entry.operation.clone());
            turns.push(self.media_jobs.turn(&entry.operation));
        }
        let internal = self.internal.clone();
        self.spawn_aux(account, move |gated| async move {
            let mut settled = Vec::with_capacity(entries.len());
            for ((dir, entry), turn) in entries.into_iter().zip(turns) {
                let _turn = turn.lock_owned().await;
                let result =
                    if gated.open() { settle(&gated, &entry).await } else { Settled::Unknown };
                settled.push((dir, entry, result));
            }
            let _ = internal.send(Internal::Media(Note::Settled(settled)));
        });
    }

    /// Applies what settling the entries of an earlier run came to: a send
    /// proven never delivered is erased (with a notice that it was not
    /// sent, unless the user had deleted it); one nothing decides is shown
    /// as not deleted for everyone, with Retry and Remove from this device.
    fn settled(&mut self, settled: Vec<(PathBuf, Entry, Settled)>) -> Vec<DomainEvent> {
        let (mut lost, mut undecided, mut stopped) = (false, false, false);
        let mut events = Vec::new();
        for (dir, entry, result) in settled {
            self.media_jobs.settling.remove(&entry.operation);
            match result {
                Settled::Silent | Settled::Lost => {
                    lost |= matches!(result, Settled::Lost);
                    outbox::erase(&dir);
                    if self.media_jobs.restored.remove(&entry.operation).is_some() {
                        events.extend(self.translator.media_restored_removed(&entry.objects()));
                    }
                }
                Settled::Undecided => {
                    let fresh = !self.media_jobs.restored.contains_key(&entry.operation);
                    if entry.deleting {
                        undecided |= fresh;
                    } else {
                        stopped |= fresh;
                    }
                    events.extend(self.translator.media_restored(&entry.files(), entry.deleting));
                    self.media_jobs.restored.insert(entry.operation.clone(), (dir, entry));
                }
                Settled::Unknown => {
                    if self.media_jobs.restored.contains_key(&entry.operation) {
                        events
                            .extend(self.translator.media_restored(&entry.files(), entry.deleting));
                    }
                }
            }
        }
        if lost {
            events.push(media_notice(key::MEDIA_RESTART_UNFINISHED));
        }
        if undecided {
            events.push(media_notice(key::MEDIA_RESTART_UNDECIDED));
        }
        if stopped {
            events.push(media_notice(key::MEDIA_RESTART_STOPPED));
        }
        events
    }

    /// The restored entry `object` belongs to, by operation.
    fn restored_of(&self, object: &ObjectId) -> Option<String> {
        self.media_jobs
            .restored
            .iter()
            .find(|(_, (_, entry))| entry.objects().contains(object))
            .map(|(operation, _)| operation.clone())
    }

    fn cancel_media(&mut self, account: &str, object: &ObjectId) {
        if let Some(operation) = self.restored_of(object) {
            // Delete for everyone on a send an earlier run left: no body, so
            // it can only end deleted (never delivered) or undecided.
            if self.media_jobs.settling.contains(&operation) {
                return;
            }
            if let Some((dir, entry)) = self.media_jobs.restored.get_mut(&operation) {
                // The intent is recorded first; when the store refuses it,
                // nothing is called and the files stay as they were.
                let recorded = if self.media_jobs.gate.epoch(account).is_some() {
                    outbox::update(dir, &operation, |kept| {
                        kept.deleting = true;
                        outbox::Change::Write
                    })
                    .map(|_| ())
                } else {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "the account is closed",
                    ))
                };
                if let Err(error) = recorded {
                    let method = ramflux_desktop_core::methods::OBJECT_CANCEL;
                    let context_id = self.translator.object_context_id(object);
                    self.emit(vec![file_failure(method, &error.to_string(), context_id)]);
                    return;
                }
                entry.deleting = true;
                let objects = entry.objects();
                let events = self.translator.media_restored_deleting(&objects);
                self.emit(events);
            }
            self.settle_entries(account, Some(&operation));
            return;
        }
        if let Some(message) = self.media_jobs.send_of(object).cloned() {
            self.cancel_send(account, &message);
            return;
        }
        self.media_jobs.auto_precaching.remove(object);
        self.media_jobs.waiting_imports.retain(|job| &job.object != object);
        self.media_jobs.stopped_imports.retain(|job| &job.object != object);
        let held = self.media_jobs.imports.remove(object);
        if let Some(run) = &held {
            run.task.abort();
            if let Some((id, _)) = run.handle.lock().clone() {
                if let Some(folder) = self.media_folder(account) {
                    media_gate::forget_import(&folder, &id);
                }
                self.spawn_aux(account, move |gated| async move {
                    let request =
                        gated.request("attachment.import.cancel", json!({ "import_id": id }));
                    let _ = gated.call(&request).await;
                });
            }
        }
        let events = self.translator.media_import_cancelled(object);
        self.emit(events);
        self.next_import(account);
    }

    /// Cancel of a send: before its message send was issued it only stops
    /// the staging; afterwards it is Delete for everyone.
    fn cancel_send(&mut self, account: &str, message: &str) {
        let Some(run) = self.media_jobs.sends.get_mut(message) else { return };
        if run.delete.is_some() {
            return;
        }
        // It may have been issued once a prepare is known or the message
        // send went: then Cancel is Delete for everyone.
        if run.issued() || !run.known_prepares().is_empty() {
            self.delete_send(account, message);
            return;
        }
        let issued = {
            let mut issue = run.issue.lock();
            issue.stopped = true;
            issue.issued
        };
        run.cancel.store(true, Ordering::SeqCst);
        if issued {
            self.delete_send(account, message);
            return;
        }
        // Nothing may have been issued yet (no prepare recorded, no message
        // send): the staging stops and the row leaves; nothing goes to the
        // daemon.
        let Some(run) = self.media_jobs.sends.remove(message) else { return };
        if let Some(task) = &run.task {
            task.abort();
        }
        if let Some(folder) = self.media_folder(account) {
            outbox::erase(&outbox::folder(&folder, &run.job.operation));
        }
        let events = self.translator.media_send_deleted(&run.job);
        self.emit(events);
    }

    /// Delete for everyone of an issued send: the intent is recorded in its
    /// outbox entry before anything else; when the store refuses it, no call
    /// is made and the row stays as it was (the confirm can be repeated).
    /// Then the send's own call is left to answer, and the procedure runs.
    fn delete_send(&mut self, account: &str, message: &str) {
        let Some(run) = self.media_jobs.sends.get_mut(message) else { return };
        run.delete =
            Some(DeleteRun { task: None, again: false, message_id: None, shown: Shown::Working });
        let recorded =
            self.media_jobs.sends.get(message).map(|run| self.persist_send(account, run));
        let Some(run) = self.media_jobs.sends.get_mut(message) else { return };
        if let Some(Err(error)) = recorded {
            run.delete = None;
            let context_id = Some(run.job.context.as_str().to_owned());
            let failure = file_failure(
                ramflux_desktop_core::methods::OBJECT_CANCEL,
                &error.to_string(),
                context_id,
            );
            self.emit(vec![failure]);
            return;
        }
        run.issue.lock().stopped = true;
        run.cancel.store(true, Ordering::SeqCst);
        let job = run.job.clone();
        let events = self.translator.media_deleting(&job);
        self.emit(events);
        // One cancel sequence per send at a time: a stop being decided
        // hands over to the delete when it ends.
        if self.media_jobs.sends.get(message).is_some_and(|r| r.stopping.is_none()) {
            self.spawn_delete(account, message);
        }
    }

    /// Runs the delete of `message` (with the account open; otherwise it
    /// waits for the next open). A procedure still running is never stopped
    /// and run a second time beside it (its cancel may be on its way to the
    /// daemon): it is asked to run again once it ended.
    fn spawn_delete(&mut self, account: &str, message: &str) {
        let Some(gated) = self.gated(account) else { return };
        let Some(operation) = self.media_jobs.sends.get(message).map(|r| r.job.operation.clone())
        else {
            return;
        };
        let turn = self.media_jobs.turn(&operation);
        let Some(run) = self.media_jobs.sends.get_mut(message) else { return };
        let Some(delete) = &mut run.delete else { return };
        if delete.task.is_some() {
            delete.again = true;
            return;
        }
        let input = DeleteInput {
            operation: run.job.operation.clone(),
            body: run.body.lock().clone(),
            prepares: run.prepares.lock().iter().flatten().cloned().collect(),
            message_id: delete.message_id.clone(),
            waits: self.media_jobs.timing.replay.clone(),
        };
        let internal = self.internal.clone();
        let message = message.to_owned();
        let task = tokio::spawn(async move {
            let outcome = {
                let _turn = turn.lock_owned().await;
                if gated.open() {
                    media_delete::resolve(&gated, &input).await
                } else {
                    Outcome::Stopped { message_id: None }
                }
            };
            if let Some(body) = input.body {
                crate::bus::wipe(body);
            }
            let _ = internal.send(Internal::Media(Note::Deleted { message, outcome }));
        });
        delete.task = Some(task.abort_handle());
    }

    /// Retry of a delete that did not finish: the procedure runs again (a
    /// prepare already cancelled is never cancelled again).
    fn retry_delete(&mut self, account: &str, object: &ObjectId) {
        if let Some(operation) = self.restored_of(object) {
            if let Some((_, entry)) = self.media_jobs.restored.get(&operation) {
                let events = self.translator.media_restored_deleting(&entry.objects());
                self.emit(events);
            }
            self.settle_entries(account, Some(&operation));
            return;
        }
        let Some(message) = self.media_jobs.send_of(object).cloned() else { return };
        let Some(run) = self.media_jobs.sends.get_mut(&message) else { return };
        let Some(delete) = &mut run.delete else { return };
        if delete.shown == Shown::Working {
            return;
        }
        delete.shown = Shown::Working;
        let job = run.job.clone();
        let events = self.translator.media_deleting(&job);
        self.emit(events);
        self.spawn_delete(account, &message);
    }

    /// Remove from this device of a delete that did not finish: the entry
    /// and its copies go and the row leaves; with the message id known the
    /// message is also deleted on this account's devices only.
    fn remove_locally(&mut self, account: &str, object: &ObjectId) {
        if let Some(operation) = self.restored_of(object) {
            if self.media_jobs.settling.contains(&operation) {
                return;
            }
            if let Some((dir, entry)) = self.media_jobs.restored.remove(&operation) {
                outbox::erase(&dir);
                let events = self.translator.media_restored_removed(&entry.objects());
                self.emit(events);
            }
            return;
        }
        let Some(message) = self.media_jobs.send_of(object).cloned() else { return };
        let decided = self.media_jobs.sends.get(&message).is_some_and(|run| match &run.delete {
            Some(d) => matches!(d.shown, Shown::Undecided | Shown::NotDeleted) && d.task.is_none(),
            None => run.stopped,
        });
        if !decided {
            return;
        }
        let Some(run) = self.media_jobs.sends.remove(&message) else { return };
        if let Some(task) = &run.task {
            task.abort();
        }
        if let Some(id) = run.delete.as_ref().and_then(|d| d.message_id.clone()) {
            let conversation = run.job.context.to_string();
            let operation = run.job.operation.clone();
            if self.gated(account).is_none() {
                // Closed: the local hide waits in memory for the next open.
                self.media_jobs.hides.push((conversation, id, operation));
                self.forget_send(account, &run);
                let events = self.translator.media_send_deleted(&run.job);
                self.emit(events);
                return;
            }
            let turn = self.media_jobs.turn(&operation);
            self.spawn_aux(account, move |gated| async move {
                let _turn = turn.lock_owned().await;
                let request = BusRequest::new(
                    Some(&gated.account),
                    "message",
                    "conversation.delete",
                    json!({ "conversation_id": conversation, "message_id": id, "scope": "local" }),
                )
                .with_operation_id(format!("remove:{operation}"));
                if let Err(error) = gated.call(&request).await {
                    tracing_code(&error);
                }
            });
        }
        self.forget_send(account, &run);
        let events = self.translator.media_send_deleted(&run.job);
        self.emit(events);
    }

    fn start_import(&mut self, account: &str, job: ImportJob) {
        let is_auto = self.media_jobs.auto_precaching.contains(&job.object);
        let Some(folder) = self.media_folder(account) else {
            self.media_jobs.auto_precaching.remove(&job.object);
            if !is_auto {
                let reason = crate::translate::reason::keyed(
                    key::FILE,
                    &[("reason", "no folder for downloaded files")],
                );
                let events = self.translator.media_import_failed(&job.object, &reason);
                self.emit(events);
            }
            return;
        };
        let Some(gated) = self.gated(account) else {
            self.media_jobs.stopped_imports.push(job);
            return;
        };
        // Explicit pulls show "Downloading" until the first share arrives;
        // background voice-note precaches run silently until completed.
        if !is_auto {
            let events = self.translator.media_progress(&job.object, 0);
            self.emit(events);
        }
        let handle = Arc::new(Mutex::new(None));
        let (internal, held) = (self.internal.clone(), handle.clone());
        let object = job.object.clone();
        let running = job.clone();
        let task = tokio::spawn(async move {
            let result = import(&gated, &job, &folder, &held, &internal).await;
            let _ = internal.send(Internal::Media(Note::Imported(job.object, result)));
        });
        self.media_jobs.imports.insert(
            object,
            ImportRun { job: running, task: task.abort_handle(), handle, paused: false },
        );
    }

    fn next_import(&mut self, account: &str) {
        while self.media_jobs.imports.len() < MAX_IMPORTS {
            let Some(job) = self.media_jobs.waiting_imports.pop_front() else { return };
            self.start_import(account, job);
        }
    }

    fn translator_media(&self, object: &ObjectId) -> Option<Box<SendJob>> {
        match crate::plan::Known::media(&self.translator, object) {
            Some(MediaRef::Outgoing(job)) => Some(job.clone()),
            _ => None,
        }
    }

    /// An `attachment.transfer.changed` snapshot from the account stream. A
    /// pause the user did not make is resumed (with the account open).
    pub(super) fn transfer_changed(&mut self, body: &Value) {
        if body["direction"].as_str() != Some("upload") {
            return;
        }
        let Some(object) = body["prepare_id"]
            .as_str()
            .and_then(|prepare| self.media_jobs.prepares.get(prepare))
            .cloned()
        else {
            return;
        };
        let Some(message) = self.media_jobs.send_of(&object).cloned() else { return };
        let Some(run) = self.media_jobs.sends.get(&message) else { return };
        if run.delete.is_some() {
            return;
        }
        let user_paused = run.user_paused.load(Ordering::SeqCst);
        if body["phase"].as_str() == Some("paused")
            && !user_paused
            && self.media_jobs.timing.auto_resume
        {
            let prepares = run.known_prepares();
            let flag = run.user_paused.clone();
            if let Some(account) = self.scope.account().map(|a| a.as_str().to_owned()) {
                self.spawn_aux(&account, move |gated| system_resume(gated, prepares, flag));
            }
        }
        let events = self.translator.media_upload_changed(&object, body, user_paused);
        self.emit(events);
    }

    /// Applies what a running job reported. A result that arrives while the
    /// account is closed is kept and applied at the next open.
    pub(super) fn on_media(&mut self, note: Note) {
        if let Note::Erased { key } = note {
            self.erased(&key);
            return;
        }
        let Some(account) = self.scope.account().map(|a| a.as_str().to_owned()) else { return };
        if self.media_jobs.gate.epoch(&account).is_none() {
            // Closed: no late continuation acts for the account. Results
            // are kept in memory for the next open; the rest is dropped.
            if note.keeps() {
                self.media_jobs.deferred.push(note);
                return;
            }
            if !note.local() {
                return;
            }
        }
        let events: Vec<DomainEvent> = match note {
            Note::Staged { message, index, fraction } => {
                let Some(object) = self.send_object(&message, index) else { return };
                self.translator.media_staged(&object, fraction)
            }
            Note::Prepared { message, index, prepare, path } => {
                let Some(object) = self.send_object(&message, index) else { return };
                self.media_jobs.prepares.insert(prepare.id.clone(), object.clone());
                let events = self.translator.media_prepared_path(&object, path);
                if let Some(run) = self.media_jobs.sends.get(&message)
                    && run.delete.is_none()
                {
                    let _ = self.persist_send(&account, run);
                }
                events
            }
            Note::Uploading { message } => {
                let Some(run) = self.media_jobs.sends.get(&message) else { return };
                if run.delete.is_some() || run.user_paused.load(Ordering::SeqCst) {
                    return;
                }
                self.translator.media_uploading(&run.job)
            }
            Note::Sent { message, result } => self.send_answered(&account, &message, result),
            Note::SendChanged(body) => self.apply_send_changed(&account, &body),
            Note::Resumed { message, result } => {
                // No running upload to resume (it ended meanwhile): reconcile
                // an async pending send or send again.
                if let Err(error) = result
                    && media_code(&error).as_deref() == Some("not_ready")
                    && let Some(mut run) = self.media_jobs.sends.remove(&message)
                {
                    let reconcile =
                        run.pending_submit && run.task.is_none() && run.delete.is_none();
                    let op_id = format!("{}:send", run.job.operation);
                    if !reconcile && run.task.is_none() && run.delete.is_none() {
                        self.spawn_send(&account, &mut run);
                    }
                    self.media_jobs.sends.insert(message, run);
                    if reconcile {
                        self.spawn_fetches(vec![Fetch::SendStatus(op_id)]);
                    }
                }
                return;
            }
            Note::Deleted { message, outcome } => self.delete_ended(&account, &message, outcome),
            Note::Retry { message } => {
                self.retry_authority(&account, &message);
                return;
            }
            Note::StopDecided { message, kind, outcome } => {
                self.stop_decided(&account, &message, kind, outcome)
            }

            Note::Listed { epoch, answer } => {
                if !self.media_jobs.gate.is_open(&account, epoch) {
                    return;
                }
                self.listed(&account, &answer)
            }
            Note::Settled(settled) => self.settled(settled),
            Note::Revoked { message_id, done } => {
                if done {
                    self.media_jobs.revokes.retain(|id| *id != message_id);
                }
                return;
            }
            Note::Erased { .. } => return,
            Note::Progress(object, done) => {
                if self.media_jobs.auto_precaching.contains(&object)
                    || !self.media_jobs.imports.get(&object).is_some_and(|run| !run.paused)
                {
                    return;
                }
                self.translator.media_progress(&object, done)
            }
            Note::Imported(object, result) => {
                let was_auto = self.media_jobs.auto_precaching.remove(&object);
                if self.media_jobs.imports.remove(&object).is_none() {
                    return;
                }
                let events = match result {
                    Ok((path, saved)) => self.translator.media_imported(&object, path, saved),
                    Err(error) => {
                        if was_auto {
                            self.translator.media_auto_precache_refused(&object, &error)
                        } else {
                            tracing_code(&error);
                            self.translator.media_import_refused(&object, &error)
                        }
                    }
                };
                self.next_import(&account);
                events
            }
            Note::Copied(object, result) => match result {
                Ok(path) => self.translator.media_saved(&object, &path),
                Err(reason) => {
                    let context_id = self.translator.object_context_id(&object);
                    vec![file_failure(
                        ramflux_desktop_core::methods::OBJECT_SAVE,
                        &reason,
                        context_id,
                    )]
                }
            },
            Note::Opened(object, result) => match result {
                Ok(()) => Vec::new(),
                Err(reason) => {
                    let context_id = self.translator.object_context_id(&object);
                    vec![file_failure(
                        ramflux_desktop_core::methods::OBJECT_OPEN,
                        &reason,
                        context_id,
                    )]
                }
            },
        };
        self.emit(events);
    }

    /// The open pass's transfer listing: the share of the uploads the user
    /// paused, and a resume of those paused that the user did not pause.
    fn listed(&mut self, account: &str, answer: &Value) -> Vec<DomainEvent> {
        let mut events = Vec::new();
        for row in answer["transfers"].as_array().into_iter().flatten() {
            let Some(object) =
                row["prepare_id"].as_str().and_then(|p| self.media_jobs.prepares.get(p)).cloned()
            else {
                continue;
            };
            let Some(run) =
                self.media_jobs.send_of(&object).and_then(|m| self.media_jobs.sends.get(m))
            else {
                continue;
            };
            if run.delete.is_some() {
                continue;
            }
            let total = row["total_bytes"].as_u64().unwrap_or(0);
            let done = row["unique_bytes"].as_u64().unwrap_or(0);
            if run.user_paused.load(Ordering::SeqCst) {
                events.extend(self.translator.media_paused_at(&object, Fraction::of(done, total)));
            } else if row["paused"].as_bool() == Some(true) && self.media_jobs.timing.auto_resume {
                let prepares = run.known_prepares();
                let flag = run.user_paused.clone();
                self.spawn_aux(account, move |gated| system_resume(gated, prepares, flag));
            }
        }
        events
    }

    fn send_object(&self, message: &str, index: usize) -> Option<ObjectId> {
        self.media_jobs.sends.get(message)?.job.items.get(index).map(|item| item.object.clone())
    }

    /// Handles a `conversation.send.changed` event from the account stream,
    /// updating pending-send store records and settling any matching media
    /// send or delete-for-everyone in flight.
    pub(super) fn send_changed(&mut self, body: &Value) {
        if let Some(operation_id) = body["operation_id"].as_str().filter(|s| !s.is_empty()) {
            let state = body["delivery_state"].as_str().unwrap_or_default();
            let message_id =
                body["message_id"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
            match state {
                "submitted" => {
                    self.emit(vec![DomainEvent::PendingSendStatusUpdated {
                        operation_id: operation_id.to_owned(),
                        phase: "completed".to_owned(),
                        delivered: Some(true),
                        message_id,
                    }]);
                }
                "failed" => {
                    self.emit(vec![DomainEvent::PendingSendStatusUpdated {
                        operation_id: operation_id.to_owned(),
                        phase: "failed".to_owned(),
                        delivered: Some(false),
                        message_id,
                    }]);
                }
                _ => {}
            }
        }
        self.text_send_changed(body);
        self.media_send_changed(body);
    }

    /// Routes a `conversation.send.changed` body to the media send engine,
    /// deferring terminal outcomes while the account's media gate is closed.
    pub(super) fn media_send_changed(&mut self, body: &Value) {
        let Some(account) = self.scope.account().map(|a| a.as_str().to_owned()) else { return };
        if self.media_jobs.gate.epoch(&account).is_none() {
            if matches!(body["delivery_state"].as_str(), Some("submitted" | "failed")) {
                self.media_jobs.deferred.push(Note::SendChanged(body.clone()));
            }
            return;
        }
        let events = self.apply_send_changed(&account, body);
        self.emit(events);
    }

    /// Reconciles an in-flight async media send from a `conversation.send.status`
    /// read after reconnect or unlock.
    pub(super) fn media_send_status(&mut self, operation_id: &str, value: &Value) {
        let phase = value.get("phase").and_then(Value::as_str).unwrap_or_default();
        let delivered = value.get("delivered").and_then(Value::as_bool);
        let cancelled = value.get("cancelled").and_then(Value::as_bool) == Some(true);
        let message_id = value.get("message_id").and_then(Value::as_str).filter(|s| !s.is_empty());
        let cmi = value.get("client_message_id").and_then(Value::as_str).filter(|s| !s.is_empty());
        let deliveries = value.get("deliveries").cloned().unwrap_or_else(|| json!([]));
        let synthetic = if phase == "completed" || delivered == Some(true) {
            json!({
                "operation_id": operation_id,
                "client_message_id": cmi,
                "delivery_state": "submitted",
                "message_id": message_id,
                "deliveries": deliveries,
            })
        } else if phase == "failed" || cancelled {
            let error_code = value
                .get("error_code")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    deliveries.as_array().and_then(|rows| {
                        rows.iter().find_map(|row| {
                            row["error_code"].as_str().filter(|code| !code.is_empty())
                        })
                    })
                })
                .or(cancelled.then_some("cancelled"));
            let mut body = json!({
                "operation_id": operation_id,
                "client_message_id": cmi,
                "delivery_state": "failed",
                "message_id": message_id,
                "deliveries": deliveries,
            });
            if let Some(code) = error_code {
                body["error_code"] = json!(code);
            }
            body
        } else if let Some(id) = message_id {
            let Some(account) = self.scope.account().map(|a| a.as_str().to_owned()) else {
                return;
            };
            let Some(message) = self
                .media_jobs
                .sends
                .iter()
                .find(|(_, run)| {
                    format!("{}:send", run.job.operation) == operation_id && run.delete.is_some()
                })
                .map(|(m, _)| m.clone())
            else {
                return;
            };
            if let Some(run) = self.media_jobs.sends.get_mut(&message)
                && let Some(delete) = &mut run.delete
                && delete.message_id.is_none()
            {
                delete.message_id = Some(id.to_owned());
                delete.shown = Shown::Working;
                let job = run.job.clone();
                let events = self.translator.media_deleting(&job);
                self.emit(events);
                self.spawn_delete(&account, &message);
            }
            return;
        } else {
            return;
        };
        self.media_send_changed(&synthetic);
    }

    fn send_by_event(&self, body: &Value) -> Option<String> {
        let op_id = body["operation_id"].as_str().filter(|s| !s.is_empty());
        let cmi = body["client_message_id"].as_str().filter(|s| !s.is_empty());
        if let Some(op_id) = op_id
            && let Some((message, _)) = self.media_jobs.sends.iter().find(|(_, run)| {
                format!("{}:send", run.job.operation) == op_id
                    && run
                        .client_message_id
                        .as_deref()
                        .zip(cmi)
                        .is_none_or(|(expected, actual)| expected == actual)
            })
        {
            return Some(message.clone());
        }
        if let Some(cmi) = cmi
            && let Some((message, _)) = self
                .media_jobs
                .sends
                .iter()
                .find(|(_, run)| run.client_message_id.as_deref() == Some(cmi))
        {
            return Some(message.clone());
        }
        None
    }

    fn sync_prepared_paths(&mut self, run: &SendRun) -> Vec<DomainEvent> {
        let mut events = Vec::new();
        if let Some(prepared) = run.prepared.lock().clone() {
            for (item, prep) in run.job.items.iter().zip(prepared) {
                events.extend(self.translator.media_prepared_path(&item.object, prep.path));
            }
        }
        events
    }

    fn apply_send_changed(&mut self, account: &str, body: &Value) -> Vec<DomainEvent> {
        let Some(message) = self.send_by_event(body) else { return Vec::new() };
        let state = body["delivery_state"].as_str().unwrap_or_default();
        if state == "pending" {
            // Intermediate parked state (e.g. `reason: "awaiting_device_add"`):
            // keep the send cleanly in-flight; never fail. Reconcile wire
            // `message_id` immediately if already allocated.
            let mut pending_job = None;
            let mut prep_paths = Vec::new();
            if let Some(run) = self.media_jobs.sends.get_mut(&message) {
                if let Some(cmi) = body["client_message_id"].as_str().filter(|s| !s.is_empty())
                    && run.client_message_id.is_none()
                {
                    run.client_message_id = Some(cmi.to_owned());
                }
                if run.delete.is_none()
                    && body["message_id"].as_str().is_some_and(|s| !s.is_empty())
                {
                    if let Some(prepared) = run.prepared.lock().clone() {
                        for (item, prep) in run.job.items.iter().zip(prepared) {
                            prep_paths.push((item.object.clone(), prep.path));
                        }
                    }
                    pending_job = Some(run.job.clone());
                }
            }
            if let Some(job) = pending_job {
                let mut events = Vec::new();
                for (oid, path) in prep_paths {
                    events.extend(self.translator.media_prepared_path(&oid, path));
                }
                events.extend(self.translator.media_sent(&job, body, now()));
                return events;
            }
            return Vec::new();
        }
        if !matches!(state, "submitted" | "failed") {
            return Vec::new();
        }
        let Some(mut run) = self.media_jobs.sends.remove(&message) else { return Vec::new() };
        if let Some(delete) = &mut run.delete {
            if let Some(id) = body["message_id"].as_str().filter(|id| !id.is_empty())
                && delete.message_id.is_none()
            {
                delete.message_id = Some(id.to_owned());
                delete.shown = Shown::Working;
                let job = run.job.clone();
                self.media_jobs.sends.insert(message.clone(), run);
                let events = self.translator.media_deleting(&job);
                self.spawn_delete(account, &message);
                return events;
            }
            self.media_jobs.sends.insert(message, run);
            return Vec::new();
        }
        let had_task = run.task.is_some();
        if let Some(task) = run.task.take() {
            task.abort();
        }
        run.pending_submit = false;
        let job = run.job.clone();
        let mut events = self.sync_prepared_paths(&run);
        events.extend(self.translator.media_sent(&job, body, now()));
        if state == "submitted" {
            self.forget_send(account, &run);
        } else {
            run.settled_failed = had_task;
            self.media_jobs.sends.insert(message, run);
        }
        self.refresh_send(&job);
        events
    }

    /// The message send answered (or failed).
    fn send_answered(
        &mut self,
        account: &str,
        message: &str,
        result: Result<Value, BusError>,
    ) -> Vec<DomainEvent> {
        let Some(mut run) = self.media_jobs.sends.remove(message) else { return Vec::new() };
        run.task = None;
        if let Some(delete) = &mut run.delete {
            // Deleting: the send's own success carries the id to delete;
            // anything else it says is no proof of anything.
            if let Ok(answer) = &result
                && let Some(id) = answer["message_id"].as_str().filter(|id| !id.is_empty())
                && delete.message_id.is_none()
            {
                delete.message_id = Some(id.to_owned());
                delete.shown = Shown::Working;
                let job = run.job.clone();
                self.media_jobs.sends.insert(message.to_owned(), run);
                let events = self.translator.media_deleting(&job);
                self.spawn_delete(account, message);
                return events;
            }
            self.media_jobs.sends.insert(message.to_owned(), run);
            return Vec::new();
        }
        let job = run.job.clone();
        match result {
            Ok(answer) => {
                let state = answer["delivery_state"].as_str();
                if state == Some("pending") {
                    if run.settled_failed {
                        // A terminal `conversation.send.changed` (`failed`) already
                        // settled this attempt before the `pending` frame landed.
                        self.media_jobs.sends.insert(message.to_owned(), run);
                        return Vec::new();
                    }
                    run.pending_submit = true;
                    if let Some(cmi) =
                        answer["client_message_id"].as_str().filter(|s| !s.is_empty())
                    {
                        run.client_message_id = Some(cmi.to_owned());
                    }
                    self.media_jobs.sends.insert(message.to_owned(), run);
                    return Vec::new();
                }
                run.pending_submit = false;
                run.settled_failed = false;
                let mls_submitted = job
                    .context
                    .as_str()
                    .starts_with(ramflux_desktop_core::mls_group::CONTEXT_PREFIX)
                    && matches!(
                        answer["state"].as_str(),
                        Some("sent" | "posted" | "queued" | "delayed_privacy" | "committed")
                    );
                let submitted = state == Some("submitted") || mls_submitted;
                let mut events = self.sync_prepared_paths(&run);
                events.extend(self.translator.media_sent(&job, &answer, now()));
                if submitted {
                    self.forget_send(account, &run);
                } else {
                    self.media_jobs.sends.insert(message.to_owned(), run);
                }
                self.refresh_send(&job);
                events
            }
            Err(error) => {
                if run.settled_failed {
                    self.media_jobs.sends.insert(message.to_owned(), run);
                    return Vec::new();
                }
                let code = media_code(&error);
                tracing_code(&error);
                let context = json!({ "context_id": job.context.as_str() });
                if let Some((blocked, follow)) =
                    self.translator.identity_send_blocked(&context, Some(message), &error)
                {
                    return self.send_blocked(account, run, &error, blocked, follow);
                }
                if run.user_paused.load(Ordering::SeqCst) {
                    // Paused: it stays paused until the user resumes it.
                    run.waiting = true;
                    self.media_jobs.sends.insert(message.to_owned(), run);
                    return Vec::new();
                }
                if waits_for_daemon(&error, code.as_deref()) {
                    // The daemon or the account went away: sent again under
                    // the same operation once the account opens.
                    run.waiting = true;
                    self.media_jobs.sends.insert(message.to_owned(), run);
                    return Vec::new();
                }
                if code.as_deref() == Some("authority_unavailable") {
                    return self.authority_refused(message, run);
                }
                if !run.retried && code.as_deref() == Some("large_attachments") {
                    run.retried = true;
                    self.spawn_send(account, &mut run);
                    self.media_jobs.sends.insert(message.to_owned(), run);
                    return Vec::new();
                }
                let stop = match code.as_deref() {
                    Some("expired") => Some(StopKind::Expired),
                    Some("cancelled") => Some(StopKind::Cancelled),
                    _ => None,
                };
                if let Some(kind) = stop {
                    // Issued already: a new operation may go only once the
                    // engine's own cancel proves the old one cannot leave.
                    run.stopping = Some(kind);
                    self.media_jobs.sends.insert(message.to_owned(), run);
                    self.spawn_stop(account, message, kind);
                    return Vec::new();
                }
                let reason = self.translator.media_error_reason(&error);
                let events = self.translator.media_send_failed(&job, &reason, now());
                self.media_jobs.sends.insert(message.to_owned(), run);
                self.refresh_send(&job);
                events
            }
        }
    }

    /// A send the daemon held back for an identity change the person has not
    /// accepted. The block is written into the send's outbox entry before
    /// anything shows it; the send stays held with no automatic path left
    /// to it (`spawn_send` refuses it), and each file row offers the
    /// person's own Retry.
    fn send_blocked(
        &mut self,
        account: &str,
        mut run: SendRun,
        error: &BusError,
        blocked: Vec<DomainEvent>,
        follow: Vec<Fetch>,
    ) -> Vec<DomainEvent> {
        run.blocked = true;
        run.waiting = false;
        run.authority = Authority::Untried;
        if self.persist_send(account, &run).is_err() {
            // Not on disk: the block still holds in memory, and a restart
            // never sends an entry again (the caption is not kept).
            crate::local::app_log::warn("attachment send block not written");
        }
        let job = run.job.clone();
        self.media_jobs.sends.insert(job.message.clone(), run);
        let reason = self.translator.media_error_reason(error);
        let mut events = self.translator.media_send_failed(&job, &reason, now());
        events.extend(blocked);
        self.spawn_fetches(follow);
        events
    }

    /// A send refused for a missing attachment authority: if the target 1:1 DM
    /// peer is already known to lack an accepted contact link or route while
    /// connected, fail immediately; otherwise wait for the connection and try
    /// once more before telling the user to exchange contact cards.
    fn authority_refused(&mut self, message: &str, mut run: SendRun) -> Vec<DomainEvent> {
        let job = run.job.clone();
        if self.connected()
            && (run.authority == Authority::Retried
                || self.translator.dm_peer_authority_blocked(&job.context))
        {
            run.authority = Authority::Untried;
            self.media_jobs.sends.insert(message.to_owned(), run);
            return self.translator.media_send_failed(&job, key::MEDIA_NO_HOME, now());
        }
        run.authority = Authority::Waiting;
        run.waiting = false;
        self.media_jobs.sends.insert(message.to_owned(), run);
        if self.connected()
            && let Some(account) = self.scope.account().map(|a| a.as_str().to_owned())
        {
            let internal = self.internal.clone();
            let message = message.to_owned();
            let wait = self.media_jobs.timing.authority;
            self.spawn_aux(&account, move |gated| async move {
                if gated.sleep(wait).await {
                    let _ = internal.send(Internal::Media(Note::Retry { message }));
                }
            });
        }
        self.translator.media_waiting(&job)
    }

    /// Decides a stop of an issued send from the states after the engine's
    /// own cancel (a prepare already cancelled is not cancelled again).
    fn spawn_stop(&mut self, account: &str, message: &str, kind: StopKind) {
        let Some(run) = self.media_jobs.sends.get(message) else { return };
        let input = DeleteInput {
            operation: run.job.operation.clone(),
            body: None,
            prepares: run.known_prepares(),
            message_id: None,
            waits: Vec::new(),
        };
        let internal = self.internal.clone();
        let message = message.to_owned();
        let turn = self.media_jobs.turn(&input.operation);
        self.spawn_aux(account, move |gated| async move {
            let _turn = turn.lock_owned().await;
            let outcome = if !gated.open() {
                Outcome::Stopped { message_id: None }
            } else if input.prepares.is_empty() {
                Outcome::Undecided
            } else {
                media_delete::resolve(&gated, &input).await
            };
            let _ = internal.send(Internal::Media(Note::StopDecided { message, kind, outcome }));
        });
    }

    /// A stop of an issued send was decided: proven never delivered, it goes
    /// again under a new operation (expired) or shows as cancelled with a
    /// Retry under a new one; otherwise it shows as stopped (Delete for
    /// everyone, or Remove from this device), under its old operation.
    fn stop_decided(
        &mut self,
        account: &str,
        message: &str,
        kind: StopKind,
        outcome: Outcome,
    ) -> Vec<DomainEvent> {
        let Some(mut run) = self.media_jobs.sends.remove(message) else { return Vec::new() };
        if run.stopping != Some(kind) {
            self.media_jobs.sends.insert(message.to_owned(), run);
            return Vec::new();
        }
        if run.delete.is_some() {
            // The user asked for Delete for everyone meanwhile: it runs now
            // (its cancel skips what this stop already cancelled).
            run.stopping = None;
            self.media_jobs.sends.insert(message.to_owned(), run);
            self.spawn_delete(account, message);
            return Vec::new();
        }
        let job = run.job.clone();
        match outcome {
            Outcome::NeverDelivered => {
                run.stopping = None;
                let Ok(fresh) = crate::plan::message::fresh_id("desk-media-") else {
                    self.media_jobs.sends.insert(message.to_owned(), run);
                    return Vec::new();
                };
                match kind {
                    // Proven never delivered: staged again from the outbox
                    // under a new operation (once).
                    StopKind::Expired | StopKind::Cancelled if !run.retried => {
                        run.retried = true;
                        if let Some(folder) = self.media_folder(account) {
                            outbox::rename(&folder, &run.job.operation, &fresh);
                        }
                        for prepare in run.prepares.lock().iter().flatten() {
                            self.media_jobs.prepares.remove(&prepare.id);
                        }
                        run.job.operation = fresh;
                        *run.prepares.lock() = vec![None; run.job.items.len()];
                        *run.issue.lock() = Issue::default();
                        *run.body.lock() = None;
                        self.translator.media_reoperated(&run.job);
                        self.spawn_send(account, &mut run);
                        self.media_jobs.sends.insert(message.to_owned(), run);
                        Vec::new()
                    }
                    _ => {
                        let _ = fresh;
                        self.media_jobs.sends.insert(message.to_owned(), run);
                        self.translator.media_send_failed(&job, key::MEDIA_SEND_FAILED, now())
                    }
                }
            }
            Outcome::Stopped { .. } => {
                // Unknown: decided again at the next open.
                self.media_jobs.sends.insert(message.to_owned(), run);
                Vec::new()
            }
            _ => {
                run.stopping = None;
                run.stopped = true;
                self.media_jobs.sends.insert(message.to_owned(), run);
                self.translator.media_send_stopped(&job)
            }
        }
    }

    /// A delete ended: deleted or never delivered removes the message;
    /// undecided or refused shows it with Retry and Remove; unknown keeps
    /// it deleting until the next open.
    fn delete_ended(&mut self, account: &str, message: &str, outcome: Outcome) -> Vec<DomainEvent> {
        let Some(mut run) = self.media_jobs.sends.remove(message) else { return Vec::new() };
        let Some(delete) = &mut run.delete else {
            self.media_jobs.sends.insert(message.to_owned(), run);
            return Vec::new();
        };
        delete.task = None;
        let again = std::mem::take(&mut delete.again);
        let job = run.job.clone();
        if again && matches!(outcome, Outcome::Undecided | Outcome::Stopped { .. }) {
            // Asked to run again (the id is known now): it runs again with
            // it, after this run ended.
            if let Outcome::Stopped { message_id: Some(id) } = &outcome {
                delete.message_id.get_or_insert_with(|| id.clone());
            }
            delete.shown = Shown::Working;
            self.media_jobs.sends.insert(message.to_owned(), run);
            self.spawn_delete(account, message);
            return Vec::new();
        }
        match outcome {
            Outcome::Deleted { message_id, revoke_pending } => {
                if revoke_pending && !self.media_jobs.revokes.contains(&message_id) {
                    self.media_jobs.revokes.push(message_id);
                }
                if let Some(task) = &run.task {
                    task.abort();
                }
                self.forget_send(account, &run);
                let events = self.translator.media_send_deleted(&job);
                self.refresh_send(&job);
                events
            }
            Outcome::NeverDelivered => {
                if let Some(task) = &run.task {
                    task.abort();
                }
                self.forget_send(account, &run);
                let events = self.translator.media_send_deleted(&job);
                self.refresh_send(&job);
                events
            }
            Outcome::Undecided => {
                delete.shown = Shown::Undecided;
                self.media_jobs.sends.insert(message.to_owned(), run);
                self.translator.media_not_deleted(&job, true)
            }
            Outcome::NotDeleted { message_id } => {
                delete.message_id = Some(message_id);
                delete.shown = Shown::NotDeleted;
                self.media_jobs.sends.insert(message.to_owned(), run);
                self.translator.media_not_deleted(&job, false)
            }
            Outcome::Stopped { message_id } => {
                if message_id.is_some() {
                    delete.message_id = message_id;
                }
                delete.shown = Shown::Working;
                self.media_jobs.sends.insert(message.to_owned(), run);
                Vec::new()
            }
        }
    }

    /// Reads the conversation of a send again once it answered.
    fn refresh_send(&mut self, job: &SendJob) {
        if job.context.as_str().starts_with(ramflux_desktop_core::mls_group::CONTEXT_PREFIX) {
            self.spawn_fetches(vec![
                crate::plan::fetch::Fetch::GroupHistory(job.context.clone()),
                crate::plan::fetch::Fetch::first(crate::plan::fetch::Paged::Groups),
            ]);
        } else {
            self.spawn_fetches(vec![
                crate::plan::fetch::Fetch::Messages(job.context.clone()),
                crate::plan::fetch::Fetch::first(crate::plan::fetch::Paged::Conversations),
            ]);
        }
    }

    fn forget_send(&mut self, account: &str, run: &SendRun) {
        for prepare in run.prepares.lock().iter().flatten() {
            self.media_jobs.prepares.remove(&prepare.id);
        }
        if let Some(folder) = self.media_folder(account) {
            outbox::erase(&outbox::folder(&folder, &run.job.operation));
        }
    }

    fn media_folder(&self, account: &str) -> Option<PathBuf> {
        media_folder(&self.config, account)
    }

    /// The account `account` is about to be removed (`method` with `body`,
    /// planned as `plan`): its media is erased first. Its downloads and the
    /// prepares its outbox holds are cancelled, the folder is marked so
    /// nothing writes into it, and it is deleted; then the removal goes.
    /// Only a process that holds (or can take) the folder's media lock acts
    /// on it: when another process holds it, the removal is refused before
    /// any call or deletion.
    pub(super) fn remove_after_erasing(
        &mut self,
        account: &str,
        method: String,
        body: Value,
        plan: crate::plan::Plan,
    ) {
        let Some(folder) = self.media_folder(account) else {
            self.spawn_removal(method, body, plan);
            return;
        };
        if !media_gate::held_here(&folder) {
            match media_gate::take_lock(&folder) {
                Ok(Some(lock)) => {
                    self.media_jobs.removal_locks.insert(account.to_owned(), lock);
                }
                Ok(None) => {
                    self.emit(vec![removal_refused(&method, key::MEDIA_OPEN_ELSEWHERE)]);
                    return;
                }
                Err(error) => {
                    crate::local::app_log::warn(&format!(
                        "the media folder could not be locked for a removal: {:?}",
                        error.kind()
                    ));
                    self.emit(vec![removal_refused(&method, key::MEDIA_OPEN_ELSEWHERE)]);
                    return;
                }
            }
        }
        media_gate::begin_erasure(&folder);
        let key = format!("{account}:{}", self.media_jobs.removals.len());
        self.media_jobs.removals.insert(key.clone(), (method, body, plan));
        let (client, internal, account) =
            (self.client.clone(), self.internal.clone(), account.to_owned());
        tokio::spawn(async move {
            erase_account_media(&client, &account, &folder).await;
            let _ = internal.send(Internal::Media(Note::Erased { key }));
        });
    }

    fn erased(&mut self, key: &str) {
        if let Some((method, body, plan)) = self.media_jobs.removals.remove(key) {
            self.spawn_removal(method, body, plan);
        }
    }

    /// The removal of an account ended: when it did not happen, its media
    /// folder may be written again.
    pub(super) fn removal_ended(&mut self, account: &str, removed: bool) {
        let Some(folder) = self.media_folder(account) else { return };
        if removed {
            media_gate::finish_erasure(&folder);
            media_gate::release_lock(&folder);
        } else {
            media_gate::end_erasure(&folder);
        }
        // A lock taken for the removal is released with it.
        self.media_jobs.removal_locks.remove(account);
    }

    /// How many sends wait for the daemon (a test probe).
    #[cfg(test)]
    pub(super) fn sends_waiting(&self) -> usize {
        self.media_jobs.sends.values().filter(|run| run.waiting).count()
    }

    /// The media gate (a test probe).
    #[cfg(test)]
    pub(super) fn media_gate(&self) -> Arc<MediaGate> {
        self.media_jobs.gate.clone()
    }
}

/// A user-facing notice about the account's media.
fn media_notice(reason: &str) -> DomainEvent {
    DomainEvent::EffectFailed(ramflux_desktop_core::EffectFailure {
        method: ramflux_desktop_core::methods::ATTACH_OBJECT.to_owned(),
        code: ramflux_desktop_core::FailureCode::Daemon("media_restart".to_owned()),
        message: reason.to_owned(),
        context_id: None,
    })
}

/// A removal refused for its media folder (`reason`), before any call.
fn removal_refused(method: &str, reason: &str) -> DomainEvent {
    DomainEvent::EffectFailed(ramflux_desktop_core::EffectFailure {
        method: method.to_owned(),
        code: ramflux_desktop_core::FailureCode::Daemon("media_open_elsewhere".to_owned()),
        message: reason.to_owned(),
        context_id: None,
    })
}

/// Resumes the prepares of a send the daemon paused without the user;
/// when the user paused it meanwhile, it is paused again.
async fn system_resume(gated: Gated, prepares: Vec<Prepare>, user_paused: Arc<AtomicBool>) {
    for prepare in prepares {
        if user_paused.load(Ordering::SeqCst) {
            return;
        }
        let body = json!({ "prepare_id": prepare.id });
        if let Err(error) =
            gated.call(&gated.request("attachment.transfer.resume", body.clone())).await
        {
            tracing_code(&error);
            continue;
        }
        if user_paused.load(Ordering::SeqCst)
            && let Err(error) = gated.call(&gated.request("attachment.transfer.pause", body)).await
        {
            tracing_code(&error);
        }
    }
}

/// How an entry of an earlier run settled.
pub(super) enum Settled {
    /// Proven never delivered, and the user had deleted it: erased.
    Silent,
    /// Proven never delivered: erased; the user is told it was not sent.
    Lost,
    /// Nothing decides whether it reached the chat.
    Undecided,
    /// A result is unknown: settled again at the next open.
    Unknown,
}

/// Settles one entry of an earlier run. Its caption and conversation are
/// gone, so it is never sent or replayed: it is decided only from the
/// states after the cancel (what is cancelled already is not cancelled
/// again).
async fn settle(gated: &Gated, entry: &Entry) -> Settled {
    let prepares: Vec<Prepare> = entry.prepares().into_iter().flatten().collect();
    if prepares.is_empty() {
        return Settled::Undecided;
    }
    let input = DeleteInput {
        operation: entry.operation.clone(),
        body: None,
        prepares,
        message_id: None,
        waits: Vec::new(),
    };
    match media_delete::resolve(gated, &input).await {
        Outcome::NeverDelivered if entry.deleting => Settled::Silent,
        Outcome::NeverDelivered => Settled::Lost,
        Outcome::Stopped { .. } => Settled::Unknown,
        Outcome::Undecided | Outcome::NotDeleted { .. } | Outcome::Deleted { .. } => {
            Settled::Undecided
        }
    }
}

/// Cancels the downloads and prepares of an account being removed, then
/// deletes its media folder (only these three calls are made for it).
async fn erase_account_media(client: &BusClient, account: &str, folder: &Path) {
    for id in media_gate::imports(folder) {
        let request = request(account, "attachment.import.cancel", json!({ "import_id": id }));
        let _ = client.call(&request).await;
        media_gate::forget_import(folder, &id);
    }
    for (_, entry) in outbox::list_for_erasure(folder) {
        for prepare in entry.prepares().into_iter().flatten() {
            let body = json!({ "prepare_id": prepare.id, "generation": prepare.generation });
            let _ = client.call(&request(account, "attachment.prepare.cancel", body)).await;
        }
    }
    if let Ok(listed) =
        client.call(&request(account, "attachment.transfer.list", json!({ "limit": 128 }))).await
    {
        for row in listed["transfers"].as_array().into_iter().flatten() {
            if let Some(id) = row["import_id"].as_str() {
                let request =
                    request(account, "attachment.import.cancel", json!({ "import_id": id }));
                let _ = client.call(&request).await;
            }
        }
    }
    crate::local::media_index::clear_index(folder);
    if let Err(error) = std::fs::remove_dir_all(folder)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::local::app_log::warn("media folder of a removed account not erased");
    }
}

/// Whether a send that failed with `error` waits for the daemon or the
/// account (and goes again on its own) instead of being shown as not sent.
fn waits_for_daemon(error: &BusError, code: Option<&str>) -> bool {
    (!matches!(error, BusError::Timeout) && transient(error))
        || matches!(code, Some("stream_closed" | "not_ready"))
}

/// The exact body of the message send of `job` with `prepares`.
fn send_body(job: &SendJob, prepares: &[Option<Prepare>]) -> Value {
    let prepares: Vec<Value> =
        prepares.iter().flatten().map(|prepare| json!({ "prepare_id": prepare.id })).collect();
    let mut body = json!({
        "conversation_id": job.context,
        "text": job.caption,
        "prepares": prepares,
    });
    if let Some(group) = &job.group {
        body["group_id"] = json!(group);
    }
    body
}

fn file_failure(method: &str, reason: &str, context_id: Option<String>) -> DomainEvent {
    DomainEvent::EffectFailed(ramflux_desktop_core::EffectFailure {
        method: method.to_owned(),
        code: ramflux_desktop_core::FailureCode::Daemon("io".to_owned()),
        message: crate::translate::reason::keyed(key::FILE, &[("reason", reason)]),
        context_id,
    })
}

/// Hands `path` to the system's own application (`open` on macOS,
/// `xdg-open` elsewhere). The path is an argument, never a shell string.
fn open_with_system(path: &Path) -> Result<(), String> {
    let program = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    std::process::Command::new(program)
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// The private media folder of `account`: beside the desktop settings
/// file, else in the desktop's state folder.
pub(super) fn media_folder(config: &crate::config::SdkConfig, account: &str) -> Option<PathBuf> {
    let base = config
        .settings_path
        .as_deref()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .or_else(crate::local::paths::state_dir)?;
    Some(base.join("media").join(file_safe(account)))
}

/// Records why a transfer failed in the application log: the refusal code
/// only (no name, id or path).
fn tracing_code(error: &BusError) {
    let code = media_code(error).unwrap_or_else(|| match error {
        BusError::Daemon { code, .. } => code.clone(),
        _ => "untyped".to_owned(),
    });
    crate::local::app_log::warn(&format!("attachment transfer failed: {code}"));
}

/// Restricts `path` to `mode` (owner-only folders and files).
pub(super) fn restrict(path: &Path, mode: u32) {
    crate::importer::restrict(path, mode);
}

/// A name made of letters, digits, `-` and `_` only.
pub(crate) fn file_safe(text: &str) -> String {
    text.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect()
}

fn request(account: &str, method: &str, body: Value) -> BusRequest {
    BusRequest::new(Some(account), "attachment", method.to_owned(), body)
}

/// Whether an `attachment.enable` refusal is an offline or transient readiness
/// error that must fall through to `attachment.import.begin` so locally cached
/// or owned SDK attachments export 100% offline.
fn is_offline_or_transient_enable_error(error: &BusError) -> bool {
    match error {
        BusError::Transport(_) | BusError::Timeout => true,
        BusError::Daemon { code, message, reason_code, details, .. } => {
            let matches_token = |raw: &str| {
                matches!(
                    raw.trim().to_ascii_lowercase().as_str(),
                    "networking_pending"
                        | "networkingpending"
                        | "offline"
                        | "unavailable"
                        | "authority_unavailable"
                        | "authorityunavailable"
                        | "not_ready"
                        | "notready"
                        | "stream_closed"
                        | "streamclosed"
                        | "host_unreachable"
                        | "hostunreachable"
                        | "home_node_unreachable"
                )
            };
            matches_token(code)
                || reason_code.as_deref().is_some_and(matches_token)
                || details
                    .as_ref()
                    .and_then(|d| d["code"].as_str().or_else(|| d["reason_code"].as_str()))
                    .is_some_and(matches_token)
                || details.as_ref().and_then(|d| d["reason"].as_str()).is_some_and(matches_token)
                || message.split([':', ' ']).next().is_some_and(matches_token)
        }
    }
}

/// Pins the account's attachment authority from its node, once; a pin
/// already made answers `duplicate_operation`.
async fn enable(gated: &Gated) -> Result<(), BusError> {
    match gated.call(&gated.request("attachment.enable", json!({ "from_node": true }))).await {
        Ok(_) => Ok(()),
        Err(error) if error.message().contains("duplicate_operation") => Ok(()),
        Err(error @ BusError::Daemon { .. })
            if error.reason_code() == Some("duplicate_operation") =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

fn io_error(error: &std::io::Error) -> BusError {
    BusError::daemon(
        "io",
        crate::translate::reason::keyed(key::FILE, &[("reason", &error.to_string())]),
    )
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What a send task works with.
struct SendContext {
    gated: Gated,
    /// The send operation's turn (see [`MediaJobs`]).
    turn: Arc<tokio::sync::Mutex<()>>,
    #[cfg(test)]
    commit_hold: Option<Arc<tokio::sync::Semaphore>>,
    internal: tokio::sync::mpsc::UnboundedSender<Internal>,
    outbox: PathBuf,
    cancel: Arc<AtomicBool>,
    prepares: Arc<Mutex<Vec<Option<Prepare>>>>,
    prepared: Arc<Mutex<Option<Vec<Prepared>>>>,
    issue: Arc<Mutex<Issue>>,
    body: Arc<Mutex<Option<Value>>>,
    user_paused: Arc<AtomicBool>,
    waits: Vec<Duration>,
}

impl SendContext {
    fn note(&self, note: Note) {
        let _ = self.internal.send(Internal::Media(note));
    }

    /// Records the prepared files (their facts and copies) in the outbox
    /// entry, before staging. Best effort: the commit point checks the entry
    /// again.
    fn keep_prepared(&self, job: &SendJob) {
        let prepares = self.prepares.lock().clone();
        let prepared = self.prepared.lock().clone();
        let written = outbox::upsert(
            &self.outbox,
            || Entry::of(job, &prepares),
            |entry| {
                entry.update(job, &prepares);
                if let Some(prepared) = prepared.as_deref() {
                    entry.set_prepared(&self.outbox, prepared);
                }
            },
        );
        if written.is_err() {
            crate::local::app_log::warn("attachment outbox entry not written");
        }
    }

    /// The commit point, the one way to the message send. In the send's
    /// turn: nothing is issued when the send was cancelled or is being
    /// deleted, or the account closed; then the prepares and the facts are
    /// written into the send's own entry (it must be there and readable,
    /// and the write must complete), with no await between the gate and the
    /// write. Only after that write may the message send be issued. When it
    /// fails nothing is issued and the send shows as not sent, under the
    /// same operation; the prepares made are kept (they hold no grant and a
    /// retry finds them again).
    async fn commit(&self, job: &SendJob) -> Result<(), BusError> {
        let _turn = self.turn.clone().lock_owned().await;
        #[cfg(test)]
        if let Some(hold) = &self.commit_hold
            && let Ok(permit) = hold.acquire().await
        {
            permit.forget();
        }
        if self.cancel.load(Ordering::SeqCst) || self.issue.lock().stopped {
            return Err(stopped());
        }
        if !self.gated.open() {
            return Err(closed());
        }
        let prepares = self.prepares.lock().clone();
        let prepared = self.prepared.lock().clone();
        let written = outbox::update(&self.outbox, &job.operation, |entry| {
            if entry.deleting {
                return outbox::Change::Keep;
            }
            entry.update(job, &prepares);
            if let Some(prepared) = prepared.as_deref() {
                entry.set_prepared(&self.outbox, prepared);
            }
            if entry.complete() { outbox::Change::Write } else { outbox::Change::Keep }
        });
        match written {
            Ok(outbox::Change::Write) => {}
            Ok(outbox::Change::Keep) => return Err(stopped()),
            Err(_) => {
                crate::local::app_log::warn("attachment send not recorded; nothing was sent");
                return Err(BusError::daemon(
                    NOT_RECORDED,
                    "the send could not be recorded before it went",
                ));
            }
        }
        let mut issue = self.issue.lock();
        if issue.stopped {
            return Err(stopped());
        }
        issue.issued = true;
        Ok(())
    }
}

/// The local refusal of a send with a picture or video that could not be
/// cleaned of its metadata.
pub(crate) const NOT_CLEANED: &str = "not_cleaned";

/// The local refusal of a send whose commit write failed.
const NOT_RECORDED: &str = "outbox_unrecorded";

/// The refusal of a send stopped before its message send.
fn stopped() -> BusError {
    BusError::daemon("cancelled", "the send was stopped")
}

/// Prepares every file of `job` and sends the message.
async fn send(context: &SendContext, job: &SendJob) -> Result<Value, BusError> {
    let gated = &context.gated;
    enable(gated).await?;
    let prepared = prepared_items(context, job).await?;
    for (index, item) in prepared.iter().enumerate() {
        let known = context.prepares.lock().get(index).cloned().flatten();
        let prepare = stage(context, job, index, item, known).await?;
        if let Some(slot) = context.prepares.lock().get_mut(index) {
            *slot = Some(prepare.clone());
        }
        context.note(Note::Prepared {
            message: job.message.clone(),
            index,
            prepare,
            path: item.path.clone(),
        });
    }
    // The body is made once per operation and kept as it went (before the
    // commit point, so a delete that follows it has the body).
    let body = {
        let mut kept = context.body.lock();
        kept.get_or_insert_with(|| send_body(job, &context.prepares.lock())).clone()
    };
    if let Err(error) = context.commit(job).await {
        crate::bus::wipe(body);
        return Err(error);
    }
    let mut waits = context.waits.iter();
    let answer = loop {
        if context.issue.lock().stopped {
            // A delete took over: no further attempt.
            break Err(stopped());
        }
        context.note(Note::Uploading { message: job.message.clone() });
        // The same key on every attempt: the daemon resumes the upload of
        // this operation from its journal instead of starting a second one.
        let send = if job
            .context
            .as_str()
            .starts_with(ramflux_desktop_core::mls_group::CONTEXT_PREFIX)
            && let Some(group) = &job.group
        {
            let mut wire = json!({
                "group_id": group,
                "text": job.caption,
                "prepares": body["prepares"],
            });
            if !job.mentions.is_empty() {
                wire["mentions"] = json!(job.mentions);
            }
            if let Some(reply_to) = job.voice_note.as_ref().and_then(|vn| vn.reply_to.as_deref()) {
                wire["reply_to"] = json!(reply_to);
            }
            BusRequest::new(Some(&gated.account), "group", "group.send", wire)
        } else {
            BusRequest::new(Some(&gated.account), "conversation", "conversation.send", body.clone())
        }
        .with_operation_id(format!("{}:send", job.operation));
        let answer = gated.call_keeping(&send).await;
        crate::bus::wipe(send.body);
        match answer {
            Err(error) if reconciling(&error) => {
                // A copy of the operation still runs in the daemon: its
                // prepares are resumed (unless the user paused them), and
                // the send asks again until the copy ends.
                if !context.user_paused.load(Ordering::SeqCst) {
                    let prepares: Vec<Prepare> =
                        context.prepares.lock().iter().flatten().cloned().collect();
                    for prepare in prepares {
                        let body = json!({ "prepare_id": prepare.id });
                        let _ =
                            gated.call(&gated.request("attachment.transfer.resume", body)).await;
                    }
                }
                match waits.next() {
                    Some(wait) if gated.sleep(*wait).await => {}
                    Some(_) => break Err(closed()),
                    None => break Err(error),
                }
            }
            other => break other,
        }
    };
    crate::bus::wipe(body);
    answer
}

/// The files as they go to the daemon: the ones prepared before (their
/// outbox copies rebuilt from the folder and checked), else from the
/// importer (off this task).
async fn prepared_items(context: &SendContext, job: &SendJob) -> Result<Vec<Prepared>, BusError> {
    if let Some(prepared) = kept_prepared(context) {
        return Ok(prepared);
    }
    let stem = importer::generated_stem();
    let (items, outbox, cancel) =
        (job.items.clone(), context.outbox.clone(), context.cancel.clone());
    let (as_media, caption, voice_note) =
        (job.as_media, job.caption.clone(), job.voice_note.clone());
    if media_gate::erasing(&outbox) {
        return Err(closed());
    }
    let prepared = tokio::task::spawn_blocking(move || {
        let mut prepared = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            let stem = if items.len() > 1 { format!("{stem}_{}", index + 1) } else { stem.clone() };
            let target = importer::Target { outbox: &outbox, index, stem: &stem };
            let prepared_item = if let Some(sticker) = &item.prebaked {
                importer::prepare_sticker(sticker, &item.name, target, &cancel)?
            } else if let Some(vn) = &voice_note {
                importer::prepare_voice_note(
                    &item.source,
                    &vn.mime_type,
                    vn.duration_ms,
                    &item.name,
                    target,
                    &cancel,
                )?
            } else {
                importer::prepare(&item.source, &item.name, as_media, target, &cancel)?
            };
            prepared.push(prepared_item);
        }
        importer::fit_thumbnails(&mut prepared, &caption);
        Ok::<_, importer::ImportError>(prepared)
    })
    .await
    .map_err(|_| BusError::daemon("cancelled", "the preparation stopped"))?
    .map_err(|error| match error {
        importer::ImportError::Cancelled => BusError::daemon("cancelled", "cancelled"),
        // A picture or video that could not be cleaned refuses the send
        // with its own reason.
        importer::ImportError::Io(error) if error.to_string() == importer::NOT_CLEANED_REASON => {
            BusError::daemon(NOT_CLEANED, importer::NOT_CLEANED_REASON)
        }
        importer::ImportError::Io(error) => io_error(&error),
    })?;
    *context.prepared.lock() = Some(prepared.clone());
    context.keep_prepared(job);
    Ok(prepared)
}

/// The files prepared by an earlier attempt, when each still has its
/// bytes: an outbox copy is found again by its rebuilt path (a regular
/// file of the same size), any other file by its size.
fn kept_prepared(context: &SendContext) -> Option<Vec<Prepared>> {
    let kept = context.prepared.lock().clone()?;
    kept.into_iter()
        .enumerate()
        .map(|(index, mut item)| {
            if item.path.starts_with(&context.outbox) {
                let ext = item.path.extension()?.to_str()?.to_owned();
                item.path = outbox::copy(&context.outbox, index, &ext)?;
            }
            let size = std::fs::metadata(&item.path).ok()?.len();
            (size == item.size).then_some(item)
        })
        .collect()
}

/// Stages one file: begins its prepare (or finds the one the daemon holds
/// under the same operation), streams what the daemon has not accepted yet
/// and finishes it with its facts and thumbnail.
async fn stage(
    context: &SendContext,
    job: &SendJob,
    index: usize,
    item: &Prepared,
    known: Option<Prepare>,
) -> Result<Prepare, BusError> {
    let gated = &context.gated;
    if context.cancel.load(Ordering::Relaxed) {
        // Cancelled: no further prepare is begun.
        return Err(BusError::daemon("cancelled", "cancelled"));
    }
    let mut begin = json!({
        "operation_id": format!("{}:{index}", job.operation),
        "file_name": item.name,
        "mime": item.mime,
    });
    match &job.group {
        Some(group) => {
            begin["kind"] = json!("group");
            begin["group_id"] = json!(group);
        }
        None => {
            begin["kind"] = json!("dm");
            begin["peer"] = json!(job.context);
        }
    }
    let begun = gated.call(&gated.request("attachment.prepare.begin", begin)).await?;
    let id = begun["prepare_id"].as_str().unwrap_or_default().to_owned();
    if id.is_empty() {
        return Err(BusError::daemon("layout_invalid", "the prepare has no id"));
    }
    let generation = begun["generation"].as_u64().or(known.map(|k| k.generation)).unwrap_or(1);
    let prepare = Prepare { id: id.clone(), generation };
    if let Some(slot) = context.prepares.lock().get_mut(index) {
        *slot = Some(prepare.clone());
    }
    if begun["state"].as_str() != Some("accepting") {
        return Ok(prepare);
    }
    let accepted = begun["accepted_through"].as_u64().unwrap_or(0);
    let chunk = begun["max_chunk"]
        .as_u64()
        .and_then(|c| usize::try_from(c).ok())
        .filter(|c| *c > 0)
        .map_or(CHUNK, |c| c.min(CHUNK));
    let mut file = std::fs::File::open(&item.path).map_err(|e| io_error(&e))?;
    let mut digest = ramflux_sdk::PlaintextDigester::new();
    let mut offset = 0_u64;
    let mut buffer = zeroize::Zeroizing::new(vec![0_u8; chunk]);
    loop {
        if context.cancel.load(Ordering::Relaxed) {
            return Err(BusError::daemon("cancelled", "cancelled"));
        }
        let read = file.read(&mut buffer).map_err(|e| io_error(&e))?;
        if read == 0 {
            break;
        }
        let bytes = &buffer[..read];
        digest.update(bytes);
        let end = offset + read as u64;
        if end > accepted {
            let skip = usize::try_from(accepted.saturating_sub(offset)).unwrap_or(0);
            let start = offset + skip as u64;
            let body = json!({
                "prepare_id": id,
                "generation": generation,
                "offset": start,
                "data_base64": ramflux_protocol::encode_base64url(&bytes[skip..]),
            });
            let chunk_request = gated.request("attachment.prepare.chunk", body);
            let result = gated.call(&chunk_request).await;
            crate::bus::wipe(chunk_request.body);
            result?;
        }
        offset = end;
        context.note(Note::Staged {
            message: job.message.clone(),
            index,
            fraction: Fraction::of(offset, item.size),
        });
    }
    let mut finish = json!({
        "prepare_id": id,
        "generation": generation,
        "plaintext_length": offset,
        "plaintext_digest": hex(&digest.finalize()),
    });
    if let Some(vn) = &job.voice_note {
        finish["duration_ms"] = json!(vn.duration_ms);
        finish["voice_note"] = json!(true);
        finish["waveform"] = json!(vn.waveform);
    } else {
        if let (Some(width), Some(height)) = (item.facts.width, item.facts.height) {
            finish["width"] = json!(width);
            finish["height"] = json!(height);
        }
        if let Some(duration) = item.facts.duration_ms {
            finish["duration_ms"] = json!(duration.to_string());
        }
        if let Some(animated) = item.facts.animated {
            finish["animated"] = json!(animated);
        }
        if let Some(thumbnail) = &item.thumbnail {
            finish["thumbnail"] = json!({
                "mime_type": thumbnail.mime,
                "width": thumbnail.width,
                "height": thumbnail.height,
                "encoded_image_base64": ramflux_protocol::encode_base64url(&thumbnail.bytes),
            });
        }
    }
    gated.call(&gated.request("attachment.prepare.finish", finish)).await?;
    Ok(prepare)
}

/// Downloads `job`'s file into `folder` (and copies it where the user
/// chose); answers the private copy and the saved path. An `expired`
/// refusal while the attachment's own window is still open means the
/// import's one-hour lease ran out: the download starts once more under a
/// new operation (a second one is a failure).
async fn import(
    gated: &Gated,
    job: &ImportJob,
    folder: &Path,
    handle: &Mutex<Option<(String, u64)>>,
    internal: &tokio::sync::mpsc::UnboundedSender<Internal>,
) -> Result<(PathBuf, Option<String>), BusError> {
    if let Err(error) = enable(gated).await
        && !is_offline_or_transient_enable_error(&error)
    {
        return Err(error);
    }
    let first = import_once(gated, job, folder, handle, internal).await;
    let result = match first {
        Err(error)
            if media_code(&error).as_deref() == Some("expired")
                && job.expires_at.is_some_and(|at| at > now_seconds()) =>
        {
            let _ = internal.send(Internal::Media(Note::Progress(job.object.clone(), 0)));
            import_once(gated, job, folder, handle, internal).await
        }
        other => other,
    };
    if let Some((id, _)) = handle.lock().clone() {
        media_gate::forget_import(folder, &id);
    }
    result
}

fn now_seconds() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

async fn import_once(
    gated: &Gated,
    job: &ImportJob,
    folder: &Path,
    handle: &Mutex<Option<(String, u64)>>,
    internal: &tokio::sync::mpsc::UnboundedSender<Internal>,
) -> Result<(PathBuf, Option<String>), BusError> {
    let operation = crate::plan::message::fresh_id("desk-import-")
        .map_err(|e| BusError::daemon("random", e))?;
    let begin_body = match &job.target {
        crate::plan::media::ImportTarget::Direct { message_id } => {
            json!({ "message_id": message_id, "index": job.index, "operation_id": operation })
        }
        crate::plan::media::ImportTarget::MlsGroup { group_id, post_id } => {
            json!({
                "group_id": group_id,
                "post_id": post_id,
                "index": job.index,
                "operation_id": operation,
            })
        }
    };
    let begun = gated.call(&gated.request("attachment.import.begin", begin_body)).await?;
    let id = begun["import_id"].as_str().unwrap_or_default().to_owned();
    if id.is_empty() {
        return Err(BusError::daemon("layout_invalid", "the import has no id"));
    }
    let mut generation = begun["generation"].as_u64().unwrap_or(1);
    *handle.lock() = Some((id.clone(), generation));
    media_gate::note_import(folder, &id);
    let mut length = begun["plaintext_length"].as_u64();
    let mut state = begun["state"].as_str().unwrap_or_default().to_owned();
    let mut delay = Duration::from_millis(100);
    while state != "ready" {
        if !gated.sleep(delay).await {
            return Err(closed());
        }
        delay = (delay * 2).min(Duration::from_secs(1));
        let status = gated
            .call(&gated.request("attachment.import.status", json!({ "import_id": id })))
            .await?;
        generation = status["generation"].as_u64().unwrap_or(generation);
        *handle.lock() = Some((id.clone(), generation));
        length = status["plaintext_length"].as_u64().or(length);
        state = status["state"].as_str().unwrap_or_default().to_owned();
    }
    if !gated.open() {
        return Err(closed());
    }
    importer::private_folder(folder).map_err(|e| io_error(&e))?;
    let target = folder.join(file_safe(job.object.as_str()));
    let partial = folder.join(format!("{}.part", file_safe(job.object.as_str())));
    let written = copy_out(gated, (&id, generation), &partial, &job.object, internal).await;
    let (total, blake3_hex) = match written {
        Ok(pair) => pair,
        Err(error) => {
            let _ = std::fs::remove_file(&partial);
            return Err(error);
        }
    };
    if length.is_some_and(|l| l != total) {
        let _ = std::fs::remove_file(&partial);
        return Err(BusError::daemon("layout_invalid", "the download is not the file's length"));
    }
    if !gated.open() {
        // Closed or being erased meanwhile: nothing stays behind.
        let _ = std::fs::remove_file(&partial);
        return Err(closed());
    }
    std::fs::rename(&partial, &target).map_err(|e| io_error(&e))?;
    let _ = crate::local::media_index::record_digest(
        folder,
        job.object.as_str(),
        total,
        &blake3_hex,
        None,
    );
    let _ =
        gated.call(&gated.request("attachment.import.finish", json!({ "import_id": id }))).await;
    let saved = match &job.save_to {
        Some(to) => {
            std::fs::copy(&target, to).map_err(|e| io_error(&e))?;
            Some(to.display().to_string())
        }
        None => None,
    };
    Ok((target, saved))
}

/// Reads an import handle into `partial`; answers `(bytes_written, blake3_hex)`.
async fn copy_out(
    gated: &Gated,
    (id, generation): (&str, u64),
    partial: &Path,
    object: &ObjectId,
    internal: &tokio::sync::mpsc::UnboundedSender<Internal>,
) -> Result<(u64, String), BusError> {
    let mut file = std::fs::File::create(partial).map_err(|e| io_error(&e))?;
    restrict(partial, 0o600);
    let mut hasher = blake3::Hasher::new();
    let mut offset = 0_u64;
    loop {
        let read = gated
            .call(&gated.request(
                "attachment.import.read",
                json!({ "import_id": id, "generation": generation, "offset": offset, "max_bytes": CHUNK }),
            ))
            .await?;
        let encoded = read["bytes"].as_str().unwrap_or_default();
        let bytes = zeroize::Zeroizing::new(
            ramflux_protocol::decode_base64url(encoded)
                .map_err(|_| BusError::daemon("layout_invalid", "the chunk is not base64url"))?,
        );
        let eof = read["eof"].as_bool().unwrap_or(false);
        if bytes.is_empty() && !eof {
            return Err(BusError::daemon("layout_invalid", "an empty chunk before the end"));
        }
        file.write_all(&bytes).map_err(|e| io_error(&e))?;
        hasher.update(&bytes);
        offset += bytes.len() as u64;
        let _ = internal.send(Internal::Media(Note::Progress(object.clone(), offset)));
        if eof {
            file.sync_all().map_err(|e| io_error(&e))?;
            return Ok((offset, hasher.finalize().to_hex().to_string()));
        }
    }
}

#[cfg(test)]
#[path = "media_tests.rs"]
mod tests;
