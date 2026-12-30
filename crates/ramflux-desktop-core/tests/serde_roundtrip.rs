// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Serde round-trips for every event, intent, and UI event variant.
//!
//! Each `*_name` function matches exhaustively, so adding a variant without a
//! sample here fails to compile or fails the coverage assertion.

mod common;
mod mls_samples;

use std::collections::BTreeSet;

use common::*;
use ramflux_desktop_core::*;
use serde_json::json;

fn domain_event_name(event: &DomainEvent) -> &'static str {
    match event {
        DomainEvent::AccountUpdated(_) => "AccountUpdated",
        DomainEvent::EffectSucceeded { .. } => "EffectSucceeded",
        DomainEvent::MomentRemoved { .. } => "MomentRemoved",
        DomainEvent::UsernameStatusUpdated(_) => "UsernameStatusUpdated",
        DomainEvent::UsernameLookupUpdated { .. } => "UsernameLookupUpdated",
        DomainEvent::UsernameClaimUpdated { .. } => "UsernameClaimUpdated",
        DomainEvent::UsernameClaimSettled { .. } => "UsernameClaimSettled",
        DomainEvent::NodeUpserted(_) => "NodeUpserted",
        DomainEvent::NodeHealthChanged { .. } => "NodeHealthChanged",
        DomainEvent::ParticipantUpserted(_) => "ParticipantUpserted",
        DomainEvent::IdentityChanged { .. } => "IdentityChanged",
        DomainEvent::IdentityStateRead { .. } => "IdentityStateRead",
        DomainEvent::IdentityAccepted { .. } => "IdentityAccepted",
        DomainEvent::IdentityAcceptFailed { .. } => "IdentityAcceptFailed",
        DomainEvent::ConversationSecurityRead { .. } => "ConversationSecurityRead",
        DomainEvent::SendBlockedByIdentity { .. } => "SendBlockedByIdentity",
        DomainEvent::ContextUpserted(_) => "ContextUpserted",
        DomainEvent::ContextRemoved { .. } => "ContextRemoved",
        DomainEvent::MomentAdded(_) => "MomentAdded",
        DomainEvent::MomentUpdated { .. } => "MomentUpdated",
        DomainEvent::MomentReactionToggled { .. } => "MomentReactionToggled",
        DomainEvent::SurfaceReactionsUpdated { .. } => "SurfaceReactionsUpdated",
        DomainEvent::VoiceNotePlayed { .. } => "VoiceNotePlayed",
        DomainEvent::Surface(_) => "Surface",
        DomainEvent::Card(_) => "Card",
        DomainEvent::ObjectUpserted(_) => "ObjectUpserted",
        DomainEvent::ObjectRemoved { .. } => "ObjectRemoved",
        DomainEvent::GrantRequested(_) => "GrantRequested",
        DomainEvent::GrantResolved { .. } => "GrantResolved",
        DomainEvent::TaskUpserted(_) => "TaskUpserted",
        DomainEvent::TaskStepChanged { .. } => "TaskStepChanged",
        DomainEvent::TaskStateChanged { .. } => "TaskStateChanged",
        DomainEvent::TaskSnapshot(_) => "TaskSnapshot",
        DomainEvent::TaskAnswered { .. } => "TaskAnswered",
        DomainEvent::TaskRemoved { .. } => "TaskRemoved",
        DomainEvent::SourceStatusChanged(_) => "SourceStatusChanged",
        DomainEvent::JournalSnapshot { .. } => "JournalSnapshot",
        DomainEvent::MessageAnnounced { .. } => "MessageAnnounced",
        DomainEvent::ContextSettingsChanged { .. } => "ContextSettingsChanged",
        DomainEvent::ContextPurged { .. } => "ContextPurged",
        DomainEvent::AccountLockChanged { .. } => "AccountLockChanged",
        DomainEvent::AppLockChanged { .. } => "AppLockChanged",
        DomainEvent::AppLockCodeSheet { .. } => "AppLockCodeSheet",
        DomainEvent::AppLockCodeRefused { .. } => "AppLockCodeRefused",
        DomainEvent::AppLockLifecycleAnswered { .. } => "AppLockLifecycleAnswered",
        DomainEvent::AppLockReported { .. } => "AppLockReported",
        DomainEvent::PendingSendsReplaced(_) => "PendingSendsReplaced",
        DomainEvent::PendingSendStatusUpdated { .. } => "PendingSendStatusUpdated",
        DomainEvent::NodeSettingsChanged { .. } => "NodeSettingsChanged",
        DomainEvent::NodeProbed { .. } => "NodeProbed",
        DomainEvent::NodeRemoved { .. } => "NodeRemoved",
        DomainEvent::DeviceUpserted(_) => "DeviceUpserted",
        DomainEvent::GrantRevoked { .. } => "GrantRevoked",
        DomainEvent::GrantFailed { .. } => "GrantFailed",
        DomainEvent::StandingApprovalUpserted(_) => "StandingApprovalUpserted",
        DomainEvent::AuditAppended(_) => "AuditAppended",
        DomainEvent::IntegrationsUpdated(_) => "IntegrationsUpdated",
        DomainEvent::CapabilitiesUpdated(_) => "CapabilitiesUpdated",
        DomainEvent::DaemonInfoUpdated(_) => "DaemonInfoUpdated",
        DomainEvent::SyncStatusChanged(_) => "SyncStatusChanged",
        DomainEvent::EffectFailed(_) => "EffectFailed",
        DomainEvent::AccountNetworkingFailed { .. } => "AccountNetworkingFailed",
        DomainEvent::SchemaGateChanged { .. } => "SchemaGateChanged",
        DomainEvent::ListingsLoaded(_) => "ListingsLoaded",
        DomainEvent::OwnContactCardUpdated(_) => "OwnContactCardUpdated",
        DomainEvent::CallUpserted(_) => "CallUpserted",
        DomainEvent::ContactRequestsListed(_) => "ContactRequestsListed",
        DomainEvent::ContactRequestUpserted(_) => "ContactRequestUpserted",
        DomainEvent::ContactRequestPolicyUpdated(_) => "ContactRequestPolicyUpdated",
        DomainEvent::ContactRequestFloorsUpdated(_) => "ContactRequestFloorsUpdated",
        DomainEvent::ContactRequestsReadFailed(_) => "ContactRequestsReadFailed",
        DomainEvent::BackupJobUpdated(_) => "BackupJobUpdated",
        DomainEvent::CeremonyUpdated(_) => "CeremonyUpdated",
        DomainEvent::RecoveryUpdated(_) => "RecoveryUpdated",
        DomainEvent::AccountRemoved { .. } => "AccountRemoved",
        DomainEvent::AccountSessionEnded { .. } => "AccountSessionEnded",
        DomainEvent::AgentsListed { .. } => "AgentsListed",
        DomainEvent::AgentRecordUpdated(_) => "AgentRecordUpdated",
        DomainEvent::AgentRosterStateChanged(_) => "AgentRosterStateChanged",
        DomainEvent::AgentCreationUpdated(_) => "AgentCreationUpdated",
        DomainEvent::AgentCatalogLoaded(_) => "AgentCatalogLoaded",
        DomainEvent::AgentSettingsChanged { .. } => "AgentSettingsChanged",
        DomainEvent::AgentHostUpdated(_) => "AgentHostUpdated",
        DomainEvent::AuraHostUpdated(_) => "AuraHostUpdated",
        DomainEvent::AuraModelsChecked(_) => "AuraModelsChecked",
        DomainEvent::AgentCursorReset => "AgentCursorReset",
        DomainEvent::AgentJobsUpdated { .. } => "AgentJobsUpdated",
        DomainEvent::AgentApprovalsUpdated(_) => "AgentApprovalsUpdated",
        DomainEvent::AgentProgressUpdated(_) => "AgentProgressUpdated",
        DomainEvent::MlsStarted(_) => "MlsStarted",
        DomainEvent::MlsGroupsListed { .. } => "MlsGroupsListed",
        DomainEvent::MlsFailed { .. } => "MlsFailed",
        DomainEvent::MlsGroupInfoRead { .. } => "MlsGroupInfoRead",
        DomainEvent::MlsMembersPage { .. } => "MlsMembersPage",
        DomainEvent::MlsHistoryPage { .. } => "MlsHistoryPage",
        DomainEvent::MlsGroupEvent { .. } => "MlsGroupEvent",
        DomainEvent::MlsCreated { .. } => "MlsCreated",
        DomainEvent::MlsCreateFailed { .. } => "MlsCreateFailed",
        DomainEvent::MlsInviteCreated { .. } => "MlsInviteCreated",
        DomainEvent::MlsInvitesListed { .. } => "MlsInvitesListed",
        DomainEvent::MlsInviteRevoked { .. } => "MlsInviteRevoked",
        DomainEvent::MlsJoinOutcome { .. } => "MlsJoinOutcome",
        DomainEvent::MlsJoinPendingListed { .. } => "MlsJoinPendingListed",
        DomainEvent::MlsSendOutcome { .. } => "MlsSendOutcome",
        DomainEvent::MlsDeleteOutcome { .. } => "MlsDeleteOutcome",
        DomainEvent::MlsLeft { .. } => "MlsLeft",
        DomainEvent::MlsRefreshed { .. } => "MlsRefreshed",
        DomainEvent::MlsMarkedRead { .. } => "MlsMarkedRead",
        DomainEvent::MlsUnavailable { .. } => "MlsUnavailable",
        DomainEvent::MlsRequestsPage { .. } => "MlsRequestsPage",
        DomainEvent::MlsAdminOutcome { .. } => "MlsAdminOutcome",
        DomainEvent::MlsDeclineOutcome { .. } => "MlsDeclineOutcome",
        DomainEvent::MlsPushOutcome { .. } => "MlsPushOutcome",
        DomainEvent::MlsSkipOutcome { .. } => "MlsSkipOutcome",
        DomainEvent::MlsJoinCancelled { .. } => "MlsJoinCancelled",
        DomainEvent::MlsBansPage { .. } => "MlsBansPage",
        DomainEvent::MlsAvatarOutcome { .. } => "MlsAvatarOutcome",
        DomainEvent::MlsEditOutcome { .. } => "MlsEditOutcome",
        DomainEvent::MlsReactOutcome { .. } => "MlsReactOutcome",
        DomainEvent::AgentGroupOutcome { .. } => "AgentGroupOutcome",
        DomainEvent::OwnAvatarUpdated(_) => "OwnAvatarUpdated",
        DomainEvent::OwnAvatarFailed { .. } => "OwnAvatarFailed",
        DomainEvent::ContactAvatarUpdated(_) => "ContactAvatarUpdated",
        DomainEvent::ContactAvatarEvicted { .. } => "ContactAvatarEvicted",
        DomainEvent::AccountReachUpdated(_) => "AccountReachUpdated",
        DomainEvent::CallAlwaysRelayUpdated(_) => "CallAlwaysRelayUpdated",
        DomainEvent::CallTranslationUpdated(_) => "CallTranslationUpdated",
        DomainEvent::CallTranslationSubtitleReceived(_) => "CallTranslationSubtitleReceived",
    }
}
const DOMAIN_EVENT_VARIANTS: usize = 123;

fn moment_kind_name(kind: &MomentKind) -> &'static str {
    match kind {
        MomentKind::Message(_) => "Message",
        MomentKind::AgentSurface(_) => "AgentSurface",
        MomentKind::ObjectTransfer(_) => "ObjectTransfer",
        MomentKind::Intervention(_) => "Intervention",
        MomentKind::IdentityChange(_) => "IdentityChange",
        MomentKind::SecurityNotice(_) => "SecurityNotice",
        MomentKind::ContactRequest(_) => "ContactRequest",
        MomentKind::TaskProgress(_) => "TaskProgress",
        MomentKind::Conflict(_) => "Conflict",
        MomentKind::PrivacyReveal(_) => "PrivacyReveal",
        MomentKind::Handoff(_) => "Handoff",
        MomentKind::Fallback(_) => "Fallback",
        MomentKind::System(_) => "System",
        MomentKind::TaskEvent(_) => "TaskEvent",
        MomentKind::Call(_) => "Call",
        MomentKind::NameChange(_) => "NameChange",
        MomentKind::MlsService(_) => "MlsService",
    }
}
const MOMENT_KIND_VARIANTS: usize = 17;

fn intent_kind_name(kind: &IntentKind) -> &'static str {
    match kind {
        IntentKind::RetryMessage { .. } => "RetryMessage",
        IntentKind::RetryHistoryErase { .. } => "RetryHistoryErase",
        IntentKind::SendMessage { .. } => "SendMessage",
        IntentKind::ReplyMessage { .. } => "ReplyMessage",
        IntentKind::EditMessage { .. } => "EditMessage",
        IntentKind::ReactMessage { .. } => "ReactMessage",
        IntentKind::DeleteMessage { .. } => "DeleteMessage",
        IntentKind::AddContactByUsername { .. } => "AddContactByUsername",
        IntentKind::ResolveUsername { .. } => "ResolveUsername",
        IntentKind::UsernameStatusRefresh { .. } => "UsernameStatusRefresh",
        IntentKind::StartConversation { .. } => "StartConversation",
        IntentKind::AttachObject { .. } => "AttachObject",
        IntentKind::AttachMedia { .. } => "AttachMedia",
        IntentKind::SendSticker { .. } => "SendSticker",
        IntentKind::SendVoiceNote { .. } => "SendVoiceNote",
        IntentKind::MarkVoiceNotePlayed { .. } => "MarkVoiceNotePlayed",
        IntentKind::SurfaceAction { .. } => "SurfaceAction",
        IntentKind::RequestSurfaceUpdate { .. } => "RequestSurfaceUpdate",
        IntentKind::CardOpen { .. } => "CardOpen",
        IntentKind::CardPresent { .. } => "CardPresent",
        IntentKind::CardInteract { .. } => "CardInteract",
        IntentKind::CardSlotAnswer { .. } => "CardSlotAnswer",
        IntentKind::CardSubmit { .. } => "CardSubmit",
        IntentKind::CardApprove { .. } => "CardApprove",
        IntentKind::CardLoadImage { .. } => "CardLoadImage",
        IntentKind::CardRefresh { .. } => "CardRefresh",
        IntentKind::CardSuspend { .. } => "CardSuspend",
        IntentKind::CardDispose { .. } => "CardDispose",
        IntentKind::CardSuspendAll => "CardSuspendAll",
        IntentKind::CardResumeAll => "CardResumeAll",
        IntentKind::CardRetainVisible { .. } => "CardRetainVisible",
        IntentKind::Approve { .. } => "Approve",
        IntentKind::Deny { .. } => "Deny",
        IntentKind::Reveal { .. } => "Reveal",
        IntentKind::ResolveConflict { .. } => "ResolveConflict",
        IntentKind::StartTask { .. } => "StartTask",
        IntentKind::CancelTask { .. } => "CancelTask",
        IntentKind::StopAgentTurn { .. } => "StopAgentTurn",
        IntentKind::RetryTaskDecision { .. } => "RetryTaskDecision",
        IntentKind::AcceptTaskProposal { .. } => "AcceptTaskProposal",
        IntentKind::PinContext { .. } => "PinContext",
        IntentKind::UnpinContext { .. } => "UnpinContext",
        IntentKind::AcceptContact { .. } => "AcceptContact",
        IntentKind::RejectContact { .. } => "RejectContact",
        IntentKind::AcceptIdentityChange { .. } => "AcceptIdentityChange",
        IntentKind::ReadIdentityState { .. } => "ReadIdentityState",
        IntentKind::ReadConversationSecurity { .. } => "ReadConversationSecurity",
        IntentKind::AddContact { .. } => "AddContact",
        IntentKind::AddContactCard { .. } => "AddContactCard",
        IntentKind::ExportContactCard => "ExportContactCard",
        IntentKind::Contact { .. } => "Contact",
        IntentKind::AcceptHandoff { .. } => "AcceptHandoff",
        IntentKind::DeclineHandoff { .. } => "DeclineHandoff",
        IntentKind::MuteContext { .. } => "MuteContext",
        IntentKind::ArchiveContext { .. } => "ArchiveContext",
        IntentKind::HideContext { .. } => "HideContext",
        IntentKind::PurgeContext { .. } => "PurgeContext",
        IntentKind::SetDisappearing { .. } => "SetDisappearing",
        IntentKind::PullObject { .. } => "PullObject",
        IntentKind::SaveObject { .. } => "SaveObject",
        IntentKind::RetryTransfer { .. } => "RetryTransfer",
        IntentKind::CancelTransfer { .. } => "CancelTransfer",
        IntentKind::RemoveTransferLocally { .. } => "RemoveTransferLocally",
        IntentKind::PauseTransfer { .. } => "PauseTransfer",
        IntentKind::ResumeTransfer { .. } => "ResumeTransfer",
        IntentKind::OpenObject { .. } => "OpenObject",
        IntentKind::RevokeGrant { .. } => "RevokeGrant",
        IntentKind::RevokeStandingApproval { .. } => "RevokeStandingApproval",
        IntentKind::AddNode { .. } => "AddNode",
        IntentKind::ConfirmNode { .. } => "ConfirmNode",
        IntentKind::LockAccount { .. } => "LockAccount",
        IntentKind::RevokeDevice { .. } => "RevokeDevice",
        IntentKind::RenameDevice { .. } => "RenameDevice",
        IntentKind::SyncDevices { .. } => "SyncDevices",
        IntentKind::ProbeNode { .. } => "ProbeNode",
        IntentKind::RemoveNode { .. } => "RemoveNode",
        IntentKind::SetDefaultNode { .. } => "SetDefaultNode",
        IntentKind::SetNodeEnabled { .. } => "SetNodeEnabled",
        IntentKind::ExportDiagnostics { .. } => "ExportDiagnostics",
        IntentKind::AnswerAppLockCode { .. } => "AnswerAppLockCode",
        IntentKind::ConfigureAppLock { .. } => "ConfigureAppLock",
        IntentKind::LockAppNow { .. } => "LockAppNow",
        IntentKind::AppLockLifecycle { .. } => "AppLockLifecycle",
        IntentKind::StartCall { .. } => "StartCall",
        IntentKind::AnswerContactRequest { .. } => "AnswerContactRequest",
        IntentKind::SetContactRequestPolicy { .. } => "SetContactRequestPolicy",
        IntentKind::ClearRequestFloors => "ClearRequestFloors",
        IntentKind::AnswerCall { .. } => "AnswerCall",
        IntentKind::RejectCall { .. } => "RejectCall",
        IntentKind::HangUpCall { .. } => "HangUpCall",
        IntentKind::SetCallVideo { .. } => "SetCallVideo",
        IntentKind::SetCallTranslation { .. } => "SetCallTranslation",
        IntentKind::CancelBackupJob { .. } => "CancelBackupJob",
        IntentKind::BeginCeremony { .. } => "BeginCeremony",
        IntentKind::ShowRecoveryPhrase => "ShowRecoveryPhrase",
        IntentKind::HideRecoveryPhrase => "HideRecoveryPhrase",
        IntentKind::CancelCeremony => "CancelCeremony",
        IntentKind::AgentCreate { .. } => "AgentCreate",
        IntentKind::AgentOperationRefresh { .. } => "AgentOperationRefresh",
        IntentKind::AgentPersonaEdit { .. } => "AgentPersonaEdit",
        IntentKind::AgentAccessSet { .. } => "AgentAccessSet",
        IntentKind::AgentDelete { .. } => "AgentDelete",
        IntentKind::AgentJob { .. } => "AgentJob",
        IntentKind::AgentJobsRefresh { .. } => "AgentJobsRefresh",
        IntentKind::AgentWatchRefresh => "AgentWatchRefresh",
        IntentKind::AuraRuntimeStatus => "AuraRuntimeStatus",
        IntentKind::AuraRuntimeManage { .. } => "AuraRuntimeManage",
        IntentKind::AuraRuntimeCheckModels { .. } => "AuraRuntimeCheckModels",
        IntentKind::AgentCatalogRefresh => "AgentCatalogRefresh",
        IntentKind::AgentApprovalsRefresh => "AgentApprovalsRefresh",
        IntentKind::AgentRead { .. } => "AgentRead",
        IntentKind::AgentUpdate { .. } => "AgentUpdate",
        IntentKind::AgentSwitch { .. } => "AgentSwitch",
        IntentKind::AgentApprovalDecide { .. } => "AgentApprovalDecide",
        IntentKind::AgentRuntime { .. } => "AgentRuntime",
        IntentKind::BeginRecovery { .. } => "BeginRecovery",
        IntentKind::RemoveLocalAccount { .. } => "RemoveLocalAccount",
        IntentKind::UnlinkSelfDevice { .. } => "UnlinkSelfDevice",
        IntentKind::CancelRecovery => "CancelRecovery",
        IntentKind::Unlock { .. }
        | IntentKind::CreateBackup { .. }
        | IntentKind::VerifyRestore { .. }
        | IntentKind::ConfirmCeremony { .. }
        | IntentKind::ConfirmRecovery { .. }
        | IntentKind::RotatePassphrase { .. }
        | IntentKind::InstallRestore { .. }
        | IntentKind::ClaimUsername { .. } => "secret",
        IntentKind::MlsGroupList { .. } => "MlsGroupList",
        IntentKind::MlsGroupInfo { .. } => "MlsGroupInfo",
        IntentKind::MlsGroupMembers { .. } => "MlsGroupMembers",
        IntentKind::MlsGroupHistory { .. } => "MlsGroupHistory",
        IntentKind::MlsGroupRefresh { .. } => "MlsGroupRefresh",
        IntentKind::MlsGroupMarkRead { .. } => "MlsGroupMarkRead",
        IntentKind::MlsGroupCreate { .. } => "MlsGroupCreate",
        IntentKind::MlsInviteCreate { .. } => "MlsInviteCreate",
        IntentKind::MlsInviteList { .. } => "MlsInviteList",
        IntentKind::MlsInviteRevoke { .. } => "MlsInviteRevoke",
        IntentKind::MlsGroupJoin { .. } => "MlsGroupJoin",
        IntentKind::MlsGroupSend { .. } => "MlsGroupSend",
        IntentKind::MlsGroupDelete { .. } => "MlsGroupDelete",
        IntentKind::MlsGroupLeave { .. } => "MlsGroupLeave",
        IntentKind::MlsRequestsList { .. } => "MlsRequestsList",
        IntentKind::MlsRequestApprove { .. } => "MlsRequestApprove",
        IntentKind::MlsRequestDecline { .. } => "MlsRequestDecline",
        IntentKind::MlsRoleSet { .. } => "MlsRoleSet",
        IntentKind::MlsMemberRemove { .. } => "MlsMemberRemove",
        IntentKind::MlsMemberBan { .. } => "MlsMemberBan",
        IntentKind::MlsSettingsSet { .. } => "MlsSettingsSet",
        IntentKind::MlsPushSet { .. } => "MlsPushSet",
        IntentKind::MlsCatchUpSkip { .. } => "MlsCatchUpSkip",
        IntentKind::MlsVoid { .. } => "MlsVoid",
        IntentKind::MlsJoinPending => "MlsJoinPending",
        IntentKind::MlsJoinCancel { .. } => "MlsJoinCancel",
        IntentKind::MlsMemberUnban { .. } => "MlsMemberUnban",
        IntentKind::MlsOwnerTransfer { .. } => "MlsOwnerTransfer",
        IntentKind::MlsDissolve { .. } => "MlsDissolve",
        IntentKind::MlsAvatarGet { .. } => "MlsAvatarGet",
        IntentKind::MlsAvatarSet { .. } => "MlsAvatarSet",
        IntentKind::MlsAvatarClear { .. } => "MlsAvatarClear",
        IntentKind::MlsBansList { .. } => "MlsBansList",
        IntentKind::MlsMessageEdit { .. } => "MlsMessageEdit",
        IntentKind::MlsMessageReact { .. } => "MlsMessageReact",
        IntentKind::AgentGroupJoin { .. } => "AgentGroupJoin",
        IntentKind::AgentGroupLeave { .. } => "AgentGroupLeave",
        IntentKind::LoadOwnAvatar => "LoadOwnAvatar",
        IntentKind::SetOwnAvatar { .. } => "SetOwnAvatar",
        IntentKind::RemoveOwnAvatar => "RemoveOwnAvatar",
        IntentKind::LoadContactAvatar { .. } => "LoadContactAvatar",
        IntentKind::SetAccountReach { .. } => "SetAccountReach",
        IntentKind::StartOpenConversation { .. } => "StartOpenConversation",
        IntentKind::ReplyContactRequest { .. } => "ReplyContactRequest",
        IntentKind::SetCallAlwaysRelay { .. } => "SetCallAlwaysRelay",
    }
}
/// Serializable intent variants (all but the eight secret-carrying kinds).
const SERIALIZABLE_INTENT_VARIANTS: usize = 161;

fn ui_event_kind_name(kind: &UiEventKind) -> &'static str {
    match kind {
        UiEventKind::CopyMessagePressed => "CopyMessagePressed",
        UiEventKind::RetryMessagePressed => "RetryMessagePressed",
        UiEventKind::RetryHistoryErasePressed => "RetryHistoryErasePressed",
        UiEventKind::SubmitMessage { .. } => "SubmitMessage",
        UiEventKind::ReplyPressed => "ReplyPressed",
        UiEventKind::EditPressed => "EditPressed",
        UiEventKind::MessageReactPressed { .. } => "MessageReactPressed",
        UiEventKind::DeleteForMePressed => "DeleteForMePressed",
        UiEventKind::DeleteForEveryonePressed => "DeleteForEveryonePressed",
        UiEventKind::SubmitReply { .. } => "SubmitReply",
        UiEventKind::SubmitEdit { .. } => "SubmitEdit",
        UiEventKind::AddContactByUsernameRequested { .. } => "AddContactByUsernameRequested",
        UiEventKind::ResolveUsernameRequested { .. } => "ResolveUsernameRequested",
        UiEventKind::UsernameStatusRefreshRequested { .. } => "UsernameStatusRefreshRequested",
        UiEventKind::StartConversationRequested { .. } => "StartConversationRequested",
        UiEventKind::AttachFile { .. } => "AttachFile",
        UiEventKind::AttachMedia { .. } => "AttachMedia",
        UiEventKind::SendSticker { .. } => "SendSticker",
        UiEventKind::SendVoiceNote { .. } => "SendVoiceNote",
        UiEventKind::VoiceNotePlayed => "VoiceNotePlayed",
        UiEventKind::ActionInvoked { .. } => "ActionInvoked",
        UiEventKind::SurfaceUpdateRequested => "SurfaceUpdateRequested",
        UiEventKind::CardInteracted { .. } => "CardInteracted",
        UiEventKind::CardSlotAnswered { .. } => "CardSlotAnswered",
        UiEventKind::CardSubmitRetried => "CardSubmitRetried",
        UiEventKind::ApprovePressed => "ApprovePressed",
        UiEventKind::DenyPressed => "DenyPressed",
        UiEventKind::RevealPressed => "RevealPressed",
        UiEventKind::ConflictResolved { .. } => "ConflictResolved",
        UiEventKind::TaskRequested { .. } => "TaskRequested",
        UiEventKind::AgentTurnStopRequested { .. } => "AgentTurnStopRequested",
        UiEventKind::CancelPressed => "CancelPressed",
        UiEventKind::RetryDecisionPressed => "RetryDecisionPressed",
        UiEventKind::ProposalAccepted => "ProposalAccepted",
        UiEventKind::PinToggled { .. } => "PinToggled",
        UiEventKind::ContactAnswered { .. } => "ContactAnswered",
        UiEventKind::ExpandToggled { .. } => "ExpandToggled",
        UiEventKind::MuteToggled { .. } => "MuteToggled",
        UiEventKind::ContextArchiveRequested { .. } => "ContextArchiveRequested",
        UiEventKind::ContextHideRequested { .. } => "ContextHideRequested",
        UiEventKind::ContextPurgeRequested { .. } => "ContextPurgeRequested",
        UiEventKind::DisappearingChosen { .. } => "DisappearingChosen",
        UiEventKind::ReviewIdentityPressed { .. } => "ReviewIdentityPressed",
        UiEventKind::AcceptIdentityPressed { .. } => "AcceptIdentityPressed",
        UiEventKind::AddContactRequested { .. } => "AddContactRequested",
        UiEventKind::AddContactCardRequested { .. } => "AddContactCardRequested",
        UiEventKind::ShareContactCardRequested => "ShareContactCardRequested",
        UiEventKind::ContactActionPressed { .. } => "ContactActionPressed",
        UiEventKind::HandoffAnswered { .. } => "HandoffAnswered",
        UiEventKind::ObjectActionPressed { .. } => "ObjectActionPressed",
        UiEventKind::RevokeGrantPressed { .. } => "RevokeGrantPressed",
        UiEventKind::RevokeStandingPressed { .. } => "RevokeStandingPressed",
        UiEventKind::AgentApprovalPressed { .. } => "AgentApprovalPressed",
        UiEventKind::AddNodeRequested { .. } => "AddNodeRequested",
        UiEventKind::ConfirmNodePressed { .. } => "ConfirmNodePressed",
        UiEventKind::NodeActionPressed { .. } => "NodeActionPressed",
        UiEventKind::AppLockConfigureRequested { .. } => "AppLockConfigureRequested",
        UiEventKind::AppLockNowPressed { .. } => "AppLockNowPressed",
        UiEventKind::RevokeDevicePressed { .. } => "RevokeDevicePressed",
        UiEventKind::RenameDevicePressed { .. } => "RenameDevicePressed",
        UiEventKind::DeviceSyncRequested { .. } => "DeviceSyncRequested",
        UiEventKind::DiagnosticsExportRequested { .. } => "DiagnosticsExportRequested",
        UiEventKind::FieldChanged { .. } => "FieldChanged",
        UiEventKind::FocusMomentRequested { .. } => "FocusMomentRequested",
        UiEventKind::CallStartRequested { .. } => "CallStartRequested",
        UiEventKind::ContactRequestAnswered { .. } => "ContactRequestAnswered",
        UiEventKind::ContactRequestPolicySwitched { .. } => "ContactRequestPolicySwitched",
        UiEventKind::ClearRequestFloorsPressed => "ClearRequestFloorsPressed",
        UiEventKind::CallAnswered { .. } => "CallAnswered",
        UiEventKind::CallHangUpPressed { .. } => "CallHangUpPressed",
        UiEventKind::CallVideoToggled { .. } => "CallVideoToggled",
        UiEventKind::CallTranslationToggled { .. } => "CallTranslationToggled",
        UiEventKind::MlsListRequested { .. } => "MlsListRequested",
        UiEventKind::MlsInfoRequested { .. } => "MlsInfoRequested",
        UiEventKind::MlsMembersRequested { .. } => "MlsMembersRequested",
        UiEventKind::MlsHistoryRequested { .. } => "MlsHistoryRequested",
        UiEventKind::MlsRefreshPressed { .. } => "MlsRefreshPressed",
        UiEventKind::MlsMarkReadRequested { .. } => "MlsMarkReadRequested",
        UiEventKind::MlsCreatePressed { .. } => "MlsCreatePressed",
        UiEventKind::MlsInviteCreatePressed { .. } => "MlsInviteCreatePressed",
        UiEventKind::MlsInviteListRequested { .. } => "MlsInviteListRequested",
        UiEventKind::MlsInviteRevokePressed { .. } => "MlsInviteRevokePressed",
        UiEventKind::MlsJoinPressed { .. } => "MlsJoinPressed",
        UiEventKind::MlsRetryPressed { .. } => "MlsRetryPressed",
        UiEventKind::MlsDeletePressed { .. } => "MlsDeletePressed",
        UiEventKind::MlsLeavePressed { .. } => "MlsLeavePressed",
        UiEventKind::MlsRequestsRequested { .. } => "MlsRequestsRequested",
        UiEventKind::MlsApprovePressed { .. } => "MlsApprovePressed",
        UiEventKind::MlsDeclinePressed { .. } => "MlsDeclinePressed",
        UiEventKind::MlsRolePressed { .. } => "MlsRolePressed",
        UiEventKind::MlsRemovePressed { .. } => "MlsRemovePressed",
        UiEventKind::MlsBanPressed { .. } => "MlsBanPressed",
        UiEventKind::MlsSettingsPressed { .. } => "MlsSettingsPressed",
        UiEventKind::MlsPushPressed { .. } => "MlsPushPressed",
        UiEventKind::MlsSkipPressed { .. } => "MlsSkipPressed",
        UiEventKind::MlsVoidPressed { .. } => "MlsVoidPressed",
        UiEventKind::MlsJoinPendingRequested => "MlsJoinPendingRequested",
        UiEventKind::MlsPanelRequested { .. } => "MlsPanelRequested",
        UiEventKind::MlsJoinCancelPressed { .. } => "MlsJoinCancelPressed",
        UiEventKind::MlsMemberUnbanPressed { .. } => "MlsMemberUnbanPressed",
        UiEventKind::MlsOwnerTransferPressed { .. } => "MlsOwnerTransferPressed",
        UiEventKind::MlsDissolvePressed { .. } => "MlsDissolvePressed",
        UiEventKind::MlsAvatarGetRequested { .. } => "MlsAvatarGetRequested",
        UiEventKind::MlsAvatarSetPressed { .. } => "MlsAvatarSetPressed",
        UiEventKind::MlsAvatarClearPressed { .. } => "MlsAvatarClearPressed",
        UiEventKind::MlsBansRequested { .. } => "MlsBansRequested",
        UiEventKind::MlsMessageEditSubmitted { .. } => "MlsMessageEditSubmitted",
        UiEventKind::MlsMessageReactPressed { .. } => "MlsMessageReactPressed",
        UiEventKind::AgentGroupJoinPressed { .. } => "AgentGroupJoinPressed",
        UiEventKind::AgentGroupLeavePressed { .. } => "AgentGroupLeavePressed",
        UiEventKind::OwnAvatarLoadRequested => "OwnAvatarLoadRequested",
        UiEventKind::OwnAvatarSetRequested { .. } => "OwnAvatarSetRequested",
        UiEventKind::OwnAvatarRemoveRequested => "OwnAvatarRemoveRequested",
        UiEventKind::ContactAvatarLoadRequested { .. } => "ContactAvatarLoadRequested",
        UiEventKind::AccountReachSwitched { .. } => "AccountReachSwitched",
        UiEventKind::StartOpenConversationSubmitted { .. } => "StartOpenConversationSubmitted",
        UiEventKind::ReplyContactRequestSubmitted { .. } => "ReplyContactRequestSubmitted",
        UiEventKind::CallAlwaysRelaySwitched { .. } => "CallAlwaysRelaySwitched",
        UiEventKind::UnlinkSelfDevicePressed { .. } => "UnlinkSelfDevicePressed",
        UiEventKind::RemoveLocalAccountPressed { .. } => "RemoveLocalAccountPressed",
    }
}
const UI_EVENT_KIND_VARIANTS: usize = 120;

fn all_moment_kinds() -> Vec<MomentKind> {
    let mut all = all_moment_kinds_base();
    all.extend(vec![MomentKind::MlsService(mls_group::MlsServiceLine::Floor)]);
    all
}

fn all_moment_kinds_base() -> Vec<MomentKind> {
    vec![
        message("hello"),
        surface("s-1"),
        MomentKind::ObjectTransfer(ObjectTransferPayload { object_id: ObjectId::new("o-1") }),
        MomentKind::Intervention(InterventionPayload {
            grant_id: GrantId::new("g-1"),
            risk: Risk::High,
            summary: "Run a shell command".to_owned(),
        }),
        MomentKind::IdentityChange(IdentityChangePayload {
            participant_id: ParticipantId::new("p-1"),
            change: IdentityChangeKind::Changed,
        }),
        MomentKind::SecurityNotice(SecurityNoticePayload {
            warning: SecurityWarning::ForkRecovered,
            epoch: 4,
        }),
        MomentKind::ContactRequest(ContactRequestPayload {
            from: ParticipantId::new("p-3"),
            note: "We met at the workshop".to_owned(),
        }),
        MomentKind::TaskProgress(TaskProgressPayload { task_id: TaskId::new("t-1") }),
        MomentKind::Conflict(ConflictPayload {
            object_id: ObjectId::new("o-2"),
            local: ConflictSide {
                version: "v3".to_owned(),
                summary: "Local edit".to_owned(),
                lines: vec!["groceries 120".to_owned()],
            },
            remote: ConflictSide {
                version: "v4".to_owned(),
                summary: "Remote edit".to_owned(),
                lines: Vec::new(),
            },
            resolution: Some(ConflictResolution::KeepBoth),
        }),
        MomentKind::PrivacyReveal(PrivacyRevealPayload {
            label: "Account number".to_owned(),
            revealed: Some(RevealRecord { by: ParticipantId::new("p-me"), at: Timestamp(9) }),
            content: Some(Protected::new("1234")),
        }),
        MomentKind::Handoff(HandoffPayload {
            from_device: ParticipantId::new("d-laptop"),
            to_device: None,
            summary: "Continue the draft".to_owned(),
        }),
        MomentKind::Fallback(FallbackPayload {
            reason: "unsupported surface".to_owned(),
            text: "Open on a newer client".to_owned(),
            unsupported: None,
        }),
        MomentKind::System(SystemPayload { level: SystemLevel::Warning, text: "Node slow".into() }),
        MomentKind::TaskEvent(TaskEventPayload {
            task_id: TaskId::new("t-1"),
            event: TaskEventKind::Denied { step_id: Some(StepId::new("deploy")) },
            actor_kind_verified: true,
            actor_kind: Some(PeerKind::HeadlessAi),
        }),
        MomentKind::Call(CallPayload { call_id: CallId::new("k-1") }),
        MomentKind::NameChange(NameChangePayload {
            participant_id: ParticipantId::new("p-kai"),
            old_name: "Kai".to_owned(),
            new_name: "Kai Ortiz".to_owned(),
        }),
    ]
}

fn all_domain_events() -> Vec<DomainEvent> {
    let mut all = all_domain_events_base();
    all.extend(mls_samples::events());
    all.extend([
        DomainEvent::OwnAvatarUpdated(OwnAvatarState::default()),
        DomainEvent::OwnAvatarFailed { error: "avatar.error.conflict".to_owned() },
        DomainEvent::ContactAvatarUpdated(ContactAvatarState {
            contact: ParticipantId::new("p-1"),
            revision: AvatarRevision::default(),
            has_avatar: false,
            availability: "none".to_owned(),
            local_path: None,
        }),
        DomainEvent::ContactAvatarEvicted { contact: ParticipantId::new("p-1") },
    ]);
    all
}

fn all_domain_events_base() -> Vec<DomainEvent> {
    let mut events = vec![
        DomainEvent::AccountUpdated(Account {
            id: AccountId::new("a-1"),
            label: "Personal".to_owned(),
            kind: AccountKind::HeadlessAi,
            account_anchor: None,
            custodian_account_id: None,
            node_id: Some(NodeId::new("n-1")),
            device_id: Some("dev-1".to_owned()),
            lock_state: LockState::Unlocked,
            self_participant_id: Some(ParticipantId::new("p-me")),
            secure_sessions: ramflux_desktop_core::SecureSessions::Reestablishing,
            networking_session: None,
            networking_custody: None,
            authority_blocked: false,
            networking_failure: None,
            networking_reason: None,
            networking: ramflux_desktop_core::Networking::Pending,
        }),
        DomainEvent::NodeUpserted(Node {
            id: NodeId::new("n-1"),
            endpoints: vec!["quic://node.example.test:7443".to_owned()],
            fingerprint: Some("SHA256:0011".to_owned()),
            public_key: None,
            key_changed: false,
            discovery_url: None,
            pin_source: PinSource::Invite,
            health: NodeHealth::Healthy,
            capabilities: vec!["relay".to_owned()],
            expires_at: Some(Timestamp(99)),
            confirmed: false,
            builtin: false,
            enabled: true,
            is_default: false,
            probe: None,
        }),
        DomainEvent::NodeHealthChanged {
            node_id: NodeId::new("n-1"),
            health: NodeHealth::Degraded,
        },
        DomainEvent::ParticipantUpserted(participant("p-1", ParticipantKind::Agent, "Orbit", true)),
        DomainEvent::IdentityChanged {
            participant: ParticipantId::new("p-1"),
            username: Some("orbit".to_owned()),
            previous_anchor: "A1".to_owned(),
            new_anchor: "A2".to_owned(),
            ai_flag: true,
        },
        DomainEvent::IdentityStateRead {
            participant: ParticipantId::new("p-1"),
            state: IdentityState::Verified,
        },
        DomainEvent::IdentityAccepted {
            participant: ParticipantId::new("p-1"),
            new_anchor: Some("A2".to_owned()),
        },
        DomainEvent::IdentityAcceptFailed {
            participant: ParticipantId::new("p-1"),
            reason: AcceptFailure::ChangedAgain,
            attempted_anchor: Some("A2".to_owned()),
        },
        DomainEvent::ConversationSecurityRead {
            context: ContextId::new("c-1"),
            security: ConversationSecurity {
                state: SecurityState::ReEstablished,
                epoch: 4,
                peer_devices: 2,
                any_ai: false,
                warning: Some(SecurityWarning::ForkRecovered),
            },
        },
        DomainEvent::SendBlockedByIdentity {
            context: ContextId::new("c-1"),
            participant: ParticipantId::new("p-1"),
            moment: Some(MomentId::new("m-1")),
        },
        DomainEvent::ContextUpserted(context("c-1", true)),
        DomainEvent::ContextRemoved { context_id: ContextId::new("c-9") },
        DomainEvent::MomentUpdated {
            moment_id: MomentId::new("m-1"),
            lifecycle: Some(Lifecycle::Done),
            kind: Some(message("edited")),
        },
        DomainEvent::MomentReactionToggled {
            moment_id: MomentId::new("m-1"),
            token: "\u{1f44d}".to_owned(),
            remove: false,
        },
        DomainEvent::Card(CardEvent::Refused {
            surface_id: SurfaceId::new("s-1"),
            reason: "card_session_refused".into(),
            fallback_text: None,
        }),
        DomainEvent::ObjectUpserted(Object {
            mime: None,
            local_path: None,
            playable: false,
            safe_open: false,
            id: ObjectId::new("o-1"),
            name: Some("report.pdf".to_owned()),
            size: Some(2048),
            direction: Direction::Inbound,
            transfer: TransferState::Transferring { transferred: 1024 },
            saved_to: None,
            preview: Some("Quarterly report".to_owned()),
        }),
        DomainEvent::ObjectRemoved { object_id: ObjectId::new("o-staged-0") },
        DomainEvent::GrantRequested(grant("g-1", Risk::Critical)),
        DomainEvent::GrantResolved { grant_id: GrantId::new("g-1"), state: GrantState::Approved },
        DomainEvent::TaskUpserted(Task {
            id: TaskId::new("t-1"),
            intent_id: Some("i-1".to_owned()),
            context_id: ContextId::new("c-1"),
            requester: Actor::Human,
            assignee: ParticipantId::new("p-1"),
            title: "Book travel".to_owned(),
            steps: vec![
                TaskStep {
                    id: StepId::new("search"),
                    label: "Search".to_owned(),
                    state: StepState::Done,
                    needs_me: Some(NeedsMe::Approval { grant_id: GrantId::new("g-1") }),
                },
                TaskStep {
                    id: StepId::new("pick"),
                    label: "Pick".to_owned(),
                    state: StepState::NeedsMe,
                    needs_me: Some(NeedsMe::Choice { surface_id: SurfaceId::new("s-pick") }),
                },
            ],
            state: TaskState::NeedsMe,
            version: 3,
            result: Some("Booked".to_owned()),
            result_ref: Some(SurfaceId::new("s-result")),
            flags: TaskFlags::default(),
            actors: TaskActors::default(),
            answer: None,
        }),
        DomainEvent::TaskStepChanged {
            task_id: TaskId::new("t-1"),
            version: 4,
            step_id: StepId::new("pick"),
            state: StepState::NeedsMe,
            needs_me: Some(NeedsMe::Input { surface_id: SurfaceId::new("s-form") }),
        },
        DomainEvent::TaskStateChanged {
            task_id: TaskId::new("t-1"),
            version: 5,
            state: TaskState::Cancelled,
            result: Some("Cancelled".into()),
        },
        DomainEvent::TaskSnapshot(Task {
            id: TaskId::new("t-2"),
            intent_id: None,
            context_id: ContextId::new("c-1"),
            requester: Actor::Member(ParticipantId::new("p-2")),
            assignee: ParticipantId::new("p-1"),
            title: "Check".to_owned(),
            steps: Vec::new(),
            state: TaskState::Running,
            version: 9,
            result: None,
            result_ref: None,
            flags: TaskFlags { stalled: true, compacted: true },
            actors: TaskActors {
                requester: None,
                assignee: Some(TaskActor {
                    participant_id: ParticipantId::new("p-orbit"),
                    device_id: Some(DeviceId::new("device-orbit")),
                    kind: Some(PeerKind::HeadlessAi),
                    kind_verified: true,
                }),
                acceptor: None,
            },
            answer: Some(TaskAnswer::Refused(TaskRefusal::Other("x".into()))),
        }),
        DomainEvent::TaskAnswered {
            task_id: TaskId::new("t-2"),
            answer: TaskAnswer::DecisionPending { step_id: StepId::new("s") },
        },
        DomainEvent::TaskAnswered {
            task_id: TaskId::new("t-2"),
            answer: TaskAnswer::DecisionUndelivered {
                step_id: StepId::new("s"),
                grant_id: GrantId::new("g-1"),
                approved: true,
            },
        },
        DomainEvent::TaskRemoved { task_id: TaskId::new("t-2") },
        DomainEvent::Surface(SurfaceEvent::Snapshot(Box::new(SurfaceSnapshot {
            moment_id: MomentId::new("m-s"),
            context_id: ContextId::new("c-1"),
            origin: ParticipantId::new("p-1"),
            at: Some(Timestamp(9)),
            surface_id: SurfaceId::new("s-1"),
            version: 7,
            hash: SurfaceHash::new("Qh7"),
            actions: Vec::new(),
            fallback_text: "A reply".into(),
            closed: false,
            out_of_sync: true,
            order: Some(OrderKey { hlc: 7, author: "a/d".into(), device_sequence: 2 }),
        }))),
        DomainEvent::Surface(SurfaceEvent::ActionRefused {
            surface_id: SurfaceId::new("s-1"),
            version: 6,
        }),
        DomainEvent::Surface(SurfaceEvent::UpdateRequested {
            surface_id: SurfaceId::new("s-1"),
            refused: Some("backend.surface.rate_limited".into()),
        }),
        DomainEvent::Surface(SurfaceEvent::UpdatedAt {
            surface_id: SurfaceId::new("s-1"),
            at: Timestamp(1_790_000_090_000),
        }),
        DomainEvent::Surface(SurfaceEvent::Removed { surface_id: SurfaceId::new("s-1") }),
        DomainEvent::SourceStatusChanged(SourceStatus::Locked),
        DomainEvent::JournalSnapshot { sequence: 4417 },
        DomainEvent::MessageAnnounced { moment_id: MomentId::new("m-1"), sequence: 4418 },
        DomainEvent::ContextSettingsChanged {
            context_id: ContextId::new("c-1"),
            pinned: None,
            muted: Some(true),
            disappearing: Some(Disappearing::After(3_600)),
            archived: Some(false),
            hidden: None,
        },
        DomainEvent::ContextPurged { context_id: ContextId::new("c-1") },
        DomainEvent::SurfaceReactionsUpdated {
            moment_id: MomentId::new("surface:c-1:s-1"),
            reactions: vec![ReactionCount { token: "\u{1f44d}".into(), count: 1, mine: true }],
        },
        DomainEvent::AccountLockChanged {
            account_id: AccountId::new("a-1"),
            lock_state: LockState::Locked,
        },
        DomainEvent::AppLockChanged {
            account_id: AccountId::new("a-1"),
            lock: AppLock {
                enabled: true,
                timeout_ms: 60_000,
                state: AppLockState::Locked,
                reason: Some("timeout".into()),
                generation: 3,
                armed: false,
                code_retry_after_ms: None,
                code_attempts_exhausted: false,
                code_attempts_left: Some(7),
                engaged: Some(true),
            },
        },
        DomainEvent::AppLockLifecycleAnswered {
            account_id: AccountId::new("a-1"),
            phase: ramflux_desktop_core::AppLockPhase::Foreground,
        },
        DomainEvent::AppLockReported {
            account_id: AccountId::new("a-1"),
            report: LockReport {
                unlocked: true,
                enabled: true,
                armed: true,
                remaining_ms: 300_000,
                at: Some(std::time::Duration::from_millis(1_000_250)),
            },
        },
        DomainEvent::PendingSendsReplaced(vec![PendingSend {
            operation_id: "op-1".into(),
            client_message_id: "cm-1".into(),
            context_id: ContextId::new("c-1"),
            group_id: None,
            phase: "preparing".into(),
            drain_paused: false,
            live: false,
            expires_at: 1_700_000_000,
            delivered: None,
            message_id: None,
        }]),
        DomainEvent::PendingSendStatusUpdated {
            operation_id: "op-1".into(),
            phase: "completed".into(),
            delivered: Some(true),
            message_id: Some("msg-1".into()),
        },
        DomainEvent::NodeSettingsChanged {
            node_id: NodeId::new("n-1"),
            enabled: Some(false),
            is_default: None,
        },
        DomainEvent::NodeProbed {
            node_id: NodeId::new("n-1"),
            probe: NodeProbe {
                at: Timestamp(5),
                gateway: ProbeOutcome { ok: true, latency_ms: Some(18), detail: String::new() },
                relay: ProbeOutcome { ok: false, latency_ms: None, detail: "timeout".to_owned() },
            },
        },
        DomainEvent::NodeRemoved { node_id: NodeId::new("n-2") },
        DomainEvent::DeviceUpserted(Device {
            id: DeviceId::new("dev-1"),
            account_id: AccountId::new("a-1"),
            label: "Laptop".to_owned(),
            platform: None,
            linked_at: None,
            this_device: true,
            is_primary: false,
            revoked: false,
            last_seen: Some(Timestamp(4)),
        }),
        DomainEvent::GrantRevoked { grant_id: GrantId::new("g-1") },
        DomainEvent::GrantFailed {
            grant_id: GrantId::new("g-1"),
            failure: GrantFailure::ArgumentsMismatch,
        },
        DomainEvent::StandingApprovalUpserted(StandingApproval {
            id: StandingApprovalId::new("sa-1"),
            scope: "tool.calendar.read".to_owned(),
            max_risk: Risk::Medium,
            expiry: None,
            uses: 3,
            revoked: false,
        }),
        DomainEvent::AuditAppended(AuditEntry {
            at: Timestamp(6),
            action: "privacy.reveal".to_owned(),
            subject: "m-1".to_owned(),
            proposed_by: Actor::Human,
            human_confirmed: true,
        }),
        DomainEvent::IntegrationsUpdated(Integrations {
            mcp_servers: vec![McpServer {
                name: "files".to_owned(),
                tools: vec!["read".to_owned()],
                healthy: Some(true),
            }],
            a2i_pending: vec![A2iItem { id: "a2i-1".to_owned(), summary: "Pause".to_owned() }],
        }),
        DomainEvent::CapabilitiesUpdated(Capabilities {
            unsupported: [("task.start".to_owned(), "K3".to_owned())].into_iter().collect(),
            born_v3_creation: true,
            call_video_transport: true,
        }),
        DomainEvent::CeremonyUpdated(Ceremony {
            phase: CeremonyPhase::Challenged { positions: [3, 11, 20] },
            ceremony_id: "ceremony-1".to_owned(),
            label: "Alex".to_owned(),
            expires_at: Timestamp(300_000),
        }),
        DomainEvent::CeremonyUpdated(Ceremony {
            phase: CeremonyPhase::Created(CeremonyAccount {
                local_account_id: "a-1".to_owned(),
                display_name: "Alex".to_owned(),
                networking: Networking::Live,
            }),
            ceremony_id: "ceremony-1".to_owned(),
            label: "Alex".to_owned(),
            expires_at: Timestamp(300_000),
        }),
        DomainEvent::CeremonyUpdated(Ceremony {
            phase: CeremonyPhase::Failed(CeremonyFailure::ConfirmationFailed),
            ceremony_id: String::new(),
            label: "Alex".to_owned(),
            expires_at: Timestamp(0),
        }),
        DomainEvent::RecoveryUpdated(RecoveryCeremony {
            phase: RecoveryPhase::Prepared,
            account_id: AccountId::new("a-1"),
            anchor: "anchor-1".to_owned(),
            ceremony_id: "recovery-1".to_owned(),
            expires_at: Timestamp(300_000),
        }),
        DomainEvent::RecoveryUpdated(RecoveryCeremony {
            phase: RecoveryPhase::Recovered(CeremonyAccount {
                local_account_id: "a-1".to_owned(),
                display_name: "Alex".to_owned(),
                networking: Networking::Pending,
            }),
            account_id: AccountId::new("a-1"),
            anchor: "anchor-1".to_owned(),
            ceremony_id: "recovery-1".to_owned(),
            expires_at: Timestamp(300_000),
        }),
        DomainEvent::RecoveryUpdated(RecoveryCeremony {
            phase: RecoveryPhase::Failed(CeremonyFailure::ConfirmationFailed),
            account_id: AccountId::new("a-1"),
            anchor: String::new(),
            ceremony_id: String::new(),
            expires_at: Timestamp(0),
        }),
        DomainEvent::AccountRemoved { account_id: AccountId::new("a-1") },
        DomainEvent::AccountSessionEnded {
            account_id: AccountId::new("a-1"),
            reason: AccountRemovalReason::RemoteDeleted,
        },
        DomainEvent::AgentsListed { records: vec![sample_agent()], journal_cursor: "c-1".into() },
        DomainEvent::AgentRecordUpdated(Box::new(sample_agent())),
        DomainEvent::AgentRosterStateChanged(AgentRosterState::Offline),
        DomainEvent::AgentCursorReset,
        DomainEvent::AgentCreationUpdated(sample_creation()),
        DomainEvent::AgentCatalogLoaded(AgentCatalog {
            prx_version: "1.0".into(),
            revision: "c-1".into(),
            models: vec![CatalogModel {
                provider: "anthropic".into(),
                model: "model-x".into(),
                credentials_ready: true,
            }],
            tools: vec![CatalogTool { name: "file_read".into(), read_only: true }],
            default_autonomy: "full".into(),
            reserved_names: vec!["main".into()],
        }),
        DomainEvent::AgentSettingsChanged {
            agent_anchor: "agent-anchor".into(),
            settings: AgentSettings::default(),
            voice_call_capable: Some(true),
        },
        DomainEvent::AuraHostUpdated(AuraHostStatus {
            state: AuraHostState::Running,
            protocol_version: AURA_PROTOCOL_VERSION.to_owned(),
            baseline_context_tokens: AURA_BASELINE_CONTEXT_TOKENS,
            ready: true,
            socket_path: Some("/tmp/aura.sock".to_owned()),
            pid: Some(4242),
            active_sessions: 1,
            live_engines: AuraLiveEngines { vad: 1, asr: 1, tts: 1, mt: 0, refine: 0 },
            problems: Vec::new(),
            refusal: None,
        }),
        DomainEvent::AuraModelsChecked(AuraModelsReport {
            ready: false,
            mode: AuraHostMode::CallTranslation,
            near_lang: Some("zh".to_owned()),
            far_lang: Some("en".to_owned()),
            voice_id: Some("default".to_owned()),
            problems: vec![AuraModelProblem {
                role: "mt".to_owned(),
                slot: "primary".to_owned(),
                kind: "model_not_installed".to_owned(),
                message: "Translation model missing".to_owned(),
                model_id: "aura-mt-0.6b".to_owned(),
                size_bytes: Some(629_145_600),
            }],
            refusal: None,
        }),
        DomainEvent::AgentHostUpdated(AgentHostStatus {
            state: AgentHostState::Running,
            prx_version: Some("0.1.0".into()),
            refusal: None,
            state_dir: Some("/state/prx".into()),
            applied: true,
            nonce: 1,
            changes_runtime: false,
        }),
        DomainEvent::AgentJobsUpdated {
            agent: "agent-anchor".into(),
            jobs: vec![AgentJob {
                id: "job-1".into(),
                kind: AgentJobKind::Cron,
                creator_agent: None,
            }],
        },
        DomainEvent::AgentApprovalsUpdated(vec![AgentApproval {
            approval_id: "ap-1".into(),
            conversation_id: "conv-1".into(),
            status: "pending".into(),
            agent: "agent-1".into(),
            tool: "shell".into(),
            preview: "ls".into(),
            expires_at: Some(1_900_000_000),
        }]),
        DomainEvent::AgentProgressUpdated(AgentProgress {
            context_id: ContextId::new("c-1"),
            agent: "agent-1".into(),
            run_id: "run-1".into(),
            idx: 1,
            kind: "tool".into(),
            state: None,
            tool: Some("web_search".into()),
            task_id: Some("turn-1.web_search-1".into()),
            turn_id: Some("turn-1".into()),
            updated_at: Timestamp(1_000),
        }),
        DomainEvent::DaemonInfoUpdated(DaemonInfo {
            socket_path: "/tmp/rfd.sock".to_owned(),
            open_accounts: 1,
        }),
        DomainEvent::SyncStatusChanged(SyncStatus {
            mode: SyncMode::Stream,
            reason: None,
            cursor: Some(7),
            daemon_sync: Some(DaemonSyncState::Running),
            last_run: Some(Timestamp(9)),
            unrouted: Some(1),
        }),
        DomainEvent::ListingsLoaded(Listing::ALL.to_vec()),
        DomainEvent::EffectSucceeded { method: "node.add".to_owned() },
        DomainEvent::MomentRemoved { moment_id: MomentId::new("m-1") },
        DomainEvent::UsernameStatusUpdated(UsernameStatus::Unavailable("refused".to_owned())),
        DomainEvent::OwnContactCardUpdated(ContactCard {
            text: "card-text".to_owned(),
            link: Some("ramflux:contact/card".to_owned()),
        }),
        DomainEvent::SchemaGateChanged {
            account_id: AccountId::new("a"),
            gate: SchemaGate::UpdateApp,
            generation: Some(1),
        },
        DomainEvent::AccountNetworkingFailed {
            account_id: AccountId::new("a"),
            code: FailureCode::Daemon("CustodyForkFenced".into()),
        },
        DomainEvent::EffectFailed(EffectFailure {
            method: "grant.approve".to_owned(),
            code: FailureCode::Daemon("ValidationFailed".to_owned()),
            message: "approval expired".to_owned(),
            context_id: Some("c-1".to_owned()),
        }),
        DomainEvent::CallUpserted(Call {
            id: CallId::new("k-1"),
            context_id: ContextId::new("c-1"),
            peer: ParticipantId::new("p-1"),
            caller: ParticipantId::new("p-1"),
            direction: CallDirection::Incoming,
            state: CallState::Ended(CallEndReason::Timeout),
            version: 2,
            started_at: Timestamp(10),
            answered_at: None,
            ended_at: Some(Timestamp(45_010)),
            failure_reason: Some(CallFailureReason::RelayUnavailable),
            video_offered: true,
            video_negotiated: true,
            local_video_enabled: false,
            peer_video_enabled: true,
            local_receive_enabled: true,
            peer_receive_enabled: false,
            local_revision: 2,
            peer_revision: 3,
            max_rung: 3,
            order: Some(OrderKey { hlc: 9, author: "a/d".into(), device_sequence: 3 }),
        }),
        DomainEvent::ContactRequestsListed(vec![contact_request()]),
        DomainEvent::ContactRequestUpserted(ContactRequest {
            state: RequestState::Declined,
            direction: RequestDirection::Outgoing,
            ..contact_request()
        }),
        DomainEvent::ContactRequestPolicyUpdated(RequestPolicy::AutoAccept),
        DomainEvent::AccountReachUpdated(Some(ramflux_desktop_core::AccountReachState {
            mode: ramflux_desktop_core::AccountReachMode::Open,
            revision: 2,
        })),
        DomainEvent::CallAlwaysRelayUpdated(Some(true)),
        DomainEvent::CallTranslationUpdated(CallTranslationState {
            call_id: CallId::new("k-1"),
            enabled: true,
            session_id: Some("sess-1".to_owned()),
            near_lang: Some("zh".to_owned()),
            far_lang: Some("en".to_owned()),
            near_mix_policy: CallTranslationMixPolicy::DuckOriginal,
            far_mix_policy: CallTranslationMixPolicy::TranslationOnly,
            voice_id: Some("default".to_owned()),
            peer_voice_cloning: false,
            last_error: None,
        }),
        DomainEvent::CallTranslationSubtitleReceived(CallTranslationSubtitle {
            call_id: CallId::new("k-1"),
            session_id: "sess-1".to_owned(),
            source_lane: CallTranslationLane::Near,
            target_lane: CallTranslationLane::Far,
            near_lang: "zh".to_owned(),
            far_lang: "en".to_owned(),
            segment_id: 1,
            clause_index: 0,
            src_text: "hello".to_owned(),
            dst_text: "bonjour".to_owned(),
            provisional: false,
        }),
        DomainEvent::VoiceNotePlayed {
            context_id: ContextId::new("c-1"),
            moment_id: MomentId::new("m-1"),
        },
        DomainEvent::ContactRequestFloorsUpdated(ramflux_desktop_core::RequestFloors {
            retained: 4096,
            clearable: 12,
            limit: 4096,
            saturated: true,
        }),
        DomainEvent::ContactRequestsReadFailed("Unavailable".to_owned()),
        DomainEvent::BackupJobUpdated(Box::new(BackupJob {
            id: BackupJobId::new("j-1"),
            kind: BackupJobKind::Restore,
            path: "/tmp/b".to_owned(),
            phase: BackupPhase::Done,
            version: 7,
            started_at: Timestamp(10),
            finished_at: Some(Timestamp(90)),
            progress: BackupProgress {
                category: BackupCategory::Attachments,
                items_done: 3,
                items_total: Some(3),
                bytes_done: 30,
                bytes_total: Some(30),
            },
            summary: None,
            preview: Some(RestorePreview {
                account_id: AccountId::new("a-1"),
                account_label: Some("Me".to_owned()),
                created_at: Timestamp(5),
                counts: BackupCounts { messages: 2, attachments: 1, ..BackupCounts::default() },
                file_bytes: 30,
                merge: true,
                attachments: AttachmentCheck {
                    verified: 1,
                    missing: 1,
                    unavailable_at_source: 1,
                    ..AttachmentCheck::default()
                },
            }),
            report: Some(RestoreReport {
                restored: BackupCounts { messages: 1, ..BackupCounts::default() },
                kept_newer: BackupCounts { messages: 1, ..BackupCounts::default() },
                attachments: AttachmentCheck {
                    verified: 1,
                    mismatched: 0,
                    missing: 1,
                    unavailable_at_source: 1,
                    local_missing_kept: 2,
                },
            }),
            failure: Some(BackupFailure::InsufficientSpace { needed: Some(9), available: None }),
        })),
    ];
    for (i, kind) in all_moment_kinds().into_iter().enumerate() {
        let id = format!("m-{i}");
        events.push(added(moment(&id, "c-1", 100, kind, Lifecycle::NeedsMe)));
    }
    events
}

fn contact_request() -> ContactRequest {
    ContactRequest {
        id: "rq-1".to_owned(),
        peer: ParticipantId::new("p-1"),
        direction: RequestDirection::Incoming,
        state: RequestState::Pending,
        note: Some("from the meetup".to_owned()),
        held_messages: 2,
        preview: Some("hi there".to_owned()),
        expires_at: Some(Timestamp(604_800_000)),
    }
}

fn sample_persona() -> AgentPersona {
    AgentPersona {
        name: "Research helper".into(),
        avatar: "preset:spark:teal".into(),
        responsibility: "Reads papers".into(),
    }
}

fn sample_request() -> AgentCreateRequest {
    AgentCreateRequest {
        persona: sample_persona(),
        config: AgentConfig {
            provider: "anthropic".into(),
            model: "model-x".into(),
            autonomy: "full".into(),
            tools: AgentTools::None,
            prompt: None,
            max_concurrent_turns: 1,
            max_cost_per_day_cents: 100,
            voice_enabled: true,
            voice_preset: Some("alloy".into()),
        },
        access: AgentAccess::owner_only(),
    }
}

fn sample_agent() -> AgentRecord {
    AgentRecord {
        agent_anchor: "agent-anchor".into(),
        custodian_anchor: "a-1".into(),
        persona: sample_persona(),
        lifecycle: AgentLifecycle::Active,
        access: AgentAccess::owner_only(),
        role: "named".into(),
        base: serde_json::json!({"id": "base-1"}),
        runtime_name: "a_name".into(),
        settings: Some(AgentSettings {
            provider: "anthropic".into(),
            model: "model-x".into(),
            autonomy: "full".into(),
            prompt: None,
            tools: vec!["*".into()],
            enabled: true,
            max_concurrent_turns: Some(2),
            max_cost_per_day_cents: None,
            revision: Some("r-1".into()),
            voice_enabled: true,
            voice_preset: Some("alloy".into()),
        }),
        voice_call_capable: true,
    }
}

fn sample_creation() -> AgentCreation {
    AgentCreation {
        request_id: "req-1".into(),
        request_hash: "hash-1".into(),
        state: AgentCreationState::Failed(AgentRefusal::PrxSpawn),
        agent_anchor: None,
        expires_at: None,
    }
}

fn all_intent_kinds() -> Vec<IntentKind> {
    let mut all = all_intent_kinds_base();
    all.extend(mls_samples::intents());
    all.extend([
        IntentKind::LoadOwnAvatar,
        IntentKind::SetOwnAvatar { source_path: "/tmp/a.png".to_owned() },
        IntentKind::RemoveOwnAvatar,
        IntentKind::LoadContactAvatar { contact: ParticipantId::new("p-1") },
    ]);
    all
}

fn all_intent_kinds_base() -> Vec<IntentKind> {
    vec![
        IntentKind::AnswerContactRequest {
            request_id: "rq-1".to_owned(),
            answer: RequestAnswer::Block,
        },
        IntentKind::SetContactRequestPolicy { policy: RequestPolicy::Manual },
        IntentKind::ClearRequestFloors,
        IntentKind::RetryMessage { moment_id: MomentId::new("m-1") },
        IntentKind::RetryHistoryErase { moment_id: MomentId::new("m-1") },
        IntentKind::SendMessage { context_id: ContextId::new("c-1"), text: "hi".into() },
        IntentKind::ReplyMessage { moment_id: MomentId::new("m-1"), text: "re".into() },
        IntentKind::EditMessage { moment_id: MomentId::new("m-1"), text: "ed".into() },
        IntentKind::ReactMessage {
            moment_id: MomentId::new("m-1"),
            token: "thumbs_up".into(),
            remove: false,
        },
        IntentKind::DeleteMessage { moment_id: MomentId::new("m-1"), scope: DeleteScope::Everyone },
        IntentKind::AddContactByUsername { name: "ana".into() },
        IntentKind::ResolveUsername { name: "@ana".into() },
        IntentKind::UsernameStatusRefresh { operation_id: Some("op-1".into()) },
        IntentKind::StartConversation {
            context_id: ContextId::new("c-new"),
            participant_id: ParticipantId::new("p-ana"),
            text: "hi".into(),
        },
        IntentKind::AttachObject { context_id: ContextId::new("c-1"), path: "/tmp/a.txt".into() },
        IntentKind::SurfaceAction {
            moment_id: MomentId::new("m-1"),
            surface_id: SurfaceId::new("s-1"),
            action_id: "run".into(),
            values: json!({ "count": 2 }),
            surface_hash: SurfaceHash::new("sha256:abc"),
            version: 2,
        },
        IntentKind::RequestSurfaceUpdate {
            moment_id: MomentId::new("m-1"),
            surface_id: SurfaceId::new("s-1"),
        },
        IntentKind::CardOpen {
            moment_id: MomentId::new("m-1"),
            surface_id: SurfaceId::new("s-1"),
            locale: "en".into(),
            dark: false,
        },
        IntentKind::CardInteract {
            moment_id: MomentId::new("m-1"),
            surface_id: SurfaceId::new("s-1"),
            key: "field".into(),
            event: CardInput::Input { value: json!("text") },
            seen: CardSeen::default(),
        },
        IntentKind::CardSlotAnswer {
            moment_id: MomentId::new("m-1"),
            surface_id: SurfaceId::new("s-1"),
            slot_id: "[link,link-1]".into(),
            outcome: CardSlotOutcome::Cancel,
            seen: CardSeen::default(),
        },
        IntentKind::CardSuspendAll,
        IntentKind::CardResumeAll,
        IntentKind::CardPresent {
            moment_id: MomentId::new("m-1"),
            surface_id: SurfaceId::new("s-1"),
            locale: "ar".into(),
            dark: true,
        },
        IntentKind::CardSubmit {
            moment_id: MomentId::new("m-1"),
            surface_id: SurfaceId::new("s-1"),
        },
        IntentKind::CardApprove {
            moment_id: MomentId::new("m-1"),
            surface_id: SurfaceId::new("s-1"),
        },
        IntentKind::CardLoadImage {
            moment_id: MomentId::new("m-1"),
            surface_id: SurfaceId::new("s-1"),
            slot_id: "[image,k-1]".into(),
        },
        IntentKind::CardRefresh {
            moment_id: MomentId::new("m-1"),
            surface_id: SurfaceId::new("s-1"),
        },
        IntentKind::CardSuspend {
            moment_id: MomentId::new("m-1"),
            surface_id: SurfaceId::new("s-1"),
        },
        IntentKind::CardDispose {
            moment_id: MomentId::new("m-1"),
            surface_id: SurfaceId::new("s-1"),
        },
        IntentKind::CardRetainVisible { surface_ids: BTreeSet::from([SurfaceId::new("s-1")]) },
        IntentKind::Approve { grant_id: GrantId::new("g-1") },
        IntentKind::Deny { grant_id: GrantId::new("g-1") },
        IntentKind::Reveal { moment_id: MomentId::new("m-1") },
        IntentKind::ResolveConflict {
            moment_id: MomentId::new("m-1"),
            resolution: ConflictResolution::KeepLocal,
        },
        IntentKind::StartTask {
            context_id: ContextId::new("c-1"),
            assignee: ParticipantId::new("p-orbit"),
            text: "Plan a trip".into(),
        },
        IntentKind::AcceptTaskProposal { task_id: TaskId::new("t-1") },
        IntentKind::CancelTask { task_id: TaskId::new("t-1") },
        IntentKind::StopAgentTurn {
            context_id: ContextId::new("c-1"),
            agent_account_id: "p-orbit".into(),
            turn_id: Some("turn-1".into()),
        },
        IntentKind::RetryTaskDecision { task_id: TaskId::new("t-1") },
        IntentKind::PinContext { context_id: ContextId::new("c-1") },
        IntentKind::UnpinContext { context_id: ContextId::new("c-1") },
        IntentKind::AcceptContact { moment_id: MomentId::new("m-1") },
        IntentKind::RejectContact { moment_id: MomentId::new("m-1") },
        IntentKind::AcceptIdentityChange {
            participant_id: ParticipantId::new("p-1"),
            new_anchor: "A2".to_owned(),
        },
        IntentKind::ReadIdentityState { participant_id: ParticipantId::new("p-1") },
        IntentKind::ReadConversationSecurity { context_id: ContextId::new("c-1") },
        IntentKind::AddContact { participant_id: ParticipantId::new("principal-ana") },
        IntentKind::AddContactCard {
            card: "ramflux:contact/card".to_owned(),
            replace_provisional_root: Some("root-old".to_owned()),
        },
        IntentKind::ExportContactCard,
        IntentKind::Contact {
            participant_id: ParticipantId::new("p-1"),
            action: ContactAction::Remove,
        },
        IntentKind::AcceptHandoff { moment_id: MomentId::new("m-1") },
        IntentKind::DeclineHandoff { moment_id: MomentId::new("m-1") },
        IntentKind::MuteContext { context_id: ContextId::new("c-1"), muted: true },
        IntentKind::ArchiveContext { context_id: ContextId::new("c-1"), archived: true },
        IntentKind::HideContext { context_id: ContextId::new("c-1"), hidden: true },
        IntentKind::PurgeContext { context_id: ContextId::new("c-1") },
        IntentKind::SetDisappearing { context_id: ContextId::new("c-1"), seconds: Some(60) },
        IntentKind::PullObject { object_id: ObjectId::new("o-1") },
        IntentKind::SaveObject { object_id: ObjectId::new("o-1"), path: "/tmp/o".into() },
        IntentKind::RetryTransfer { object_id: ObjectId::new("o-1") },
        IntentKind::PauseTransfer { object_id: ObjectId::new("o-1") },
        IntentKind::ResumeTransfer { object_id: ObjectId::new("o-1") },
        IntentKind::OpenObject { object_id: ObjectId::new("o-1") },
        IntentKind::AttachMedia {
            context_id: ContextId::new("c-1"),
            paths: vec!["/tmp/a.jpg".into(), "/tmp/b.gif".into()],
            caption: "two".into(),
            mentions: Vec::new(),
        },
        IntentKind::SendSticker {
            context_id: ContextId::new("c-1"),
            file_name: "rf-sticker-fluent3d-rofl.webp".into(),
            payload_base64: "UklGRg".into(),
            thumb_base64: "UklGRg".into(),
            width: 256,
            height: 256,
            thumb_width: 192,
            thumb_height: 192,
        },
        IntentKind::SendVoiceNote {
            context_id: ContextId::new("c-1"),
            path: "/tmp/voice.m4a".into(),
            mime_type: "audio/mp4".into(),
            duration_ms: 12_340,
            waveform: vec![20; 64],
            caption: String::new(),
            reply_to: None,
            mentions: Vec::new(),
        },
        IntentKind::MarkVoiceNotePlayed {
            context: ContextId::new("c-1"),
            message_id: MomentId::new("m-1"),
        },
        IntentKind::RevokeGrant { grant_id: GrantId::new("g-1") },
        IntentKind::RevokeStandingApproval { approval_id: StandingApprovalId::new("sa-1") },
        IntentKind::AddNode { url: "https://node.example.test".into() },
        IntentKind::ConfirmNode {
            node_id: NodeId::new("n-1"),
            pin_source: PinSource::Manual,
            operator_key: None,
        },
        IntentKind::LockAccount { account_id: AccountId::new("a-1") },
        IntentKind::RevokeDevice { device_id: DeviceId::new("dev-2") },
        IntentKind::RenameDevice { device_id: DeviceId::new("dev-2"), label: "Laptop".into() },
        IntentKind::SyncDevices { direction: SyncDirection::Export, path: "/tmp/s".into() },
        IntentKind::ProbeNode { node_id: NodeId::new("n-1") },
        IntentKind::RemoveNode { node_id: NodeId::new("n-1") },
        IntentKind::SetDefaultNode { node_id: NodeId::new("n-1") },
        IntentKind::SetNodeEnabled { node_id: NodeId::new("n-1"), enabled: false },
        IntentKind::ExportDiagnostics { path: "/tmp/d".into() },
        IntentKind::ConfigureAppLock {
            account_id: AccountId::new("a-1"),
            enabled: true,
            timeout_ms: 60_000,
        },
        IntentKind::LockAppNow { account_id: AccountId::new("a-1") },
        IntentKind::AppLockLifecycle {
            account_id: AccountId::new("a-1"),
            phase: AppLockPhase::Background,
        },
        IntentKind::StartCall { context_id: "c-1".into(), video: true },
        IntentKind::SetAccountReach { mode: ramflux_desktop_core::AccountReachMode::Open },
        IntentKind::StartOpenConversation { name: "@ana".into(), text: "hi".into() },
        IntentKind::ReplyContactRequest { request_id: "rq-1".into(), text: "hello".into() },
        IntentKind::SetCallAlwaysRelay { always_relay: true },
        IntentKind::AnswerCall { call_id: "k-1".into(), video: true },
        IntentKind::RejectCall { call_id: "k-1".into() },
        IntentKind::HangUpCall { call_id: "k-1".into() },
        IntentKind::SetCallVideo { call_id: "k-1".into(), enabled: true },
        IntentKind::SetCallTranslation {
            call_id: "k-1".into(),
            enabled: true,
            near_lang: Some("zh".into()),
            far_lang: Some("en".into()),
            near_mix_policy: Some(CallTranslationMixPolicy::DuckOriginal),
            far_mix_policy: Some(CallTranslationMixPolicy::TranslationOnly),
            voice_id: Some("default".into()),
            peer_voice_cloning: Some(false),
        },
        IntentKind::CancelBackupJob { job_id: "j-1".into() },
        IntentKind::BeginCeremony { label: "Alex".into() },
        IntentKind::ShowRecoveryPhrase,
        IntentKind::HideRecoveryPhrase,
        IntentKind::CancelCeremony,
        IntentKind::AgentCreate { owner_id: AccountId::new("a-1"), request: sample_request() },
        IntentKind::AgentOperationRefresh { request_id: "req-1".into() },
        IntentKind::AgentJobsRefresh { agent: "agent-anchor".into() },
        IntentKind::AgentWatchRefresh,
        IntentKind::AuraRuntimeStatus,
        IntentKind::AuraRuntimeManage { action: AuraRuntimeManageAction::Start },
        IntentKind::AuraRuntimeCheckModels {
            mode: AuraHostMode::AgentWork,
            near_lang: Some("zh".into()),
            far_lang: Some("en".into()),
            voice_id: Some("default".into()),
        },
        IntentKind::AgentCatalogRefresh,
        IntentKind::AgentApprovalsRefresh,
        IntentKind::AgentRead { agent: "agent-anchor".into() },
        IntentKind::AgentUpdate {
            owner_id: AccountId::new("a-1"),
            agent: "agent-anchor".into(),
            revision: Some("r-1".into()),
            change: AgentChange {
                provider: Some("anthropic".into()),
                model: Some("model-x".into()),
                autonomy: Some("supervised".into()),
                prompt: PromptChange::Reset,
                tools: Some(vec!["file_read".into()]),
                limits: LimitsChange::Set {
                    max_concurrent_turns: Some(2),
                    max_cost_per_day_cents: None,
                },
                voice_enabled: Some(true),
                voice_preset: VoicePresetChange::Set("nova".into()),
            },
            confirm_high_risk: false,
        },
        IntentKind::AgentSwitch {
            owner_id: AccountId::new("a-1"),
            agent: "agent-anchor".into(),
            revision: Some("r-1".into()),
            enabled: false,
        },
        IntentKind::AgentPersonaEdit { agent: "agent-anchor".into(), persona: sample_persona() },
        IntentKind::AgentAccessSet {
            agent: "agent-anchor".into(),
            access: AgentAccess::owner_only(),
        },
        IntentKind::AgentDelete { agent: "agent-anchor".into() },
        IntentKind::AgentJob {
            owner_id: AccountId::new("a-1"),
            agent: "agent-anchor".into(),
            kind: AgentJobKind::XinTask,
            id: "job-1".into(),
            action: AgentJobAction::Pause,
        },
        IntentKind::AgentApprovalDecide {
            owner_id: AccountId::new("a-1"),
            approval_id: "ap-1".into(),
            approved: true,
        },
        IntentKind::AgentRuntime {
            action: AgentRuntimeAction::Install,
            provider: "anthropic".into(),
            model: "model-x".into(),
            key: Some(SecretInput::new("sk-test")),
            nonce: 1,
            confirmed_path: Some("/usr/local/bin/prx".into()),
        },
        IntentKind::BeginRecovery { account_id: AccountId::new("a-1") },
        IntentKind::RemoveLocalAccount { account: AccountId::new("a-1") },
        IntentKind::UnlinkSelfDevice {
            account: AccountId::new("a-1"),
            allow_offline_force_local: false,
        },
        IntentKind::CancelRecovery,
    ]
}

fn all_ui_event_kinds() -> Vec<UiEventKind> {
    let mut all = all_ui_event_kinds_base();
    all.extend(mls_samples::ui_events());
    all.extend([
        UiEventKind::OwnAvatarLoadRequested,
        UiEventKind::OwnAvatarSetRequested { source_path: "/tmp/a.png".to_owned() },
        UiEventKind::OwnAvatarRemoveRequested,
        UiEventKind::ContactAvatarLoadRequested { contact: ParticipantId::new("p-1") },
    ]);
    all
}

fn all_ui_event_kinds_base() -> Vec<UiEventKind> {
    vec![
        UiEventKind::RetryMessagePressed,
        UiEventKind::RetryHistoryErasePressed,
        UiEventKind::CopyMessagePressed,
        UiEventKind::SubmitMessage { text: "hi".into() },
        UiEventKind::ReplyPressed,
        UiEventKind::EditPressed,
        UiEventKind::MessageReactPressed { token: "thumbs_up".into(), remove: false },
        UiEventKind::DeleteForMePressed,
        UiEventKind::DeleteForEveryonePressed,
        UiEventKind::SubmitReply { target: MomentId::new("m-1"), text: "re".into() },
        UiEventKind::SubmitEdit { target: MomentId::new("m-1"), text: "ed".into() },
        UiEventKind::AddContactByUsernameRequested { name: "@ana".into() },
        UiEventKind::ResolveUsernameRequested { name: "@ana".into() },
        UiEventKind::UsernameStatusRefreshRequested { operation_id: Some("op-1".into()) },
        UiEventKind::AccountReachSwitched { open: true },
        UiEventKind::CallAlwaysRelaySwitched { always_relay: true },
        UiEventKind::UnlinkSelfDevicePressed {
            account_id: AccountId::new("a-1"),
            allow_offline_force_local: false,
        },
        UiEventKind::RemoveLocalAccountPressed { account_id: AccountId::new("a-1") },
        UiEventKind::StartOpenConversationSubmitted { name: "ana".into(), text: "hi".into() },
        UiEventKind::ReplyContactRequestSubmitted {
            request_id: "rq-1".into(),
            text: "hello".into(),
        },
        UiEventKind::StartConversationRequested {
            context_id: ContextId::new("c-new"),
            participant_id: ParticipantId::new("p-ana"),
            text: "hi".into(),
        },
        UiEventKind::AttachFile { path: "/tmp/a.txt".into() },
        UiEventKind::AttachMedia { paths: vec!["/tmp/a.jpg".into()], caption: String::new() },
        UiEventKind::SendSticker {
            file_name: "rf-sticker-fluent3d-rofl.webp".into(),
            payload_base64: "UklGRg".into(),
            thumb_base64: "UklGRg".into(),
            width: 256,
            height: 256,
            thumb_width: 192,
            thumb_height: 192,
        },
        UiEventKind::SendVoiceNote {
            path: "/tmp/voice.m4a".into(),
            mime_type: "audio/mp4".into(),
            duration_ms: 12_340,
            waveform: vec![20; 64],
            caption: String::new(),
            reply_to: None,
        },
        UiEventKind::VoiceNotePlayed,
        UiEventKind::ActionInvoked {
            action_id: "run".into(),
            values: json!(null),
            surface_hash: SurfaceHash::new("sha256:abc"),
            version: 2,
        },
        UiEventKind::SurfaceUpdateRequested,
        UiEventKind::CardInteracted {
            key: "field".into(),
            event: CardInput::Activate,
            seen: CardSeen::default(),
        },
        UiEventKind::CardSlotAnswered {
            slot_id: "[approval,root]".into(),
            outcome: CardSlotOutcome::Deny,
            seen: CardSeen::default(),
        },
        UiEventKind::CardSubmitRetried,
        UiEventKind::ApprovePressed,
        UiEventKind::DenyPressed,
        UiEventKind::RevealPressed,
        UiEventKind::ConflictResolved { resolution: ConflictResolution::KeepRemote },
        UiEventKind::TaskRequested {
            assignee: ParticipantId::new("p-orbit"),
            text: "Summarize".into(),
        },
        UiEventKind::AgentTurnStopRequested {
            agent_account_id: "p-orbit".into(),
            turn_id: Some("turn-1".into()),
        },
        UiEventKind::ProposalAccepted,
        UiEventKind::CancelPressed,
        UiEventKind::RetryDecisionPressed,
        UiEventKind::PinToggled { pinned: true },
        UiEventKind::ContactAnswered { accept: false },
        UiEventKind::ExpandToggled { expanded: true },
        UiEventKind::MuteToggled { muted: true },
        UiEventKind::ContextArchiveRequested { context_id: ContextId::new("c-1"), archived: true },
        UiEventKind::ContextHideRequested { context_id: ContextId::new("c-1"), hidden: true },
        UiEventKind::ContextPurgeRequested { context_id: ContextId::new("c-1") },
        UiEventKind::DisappearingChosen { seconds: None },
        UiEventKind::ReviewIdentityPressed { participant_id: ParticipantId::new("p-1") },
        UiEventKind::AcceptIdentityPressed {
            participant_id: ParticipantId::new("p-1"),
            new_anchor: "A2".to_owned(),
        },
        UiEventKind::AddContactRequested { participant_id: ParticipantId::new("principal-ana") },
        UiEventKind::AddContactCardRequested {
            card: "ramflux:contact/card".to_owned(),
            replace_provisional_root: None,
        },
        UiEventKind::ShareContactCardRequested,
        UiEventKind::ContactActionPressed {
            participant_id: ParticipantId::new("p-1"),
            action: ContactAction::Block,
        },
        UiEventKind::HandoffAnswered { accept: true },
        UiEventKind::ObjectActionPressed {
            object_id: ObjectId::new("o-1"),
            action: ObjectAction::Save { path: "/tmp/o".into() },
        },
        UiEventKind::ObjectActionPressed {
            object_id: ObjectId::new("o-1"),
            action: ObjectAction::Pause,
        },
        UiEventKind::ObjectActionPressed {
            object_id: ObjectId::new("o-1"),
            action: ObjectAction::Resume,
        },
        UiEventKind::ObjectActionPressed {
            object_id: ObjectId::new("o-1"),
            action: ObjectAction::Open,
        },
        UiEventKind::RevokeGrantPressed { grant_id: GrantId::new("g-1") },
        UiEventKind::RevokeStandingPressed { approval_id: StandingApprovalId::new("sa-1") },
        UiEventKind::AgentApprovalPressed {
            owner_id: AccountId::new("a-1"),
            approval_id: "ap-1".to_owned(),
            approved: true,
        },
        UiEventKind::AddNodeRequested { url: "https://node.example.test".into() },
        UiEventKind::ConfirmNodePressed { node_id: NodeId::new("n-1"), operator_key: None },
        UiEventKind::NodeActionPressed {
            node_id: NodeId::new("n-1"),
            action: NodeAction::SetEnabled(false),
        },
        UiEventKind::AppLockConfigureRequested {
            account_id: AccountId::new("a-1"),
            enabled: false,
            timeout_ms: 0,
        },
        UiEventKind::AppLockNowPressed { account_id: AccountId::new("a-1") },
        UiEventKind::RevokeDevicePressed { device_id: DeviceId::new("dev-2") },
        UiEventKind::RenameDevicePressed {
            device_id: DeviceId::new("dev-2"),
            label: "Laptop".into(),
        },
        UiEventKind::DeviceSyncRequested {
            direction: SyncDirection::Export,
            path: "/tmp/s".into(),
        },
        UiEventKind::DiagnosticsExportRequested { path: "/tmp/d".into() },
        UiEventKind::FieldChanged { value: "x".into() },
        UiEventKind::FocusMomentRequested { moment_id: "m-1".into() },
        UiEventKind::CallStartRequested { video: true },
        UiEventKind::ContactRequestAnswered {
            request_id: "rq-1".to_owned(),
            answer: RequestAnswer::Decline,
        },
        UiEventKind::ContactRequestPolicySwitched { auto_accept: true },
        UiEventKind::ClearRequestFloorsPressed,
        UiEventKind::CallAnswered { call_id: "k-1".into(), accept: false, video: false },
        UiEventKind::CallHangUpPressed { call_id: "k-1".into() },
        UiEventKind::CallVideoToggled { call_id: "k-1".into(), enabled: true },
        UiEventKind::CallTranslationToggled {
            call_id: "k-1".into(),
            enabled: true,
            near_lang: Some("zh".into()),
            far_lang: Some("en".into()),
            near_mix_policy: Some(CallTranslationMixPolicy::DuckOriginal),
            far_mix_policy: Some(CallTranslationMixPolicy::DuckOriginal),
            voice_id: Some("default".into()),
            peer_voice_cloning: Some(false),
        },
    ]
}

#[test]
fn every_domain_event_variant_round_trips_in_an_envelope() {
    let events = all_domain_events();
    let names: BTreeSet<_> = events.iter().map(domain_event_name).collect();
    assert_eq!(names.len(), DOMAIN_EVENT_VARIANTS, "a DomainEvent variant has no sample");
    for (seq, event) in events.into_iter().enumerate() {
        let env = EventEnvelope::new(seq as u64 + 1, Timestamp(1_000), event);
        let text = serde_json::to_string(&env).expect("serialize envelope");
        let back: EventEnvelope = serde_json::from_str(&text).expect("deserialize envelope");
        assert_eq!(back, env);
        assert_eq!(back.schema, EVENT_SCHEMA);
    }
}

#[test]
fn every_moment_kind_variant_round_trips() {
    let kinds = all_moment_kinds();
    let names: BTreeSet<_> = kinds.iter().map(moment_kind_name).collect();
    assert_eq!(names.len(), MOMENT_KIND_VARIANTS, "a MomentKind variant has no sample");
    for kind in kinds {
        let text = serde_json::to_string(&kind).expect("serialize kind");
        let back: MomentKind = serde_json::from_str(&text).expect("deserialize kind");
        assert_eq!(back, kind);
    }
}

#[test]
fn every_serializable_intent_kind_round_trips() {
    let kinds = all_intent_kinds();
    let names: BTreeSet<_> = kinds.iter().map(intent_kind_name).collect();
    assert_eq!(names.len(), SERIALIZABLE_INTENT_VARIANTS, "an IntentKind variant has no sample");
    for kind in kinds {
        let intent = Intent::agent(ParticipantId::new("p-1"), kind)
            .confirmed_by_human(ConfirmationIssuer::new().issue_tap());
        let first = serde_json::to_value(&intent).expect("serialize intent");
        let back: Intent = serde_json::from_value(first.clone()).expect("deserialize intent");
        let mut second = serde_json::to_value(&back).expect("re-serialize intent");
        second["confirmed_by"] = first["confirmed_by"].clone();
        assert_eq!(first, second, "everything but the confirmation round-trips");
        assert_eq!(back.proposed_by, intent.proposed_by);
        assert!(intent.confirmed_by.is_some());
        assert!(back.confirmed_by.is_none(), "a deserialized intent is never confirmed");
        assert_eq!(first["confirmed_by"]["gesture"], "Tap");
    }
}

#[test]
fn secret_intents_refuse_to_serialize() {
    let secret = || SecretInput::new("correct horse");
    let kinds = [
        IntentKind::Unlock { account_id: AccountId::new("a-1"), secret: secret() },
        IntentKind::RotatePassphrase {
            account_id: AccountId::new("a-1"),
            current: secret(),
            next: secret(),
        },
        IntentKind::CreateBackup {
            account_id: AccountId::new("a-1"),
            path: "/tmp/b".into(),
            secret: secret(),
            allow_missing_attachments: false,
        },
        IntentKind::VerifyRestore { path: "/tmp/b".into(), secret: secret() },
        IntentKind::InstallRestore { job_id: "j-1".into(), code: secret() },
        IntentKind::ClaimUsername {
            account_id: AccountId::new("a-1"),
            name: "ana".into(),
            secret: secret(),
        },
    ];
    for kind in kinds {
        assert_eq!(intent_kind_name(&kind), "secret");
        let intent = Intent::human(kind);
        assert!(serde_json::to_string(&intent).is_err(), "secret intents must not serialize");
    }
    for name in [
        "Unlock",
        "CreateAccount",
        "ActivateDevice",
        "RotatePassphrase",
        "CreateBackup",
        "VerifyRestore",
        "InstallRestore",
        "ClaimUsername",
    ] {
        let text = format!(r#"{{"{name}":{{"account_id":"a-1"}}}}"#);
        assert!(serde_json::from_str::<IntentKind>(&text).is_err(), "{name} must not deserialize");
    }
}

#[test]
fn every_ui_event_kind_round_trips_with_scope_path() {
    let kinds = all_ui_event_kinds();
    let names: BTreeSet<_> = kinds.iter().map(ui_event_kind_name).collect();
    assert_eq!(names.len(), UI_EVENT_KIND_VARIANTS, "a UiEventKind variant has no sample");
    for kind in kinds {
        let event = UiEvent::new(Scope::Block(BlockId::new("b-1")), kind)
            .within(Scope::Surface(SurfaceId::new("s-1")))
            .within(Scope::Moment(MomentId::new("m-1")))
            .within(Scope::Context(ContextId::new("c-1")))
            .within(Scope::Workspace);
        let text = serde_json::to_string(&event).expect("serialize ui event");
        let back: UiEvent = serde_json::from_str(&text).expect("deserialize ui event");
        assert_eq!(back, event);
    }
}
