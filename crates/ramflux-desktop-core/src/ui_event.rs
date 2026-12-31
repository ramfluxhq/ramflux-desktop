// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! UI events: what happened in the interface, with a bubbling scope path.
//!
//! The path runs from the root to the emitting element:
//! `[Workspace, Context, Moment, Surface, Block]` (or a `Panel` level for
//! pages, docks and overlays). A child emits an event with
//! its own scope; each parent prepends its scope with [`UiEvent::within`]
//! before passing it up. Business events bubble to the workspace root, which
//! turns them into intents (rules B1 to B5).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids::{
    AccountId, BlockId, CallId, ContextId, DeviceId, GrantId, MomentId, NodeId, ObjectId,
    ParticipantId, StandingApprovalId, SurfaceId,
};
use crate::intent::{ContactAction, SyncDirection};
use crate::model::{ConflictResolution, RequestAnswer};
use crate::surface_hash::SurfaceHash;

/// One level of the UI nesting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scope {
    /// The root (the workspace root receives every page's events).
    Workspace,
    /// A page, dock or overlay below the root, named by a stable key
    /// (`entry`, `settings.nodes`, `dock.members`, `palette`).
    Panel(String),
    /// A context field.
    Context(ContextId),
    /// A moment.
    Moment(MomentId),
    /// An agent surface.
    Surface(SurfaceId),
    /// A block.
    Block(BlockId),
}

/// A transfer action on an object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ObjectAction {
    /// Download an inbound object.
    Pull,
    /// Save a downloaded object to a local path.
    Save {
        /// Local path.
        path: String,
    },
    /// Retry a failed transfer.
    Retry,
    /// Cancel a transfer on its way.
    Cancel,
    /// Pause a transfer on its way.
    Pause,
    /// Resume a paused transfer.
    Resume,
    /// Hand a downloaded file to the system's own application (a video to
    /// the system player).
    Open,
    /// Remove a send whose delete for everyone did not finish from this
    /// device.
    Remove,
}

/// A settings action on a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NodeAction {
    /// Probe gateway and relay.
    Probe,
    /// Remove the profile.
    Remove,
    /// Make it the default for new accounts.
    SetDefault,
    /// Enable or disable it for new accounts.
    SetEnabled(bool),
}

/// Semantic interaction kinds. Secrets never travel in UI events, and no UI
/// event can carry human confirmation: only the confirm strip adds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum UiEventKind {
    /// Copy the current, still-visible message body locally; no source mutation.
    CopyMessagePressed,
    /// Retry a message whose pre-acceptance wait expired.
    RetryMessagePressed,
    /// Retry pressed on a PRX history erase that failed.
    RetryHistoryErasePressed,
    /// Composer submitted text.
    SubmitMessage {
        /// Text.
        text: String,
    },
    /// Stop an actively replying AI agent's current turn in this conversation.
    AgentTurnStopRequested {
        /// The agent's account id.
        agent_account_id: String,
        /// Optional turn id, if known.
        turn_id: Option<String>,
    },
    /// Reply chosen in a message's menu: the composer quotes the message
    /// (view-local; the reply itself is [`Self::SubmitReply`]).
    ReplyPressed,
    /// Edit chosen in an own message's menu: the composer takes its text
    /// (view-local; the edit itself is [`Self::SubmitEdit`]).
    EditPressed,
    /// Add or remove a reaction on the scoped direct conversation message.
    MessageReactPressed {
        /// The reaction token.
        token: String,
        /// Remove when true, add when false.
        remove: bool,
    },
    /// Delete for me (this device only) chosen in a message's menu.
    DeleteForMePressed,
    /// Delete for everyone chosen in a message's menu.
    DeleteForEveryonePressed,
    /// The composer submitted a reply to `target`.
    SubmitReply {
        /// The message replied to.
        target: MomentId,
        /// Text.
        text: String,
    },
    /// The composer submitted the new text of `target`.
    SubmitEdit {
        /// The edited message.
        target: MomentId,
        /// Text.
        text: String,
    },
    /// Add a contact by the username they claimed.
    AddContactByUsernameRequested {
        /// The name, with or without a leading `@`.
        name: String,
    },
    /// Look a typed `@name` up before adding it.
    ResolveUsernameRequested {
        /// The name, with or without a leading `@`.
        name: String,
    },
    /// Re-read this account's username status (a claim still publishing).
    UsernameStatusRefreshRequested {
        /// The operation of the claim still publishing, if it has one.
        operation_id: Option<String>,
    },
    /// The first message of a new direct conversation was submitted.
    StartConversationRequested {
        /// The new conversation's id, chosen when the draft opened.
        context_id: ContextId,
        /// The contact.
        participant_id: ParticipantId,
        /// The first message.
        text: String,
    },
    /// A file was picked or dropped.
    AttachFile {
        /// Local path.
        path: String,
    },
    /// Pictures and videos were picked to go as one message (an album of
    /// up to 16), with the composer text as its caption.
    AttachMedia {
        /// Local paths, in the order chosen.
        paths: Vec<String>,
        /// The caption (may be empty).
        caption: String,
    },
    /// Send a pre-baked static WebP sticker immediately, bypassing re-encoding.
    SendSticker {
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
    /// Send a recorded voice message from the composer recording bar.
    SendVoiceNote {
        /// Local path to the encoded `.m4a` or `.ogg` file.
        path: String,
        /// Canonical voice note MIME type (`"audio/mp4"` or `"audio/ogg"`).
        mime_type: String,
        /// Duration in milliseconds (`>= 500`).
        duration_ms: u64,
        /// 64 normalized waveform bars (`0..=100`).
        waveform: Vec<u8>,
        /// Optional caption.
        #[serde(default)]
        caption: String,
        /// Optional replied-to moment id.
        #[serde(default)]
        reply_to: Option<MomentId>,
    },
    /// Playback started on an unplayed incoming voice message.
    VoiceNotePlayed,
    /// Run on-device speech-to-text transcription on the scoped voice message.
    TranscribeVoice {
        /// Re-run inference even if a cached transcript or `no_speech` result exists.
        #[serde(default)]
        force: bool,
    },
    /// Toggle local collapse/expand state of a `Ready` voice message transcript.
    ToggleVoiceTranscript,
    /// Copy the current `Ready` voice message transcript text to the local clipboard.
    CopyVoiceTranscriptPressed,
    /// A surface action was invoked. The moment level fills `values` from
    /// the surface's view-local form state (rule B3).
    ActionInvoked {
        /// Action id.
        action_id: String,
        /// Collected values.
        #[serde(default)]
        values: Value,
        /// The surface version the action was rendered from.
        surface_hash: SurfaceHash,
        /// Its version number.
        #[serde(default)]
        version: u64,
    },
    /// "Request update" pressed on an out-of-sync surface.
    SurfaceUpdateRequested,
    /// A host event on one node of a card (typed input, tap, tab, modal).
    /// `seen` is the tree state the event was taken on.
    CardInteracted {
        /// Key of the node the event addresses.
        key: String,
        /// The event.
        event: crate::CardInput,
        /// The tree state the user saw.
        seen: crate::CardSeen,
    },
    /// The host's answer to a card slot (a link sheet, or an approval).
    /// `seen` is the tree state the answer was given on.
    CardSlotAnswered {
        /// Slot id, as the card named it.
        slot_id: String,
        /// The answer.
        outcome: crate::CardSlotOutcome,
        /// The tree state the user saw.
        seen: crate::CardSeen,
    },
    /// "Try again" pressed on a card whose submit did not go through: the
    /// submit the button press asked for is sent again.
    CardSubmitRetried,
    /// Approve pressed on an intervention or a task step.
    ApprovePressed,
    /// Deny pressed on an intervention or a task step.
    DenyPressed,
    /// Reveal pressed on masked content.
    RevealPressed,
    /// Conflict resolution chosen.
    ConflictResolved {
        /// Resolution.
        resolution: ConflictResolution,
    },
    /// A one-sentence request to an AI participant was submitted.
    TaskRequested {
        /// The AI participant asked.
        assignee: ParticipantId,
        /// Request text.
        text: String,
    },
    /// Start pressed on a task an AI participant proposed.
    ProposalAccepted,
    /// Cancel pressed on a task (or Decline on a proposal).
    CancelPressed,
    /// Retry pressed on a task decision that was not delivered.
    RetryDecisionPressed,
    /// Pin toggled.
    PinToggled {
        /// New pinned state.
        pinned: bool,
    },
    /// Mute toggled.
    MuteToggled {
        /// New muted state.
        muted: bool,
    },
    /// Archive or unarchive requested for a conversation or group row.
    ContextArchiveRequested {
        /// Context.
        context_id: ContextId,
        /// New archived state.
        archived: bool,
    },
    /// Hide or unhide requested for a conversation or group row.
    ContextHideRequested {
        /// Context.
        context_id: ContextId,
        /// New hidden state.
        hidden: bool,
    },
    /// Delete conversation (purge local history and media) requested for a conversation or group row.
    ContextPurgeRequested {
        /// Context.
        context_id: ContextId,
    },
    /// Open the account's personal Notepad (`conversation.notepad.get`).
    OpenNotepadRequested,
    /// Save the targeted message or card to the personal Notepad (`conversation.save_to_notepad`).
    SaveToNotepadPressed,
    /// A disappearing-message timer was chosen.
    DisappearingChosen {
        /// Seconds; `None` turns it off.
        seconds: Option<u32>,
    },
    /// Contact request answered.
    ContactAnswered {
        /// Accepted or rejected.
        accept: bool,
    },
    /// A contact id was submitted from the add-contact form.
    AddContactRequested {
        /// The id the contact shared (already checked by the form).
        participant_id: ParticipantId,
    },
    /// A contact card was submitted from the add-contact form (pasted, or
    /// read from a card file).
    AddContactCardRequested {
        /// The card text (already checked by the form).
        card: String,
        /// The provisional root the user confirmed the card replaces
        /// (after the daemon asked); `None` for a plain add.
        #[serde(default)]
        replace_provisional_root: Option<String>,
    },
    /// The user asked to see this account's contact card to share it.
    ShareContactCardRequested,
    /// The open-account messaging reach switch was toggled.
    AccountReachSwitched {
        /// `true` for open (`Anyone with my username`), `false` for `Contacts only`.
        open: bool,
    },
    /// "Unlink this device" pressed in Settings -> Account.
    UnlinkSelfDevicePressed {
        /// The active account on this device.
        account_id: AccountId,
        /// Fall back to erasing local data when the home node is unreachable.
        #[serde(default)]
        allow_offline_force_local: bool,
    },
    /// "Remove local data" pressed in Settings -> Account.
    RemoveLocalAccountPressed {
        /// The active account on this device.
        account_id: AccountId,
    },
    /// The "Always relay calls" privacy switch was toggled.
    CallAlwaysRelaySwitched {
        /// `true` to route voice and video calls through the node's relay server.
        always_relay: bool,
    },
    /// The user submitted an unsolicited message to an open `@username`.
    StartOpenConversationSubmitted {
        /// Target username (without `@`).
        name: String,
        /// Message text.
        text: String,
    },
    /// The user submitted a reply to an incoming contact request or open thread.
    ReplyContactRequestSubmitted {
        /// Request ID or open conversation ID.
        request_id: String,
        /// Reply message text.
        text: String,
    },
    /// An action on a contact link was chosen.
    ContactActionPressed {
        /// Participant.
        participant_id: ParticipantId,
        /// Action.
        action: ContactAction,
    },
    /// "Review" pressed for a participant's changed identity: opens the
    /// identity change sheet.
    ReviewIdentityPressed {
        /// Participant.
        participant_id: ParticipantId,
    },
    /// "Accept new identity" pressed in the identity change sheet, naming
    /// the anchor the sheet showed.
    AcceptIdentityPressed {
        /// Participant.
        participant_id: ParticipantId,
        /// The new anchor the sheet showed.
        new_anchor: String,
    },
    /// An MLS group list page was asked for (the section opened, scrolled
    /// to the end, or "Refresh" was pressed).
    MlsListRequested {
        /// The cursor; `None` for the first page.
        cursor: Option<String>,
    },
    /// One MLS group was asked for (it opened, or after an own action).
    MlsInfoRequested {
        /// The group.
        group_id: String,
    },
    /// A page of members was asked for.
    MlsMembersRequested {
        /// The group.
        group_id: String,
        /// The cursor; `None` for the first page.
        cursor: Option<String>,
    },
    /// A page of history was asked for.
    MlsHistoryRequested {
        /// The group.
        group_id: String,
        /// Which page.
        direction: crate::model::mls_group::HistoryDirection,
    },
    /// "Refresh" pressed in an MLS group.
    MlsRefreshPressed {
        /// The group.
        group_id: String,
    },
    /// The read position of an MLS group moved.
    MlsMarkReadRequested {
        /// The group.
        group_id: String,
        /// The newest position seen.
        log_seq: u64,
    },
    /// "Create" pressed in the new MLS group dialog.
    MlsCreatePressed {
        /// The name.
        name: String,
        /// Optional group description (`0..=512` characters, `\n` allowed).
        #[serde(default)]
        description: String,
        /// Whether new members need approval.
        approval: bool,
    },
    /// "New link" pressed in the invite panel.
    MlsInviteCreatePressed {
        /// The group.
        group_id: String,
        /// Most uses.
        max_uses: u32,
        /// Seconds the invite is valid.
        ttl_s: u64,
    },
    /// The invite list of a group was asked for.
    MlsInviteListRequested {
        /// The group.
        group_id: String,
    },
    /// "Revoke" confirmed in the invite panel.
    MlsInviteRevokePressed {
        /// The group.
        group_id: String,
        /// The invite.
        invite_id: String,
    },
    /// "Join" pressed in the join sheet.
    MlsJoinPressed {
        /// The link as checked locally (it never prints).
        link: crate::model::mls_group::InviteLink,
        /// The attempt the sheet took from the store.
        attempt: u64,
    },
    /// The pending join requests were asked for.
    MlsJoinPendingRequested,
    /// A panel or dialog of the MLS groups was asked for (the workspace
    /// opens it; nothing is sent).
    MlsPanelRequested {
        /// Which.
        panel: crate::model::mls_group::MlsPanel,
    },
    /// "Retry" pressed on a bubble that was not sent.
    MlsRetryPressed {
        /// The group conversation.
        context: ContextId,
        /// The client id of the bubble.
        local_id: String,
    },
    /// "Delete for everyone" confirmed on an own post of an MLS group.
    MlsDeletePressed {
        /// The group.
        group_id: String,
        /// The post.
        post_id: String,
    },
    /// "Leave" confirmed in the info panel of an MLS group.
    MlsLeavePressed {
        /// The group.
        group_id: String,
    },
    /// A page of join requests was asked for (the screen opened, scrolled to
    /// the end, or "Try again" was pressed).
    MlsRequestsRequested {
        /// The group.
        group_id: String,
        /// The cursor; `None` for the first page.
        cursor: Option<String>,
    },
    /// "Approve" confirmed on a join request.
    MlsApprovePressed {
        /// The group.
        group_id: String,
        /// The request.
        request_id: crate::model::mls_group::OpaqueId,
    },
    /// "Decline" confirmed on a join request.
    MlsDeclinePressed {
        /// The group.
        group_id: String,
        /// The request.
        request_id: crate::model::mls_group::OpaqueId,
    },
    /// A role change confirmed.
    MlsRolePressed {
        /// The group.
        group_id: String,
        /// The member.
        anchor: crate::model::mls_group::OpaqueId,
        /// Admin when true, regular member when false.
        admin: bool,
    },
    /// "Remove" confirmed on a member.
    MlsRemovePressed {
        /// The group.
        group_id: String,
        /// The member.
        anchor: crate::model::mls_group::OpaqueId,
    },
    /// "Ban" confirmed on a member.
    MlsBanPressed {
        /// The group.
        group_id: String,
        /// The member.
        anchor: crate::model::mls_group::OpaqueId,
    },
    /// "Save" pressed on the group name, or the approval switch confirmed.
    MlsSettingsPressed {
        /// The group.
        group_id: String,
        /// The one field to change.
        field: crate::model::mls_group::SettingsField,
    },
    /// A notification mode was chosen for this device.
    MlsPushPressed {
        /// The group.
        group_id: String,
        /// The mode.
        push: crate::model::mls_group::PushSetting,
    },
    /// "Skip" confirmed in the skip dialog.
    MlsSkipPressed {
        /// The group.
        group_id: String,
    },
    /// "Undo" confirmed in the undo dialog.
    MlsVoidPressed {
        /// The group.
        group_id: String,
        /// The position of the change.
        log_seq: u64,
    },
    /// Cancel confirmed on a pending join request.
    MlsJoinCancelPressed {
        /// The pending request id.
        request_id: crate::model::mls_group::OpaqueId,
    },
    /// Unban confirmed for a banned member.
    MlsMemberUnbanPressed {
        /// The group.
        group_id: String,
        /// The banned member's anchor.
        anchor: crate::model::mls_group::OpaqueId,
    },
    /// Ownership transfer confirmed for an active member.
    MlsOwnerTransferPressed {
        /// The group.
        group_id: String,
        /// The new owner's anchor.
        anchor: crate::model::mls_group::OpaqueId,
    },
    /// Group dissolve confirmed (after typing the group name).
    MlsDissolvePressed {
        /// The group.
        group_id: String,
    },
    /// Request the group's avatar file path.
    MlsAvatarGetRequested {
        /// The group.
        group_id: String,
    },
    /// Set the group's avatar from a chosen local image path.
    MlsAvatarSetPressed {
        /// The group.
        group_id: String,
        /// The prepared PNG path.
        path: String,
    },
    /// Clear the group's avatar.
    MlsAvatarClearPressed {
        /// The group.
        group_id: String,
    },
    /// Request a page of banned members.
    MlsBansRequested {
        /// The group.
        group_id: String,
        /// Pagination cursor.
        cursor: Option<String>,
    },
    /// Submit an inline edit to a group post.
    MlsMessageEditSubmitted {
        /// The group.
        group_id: String,
        /// The post id.
        post_id: String,
        /// The replacement text.
        text: String,
        /// Expected current revision.
        expected_revision: u32,
    },
    /// Add or remove a reaction on a group post.
    MlsMessageReactPressed {
        /// The group.
        group_id: String,
        /// The post id.
        post_id: String,
        /// The reaction token.
        token: String,
        /// Remove when true, add when false.
        remove: bool,
    },
    /// Add a hosted agent to a group via invite link.
    AgentGroupJoinPressed {
        /// The hosted agent's id/anchor.
        agent_id: String,
        /// The invite link.
        invite: crate::model::mls_group::InviteLink,
    },
    /// Remove a hosted agent from a group.
    AgentGroupLeavePressed {
        /// The hosted agent's id/anchor.
        agent_id: String,
        /// The group id.
        group_id: String,
    },
    /// Handoff offer answered.
    HandoffAnswered {
        /// Accepted or declined.
        accept: bool,
    },
    /// The voice or video call button of the scoped direct conversation was pressed.
    CallStartRequested {
        /// Request 1:1 video negotiation when true.
        #[serde(default)]
        video: bool,
    },
    /// A ringing call was answered or declined.
    CallAnswered {
        /// The call.
        call_id: CallId,
        /// Answered (or declined).
        accept: bool,
        /// Explicitly opt in to local video when accepting a video call.
        #[serde(default)]
        video: bool,
    },
    /// Hang up pressed on a call (or cancel on one still ringing).
    CallHangUpPressed {
        /// The call.
        call_id: CallId,
    },
    /// Camera On/Off toggled during an active video-negotiated call.
    CallVideoToggled {
        /// The call.
        call_id: CallId,
        /// Desired local camera state.
        enabled: bool,
    },
    /// Live bidirectional translation toggled or reconfigured during an active 1:1 call.
    CallTranslationToggled {
        /// The call.
        call_id: CallId,
        /// Desired translation enabled state.
        enabled: bool,
        /// Near-end language code.
        #[serde(default)]
        near_lang: Option<String>,
        /// Far-end language code.
        #[serde(default)]
        far_lang: Option<String>,
        /// Near-end audio mix policy.
        #[serde(default)]
        near_mix_policy: Option<crate::model::CallTranslationMixPolicy>,
        /// Far-end audio mix policy.
        #[serde(default)]
        far_mix_policy: Option<crate::model::CallTranslationMixPolicy>,
        /// Optional synthesis voice preset identifier.
        #[serde(default)]
        voice_id: Option<String>,
        /// Optional peer voice cloning opt-in.
        #[serde(default)]
        peer_voice_cloning: Option<bool>,
    },
    /// An incoming contact request was answered.
    ContactRequestAnswered {
        /// The daemon's request id.
        request_id: String,
        /// The answer.
        answer: RequestAnswer,
    },
    /// The "accept contact requests automatically" setting was switched.
    ContactRequestPolicySwitched {
        /// On: accept every request automatically.
        auto_accept: bool,
    },
    /// "Forget old entries" was pressed on the notice that the daemon holds
    /// new contact requests back because its list of remembered requesters
    /// is full.
    ClearRequestFloorsPressed,
    /// A transfer action on an object.
    ObjectActionPressed {
        /// Object.
        object_id: ObjectId,
        /// Action.
        action: ObjectAction,
    },
    /// Revoke pressed on an approved grant.
    RevokeGrantPressed {
        /// Grant.
        grant_id: GrantId,
    },
    /// Revoke pressed on a standing approval.
    RevokeStandingPressed {
        /// Standing approval.
        approval_id: StandingApprovalId,
    },
    /// Allow or deny pressed on an agent's approval (D40).
    AgentApprovalPressed {
        /// The account whose approvals the panel shows (the owner answering).
        owner_id: AccountId,
        /// The agent approval's id.
        approval_id: String,
        /// Allow (true) or deny (false).
        approved: bool,
    },
    /// A node address was submitted for discovery.
    AddNodeRequested {
        /// URL or node id.
        url: String,
    },
    /// Confirm pressed on a discovered node.
    ConfirmNodePressed {
        /// Node.
        node_id: NodeId,
        /// The operator key typed under "Technical details", when one was.
        #[serde(default)]
        operator_key: Option<String>,
    },
    /// A settings action on a node.
    NodeActionPressed {
        /// Node.
        node_id: NodeId,
        /// Action.
        action: NodeAction,
    },
    /// The app lock switch or timeout was changed for an account.
    AppLockConfigureRequested {
        /// Account.
        account_id: AccountId,
        /// Whether the lock is on.
        enabled: bool,
        /// Timeout in milliseconds.
        timeout_ms: u64,
    },
    /// "Lock now" pressed in the app lock section.
    AppLockNowPressed {
        /// Account.
        account_id: AccountId,
    },
    /// Revoke pressed on a device.
    RevokeDevicePressed {
        /// Device.
        device_id: DeviceId,
    },
    /// A new name saved for a device.
    RenameDevicePressed {
        /// Device.
        device_id: DeviceId,
        /// The name typed.
        label: String,
    },
    /// Own-device sync requested.
    DeviceSyncRequested {
        /// Direction.
        direction: SyncDirection,
        /// Local path.
        path: String,
    },
    /// Redacted diagnostics export requested.
    DiagnosticsExportRequested {
        /// Local path.
        path: String,
    },
    /// View-local: expand or collapse. Never reaches the store.
    ExpandToggled {
        /// New expanded state.
        expanded: bool,
    },
    /// View-local: a surface form field changed. Never reaches the store.
    FieldChanged {
        /// New value.
        value: String,
    },
    /// View-local: bring another moment of the shown context into view and
    /// open it (for example the task step that owns an intervention). Never
    /// reaches the store.
    FocusMomentRequested {
        /// The moment to show.
        moment_id: MomentId,
    },
    /// Load this account's own avatar (`profile.avatar.get`).
    OwnAvatarLoadRequested,
    /// Set this account's own avatar from a chosen local image file.
    OwnAvatarSetRequested {
        /// Local path chosen via file picker.
        source_path: String,
    },
    /// Remove this account's own avatar (after confirmation).
    OwnAvatarRemoveRequested,
    /// Load a contact's avatar (`contact.avatar.get`).
    ContactAvatarLoadRequested {
        /// The contact's participant id.
        contact: ParticipantId,
    },
}

/// A UI event with its bubbling path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiEvent {
    /// Root-first scope path.
    pub scope_path: Vec<Scope>,
    /// Interaction.
    pub kind: UiEventKind,
}

impl UiEvent {
    /// Builds an event emitted at `scope`.
    pub fn new(scope: Scope, kind: UiEventKind) -> Self {
        Self { scope_path: vec![scope], kind }
    }

    /// Prepends a parent scope while bubbling up.
    #[must_use]
    pub fn within(mut self, parent: Scope) -> Self {
        self.scope_path.insert(0, parent);
        self
    }

    /// Innermost context on the path.
    pub fn context_id(&self) -> Option<&ContextId> {
        self.scope_path.iter().rev().find_map(|s| match s {
            Scope::Context(id) => Some(id),
            _ => None,
        })
    }

    /// Innermost moment on the path.
    pub fn moment_id(&self) -> Option<&MomentId> {
        self.scope_path.iter().rev().find_map(|s| match s {
            Scope::Moment(id) => Some(id),
            _ => None,
        })
    }

    /// Innermost surface on the path.
    pub fn surface_id(&self) -> Option<&SurfaceId> {
        self.scope_path.iter().rev().find_map(|s| match s {
            Scope::Surface(id) => Some(id),
            _ => None,
        })
    }

    /// Innermost block on the path.
    pub fn block_id(&self) -> Option<&BlockId> {
        self.scope_path.iter().rev().find_map(|s| match s {
            Scope::Block(id) => Some(id),
            _ => None,
        })
    }

    /// Whether the event reached the workspace root.
    pub fn at_root(&self) -> bool {
        matches!(self.scope_path.first(), Some(Scope::Workspace))
    }

    /// Whether the event is view-local and must be consumed below the root (B1).
    pub fn is_view_local(&self) -> bool {
        matches!(
            self.kind,
            UiEventKind::ExpandToggled { .. }
                | UiEventKind::FieldChanged { .. }
                | UiEventKind::FocusMomentRequested { .. }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bubbling_builds_root_first_path() {
        let event = UiEvent::new(
            Scope::Block(BlockId::new("b1")),
            UiEventKind::ActionInvoked {
                action_id: "run".into(),
                values: Value::Null,
                surface_hash: SurfaceHash::new("sha256:00"),
                version: 1,
            },
        )
        .within(Scope::Surface(SurfaceId::new("s1")))
        .within(Scope::Moment(MomentId::new("m1")))
        .within(Scope::Context(ContextId::new("c1")))
        .within(Scope::Workspace);

        assert!(event.at_root());
        assert_eq!(event.scope_path.len(), 5);
        assert_eq!(event.context_id().map(ContextId::as_str), Some("c1"));
        assert_eq!(event.moment_id().map(MomentId::as_str), Some("m1"));
        assert_eq!(event.surface_id().map(SurfaceId::as_str), Some("s1"));
        assert_eq!(event.block_id().map(BlockId::as_str), Some("b1"));
        assert!(!event.is_view_local());
    }
}
