// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! Contact requests (DESK-F21, contract-first on CONTACT-02).
//!
//! The daemon lists the pending requests and the account's setting with
//! `contact.requests.list` → `{requests: [row], contact_requests:
//! "manual" | "auto_accept"}`. A row: `request_id`, `principal_id` (the
//! peer), `direction` (`inbound` / `outbound`; `incoming` / `outgoing` are
//! read too), `state` (`pending`, `accepted`, `declined`, `blocked`,
//! `expired`), `note` (the requester's note, quoted by the daemon),
//! `safety_number` (the daemon's digit groups, joined by spaces),
//! `message_count` (held messages), `preview` (the first held message),
//! `expires_at` (Unix seconds). The list has the pending incoming requests
//! and this account's own requests (pending first, then recently answered
//! or expired ones, pruned after an hour).
//!
//! Each change comes as an event with identifiers and counts only
//! (`request_id`, `principal_id`, `root_commitment`, `state`, `direction`,
//! `message_count`; never the note, preview or safety number):
//! `contact.requested` (a new incoming request, and again as held messages
//! arrive), `contact.accepted`, `contact.declined`, `contact.blocked`,
//! `contact.request.expired`. An event is reported at once and calls for
//! the request list (where the private fields are read while the account
//! is unlocked) and the contacts again; an accept also calls for the
//! conversations (the held messages are delivered).
//!
//! This account's own request to a peer shows on the peer's contact row
//! (`request_state` in `contact.list` and in the answer to `contact.add`;
//! it stays there after the list history is pruned). Adding again asks
//! again explicitly; nothing is retried on its own. While a decline cools
//! down (24 h) the daemon refuses a new request: [`Translator::request_failure`]
//! says so plainly.

use ramflux_desktop_core::{
    ContactRequest, DomainEvent, ParticipantId, RequestDirection, RequestFloors, RequestPolicy,
    RequestState, methods,
};
use serde_json::Value;

use super::reason::{key, keyed};
use super::{Translated, Translator, list, seconds, text};
use crate::bus::BusError;
use crate::plan::fetch::{Fetch, Paged};

/// The request topics of the event stream.
pub const TOPICS: [&str; 5] = [
    "contact.requested",
    "contact.accepted",
    "contact.declined",
    "contact.blocked",
    "contact.request.expired",
];

fn state(name: &str) -> Option<RequestState> {
    Some(match name {
        "pending" => RequestState::Pending,
        "accepted" => RequestState::Accepted,
        "declined" | "rejected" => RequestState::Declined,
        "blocked" => RequestState::Blocked,
        "expired" => RequestState::Expired,
        _ => return None,
    })
}

fn direction(name: &str) -> Option<RequestDirection> {
    match name {
        "inbound" | "incoming" => Some(RequestDirection::Incoming),
        "outbound" | "outgoing" => Some(RequestDirection::Outgoing),
        _ => None,
    }
}

/// The policy a `contact_requests` value names.
pub fn policy(name: &str) -> Option<RequestPolicy> {
    match name {
        "manual" => Some(RequestPolicy::Manual),
        "auto_accept" => Some(RequestPolicy::AutoAccept),
        _ => None,
    }
}

fn optional_text(row: &Value, field: &str) -> Option<String> {
    row.get(field).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned)
}

/// The safety number of a request row: exactly twelve groups of digits
/// (CONTACT-02), joined by spaces; anything else is no number to compare
/// (the row says it cannot be verified yet), never a shorter one.
fn safety_number(row: &Value) -> Option<String> {
    let groups = row["safety_number"].as_array()?;
    let digits = |g: &&Value| {
        g.as_str().is_some_and(|g| !g.is_empty() && g.bytes().all(|b| b.is_ascii_digit()))
    };
    (groups.len() == 12 && groups.iter().all(|g| digits(&g)))
        .then(|| groups.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
}

/// The request a row describes; `None` when it lacks what a request needs
/// (nothing is guessed).
pub fn request_of(row: &Value, default_state: Option<RequestState>) -> Option<ContactRequest> {
    let peer = text(row, "principal_id");
    let id = text(row, "request_id");
    if peer.is_empty() || id.is_empty() {
        return None;
    }
    Some(ContactRequest {
        id: id.to_owned(),
        peer: ParticipantId::new(peer),
        direction: direction(text(row, "direction"))?,
        state: state(text(row, "state")).or(default_state)?,
        note: optional_text(row, "note"),
        safety_number: safety_number(row),
        held_messages: row["message_count"]
            .as_u64()
            .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX)),
        preview: optional_text(row, "preview"),
        expires_at: row.get("expires_at").and_then(seconds),
    })
}

/// The daemon's bound on remembered requester identities
/// (`authority_floors.{retained,clearable,limit,saturated}`), when the
/// answer carries all four. A daemon that does not report it sends none,
/// and nothing is guessed.
pub fn floors(value: &Value) -> Option<RequestFloors> {
    let floors = value.get("authority_floors")?;
    let count =
        |name: &str| floors.get(name)?.as_u64().map(|n| u32::try_from(n).unwrap_or(u32::MAX));
    Some(RequestFloors {
        retained: count("retained")?,
        clearable: count("clearable")?,
        limit: count("limit")?,
        saturated: floors.get("saturated")?.as_bool()?,
    })
}

/// The request calls whose `Unavailable` refusal is explained as "try
/// again later" (`contact.add` has its own, [`key::CONTACT_UNAVAILABLE`]).
const REQUEST_CALLS: [&str; 4] = [
    methods::CONTACT_REQUEST_ACCEPT,
    methods::CONTACT_REQUEST_DECLINE,
    methods::CONTACT_REQUEST_BLOCK,
    methods::CONTACT_REQUESTS_POLICY,
];

/// The state a request event reports, when the row does not say.
fn topic_state(topic: &str) -> Option<RequestState> {
    Some(match topic {
        "contact.requested" => RequestState::Pending,
        "contact.accepted" => RequestState::Accepted,
        "contact.declined" => RequestState::Declined,
        "contact.blocked" => RequestState::Blocked,
        "contact.request.expired" => RequestState::Expired,
        _ => return None,
    })
}

impl Translator {
    /// A `contact.requests.list` answer: the pending requests (both ways)
    /// and the account's setting.
    pub(super) fn contact_request_list(&mut self, value: &Value) -> Vec<DomainEvent> {
        let rows = list(value, "requests");
        let requests: Vec<ContactRequest> =
            rows.iter().filter_map(|row| request_of(row, None)).collect();
        // A row says what the daemon knows of the requester's name and
        // kind, like a contact row.
        let mut events: Vec<DomainEvent> =
            rows.iter().flat_map(|row| self.peer_facts(row)).collect();
        let (incoming, outgoing): (Vec<_>, Vec<_>) =
            requests.into_iter().partition(|r| r.direction == RequestDirection::Incoming);
        events.push(DomainEvent::ContactRequestsListed(incoming));
        // The list holds pending requests only: an own request that was
        // waiting and is no longer listed, to a contact the daemon lists as
        // accepted, was accepted (its `contact.accepted` event may have come
        // before the request was known, or not at all).
        let answered: Vec<ContactRequest> = self
            .outgoing_requests
            .values()
            .filter(|known| {
                known.state == RequestState::Pending
                    && !outgoing.iter().any(|listed| listed.peer == known.peer)
                    && self.links.get(&known.peer).is_some_and(|link| {
                        link.state == ramflux_desktop_core::ContactLink::Accepted
                    })
            })
            .map(|known| ContactRequest { state: RequestState::Accepted, ..known.clone() })
            .collect();
        for request in answered {
            self.remember_outgoing(&request);
            events.push(DomainEvent::ContactRequestUpserted(request));
        }
        for request in outgoing {
            self.remember_outgoing(&request);
            events.push(DomainEvent::ContactRequestUpserted(request));
        }
        if let Some(policy) = policy(text(value, "contact_requests")) {
            events.push(DomainEvent::ContactRequestPolicyUpdated(policy));
        }
        events.extend(floors(value).map(DomainEvent::ContactRequestFloorsUpdated));
        events
    }

    /// One request event: the request as the row says, and the reads it
    /// calls for.
    pub fn contact_request_event(&mut self, topic: &str, body: &Value) -> Translated {
        let Some(request) = request_of(body, topic_state(topic)) else {
            return Translated { events: Vec::new(), follow: vec![Fetch::ContactRequests] };
        };
        let accepted = request.state == RequestState::Accepted;
        let mut events = self.named(request.peer.as_str());
        if request.direction == RequestDirection::Outgoing {
            self.remember_outgoing(&request);
        }
        events.push(DomainEvent::ContactRequestUpserted(request));
        let mut follow =
            vec![Fetch::ContactRequests, Fetch::ContactList, Fetch::first(Paged::Identities)];
        if accepted {
            follow.push(Fetch::first(Paged::Conversations));
        }
        Translated { events, follow }
    }

    /// Keeps what the cooldown explanation needs of this account's own
    /// request (its id and state); nothing private (note, preview, safety
    /// number) is copied here, so none outlives a lock in the translator.
    fn remember_outgoing(&mut self, request: &ContactRequest) {
        let kept =
            ContactRequest { note: None, preview: None, safety_number: None, ..request.clone() };
        self.outgoing_requests.insert(request.peer.clone(), kept);
    }

    /// A `contact.requests.list` read the daemon refused for another reason
    /// than not having requests (a locked account, an outage, a row it
    /// could not read): said so, and the bridge retries the read even when
    /// a live event stream has disabled regular polling.
    pub fn requests_read_failed(&self, error: &BusError) -> Vec<DomainEvent> {
        let reason = error.message();
        vec![DomainEvent::ContactRequestsReadFailed(keyed(
            key::CONTACT_REQUESTS_UNREADABLE,
            &[("reason", &reason)],
        ))]
    }

    /// This account's own request to the contact a `contact.list` row or a
    /// `contact.add` answer names (`request_state`), if it reports one.
    pub(super) fn own_request(&mut self, row: &Value, peer: &ParticipantId) -> Option<DomainEvent> {
        let state = state(text(row, "request_state"))?;
        let known = self.outgoing_requests.get(peer);
        if known.is_some_and(|r| r.state == state) {
            return None;
        }
        let id = optional_text(row, "request_id")
            .or_else(|| known.map(|r| r.id.clone()))
            .unwrap_or_default();
        let request = ContactRequest {
            id,
            peer: peer.clone(),
            direction: RequestDirection::Outgoing,
            state,
            note: None,
            safety_number: None,
            held_messages: 0,
            preview: None,
            expires_at: None,
        };
        self.remember_outgoing(&request);
        Some(DomainEvent::ContactRequestUpserted(request))
    }

    /// The message of a refused request call, when the desktop can say
    /// more than the daemon's text: a typed decision refusal
    /// (`request_closed`, `request_not_found`, `invalid_request_note`); a
    /// decision or setting refused `Unavailable` (the daemon is busy, e.g.
    /// its contact request capacity is exhausted, or cannot reach its node:
    /// nothing changed, try again later; nothing is retried on its own); or
    /// asking again someone who declined this account's request while the
    /// decline cools down (the daemon refuses it untyped; the desktop knows
    /// the request was declined, from the request list or, once the list
    /// pruned it, from the contact row's `request_state`).
    pub fn request_failure(&self, method: &str, body: &Value, error: &BusError) -> Option<String> {
        let BusError::Daemon { code, reason_code, .. } = error else { return None };
        match reason_code.as_deref() {
            Some("request_closed") => return Some(key::CONTACT_REQUEST_CLOSED.to_owned()),
            Some("request_not_found") => return Some(key::CONTACT_REQUEST_NOT_FOUND.to_owned()),
            Some("invalid_request_note") => return Some(key::CONTACT_REQUEST_NOTE.to_owned()),
            Some(_) => return None,
            None => {}
        }
        if code == "Unavailable" && REQUEST_CALLS.contains(&method) {
            return Some(key::CONTACT_REQUEST_UNAVAILABLE.to_owned());
        }
        if method != methods::CONTACT_ADD || code != "ValidationFailed" {
            return None;
        }
        let peer = ParticipantId::new(text(body, "participant_id"));
        let declined =
            self.outgoing_requests.get(&peer).is_some_and(|r| r.state == RequestState::Declined);
        declined.then(|| {
            let name =
                self.reported_people.get(&peer).map_or_else(|| peer.short(), |p| p.display.clone());
            keyed(key::CONTACT_REQUEST_COOLDOWN, &[("name", &name)])
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::translate::Scope;

    fn refused(reason: Option<&str>) -> BusError {
        BusError::Daemon {
            retry_after_ms: None,
            code: "ValidationFailed".to_owned(),
            message: "inbound rejected: contact request is closed or cooling down".to_owned(),
            reason_code: reason.map(str::to_owned),
            details: None,
            cause: None,
            code_attempts: None,
        }
    }

    #[test]
    fn typed_decision_refusals_and_a_cooling_decline_are_explained() {
        let mut t = Translator::new(Scope::Daemon, "rfd.sock");
        let accept = methods::CONTACT_REQUEST_ACCEPT;
        let body = json!({ "request_id": "rq1" });
        for (reason, expected) in [
            ("request_closed", key::CONTACT_REQUEST_CLOSED),
            ("request_not_found", key::CONTACT_REQUEST_NOT_FOUND),
            ("invalid_request_note", key::CONTACT_REQUEST_NOTE),
        ] {
            assert_eq!(
                t.request_failure(accept, &body, &refused(Some(reason))).as_deref(),
                Some(expected)
            );
        }
        let add = json!({ "participant_id": "p-ana" });
        // Untyped, and nothing known about a request: the daemon's text.
        assert_eq!(t.request_failure(methods::CONTACT_ADD, &add, &refused(None)), None);
        let declined = json!({
            "request_id": "rq2", "principal_id": "p-ana", "direction": "outbound",
            "state": "declined", "message_count": 0,
        });
        t.contact_request_event("contact.declined", &declined);
        let message = t.request_failure(methods::CONTACT_ADD, &add, &refused(None));
        assert!(
            message.as_deref().is_some_and(|m| m.starts_with(key::CONTACT_REQUEST_COOLDOWN)),
            "{message:?}"
        );
        // Another refusal code is not the cooldown.
        let other = BusError::Daemon {
            retry_after_ms: None,
            code: "Unavailable".to_owned(),
            message: "down".to_owned(),
            reason_code: None,
            details: None,
            cause: None,
            code_attempts: None,
        };
        assert_eq!(t.request_failure(methods::CONTACT_ADD, &add, &other), None);
    }

    #[test]
    fn a_safety_number_is_exactly_twelve_digit_groups() {
        let row = |number: Value| {
            json!({ "request_id": "rq1", "principal_id": "p-ana", "direction": "inbound",
                    "state": "pending", "safety_number": number })
        };
        let twelve: Vec<String> = (0..12).map(|i| format!("{i:05}")).collect();
        let shown = request_of(&row(json!(twelve)), None).and_then(|r| r.safety_number);
        assert_eq!(shown.as_deref(), Some(twelve.join(" ").as_str()));
        for bad in [
            json!(twelve[..11]),
            json!([twelve.clone(), vec!["00000".to_owned()]].concat()),
            json!(
                twelve
                    .iter()
                    .enumerate()
                    .map(|(i, g)| if i == 3 { json!(1) } else { json!(g) })
                    .collect::<Vec<_>>()
            ),
            json!(
                twelve
                    .iter()
                    .enumerate()
                    .map(|(i, g)| if i == 3 { "12a45".to_owned() } else { g.clone() })
                    .collect::<Vec<_>>()
            ),
            json!("05173 88420"),
            Value::Null,
        ] {
            let request = request_of(&row(bad.clone()), None).expect("a request");
            assert_eq!(request.safety_number, None, "{bad}");
        }
    }

    #[test]
    fn the_translator_keeps_no_private_field_of_its_own_requests() {
        let mut t = Translator::new(Scope::Daemon, "rfd.sock");
        let listed = json!({ "requests": [{
            "request_id": "rq1", "principal_id": "p-ana", "direction": "outbound",
            "state": "declined", "note": "\"hi\"", "preview": "\"x\"",
            "safety_number": (0..12).map(|i| format!("{i:05}")).collect::<Vec<_>>(),
        }] });
        let events = t.contact_request_list(&listed);
        assert!(!events.is_empty());
        let kept = &t.outgoing_requests[&ParticipantId::new("p-ana")];
        assert_eq!(kept.state, RequestState::Declined);
        assert!(kept.note.is_none() && kept.preview.is_none() && kept.safety_number.is_none());
    }

    #[test]
    fn a_busy_daemon_is_asked_again_later() {
        // CONTACT-02 r3: request capacity pressure is the bus's untyped
        // `Unavailable`; a decision or the setting says to try again later.
        let t = Translator::new(Scope::Daemon, "rfd.sock");
        let busy = BusError::daemon("Unavailable", "contact request rate limit exceeded");
        let body = json!({ "request_id": "rq1" });
        for method in REQUEST_CALLS {
            assert_eq!(
                t.request_failure(method, &body, &busy).as_deref(),
                Some(key::CONTACT_REQUEST_UNAVAILABLE),
                "{method}"
            );
        }
        // contact.add keeps its own explanation (the contact refusals).
        let add = json!({ "participant_id": "p-ana" });
        assert_eq!(t.request_failure(methods::CONTACT_ADD, &add, &busy), None);
        assert_eq!(t.failure_message(methods::CONTACT_ADD, &busy), key::CONTACT_UNAVAILABLE);
    }

    #[test]
    fn the_bound_on_remembered_requesters_is_read_only_when_the_daemon_reports_all_of_it() {
        let reported = json!({ "authority_floors":
            { "retained": 4096, "clearable": 12, "limit": 4096, "saturated": true } });
        assert_eq!(
            floors(&reported),
            Some(RequestFloors { retained: 4096, clearable: 12, limit: 4096, saturated: true })
        );
        // A daemon that does not report it, or only part of it: nothing is guessed.
        assert_eq!(floors(&json!({ "requests": [] })), None);
        assert_eq!(floors(&json!({ "authority_floors": { "retained": 1, "limit": 2 } })), None);
        let mut t = Translator::new(Scope::Daemon, "rfd.sock");
        let mut listed = reported.clone();
        listed["requests"] = json!([]);
        let events = t.contact_request_list(&listed);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, DomainEvent::ContactRequestFloorsUpdated(f) if f.saturated))
        );
    }
}
