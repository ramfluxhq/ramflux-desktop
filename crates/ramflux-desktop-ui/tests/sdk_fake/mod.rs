// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! One fake daemon with one unlocked account, answering from the SDK's
//! recorded frames plus a few contacts to start conversations with, and
//! recording what the desktop submits:
//!
//! - `principal-bo`: accepted, verified, routable, no direct conversation;
//! - `principal-cy`: accepted;
//! - `principal-dee`: accepted, a device with a target but no verified key;
//! - `principal-zed`: accepted, not listed by the identity directory.
//!
//! Public profiles (`profiles`, see `fake_profiles`) are joined into the
//! contact, identity and request rows as the daemon joins them: a
//! principal without one is the safe default (no name, no kind, nothing
//! verified, no name warning).
//!
//! A successful `message.submit` adds its conversation (and attachment) to
//! the directories, as the daemon records them; `fail_submit` makes it fail.
//! Voice calls are held by the call fake (`calls`), full backup and restore jobs by
//! the backup fake (`backup`).
//!
//! With `tasks` set, the daemon also holds conversation tasks (on the
//! protocol's state machine, see `fake_tasks`) and lists `approvals`; its
//! grant flow records each decision for the task's assignee to check.

#![allow(dead_code)]

pub mod schema;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ramflux_desktop_sdk::SdkConfig;
use ramflux_desktop_test::fake_bus::{FakeBus, Reply, socket_path};
use ramflux_desktop_ui::shell::{ShellOptions, SourceChoice};
use ramflux_desktop_ui::workspace::PrefsStore;
use serde_json::{Value, json};

/// Routes a generated message update into the fake account's scope of the
/// bridge serving `socket`, through the v1 projection test seam
/// (`translate::v1::candidate::apply`). Returns whether the bridge runs.
pub fn push_generated(
    socket: &std::path::Path,
    update: ramflux_protocol::message::MessageUpdate,
) -> bool {
    ramflux_desktop_sdk::test_support::push_generated(
        socket,
        &ramflux_desktop_core::AccountId::new(ramflux_desktop_test::v1_fixtures::ACCOUNT),
        update,
    )
}

/// Reports that fetching `object_id` failed with `failure` in the fake
/// account's scope of the bridge serving `socket`, through the media test
/// seam. Returns whether the bridge runs.
pub fn push_media_failure(
    socket: &std::path::Path,
    object_id: &str,
    failure: ramflux_desktop_sdk::bus::BusError,
) -> bool {
    ramflux_desktop_sdk::test_support::push_media_failure(
        socket,
        &ramflux_desktop_core::AccountId::new(ramflux_desktop_test::v1_fixtures::ACCOUNT),
        object_id,
        failure,
    )
}

/// The SDK's recorded and typed frames.
pub fn frames() -> BTreeMap<String, Value> {
    let text = include_str!("../../../ramflux-desktop-sdk/tests/fixtures/rfd_frames.json");
    serde_json::from_str(text).expect("fixture json")
}

/// Shell options on the SDK source at `path`, following events, with the
/// desktop state (settings, media) in a folder of the test's own.
pub fn options(path: &std::path::Path) -> ShellOptions {
    let state = path.with_extension("state");
    let _ = std::fs::create_dir_all(&state);
    let config = SdkConfig {
        settings_path: Some(state.join("settings.json")),
        deadlines: ramflux_desktop_sdk::Deadlines::uniform(Duration::from_secs(3)),
        reconnect_backoff: Duration::from_millis(150),
        ..SdkConfig::new(path)
    };
    ShellOptions {
        source: SourceChoice::Rfd(config),
        scenario: String::new(),
        start_clock: true,
        wall_clock: false,
        prefs: PrefsStore::in_memory(),
        launch: ramflux_desktop_ui::launch::LaunchOptions::in_memory(),
    }
}

/// What the fake account holds beyond the fixture.
#[derive(Default)]
pub struct State {
    /// Conversation rows added by submissions (and by the test).
    pub conversations: Vec<Value>,
    /// Message records by conversation.
    pub messages: BTreeMap<String, Vec<Value>>,
    /// Object rows added by submissions.
    pub objects: Vec<Value>,
    /// Prepared media the daemon holds (`attachment.prepare.*`), by prepare
    /// id: the file name, the bytes accepted so far and the finished flag.
    pub prepares: BTreeMap<String, Prepared>,
    /// Make the next submissions fail with this message.
    pub fail_submit: Option<String>,
    /// Make the next submissions fail with this error object (JSON, as the
    /// daemon writes it on the wire).
    pub fail_submit_frame: Option<Value>,
    /// Delay before a submission answers.
    pub submit_delay: Duration,
    /// While set, submissions wait to answer (the test releases them).
    pub submit_held: Arc<AtomicBool>,
    /// Conversation tasks the daemon holds.
    pub tasks: Option<ramflux_desktop_test::fake_tasks::FakeTasks>,
    /// Pending approvals listed instead of the fixture's, when any.
    pub approvals: Vec<Value>,
    /// Display names the identity directory reports, by principal.
    pub names: BTreeMap<String, String>,
    /// Voice calls (the CALL-01 API); `dm-ana` is a direct conversation
    /// with `principal-ana`.
    pub calls: Arc<ramflux_desktop_test::fake_calls::FakeCalls>,
    /// Contact requests (CONTACT-02, contract-first); a contact's row in
    /// `contact.list` carries this account's own request to it.
    pub requests: Arc<ramflux_desktop_test::fake_contact_requests::FakeContactRequests>,
    /// Full backup and restore jobs (the BACKUP-01 job API as merged).
    pub backup: Arc<ramflux_desktop_test::fake_backup::FakeBackup>,
    /// What `account.list` answers instead of the fixture's one unlocked
    /// account (a fresh device has none).
    pub accounts: Option<Value>,
    /// What the account's status says of its secure sessions
    /// (`reestablishing` after a restore), when set.
    pub secure_sessions: Option<String>,
    /// Public profiles: names, kinds, how far they are verified, and name
    /// warnings, joined into contact, identity and request rows.
    pub profiles: Arc<ramflux_desktop_test::fake_profiles::FakeProfiles>,
    /// What `group.list` answers instead of the fixture's one group, when
    /// set (a roster or signed name changed by sync).
    pub groups: Option<Vec<Value>>,
    /// While set, group changes (`group.member.*`, `group.role.set`,
    /// `group.settings.set`) are refused `transfer_requires_sync` with this
    /// `reason_code`, as the daemon does while an ownership transfer holds
    /// the group's head (product `check_group_transfer_lease`).
    pub group_refusal: Option<&'static str>,
    /// Principals whose identity change waits for the user
    /// (`contact.verification.status` answers `changed` for them).
    pub changed: Vec<String>,
    /// More accepted contacts, each with one routable device (listed by
    /// `contact.list` and the identity directory).
    pub extra_peers: Vec<String>,
    /// Holds the account-scoped `account.backup.jobs` answers while closed
    /// (open by default): an account session's first jobs listing, on cue.
    pub account_jobs: Arc<Latch>,
    /// Holds every account-scoped answer while closed (open by default): a
    /// session that has received nothing yet, on cue.
    pub account_reads: Arc<Latch>,
    /// The daemon reports `born_v3_creation: true` in `daemon.status`.
    pub born_v3: bool,
    /// The daemon reports `call_video_transport: true` in `daemon.status`.
    pub call_video_transport: bool,
    /// The schema generation reported and the old-generation refusal.
    pub schema: Arc<schema::Schema>,
    /// The daemon has no default node until `node.set_default` sets one.
    pub no_default: bool,
}

/// One prepared attachment the fake daemon holds.
#[derive(Default, Clone)]
pub struct Prepared {
    pub name: String,
    pub received: u64,
    pub finished: bool,
}

/// A gate a test closes to hold answers back and opens to let them go.
#[derive(Default)]
pub struct Latch {
    closed: std::sync::Mutex<bool>,
    changed: std::sync::Condvar,
}

impl Latch {
    /// Holds what passes through from now on.
    pub fn close(&self) {
        *self.closed.lock().expect("latch") = true;
    }

    /// Lets everything held, and everything after, through.
    pub fn open(&self) {
        *self.closed.lock().expect("latch") = false;
        self.changed.notify_all();
    }

    pub(crate) fn pass(&self) {
        let mut closed = self.closed.lock().expect("latch");
        while *closed {
            closed = self.changed.wait(closed).expect("latch");
        }
    }
}

/// The shared state.
pub type Shared = Arc<Mutex<State>>;

fn contacts() -> Value {
    let link = |id: &str, target: &str| {
        json!({ "link_id": id, "requester_id": "principal-me", "target_id": target,
                "state": "accepted", "blocked": false })
    };
    json!({ "contacts": [
        link("l1", "principal-ana"), link("l2", "principal-bo"), link("l3", "principal-cy"),
        link("l4", "principal-dee"), link("l5", "principal-zed"),
    ] })
}

fn identities(all: &BTreeMap<String, Value>) -> Value {
    let mut frame = all["identity.directory"].clone();
    let rows = frame["identities"].as_array_mut().expect("rows");
    rows.push(json!({
        "id": "principal-dee", "principal_id": "principal-dee",
        "principal_commitment": "cm-dee", "contact_identity_commitment": "cm-dee",
        "display_name": "Dee", "kind": "human", "is_self": false,
        "devices": [{ "id": "device-dee", "device_id": "device-dee", "label": null,
                      "last_seen": null, "verified_at": null,
                      "target_delivery_id": "target-dee", "signing_public_key": null }],
    }));
    frame
}

fn submitted(state: &mut State, body: &Value) -> Reply {
    let conversation = body["conversation_id"].as_str().unwrap_or_default().to_owned();
    let message = body["message_id"].as_str().unwrap_or_default().to_owned();
    if !state.conversations.iter().any(|c| c["id"] == conversation.as_str())
        && conversation != "dm-ana"
    {
        state.conversations.push(json!({
            "id": conversation, "archived": false, "hidden": false, "unread_count": 0,
            "is_unread": false, "muted": false, "disappearing": null, "kind": "direct",
            "title": body["title"], "participants": ["principal-me", "principal-bo"],
            "group_id": null, "self_principal_id": "principal-me",
            "direct_route": { "recipient_principal_commitment": body["recipient_principal_commitment"],
                              "recipient_device_ids": [body["recipient_device_id"]],
                              "target_delivery_id": body["target_delivery_id"], "federation": null },
        }));
    }
    let text = ramflux_protocol::decode_base64url(
        body["plaintext_body_base64"].as_str().unwrap_or_default(),
    )
    .unwrap_or_default();
    state.messages.entry(conversation.clone()).or_default().push(json!({
        "conversation_id": conversation, "message_id": message, "sender_id": "device-me",
        "encrypted_body": text, "deleted": false, "created_at": 1_790_000_500, "receipts": [],
    }));
    for attachment in body["attachments"].as_array().into_iter().flatten() {
        let size = ramflux_protocol::decode_base64url(
            attachment["plaintext_base64"].as_str().unwrap_or_default(),
        )
        .map_or(0, |b| b.len());
        state.objects.push(json!({
            "id": attachment["object_id"], "size": size, "transfer_state": "available",
            "name": attachment["name"], "direction": "outgoing", "conversation_id": conversation,
            "message_id": message, "transfer": null,
        }));
    }
    Reply::Ok(json!({ "message_id": message }))
}

fn unknown_prepare(id: &str) -> Reply {
    Reply::Error("ValidationFailed", format!("unknown prepare_id {id:?}"))
}

/// The prepared-media path: `attachment.enable`, `attachment.prepare.*` and
/// the `conversation.send` that names a finished prepare. A send honours
/// `submit_delay`, `submit_held` and the submit failures like `message.submit`.
fn prepared_media(state: &Shared, method: &str, body: &Value) -> Option<Reply> {
    match method {
        "attachment.enable" => Some(Reply::Ok(json!({ "enabled": true }))),
        "attachment.prepare.begin" => {
            let mut state = state.lock().expect("state");
            let id = format!("prep-{}", state.prepares.len() + 1);
            let name = body["file_name"].as_str().unwrap_or_default().to_owned();
            state.prepares.insert(id.clone(), Prepared { name, ..Prepared::default() });
            Some(Reply::Ok(json!({
                "prepare_id": id, "generation": 1, "state": "accepting",
                "accepted_through": 0, "max_chunk": 524_288,
            })))
        }
        "attachment.prepare.chunk" => {
            let id = body["prepare_id"].as_str().unwrap_or_default();
            let bytes = ramflux_protocol::decode_base64url(
                body["data_base64"].as_str().unwrap_or_default(),
            )
            .map_or(0, |b| b.len() as u64);
            let mut state = state.lock().expect("state");
            let Some(held) = state.prepares.get_mut(id) else {
                return Some(unknown_prepare(id));
            };
            held.received += bytes;
            Some(Reply::Ok(json!({ "accepted_through": held.received })))
        }
        "attachment.prepare.finish" => {
            let id = body["prepare_id"].as_str().unwrap_or_default();
            let mut state = state.lock().expect("state");
            let Some(held) = state.prepares.get_mut(id) else {
                return Some(unknown_prepare(id));
            };
            held.finished = true;
            Some(Reply::Ok(json!({ "state": "finished" })))
        }
        "attachment.prepare.cancel" => Some(Reply::Ok(json!({}))),
        "conversation.send" => {
            let (delay, held) = {
                let state = state.lock().expect("state");
                (state.submit_delay, state.submit_held.clone())
            };
            std::thread::sleep(delay);
            while held.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            let mut state = state.lock().expect("state");
            if let Some(frame) = state.fail_submit_frame.clone() {
                return Some(Reply::ErrorFrame(frame));
            }
            if let Some(message) = state.fail_submit.clone() {
                return Some(Reply::Error("ValidationFailed", message));
            }
            let conversation = body["conversation_id"].as_str().unwrap_or_default().to_owned();
            let prepares = body["prepares"].as_array().map_or(&[][..], Vec::as_slice);
            let message = if prepares.is_empty() {
                format!("msg-direct-{}", state.messages.values().map(Vec::len).sum::<usize>() + 1)
            } else {
                format!("msg-prepared-{}", state.objects.len() + 1)
            };
            if !state.conversations.iter().any(|c| c["id"] == conversation.as_str())
                && conversation != "dm-ana"
            {
                state.conversations.push(json!({
                    "id": conversation, "archived": false, "hidden": false, "unread_count": 0,
                    "is_unread": false, "muted": false, "disappearing": null, "kind": "direct",
                    "title": "Bo", "participants": ["principal-me", "principal-bo"],
                    "group_id": null, "self_principal_id": "principal-me",
                    "direct_route": { "recipient_principal_commitment": "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI",
                                      "recipient_device_ids": ["device-bo"],
                                      "target_delivery_id": "target-bo", "federation": null },
                }));
            }
            if prepares.is_empty() {
                let text = body["text"].as_str().unwrap_or_default().as_bytes().to_vec();
                state.messages.entry(conversation.clone()).or_default().push(json!({
                    "conversation_id": conversation, "message_id": message, "sender_id": "device-me",
                    "encrypted_body": text, "deleted": false, "created_at": 1_790_000_500, "receipts": [],
                }));
            }
            for prepare in prepares {
                let id = prepare["prepare_id"].as_str().unwrap_or_default();
                let Some(held) = state.prepares.get(id).cloned() else { continue };
                state.objects.push(json!({
                    "id": format!("obj-{id}"), "size": held.received,
                    "transfer_state": "available", "name": held.name,
                    "direction": "outgoing", "conversation_id": conversation,
                    "message_id": message, "transfer": null,
                }));
            }
            Some(Reply::Ok(json!({
                "message_id": message,
                "client_message_id": message,
                "conversation_id": conversation,
                "delivery_state": "submitted",
                "deliveries": [],
            })))
        }
        _ => None,
    }
}

/// The approvals the test listed, and the grant flow's decisions on them.
fn approvals(
    state: &Shared,
    tasks: Option<&ramflux_desktop_test::fake_tasks::FakeTasks>,
    method: &str,
    body: &Value,
) -> Option<Reply> {
    let mut state = state.lock().expect("state");
    if state.approvals.is_empty() && tasks.is_none() {
        return None;
    }
    match method {
        "mcp.approval.list" if tasks.is_some() || !state.approvals.is_empty() => {
            Some(Reply::Ok(json!({ "approvals": state.approvals.clone(), "next_cursor": null })))
        }
        "grant.approve" | "grant.deny" => {
            let id = body["approval_id"].as_str().unwrap_or_default().to_owned();
            // A decision that was not delivered is sent again as it was.
            if let Some(sent) = tasks.and_then(|t| t.redeliver(&id, method == "grant.approve")) {
                return Some(if sent {
                    Reply::Ok(json!({ "approval_id": id, "decision_id": format!("mcpd_{id}") }))
                } else {
                    Reply::Error("ValidationFailed", "conflicting decision".to_owned())
                });
            }
            let position = state.approvals.iter().position(|r| r["approval_id"] == id.as_str())?;
            let record = state.approvals.remove(position);
            let decision = format!("mcpd_{id}");
            if let Some(tasks) = tasks {
                tasks.decide(&id, &decision, method == "grant.approve");
            }
            let grant = record["details"]["requested_grant_id"].clone();
            Some(Reply::Ok(
                json!({ "grant_id": grant, "approval_id": id, "decision_id": decision }),
            ))
        }
        _ => None,
    }
}

/// Starts the fake daemon at a socket named after `name`.
pub fn start(name: &str) -> (FakeBus, Shared, std::path::PathBuf) {
    start_with_custody(name, Arc::new(ramflux_desktop_test::fake_custody::FakeCustody::new()))
}

/// Starts the fake daemon over `custody`, the state of its creation and
/// recovery ceremonies (a restarted daemon is a new fake over the same
/// state).
pub fn start_with_custody(
    name: &str,
    custody: Arc<ramflux_desktop_test::fake_custody::FakeCustody>,
) -> (FakeBus, Shared, std::path::PathBuf) {
    let path = socket_path(name);
    let shared: Shared = Arc::default();
    let state = shared.clone();
    let all = frames();
    let custody_view = custody.clone();
    {
        let state = shared.lock().expect("state");
        state.calls.conversation("dm-ana", "principal-ana");
        state.requests.set_profiles(state.profiles.clone());
    }
    let fake = FakeBus::start_with(
        &path,
        move |method, account, body| {
            let (tasks, calls, requests, backup, account_jobs, account_reads, schema) = {
                let state = state.lock().expect("state");
                (
                    state.tasks.clone(),
                    state.calls.clone(),
                    state.requests.clone(),
                    state.backup.clone(),
                    state.account_jobs.clone(),
                    state.account_reads.clone(),
                    state.schema.clone(),
                )
            };
            if let Some(reply) = schema.gate(method, account) {
                return reply;
            }
            if account.is_some() && !matches!(method, "account.unlock" | "account.lock") {
                account_reads.pass();
            }
            if method == "account.backup.jobs" && account.is_some() {
                account_jobs.pass();
            }
            if (method.starts_with("group.member.")
                || matches!(method, "group.role.set" | "group.settings.set"))
                && let Some(reason_code) = state.lock().expect("state").group_refusal
            {
                return Reply::Refused {
                    code: "transfer_requires_sync",
                    message: "Ownership transfer requires synchronization".to_owned(),
                    reason_code,
                    details: None,
                };
            }
            if let Some(reply) = requests.handle(method, account, body) {
                return reply;
            }
            if let Some(reply) = backup.handle(method, account, body) {
                return reply;
            }
            if let Some(reply) = calls.handle(method, account, body) {
                return reply;
            }
            if let Some(reply) = tasks.as_ref().and_then(|t| t.handle(method, body)) {
                return reply;
            }
            if let Some(reply) = approvals(&state, tasks.as_ref(), method, body) {
                return reply;
            }
            if let Some(reply) = prepared_media(&state, method, body) {
                return reply;
            }
            if method == "message.submit" {
                let (delay, held) = {
                    let state = state.lock().expect("state");
                    (state.submit_delay, state.submit_held.clone())
                };
                std::thread::sleep(delay);
                while held.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                let mut state = state.lock().expect("state");
                if let Some(frame) = state.fail_submit_frame.clone() {
                    return Reply::ErrorFrame(frame);
                }
                if let Some(message) = state.fail_submit.clone() {
                    return Reply::Error("ValidationFailed", message);
                }
                return submitted(&mut state, body);
            }
            let state = state.lock().expect("state");
            let fixture = || all.get(method).cloned().unwrap_or(json!({}));
            Reply::Ok(match method {
                "contact.verification.status" => {
                    let contact = body["contact_identity_commitment"]
                        .as_str()
                        .or_else(|| body["contact"].as_str())
                        .unwrap_or_default();
                    let changed = state.changed.iter().any(|p| {
                        p == contact
                            || p.replacen("principal-", "cm-", 1) == contact
                            || (p == "principal-ana"
                                && contact == "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE")
                    });
                    json!({ "verification_state": if changed { "changed" } else { "unverified" } })
                }
                "contact.list" => {
                    let mut listed = contacts();
                    for (ix, peer) in state.extra_peers.iter().enumerate() {
                        let row = json!({ "link_id": format!("lx{ix}"), "requester_id": "principal-me",
                                      "target_id": peer, "state": "accepted", "blocked": false });
                        listed["contacts"].as_array_mut().expect("rows").push(row);
                    }
                    let requests = state.requests.clone();
                    for row in listed["contacts"].as_array_mut().into_iter().flatten() {
                        let peer = row["target_id"].as_str().unwrap_or_default().to_owned();
                        if let Some(own) = requests.own_state("acct-main", &peer) {
                            row["principal_id"] = json!(peer);
                            row["request_state"] = json!(own);
                        }
                        // The contact entry the daemon joins into every row.
                        if state.profiles.get(&peer).is_some() {
                            row["principal_id"] = json!(peer);
                            state.profiles.join(row, &peer);
                        }
                    }
                    listed
                }
                "identity.directory" => {
                    let mut frame = identities(&all);
                    for peer in &state.extra_peers {
                        frame["identities"].as_array_mut().expect("rows").push(json!({
                        "id": peer, "principal_id": peer, "principal_commitment": format!("cm-{peer}"),
                        "contact_identity_commitment": format!("cm-{peer}"), "display_name": null,
                        "kind": null, "is_self": false,
                        "devices": [{ "id": format!("device-{peer}"), "device_id": format!("device-{peer}"),
                                      "label": null, "last_seen": null, "verified_at": 1_790_000_000,
                                      "target_delivery_id": format!("target-{peer}"),
                                      "signing_public_key": format!("key-{peer}") }],
                    }));
                    }
                    for row in frame["identities"].as_array_mut().expect("rows") {
                        let principal = row["principal_id"].as_str().unwrap_or_default().to_owned();
                        if let Some(name) = state.names.get(&principal) {
                            row["display_name"] = json!(name);
                        }
                        if state.profiles.get(&principal).is_some()
                            && let (Value::Object(row), Value::Object(fields)) =
                                (&mut *row, state.profiles.identity_fields(&principal))
                        {
                            row.extend(fields);
                        }
                    }
                    frame
                }
                "account.unlock" => {
                    json!({"local_account_id":account.unwrap_or("acct-main"), "state":"unlocked", "networking":"live"})
                }
                "group.list" => match &state.groups {
                    Some(groups) => json!({ "groups": groups, "next_cursor": null }),
                    None => fixture(),
                },
                "group.members" => json!({
                    "rows": [
                        {
                            "anchor": "principal-me",
                            "display": "Me",
                            "role": "owner",
                            "ai_flag": false,
                            "devices": 1,
                            "is_me": true
                        },
                        {
                            "anchor": "principal-bo",
                            "display": "Orbit",
                            "role": "member",
                            "ai_flag": true,
                            "devices": 1,
                            "is_me": false
                        }
                    ],
                    "cursor": null
                }),
                "conversation.directory" => {
                    let mut frame = fixture();
                    let rows = frame["conversations"].as_array_mut().expect("rows");
                    rows.extend(state.conversations.iter().cloned());
                    frame
                }
                "node.list" if state.no_default && custody_view.default_node().is_none() => {
                    let mut frame = fixture();
                    frame["default_node_id"] = json!(null);
                    frame
                }
                "account.list" => state.accounts.clone().unwrap_or_else(fixture),
                "daemon.status" => {
                    let mut frame = fixture();
                    if state.born_v3 {
                        frame["born_v3_creation"] = json!(true);
                    }
                    if state.call_video_transport {
                        frame["call_video_transport"] = json!(true);
                    }
                    state.schema.patch(&mut frame);
                    frame
                }
                "account.status" => {
                    let mut frame = fixture();
                    if let Some(sessions) = &state.secure_sessions {
                        frame["secure_sessions"] = json!(sessions);
                    }
                    frame
                }
                "object.directory" => {
                    let mut frame = fixture();
                    frame["objects"]
                        .as_array_mut()
                        .expect("rows")
                        .extend(state.objects.iter().cloned());
                    frame
                }
                // The read model of a conversation: the fixture's rows of
                // `dm-ana`, then what submissions and tasks added (newest
                // first).
                "message.read" => {
                    let conversation = body["conversation_id"].as_str().unwrap_or_default();
                    let mut frame = fixture();
                    frame["conversation_id"] = json!(conversation);
                    if conversation != "dm-ana" {
                        frame["messages"] = json!([]);
                    }
                    let mut extra = state.messages.get(conversation).cloned().unwrap_or_default();
                    if let Some(tasks) = &tasks {
                        extra.extend(tasks.messages(conversation));
                    }
                    let rows = frame["messages"].as_array_mut().expect("rows");
                    for record in extra {
                        let row = ramflux_desktop_test::fake_read_model::row(&record, "device-me");
                        rows.insert(0, row);
                    }
                    frame
                }
                _ => fixture(),
            })
        },
        custody,
    );
    fake.enable_stream();
    (fake, shared, path)
}

/// The bot member of the fixture's group, which plays the AI participant.
pub const BOT: &str = "principal-bo";
/// The fixture's group conversation.
pub const GROUP: &str = "thread-team";

/// Starts the fake daemon with conversation tasks: this account
/// (`principal-me`), the bot, and Ana as another member. Changes are
/// announced on the event stream, which is on.
pub fn start_with_tasks(
    name: &str,
) -> (FakeBus, Shared, std::path::PathBuf, ramflux_desktop_test::fake_tasks::FakeTasks) {
    use ramflux_desktop_test::fake_tasks::{FakeTasks, Member};
    let (fake, shared, path) = start(name);
    let tasks = FakeTasks::new(
        Member::human("principal-me", "device-me", 7),
        Member::agent(BOT, "device-bo", 9),
    );
    tasks.add_member(Member::human("principal-ana", "device-ana", 11));
    tasks.announce_to(fake.publisher(), "acct-main");
    shared.lock().expect("state").tasks = Some(tasks.clone());
    fake.enable_stream();
    (fake, shared, path, tasks)
}

/// A pending approval whose decision grants `grant_<id>`.
pub fn approval(id: &str, risk: &str) -> Value {
    json!({
        "approval_id": id, "status": "pending", "server_id": "deploy", "tool_name": "staging",
        "tool_scope": null, "risk_level": risk, "expires_at": 1_990_000_000,
        "details": { "arguments_hash": "sha256:5f1c09a2d7e4", "single_use": true,
                     "requested_grant_id": format!("grant_{id}") },
    })
}
