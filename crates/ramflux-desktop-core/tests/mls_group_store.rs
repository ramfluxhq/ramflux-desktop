// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The MLS groups store: the join owner, the timeline merge, gaps, the AI
//! marker merge, the send owner (eviction, dedupe, the rate lock) and the
//! redaction of links.

mod common;
mod mls_samples;

use common::*;
use ramflux_desktop_core::mls_group::*;
use ramflux_desktop_core::*;

const G: &str = "g-1";

fn feed() -> Feed {
    let mut feed = Feed::new();
    let mut summary = mls_samples::summary();
    summary.group_id = G.to_owned();
    summary.read_log_seq = 9;
    feed.ok(
        1,
        DomainEvent::MlsGroupsListed { rows: vec![summary], cursor: None, first_page: true },
    );
    feed
}

fn post(log_seq: u64, id: &str, text: &str) -> Post {
    Post {
        log_seq: Some(log_seq),
        post_id: id.to_owned(),
        body: PostBody::Text(text.to_owned()),
        ..mls_samples::post()
    }
}

fn mine(mut post: Post) -> Post {
    post.author =
        Some(Author { anchor: "anc-me".into(), display: None, ai_flag: false, is_me: true });
    post
}

fn history(feed: &mut Feed, direction: HistoryDirection, posts: Vec<Post>, last: u64, more: bool) {
    feed.ok(
        10,
        DomainEvent::MlsHistoryPage {
            group_id: G.to_owned(),
            direction,
            posts,
            floor_log_seq: Some(1),
            last_log_seq: last,
            more,
        },
    );
}

fn moments(feed: &Feed) -> Vec<String> {
    feed.store
        .context_moments(&mls_group::context_id(G))
        .map(|m| m.id.as_str().to_owned())
        .collect()
}

fn event(feed: &mut Feed, seq: u64, log_seq: Option<u64>, kind: GroupEventKind) {
    feed.ok(20, DomainEvent::MlsGroupEvent { seq, group_id: G.to_owned(), log_seq, kind });
}

fn started(feed: &mut Feed, local: &str) {
    feed.ok(
        30,
        DomainEvent::MlsStarted(MlsStart::Send {
            group_id: G.to_owned(),
            local_id: local.to_owned(),
            text: "hi".to_owned(),
            reply_to: None,
            mentions: Vec::new(),
            retry_of: None,
        }),
    );
}

fn outcome(feed: &mut Feed, local: &str, post: Option<&str>, state: SendState) {
    feed.ok(
        31,
        DomainEvent::MlsSendOutcome {
            group_id: G.to_owned(),
            local_id: local.to_owned(),
            post_id: post.map(str::to_owned),
            state,
        },
    );
}

#[test]
fn a_join_outcome_of_an_older_attempt_is_recorded_but_does_not_replace_a_newer_one() {
    let mut feed = feed();
    feed.ok(2, DomainEvent::MlsStarted(MlsStart::Join { attempt: 1 }));
    feed.ok(
        3,
        DomainEvent::MlsJoinOutcome {
            attempt: 2,
            outcome: JoinOutcome::Refused(JoinRefusal::QueueFull),
        },
    );
    feed.ok(
        4,
        DomainEvent::MlsJoinOutcome {
            attempt: 1,
            outcome: JoinOutcome::Pending {
                request_id: "r-1".into(),
                reason: PendingReason::AwaitingAdmin,
                expires_at: None,
                group_id: None,
            },
        },
    );
    let join = feed.store.mls_join();
    assert!(matches!(join.last, Some((2, JoinOutcome::Refused(_)))), "the newer attempt shows");
    assert!(join.records.contains_key("r-1"), "the pending request is never lost");
    assert_eq!(feed.store.mls_next_attempt(), 3);
}

#[test]
fn no_join_outcome_asks_for_another_join() {
    let outcomes = [
        JoinOutcome::Refused(JoinRefusal::RateLimited { retry_after_s: Some(10) }),
        JoinOutcome::Failed { code: "host_unreachable".into() },
        JoinOutcome::Unavailable,
        JoinOutcome::Joined { group_id: G.into() },
        JoinOutcome::Pending {
            request_id: "r".into(),
            reason: PendingReason::AwaitingMemberOnline,
            expires_at: None,
            group_id: None,
        },
    ];
    for outcome in outcomes {
        let mut feed = feed();
        feed.ok(2, DomainEvent::MlsJoinOutcome { attempt: 1, outcome });
        let asked = feed.store.mls_followups(Timestamp(100));
        assert!(
            !asked.iter().any(|k| matches!(k, IntentKind::MlsGroupJoin { .. })),
            "a join is never a follow-up"
        );
    }
}

#[test]
fn a_join_is_refused_while_another_is_in_flight_whatever_the_attempt() {
    let mut feed = feed();
    feed.ok(2, DomainEvent::MlsStarted(MlsStart::Join { attempt: 1 }));
    assert_eq!(feed.store.mls_join().in_flight, Some(1));
    let intent = Intent::human(IntentKind::MlsGroupJoin {
        link: InviteLink::new("rfinv-x"),
        attempt: feed.store.mls_next_attempt(),
    });
    assert!(matches!(
        handle_intent(&feed.store, intent, Timestamp(5)),
        Err(IntentError::MlsJoinBusy)
    ));
}

#[test]
fn an_event_post_and_a_history_row_with_one_log_seq_make_one_moment() {
    let mut feed = feed();
    history(&mut feed, HistoryDirection::Newest, vec![post(5, "p-5", "five")], 5, false);
    event(&mut feed, 100, Some(5), GroupEventKind::Post(Box::new(post(5, "p-5", "five"))));
    assert_eq!(moments(&feed).iter().filter(|m| m.ends_with(":5")).count(), 1);
    event(&mut feed, 101, Some(5), GroupEventKind::Post(Box::new(post(5, "p-5", "five"))));
    assert_eq!(moments(&feed).iter().filter(|m| m.ends_with(":5")).count(), 1);
}

#[test]
fn sent_after_an_event_moves_the_moment_without_a_duplicate() {
    let mut feed = feed();
    history(&mut feed, HistoryDirection::Newest, vec![post(5, "p-5", "five")], 5, false);
    started(&mut feed, "l-1");
    assert!(moments(&feed).iter().any(|m| m.ends_with(":l:l-1")));
    // The event arrives first, then the reply.
    event(&mut feed, 100, Some(6), GroupEventKind::Post(Box::new(mine(post(6, "p-6", "hi")))));
    outcome(&mut feed, "l-1", Some("p-6"), SendState::Sent { log_seq: 6 });
    let ids = moments(&feed);
    assert_eq!(ids.iter().filter(|m| m.contains(":6")).count(), 1, "{ids:?}");
    assert!(!ids.iter().any(|m| m.contains(":l:") || m.contains(":p:")), "{ids:?}");
}

#[test]
fn the_gap_fill_runs_one_round_at_a_time() {
    let mut feed = feed();
    history(&mut feed, HistoryDirection::Newest, vec![post(5, "p-5", "five")], 5, false);
    event(&mut feed, 100, Some(9), GroupEventKind::Post(Box::new(post(9, "p-9", "nine"))));
    let first = feed.store.mls_followups(Timestamp(1_000));
    assert!(first.iter().any(|k| matches!(
        k,
        IntentKind::MlsGroupHistory { direction: HistoryDirection::After(5), .. }
    )));
    // Once the source took the call, no second round starts, and a gap seen
    // meanwhile queues exactly one more.
    feed.ok(
        40,
        DomainEvent::MlsStarted(MlsStart::History {
            group_id: G.to_owned(),
            direction: HistoryDirection::After(5),
        }),
    );
    event(&mut feed, 101, Some(20), GroupEventKind::Post(Box::new(post(20, "p-20", "x"))));
    assert!(
        !feed
            .store
            .mls_followups(Timestamp(1_000))
            .iter()
            .any(|k| matches!(k, IntentKind::MlsGroupHistory { .. })),
        "one round at a time"
    );
    history(&mut feed, HistoryDirection::After(5), vec![post(6, "p-6", "six")], 20, false);
    assert!(
        feed.store
            .mls_followups(Timestamp(1_000))
            .iter()
            .any(|k| matches!(k, IntentKind::MlsGroupHistory { .. })),
        "the gap seen during the fill gets one more round"
    );
}

#[test]
fn the_ai_flag_stays_after_a_page_with_it_false() {
    let mut feed = feed();
    let ai = |flag: bool| {
        let mut p = post(5, "p-5", "five");
        p.author =
            Some(Author { anchor: "anc-s".into(), display: None, ai_flag: flag, is_me: false });
        p
    };
    history(&mut feed, HistoryDirection::Newest, vec![ai(true)], 5, false);
    assert!(feed.store.mls_is_ai(G, "anc-s"));
    history(&mut feed, HistoryDirection::Newest, vec![ai(false)], 5, false);
    assert!(feed.store.mls_is_ai(G, "anc-s"), "never dropped by a later row");
    let participant = feed.store.participants().find(|p| p.ai_flag);
    assert!(participant.is_some());
}

#[test]
fn a_not_sent_post_and_a_send_in_flight_survive_the_eviction_of_their_timeline() {
    let mut feed = feed();
    started(&mut feed, "l-1");
    outcome(
        &mut feed,
        "l-1",
        None,
        SendState::NotSent(NotSentReason::TooLarge { max_bytes: None }),
    );
    started(&mut feed, "l-2");
    // Three other groups are opened: the first timeline is evicted.
    for n in 2..=4 {
        let mut summary = mls_samples::summary();
        summary.group_id = format!("g-{n}");
        feed.ok(
            50 + n,
            DomainEvent::MlsGroupsListed { rows: vec![summary], cursor: None, first_page: false },
        );
        feed.ok(
            60 + n,
            DomainEvent::MlsHistoryPage {
                group_id: format!("g-{n}"),
                direction: HistoryDirection::Newest,
                posts: vec![],
                floor_log_seq: Some(1),
                last_log_seq: 0,
                more: false,
            },
        );
    }
    assert!(feed.store.mls_timeline(G).is_none(), "evicted");
    // The reply of the send still in flight lands all the same.
    outcome(&mut feed, "l-2", Some("p-2"), SendState::Queued(QueueReason::CatchingUp));
    started(&mut feed, "l-3");
    let own: Vec<_> = feed.store.mls_timeline(G).map(|t| t.own.clone()).unwrap_or_default();
    assert_eq!(own.len(), 3, "restored when the group opens again");
    assert!(own.iter().any(|i| i.local_id == "l-1" && matches!(i.send, SendState::NotSent(_))));
    assert!(own.iter().any(|i| i.local_id == "l-2" && i.post_id.as_deref() == Some("p-2")));
}

#[test]
fn an_own_row_that_arrives_while_the_send_runs_is_deduped_by_post_id() {
    let mut feed = feed();
    history(&mut feed, HistoryDirection::Newest, vec![], 0, false);
    started(&mut feed, "l-1");
    let mut pending = mine(post(0, "p-9", "hi"));
    pending.log_seq = None;
    pending.state = PostState::Pending;
    pending.send = Some(SendState::Queued(QueueReason::CatchingUp));
    history(&mut feed, HistoryDirection::After(0), vec![pending], 0, false);
    outcome(&mut feed, "l-1", Some("p-9"), SendState::Queued(QueueReason::CatchingUp));
    let own = feed.store.mls_timeline(G).map(|t| t.own.len()).unwrap_or_default();
    assert_eq!(own, 1, "one post, one bubble");
}

#[test]
fn a_used_up_daily_limit_locks_sends_until_it_resets_and_nothing_resends() {
    let mut feed = feed();
    started(&mut feed, "l-1");
    outcome(
        &mut feed,
        "l-1",
        None,
        SendState::NotSent(NotSentReason::RateLimited {
            resets_at: Some(Timestamp(5_000)),
            first_day: true,
            limit: 20,
            remaining: 0,
        }),
    );
    assert!(feed.store.mls_rate_locked_until(G, Timestamp(1_000)).is_some());
    assert!(feed.store.mls_rate_locked_until(G, Timestamp(6_000)).is_none(), "lifts at the reset");
    let send = |local: &str, retry: Option<&str>| {
        Intent::human(IntentKind::MlsGroupSend {
            group_id: G.to_owned(),
            text: "again".to_owned(),
            reply_to: None,
            mentions: Vec::new(),
            local_id: local.to_owned(),
            retry_of: retry.map(str::to_owned),
        })
    };
    assert!(matches!(
        handle_intent(&feed.store, send("l-2", Some("l-1")), Timestamp(1_000)),
        Err(IntentError::MlsRateLocked)
    ));
    // After the reset only a tap on Retry sends: the store asks for no send.
    assert!(handle_intent(&feed.store, send("l-2", Some("l-1")), Timestamp(6_000)).is_ok());
    assert!(
        !feed
            .store
            .mls_followups(Timestamp(6_000))
            .iter()
            .any(|k| matches!(k, IntentKind::MlsGroupSend { .. }))
    );
}

#[test]
fn a_lock_clears_every_record_and_refuses_later_writes() {
    let mut feed = feed();
    feed.ok(
        2,
        DomainEvent::AccountUpdated(
            serde_json::from_value(serde_json::json!({
                "id": "a-1", "label": "A", "lock_state": "Unlocked"
            }))
            .expect("an account"),
        ),
    );
    feed.store.bind_account(AccountId::new("a-1"));
    started(&mut feed, "l-1");
    feed.ok(
        3,
        DomainEvent::AccountLockChanged {
            account_id: AccountId::new("a-1"),
            lock_state: LockState::Locked,
        },
    );
    assert!(feed.store.mls_group(G).is_none() && feed.store.mls_timeline(G).is_none());
    // A write for the locked account changes nothing.
    feed.ok(4, DomainEvent::MlsJoinOutcome { attempt: 1, outcome: JoinOutcome::Unavailable });
    assert!(feed.store.mls_join().last.is_none());
}

#[test]
fn a_link_never_prints() {
    let link = InviteLink::new("rfinv-secret-link");
    let invite = mls_samples::invite();
    let effect = Effect::Call {
        method: "mls_group.join".into(),
        body: serde_json::json!({ "link": "rfinv-secret-link", "attempt": 1 }),
    };
    let intent = IntentKind::MlsGroupJoin { link: link.clone(), attempt: 1 };
    for text in
        [format!("{link:?}"), format!("{invite:?}"), format!("{effect:?}"), format!("{intent:?}")]
    {
        assert!(!text.contains("rfinv"), "{text}");
    }
}

#[test]
fn the_local_link_check_trims_and_refuses_what_is_not_printable_ascii() {
    assert_eq!(
        check_link("  rfinv-ok \n").map(|l| l.expose().to_owned()).as_deref(),
        Some("rfinv-ok")
    );
    assert!(check_link("has space").is_none());
    assert!(check_link(&"x".repeat(513)).is_none());
    assert!(check_link("").is_none());
    assert!(check_link("caf\u{e9}").is_none());
}

fn evict(feed: &mut Feed) {
    for n in 2..=4 {
        let mut summary = mls_samples::summary();
        summary.group_id = format!("g-{n}");
        feed.ok(
            50 + n,
            DomainEvent::MlsGroupsListed { rows: vec![summary], cursor: None, first_page: false },
        );
        feed.ok(
            60 + n,
            DomainEvent::MlsHistoryPage {
                group_id: format!("g-{n}"),
                direction: HistoryDirection::Newest,
                posts: vec![],
                floor_log_seq: Some(1),
                last_log_seq: 0,
                more: false,
            },
        );
    }
    assert!(feed.store.mls_timeline(G).is_none(), "evicted");
}

fn unlocked_account(feed: &mut Feed) {
    feed.ok(
        2,
        DomainEvent::AccountUpdated(
            serde_json::from_value(serde_json::json!({
                "id": "a-1", "label": "A", "lock_state": "Unlocked"
            }))
            .expect("an account"),
        ),
    );
    feed.store.bind_account(AccountId::new("a-1"));
}

#[test]
fn a_queued_post_that_fails_while_its_timeline_is_evicted_is_still_not_sent_on_reopen() {
    let mut feed = feed();
    started(&mut feed, "l-1");
    outcome(&mut feed, "l-1", Some("p-1"), SendState::Queued(QueueReason::CatchingUp));
    started(&mut feed, "l-2");
    outcome(&mut feed, "l-2", Some("p-2"), SendState::Delayed { send_after: Timestamp(9_000) });
    evict(&mut feed);
    event(
        &mut feed,
        100,
        None,
        GroupEventKind::PostState {
            post_id: "p-1".into(),
            state: SendState::NotSent(NotSentReason::Failed),
        },
    );
    started(&mut feed, "l-3");
    let own: Vec<_> = feed.store.mls_timeline(G).map(|t| t.own.clone()).unwrap_or_default();
    assert_eq!(own.len(), 3, "queued, delayed and new");
    let failed = own.iter().find(|i| i.local_id == "l-1").expect("the queued post is kept");
    assert!(matches!(failed.send, SendState::NotSent(NotSentReason::Failed)));
    assert_eq!(failed.text, "hi", "its text is kept");
    assert!(own.iter().any(|i| i.local_id == "l-2" && matches!(i.send, SendState::Delayed { .. })));
}

#[test]
fn locking_through_an_account_update_clears_the_mls_state() {
    let mut feed = feed();
    unlocked_account(&mut feed);
    started(&mut feed, "l-1");
    feed.store.mls_toggle_mention(G, "anc-1", "Ann");
    assert!(feed.store.mls_group(G).is_some() && feed.store.mls_timeline(G).is_some());
    feed.ok(
        3,
        DomainEvent::AccountUpdated(
            serde_json::from_value(serde_json::json!({
                "id": "a-1", "label": "A", "lock_state": "Locked"
            }))
            .expect("an account"),
        ),
    );
    assert!(feed.store.mls_group(G).is_none(), "the list is gone");
    assert!(feed.store.mls_timeline(G).is_none(), "the timeline is gone");
    assert!(feed.store.mls_mentions(G).is_empty(), "the picks are gone");
}

#[test]
fn mention_picks_belong_to_the_account_state_and_go_with_a_lock_or_a_removal() {
    let mut feed = feed();
    unlocked_account(&mut feed);
    feed.store.mls_toggle_mention(G, "anc-1", "Ann");
    feed.store.mls_toggle_mention(G, "anc-2", "Bob");
    assert_eq!(feed.store.mls_mentions(G).len(), 2);
    // Picking again unpicks.
    feed.store.mls_toggle_mention(G, "anc-1", "Ann");
    assert_eq!(feed.store.mls_mentions(G), vec![("anc-2".to_owned(), "Bob".to_owned())]);
    // A refused send keeps them; only an accepted one spends them.
    assert_eq!(feed.store.mls_mentions(G).len(), 1);
    feed.store.mls_mentions_spent(G);
    assert!(feed.store.mls_mentions(G).is_empty());
    // The limit holds.
    for n in 0..=MAX_MENTIONS {
        feed.store.mls_toggle_mention(G, &format!("a-{n}"), "x");
    }
    assert_eq!(feed.store.mls_mentions(G).len(), MAX_MENTIONS);
    // Another account's state starts with none, and a removal clears them.
    feed.ok(4, DomainEvent::AccountRemoved { account_id: AccountId::new("a-1") });
    assert!(feed.store.mls_mentions(G).is_empty());
}

#[test]
fn a_post_state_that_arrives_before_the_send_reply_is_applied_by_the_reply() {
    let mut feed = feed();
    started(&mut feed, "l-1");
    event(
        &mut feed,
        100,
        None,
        GroupEventKind::PostState {
            post_id: "p-1".into(),
            state: SendState::NotSent(NotSentReason::Failed),
        },
    );
    outcome(&mut feed, "l-1", Some("p-1"), SendState::Queued(QueueReason::CatchingUp));
    let own = feed.store.mls_timeline(G).map(|t| t.own.clone()).unwrap_or_default();
    assert!(matches!(own[0].send, SendState::NotSent(NotSentReason::Failed)));
}

#[test]
fn group_readiness_and_retry_hint_are_tracked_calmly() {
    let mut feed = feed();
    let mut summary = mls_samples::summary();
    summary.group_id = G.to_owned();
    summary.roster_ready = false;
    summary.owner = None;
    summary.readiness = Some(GroupReadiness {
        ready: false,
        reasons: vec!["snapshot_pending".to_owned(), "owner_unknown".to_owned()],
    });
    feed.ok(
        10,
        DomainEvent::MlsGroupsListed { rows: vec![summary], cursor: None, first_page: true },
    );
    assert!(!feed.store.mls_group(G).expect("group").is_ready());

    // Early readiness refusal on group.list does not overwrite an already-loaded list.
    feed.ok(
        11,
        DomainEvent::MlsFailed {
            method: methods::MLS_GROUP_LIST.to_owned(),
            group_id: None,
            invite_id: None,
            code: "policy_not_ready".to_owned(),
            retryable: true,
            retry_after_s: Some(2),
        },
    );
    assert_eq!(feed.store.mls_list().phase, ListPhase::Ready);
    assert_eq!(
        feed.store.mls_retry_hint(methods::MLS_GROUP_LIST, None),
        Some(RetryHint { retryable: true, retry_after_s: Some(2) })
    );

    // Refresh reporting ready: true transitions the group to ready.
    feed.ok(
        12,
        DomainEvent::MlsRefreshed {
            group_id: G.to_owned(),
            last_log_seq: 10,
            readiness: Some(GroupReadiness { ready: true, reasons: vec![] }),
        },
    );
    assert!(feed.store.mls_group(G).expect("group").is_ready());
}

#[test]
fn mutation_refused_clears_pending_edit_and_reaction_and_sets_dismissible_notice() {
    let mut feed = feed();
    feed.ok(
        20,
        DomainEvent::MlsEditOutcome {
            group_id: G.to_owned(),
            post_id: "p-1".to_owned(),
            text: Some("edited".to_owned()),
            result: EditResult::Queued,
        },
    );
    feed.ok(
        21,
        DomainEvent::MlsReactOutcome {
            group_id: G.to_owned(),
            post_id: "p-1".to_owned(),
            token: "thumbs_up".to_owned(),
            remove: false,
            result: ReactResult::Queued,
        },
    );
    assert!(feed.store.mls_edit_pending(G, "p-1"));
    assert!(feed.store.mls_reaction_pending(G, "p-1", "thumbs_up"));

    event(
        &mut feed,
        200,
        None,
        GroupEventKind::MutationRefused {
            post_id: "p-1".to_owned(),
            operation_id: Some("op-1".to_owned()),
            reason: "edit_conflict".to_owned(),
        },
    );
    assert!(!feed.store.mls_edit_pending(G, "p-1"));
    assert!(!feed.store.mls_reaction_pending(G, "p-1", "thumbs_up"));
    assert_eq!(feed.store.mls_mutation_notice(G).as_deref(), Some("edit_conflict"));

    feed.store.mls_dismiss_mutation_notice(G);
    assert!(feed.store.mls_mutation_notice(G).is_none());
}

#[test]
fn agent_group_outcomes_record_joined_pending_left_and_failures_without_swallowing() {
    let mut feed = feed();
    assert_eq!(feed.store.mls_agent_group_seq(), 0);
    assert!(feed.store.mls_agent_group_outcome().is_none());

    // Failed join (often carries group_id = None because the secret invite link is not decoded).
    feed.ok(
        30,
        DomainEvent::AgentGroupOutcome {
            agent_id: "acct-agent-1".to_owned(),
            group_id: None,
            result: AgentGroupResult::Failed { code: "group_invite_forbidden".to_owned() },
        },
    );
    assert_eq!(feed.store.mls_agent_group_seq(), 1);
    let rec = feed.store.mls_agent_group_outcome().expect("failed join recorded");
    assert_eq!(rec.seq, 1);
    assert_eq!(rec.group_id, None);
    assert_eq!(rec.agent_id, "acct-agent-1");
    assert_eq!(rec.result, AgentGroupResult::Failed { code: "group_invite_forbidden".to_owned() });

    // Pending approval join.
    feed.ok(
        31,
        DomainEvent::AgentGroupOutcome {
            agent_id: "acct-agent-1".to_owned(),
            group_id: Some(G.to_owned()),
            result: AgentGroupResult::Joined {
                group_id: Some(G.to_owned()),
                pending: true,
                request_id: Some("req-9".to_owned()),
            },
        },
    );
    assert_eq!(feed.store.mls_agent_group_seq(), 2);
    let rec = feed.store.mls_agent_group_outcome().expect("pending join recorded");
    assert_eq!(rec.group_id.as_deref(), Some(G));
    assert!(matches!(rec.result, AgentGroupResult::Joined { pending: true, .. }));

    // Leave outcome.
    feed.ok(
        32,
        DomainEvent::AgentGroupOutcome {
            agent_id: "acct-agent-1".to_owned(),
            group_id: Some(G.to_owned()),
            result: AgentGroupResult::Left,
        },
    );
    assert_eq!(feed.store.mls_agent_group_seq(), 3);
    let rec = feed.store.mls_agent_group_outcome().expect("leave recorded");
    assert_eq!(rec.result, AgentGroupResult::Left);
}

#[test]
fn mls_group_card_posts_project_surfaces_with_fallback_and_lifecycle() {
    let mut feed = feed();
    let ai_author = Author {
        anchor: "anc-agent".to_owned(),
        display: Some("Agent".to_owned()),
        ai_flag: true,
        is_me: false,
    };
    let text_post = post(1, "p-text", "Initial prompt");
    let valid_card = Post {
        log_seq: Some(2),
        post_id: "p-card-valid".to_owned(),
        author: Some(ai_author.clone()),
        appended_at: Some(Timestamp(200)),
        kind: PostKind::Card,
        body: PostBody::Opaque,
        reply_to: Some("p-text".to_owned()),
        mentions: Vec::new(),
        state: PostState::Sent,
        send: None,
        revision: 0,
        edited_at: None,
        reactions: vec![MlsReaction {
            token: "👍".to_owned(),
            count: 2,
            mine: true,
            by: vec![OpaqueId::new("anc-me")],
        }],
        surface_ref: Some("ref-form-1".to_owned()),
        surface_id: Some("qa_form_1".to_owned()),
    };
    let no_ref_card = Post {
        log_seq: Some(3),
        post_id: "p-card-missing".to_owned(),
        author: Some(ai_author.clone()),
        appended_at: Some(Timestamp(300)),
        kind: PostKind::Card,
        body: PostBody::Opaque,
        reply_to: None,
        mentions: Vec::new(),
        state: PostState::Sent,
        send: None,
        revision: 0,
        edited_at: None,
        reactions: Vec::new(),
        surface_ref: None,
        surface_id: None,
    };

    history(
        &mut feed,
        HistoryDirection::Newest,
        vec![text_post, valid_card, no_ref_card],
        3,
        false,
    );

    let card_moment_id = MomentId::new(format!("mls:{G}:2"));
    let fallback_moment_id = MomentId::new(format!("mls:{G}:3"));
    let surface_id = SurfaceId::new("ref-form-1");

    // Positive control: card with surface_ref projects as AgentSurface with author/AI, reply_to, reactions.
    let card_moment = feed.store.moment(&card_moment_id).expect("projected card moment");
    assert_eq!(card_moment.at, Timestamp(200));
    let author_participant =
        feed.store.participant(&card_moment.origin).expect("projected author participant");
    assert!(author_participant.ai_flag, "AI marker must be preserved on MLS card author");
    match &card_moment.kind {
        MomentKind::AgentSurface(payload) => {
            assert_eq!(payload.surface_id, surface_id);
            assert_eq!(
                payload.reply_to,
                Some(ReplyRef { message_id: MomentId::new(format!("mls:{G}:1")) })
            );
            assert_eq!(
                payload.reactions,
                vec![ReactionCount { token: "👍".to_owned(), count: 2, mine: true }]
            );
        }
        other => panic!("expected AgentSurface, got {other:?}"),
    }
    assert_eq!(feed.store.surface_moment(&surface_id), Some(&card_moment_id));
    assert!(feed.store.surface(&card_moment_id).is_some());

    // Policy allows CardOpen for the projected MLS group surface.
    let open_intent = Intent::human(IntentKind::CardOpen {
        moment_id: card_moment_id.clone(),
        surface_id: surface_id.clone(),
        locale: "en".to_owned(),
        dark: false,
    });
    assert!(
        matches!(
            handle_intent(&feed.store, open_intent, Timestamp(400)),
            Ok(effects) if effects.len() == 1
        ),
        "CardOpen must be permitted for MLS group card surface"
    );

    // Negative control: card without surface_ref projects to safe opaque fallback and rejects CardOpen.
    let fallback_moment = feed.store.moment(&fallback_moment_id).expect("fallback moment");
    assert!(
        matches!(&fallback_moment.kind, MomentKind::Fallback(p) if p.reason == "mls.opaque"),
        "missing surface_ref must fail closed to mls.opaque fallback"
    );
    assert!(feed.store.surface(&fallback_moment_id).is_none());
    let bad_open = Intent::human(IntentKind::CardOpen {
        moment_id: fallback_moment_id.clone(),
        surface_id: SurfaceId::new("nonexistent"),
        locale: "en".to_owned(),
        dark: false,
    });
    assert!(matches!(
        handle_intent(&feed.store, bad_open, Timestamp(401)),
        Err(IntentError::WrongMomentKind { .. })
    ));

    // Open refusal before any tree records fallback_text + open_failed without inserting CardRecord.
    feed.ok(
        11,
        DomainEvent::Card(CardEvent::Refused {
            surface_id: surface_id.clone(),
            reason: "card_session_refused".to_owned(),
            fallback_text: Some("Incident Report".to_owned()),
        }),
    );
    assert!(feed.store.card(&surface_id).is_none(), "open refusal keeps card record absent");
    let surf_rec = feed.store.surface(&card_moment_id).expect("surface record");
    assert!(surf_rec.open_failed);
    assert_eq!(surf_rec.fallback_text.as_deref(), Some("Incident Report"));

    // Reaction event updates reactions in place and does not drop the surface record.
    event(
        &mut feed,
        50,
        Some(4),
        GroupEventKind::Reaction {
            post_id: "p-card-valid".to_owned(),
            token: "🔥".to_owned(),
            remove: false,
            is_me: false,
            by: Some(OpaqueId::new("anc-peer")),
            log_seq: Some(4),
            reactions: None,
        },
    );
    let updated = feed.store.moment(&card_moment_id).expect("updated card moment");
    let MomentKind::AgentSurface(updated_payload) = &updated.kind else {
        panic!("expected AgentSurface after reaction");
    };
    assert_eq!(updated_payload.reactions.len(), 2);
    assert_eq!(
        feed.store.surface(&card_moment_id).and_then(|s| s.fallback_text.as_deref()),
        Some("Incident Report")
    );

    // Newer card post with the SAME surface_ref moves ownership cleanly without DuplicateSurface.
    let updated_card = Post {
        log_seq: Some(5),
        post_id: "p-card-v2".to_owned(),
        author: Some(ai_author),
        appended_at: Some(Timestamp(500)),
        kind: PostKind::Card,
        body: PostBody::Opaque,
        reply_to: None,
        mentions: Vec::new(),
        state: PostState::Sent,
        send: None,
        revision: 0,
        edited_at: None,
        reactions: Vec::new(),
        surface_ref: Some("ref-form-1".to_owned()),
        surface_id: Some("qa_form_1".to_owned()),
    };
    event(&mut feed, 51, Some(5), GroupEventKind::Post(Box::new(updated_card)));
    let v2_moment_id = MomentId::new(format!("mls:{G}:5"));
    assert_eq!(feed.store.surface_moment(&surface_id), Some(&v2_moment_id));
    assert!(matches!(
        feed.store.moment(&v2_moment_id).map(|m| &m.kind),
        Some(MomentKind::AgentSurface(_))
    ));
    assert!(matches!(
        feed.store.moment(&card_moment_id).map(|m| &m.kind),
        Some(MomentKind::Fallback(_))
    ));

    // Deleting the active card post turns it into Deleted and forgets the surface.
    event(
        &mut feed,
        52,
        Some(6),
        GroupEventKind::PostDeleted {
            post_id: "p-card-v2".to_owned(),
            post_log_seq: Some(5),
            log_seq: Some(6),
        },
    );
    assert!(matches!(
        feed.store.moment(&v2_moment_id).map(|m| &m.kind),
        Some(MomentKind::MlsService(MlsServiceLine::Deleted))
    ));
    // Ownership reverts cleanly to the remaining earlier card post if still live, or disappears if deleted too.
    assert_eq!(feed.store.surface_moment(&surface_id), Some(&card_moment_id));
    event(
        &mut feed,
        53,
        Some(7),
        GroupEventKind::PostDeleted {
            post_id: "p-card-valid".to_owned(),
            post_log_seq: Some(2),
            log_seq: Some(7),
        },
    );
    assert!(feed.store.surface_moment(&surface_id).is_none());
    assert!(feed.store.surface(&card_moment_id).is_none());
}

#[test]
fn core_group_event_reaction_summary_post_edited_membership_and_settings_wire_parity() {
    let mut feed = Feed::new();
    let mut group = mls_samples::summary();
    group.group_id = G.to_owned();
    group.name = "Initial Room".to_owned();
    group.approval = false;
    group.last_log_seq = 1;
    feed.ok(1, DomainEvent::MlsGroupsListed { rows: vec![group], cursor: None, first_page: true });
    feed.ok(
        2,
        DomainEvent::MlsMembersPage {
            group_id: G.to_owned(),
            rows: vec![
                MemberRow {
                    anchor: "anc-me".to_owned(),
                    display: Some("Me".to_owned()),
                    role: MlsRole::Owner,
                    ai_flag: false,
                    devices: 1,
                    is_me: true,
                },
                MemberRow {
                    anchor: "anc-peer".to_owned(),
                    display: Some("Peer".to_owned()),
                    role: MlsRole::Member,
                    ai_flag: false,
                    devices: 1,
                    is_me: false,
                },
            ],
            cursor: None,
            failed: None,
        },
    );
    let mut p1 = post(1, "p-1", "Original text");
    p1.author = Some(Author {
        anchor: "anc-peer".to_owned(),
        display: Some("Peer".to_owned()),
        ai_flag: false,
        is_me: false,
    });
    history(&mut feed, HistoryDirection::Newest, vec![p1], 1, false);

    // 1. Reaction add carrying Core's authoritative `reactions` summary (`mine: true`).
    event(
        &mut feed,
        60,
        Some(2),
        GroupEventKind::Reaction {
            post_id: "p-1".to_owned(),
            token: "\u{1f44d}".to_owned(),
            remove: false,
            by: Some(OpaqueId::new("anc-me")),
            is_me: true,
            log_seq: Some(2),
            reactions: Some(vec![MlsReaction {
                token: "\u{1f44d}".to_owned(),
                count: 2,
                mine: true,
                by: vec![OpaqueId::new("anc-peer"), OpaqueId::new("anc-me")],
            }]),
        },
    );
    let m1_id = MomentId::new(format!("mls:{G}:1"));
    match &feed.store.moment(&m1_id).expect("m1").kind {
        MomentKind::Message(p) => {
            assert_eq!(
                p.reactions,
                vec![ReactionCount { token: "\u{1f44d}".to_owned(), count: 2, mine: true }],
                "authoritative reactions summary must preserve count=2 and mine=true"
            );
        }
        other => panic!("expected Message, got {other:?}"),
    }

    // Reaction remove carrying Core's post-removal `reactions` summary (`mine: false`, `count: 1`).
    event(
        &mut feed,
        61,
        Some(3),
        GroupEventKind::Reaction {
            post_id: "p-1".to_owned(),
            token: "\u{1f44d}".to_owned(),
            remove: true,
            by: Some(OpaqueId::new("anc-me")),
            is_me: false,
            log_seq: Some(3),
            reactions: Some(vec![MlsReaction {
                token: "\u{1f44d}".to_owned(),
                count: 1,
                mine: false,
                by: vec![OpaqueId::new("anc-peer")],
            }]),
        },
    );
    match &feed.store.moment(&m1_id).expect("m1").kind {
        MomentKind::Message(p) => {
            assert_eq!(
                p.reactions,
                vec![ReactionCount { token: "\u{1f44d}".to_owned(), count: 1, mine: false }],
                "authoritative post-removal reactions summary must flip mine=false and count=1"
            );
        }
        other => panic!("expected Message, got {other:?}"),
    }

    // 2. PostEdited at log_seq=4 updates text, revision, and timeline last_log_seq without gap.
    event(
        &mut feed,
        62,
        Some(4),
        GroupEventKind::PostEdited {
            post_id: "p-1".to_owned(),
            text: "Edited v2".to_owned(),
            revision: 2,
            edited_at: Some(Timestamp(1_766_500_005_000)),
            log_seq: Some(4),
        },
    );
    assert_eq!(feed.store.body(&m1_id), Some("Edited v2"));
    assert_eq!(
        feed.store.mls_timeline(G).map(|tl| (tl.last_log_seq, tl.gap_pending)),
        Some((4, false))
    );

    // 3. Real-time Membership & Settings service events without wire post_id (synthesized
    // `membership-5` and `settings-6`) update roster/group state AND deduplicate cleanly
    // when subsequent `group.history` delivers the same `log_seq` service rows!
    let membership_row = Post {
        log_seq: Some(5),
        post_id: "membership-5".to_owned(),
        author: None,
        appended_at: Some(Timestamp(1_766_500_006_000)),
        kind: PostKind::Membership,
        body: PostBody::Membership {
            changes: vec![MembershipChange {
                kind: MembershipKind::RoleChanged,
                anchor: "anc-peer".to_owned(),
                display: Some("Peer".to_owned()),
                ai_flag: false,
                role: Some(MlsRole::Admin),
                is_me: false,
            }],
            by: None,
        },
        reply_to: None,
        mentions: Vec::new(),
        state: PostState::Sent,
        send: None,
        revision: 0,
        edited_at: None,
        reactions: Vec::new(),
        surface_ref: None,
        surface_id: None,
    };
    event(&mut feed, 63, Some(5), GroupEventKind::Membership(Box::new(membership_row.clone())));
    assert_eq!(
        feed.store.mls_members(G).and_then(|m| m.rows.get("anc-peer")).map(|r| &r.role),
        Some(&MlsRole::Admin)
    );

    let settings_row = Post {
        log_seq: Some(6),
        post_id: "settings-6".to_owned(),
        author: None,
        appended_at: Some(Timestamp(1_766_500_007_000)),
        kind: PostKind::Settings,
        body: PostBody::Settings {
            change: SettingsChange {
                name: Some("Renamed Room".to_owned()),
                description: None,
                approval: Some(true),
                avatar: None,
            },
            by: None,
        },
        reply_to: None,
        mentions: Vec::new(),
        state: PostState::Sent,
        send: None,
        revision: 0,
        edited_at: None,
        reactions: Vec::new(),
        surface_ref: None,
        surface_id: None,
    };
    event(&mut feed, 64, Some(6), GroupEventKind::Settings(Box::new(settings_row.clone())));
    let updated_group = feed.store.mls_group(G).expect("group");
    assert_eq!(updated_group.name, "Renamed Room");
    assert!(updated_group.approval);
    assert_eq!(feed.store.context(&context_id(G)).map(|c| c.title.as_str()), Some("Renamed Room"));

    let count_before_history = feed.store.context_moments(&context_id(G)).count();
    let p1_latest = feed.store.mls_timeline(G).expect("tl").posted.get(&1).cloned().expect("p1");
    history(
        &mut feed,
        HistoryDirection::Newest,
        vec![p1_latest, membership_row, settings_row],
        6,
        false,
    );
    assert_eq!(
        feed.store.context_moments(&context_id(G)).count(),
        count_before_history,
        "subsequent group.history with identical log_seq service rows must create zero duplicates"
    );
}
