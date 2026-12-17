// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Policy for contact cards (adding a contact from a card, exporting this
//! account's own), for creating and renaming a group, and the store's
//! record of the exported card.

mod common;

use common::*;
use ramflux_desktop_core::*;

fn person(
    id: &str,
    link: ContactLink,
    safety: IdentityState,
    reachable: Option<bool>,
) -> DomainEvent {
    let mut p = participant(id, ParticipantKind::Human, &format!("Name {id}"), true);
    p.link = link;
    p.identity = safety;
    p.reachable = reachable;
    DomainEvent::ParticipantUpserted(p)
}

fn store() -> Store {
    let mut feed = Feed::new();
    feed.ok(1, person("p-ana", ContactLink::Accepted, IdentityState::Tofu, Some(true)));
    feed.ok(1, person("p-bo", ContactLink::Accepted, IdentityState::Verified, None));
    feed.ok(1, person("p-cy", ContactLink::Accepted, IdentityState::Changed, Some(true)));
    feed.ok(1, person("p-dee", ContactLink::Accepted, IdentityState::Tofu, Some(false)));
    feed.ok(1, person("p-eve", ContactLink::Outgoing, IdentityState::Tofu, Some(true)));
    feed.ok(1, person("p-agent", ContactLink::Accepted, IdentityState::Tofu, Some(true)));
    let mut agent = participant("p-bot", ParticipantKind::Agent, "Bot", true);
    agent.link = ContactLink::Accepted;
    feed.ok(1, DomainEvent::ParticipantUpserted(agent));
    feed.ok(1, DomainEvent::ContextUpserted(context("g-existing", false)));
    let mut direct = context("dm-ana", false);
    direct.kind = ContextKind::Direct;
    feed.ok(1, DomainEvent::ContextUpserted(direct));
    feed.store
}

fn human(store: &Store, kind: IntentKind) -> Result<Vec<Effect>, IntentError> {
    handle_intent(store, Intent::human(kind), Timestamp(10))
}

fn agent(store: &Store, kind: IntentKind) -> Result<Vec<Effect>, IntentError> {
    handle_intent(store, Intent::agent(ParticipantId::new("p-bot"), kind), Timestamp(10))
}

fn call(effects: &[Effect]) -> (&str, &serde_json::Value) {
    match effects {
        [Effect::Call { method, body }] => (method.as_str(), body),
        other => panic!("one call expected, got {other:?}"),
    }
}

#[test]
fn a_card_is_imported_trimmed_by_the_human_only() {
    let store = store();
    let effects = human(
        &store,
        IntentKind::AddContactCard {
            card: "  ramflux:contact/abc\nsig  ".to_owned(),
            replace_provisional_root: None,
        },
    )
    .expect("allowed");
    let (method, body) = call(&effects);
    assert_eq!(method, methods::CONTACT_CARD_IMPORT);
    assert_eq!(body["card"], "ramflux:contact/abc\nsig");
    assert_eq!(body["proposed_by"], "Human");
    assert!(body.get("replace_provisional_root").is_none(), "a plain add replaces nothing");
    let confirmed = human(
        &store,
        IntentKind::AddContactCard {
            card: "ramflux-card:v1:abc".to_owned(),
            replace_provisional_root: Some("root-lookup".to_owned()),
        },
    )
    .expect("allowed");
    let (_, body) = call(&confirmed);
    assert_eq!(body["replace_provisional_root"], "root-lookup");
    let refused = |card: &str| {
        human(
            &store,
            IntentKind::AddContactCard { card: card.to_owned(), replace_provisional_root: None },
        )
        .expect_err("refused")
    };
    let offline_v3 = format!("ramflux-card:v3:{}", "a".repeat(40 * 1024));
    let large = human(
        &store,
        IntentKind::AddContactCard { card: offline_v3.clone(), replace_provisional_root: None },
    )
    .expect("40 KiB offline v3 card is allowed");
    let (_, body) = call(&large);
    assert_eq!(body["card"], offline_v3);
    assert_eq!(refused("   "), IntentError::InvalidContactCard(ContactCardProblem::Empty));
    assert_eq!(
        refused(&"c".repeat(MAX_CONTACT_CARD_LEN + 1)),
        IntentError::InvalidContactCard(ContactCardProblem::TooLong)
    );
    assert_eq!(refused("card\u{0}"), IntentError::InvalidContactCard(ContactCardProblem::Control));
    assert!(matches!(
        agent(
            &store,
            IntentKind::AddContactCard {
                card: "ramflux:x".to_owned(),
                replace_provisional_root: None
            }
        ),
        Err(IntentError::AgentForbidden(_))
    ));
}

#[test]
fn the_own_card_is_exported_for_the_human_and_kept_in_the_store() {
    let mut store = store();
    let effects = human(&store, IntentKind::ExportContactCard).expect("allowed");
    assert_eq!(call(&effects).0, methods::CONTACT_CARD_EXPORT);
    assert!(matches!(
        agent(&store, IntentKind::ExportContactCard),
        Err(IntentError::AgentForbidden(_))
    ));
    assert_eq!(store.own_contact_card(), None);
    let card = ContactCard { text: "card".to_owned(), link: None };
    let env = EventEnvelope::new(
        store.last_seq() + 1,
        Timestamp(2),
        DomainEvent::OwnContactCardUpdated(card.clone()),
    );
    let changes = store.apply(&env).expect("applies");
    assert!(changes.source_status);
    assert_eq!(store.own_contact_card(), Some(&card));
    let again = EventEnvelope::new(
        store.last_seq() + 1,
        Timestamp(3),
        DomainEvent::OwnContactCardUpdated(card),
    );
    assert!(store.apply(&again).expect("applies").is_empty(), "the same card changes nothing");
}

#[test]
fn an_unreachable_contact_cannot_be_messaged_yet() {
    let store = store();
    assert_eq!(
        check_start_conversation(&store, &ParticipantId::new("p-dee")),
        Err(IntentError::NotReachable(ParticipantId::new("p-dee")))
    );
    assert_eq!(
        check_start_conversation(&store, &ParticipantId::new("p-bo")),
        Ok(()),
        "not reported"
    );
}
