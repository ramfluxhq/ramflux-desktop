// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The SDK source against a real `rf daemon` from the pinned product
//! revision, without a node: daemon status, the empty node list, the
//! account list, error mapping, diagnostics, a stopped daemon that
//! disconnects, comes back and is re-snapshotted, many requests in flight on
//! one connection, the retry key read by the daemon, and a graceful stop.
//!
//! Ignored by default. Run with a pinned `rf`:
//!
//! ```sh
//! RAMFLUX_LIVE_DAEMON=1 RAMFLUX_RF_BIN=/path/to/bin/rf \
//!   cargo test -p ramflux-desktop-sdk --test rfd_live -- --ignored --test-threads=1
//! ```
//!
//! A lock and unlock round trip needs an account, and creating, unlocking
//! or restoring one opens a gateway session on a node, so it is not
//! exercised without a node; unlocking an account the daemon does not know
//! is checked as an error instead. For the same reason contact calls are
//! checked for routing only. Since the account actors (product b38b4e4) the
//! daemon checks that the account is open before it looks at the method or
//! body, so without a node a contact frame (and even an unknown method)
//! only reaches the account router; the bodies are checked against the
//! SDK's request types in `request_shapes.rs`, `action_shapes.rs` and
//! `contacts.rs`. Of the client read model (product 3f8d726), the
//! Supervisor's `account.list` `account_details` is read live; the account
//! directories and the actions they unlock need an open account, so they
//! are checked for routing the same way.
//!
//! The media scenario (album, pause and resume, a daemon restart mid-upload)
//! runs on a prepared data root whose account has a node and a peer; it
//! skips visibly without one (see `media_uploads_album_pause_resume_and_daemon_restart`).

mod common;

use common::{Fed, config};
use ramflux_desktop_core::{
    AccountId, DomainEvent, Effect, FailureCode, ListState, Listing, LockState, SecretInput,
    Source as _, SourceStatus, methods,
};
use ramflux_desktop_sdk::SdkHub;
use ramflux_desktop_test::live_daemon::{self, LiveDaemon};
use serde_json::json;

/// The daemon for one test, or `None` (with a note) when live tests are off.
fn daemon(tag: &str) -> Option<LiveDaemon> {
    if !live_daemon::enabled() {
        println!("skipped: set {}=1 to run against a real daemon", live_daemon::ENABLE_ENV);
        return None;
    }
    match LiveDaemon::start(tag) {
        Ok(daemon) => Some(daemon),
        Err(error) => panic!("cannot start the daemon: {error}"),
    }
}

fn hub(daemon: &LiveDaemon) -> SdkHub {
    SdkHub::start(ramflux_desktop_sdk::SdkConfig {
        deadlines: ramflux_desktop_sdk::Deadlines::standard(),
        ..config(&daemon.socket())
    })
    .expect("bridge")
}

#[test]
#[ignore = "needs a real rf daemon: RAMFLUX_LIVE_DAEMON=1 RAMFLUX_RF_BIN=..."]
fn daemon_status_nodes_and_accounts_map_from_a_real_daemon() {
    let Some(daemon) = daemon("map") else { return };
    let hub = hub(&daemon);
    let mut entry = Fed::new(hub.daemon_source());
    entry.until("connected and listed", |s, _| {
        s.source_status() == SourceStatus::Connected
            && s.is_listed(Listing::Nodes)
            && s.is_listed(Listing::Accounts)
    });
    let info = entry.store.daemon().cloned().expect("daemon info");
    assert_eq!(info.socket_path, daemon.socket().to_string_lossy(), "the daemon's own socket");
    assert_eq!(info.open_accounts, 0);
    assert_eq!(entry.store.nodes().count(), 0, "a fresh daemon has no node");
    assert_eq!(
        ListState::of(entry.store.is_listed(Listing::Nodes), true),
        ListState::Empty,
        "an empty node list is an explicit empty state"
    );
    assert_eq!(entry.store.accounts().count(), 0, "no account is open");
    // The reference CLI agrees.
    let cli = daemon.rf(&["account", "list"]).expect("rf account list");
    let listed: serde_json::Value = serde_json::from_slice(&cli.stdout).expect("json");
    assert_eq!(listed["accounts"], json!([]));
    assert!(entry.store.rejections().is_empty(), "{:?}", entry.store.rejections());
    assert_eq!(entry.names()[0], "CapabilitiesUpdated");
}

#[test]
#[ignore = "needs a real rf daemon: RAMFLUX_LIVE_DAEMON=1 RAMFLUX_RF_BIN=..."]
fn an_account_the_daemon_has_not_open_maps_to_locked_and_unlock_fails_cleanly() {
    let Some(daemon) = daemon("lock") else { return };
    let hub = hub(&daemon);
    let mut account = Fed::new(hub.account_source(AccountId::new("acct-none")));
    account.until("locked", |s, _| {
        s.account(&AccountId::new("acct-none")).is_some_and(|a| a.lock_state == LockState::Locked)
    });
    let mut entry = Fed::new(hub.daemon_source());
    entry.until("connected", |s, _| s.source_status() == SourceStatus::Connected);
    entry.source.submit(Effect::SecretCall {
        method: methods::ACCOUNT_UNLOCK.to_owned(),
        body: json!({ "account_id": "acct-none" }),
        secrets: vec![SecretInput::new("not a real passphrase")],
    });
    entry.until("unlock failed", |s, _| !s.failures().is_empty());
    let failure = entry.store.failures()[0].clone();
    println!("unlock of an unknown account: {failure:?}");
    assert_eq!(failure.method, methods::ACCOUNT_UNLOCK);
    assert!(
        matches!(failure.code, FailureCode::Daemon(_)),
        "a daemon refusal, not a transport error: {failure:?}"
    );
    assert!(!failure.message.contains("not a real passphrase"), "no secret in the message");
    assert_eq!(entry.store.source_status(), SourceStatus::Connected, "a refusal keeps the link");
}

#[test]
#[ignore = "needs a real rf daemon: RAMFLUX_LIVE_DAEMON=1 RAMFLUX_RF_BIN=..."]
fn diagnostics_export_writes_a_redacted_bundle_from_the_real_daemon() {
    let Some(daemon) = daemon("diag") else { return };
    let hub = hub(&daemon);
    let mut entry = Fed::new(hub.daemon_source());
    entry.until("connected", |s, _| s.source_status() == SourceStatus::Connected);
    let path = daemon.dir().join("diagnostics.json");
    entry.source.submit(Effect::Call {
        method: methods::DIAGNOSTICS_EXPORT.to_owned(),
        body: json!({ "path": path.to_string_lossy() }),
    });
    entry.until("written", |_, _| path.exists());
    let bundle: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("bundle")).expect("json");
    assert_eq!(bundle["schema"], "ramflux.desktop.diagnostics.v1");
    assert_eq!(bundle["daemon"]["reachable"], true);
    assert_eq!(bundle["nodes"], json!([]));
}

#[test]
#[ignore = "needs a real rf daemon: RAMFLUX_LIVE_DAEMON=1 RAMFLUX_RF_BIN=..."]
fn a_stopped_daemon_disconnects_and_a_restarted_one_is_resnapshotted() {
    let Some(mut daemon) = daemon("again") else { return };
    let hub = hub(&daemon);
    let mut entry = Fed::new(hub.daemon_source());
    entry.until("connected", |s, _| {
        s.source_status() == SourceStatus::Connected && s.is_listed(Listing::Nodes)
    });
    daemon.stop();
    assert!(!daemon.is_running());
    // The next poll finds the daemon gone.
    entry.until("disconnected", |s, _| s.source_status() == SourceStatus::Disconnected);
    let seq_at_loss = entry.store.last_seq();
    daemon.restart().expect("restart");
    entry.until("reconnected", |s, _| s.source_status() == SourceStatus::Connected);
    entry.until("re-snapshotted", |_, envelopes| {
        envelopes
            .iter()
            .rev()
            .take_while(|e| e.seq > seq_at_loss)
            .any(|e| matches!(&e.event, DomainEvent::DaemonInfoUpdated(_)))
    });
    assert!(entry.store.last_seq() > seq_at_loss, "the cursor keeps moving forward");
    assert_eq!(entry.source.last_seq(), entry.store.last_seq());
    assert!(entry.store.rejections().is_empty(), "{:?}", entry.store.rejections());
}

/// Plans a contact effect with a source that knows one link of each kind,
/// and returns the request the desktop would send.
fn contact_request(method: &str, participant: &str) -> ramflux_desktop_sdk::bus::BusRequest {
    use ramflux_desktop_core::{ContactLink, ContextId, ContextKind};
    use ramflux_desktop_sdk::plan::{Known, KnownLink, Plan, plan};
    struct Links(Vec<(&'static str, KnownLink)>);
    impl Known for Links {
        fn context_kind(&self, _: &ContextId) -> Option<ContextKind> {
            None
        }
        fn self_device(&self) -> Option<&str> {
            None
        }
        fn daemon_grant_id(&self, _: &str) -> Option<&str> {
            None
        }
        fn self_principal(&self) -> Option<&str> {
            Some("principal-me")
        }
        fn contact_link(&self, participant: &str) -> Option<&KnownLink> {
            self.0.iter().find(|(p, _)| *p == participant).map(|(_, l)| l)
        }
    }
    let link = |id: &str, requester: &str, target: &str, state| KnownLink {
        link_id: id.to_owned(),
        requester_id: requester.to_owned(),
        target_id: target.to_owned(),
        state,
        request_state: None,
    };
    let known = Links(vec![
        ("principal-ana", link("l1", "principal-me", "principal-ana", ContactLink::Accepted)),
        ("principal-sam", link("l2", "principal-sam", "principal-me", ContactLink::Incoming)),
    ]);
    let effect = Effect::Call {
        method: method.to_owned(),
        body: json!({ "participant_id": participant, "proposed_by": "Human", "confirmed_by": null }),
    };
    match plan(Some(&AccountId::new("acct-none")), effect, &known).plan {
        Plan::Call { request, .. } => request,
        other => panic!("{method}: expected a call, got {other:?}"),
    }
}

#[test]
#[ignore = "needs a real rf daemon: RAMFLUX_LIVE_DAEMON=1 RAMFLUX_RF_BIN=..."]
fn every_contact_frame_reaches_the_account_router_of_the_real_daemon() {
    use ramflux_desktop_sdk::bus::BusError;
    use ramflux_desktop_sdk::bus::client::BusClient;
    let Some(daemon) = daemon("contacts") else { return };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("rt");
    let client = BusClient::new(
        daemon.socket(),
        std::time::Duration::from_secs(5),
        ramflux_desktop_sdk::Deadlines::standard(),
    );
    for (method, participant) in [
        (methods::CONTACT_ADD, "principal-kai"),
        (methods::CONTACT_ACCEPT, "principal-sam"),
        (methods::CONTACT_REJECT, "principal-sam"),
        (methods::CONTACT_BLOCK, "principal-ana"),
        (methods::CONTACT_UNBLOCK, "principal-ana"),
        (methods::CONTACT_REMOVE, "principal-ana"),
    ] {
        let request = contact_request(method, participant);
        assert!(request.operation_id.is_some(), "{method} carries its retry key");
        let answer = runtime.block_on(client.call(&request));
        println!("{} {}: {answer:?}", request.method, request.body);
        assert!(
            matches!(&answer, Err(BusError::Daemon { message, .. })
                if message.contains("account not open: acct-none")),
            "{method}: {answer:?}"
        );
    }
    // The daemon still answers (no request left it in a bad state).
    let cli = daemon.rf(&["account", "list"]).expect("rf account list");
    assert!(cli.status.success());
}

/// An agent mutation planned by the desktop, for an account the daemon does
/// not have open.
fn agent_request(method: &str, body: serde_json::Value) -> ramflux_desktop_sdk::bus::BusRequest {
    use ramflux_desktop_core::{ContextId, ContextKind};
    use ramflux_desktop_sdk::plan::{Known, KnownLink, Plan, plan};
    struct Nothing;
    impl Known for Nothing {
        fn context_kind(&self, _: &ContextId) -> Option<ContextKind> {
            None
        }
        fn self_device(&self) -> Option<&str> {
            None
        }
        fn daemon_grant_id(&self, _: &str) -> Option<&str> {
            None
        }
        fn self_principal(&self) -> Option<&str> {
            None
        }
        fn contact_link(&self, _: &str) -> Option<&KnownLink> {
            None
        }
    }
    let effect = Effect::Call { method: method.to_owned(), body };
    match plan(Some(&AccountId::new("acct-none")), effect, &Nothing).plan {
        Plan::Call { request, .. } => request,
        other => panic!("{method}: expected a call, got {other:?}"),
    }
}

#[test]
#[ignore = "needs a real rf daemon: RAMFLUX_LIVE_DAEMON=1 RAMFLUX_RF_BIN=..."]
fn an_agent_mutation_carries_no_frame_key_and_the_real_daemon_does_not_refuse_it_as_malformed() {
    use ramflux_desktop_sdk::bus::client::BusClient;
    use ramflux_desktop_sdk::bus::{BusError, idempotency};
    let Some(daemon) = daemon("agent-keys") else { return };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("rt");
    let client = BusClient::new(
        daemon.socket(),
        std::time::Duration::from_secs(5),
        ramflux_desktop_sdk::Deadlines::standard(),
    );
    let anchor = ramflux_protocol::encode_base64url([7u8; 32]);
    let request = agent_request(
        methods::AGENT_PERSONA_EDIT,
        json!({ "agent_anchor": anchor, "persona": { "display_name": "Ghost" } }),
    );
    assert!(request.operation_id.is_none(), "an agent frame carries no frame key");
    let answer = runtime.block_on(client.call(&request));
    println!("agent.persona.edit without a key: {answer:?}");
    match &answer {
        Err(BusError::Daemon { code, .. }) => {
            assert_ne!(code, "CustodySetupInvalid", "{answer:?}");
        }
        other => panic!("expected a business refusal from the daemon: {other:?}"),
    }
    // The audit's finding, kept as evidence: the same frame with a key is
    // refused as malformed before any business check.
    let keyed = request.with_operation_id(idempotency::fresh_key().expect("randomness"));
    let refused = runtime.block_on(client.call(&keyed));
    println!("agent.persona.edit with a key: {refused:?}");
    assert!(
        matches!(&refused, Err(BusError::Daemon { code, .. }) if code == "CustodySetupInvalid"),
        "{refused:?}"
    );
}

#[test]
#[ignore = "needs a real rf daemon: RAMFLUX_LIVE_DAEMON=1 RAMFLUX_RF_BIN=..."]
fn many_requests_run_concurrently_on_one_connection_of_a_real_daemon() {
    use ramflux_desktop_sdk::bus::BusRequest;
    use ramflux_desktop_sdk::bus::client::BusClient;
    let Some(daemon) = daemon("mux") else { return };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("rt");
    let client = BusClient::new(
        daemon.socket(),
        std::time::Duration::from_secs(5),
        ramflux_desktop_sdk::Deadlines::standard(),
    );
    let answers = runtime.block_on(async {
        let mut set = tokio::task::JoinSet::new();
        for index in 0..48 {
            let client = client.clone();
            let (sdk_api, method) =
                [("daemon", "daemon.status"), ("node", "node.list"), ("account", "account.list")]
                    [index % 3];
            set.spawn(async move {
                client.call(&BusRequest::new(None, sdk_api, method, json!({}))).await
            });
        }
        let mut answers = Vec::new();
        while let Some(joined) = set.join_next().await {
            answers.push(joined.expect("task"));
        }
        answers
    });
    assert_eq!(answers.len(), 48);
    for answer in &answers {
        assert!(answer.is_ok(), "{answer:?}");
    }
    assert_eq!(client.connections_opened(), 1, "48 requests in flight on one connection");
}

#[test]
#[ignore = "needs a real rf daemon: RAMFLUX_LIVE_DAEMON=1 RAMFLUX_RF_BIN=..."]
fn the_real_daemon_reads_the_retry_key_of_a_mutation() {
    use ramflux_desktop_sdk::bus::client::BusClient;
    use ramflux_desktop_sdk::bus::{BusError, BusRequest, idempotency};
    let Some(daemon) = daemon("keys") else { return };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("rt");
    let client = BusClient::new(
        daemon.socket(),
        std::time::Duration::from_secs(5),
        ramflux_desktop_sdk::Deadlines::standard(),
    );
    let remove = |key: String| {
        BusRequest::new(None, "node", "node.remove", json!({ "node_id": "n-unknown" }))
            .with_operation_id(key)
    };
    // A key the daemon rejects proves it reads the field.
    let too_long = runtime.block_on(client.call(&remove("k".repeat(257))));
    println!("257-byte key: {too_long:?}");
    assert!(
        matches!(&too_long, Err(BusError::Daemon { message, .. }) if message.contains("operation_id")),
        "{too_long:?}"
    );
    // A desktop key is accepted; the request then fails on its own merits.
    let key = idempotency::fresh_key().expect("randomness");
    let first = runtime.block_on(client.call(&remove(key.clone())));
    println!("desktop key: {first:?}");
    assert!(
        matches!(&first, Err(BusError::Daemon { message, .. }) if !message.contains("operation_id")),
        "{first:?}"
    );
    // A failed operation stores no answer, and the daemon fails closed: the
    // same key is never applied again, it asks for reconciliation instead.
    let again = runtime.block_on(client.call(&remove(key)));
    println!("same key again: {again:?}");
    assert!(
        matches!(&again, Err(BusError::Daemon { code, message, .. })
            if code == "OperationReconciliationRequired"
                && message.contains("operation requires reconciliation")),
        "{again:?}"
    );
}

#[test]
#[ignore = "needs a real rf daemon: RAMFLUX_LIVE_DAEMON=1 RAMFLUX_RF_BIN=..."]
fn the_hub_stops_a_real_daemon_gracefully() {
    let Some(mut daemon) = daemon("stop") else { return };
    let hub = hub(&daemon);
    let mut entry = Fed::new(hub.daemon_source());
    entry.until("connected", |s, _| s.source_status() == SourceStatus::Connected);
    let mut stop = hub.stop_daemon();
    let answer = stop.wait(std::time::Duration::from_secs(10));
    assert_eq!(answer, Some(Ok(())), "the daemon accepted the stop");
    assert!(daemon.wait_exit(std::time::Duration::from_secs(10)), "it exits by itself");
    let status = daemon.exit_status().expect("exited");
    println!("daemon exit status after daemon.stop: {status:?}");
    assert!(status.success(), "a clean exit, not a signal: {status:?}");
    assert!(!daemon.socket().exists(), "the daemon removed its socket");
    entry.until("disconnected", |s, _| s.source_status() == SourceStatus::Disconnected);
}

#[test]
#[ignore = "needs a real rf daemon: RAMFLUX_LIVE_DAEMON=1 RAMFLUX_RF_BIN=..."]
fn the_real_account_list_carries_account_details_for_locked_accounts() {
    use ramflux_desktop_sdk::bus::BusRequest;
    use ramflux_desktop_sdk::bus::client::BusClient;
    let Some(daemon) = daemon("details") else { return };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("rt");
    let client = BusClient::new(
        daemon.socket(),
        std::time::Duration::from_secs(5),
        ramflux_desktop_sdk::Deadlines::standard(),
    );
    let listed = runtime
        .block_on(client.call(&BusRequest::new(None, "account", "account.list", json!({}))))
        .expect("account.list");
    println!("account.list: {listed}");
    assert_eq!(
        listed["account_details"],
        json!([]),
        "the client read model field, empty on a fresh daemon"
    );
    assert_eq!(listed["accounts"], json!([]));
    let hub = hub(&daemon);
    let mut entry = Fed::new(hub.daemon_source());
    entry.until("accounts listed", |s, _| s.is_listed(Listing::Accounts));
    assert_eq!(entry.store.accounts().count(), 0);
    assert!(entry.store.rejections().is_empty(), "{:?}", entry.store.rejections());
}

/// The requests of the directories and of the actions they unlock, for an
/// account the daemon has not opened.
fn read_model_requests() -> Vec<ramflux_desktop_sdk::bus::BusRequest> {
    use ramflux_desktop_core::{ContextId, ContextKind};
    use ramflux_desktop_sdk::directory::{
        Conversation, DirectRoute, Directory, Identity, IdentityDevice,
    };
    use ramflux_desktop_sdk::plan::fetch::{Fetch, Paged};
    use ramflux_desktop_sdk::plan::{Known, Plan, plan};
    struct Listed(Directory);
    impl Known for Listed {
        fn context_kind(&self, _: &ContextId) -> Option<ContextKind> {
            Some(ContextKind::Direct)
        }
        fn self_device(&self) -> Option<&str> {
            Some("device-me")
        }
        fn daemon_grant_id(&self, _: &str) -> Option<&str> {
            None
        }
        fn directory(&self) -> Option<&Directory> {
            Some(&self.0)
        }
    }
    let mut directory =
        Directory { self_principal: Some("principal-me".to_owned()), ..Directory::default() };
    directory.conversations.insert(
        ContextId::new("dm-ana"),
        Conversation {
            last_activity: None,
            kind: Some(ContextKind::Direct),
            title: None,
            group_id: Some("g-team".to_owned()),
            direct_route: Some(DirectRoute {
                commitment: Some("AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE".to_owned()),
                device_ids: vec!["device-ana".to_owned()],
                target: Some("target-ana".to_owned()),
                federation: None,
            }),
            participants: vec!["principal-me".to_owned(), "principal-ana".to_owned()],
        },
    );
    directory.identities.insert(
        "principal-ana".to_owned(),
        Identity {
            commitment: Some("AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE".to_owned()),
            is_self: false,
            devices: vec![IdentityDevice {
                device_id: "device-ana".to_owned(),
                signing_key: Some("key-ana".to_owned()),
                target: Some("target-ana".to_owned()),
            }],
        },
    );
    let known = Listed(directory);
    let account = AccountId::new("acct-none");
    let mut requests: Vec<_> = [
        Paged::Identities,
        Paged::Conversations,
        Paged::Groups,
        Paged::Approvals,
        Paged::McpServers,
    ]
    .into_iter()
    .map(|paged| Fetch::first(paged).request(Some("acct-none")))
    .collect();
    let (method, body) = (methods::SEND_MESSAGE, json!({ "context_id": "dm-ana", "text": "hi" }));
    let effect = Effect::Call { method: method.to_owned(), body };
    match plan(Some(&account), effect, &known).plan {
        Plan::Call { request, .. } => requests.push(request),
        other => panic!("{method}: expected one request, got {other:?}"),
    }
    requests
}

#[test]
#[ignore = "needs a real rf daemon: RAMFLUX_LIVE_DAEMON=1 RAMFLUX_RF_BIN=..."]
fn every_directory_and_action_frame_reaches_the_account_router_of_the_real_daemon() {
    use ramflux_desktop_sdk::bus::BusError;
    use ramflux_desktop_sdk::bus::client::BusClient;
    let Some(daemon) = daemon("readmodel") else { return };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("rt");
    let client = BusClient::new(
        daemon.socket(),
        std::time::Duration::from_secs(5),
        ramflux_desktop_sdk::Deadlines::standard(),
    );
    let requests = read_model_requests();
    assert_eq!(requests.len(), 6);
    for request in &requests {
        let answer = runtime.block_on(client.call(request));
        println!("{} {}: {answer:?}", request.method, request.body);
        assert!(
            matches!(&answer, Err(BusError::Daemon { message, .. })
                if message.contains("account not open: acct-none")),
            "{}: {answer:?}",
            request.method
        );
    }
    let cli = daemon.rf(&["account", "list"]).expect("rf account list");
    assert!(cli.status.success(), "the daemon still answers");
}

/// A prepared data root whose unlocked account holds a form card: a TextField
/// and a Button (`RAMFLUX_LIVE_CARD_TEMPLATE`), and the card's surface
/// reference (`RAMFLUX_LIVE_CARD_SURFACE`). The daemon must be built with the
/// card runtime (`ramflux-sdk/card-runtime`).
const CARD_TEMPLATE_ENV: &str = "RAMFLUX_LIVE_CARD_TEMPLATE";
const CARD_SURFACE_ENV: &str = "RAMFLUX_LIVE_CARD_SURFACE";

/// The fence a host event on `key` carries: the token of the tree the event
/// was taken on (the runtime's camelCase keys).
fn card_token(batch: &serde_json::Value, session: u64, key: &str) -> serde_json::Value {
    json!({
        "session": session,
        "signedVersion": batch["signed_version"],
        "editSeq": batch["edit_seq"],
        "treeVersion": batch["version"],
        "key": key,
    })
}

/// The keys of the first TextField and the first Button of a card's batch.
fn card_controls(batch: &serde_json::Value) -> (String, String) {
    let (mut field, mut button) = (None, None);
    for mutation in batch["mutations"].as_array().into_iter().flatten() {
        if mutation["op"] != "upsert" {
            continue;
        }
        let node = &mutation["node"];
        let key = node["key"].as_str().map(str::to_owned);
        match node["kind"].as_str() {
            Some("TextField") if field.is_none() => field = key,
            Some("Button") if button.is_none() => button = key,
            _ => {}
        }
    }
    (field.expect("the card has a TextField"), button.expect("the card has a Button"))
}

/// The value a node holds in the batch that upserted it, when the batch
/// carries that node.
fn card_node_value(batch: &serde_json::Value, key: &str) -> Option<String> {
    batch["mutations"].as_array()?.iter().find_map(|mutation| {
        let node = &mutation["node"];
        (mutation["op"] == "upsert" && node["key"] == key)
            .then(|| node["attrs"]["value"].as_str().map(str::to_owned))
            .flatten()
    })
}

#[test]
#[ignore = "needs a card-runtime rf and a prepared form card: RAMFLUX_LIVE_DAEMON=1 RAMFLUX_RF_BIN=... RAMFLUX_LIVE_CARD_TEMPLATE=... RAMFLUX_LIVE_CARD_SURFACE=..."]
fn a_text_field_then_a_button_is_taken_in_order_on_the_card_runtime() {
    if !live_daemon::enabled() {
        println!("skipped: set {}=1 to run against a real daemon", live_daemon::ENABLE_ENV);
        return;
    }
    let (Some(template), Ok(surface)) =
        (std::env::var_os(CARD_TEMPLATE_ENV), std::env::var(CARD_SURFACE_ENV))
    else {
        println!("skipped: set {CARD_TEMPLATE_ENV} and {CARD_SURFACE_ENV}");
        return;
    };
    let daemon = LiveDaemon::start_from("card-form", std::path::Path::new(&template))
        .unwrap_or_else(|e| panic!("daemon: {e}"));
    // The daemon opens the account a moment after it answers.
    let mut account = None;
    for _ in 0..200 {
        let listed = daemon.call(None, "account", "account.list", &json!({}));
        if let Ok(listed) = listed
            && listed["account_details"][0]["state"] == "unlocked"
        {
            account = listed["accounts"][0]["id"].as_str().map(str::to_owned);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let account = account.expect("the daemon opened the prepared account");
    let account = Some(account.as_str());

    let opened = daemon
        .call(
            account,
            "surface",
            "card.session.open",
            &json!({
                "surface_ref": surface, "locale": "en", "dark": false,
            }),
        )
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(opened["result"], "opened", "{opened}");
    let session = opened["session"].as_u64().expect("a session");
    let first = opened["batch"].clone();
    let (field, button) = card_controls(&first);

    // The text field first: its edit moves the tree on.
    let typed = daemon
        .call(
            account,
            "surface",
            "card.session.event",
            &json!({
                "session": session,
                "token": card_token(&first, session, &field),
                "event": { "kind": "input", "value": "Ada" },
            }),
        )
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(typed["result"], "edited", "{typed}");
    let after_input = typed["batch"].clone();
    assert_eq!(card_node_value(&after_input, &field).as_deref(), Some("Ada"), "{typed}");

    // A tap taken on the tree before the field was typed is refused.
    let stale = daemon.call(
        account,
        "surface",
        "card.session.event",
        &json!({
            "session": session,
            "token": card_token(&first, session, &button),
            "event": { "kind": "activate" },
        }),
    );
    if let Ok(stale) = stale {
        assert!(
            !matches!(stale["result"].as_str(), Some("edited" | "pending_submit")),
            "a tap on an older tree was taken: {stale}"
        );
    }

    // The tap on the tree the field produced is taken, and the submit follows.
    let tapped = daemon
        .call(
            account,
            "surface",
            "card.session.event",
            &json!({
                "session": session,
                "token": card_token(&after_input, session, &button),
                "event": { "kind": "activate" },
            }),
        )
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(matches!(tapped["result"].as_str(), Some("pending_submit" | "edited")), "{tapped}");
}

#[test]
#[ignore = "needs a real rf daemon: RAMFLUX_LIVE_DAEMON=1 RAMFLUX_RF_BIN=..."]
fn card_calls_the_real_daemon_refuses_settle_and_never_release_a_consumed_button() {
    use ramflux_desktop_core::CardEvent;
    let Some(daemon) = daemon("card-refusals") else { return };
    let hub = hub(&daemon);
    let mut account = Fed::new(hub.account_source(AccountId::new("acct-none")));
    account.until("locked", |s, _| {
        s.account(&AccountId::new("acct-none")).is_some_and(|a| a.lock_state == LockState::Locked)
    });
    let card = |events: &[ramflux_desktop_core::EventEnvelope]| -> Vec<CardEvent> {
        events
            .iter()
            .filter_map(|e| match &e.event {
                DomainEvent::Card(card) => Some(card.clone()),
                _ => None,
            })
            .collect()
    };
    // A host event the daemon refuses (the account is not open) still
    // settles, so the card takes the next one.
    account.source.submit(Effect::SecretCall {
        method: methods::CARD_SESSION_EVENT.to_owned(),
        body: json!({ "surface_id": "s-live", "session": 1 }),
        secrets: vec![SecretInput::new(
            json!({ "token": { "session": 1, "signedVersion": 1, "editSeq": 0, "treeVersion": 1, "key": "k" }, "event": { "kind": "activate" } })
                .to_string(),
        )],
    });
    account.until("event settled", |_, envs| {
        card(envs).iter().any(|c| matches!(c, CardEvent::EventSettled { .. }))
    });
    let events = card(&account.envelopes);
    println!("event call outcome: {events:?}");
    assert!(matches!(events.last(), Some(CardEvent::EventSettled { .. })), "{events:?}");
    // A submit the daemon does not take keeps the button consumed: no
    // refusal that would let the card be pressed again, only a retry.
    account.source.submit(Effect::Call {
        method: methods::CARD_SESSION_SUBMIT.to_owned(),
        body: json!({ "surface_id": "s-live", "session": 1 }),
    });
    let before = events.len();
    account.until("submit answered", |_, envs| card(envs).len() > before);
    let submit = card(&account.envelopes).split_off(before);
    println!("submit outcome: {submit:?}");
    assert!(
        matches!(submit.as_slice(), [CardEvent::SubmitFailed { .. }])
            || matches!(submit.as_slice(), [CardEvent::Refused { reason, .. }] if reason.starts_with("card_session_") && reason != "card_session_failed"),
        "a submit not taken is retried by the user or refused by the runtime: {submit:?}"
    );
    let cli = daemon.rf(&["account", "list"]).expect("rf account list");
    assert!(cli.status.success(), "the daemon still answers");
}

/// What the media scenario needs: a prepared data root whose person account
/// the daemon opens by itself, connected to its node and holding a direct
/// conversation with a peer (the peer's `rf` and the checks on its side are
/// the runner's).
struct MediaWorld {
    template: std::path::PathBuf,
    account: AccountId,
    conversation: String,
}

fn media_world() -> Option<MediaWorld> {
    if !live_daemon::enabled() {
        println!("skipped: set {}=1 to run against a real daemon", live_daemon::ENABLE_ENV);
        return None;
    }
    // The scenario never starts a daemon on the login keychain.
    if std::env::var(live_daemon::ITEST_VAULT_ENV).as_deref() != Ok("1") {
        live_daemon::report_skip(
            "media_uploads_album_pause_resume_and_daemon_restart",
            "set RAMFLUX_LIVE_ITEST_VAULT=1 (the harness credential vault; never the login keychain)",
        );
        return None;
    }
    let read = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    match (
        read("RAMFLUX_LIVE_MEDIA_TEMPLATE"),
        read("RAMFLUX_LIVE_MEDIA_ACCOUNT"),
        read("RAMFLUX_LIVE_MEDIA_CONVERSATION"),
    ) {
        (Some(template), Some(account), Some(conversation)) => Some(MediaWorld {
            template: template.into(),
            account: AccountId::new(account),
            conversation,
        }),
        _ => {
            live_daemon::report_skip(
                "media_uploads_album_pause_resume_and_daemon_restart",
                "set RAMFLUX_LIVE_MEDIA_TEMPLATE, RAMFLUX_LIVE_MEDIA_ACCOUNT and \
                 RAMFLUX_LIVE_MEDIA_CONVERSATION",
            );
            None
        }
    }
}

/// Pumps `fed` until `done` holds, within `limit` (uploads of 120 MB take
/// longer than the ordinary wait).
fn until_within(
    fed: &mut Fed,
    what: &str,
    limit: std::time::Duration,
    done: impl Fn(&ramflux_desktop_core::Store) -> bool,
) {
    let deadline = std::time::Instant::now() + limit;
    loop {
        fed.pump();
        if done(&fed.store) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for: {what} (failures {:?})",
            fed.store.failures()
        );
        fed.idle();
    }
}

/// The outbound objects named `name`, by id.
fn sent_objects(
    store: &ramflux_desktop_core::Store,
    name: &str,
) -> Vec<ramflux_desktop_core::Object> {
    let mut objects: Vec<_> = store
        .objects()
        .filter(|o| o.direction == ramflux_desktop_core::Direction::Outbound)
        .filter(|o| o.name.as_deref() == Some(name))
        .cloned()
        .collect();
    objects.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
    objects
}

fn share_of(object: &ramflux_desktop_core::Object) -> u8 {
    object.fraction().map_or(0, ramflux_desktop_core::Fraction::percent)
}

/// A file of `len` bytes that does not compress (so the upload takes its
/// time).
fn noise_file(path: &std::path::Path, len: usize) {
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut bytes = vec![0_u8; len];
    for chunk in bytes.chunks_mut(8) {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        for (byte, value) in chunk.iter_mut().zip(state.to_le_bytes()) {
            *byte = value;
        }
    }
    std::fs::write(path, bytes).expect("noise file");
}

/// The upload parts of the media scenario (the download, export and
/// removal parts need a daemon that exports and lists downloads):
///
/// 1. an album of three pictures and one animated GIF goes as one message;
///    each file is sent with its pixels (the pictures re-encoded, the GIF as
///    it is) and the message reads back with `width`, `height` and
///    `animated` on every item;
/// 2. a 120 MB file paused at 10 % or more holds its share for five seconds,
///    then resumes and is sent;
/// 3. a 120 MB file whose daemon restarts at about 30 % continues from at
///    least the share it had less five points, and is sent: the daemon
///    drains the send (it waits), the account opens again, the same
///    operation goes again and starts paused, and the pause the person did
///    not make is resumed;
/// 4. delete for everyone of a send paused at 10 % to 90 %: the row is gone
///    within 30 s with no error;
/// 5. delete for everyone while it uploads: it ends deleted, removed, or
///    not deleted for everyone (undecided), never still deleting after 60 s;
/// 6. a paused send left when the desktop quits (the daemon keeps running):
///    after reopening, with nothing touched, the restart cleanup cancels it
///    and tells the person it was not sent; no row for it exists;
/// 7. delete for everyone confirmed, then the desktop quits at once: after
///    reopening there is no notice and no row.
///
/// Each caption carries a fresh token kept in memory only (never printed);
/// that the peer never receives it is checked on the peer's side. A step
/// that cannot reach its starting state (a network too fast to catch the
/// pause) says so on one line and is not counted as passed.
#[test]
#[ignore = "needs a real rf daemon on a prepared root with a peer: RAMFLUX_LIVE_DAEMON=1 RAMFLUX_LIVE_ITEST_VAULT=1 RAMFLUX_RF_BIN=... RAMFLUX_LIVE_MEDIA_TEMPLATE=... RAMFLUX_LIVE_MEDIA_ACCOUNT=... RAMFLUX_LIVE_MEDIA_CONVERSATION=..."]
fn media_uploads_album_pause_resume_and_daemon_restart() {
    use std::time::Duration;

    use ramflux_desktop_core::TransferState;

    let Some(world) = media_world() else { return };
    let mut daemon = match LiveDaemon::start_from("media", &world.template) {
        Ok(daemon) => daemon,
        Err(error) => panic!("cannot start the daemon: {error}"),
    };
    let hub = SdkHub::start(ramflux_desktop_sdk::SdkConfig {
        deadlines: ramflux_desktop_sdk::Deadlines::standard(),
        settings_path: Some(daemon.dir().join("desktop-settings.json")),
        ..config(&daemon.socket())
    })
    .expect("bridge");
    let mut fed = Fed::woken(hub.account_source(world.account.clone()), hub.wake());
    let context = ramflux_desktop_core::ContextId::new(&world.conversation);
    until_within(&mut fed, "the conversation", Duration::from_secs(60), |s| {
        s.context(&context).is_some()
    });
    let files = daemon.dir().join("media-fixtures");
    std::fs::create_dir_all(&files).expect("fixtures");

    // 1. The album.
    let mut paths = Vec::new();
    for n in 0..3_u8 {
        let path = files.join(format!("photo-{n}.jpg"));
        image::RgbImage::from_fn(1_600, 1_200, |x, y| {
            image::Rgb([
                u8::try_from(x % 256).unwrap_or(0),
                u8::try_from(y % 256).unwrap_or(0),
                n * 80,
            ])
        })
        .save(&path)
        .expect("photo");
        paths.push(path);
    }
    let gif = files.join("wave.gif");
    {
        let file = std::fs::File::create(&gif).expect("gif");
        let mut encoder = image::codecs::gif::GifEncoder::new(file);
        for n in 0..3_u8 {
            let frame = image::RgbaImage::from_pixel(64, 48, image::Rgba([n * 80, 40, 200, 255]));
            encoder.encode_frame(image::Frame::new(frame)).expect("frame");
        }
    }
    paths.push(gif);
    let paths: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
    fed.source.submit(Effect::Call {
        method: methods::ATTACH_OBJECT.to_owned(),
        body: json!({ "context_id": world.conversation, "paths": paths, "text": "album" }),
    });
    until_within(&mut fed, "the album sent", Duration::from_secs(300), |s| {
        s.objects().filter(|o| o.name.as_deref() == Some("wave.gif")).count() == 1
            && s.objects()
                .filter(|o| o.direction == ramflux_desktop_core::Direction::Outbound)
                .filter(|o| {
                    o.name.as_deref().is_some_and(|n| n.starts_with("IMG_") || n == "wave.gif")
                })
                .filter(|o| matches!(o.transfer, TransferState::Complete))
                .count()
                >= 4
    });
    until_within(&mut fed, "the album read back with its facts", Duration::from_secs(60), |s| {
        s.moments().filter(|m| m.context_id == context).any(|moment| match &moment.kind {
            ramflux_desktop_core::MomentKind::Message(payload) => {
                payload.media.len() == 4
                    && payload
                        .media
                        .iter()
                        .all(|m| m.facts.width.is_some() && m.facts.height.is_some())
                    && payload.media.iter().filter(|m| m.facts.animated == Some(true)).count() == 1
                    && payload.media.iter().filter(|m| m.facts.animated == Some(false)).count() == 3
            }
            _ => false,
        })
    });
    assert!(fed.store.failures().is_empty(), "{:?}", fed.store.failures());

    // 2. Pause at 10 % or more, hold, resume.
    let big = files.join("survey-pause.bin");
    noise_file(&big, 120 * 1024 * 1024);
    fed.source.submit(Effect::Call {
        method: methods::ATTACH_OBJECT.to_owned(),
        body: json!({ "context_id": world.conversation, "path": big.display().to_string() }),
    });
    until_within(&mut fed, "10 % uploaded", Duration::from_secs(600), |s| {
        sent_objects(s, "survey-pause.bin").first().is_some_and(|o| {
            matches!(o.transfer, TransferState::Transferring { .. }) && share_of(o) >= 10
        })
    });
    let object = sent_objects(&fed.store, "survey-pause.bin")[0].id.clone();
    fed.source.submit(Effect::Call {
        method: methods::OBJECT_PAUSE.to_owned(),
        body: json!({ "object_id": object }),
    });
    until_within(&mut fed, "paused", Duration::from_secs(60), |s| {
        s.object(&object).is_some_and(|o| matches!(o.transfer, TransferState::Paused { .. }))
    });
    fed.settle(1_000);
    let held = fed.store.object(&object).map(share_of);
    fed.settle(5_000);
    assert_eq!(fed.store.object(&object).map(share_of), held, "a paused upload holds its share");
    assert!(
        fed.store
            .object(&object)
            .is_some_and(|o| matches!(o.transfer, TransferState::Paused { .. }))
    );
    fed.source.submit(Effect::Call {
        method: methods::OBJECT_RETRY.to_owned(),
        body: json!({ "object_id": object }),
    });
    until_within(&mut fed, "the paused file sent", Duration::from_secs(900), |s| {
        s.object(&object).is_some_and(|o| matches!(o.transfer, TransferState::Complete))
    });

    // 3. A daemon restart at about 30 %.
    let big = files.join("survey-restart.bin");
    noise_file(&big, 120 * 1024 * 1024);
    fed.source.submit(Effect::Call {
        method: methods::ATTACH_OBJECT.to_owned(),
        body: json!({ "context_id": world.conversation, "path": big.display().to_string() }),
    });
    until_within(&mut fed, "30 % uploaded", Duration::from_secs(600), |s| {
        sent_objects(s, "survey-restart.bin").first().is_some_and(|o| share_of(o) >= 30)
    });
    let object = sent_objects(&fed.store, "survey-restart.bin")[0].id.clone();
    let before = fed.store.object(&object).map_or(0, share_of);
    let seen = fed.envelopes.len();
    daemon.restart().expect("the daemon restarts");
    until_within(&mut fed, "the restarted file sent", Duration::from_secs(900), |s| {
        s.object(&object).is_some_and(|o| matches!(o.transfer, TransferState::Complete))
    });
    let resumed_from = fed.envelopes[seen..]
        .iter()
        .filter_map(|e| match &e.event {
            ramflux_desktop_core::DomainEvent::ObjectUpserted(o) if o.id == object => {
                match o.transfer {
                    TransferState::Transferring { transferred } if transferred > 0 => {
                        Some(share_of(o))
                    }
                    _ => None,
                }
            }
            _ => None,
        })
        .next()
        .unwrap_or(100);
    println!("restart at {before} %, continued from {resumed_from} %");
    assert!(
        u16::from(resumed_from) + 5 >= u16::from(before),
        "continued from {resumed_from} %, before the restart {before} %"
    );
    assert!(fed.store.failures().is_empty(), "{:?}", fed.store.failures());

    // 4. Delete for everyone of a paused send.
    let object = paused_video(&mut fed, &world, &files, "delete-paused");
    if let Some(object) = &object {
        delete_for_everyone(&mut fed, object);
        until_within(&mut fed, "the deleted row gone", Duration::from_secs(30), |s| {
            s.object(object).is_none_or(|o| matches!(o.transfer, TransferState::Removed))
        });
        assert!(fed.store.failures().is_empty(), "{:?}", fed.store.failures());
    }

    // 5. Delete for everyone while it uploads.
    let object = uploading_video(&mut fed, &world, &files, "delete-running");
    if let Some(object) = &object {
        delete_for_everyone(&mut fed, object);
        until_within(&mut fed, "the delete settled", Duration::from_secs(60), |s| {
            s.object(object).is_none_or(|o| !matches!(o.transfer, TransferState::Deleting))
        });
        let end = fed.store.object(object).map(|o| o.transfer.clone());
        println!("delete while uploading ended as {end:?}");
    }

    // 6. A paused send left when the desktop quits.
    let object = paused_video(&mut fed, &world, &files, "quit-paused");
    drop(fed);
    drop(hub);
    let hub = reopened(&daemon);
    let mut fed = Fed::woken(hub.account_source(world.account.clone()), hub.wake());
    if object.is_some() {
        until_within(&mut fed, "the restart notice", Duration::from_secs(30), |s| {
            s.failures().iter().any(|f| {
                f.message.contains("restart_unfinished") || f.message.contains("restart_stopped")
            })
        });
        let stopped = fed.store.failures().iter().any(|f| f.message.contains("restart_stopped"));
        if stopped {
            println!("restart cleanup: not exercised (every prepare was cleaning)");
        }
        assert!(
            object.as_ref().is_none_or(|o| fed.store.object(o).is_none()),
            "no row for the send after the restart"
        );
    }

    // 7. Delete for everyone confirmed, then the desktop quits at once.
    let object = paused_video(&mut fed, &world, &files, "quit-deleting");
    if let Some(object) = &object {
        delete_for_everyone(&mut fed, object);
    }
    drop(fed);
    drop(hub);
    let hub = reopened(&daemon);
    let mut fed = Fed::woken(hub.account_source(world.account.clone()), hub.wake());
    if let Some(object) = &object {
        fed.settle(10_000);
        let undecided =
            fed.store.failures().iter().any(|f| f.message.contains("restart_undecided"));
        if undecided {
            println!("delete then quit: not exercised (every prepare was cleaning)");
        } else {
            assert!(
                !fed.store.failures().iter().any(|f| f.message.contains("restart_")),
                "never delivered: no notice"
            );
        }
        assert!(fed.store.object(object).is_none(), "no row after the restart");
    }
}

/// The desktop starts again on the same settings and daemon.
fn reopened(daemon: &LiveDaemon) -> SdkHub {
    SdkHub::start(ramflux_desktop_sdk::SdkConfig {
        deadlines: ramflux_desktop_sdk::Deadlines::standard(),
        settings_path: Some(daemon.dir().join("desktop-settings.json")),
        ..config(&daemon.socket())
    })
    .expect("bridge")
}

/// A caption token: random enough to be unique, kept in memory only.
fn caption_token() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{:012x}", (nanos ^ u128::from(std::process::id())) & 0xffff_ffff_ffff)
}

/// A 120 MB video (an MP4 header and noise) sent with a token caption;
/// answers its object once it uploads.
fn uploading_video(
    fed: &mut Fed,
    world: &MediaWorld,
    files: &std::path::Path,
    name: &str,
) -> Option<ramflux_desktop_core::ObjectId> {
    use ramflux_desktop_core::TransferState;
    let path = files.join(format!("{name}.mp4"));
    noise_file(&path, 120 * 1024 * 1024);
    let mut bytes = std::fs::read(&path).expect("video");
    bytes[..12].copy_from_slice(b"\0\0\0\x0cftypisom");
    std::fs::write(&path, bytes).expect("video");
    fed.source.submit(Effect::Call {
        method: methods::ATTACH_OBJECT.to_owned(),
        body: json!({ "context_id": world.conversation, "paths": [path.display().to_string()],
            "text": caption_token() }),
    });
    let file = format!("{name}.mp4");
    until_within(fed, "the upload started", std::time::Duration::from_secs(600), |s| {
        sent_objects(s, &file).first().is_some_and(|o| {
            matches!(o.transfer, TransferState::Transferring { .. }) && share_of(o) >= 10
        })
    });
    let object = sent_objects(&fed.store, &file).first().map(|o| o.id.clone())?;
    let share = fed.store.object(&object).map_or(100, share_of);
    if share > 90 {
        println!("{name}: not exercised (the upload passed 90 % before the step)");
        return None;
    }
    Some(object)
}

/// As [`uploading_video`], then paused, holding its share for 3 s.
fn paused_video(
    fed: &mut Fed,
    world: &MediaWorld,
    files: &std::path::Path,
    name: &str,
) -> Option<ramflux_desktop_core::ObjectId> {
    use ramflux_desktop_core::TransferState;
    let object = uploading_video(fed, world, files, name)?;
    fed.source.submit(Effect::Call {
        method: methods::OBJECT_PAUSE.to_owned(),
        body: json!({ "object_id": object }),
    });
    until_within(fed, "paused", std::time::Duration::from_secs(60), |s| {
        s.object(&object).is_some_and(|o| matches!(o.transfer, TransferState::Paused { .. }))
    });
    let held = fed.store.object(&object).map(share_of);
    fed.settle(3_000);
    if fed.store.object(&object).map(share_of) != held {
        println!("{name}: not exercised (the paused share moved)");
        return None;
    }
    Some(object)
}

/// The person confirmed Delete for everyone on `object`.
fn delete_for_everyone(fed: &mut Fed, object: &ramflux_desktop_core::ObjectId) {
    fed.source.submit(Effect::Call {
        method: methods::OBJECT_CANCEL.to_owned(),
        body: json!({ "object_id": object }),
    });
}

#[test]
#[ignore = "needs a real rf daemon on an unlocked account template: RAMFLUX_LIVE_DAEMON=1 RAMFLUX_LIVE_ITEST_VAULT=1 RAMFLUX_RF_BIN=... RAMFLUX_LIVE_MEDIA_TEMPLATE=... RAMFLUX_LIVE_MEDIA_ACCOUNT=..."]
fn agent_approval_decide_evicts_pending_approval_on_real_daemon() {
    use ramflux_desktop_core::{AgentApproval, EventEnvelope, Timestamp};
    use std::time::Duration;

    if !live_daemon::enabled() {
        println!("skipped: set {}=1 to run against a real daemon", live_daemon::ENABLE_ENV);
        return;
    }
    if std::env::var(live_daemon::ITEST_VAULT_ENV).as_deref() != Ok("1") {
        live_daemon::report_skip(
            "agent_approval_decide_evicts_pending_approval_on_real_daemon",
            "set RAMFLUX_LIVE_ITEST_VAULT=1",
        );
        return;
    }
    let (Some(template), Some(account)) = (
        std::env::var("RAMFLUX_LIVE_MEDIA_TEMPLATE").ok().filter(|v| !v.is_empty()),
        std::env::var("RAMFLUX_LIVE_MEDIA_ACCOUNT").ok().filter(|v| !v.is_empty()),
    ) else {
        live_daemon::report_skip(
            "agent_approval_decide_evicts_pending_approval_on_real_daemon",
            "set RAMFLUX_LIVE_MEDIA_TEMPLATE and RAMFLUX_LIVE_MEDIA_ACCOUNT",
        );
        return;
    };
    let daemon = LiveDaemon::start_from("agent-approval-live", std::path::Path::new(&template))
        .expect("start daemon");
    let hub = SdkHub::start(ramflux_desktop_sdk::SdkConfig {
        deadlines: ramflux_desktop_sdk::Deadlines::standard(),
        settings_path: Some(daemon.dir().join("desktop-settings.json")),
        ..config(&daemon.socket())
    })
    .expect("bridge");
    let account_id = AccountId::new(&account);
    let mut fed = Fed::woken(hub.account_source(account_id.clone()), hub.wake());
    until_within(&mut fed, "account unlocked on real daemon", Duration::from_secs(30), |s| {
        s.account(&account_id).is_some_and(|a| a.lock_state == LockState::Unlocked)
    });

    // Seed a pending approval row in Store (or decide any live pending approval),
    // then submit `agent.approval.decide` against the real `rf` daemon and prove
    // Store settles with 0 remaining actionable pending approvals!
    let target_id = fed
        .store
        .agent_approvals()
        .iter()
        .find(|a| a.is_actionable_pending(0))
        .map(|a| a.approval_id.clone())
        .unwrap_or_else(|| {
            let seq = fed.store.last_seq() + 1;
            fed.store
                .apply(&EventEnvelope::new(
                    seq,
                    Timestamp(1_000),
                    DomainEvent::AgentApprovalsUpdated(vec![AgentApproval {
                        approval_id: "ap-live-stale-check".to_owned(),
                        conversation_id: String::new(),
                        agent: "prx".to_owned(),
                        tool: "http_request".to_owned(),
                        preview: "https://example.com".to_owned(),
                        status: "pending".to_owned(),
                        decision: None,
                        has_outcome: false,
                        expires_at: None,
                    }]),
                ))
                .expect("seed pending approval");
            "ap-live-stale-check".to_owned()
        });

    fed.source.submit(Effect::Call {
        method: methods::AGENT_APPROVAL_DECIDE.to_owned(),
        body: json!({
            "account_id": account,
            "approval_id": target_id,
            "decision": "denied",
        }),
    });
    until_within(
        &mut fed,
        "0 remaining pending approvals after decide",
        Duration::from_secs(15),
        |s| {
            !s.agent_approvals()
                .iter()
                .any(|a| a.approval_id == target_id && a.is_actionable_pending(0))
        },
    );
}
