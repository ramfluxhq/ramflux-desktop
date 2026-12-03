// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! Technical names of contract variants for the event inspector.
//!
//! These are trace labels (variant and method names), never user-facing text
//! and never secrets.

use ramflux_desktop_core::{
    DomainEvent, Effect, Intent, IntentKind, Scope, SurfaceEvent, UiEvent, UiEventKind,
};

/// Formats a scope path as `Workspace > Context(c-1) > Moment(m-1)`.
pub fn format_path(path: &[Scope]) -> String {
    path.iter().map(format_scope).collect::<Vec<_>>().join(" > ")
}

/// Formats one scope.
pub fn format_scope(scope: &Scope) -> String {
    match scope {
        Scope::Workspace => "Workspace".to_owned(),
        Scope::Panel(name) => format!("Panel({name})"),
        Scope::Context(id) => format!("Context({id})"),
        Scope::Moment(id) => format!("Moment({id})"),
        Scope::Surface(id) => format!("Surface({id})"),
        Scope::Block(id) => format!("Block({id})"),
    }
}

/// Variant name of a UI event.
pub fn ui_event_name(event: &UiEvent) -> &'static str {
    match event.kind {
        UiEventKind::CopyMessagePressed => "CopyMessagePressed",
        UiEventKind::SubmitMessage { .. } => "SubmitMessage",
        UiEventKind::ReplyPressed => "ReplyPressed",
        UiEventKind::EditPressed => "EditPressed",
        UiEventKind::DeleteForMePressed => "DeleteForMePressed",
        UiEventKind::DeleteForEveryonePressed => "DeleteForEveryonePressed",
        UiEventKind::SubmitReply { .. } => "SubmitReply",
        UiEventKind::SubmitEdit { .. } => "SubmitEdit",
        UiEventKind::LeaveGroupPressed => "LeaveGroupPressed",
        UiEventKind::GroupInvitationAnswered { .. } => "GroupInvitationAnswered",
        UiEventKind::AddContactByUsernameRequested { .. } => "AddContactByUsernameRequested",
        UiEventKind::ResolveUsernameRequested { .. } => "ResolveUsernameRequested",
        UiEventKind::UsernameStatusRefreshRequested { .. } => "UsernameStatusRefreshRequested",
        UiEventKind::StartConversationRequested { .. } => "StartConversationRequested",
        UiEventKind::AttachFile { .. } => "AttachFile",
        UiEventKind::AttachMedia { .. } => "AttachMedia",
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
        UiEventKind::CancelPressed => "CancelPressed",
        UiEventKind::RetryMessagePressed => "RetryMessagePressed",
        UiEventKind::RetryHistoryErasePressed => "RetryHistoryErasePressed",
        UiEventKind::RetryDecisionPressed => "RetryDecisionPressed",
        UiEventKind::ProposalAccepted => "ProposalAccepted",
        UiEventKind::PinToggled { .. } => "PinToggled",
        UiEventKind::MuteToggled { .. } => "MuteToggled",
        UiEventKind::DisappearingChosen { .. } => "DisappearingChosen",
        UiEventKind::ContactAnswered { .. } => "ContactAnswered",
        UiEventKind::AddContactRequested { .. } => "AddContactRequested",
        UiEventKind::AddContactCardRequested { .. } => "AddContactCardRequested",
        UiEventKind::ShareContactCardRequested => "ShareContactCardRequested",
        UiEventKind::CreateGroupRequested { .. } => "CreateGroupRequested",
        UiEventKind::RenameRequested { .. } => "RenameRequested",
        UiEventKind::ContactActionPressed { .. } => "ContactActionPressed",
        UiEventKind::VerifySafetyPressed { .. } => "VerifySafetyPressed",
        UiEventKind::HandoffAnswered { .. } => "HandoffAnswered",
        UiEventKind::ObjectActionPressed { .. } => "ObjectActionPressed",
        UiEventKind::GovernanceRequested { .. } => "GovernanceRequested",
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
        UiEventKind::ExpandToggled { .. } => "ExpandToggled",
        UiEventKind::FieldChanged { .. } => "FieldChanged",
        UiEventKind::FocusMomentRequested { .. } => "FocusMomentRequested",
        UiEventKind::CallStartRequested => "CallStartRequested",
        UiEventKind::ContactRequestAnswered { .. } => "ContactRequestAnswered",
        UiEventKind::ContactRequestPolicySwitched { .. } => "ContactRequestPolicySwitched",
        UiEventKind::ClearRequestFloorsPressed => "ClearRequestFloorsPressed",
        UiEventKind::CallAnswered { .. } => "CallAnswered",
        UiEventKind::CallHangUpPressed { .. } => "CallHangUpPressed",
    }
}

/// Variant name of an intent.
pub fn intent_name(intent: &Intent) -> &'static str {
    intent_kind_name(&intent.kind)
}

/// Variant name of an intent kind.
pub fn intent_kind_name(kind: &IntentKind) -> &'static str {
    match kind {
        IntentKind::RetryMessage { .. } => "RetryMessage",
        IntentKind::RetryHistoryErase { .. } => "RetryHistoryErase",
        IntentKind::SendMessage { .. } => "SendMessage",
        IntentKind::ReplyMessage { .. } => "ReplyMessage",
        IntentKind::EditMessage { .. } => "EditMessage",
        IntentKind::DeleteMessage { .. } => "DeleteMessage",
        IntentKind::LeaveGroup { .. } => "LeaveGroup",
        IntentKind::AnswerGroupInvitation { .. } => "AnswerGroupInvitation",
        IntentKind::AddContactByUsername { .. } => "AddContactByUsername",
        IntentKind::ResolveUsername { .. } => "ResolveUsername",
        IntentKind::UsernameStatusRefresh { .. } => "UsernameStatusRefresh",
        IntentKind::ClaimUsername { .. } => "ClaimUsername",
        IntentKind::StartConversation { .. } => "StartConversation",
        IntentKind::AttachObject { .. } => "AttachObject",
        IntentKind::AttachMedia { .. } => "AttachMedia",
        IntentKind::PinContext { .. } => "PinContext",
        IntentKind::UnpinContext { .. } => "UnpinContext",
        IntentKind::MuteContext { .. } => "MuteContext",
        IntentKind::SetDisappearing { .. } => "SetDisappearing",
        IntentKind::StartTask { .. } => "StartTask",
        IntentKind::CancelTask { .. } => "CancelTask",
        IntentKind::RetryTaskDecision { .. } => "RetryTaskDecision",
        IntentKind::AcceptTaskProposal { .. } => "AcceptTaskProposal",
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
        IntentKind::AcceptContact { .. } => "AcceptContact",
        IntentKind::RejectContact { .. } => "RejectContact",
        IntentKind::VerifySafetyNumber { .. } => "VerifySafetyNumber",
        IntentKind::AddContact { .. } => "AddContact",
        IntentKind::AddContactCard { .. } => "AddContactCard",
        IntentKind::ExportContactCard => "ExportContactCard",
        IntentKind::CreateGroup { .. } => "CreateGroup",
        IntentKind::RenameContext { .. } => "RenameContext",
        IntentKind::Contact { .. } => "Contact",
        IntentKind::AcceptHandoff { .. } => "AcceptHandoff",
        IntentKind::DeclineHandoff { .. } => "DeclineHandoff",
        IntentKind::PullObject { .. } => "PullObject",
        IntentKind::SaveObject { .. } => "SaveObject",
        IntentKind::RetryTransfer { .. } => "RetryTransfer",
        IntentKind::CancelTransfer { .. } => "CancelTransfer",
        IntentKind::RemoveTransferLocally { .. } => "RemoveTransferLocally",
        IntentKind::PauseTransfer { .. } => "PauseTransfer",
        IntentKind::ResumeTransfer { .. } => "ResumeTransfer",
        IntentKind::OpenObject { .. } => "OpenObject",
        IntentKind::Governance { .. } => "Governance",
        IntentKind::RevokeGrant { .. } => "RevokeGrant",
        IntentKind::RevokeStandingApproval { .. } => "RevokeStandingApproval",
        IntentKind::Unlock { .. } => "Unlock",
        IntentKind::AddNode { .. } => "AddNode",
        IntentKind::ConfirmNode { .. } => "ConfirmNode",
        IntentKind::LockAccount { .. } => "LockAccount",
        IntentKind::AnswerAppLockCode { .. } => "AnswerAppLockCode",
        IntentKind::ConfigureAppLock { .. } => "ConfigureAppLock",
        IntentKind::LockAppNow { .. } => "LockAppNow",
        IntentKind::AppLockLifecycle { .. } => "AppLockLifecycle",
        IntentKind::RotatePassphrase { .. } => "RotatePassphrase",
        IntentKind::RevokeDevice { .. } => "RevokeDevice",
        IntentKind::RenameDevice { .. } => "RenameDevice",
        IntentKind::SyncDevices { .. } => "SyncDevices",
        IntentKind::ProbeNode { .. } => "ProbeNode",
        IntentKind::RemoveNode { .. } => "RemoveNode",
        IntentKind::SetDefaultNode { .. } => "SetDefaultNode",
        IntentKind::SetNodeEnabled { .. } => "SetNodeEnabled",
        IntentKind::ExportDiagnostics { .. } => "ExportDiagnostics",
        IntentKind::StartCall { .. } => "StartCall",
        IntentKind::AnswerContactRequest { .. } => "AnswerContactRequest",
        IntentKind::SetContactRequestPolicy { .. } => "SetContactRequestPolicy",
        IntentKind::ClearRequestFloors => "ClearRequestFloors",
        IntentKind::AnswerCall { .. } => "AnswerCall",
        IntentKind::RejectCall { .. } => "RejectCall",
        IntentKind::HangUpCall { .. } => "HangUpCall",
        IntentKind::CreateBackup { .. } => "CreateBackup",
        IntentKind::VerifyRestore { .. } => "VerifyRestore",
        IntentKind::InstallRestore { .. } => "InstallRestore",
        IntentKind::CancelBackupJob { .. } => "CancelBackupJob",
        IntentKind::BeginCeremony { .. } => "BeginCeremony",
        IntentKind::ShowRecoveryPhrase => "ShowRecoveryPhrase",
        IntentKind::HideRecoveryPhrase => "HideRecoveryPhrase",
        IntentKind::ConfirmCeremony { .. } => "ConfirmCeremony",
        IntentKind::AgentCreate { .. } => "AgentCreate",
        IntentKind::AgentOperationRefresh { .. } => "AgentOperationRefresh",
        IntentKind::AgentJobsRefresh { .. } => "AgentJobsRefresh",
        IntentKind::AgentWatchRefresh => "AgentWatchRefresh",
        IntentKind::AgentCatalogRefresh => "AgentCatalogRefresh",
        IntentKind::AgentRead { .. } => "AgentRead",
        IntentKind::AgentUpdate { .. } => "AgentUpdate",
        IntentKind::AgentSwitch { .. } => "AgentSwitch",
        IntentKind::AgentPersonaEdit { .. } => "AgentPersonaEdit",
        IntentKind::AgentAccessSet { .. } => "AgentAccessSet",
        IntentKind::AgentDelete { .. } => "AgentDelete",
        IntentKind::AgentJob { .. } => "AgentJob",
        IntentKind::AgentApprovalDecide { .. } => "AgentApprovalDecide",
        IntentKind::AgentRuntime { .. } => "AgentRuntime",
        IntentKind::CancelCeremony => "CancelCeremony",
        IntentKind::BeginRecovery { .. } => "BeginRecovery",
        IntentKind::RemoveLocalAccount { .. } => "RemoveLocalAccount",
        IntentKind::ConfirmRecovery { .. } => "ConfirmRecovery",
        IntentKind::CancelRecovery => "CancelRecovery",
    }
}

/// Label of an effect; never includes secret material.
pub fn effect_label(effect: &Effect) -> String {
    match effect {
        Effect::Call { method, .. } => method.clone(),
        Effect::SecretCall { method, secrets, .. } => {
            format!("{method} (+{} secret)", secrets.len())
        }
        Effect::RequireConfirmation { intent } => {
            format!("RequireConfirmation({})", intent_name(intent))
        }
        Effect::AgentRuntime { action, .. } => format!("AgentRuntime({action:?})"),
    }
}

/// Variant name of a domain event.
pub fn event_name(event: &DomainEvent) -> &'static str {
    match event {
        DomainEvent::AccountUpdated(_) => "AccountUpdated",
        DomainEvent::EffectSucceeded { .. } => "EffectSucceeded",
        DomainEvent::GroupInvitationsListed(_) => "GroupInvitationsListed",
        DomainEvent::MomentRemoved { .. } => "MomentRemoved",
        DomainEvent::GroupCreation { .. } => "GroupCreation",
        DomainEvent::UsernameStatusUpdated(_) => "UsernameStatusUpdated",
        DomainEvent::UsernameLookupUpdated { .. } => "UsernameLookupUpdated",
        DomainEvent::UsernameClaimUpdated { .. } => "UsernameClaimUpdated",
        DomainEvent::UsernameClaimSettled { .. } => "UsernameClaimSettled",
        DomainEvent::AccountLockChanged { .. } => "AccountLockChanged",
        DomainEvent::AppLockChanged { .. } => "AppLockChanged",
        DomainEvent::AppLockCodeSheet { .. } => "AppLockCodeSheet",
        DomainEvent::AppLockCodeRefused { .. } => "AppLockCodeRefused",
        DomainEvent::AppLockLifecycleAnswered { .. } => "AppLockLifecycleAnswered",
        DomainEvent::AppLockReported { .. } => "AppLockReported",
        DomainEvent::NodeUpserted(_) => "NodeUpserted",
        DomainEvent::NodeHealthChanged { .. } => "NodeHealthChanged",
        DomainEvent::NodeSettingsChanged { .. } => "NodeSettingsChanged",
        DomainEvent::NodeProbed { .. } => "NodeProbed",
        DomainEvent::NodeRemoved { .. } => "NodeRemoved",
        DomainEvent::DeviceUpserted(_) => "DeviceUpserted",
        DomainEvent::ParticipantUpserted(_) => "ParticipantUpserted",
        DomainEvent::ContextUpserted(_) => "ContextUpserted",
        DomainEvent::ContextSettingsChanged { .. } => "ContextSettingsChanged",
        DomainEvent::ContextRemoved { .. } => "ContextRemoved",
        DomainEvent::MomentAdded(_) => "MomentAdded",
        DomainEvent::MomentUpdated { .. } => "MomentUpdated",
        DomainEvent::Card(_) => "Card",
        DomainEvent::Surface(SurfaceEvent::Snapshot(_)) => "Surface.Snapshot",
        DomainEvent::Surface(SurfaceEvent::ActionRefused { .. }) => "Surface.ActionRefused",
        DomainEvent::Surface(SurfaceEvent::UpdateRequested { .. }) => "Surface.UpdateRequested",
        DomainEvent::Surface(SurfaceEvent::UpdatedAt { .. }) => "Surface.UpdatedAt",
        DomainEvent::Surface(SurfaceEvent::Removed { .. }) => "Surface.Removed",
        DomainEvent::ObjectUpserted(_) => "ObjectUpserted",
        DomainEvent::GrantRequested(_) => "GrantRequested",
        DomainEvent::GrantResolved { .. } => "GrantResolved",
        DomainEvent::GrantRevoked { .. } => "GrantRevoked",
        DomainEvent::GrantFailed { .. } => "GrantFailed",
        DomainEvent::StandingApprovalUpserted(_) => "StandingApprovalUpserted",
        DomainEvent::AuditAppended(_) => "AuditAppended",
        DomainEvent::IntegrationsUpdated(_) => "IntegrationsUpdated",
        DomainEvent::TaskUpserted(_) => "TaskUpserted",
        DomainEvent::TaskStepChanged { .. } => "TaskStepChanged",
        DomainEvent::TaskStateChanged { .. } => "TaskStateChanged",
        DomainEvent::TaskSnapshot(_) => "TaskSnapshot",
        DomainEvent::TaskAnswered { .. } => "TaskAnswered",
        DomainEvent::TaskRemoved { .. } => "TaskRemoved",
        DomainEvent::SourceStatusChanged(_) => "SourceStatusChanged",
        DomainEvent::JournalSnapshot { .. } => "JournalSnapshot",
        DomainEvent::MessageAnnounced { .. } => "MessageAnnounced",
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
        DomainEvent::AgentsListed { .. } => "AgentsListed",
        DomainEvent::AgentRecordUpdated(_) => "AgentRecordUpdated",
        DomainEvent::AgentRosterStateChanged(_) => "AgentRosterStateChanged",
        DomainEvent::AgentCreationUpdated(_) => "AgentCreationUpdated",
        DomainEvent::AgentCatalogLoaded(_) => "AgentCatalogLoaded",
        DomainEvent::AgentSettingsChanged { .. } => "AgentSettingsChanged",
        DomainEvent::AgentHostUpdated(_) => "AgentHostUpdated",
        DomainEvent::AgentCursorReset => "AgentCursorReset",
        DomainEvent::AgentJobsUpdated { .. } => "AgentJobsUpdated",
        DomainEvent::AgentApprovalsUpdated(_) => "AgentApprovalsUpdated",
    }
}

#[cfg(test)]
mod tests {
    use ramflux_desktop_core::{ContextId, SecretInput, methods};
    use serde_json::json;

    use super::*;

    #[test]
    fn secret_calls_never_show_the_secret() {
        let effect = Effect::SecretCall {
            method: methods::ACCOUNT_UNLOCK.to_owned(),
            body: json!({ "account_id": "a-1" }),
            secrets: vec![SecretInput::new("river stone")],
        };
        assert_eq!(effect_label(&effect), "account.unlock (+1 secret)");
        assert!(!format!("{effect:?}").contains("river"));
    }

    #[test]
    fn paths_render_root_first() {
        let path = [
            Scope::Workspace,
            Scope::Panel(format!("dock.{}", "members")),
            Scope::Context(ContextId::new("c-1")),
        ];
        assert_eq!(format_path(&path), "Workspace > Panel(dock.members) > Context(c-1)");
    }
}
