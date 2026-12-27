// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Participants and contact links.
//!
//! A participant is a principal. What is known about it comes from two
//! lists: the identity directory (display name, kind) and the
//! daemon's friend-link records (`contact.list`, and the record each
//! `contact.*` call answers with), which name a requester and a target
//! principal; the other side of a link is the contact. A pending link is
//! incoming unless this account is its requester. Whatever neither list
//! reports stays unknown: the short id is shown for a missing name, the kind is
//! `Unknown` and its identity `Tofu` until a status read or a change event
//! says otherwise (see [`IdentityRecord`]).
//!
//! The daemon resolves contacts at add time and reports, on each
//! `contact.list` row (the link record joined with the contact entry) and
//! as `contact` in the answer to `contact.add`:
//!
//! | field | desktop |
//! |---|---|
//! | `principal_id` | the contact (the link's ids may be root commitments) |
//! | `display_name` (string or null) | the name, when the identity directory has none (a card's or profile's name) |
//! | `reachable` (bool) | `reachable`: it holds a verified device to send to |
//! | `kind_asserted` (`human` / `headless_ai` / `bot`, or null) with `kind_verified` (bool) | the kind claim: `Verified` when a root-signed public profile states it, else `Asserted`; null is `None` (the safe default) |
//! | `display_name_confusable_with` (principal id or null), `mixed_script` (bool) | the name warnings |
//! | `root_source` `lookup` / `card` / `verified` | `root_source`: provisional name lookup, pinned by a card, or confirmed |
//!
//! A record without these fields leaves them unreported (`reachable` and
//! `root_source` none, the kind claim `None`, no name warning). The
//! identity directory's row wins where both report (its name and kind
//! come from the same profile read); a verified claim wins over an
//! asserted one from either list.
//!
//! An authenticated rename (`contact.changed` with
//! `reason: public_profile_renamed`) becomes a [`MomentKind::NameChange`]
//! in every known context the principal is in, with the old and the new
//! name, keyed and timed by its stream entry; the contact and identity
//! rows are read again by the stream. Renames are remembered (see
//! [`crate::renames`]) and shown again once the conversations are listed,
//! also after a restart.

use ramflux_desktop_core::{
    ContactLink, DomainEvent, IdentityChange, IdentityState, KindClaim, Lifecycle, Moment,
    MomentId, MomentKind, NameChangePayload, NameWarnings, Participant, ParticipantId,
    ParticipantKind, PeerKind, RootSource, Timestamp,
};
use serde_json::Value;

use super::{Translator, list, text};
use crate::plan::KnownLink;
use crate::renames::RenameRecord;

/// What the identity directory said about a principal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Facts {
    /// Display name, when an authoritative local source supplied one.
    pub display: Option<String>,
    /// The kind claim.
    pub claim: KindClaim,
    /// Name warnings.
    pub warnings: NameWarnings,
    /// Where the pinned root came from.
    pub root_source: Option<RootSource>,
    /// Root identity commitment linking `principal-*` ids to `agent_anchor` records.
    pub root_commitment: Option<String>,
    /// Whether `identity.directory` reports this peer as capable of 1:1 voice calls.
    pub voice_call_capable: Option<bool>,
}

/// The product's principal kind named by a row (`kind`, `kind_asserted`,
/// `actor_kind`); a workflow principal or anything else is no peer kind.
pub(crate) fn peer_kind(name: &str) -> Option<PeerKind> {
    match name {
        "human" => Some(PeerKind::Human),
        "headless_ai" => Some(PeerKind::HeadlessAi),
        "bot" => Some(PeerKind::Bot),
        _ => None,
    }
}

/// The kind claim of a row. The SDK's signed classification
/// (`verified_classification`: `person`, `ai_agent` or `unknown`, taken
/// from the accepted custody record) decides when the row carries it; an
/// `unknown` leaves only what the row asserts in `field`, unproven. A row
/// without it: the kind in `field` (a name or null), proven when
/// `kind_verified` is true. A row that names no kind claims nothing,
/// whatever its flag says.
pub(crate) fn kind_claim(row: &Value, field: &str) -> KindClaim {
    match row["verified_classification"].as_str() {
        Some("person") => return KindClaim::Verified(PeerKind::Human),
        Some("ai_agent") => return KindClaim::Verified(PeerKind::HeadlessAi),
        Some(_) => {
            return row[field]
                .as_str()
                .and_then(peer_kind)
                .map_or(KindClaim::None, KindClaim::Asserted);
        }
        None => {}
    }
    match row[field].as_str().and_then(peer_kind) {
        Some(kind) if row["kind_verified"].as_bool().unwrap_or(false) => KindClaim::Verified(kind),
        Some(kind) => KindClaim::Asserted(kind),
        None => KindClaim::None,
    }
}

/// The name warnings of a row (`mixed_script`,
/// `display_name_confusable_with`).
pub(crate) fn name_warnings(row: &Value) -> NameWarnings {
    NameWarnings {
        mixed_script: row["mixed_script"].as_bool().unwrap_or(false),
        confusable_with: row["display_name_confusable_with"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(ParticipantId::new),
    }
}

/// The topic of the daemon's contact events.
pub(crate) const CONTACT_CHANGED: &str = "contact.changed";

/// The `reason` of a `contact.changed` that announces an authenticated
/// rename.
const PUBLIC_PROFILE_RENAMED: &str = "public_profile_renamed";

/// `root_source` of a contact or identity row.
pub(crate) fn root_source(row: &Value) -> Option<RootSource> {
    match row["root_source"].as_str() {
        Some("lookup") => Some(RootSource::Lookup),
        Some("card") => Some(RootSource::Card),
        Some("verified") => Some(RootSource::Verified),
        _ => None,
    }
}

/// What a friend-link record of a resolving daemon says about the contact.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Resolution {
    /// The name the contact's card or profile gave, when one did.
    pub display: Option<String>,
    /// Whether a verified device to send to is held.
    pub reachable: Option<bool>,
    /// The kind claim.
    pub claim: KindClaim,
    /// Name warnings.
    pub warnings: NameWarnings,
    /// Where the pinned root came from.
    pub root_source: Option<RootSource>,
    /// Root identity commitment linking `principal-*` ids to `agent_anchor` records.
    pub root_commitment: Option<String>,
    /// Whether `contact.list` reports this contact as capable of 1:1 voice calls.
    pub voice_call_capable: Option<bool>,
}

impl Resolution {
    pub(super) fn from_record(record: &Value) -> Self {
        Self {
            display: crate::directory::field(record, "display_name"),
            reachable: record["reachable"].as_bool(),
            claim: kind_claim(record, "kind_asserted"),
            warnings: name_warnings(record),
            root_source: root_source(record),
            root_commitment: crate::directory::field(record, "root_commitment")
                .or_else(|| crate::directory::field(record, "contact_identity_commitment"))
                .or_else(|| crate::directory::field(record, "principal_commitment")),
            voice_call_capable: record
                .get("voice_call_capable")
                .or_else(|| record.get("voiceCallCapable"))
                .and_then(Value::as_bool),
        }
    }
}

/// One participant as known from both lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Person {
    /// From the identity directory.
    pub facts: Option<Facts>,
    /// From the friend-link records.
    pub link: ContactLink,
    /// From the status reads and change events of the SDK.
    pub identity: IdentityRecord,
    /// From the friend-link records of a resolving daemon.
    pub resolution: Resolution,
    /// From a direct `conversation.directory` / `conversation.list` row.
    pub conversation_voice_call_capable: Option<bool>,
    /// Most recent explicit `voice_call_capable` boolean reported across
    /// `identity.directory`, `contact.list`, and `conversation.directory`.
    pub latest_voice_call_capable: Option<bool>,
}

/// What the SDK said about a contact's identity: `contact.verification.status`
/// and `contact.identity_changed`. Never read from a list row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct IdentityRecord {
    /// The state.
    pub state: IdentityState,
    /// The change waiting for the user, when its event was seen.
    pub pending: Option<IdentityChange>,
    /// The SDK's AI flag.
    pub ai_flag: bool,
    /// The contact identifier the SDK used for this contact in its last
    /// event or refusal; sent back unchanged.
    pub contact_ref: Option<String>,
}

impl Person {
    pub(super) fn participant(&self, id: &ParticipantId) -> Participant {
        let listed = self.facts.is_some();
        let facts = self.facts.clone().unwrap_or_default();
        let resolution = &self.resolution;
        // A proven claim wins; else the directory's, else the link's.
        let kind_claim = match (facts.claim, resolution.claim) {
            (KindClaim::Verified(kind), _) | (_, KindClaim::Verified(kind)) => {
                KindClaim::Verified(kind)
            }
            (KindClaim::None, claim) | (claim, _) => claim,
        };
        // The AI marker (an agent) is shown only for a kind the SDK
        // verified; a claim alone leaves a person or an unknown party.
        let kind = match kind_claim {
            KindClaim::Verified(kind) => kind.participant_kind(),
            KindClaim::Asserted(PeerKind::Human) => ParticipantKind::Human,
            KindClaim::Asserted(_) | KindClaim::None => ParticipantKind::Unknown,
        };
        let name_warnings = if facts.warnings.any() || listed {
            facts.warnings
        } else {
            resolution.warnings.clone()
        };
        Participant {
            id: id.clone(),
            kind,
            display: facts
                .display
                .or_else(|| resolution.display.clone())
                .unwrap_or_else(|| id.short()),
            identity: self.identity.state,
            pending_change: self.identity.pending.clone(),
            ai_flag: self.identity.ai_flag,
            contact: self.link == ContactLink::Accepted,
            link: self.link,
            reachable: resolution.reachable,
            kind_claim,
            name_warnings,
            root_source: facts.root_source.or(resolution.root_source),
            root_commitment: facts.root_commitment.or_else(|| resolution.root_commitment.clone()),
            voice_call_capable: self
                .latest_voice_call_capable
                .or(facts.voice_call_capable)
                .or(resolution.voice_call_capable)
                .or(self.conversation_voice_call_capable)
                .unwrap_or(false),
        }
    }
}

impl Translator {
    pub(super) fn contact_list(&mut self, value: &Value) -> Vec<DomainEvent> {
        let mut events = Vec::new();
        for record in list(value, "contacts") {
            events.extend(self.contact_record(record));
        }
        events
    }

    /// One friend-link record. Later records of the same contact win (the
    /// daemon lists links oldest first).
    pub(super) fn contact_record(&mut self, record: &Value) -> Vec<DomainEvent> {
        let me = self.directory.self_principal.clone().unwrap_or_default();
        let own = |id: &str| {
            !id.is_empty() && (id == me || self.directory.self_commitment.as_deref() == Some(id))
        };
        let (requester, target) = (text(record, "requester_id"), text(record, "target_id"));
        let outgoing = own(requester);
        // The daemon names the contact; the link's ids may be commitments.
        let other = match text(record, "principal_id") {
            "" if outgoing => target,
            "" => requester,
            principal => principal,
        };
        if other.is_empty() || other == me || text(record, "link_id").is_empty() {
            return Vec::new();
        }
        let state = link_state(record, outgoing);
        let id = ParticipantId::new(other);
        let request_state = super::contact_requests::state(text(record, "request_state"));
        self.links.insert(
            id.clone(),
            KnownLink {
                link_id: text(record, "link_id").to_owned(),
                requester_id: requester.to_owned(),
                target_id: target.to_owned(),
                state,
                request_state,
            },
        );
        let person = self.people.entry(id.clone()).or_default();
        person.link = state;
        let mut resolution = Resolution::from_record(record);
        if resolution.root_commitment.is_none() {
            let peer_link_id = if outgoing { target } else { requester };
            if !peer_link_id.is_empty()
                && peer_link_id != other
                && crate::plan::fetch::is_valid_commitment(peer_link_id)
            {
                resolution.root_commitment = Some(peer_link_id.to_owned());
            }
        }
        if let Some(capable) = resolution.voice_call_capable {
            person.latest_voice_call_capable = Some(capable);
        }
        person.resolution = resolution;
        let mut events = self.report_person(&id);
        events.extend(self.own_request(record, &id));
        events
    }

    /// The answer to `contact.add` (by id or card): `{contact}`, the
    /// resolved contact, whose link is accepted. With `always`, the contact
    /// is reported even when nothing about it changed: the answer to a card
    /// import says which contact the card named.
    pub(super) fn added_contact(&mut self, answer: &Value, always: bool) -> Vec<DomainEvent> {
        let contact = &answer["contact"];
        let principal = text(contact, "principal_id");
        if principal.is_empty() {
            // An older answer: the link record itself.
            return self.contact_record(answer.get("link").unwrap_or(answer));
        }
        let id = ParticipantId::new(principal);
        let person = self.people.entry(id.clone()).or_default();
        person.link = ContactLink::Accepted;
        let resolution = Resolution::from_record(contact);
        if let Some(capable) = resolution.voice_call_capable {
            person.latest_voice_call_capable = Some(capable);
        }
        person.resolution = resolution;
        let request_state = super::contact_requests::state(text(contact, "request_state"));
        if let Some(link) = self.links.get_mut(&id) {
            link.state = ContactLink::Accepted;
            link.request_state = request_state;
        }
        let mut events = self.report_person(&id);
        events.extend(self.own_request(contact, &id));
        if !events.is_empty() || !always {
            return events;
        }
        self.reported_people
            .get(&id)
            .map(|p| DomainEvent::ParticipantUpserted(p.clone()))
            .into_iter()
            .collect()
    }

    /// Records what the identity directory says about `id`.
    pub(super) fn set_facts(&mut self, id: &ParticipantId, facts: Facts) -> Vec<DomainEvent> {
        let person = self.people.entry(id.clone()).or_default();
        if let Some(capable) = facts.voice_call_capable {
            person.latest_voice_call_capable = Some(capable);
        }
        person.facts = Some(facts);
        self.report_person(id)
    }

    /// Records an explicit `voice_call_capable` boolean projected onto a direct
    /// conversation row (`conversation.directory` / `conversation.list`).
    /// When `overwrite_latest` is false (deferred self-principal resolution),
    /// only fills in capability when no newer explicit source already decided it.
    pub(super) fn set_conversation_voice_capable(
        &mut self,
        id: &ParticipantId,
        capable: bool,
        overwrite_latest: bool,
    ) -> Vec<DomainEvent> {
        if id.as_str().is_empty() {
            return Vec::new();
        }
        let person = self.people.entry(id.clone()).or_default();
        person.conversation_voice_call_capable = Some(capable);
        if overwrite_latest || person.latest_voice_call_capable.is_none() {
            person.latest_voice_call_capable = Some(capable);
        }
        self.report_person(id)
    }

    /// Makes sure a principal or device the daemon named is a participant
    /// (with nothing known beyond its id).
    pub(super) fn named(&mut self, id: &str) -> Vec<DomainEvent> {
        let id = ParticipantId::new(id);
        if id.as_str().is_empty() || self.people.contains_key(&id) {
            return Vec::new();
        }
        self.people.insert(id.clone(), Person::default());
        self.report_person(&id)
    }

    /// A row that names a principal and, like a contact row, says what the
    /// daemon knows of its name and kind (a contact request row): the
    /// participant, with those facts when the row carries them. A row
    /// without them (a count-only event) only names the participant.
    pub(super) fn peer_facts(&mut self, row: &Value) -> Vec<DomainEvent> {
        let id = ParticipantId::new(text(row, "principal_id"));
        if id.as_str().is_empty() {
            return Vec::new();
        }
        if row.get("kind_verified").is_none() && row.get("display_name").is_none() {
            return self.named(id.as_str());
        }
        let person = self.people.entry(id.clone()).or_default();
        let reachable = person.resolution.reachable;
        let root_source = person.resolution.root_source;
        let root_commitment = person.resolution.root_commitment.clone();
        let voice_call_capable = person.resolution.voice_call_capable;
        let mut resolution = Resolution::from_record(row);
        // A request row says nothing about reachability or the root: what
        // the contact row said stays.
        resolution.reachable = reachable;
        resolution.root_source = root_source;
        if resolution.root_commitment.is_none() {
            resolution.root_commitment = root_commitment;
        }
        if let Some(capable) = row
            .get("voice_call_capable")
            .or_else(|| row.get("voiceCallCapable"))
            .and_then(Value::as_bool)
        {
            person.latest_voice_call_capable = Some(capable);
        } else if resolution.voice_call_capable.is_none() {
            resolution.voice_call_capable = voice_call_capable;
        }
        if let Some(capable) = resolution.voice_call_capable {
            person.latest_voice_call_capable = Some(capable);
        }
        person.resolution = resolution;
        self.report_person(&id)
    }

    /// The moments a `contact.changed` event adds by itself: an
    /// authenticated rename, remembered and shown as a name change in every
    /// known context the principal is in. Any other contact event adds
    /// nothing (the reads it calls for show it).
    pub(super) fn contact_changed(
        &mut self,
        body: &Value,
        frame: super::stream::Frame,
        now: Timestamp,
    ) -> Vec<DomainEvent> {
        if text(body, "reason") != PUBLIC_PROFILE_RENAMED {
            return Vec::new();
        }
        let principal = text(body, "principal_id");
        let (old_name, new_name) = (text(body, "old_display_name"), text(body, "new_display_name"));
        if principal.is_empty() || new_name.is_empty() || old_name == new_name {
            return Vec::new();
        }
        let record = RenameRecord {
            principal_id: principal.to_owned(),
            old_name: old_name.to_owned(),
            new_name: new_name.to_owned(),
            seq: frame.seq,
            at: frame.at.unwrap_or(now.0 / 1000),
        };
        let mut events = self.named(principal);
        if !self.name_changes.iter().any(|r| r.key() == record.key()) {
            self.name_changes.push(record.clone());
            if self.name_changes.len() > crate::renames::REMEMBERED {
                self.name_changes.remove(0);
            }
            self.new_name_changes.push(record.clone());
        }
        events.extend(self.rename_moments(&record));
        events
    }

    /// Renames remembered from earlier sessions: shown once their
    /// conversations are listed.
    pub fn restore_renames(&mut self, records: Vec<RenameRecord>) {
        self.name_changes = records;
    }

    /// The renames announced since the bridge last took them, to remember.
    pub fn take_new_renames(&mut self) -> Vec<RenameRecord> {
        std::mem::take(&mut self.new_name_changes)
    }

    /// The name change moments of every remembered rename, in the contexts
    /// known now (each moment is reported once).
    pub(super) fn all_rename_moments(&mut self) -> Vec<DomainEvent> {
        let records = self.name_changes.clone();
        records.iter().flat_map(|record| self.rename_moments(record)).collect()
    }

    /// The name change of `record` in every known context of its principal.
    fn rename_moments(&mut self, record: &RenameRecord) -> Vec<DomainEvent> {
        let principal = ParticipantId::new(record.principal_id.as_str());
        let contexts: Vec<_> = self
            .contexts
            .values()
            .filter(|context| context.participants.contains(&principal))
            .map(|context| context.id.clone())
            .collect();
        let mut events = Vec::new();
        for context in contexts {
            let moment = Moment {
                journal: None,
                order: None,
                id: MomentId::new(format!("name-change:{context}:{}", record.key())),
                context_id: context,
                origin: principal.clone(),
                at: Timestamp(record.at.saturating_mul(1000)),
                kind: MomentKind::NameChange(NameChangePayload {
                    participant_id: principal.clone(),
                    old_name: record.old_name.clone(),
                    new_name: record.new_name.clone(),
                }),
                lifecycle: Lifecycle::Done,
            };
            events.extend(self.report_moment(moment));
        }
        events
    }

    /// Emits the participant when it differs from what was reported.
    fn report_person(&mut self, id: &ParticipantId) -> Vec<DomainEvent> {
        let Some(person) = self.people.get(id) else { return Vec::new() };
        let participant = person.participant(id);
        if self.reported_people.get(id) == Some(&participant) {
            return Vec::new();
        }
        self.reported_people.insert(id.clone(), participant.clone());
        vec![DomainEvent::ParticipantUpserted(participant)]
    }

    /// The link this account has with `participant`, as last listed.
    pub(crate) fn known_link(&self, participant: &str) -> Option<&KnownLink> {
        self.links.get(&ParticipantId::new(participant))
    }

    /// Whether `context` is a 1:1 direct conversation whose peer is known to
    /// lack accepted attachment authority (pending/rejected/blocked/removed
    /// contact link, explicitly unreachable contact, or an unrouted draft DM
    /// without an accepted contact link).
    pub(crate) fn dm_peer_authority_blocked(
        &self,
        context: &ramflux_desktop_core::ContextId,
    ) -> bool {
        if context.as_str().starts_with(ramflux_desktop_core::mls_group::CONTEXT_PREFIX) {
            return false;
        }
        let is_own = |id: &str| {
            self.directory.self_principal.as_deref() == Some(id)
                || self.directory.self_commitment.as_deref() == Some(id)
        };
        let mut candidates: Vec<ParticipantId> = Vec::new();
        if let Some(ctx) = self.contexts.get(context) {
            if ctx.kind != ramflux_desktop_core::ContextKind::Direct {
                return false;
            }
            for p in &ctx.participants {
                if !is_own(p.as_str()) && !candidates.contains(p) {
                    candidates.push(p.clone());
                }
            }
        }
        if let Some(conv) = self.directory.conversations.get(context) {
            if conv.kind.is_some_and(|k| k != ramflux_desktop_core::ContextKind::Direct) {
                return false;
            }
            for p in &conv.participants {
                if !is_own(p.as_str()) {
                    let pid = ParticipantId::new(p.as_str());
                    if !candidates.contains(&pid) {
                        candidates.push(pid);
                    }
                }
            }
        }
        let raw_dm_tail = context.as_str().strip_prefix("dm:").filter(|tail| !tail.is_empty());
        if let Some(raw) = raw_dm_tail {
            let pid = ParticipantId::new(raw);
            if !candidates.contains(&pid) {
                candidates.push(pid);
            }
        }
        for peer in &candidates {
            if let Some(person) = self.people.get(peer) {
                let root_src = person
                    .facts
                    .as_ref()
                    .and_then(|facts| facts.root_source)
                    .or(person.resolution.root_source);
                if matches!(
                    person.link,
                    ContactLink::Outgoing
                        | ContactLink::Incoming
                        | ContactLink::Rejected
                        | ContactLink::Blocked
                        | ContactLink::Removed
                ) || person.resolution.reachable == Some(false)
                    || root_src == Some(RootSource::Lookup)
                {
                    return true;
                }
            }
            if let Some(link) = self.links.get(peer)
                && link.state != ContactLink::Accepted
            {
                return true;
            }
        }
        if let Some(raw) = raw_dm_tail
            && self.links.values().any(|l| {
                (l.requester_id == raw || l.target_id == raw) && l.state != ContactLink::Accepted
            })
        {
            return true;
        }
        self.directory.conversations.get(context).is_some_and(|conv| conv.direct_route.is_none())
            && self.contexts.get(context).is_none_or(|ctx| ctx.preview.is_none())
    }
}

fn link_state(record: &Value, outgoing: bool) -> ContactLink {
    if record["blocked"].as_bool().unwrap_or(false) {
        return ContactLink::Blocked;
    }
    match text(record, "state") {
        "accepted" => ContactLink::Accepted,
        "pending" if outgoing => ContactLink::Outgoing,
        "pending" => ContactLink::Incoming,
        "blocked" => ContactLink::Blocked,
        "removed" => ContactLink::Removed,
        "rejected" => ContactLink::Rejected,
        _ => ContactLink::None,
    }
}
