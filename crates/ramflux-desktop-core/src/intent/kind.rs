// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Every intent kind.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ContactAction, SecretInput};
use crate::card_event::CardSlotOutcome;
use crate::ids::{
    AccountId, BackupJobId, CallId, ContextId, DeviceId, GrantId, MomentId, NodeId, ObjectId,
    ParticipantId, StandingApprovalId, SurfaceId, TaskId,
};
use crate::model::{
    AgentAccess, AgentChange, AgentCreateRequest, AgentJobAction, AgentJobKind, AgentPersona,
    AgentRuntimeAction, AuraHostMode, AuraRuntimeManageAction, CallTranslationMixPolicy, CardSeen,
    ConflictResolution, DeleteScope, PinSource, RequestAnswer, RequestPolicy,
};
use crate::surface_hash::SurfaceHash;

/// Direction of an own-device sync transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncDirection {
    /// Write a sync bundle for another device.
    Export,
}

/// Whether the app is in the foreground, for the app lock's timer. The
/// daemon starts the countdown only from these reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppLockPhase {
    /// The window was hidden (minimized, the app hidden, covered): the lock
    /// timer runs. A window that only lost the focus is not hidden.
    Background,
    /// The window is shown again: the timer stops (a timer that ran out
    /// locks at once).
    Foreground,
    /// The system is going to sleep (the device locks): the timer runs, as
    /// for [`AppLockPhase::Background`].
    DeviceLocked,
}

impl AppLockPhase {
    /// Whether the phase starts the countdown (`background`, `device_locked`).
    #[must_use]
    pub fn arms(self) -> bool {
        matches!(self, Self::Background | Self::DeviceLocked)
    }

    /// The word the daemon takes (`account.app_lock.lifecycle` `state`).
    #[must_use]
    pub fn wire(self) -> &'static str {
        match self {
            Self::Background => "background",
            Self::Foreground => "foreground",
            Self::DeviceLocked => "device_locked",
        }
    }
}

/// A host event a card node takes (`card.session.event`). Its value is a
/// user's text or choice: `Debug` never prints it.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CardInput {
    /// A typed value for a field (text, check, choice, slider, date).
    Input {
        /// The value, in the shape the card's component takes.
        value: serde_json::Value,
    },
    /// A tap on a Button.
    Activate,
    /// A tab selection by index.
    SelectTab {
        /// The tab's index.
        index: u64,
    },
    /// The host opened a modal of the card.
    ModalOpen,
    /// The host closed a modal of the card.
    ModalClose,
}

impl std::fmt::Debug for CardInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Input { .. } => f.debug_struct("Input").field("value", &"<redacted>").finish(),
            Self::Activate => f.write_str("Activate"),
            Self::SelectTab { index } => f.debug_struct("SelectTab").field("index", index).finish(),
            Self::ModalOpen => f.write_str("ModalOpen"),
            Self::ModalClose => f.write_str("ModalClose"),
        }
    }
}

/// Every intent kind.
///
/// Kinds that carry a [`SecretInput`] (unlock, restore,
/// backup export, full backup and restore verification and installation, passphrase
/// rotation, username claim, app lock code answer) are excluded from serde: serializing them is an
/// error and they cannot be deserialized.
#[derive(Debug, Serialize, Deserialize)]
pub enum IntentKind {
    // Conversation.
    /// Retry a send that expired before acceptance.
    RetryMessage {
        /// Failed message.
        moment_id: MomentId,
    },
    /// Ask PRX again to erase its copy of the conversation of a failed
    /// erase notice.
    RetryHistoryErase {
        /// The failed erase notice.
        moment_id: MomentId,
    },
    /// Send a text message.
    SendMessage {
        /// Target context.
        context_id: ContextId,
        /// Text.
        text: String,
    },
    /// Reply to a message.
    ReplyMessage {
        /// The message replied to.
        moment_id: MomentId,
        /// Text.
        text: String,
    },
    /// Replace the text of one of this account's messages.
    EditMessage {
        /// The edited message.
        moment_id: MomentId,
        /// New text.
        text: String,
    },
    /// Add or remove a reaction on a direct conversation message.
    ReactMessage {
        /// The message reacted to.
        moment_id: MomentId,
        /// The reaction token.
        token: String,
        /// Remove when true, add when false.
        remove: bool,
    },
    /// Delete a message, on this device only or for everyone (needs a
    /// confirmation). Either participant in a direct conversation may delete
    /// any message for everyone.
    DeleteMessage {
        /// The message.
        moment_id: MomentId,
        /// Where the message is erased.
        scope: DeleteScope,
    },
    /// Add a contact by username.
    AddContactByUsername {
        /// The name, without a leading `@`.
        name: String,
    },
    /// Look a username up in the directory, before adding it.
    ResolveUsername {
        /// The name, with or without a leading `@`.
        name: String,
    },
    /// Re-read this account's username status from the directory, to settle
    /// a claim that was still publishing. Read only.
    UsernameStatusRefresh {
        /// The operation of the claim still publishing, which the directory
        /// answers for; `None` reads the current state.
        operation_id: Option<String>,
    },
    /// Claim or change this account's username. The recovery phrase
    /// authorizes it and is never stored or serialized. Not serializable.
    #[serde(skip)]
    ClaimUsername {
        /// Account.
        account_id: AccountId,
        /// The name, with or without a leading `@`.
        name: String,
        /// The recovery phrase.
        secret: SecretInput,
    },
    /// Start a direct conversation with a contact: the first message
    /// creates it. The conversation id is chosen fresh by the caller (never
    /// derived from either identity), so a retry names the same one.
    StartConversation {
        /// The new conversation's id.
        context_id: ContextId,
        /// The contact.
        participant_id: ParticipantId,
        /// The first message.
        text: String,
    },
    /// Send a local file as an object.
    AttachObject {
        /// Target context.
        context_id: ContextId,
        /// Local path chosen by the user.
        path: String,
    },
    /// Send pictures and videos as one message (an album of 1 to 16), with
    /// a caption.
    AttachMedia {
        /// Target context.
        context_id: ContextId,
        /// Local paths chosen by the user, in order.
        paths: Vec<String>,
        /// The caption (may be empty).
        caption: String,
        /// Mentioned anchors (for MLS group captions).
        #[serde(default)]
        mentions: Vec<String>,
    },
    /// Send a pre-baked static WebP sticker directly without re-encoding.
    SendSticker {
        /// Target context (1:1 DM or MLS group).
        context_id: ContextId,
        /// Deterministic wire filename (`rf-sticker-<pack>-<id>.webp`).
        file_name: String,
        /// Main static RGBA WebP payload encoded as unpadded base64url.
        payload_base64: String,
        /// Inline static RGBA WebP thumbnail encoded as unpadded base64url.
        thumb_base64: String,
        /// Main image width in pixels.
        width: u32,
        /// Main image height in pixels.
        height: u32,
        /// Thumbnail width in pixels.
        thumb_width: u32,
        /// Thumbnail height in pixels.
        thumb_height: u32,
    },
    /// Send a recorded voice message.
    SendVoiceNote {
        /// Target context (1:1 human DM, agent DM, or `mls:<group_id>`).
        context_id: ContextId,
        /// Local path to the encoded `.m4a` or `.ogg` file.
        path: String,
        /// Canonical voice note MIME type (`"audio/mp4"` or `"audio/ogg"`).
        mime_type: String,
        /// Clip duration in milliseconds (`500..=86_400_000`).
        duration_ms: u64,
        /// Normalized amplitude bars (`1..=100` bars in `0..=100`, canonically 64).
        waveform: Vec<u8>,
        /// Optional text caption.
        #[serde(default)]
        caption: String,
        /// Optional replied-to moment id.
        #[serde(default)]
        reply_to: Option<MomentId>,
        /// Mentioned anchors (for MLS group posts).
        #[serde(default)]
        mentions: Vec<String>,
    },
    /// Mark an incoming voice message as played (`message.voice_played` / `group.voice_played`).
    MarkVoiceNotePlayed {
        /// Context holding the voice message.
        context: ContextId,
        /// Moment id (or wire message/post id) of the voice message.
        message_id: MomentId,
    },
    /// Run on-device speech-to-text transcription on a voice message (`conversation.transcribe_voice`).
    TranscribeVoice {
        /// Conversation or MLS group context (`<dm_id>`, `notepad:<anchor>`, or `mls:<group_id>`).
        context_id: ContextId,
        /// Timeline moment of the voice message.
        moment_id: MomentId,
        /// Optional resolved wire `message_id` or MLS `post_id`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id_or_post_id: Option<String>,
        /// Active UI locale tag (BCP 47, e.g. `"en"`, `"zh-CN"`).
        #[serde(default)]
        ui_locale: String,
        /// Re-run inference even when a cached transcript or `no_speech` result exists.
        #[serde(default)]
        force: bool,
    },
    /// Toggle local collapse/expand state of a `Ready` voice message transcript.
    ToggleVoiceTranscript {
        /// Conversation or MLS group context.
        context_id: ContextId,
        /// Timeline moment of the voice message.
        moment_id: MomentId,
    },
    /// Pin a context to the stack.
    PinContext {
        /// Context.
        context_id: ContextId,
    },
    /// Unpin a context.
    UnpinContext {
        /// Context.
        context_id: ContextId,
    },
    /// Mute or unmute a context.
    MuteContext {
        /// Context.
        context_id: ContextId,
        /// New state.
        muted: bool,
    },
    /// Archive or unarchive a context.
    ArchiveContext {
        /// Context.
        context_id: ContextId,
        /// New archived state.
        archived: bool,
    },
    /// Hide or unhide a context without deleting its message history.
    HideContext {
        /// Context.
        context_id: ContextId,
        /// New hidden state.
        hidden: bool,
    },
    /// Permanently erase all messages and downloaded media of a context on this device.
    PurgeContext {
        /// Context.
        context_id: ContextId,
    },
    /// Look up and materialize the account's deterministic personal Notepad (`conversation.notepad.get`).
    OpenNotepad,
    /// Save an existing 1:1 DM, Agent DM, or MLS group message/card into the personal Notepad (`conversation.save_to_notepad`).
    SaveToNotepad {
        /// Source moment to save.
        moment_id: MomentId,
    },
    /// Set or clear the disappearing-message timer.
    SetDisappearing {
        /// Context.
        context_id: ContextId,
        /// Timer in seconds; `None` turns it off.
        seconds: Option<u32>,
    },
    /// Ask an AI participant of the conversation to do something
    /// (`task.start`).
    StartTask {
        /// Conversation.
        context_id: ContextId,
        /// The participant asked to do it; an agent member of the conversation.
        assignee: ParticipantId,
        /// What to do, in one sentence.
        text: String,
    },
    /// Confirm a task the assignee proposed: the requester starts it.
    /// Human only.
    AcceptTaskProposal {
        /// The proposed task.
        task_id: TaskId,
    },
    /// Cancel a task, or decline a proposal. Only its requester may.
    CancelTask {
        /// Task.
        task_id: TaskId,
    },
    /// Ask the agent host to stop an actively running turn in a conversation.
    StopAgentTurn {
        /// Conversation where the agent is replying.
        context_id: ContextId,
        /// The agent's account id.
        agent_account_id: String,
        /// Optional turn id, if known.
        turn_id: Option<String>,
    },
    /// Send again the decision on a task step that could not be delivered
    /// to the assignee: the same signed decision, unchanged. Only its
    /// requester may.
    RetryTaskDecision {
        /// Task.
        task_id: TaskId,
    },

    // Calls.
    /// Place a voice or video call to the other participant of a direct
    /// conversation. Human only.
    StartCall {
        /// The direct conversation.
        context_id: ContextId,
        /// Request 1:1 video negotiation (local camera still awaits explicit activation once active).
        #[serde(default)]
        video: bool,
    },
    /// Answer a call ringing on this device. Human only.
    AnswerCall {
        /// The call.
        call_id: CallId,
        /// Explicitly opt in to local video when answering a video call.
        #[serde(default)]
        video: bool,
    },
    /// Decline a call ringing on this device. Human only.
    RejectCall {
        /// The call.
        call_id: CallId,
    },
    /// Hang up a call (or cancel one still ringing). Human only.
    HangUpCall {
        /// The call.
        call_id: CallId,
    },
    /// Explicitly turn the local camera on or off during an active call. Human only.
    SetCallVideo {
        /// The call.
        call_id: CallId,
        /// Target local camera state.
        enabled: bool,
    },
    /// Enable or disable bidirectional live translation on an active 1:1 call
    /// (`call.media.set_translation`). Human only.
    SetCallTranslation {
        /// The call.
        call_id: CallId,
        /// Desired live translation state.
        enabled: bool,
        /// Near-end language code (e.g. `"zh"`), when enabling.
        #[serde(default)]
        near_lang: Option<String>,
        /// Far-end language code (e.g. `"en"`), when enabling.
        #[serde(default)]
        far_lang: Option<String>,
        /// Near-end audio mix policy, when enabling.
        #[serde(default)]
        near_mix_policy: Option<CallTranslationMixPolicy>,
        /// Far-end audio mix policy, when enabling.
        #[serde(default)]
        far_mix_policy: Option<CallTranslationMixPolicy>,
        /// Optional synthesis voice preset identifier, when enabling.
        #[serde(default)]
        voice_id: Option<String>,
        /// Optional peer voice cloning opt-in, when enabling.
        #[serde(default)]
        peer_voice_cloning: Option<bool>,
    },
    /// Set whether voice and video calls always route through the node's relay
    /// server (`call.settings.set`). Human only.
    SetCallAlwaysRelay {
        /// `true` to force relay-only ICE candidates for future calls.
        always_relay: bool,
    },

    // Moments.
    /// Invoke an action of an agent surface.
    SurfaceAction {
        /// Moment holding the surface.
        moment_id: MomentId,
        /// Surface.
        surface_id: SurfaceId,
        /// Action id.
        action_id: String,
        /// Form values collected by the surface.
        #[serde(default)]
        values: Value,
        /// The surface version the action was shown on. Policy refuses the
        /// intent when the surface changed since.
        surface_hash: SurfaceHash,
        /// The version number the action was shown on (with the hash).
        #[serde(default)]
        version: u64,
    },
    /// Ask the author of an out-of-sync surface for its current state.
    RequestSurfaceUpdate {
        /// Moment holding the surface.
        moment_id: MomentId,
        /// Surface.
        surface_id: SurfaceId,
    },
    /// Open the card runtime's session for a card on screen.
    CardOpen {
        /// Moment holding the surface.
        moment_id: MomentId,
        /// Surface (the daemon's `surface_ref`).
        surface_id: SurfaceId,
        /// The app locale (BCP 47).
        locale: String,
        /// The app is in its dark theme.
        dark: bool,
    },
    /// Present an open card in another locale or theme.
    CardPresent {
        /// Moment holding the surface.
        moment_id: MomentId,
        /// Surface.
        surface_id: SurfaceId,
        /// The app locale (BCP 47).
        locale: String,
        /// The app is in its dark theme.
        dark: bool,
    },
    /// A host event on one node of an open card.
    CardInteract {
        /// Moment holding the surface.
        moment_id: MomentId,
        /// Surface.
        surface_id: SurfaceId,
        /// Key of the node the event addresses.
        key: String,
        /// The event.
        event: CardInput,
        /// What the user saw of the node when the event was taken.
        seen: CardSeen,
    },
    /// The host's answer to a slot of a card (link sheet or approval).
    CardSlotAnswer {
        /// Moment holding the surface.
        moment_id: MomentId,
        /// Surface.
        surface_id: SurfaceId,
        /// Slot id, as the card asked for it.
        slot_id: String,
        /// The answer.
        outcome: CardSlotOutcome,
        /// The tree state the user saw when answering.
        seen: CardSeen,
    },
    /// Send the submit a button press asked for.
    CardSubmit {
        /// Moment holding the surface.
        moment_id: MomentId,
        /// Surface.
        surface_id: SurfaceId,
    },
    /// Read a card again: its tree no longer follows the runtime's session.
    CardRefresh {
        /// Moment holding the surface.
        moment_id: MomentId,
        /// Surface.
        surface_id: SurfaceId,
    },
    /// Suspend one card's session (the pool asked for it).
    CardSuspend {
        /// Moment holding the surface.
        moment_id: MomentId,
        /// Surface.
        surface_id: SurfaceId,
    },
    /// Release one card's session (the pool asked for it).
    CardDispose {
        /// Moment holding the surface.
        moment_id: MomentId,
        /// Surface.
        surface_id: SurfaceId,
    },
    /// Read the bytes an image slot of the held tree selects, through the
    /// object API. The slot is named; its object and digest come from the
    /// held tree, never from the caller.
    CardLoadImage {
        /// Moment holding the surface.
        moment_id: MomentId,
        /// Surface.
        surface_id: SurfaceId,
        /// The image slot of the held tree.
        slot_id: String,
    },
    /// Finish an approval verdict: `grant.approve` or `grant.deny`, then
    /// `task.resolve` with the body core built for it (only the card's
    /// approval slot raises this).
    CardApprove {
        /// Moment holding the surface.
        moment_id: MomentId,
        /// Surface.
        surface_id: SurfaceId,
    },
    /// Suspend every resumed card (the window is hidden).
    CardSuspendAll,
    /// Resume the most recently used cards (the window is shown again).
    CardResumeAll,
    /// Keep sessions only for the cards in `surface_ids` (the loaded window).
    CardRetainVisible {
        /// The surfaces still on screen.
        surface_ids: std::collections::BTreeSet<SurfaceId>,
    },
    /// Approve a pending grant.
    Approve {
        /// Grant.
        grant_id: GrantId,
    },
    /// Deny a pending grant.
    Deny {
        /// Grant.
        grant_id: GrantId,
    },
    /// Reveal masked content (needs a confirmation; audited).
    Reveal {
        /// PrivacyReveal moment.
        moment_id: MomentId,
    },
    /// Resolve a CAS conflict.
    ResolveConflict {
        /// Conflict moment.
        moment_id: MomentId,
        /// Chosen resolution.
        resolution: ConflictResolution,
    },
    /// Accept a contact request.
    AcceptContact {
        /// ContactRequest moment.
        moment_id: MomentId,
    },
    /// Reject a contact request.
    RejectContact {
        /// ContactRequest moment.
        moment_id: MomentId,
    },
    /// Accept a contact's changed identity. Human only, and only from the
    /// identity change sheet: `new_anchor` is the anchor the sheet showed.
    AcceptIdentityChange {
        /// Participant.
        participant_id: ParticipantId,
        /// The new anchor of the change the user reviewed.
        new_anchor: String,
    },
    /// Read a contact's identity state (`contact.verification.status`).
    /// Read only.
    ReadIdentityState {
        /// Participant.
        participant_id: ParticipantId,
    },
    /// Read a direct conversation's security (`conversation.security`).
    /// Read only.
    ReadConversationSecurity {
        /// The direct conversation.
        context_id: ContextId,
    },
    /// Continue the offered context on this device. Human only.
    AcceptHandoff {
        /// Handoff moment.
        moment_id: MomentId,
    },
    /// Decline a handoff offer. Human only.
    DeclineHandoff {
        /// Handoff moment.
        moment_id: MomentId,
    },

    // Contacts.
    /// Add a contact by the id they shared out of band. Human only.
    AddContact {
        /// The contact's id (their principal id on the daemon).
        participant_id: ParticipantId,
    },
    /// Add a contact from the contact card they shared (pasted text or
    /// link, or a card file's contents). Human only.
    AddContactCard {
        /// The card, as shared.
        card: String,
        /// The provisional root (from a name lookup) the user confirmed
        /// the card's root replaces, after comparing both; `None` for a
        /// plain add.
        #[serde(default)]
        replace_provisional_root: Option<String>,
    },
    /// Export this account's own contact card to share it.
    ExportContactCard,
    /// Answer an incoming contact request. Human only.
    AnswerContactRequest {
        /// The daemon's request id.
        request_id: String,
        /// The answer.
        answer: RequestAnswer,
    },
    /// Set how contact requests are answered. Human only.
    SetContactRequestPolicy {
        /// The setting.
        policy: RequestPolicy,
    },
    /// Set who may send unsolicited messages to this account (`account.reach.set`). Human only.
    SetAccountReach {
        /// Target reach mode.
        mode: crate::AccountReachMode,
    },
    /// Start or continue an unsolicited open-account conversation by `@username`. Human only.
    StartOpenConversation {
        /// Target `@username` (with or without leading `@`).
        name: String,
        /// Message text.
        text: String,
    },
    /// Reply to an incoming contact request or open-message thread without accepting. Human only.
    ReplyContactRequest {
        /// Request ID or open conversation ID.
        request_id: String,
        /// Reply message text.
        text: String,
    },
    /// Forget the daemon's entries of closed contact requests, so that it
    /// can take new ones again. Human only; needs the confirmation.
    ClearRequestFloors,
    /// Act on the contact link with a participant.
    Contact {
        /// Participant.
        participant_id: ParticipantId,
        /// Action.
        action: ContactAction,
    },

    // Objects.
    /// Pull (download) an inbound object.
    PullObject {
        /// Object.
        object_id: ObjectId,
    },
    /// Save a downloaded object to a local path.
    SaveObject {
        /// Object.
        object_id: ObjectId,
        /// Local path chosen by the user.
        path: String,
    },
    /// Retry a failed transfer.
    RetryTransfer {
        /// Object.
        object_id: ObjectId,
    },
    /// Cancel a transfer on its way. Once a send has started uploading, a
    /// cancel deletes the message for everyone (confirmed first).
    CancelTransfer {
        /// Object.
        object_id: ObjectId,
    },
    /// Remove a send whose delete for everyone did not finish from this
    /// device only (confirmed first): anyone who already received it keeps
    /// it.
    RemoveTransferLocally {
        /// Object.
        object_id: ObjectId,
    },
    /// Pause a transfer on its way.
    PauseTransfer {
        /// Object.
        object_id: ObjectId,
    },
    /// Resume a paused transfer.
    ResumeTransfer {
        /// Object.
        object_id: ObjectId,
    },
    /// Hand a downloaded file to the system's own application (confirmed
    /// first).
    OpenObject {
        /// Object.
        object_id: ObjectId,
    },

    // Approvals.
    /// Revoke an approved, unused grant (needs a confirmation).
    RevokeGrant {
        /// Grant.
        grant_id: GrantId,
    },
    /// Revoke a standing approval (needs a confirmation).
    RevokeStandingApproval {
        /// Standing approval.
        approval_id: StandingApprovalId,
    },

    // Entry: accounts and nodes.
    /// Unlock an account. Not serializable.
    #[serde(skip)]
    Unlock {
        /// Account.
        account_id: AccountId,
        /// One-shot secret.
        secret: SecretInput,
    },
    /// Discover a node from a URL; the source answers with an unconfirmed node.
    AddNode {
        /// Node URL or id.
        url: String,
    },
    /// Confirm and pin a discovered node. Audited like an approval; a
    /// trust-on-first-use pin needs a confirmation. Human only.
    ConfirmNode {
        /// Discovered node.
        node_id: NodeId,
        /// Pin source the user is accepting; must match the discovery, or
        /// be `Operator` with `operator_key`.
        pin_source: PinSource,
        /// The key the node's operator gave the user (`Operator` pins only):
        /// it must equal the discovered key.
        #[serde(default)]
        operator_key: Option<String>,
    },

    // Settings.
    /// Lock an account.
    LockAccount {
        /// Account.
        account_id: AccountId,
    },
    /// Rotate an account passphrase. Not serializable.
    #[serde(skip)]
    RotatePassphrase {
        /// Account.
        account_id: AccountId,
        /// Current passphrase.
        current: SecretInput,
        /// New passphrase.
        next: SecretInput,
    },
    /// Write a full backup of an account (everything it holds, every file)
    /// to a local path. Not serializable.
    #[serde(skip)]
    CreateBackup {
        /// Account.
        account_id: AccountId,
        /// Local path chosen by the user.
        path: String,
        /// Passphrase the backup is encrypted with.
        secret: SecretInput,
        /// Record files that cannot be fetched as unavailable instead of
        /// failing. `false` unless the user explicitly confirmed it after a
        /// backup failed on them.
        allow_missing_attachments: bool,
    },
    /// Read and verify a whole backup file into staging, without
    /// installing anything yet. Not serializable.
    #[serde(skip)]
    VerifyRestore {
        /// Backup file chosen by the user.
        path: String,
        /// Backup passphrase.
        secret: SecretInput,
    },
    /// Install a verified backup the user reviewed: added as a new account,
    /// or merged into the account already here (the newer item wins). A new
    /// installation also carries the six-digit local code chosen for it
    /// (independent of the archive passphrase); a merge carries none (an
    /// empty `code`). Not serializable.
    #[serde(skip)]
    InstallRestore {
        /// The verified restore job.
        job_id: BackupJobId,
        /// The new six-digit local code of a fresh installation; empty for
        /// a merge into an account already here.
        code: SecretInput,
    },
    /// Cancel a running backup, or a restore before it installs (its
    /// staged copy is discarded).
    CancelBackupJob {
        /// Job.
        job_id: BackupJobId,
    },
    /// Begin creating an account with a recovery phrase (born-v3). Only
    /// when the daemon offers it ([`crate::Capabilities::born_v3_creation`]).
    BeginCeremony {
        /// The name of the new account. A person's account only: an AI
        /// identity needs a custodian the desktop does not offer yet.
        label: String,
    },
    /// Ask for the recovery phrase, once. The source hands it to the
    /// screen through [`crate::Source::take_recovery_phrase`].
    ShowRecoveryPhrase,
    /// The screen erased the phrase: ask which words to type back. Sent
    /// only after the erasure.
    HideRecoveryPhrase,
    /// Type three words back and set the account passphrase; the one
    /// attempt, sent once as `{words, passphrase}`. Not serializable.
    #[serde(skip)]
    ConfirmCeremony {
        /// The three words, resolved to list words, in the order asked.
        words: Vec<SecretInput>,
        /// The passphrase that unlocks the account on this device.
        passphrase: SecretInput,
    },
    /// Cancel the running ceremony; the daemon erases the phrase.
    CancelCeremony,
    /// Create a named agent. The daemon asks the account's phone to
    /// approve it; the desktop then polls the request. Human only, on an
    /// unlocked, connected person's account.
    AgentCreate {
        /// The owner's account (unlocked, connected, the person's own).
        owner_id: AccountId,
        /// The persona, the runtime choice and the access.
        request: AgentCreateRequest,
    },
    /// Read the custody status of a creation request this desktop started
    /// (after a restart it is read again from its stored id).
    AgentOperationRefresh {
        /// The request id the daemon gave.
        request_id: String,
    },
    /// Change the persona of an agent (name, avatar preset, responsibility).
    AgentPersonaEdit {
        /// The agent's anchor.
        agent: String,
        /// The new persona.
        persona: AgentPersona,
    },
    /// Change who may reach an agent. Sent with the record's base; a stale
    /// base is refused and the record is read again.
    AgentAccessSet {
        /// The agent's anchor.
        agent: String,
        /// The new access.
        access: AgentAccess,
    },
    /// Delete an agent in state U (the record is retired, not erased).
    AgentDelete {
        /// The agent's anchor.
        agent: String,
    },
    /// Pause, resume or remove one PRX job of an agent.
    AgentJob {
        /// The account that owns the agent and answers: the account the
        /// panel is showing. Refused when it is not the active account or
        /// not the owner of the agent.
        owner_id: AccountId,
        /// The agent's anchor.
        agent: String,
        /// The job's kind.
        kind: AgentJobKind,
        /// The job's id.
        id: String,
        /// What to do.
        action: AgentJobAction,
    },
    /// Read the PRX jobs of an agent (the jobs panel opens, and again after
    /// a job action). Read only; the answer replaces the agent's job list.
    AgentJobsRefresh {
        /// The agent's anchor.
        agent: String,
    },
    /// Approve or deny an agent's approval in a conversation.
    AgentApprovalDecide {
        /// The account that owns the agent and answers: the account the
        /// panel is showing. Refused when it is not the owner of the agent
        /// the approval names.
        owner_id: AccountId,
        /// The approval id.
        approval_id: String,
        /// Approve (true) or deny (false).
        approved: bool,
    },
    /// Run a PRX runtime action on this computer, in process (not on the
    /// bus). The provider key of an install is one-shot and never
    /// serializes.
    AgentRuntime {
        /// The action.
        action: AgentRuntimeAction,
        /// The provider the runtime uses (install only).
        provider: String,
        /// The model the runtime uses (install only).
        model: String,
        /// The provider key (install only).
        #[serde(skip)]
        key: Option<SecretInput>,
        /// The number of this submission (see `AgentHostStatus::nonce`).
        #[serde(default)]
        nonce: u64,
        /// The `prx` file the owner confirmed (an install): the runtime
        /// resolves it again and refuses when the result differs. Set where
        /// the confirmation is taken, never by the panel.
        #[serde(default)]
        confirmed_path: Option<String>,
    },
    /// Read the PRX catalog of models, tools and reserved names
    /// (`agent.catalog`). Read only.
    AgentCatalogRefresh,
    /// Read the pending PRX agent approvals (`agent.approval.list`). Read only.
    AgentApprovalsRefresh,
    /// Read one agent's record (`agent.get`): its configuration with the
    /// revision a change must be sent with. Read only.
    AgentRead {
        /// The agent's anchor.
        agent: String,
    },
    /// Change an agent's configuration (`agent.update`). The revision is the
    /// one the screen was rendered from; the daemon refuses a change made
    /// on an older one. `confirm_high_risk` is set only on the resend that
    /// follows the owner's answer to `confirmation_required`.
    AgentUpdate {
        /// The account that owns the agent: the active account.
        owner_id: AccountId,
        /// The agent's anchor.
        agent: String,
        /// The revision the screen was rendered from.
        revision: Option<String>,
        /// What changes.
        change: AgentChange,
        /// The owner confirmed a high-risk change.
        confirm_high_risk: bool,
    },
    /// Pause (`enabled` false) or resume (`enabled` true) an agent.
    AgentSwitch {
        /// The account that owns the agent: the active account.
        owner_id: AccountId,
        /// The agent's anchor.
        agent: String,
        /// The revision the screen was rendered from.
        revision: Option<String>,
        /// Resume (true) or pause (false).
        enabled: bool,
    },
    /// Read the changes to the account's agents since the roster's journal
    /// cursor (`agent.watch`). Read only.
    AgentWatchRefresh,
    /// Read the local Aura voice runtime status (`aura.host.manage` `status`). Read only.
    AuraRuntimeStatus,
    /// Start or stop the local Aura voice runtime (`aura.host.manage` `start` / `stop` with `confirmed: true`). Human only.
    AuraRuntimeManage {
        /// Action to perform (`start` or `stop`).
        action: AuraRuntimeManageAction,
    },
    /// Check required models on the local Aura voice runtime (`aura.host.manage` `models`). Read only.
    AuraRuntimeCheckModels {
        /// Workload mode (`agent_work`, `call_translation`, or `hybrid_call_and_agent`).
        mode: AuraHostMode,
        /// Optional near-end language code.
        #[serde(default)]
        near_lang: Option<String>,
        /// Optional far-end language code.
        #[serde(default)]
        far_lang: Option<String>,
        /// Optional voice preset identifier.
        #[serde(default)]
        voice_id: Option<String>,
    },
    /// Remove an account's local data from this device (from Settings or from
    /// an exhausted lock page). The client supplies the confirmation (the
    /// account id) itself.
    RemoveLocalAccount {
        /// The account to remove locally.
        account: AccountId,
    },
    /// Unlink this secondary device from the account on the home node and
    /// erase its local data (`device.unlink_self`).
    UnlinkSelfDevice {
        /// The account on this device.
        account: AccountId,
        /// Fall back to erasing local data when the home node is unreachable.
        #[serde(default)]
        allow_offline_force_local: bool,
    },
    /// Begin recovering an account that lives on this device, from its 24
    /// words. Only the user starts it, from the account itself; nothing a
    /// network event carries may. The daemon answers with the account's
    /// public fingerprint.
    BeginRecovery {
        /// The account to recover.
        account_id: AccountId,
    },
    /// Send the words and the account passphrase, once, after the user
    /// confirmed the fingerprint. Not serializable.
    #[serde(skip)]
    ConfirmRecovery {
        /// The fingerprint the user confirmed (the policy checks it is the
        /// one the daemon named).
        anchor: String,
        /// The 24 words, as list words joined by single spaces.
        phrase: SecretInput,
        /// The passphrase of the account on this device.
        passphrase: SecretInput,
    },
    /// Cancel the running recovery.
    CancelRecovery,
    /// Revoke one of the account's devices (needs a confirmation).
    RevokeDevice {
        /// Device.
        device_id: DeviceId,
    },
    /// Give one of the account's devices a private name.
    RenameDevice {
        /// Device.
        device_id: DeviceId,
        /// The new name.
        label: String,
    },
    /// Export or import own-device sync data.
    SyncDevices {
        /// Direction.
        direction: SyncDirection,
        /// Local path chosen by the user.
        path: String,
    },
    /// Probe a node's gateway and relay.
    ProbeNode {
        /// Node.
        node_id: NodeId,
    },
    /// Remove a node profile; refused while an account is bound to it.
    RemoveNode {
        /// Node.
        node_id: NodeId,
    },
    /// Make a node the default for new accounts.
    SetDefaultNode {
        /// Node.
        node_id: NodeId,
    },
    /// Enable or disable a node for new accounts.
    SetNodeEnabled {
        /// Node.
        node_id: NodeId,
        /// New state.
        enabled: bool,
    },
    /// Export a redacted diagnostics bundle.
    ExportDiagnostics {
        /// Local path chosen by the user.
        path: String,
    },
    /// Answer the account code the daemon asked for an app lock change. An
    /// empty secret dismisses the sheet. Human only.
    #[serde(skip)]
    AnswerAppLockCode {
        /// Account.
        account_id: AccountId,
        /// The account code (empty to dismiss).
        secret: SecretInput,
    },
    /// Turn an account's app lock on or off, and set its timeout. Human only.
    ConfigureAppLock {
        /// Account (must be open).
        account_id: AccountId,
        /// Whether the lock is on.
        enabled: bool,
        /// Background time before the lock, in milliseconds (0 is immediately).
        timeout_ms: u64,
    },
    /// Lock the app now, behind the account's app lock (which must be on).
    /// Human only.
    LockAppNow {
        /// Account (must be open, its app lock on).
        account_id: AccountId,
    },
    /// Report that the window went to the background or came to the front.
    AppLockLifecycle {
        /// Account.
        account_id: AccountId,
        /// New phase of the window.
        phase: AppLockPhase,
    },
    /// List a page of MLS groups. Read only.
    MlsGroupList {
        /// The cursor of the page; `None` for the first.
        cursor: Option<String>,
    },
    /// Read one MLS group. Read only.
    MlsGroupInfo {
        /// The group.
        group_id: String,
    },
    /// Read a page of members. Read only.
    MlsGroupMembers {
        /// The group.
        group_id: String,
        /// The cursor of the page; `None` for the first.
        cursor: Option<String>,
    },
    /// Read a page of history. Read only.
    MlsGroupHistory {
        /// The group.
        group_id: String,
        /// Which page.
        direction: crate::model::mls_group::HistoryDirection,
    },
    /// Fetch from the group host now (at most once every 5 s per group).
    MlsGroupRefresh {
        /// The group.
        group_id: String,
    },
    /// Move the read position of a group forward.
    MlsGroupMarkRead {
        /// The group.
        group_id: String,
        /// The newest position seen.
        log_seq: u64,
    },
    /// Create an MLS group. Human only.
    MlsGroupCreate {
        /// The name (trimmed, 1 to 64 characters).
        name: String,
        /// Optional group description (`0..=512` characters, `\n` allowed).
        #[serde(default)]
        description: String,
        /// Whether new members need approval.
        approval: bool,
    },
    /// Create an invite. Human only.
    MlsInviteCreate {
        /// The group.
        group_id: String,
        /// Most uses.
        max_uses: u32,
        /// Seconds the invite is valid.
        ttl_s: u64,
    },
    /// List the invites this account created. Human only.
    MlsInviteList {
        /// The group.
        group_id: String,
    },
    /// Revoke an invite. Human only.
    MlsInviteRevoke {
        /// The group.
        group_id: String,
        /// The invite.
        invite_id: String,
    },
    /// Join a group with a link. Human only; one call per explicit tap.
    MlsGroupJoin {
        /// The link, as checked locally (it never prints).
        link: crate::model::mls_group::InviteLink,
        /// The attempt: the store's last attempt plus one.
        attempt: u64,
    },
    /// Read the join requests the SDK holds. Read only.
    MlsJoinPending,
    /// Send a text post. Human only. `retry_of` names the `NotSent` bubble a
    /// Retry tap replaces.
    MlsGroupSend {
        /// The group.
        group_id: String,
        /// The text.
        text: String,
        /// The post replied to.
        reply_to: Option<String>,
        /// Mentioned anchors.
        mentions: Vec<String>,
        /// The client id of this submit.
        local_id: String,
        /// The bubble this send replaces.
        retry_of: Option<String>,
    },
    /// Delete an own post for everyone. Human only.
    MlsGroupDelete {
        /// The group.
        group_id: String,
        /// The post.
        post_id: String,
    },
    /// Leave an MLS group. Human only.
    MlsGroupLeave {
        /// The group.
        group_id: String,
    },
    /// Read a page of join requests. Human only; owner or admin of a group
    /// that needs approval.
    MlsRequestsList {
        /// The group.
        group_id: String,
        /// The cursor of the page; `None` for the first.
        cursor: Option<String>,
    },
    /// Approve a join request. Human only; one admin commit per group.
    MlsRequestApprove {
        /// The group.
        group_id: String,
        /// The request.
        request_id: crate::model::mls_group::OpaqueId,
    },
    /// Decline a join request. Human only; nothing is committed.
    MlsRequestDecline {
        /// The group.
        group_id: String,
        /// The request.
        request_id: crate::model::mls_group::OpaqueId,
    },
    /// Change a member's role. Human only; owner only.
    MlsRoleSet {
        /// The group.
        group_id: String,
        /// The member.
        anchor: crate::model::mls_group::OpaqueId,
        /// Admin when true, regular member when false.
        admin: bool,
    },
    /// Remove a member. Human only.
    MlsMemberRemove {
        /// The group.
        group_id: String,
        /// The member.
        anchor: crate::model::mls_group::OpaqueId,
    },
    /// Ban a member. Human only.
    MlsMemberBan {
        /// The group.
        group_id: String,
        /// The member.
        anchor: crate::model::mls_group::OpaqueId,
    },
    /// Change one group setting. Human only.
    MlsSettingsSet {
        /// The group.
        group_id: String,
        /// The one field to change.
        field: crate::model::mls_group::SettingsField,
    },
    /// Set this device's notification mode for a group. Human only.
    MlsPushSet {
        /// The group.
        group_id: String,
        /// The mode.
        push: crate::model::mls_group::PushSetting,
    },
    /// Skip the catch-up of a group. Human only; only the skip dialog's
    /// confirm button makes it.
    MlsCatchUpSkip {
        /// The group.
        group_id: String,
    },
    /// Undo the head commit. Human only.
    MlsVoid {
        /// The group.
        group_id: String,
        /// The position of the commit.
        log_seq: u64,
    },
    /// Cancel a pending join request (`group.join.cancel`). Human only.
    MlsJoinCancel {
        /// The request id to cancel.
        request_id: crate::model::mls_group::OpaqueId,
    },
    /// Unban a banned member (`group.member.unban`). Human only; admin/owner.
    MlsMemberUnban {
        /// The group.
        group_id: String,
        /// The banned member's anchor.
        anchor: crate::model::mls_group::OpaqueId,
    },
    /// Transfer group ownership (`group.owner.transfer`). Human only; owner only.
    MlsOwnerTransfer {
        /// The group.
        group_id: String,
        /// The new owner's anchor.
        anchor: crate::model::mls_group::OpaqueId,
    },
    /// Dissolve the group (`group.dissolve`). Human only; owner only.
    MlsDissolve {
        /// The group.
        group_id: String,
    },
    /// Read a group's avatar path (`group.avatar.get`). Read only.
    MlsAvatarGet {
        /// The group.
        group_id: String,
    },
    /// Set a group's avatar from a prepared local PNG (`group.avatar.set`). Human only; admin/owner.
    MlsAvatarSet {
        /// The group.
        group_id: String,
        /// Local path to a prepared PNG file.
        path: String,
    },
    /// Clear a group's avatar (`group.avatar.clear`). Human only; admin/owner.
    MlsAvatarClear {
        /// The group.
        group_id: String,
    },
    /// List banned members (`group.bans.list`). Human only; admin/owner.
    MlsBansList {
        /// The group.
        group_id: String,
        /// Pagination cursor; `None` for the first page.
        cursor: Option<String>,
    },
    /// Edit an own sent group post (`group.message.edit`). Human only.
    MlsMessageEdit {
        /// The group.
        group_id: String,
        /// The post id.
        post_id: String,
        /// The replacement text.
        text: String,
        /// Expected current revision for optimistic concurrency.
        expected_revision: u32,
    },
    /// Add or remove a reaction on a group post (`group.message.react`). Human only.
    MlsMessageReact {
        /// The group.
        group_id: String,
        /// The post id.
        post_id: String,
        /// The reaction token (emoji).
        token: String,
        /// Remove the reaction when true; add when false.
        remove: bool,
    },
    /// Join a hosted agent to a group via an invite link (`agent.group.join`). Human only.
    AgentGroupJoin {
        /// The hosted agent's anchor/id.
        agent_id: String,
        /// The invite link (secret, never printed).
        invite: crate::model::mls_group::InviteLink,
    },
    /// Remove a hosted agent from a group (`agent.group.leave`). Human only.
    AgentGroupLeave {
        /// The hosted agent's anchor/id.
        agent_id: String,
        /// The group id.
        group_id: String,
    },
    /// Read this account's own avatar (`profile.avatar.get`). Read only.
    LoadOwnAvatar,
    /// Set this account's own avatar from a local image file (`profile.avatar.set`). Human only.
    SetOwnAvatar {
        /// Local image file path to center-crop, resize, and upload.
        source_path: String,
    },
    /// Remove this account's own avatar (`profile.avatar.remove`). Human only.
    RemoveOwnAvatar,
    /// Read a contact's avatar (`contact.avatar.get`). Read only.
    LoadContactAvatar {
        /// The contact's account anchor / participant id.
        contact: ParticipantId,
    },
}
