// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Normalized domain model.
//!
//! The store keeps every entity keyed by its id. Moments reference their
//! context; surfaces, grants, objects and tasks are referenced by id from the
//! moment payloads that present them.
//!
//! - [`actor`]: who proposes and who confirms.
//! - [`backend`]: backend capabilities, daemon info and failed effects.
//! - [`account`]: accounts, nodes and devices.
//! - [`conversation`]: participants and contexts.
//! - [`moment`]: moments, their lifecycle and every payload kind.
//! - [`surface`]: agent surface blocks and actions.
//! - [`protected`]: revealed protected text that never prints.
//! - [`object`]: transferable objects.
//! - [`grant`]: grants, standing approvals and the audit trail.
//! - [`task`]: tasks, their steps and where a step needs the requester.
//! - [`integrations`]: read-only MCP and A2I snapshots.
//! - [`listing`]: whether a collection was listed yet (loading vs empty).
//! - [`contact_request`]: contact requests and the held messages they
//!   carry, and the account's request setting.
//! - [`backup`]: full backup and restore jobs.
//! - [`ceremony`]: the creation ceremony of a born-v3 account (never the
//!   recovery phrase).
//! - [`agent`]: AI participants an owner custodies, and the typed outcome of
//!   exporting their credentials.
//! - [`call`]: voice calls, their states and outcomes, and the secret
//!   media session that never enters the store.

mod account;
mod account_code;
mod actor;
mod agent;
mod avatar;
mod backend;
mod backup;
mod call;
mod card_tree;
mod ceremony;
mod contact_request;
mod conversation;
mod grant;
mod identity;
mod integrations;
mod listing;
mod message_v1;
pub mod mls_group;
mod moment;
mod object;
mod order;
mod protected;
mod recovery_ceremony;
mod schema_gate;
pub mod sticker;
mod surface;
mod task;
mod vault;
pub mod voice_note;

pub use account::{
    Account, AccountKind, AccountRemovalReason, AppLock, AppLockCodeRefusal, AppLockState, Device,
    LOCK_GUARD, LOCK_REPORT_MAX_AGE, LockReport, LockState, NetworkingCapacity, NetworkingReason,
    NetworkingReasonKind, Node, NodeHealth, NodeProbe, PinSource, ProbeOutcome,
    RegistrationRefusal, SecureSessions,
};
pub use account_code::{ACCOUNT_CODE_DIGITS, AccountCodeProblem, check_account_code};
pub use actor::{Actor, ConfirmGesture, ConfirmationIssuer, HumanConfirmation};
pub use agent::{
    AGENT_PROGRESS_TTL_MS, AURA_BASELINE_CONTEXT_TOKENS, AURA_PROTOCOL_VERSION, AgentAccess,
    AgentAccessMode, AgentApproval, AgentCatalog, AgentChange, AgentConfig, AgentCreateRequest,
    AgentCreation, AgentCreationState, AgentCustodyProblem, AgentHostState, AgentHostStatus,
    AgentJob, AgentJobAction, AgentJobKind, AgentLifecycle, AgentPersona, AgentProgress,
    AgentRecord, AgentRefusal, AgentRosterState, AgentRuntimeAction, AgentSettings, AgentTools,
    AgentUnavailable, AuraHostMode, AuraHostState, AuraHostStatus, AuraLiveEngines,
    AuraModelProblem, AuraModelsReport, AuraRuntimeManageAction, CURATED_VOICE_PRESETS,
    CatalogModel, CatalogTool, LimitsChange, Owed, PromptChange, RuntimeActions, Submitted,
    VOICE_PRESET_MAX_LEN, VoicePresetChange, is_valid_voice_preset,
};
pub use avatar::{AvatarRevision, ContactAvatarState, OwnAvatarState, avatar_error_key};
pub use backend::{
    Capabilities, DaemonInfo, DaemonSyncState, EffectFailure, FailureCode, SyncMode, SyncStatus,
};
pub use backup::{
    AttachmentCheck, BackupCategory, BackupCounts, BackupFailure, BackupJob, BackupJobKind,
    BackupPhase, BackupProgress, BackupSummary, RestorePreview, RestoreReport,
};
pub use call::{
    CALL_PCM_SAMPLES, CALL_VIDEO_FLAG_CONFIG, CALL_VIDEO_FLAG_IDR, CALL_VIDEO_MAX_AU_BYTES,
    CALL_VIDEO_MAX_ROTATION, CALL_VIDEO_MIN_PTS_SPACING_US, Call, CallDirection, CallEndReason,
    CallFailureReason, CallOutcome, CallState, CallTranslationLane, CallTranslationMixPolicy,
    CallTranslationState, CallTranslationSubtitle, CallTransport, CallTransportStats,
    CallVideoFrame, CallVideoStatus, CallVideoTransport, MAX_CALL_TRANSLATION_CLAUSES, PcmFrame,
};
pub use card_tree::{
    CardApplyError, CardBatch, CardHostSlot, CardLifecycle, CardMutation, CardNode, CardPhase,
    CardSeen, CardStamp, CardToken, CardTree, MAX_BATCH_BYTES, MAX_BATCH_OPS, MAX_NODES,
    MUTATIONS_SCHEMA, parse_batch,
};
pub use ceremony::{
    CEREMONY_TTL_MS, CHALLENGE_WORDS, Ceremony, CeremonyAccount, CeremonyFailure, CeremonyPhase,
    Networking,
};
pub use contact_request::{
    ContactRequest, RequestAnswer, RequestDirection, RequestFloors, RequestPolicy, RequestState,
};
pub use conversation::{
    AccountReachMode, AccountReachState, ContactCard, ContactLink, Context, ContextKind,
    ContextPreview, Disappearing, KindClaim, NOTEPAD_CANONICAL_TITLES, NOTEPAD_PREFIX,
    NameWarnings, Participant, ParticipantKind, PeerKind, Role, RootSource, UsernameClaim,
    UsernameLookup, UsernameStatus, is_notepad_id, is_notepad_str,
};
pub use grant::{AuditEntry, Grant, GrantFailure, GrantState, Risk, StandingApproval};
pub use identity::{
    AcceptFailure, ConversationSecurity, IdentityChange, IdentityState, SecurityState,
    SecurityWarning,
};
pub use integrations::{A2iItem, Integrations, McpServer};
pub use listing::{ListState, Listing};
pub use message_v1::{
    DeleteScope, ForwardRef, MAX_REACTION_BYTES, MediaFacts, MediaState, MediaView, ReactionCount,
    ReplyRef, SpanKind, TextSpan, Thumbnail, UnsupportedInfo, is_valid_reaction_token,
};
pub use moment::{
    AgentSurfacePayload, CallPayload, ConflictPayload, ConflictResolution, ConflictSide,
    ContactRequestPayload, FallbackPayload, HandoffPayload, IdentityChangeKind,
    IdentityChangePayload, InterventionPayload, Lifecycle, MessagePayload, Moment, MomentKind,
    NameChangePayload, ObjectTransferPayload, PendingSend, PrivacyRevealPayload, Receipt,
    RevealRecord, SecurityNoticePayload, SystemLevel, SystemPayload, TaskEventKind,
    TaskEventPayload, TaskProgressPayload, history_erase,
};
pub use object::{Direction, Fraction, MediaKind, Object, TransferState, is_video_filename};
pub use order::OrderKey;
pub use protected::Protected;
pub use recovery_ceremony::{RecoveryCeremony, RecoveryPhase};
pub use schema_gate::SchemaGate;
pub use sticker::{
    STICKER_DISPLAY_PX, STICKER_MAX_BYTES, STICKER_MAX_DIMENSION, STICKER_THUMB_MAX_BYTES,
    encode_base64url, is_sticker_attachment, is_sticker_dimensions, is_sticker_filename,
    is_sticker_message, is_sticker_mime,
};
pub use surface::SurfaceAction;
pub use task::{
    NeedsMe, StepState, Task, TaskActor, TaskActors, TaskAnswer, TaskFlags, TaskRefusal, TaskRole,
    TaskState, TaskStep,
};
pub use vault::VaultReason;
pub use voice_note::{
    DEFAULT_WAVEFORM_SAMPLES, MAX_WAVEFORM_SAMPLES, VOICE_NOTE_AUDIO_MIMES,
    VOICE_NOTE_MAX_DURATION_MS, VOICE_NOTE_MIN_DURATION_MS, VoiceNoteView, VoiceTranscriptPhase,
    VoiceTranscriptState, VoiceTranscriptView, format_voice_duration, is_voice_note_mime,
    normalize_waveform_bars, parse_duration_text_ms,
};
