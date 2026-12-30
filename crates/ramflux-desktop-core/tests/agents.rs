// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Named agents (AGENT-IDENTITY-01) in policy and in the store: every step
//! is the owner's, on an unlocked, connected person's account; creation
//! carries both limits and never a host; changes wait for the owner's
//! confirmation; retired agents are read only; the runtime key never
//! reaches a body or a serialized intent.

mod common;

use common::*;
use ramflux_desktop_core::*;
use serde_json::json;

fn account(id: &str, kind: AccountKind, lock: LockState, networking: Networking) -> Account {
    Account {
        id: AccountId::new(id),
        label: id.to_owned(),
        kind,
        account_anchor: None,
        custodian_account_id: None,
        node_id: None,
        device_id: None,
        lock_state: lock,
        self_participant_id: None,
        secure_sessions: SecureSessions::Ready,
        networking_session: None,
        networking_custody: None,
        authority_blocked: false,
        networking_failure: None,
        networking_reason: None,
        networking,
    }
}

fn world() -> Feed {
    let mut feed = Feed::new();
    feed.ok(
        1,
        DomainEvent::CapabilitiesUpdated(Capabilities {
            born_v3_creation: true,
            ..Capabilities::default()
        }),
    );
    feed.ok(
        2,
        DomainEvent::AccountUpdated(account(
            "owner",
            AccountKind::HumanInteractive,
            LockState::Unlocked,
            Networking::Live,
        )),
    );
    feed.ok(
        3,
        DomainEvent::AccountUpdated(account(
            "locked",
            AccountKind::HumanInteractive,
            LockState::Locked,
            Networking::Live,
        )),
    );
    feed
}

fn record(anchor: &str, lifecycle: AgentLifecycle, owner: &str) -> AgentRecord {
    AgentRecord {
        agent_anchor: anchor.into(),
        custodian_anchor: owner.into(),
        persona: AgentPersona {
            name: "Research helper".into(),
            avatar: "preset:spark:teal".into(),
            responsibility: "Reads papers".into(),
        },
        lifecycle,
        access: AgentAccess::owner_only(),
        role: "named".into(),
        base: json!({"id": "base-1"}),
        runtime_name: format!("a_{anchor}"),
        settings: None,
        voice_call_capable: false,
    }
}

fn with_agent(mut feed: Feed, agent: AgentRecord) -> Feed {
    feed.ok(4, DomainEvent::AgentRecordUpdated(Box::new(agent)));
    feed
}

fn decide(store: &Store, kind: IntentKind) -> Result<Vec<Effect>, IntentError> {
    handle_intent(store, Intent::human(kind), Timestamp(10))
}

fn confirmed(kind: IntentKind) -> Intent {
    Intent::human(kind).confirmed_by_human(ConfirmationIssuer::new().issue_tap())
}

fn request() -> AgentCreateRequest {
    AgentCreateRequest {
        persona: AgentPersona {
            name: "Research helper".into(),
            avatar: "preset:spark:teal".into(),
            responsibility: "Reads papers".into(),
        },
        config: AgentConfig {
            provider: "anthropic".into(),
            model: "model-x".into(),
            autonomy: "full".into(),
            tools: AgentTools::None,
            prompt: None,
            max_concurrent_turns: 2,
            max_cost_per_day_cents: 500,
            voice_enabled: false,
            voice_preset: None,
        },
        access: AgentAccess::owner_only(),
    }
}

#[test]
fn an_agent_never_changes_an_agent() {
    let store = world().store;
    let attempt = handle_intent(
        &store,
        Intent::agent(
            ParticipantId::new("p-bot"),
            IntentKind::AgentDelete { agent: "agent-1".into() },
        ),
        Timestamp(10),
    );
    assert!(matches!(attempt, Err(IntentError::UnknownAgent(_) | IntentError::AgentForbidden(_))));
}

#[test]
fn creation_waits_for_the_owner_and_sends_both_limits_and_no_host() {
    let store = world().store;
    let kind = || IntentKind::AgentCreate { owner_id: AccountId::new("owner"), request: request() };
    let unconfirmed = decide(&store, kind()).expect("an unconfirmed create is asked for");
    assert!(matches!(unconfirmed.as_slice(), [Effect::RequireConfirmation { .. }]));

    let effects = handle_intent(&store, confirmed(kind()), Timestamp(10)).expect("create");
    let body = effects[0].body().expect("a call");
    assert_eq!(effects[0].method(), Some("agent.create"));
    assert_eq!(body["confirmed"], true);
    assert_eq!(body["role"], "named");
    assert_eq!(body["config"]["limits"]["max_concurrent_turns"], 2);
    assert_eq!(body["config"]["limits"]["max_cost_per_day_cents"], 500);
    assert_eq!(body["config"]["tools"], json!([]));
    assert!(body.get("host").is_none(), "a host binding is never sent");
}

#[test]
fn a_locked_owner_cannot_create_an_agent() {
    let store = world().store;
    let kind = IntentKind::AgentCreate { owner_id: AccountId::new("locked"), request: request() };
    assert_eq!(
        handle_intent(&store, confirmed(kind), Timestamp(10)).err(),
        Some(IntentError::AgentCustody(AgentCustodyProblem::Locked))
    );
}

#[test]
fn edits_need_a_known_live_agent_and_its_base() {
    let store = world().store;
    let edit =
        || IntentKind::AgentPersonaEdit { agent: "agent-1".into(), persona: request().persona };
    assert_eq!(
        decide(&store, edit()).err(),
        Some(IntentError::AgentRecordUnknown("agent-1".into()))
    );

    let store = with_agent(world(), record("agent-1", AgentLifecycle::Active, "owner")).store;
    let asked = decide(&store, edit()).expect("an unconfirmed edit is asked for");
    assert!(matches!(asked.as_slice(), [Effect::RequireConfirmation { .. }]));
    let effects = handle_intent(&store, confirmed(edit()), Timestamp(10)).expect("edit");
    assert_eq!(effects[0].method(), Some("agent.persona.edit"));
    assert_eq!(effects[0].body().expect("call")["agent_anchor"], "agent-1");

    let mut no_base = record("agent-1", AgentLifecycle::Active, "owner");
    no_base.base = serde_json::Value::Null;
    let store = with_agent(world(), no_base).store;
    let access =
        IntentKind::AgentAccessSet { agent: "agent-1".into(), access: AgentAccess::owner_only() };
    assert_eq!(
        handle_intent(&store, confirmed(access), Timestamp(10)).err(),
        Some(IntentError::AgentRecordBase("agent-1".into()))
    );
}

#[test]
fn retired_agents_are_read_only_and_an_allowlist_needs_humans() {
    let store = with_agent(world(), record("agent-1", AgentLifecycle::Retired, "owner")).store;
    assert_eq!(
        decide(&store, IntentKind::AgentDelete { agent: "agent-1".into() }).err(),
        Some(IntentError::AgentRecordRetired("agent-1".into()))
    );

    let store = with_agent(world(), record("agent-1", AgentLifecycle::Active, "owner")).store;
    let bad_access = AgentAccess {
        dm: AgentAccessMode::Owner,
        group_inviters: AgentAccessMode::Owner,
        allowed_humans: vec!["h-1".into()],
    };
    assert_eq!(
        handle_intent(
            &store,
            confirmed(IntentKind::AgentAccessSet { agent: "agent-1".into(), access: bad_access }),
            Timestamp(10),
        )
        .err(),
        Some(IntentError::AgentAccessInvalid)
    );
}

#[test]
fn runtime_install_needs_a_provider_and_a_key_that_never_serializes() {
    let store = world().store;
    let install = |key: Option<&str>| IntentKind::AgentRuntime {
        action: AgentRuntimeAction::Install,
        provider: "anthropic".into(),
        model: "model-x".into(),
        key: key.map(SecretInput::new),
        nonce: 1,
        confirmed_path: None,
    };
    assert_eq!(
        handle_intent(&store, confirmed(install(None)), Timestamp(10)).err(),
        Some(IntentError::Empty("provider key"))
    );

    let asked = decide(&store, install(Some("sk-test"))).expect("install is asked for first");
    assert!(matches!(asked.as_slice(), [Effect::RequireConfirmation { .. }]));

    let effects =
        handle_intent(&store, confirmed(install(Some("sk-test"))), Timestamp(10)).expect("install");
    match &effects[0] {
        Effect::AgentRuntime { action, provider, key, .. } => {
            assert_eq!(*action, AgentRuntimeAction::Install);
            assert_eq!(provider, "anthropic");
            assert!(key.is_some(), "the key travels in the effect only");
        }
        other => panic!("test: expected a runtime effect, got {other:?}"),
    }
    let serialized = serde_json::to_string(&install(Some("sk-test"))).expect("serialize");
    assert!(!serialized.contains("sk-test"), "a key never serializes");
    assert!(!format!("{:?}", install(Some("sk-test"))).contains("sk-test"), "nor in debug output");
}

#[test]
fn jobs_pause_at_once_and_removal_is_asked_for() {
    let store = with_agent(world(), record("agent-1", AgentLifecycle::Active, "owner")).store;
    let job = |action| IntentKind::AgentJob {
        owner_id: AccountId::new("owner"),
        agent: "agent-1".into(),
        kind: AgentJobKind::Cron,
        id: "job-1".into(),
        action,
    };
    let paused = handle_intent(&store, Intent::human(job(AgentJobAction::Pause)), Timestamp(10))
        .expect("pause");
    assert_eq!(paused[0].method(), Some("agent.job.pause"));
    assert_eq!(paused[0].body().expect("call")["kind"], "cron");
    let removed = decide(&store, job(AgentJobAction::Remove)).expect("remove is asked for");
    assert!(matches!(removed.as_slice(), [Effect::RequireConfirmation { .. }]));
}

#[test]
fn the_jobs_of_an_agent_are_read_without_confirmation() {
    let store = with_agent(world(), record("agent-1", AgentLifecycle::Active, "owner")).store;
    let read = handle_intent(
        &store,
        Intent::human(IntentKind::AgentJobsRefresh { agent: "agent-1".into() }),
        Timestamp(10),
    )
    .expect("the job list is read");
    assert_eq!(read[0].method(), Some("agent.job.list"));
    assert_eq!(read[0].body().expect("call")["agent_anchor"], "agent-1");
    assert!(
        handle_intent(
            &store,
            Intent::human(IntentKind::AgentJobsRefresh { agent: " ".into() }),
            Timestamp(10)
        )
        .is_err(),
        "an empty agent is refused"
    );
}

/// What the stored runtime state becomes when `refusal` answers a runtime
/// action while the runtime was last seen in `held`.
fn state_after_refusal(held: AgentHostState, refusal: AgentRefusal) -> (AgentHostState, bool) {
    let mut feed = world();
    let status = |state, refusal, nonce| {
        DomainEvent::AgentHostUpdated(AgentHostStatus {
            state,
            prx_version: Some("0.1.0".into()),
            refusal,
            state_dir: None,
            applied: false,
            nonce,
            changes_runtime: false,
        })
    };
    feed.ok(100, status(held, None, 1));
    feed.ok(101, status(AgentHostState::Absent, Some(refusal), 2));
    let stored = feed.store.agent_host().expect("a status");
    (stored.state, stored.refusal.is_some())
}

#[test]
fn a_prx_refusal_makes_only_a_running_or_starting_runtime_unreachable() {
    for refusal in [AgentRefusal::PrxUnavailable, AgentRefusal::PrxSpawn] {
        for held in [AgentHostState::Running, AgentHostState::Starting] {
            assert_eq!(
                state_after_refusal(held, refusal.clone()),
                (AgentHostState::Unreachable, true),
                "{held:?} after {refusal:?}"
            );
        }
        // A stopped or stale runtime keeps its state; the refusal is still held.
        for held in [AgentHostState::Stopped, AgentHostState::Stale] {
            assert_eq!(state_after_refusal(held, refusal.clone()), (held, true), "{held:?}");
        }
        // Not installed, or not known: unchanged.
        for held in [AgentHostState::Absent, AgentHostState::Unknown] {
            assert_eq!(state_after_refusal(held, refusal.clone()), (held, true), "{held:?}");
        }
    }
    // A refusal that says nothing about reaching the runtime changes no state.
    assert_eq!(
        state_after_refusal(AgentHostState::Running, AgentRefusal::PrxMissing),
        (AgentHostState::Running, true)
    );
}

fn listed(cursor: &str) -> DomainEvent {
    DomainEvent::AgentsListed { records: Vec::new(), journal_cursor: cursor.into() }
}

#[test]
fn a_listing_keeps_the_cursor_of_its_first_page_and_a_watch_advances_it() {
    let mut feed = world();
    feed.ok(10, listed("c-1"));
    assert_eq!(feed.store.agent_cursor(), Some("c-1"));
    // The later pages of the listing name no cursor.
    feed.ok(11, listed(""));
    feed.ok(12, listed(""));
    assert_eq!(feed.store.agent_cursor(), Some("c-1"));
    // A watch answer advances it.
    feed.ok(13, listed("c-2"));
    assert_eq!(feed.store.agent_cursor(), Some("c-2"));
}

#[test]
fn a_refused_cursor_is_dropped_and_no_watch_goes_out_until_a_listing() {
    let mut feed = world();
    feed.ok(10, listed("c-1"));
    feed.ok(11, DomainEvent::AgentCursorReset);
    assert_eq!(feed.store.agent_cursor(), None);
    let watch =
        handle_intent(&feed.store, Intent::human(IntentKind::AgentWatchRefresh), Timestamp(12));
    assert!(watch.is_err(), "no cursor, no watch: no retry storm");
    feed.ok(13, listed("c-3"));
    assert_eq!(feed.store.agent_cursor(), Some("c-3"));
}

#[test]
fn the_roster_and_the_creation_live_in_the_store() {
    let mut feed = world();
    assert_eq!(feed.store.agent_roster(), AgentRosterState::Loading);
    feed.ok(
        4,
        DomainEvent::AgentsListed {
            records: vec![record("agent-1", AgentLifecycle::Active, "owner")],
            journal_cursor: "c-9".into(),
        },
    );
    assert_eq!(feed.store.agent_roster(), AgentRosterState::Ready);
    assert_eq!(feed.store.agent("agent-1").map(|a| a.lifecycle), Some(AgentLifecycle::Active));
    assert_eq!(feed.store.agent_cursor(), Some("c-9"));
    feed.ok(
        5,
        DomainEvent::AgentCreationUpdated(AgentCreation {
            request_id: "req-1".into(),
            request_hash: "hash-1".into(),
            state: AgentCreationState::from_custody_state("authorization_pending"),
            agent_anchor: None,
            expires_at: Some(1_900_000_000),
        }),
    );
    let creation = feed.store.agent_creation("req-1").expect("the creation is kept");
    assert_eq!(creation.state, AgentCreationState::PendingPhone);
    assert!(!creation.state.is_terminal());
    assert!(AgentCreationState::from_custody_state("unknown_state").is_terminal());
}

#[test]
fn the_jobs_of_an_agent_the_owner_does_not_hold_are_not_touched() {
    let store = world().store;
    let refresh = IntentKind::AgentJobsRefresh { agent: "agent-1".into() };
    assert!(matches!(decide(&store, refresh), Err(IntentError::AgentRecordUnknown(_))));
    let job = IntentKind::AgentJob {
        owner_id: AccountId::new("owner"),
        agent: "agent-1".into(),
        kind: AgentJobKind::Cron,
        id: "job-1".into(),
        action: AgentJobAction::Pause,
    };
    assert!(matches!(decide(&store, job), Err(IntentError::AgentRecordUnknown(_))));
    let retired = with_agent(world(), record("agent-1", AgentLifecycle::Retired, "owner")).store;
    let refresh = IntentKind::AgentJobsRefresh { agent: "agent-1".into() };
    assert!(matches!(decide(&retired, refresh), Err(IntentError::AgentRecordRetired(_))));
}

fn approval(id: &str, agent: &str, expires_at: Option<i64>) -> AgentApproval {
    AgentApproval {
        approval_id: id.into(),
        conversation_id: "conv-1".into(),
        agent: agent.into(),
        tool: "shell".into(),
        preview: "ls".into(),
        status: "pending".into(),
        expires_at,
        decision: None,
        has_outcome: false,
    }
}

fn decide_approval(owner: &str, id: &str) -> IntentKind {
    IntentKind::AgentApprovalDecide {
        owner_id: AccountId::new(owner),
        approval_id: id.into(),
        approved: true,
    }
}

fn with_approvals(feed: Feed, approvals: Vec<AgentApproval>) -> Store {
    let mut feed = with_agent(feed, record("agent-1", AgentLifecycle::Active, "owner"));
    feed.ok(5, DomainEvent::AgentApprovalsUpdated(approvals));
    feed.store
}

#[test]
fn an_approval_is_decided_by_the_owner_of_the_agent_it_names() {
    let store = with_approvals(world(), vec![approval("ap-1", "agent-1", None)]);
    // Both inline conversation cards and the Approvals drawer already show the
    // explicit prompt: Allow executes directly in one click.
    let sent = decide(&store, decide_approval("owner", "ap-1")).expect("the owner decides");
    assert_eq!(sent[0].method(), Some("agent.approval.decide"));
    assert_eq!(sent[0].body().expect("call")["decision"], "approved");
    // The runtime name PRX uses names the same agent.
    let store = with_approvals(world(), vec![approval("ap-1", "a_agent-1", None)]);
    assert!(decide(&store, decide_approval("owner", "ap-1")).is_ok());

    // An approval row that already carries `decision` or `has_outcome` even while
    // `status == "pending"` is no longer actionable pending.
    let mut already_decided = approval("ap-2", "agent-1", None);
    already_decided.decision = Some("approved".into());
    assert!(!already_decided.is_actionable_pending(10));
    let store_decided = with_approvals(world(), vec![already_decided]);
    assert!(matches!(
        decide(&store_decided, decide_approval("owner", "ap-2")),
        Err(IntentError::AgentApprovalUnknown(_))
    ));
}

#[test]
fn an_approval_of_an_agent_the_roster_does_not_hold_can_only_be_denied() {
    let store = with_approvals(world(), vec![approval("ap-1", "ghost-agent", None)]);
    assert!(
        matches!(
            decide(&store, decide_approval("owner", "ap-1")),
            Err(IntentError::AgentApprovalOwner(_))
        ),
        "an unknown agent cannot be approved, even by an owner"
    );
    let deny = IntentKind::AgentApprovalDecide {
        owner_id: AccountId::new("owner"),
        approval_id: "ap-1".into(),
        approved: false,
    };
    let sent = decide(&store, deny).expect("a denial of an unknown agent is allowed");
    assert_eq!(sent[0].body().expect("call")["decision"], "denied");
}

#[test]
fn an_approval_of_an_agent_another_account_owns_is_refused_both_ways() {
    let mut feed = with_agent(world(), record("agent-2", AgentLifecycle::Active, "other"));
    feed.ok(5, DomainEvent::AgentApprovalsUpdated(vec![approval("ap-1", "agent-2", None)]));
    let store = feed.store;
    let deny = IntentKind::AgentApprovalDecide {
        owner_id: AccountId::new("owner"),
        approval_id: "ap-1".into(),
        approved: false,
    };
    assert!(matches!(
        decide(&store, decide_approval("owner", "ap-1")),
        Err(IntentError::AgentApprovalOwner(_))
    ));
    assert!(matches!(decide(&store, deny), Err(IntentError::AgentApprovalOwner(_))));
}

#[test]
fn an_account_whose_local_id_differs_from_its_principal_anchor_owns_its_agents_and_approvals() {
    let mut feed = Feed::new();
    let mut owner_acct = account(
        "acct-local-uuid",
        AccountKind::HumanInteractive,
        LockState::Unlocked,
        Networking::Live,
    );
    owner_acct.account_anchor = Some("anchor-owner-principal".into());
    let mut other_acct = account(
        "acct-stranger-uuid",
        AccountKind::HumanInteractive,
        LockState::Unlocked,
        Networking::Live,
    );
    other_acct.account_anchor = Some("anchor-stranger-principal".into());
    feed.ok(1, DomainEvent::AccountUpdated(owner_acct));
    feed.ok(2, DomainEvent::AccountUpdated(other_acct));
    feed.ok(
        3,
        DomainEvent::AgentsListed {
            records: vec![record("agent-real", AgentLifecycle::Active, "anchor-owner-principal")],
            journal_cursor: "c-1".into(),
        },
    );
    feed.ok(4, DomainEvent::AgentApprovalsUpdated(vec![approval("ap-real", "agent-real", None)]));
    let store = feed.store;

    // Positive control: local `AccountId("acct-local-uuid")` matches `record.custodian_anchor == "anchor-owner-principal"`.
    let sent = handle_intent(
        &store,
        confirmed(decide_approval("acct-local-uuid", "ap-real")),
        Timestamp(10),
    )
    .expect("local account id with matching account_anchor decides approval");
    assert_eq!(sent[0].method(), Some("agent.approval.decide"));

    let edited = handle_intent(
        &store,
        confirmed(IntentKind::AgentPersonaEdit {
            agent: "agent-real".into(),
            persona: AgentPersona {
                name: "Orbit".into(),
                avatar: "preset:spark:teal".into(),
                responsibility: "Updated".into(),
            },
        }),
        Timestamp(10),
    )
    .expect("live_record resolves custodian via account_anchor");
    assert_eq!(edited[0].method(), Some("agent.persona.edit"));

    // Negative control: another local account with a different `account_anchor` is refused!
    assert!(matches!(
        handle_intent(
            &store,
            confirmed(decide_approval("acct-stranger-uuid", "ap-real")),
            Timestamp(10),
        ),
        Err(IntentError::AgentApprovalOwner(_))
    ));
}

#[test]
fn an_approval_is_refused_for_another_account_an_unknown_id_or_an_expired_one() {
    let mut feed = world();
    feed.ok(
        6,
        DomainEvent::AccountUpdated(account(
            "other",
            AccountKind::HumanInteractive,
            LockState::Unlocked,
            Networking::Live,
        )),
    );
    let store = with_approvals(
        feed,
        vec![approval("ap-1", "agent-1", None), approval("ap-old", "agent-1", Some(0))],
    );
    assert!(matches!(
        decide(&store, decide_approval("other", "ap-1")),
        Err(IntentError::AgentApprovalOwner(_))
    ));
    assert!(matches!(
        decide(&store, decide_approval("owner", "ap-none")),
        Err(IntentError::AgentApprovalUnknown(_))
    ));
    assert!(matches!(
        decide(&store, decide_approval("owner", "ap-old")),
        Err(IntentError::AgentApprovalExpired(_))
    ));
    assert!(matches!(
        decide(&store, decide_approval("locked", "ap-1")),
        Err(IntentError::AgentCustody(_))
    ));
    assert!(matches!(
        decide(&store, decide_approval("owner", " ")),
        Err(IntentError::Empty("approval id"))
    ));
}

#[test]
fn an_approval_expires_by_its_unix_seconds() {
    let at = approval("ap", "agent-1", Some(100));
    assert!(!at.is_expired(99_999));
    assert!(at.is_expired(100_000));
    assert!(!approval("ap", "agent-1", None).is_expired(i64::MAX));
}

// --- Runtime answers in the store, and the panel's runtime actions ---

const DIR: &str = "/state/prx";

/// An install or restart answer: running, applied, naming `dir`.
fn applied_in(nonce: u64, dir: &str) -> DomainEvent {
    DomainEvent::AgentHostUpdated(AgentHostStatus {
        state: AgentHostState::Running,
        prx_version: Some("0.1.0".into()),
        refusal: None,
        state_dir: Some(dir.into()),
        applied: true,
        nonce,
        changes_runtime: true,
    })
}

/// An install or restart answer in the usual state directory.
fn applied(nonce: u64) -> DomainEvent {
    applied_in(nonce, DIR)
}

/// A status read's answer: the runtime in `state`, nothing applied.
fn read(state: AgentHostState, nonce: u64) -> DomainEvent {
    DomainEvent::AgentHostUpdated(AgentHostStatus {
        state,
        prx_version: Some("0.1.0".into()),
        refusal: None,
        state_dir: Some(DIR.into()),
        applied: false,
        nonce,
        changes_runtime: false,
    })
}

/// A stop or an uninstall answered: the runtime in `state`.
fn changed(state: AgentHostState, nonce: u64) -> DomainEvent {
    DomainEvent::AgentHostUpdated(AgentHostStatus {
        state,
        prx_version: None,
        refusal: None,
        state_dir: None,
        applied: false,
        nonce,
        changes_runtime: true,
    })
}

/// The refusal the bridge reports for a failed action `nonce`;
/// `runtime_change` when the action was not a status read.
fn refused(refusal: AgentRefusal, nonce: u64, runtime_change: bool) -> DomainEvent {
    DomainEvent::AgentHostUpdated(AgentHostStatus {
        state: AgentHostState::Unknown,
        prx_version: None,
        refusal: Some(refusal),
        state_dir: None,
        applied: false,
        nonce,
        changes_runtime: runtime_change,
    })
}

/// A refused status read of a runtime last seen running (as the mock reports it).
fn read_refused(refusal: AgentRefusal, nonce: u64) -> DomainEvent {
    DomainEvent::AgentHostUpdated(AgentHostStatus {
        state: AgentHostState::Running,
        prx_version: Some("0.1.0".into()),
        refusal: Some(refusal),
        state_dir: Some(DIR.into()),
        applied: false,
        nonce,
        changes_runtime: false,
    })
}

fn owner() -> Option<AccountId> {
    Some(AccountId::new("owner"))
}

fn dir(path: &str) -> Option<std::path::PathBuf> {
    Some(std::path::PathBuf::from(path))
}

/// The panel's follow step on one account: the rendered store is also the
/// session the owed action was sent on.
fn observe(actions: &mut RuntimeActions, feed: &Feed) -> Option<std::path::PathBuf> {
    actions.observe(&feed.store, Some(&feed.store))
}

/// A restart (1) whose wait ran out: the panel read the status (2) and
/// stalls on it, unanswered yet.
fn late_restart() -> RuntimeActions {
    let mut actions = RuntimeActions::new(owner());
    actions.sent(1, AgentRuntimeAction::Restart, Submitted::Running);
    assert!(actions.starting());
    assert!(actions.timed_out(1), "the restart is still followed when its wait runs out");
    actions.sent(2, AgentRuntimeAction::Status, Submitted::Running);
    actions.stall_on(2);
    actions
}

fn view(actions: &RuntimeActions, feed: &Feed) -> (Option<AgentHostState>, Option<AgentRefusal>) {
    actions.view(feed.store.agent_host())
}

// Reducer.

#[test]
fn newest_answer_is_kept_by_number_not_arrival() {
    let mut feed = world();
    feed.ok(10, read(AgentHostState::Running, 6));
    feed.ok(11, applied(5));
    assert_eq!(feed.store.host_newest().map(|h| h.nonce), Some(6));
    // A status read does not raise the floor: the late restart is shown.
    assert_eq!(feed.store.agent_host().map(|h| h.nonce), Some(5));
}

#[test]
fn adoptable_answer_survives_a_newer_status_in_one_batch() {
    let mut feed = world();
    feed.ok(10, applied(5));
    feed.ok(10, read(AgentHostState::Running, 6));
    assert_eq!(feed.store.host_adoptable(), Some(&(5, std::path::PathBuf::from(DIR))));
}

#[test]
fn status_read_is_never_adoptable() {
    let mut feed = world();
    feed.ok(10, read(AgentHostState::Running, 5));
    assert_eq!(feed.store.host_adoptable(), None);
}

#[test]
fn refused_or_unhealthy_restart_is_not_adoptable() {
    let running = |state_dir: Option<&str>, state, refusal| {
        DomainEvent::AgentHostUpdated(AgentHostStatus {
            state,
            prx_version: Some("0.1.0".into()),
            refusal,
            state_dir: state_dir.map(Into::into),
            applied: true,
            nonce: 5,
            changes_runtime: true,
        })
    };
    for event in [
        refused(AgentRefusal::PrxSpawn, 5, true),
        running(Some(DIR), AgentHostState::Running, Some(AgentRefusal::PrxSpawn)),
        running(None, AgentHostState::Running, None),
        running(Some(DIR), AgentHostState::Starting, None),
    ] {
        let mut feed = world();
        feed.ok(10, event.clone());
        assert_eq!(feed.store.host_adoptable(), None, "{event:?}");
    }
}

#[test]
fn older_adoptable_answer_does_not_replace_a_newer_one() {
    let mut feed = world();
    feed.ok(10, applied_in(7, "/b"));
    feed.ok(11, applied_in(5, "/a"));
    assert_eq!(feed.store.host_adoptable(), Some(&(7, std::path::PathBuf::from("/b"))));
}

#[test]
fn answer_overtaken_by_a_runtime_change_is_not_shown() {
    let mut feed = world();
    feed.ok(10, changed(AgentHostState::Absent, 6));
    feed.ok(11, applied(5));
    let host = feed.store.agent_host().expect("a status");
    assert_eq!((host.state, host.nonce), (AgentHostState::Absent, 6));
    assert_eq!(feed.store.host_floor(), 6);
}

#[test]
fn stale_refusal_does_not_mark_a_restarted_runtime_unreachable() {
    let mut feed = world();
    feed.ok(10, applied(6));
    feed.ok(11, refused(AgentRefusal::PrxSpawn, 5, true));
    let host = feed.store.agent_host().expect("a status");
    assert_eq!(host.state, AgentHostState::Running);
    assert_eq!(host.refusal, None);
}

#[test]
fn late_restart_after_a_status_read_is_shown() {
    let mut feed = world();
    feed.ok(10, read(AgentHostState::Stopped, 6));
    feed.ok(11, applied(5));
    assert_eq!(feed.store.agent_host().map(|h| h.state), Some(AgentHostState::Running));
}

#[test]
fn unnumbered_status_is_shown_and_not_recorded() {
    let mut feed = world();
    let changes = feed.ok(10, applied(0));
    assert!(changes.agents);
    assert_eq!(feed.store.agent_host().map(|h| h.state), Some(AgentHostState::Running));
    assert_eq!(feed.store.host_newest(), None);
    assert_eq!(feed.store.host_adoptable(), None);
    assert_eq!(feed.store.host_floor(), 0);
}

// The panel's runtime actions.

#[test]
fn restart_answer_adopts_exactly_once() {
    let mut feed = world();
    let mut actions = RuntimeActions::new(owner());
    actions.sent(1, AgentRuntimeAction::Restart, Submitted::Running);
    assert_eq!(observe(&mut actions, &feed), None, "nothing adopts before the answer");
    feed.ok(10, applied(1));
    let mut adoptions = vec![observe(&mut actions, &feed)];
    feed.ok(11, read(AgentHostState::Running, 2));
    adoptions.push(observe(&mut actions, &feed));
    feed.ok(12, read(AgentHostState::Running, 3));
    adoptions.push(observe(&mut actions, &feed));
    assert_eq!(
        adoptions.into_iter().flatten().collect::<Vec<_>>(),
        vec![std::path::PathBuf::from(DIR)]
    );
}

#[test]
fn late_restart_and_newer_status_in_one_batch_adopt() {
    let mut feed = world();
    let mut actions = late_restart();
    assert_eq!(view(&actions, &feed).0, Some(AgentHostState::Unreachable));
    // One batch: the restart's answer, then the read's. One look after it.
    feed.ok(10, applied(1));
    feed.ok(10, read(AgentHostState::Running, 2));
    assert_eq!(observe(&mut actions, &feed), dir(DIR));
    assert_eq!(view(&actions, &feed), (Some(AgentHostState::Running), None));
}

#[test]
fn confirmed_uninstall_cancels_the_late_adoption() {
    let mut feed = world();
    let mut actions = late_restart();
    feed.ok(10, read(AgentHostState::Running, 2));
    assert_eq!(observe(&mut actions, &feed), None);
    actions.sent(3, AgentRuntimeAction::Uninstall, Submitted::AwaitingConfirmation);
    actions.confirmation_closed(false);
    feed.ok(11, changed(AgentHostState::Absent, 3));
    assert_eq!(observe(&mut actions, &feed), None);
    feed.ok(12, applied(1));
    assert_eq!(observe(&mut actions, &feed), None, "the uninstall cancelled the adoption");
    assert_eq!(observe(&mut actions, &feed), None);
    assert_eq!(view(&actions, &feed), (Some(AgentHostState::Absent), None));
}

#[test]
fn confirmed_stop_cancels_the_late_adoption() {
    let mut feed = world();
    let mut actions = late_restart();
    feed.ok(10, read(AgentHostState::Running, 2));
    assert_eq!(observe(&mut actions, &feed), None);
    actions.sent(3, AgentRuntimeAction::Stop, Submitted::AwaitingConfirmation);
    actions.confirmation_closed(false);
    // The late restart answers before the stop does: still no adoption.
    feed.ok(11, applied(1));
    assert_eq!(observe(&mut actions, &feed), None, "the stop cancelled the adoption");
    feed.ok(12, changed(AgentHostState::Stopped, 3));
    assert_eq!(observe(&mut actions, &feed), None);
    assert_eq!(view(&actions, &feed), (Some(AgentHostState::Stopped), None));
}

#[test]
fn confirmed_uninstall_cancels_a_late_restart_that_answers_before_it() {
    let mut feed = world();
    let mut actions = late_restart();
    feed.ok(10, read(AgentHostState::Running, 2));
    assert_eq!(observe(&mut actions, &feed), None);
    actions.sent(3, AgentRuntimeAction::Uninstall, Submitted::AwaitingConfirmation);
    assert_eq!(actions.awaiting_confirmation(), Some(3));
    actions.confirmation_closed(false);
    assert_eq!(actions.awaiting_confirmation(), None);
    // The late restart answers after the confirmation but before the
    // uninstall does: only the cancel stands between it and an adoption.
    feed.ok(11, applied(1));
    assert_eq!(observe(&mut actions, &feed), None, "the uninstall cancelled the adoption");
    feed.ok(12, changed(AgentHostState::Absent, 3));
    assert_eq!(observe(&mut actions, &feed), None);
    assert_eq!(view(&actions, &feed), (Some(AgentHostState::Absent), None));
}

#[test]
fn only_a_confirmation_in_progress_is_awaited() {
    let mut actions = RuntimeActions::new(owner());
    assert_eq!(actions.awaiting_confirmation(), None);
    actions.sent(1, AgentRuntimeAction::Restart, Submitted::Running);
    assert_eq!(actions.awaiting_confirmation(), None, "a running action awaits nothing");
    actions.sent(2, AgentRuntimeAction::Stop, Submitted::AwaitingConfirmation);
    assert_eq!(actions.awaiting_confirmation(), Some(2));
    actions.confirmation_closed(true);
    assert_eq!(actions.awaiting_confirmation(), None, "declined");
    actions.sent(3, AgentRuntimeAction::Install, Submitted::AwaitingConfirmation);
    actions.account_changed(Some(AccountId::new("other")));
    assert_eq!(actions.awaiting_confirmation(), None, "the account changed");
}

#[test]
fn declined_stop_keeps_the_late_adoption() {
    let mut feed = world();
    let mut actions = late_restart();
    actions.sent(3, AgentRuntimeAction::Stop, Submitted::AwaitingConfirmation);
    // A decline closes the strip twice: declined, then closed.
    actions.confirmation_closed(true);
    actions.confirmation_closed(false);
    feed.ok(10, applied(1));
    assert_eq!(observe(&mut actions, &feed), dir(DIR));
}

#[test]
fn pending_confirmation_keeps_the_late_adoption() {
    let mut feed = world();
    let mut actions = late_restart();
    actions.sent(3, AgentRuntimeAction::Uninstall, Submitted::AwaitingConfirmation);
    feed.ok(10, applied(1));
    assert_eq!(observe(&mut actions, &feed), dir(DIR));
}

#[test]
fn newer_restart_supersedes_the_older_one() {
    let mut feed = world();
    let mut actions = late_restart();
    actions.sent(3, AgentRuntimeAction::Restart, Submitted::Running);
    feed.ok(10, applied_in(1, "/a"));
    let mut adoptions = vec![observe(&mut actions, &feed)];
    assert_eq!(adoptions, vec![None], "the older restart was superseded");
    feed.ok(11, applied_in(3, "/b"));
    adoptions.push(observe(&mut actions, &feed));
    assert_eq!(
        adoptions.into_iter().flatten().collect::<Vec<_>>(),
        vec![std::path::PathBuf::from("/b")]
    );
}

#[test]
fn confirmed_install_supersedes_a_late_restart() {
    let mut feed = world();
    let mut actions = RuntimeActions::new(owner());
    actions.sent(1, AgentRuntimeAction::Restart, Submitted::Running);
    assert!(actions.timed_out(1));
    actions.sent(2, AgentRuntimeAction::Install, Submitted::AwaitingConfirmation);
    actions.confirmation_closed(false);
    feed.ok(10, applied_in(1, "/a"));
    assert_eq!(observe(&mut actions, &feed), None);
    feed.ok(11, applied_in(2, "/b"));
    assert_eq!(observe(&mut actions, &feed), dir("/b"));
}

#[test]
fn declined_install_keeps_the_late_restart() {
    let mut feed = world();
    let mut actions = RuntimeActions::new(owner());
    actions.sent(1, AgentRuntimeAction::Restart, Submitted::Running);
    assert!(actions.timed_out(1));
    actions.sent(2, AgentRuntimeAction::Install, Submitted::AwaitingConfirmation);
    actions.confirmation_closed(true);
    actions.confirmation_closed(false);
    feed.ok(10, applied(1));
    assert_eq!(observe(&mut actions, &feed), dir(DIR));
}

#[test]
fn uninstall_left_unanswered_by_a_switch_cancels_the_late_adoption() {
    let origin = world();
    let mut feed = world();
    let mut actions = late_restart();
    actions.sent(3, AgentRuntimeAction::Uninstall, Submitted::AwaitingConfirmation);
    actions.account_changed(Some(AccountId::new("other")));
    assert_eq!(actions.awaiting_confirmation(), None, "the switch ended the confirmation");
    // The strip's decline that follows the switch changes nothing more.
    actions.confirmation_dropped();
    actions.confirmation_closed(false);
    feed.ok(10, applied(1));
    assert_eq!(actions.observe(&origin.store, Some(&feed.store)), None, "no late adoption");
    assert_eq!(actions.owed_origin(), None);
}

#[test]
fn stop_dropped_without_an_answer_cancels_the_late_adoption() {
    let mut feed = world();
    let mut actions = late_restart();
    actions.sent(3, AgentRuntimeAction::Stop, Submitted::AwaitingConfirmation);
    // Locked, replaced or its session changed: dropped, then closed.
    actions.confirmation_dropped();
    actions.confirmation_closed(false);
    assert_eq!(actions.awaiting_confirmation(), None);
    feed.ok(10, applied(1));
    assert_eq!(observe(&mut actions, &feed), None, "the dropped stop cancelled the adoption");
}

#[test]
fn install_dropped_without_an_answer_keeps_the_late_restart() {
    let mut feed = world();
    let mut actions = late_restart();
    actions.sent(3, AgentRuntimeAction::Install, Submitted::AwaitingConfirmation);
    actions.confirmation_dropped();
    actions.confirmation_closed(false);
    assert!(!actions.installing(), "a dropped install never runs");
    feed.ok(10, applied(1));
    assert_eq!(observe(&mut actions, &feed), dir(DIR));
}

#[test]
fn a_switch_with_no_confirmation_waiting_keeps_the_late_adoption() {
    let origin = world();
    let mut feed = world();
    let mut actions = late_restart();
    actions.account_changed(Some(AccountId::new("other")));
    feed.ok(10, applied(1));
    assert_eq!(actions.observe(&origin.store, Some(&feed.store)), dir(DIR));
}

#[test]
fn late_refused_restart_is_not_adopted() {
    let mut feed = world();
    let mut actions = late_restart();
    feed.ok(10, read(AgentHostState::Running, 2));
    assert_eq!(observe(&mut actions, &feed), None);
    feed.ok(11, refused(AgentRefusal::PrxSpawn, 1, true));
    assert_eq!(observe(&mut actions, &feed), None);
    // The reducer's refusal rule: a running runtime that failed to spawn is
    // unreachable, with the refusal.
    assert_eq!(
        view(&actions, &feed),
        (Some(AgentHostState::Unreachable), Some(AgentRefusal::PrxSpawn))
    );
    actions.sent(3, AgentRuntimeAction::Status, Submitted::Running);
    feed.ok(12, read(AgentHostState::Running, 3));
    assert_eq!(observe(&mut actions, &feed), None, "never adopted");
    assert_eq!(view(&actions, &feed), (Some(AgentHostState::Running), None));
}

#[test]
fn late_restart_expires() {
    let mut feed = world();
    let mut actions = late_restart();
    actions.expired(1);
    feed.ok(10, applied(1));
    assert_eq!(observe(&mut actions, &feed), None);
}

#[test]
fn expiry_of_an_older_restart_keeps_the_newer() {
    let mut feed = world();
    let mut actions = late_restart();
    actions.sent(3, AgentRuntimeAction::Restart, Submitted::Running);
    actions.expired(1);
    feed.ok(10, applied(3));
    assert_eq!(observe(&mut actions, &feed), dir(DIR));
}

#[test]
fn restart_before_an_account_switch_adopts_from_its_origin() {
    let (a, b) = (AccountId::new("owner"), AccountId::new("other"));
    let (mut on_a, on_b) = (world(), world());
    let mut actions = RuntimeActions::new(Some(a.clone()));
    actions.sent(1, AgentRuntimeAction::Restart, Submitted::Running);
    actions.account_changed(Some(b));
    assert!(!actions.starting(), "the other account follows nothing");
    assert_eq!(actions.owed_origin(), Some(Some(&a)));
    // The answer lands in the store of the session it was sent on.
    on_a.ok(10, applied(1));
    assert_eq!(actions.observe(&on_b.store, Some(&on_a.store)), dir(DIR));
    assert_eq!(actions.owed_origin(), None);
}

#[test]
fn locked_or_closed_origin_drops_the_adoption() {
    let mut feed = world();
    let mut actions = RuntimeActions::new(owner());
    actions.sent(1, AgentRuntimeAction::Restart, Submitted::Running);
    assert_eq!(actions.observe(&feed.store, None), None);
    feed.ok(10, applied(1));
    assert_eq!(observe(&mut actions, &feed), None, "the session it was sent on went away");
}

#[test]
fn switch_drops_the_followed_restart_and_its_stall() {
    let mut feed = world();
    feed.ok(10, read(AgentHostState::Running, 0));
    let mut actions = RuntimeActions::new(owner());
    actions.sent(1, AgentRuntimeAction::Restart, Submitted::Running);
    actions.stall_on(2);
    assert_eq!(view(&actions, &feed).0, Some(AgentHostState::Starting));
    actions.account_changed(Some(AccountId::new("other")));
    assert!(!actions.timed_out(1), "no status read goes out on the other account");
    assert_eq!(view(&actions, &feed), (Some(AgentHostState::Running), None));
    assert_eq!(actions.view(None), (None, None));
}

#[test]
fn followed_action_ends_when_an_older_answer_follows_it() {
    // A followed read and its stall: one batch brings the read's healthy
    // answer and a late refusal of the older restart.
    let mut feed = world();
    let mut actions = late_restart();
    feed.ok(10, read(AgentHostState::Running, 2));
    feed.ok(10, refused(AgentRefusal::PrxMissing, 1, true));
    assert_eq!(observe(&mut actions, &feed), None);
    assert_eq!(
        view(&actions, &feed),
        (Some(AgentHostState::Running), Some(AgentRefusal::PrxMissing)),
        "the stall settled on its read's answer, not on the last one applied"
    );
    // A followed restart: its answer, then an unnumbered status, in one batch.
    actions.sent(3, AgentRuntimeAction::Restart, Submitted::Running);
    feed.ok(11, applied(3));
    feed.ok(11, read(AgentHostState::Running, 0));
    assert_eq!(observe(&mut actions, &feed), dir(DIR));
    assert!(!actions.starting(), "the restart's answer ended it");
    assert!(!actions.installing());
}

#[test]
fn install_shows_installing_only_once_confirmed_and_until_its_answer() {
    let mut feed = world();
    let mut actions = RuntimeActions::new(owner());
    actions.sent(1, AgentRuntimeAction::Install, Submitted::AwaitingConfirmation);
    assert!(!actions.installing(), "waiting for the owner is not installing");
    actions.confirmation_closed(false);
    assert!(actions.installing());
    assert_eq!(actions.view(None), (Some(AgentHostState::Installing), None));
    feed.ok(10, applied(1));
    assert_eq!(observe(&mut actions, &feed), dir(DIR));
    assert!(!actions.installing());
}

#[test]
fn stall_clears_only_on_a_healthy_answer_to_its_read() {
    let mut feed = world();
    let mut actions = late_restart();
    feed.ok(10, read_refused(AgentRefusal::PrxUnavailable, 2));
    assert_eq!(observe(&mut actions, &feed), None);
    assert_eq!(
        view(&actions, &feed),
        (Some(AgentHostState::Unreachable), Some(AgentRefusal::PrxUnavailable))
    );
    // A read that finds the runtime still starting keeps it unreachable.
    actions.sent(3, AgentRuntimeAction::Status, Submitted::Running);
    actions.stall_on(3);
    feed.ok(11, read(AgentHostState::Starting, 3));
    assert_eq!(observe(&mut actions, &feed), None);
    assert_eq!(view(&actions, &feed).0, Some(AgentHostState::Unreachable));
    // A healthy read ends it.
    actions.sent(4, AgentRuntimeAction::Status, Submitted::Running);
    actions.stall_on(4);
    feed.ok(12, read(AgentHostState::Running, 4));
    assert_eq!(observe(&mut actions, &feed), None);
    assert_eq!(view(&actions, &feed), (Some(AgentHostState::Running), None));
}

#[test]
fn new_action_clears_the_stall() {
    let feed = world();
    let mut actions = late_restart();
    assert_eq!(view(&actions, &feed).0, Some(AgentHostState::Unreachable));
    actions.sent(3, AgentRuntimeAction::Status, Submitted::Running);
    assert_eq!(view(&actions, &feed), (None, None), "not unreachable before any answer");
}

#[test]
fn overtaken_answer_does_not_adopt() {
    let mut feed = world();
    let mut actions = RuntimeActions::new(owner());
    actions.sent(1, AgentRuntimeAction::Restart, Submitted::Running);
    // A stop answered after it, though the panel never cancelled the restart.
    feed.ok(10, changed(AgentHostState::Stopped, 2));
    feed.ok(11, applied(1));
    assert_eq!(observe(&mut actions, &feed), None);
}

// Migrated from the earlier follow rule.

#[test]
fn a_restart_adopts_the_runtime_once_and_never_early() {
    let mut feed = world();
    let mut actions = RuntimeActions::new(owner());
    let mut restarts = Vec::new();

    // The install (action 1) answers running: one restart, with the state dir.
    actions.sent(1, AgentRuntimeAction::Install, Submitted::AwaitingConfirmation);
    actions.confirmation_closed(false);
    let changes = feed.ok(1, applied(1));
    assert!(changes.agents);
    restarts.extend(observe(&mut actions, &feed));
    assert_eq!(restarts, vec![std::path::PathBuf::from(DIR)]);

    // The restart (action 2) is submitted; until its answer, the stored
    // status (action 1) adopts nothing, so no restart runs early.
    actions.sent(2, AgentRuntimeAction::Restart, Submitted::Running);
    assert_eq!(observe(&mut actions, &feed), None);
    assert!(actions.starting(), "the wait for the restart's answer goes on");

    // Its answer is identical in every field but the number: still a change,
    // and the second restart runs with the same state dir.
    let changes = feed.ok(2, applied(2));
    assert!(changes.agents, "an identical answer is a change");
    restarts.extend(observe(&mut actions, &feed));
    assert_eq!(restarts.len(), 2);
    assert!(!actions.starting());

    // A later status read (action 3) that is refused adopts nothing.
    actions.sent(3, AgentRuntimeAction::Status, Submitted::Running);
    feed.ok(3, read_refused(AgentRefusal::PrxMissing, 3));
    assert_eq!(observe(&mut actions, &feed), None);
    assert_eq!(restarts.len(), 2, "two restarts, the install's and the restart's");

    // A restart in flight shows as starting, but not while it waits for a
    // confirmation; a restart that PRX did not answer leaves the installed
    // runtime unreachable, and a later status read that gets through
    // clears it.
    actions.sent(4, AgentRuntimeAction::Restart, Submitted::AwaitingConfirmation);
    assert!(!actions.starting(), "not starting while it waits for the confirmation");
    actions.sent(5, AgentRuntimeAction::Restart, Submitted::Running);
    assert!(actions.starting());
    feed.ok(4, refused(AgentRefusal::PrxUnavailable, 5, true));
    let held = feed.store.agent_host().expect("a status");
    assert_eq!(held.state, AgentHostState::Unreachable);
    assert!(held.installed());
    feed.ok(5, read(AgentHostState::Running, 6));
    assert_eq!(feed.store.agent_host().map(|h| h.state), Some(AgentHostState::Running));
}

#[test]
fn a_background_failure_does_not_cancel_an_install() {
    let mut feed = world();
    let mut actions = RuntimeActions::new(owner());
    actions.sent(1, AgentRuntimeAction::Install, Submitted::Running);
    // A background watch fails: a failed effect of another method.
    feed.ok(
        6,
        DomainEvent::EffectFailed(EffectFailure {
            method: methods::AGENT_WATCH.to_owned(),
            code: FailureCode::Timeout,
            message: "timeout".into(),
            context_id: None,
        }),
    );
    assert_eq!(observe(&mut actions, &feed), None);
    assert!(actions.installing(), "the install is still running");

    // Its own refusal (the bridge's status carrying its number) ends it,
    // keeps what was known of the runtime, and adopts nothing.
    feed.ok(7, read(AgentHostState::Running, 0));
    feed.ok(8, refused(AgentRefusal::CredentialUnavailable, 1, true));
    let host = feed.store.agent_host().cloned().expect("a status");
    assert_eq!(host.state, AgentHostState::Running, "the last seen state stays");
    assert_eq!(host.refusal, Some(AgentRefusal::CredentialUnavailable));
    assert_eq!(observe(&mut actions, &feed), None);
    assert!(!actions.installing(), "its own refusal ends the wait");
}

#[test]
fn a_declined_confirmation_clears_the_installing_state() {
    let mut actions = RuntimeActions::new(owner());
    actions.sent(1, AgentRuntimeAction::Install, Submitted::AwaitingConfirmation);
    assert!(!actions.installing(), "waiting for the owner is not installing");
    actions.confirmation_closed(true);
    assert!(!actions.installing());

    // A confirmation lets the install run; a later close does not end it.
    actions.sent(2, AgentRuntimeAction::Install, Submitted::AwaitingConfirmation);
    actions.confirmation_closed(false);
    assert!(actions.installing());
    actions.confirmation_closed(true);
    assert!(actions.installing());
}

#[test]
fn hosted_agent_account_id_resolves_only_matching_local_headless_custodian_and_survives_partial_updates()
 {
    let mut feed = world();
    let owner_id = AccountId::new("owner");
    let other_owner = AccountId::new("other-owner");

    // Local hosted agent account owned by `owner`.
    let mut hosted = account(
        "acct-agent-local-7",
        AccountKind::HeadlessAi,
        LockState::Unlocked,
        Networking::Live,
    );
    hosted.account_anchor = Some("anchor-agent-7".to_owned());
    hosted.custodian_account_id = Some(owner_id.clone());
    feed.ok(20, DomainEvent::AccountUpdated(hosted));

    // A human account with a colliding anchor must never resolve as a hosted agent.
    let mut human = account(
        "acct-human-same-anchor",
        AccountKind::HumanInteractive,
        LockState::Unlocked,
        Networking::Live,
    );
    human.account_anchor = Some("anchor-human-only".to_owned());
    human.custodian_account_id = Some(owner_id.clone());
    feed.ok(21, DomainEvent::AccountUpdated(human));

    // A hosted agent owned by a different custodian must never resolve for `owner`.
    let mut foreign_custodian = account(
        "acct-agent-foreign",
        AccountKind::HeadlessAi,
        LockState::Unlocked,
        Networking::Live,
    );
    foreign_custodian.account_anchor = Some("anchor-agent-foreign".to_owned());
    foreign_custodian.custodian_account_id = Some(other_owner.clone());
    feed.ok(22, DomainEvent::AccountUpdated(foreign_custodian));

    assert_eq!(
        feed.store.hosted_agent_account_id(&owner_id, "anchor-agent-7"),
        Some(&AccountId::new("acct-agent-local-7")),
        "resolves local account_id distinct from agent_anchor"
    );
    assert_eq!(
        feed.store.hosted_agent_account_id(&owner_id, "anchor-human-only"),
        None,
        "human account must not resolve as hosted agent"
    );
    assert_eq!(
        feed.store.hosted_agent_account_id(&owner_id, "anchor-agent-foreign"),
        None,
        "agent owned by another custodian must not resolve"
    );
    assert_eq!(
        feed.store.hosted_agent_account_id(&owner_id, "anchor-unhosted"),
        None,
        "unhosted anchor must return None and never fall back to anchor"
    );

    // Partial subsequent AccountUpdated without anchor/custodian preserves the mapping.
    feed.ok(
        23,
        DomainEvent::AccountUpdated(account(
            "acct-agent-local-7",
            AccountKind::HeadlessAi,
            LockState::Unlocked,
            Networking::Live,
        )),
    );
    assert_eq!(
        feed.store.hosted_agent_account_id(&owner_id, "anchor-agent-7"),
        Some(&AccountId::new("acct-agent-local-7")),
        "partial AccountUpdated must preserve account_anchor and custodian_account_id"
    );
}

#[test]
fn agent_create_and_update_policies_reject_out_of_range_limits() {
    let feed = with_agent(world(), record("agent-1", AgentLifecycle::Active, "owner"));
    let owner_id = AccountId::new("owner");
    let base_req = |turns: u32, cost: u64| AgentCreateRequest {
        persona: AgentPersona {
            name: "Helper".into(),
            avatar: "preset:spark:teal".into(),
            responsibility: "Helps".into(),
        },
        config: AgentConfig {
            provider: "anthropic".into(),
            model: "claude".into(),
            autonomy: "full".into(),
            tools: AgentTools::None,
            prompt: None,
            max_concurrent_turns: turns,
            max_cost_per_day_cents: cost,
            voice_enabled: false,
            voice_preset: None,
        },
        access: AgentAccess::owner_only(),
    };

    assert!(
        decide(
            &feed.store,
            IntentKind::AgentCreate {
                owner_id: owner_id.clone(),
                request: base_req(1024, 1_000_000_000),
            },
        )
        .is_ok()
    );
    assert_eq!(
        decide(
            &feed.store,
            IntentKind::AgentCreate { owner_id: owner_id.clone(), request: base_req(1025, 500) },
        )
        .unwrap_err(),
        IntentError::AgentFieldMissing("max_concurrent_turns")
    );
    assert_eq!(
        decide(
            &feed.store,
            IntentKind::AgentCreate { owner_id: owner_id.clone(), request: base_req(1, 0) },
        )
        .unwrap_err(),
        IntentError::AgentFieldMissing("max_cost_per_day_cents")
    );
    assert_eq!(
        decide(
            &feed.store,
            IntentKind::AgentCreate {
                owner_id: owner_id.clone(),
                request: base_req(1, 1_000_000_001),
            },
        )
        .unwrap_err(),
        IntentError::AgentFieldMissing("max_cost_per_day_cents")
    );
    assert_eq!(
        decide(
            &feed.store,
            IntentKind::AgentUpdate {
                owner_id: owner_id.clone(),
                agent: "agent-1".into(),
                revision: None,
                change: AgentChange {
                    limits: LimitsChange::Set {
                        max_concurrent_turns: Some(1025),
                        max_cost_per_day_cents: Some(10),
                    },
                    ..AgentChange::default()
                },
                confirm_high_risk: false,
            },
        )
        .unwrap_err(),
        IntentError::AgentFieldMissing("max_concurrent_turns")
    );
    assert_eq!(
        decide(
            &feed.store,
            IntentKind::AgentUpdate {
                owner_id,
                agent: "agent-1".into(),
                revision: None,
                change: AgentChange {
                    limits: LimitsChange::Set {
                        max_concurrent_turns: Some(4),
                        max_cost_per_day_cents: Some(0),
                    },
                    ..AgentChange::default()
                },
                confirm_high_risk: false,
            },
        )
        .unwrap_err(),
        IntentError::AgentFieldMissing("max_cost_per_day_cents")
    );
}
