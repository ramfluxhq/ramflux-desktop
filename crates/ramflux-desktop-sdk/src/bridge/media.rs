// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! The media transfer manager: running attachment jobs (see `plan::media`).
//! Each job runs as its own task on the scope's request connection and
//! reports what it reached; a running job can be paused, resumed and
//! cancelled.
//!
//! A send goes through three stages, each shown on its files:
//!
//! 1. Preparing (S1): the importer re-encodes still images and reads the
//!    facts and thumbnails (off this task, cancellable); each file is staged
//!    with `attachment.prepare.begin`, `.chunk` and `.finish`, the share the
//!    daemon accepted shown as it goes.
//! 2. Sending (S2, S3 when paused): one `conversation.send` names every
//!    prepare under the send's durable operation id. The daemon uploads and
//!    publishes `attachment.transfer.changed` snapshots on the account
//!    stream: their uploaded share is shown, never going back within a
//!    generation. Pause and resume are `attachment.transfer.pause`/`.resume`
//!    for each prepare; the upload stops before its next slice and the send
//!    waits (its budget is the daemon's own, 24 h).
//! 3. Sent (S4), not sent (S5, with the reason) or cancelled (S6).
//!
//! Every send keeps an outbox entry in the account's private media folder
//! (owner only): what it sends, the re-encoded copies, its prepares and
//! whether the user paused it. When the daemon goes away mid-send, the send
//! waits and is sent again under the same operation once the stream is back
//! (the daemon resumes from its slice journal); when the desktop restarts,
//! the outbox entries are read when the account's stream opens and each
//! send continues the same way, or shows as paused if the user paused it.
//! A cancel once the upload began deletes the message for everyone (the
//! daemon retires the grants of a cancelled prepare); before that it only
//! stops the staging.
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

use super::now;
use super::outbox::{self, Manifest};
use super::scope::{Internal, Task};
use crate::bus::client::BusClient;
use crate::bus::{BusError, BusRequest};
use crate::importer::{self, Prepared};
use crate::plan::media::{CHUNK, ImportJob, Job, MediaRef, SendJob};
use crate::translate::objects::{media_code, media_reason};
use crate::translate::reason::key;

/// Downloads that run at once per account; more wait their turn.
pub(super) const MAX_IMPORTS: usize = 3;

/// A prepare the daemon holds for one file of a send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Prepare {
    pub(super) id: String,
    pub(super) generation: u64,
}

/// A send the manager holds: running, paused or waiting for the daemon.
struct SendRun {
    job: Box<SendJob>,
    task: Option<tokio::task::AbortHandle>,
    cancel: Arc<AtomicBool>,
    /// The prepare of each file, once begun.
    prepares: Arc<Mutex<Vec<Option<Prepare>>>>,
    /// Whether `conversation.send` was sent (the upload stage).
    uploading: Arc<AtomicBool>,
    /// Paused by the user.
    paused: bool,
    /// Lost the daemon; sent again when the stream is back.
    waiting: bool,
    /// One more attempt was spent on a refusal that allows one.
    retried: bool,
}

/// A download that is running.
struct ImportRun {
    task: tokio::task::AbortHandle,
    handle: Arc<Mutex<Option<String>>>,
}

/// The attachment jobs of a scope.
#[derive(Default)]
pub(super) struct MediaJobs {
    sends: BTreeMap<String, SendRun>,
    imports: BTreeMap<ObjectId, ImportRun>,
    waiting_imports: VecDeque<ImportJob>,
    /// The object each prepare id stands for (transfer events name prepares).
    prepares: BTreeMap<String, ObjectId>,
    /// Whether the outbox was read since the scope started.
    outbox_read: bool,
}

impl MediaJobs {
    fn send_of(&self, object: &ObjectId) -> Option<&String> {
        self.sends.iter().find(|(_, run)| run.job.item(object).is_some()).map(|(id, _)| id)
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
    /// A resume of a running upload answered.
    Resumed {
        message: String,
        result: Result<(), BusError>,
    },
    /// The daemon's transfer listing, for sends restored paused.
    Listed(Value),
    Progress(ObjectId, u64),
    Imported(ObjectId, Result<(PathBuf, Option<String>), BusError>),
    Copied(ObjectId, Result<String, String>),
    Opened(Result<(), String>),
}

impl Task {
    /// Starts (or pauses, resumes, cancels) an attachment job.
    pub(super) fn media(&mut self, job: Job) {
        let Some(account) = self.scope.account().map(|a| a.as_str().to_owned()) else { return };
        match job {
            Job::Send(job) => {
                if self.media_jobs.sends.get(&job.message).is_some_and(|run| run.task.is_some()) {
                    return;
                }
                let events = self.translator.media_sending(&job, now());
                self.emit(events);
                let mut run =
                    self.media_jobs.sends.remove(&job.message).unwrap_or_else(|| SendRun {
                        job: job.clone(),
                        task: None,
                        cancel: Arc::new(AtomicBool::new(false)),
                        prepares: Arc::new(Mutex::new(vec![None; job.items.len()])),
                        uploading: Arc::new(AtomicBool::new(false)),
                        paused: false,
                        waiting: false,
                        retried: false,
                    });
                if run.job.operation != job.operation {
                    // A new operation (after a cancel or an expired prepare):
                    // nothing of the old prepares is used again.
                    *run.prepares.lock() = vec![None; job.items.len()];
                }
                run.job = job;
                run.paused = false;
                run.retried = false;
                self.persist_send(&account, &run, None);
                self.spawn_send(&account, &mut run);
                let message = run.job.message.clone();
                self.media_jobs.sends.insert(message, run);
            }
            Job::Pause { object } => self.pause_send(&account, &object),
            Job::Resume { object } => self.resume_send(&account, &object),
            Job::Import(job) => {
                if self.media_jobs.imports.contains_key(&job.object)
                    || self.media_jobs.waiting_imports.iter().any(|j| j.object == job.object)
                {
                    return;
                }
                let events = self.translator.media_progress(&job.object, 0);
                self.emit(events);
                if self.media_jobs.imports.len() >= MAX_IMPORTS {
                    self.media_jobs.waiting_imports.push_back(job);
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
            Job::Open { path, .. } => {
                let internal = self.internal.clone();
                tokio::task::spawn_blocking(move || {
                    let result = open_with_system(&path);
                    let _ = internal.send(Internal::Media(Note::Opened(result)));
                });
            }
            Job::Cancel { object } => self.cancel_media(&account, &object),
        }
    }

    /// Runs the send task of `run`.
    fn spawn_send(&mut self, account: &str, run: &mut SendRun) {
        let Some(folder) = self.media_folder(account) else {
            let reason = crate::translate::reason::keyed(
                key::FILE,
                &[("reason", "no folder for the outbox")],
            );
            let events = self.translator.media_send_failed(&run.job, &reason, now());
            self.emit(events);
            return;
        };
        run.waiting = false;
        run.cancel.store(false, Ordering::SeqCst);
        let outbox = outbox::folder(&folder, &run.job.operation);
        let context = SendContext {
            client: self.client.clone(),
            internal: self.internal.clone(),
            account: account.to_owned(),
            outbox,
            cancel: run.cancel.clone(),
            prepares: run.prepares.clone(),
            uploading: run.uploading.clone(),
        };
        let job = run.job.clone();
        let task = tokio::spawn(async move {
            let message = job.message.clone();
            let result = send(&context, &job).await;
            let _ = context.internal.send(Internal::Media(Note::Sent { message, result }));
        });
        run.task = Some(task.abort_handle());
    }

    /// Writes the outbox entry of `run` (with the prepared files when they
    /// are given, else keeping those it has).
    fn persist_send(&self, account: &str, run: &SendRun, prepared: Option<&[Prepared]>) {
        let Some(folder) = self.media_folder(account) else { return };
        let dir = outbox::folder(&folder, &run.job.operation);
        let prepares = run.prepares.lock().clone();
        let mut manifest =
            outbox::load(&dir).unwrap_or_else(|| Manifest::of(&run.job, &prepares, run.paused));
        manifest.update(&run.job, &prepares, run.paused);
        if let Some(prepared) = prepared {
            manifest.set_prepared(prepared);
        }
        if outbox::save(&dir, &manifest).is_err() {
            crate::local::app_log::warn("attachment outbox entry not written");
        }
    }

    fn pause_send(&mut self, account: &str, object: &ObjectId) {
        let Some(message) = self.media_jobs.send_of(object).cloned() else { return };
        let Some(run) = self.media_jobs.sends.get_mut(&message) else { return };
        if !run.uploading.load(Ordering::SeqCst) {
            return;
        }
        run.paused = true;
        let prepares: Vec<Prepare> = run.prepares.lock().iter().flatten().cloned().collect();
        let job = run.job.clone();
        let client = self.client.clone();
        let account_owned = account.to_owned();
        tokio::spawn(async move {
            for prepare in prepares {
                let body = json!({ "prepare_id": prepare.id });
                let request = request(&account_owned, "attachment.transfer.pause", body);
                if let Err(error) = client.call(&request).await {
                    tracing_code(&error);
                }
            }
        });
        if let Some(run) = self.media_jobs.sends.get(&message) {
            self.persist_send(account, run, None);
        }
        let events = self.translator.media_paused(&job);
        self.emit(events);
    }

    fn resume_send(&mut self, account: &str, object: &ObjectId) {
        let Some(message) = self.media_jobs.send_of(object).cloned() else {
            // A paused send not held here (restored without its outbox):
            // send it again from what the translator knows.
            if let Some(job) = self.translator_media(object) {
                self.media(Job::Send(job));
            }
            return;
        };
        let Some(mut run) = self.media_jobs.sends.remove(&message) else { return };
        run.paused = false;
        self.persist_send(account, &run, None);
        let events = self.translator.media_resumed(&run.job);
        self.emit(events);
        let running = run.task.is_some() && run.uploading.load(Ordering::SeqCst);
        if running {
            let prepares: Vec<Prepare> = run.prepares.lock().iter().flatten().cloned().collect();
            let (client, internal) = (self.client.clone(), self.internal.clone());
            let account_owned = account.to_owned();
            let message = message.clone();
            tokio::spawn(async move {
                let mut result = Ok(());
                for prepare in prepares {
                    let body = json!({ "prepare_id": prepare.id });
                    let request = request(&account_owned, "attachment.transfer.resume", body);
                    if let Err(error) = client.call(&request).await {
                        result = Err(error);
                    }
                }
                let _ = internal.send(Internal::Media(Note::Resumed { message, result }));
            });
        } else {
            if let Some(task) = run.task.take() {
                task.abort();
            }
            self.spawn_send(account, &mut run);
        }
        self.media_jobs.sends.insert(message, run);
    }

    /// Sends waiting for the daemon, and the outbox entries of an earlier
    /// run of the desktop, continue: called when the account's stream opens.
    pub(super) fn resume_media(&mut self) {
        let Some(account) = self.scope.account().map(|a| a.as_str().to_owned()) else { return };
        if !std::mem::replace(&mut self.media_jobs.outbox_read, true) {
            self.restore_outbox(&account);
        }
        let waiting: Vec<String> = self
            .media_jobs
            .sends
            .iter()
            .filter(|(_, run)| run.waiting && !run.paused && run.task.is_none())
            .map(|(id, _)| id.clone())
            .collect();
        for message in waiting {
            if let Some(mut run) = self.media_jobs.sends.remove(&message) {
                self.spawn_send(&account, &mut run);
                self.media_jobs.sends.insert(message, run);
            }
        }
    }

    fn restore_outbox(&mut self, account: &str) {
        let Some(folder) = self.media_folder(account) else { return };
        let mut paused_any = false;
        for manifest in outbox::list(&folder) {
            let Some(job) = manifest.job() else { continue };
            if self.media_jobs.sends.contains_key(&job.message) {
                continue;
            }
            let events = self.translator.media_sending(&job, now());
            self.emit(events);
            let prepares = manifest.prepares();
            for (index, prepare) in prepares.iter().enumerate() {
                if let (Some(prepare), Some(item)) = (prepare, job.items.get(index)) {
                    self.media_jobs.prepares.insert(prepare.id.clone(), item.object.clone());
                }
            }
            let staged = prepares.iter().all(Option::is_some);
            let mut run = SendRun {
                job: Box::new(job),
                task: None,
                cancel: Arc::new(AtomicBool::new(false)),
                prepares: Arc::new(Mutex::new(prepares)),
                uploading: Arc::new(AtomicBool::new(false)),
                paused: manifest.paused,
                waiting: false,
                retried: false,
            };
            if manifest.paused && staged {
                paused_any = true;
                run.uploading.store(true, Ordering::SeqCst);
                let events = self.translator.media_paused(&run.job);
                self.emit(events);
            } else {
                run.paused = false;
                self.spawn_send(account, &mut run);
            }
            let message = run.job.message.clone();
            self.media_jobs.sends.insert(message, run);
        }
        if paused_any {
            // The share each paused upload reached, from the daemon's journal.
            let (client, internal) = (self.client.clone(), self.internal.clone());
            let account = account.to_owned();
            tokio::spawn(async move {
                let listed = client
                    .call(&request(&account, "attachment.transfer.list", json!({ "limit": 128 })))
                    .await;
                if let Ok(answer) = listed {
                    let _ = internal.send(Internal::Media(Note::Listed(answer)));
                }
            });
        }
    }

    /// Stops the running jobs when the account locks: the daemon fences its
    /// transfers; sends wait and continue once the stream opens again.
    pub(super) fn suspend_media(&mut self) {
        for run in self.media_jobs.sends.values_mut() {
            if let Some(task) = run.task.take() {
                task.abort();
                run.cancel.store(true, Ordering::SeqCst);
                run.waiting = true;
            }
        }
        self.media_jobs.outbox_read = false;
    }

    fn cancel_media(&mut self, account: &str, object: &ObjectId) {
        if let Some(message) = self.media_jobs.send_of(object).cloned() {
            let Some(run) = self.media_jobs.sends.remove(&message) else { return };
            if let Some(task) = &run.task {
                task.abort();
            }
            run.cancel.store(true, Ordering::SeqCst);
            let sending = run.uploading.load(Ordering::SeqCst);
            let prepares: Vec<Prepare> = run.prepares.lock().iter().flatten().cloned().collect();
            for prepare in &prepares {
                self.media_jobs.prepares.remove(&prepare.id);
            }
            let client = self.client.clone();
            let account_owned = account.to_owned();
            tokio::spawn(async move {
                for prepare in prepares {
                    let body =
                        json!({ "prepare_id": prepare.id, "generation": prepare.generation });
                    let request = request(&account_owned, "attachment.prepare.cancel", body);
                    if let Err(error) = client.call(&request).await {
                        tracing_code(&error);
                    }
                }
            });
            if let Some(folder) = self.media_folder(account) {
                outbox::erase(&outbox::folder(&folder, &run.job.operation));
            }
            let events = if sending {
                // In the daemon already: cancelled prepares retire their
                // grants, so the message is gone for everyone.
                self.translator.media_send_deleted(&run.job)
            } else {
                let fresh = crate::plan::message::fresh_id("desk-media-").ok();
                self.translator.media_send_cancelled(&run.job, fresh, now())
            };
            self.emit(events);
            return;
        }
        self.media_jobs.waiting_imports.retain(|job| &job.object != object);
        let held = self.media_jobs.imports.remove(object);
        if let Some(run) = &held {
            run.task.abort();
            if let Some(id) = run.handle.lock().clone() {
                let request =
                    request(account, "attachment.import.cancel", json!({ "import_id": id }));
                let client = self.client.clone();
                tokio::spawn(async move {
                    let _ = client.call(&request).await;
                });
            }
        }
        let events = self.translator.media_import_cancelled(object);
        self.emit(events);
        self.next_import(account);
    }

    fn start_import(&mut self, account: &str, job: ImportJob) {
        let Some(folder) = self.media_folder(account) else {
            let reason = crate::translate::reason::keyed(
                key::FILE,
                &[("reason", "no folder for downloaded files")],
            );
            let events = self.translator.media_import_failed(&job.object, &reason);
            self.emit(events);
            return;
        };
        let handle = Arc::new(Mutex::new(None));
        let (client, internal, held) = (self.client.clone(), self.internal.clone(), handle.clone());
        let object = job.object.clone();
        let account = account.to_owned();
        let task = tokio::spawn(async move {
            let result = import(&client, &account, &job, &folder, &held, &internal).await;
            let _ = internal.send(Internal::Media(Note::Imported(job.object, result)));
        });
        self.media_jobs.imports.insert(object, ImportRun { task: task.abort_handle(), handle });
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

    /// An `attachment.transfer.changed` snapshot from the account stream.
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
        let paused = self
            .media_jobs
            .send_of(&object)
            .and_then(|message| self.media_jobs.sends.get(message))
            .is_some_and(|run| run.paused);
        let events = self.translator.media_upload_changed(&object, body, paused);
        self.emit(events);
    }

    /// Applies what a running job reported.
    pub(super) fn on_media(&mut self, note: Note) {
        let Some(account) = self.scope.account().map(|a| a.as_str().to_owned()) else { return };
        let events: Vec<DomainEvent> = match note {
            Note::Staged { message, index, fraction } => {
                let Some(object) = self.send_object(&message, index) else { return };
                self.translator.media_staged(&object, fraction)
            }
            Note::Prepared { message, index, prepare } => {
                let Some(object) = self.send_object(&message, index) else { return };
                self.media_jobs.prepares.insert(prepare.id.clone(), object);
                if let Some(run) = self.media_jobs.sends.get(&message) {
                    self.persist_send(&account, run, None);
                }
                return;
            }
            Note::Uploading { message } => {
                let Some(run) = self.media_jobs.sends.get(&message) else { return };
                self.translator.media_uploading(&run.job)
            }
            Note::Sent { message, result } => self.send_answered(&account, &message, result),
            Note::Resumed { message, result } => {
                // No running upload to resume (it ended meanwhile): send again.
                if let Err(error) = result
                    && media_code(&error).as_deref() == Some("not_ready")
                    && let Some(mut run) = self.media_jobs.sends.remove(&message)
                {
                    if let Some(task) = run.task.take() {
                        task.abort();
                    }
                    self.spawn_send(&account, &mut run);
                    self.media_jobs.sends.insert(message, run);
                }
                return;
            }
            Note::Listed(answer) => {
                let mut events = Vec::new();
                for row in answer["transfers"].as_array().into_iter().flatten() {
                    let Some(object) =
                        row["prepare_id"].as_str().and_then(|p| self.media_jobs.prepares.get(p))
                    else {
                        continue;
                    };
                    let total = row["total_bytes"].as_u64().unwrap_or(0);
                    let done = row["unique_bytes"].as_u64().unwrap_or(0);
                    events.extend(
                        self.translator.media_paused_at(&object.clone(), Fraction::of(done, total)),
                    );
                }
                events
            }
            Note::Progress(object, done) => {
                if !self.media_jobs.imports.contains_key(&object) {
                    return;
                }
                self.translator.media_progress(&object, done)
            }
            Note::Imported(object, result) => {
                if self.media_jobs.imports.remove(&object).is_none() {
                    return;
                }
                let events = match result {
                    Ok((path, saved)) => self.translator.media_imported(&object, path, saved),
                    Err(error) => {
                        tracing_code(&error);
                        self.translator.media_import_refused(&object, &error)
                    }
                };
                self.next_import(&account);
                events
            }
            Note::Copied(object, result) => match result {
                Ok(path) => self.translator.media_saved(&object, &path),
                Err(reason) => {
                    vec![file_failure(ramflux_desktop_core::methods::OBJECT_SAVE, &reason)]
                }
            },
            Note::Opened(result) => match result {
                Ok(()) => Vec::new(),
                Err(reason) => {
                    vec![file_failure(ramflux_desktop_core::methods::OBJECT_OPEN, &reason)]
                }
            },
        };
        self.emit(events);
    }

    fn send_object(&self, message: &str, index: usize) -> Option<ObjectId> {
        self.media_jobs.sends.get(message)?.job.items.get(index).map(|item| item.object.clone())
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
        let job = run.job.clone();
        match result {
            Ok(answer) => {
                let submitted = answer["delivery_state"].as_str() == Some("submitted");
                let events = self.translator.media_sent(&job, &answer, now());
                if submitted {
                    self.forget_send(account, &run);
                } else {
                    self.media_jobs.sends.insert(message.to_owned(), run);
                }
                self.refresh_send(&job);
                events
            }
            Err(error) => {
                let code = media_code(&error);
                tracing_code(&error);
                if run.paused {
                    // Paused: it stays paused until the user resumes it.
                    self.media_jobs.sends.insert(message.to_owned(), run);
                    return Vec::new();
                }
                if waits_for_daemon(&error, code.as_deref()) {
                    // The daemon went away (or the account locked): sent
                    // again under the same operation when the stream is back.
                    run.waiting = true;
                    self.media_jobs.sends.insert(message.to_owned(), run);
                    return Vec::new();
                }
                let once_more = !run.retried
                    && matches!(code.as_deref(), Some("large_attachments" | "expired"));
                if once_more {
                    run.retried = true;
                    if code.as_deref() == Some("expired") {
                        // The prepares ran past their deadline: staged again
                        // from the outbox under a new operation.
                        if let Ok(fresh) = crate::plan::message::fresh_id("desk-media-") {
                            if let Some(folder) = self.media_folder(account) {
                                outbox::rename(&folder, &run.job.operation, &fresh);
                            }
                            run.job.operation = fresh;
                            *run.prepares.lock() = vec![None; run.job.items.len()];
                            run.uploading.store(false, Ordering::SeqCst);
                            self.translator.media_reoperated(&run.job);
                        }
                    }
                    self.spawn_send(account, &mut run);
                    self.media_jobs.sends.insert(message.to_owned(), run);
                    return Vec::new();
                }
                let events = if code.as_deref() == Some("cancelled") {
                    let fresh = crate::plan::message::fresh_id("desk-media-").ok();
                    self.translator.media_send_cancelled(&job, fresh, now())
                } else {
                    self.translator.media_send_failed(&job, &media_reason(&error), now())
                };
                run.uploading.store(false, Ordering::SeqCst);
                self.media_jobs.sends.insert(message.to_owned(), run);
                self.refresh_send(&job);
                events
            }
        }
    }

    /// Reads the conversation of a send again once it answered.
    fn refresh_send(&mut self, job: &SendJob) {
        self.spawn_fetches(vec![
            crate::plan::fetch::Fetch::Messages(job.context.clone()),
            crate::plan::fetch::Fetch::first(crate::plan::fetch::Paged::Conversations),
        ]);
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

    /// How many sends wait for the daemon (a test probe).
    #[cfg(test)]
    pub(super) fn sends_waiting(&self) -> usize {
        self.media_jobs.sends.values().filter(|run| run.waiting).count()
    }
}

/// Whether a send that failed with `error` waits for the daemon (and goes
/// again on its own) instead of being shown as not sent.
fn waits_for_daemon(error: &BusError, code: Option<&str>) -> bool {
    matches!(error, BusError::Transport(_) | BusError::Timeout)
        || error.is_connection_lost()
        || matches!(code, Some("stream_closed" | "not_ready"))
        || error.message().contains("account not open")
}

fn file_failure(method: &str, reason: &str) -> DomainEvent {
    DomainEvent::EffectFailed(ramflux_desktop_core::EffectFailure {
        method: method.to_owned(),
        code: ramflux_desktop_core::FailureCode::Daemon("io".to_owned()),
        message: crate::translate::reason::keyed(key::FILE, &[("reason", reason)]),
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
    let code = media_code(error).unwrap_or_else(|| "untyped".to_owned());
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

/// Pins the account's attachment authority from its node, once; a pin
/// already made answers `duplicate_operation`.
async fn enable(client: &BusClient, account: &str) -> Result<(), BusError> {
    match client.call(&request(account, "attachment.enable", json!({ "from_node": true }))).await {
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
    client: BusClient,
    internal: tokio::sync::mpsc::UnboundedSender<Internal>,
    account: String,
    outbox: PathBuf,
    cancel: Arc<AtomicBool>,
    prepares: Arc<Mutex<Vec<Option<Prepare>>>>,
    uploading: Arc<AtomicBool>,
}

impl SendContext {
    fn note(&self, note: Note) {
        let _ = self.internal.send(Internal::Media(note));
    }
}

/// Prepares every file of `job` and sends the message.
async fn send(context: &SendContext, job: &SendJob) -> Result<Value, BusError> {
    let (client, account) = (&context.client, context.account.as_str());
    enable(client, account).await?;
    let prepared = prepared_items(context, job).await?;
    for (index, item) in prepared.iter().enumerate() {
        let known = context.prepares.lock().get(index).cloned().flatten();
        let prepare = stage(context, job, index, item, known).await?;
        if let Some(slot) = context.prepares.lock().get_mut(index) {
            *slot = Some(prepare.clone());
        }
        context.note(Note::Prepared { message: job.message.clone(), index, prepare });
    }
    let prepares: Vec<Value> = context
        .prepares
        .lock()
        .iter()
        .flatten()
        .map(|prepare| json!({ "prepare_id": prepare.id }))
        .collect();
    let mut body = json!({
        "conversation_id": job.context,
        "text": job.caption,
        "prepares": prepares,
    });
    if let Some(group) = &job.group {
        body["group_id"] = json!(group);
    }
    context.uploading.store(true, Ordering::SeqCst);
    context.note(Note::Uploading { message: job.message.clone() });
    // The same key on every attempt: the daemon resumes the upload of this
    // operation from its journal instead of starting a second one.
    let send = BusRequest::new(Some(account), "conversation", "conversation.send", body)
        .with_operation_id(format!("{}:send", job.operation));
    let answer = client.call(&send).await;
    crate::bus::wipe(send.body);
    answer
}

/// The files as they go to the daemon: from the outbox entry when an
/// earlier attempt prepared them, else from the importer (off this task).
async fn prepared_items(context: &SendContext, job: &SendJob) -> Result<Vec<Prepared>, BusError> {
    if let Some(prepared) = outbox::load(&context.outbox).and_then(|m| m.prepared(job)) {
        return Ok(prepared);
    }
    let stem = importer::generated_stem();
    let (items, outbox, cancel) =
        (job.items.clone(), context.outbox.clone(), context.cancel.clone());
    let (as_media, caption) = (job.as_media, job.caption.clone());
    let prepared = tokio::task::spawn_blocking(move || {
        let mut prepared = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            let stem = if items.len() > 1 { format!("{stem}_{}", index + 1) } else { stem.clone() };
            let target = importer::Target { outbox: &outbox, index, stem: &stem };
            prepared.push(importer::prepare(&item.source, &item.name, as_media, target, &cancel)?);
        }
        importer::fit_thumbnails(&mut prepared, &caption);
        Ok::<_, importer::ImportError>(prepared)
    })
    .await
    .map_err(|_| BusError::daemon("cancelled", "the preparation stopped"))?
    .map_err(|error| match error {
        importer::ImportError::Cancelled => BusError::daemon("cancelled", "cancelled"),
        importer::ImportError::Io(error) => io_error(&error),
    })?;
    let mut manifest = outbox::load(&context.outbox)
        .unwrap_or_else(|| Manifest::of(job, &context.prepares.lock(), false));
    manifest.set_prepared(&prepared);
    if outbox::save(&context.outbox, &manifest).is_err() {
        crate::local::app_log::warn("attachment outbox entry not written");
    }
    Ok(prepared)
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
    let (client, account) = (&context.client, context.account.as_str());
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
    let begun = client.call(&request(account, "attachment.prepare.begin", begin)).await?;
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
            let chunk_request = request(account, "attachment.prepare.chunk", body);
            let result = client.call(&chunk_request).await;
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
    client.call(&request(account, "attachment.prepare.finish", finish)).await?;
    Ok(prepare)
}

/// Downloads `job`'s file into `folder` (and copies it where the user
/// chose); answers the private copy and the saved path. An `expired`
/// refusal while the attachment's own window is still open means the
/// import's one-hour lease ran out: the download starts once more under a
/// new operation (a second one is a failure).
async fn import(
    client: &BusClient,
    account: &str,
    job: &ImportJob,
    folder: &Path,
    handle: &Mutex<Option<String>>,
    internal: &tokio::sync::mpsc::UnboundedSender<Internal>,
) -> Result<(PathBuf, Option<String>), BusError> {
    enable(client, account).await?;
    match import_once(client, account, job, folder, handle, internal).await {
        Err(error)
            if media_code(&error).as_deref() == Some("expired")
                && job.expires_at.is_some_and(|at| at > now_seconds()) =>
        {
            let _ = internal.send(Internal::Media(Note::Progress(job.object.clone(), 0)));
            import_once(client, account, job, folder, handle, internal).await
        }
        other => other,
    }
}

fn now_seconds() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

async fn import_once(
    client: &BusClient,
    account: &str,
    job: &ImportJob,
    folder: &Path,
    handle: &Mutex<Option<String>>,
    internal: &tokio::sync::mpsc::UnboundedSender<Internal>,
) -> Result<(PathBuf, Option<String>), BusError> {
    let operation = crate::plan::message::fresh_id("desk-import-")
        .map_err(|e| BusError::daemon("random", e))?;
    let begun = client
        .call(&request(
            account,
            "attachment.import.begin",
            json!({ "message_id": job.message_id, "index": job.index, "operation_id": operation }),
        ))
        .await?;
    let id = begun["import_id"].as_str().unwrap_or_default().to_owned();
    if id.is_empty() {
        return Err(BusError::daemon("layout_invalid", "the import has no id"));
    }
    *handle.lock() = Some(id.clone());
    let mut generation = begun["generation"].as_u64().unwrap_or(1);
    let mut length = begun["plaintext_length"].as_u64();
    let mut state = begun["state"].as_str().unwrap_or_default().to_owned();
    let mut delay = Duration::from_millis(100);
    while state != "ready" {
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(1));
        let status = client
            .call(&request(account, "attachment.import.status", json!({ "import_id": id })))
            .await?;
        generation = status["generation"].as_u64().unwrap_or(generation);
        length = status["plaintext_length"].as_u64().or(length);
        state = status["state"].as_str().unwrap_or_default().to_owned();
    }
    importer::private_folder(folder).map_err(|e| io_error(&e))?;
    let target = folder.join(file_safe(job.object.as_str()));
    let partial = folder.join(format!("{}.part", file_safe(job.object.as_str())));
    let written =
        copy_out(client, account, (&id, generation), &partial, &job.object, internal).await;
    let total = match written {
        Ok(total) => total,
        Err(error) => {
            let _ = std::fs::remove_file(&partial);
            return Err(error);
        }
    };
    if length.is_some_and(|l| l != total) {
        let _ = std::fs::remove_file(&partial);
        return Err(BusError::daemon("layout_invalid", "the download is not the file's length"));
    }
    std::fs::rename(&partial, &target).map_err(|e| io_error(&e))?;
    let _ = client
        .call(&request(account, "attachment.import.finish", json!({ "import_id": id })))
        .await;
    let saved = match &job.save_to {
        Some(to) => {
            std::fs::copy(&target, to).map_err(|e| io_error(&e))?;
            Some(to.display().to_string())
        }
        None => None,
    };
    Ok((target, saved))
}

/// Reads an import handle into `partial`; answers the bytes written. (The
/// daemon revision the desktop pins has no export of a ready file yet.)
async fn copy_out(
    client: &BusClient,
    account: &str,
    (id, generation): (&str, u64),
    partial: &Path,
    object: &ObjectId,
    internal: &tokio::sync::mpsc::UnboundedSender<Internal>,
) -> Result<u64, BusError> {
    let mut file = std::fs::File::create(partial).map_err(|e| io_error(&e))?;
    restrict(partial, 0o600);
    let mut offset = 0_u64;
    loop {
        let read = client
            .call(&request(
                account,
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
        offset += bytes.len() as u64;
        let _ = internal.send(Internal::Media(Note::Progress(object.clone(), offset)));
        if eof {
            file.sync_all().map_err(|e| io_error(&e))?;
            return Ok(offset);
        }
    }
}
