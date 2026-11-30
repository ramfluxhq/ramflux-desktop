// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! Human names of contract enums, one function per enum.

use gpui_kit::SharedString;
use ramflux_desktop_core::{
    AccountKind, AgentCustodyProblem, CeremonyFailure, Direction, GovernanceAction, GrantState,
    IdentityState, Lifecycle, MomentKind, NodeHealth, PeerKind, PinSource, Receipt, Risk, Role,
    SecurityState, SourceStatus, StepState, SystemLevel, TaskState, TransferState, VaultReason,
};

use super::tr;

/// Label of the source connection state.
pub fn source_status(status: SourceStatus) -> SharedString {
    tr(match status {
        SourceStatus::Connected => "status.source.connected",
        SourceStatus::Disconnected => "status.source.disconnected",
        SourceStatus::Locked => "status.source.locked",
    })
}

/// Label of a node health state.
pub fn node_health(health: NodeHealth) -> SharedString {
    tr(match health {
        NodeHealth::Unknown => "status.node.unknown",
        NodeHealth::Healthy => "status.node.healthy",
        NodeHealth::Degraded => "status.node.degraded",
        NodeHealth::Unreachable => "status.node.unreachable",
    })
}

/// Label of a node pin source.
pub fn pin_source(source: PinSource) -> SharedString {
    tr(match source {
        PinSource::Bootstrap => "node.pin.bootstrap",
        PinSource::Invite => "node.pin.invite",
        PinSource::Manual => "node.pin.manual",
        PinSource::Operator => "node.pin.operator",
    })
}

/// Label of a moment lifecycle.
pub fn lifecycle(lifecycle: Lifecycle) -> SharedString {
    tr(match lifecycle {
        Lifecycle::Pending => "lifecycle.pending",
        Lifecycle::InProgress => "lifecycle.in_progress",
        Lifecycle::NeedsMe => "lifecycle.needs_me",
        Lifecycle::Done => "lifecycle.done",
        Lifecycle::Failed => "lifecycle.failed",
        Lifecycle::Dismissed => "lifecycle.dismissed",
    })
}

/// Label of a task state.
pub fn task_state(state: TaskState) -> SharedString {
    tr(match state {
        TaskState::Proposed => "task_state.proposed",
        TaskState::Running => "task_state.running",
        TaskState::NeedsMe => "task_state.needs_me",
        TaskState::Done => "task_state.done",
        TaskState::Failed => "task_state.failed",
        TaskState::Cancelled => "task_state.cancelled",
    })
}

/// Label of a task step state.
pub fn step_state(state: StepState) -> SharedString {
    tr(match state {
        StepState::Pending => "step_state.pending",
        StepState::Running => "step_state.running",
        StepState::NeedsMe => "step_state.needs_me",
        StepState::Done => "step_state.done",
        StepState::Failed => "step_state.failed",
        StepState::Skipped => "step_state.skipped",
    })
}

/// Label of a risk level.
pub fn risk(risk: Risk) -> SharedString {
    tr(match risk {
        Risk::Low => "risk.low",
        Risk::Medium => "risk.medium",
        Risk::High => "risk.high",
        Risk::Critical => "risk.critical",
    })
}

/// Label of a system moment level.
pub fn system_level(level: SystemLevel) -> SharedString {
    tr(match level {
        SystemLevel::Info => "moment.system.info",
        SystemLevel::Warning => "moment.system.warning",
        SystemLevel::Error => "moment.system.error",
    })
}

/// Label of a delivery receipt.
pub fn receipt(receipt: Receipt) -> SharedString {
    tr(match receipt {
        Receipt::WaitingForNode { .. } => "moment.message.waiting",
        Receipt::Failed { .. } => "moment.message.failed",
        Receipt::Sending => "moment.message.sending",
        Receipt::Sent => "moment.message.sent",
        Receipt::Delivered => "moment.message.delivered",
        Receipt::Read => "moment.message.read",
        Receipt::Queued { reason } => reason.key(),
        Receipt::Delayed { .. } => "group.send.queued.generic",
        Receipt::NotSent { .. } => "group.send.failed",
    })
}

/// Label of a member role.
pub fn role(role: Role) -> SharedString {
    tr(match role {
        Role::Owner => "role.owner",
        Role::Admin => "role.admin",
        Role::Member => "role.member",
        Role::Bot => "role.bot",
    })
}

/// Label of a grant state.
pub fn grant_state(state: GrantState) -> SharedString {
    tr(match state {
        GrantState::Pending => "grant.state.pending",
        GrantState::Approved => "grant.state.approved",
        GrantState::Denied => "grant.state.denied",
        GrantState::Expired => "grant.state.expired",
        GrantState::Revoked => "grant.state.revoked",
    })
}

/// Label of a contact's identity state.
pub fn identity_state(state: IdentityState) -> SharedString {
    tr(match state {
        IdentityState::Verified => "identity.state.verified",
        IdentityState::Tofu => "identity.state.tofu",
        IdentityState::Changed => "identity.state.changed",
    })
}

/// Label of a direct conversation's security state.
pub fn security_state(state: SecurityState) -> SharedString {
    tr(match state {
        SecurityState::Ok => "security.state.ok",
        SecurityState::Pending => "security.state.pending",
        SecurityState::ReEstablished => "security.state.re_established",
    })
}

/// Label of a peer kind (what a profile or card states a principal is).
pub fn peer_kind(kind: PeerKind) -> SharedString {
    tr(match kind {
        PeerKind::Human => "identity.kind.human",
        PeerKind::HeadlessAi => "identity.kind.headless_ai",
        PeerKind::Bot => "identity.kind.bot",
    })
}

/// Label of an account kind.
pub fn account_kind(kind: AccountKind) -> SharedString {
    tr(match kind {
        AccountKind::HumanInteractive => "account.kind.human",
        AccountKind::HeadlessAi => "account.kind.headless",
    })
}

/// Why an account cannot custody an AI participant (`None`: the daemon lists
/// no account to ask for).
pub fn agent_custody_problem(problem: Option<AgentCustodyProblem>) -> SharedString {
    tr(match problem {
        None | Some(AgentCustodyProblem::Unknown) => "agent.custody.unknown",
        Some(AgentCustodyProblem::Locked) => "agent.custody.locked",
        Some(AgentCustodyProblem::NotPerson) => "agent.custody.not_person",
        Some(AgentCustodyProblem::NotConnected) => "agent.custody.not_connected",
    })
}

/// The message of an account creation that ended without an account.
pub fn ceremony_ended(failure: CeremonyFailure) -> SharedString {
    tr(ceremony_ended_key(failure))
}

/// The locale key of [`ceremony_ended`].
#[must_use]
pub fn ceremony_ended_key(failure: CeremonyFailure) -> &'static str {
    match failure {
        CeremonyFailure::Disabled => "ceremony.ended.disabled",
        CeremonyFailure::ConfirmationFailed => "ceremony.ended.mismatch",
        CeremonyFailure::VaultUnavailable => "ceremony.ended.vault",
        CeremonyFailure::Vault(reason) => match reason {
            VaultReason::Missing => "ceremony.ended.vault_missing",
            VaultReason::InitPending => "ceremony.ended.vault_init_pending",
            VaultReason::ImportPending => "ceremony.ended.vault_import_pending",
            VaultReason::Corrupt => "ceremony.ended.vault_corrupt",
            VaultReason::Permission => "ceremony.ended.vault_permission",
            VaultReason::Locked => "ceremony.ended.vault_locked",
            VaultReason::Busy => "ceremony.ended.vault_busy",
            VaultReason::PrimaryUnavailable => "ceremony.ended.vault_primary_unavailable",
            VaultReason::ModeMismatch => "ceremony.ended.invalid",
        },
        CeremonyFailure::Expired => "ceremony.ended.expired",
        CeremonyFailure::Invalid => "ceremony.ended.invalid",
        // A creation has no account code to check.
        CeremonyFailure::WrongCode | CeremonyFailure::CodeWait | CeremonyFailure::CodeExhausted => {
            "ceremony.ended.invalid"
        }
    }
}

/// The message of a recovery that ended without a change.
pub fn recovery_ended(failure: CeremonyFailure) -> SharedString {
    tr(recovery_ended_key(failure))
}

/// The locale key of [`recovery_ended`].
#[must_use]
pub fn recovery_ended_key(failure: CeremonyFailure) -> &'static str {
    match failure {
        CeremonyFailure::Disabled => "recovery.ended.disabled",
        CeremonyFailure::ConfirmationFailed => "recovery.ended.mismatch",
        CeremonyFailure::VaultUnavailable => "recovery.ended.vault",
        CeremonyFailure::Vault(reason) => match reason {
            VaultReason::Missing => "recovery.ended.vault_missing",
            VaultReason::InitPending => "recovery.ended.vault_init_pending",
            VaultReason::ImportPending => "recovery.ended.vault_import_pending",
            VaultReason::Corrupt => "recovery.ended.vault_corrupt",
            VaultReason::Permission => "recovery.ended.vault_permission",
            VaultReason::Locked => "recovery.ended.vault_locked",
            VaultReason::Busy => "recovery.ended.vault_busy",
            VaultReason::PrimaryUnavailable => "recovery.ended.vault_primary_unavailable",
            VaultReason::ModeMismatch => "recovery.ended.invalid",
        },
        CeremonyFailure::Expired => "recovery.ended.expired",
        // A recovery never has a custodian: a ceremony of another kind.
        CeremonyFailure::Invalid => "recovery.ended.invalid",
        CeremonyFailure::WrongCode => "recovery.ended.wrong_code",
        CeremonyFailure::CodeWait => "recovery.ended.code_wait",
        CeremonyFailure::CodeExhausted => "recovery.ended.code_exhausted",
    }
}

/// Label of an object direction.
pub fn direction(direction: Direction) -> SharedString {
    tr(match direction {
        Direction::Inbound => "object.inbound",
        Direction::Outbound => "object.outbound",
    })
}

/// Label of a transfer state.
pub fn transfer(state: &TransferState) -> SharedString {
    tr(match state {
        TransferState::Queued => "object.queued",
        TransferState::Preparing { .. } => "object.preparing",
        TransferState::Transferring { .. } => "object.transferring",
        TransferState::Paused { .. } => "object.paused",
        TransferState::Complete => "object.complete",
        TransferState::Failed { .. } => "object.failed",
        TransferState::Expired => "object.expired",
        TransferState::Removed => "object.removed",
        TransferState::NotOnThisDevice => "object.not_on_device",
        TransferState::Waiting => "object.waiting",
        TransferState::Deleting => "object.deleting",
        TransferState::NotDeleted { undecided: true } => "object.not_deleted_undecided",
        TransferState::NotDeleted { undecided: false } => "object.not_deleted",
        TransferState::SendStopped => "object.send_stopped",
    })
}

/// Label of a governance action.
pub fn governance_action(action: GovernanceAction) -> SharedString {
    tr(match action {
        GovernanceAction::Invited => "moment.governance.invited",
        GovernanceAction::Joined => "moment.governance.joined",
        GovernanceAction::Left => "moment.governance.left",
        GovernanceAction::Removed => "moment.governance.removed",
        GovernanceAction::Banned => "moment.governance.banned",
        GovernanceAction::RoleChanged => "moment.governance.role_changed",
    })
}

/// Human name of a moment kind.
pub fn moment_kind(kind: &MomentKind) -> SharedString {
    tr(match kind {
        MomentKind::Message(_) => "moment.kind.message",
        MomentKind::AgentSurface(_) => "moment.kind.agent_surface",
        MomentKind::ObjectTransfer(_) => "moment.kind.object_transfer",
        MomentKind::Intervention(_) => "moment.kind.intervention",
        MomentKind::IdentityChange(_) => "moment.kind.identity_change",
        MomentKind::SecurityNotice(_) => "moment.kind.security_notice",
        MomentKind::Governance(_) => "moment.kind.governance",
        MomentKind::ContactRequest(_) => "moment.kind.contact_request",
        MomentKind::TaskProgress(_) => "moment.kind.task_progress",
        MomentKind::TaskEvent(_) => "moment.kind.task_event",
        MomentKind::Conflict(_) => "moment.kind.conflict",
        MomentKind::PrivacyReveal(_) => "moment.kind.privacy_reveal",
        MomentKind::Handoff(_) => "moment.kind.handoff",
        MomentKind::Fallback(_) => "moment.kind.fallback",
        MomentKind::System(_) => "moment.kind.system",
        MomentKind::Call(_) => "moment.kind.call",
        MomentKind::NameChange(_) => "moment.kind.name_change",
        MomentKind::GroupRename(_) => "moment.kind.group_rename",
        MomentKind::MlsService(_) => "moment.kind.mls_service",
    })
}
