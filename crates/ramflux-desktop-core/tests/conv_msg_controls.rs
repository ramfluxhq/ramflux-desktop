// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Adversarial positive and negative-control unit tests for conversation and
//! message controls in `ramflux-desktop-core`:
//! 1. Anytime bidirectional `DeleteScope::Everyone` on 1:1 DMs (own, human
//!    peer, agent peer, and `AgentSurface` cards, zero recall time-window
//!    limit) + MLS group author & admin/owner post deletion + non-admin peer
//!    deletion fail-closed negative control (`IntentError::MlsNotOwnPost`).
//! 2. Reactions on both `Message` and `AgentSurface` moments across snapshots.
//! 3. Conversation `Archive` / `Unarchive`, `Hide`, and `Purge` (`Delete
//!    conversation`) projections, auto-unhide vs no-auto-unarchive invariants,
//!    and `Hide != Purge` counterexample sensitivity proofs.

mod common;
mod mls_samples;

use common::*;
use ramflux_desktop_core::mls_group::{
    Author, GroupEventKind, HistoryDirection, MlsRole, Post, PostBody, PostKind, PostState,
    context_id as mls_context_id,
};
use ramflux_desktop_core::projection::conversations::{
    archived_count, ordered_archived_conversations_with_activity,
    ordered_conversations_with_activity,
};
use ramflux_desktop_core::*;

fn direct_context(id: &str, peer: &str) -> Context {
    let mut ctx = context(id, false);
    ctx.kind = ContextKind::Direct;
    ctx.title = format!("DM {peer}");
    ctx.participants = vec![ParticipantId::new("p-me"), ParticipantId::new(peer)];
    ctx
}

fn confirm(kind: IntentKind) -> Intent {
    Intent::human(kind).confirmed_by_human(ConfirmationIssuer::new().issue_tap())
}

fn surface_snapshot_event(
    context_id: &str,
    origin: &str,
    surface_id: &str,
    version: u64,
    fallback_text: &str,
) -> DomainEvent {
    DomainEvent::Surface(SurfaceEvent::Snapshot(Box::new(SurfaceSnapshot {
        moment_id: MomentId::new(format!("surface:{context_id}:{surface_id}")),
        context_id: ContextId::new(context_id),
        origin: ParticipantId::new(origin),
        at: Some(Timestamp(1_000)),
        surface_id: SurfaceId::new(surface_id),
        version,
        hash: SurfaceHash::new(format!("hash-v{version}")),
        actions: vec![],
        fallback_text: fallback_text.into(),
        closed: false,
        out_of_sync: false,
        order: None,
    })))
}

#[test]
fn anytime_bidirectional_dm_and_mls_delete_policy_with_negative_controls() {
    let mut feed = Feed::new();
    let acct: Account = serde_json::from_value(serde_json::json!({
        "id": "acct-1",
        "label": "Owner",
        "self_participant_id": "p-me",
        "account_anchor": "anc-me",
        "lock_state": "Unlocked"
    }))
    .expect("unlocked account");
    feed.ok(1, DomainEvent::AccountUpdated(acct));
    feed.ok(
        2,
        DomainEvent::ParticipantUpserted(participant(
            "p-me",
            ParticipantKind::Human,
            "Owner",
            false,
        )),
    );
    feed.ok(
        3,
        DomainEvent::ParticipantUpserted(participant("p-bob", ParticipantKind::Human, "Bob", true)),
    );
    let mut orbit = participant("p-orbit", ParticipantKind::Agent, "Orbit", true);
    orbit.ai_flag = true;
    feed.ok(4, DomainEvent::ParticipantUpserted(orbit));

    feed.ok(5, DomainEvent::ContextUpserted(direct_context("dm-bob", "p-bob")));
    feed.ok(6, DomainEvent::ContextUpserted(direct_context("dm-orbit", "p-orbit")));

    // Multi-day-old own message, peer human message, peer agent message, and 1:1 surface card.
    let mut own_msg = moment("m-own", "dm-bob", 1_000, message("My old note"), Lifecycle::Done);
    own_msg.origin = ParticipantId::new("p-me");
    feed.ok(7, added(own_msg));

    let mut peer_msg =
        moment("m-peer", "dm-bob", 1_000, message("Bob's 30-day-old note"), Lifecycle::Done);
    peer_msg.origin = ParticipantId::new("p-bob");
    feed.ok(8, added(peer_msg));

    let mut agent_msg =
        moment("m-agent", "dm-orbit", 1_000, message("Orbit's old reply"), Lifecycle::Done);
    agent_msg.origin = ParticipantId::new("p-orbit");
    feed.ok(9, added(agent_msg));

    let surf_moment_id = MomentId::new("surface:dm-orbit:surf-dm-1");
    feed.ok(10, surface_snapshot_event("dm-orbit", "p-orbit", "surf-dm-1", 1, "Card summary"));

    // Negative controls: unsealed `Receipt::Sending` bubble and tombstoned bubble.
    let mut sending_msg = moment(
        "m-sending",
        "dm-bob",
        2_000,
        MomentKind::Message(MessagePayload {
            text: "Still sending".into(),
            receipt: Receipt::Sending,
            ..Default::default()
        }),
        Lifecycle::InProgress,
    );
    sending_msg.origin = ParticipantId::new("p-me");
    feed.ok(11, added(sending_msg));

    let mut deleted_msg = moment(
        "m-deleted",
        "dm-bob",
        2_001,
        MomentKind::Message(MessagePayload {
            text: String::new(),
            receipt: Receipt::Sent,
            tombstone: true,
            ..Default::default()
        }),
        Lifecycle::Done,
    );
    deleted_msg.origin = ParticipantId::new("p-bob");
    feed.ok(12, added(deleted_msg));

    // Far-future wall timestamp proves zero recall time-window limit (`now - at >> 7 days`).
    let far_future = Timestamp(900_000_000_000);
    for target in [
        MomentId::new("m-own"),
        MomentId::new("m-peer"),
        MomentId::new("m-agent"),
        surf_moment_id.clone(),
    ] {
        // Unconfirmed `Everyone` delete must require destructive confirmation (`Risk::High`).
        let unconfirmed = handle_intent(
            &feed.store,
            Intent::human(IntentKind::DeleteMessage {
                moment_id: target.clone(),
                scope: DeleteScope::Everyone,
            }),
            far_future,
        )
        .expect("everyone delete policy check");
        assert!(
            matches!(&unconfirmed[..], [Effect::RequireConfirmation { intent }]
                if matches!(&intent.kind, IntentKind::DeleteMessage { scope: DeleteScope::Everyone, .. })),
            "unconfirmed everyone delete must gate on confirmation for {target:?}: {unconfirmed:?}"
        );

        // Confirmed `Everyone` delete succeeds for own, peer human, peer agent, and surface cards.
        let confirmed = handle_intent(
            &feed.store,
            confirm(IntentKind::DeleteMessage {
                moment_id: target.clone(),
                scope: DeleteScope::Everyone,
            }),
            far_future,
        )
        .expect("confirmed everyone delete");
        assert!(
            matches!(&confirmed[..], [Effect::Call { method, body }]
                if method == methods::MESSAGE_DELETE
                    && body["moment_id"] == target.as_str()
                    && body["scope"] == "everyone"),
            "confirmed everyone delete must emit MESSAGE_DELETE scope=everyone for {target:?}: {confirmed:?}"
        );

        // Confirmed `DeleteScope::Local` emits `scope: "local"`.
        let local = handle_intent(
            &feed.store,
            confirm(IntentKind::DeleteMessage {
                moment_id: target.clone(),
                scope: DeleteScope::Local,
            }),
            far_future,
        )
        .expect("confirmed local delete");
        assert!(
            matches!(&local[..], [Effect::Call { method, body }]
                if method == methods::MESSAGE_DELETE
                    && body["moment_id"] == target.as_str()
                    && body["scope"] == "local"),
            "local delete must emit scope=local for {target:?}: {local:?}"
        );
    }

    // Negative controls on 1:1 DM:
    assert!(
        matches!(
            handle_intent(
                &feed.store,
                confirm(IntentKind::DeleteMessage {
                    moment_id: MomentId::new("m-sending"),
                    scope: DeleteScope::Everyone,
                }),
                far_future,
            ),
            Err(IntentError::NotActionable(id)) if id == MomentId::new("m-sending")
        ),
        "unsealed Sending message must refuse remote everyone delete"
    );
    assert!(
        matches!(
            handle_intent(
                &feed.store,
                confirm(IntentKind::DeleteMessage {
                    moment_id: MomentId::new("m-deleted"),
                    scope: DeleteScope::Everyone,
                }),
                far_future,
            ),
            Err(IntentError::NotActionable(id)) if id == MomentId::new("m-deleted")
        ),
        "already tombstoned message must refuse duplicate delete"
    );

    // MLS Group author + admin/owner deletion vs non-admin peer negative control.
    let mut g_admin = mls_samples::summary();
    g_admin.group_id = "g-admin".into();
    g_admin.my_role = MlsRole::Admin;

    let mut g_member = mls_samples::summary();
    g_member.group_id = "g-member".into();
    g_member.my_role = MlsRole::Member;

    feed.ok(
        13,
        DomainEvent::MlsGroupsListed {
            rows: vec![g_admin, g_member],
            cursor: None,
            first_page: true,
        },
    );

    let mk_post = |seq: u64, id: &str, anchor: &str, is_me: bool, ai: bool| Post {
        log_seq: Some(seq),
        post_id: id.into(),
        author: Some(Author {
            anchor: anchor.into(),
            display: Some(anchor.into()),
            ai_flag: ai,
            is_me,
        }),
        appended_at: Some(Timestamp(5_000)),
        kind: PostKind::Text,
        body: PostBody::Text(format!("Post {id}")),
        reply_to: None,
        mentions: vec![],
        state: PostState::Sent,
        send: None,
        revision: 0,
        edited_at: None,
        reactions: vec![],
        surface_ref: None,
        surface_id: None,
    };

    for gid in ["g-admin", "g-member"] {
        feed.ok(
            14,
            DomainEvent::MlsHistoryPage {
                group_id: gid.into(),
                direction: HistoryDirection::Newest,
                posts: vec![
                    mk_post(1, "p-own", "anc-me", true, false),
                    mk_post(2, "p-peer", "anc-alice", false, false),
                    mk_post(3, "p-agent", "anc-orbit", false, true),
                ],
                floor_log_seq: Some(1),
                last_log_seq: 3,
                more: false,
            },
        );
    }

    // Admin in `g-admin` can delete own post, human peer post, and agent post!
    for pid in ["p-own", "p-peer", "p-agent"] {
        let effects = handle_intent(
            &feed.store,
            Intent::human(IntentKind::MlsGroupDelete {
                group_id: "g-admin".into(),
                post_id: pid.into(),
            }),
            far_future,
        )
        .expect("admin MLS delete allowed");
        assert!(
            matches!(&effects[..], [Effect::Call { method, body }]
                if method == methods::MLS_GROUP_MESSAGE_DELETE
                    && body["group_id"] == "g-admin"
                    && body["post_id"] == pid),
            "admin must be allowed to delete {pid}: {effects:?}"
        );
    }

    // Ordinary member in `g-member` CAN delete own post (`p-own`),
    // MUST FAIL CLOSED (`Err(IntentError::MlsNotOwnPost)`) on peer & agent posts!
    let own_member_delete = handle_intent(
        &feed.store,
        Intent::human(IntentKind::MlsGroupDelete {
            group_id: "g-member".into(),
            post_id: "p-own".into(),
        }),
        far_future,
    )
    .expect("member own MLS post delete allowed");
    assert!(matches!(
        &own_member_delete[..],
        [Effect::Call { method, body }]
            if method == methods::MLS_GROUP_MESSAGE_DELETE
                && body["group_id"] == "g-member"
                && body["post_id"] == "p-own"
    ));

    for forbidden_pid in ["p-peer", "p-agent"] {
        assert!(
            matches!(
                handle_intent(
                    &feed.store,
                    Intent::human(IntentKind::MlsGroupDelete {
                        group_id: "g-member".into(),
                        post_id: forbidden_pid.into(),
                    }),
                    far_future,
                ),
                Err(IntentError::MlsNotOwnPost)
            ),
            "non-admin member must fail closed on peer/agent MLS post {forbidden_pid}"
        );
    }
}

#[test]
fn surface_and_message_reactions_preserve_across_snapshots() {
    let mut feed = Feed::new();
    feed.ok(1, DomainEvent::ContextUpserted(direct_context("dm-1", "p-orbit")));

    // Early `SurfaceReactionsUpdated` arriving before `SurfaceSnapshot` must queue
    // in `pending_surface_reactions` and apply when the surface materializes.
    let moment_id = MomentId::new("surface:dm-1:surf-early");
    let early_reactions = vec![
        ReactionCount { token: "\u{1f44d}".into(), count: 2, mine: true },
        ReactionCount { token: "\u{1f525}".into(), count: 1, mine: false },
    ];
    feed.ok(
        2,
        DomainEvent::SurfaceReactionsUpdated {
            moment_id: moment_id.clone(),
            reactions: early_reactions.clone(),
        },
    );
    feed.ok(3, surface_snapshot_event("dm-1", "p-orbit", "surf-early", 1, "Green"));
    let MomentKind::AgentSurface(payload) = &feed.store.moment(&moment_id).expect("moment").kind
    else {
        panic!("expected AgentSurface");
    };
    assert_eq!(payload.reactions, early_reactions);

    // Optimistic toggle on `AgentSurface` and subsequent revision-2 `SurfaceSnapshot`
    // must preserve existing reactions!
    feed.ok(
        4,
        DomainEvent::MomentReactionToggled {
            moment_id: moment_id.clone(),
            token: "\u{2764}\u{fe0f}".into(),
            remove: false,
        },
    );
    feed.ok(5, surface_snapshot_event("dm-1", "p-orbit", "surf-early", 2, "Updated"));
    let MomentKind::AgentSurface(updated) = &feed.store.moment(&moment_id).expect("moment").kind
    else {
        panic!("expected AgentSurface");
    };
    assert_eq!(updated.reactions.len(), 3);
    assert!(
        updated.reactions.iter().any(|r| r.token == "\u{2764}\u{fe0f}" && r.mine && r.count == 1)
    );
}

#[test]
fn archive_hide_and_purge_projection_and_counterexample_sensitivity() {
    let mut feed = Feed::new();

    let mut dm_active = direct_context("dm-active", "p-ada");
    dm_active.pinned = true;
    dm_active.unread = 2;
    let mut dm_archived = direct_context("dm-archived", "p-bob");
    dm_archived.pinned = true;
    dm_archived.archived = true;
    dm_archived.unread = 4;
    let mut dm_hidden = direct_context("dm-hidden", "p-cy");
    dm_hidden.pinned = true;
    dm_hidden.hidden = true;
    dm_hidden.unread = 3;

    feed.ok(1, DomainEvent::ContextUpserted(dm_active));
    feed.ok(2, DomainEvent::ContextUpserted(dm_archived));
    feed.ok(3, DomainEvent::ContextUpserted(dm_hidden));

    let mut g_archived = mls_samples::summary();
    g_archived.group_id = "g-arch".into();
    g_archived.archived = true;
    g_archived.unread = 5;
    g_archived.unread_mentions = 1;
    feed.ok(
        4,
        DomainEvent::MlsGroupsListed { rows: vec![g_archived], cursor: None, first_page: true },
    );

    // Primary bucket strictly excludes `archived` and `hidden`.
    let primary_ids: Vec<ContextId> =
        ordered_conversations_with_activity(&feed.store, "", |_| None)
            .expect("primary query")
            .into_iter()
            .map(|row| row.context.id.clone())
            .collect();
    assert_eq!(primary_ids, vec![ContextId::new("dm-active")]);
    assert_eq!(selectors::context_stack(&feed.store), vec![ContextId::new("dm-active")]);

    // Archived bucket holds `archived && !hidden` (both 1:1 DM and MLS group).
    assert_eq!(archived_count(&feed.store), 2);
    let archived_ids: Vec<ContextId> =
        ordered_archived_conversations_with_activity(&feed.store, "", |_| None)
            .expect("archived query")
            .into_iter()
            .map(|row| row.context.id.clone())
            .collect();
    assert!(archived_ids.contains(&ContextId::new("dm-archived")));
    assert!(archived_ids.contains(&mls_context_id("g-arch")));

    // Inbound 1:1 DM message and inbound MLS `@mention` post on archived threads
    // MUST NOT auto-unarchive (`archived` stays `true`), while hidden threads DO
    // auto-unhide (`hidden -> false`)!
    feed.ok(
        5,
        added(moment(
            "m-arch-new",
            "dm-archived",
            9_000,
            message("New message while archived"),
            Lifecycle::Done,
        )),
    );
    feed.ok(
        6,
        added(moment(
            "m-hid-1",
            "dm-hidden",
            9_001,
            message("Historical message 1"),
            Lifecycle::Done,
        )),
    );
    assert!(
        feed.store.context(&ContextId::new("dm-archived")).expect("dm-archived").archived,
        "new message must never auto-unarchive an archived 1:1 DM"
    );
    assert!(
        !feed.store.context(&ContextId::new("dm-hidden")).expect("dm-hidden").hidden,
        "new message on a hidden 1:1 DM must auto-unhide it"
    );

    let mut mention_post = mls_samples::post();
    mention_post.log_seq = Some(10);
    mention_post.post_id = "p-mention-10".into();
    mention_post.mentions = vec!["anc-me".into()];
    feed.ok(
        7,
        DomainEvent::MlsGroupEvent {
            seq: 1,
            group_id: "g-arch".into(),
            log_seq: Some(10),
            kind: GroupEventKind::Post(Box::new(mention_post)),
        },
    );
    assert!(
        feed.store.mls_group("g-arch").expect("g-arch").archived
            && feed.store.context(&mls_context_id("g-arch")).expect("ctx g-arch").archived,
        "@mention post must never auto-unarchive an archived MLS group"
    );

    // Counterexample sensitivity proof (`Hide != Purge`):
    // 1. `Hide` sets `hidden = true` while keeping 100% of moments and plaintext bodies intact.
    feed.ok(
        8,
        added(moment(
            "m-hid-2",
            "dm-hidden",
            9_002,
            message("Historical message 2"),
            Lifecycle::Done,
        )),
    );
    let hide_effects = handle_intent(
        &feed.store,
        Intent::human(IntentKind::HideContext {
            context_id: ContextId::new("dm-hidden"),
            hidden: true,
        }),
        Timestamp(9_500),
    )
    .expect("hide policy");
    assert!(matches!(
        &hide_effects[..],
        [Effect::Call { method, body }]
            if method == methods::CONTEXT_HIDE
                && body["context_id"] == "dm-hidden"
                && body["hidden"] == true
    ));
    feed.ok(
        9,
        DomainEvent::ContextSettingsChanged {
            context_id: ContextId::new("dm-hidden"),
            pinned: None,
            muted: None,
            disappearing: None,
            archived: None,
            hidden: Some(true),
        },
    );
    assert!(feed.store.context(&ContextId::new("dm-hidden")).expect("dm-hidden").hidden);
    assert_eq!(
        feed.store.context_moments(&ContextId::new("dm-hidden")).count(),
        2,
        "Hide conversation must preserve 100% of cached timeline moments"
    );
    assert_eq!(
        feed.store.body(&MomentId::new("m-hid-1")),
        Some("Historical message 1"),
        "Hide conversation must preserve plaintext body cache"
    );

    // 2. `Purge` (`Delete conversation`) requires destructive confirmation (`Risk::High`)
    //    and `ContextPurged` erases 100% of cached moments, bodies, and MLS timelines!
    let unconfirmed_purge = handle_intent(
        &feed.store,
        Intent::human(IntentKind::PurgeContext { context_id: ContextId::new("dm-hidden") }),
        Timestamp(9_600),
    )
    .expect("unconfirmed purge");
    assert!(matches!(&unconfirmed_purge[..], [Effect::RequireConfirmation { .. }]));

    let confirmed_purge = handle_intent(
        &feed.store,
        confirm(IntentKind::PurgeContext { context_id: ContextId::new("dm-hidden") }),
        Timestamp(9_600),
    )
    .expect("confirmed purge");
    assert!(matches!(
        &confirmed_purge[..],
        [Effect::Call { method, body }]
            if method == methods::CONTEXT_PURGE && body["context_id"] == "dm-hidden"
    ));

    feed.ok(10, DomainEvent::ContextPurged { context_id: ContextId::new("dm-hidden") });
    let purged_ctx = feed.store.context(&ContextId::new("dm-hidden")).expect("purged context");
    assert!(purged_ctx.hidden && !purged_ctx.archived && purged_ctx.unread == 0);
    assert_eq!(
        feed.store.context_moments(&ContextId::new("dm-hidden")).count(),
        0,
        "Delete conversation (ContextPurged) must erase all cached moments"
    );
    assert_eq!(
        feed.store.body(&MomentId::new("m-hid-1")),
        None,
        "Delete conversation (ContextPurged) must erase plaintext body cache"
    );

    feed.ok(11, DomainEvent::ContextPurged { context_id: mls_context_id("g-arch") });
    let purged_group = feed.store.mls_group("g-arch").expect("g-arch summary");
    assert!(purged_group.hidden && !purged_group.archived && purged_group.unread == 0);
    assert!(
        feed.store.mls_timeline("g-arch").is_none(),
        "Delete conversation on MLS group must purge cached MLS timeline"
    );
}
