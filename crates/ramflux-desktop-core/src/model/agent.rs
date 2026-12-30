// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Named agents of an owner (AGENT-IDENTITY-01), as the desktop sees them.
//!
//! The daemon owns the records: the desktop keeps the last record it was
//! given, the state of the creation it started, the runtime (PRX) status
//! and the jobs and approvals of the runtime. Nothing here holds a provider
//! key, a credential or a passphrase. Everything the core or PRX cannot do
//! yet is a typed [`AgentUnavailable`] reason, never a silent default.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::ids::AccountId;
use crate::store::Store;

/// The persona of an agent: the name, the avatar preset token and the
/// responsibility the owner gave it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPersona {
    /// Display name.
    pub name: String,
    /// Avatar token: a preset, `preset:<glyph>:<tone>`, never an image.
    pub avatar: String,
    /// What the agent is for.
    pub responsibility: String,
}

/// A closed access token for direct messages or group invitations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentAccessMode {
    /// Only the owner.
    Owner,
    /// The owner's contacts.
    Contacts,
    /// The humans listed in `allowed_humans`.
    Allowlist,
    /// Anyone who can reach the agent.
    Open,
}

/// Who may reach an agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentAccess {
    /// Who may start a direct conversation.
    pub dm: AgentAccessMode,
    /// Who may invite the agent into a group.
    pub group_inviters: AgentAccessMode,
    /// Human anchors allowed, only when one mode is `allowlist`.
    pub allowed_humans: Vec<String>,
}

impl AgentAccess {
    /// The access the daemon takes for a new agent: owner only.
    pub fn owner_only() -> Self {
        Self {
            dm: AgentAccessMode::Owner,
            group_inviters: AgentAccessMode::Owner,
            allowed_humans: Vec::new(),
        }
    }

    /// Whether the access is one the daemon accepts: an allowlist names
    /// humans, and no other mode does.
    pub fn is_valid(&self) -> bool {
        let allowlist = self.dm == AgentAccessMode::Allowlist
            || self.group_inviters == AgentAccessMode::Allowlist;
        let unique = self
            .allowed_humans
            .iter()
            .enumerate()
            .all(|(i, anchor)| !self.allowed_humans[..i].contains(anchor));
        unique && (allowlist || self.allowed_humans.is_empty())
    }
}

/// The lifecycle of a record: `U` active, `X` retired (the primary's
/// action; this desktop never retires).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentLifecycle {
    /// State `U`.
    Active,
    /// State `X`: greyed out, read only.
    Retired,
    /// A state this desktop does not know.
    Other,
}

impl AgentLifecycle {
    /// Reads the daemon's lifecycle code.
    pub fn from_code(code: &str) -> Self {
        match code {
            "U" => Self::Active,
            "X" => Self::Retired,
            _ => Self::Other,
        }
    }
}

/// One agent record as the daemon reports it. `base` is the identity the
/// daemon returns with the record; an access change must send it back
/// unchanged (its `stale_base` refusal means: read again).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentRecord {
    /// The agent's anchor (its identity on the network).
    pub agent_anchor: String,
    /// The owner's human anchor.
    pub custodian_anchor: String,
    /// The persona.
    pub persona: AgentPersona,
    /// The lifecycle.
    pub lifecycle: AgentLifecycle,
    /// Who may reach it.
    pub access: AgentAccess,
    /// The role; `named` is the only role at this core rev.
    pub role: String,
    /// The record's identity, as the daemon gave it (opaque JSON).
    pub base: serde_json::Value,
    /// The name PRX knows the agent by (derived from the anchor), or empty
    /// when the anchor is not a valid one. An approval names its agent by
    /// this name.
    #[serde(default)]
    pub runtime_name: String,
    /// The configuration the daemon mirrors for the agent, with the
    /// per-agent revision a change must be sent with; `None` until it is
    /// read.
    #[serde(default)]
    pub settings: Option<AgentSettings>,
    /// Whether the daemon projects this agent as capable of 1:1 realtime voice calls.
    #[serde(default)]
    pub voice_call_capable: bool,
}

/// An agent's configuration as `agent.get` and `agent.update` show it. The
/// revision is the per-agent one: a change names the one the screen was
/// rendered from, and the daemon refuses it as `revision_conflict` when the
/// configuration moved on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSettings {
    /// The provider id.
    pub provider: String,
    /// The model id.
    pub model: String,
    /// The autonomy token (`full`, `supervised` or `readonly`).
    pub autonomy: String,
    /// The prompt; `None` is the one PRX composes.
    pub prompt: Option<String>,
    /// The tool names; empty or `*` is every tool.
    pub tools: Vec<String>,
    /// Whether the agent runs (false: paused).
    pub enabled: bool,
    /// Concurrent turns allowed, when limited.
    pub max_concurrent_turns: Option<u32>,
    /// Cost allowed per day in cents, when limited.
    pub max_cost_per_day_cents: Option<u64>,
    /// The per-agent revision.
    pub revision: Option<String>,
    /// Whether realtime 1:1 voice calls are enabled for this agent.
    #[serde(default)]
    pub voice_enabled: bool,
    /// Optional synthesis voice preset identifier (`[A-Za-z0-9._-]{1,128}`).
    #[serde(default)]
    pub voice_preset: Option<String>,
}

/// What a change of the prompt does.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PromptChange {
    /// The prompt stays as it is.
    #[default]
    Keep,
    /// The prompt goes back to the one PRX composes.
    Reset,
    /// The prompt becomes this text.
    Set(String),
}

/// What a change of the limits does.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LimitsChange {
    /// The limits stay as they are.
    #[default]
    Keep,
    /// No limit.
    Clear,
    /// Replace both limits (an unset one is unlimited).
    Set {
        /// Concurrent turns allowed.
        max_concurrent_turns: Option<u32>,
        /// Cost allowed per day, in cents.
        max_cost_per_day_cents: Option<u64>,
    },
}

/// What a change of the voice preset does.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VoicePresetChange {
    /// The voice preset stays as it is.
    #[default]
    Keep,
    /// Clear the voice preset back to the default preset.
    Clear,
    /// Set a validated voice preset identifier (`[A-Za-z0-9._-]{1,128}`).
    Set(String),
}

/// The fields an `agent.update` changes; a field left out stays as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentChange {
    /// The provider.
    pub provider: Option<String>,
    /// The model.
    pub model: Option<String>,
    /// The autonomy token.
    pub autonomy: Option<String>,
    /// The prompt.
    pub prompt: PromptChange,
    /// The tool names (empty: every tool).
    pub tools: Option<Vec<String>>,
    /// The limits.
    pub limits: LimitsChange,
    /// Whether realtime 1:1 voice calls are enabled for this agent.
    #[serde(default)]
    pub voice_enabled: Option<bool>,
    /// Optional change to the synthesis voice preset.
    #[serde(default)]
    pub voice_preset: VoicePresetChange,
}

/// One model the PRX catalog offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogModel {
    /// The provider id.
    pub provider: String,
    /// The model id.
    pub model: String,
    /// Whether the provider's key is held: without it the model is shown
    /// disabled ("Add the provider key first").
    pub credentials_ready: bool,
}

/// One tool the PRX catalog offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogTool {
    /// The tool's name.
    pub name: String,
    /// Whether it only reads.
    pub read_only: bool,
}

/// The PRX catalog (`agent.catalog`): what an agent may be set to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCatalog {
    /// The PRX version that answered.
    pub prx_version: String,
    /// PRX's own revision of the catalog.
    pub revision: String,
    /// The models.
    pub models: Vec<CatalogModel>,
    /// The tools.
    pub tools: Vec<CatalogTool>,
    /// The autonomy a new agent starts with.
    pub default_autonomy: String,
    /// Names no agent may take.
    pub reserved_names: Vec<String>,
}

impl AgentCatalog {
    /// Whether `name` is one no agent may take (case-insensitive).
    #[must_use]
    pub fn reserves(&self, name: &str) -> bool {
        let name = name.trim();
        self.reserved_names.iter().any(|reserved| reserved.eq_ignore_ascii_case(name))
    }
}

impl AgentRecord {
    /// Whether an approval's `agent` text (or a conversation participant id)
    /// names this agent: its anchor, its `principal-<anchor>` id, or its runtime name.
    #[must_use]
    pub fn is_named(&self, agent: &str) -> bool {
        let normalized = agent.strip_prefix("principal-").unwrap_or(agent);
        !normalized.is_empty()
            && (self.agent_anchor == normalized
                || (!self.runtime_name.is_empty() && self.runtime_name == agent))
    }
}

/// Why a request or a runtime action was refused, typed. The codes are the
/// daemon's and PRX's; `Other` keeps a code this desktop has no wording for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentRefusal {
    /// The daemon needs the owner's confirmation.
    ConfirmationRequired,
    /// This device is the account's primary: it cannot create agents.
    DesktopRequired,
    /// The desktop is not linked to the phone yet.
    CreationPairingRequired,
    /// The name, responsibility, provider or model is empty.
    MetadataPending,
    /// The access policy is not one the daemon accepts.
    AccessPolicyInvalid,
    /// The persona is not one the daemon accepts.
    PersonaInvalid,
    /// The record changed since it was read; read it again.
    StaleBase,
    /// The configuration changed since the screen was rendered
    /// (`revision_conflict`): read it again and review.
    RevisionConflict,
    /// The operation is not offered for this record (for example, delete
    /// of a retired agent).
    Unsupported,
    /// The daemon runs without PRX.
    PrxUnconfigured,
    /// The daemon does not take a host binding.
    HostNotSupported,
    /// PRX is not installed on this computer.
    PrxMissing,
    /// A `prx` was found only where this computer does not trust it (a
    /// relative PATH entry, or a folder or file others can write or another
    /// user owns).
    PrxPathUnsafe,
    /// The `prx` that would run is not the one the owner confirmed (the
    /// search path or the file changed meanwhile).
    PrxPathChanged,
    /// No provider was chosen.
    ProviderMissing,
    /// The provider credential is not available to PRX.
    CredentialUnavailable,
    /// The PRX runtime is older than this desktop expects.
    RuntimeStale,
    /// The PRX host rejected an ancestor directory.
    AncestorRejected,
    /// The signed PRX manifest is not available yet.
    ManifestUnavailable,
    /// This platform has no PRX build.
    UnsupportedPlatform,
    /// PRX reported a command failure.
    PrxCommand,
    /// PRX could not be started.
    PrxSpawn,
    /// Mutating runtime actions (install, restart, stop, uninstall) are refused
    /// for an external standalone `~/.openprx` runtime.
    ExternalRuntime,
    /// PRX refused the request and asked for a confirmation the desktop
    /// cannot send yet (PRX answers 428).
    PrxRejected,
    /// PRX could not be reached (or it timed out).
    PrxUnavailable,
    /// PRX rejected the credential of this runtime (a token from another
    /// process, until the runtime restarts).
    AuthFailed,
    /// PRX does not support the request.
    PrxUnsupported,
    /// The PRX cron job named does not exist.
    CronJobUnknown,
    /// The PRX xin task named does not exist.
    XinTaskUnknown,
    /// The PRX xin goal named does not exist.
    XinGoalUnknown,
    /// PRX rejected a field of the request.
    FieldInvalid,
    /// PRX rejected the agent the request names.
    AgentInvalid,
    /// PRX could not use its storage.
    StorageUnavailable,
    /// The daemon or PRX did not answer in time.
    Timeout,
    /// The connection to the daemon broke.
    Transport,
    /// A code this desktop has no wording for.
    Other(String),
}

impl AgentRefusal {
    /// Whether a restart of the PRX runtime may clear this refusal (an
    /// expired token or an unreachable runtime), so the UI offers it.
    pub fn offers_restart(&self) -> bool {
        matches!(self, Self::AuthFailed | Self::PrxUnavailable)
    }
}

/// The state of one creation request, from the desktop's point of view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentCreationState {
    /// Written, not sent yet.
    Draft,
    /// Sent: waiting for the owner's phone to approve or deny.
    PendingPhone,
    /// Approved; the daemon is publishing the agent.
    Confirming,
    /// The agent exists and runs.
    Created,
    /// The phone denied it.
    Denied,
    /// Nobody answered before the expiry.
    Expired,
    /// Cancelled before it finished.
    Cancelled,
    /// Failed, with the typed reason.
    Failed(AgentRefusal),
}

impl AgentCreationState {
    /// Maps the daemon's custody state. An unknown state is a failure, so
    /// the desktop never shows success it did not see.
    pub fn from_custody_state(state: &str) -> Self {
        match state {
            "authorization_pending" => Self::PendingPhone,
            "authorized" | "publication_pending" | "publication_unknown" => Self::Confirming,
            "complete" | "live" => Self::Created,
            "authorization_refused" | "refused" => Self::Denied,
            "expired" => Self::Expired,
            "cancelled" => Self::Cancelled,
            other => Self::Failed(AgentRefusal::Other(other.to_owned())),
        }
    }

    /// Whether the desktop stops polling the request.
    pub fn is_terminal(&self) -> bool {
        !matches!(self, Self::Draft | Self::PendingPhone | Self::Confirming)
    }
}

/// One creation request this desktop started (kept until terminal).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCreation {
    /// The request id the daemon gave.
    pub request_id: String,
    /// The hash the phone must approve (the daemon checks it).
    pub request_hash: String,
    /// The state.
    pub state: AgentCreationState,
    /// The agent's anchor, once the daemon names it.
    pub agent_anchor: Option<String>,
    /// When the request expires (unix seconds), while pending.
    pub expires_at: Option<u64>,
}

/// The PRX runtime state on this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentHostState {
    /// Not installed.
    Absent,
    /// Being installed.
    Installing,
    /// Running.
    Running,
    /// Installed and stopped.
    Stopped,
    /// Running an older runtime than the daemon: restart it.
    Stale,
    /// Starting: a restart is under way and the runtime has not answered yet.
    Starting,
    /// Installed, but it did not answer the last request.
    Unreachable,
    /// Not known yet.
    Unknown,
}

/// The runtime status shown in the agents settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHostStatus {
    /// The state.
    pub state: AgentHostState,
    /// The installed PRX version, when known.
    pub prx_version: Option<String>,
    /// The refusal of the last runtime action, if it failed.
    pub refusal: Option<AgentRefusal>,
    /// The state directory of the runtime (its `runtime.json` lives there),
    /// when the host named one. The owned daemon adopts it on restart.
    #[serde(default)]
    pub state_dir: Option<PathBuf>,
    /// Whether this status answers an install or a restart that has just
    /// been applied: the owned daemon must restart to adopt the runtime.
    #[serde(default)]
    pub applied: bool,
    /// The number of the runtime action this status answers. Every action
    /// the owner submits takes the next number, so every answer differs
    /// from the one before it, even when the runtime did not change.
    #[serde(default)]
    pub nonce: u64,
    /// Whether this status answers an action that changes the runtime (an
    /// install, a restart, a stop or an uninstall, answered or refused),
    /// not a status read. An older answer never overrides a newer one of
    /// these.
    #[serde(default)]
    pub changes_runtime: bool,
}

impl AgentHostStatus {
    /// Not known yet: the status is read before anything is shown.
    pub fn unknown() -> Self {
        Self {
            state: AgentHostState::Unknown,
            prx_version: None,
            refusal: None,
            state_dir: None,
            applied: false,
            nonce: 0,
            changes_runtime: false,
        }
    }

    /// Whether the runtime is installed on this computer, in any state:
    /// the states a restart or an uninstall applies to.
    pub fn installed(&self) -> bool {
        matches!(
            self.state,
            AgentHostState::Running
                | AgentHostState::Stopped
                | AgentHostState::Stale
                | AgentHostState::Starting
                | AgentHostState::Unreachable
        )
    }

    /// The state directory the owned daemon restarts with, when this is an
    /// answer that installed or restarted a running runtime and was not
    /// refused. A status read, a refusal or an unhealthy answer adopts
    /// nothing.
    pub fn adoptable(&self) -> Option<&std::path::Path> {
        if !self.applied || self.refusal.is_some() || self.state != AgentHostState::Running {
            return None;
        }
        self.state_dir.as_deref()
    }
}

/// What submitting a runtime action did, as the panel's root reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Submitted {
    /// The action was sent and runs now.
    Running,
    /// The action waits for the owner's confirmation: it has not run yet.
    AwaitingConfirmation,
    /// The action was not sent (refused, no account): no answer will come.
    NotSubmitted,
}

/// The runtime action the panel follows: the last one it sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Followed {
    nonce: u64,
    action: AgentRuntimeAction,
    confirming: bool,
}

/// The one install or restart that ran and whose answer still restarts the
/// owned daemon so it adopts the runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owed {
    /// The number the install or restart was sent with.
    pub nonce: u64,
    /// The account rendered when it was sent: its session receives the
    /// answer.
    pub origin: Option<AccountId>,
}

/// The runtime actions of the agents panel: the action it follows (shown as
/// installing or starting), the install or restart owed an adoption, and
/// the status read sent when a restart went unanswered. Every question the
/// panel asks about a runtime action is answered here, from the numbers the
/// store keeps per answer, never from the order the answers arrived in.
///
/// Rules:
/// - an action is followed from the moment it is sent until an answer with
///   its number or a higher one has been applied, or until the owner
///   declines its confirmation, or the rendered account changes;
/// - an install or a restart that runs is owed an adoption; a later install
///   or restart that runs replaces it, and a confirmed stop or uninstall
///   cancels it; a declined or pending confirmation keeps it;
/// - while an action awaits its confirmation, no other runtime action is
///   sent ([`RuntimeActions::awaiting_confirmation`]);
/// - the owed answer adopts once: when its session holds it as the highest
///   adoptable answer and no runtime change answered after it;
/// - an owed adoption ends with its session (closed or locked) or when
///   [`RuntimeActions::expired`] is called for it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuntimeActions {
    account: Option<AccountId>,
    followed: Option<Followed>,
    owed: Option<Owed>,
    stalled: Option<u64>,
}

impl RuntimeActions {
    /// No action yet, for the rendered `account`.
    pub fn new(account: Option<AccountId>) -> Self {
        Self { account, followed: None, owed: None, stalled: None }
    }

    /// The panel sent `action` as `nonce`, with the result `submitted`.
    pub fn sent(&mut self, nonce: u64, action: AgentRuntimeAction, submitted: Submitted) {
        self.stalled = None;
        self.followed = match submitted {
            Submitted::Running => Some(Followed { nonce, action, confirming: false }),
            Submitted::AwaitingConfirmation => Some(Followed { nonce, action, confirming: true }),
            Submitted::NotSubmitted => None,
        };
        if submitted == Submitted::Running {
            self.runs(nonce, action);
        }
    }

    /// The confirmation strip closed on the owner's answer. A decline (the
    /// owner pressed Cancel) ends the action that waited for it and leaves
    /// the owed adoption alone; a confirmation lets it run.
    pub fn confirmation_closed(&mut self, declined: bool) {
        let Some(followed) = self.followed.as_mut().filter(|followed| followed.confirming) else {
            return;
        };
        if declined {
            self.followed = None;
            return;
        }
        followed.confirming = false;
        let (nonce, action) = (followed.nonce, followed.action);
        self.runs(nonce, action);
    }

    /// The confirmation went away without the owner pressing Cancel (the
    /// account or the session changed, the account locked, the page
    /// changed, another confirmation took its place, or it was confirmed
    /// and then not sent). The action that waited for it ends. See
    /// [`RuntimeActions::account_changed`] for why a stop or an uninstall
    /// dropped this way also cancels the owed adoption.
    pub fn confirmation_dropped(&mut self) {
        let Some(followed) = self.followed.filter(|followed| followed.confirming) else {
            return;
        };
        self.followed = None;
        self.drop_owed_for_unanswered_stop(followed.action);
    }

    /// The wait of restart `nonce` ran out. True when the panel still
    /// follows that restart: it stops following it (its answer still adopts)
    /// and reads the status once.
    pub fn timed_out(&mut self, nonce: u64) -> bool {
        let running = self.followed.is_some_and(|followed| {
            followed.nonce == nonce
                && followed.action == AgentRuntimeAction::Restart
                && !followed.confirming
        });
        if running {
            self.followed = None;
        }
        running
    }

    /// The status read sent for an unanswered restart is `read`: until it
    /// answers healthy, the runtime shows as unreachable.
    pub fn stall_on(&mut self, read: u64) {
        self.stalled = Some(read);
    }

    /// Restart `nonce` reached the adoption limit: its answer no longer
    /// adopts. A newer owed action is kept.
    pub fn expired(&mut self, nonce: u64) {
        if self.owed.as_ref().is_some_and(|owed| owed.nonce == nonce) {
            self.owed = None;
        }
    }

    /// The rendered account is `account`. On a change, the followed action
    /// and the stall belong to the account they were sent on and are
    /// dropped; the owed adoption keeps its origin, unless a stop or an
    /// uninstall was waiting for its confirmation (see below).
    pub fn account_changed(&mut self, account: Option<AccountId>) {
        if account == self.account {
            return;
        }
        self.account = account;
        if let Some(followed) = self.followed.take().filter(|followed| followed.confirming) {
            self.drop_owed_for_unanswered_stop(followed.action);
        }
        self.stalled = None;
    }

    /// The owner pressed Stop or Uninstall, and that confirmation then went
    /// away without the owner pressing Cancel: the account was switched or
    /// locked, its session was replaced, or another confirmation took its
    /// place. The owner had asked for the runtime to stop, so a restart
    /// that answers late must not restart the shared daemon afterwards: the
    /// owed adoption is cancelled, as a confirmed stop would cancel it. A
    /// Cancel pressed on the strip is the owner changing their mind and
    /// leaves the owed adoption alone.
    fn drop_owed_for_unanswered_stop(&mut self, action: AgentRuntimeAction) {
        if matches!(action, AgentRuntimeAction::Stop | AgentRuntimeAction::Uninstall) {
            self.owed = None;
        }
    }

    /// Looks at the stores after answers were applied. `active` is the
    /// rendered account's store; `origin` the store of the session the owed
    /// action was sent on (`None` when it is closed or locked). Returns the
    /// state directory the owned daemon restarts with, at most once per
    /// owed action.
    pub fn observe(&mut self, active: &Store, origin: Option<&Store>) -> Option<PathBuf> {
        if self.owed.is_some() && origin.is_none() {
            self.owed = None;
        }
        let newest = active.host_newest();
        if let Some(followed) = self.followed
            && !followed.confirming
            && newest.is_some_and(|newest| newest.nonce >= followed.nonce)
        {
            self.followed = None;
        }
        if let (Some(owed), Some(origin)) = (self.owed.as_ref(), origin)
            && let Some((nonce, dir)) = origin.host_adoptable()
            && *nonce == owed.nonce
            && owed.nonce >= origin.host_floor()
        {
            let dir = dir.clone();
            self.owed = None;
            self.stalled = None;
            return Some(dir);
        }
        if let Some(read) = self.stalled
            && newest.is_some_and(|newest| {
                newest.nonce >= read
                    && newest.refusal.is_none()
                    && newest.state != AgentHostState::Starting
            })
        {
            self.stalled = None;
        }
        None
    }

    /// The state and refusal the panel shows over the stored status: an
    /// install or a restart under way, a stalled restart as unreachable
    /// (with the stored refusal), else the stored status.
    pub fn view(
        &self,
        stored: Option<&AgentHostStatus>,
    ) -> (Option<AgentHostState>, Option<AgentRefusal>) {
        if self.installing() {
            return (Some(AgentHostState::Installing), None);
        }
        if self.starting() {
            return (Some(AgentHostState::Starting), None);
        }
        let refusal = stored.and_then(|host| host.refusal.clone());
        if self.stalled.is_some() {
            return (Some(AgentHostState::Unreachable), refusal);
        }
        (stored.map(|host| host.state), refusal)
    }

    /// Whether a restart runs: sent, not awaiting a confirmation, not ended.
    pub fn starting(&self) -> bool {
        self.follows(AgentRuntimeAction::Restart)
    }

    /// Whether an install runs: confirmed, not ended.
    pub fn installing(&self) -> bool {
        self.follows(AgentRuntimeAction::Install)
    }

    /// The number of the action waiting for the owner's confirmation, if
    /// one is. While it waits, the panel sends no other runtime action: a
    /// new one would take its place here, and the confirmation would then
    /// run without its rule.
    pub fn awaiting_confirmation(&self) -> Option<u64> {
        self.followed.filter(|followed| followed.confirming).map(|followed| followed.nonce)
    }

    /// The origin of the owed adoption: `None` when nothing is owed,
    /// `Some(None)` when no account was rendered as it was sent.
    pub fn owed_origin(&self) -> Option<Option<&AccountId>> {
        self.owed.as_ref().map(|owed| owed.origin.as_ref())
    }

    fn follows(&self, action: AgentRuntimeAction) -> bool {
        self.followed.is_some_and(|followed| followed.action == action && !followed.confirming)
    }

    /// Action `nonce` runs: an install or a restart is now the one owed an
    /// adoption, a stop or an uninstall cancels the one owed.
    fn runs(&mut self, nonce: u64, action: AgentRuntimeAction) {
        match action {
            AgentRuntimeAction::Install | AgentRuntimeAction::Restart => {
                self.owed = Some(Owed { nonce, origin: self.account.clone() });
            }
            AgentRuntimeAction::Stop | AgentRuntimeAction::Uninstall => self.owed = None,
            AgentRuntimeAction::Status => {}
        }
    }
}

/// A runtime action the owner asks for. `Update` is not one: its manifest
/// is unavailable (see [`AgentUnavailable::RuntimeUpdate`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentRuntimeAction {
    /// Install PRX with the chosen provider and model.
    Install,
    /// Restart the runtime (and the daemon that adopts it).
    Restart,
    /// Stop the runtime.
    Stop,
    /// Uninstall the runtime.
    Uninstall,
    /// Read the status.
    Status,
}

/// What to do with one PRX job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentJobAction {
    /// Pause it.
    Pause,
    /// Resume it.
    Resume,
    /// Remove it.
    Remove,
}

/// The tools an agent may use: every tool the runtime offers, or none.
/// Per-tool selection is not offered yet (see [`AgentUnavailable::PerToolApproval`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentTools {
    /// Every tool (`["*"]` on the bus).
    All,
    /// No tool (`[]` on the bus).
    None,
}

impl AgentTools {
    /// The bus list for this choice.
    pub fn bus_list(self) -> Vec<&'static str> {
        match self {
            Self::All => vec!["*"],
            Self::None => Vec::new(),
        }
    }
}

/// The runtime configuration of a new agent. Limits are always sent: the
/// daemon publishes the runtime agent only when they are present.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentConfig {
    /// The provider id (free text until the PRX catalog exists).
    pub provider: String,
    /// The model id (free text until the PRX catalog exists).
    pub model: String,
    /// The autonomy token. The daemon publishes `Full` whatever is sent.
    pub autonomy: String,
    /// The tools.
    pub tools: AgentTools,
    /// An optional system prompt; PRX does not apply it yet.
    pub prompt: Option<String>,
    /// Concurrent turns allowed.
    pub max_concurrent_turns: u32,
    /// Cost allowed per day, in cents.
    pub max_cost_per_day_cents: u64,
    /// Whether realtime 1:1 voice calls are enabled for this agent.
    #[serde(default)]
    pub voice_enabled: bool,
    /// Optional synthesis voice preset identifier (`[A-Za-z0-9._-]{1,128}`).
    #[serde(default)]
    pub voice_preset: Option<String>,
}

/// A request to create a named agent, as the wizard collects it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCreateRequest {
    /// The persona.
    pub persona: AgentPersona,
    /// The runtime configuration.
    pub config: AgentConfig,
    /// Who may reach the agent.
    pub access: AgentAccess,
}

/// The kind of a PRX job (a scheduled or a task job).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentJobKind {
    /// A cron job.
    Cron,
    /// A xin task.
    XinTask,
    /// A xin goal.
    XinGoal,
}

impl AgentJobKind {
    /// The kind the bus uses.
    pub fn code(self) -> &'static str {
        match self {
            Self::Cron => "cron",
            Self::XinTask => "xin_task",
            Self::XinGoal => "xin_goal",
        }
    }
}

/// A PRX job of an agent, as the runtime lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentJob {
    /// The job's id.
    pub id: String,
    /// Its kind.
    pub kind: AgentJobKind,
    /// The agent that created it, when the runtime names one.
    pub creator_agent: Option<String>,
}

/// A pending or decided approval of an agent in a conversation (D40).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentApproval {
    /// The approval id.
    pub approval_id: String,
    /// The conversation it belongs to.
    pub conversation_id: String,
    /// The agent the runtime names (an anchor or a runtime name; empty when
    /// the record carries none). Match it with [`AgentRecord::is_named`].
    pub agent: String,
    /// The tool the agent wants to use. Supplied by the agent: plain text,
    /// never trusted.
    pub tool: String,
    /// What the agent says it will do. Supplied by the agent: plain text,
    /// never trusted.
    pub preview: String,
    /// The status the daemon reports.
    pub status: String,
    /// When it expires (unix seconds), read from the RFC 3339 text the core
    /// stores. `None` when the record has no expiry; an expiry that cannot
    /// be read is `Some(0)`, that is, already expired.
    pub expires_at: Option<i64>,
    /// Human decision (`"approved"` or `"denied"`) already recorded on the wire,
    /// even if `status` is still `"pending"` while awaiting host outcome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    /// Whether an execution `outcome` is already recorded on the wire row.
    #[serde(default)]
    pub has_outcome: bool,
}

impl AgentApproval {
    /// Whether the approval has expired at `now_ms` (unix milliseconds).
    #[must_use]
    pub fn is_expired(&self, now_ms: i64) -> bool {
        self.expires_at.is_some_and(|at| at.saturating_mul(1000) <= now_ms)
    }

    /// Whether this approval is genuinely awaiting a human decision right now.
    #[must_use]
    pub fn is_actionable_pending(&self, now_ms: i64) -> bool {
        self.status == "pending"
            && self.decision.is_none()
            && !self.has_outcome
            && !self.is_expired(now_ms)
    }
}

/// Maximum staleness (120 seconds) before an unclosed `agent.progress` entry
/// is treated as expired so a dropped terminal frame never leaves a ghost spinner.
pub const AGENT_PROGRESS_TTL_MS: i64 = 120_000;

/// Live transient progress of an AI agent turn (`agent.progress`), kept only in
/// memory while the turn runs.
///
/// `task_id` (`<turn_id>.<tool>-<n>`) is strictly an opaque string used for
/// equality and display only; `tool` is plain display text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentProgress {
    /// Conversation (`ContextId`) where the turn runs.
    pub context_id: crate::ids::ContextId,
    /// Agent anchor, runtime name, or participant id reported by the frame.
    #[serde(default)]
    pub agent: String,
    /// Run identifier from `agent.progress`.
    pub run_id: String,
    /// Monotonic frame index within `run_id`.
    pub idx: u64,
    /// Frame kind (`typing`, `delta`, `tool`, `gap`, `final`, `attachment`).
    pub kind: String,
    /// Optional state (`thinking`, `provider_waiting`, `done`, `failed`, `cancelled`, `interrupted`, `refused`).
    #[serde(default)]
    pub state: Option<String>,
    /// Optional plain-text tool display name.
    #[serde(default)]
    pub tool: Option<String>,
    /// Optional opaque task identifier (`<turn_id>.<tool>-<n>`). Never split or parsed.
    #[serde(default)]
    pub task_id: Option<String>,
    /// Optional turn identifier.
    #[serde(default)]
    pub turn_id: Option<String>,
    /// Timestamp (ms) when this progress frame was observed.
    pub updated_at: crate::ids::Timestamp,
}

impl AgentProgress {
    /// Whether this frame marks the end of the agent run (`kind == "final"` or
    /// `state` is `cancelled` / `interrupted`).
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        self.kind == "final" || matches!(self.state.as_deref(), Some("cancelled" | "interrupted"))
    }

    /// Active plain-text tool display name while a tool step is in progress.
    #[must_use]
    pub fn active_tool(&self) -> Option<&str> {
        if self.kind == "tool" && !matches!(self.state.as_deref(), Some("done" | "failed")) {
            self.tool.as_deref().filter(|t| !t.trim().is_empty())
        } else {
            None
        }
    }

    /// Whether this progress indicator is still live at `now`.
    #[must_use]
    pub fn is_live_at(&self, now: crate::ids::Timestamp) -> bool {
        !self.is_terminal()
            && (now.0 <= 0
                || self.updated_at.0 <= 0
                || now.0.saturating_sub(self.updated_at.0) < AGENT_PROGRESS_TTL_MS)
    }
}

/// Why an account cannot be the owner of an agent: the daemon accepts only
/// an unlocked, connected person's account that exists on that daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentCustodyProblem {
    /// The daemon does not list the account.
    Unknown,
    /// The account is locked: the owner must unlock it first.
    Locked,
    /// The account is not a person's.
    NotPerson,
    /// The account is not connected to its node yet.
    NotConnected,
}

/// Where the roster is: loaded, loading, offline or failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentRosterState {
    /// Not read yet.
    Loading,
    /// Read; the records are current.
    Ready,
    /// No network: the records shown are the last read.
    Offline,
    /// The read failed, with the reason.
    Failed(AgentRefusal),
}

/// A feature this desktop shows as unavailable, with its owner. The reason
/// is shown next to a disabled control; nothing is sent for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentUnavailable {
    /// Sub-agents: the main/sub relation does not exist in core or PRX yet.
    SubAgent,
    /// Skills per agent (core field, then PRX).
    Skills,
    /// Autonomy is applied by PRX only at its default (core publish).
    AutonomyHonoured,
    /// Per-tool approval mode (core and PRX).
    PerToolApproval,
    /// Binding an agent to a runtime host (`host_not_supported`, core).
    HostBinding,
    /// An avatar image upload (core); the preset avatar is used.
    AvatarUpload,
    /// A provider key per agent (PRX and core); agents use the runtime's key.
    PerAgentKey,
    /// Retiring an agent: the primary's action only.
    Retire,
    /// Signed PRX updates.
    RuntimeUpdate,
    /// Creating an agent from a phone (not offered by design).
    CreateOnPhone,
}

impl AgentUnavailable {
    /// The message key of the reason (English copy lives in the locales).
    pub fn key(self) -> &'static str {
        match self {
            Self::SubAgent => "agents.unavailable.sub_agent",
            Self::Skills => "agents.unavailable.skills",
            Self::AutonomyHonoured => "agents.unavailable.autonomy",
            Self::PerToolApproval => "agents.unavailable.per_tool_approval",
            Self::HostBinding => "agents.unavailable.host_binding",
            Self::AvatarUpload => "agents.unavailable.avatar_upload",
            Self::PerAgentKey => "agents.unavailable.per_agent_key",
            Self::Retire => "agents.unavailable.retire",
            Self::RuntimeUpdate => "agents.unavailable.runtime_update",
            Self::CreateOnPhone => "agents.unavailable.create_on_phone",
        }
    }
}

/// Enforced 1M-token context baseline reported by the Aura voice runtime.
pub const AURA_BASELINE_CONTEXT_TOKENS: u64 = 1_048_576;

/// Expected Aura voice runtime protocol identifier.
pub const AURA_PROTOCOL_VERSION: &str = "aura-voice-rpc/v1";

/// Maximum length in bytes of a validated voice preset identifier.
pub const VOICE_PRESET_MAX_LEN: usize = 128;

/// Curated synthesis voice presets offered in the agent voice configuration UI.
pub const CURATED_VOICE_PRESETS: [&str; 5] = ["default", "alloy", "nova", "echo", "serene"];

/// Checks whether `preset` matches `[A-Za-z0-9._-]{1,128}`.
#[must_use]
pub fn is_valid_voice_preset(preset: &str) -> bool {
    !preset.is_empty()
        && preset.len() <= VOICE_PRESET_MAX_LEN
        && preset.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Lifecycle state reported by `aura.host.manage`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuraHostState {
    /// Host process is running and reachable.
    Running,
    /// Host process or required speech models are not ready.
    #[default]
    Unready,
    /// Host process is starting up.
    Starting,
    /// Host process is stopped.
    Stopped,
    /// Host binary is not installed on this computer.
    Absent,
}

impl AuraHostState {
    /// Parses a wire `state` string, failing closed to [`Self::Unready`] on
    /// unknown values so an unexpected token never renders as healthy.
    #[must_use]
    pub fn from_wire(code: &str) -> Self {
        match code {
            "running" => Self::Running,
            "unready" => Self::Unready,
            "starting" => Self::Starting,
            "stopped" => Self::Stopped,
            "absent" => Self::Absent,
            _ => Self::Unready,
        }
    }

    /// Canonical wire string.
    #[must_use]
    pub const fn wire(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Unready => "unready",
            Self::Starting => "starting",
            Self::Stopped => "stopped",
            Self::Absent => "absent",
        }
    }
}

/// Loaded live engine counts reported by `aura.host.manage`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuraLiveEngines {
    /// Text-to-speech engine count.
    #[serde(default)]
    pub tts: u32,
    /// Machine translation engine count.
    #[serde(default)]
    pub mt: u32,
    /// Automatic speech recognition engine count.
    #[serde(default)]
    pub asr: u32,
    /// Transcript refinement engine count.
    #[serde(default)]
    pub refine: u32,
    /// Voice activity detection engine count.
    #[serde(default)]
    pub vad: u32,
}

/// Structured model or host diagnostic item reported by `aura.host.manage`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuraModelProblem {
    /// Engine role (`asr`, `tts`, `mt`, `vad`, `refine`, or `host`).
    #[serde(default)]
    pub role: String,
    /// Slot name (`primary`, `secondary`, ...).
    #[serde(default)]
    pub slot: String,
    /// Typed diagnostic code (`model_not_installed`, `checksum_mismatch`, ...).
    #[serde(default)]
    pub kind: String,
    /// Human-readable problem summary.
    #[serde(default)]
    pub message: String,
    /// Model identifier when applicable.
    #[serde(default)]
    pub model_id: String,
    /// Expected download or artifact size in bytes, when reported.
    #[serde(default)]
    pub size_bytes: Option<u64>,
}

/// Workload mode checked by `aura.host.manage` `{"action": "models", ...}`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuraHostMode {
    /// Realtime 1:1 agent voice call pipeline.
    #[default]
    AgentWork,
    /// Bidirectional 1:1 call translation pipeline.
    CallTranslation,
    /// Combined call translation and agent voice pipeline.
    HybridCallAndAgent,
}

impl AuraHostMode {
    /// Canonical wire token.
    #[must_use]
    pub const fn wire(self) -> &'static str {
        match self {
            Self::AgentWork => "agent_work",
            Self::CallTranslation => "call_translation",
            Self::HybridCallAndAgent => "hybrid_call_and_agent",
        }
    }

    /// Parses a wire mode token, defaulting to [`Self::AgentWork`].
    #[must_use]
    pub fn from_wire(code: &str) -> Self {
        match code {
            "call_translation" => Self::CallTranslation,
            "hybrid_call_and_agent" => Self::HybridCallAndAgent,
            _ => Self::AgentWork,
        }
    }
}

/// Confirmed start/stop action for `aura.host.manage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuraRuntimeManageAction {
    /// Start `rfa-voice-host`.
    Start,
    /// Stop `rfa-voice-host`.
    Stop,
}

impl AuraRuntimeManageAction {
    /// Canonical wire action token.
    #[must_use]
    pub const fn wire(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
        }
    }
}

/// Local Aura voice runtime supervisor status (`aura.host.manage` `status`/`start`/`stop`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuraHostStatus {
    /// Reported process lifecycle state.
    pub state: AuraHostState,
    /// Wire protocol version (e.g. `"aura-voice-rpc/v1"`).
    pub protocol_version: String,
    /// Enforced baseline context window in tokens (`1_048_576`).
    pub baseline_context_tokens: u64,
    /// Whether the host reports ready for speech workloads.
    pub ready: bool,
    /// Local Unix socket path when reported.
    #[serde(default)]
    pub socket_path: Option<String>,
    /// Host process PID when running.
    #[serde(default)]
    pub pid: Option<u32>,
    /// Active realtime voice/translation sessions.
    #[serde(default)]
    pub active_sessions: u32,
    /// Loaded engine counts per speech role.
    #[serde(default)]
    pub live_engines: AuraLiveEngines,
    /// Structured readiness problems (non-empty forces unready presentation).
    #[serde(default)]
    pub problems: Vec<AuraModelProblem>,
    /// Explicit local-bus refusal or unsupported-method notice, if the last
    /// supervisor call could not complete.
    #[serde(default)]
    pub refusal: Option<String>,
}

impl AuraHostStatus {
    /// Fail-closed readiness check: true iff the host is running, `ready` is
    /// true, `baseline_context_tokens >= AURA_BASELINE_CONTEXT_TOKENS`, no
    /// problems are reported, and no refusal is present.
    #[must_use]
    pub fn effective_ready(&self) -> bool {
        self.state == AuraHostState::Running
            && self.ready
            && self.baseline_context_tokens >= AURA_BASELINE_CONTEXT_TOKENS
            && self.problems.is_empty()
            && self.refusal.is_none()
    }

    /// Effective state presented to the UI: any `Running` report that fails
    /// [`Self::effective_ready`] downgrades to [`AuraHostState::Unready`] so
    /// missing models or refusals never render a fake-green `Running` badge.
    #[must_use]
    pub fn display_state(&self) -> AuraHostState {
        if self.state == AuraHostState::Running && !self.effective_ready() {
            AuraHostState::Unready
        } else {
            self.state
        }
    }

    /// Context baseline token count to display on the runtime badge: when the
    /// host process is not running (`Absent`, `Stopped`, or `Starting`) and
    /// reports `0`, show the enforced `1,048,576` baseline target; when a
    /// running or unready host reports a non-zero or degraded count, preserve
    /// the exact reported count so degraded configurations remain visible.
    #[must_use]
    pub const fn display_baseline_context_tokens(&self) -> u64 {
        if matches!(
            self.state,
            AuraHostState::Absent | AuraHostState::Stopped | AuraHostState::Starting
        ) && self.baseline_context_tokens == 0
        {
            AURA_BASELINE_CONTEXT_TOKENS
        } else {
            self.baseline_context_tokens
        }
    }

    /// Builds a fail-closed unready status carrying a daemon refusal or
    /// unknown-method error.
    #[must_use]
    pub fn refused(message: impl Into<String>) -> Self {
        Self {
            state: AuraHostState::Unready,
            protocol_version: AURA_PROTOCOL_VERSION.to_owned(),
            baseline_context_tokens: AURA_BASELINE_CONTEXT_TOKENS,
            ready: false,
            socket_path: None,
            pid: None,
            active_sessions: 0,
            live_engines: AuraLiveEngines::default(),
            problems: Vec::new(),
            refusal: Some(message.into()),
        }
    }
}

/// Model verification report returned by `aura.host.manage` `{"action": "models", ...}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuraModelsReport {
    /// Whether all required models for `mode` are installed and ready.
    pub ready: bool,
    /// Checked workload mode.
    pub mode: AuraHostMode,
    /// Near-end language code checked, if any.
    #[serde(default)]
    pub near_lang: Option<String>,
    /// Far-end language code checked, if any.
    #[serde(default)]
    pub far_lang: Option<String>,
    /// Voice preset id checked, if any.
    #[serde(default)]
    pub voice_id: Option<String>,
    /// Missing or invalid model problems.
    #[serde(default)]
    pub problems: Vec<AuraModelProblem>,
    /// Explicit refusal reason if the model check was rejected.
    #[serde(default)]
    pub refusal: Option<String>,
}

impl AuraModelsReport {
    /// Fail-closed model readiness check.
    #[must_use]
    pub fn effective_ready(&self) -> bool {
        self.ready && self.problems.is_empty() && self.refusal.is_none()
    }
}
