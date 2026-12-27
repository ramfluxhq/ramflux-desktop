// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The media engine against a fake daemon that follows core's attachment
//! send rules: delete for everyone while a send is unfinished, the lock
//! gate, pauses the user did not make, the entries a restart leaves, and
//! the removal of an account.
//!
//! The fake keeps, per prepare, its state and generation; per send (named
//! by its prepares) the body it was first sent with, whether a copy of it
//! is parked, and the message id allocated for it; the devices; and every
//! delivery, with whether the execution that made it started after the
//! user confirmed the delete. As in core:
//!
//! - a cancel drains a parked copy that holds the prepare (its waiter gets
//!   `cancelled`, nothing is delivered), then turns `committed`, `granted`
//!   and `admitted` into `cleaning` and every other state, `cleaning`
//!   included, into `fenced`; a wrong generation is `stale_generation`;
//! - a send whose copy is parked is refused `OperationReconciliationRequired`
//!   (by the error code alone); a body unlike the first is `EventIdConflict`;
//!   a completed send is answered from the bus's record (the fake bus keeps
//!   answers by retry key); any `accepting` prepare is `stream_closed`, any
//!   `cleaning` or `fenced` one is `cancelled`; otherwise every device gets
//!   the message under one id per send, the prepares end `admitted`, and the
//!   answer is stored;
//! - a cancel never retires a grant by itself (nothing here relies on it).
//!
//! Executions can be scripted: parked (no answer until the copy is drained
//! or completed), drained (`Unavailable`, and the next send starts paused
//! until resumed), interrupted after k devices (`Unavailable`, the record
//! left pending), or refused with a reconciliation. A hook runs inside the
//! next cancel, before it is applied (a parked copy finishing first).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use parking_lot::{Condvar, Mutex};
use ramflux_desktop_core::{AccountId, ContextId, DomainEvent, MediaKind, ObjectId, TransferState};
use ramflux_desktop_test::fake_bus::{FakeBus, Reply, Seen, socket_path};
use serde_json::{Value, json};

use super::super::scope::{Ceremonies, Inbox, Internal, Link, Task, build};
use super::{Job, Note, Timing};
use crate::config::SdkConfig;
use crate::plan::media::{SendItem, SendJob};
use crate::translate::Scope;
use crate::translate::reason::key;

/// How the next execution of `conversation.send` behaves.
#[derive(Debug, Clone)]
enum Mode {
    Normal,
    /// Parked at the upload: no answer until drained by a cancel, or
    /// completed by a hook.
    Park,
    /// Drained by a lock or a daemon stop: `Unavailable`; the next send
    /// of the operation starts paused.
    Drain,
    /// Delivered to the first `k` devices, then the outcome is unknown.
    Interrupt(usize),
    /// A copy is still admitted.
    Reconcile,
    /// A refusal that looks like a reconciliation but is not one.
    FakeReconcile,
    /// Any other answer.
    Answer(Reply),
}

type Hook = Box<dyn FnOnce(&mut Core) + Send>;

#[derive(Default)]
struct Core {
    /// Prepare id → (state, generation).
    rows: BTreeMap<String, (String, u64)>,
    /// `op:index` → prepare id.
    begun: BTreeMap<String, String>,
    /// Send (its prepares) → the first body.
    first: BTreeMap<String, Value>,
    /// Sends whose copy is parked, with the answer once it has one.
    parked: BTreeMap<String, Option<Reply>>,
    /// Sends drained: the next execution starts paused.
    drained: BTreeSet<String>,
    /// Prepares the transfer holds paused.
    paused: BTreeSet<String>,
    /// Send → its message id.
    ids: BTreeMap<String, String>,
    devices: usize,
    /// Above this many devices a send is refused `recipient_limit`.
    limit: Option<usize>,
    deliveries: Vec<(String, usize)>,
    /// Deliveries of executions that started after the user's confirm.
    after_confirm: usize,
    /// The user confirmed the delete (set by the test).
    confirmed: bool,
    modes: VecDeque<Mode>,
    before_cancel: Option<Hook>,
    /// Prepare → how many further cancels answer `stale_generation`.
    stale: BTreeMap<String, u32>,
    /// The next answers to `attachment.prepare.cancel`, before the rules.
    cancel_answers: VecDeque<Reply>,
    /// The next answers to `conversation.delete`.
    delete_answers: VecDeque<Reply>,
    /// The next answers to `conversation.send.status`.
    send_status_answers: VecDeque<Reply>,
    /// The automatic resume is refused (core resumed it itself).
    refuse_resume: bool,
    /// Download bytes served by `attachment.import.read`.
    download: Vec<u8>,
    /// Every request in the order the fake applied it (a held answer is
    /// applied when released).
    applied: Vec<String>,
}

type Shared = Arc<(Mutex<Core>, Condvar)>;

fn send_key(body: &Value) -> String {
    body["prepares"]
        .as_array()
        .map(|p| p.iter().filter_map(|p| p["prepare_id"].as_str()).collect::<Vec<_>>().join(","))
        .unwrap_or_default()
}

fn prepares_of(key: &str) -> Vec<String> {
    key.split(',').filter(|s| !s.is_empty()).map(str::to_owned).collect()
}

impl Core {
    fn set(&mut self, prepare: &str, state: &str) {
        let generation = self.rows.get(prepare).map_or(1, |r| r.1);
        self.rows.insert(prepare.to_owned(), (state.to_owned(), generation));
    }

    fn state(&self, prepare: &str) -> String {
        self.rows.get(prepare).map(|r| r.0.clone()).unwrap_or_default()
    }

    /// Delivers `key` to the first `devices` devices; answers the body.
    fn deliver(&mut self, key: &str, devices: usize, counted: bool) -> Value {
        let next = self.ids.len() + 1;
        let id = self.ids.entry(key.to_owned()).or_insert_with(|| format!("m-{next}")).clone();
        for device in 0..devices {
            self.deliveries.push((id.clone(), device));
            if counted {
                self.after_confirm += 1;
            }
        }
        id.into()
    }

    /// A parked copy of `key` finishes: its prepares end `admitted`, every
    /// device has the message, and the parked waiter gets the answer.
    fn finish_parked(&mut self, key: &str) {
        for prepare in prepares_of(key) {
            self.set(&prepare, "admitted");
        }
        let id = self.deliver(key, self.devices, false);
        let answer = json!({ "message_id": id, "client_message_id": "c-1",
            "delivery_state": "submitted", "deliveries": [] });
        self.parked.insert(key.to_owned(), Some(Reply::Ok(answer)));
    }

    /// A parked copy of `key` is interrupted after `devices` deliveries.
    fn interrupt_parked(&mut self, key: &str, devices: usize) {
        for prepare in prepares_of(key) {
            self.set(&prepare, "granted");
        }
        self.deliver(key, devices, false);
        self.parked.insert(
            key.to_owned(),
            Some(Reply::Error("Unavailable", "transport: shutdown draining".to_owned())),
        );
    }
}

fn status(prepare: &str, row: &(String, u64)) -> Value {
    json!({ "prepare_id": prepare, "generation": row.1, "state": row.0 })
}

fn not_owner() -> Reply {
    Reply::Error("ValidationFailed", "not_owner: the prepare is not this account's".to_owned())
}

fn answer(shared: &Shared, method: &str, body: &Value) -> Reply {
    let (lock, wake) = &**shared;
    let mut core = lock.lock();
    core.applied.push(method.to_owned());
    match method {
        "attachment.enable" => Reply::Ok(json!({ "enabled": true })),
        "attachment.prepare.begin" => {
            let op = body["operation_id"].as_str().unwrap_or_default().to_owned();
            if let Some(id) = core.begun.get(&op).cloned() {
                let row = core.rows.get(&id).cloned().unwrap_or_default();
                return Reply::Ok(json!({ "prepare_id": id, "generation": row.1,
                    "state": row.0, "accepted_through": 0, "max_chunk": 524_288 }));
            }
            let id = format!("p{}", core.begun.len() + 1);
            core.begun.insert(op, id.clone());
            core.rows.insert(id.clone(), ("accepting".to_owned(), 1));
            Reply::Ok(json!({ "prepare_id": id, "generation": 1, "state": "accepting",
                "accepted_through": 0, "max_chunk": 524_288 }))
        }
        "attachment.prepare.chunk" => Reply::Ok(json!({ "state": "accepting" })),
        "attachment.prepare.finish" => {
            let id = body["prepare_id"].as_str().unwrap_or_default().to_owned();
            core.set(&id, "accepted");
            Reply::Ok(json!({ "state": "accepted" }))
        }
        "attachment.prepare.status" => {
            let id = body["prepare_id"].as_str().unwrap_or_default();
            match core.rows.get(id) {
                Some(row) => Reply::Ok(status(id, row)),
                None => not_owner(),
            }
        }
        "attachment.prepare.cancel" => {
            if let Some(hook) = core.before_cancel.take() {
                hook(&mut core);
            }
            if let Some(reply) = core.cancel_answers.pop_front() {
                return reply;
            }
            let id = body["prepare_id"].as_str().unwrap_or_default().to_owned();
            let Some(row) = core.rows.get(&id).cloned() else { return not_owner() };
            if let Some(left) = core.stale.get_mut(&id).filter(|n| **n > 0) {
                *left -= 1;
                let generation = row.1 + 1;
                core.rows.insert(id.clone(), (row.0.clone(), generation));
                return Reply::Error("ValidationFailed", "stale_generation: moved on".to_owned());
            }
            if body["generation"].as_u64() != Some(row.1) {
                return Reply::Error("ValidationFailed", "stale_generation: moved on".to_owned());
            }
            // A parked copy holding the prepare is drained first.
            let parked: Vec<String> = core
                .parked
                .iter()
                .filter(|(key, answer)| answer.is_none() && prepares_of(key).contains(&id))
                .map(|(key, _)| key.clone())
                .collect();
            for key in parked {
                core.parked.insert(
                    key,
                    Some(Reply::Error("ValidationFailed", "cancelled: drained".to_owned())),
                );
            }
            wake.notify_all();
            let next = match row.0.as_str() {
                "committed" | "granted" | "admitted" => "cleaning",
                _ => "fenced",
            };
            core.set(&id, next);
            Reply::Ok(json!({ "prepare_id": id, "generation": row.1, "state": next }))
        }
        "conversation.send" => send(&mut core, wake, body),
        "conversation.send.status" => core.send_status_answers.pop_front().unwrap_or_else(|| {
            Reply::Ok(json!({
                "phase": "uncommitted",
                "delivered": false,
                "message_id": null,
                "cancelled": false,
                "attachments": []
            }))
        }),
        "conversation.delete" => {
            core.delete_answers.pop_front().unwrap_or_else(|| Reply::Ok(json!({ "deleted": true })))
        }
        "attachment.revoke" => Reply::Ok(json!({ "revoked": true })),
        "attachment.transfer.pause" => {
            if let Some(id) = body["prepare_id"].as_str() {
                core.paused.insert(id.to_owned());
            }
            Reply::Ok(json!({ "paused": true }))
        }
        "attachment.transfer.resume" => {
            if let Some(id) = body["prepare_id"].as_str() {
                core.paused.remove(id);
            }
            wake.notify_all();
            if core.refuse_resume {
                Reply::Error("ValidationFailed", "not_ready: already running".to_owned())
            } else {
                Reply::Ok(json!({ "paused": false }))
            }
        }
        "attachment.transfer.list" => {
            let rows: Vec<Value> = core
                .paused
                .iter()
                .map(|id| {
                    json!({ "prepare_id": id, "direction": "upload", "paused": true,
                    "total_bytes": 1_000, "unique_bytes": 400 })
                })
                .collect();
            Reply::Ok(json!({ "transfers": rows }))
        }
        "attachment.import.begin" => Reply::Ok(json!({ "import_id": "imp-1", "generation": 1,
            "state": "ready", "plaintext_length": core.download.len() })),
        "attachment.import.read" => {
            let offset = body["offset"].as_u64().unwrap_or(0);
            let bytes = core
                .download
                .get(usize::try_from(offset).unwrap_or(0)..)
                .map(<[u8]>::to_vec)
                .unwrap_or_default();
            Reply::Ok(json!({ "bytes": ramflux_protocol::encode_base64url(&bytes), "eof": true }))
        }
        _ => Reply::Ok(json!({})),
    }
}

fn send(core: &mut parking_lot::MutexGuard<'_, Core>, wake: &Condvar, body: &Value) -> Reply {
    let key = send_key(body);
    if core.parked.get(&key).is_some_and(Option::is_none) {
        return Reply::Error(
            "OperationReconciliationRequired",
            "operation reconciliation required".to_owned(),
        );
    }
    // A scripted answer comes first (a refusal while the rows stay as they
    // are).
    if matches!(core.modes.front(), Some(Mode::Answer(_))) {
        core.first.entry(key.clone()).or_insert_with(|| body.clone());
        if let Some(Mode::Answer(reply)) = core.modes.pop_front() {
            return reply;
        }
    }
    // As core: a key still running refuses first, before anything else.
    if matches!(core.modes.front(), Some(Mode::Reconcile | Mode::FakeReconcile)) {
        return match core.modes.pop_front() {
            Some(Mode::Reconcile) => Reply::Error(
                "OperationReconciliationRequired",
                "operation reconciliation required".to_owned(),
            ),
            _ => Reply::Error(
                "InvalidArgument",
                "OperationReconciliationRequired is not this refusal's code".to_owned(),
            ),
        };
    }
    core.parked.remove(&key);
    match core.first.get(&key) {
        Some(first) if first != body => {
            return Reply::Error("EventIdConflict", "the body differs".to_owned());
        }
        Some(_) => {}
        None => {
            core.first.insert(key.clone(), body.clone());
        }
    }
    let prepares = prepares_of(&key);
    if prepares.iter().any(|p| core.state(p) == "accepting") {
        return Reply::Error("ValidationFailed", "stream_closed: not finished".to_owned());
    }
    if prepares.iter().any(|p| matches!(core.state(p).as_str(), "cleaning" | "fenced")) {
        return Reply::Error("ValidationFailed", "cancelled: the send was cancelled".to_owned());
    }
    if core.limit.is_some_and(|limit| core.devices > limit) {
        return Reply::Error("ValidationFailed", "recipient_limit: too many devices".to_owned());
    }
    let counted = core.confirmed;
    let mode = core.modes.pop_front().unwrap_or(Mode::Normal);
    match mode {
        Mode::Answer(reply) => reply,
        Mode::Reconcile => Reply::Error(
            "OperationReconciliationRequired",
            "operation reconciliation required".to_owned(),
        ),
        Mode::FakeReconcile => Reply::Error(
            "InvalidArgument",
            "OperationReconciliationRequired is not this refusal's code".to_owned(),
        ),
        Mode::Drain => {
            for prepare in &prepares {
                core.set(prepare, "uploading");
            }
            core.drained.insert(key);
            Reply::Error("Unavailable", "transport: shutdown draining".to_owned())
        }
        Mode::Interrupt(devices) => {
            for prepare in &prepares {
                core.set(prepare, "granted");
            }
            core.deliver(&key, devices, counted);
            Reply::Error("Unavailable", "transport: shutdown draining".to_owned())
        }
        Mode::Park => {
            for prepare in &prepares {
                core.set(prepare, "uploading");
            }
            core.parked.insert(key.clone(), None);
            loop {
                if let Some(Some(reply)) = core.parked.get(&key).cloned() {
                    core.parked.remove(&key);
                    return reply;
                }
                if !core.parked.contains_key(&key) {
                    return Reply::Error("Unavailable", "transport: closed".to_owned());
                }
                wake.wait(core);
            }
        }
        Mode::Normal => {
            if core.drained.remove(&key) {
                // A replay after a drain starts paused, until resumed.
                for prepare in &prepares {
                    core.paused.insert(prepare.clone());
                }
                while prepares.iter().any(|p| core.paused.contains(p)) {
                    wake.wait(core);
                }
            }
            for prepare in &prepares {
                core.set(prepare, "admitted");
            }
            let devices = core.devices;
            let id = core.deliver(&key, devices, counted);
            Reply::Ok(json!({ "message_id": id, "client_message_id": "c-1",
                "delivery_state": "submitted", "deliveries": [] }))
        }
    }
}

/// One account's engine against the fake.
struct World {
    task: Task,
    inbox: Inbox,
    rx: mpsc::Receiver<super::super::Delivery>,
    fake: FakeBus,
    core: Shared,
    dir: PathBuf,
    path: PathBuf,
}

fn fast() -> Timing {
    Timing {
        reconcile: vec![Duration::from_millis(1); 9],
        replay: vec![Duration::from_millis(1); 3],
        authority: Duration::from_millis(1),
        auto_resume: true,
        commit_hold: None,
    }
}

fn account_task(
    path: &std::path::Path,
    dir: &std::path::Path,
    scope: Scope,
) -> (Task, Inbox, mpsc::Receiver<super::super::Delivery>) {
    let mut config = SdkConfig::new(path);
    config.schema_support = crate::config::SchemaSupport::Legacy;
    config.settings_path = Some(dir.join("settings.json"));
    config.backup_api = false;
    let (tx, rx) = mpsc::channel();
    let (phrase, _) = mpsc::channel();
    let (mut task, inbox) =
        build(config, scope, tx, Ceremonies { phrases: phrase.into(), audit: Arc::default() });
    task.link = Link::Live;
    task.open_gate_for_tests();
    task.media_jobs.timing = fast();
    (task, inbox, rx)
}

impl World {
    /// A fresh world (the account not opened yet).
    fn closed(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rf-media-core-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let core: Shared =
            Arc::new((Mutex::new(Core { devices: 2, ..Core::default() }), Condvar::new()));
        let path = socket_path(&format!("mc-{tag}"));
        let handler = core.clone();
        let fake = FakeBus::start(&path, move |method, _, body| answer(&handler, method, body));
        let (task, inbox, rx) = account_task(&path, &dir, Scope::Account(AccountId::new("a")));
        Self { task, inbox, rx, fake, core, dir, path }
    }

    /// A fresh world with the account open.
    fn new(tag: &str) -> Self {
        let mut world = Self::closed(tag);
        world.task.resume_media();
        world
    }

    fn core(&self) -> parking_lot::MutexGuard<'_, Core> {
        self.core.0.lock()
    }

    fn wake(&self) {
        self.core.1.notify_all();
    }

    fn media(&self) -> PathBuf {
        self.dir.join("media").join("a")
    }

    /// A send of `count` small files (as files) under operation `op`.
    fn job(&self, count: usize, group: Option<&str>) -> SendJob {
        let items = (0..count)
            .map(|index| {
                let source = self.dir.join(format!("file-{index}.bin"));
                std::fs::write(&source, b"file bytes").expect("file");
                SendItem {
                    object: crate::plan::media::object_id("desk-msg-1", index as u64),
                    name: format!("file-{index}.bin"),
                    size: 10,
                    source,
                    mime: "application/octet-stream".to_owned(),
                    kind: MediaKind::File,
                    prebaked: None,
                }
            })
            .collect();
        SendJob {
            message: "desk-msg-1".to_owned(),
            context: ContextId::new("c-ana"),
            group: group.map(str::to_owned),
            items,
            caption: "CAPTION-MARKER-7".to_owned(),
            mentions: Vec::new(),
            as_media: false,
            operation: "op".to_owned(),
            voice_note: None,
            started_direct: None,
        }
    }

    fn object(index: usize) -> ObjectId {
        crate::plan::media::object_id("desk-msg-1", index as u64)
    }

    fn state(&self, index: usize) -> Option<TransferState> {
        self.task.translator.transfer_of(&Self::object(index)).cloned()
    }

    /// Applies what the jobs report until `done` holds.
    /// Applies what the jobs report until `done` holds, also when no report
    /// comes (a request reaching the fake): each wait for a report is short.
    async fn wait(&mut self, done: impl Fn(&World) -> bool) {
        for _ in 0..1_000 {
            if done(self) {
                return;
            }
            if let Ok(Some(Internal::Media(note))) =
                tokio::time::timeout(Duration::from_millis(10), self.inbox.internal.recv()).await
            {
                self.task.on_media(note);
            }
        }
        panic!("timed out ({:?})", self.state(0));
    }

    /// Applies the reports that arrive within a few short waits.
    async fn drain(&mut self) {
        for _ in 0..20 {
            if let Ok(Some(Internal::Media(note))) =
                tokio::time::timeout(Duration::from_millis(10), self.inbox.internal.recv()).await
            {
                self.task.on_media(note);
            }
        }
    }

    /// A second account's engine on the same fake and folder (opened).
    fn second(&self) -> (Task, Inbox, mpsc::Receiver<super::super::Delivery>) {
        let (mut task, inbox, rx) =
            account_task(&self.path, &self.dir, Scope::Account(AccountId::new("b")));
        task.resume_media();
        (task, inbox, rx)
    }

    async fn until(&mut self, what: &str, done: impl Fn(&World) -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !done(self) {
            let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
                panic!("timed out waiting for: {what} ({:?})", self.state(0));
            };
            match tokio::time::timeout(
                remaining.min(Duration::from_millis(10)),
                self.inbox.internal.recv(),
            )
            .await
            {
                Ok(Some(Internal::Media(note))) => self.task.on_media(note),
                Ok(Some(_)) => {}
                Ok(None) => panic!("open"),
                Err(_) => {}
            }
        }
    }

    fn calls(&self, method: &str) -> Vec<Seen> {
        self.fake.seen().into_iter().filter(|s| s.method == method).collect()
    }

    fn methods(&self) -> Vec<String> {
        self.fake.seen().into_iter().map(|s| s.method).collect()
    }

    /// Starts `job` and waits until its message send is issued and parked.
    async fn parked_send(&mut self, job: SendJob) {
        self.core().modes.push_back(Mode::Park);
        self.task.media(Job::Send(Box::new(job)));
        self.until("the send is parked", |w| w.core().parked.values().any(Option::is_none)).await;
    }

    fn prepares(&self) -> Vec<String> {
        let core = self.core();
        let mut ids: Vec<String> = core.begun.values().cloned().collect();
        ids.sort();
        ids
    }

    /// The user confirms Delete for everyone.
    fn confirm_delete(&mut self) {
        self.core().confirmed = true;
        self.task.media(Job::Cancel { object: Self::object(0) });
    }

    /// Keeps the sends the close stopped from going again at the next open
    /// (their copy stays parked in the daemon).
    fn hold_back_sends(&mut self) {
        for run in self.task.media_jobs.sends.values_mut() {
            run.waiting = false;
        }
    }

    /// Whether every prepare begun was under operation `op`.
    fn begins_under(&self, op: &str) -> bool {
        self.calls("attachment.prepare.begin").iter().all(|b| {
            b.body["operation_id"].as_str().is_some_and(|o| o.starts_with(&format!("{op}:")))
        })
    }

    fn removed(&self) -> bool {
        matches!(self.state(0), Some(TransferState::Removed))
    }

    fn undecided(&self) -> bool {
        matches!(self.state(0), Some(TransferState::NotDeleted { undecided: true }))
    }

    fn notices(&self) -> Vec<String> {
        self.rx
            .try_iter()
            .filter_map(|d| match d.event {
                DomainEvent::EffectFailed(failure) => Some(failure.message),
                _ => None,
            })
            .collect()
    }

    fn end(self) {
        {
            let mut core = self.core.0.lock();
            core.parked.clear();
            core.paused.clear();
        }
        self.core.1.notify_all();
        self.fake.release_held_answer();
        self.fake.shutdown();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn gated(world: &World) -> super::Gated {
    world.task.gated("a").expect("open")
}

// Delete for everyone.

#[tokio::test]
async fn fenced_after_cancel_is_removed_without_delete() {
    let mut w = World::new("d01");
    w.parked_send(w.job(1, None)).await;
    w.confirm_delete();
    assert_eq!(w.state(0), Some(TransferState::Deleting));
    w.until("removed", World::removed).await;
    assert_eq!(w.calls("attachment.prepare.cancel").len(), 1);
    assert_eq!(w.calls("conversation.send").len(), 1, "no replay");
    assert!(w.calls("conversation.delete").is_empty());
    assert!(!w.media().join("outbox").join("op").exists(), "the entry is erased");
    assert_eq!(w.core().after_confirm, 0);
    w.end();
}

#[tokio::test]
async fn twin_that_delivers_between_read_and_cancel_is_deleted_by_id() {
    let mut w = World::new("d02");
    w.parked_send(w.job(1, None)).await;
    let key = w.prepares().join(",");
    w.core().before_cancel = Some(Box::new(move |core: &mut Core| core.finish_parked(&key)));
    w.confirm_delete();
    w.until("deleted", World::removed).await;
    let deletes = w.calls("conversation.delete");
    assert!(!deletes.is_empty());
    for delete in &deletes {
        assert_eq!(delete.body["message_id"], "m-1");
        assert_eq!(delete.body["scope"], "everyone");
        assert_eq!(delete.operation_id.as_deref(), Some("delete:op"));
    }
    assert_eq!(
        {
            let p = w.prepares();
            w.core().state(&p[0])
        },
        "cleaning",
        "decided after the cancel"
    );
    assert_eq!(w.core().after_confirm, 0);
    w.end();
}

#[tokio::test]
async fn twin_interrupted_mid_delivery_is_undecided() {
    let mut w = World::new("d03");
    w.parked_send(w.job(1, None)).await;
    let key = w.prepares().join(",");
    w.core().before_cancel = Some(Box::new(move |core: &mut Core| core.interrupt_parked(&key, 1)));
    w.confirm_delete();
    w.until("undecided", World::undecided).await;
    assert!(w.calls("conversation.delete").is_empty());
    assert_eq!(w.calls("conversation.send").len(), 2, "one replay, refused");
    assert_eq!(w.core().after_confirm, 0);
    w.end();
}

#[tokio::test]
async fn album_with_one_fenced_is_never_delivered() {
    let mut w = World::new("d04");
    w.parked_send(w.job(2, None)).await;
    let prepares = w.prepares();
    w.core().set(&prepares[1], "committed");
    w.confirm_delete();
    w.until("removed", World::removed).await;
    assert_eq!(w.core().state(&prepares[0]), "fenced");
    assert_eq!(w.core().state(&prepares[1]), "cleaning");
    assert_eq!(w.calls("conversation.send").len(), 1, "no replay");
    w.end();
}

#[tokio::test]
async fn all_committed_ends_undecided_in_a() {
    let mut w = World::new("d05");
    w.parked_send(w.job(1, None)).await;
    let prepares = w.prepares();
    w.core().set(&prepares[0], "committed");
    w.confirm_delete();
    w.until("undecided", World::undecided).await;
    assert!(w.calls("conversation.delete").is_empty());
    assert!(w.media().join("outbox").join("op").exists(), "the entry stays");
    w.end();
}

#[tokio::test]
async fn partial_delivery_uses_the_stored_id() {
    let mut w = World::new("d06");
    // The send went with some devices failed: it shows as not sent.
    w.core().modes.push_back(Mode::Answer(Reply::Ok(json!({ "message_id": "m-7",
        "delivery_state": "failed", "deliveries": [ { "error_code": "upload_rejected" } ] }))));
    w.task.media(Job::Send(Box::new(w.job(1, None))));
    w.until("not sent", |w| matches!(w.state(0), Some(TransferState::Failed { .. }))).await;
    let prepares = w.prepares();
    w.core().set(&prepares[0], "granted");
    // The only way to remove it is Delete for everyone.
    w.task.media(Job::RemoveLocally { object: World::object(0) });
    assert!(matches!(w.state(0), Some(TransferState::Failed { .. })), "no local discard");
    w.confirm_delete();
    w.until("deleted", World::removed).await;
    let deletes = w.calls("conversation.delete");
    assert_eq!(deletes.len(), 1);
    assert_eq!(deletes[0].body["message_id"], "m-7", "the id from the stored answer");
    w.end();
}

/// The delete procedure on its own, over the fake.
async fn resolve(w: &World, body: Option<Value>, message_id: Option<&str>) -> super::Outcome {
    let input = super::DeleteInput {
        operation: "op".to_owned(),
        body,
        prepares: w
            .prepares()
            .into_iter()
            .map(|id| super::Prepare { generation: w.core().rows[&id].1, id })
            .collect(),
        message_id: message_id.map(str::to_owned),
        waits: vec![Duration::from_millis(1); 3],
    };
    super::media_delete::resolve(&gated(w), &input).await
}

/// Begins `count` prepares through the client, finished.
async fn prepares(w: &World, count: usize) -> Value {
    let client = w.task.client.clone();
    let mut ids = Vec::new();
    for index in 0..count {
        let begun = client
            .call(&crate::bus::BusRequest::new(
                Some("a"),
                "attachment",
                "attachment.prepare.begin",
                json!({ "operation_id": format!("op:{index}"), "kind": "dm", "peer": "c-ana" }),
            ))
            .await
            .expect("begin");
        ids.push(json!({ "prepare_id": begun["prepare_id"] }));
        w.core().set(begun["prepare_id"].as_str().unwrap_or_default(), "accepted");
    }
    json!({ "conversation_id": "c-ana", "text": "hi", "prepares": ids })
}

/// Sends `body` once through the client (before any confirm).
async fn send_once(w: &World, body: &Value) -> Result<Value, crate::bus::BusError> {
    let request =
        crate::bus::BusRequest::new(Some("a"), "conversation", "conversation.send", body.clone())
            .with_operation_id("op:send".to_owned());
    w.task.client.call(&request).await
}

#[tokio::test]
async fn cancel_always_precedes_the_replay() {
    let w = World::new("d07");
    let body = prepares(&w, 2).await;
    send_once(&w, &body).await.expect("delivered");
    w.core().confirmed = true;
    let outcome = resolve(&w, Some(body), None).await;
    assert!(matches!(outcome, super::Outcome::Deleted { .. }));
    let order: Vec<String> = w
        .methods()
        .into_iter()
        .skip_while(|m| m != "attachment.prepare.status")
        .filter(|m| m != "attachment.prepare.status")
        .collect();
    assert_eq!(
        order,
        vec![
            "attachment.prepare.cancel",
            "attachment.prepare.cancel",
            "conversation.send",
            "conversation.delete",
            "attachment.revoke"
        ]
    );
    assert_eq!(w.core().after_confirm, 0);
    w.end();
}

#[tokio::test]
async fn no_client_call_delivers_after_the_delete() {
    use super::Outcome::{Deleted, NeverDelivered, Undecided};
    let states = [
        "accepting",
        "accepted",
        "reserved",
        "sealing",
        "bound",
        "uploading",
        "committed",
        "granted",
        "admitted",
        "cleaning",
        "fenced",
    ];
    for (n, state) in states.iter().enumerate() {
        for completed in [false, true] {
            // A completed record exists only once every prepare was granted.
            if completed && !matches!(*state, "granted" | "admitted" | "cleaning") {
                continue;
            }
            let w = World::new(&format!("d08-{n}-{completed}"));
            let body = prepares(&w, 1).await;
            let id = w.prepares()[0].clone();
            if completed {
                send_once(&w, &body).await.expect("delivered");
            }
            w.core().set(&id, state);
            w.core().confirmed = true;
            let outcome = resolve(&w, Some(body), None).await;
            let expected = match (*state, completed) {
                (_, true) => "deleted",
                ("committed" | "granted" | "admitted" | "cleaning", false) => "undecided",
                _ => "never",
            };
            let got = match outcome {
                Deleted { .. } => "deleted",
                NeverDelivered => "never",
                Undecided => "undecided",
                other => panic!("{state} {completed}: {other:?}"),
            };
            assert_eq!(got, expected, "{state}, completed {completed}");
            assert_eq!(w.core().after_confirm, 0, "{state}, completed {completed}");
            w.end();
        }
    }
}

#[tokio::test]
async fn cleaning_is_never_cancelled_again() {
    let mut w = World::new("d09");
    w.parked_send(w.job(1, None)).await;
    let prepares = w.prepares();
    w.core().set(&prepares[0], "cleaning");
    w.confirm_delete();
    w.until("undecided", World::undecided).await;
    assert!(w.calls("attachment.prepare.cancel").is_empty(), "a cleaning prepare is skipped");
    assert_eq!(w.core().state(&prepares[0]), "cleaning");
    w.end();
}

#[tokio::test]
async fn own_call_refused_cancelled_is_no_proof() {
    let mut w = World::new("d10");
    w.parked_send(w.job(1, None)).await;
    let prepares = w.prepares();
    w.core().set(&prepares[0], "committed");
    w.confirm_delete();
    w.until("undecided", World::undecided).await;
    assert!(!w.removed(), "the own call's cancelled proves nothing");
    w.end();
}

#[tokio::test]
async fn own_call_success_after_the_tap_deletes_by_id() {
    let mut w = World::new("d11");
    w.parked_send(w.job(1, None)).await;
    // The procedure's first read waits; meanwhile the own call answers.
    w.fake.hold_next_answer("attachment.prepare.status");
    w.confirm_delete();
    let key = w.prepares().join(",");
    w.wait(|w| w.fake.answer_held()).await;
    w.core().finish_parked(&key);
    w.wake();
    // The running procedure is never stopped beside its own calls: its
    // read goes on, and the delete by the id follows it.
    w.drain().await;
    w.fake.release_held_answer();
    w.until("deleted", World::removed).await;
    let deletes = w.calls("conversation.delete");
    assert_eq!(deletes.last().map(|d| d.body["message_id"].clone()), Some(json!("m-1")));
    let applied = w.core().applied.clone();
    let last_cancel = applied.iter().rposition(|m| m == "attachment.prepare.cancel");
    let first_delete = applied.iter().position(|m| m == "conversation.delete");
    assert!(last_cancel < first_delete, "no cancel after the delete: {applied:?}");
    assert!(w.calls("attachment.prepare.cancel").len() <= 1, "never cancelled twice");
    w.end();
}

#[tokio::test]
async fn unknown_cancel_result_keeps_deleting() {
    let mut w = World::new("d12");
    w.parked_send(w.job(1, None)).await;
    w.core()
        .cancel_answers
        .push_back(Reply::Error("Unavailable", "transport: shutdown draining".to_owned()));
    w.confirm_delete();
    w.until("the procedure stopped", |w| {
        w.task
            .media_jobs
            .sends
            .values()
            .any(|r| r.delete.as_ref().is_some_and(|d| d.task.is_none()))
    })
    .await;
    assert_eq!(w.state(0), Some(TransferState::Deleting));
    assert_eq!(w.calls("conversation.send").len(), 1, "no replay");
    assert!(w.calls("conversation.delete").is_empty());
    // The next open continues it.
    w.task.close_media();
    w.task.resume_media();
    w.until("removed", World::removed).await;
    w.end();
}

#[tokio::test]
async fn stale_generation_is_read_again_once() {
    let w = World::new("d13");
    let body = prepares(&w, 1).await;
    let id = w.prepares()[0].clone();
    w.core().set(&id, "uploading");
    w.core().stale.insert(id.clone(), 1);
    assert_eq!(resolve(&w, Some(body.clone()), None).await, super::Outcome::NeverDelivered);
    assert_eq!(w.calls("attachment.prepare.cancel").len(), 2);
    assert_eq!(w.calls("attachment.prepare.status").len(), 2, "read again once");
    let w2 = World::new("d13b");
    let body = prepares(&w2, 1).await;
    let id = w2.prepares()[0].clone();
    w2.core().set(&id, "uploading");
    w2.core().stale.insert(id, 2);
    assert_eq!(
        resolve(&w2, Some(body), None).await,
        super::Outcome::Stopped { message_id: None },
        "a second stale generation is unknown"
    );
    w.end();
    w2.end();
}

#[tokio::test]
async fn replay_carries_the_identical_body() {
    for group in [None, Some("g-team")] {
        let mut w = World::new(&format!("d14-{}", group.is_some()));
        w.parked_send(w.job(2, group)).await;
        let prepares = w.prepares();
        for p in &prepares {
            w.core().set(p, "committed");
        }
        w.confirm_delete();
        w.until("undecided", World::undecided).await;
        let sends = w.calls("conversation.send");
        assert_eq!(sends.len(), 2);
        assert_eq!(sends[0].operation_id, sends[1].operation_id);
        assert_eq!(
            serde_json::to_vec(&sends[0].body).ok(),
            serde_json::to_vec(&sends[1].body).ok(),
            "byte for byte"
        );
        assert_eq!(sends[1].body["text"], "CAPTION-MARKER-7");
        assert_eq!(sends[1].body.get("group_id").is_some(), group.is_some(), "absent stays absent");
        w.end();
    }
}

#[tokio::test]
async fn replay_after_restart_carries_the_identical_body() {
    // After a restart the desktop holds no body: it never replays (an
    // object built again could differ), and nothing is decided without it.
    let mut w = World::new("d14r");
    w.parked_send(w.job(1, None)).await;
    let id = w.prepares()[0].clone();
    w.core().set(&id, "committed");
    w.task.media(Job::Pause { object: World::object(0) });
    let sends = w.calls("conversation.send").len();
    let mut again = World::reopen(w, "d14r").await;
    again.until("settled", |w| !w.task.media_jobs.restored.is_empty()).await;
    assert_eq!(again.calls("conversation.send").len(), sends, "no replay without the body");
    again.end();
}

#[tokio::test]
async fn no_prepare_ids_is_undecided() {
    let w = World::new("d15");
    assert_eq!(resolve(&w, None, None).await, super::Outcome::Undecided);
    assert!(w.fake.seen().iter().all(|s| !s.method.starts_with("attachment.prepare")));
    w.end();
}

#[tokio::test]
async fn delete_retries_under_the_same_key() {
    let w = World::new("d16");
    let body = prepares(&w, 1).await;
    w.core().delete_answers.push_back(Reply::Error("Unavailable", "transport: closed".to_owned()));
    let first = resolve(&w, Some(body.clone()), Some("m-9")).await;
    assert_eq!(first, super::Outcome::Stopped { message_id: Some("m-9".to_owned()) });
    w.core()
        .delete_answers
        .push_back(Reply::Error("ValidationFailed", "target_deleted: already deleted".to_owned()));
    let second = resolve(&w, Some(body), Some("m-9")).await;
    assert!(matches!(second, super::Outcome::Deleted { .. }), "target_deleted counts as done");
    let keys: Vec<_> = w.calls("conversation.delete").into_iter().map(|d| d.operation_id).collect();
    assert_eq!(keys, vec![Some("delete:op".to_owned()), Some("delete:op".to_owned())]);
    assert!(w.calls("attachment.prepare.cancel").is_empty(), "no cancel after the delete");
    w.end();
}

#[tokio::test]
async fn retry_of_undecided_never_cancels_twice() {
    let mut w = World::new("d17");
    w.parked_send(w.job(1, None)).await;
    let id = w.prepares()[0].clone();
    w.core().set(&id, "committed");
    w.confirm_delete();
    w.until("undecided", World::undecided).await;
    let cancels = w.calls("attachment.prepare.cancel").len();
    let sends = w.calls("conversation.send").len();
    w.task.media(Job::RetryDelete { object: World::object(0) });
    assert_eq!(w.state(0), Some(TransferState::Deleting));
    w.until("undecided again", World::undecided).await;
    assert_eq!(w.calls("attachment.prepare.cancel").len(), cancels, "never cancelled twice");
    assert_eq!(w.calls("conversation.send").len(), sends + 1, "one more replay");
    assert_eq!(w.core().after_confirm, 0);
    w.end();
}

#[tokio::test]
async fn remove_from_this_device_is_local_only() {
    let mut w = World::new("d18");
    w.parked_send(w.job(1, None)).await;
    let id = w.prepares()[0].clone();
    w.core().set(&id, "committed");
    w.confirm_delete();
    w.until("undecided", World::undecided).await;
    let seen = w.fake.seen().len();
    w.task.media(Job::RemoveLocally { object: World::object(0) });
    assert!(w.removed());
    assert!(!w.media().join("outbox").join("op").exists());
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert_eq!(w.fake.seen().len(), seen, "no core call");
    w.end();
}

#[tokio::test]
async fn lock_during_delete_resumes_at_unlock() {
    let mut w = World::new("d19");
    w.parked_send(w.job(1, None)).await;
    w.fake.hold_next_answer("attachment.prepare.status");
    w.confirm_delete();
    w.wait(|w| w.fake.answer_held()).await;
    w.task.locked();
    let seen = w.fake.seen().len();
    w.fake.release_held_answer();
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert_eq!(w.fake.seen().len(), seen, "no call while locked");
    assert_eq!(w.state(0), Some(TransferState::Deleting));
    w.task.link = Link::Live;
    w.task.resume_media();
    w.until("removed", World::removed).await;
    w.end();
}

impl World {
    /// The desktop goes away and starts again on the same folder (the
    /// daemon keeps its state); the account opens.
    async fn reopen(old: World, tag: &str) -> World {
        let World { task, inbox, rx, fake, core, dir, path } = old;
        drop(task);
        drop(inbox);
        drop(rx);
        let (mut task, inbox, rx) = account_task(&path, &dir, Scope::Account(AccountId::new("a")));
        let _ = tag;
        task.resume_media();
        World { task, inbox, rx, fake, core, dir, path }
    }
}

#[tokio::test]
async fn restart_without_body_never_replays() {
    // Deleting, every prepare committed: cancelled to cleaning, nothing
    // decides it: the notice, Retry and Remove, no replay.
    let mut w = World::new("d20");
    w.parked_send(w.job(2, None)).await;
    let prepares = w.prepares();
    for p in &prepares {
        w.core().set(p, "committed");
    }
    w.fake.hold_next_answer("attachment.prepare.status");
    w.confirm_delete();
    let sends = w.calls("conversation.send").len();
    let mut w = World::reopen(w, "d20").await;
    w.fake.release_held_answer();
    w.until("settled", |w| !w.task.media_jobs.restored.is_empty()).await;
    let cancels: BTreeSet<String> = w
        .calls("attachment.prepare.cancel")
        .into_iter()
        .filter_map(|c| c.body["prepare_id"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(cancels.len(), 2, "one cancel per prepare");
    assert_eq!(w.calls("conversation.send").len(), sends, "no replay");
    assert!(w.notices().contains(&key::MEDIA_RESTART_UNDECIDED.to_owned()));
    assert_eq!(w.state(0), Some(TransferState::NotDeleted { undecided: true }), "listed in Files");
    // Retry settles again; Remove erases it locally.
    w.task.media(Job::RetryDelete { object: World::object(0) });
    w.until("settled again", |w| w.undecided()).await;
    w.task.media(Job::RemoveLocally { object: World::object(1) });
    assert!(w.removed());
    assert!(!w.media().join("outbox").join("op").exists());
    w.end();

    // Deleting, one prepare still uploading: fenced, erased, no notice.
    let mut w = World::new("d20b");
    w.parked_send(w.job(1, None)).await;
    w.fake.hold_next_answer("attachment.prepare.status");
    w.confirm_delete();
    let mut w = World::reopen(w, "d20b").await;
    w.fake.release_held_answer();
    w.until("erased", |w| !w.media().join("outbox").join("op").exists()).await;
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert!(w.notices().is_empty(), "never delivered: no notice");
    w.end();
}

#[tokio::test]
async fn a_paused_send_survives_a_restart_and_resumes_from_its_outbox() {
    // A paused upload left by a desktop that went away: its body is gone,
    // so it is not sent again; the cancel fences it, the entry is erased
    // and the user is told it was not sent.
    let mut w = World::new("restart");
    w.parked_send(w.job(1, None)).await;
    w.task.media(Job::Pause { object: World::object(0) });
    let sends = w.calls("conversation.send").len();
    let mut w = World::reopen(w, "restart").await;
    w.until("erased", |w| !w.media().join("outbox").join("op").exists()).await;
    w.until("the notice", |w| {
        w.task.media_jobs.settling.is_empty() && w.task.media_jobs.restored.is_empty()
    })
    .await;
    assert_eq!(w.calls("conversation.send").len(), sends, "no conversation.send");
    assert_eq!(
        {
            let p = w.prepares();
            w.core().state(&p[0])
        },
        "fenced"
    );
    let notices = w.notices();
    assert_eq!(notices, vec![key::MEDIA_RESTART_UNFINISHED.to_owned()]);
    w.end();
}

#[tokio::test]
async fn every_cancel_skips_cleaning() {
    // The user's cancel while still staging.
    let mut w = World::new("d21a");
    w.fake.hold_next_answer("attachment.prepare.finish");
    w.task.media(Job::Send(Box::new(w.job(1, None))));
    w.wait(|w| w.fake.answer_held()).await;
    let id = w.prepares()[0].clone();
    w.core().set(&id, "cleaning");
    w.task.media(Job::Cancel { object: World::object(0) });
    w.until("undecided", World::undecided).await;
    w.wait(|w| w.calls("attachment.prepare.status").len() == 1).await;
    assert!(w.calls("attachment.prepare.cancel").is_empty(), "the staging cancel reads first");
    w.end();
    // The restart cleanup.
    let mut w = World::new("d21b");
    w.parked_send(w.job(1, None)).await;
    let id = w.prepares()[0].clone();
    w.core().set(&id, "cleaning");
    w.task.media(Job::Pause { object: World::object(0) });
    let mut w = World::reopen(w, "d21b").await;
    w.until("settled", |w| !w.task.media_jobs.restored.is_empty()).await;
    assert!(w.calls("attachment.prepare.cancel").is_empty(), "the cleanup reads first");
    // Delete for everyone on the restored (stopped) entry.
    w.task.media(Job::Cancel { object: World::object(0) });
    w.until("settled again", World::undecided).await;
    assert!(w.calls("attachment.prepare.cancel").is_empty(), "the delete reads first");
    w.end();
    // The delete procedure and its Retry: `cleaning_is_never_cancelled_again`
    // and `retry_of_undecided_never_cancels_twice`.
}

#[tokio::test]
async fn not_sent_after_unknown_attempt_is_not_discarded_locally() {
    let mut w = World::new("d22");
    w.core().modes.push_back(Mode::Interrupt(1));
    w.task.media(Job::Send(Box::new(w.job(1, None))));
    w.until("waiting", |w| w.task.sends_waiting() == 1).await;
    {
        let mut core = w.core();
        core.devices = 3;
        core.limit = Some(2);
    }
    w.task.media_networking(true);
    w.until("not sent", |w| matches!(w.state(0), Some(TransferState::Failed { .. }))).await;
    w.task.media(Job::RemoveLocally { object: World::object(0) });
    assert!(matches!(w.state(0), Some(TransferState::Failed { .. })), "no local discard");
    w.confirm_delete();
    w.until("undecided", World::undecided).await;
    assert_eq!(
        {
            let p = w.prepares();
            w.core().state(&p[0])
        },
        "cleaning"
    );
    assert!(w.calls("conversation.delete").is_empty());
    assert_eq!(w.core().after_confirm, 0);
    w.end();
}

#[tokio::test]
async fn reconciliation_is_detected_only_by_reason_code() {
    let w = World::new("d23");
    let body = prepares(&w, 1).await;
    let id = w.prepares()[0].clone();
    w.core().set(&id, "committed");
    w.core().modes.push_back(Mode::FakeReconcile);
    assert_eq!(resolve(&w, Some(body), None).await, super::Outcome::Undecided);
    assert_eq!(w.calls("conversation.send").len(), 1, "a look-alike is not waited on");
    w.end();
    let w = World::new("d23b");
    let body = prepares(&w, 1).await;
    let id = w.prepares()[0].clone();
    w.core().set(&id, "committed");
    for _ in 0..4 {
        w.core().modes.push_back(Mode::Reconcile);
    }
    assert_eq!(resolve(&w, Some(body), None).await, super::Outcome::Undecided);
    assert_eq!(w.calls("conversation.send").len(), 4, "three waits, then undecided");
    w.end();
}

// The lock gate and pauses.

/// A paused snapshot of `prepare`.
fn paused_snapshot(prepare: &str) -> Value {
    json!({ "direction": "upload", "prepare_id": prepare, "phase": "paused",
        "generation": 1, "uploaded_bytes": 400, "total_bytes": 1_000 })
}

async fn settle_tasks() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn fresh_engine_makes_no_call_before_open() {
    let mut w = World::closed("l01");
    std::fs::create_dir_all(w.media().join("outbox").join("old")).expect("dir");
    w.task.media(Job::Send(Box::new(w.job(1, None))));
    w.task.transfer_changed(&paused_snapshot("p1"));
    settle_tasks().await;
    assert!(w.fake.seen().is_empty(), "no call of any kind before the account opens");
    assert_eq!(w.task.sends_waiting(), 1);
    w.task.resume_media();
    w.until("sent", |w| matches!(w.state(0), Some(TransferState::Complete))).await;
    w.end();
}

#[tokio::test]
async fn app_locked_event_closes_the_account() {
    for how in ["app_lock_changed", "locked", "lost"] {
        let mut w = World::new(&format!("l02-{how}"));
        w.parked_send(w.job(1, None)).await;
        let id = w.prepares()[0].clone();
        match how {
            "app_lock_changed" => w.task.app_lock_changed(None, &json!({ "state": "locked" })),
            "locked" => w.task.locked(),
            _ => w.task.lost(),
        }
        w.task.transfer_changed(&paused_snapshot(&id));
        settle_tasks().await;
        assert!(w.calls("attachment.transfer.resume").is_empty(), "{how}");
        w.end();
    }
}

#[tokio::test]
async fn result_of_a_call_in_flight_at_lock_is_not_acted_on() {
    let mut w = World::new("l03");
    w.parked_send(w.job(1, None)).await;
    let id = w.prepares()[0].clone();
    w.core().paused.insert(id);
    w.task.close_media();
    w.hold_back_sends();
    w.fake.hold_next_answer("attachment.transfer.list");
    w.task.resume_media();
    w.wait(|w| w.fake.answer_held()).await;
    // The account closes while the listing is in flight (the step is not
    // aborted: only the check after the await stops it).
    w.task.media_gate().close("a");
    w.fake.release_held_answer();
    while w.task.media_jobs.aux.iter().any(|t| !t.is_finished()) {
        tokio::task::yield_now().await;
    }
    while let Ok(Internal::Media(note)) = w.inbox.internal.try_recv() {
        w.task.on_media(note);
    }
    settle_tasks().await;
    assert!(w.calls("attachment.transfer.resume").is_empty());
    assert_eq!(w.calls("attachment.transfer.list").len(), 2, "no further listing");
    w.end();
}

#[tokio::test]
async fn refresh_with_a_stale_epoch_makes_no_call() {
    let mut w = World::new("l04");
    w.parked_send(w.job(1, None)).await;
    let id = w.prepares()[0].clone();
    let old = w.task.media_gate().epoch("a").expect("open");
    w.task.close_media();
    w.hold_back_sends();
    w.task.resume_media();
    let answer = json!({ "transfers": [ { "prepare_id": id, "paused": true,
        "total_bytes": 1_000, "unique_bytes": 400 } ] });
    let before = w.calls("attachment.transfer.resume").len();
    w.task.on_media(Note::Listed { epoch: old, answer });
    settle_tasks().await;
    assert_eq!(w.calls("attachment.transfer.resume").len(), before);
    w.end();
}

#[tokio::test]
async fn unlock_pass_stops_when_locked_midway() {
    let mut w = World::new("l05");
    w.core().modes.push_back(Mode::Drain);
    w.task.media(Job::Send(Box::new(w.job(1, None))));
    w.until("waiting", |w| w.task.sends_waiting() == 1).await;
    w.task.close_media();
    let seen = w.fake.seen().len();
    w.task.resume_media();
    // Locked before any step of the pass ran.
    w.task.media_gate().close("a");
    settle_tasks().await;
    assert_eq!(w.fake.seen().len(), seen, "no step of the pass called");
    w.end();
}

#[tokio::test]
async fn closing_one_account_keeps_anothers_pauses() {
    let gate = super::MediaGate::default();
    let a = gate.open("a", None);
    let b = gate.open("b", None);
    gate.close("b");
    assert!(gate.is_open("a", a), "a's steps go on");
    assert!(!gate.is_open("b", b));
}

#[tokio::test]
async fn unlock_pass_runs_once_per_open() {
    let mut w = World::new("l07");
    w.task.resume_media();
    w.task.resume_media();
    settle_tasks().await;
    w.wait(|w| !w.calls("attachment.transfer.list").is_empty()).await;
    assert_eq!(w.calls("attachment.transfer.list").len(), 1);
    w.task.close_media();
    w.task.resume_media();
    w.wait(|w| w.calls("attachment.transfer.list").len() == 2).await;
    assert_eq!(w.calls("attachment.transfer.list").len(), 2, "one more per open");
    w.end();
}

#[tokio::test]
async fn removal_cancels_imports_and_prepares_then_nothing_is_recreated() {
    let mut w = World::new("l08");
    w.core().download = b"downloaded plaintext".to_vec();
    // An upload with a prepare in the outbox.
    w.parked_send(w.job(1, None)).await;
    // A download whose read waits.
    w.fake.hold_next_answer("attachment.import.read");
    let object = ObjectId::new("m-in#0");
    w.task.media(Job::Import(crate::plan::media::ImportJob {
        object: object.clone(),
        target: crate::plan::media::ImportTarget::Direct { message_id: "m-in".to_owned() },
        index: 0,
        expires_at: None,
        save_to: None,
    }));
    w.wait(|w| w.fake.answer_held()).await;
    // The daemon scope removes the account.
    let (mut daemon, mut daemon_inbox, _daemon_rx) = account_task(&w.path, &w.dir, Scope::Daemon);
    daemon.effect(ramflux_desktop_core::Effect::Call {
        method: ramflux_desktop_core::methods::ACCOUNT_REMOVE_LOCAL.to_owned(),
        body: json!({ "account_id": "a" }),
    });
    loop {
        let note = tokio::time::timeout(Duration::from_secs(10), daemon_inbox.internal.recv())
            .await
            .expect("erased in time")
            .expect("open");
        if let Internal::Media(note) = note {
            let erased = matches!(note, Note::Erased { .. });
            daemon.on_media(note);
            if erased {
                break;
            }
        }
    }
    assert!(!w.media().exists(), "the folder is gone before the removal goes");
    for _ in 0..1_000 {
        if w.methods().iter().any(|m| m == "account.remove_local") {
            break;
        }
        let _ = tokio::time::timeout(Duration::from_millis(10), daemon_inbox.internal.recv()).await;
    }
    let methods = w.methods();
    let at = |m: &str| methods.iter().position(|x| x == m);
    let removal = at("account.remove_local").expect("the removal is sent");
    assert!(
        at("attachment.import.cancel").is_some_and(|i| i < removal),
        "download cancelled first"
    );
    assert!(
        at("attachment.prepare.cancel").is_some_and(|i| i < removal),
        "prepare cancelled first"
    );
    // The download's read lands afterwards: nothing is written.
    w.fake.release_held_answer();
    // The account's media is being erased: the download's end is not even
    // applied (its task stops at the gate).
    w.wait(|w| w.task.media_jobs.imports.get(&object).is_none_or(|run| run.task.is_finished()))
        .await;
    assert!(!w.media().exists(), "nothing recreated under the folder");
    super::media_gate::end_erasure(&w.media());
    w.end();
}

#[tokio::test]
async fn a_second_scope_on_the_same_account_keeps_its_media_shut() {
    let mut w = World::new("l10");
    // A live send of the first scope, with its entry in the outbox.
    w.parked_send(w.job(1, None)).await;
    let entry = w.media().join("outbox").join("op");
    assert!(entry.exists());
    let seen = w.fake.seen().len();
    // A second scope (another window) opens the same account.
    let (mut b, mut b_inbox, b_rx) =
        account_task(&w.path, &w.dir, Scope::Account(AccountId::new("a")));
    b.resume_media();
    b.resume_media();
    for _ in 0..20 {
        if let Ok(Some(Internal::Media(note))) =
            tokio::time::timeout(Duration::from_millis(10), b_inbox.internal.recv()).await
        {
            b.on_media(note);
        }
    }
    assert_eq!(b.media_gate().epoch("a"), None, "the second scope's gate stays shut");
    assert_eq!(w.fake.seen().len(), seen, "no core call from the second scope");
    assert!(entry.exists(), "no start-up cleanup of the first scope's outbox");
    let notices: Vec<String> = b_rx
        .try_iter()
        .filter_map(|d| match d.event {
            DomainEvent::EffectFailed(failure) => Some(failure.message),
            _ => None,
        })
        .collect();
    assert_eq!(notices, vec![key::MEDIA_OPEN_ELSEWHERE.to_owned()], "one notice");
    // The first scope locks: the lock is released and the second takes it.
    w.task.close_media();
    b.resume_media();
    assert!(b.media_gate().epoch("a").is_some(), "the lock was released on lock");
    b.close_media();
    // The first scope takes it again; the account's removal releases it.
    w.task.resume_media();
    assert!(w.task.media_gate().epoch("a").is_some());
    b.resume_media();
    assert_eq!(b.media_gate().epoch("a"), None);
    let (mut daemon, _daemon_inbox, _daemon_rx) = account_task(&w.path, &w.dir, Scope::Daemon);
    daemon.removal_ended("a", true);
    b.resume_media();
    assert!(b.media_gate().epoch("a").is_some(), "the lock was released on removal");
    b.close_media();
    super::media_gate::reopened(&w.media());
    drop(b);
    w.end();
}

#[tokio::test]
async fn a_removal_without_the_media_lock_is_refused_and_touches_nothing() {
    // The account is not open in this process; another process holds the
    // lock on its media folder and is writing into it.
    let w = World::closed("l11");
    let folder = w.media();
    let entry = folder.join("outbox").join("op");
    std::fs::create_dir_all(&entry).expect("entry");
    std::fs::write(entry.join("entry.json"), b"{}").expect("entry file");
    std::fs::write(entry.join("clean.bin"), b"cleaned copy").expect("clean file");
    let other = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(folder.join(".media.lock"))
        .expect("lock file");
    other.try_lock().expect("the other process holds the lock");
    // This process's daemon scope removes the account.
    let (mut daemon, mut daemon_inbox, daemon_rx) = account_task(&w.path, &w.dir, Scope::Daemon);
    daemon.effect(ramflux_desktop_core::Effect::Call {
        method: ramflux_desktop_core::methods::ACCOUNT_REMOVE_LOCAL.to_owned(),
        body: json!({ "account_id": "a" }),
    });
    for _ in 0..20 {
        if let Ok(Some(Internal::Media(note))) =
            tokio::time::timeout(Duration::from_millis(10), daemon_inbox.internal.recv()).await
        {
            daemon.on_media(note);
        }
    }
    let methods = w.methods();
    assert!(!methods.iter().any(|m| m.starts_with("attachment.")), "no media call: {methods:?}");
    assert!(!methods.iter().any(|m| m == "account.remove_local"), "the removal is not sent");
    assert!(entry.join("entry.json").exists(), "the entry is untouched");
    assert_eq!(std::fs::read(entry.join("clean.bin")).expect("clean file"), b"cleaned copy");
    assert!(folder.join(".media.lock").exists(), "the lock file is untouched");
    let refusals: Vec<(String, String)> = daemon_rx
        .try_iter()
        .filter_map(|d| match d.event {
            DomainEvent::EffectFailed(failure) => Some((failure.method, failure.message)),
            _ => None,
        })
        .collect();
    assert_eq!(
        refusals,
        vec![(
            ramflux_desktop_core::methods::ACCOUNT_REMOVE_LOCAL.to_owned(),
            key::MEDIA_OPEN_ELSEWHERE.to_owned()
        )],
        "refused with the open-elsewhere reason"
    );
    drop(other);
    w.end();
}

#[tokio::test]
async fn scope_end_aborts_media_tasks() {
    let mut w = World::new("l09");
    w.parked_send(w.job(1, None)).await;
    let id = w.prepares()[0].clone();
    let World { task, inbox, rx, fake, core, dir, path: _ } = w;
    let mut task = task;
    // A pause the user did not make arrives as the scope ends.
    task.close_media();
    task.transfer_changed(&paused_snapshot(&id));
    drop(task);
    drop(inbox);
    drop(rx);
    let seen = fake.seen().len();
    {
        let mut c = core.0.lock();
        let key = c.parked.keys().next().cloned().unwrap_or_default();
        c.finish_parked(&key);
    }
    core.1.notify_all();
    settle_tasks().await;
    assert_eq!(fake.seen().len(), seen, "no further call for the account");
    assert!(fake.seen().iter().all(|s| s.method != "attachment.transfer.resume"));
    fake.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn user_pause_is_never_resumed_automatically() {
    let mut w = World::new("l10");
    w.parked_send(w.job(1, None)).await;
    let id = w.prepares()[0].clone();
    w.task.media(Job::Pause { object: World::object(0) });
    w.wait(|w| {
        let p = w.prepares();
        w.core().paused.contains(&p[0])
    })
    .await;
    w.task.locked();
    w.task.link = Link::Live;
    w.task.resume_media();
    // The open pass's listing names the paused upload; it is applied.
    w.wait(|w| !w.calls("attachment.transfer.list").is_empty()).await;
    w.drain().await;
    w.task.transfer_changed(&paused_snapshot(&id));
    w.drain().await;
    assert!(w.calls("attachment.transfer.resume").is_empty());
    assert!(matches!(w.state(0), Some(TransferState::Paused { .. })));
    w.end();
}

#[tokio::test]
async fn system_pause_is_resumed_on_the_snapshot() {
    for refused in [false, true] {
        let mut w = World::new(&format!("l11-{refused}"));
        w.core().refuse_resume = refused;
        w.parked_send(w.job(2, None)).await;
        let prepares = w.prepares();
        w.task.transfer_changed(&paused_snapshot(&prepares[0]));
        assert!(
            matches!(w.state(0), Some(TransferState::Transferring { .. })),
            "a pause the user did not make is not shown"
        );
        w.wait(|w| w.calls("attachment.transfer.resume").len() == 2).await;
        let resumed: Vec<_> = w
            .calls("attachment.transfer.resume")
            .into_iter()
            .map(|c| c.body["prepare_id"].clone())
            .collect();
        assert_eq!(resumed, vec![json!(prepares[0]), json!(prepares[1])]);
        let key = prepares.join(",");
        w.core().finish_parked(&key);
        w.wake();
        w.until("sent", |w| matches!(w.state(0), Some(TransferState::Complete))).await;
        assert!(w.notices().is_empty(), "a refused automatic resume shows nothing");
        w.end();
    }
}

#[tokio::test]
async fn drained_replay_starts_paused_and_is_resumed() {
    for refused in [false, true] {
        let mut w = World::new(&format!("l12-{refused}"));
        w.core().refuse_resume = refused;
        w.core().modes.push_back(Mode::Drain);
        w.task.media(Job::Send(Box::new(w.job(1, None))));
        w.until("waiting", |w| w.task.sends_waiting() == 1).await;
        assert!(!matches!(w.state(0), Some(TransferState::Failed { .. })), "waiting, not failed");
        // Unlock: the same operation goes again and starts paused.
        w.task.close_media();
        w.task.resume_media();
        w.wait(|w| !w.core().paused.is_empty()).await;
        let id = w.prepares()[0].clone();
        w.task.transfer_changed(&paused_snapshot(&id));
        w.until("sent", |w| matches!(w.state(0), Some(TransferState::Complete))).await;
        let sends = w.calls("conversation.send");
        assert_eq!(sends.len(), 2);
        assert_eq!(sends[0].operation_id, sends[1].operation_id);
        w.end();
    }
}

#[tokio::test]
async fn live_twin_wait_is_capped_and_steps_aside() {
    let total: Duration = Timing::default().reconcile.iter().sum();
    assert_eq!(total, Duration::from_secs(300), "at most five minutes in all");
    let mut w = World::new("l13");
    for _ in 0..20 {
        w.core().modes.push_back(Mode::Reconcile);
    }
    w.task.media(Job::Send(Box::new(w.job(1, None))));
    w.until("not sent", |w| matches!(w.state(0), Some(TransferState::Failed { .. }))).await;
    assert_eq!(w.calls("conversation.send").len(), 10, "nine waits, then not sent");
    assert_eq!(
        w.state(0),
        Some(TransferState::Failed { reason: key::MEDIA_SEND_FAILED.to_owned() })
    );
    assert!(!w.calls("attachment.transfer.resume").is_empty(), "the copy's prepares resumed");
    w.end();
}

#[tokio::test]
async fn resume_in_flight_then_user_pause_is_paused_again() {
    let mut w = World::new("l14");
    w.parked_send(w.job(1, None)).await;
    let id = w.prepares()[0].clone();
    w.fake.hold_next_answer("attachment.transfer.resume");
    w.task.transfer_changed(&paused_snapshot(&id));
    w.wait(|w| w.fake.answer_held()).await;
    w.task.media(Job::Pause { object: World::object(0) });
    w.fake.release_held_answer();
    w.wait(|w| w.calls("attachment.transfer.pause").len() == 2).await;
    let methods = w.methods();
    assert_eq!(methods.iter().filter(|m| *m == "attachment.transfer.pause").count(), 2);
    assert_eq!(methods.last().map(String::as_str), Some("attachment.transfer.pause"));
    w.end();
}

#[tokio::test]
async fn drain_answer_is_waiting_not_not_sent() {
    for (code, message) in [
        ("Unavailable", "transport: shutdown draining"),
        ("app_locked", "the app lock holds the account closed"),
        ("ValidationFailed", "account not open"),
    ] {
        let mut w = World::new(&format!("l15-{code}"));
        w.core().modes.push_back(Mode::Answer(Reply::Error(code, message.to_owned())));
        w.task.media(Job::Send(Box::new(w.job(1, None))));
        w.until("waiting", |w| w.task.sends_waiting() == 1).await;
        assert!(!matches!(w.state(0), Some(TransferState::Failed { .. })), "{code}");
        w.task.close_media();
        w.task.resume_media();
        w.until("sent", |w| matches!(w.state(0), Some(TransferState::Complete))).await;
        let sends = w.calls("conversation.send");
        assert_eq!(sends[0].operation_id, sends[1].operation_id, "{code}: the same operation");
        w.end();
    }
}

// Refusal text.

fn authority() -> Reply {
    Reply::Error("ValidationFailed", "authority_unavailable: no gateway".to_owned())
}

#[tokio::test]
async fn authority_unavailable_waits_and_retries_once_then_says_to_exchange_cards() {
    let mut w = World::new("r3a");
    w.task.networking_event(&json!({"account_id":"a","state":"live","session":{"state":"live"}}));
    w.core().modes.push_back(Mode::Answer(authority()));
    w.core().modes.push_back(Mode::Answer(authority()));
    w.task.media(Job::Send(Box::new(w.job(1, None))));
    w.until("refused twice", |w| matches!(w.state(0), Some(TransferState::Failed { .. }))).await;
    assert_eq!(w.state(0), Some(TransferState::Failed { reason: key::MEDIA_NO_HOME.to_owned() }));
    assert_eq!(w.calls("conversation.send").len(), 2, "one automatic retry");
    w.end();
    // Not connected: the second refusal waits again.
    let mut w = World::new("r3b");
    w.core().modes.push_back(Mode::Answer(authority()));
    w.task.media(Job::Send(Box::new(w.job(1, None))));
    w.until("waiting", |w| {
        w.task.media_jobs.sends.values().any(|r| r.authority == super::Authority::Waiting)
    })
    .await;
    assert!(
        matches!(w.state(0), Some(TransferState::Transferring { .. })),
        "waiting, no card hint"
    );
    w.task.networking_event(&json!({"account_id":"a","state":"live","session":{"state":"live"}}));
    w.until("sent", |w| matches!(w.state(0), Some(TransferState::Complete))).await;
    w.end();
}

#[tokio::test]
async fn an_unknown_refusal_never_shows_the_daemon_text() {
    let mut w = World::new("r3c");
    w.core().modes.push_back(Mode::Answer(Reply::Error("Weird", "raw daemon words".to_owned())));
    w.task.media(Job::Send(Box::new(w.job(1, None))));
    w.until("not sent", |w| matches!(w.state(0), Some(TransferState::Failed { .. }))).await;
    assert_eq!(
        w.state(0),
        Some(TransferState::Failed { reason: key::MEDIA_SEND_FAILED.to_owned() })
    );
    w.end();
}

// Storage.

#[tokio::test]
async fn a_paused_send_keeps_no_caption_or_conversation_on_disk() {
    let mut w = World::new("r7");
    w.parked_send(w.job(2, Some("GROUP-MARKER-7"))).await;
    w.task.media(Job::Pause { object: World::object(0) });
    let mut bytes = Vec::new();
    let mut stack = vec![w.media()];
    while let Some(path) = stack.pop() {
        if path.is_dir() {
            for entry in std::fs::read_dir(&path).expect("dir").flatten() {
                stack.push(entry.path());
            }
        } else {
            bytes.extend(std::fs::read(&path).expect("read"));
        }
    }
    // (A file sent as a file keeps the path of the user's own file, to be
    // prepared again; pictures keep none: see the outbox tests.)
    assert!(!bytes.is_empty(), "the entry is on disk");
    for marker in ["CAPTION-MARKER-7", "c-ana", "GROUP-MARKER-7"] {
        assert!(!bytes.windows(marker.len()).any(|w| w == marker.as_bytes()), "{marker} on disk");
    }
    w.end();
}

#[tokio::test]
async fn a_download_pauses_and_resumes_behind_the_download_pause() {
    let mut w = World::new("p13");
    w.core().download = b"bytes".to_vec();
    w.fake.hold_next_answer("attachment.import.read");
    let object = ObjectId::new("m-in#0");
    w.task.media(Job::Import(crate::plan::media::ImportJob {
        object: object.clone(),
        target: crate::plan::media::ImportTarget::Direct { message_id: "m-in".to_owned() },
        index: 0,
        expires_at: None,
        save_to: None,
    }));
    w.wait(|w| w.fake.answer_held()).await;
    w.task.media(Job::Pause { object: object.clone() });
    w.task.media(Job::Resume { object: object.clone() });
    w.wait(|w| w.calls("attachment.transfer.resume").len() == 1).await;
    let pause = w.calls("attachment.transfer.pause");
    assert_eq!(pause.len(), 1);
    assert_eq!(pause[0].body, json!({ "import_id": "imp-1", "generation": 1 }));
    assert_eq!(w.calls("attachment.transfer.resume")[0].body["import_id"], "imp-1");
    w.fake.release_held_answer();
    w.until("downloaded", |w| !w.task.media_jobs.imports.contains_key(&object)).await;
    w.end();
}

// New keys, Cancel, sealing and the stopped row.

fn stopped(w: &World) -> bool {
    matches!(w.state(0), Some(TransferState::SendStopped))
}

/// Starts a send whose message send answers `reply` after `before` ran on
/// the fake (with the send's prepares).
async fn refused_send(w: &mut World, reply: Reply, before: impl FnOnce(&mut Core, &[String])) {
    w.fake.hold_next_answer("conversation.send");
    w.core().modes.push_back(Mode::Answer(reply));
    w.task.media(Job::Send(Box::new(w.job(1, None))));
    w.wait(|w| w.fake.answer_held()).await;
    let prepares = w.prepares();
    before(&mut w.core(), &prepares);
    w.fake.release_held_answer();
}

fn refusal(code: &str) -> Reply {
    Reply::Error("ValidationFailed", format!("{code}: refused"))
}

#[tokio::test]
async fn cancel_of_a_sealed_queued_entry_runs_the_full_procedure() {
    // A prepare is recorded (the entry lists it); the message send is not
    // issued yet. Cancel is Delete for everyone, never a local cancel.
    let mut w = World::new("d24");
    w.fake.hold_next_answer("attachment.prepare.finish");
    w.task.media(Job::Send(Box::new(w.job(1, None))));
    w.wait(|w| w.fake.answer_held()).await;
    w.confirm_delete();
    assert_eq!(w.state(0), Some(TransferState::Deleting), "never Cancelled");
    w.fake.release_held_answer();
    w.until("removed", World::removed).await;
    let calls =
        w.calls("attachment.prepare.status").len() + w.calls("attachment.prepare.cancel").len();
    assert!(calls > 0, "the procedure reached the daemon");
    assert!(w.calls("conversation.send").is_empty(), "the message send never went");
    assert_eq!(w.core().after_confirm, 0);
    w.end();
}

#[tokio::test]
async fn replay_preparing_offers_only_delete_for_everyone() {
    let mut w = World::new("d25");
    w.core().modes.push_back(Mode::Answer(Reply::Error("Weird", "raw".to_owned())));
    w.task.media(Job::Send(Box::new(w.job(1, None))));
    w.until("not sent", |w| matches!(w.state(0), Some(TransferState::Failed { .. }))).await;
    // Retry runs the same key; the row never shows "Preparing" (whose
    // cancel would be local) again.
    w.core().modes.push_back(Mode::Park);
    let job = w.job(1, None);
    w.task.media(Job::Send(Box::new(job)));
    assert!(matches!(w.state(0), Some(TransferState::Transferring { .. })), "{:?}", w.state(0));
    w.wait(|w| w.core().parked.values().any(Option::is_none)).await;
    w.confirm_delete();
    w.until("ended by the table", |w| w.removed() || w.undecided()).await;
    w.end();
}

#[tokio::test]
async fn send_again_after_a_possibly_issued_attempt_keeps_the_old_key() {
    let mut w = World::new("d26");
    refused_send(&mut w, refusal("cancelled"), |core, prepares| {
        for p in prepares {
            core.set(p, "admitted");
        }
        let key = prepares.join(",");
        core.deliver(&key, 2, false);
    })
    .await;
    w.until("stopped", stopped).await;
    assert!(w.begins_under("op"), "never prepared again under a new key");
    let sends = w.calls("conversation.send");
    assert!(sends.iter().all(|s| s.operation_id.as_deref() == Some("op:send")), "the old key only");
    assert_eq!(w.core().ids.len(), 1, "one delivered operation");
    assert!(w.media().join("outbox").join("op").exists(), "the old entry stays");
    w.end();
}

#[tokio::test]
async fn send_again_with_a_fenced_proof_mints_a_new_key() {
    let mut w = World::new("d27");
    refused_send(&mut w, refusal("cancelled"), |core, prepares| {
        for p in prepares {
            core.set(p, "uploading");
        }
    })
    .await;
    w.until("sent under a new key", |w| matches!(w.state(0), Some(TransferState::Complete))).await;
    let sends = w.calls("conversation.send");
    assert_eq!(sends.len(), 2);
    assert_ne!(sends[0].operation_id, sends[1].operation_id, "a new key after the proof");
    assert_eq!(w.core().ids.len(), 1, "one delivery, under the new key");
    let first = w.prepares()[0].clone();
    assert_eq!(w.core().state(&first), "fenced");
    w.end();
}

#[tokio::test]
async fn expired_on_a_granted_row_does_not_reprepare() {
    let mut w = World::new("d28");
    w.core().modes.push_back(Mode::Interrupt(1));
    w.task.media(Job::Send(Box::new(w.job(1, None))));
    w.until("waiting", |w| w.task.sends_waiting() == 1).await;
    w.core().modes.push_back(Mode::Answer(refusal("expired")));
    w.task.media_networking(true);
    w.until("stopped", stopped).await;
    assert!(w.begins_under("op"), "no new prepare");
    let ops: BTreeSet<_> =
        w.calls("conversation.send").into_iter().filter_map(|s| s.operation_id).collect();
    assert_eq!(ops.len(), 1, "one operation only");
    w.end();
}

#[tokio::test]
async fn expired_from_draw_still_reprepares() {
    let mut w = World::new("d29");
    refused_send(&mut w, refusal("expired"), |core, prepares| {
        for p in prepares {
            core.set(p, "fenced");
        }
    })
    .await;
    w.until("sent", |w| matches!(w.state(0), Some(TransferState::Complete))).await;
    assert!(w.calls("attachment.prepare.cancel").is_empty(), "a fenced prepare is not cancelled");
    assert_eq!(w.core().ids.len(), 1, "sent once");
    w.end();
}

#[tokio::test]
async fn every_reprepare_trigger_runs_k() {
    for code in ["expired", "cancelled"] {
        for state in ["committed", "uploading"] {
            let mut w = World::new(&format!("d30-{code}-{state}"));
            refused_send(&mut w, refusal(code), |core, prepares| {
                for p in prepares {
                    core.set(p, state);
                }
            })
            .await;
            if state == "committed" {
                w.until("stopped", stopped).await;
                assert!(w.begins_under("op"), "{code}: no new key");
            } else {
                w.until("sent", |w| matches!(w.state(0), Some(TransferState::Complete))).await;
                assert!(!w.begins_under("op"), "{code}: a new key");
            }
            w.end();
        }
    }
}

#[tokio::test]
async fn unknown_cancel_result_never_mints_a_key() {
    let mut w = World::new("d31");
    w.core()
        .cancel_answers
        .push_back(Reply::Error("Unavailable", "transport: shutdown draining".to_owned()));
    refused_send(&mut w, refusal("expired"), |core, prepares| {
        for p in prepares {
            core.set(p, "uploading");
        }
    })
    .await;
    w.wait(|w| !w.calls("attachment.prepare.cancel").is_empty()).await;
    w.drain().await;
    assert!(w.begins_under("op"), "no new key");
    assert!(!stopped(&w), "no row change");
    // The next open decides again.
    w.task.close_media();
    w.task.resume_media();
    w.until("sent under a new key", |w| matches!(w.state(0), Some(TransferState::Complete))).await;
    w.end();
}

#[tokio::test]
async fn stopped_row_offers_delete_and_remove_but_no_retry() {
    let mut w = World::new("d32");
    refused_send(&mut w, refusal("expired"), |core, prepares| {
        for p in prepares {
            core.set(p, "committed");
        }
    })
    .await;
    w.until("stopped", stopped).await;
    // Retry is no way out: the send never goes again by itself.
    w.task.media(Job::Send(Box::new(w.job(1, None))));
    assert!(stopped(&w));
    let cancels = w.calls("attachment.prepare.cancel").len();
    w.confirm_delete();
    w.until("undecided", World::undecided).await;
    assert_eq!(w.calls("attachment.prepare.cancel").len(), cancels, "cleaning is skipped");
    w.end();
}

#[tokio::test]
async fn stopped_versus_undecided_row() {
    for deleting in [false, true] {
        let mut w = World::new(&format!("d33-{deleting}"));
        w.parked_send(w.job(1, None)).await;
        let id = w.prepares()[0].clone();
        w.core().set(&id, "committed");
        if deleting {
            w.fake.hold_next_answer("attachment.prepare.status");
            w.confirm_delete();
        } else {
            w.task.media(Job::Pause { object: World::object(0) });
        }
        let mut w = World::reopen(w, "d33").await;
        if deleting {
            w.fake.release_held_answer();
        }
        w.until("settled", |w| !w.task.media_jobs.restored.is_empty()).await;
        let notices = w.notices();
        if deleting {
            assert_eq!(w.state(0), Some(TransferState::NotDeleted { undecided: true }));
            assert_eq!(notices, vec![key::MEDIA_RESTART_UNDECIDED.to_owned()]);
        } else {
            assert_eq!(w.state(0), Some(TransferState::SendStopped));
            assert_eq!(notices, vec![key::MEDIA_RESTART_STOPPED.to_owned()]);
            // Delete for everyone on it can only end undecided (no body).
            w.task.media(Job::Cancel { object: World::object(0) });
            w.until("undecided", World::undecided).await;
        }
        w.end();
    }
}

#[tokio::test]
async fn remove_on_a_known_id_row_is_scope_local_and_gated() {
    for closed in [false, true] {
        let mut w = World::new(&format!("d34-{closed}"));
        w.core().modes.push_back(Mode::Answer(Reply::Ok(json!({ "message_id": "m-5",
            "delivery_state": "failed", "deliveries": [] }))));
        w.task.media(Job::Send(Box::new(w.job(1, None))));
        w.until("not sent", |w| matches!(w.state(0), Some(TransferState::Failed { .. }))).await;
        let id = w.prepares()[0].clone();
        w.core().set(&id, "granted");
        w.core().delete_answers.push_back(Reply::Error("ValidationFailed", "forbidden".to_owned()));
        w.confirm_delete();
        w.until("not deleted", |w| {
            matches!(w.state(0), Some(TransferState::NotDeleted { undecided: false }))
        })
        .await;
        if closed {
            w.task.close_media();
        }
        w.task.media(Job::RemoveLocally { object: World::object(0) });
        assert!(w.removed());
        assert!(!w.media().join("outbox").join("op").exists(), "the entry is erased");
        let local = |w: &World| {
            w.calls("conversation.delete")
                .into_iter()
                .filter(|d| d.body["scope"] == "local")
                .collect::<Vec<_>>()
        };
        w.drain().await;
        if closed {
            assert!(local(&w).is_empty(), "nothing sent while closed");
            w.task.resume_media();
        }
        w.wait(|w| !local(w).is_empty()).await;
        let local = local(&w);
        assert_eq!(local.len(), 1);
        assert_eq!(local[0].operation_id.as_deref(), Some("remove:op"));
        assert_eq!(local[0].body["message_id"], "m-5");
        w.end();
    }
}

#[tokio::test]
async fn purge_cancels_with_stored_generations() {
    let w = World::closed("d35");
    let job = w.job(2, None);
    {
        let mut core = w.core();
        core.rows.insert("p1".to_owned(), ("uploading".to_owned(), 1));
        core.rows.insert("p2".to_owned(), ("uploading".to_owned(), 2));
    }
    let prepares = [
        Some(super::Prepare { id: "p1".to_owned(), generation: 1 }),
        Some(super::Prepare { id: "p2".to_owned(), generation: 1 }),
    ];
    let dir = super::outbox::folder(&w.media(), "op");
    super::outbox::save(&dir, &super::outbox::Entry::of(&job, &prepares)).expect("entry");
    let (mut daemon, mut inbox, _rx) = account_task(&w.path, &w.dir, Scope::Daemon);
    daemon.effect(ramflux_desktop_core::Effect::Call {
        method: ramflux_desktop_core::methods::ACCOUNT_REMOVE_LOCAL.to_owned(),
        body: json!({ "account_id": "a" }),
    });
    loop {
        let note = tokio::time::timeout(Duration::from_secs(10), inbox.internal.recv())
            .await
            .expect("erased in time")
            .expect("open");
        if let Internal::Media(note) = note {
            let erased = matches!(note, Note::Erased { .. });
            daemon.on_media(note);
            if erased {
                break;
            }
        }
    }
    assert!(w.calls("attachment.prepare.status").is_empty(), "the purge reads no status");
    let cancels: Vec<(Value, Value)> = w
        .calls("attachment.prepare.cancel")
        .into_iter()
        .map(|c| (c.body["prepare_id"].clone(), c.body["generation"].clone()))
        .collect();
    assert_eq!(cancels, vec![(json!("p1"), json!(1)), (json!("p2"), json!(1))], "stored, no retry");
    assert!(!w.media().exists());
    super::media_gate::end_erasure(&w.media());
    w.end();
}

#[tokio::test]
async fn app_lock_seals_every_open_account() {
    let mut w = World::new("l17");
    let (mut b, _b_inbox, _b_rx) = w.second();
    w.parked_send(w.job(1, None)).await;
    let id = w.prepares()[0].clone();
    // The app lock event reaches every connection: each account seals.
    w.task.app_lock_changed(None, &json!({ "state": "locked" }));
    b.app_lock_changed(None, &json!({ "state": "locked" }));
    assert!(w.task.media_gate().epoch("a").is_none() && b.media_gate().epoch("b").is_none());
    let touched = super::outbox::tests::touches(&w.media());
    let seen = w.fake.seen().len();
    w.task.transfer_changed(&paused_snapshot(&id));
    w.drain().await;
    // (The app lock itself is read again; no media call goes.)
    let after: Vec<String> = w.fake.seen()[seen..]
        .iter()
        .map(|s| s.method.clone())
        .filter(|m| m.starts_with("attachment.") || m.starts_with("conversation."))
        .collect();
    assert!(after.is_empty(), "no media call for either account while locked: {after:?}");
    assert_eq!(super::outbox::tests::touches(&w.media()), touched, "nothing loaded or written");
    // Unlocking B opens B only.
    b.resume_media();
    assert!(b.media_gate().epoch("b").is_some() && w.task.media_gate().epoch("a").is_none());
    drop(b);
    w.end();
}

#[tokio::test]
async fn account_lock_seals_only_that_account() {
    let mut w = World::new("l18");
    let (mut b, mut b_inbox, _b_rx) = w.second();
    w.task.locked();
    assert!(w.task.media_gate().epoch("a").is_none());
    assert!(b.media_gate().epoch("b").is_some(), "B stays open");
    // B's send goes on.
    let mut job = w.job(1, None);
    job.message = "desk-msg-b".to_owned();
    job.operation = "op-b".to_owned();
    job.items[0].object = crate::plan::media::object_id("desk-msg-b", 0);
    b.media(Job::Send(Box::new(job)));
    let object = crate::plan::media::object_id("desk-msg-b", 0);
    while !matches!(b.translator.transfer_of(&object), Some(TransferState::Complete)) {
        let note = tokio::time::timeout(Duration::from_secs(10), b_inbox.internal.recv())
            .await
            .expect("in time")
            .expect("open");
        if let Internal::Media(note) = note {
            b.on_media(note);
        }
    }
    drop(b);
    w.end();
}

#[tokio::test]
async fn late_prepare_record_after_lock_does_not_reload_the_sealed_store() {
    let mut w = World::new("l19");
    w.fake.hold_next_answer("attachment.prepare.finish");
    w.task.media(Job::Send(Box::new(w.job(1, None))));
    w.wait(|w| w.fake.answer_held()).await;
    w.task.media_gate().close("a");
    super::media_gate::seal(&w.media());
    let touched = super::outbox::tests::touches(&w.media());
    w.fake.release_held_answer();
    w.drain().await;
    assert_eq!(super::outbox::tests::touches(&w.media()), touched, "no load or write");
    assert!(w.calls("conversation.send").is_empty(), "no message send while sealed");
    w.task.close_media();
    w.task.resume_media();
    w.until("sent", |w| matches!(w.state(0), Some(TransferState::Complete))).await;
    let sends = w.calls("conversation.send");
    assert_eq!(sends.last().and_then(|s| s.operation_id.clone()).as_deref(), Some("op:send"));
    assert!(w.begins_under("op"), "the same key");
    w.end();
}

#[tokio::test]
async fn drained_replay_does_not_complete_without_a_client_resume() {
    let mut w = World::new("l21");
    w.task.media_jobs.timing.auto_resume = false;
    w.core().modes.push_back(Mode::Drain);
    w.task.media(Job::Send(Box::new(w.job(1, None))));
    w.until("waiting", |w| w.task.sends_waiting() == 1).await;
    w.task.close_media();
    w.task.resume_media();
    w.wait(|w| !w.core().paused.is_empty()).await;
    let id = w.prepares()[0].clone();
    w.task.transfer_changed(&paused_snapshot(&id));
    for _ in 0..5 {
        w.drain().await;
    }
    assert!(!w.core().paused.is_empty(), "still paused: the fake never resumes by itself");
    assert!(!matches!(w.state(0), Some(TransferState::Complete)));
    assert!(w.core().ids.is_empty(), "no completion recorded");
    w.end();
}

// Stored before sent, and one cancel sequence per send at a time.

/// Gives the commit point of the next send a hold; answers it.
fn hold_commits(w: &mut World) -> Arc<tokio::sync::Semaphore> {
    let hold = Arc::new(tokio::sync::Semaphore::new(0));
    w.task.media_jobs.timing.commit_hold = Some(hold.clone());
    hold
}

/// Starts `job` with its commit point held; answers once every file is
/// staged (the commit has its turn and waits).
async fn staged_send(w: &mut World, job: SendJob) -> Arc<tokio::sync::Semaphore> {
    let hold = hold_commits(w);
    let files = job.items.len();
    w.task.media(Job::Send(Box::new(job)));
    w.wait(|w| w.calls("attachment.prepare.finish").len() == files).await;
    w.drain().await;
    hold
}

#[tokio::test]
async fn failing_commit_write_sends_nothing() {
    let mut w = World::new("d47");
    let job = w.job(1, None);
    let hold = staged_send(&mut w, job).await;
    super::super::outbox::tests::fail_writes(&w.media().join("outbox"));
    hold.add_permits(1);
    w.until("not sent", |w| matches!(w.state(0), Some(TransferState::Failed { .. }))).await;
    assert!(w.calls("conversation.send").is_empty(), "nothing is issued");
    assert!(w.calls("attachment.prepare.cancel").is_empty(), "the prepares are kept");
    assert!(
        matches!(w.state(0), Some(TransferState::Failed { reason }) if reason == key::MEDIA_SEND_FAILED)
    );
    // Retry under the same operation finds the prepare again (nothing is
    // staged twice) and delivers once.
    super::super::outbox::tests::heal(&w.media().join("outbox"));
    w.task.media_jobs.timing.commit_hold = None;
    let chunks = w.calls("attachment.prepare.chunk").len();
    w.task.media(Job::Send(Box::new(w.job(1, None))));
    w.until("sent", |w| matches!(w.state(0), Some(TransferState::Complete))).await;
    assert_eq!(w.calls("attachment.prepare.chunk").len(), chunks, "nothing staged again");
    assert!(w.begins_under("op"), "the same operation");
    assert_eq!(w.calls("conversation.send").len(), 1);
    assert_eq!(w.core().ids.len(), 1, "delivered once");
    w.end();
}

#[tokio::test]
async fn commit_to_a_missing_entry_sends_nothing() {
    let mut w = World::new("d48");
    let job = w.job(1, None);
    let hold = staged_send(&mut w, job).await;
    // The entry goes before the commit writes into it.
    let _ = std::fs::remove_dir_all(w.media().join("outbox").join("op"));
    hold.add_permits(1);
    w.until("not sent", |w| matches!(w.state(0), Some(TransferState::Failed { .. }))).await;
    assert!(w.calls("conversation.send").is_empty(), "no message send without the entry");
    assert!(!w.media().join("outbox").join("op").join("entry.json").exists(), "none made");
    w.end();
}

#[tokio::test]
async fn unreadable_entry_at_the_commit_sends_nothing() {
    let mut w = World::new("d49");
    let job = w.job(1, None);
    let hold = staged_send(&mut w, job).await;
    let file = w.media().join("outbox").join("op").join("entry.json");
    std::fs::write(&file, b"{not an entry").expect("garbage");
    hold.add_permits(1);
    w.until("not sent", |w| matches!(w.state(0), Some(TransferState::Failed { .. }))).await;
    assert!(w.calls("conversation.send").is_empty());
    assert_eq!(std::fs::read(&file).expect("bytes"), b"{not an entry", "never overwritten");
    w.end();
}

#[tokio::test]
async fn refused_delete_record_makes_no_core_call() {
    let mut w = World::new("d51");
    w.parked_send(w.job(1, None)).await;
    w.drain().await;
    let before = w.state(0);
    super::super::outbox::tests::fail_writes(&w.media().join("outbox"));
    w.confirm_delete();
    w.drain().await;
    assert!(w.calls("attachment.prepare.status").is_empty(), "no read");
    assert!(w.calls("attachment.prepare.cancel").is_empty(), "no cancel");
    assert_eq!(w.state(0), before, "the row stays as it was");
    assert!(!w.notices().is_empty(), "the person is told");
    // The confirm can be repeated once the store writes again.
    super::super::outbox::tests::heal(&w.media().join("outbox"));
    w.confirm_delete();
    w.until("removed", World::removed).await;
    assert_eq!(w.core().after_confirm, 0);
    w.end();
}

#[tokio::test]
async fn cancel_racing_the_commit_point_becomes_delete() {
    let mut w = World::new("d42");
    let job = w.job(1, None);
    let hold = staged_send(&mut w, job).await;
    // The commit has its turn; the delete is confirmed meanwhile.
    w.confirm_delete();
    assert_eq!(w.state(0), Some(TransferState::Deleting));
    w.drain().await;
    assert!(
        w.calls("attachment.prepare.status").is_empty(),
        "the delete waits for the commit's turn before it reads"
    );
    hold.add_permits(1);
    w.until("removed", World::removed).await;
    assert!(w.calls("conversation.send").is_empty(), "the commit saw the delete: nothing issued");
    assert_eq!(w.calls("attachment.prepare.cancel").len(), 1);
    assert_eq!(w.core().after_confirm, 0);
    w.end();
}

#[tokio::test]
async fn new_key_and_delete_run_one_at_a_time() {
    // An issued send refused `expired` with its prepares granted (some
    // devices may have it): the stop decision and a delete confirmed while
    // the stop's read is held run one after the other.
    let mut w = World::new("d43");
    w.fake.hold_next_answer("conversation.send");
    w.core().modes.push_back(Mode::Answer(refusal("expired")));
    w.task.media(Job::Send(Box::new(w.job(1, None))));
    w.wait(|w| w.fake.answer_held()).await;
    for p in w.prepares() {
        w.core().set(&p, "granted");
    }
    // The stop decision's first read is held (holds release in order).
    w.fake.hold_next_answer("attachment.prepare.status");
    w.fake.release_held_answer();
    w.wait(|w| w.fake.answer_held()).await;
    w.confirm_delete();
    w.drain().await;
    w.fake.release_held_answer();
    w.until("decided", |w| w.undecided() || w.removed()).await;
    let prepare = w.prepares()[0].clone();
    let cancels: Vec<_> = w
        .calls("attachment.prepare.cancel")
        .into_iter()
        .filter(|c| c.body["prepare_id"] == prepare.as_str())
        .collect();
    assert_eq!(cancels.len(), 1, "exactly one cancel for the prepare");
    assert_eq!(w.core().state(&prepare), "cleaning", "never forged into fenced");
    assert!(w.undecided(), "granted rows: not deleted, may have reached the chat");
    assert!(w.begins_under("op"), "no new key");
    w.end();
}

#[tokio::test]
async fn a_delete_never_runs_beside_its_own_cancel_in_flight() {
    // The delete's cancel is on its way when the send's own answer gives
    // the message id: the delete by that id waits until the cancel was
    // applied, so no cancel ever lands after the delete.
    let mut w = World::new("d45");
    w.parked_send(w.job(1, None)).await;
    {
        let key = w.prepares().join(",");
        let mut core = w.core();
        for p in prepares_of(&key) {
            core.set(&p, "admitted");
        }
        core.deliver(&key, 2, false);
    }
    w.fake.hold_next_answer("attachment.prepare.cancel");
    w.confirm_delete();
    w.wait(|w| w.fake.answer_held()).await;
    let id = w.core().ids.values().next().cloned().expect("id");
    w.task.on_media(Note::Sent {
        message: "desk-msg-1".to_owned(),
        result: Ok(json!({ "message_id": id, "delivery_state": "submitted" })),
    });
    w.drain().await;
    assert!(w.calls("conversation.delete").is_empty(), "no delete beside the running cancel");
    w.fake.release_held_answer();
    w.until("removed", World::removed).await;
    let applied = w.core().applied.clone();
    let last_cancel = applied.iter().rposition(|m| m == "attachment.prepare.cancel");
    let first_delete = applied.iter().position(|m| m == "conversation.delete");
    assert!(last_cancel < first_delete, "{applied:?}");
    assert_eq!(w.calls("attachment.prepare.cancel").len(), 1);
    let deletes = w.calls("conversation.delete");
    assert!(deletes.iter().all(|d| d.body["message_id"] == id.as_str()));
    w.end();
}

#[tokio::test]
async fn entry_turn_is_released_when_the_account_seals() {
    let mut w = World::new("l22");
    w.parked_send(w.job(1, None)).await;
    w.fake.hold_next_answer("attachment.prepare.status");
    w.confirm_delete();
    w.wait(|w| w.fake.answer_held()).await;
    // The holder is blocked in a call; the account seals.
    w.task.close_media();
    w.fake.release_held_answer();
    w.drain().await;
    let reads = w.calls("attachment.prepare.status").len();
    w.hold_back_sends();
    w.task.resume_media();
    w.until("removed", World::removed).await;
    assert!(w.calls("attachment.prepare.status").len() > reads, "one sequence ran after unlock");
    assert_eq!(w.calls("attachment.prepare.cancel").len(), 1);
    w.end();
}

#[tokio::test]
async fn a_fourth_download_waits_for_its_turn() {
    let mut w = World::new("d2");
    w.core().download = b"bytes".to_vec();
    let job = |n: usize| crate::plan::media::ImportJob {
        object: ObjectId::new(format!("m-in#{n}")),
        target: crate::plan::media::ImportTarget::Direct { message_id: "m-in".to_owned() },
        index: n as u64,
        expires_at: None,
        save_to: None,
    };
    for n in 0..4 {
        w.task.translator.know_inbound_for_tests(&ObjectId::new(format!("m-in#{n}")));
    }
    for _ in 0..3 {
        w.fake.hold_next_answer("attachment.import.begin");
    }
    for n in 0..4 {
        w.task.media(Job::Import(job(n)));
    }
    let state = |w: &World, n: usize| {
        w.task.translator.transfer_of(&ObjectId::new(format!("m-in#{n}"))).cloned()
    };
    assert_eq!(state(&w, 3), Some(TransferState::Waiting), "three run, the fourth waits");
    assert!(matches!(state(&w, 0), Some(TransferState::Transferring { .. })));
    // Cancel while waiting: it leaves the queue and is never begun.
    w.task.media(Job::Cancel { object: ObjectId::new("m-in#3") });
    assert_eq!(state(&w, 3), Some(TransferState::Queued));
    w.task.media(Job::Import(job(3)));
    assert_eq!(state(&w, 3), Some(TransferState::Waiting));
    for _ in 0..3 {
        w.fake.release_held_answer();
    }
    w.until("all downloaded", |w| {
        (0..4).all(|n| matches!(state(w, n), Some(TransferState::Complete)))
    })
    .await;
    assert_eq!(w.calls("attachment.import.begin").len(), 4, "the cancelled wait never began");
    w.end();
}

// Sends held back for an identity change the person has not accepted.

/// The daemon's refusal of a message send held back for an identity change.
fn identity_held() -> Reply {
    Reply::Refused {
        code: "ValidationFailed",
        message: "held back".to_owned(),
        reason_code: "identity_change_pending",
        details: Some(json!({ "contact": "ana" })),
    }
}

/// Starts a one-file send that the daemon holds back for an identity
/// change, and waits until the engine holds it blocked.
async fn blocked_send(w: &mut World) {
    w.core().modes.push_back(Mode::Answer(identity_held()));
    w.task.media(Job::Send(Box::new(w.job(1, None))));
    w.until("blocked", |w| w.task.media_jobs.sends.get("desk-msg-1").is_some_and(|r| r.blocked))
        .await;
}

fn entry_text(w: &World) -> String {
    std::fs::read_to_string(w.media().join("outbox").join("op").join("entry.json"))
        .unwrap_or_default()
}

#[tokio::test]
async fn an_identity_block_is_written_before_it_shows() {
    let mut w = World::new("idblock");
    blocked_send(&mut w).await;
    let shown: Vec<DomainEvent> = w.rx.try_iter().map(|d| d.event).collect();
    assert!(
        shown.iter().any(|e| matches!(e, DomainEvent::SendBlockedByIdentity { .. })),
        "the composer is told why"
    );
    // The block is on disk once it shows (it is written first).
    assert!(entry_text(&w).contains("\"blocked\":true"), "{}", entry_text(&w));
    assert!(!entry_text(&w).contains("CAPTION-MARKER-7"), "the caption stays in memory");
    assert!(matches!(w.state(0), Some(TransferState::Failed { .. })));
    assert_eq!(w.calls("conversation.send").len(), 1);
    w.end();
}

#[tokio::test]
async fn an_identity_block_holds_when_its_write_fails() {
    let mut w = World::new("idblock-nowrite");
    w.core().modes.push_back(Mode::Answer(identity_held()));
    w.task.media(Job::Send(Box::new(w.job(1, None))));
    // The send is issued; then the store refuses every further write.
    w.until("issued", |w| !w.calls("conversation.send").is_empty()).await;
    super::super::outbox::tests::fail_writes(&w.media());
    w.until("blocked", |w| w.task.media_jobs.sends.get("desk-msg-1").is_some_and(|r| r.blocked))
        .await;
    if let Some(run) = w.task.media_jobs.sends.get_mut("desk-msg-1") {
        run.waiting = true;
        run.authority = super::Authority::Waiting;
    }
    w.task.media_networking(true);
    w.task.close_media();
    w.task.resume_media();
    w.drain().await;
    assert_eq!(w.calls("conversation.send").len(), 1, "held in memory all the same");
    super::super::outbox::tests::heal(&w.media());
    w.end();
}

#[tokio::test]
async fn an_identity_block_is_never_resent_by_any_automatic_path() {
    let mut w = World::new("idblock-auto");
    blocked_send(&mut w).await;
    let message = "desk-msg-1".to_owned();
    // Even with every flag an automatic path looks at set (as a pause, a
    // lost daemon or a missing authority would leave them), nothing goes.
    let arm = |w: &mut World| {
        if let Some(run) = w.task.media_jobs.sends.get_mut("desk-msg-1") {
            run.waiting = true;
            run.authority = super::Authority::Waiting;
        }
    };
    // The node connection comes back (authority retry and waiting sends).
    arm(&mut w);
    w.task.media_networking(true);
    w.drain().await;
    assert_eq!(w.calls("conversation.send").len(), 1, "networking");
    // The authority retry timer fires.
    arm(&mut w);
    w.task.on_media(Note::Retry { message: message.clone() });
    w.drain().await;
    assert_eq!(w.calls("conversation.send").len(), 1, "authority retry");
    // A media resume finds no upload running (`not_ready`).
    arm(&mut w);
    w.task.on_media(Note::Resumed {
        message: message.clone(),
        result: Err(crate::bus::BusError::daemon("not_ready", "no upload running")),
    });
    w.drain().await;
    assert_eq!(w.calls("conversation.send").len(), 1, "media resume");
    // The person resumes a transfer (not the review's Retry).
    w.task.media(Job::Resume { object: World::object(0) });
    w.drain().await;
    assert_eq!(w.calls("conversation.send").len(), 1, "transfer resume");
    // A stop decided late re-stages under a new operation.
    if let Some(run) = w.task.media_jobs.sends.get_mut("desk-msg-1") {
        run.stopping = Some(super::StopKind::Expired);
    }
    w.task.on_media(Note::StopDecided {
        message: message.clone(),
        kind: super::StopKind::Expired,
        outcome: super::Outcome::NeverDelivered,
    });
    w.drain().await;
    assert_eq!(w.calls("conversation.send").len(), 1, "stop re-operation");
    // A lock and unlock: the open pass resends waiting sends.
    arm(&mut w);
    w.task.close_media();
    w.task.resume_media();
    w.drain().await;
    assert_eq!(w.calls("conversation.send").len(), 1, "open pass");
    assert!(w.task.media_jobs.sends.get("desk-msg-1").is_some_and(|r| r.blocked));
    // The person's own Retry after the review: it goes, and is sent.
    let mut job = w.job(1, None);
    if let Some(run) = w.task.media_jobs.sends.get("desk-msg-1") {
        job.operation.clone_from(&run.job.operation);
    }
    w.task.media(Job::Send(Box::new(job)));
    w.until("sent", |w| matches!(w.state(0), Some(TransferState::Complete))).await;
    assert_eq!(w.calls("conversation.send").len(), 2, "only the person's Retry sent it");
    w.end();
}

#[tokio::test]
async fn an_identity_block_left_by_an_earlier_run_is_never_sent() {
    let mut w = World::new("idblock-restart");
    blocked_send(&mut w).await;
    assert!(entry_text(&w).contains("\"blocked\":true"));
    let sends = w.calls("conversation.send").len();
    // The desktop restarts: the entry is settled, never sent again.
    let mut w = World::reopen(w, "idblock-restart").await;
    w.until("settled", |w| {
        w.task.media_jobs.settling.is_empty()
            && !w.media().join("outbox").join("op").join("entry.json").exists()
            || !w.task.media_jobs.restored.is_empty()
    })
    .await;
    w.task.media_networking(true);
    w.drain().await;
    assert_eq!(w.calls("conversation.send").len(), sends, "restore never resends");
    w.end();
}

// SDK-LAT-SEND-02 dual-compatible async/sync conversation.send tests.

#[tokio::test]
async fn send_02_async_pending_parked_then_submitted_settles_and_cleans_up() {
    use crate::bus::stream::Streamed;

    let mut w = World::new("send02-happy");
    w.core().modes.push_back(Mode::Answer(Reply::Ok(json!({
        "client_message_id": "VT3bvEhz",
        "conversation_id": "c-ana",
        "deliveries": [],
        "delivery_state": "pending",
        "message_id": null,
        "reason": "submitting"
    }))));
    w.task.media(Job::Send(Box::new(w.job(1, None))));
    w.until("pending submit", |w| {
        w.task.media_jobs.sends.get("desk-msg-1").is_some_and(|r| r.pending_submit)
    })
    .await;
    // Must stay cleanly in-flight, NOT fail with upload_rejected.
    assert!(
        matches!(w.state(0), Some(TransferState::Transferring { .. })),
        "pending send stays transferring: {:?}",
        w.state(0)
    );
    assert!(w.media().join("outbox").join("op").exists(), "outbox kept while pending");

    // Intermediate parked event (`reason: "awaiting_device_add"`): keep waiting.
    w.task.on_streamed(Streamed::Event {
        seq: Some(54),
        at: Some(1_796_825_095),
        topic: "conversation.send.changed".to_owned(),
        body: json!({
            "operation_id": "op:send",
            "client_message_id": "VT3bvEhz",
            "conversation_id": "c-ana",
            "delivery_state": "pending",
            "message_id": null,
            "reason": "awaiting_device_add",
            "deliveries": []
        }),
    });
    assert!(
        matches!(w.state(0), Some(TransferState::Transferring { .. })),
        "intermediate parked pending must not fail: {:?}",
        w.state(0)
    );
    assert!(w.task.media_jobs.sends.contains_key("desk-msg-1"));

    // Terminal submitted event settles the media send and cleans up outbox.
    w.task.on_streamed(Streamed::Event {
        seq: Some(55),
        at: Some(1_796_825_096),
        topic: "conversation.send.changed".to_owned(),
        body: json!({
            "operation_id": "op:send",
            "client_message_id": "VT3bvEhz",
            "conversation_id": "c-ana",
            "delivery_state": "submitted",
            "message_id": "n7TX9YtG",
            "deliveries": [
                { "target": "device-_", "state": "submitted", "message_id": "n7TX9YtG" },
                { "target": "tvNmi-8A", "state": "submitted", "message_id": "n7TX9YtG" }
            ]
        }),
    });
    assert_eq!(w.state(0), Some(TransferState::Complete));
    assert!(!w.task.media_jobs.sends.contains_key("desk-msg-1"));
    assert!(!w.media().join("outbox").join("op").exists(), "outbox erased after submit");
    let events: Vec<_> = w.rx.try_iter().map(|d| d.event).collect();
    assert!(events.iter().any(|e| matches!(
        e,
        DomainEvent::PendingSendStatusUpdated {
            operation_id,
            phase,
            delivered: Some(true),
            message_id,
        } if operation_id == "op:send"
            && phase == "completed"
            && message_id.as_deref() == Some("n7TX9YtG")
    )));
    w.end();
}

#[tokio::test]
async fn send_02_async_pending_then_failed_expired_and_networking_pending() {
    use crate::bus::stream::Streamed;

    for (tag, error_code, expected_reason) in [
        ("send02-expired", "expired", key::MEDIA_EXPIRED),
        ("send02-netpend", "NetworkingPending", key::MEDIA_SEND_FAILED),
    ] {
        let mut w = World::new(tag);
        w.core().modes.push_back(Mode::Answer(Reply::Ok(json!({
            "client_message_id": "VT3bvEhz",
            "conversation_id": "c-ana",
            "deliveries": [],
            "delivery_state": "pending",
            "message_id": null,
            "reason": "submitting"
        }))));
        w.task.media(Job::Send(Box::new(w.job(1, None))));
        w.until("pending submit", |w| {
            w.task.media_jobs.sends.get("desk-msg-1").is_some_and(|r| r.pending_submit)
        })
        .await;

        w.task.on_streamed(Streamed::Event {
            seq: Some(60),
            at: Some(1_796_825_100),
            topic: "conversation.send.changed".to_owned(),
            body: json!({
                "operation_id": "op:send",
                "client_message_id": "VT3bvEhz",
                "conversation_id": "c-ana",
                "delivery_state": "failed",
                "error_code": error_code,
                "deliveries": []
            }),
        });
        assert_eq!(w.state(0), Some(TransferState::Failed { reason: expected_reason.to_owned() }));
        assert!(
            w.task.media_jobs.sends.get("desk-msg-1").is_some_and(|r| !r.pending_submit),
            "failed send stays retryable and no longer pending_submit"
        );
        // Retry with the same operation_id goes back to pending, then settles via stream event.
        w.task.media(Job::Send(Box::new(w.job(1, None))));
        w.until("retried pending", |w| {
            w.task.media_jobs.sends.get("desk-msg-1").is_some_and(|r| r.pending_submit)
        })
        .await;
        w.task.on_streamed(Streamed::Event {
            seq: Some(61),
            at: Some(1_796_825_105),
            topic: "conversation.send.changed".to_owned(),
            body: json!({
                "operation_id": "op:send",
                "client_message_id": "VT3bvEhz",
                "conversation_id": "c-ana",
                "delivery_state": "submitted",
                "message_id": "m-retried",
                "deliveries": []
            }),
        });
        assert_eq!(w.state(0), Some(TransferState::Complete));
        let sends = w.calls("conversation.send");
        assert_eq!(sends.len(), 2);
        assert_eq!(sends[0].operation_id, sends[1].operation_id, "same operation_id on retry");
        w.end();
    }
}

#[tokio::test]
async fn send_02_event_before_response_race_is_handled_for_submitted_and_failed() {
    use crate::bus::stream::Streamed;

    // 1. `submitted` event arrives before `conversation.send` `pending` response.
    {
        let mut w = World::new("send02-race-ok");
        w.parked_send(w.job(1, None)).await;
        w.task.on_streamed(Streamed::Event {
            seq: Some(70),
            at: Some(1_796_825_110),
            topic: "conversation.send.changed".to_owned(),
            body: json!({
                "operation_id": "op:send",
                "client_message_id": "VT3bvEhz",
                "conversation_id": "c-ana",
                "delivery_state": "submitted",
                "message_id": "n7TX9YtG",
                "deliveries": []
            }),
        });
        assert_eq!(w.state(0), Some(TransferState::Complete));
        assert!(!w.task.media_jobs.sends.contains_key("desk-msg-1"));
        // Late `pending` response frame arriving afterwards is a clean no-op.
        w.task.on_media(Note::Sent {
            message: "desk-msg-1".to_owned(),
            result: Ok(json!({
                "client_message_id": "VT3bvEhz",
                "conversation_id": "c-ana",
                "deliveries": [],
                "delivery_state": "pending",
                "message_id": null,
                "reason": "submitting"
            })),
        });
        assert_eq!(w.state(0), Some(TransferState::Complete));
        assert!(!w.task.media_jobs.sends.contains_key("desk-msg-1"));
        w.end();
    }

    // 2. `failed` event arrives before `conversation.send` `pending` response.
    {
        let mut w = World::new("send02-race-fail");
        w.parked_send(w.job(1, None)).await;
        w.task.on_streamed(Streamed::Event {
            seq: Some(71),
            at: Some(1_796_825_111),
            topic: "conversation.send.changed".to_owned(),
            body: json!({
                "operation_id": "op:send",
                "client_message_id": "VT3bvEhz",
                "conversation_id": "c-ana",
                "delivery_state": "failed",
                "error_code": "expired",
                "deliveries": []
            }),
        });
        assert_eq!(
            w.state(0),
            Some(TransferState::Failed { reason: key::MEDIA_EXPIRED.to_owned() })
        );
        // Late `pending` response must not revert the failed state back to pending.
        w.task.on_media(Note::Sent {
            message: "desk-msg-1".to_owned(),
            result: Ok(json!({
                "client_message_id": "VT3bvEhz",
                "conversation_id": "c-ana",
                "deliveries": [],
                "delivery_state": "pending",
                "message_id": null,
                "reason": "submitting"
            })),
        });
        assert_eq!(
            w.state(0),
            Some(TransferState::Failed { reason: key::MEDIA_EXPIRED.to_owned() })
        );
        assert!(
            w.task.media_jobs.sends.get("desk-msg-1").is_some_and(|r| !r.pending_submit),
            "late pending must not re-arm pending_submit"
        );
        w.end();
    }
}

#[tokio::test]
async fn send_02_reconnect_reconciles_pending_send_via_send_status() {
    for (tag, status_body, expect_complete) in [
        (
            "send02-reconcile-ok",
            json!({
                "phase": "completed",
                "delivered": true,
                "effects": "submitted",
                "message_id": "n7TX9YtG",
                "cancelled": false,
                "attachments": []
            }),
            true,
        ),
        (
            "send02-reconcile-fail",
            json!({
                "phase": "failed",
                "delivered": false,
                "error_code": "expired",
                "message_id": null,
                "cancelled": false,
                "attachments": []
            }),
            false,
        ),
    ] {
        let mut w = World::new(tag);
        w.core().modes.push_back(Mode::Answer(Reply::Ok(json!({
            "client_message_id": "VT3bvEhz",
            "conversation_id": "c-ana",
            "deliveries": [],
            "delivery_state": "pending",
            "message_id": null,
            "reason": "submitting"
        }))));
        w.task.media(Job::Send(Box::new(w.job(1, None))));
        w.until("pending submit", |w| {
            w.task.media_jobs.sends.get("desk-msg-1").is_some_and(|r| r.pending_submit)
        })
        .await;

        // Account closes and reopens: open pass fetches `conversation.send.status`.
        w.core().send_status_answers.push_back(Reply::Ok(status_body));
        w.task.close_media();
        w.task.resume_media();
        // Drive the spawned `Fetch::SendStatus` completion through `Task`.
        let mut settled = false;
        for _ in 0..200 {
            if let Ok(Some(internal)) =
                tokio::time::timeout(Duration::from_millis(50), w.inbox.internal.recv()).await
            {
                match internal {
                    Internal::Media(note) => w.task.on_media(note),
                    Internal::FetchedAt { read: (fetch, _, result), .. } => {
                        w.task.on_read(&fetch, result);
                    }
                    _ => {}
                }
            }
            if expect_complete && matches!(w.state(0), Some(TransferState::Complete)) {
                settled = true;
                break;
            }
            if !expect_complete && matches!(w.state(0), Some(TransferState::Failed { .. })) {
                settled = true;
                break;
            }
        }
        assert!(settled, "reconcile settled state: {:?}", w.state(0));
        assert!(!w.calls("conversation.send.status").is_empty());
        if expect_complete {
            assert!(!w.task.media_jobs.sends.contains_key("desk-msg-1"));
        } else {
            assert_eq!(
                w.state(0),
                Some(TransferState::Failed { reason: key::MEDIA_EXPIRED.to_owned() })
            );
        }
        w.end();
    }
}

#[tokio::test]
async fn send_02_sync_submitted_remains_backward_compatible() {
    let mut w = World::new("send02-sync-compat");
    w.core().modes.push_back(Mode::Answer(Reply::Ok(json!({
        "message_id": "m-sync-1",
        "delivery_state": "submitted",
        "deliveries": []
    }))));
    w.task.media(Job::Send(Box::new(w.job(1, None))));
    w.until("sync complete", |w| matches!(w.state(0), Some(TransferState::Complete))).await;
    assert!(!w.task.media_jobs.sends.contains_key("desk-msg-1"));
    assert!(w.calls("conversation.send.status").is_empty());
    w.end();
}

#[tokio::test]
async fn send_02_media_delete_replay_polls_send_status_until_completed_or_failed() {
    // 1. Replay returns `pending` (`message_id: null`), status moves `delivering` -> `completed` -> deletes by id.
    {
        let w = World::new("send02-del-ok");
        let body = prepares(&w, 1).await;
        let id = w.prepares()[0].clone();
        w.core().set(&id, "cleaning");
        w.core().modes.push_back(Mode::Answer(Reply::Ok(json!({
            "client_message_id": "VT3bvEhz",
            "conversation_id": "c-ana",
            "deliveries": [],
            "delivery_state": "pending",
            "message_id": null,
            "reason": "submitting"
        }))));
        w.core().send_status_answers.push_back(Reply::Ok(json!({
            "phase": "delivering",
            "delivered": null,
            "message_id": null,
            "cancelled": false,
            "attachments": []
        })));
        w.core().send_status_answers.push_back(Reply::Ok(json!({
            "phase": "completed",
            "delivered": true,
            "effects": "submitted",
            "message_id": "n7TX9YtG",
            "cancelled": false,
            "attachments": []
        })));
        let outcome = resolve(&w, Some(body), None).await;
        assert_eq!(
            outcome,
            super::Outcome::Deleted { message_id: "n7TX9YtG".to_owned(), revoke_pending: false }
        );
        assert_eq!(w.calls("conversation.send.status").len(), 2);
        let deletes = w.calls("conversation.delete");
        assert_eq!(deletes.len(), 1);
        assert_eq!(deletes[0].body["message_id"], "n7TX9YtG");
        w.end();
    }

    // 2. Replay returns `pending` (`message_id: null`), status reports `failed` -> Undecided without spinning.
    {
        let w = World::new("send02-del-fail");
        let body = prepares(&w, 1).await;
        let id = w.prepares()[0].clone();
        w.core().set(&id, "cleaning");
        w.core().modes.push_back(Mode::Answer(Reply::Ok(json!({
            "client_message_id": "VT3bvEhz",
            "conversation_id": "c-ana",
            "deliveries": [],
            "delivery_state": "pending",
            "message_id": null,
            "reason": "submitting"
        }))));
        w.core().send_status_answers.push_back(Reply::Ok(json!({
            "phase": "failed",
            "delivered": false,
            "message_id": null,
            "cancelled": false,
            "attachments": []
        })));
        let outcome = resolve(&w, Some(body), None).await;
        assert_eq!(outcome, super::Outcome::Undecided);
        assert_eq!(w.calls("conversation.send.status").len(), 1);
        assert!(w.calls("conversation.delete").is_empty());
        w.end();
    }
}

#[tokio::test]
async fn direct_sticker_staging_preserves_webp_filename_and_thumbnail_without_reencoding() {
    let mut w = World::new("sticker-direct");
    let mut main_webp = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut main_webp)
        .encode(&[255, 0, 128, 128].repeat(4 * 4), 4, 4, image::ExtendedColorType::Rgba8)
        .expect("main webp");
    let mut thumb_webp = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut thumb_webp)
        .encode(&[255, 0, 128, 128].repeat(2 * 2), 2, 2, image::ExtendedColorType::Rgba8)
        .expect("thumb webp");
    let sticker_job = SendJob {
        message: "desk-msg-1".to_owned(),
        context: ContextId::new("c-ana"),
        group: None,
        items: vec![SendItem {
            object: crate::plan::media::object_id("desk-msg-1", 0),
            source: PathBuf::new(),
            name: "rf-sticker-fluent3d-rofl.webp".to_owned(),
            mime: "image/webp".to_owned(),
            size: main_webp.len() as u64,
            kind: MediaKind::Image,
            prebaked: Some(crate::importer::PrebakedSticker {
                bytes: main_webp.clone(),
                thumb_bytes: thumb_webp.clone(),
                width: 256,
                height: 256,
                thumb_width: 192,
                thumb_height: 192,
            }),
        }],
        caption: String::new(),
        mentions: Vec::new(),
        as_media: true,
        operation: "op-sticker".to_owned(),
        voice_note: None,
        started_direct: None,
    };
    w.core().modes.push_back(Mode::Answer(Reply::Ok(json!({
        "message_id": "m-sticker-1",
        "delivery_state": "submitted",
        "deliveries": []
    }))));
    w.task.media(Job::Send(Box::new(sticker_job)));
    w.until("sticker send complete", |w| matches!(w.state(0), Some(TransferState::Complete))).await;

    let begins = w.calls("attachment.prepare.begin");
    assert_eq!(begins.len(), 1);
    assert_eq!(begins[0].body["file_name"], "rf-sticker-fluent3d-rofl.webp");
    assert_eq!(begins[0].body["mime"], "image/webp");

    let chunks = w.calls("attachment.prepare.chunk");
    assert_eq!(chunks.len(), 1);
    let sent_bytes = ramflux_protocol::decode_base64url(
        chunks[0].body["data_base64"].as_str().expect("chunk data"),
    )
    .expect("decode chunk");
    assert_eq!(sent_bytes, main_webp, "sticker bytes sent verbatim without re-encoding");

    let finishes = w.calls("attachment.prepare.finish");
    assert_eq!(finishes.len(), 1);
    assert_eq!(finishes[0].body["width"], 256);
    assert_eq!(finishes[0].body["height"], 256);
    assert_eq!(finishes[0].body["animated"], false);
    assert_eq!(finishes[0].body["thumbnail"]["mime_type"], "image/webp");
    assert_eq!(finishes[0].body["thumbnail"]["width"], 192);
    assert_eq!(finishes[0].body["thumbnail"]["height"], 192);
    let sent_thumb = ramflux_protocol::decode_base64url(
        finishes[0].body["thumbnail"]["encoded_image_base64"].as_str().expect("thumb data"),
    )
    .expect("decode thumb");
    assert_eq!(sent_thumb, thumb_webp, "sticker thumbnail sent verbatim");

    let sends = w.calls("conversation.send");
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0].body["text"], "");
    w.end();
}
