// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Policy for reveals, revocations, objects, entry intents and settings.

mod common;

use common::*;
use ramflux_desktop_core::*;

const NOW: Timestamp = Timestamp(100);

fn tapped(intent: Intent) -> Intent {
    intent.confirmed_by_human(ConfirmationIssuer::new().issue_tap())
}

fn node(id: &str, pin_source: PinSource, confirmed: bool) -> Node {
    Node {
        id: NodeId::new(id),
        endpoints: vec!["quic://node.example.test:7443".to_owned()],
        fingerprint: Some("SHA256:aa".to_owned()),
        public_key: Some("key-aa".to_owned()),
        key_changed: false,
        discovery_url: None,
        pin_source,
        health: NodeHealth::Unknown,
        capabilities: Vec::new(),
        expires_at: None,
        confirmed,
        builtin: false,
        enabled: true,
        is_default: false,
        probe: None,
    }
}

fn object(id: &str, direction: Direction, transfer: TransferState) -> Object {
    Object {
        mime: None,
        local_path: None,
        playable: false,
        safe_open: false,
        id: ObjectId::new(id),
        name: Some(format!("{id}.bin")),
        size: Some(10),
        direction,
        transfer,
        saved_to: None,
        preview: None,
    }
}

fn store() -> Store {
    let mut feed = Feed::new();
    feed.ok(
        1,
        DomainEvent::ParticipantUpserted(participant(
            "p-agent",
            ParticipantKind::Agent,
            "Orbit",
            false,
        )),
    );
    feed.ok(1, DomainEvent::ContextUpserted(context("c-1", false)));
    let masked = MomentKind::PrivacyReveal(PrivacyRevealPayload {
        label: "Account number".to_owned(),
        revealed: None,
        content: None,
    });
    feed.ok(2, added(moment("m-mask", "c-1", 2, masked, Lifecycle::Pending)));
    feed.ok(3, DomainEvent::NodeUpserted(node("n-home", PinSource::Invite, true)));
    feed.ok(3, DomainEvent::NodeUpserted(node("n-tofu", PinSource::Manual, false)));
    feed.ok(3, DomainEvent::NodeUpserted(node("n-invite", PinSource::Invite, false)));
    feed.ok(
        4,
        DomainEvent::AccountUpdated(Account {
            id: AccountId::new("a-1"),
            label: "Personal".to_owned(),
            kind: AccountKind::HumanInteractive,
            account_anchor: None,
            custodian_account_id: None,
            node_id: Some(NodeId::new("n-home")),
            device_id: None,
            lock_state: LockState::Unlocked,
            self_participant_id: None,
            secure_sessions: ramflux_desktop_core::SecureSessions::Ready,
            networking_session: None,
            networking_custody: None,
            authority_blocked: false,
            networking_failure: None,
            networking_reason: None,
            networking: ramflux_desktop_core::Networking::Live,
        }),
    );
    feed.ok(5, DomainEvent::GrantRequested(grant("g-ok", Risk::Low)));
    feed.ok(
        6,
        DomainEvent::GrantResolved { grant_id: GrantId::new("g-ok"), state: GrantState::Approved },
    );
    feed.ok(
        7,
        DomainEvent::StandingApprovalUpserted(StandingApproval {
            id: StandingApprovalId::new("sa-1"),
            scope: "tool.calendar.read".to_owned(),
            max_risk: Risk::Medium,
            expiry: None,
            uses: 0,
            revoked: false,
        }),
    );
    for (id, this_device) in [("dev-me", true), ("dev-old", false)] {
        feed.ok(
            8,
            DomainEvent::DeviceUpserted(Device {
                id: DeviceId::new(id),
                account_id: AccountId::new("a-1"),
                label: id.to_owned(),
                platform: None,
                linked_at: None,
                this_device,
                is_primary: false,
                revoked: false,
                last_seen: None,
            }),
        );
    }
    feed.ok(
        9,
        DomainEvent::ObjectUpserted(object("o-queued", Direction::Inbound, TransferState::Queued)),
    );
    feed.ok(
        9,
        DomainEvent::ObjectUpserted(object("o-done", Direction::Inbound, TransferState::Complete)),
    );
    feed.ok(
        9,
        DomainEvent::ObjectUpserted(object(
            "o-failed",
            Direction::Outbound,
            TransferState::Failed { reason: "reset".to_owned() },
        )),
    );
    feed.ok(
        9,
        DomainEvent::ObjectUpserted(object(
            "o-sending",
            Direction::Outbound,
            TransferState::Transferring { transferred: 4 },
        )),
    );
    feed.ok(
        9,
        DomainEvent::ObjectUpserted(object(
            "o-preparing",
            Direction::Outbound,
            TransferState::Preparing { fraction: ramflux_desktop_core::Fraction::ZERO },
        )),
    );
    feed.ok(
        9,
        DomainEvent::ObjectUpserted(object(
            "o-paused",
            Direction::Outbound,
            TransferState::Paused { fraction: ramflux_desktop_core::Fraction::of(6, 10) },
        )),
    );
    feed.ok(
        9,
        DomainEvent::ObjectUpserted(object(
            "o-downloading",
            Direction::Inbound,
            TransferState::Transferring { transferred: 4 },
        )),
    );
    feed.ok(
        9,
        DomainEvent::ObjectUpserted(object(
            "o-deleting",
            Direction::Outbound,
            TransferState::Deleting,
        )),
    );
    feed.ok(
        9,
        DomainEvent::ObjectUpserted(object(
            "o-undecided",
            Direction::Outbound,
            TransferState::NotDeleted { undecided: true },
        )),
    );
    feed.ok(
        9,
        DomainEvent::ObjectUpserted(object(
            "o-stopped",
            Direction::Outbound,
            TransferState::SendStopped,
        )),
    );
    let existing_file = std::env::current_exe()
        .expect("current test binary path exists on disk")
        .display()
        .to_string();
    let mut downloaded = object("o-local", Direction::Inbound, TransferState::Complete);
    downloaded.local_path = Some(existing_file);
    downloaded.playable = true;
    feed.ok(9, DomainEvent::ObjectUpserted(downloaded.clone()));
    // Inbound object marked Complete whose cached file vanished from disk.
    let mut missing_done = object("o-done-missing", Direction::Inbound, TransferState::Complete);
    missing_done.local_path = Some("/nonexistent/ramflux-policy-missing-voice.ogg".to_owned());
    feed.ok(9, DomainEvent::ObjectUpserted(missing_done));
    // Inbound object waiting in the download queue (for example offline).
    feed.ok(
        9,
        DomainEvent::ObjectUpserted(object(
            "o-waiting",
            Direction::Inbound,
            TransferState::Waiting,
        )),
    );
    // Declared a video, but its content did not check out.
    let mut labelled = downloaded.clone();
    labelled.id = ObjectId::new("o-labelled");
    labelled.mime = Some("video/mp4".to_owned());
    labelled.playable = false;
    feed.ok(9, DomainEvent::ObjectUpserted(labelled));
    // This device's own playable video.
    let mut own = downloaded.clone();
    own.id = ObjectId::new("o-own");
    own.direction = Direction::Outbound;
    feed.ok(9, DomainEvent::ObjectUpserted(own));
    // This device's own non-video / unverified file.
    let mut own_unplayable = downloaded.clone();
    own_unplayable.id = ObjectId::new("o-own-unplayable");
    own_unplayable.direction = Direction::Outbound;
    own_unplayable.playable = false;
    feed.ok(9, DomainEvent::ObjectUpserted(own_unplayable));
    // Safe non-video attachment (e.g. PDF) verified for opening.
    let mut safe_pdf = downloaded;
    safe_pdf.id = ObjectId::new("o-safe-pdf");
    safe_pdf.name = Some("report.pdf".to_owned());
    safe_pdf.mime = Some("application/pdf".to_owned());
    safe_pdf.playable = false;
    safe_pdf.safe_open = true;
    feed.ok(9, DomainEvent::ObjectUpserted(safe_pdf));
    // Own video sent from another device (not yet downloaded locally).
    feed.ok(
        9,
        DomainEvent::ObjectUpserted(object(
            "o-own-remote",
            Direction::Outbound,
            TransferState::Complete,
        )),
    );
    feed.store
}

fn decide(store: &Store, intent: Intent) -> Result<Effect, IntentError> {
    handle_intent(store, intent, NOW).map(|mut effects| effects.remove(0))
}

fn needs_confirmation(store: &Store, kind: IntentKind) -> bool {
    matches!(decide(store, Intent::human(kind)), Ok(Effect::RequireConfirmation { .. }))
}

#[test]
fn reveals_and_revocations_need_confirmation_and_carry_the_audit_pair() {
    let store = store();
    let kinds = || {
        [
            IntentKind::Reveal { moment_id: MomentId::new("m-mask") },
            IntentKind::RevokeGrant { grant_id: GrantId::new("g-ok") },
            IntentKind::RevokeStandingApproval { approval_id: StandingApprovalId::new("sa-1") },
            IntentKind::RevokeDevice { device_id: DeviceId::new("dev-old") },
        ]
    };
    for kind in kinds() {
        assert!(needs_confirmation(&store, kind));
    }
    for kind in kinds() {
        let effect = decide(&store, tapped(Intent::human(kind))).expect("confirmed intent passes");
        let body = effect.body().expect("call body");
        assert_eq!(body["proposed_by"], "Human");
        assert_eq!(body["confirmed_by"]["gesture"], "Tap");
    }
    assert_eq!(
        decide(
            &store,
            Intent::human(IntentKind::RevokeDevice { device_id: DeviceId::new("dev-me") })
        )
        .err(),
        Some(IntentError::ThisDevice(DeviceId::new("dev-me")))
    );
}

#[test]
fn object_actions_follow_the_transfer_state() {
    let store = store();
    let method = |kind| decide(&store, Intent::human(kind)).map(|e| e.method().map(str::to_owned));
    let pull = |id: &str| IntentKind::PullObject { object_id: ObjectId::new(id) };
    assert_eq!(method(pull("o-queued")), Ok(Some(methods::OBJECT_PULL.to_owned())));
    assert_eq!(method(pull("o-waiting")), Ok(Some(methods::OBJECT_PULL.to_owned())));
    assert_eq!(method(pull("o-own-remote")), Ok(Some(methods::OBJECT_PULL.to_owned())));
    assert_eq!(method(pull("o-done")), Ok(Some(methods::OBJECT_PULL.to_owned())));
    assert_eq!(method(pull("o-done-missing")), Ok(Some(methods::OBJECT_PULL.to_owned())));
    assert!(matches!(method(pull("o-local")), Err(IntentError::TransferState { .. })));
    assert!(matches!(method(pull("o-own")), Err(IntentError::TransferState { .. })));
    let save = IntentKind::SaveObject { object_id: ObjectId::new("o-done"), path: "/tmp/x".into() };
    assert_eq!(method(save), Ok(Some(methods::OBJECT_SAVE.to_owned())));
    let retry = |id: &str| IntentKind::RetryTransfer { object_id: ObjectId::new(id) };
    assert_eq!(method(retry("o-failed")), Ok(Some(methods::OBJECT_RETRY.to_owned())));
    assert!(matches!(method(retry("o-queued")), Err(IntentError::TransferState { .. })));
    // A send pauses while it uploads, and resumes once paused.
    let pause = |id: &str| IntentKind::PauseTransfer { object_id: ObjectId::new(id) };
    assert_eq!(method(pause("o-sending")), Ok(Some(methods::OBJECT_PAUSE.to_owned())));
    assert!(matches!(method(pause("o-paused")), Err(IntentError::TransferState { .. })));
    assert!(matches!(method(pause("o-queued")), Err(IntentError::TransferState { .. })));
    let resume = |id: &str| IntentKind::ResumeTransfer { object_id: ObjectId::new(id) };
    assert_eq!(method(resume("o-paused")), Ok(Some(methods::OBJECT_RETRY.to_owned())));
    assert!(matches!(method(resume("o-sending")), Err(IntentError::TransferState { .. })));
    // Cancelling a send is Delete for everyone, confirmed first, in every
    // phase.
    let cancel = |id: &str| IntentKind::CancelTransfer { object_id: ObjectId::new(id) };
    // A send preparing may have been issued already: Delete for everyone,
    // confirmed first.
    assert!(needs_confirmation(&store, cancel("o-preparing")));
    assert!(needs_confirmation(&store, cancel("o-sending")));
    assert!(needs_confirmation(&store, cancel("o-paused")));
    assert!(matches!(method(cancel("o-done")), Err(IntentError::TransferState { .. })));
    // A delete for everyone at work cannot be cancelled again; one that did
    // not finish is retried, or removed from this device after a confirm.
    assert!(matches!(method(cancel("o-deleting")), Err(IntentError::TransferState { .. })));
    assert_eq!(method(retry("o-undecided")), Ok(Some(methods::OBJECT_RETRY.to_owned())));
    assert!(matches!(method(retry("o-deleting")), Err(IntentError::TransferState { .. })));
    let remove = |id: &str| IntentKind::RemoveTransferLocally { object_id: ObjectId::new(id) };
    assert!(needs_confirmation(&store, remove("o-undecided")));
    assert!(matches!(method(remove("o-sending")), Err(IntentError::TransferState { .. })));
    assert!(matches!(method(remove("o-deleting")), Err(IntentError::TransferState { .. })));
    // A send the client stopped itself: Delete for everyone (confirmed) or
    // Remove from this device; never retried under a new operation.
    assert!(needs_confirmation(&store, cancel("o-stopped")));
    assert!(needs_confirmation(&store, remove("o-stopped")));
    assert!(matches!(method(retry("o-stopped")), Err(IntentError::TransferState { .. })));
    // Opening a complete local playable video (inbound or outbound) in another
    // app is confirmed; nothing else opens: not a file whose content is not a
    // video whatever it was declared, not an incomplete transfer, and not an
    // object with no local path.
    let open = |id: &str| IntentKind::OpenObject { object_id: ObjectId::new(id) };
    assert!(needs_confirmation(&store, open("o-local")));
    assert!(needs_confirmation(&store, open("o-own")));
    assert!(needs_confirmation(&store, open("o-safe-pdf")));
    for refused in ["o-done", "o-labelled", "o-own-unplayable", "o-own-remote", "o-sending"] {
        assert!(
            matches!(method(open(refused)), Err(IntentError::TransferState { .. })),
            "{refused}"
        );
    }
}

/// A download pauses only while the daemon has the download form of the
/// pause: declared unsupported, the pause is refused; once it is not, the
/// running download pauses.
#[test]
fn a_download_pauses_only_behind_the_daemon_download_pause() {
    let pause = || IntentKind::PauseTransfer { object_id: ObjectId::new("o-downloading") };
    let mut feed = Feed::new();
    feed.store = store();
    feed.seq = 10_000;
    let open = decide(&feed.store, Intent::human(pause())).map(|e| e.method().map(str::to_owned));
    assert_eq!(open, Ok(Some(methods::OBJECT_PAUSE.to_owned())), "gate open: the download pauses");
    let unsupported =
        [(methods::OBJECT_PAUSE_DOWNLOAD.to_owned(), "backend.gap.download_pause".to_owned())]
            .into_iter()
            .collect();
    feed.ok(
        10,
        DomainEvent::CapabilitiesUpdated(ramflux_desktop_core::Capabilities {
            unsupported,
            ..ramflux_desktop_core::Capabilities::default()
        }),
    );
    assert!(matches!(
        decide(&feed.store, Intent::human(pause())),
        Err(IntentError::TransferState { .. })
    ));
    // A send still pauses.
    let send = IntentKind::PauseTransfer { object_id: ObjectId::new("o-sending") };
    assert_eq!(
        decide(&feed.store, Intent::human(send)).map(|e| e.method().map(str::to_owned)),
        Ok(Some(methods::OBJECT_PAUSE.to_owned()))
    );
}

#[test]
fn confirming_a_tofu_node_needs_confirmation_and_is_human_only() {
    let store = store();
    let confirm = |id: &str, pin_source| IntentKind::ConfirmNode {
        node_id: NodeId::new(id),
        pin_source,
        operator_key: None,
    };
    assert!(needs_confirmation(&store, confirm("n-tofu", PinSource::Manual)));
    let effect =
        decide(&store, tapped(Intent::human(confirm("n-tofu", PinSource::Manual)))).expect("ok");
    let body = effect.body().expect("body");
    assert_eq!(effect.method(), Some(methods::NODE_CONFIRM));
    assert_eq!(body["fingerprint"], "SHA256:aa");
    assert_eq!(body["confirmed_by"]["gesture"], "Tap");
    assert!(
        !needs_confirmation(&store, confirm("n-invite", PinSource::Invite)),
        "an invite pin is not TOFU"
    );
    assert_eq!(
        decide(&store, Intent::human(confirm("n-invite", PinSource::Manual))).err(),
        Some(IntentError::PinMismatch(NodeId::new("n-invite")))
    );
    assert_eq!(
        decide(&store, Intent::human(confirm("n-home", PinSource::Invite))).err(),
        Some(IntentError::NodeAlreadyConfirmed(NodeId::new("n-home")))
    );
    let by_agent =
        Intent::agent(ParticipantId::new("p-agent"), confirm("n-tofu", PinSource::Manual));
    assert!(matches!(decide(&store, by_agent), Err(IntentError::AgentForbidden(_))));

    // Lead decision 10.8. A first-use pin sends the key the user was shown.
    assert_eq!(body["public_key"], "key-aa");
    let mut feed = Feed::new();
    let changed = Node { key_changed: true, ..node("n-changed", PinSource::Manual, false) };
    let http = Node {
        discovery_url: Some("HTTP://node.example.test".to_owned()),
        ..node("n-http", PinSource::Manual, false)
    };
    feed.ok(1, DomainEvent::NodeUpserted(changed));
    feed.ok(1, DomainEvent::NodeUpserted(http));
    let nodes = feed.store;
    let with_key = |id: &str, key: Option<&str>| IntentKind::ConfirmNode {
        node_id: NodeId::new(id),
        pin_source: PinSource::Operator,
        operator_key: key.map(str::to_owned),
    };
    let refused = |kind| decide(&nodes, tapped(Intent::human(kind))).err();
    // A changed key has no first-use way on, even confirmed.
    assert_eq!(
        refused(confirm("n-changed", PinSource::Manual)),
        Some(IntentError::PinMismatch(NodeId::new("n-changed")))
    );
    // Only an operator key equal to the discovered one: a wrong, blank or
    // missing key is refused.
    for key in [Some("key-bb"), Some("  "), None] {
        assert_eq!(
            refused(with_key("n-changed", key)),
            Some(IntentError::OperatorKeyMismatch(NodeId::new("n-changed"))),
            "{key:?}"
        );
    }
    let pinned = decide(&nodes, tapped(Intent::human(with_key("n-changed", Some(" key-aa ")))))
        .expect("the operator key matches");
    let pinned = pinned.body().expect("body");
    assert_eq!(pinned["pin_source"], "Operator");
    assert_eq!(pinned["operator_key"], "key-aa", "the key is compared and sent trimmed");
    // Plain http is refused on first use, allowed with the operator key.
    assert_eq!(
        refused(confirm("n-http", PinSource::Manual)),
        Some(IntentError::HttpNeedsOperatorKey(NodeId::new("n-http")))
    );
    assert!(refused(with_key("n-http", Some("key-aa"))).is_none());
}

#[test]
fn node_settings_guard_bound_and_default_nodes() {
    let store = store();
    let refuse = |kind| decide(&store, Intent::human(kind)).err();
    assert_eq!(
        refuse(IntentKind::RemoveNode { node_id: NodeId::new("n-home") }),
        Some(IntentError::NodeBound(NodeId::new("n-home")))
    );
    assert_eq!(refuse(IntentKind::RemoveNode { node_id: NodeId::new("n-invite") }), None);
    assert_eq!(
        refuse(IntentKind::SetDefaultNode { node_id: NodeId::new("n-tofu") }),
        Some(IntentError::NodeNotConfirmed(NodeId::new("n-tofu")))
    );
    assert_eq!(refuse(IntentKind::ProbeNode { node_id: NodeId::new("n-home") }), None);
    assert_eq!(
        refuse(IntentKind::AddNode { url: "  ".into() }),
        Some(IntentError::Empty("node address"))
    );
}
