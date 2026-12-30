// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Participants and conversation contexts.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ids::{ContextId, ParticipantId, Timestamp};

pub use super::identity::{IdentityChange, IdentityState};

/// What kind of party a participant is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ParticipantKind {
    /// A person.
    Human,
    /// A software agent.
    Agent,
    /// One of the user's own devices.
    Device,
    /// A node acting as a participant.
    Node,
    /// The backend did not report what kind of party this is.
    Unknown,
}

/// What kind of principal a peer states itself to be: the product's
/// principal kinds (`human`, `headless_ai`, `bot`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PeerKind {
    /// A person's account.
    Human,
    /// An AI account without a person attending it.
    HeadlessAi,
    /// A bot.
    Bot,
}

impl PeerKind {
    /// The coarse party kind the pipeline works with.
    pub const fn participant_kind(self) -> ParticipantKind {
        match self {
            Self::Human => ParticipantKind::Human,
            Self::HeadlessAi | Self::Bot => ParticipantKind::Agent,
        }
    }
}

/// How far a participant's kind is proven.
///
/// A verified kind comes from a public profile signed by the same root
/// that signs the peer's device set: it proves what the root claims, not
/// that a person is behind it. An asserted kind is only what the peer (its
/// contact card, or a legacy profile-less device set) says. The safe
/// default for a principal nothing reported about (a name lookup, a legacy
/// identity) is `None`: shown as not verified, its kind unknown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum KindClaim {
    /// Nothing reported: the kind is unknown and unverified.
    #[default]
    None,
    /// The peer's own claim; nothing verified it.
    Asserted(PeerKind),
    /// A root-signed public profile states it.
    Verified(PeerKind),
}

impl KindClaim {
    /// The kind claimed or proven, if any.
    pub const fn kind(self) -> Option<PeerKind> {
        match self {
            Self::None => None,
            Self::Asserted(kind) | Self::Verified(kind) => Some(kind),
        }
    }

    /// Whether a root-signed profile states the kind.
    pub const fn is_verified(self) -> bool {
        matches!(self, Self::Verified(_))
    }

    /// Whether the kind is only the peer's own claim.
    pub const fn is_asserted(self) -> bool {
        matches!(self, Self::Asserted(_))
    }
}

/// Warning-only facts about a participant's public name (UTS #39): the
/// name mixes scripts, or looks like another known principal's name. They
/// never say two principals are the same and never block anything; the UI
/// puts the principal id next to such a name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NameWarnings {
    /// The name mixes scripts.
    #[serde(default)]
    pub mixed_script: bool,
    /// Another known principal whose name has the same confusable skeleton.
    #[serde(default)]
    pub confusable_with: Option<ParticipantId>,
}

impl NameWarnings {
    /// Whether any warning applies.
    pub const fn any(&self) -> bool {
        self.mixed_script || self.confusable_with.is_some()
    }
}

/// Where the daemon's pinned identity root of a contact came from
/// (`root_source` on contact and identity rows).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RootSource {
    /// A name lookup on the home node: provisional (trusted on first use)
    /// until a card pins the root.
    Lookup,
    /// The contact card they shared: the root it names is pinned.
    Card,
    /// The root was confirmed.
    Verified,
}

impl RootSource {
    /// Whether the root is only what a name lookup returned.
    pub const fn is_provisional(self) -> bool {
        matches!(self, Self::Lookup)
    }
}

/// The contact link with a participant, as the backend reports it.
///
/// `None` means no link was reported. A source that reports only the
/// `contact` flag (a scenario) leaves it `None`; [`Participant::link_state`]
/// then reads the flag.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContactLink {
    /// No link reported.
    #[default]
    None,
    /// An established contact.
    Accepted,
    /// The participant asked to become a contact; the user has not answered.
    Incoming,
    /// The user asked the participant; no answer yet.
    Outgoing,
    /// The user blocked the participant.
    Blocked,
    /// The contact was removed.
    Removed,
    /// The user rejected the participant's request.
    Rejected,
}

/// A participant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Participant {
    /// Participant id.
    pub id: ParticipantId,
    /// Kind.
    pub kind: ParticipantKind,
    /// Display name: the name a local source gave, else the short form of
    /// the id ([`ParticipantId::short`]).
    pub display: String,
    /// The state of the participant's identity as the SDK reports it.
    #[serde(default)]
    pub identity: IdentityState,
    /// The identity change waiting for the user's decision, when the
    /// change event was seen (a `Changed` identity with none is waiting for
    /// the new identity to be reported).
    #[serde(default)]
    pub pending_change: Option<IdentityChange>,
    /// Whether the SDK flags the participant as an AI.
    #[serde(default)]
    pub ai_flag: bool,
    /// Whether the participant is in the user's contact list.
    #[serde(default)]
    pub contact: bool,
    /// The contact link, when the source reports one.
    #[serde(default)]
    pub link: ContactLink,
    /// Whether this account can send to the participant now (the daemon
    /// holds a verified device of theirs); `None` when not reported.
    #[serde(default)]
    pub reachable: Option<bool>,
    /// How far `kind` is proven: a root-signed profile, the participant's
    /// own claim, or nothing (the safe default).
    #[serde(default)]
    pub kind_claim: KindClaim,
    /// Warning-only facts about the display name.
    #[serde(default)]
    pub name_warnings: NameWarnings,
    /// Where the daemon's pinned identity root came from; `None` when not
    /// reported.
    #[serde(default)]
    pub root_source: Option<RootSource>,
    /// Root identity commitment (`root_commitment` / `contact_identity_commitment`)
    /// reported by `contact.list` or `identity.directory`, linking `principal-*`
    /// participant ids to owned `agent_anchor` records.
    #[serde(default)]
    pub root_commitment: Option<String>,
    /// Whether this participant supports 1:1 realtime voice calls when it is an AI agent.
    #[serde(default)]
    pub voice_call_capable: bool,
}

impl Participant {
    /// Whether `display` is a name (not the id or its short form standing
    /// in for a missing one).
    pub fn named(&self) -> bool {
        self.display != self.id.as_str() && self.display != self.id.short()
    }

    /// The contact link, reading the `contact` flag when no link was reported.
    pub fn link_state(&self) -> ContactLink {
        match self.link {
            ContactLink::None if self.contact => ContactLink::Accepted,
            link => link,
        }
    }
}

/// This account's own contact card: what others add to reach it, shared
/// out of band (copied as text or a link, or shown as a QR code).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactCard {
    /// The card as text, exactly as the backend exported it.
    pub text: String,
    /// The same card as a link, when the backend offers one.
    #[serde(default)]
    pub link: Option<String>,
}

/// This account's username, as the username directory reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum UsernameStatus {
    /// The directory answered: the claimed name, if any.
    Known(Option<String>),
    /// The directory refused: why, as the daemon said (no username can be
    /// claimed or looked up through this daemon now).
    Unavailable(String),
}

/// Who may start a direct message to this account (`account.reach.get` / `set`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountReachMode {
    /// Only accepted contacts may message this account (default).
    ContactsOnly,
    /// Anyone with this account's `@username` may send an unsolicited message.
    Open,
}

impl AccountReachMode {
    /// Wire value used by `account.reach.get` and `account.reach.set`.
    pub const fn wire(self) -> &'static str {
        match self {
            Self::ContactsOnly => "contacts_only",
            Self::Open => "open",
        }
    }

    /// Parses a wire mode string.
    pub fn from_wire(value: &str) -> Option<Self> {
        match value {
            "contacts_only" => Some(Self::ContactsOnly),
            "open" => Some(Self::Open),
            _ => None,
        }
    }
}

/// This account's open-account messaging reach state (`account.reach.get` / `set`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountReachState {
    /// Current reach mode.
    pub mode: AccountReachMode,
    /// Monotonic revision used as `expected_revision` in `account.reach.set`.
    pub revision: u64,
}

/// What a `@name` lookup found, for the add-contact form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum UsernameLookup {
    /// The directory names an account: its display name and bio, when set.
    Found {
        /// The name looked up, without `@`.
        name: String,
        /// The display name the account published, if any.
        display_name: Option<String>,
        /// The bio the account published, if any.
        bio: Option<String>,
        /// Whether this account accepts unsolicited messages from anyone (`reach.policy.body.mode == "open"`).
        #[serde(default)]
        reach_open: bool,
    },
    /// No account claims the name.
    NotFound {
        /// The name looked up, without `@`.
        name: String,
    },
    /// The lookup could not be answered now (the directory code, and the
    /// delay the directory asked for, if any).
    Refused {
        /// The name looked up, without `@`.
        name: String,
        /// The typed directory code (`directory_unavailable`, `rate_limited`, ...).
        code: String,
        /// Suggested wait before a retry, in milliseconds.
        retry_after_ms: Option<u64>,
    },
}

/// The progress of this account's username claim or change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum UsernameClaim {
    /// Signed and submitted; the directory has not committed it yet.
    Publishing {
        /// The name being claimed, without `@`.
        name: String,
    },
    /// The wait for the directory ran out with the claim still pending. It
    /// settles when a status read reports its operation committed or
    /// aborted; until then the account can read the status again.
    StillPublishing {
        /// The name being claimed, without `@`.
        name: String,
        /// The directory's operation id for the change, once it gave one.
        operation_id: Option<String>,
    },
    /// The directory committed the name to this account.
    Committed {
        /// The name, without `@`.
        name: String,
    },
    /// Refused or aborted; nothing was published.
    Failed {
        /// The name tried, without `@`.
        name: String,
        /// The typed code (`username_taken`, `authentication_required`,
        /// `invalid_username`, `aborted`, ...).
        code: String,
        /// Suggested wait before a retry, in milliseconds.
        retry_after_ms: Option<u64>,
    },
}

/// Context shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContextKind {
    /// One-to-one.
    Direct,
    /// Group conversation.
    Group,
    /// Long-lived shared space.
    Space,
    /// An MLS group (`mls:<group_id>`); its timeline lives in the store's
    /// MLS state and is projected into moments.
    MlsGroup,
    /// Built-in personal end-to-end encrypted Notepad (`notepad:<43-char-base64url>`).
    Notepad,
}

/// Canonical prefix of deterministic personal Notepad conversation identifiers.
pub const NOTEPAD_PREFIX: &str = "notepad:";

/// Canonical lowercase Notepad titles across all 6 shipped locales (`en`, `zh-CN`,
/// `zh-TW`, `ja`, `ko`, `es`) used for local/global search matching.
pub const NOTEPAD_CANONICAL_TITLES: [&str; 6] = [
    "notepad",
    "\u{8bb0}\u{4e8b}\u{672c}",
    "\u{8a18}\u{4e8b}\u{672c}",
    "\u{30e1}\u{30e2}\u{5e33}",
    "\u{ba54}\u{baa8}\u{c7a5}",
    "bloc de notas",
];

/// Returns `true` when `id` names the personal Notepad conversation (`notepad:...`).
#[must_use]
pub fn is_notepad_id(id: &ContextId) -> bool {
    is_notepad_str(id.as_str())
}

/// Returns `true` when `id` starts with [`NOTEPAD_PREFIX`] (`"notepad:"`).
#[must_use]
pub fn is_notepad_str(id: &str) -> bool {
    id.starts_with(NOTEPAD_PREFIX)
}

/// Member role in a group or space: exactly the daemon's roles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Role {
    /// Owner.
    Owner,
    /// Administrator.
    Admin,
    /// Regular member.
    Member,
    /// A bot member (an agent admitted to the group).
    Bot,
}

/// Disappearing-message timer of a context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Disappearing {
    /// Messages stay.
    Off,
    /// Messages expire after this many seconds.
    After(u32),
}

/// A conversation context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Context {
    /// Source directory activity, even when this conversation's history is unloaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity: Option<Timestamp>,
    /// Context id.
    pub id: ContextId,
    /// Shape.
    pub kind: ContextKind,
    /// Display title.
    pub title: String,
    /// Members in display order.
    #[serde(default)]
    pub participants: Vec<ParticipantId>,
    /// Pinned to the context stack.
    #[serde(default)]
    pub pinned: bool,
    /// Optional daemon-reported pin rank (`conversation.pin` / `group.pin`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin_order: Option<i64>,
    /// Unread moment count reported by the source.
    #[serde(default)]
    pub unread: u32,
    /// Notifications muted.
    #[serde(default)]
    pub muted: bool,
    /// Archived by the user (`conversation.archive` / `group.archive`).
    #[serde(default)]
    pub archived: bool,
    /// Hidden from the conversation list (`conversation.hide` / `group.hide` / `conversation.purge`).
    #[serde(default)]
    pub hidden: bool,
    /// Disappearing-message timer in seconds; `None` keeps messages.
    #[serde(default)]
    pub disappearing_secs: Option<u32>,
    /// Member roles of a group or space; members without an entry are `Member`.
    #[serde(default)]
    pub roles: BTreeMap<ParticipantId, Role>,
    /// Current sender-key epoch of a group or space.
    #[serde(default)]
    pub epoch: Option<u64>,
    /// The latest message as the source's directory summarises it, shown
    /// while the conversation's history is not loaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<ContextPreview>,
}

/// The latest message of a conversation as the source's directory
/// summarises it (bounded plain text, or only what kind it is).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContextPreview {
    /// Plain text.
    Text(String),
    /// A voice message, with optional duration in milliseconds.
    VoiceNote {
        /// Clip duration in milliseconds, when reported.
        duration_ms: Option<u64>,
    },
    /// A message carrying files.
    Attachment,
    /// A service, call, task or other non-message event.
    Activity,
    /// Something this build cannot show.
    Unsupported,
}

impl Context {
    /// Role of a member; members without an explicit role are `Member`.
    pub fn role_of(&self, participant: &ParticipantId) -> Role {
        self.roles.get(participant).copied().unwrap_or(Role::Member)
    }

    /// Whether this context is the account's built-in personal Notepad.
    #[must_use]
    pub fn is_notepad(&self) -> bool {
        self.kind == ContextKind::Notepad || is_notepad_id(&self.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_claim_names_its_kind_and_how_far_it_is_proven() {
        let none = KindClaim::default();
        assert_eq!(none, KindClaim::None);
        assert_eq!(none.kind(), None);
        assert!(!none.is_verified() && !none.is_asserted());
        let claimed = KindClaim::Asserted(PeerKind::Bot);
        assert_eq!(claimed.kind(), Some(PeerKind::Bot));
        assert!(claimed.is_asserted() && !claimed.is_verified());
        let signed = KindClaim::Verified(PeerKind::HeadlessAi);
        assert_eq!(signed.kind(), Some(PeerKind::HeadlessAi));
        assert!(signed.is_verified() && !signed.is_asserted());
        assert_eq!(PeerKind::Human.participant_kind(), ParticipantKind::Human);
        assert_eq!(PeerKind::HeadlessAi.participant_kind(), ParticipantKind::Agent);
        assert_eq!(PeerKind::Bot.participant_kind(), ParticipantKind::Agent);
    }

    #[test]
    fn name_warnings_say_whether_any_applies() {
        assert!(!NameWarnings::default().any());
        assert!(NameWarnings { mixed_script: true, confusable_with: None }.any());
        let other = NameWarnings {
            mixed_script: false,
            confusable_with: Some(ParticipantId::new("p-other")),
        };
        assert!(other.any());
    }

    #[test]
    fn a_participant_without_a_claim_is_the_safe_default() {
        let json =
            serde_json::json!({ "id": "p-legacy", "kind": "Unknown", "display": "p-legacy" });
        let legacy: Participant = serde_json::from_value(json).expect("a legacy participant");
        assert_eq!(legacy.kind_claim, KindClaim::None);
        assert_eq!(legacy.identity, IdentityState::Tofu);
        assert!(!legacy.name_warnings.any());
    }
}
