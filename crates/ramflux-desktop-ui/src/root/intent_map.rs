// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! Maps a root-level UI event to the intent it requests.
//!
//! The target comes from the event's scope path (innermost context, moment,
//! surface and block) and from ids the event names. A UI event can never
//! carry human confirmation or a secret; both arrive by other paths.

use ramflux_desktop_core::{
    BlockId, DeleteScope, GrantId, IntentKind, Moment, MomentKind, NodeAction, ObjectAction, Store,
    UiEvent, UiEventKind,
};

/// Maps a root-level UI event to its intent kind.
///
/// Returns `None` for view-local events and for events whose scope does not
/// identify a valid target. Validation beyond targeting is the policy's job.
pub fn intent_for(event: &UiEvent, store: &Store) -> Option<IntentKind> {
    context_intent(event)
        .or_else(|| moment_intent(event, store))
        .or_else(|| page_intent(event, store))
}

/// Intents addressed to the innermost context.
fn context_intent(event: &UiEvent) -> Option<IntentKind> {
    let context_id = event.context_id()?.clone();
    Some(match &event.kind {
        UiEventKind::SubmitMessage { text } => {
            IntentKind::SendMessage { context_id, text: text.clone() }
        }
        UiEventKind::AttachFile { path } => {
            IntentKind::AttachObject { context_id, path: path.clone() }
        }
        UiEventKind::AttachMedia { paths, caption } => {
            IntentKind::AttachMedia { context_id, paths: paths.clone(), caption: caption.clone() }
        }
        UiEventKind::TaskRequested { assignee, text } => {
            IntentKind::StartTask { context_id, assignee: assignee.clone(), text: text.clone() }
        }
        UiEventKind::PinToggled { pinned: true } => IntentKind::PinContext { context_id },
        UiEventKind::PinToggled { pinned: false } => IntentKind::UnpinContext { context_id },
        UiEventKind::MuteToggled { muted } => IntentKind::MuteContext { context_id, muted: *muted },
        UiEventKind::DisappearingChosen { seconds } => {
            IntentKind::SetDisappearing { context_id, seconds: *seconds }
        }
        UiEventKind::GovernanceRequested { op } => {
            IntentKind::Governance { context_id, op: op.clone() }
        }
        UiEventKind::RenameRequested { title } => {
            IntentKind::RenameContext { context_id, title: title.clone() }
        }
        UiEventKind::CallStartRequested => IntentKind::StartCall { context_id },
        UiEventKind::SubmitReply { target, text } => {
            IntentKind::ReplyMessage { moment_id: target.clone(), text: text.clone() }
        }
        UiEventKind::SubmitEdit { target, text } => {
            IntentKind::EditMessage { moment_id: target.clone(), text: text.clone() }
        }
        UiEventKind::LeaveGroupPressed => IntentKind::LeaveGroup { context_id },
        _ => return None,
    })
}

/// Intents addressed to the innermost moment.
fn moment_intent(event: &UiEvent, store: &Store) -> Option<IntentKind> {
    let moment = event.moment_id().and_then(|id| store.moment(id))?;
    let moment_id = moment.id.clone();
    Some(match &event.kind {
        UiEventKind::RetryMessagePressed => IntentKind::RetryMessage { moment_id },
        UiEventKind::RetryHistoryErasePressed => IntentKind::RetryHistoryErase { moment_id },
        UiEventKind::DeleteForMePressed => {
            IntentKind::DeleteMessage { moment_id, scope: DeleteScope::Local }
        }
        UiEventKind::DeleteForEveryonePressed => {
            IntentKind::DeleteMessage { moment_id, scope: DeleteScope::Everyone }
        }
        UiEventKind::ActionInvoked { action_id, values, surface_hash, version } => {
            let MomentKind::AgentSurface(surface) = &moment.kind else { return None };
            IntentKind::SurfaceAction {
                moment_id,
                surface_id: event.surface_id().unwrap_or(&surface.surface_id).clone(),
                action_id: action_id.clone(),
                values: values.clone(),
                // The version the user saw, never the store's current one.
                surface_hash: surface_hash.clone(),
                version: *version,
            }
        }
        UiEventKind::SurfaceUpdateRequested => {
            let MomentKind::AgentSurface(surface) = &moment.kind else { return None };
            IntentKind::RequestSurfaceUpdate {
                moment_id,
                surface_id: event.surface_id().unwrap_or(&surface.surface_id).clone(),
            }
        }
        UiEventKind::CardInteracted { key, event: input, seen } => {
            let MomentKind::AgentSurface(surface) = &moment.kind else { return None };
            IntentKind::CardInteract {
                moment_id,
                surface_id: event.surface_id().unwrap_or(&surface.surface_id).clone(),
                key: key.clone(),
                event: input.clone(),
                seen: seen.clone(),
            }
        }
        UiEventKind::CardSlotAnswered { slot_id, outcome, seen } => {
            let MomentKind::AgentSurface(surface) = &moment.kind else { return None };
            IntentKind::CardSlotAnswer {
                moment_id,
                surface_id: event.surface_id().unwrap_or(&surface.surface_id).clone(),
                slot_id: slot_id.clone(),
                outcome: *outcome,
                seen: seen.clone(),
            }
        }
        UiEventKind::CardSubmitRetried => {
            let MomentKind::AgentSurface(surface) = &moment.kind else { return None };
            IntentKind::CardSubmit {
                moment_id,
                surface_id: event.surface_id().unwrap_or(&surface.surface_id).clone(),
            }
        }
        UiEventKind::ApprovePressed => {
            IntentKind::Approve { grant_id: decision_grant(event, moment, store)? }
        }
        UiEventKind::DenyPressed => {
            IntentKind::Deny { grant_id: decision_grant(event, moment, store)? }
        }
        UiEventKind::RevealPressed => IntentKind::Reveal { moment_id },
        UiEventKind::ConflictResolved { resolution } => {
            IntentKind::ResolveConflict { moment_id, resolution: *resolution }
        }
        UiEventKind::CancelPressed => {
            let MomentKind::TaskProgress(payload) = &moment.kind else { return None };
            IntentKind::CancelTask { task_id: payload.task_id.clone() }
        }
        UiEventKind::RetryDecisionPressed => {
            let MomentKind::TaskProgress(payload) = &moment.kind else { return None };
            IntentKind::RetryTaskDecision { task_id: payload.task_id.clone() }
        }
        UiEventKind::ProposalAccepted => {
            let MomentKind::TaskProgress(payload) = &moment.kind else { return None };
            IntentKind::AcceptTaskProposal { task_id: payload.task_id.clone() }
        }
        UiEventKind::ContactAnswered { accept: true } => IntentKind::AcceptContact { moment_id },
        UiEventKind::ContactAnswered { accept: false } => IntentKind::RejectContact { moment_id },
        UiEventKind::HandoffAnswered { accept: true } => IntentKind::AcceptHandoff { moment_id },
        UiEventKind::HandoffAnswered { accept: false } => IntentKind::DeclineHandoff { moment_id },
        _ => return None,
    })
}

/// The grant an approve or deny press decides: the intervention's grant, an
/// approval block's grant, or the grant of the task step that needs the user.
fn decision_grant(event: &UiEvent, moment: &Moment, store: &Store) -> Option<GrantId> {
    match &moment.kind {
        MomentKind::Intervention(payload) => Some(payload.grant_id.clone()),
        // A card's approval is answered through its slot (a verified intent,
        // not a grant decision here).
        MomentKind::AgentSurface(_) => None,
        MomentKind::TaskProgress(payload) => {
            let task = store.task(&payload.task_id)?;
            let step = event
                .block_id()
                .and_then(step_index)
                .and_then(|ix| task.steps.get(ix))
                .or_else(|| task.needs_me_step().map(|(_, step)| step))?;
            step.grant_id().cloned()
        }
        _ => None,
    }
}

/// Block id of a task step row: `step-{index}`.
pub fn step_block_id(index: usize) -> BlockId {
    BlockId::new(format!("step-{index}"))
}

fn step_index(block: &BlockId) -> Option<usize> {
    block.as_str().strip_prefix("step-")?.parse().ok()
}

/// Intents named by id, from docks, settings, entry and object rows.
fn page_intent(event: &UiEvent, store: &Store) -> Option<IntentKind> {
    Some(match &event.kind {
        UiEventKind::StartConversationRequested { context_id, participant_id, text } => {
            IntentKind::StartConversation {
                context_id: context_id.clone(),
                participant_id: participant_id.clone(),
                text: text.clone(),
            }
        }
        UiEventKind::VerifySafetyPressed { participant_id } => {
            IntentKind::VerifySafetyNumber { participant_id: participant_id.clone() }
        }
        UiEventKind::AddContactRequested { participant_id } => {
            IntentKind::AddContact { participant_id: participant_id.clone() }
        }
        UiEventKind::AddContactCardRequested { card, replace_provisional_root } => {
            IntentKind::AddContactCard {
                card: card.clone(),
                replace_provisional_root: replace_provisional_root.clone(),
            }
        }
        UiEventKind::ShareContactCardRequested => IntentKind::ExportContactCard,
        UiEventKind::AddContactByUsernameRequested { name } => {
            IntentKind::AddContactByUsername { name: name.clone() }
        }
        UiEventKind::ResolveUsernameRequested { name } => {
            IntentKind::ResolveUsername { name: name.clone() }
        }
        UiEventKind::UsernameStatusRefreshRequested { operation_id } => {
            IntentKind::UsernameStatusRefresh { operation_id: operation_id.clone() }
        }
        UiEventKind::GroupInvitationAnswered { group_id, accept } => {
            IntentKind::AnswerGroupInvitation { group_id: group_id.clone(), accept: *accept }
        }
        UiEventKind::CallAnswered { call_id, accept: true } => {
            IntentKind::AnswerCall { call_id: call_id.clone() }
        }
        UiEventKind::CallAnswered { call_id, accept: false } => {
            IntentKind::RejectCall { call_id: call_id.clone() }
        }
        UiEventKind::CallHangUpPressed { call_id } => {
            IntentKind::HangUpCall { call_id: call_id.clone() }
        }
        UiEventKind::CreateGroupRequested { context_id, title, members } => {
            IntentKind::CreateGroup {
                context_id: context_id.clone(),
                title: title.clone(),
                members: members.clone(),
            }
        }
        UiEventKind::ContactActionPressed { participant_id, action } => {
            IntentKind::Contact { participant_id: participant_id.clone(), action: *action }
        }
        UiEventKind::ContactRequestAnswered { request_id, answer } => {
            IntentKind::AnswerContactRequest { request_id: request_id.clone(), answer: *answer }
        }
        UiEventKind::ContactRequestPolicySwitched { auto_accept } => {
            IntentKind::SetContactRequestPolicy {
                policy: if *auto_accept {
                    ramflux_desktop_core::RequestPolicy::AutoAccept
                } else {
                    ramflux_desktop_core::RequestPolicy::Manual
                },
            }
        }
        UiEventKind::ClearRequestFloorsPressed => IntentKind::ClearRequestFloors,
        UiEventKind::ObjectActionPressed { object_id, action } => {
            let object_id = object_id.clone();
            match action {
                ObjectAction::Pull => IntentKind::PullObject { object_id },
                ObjectAction::Save { path } => {
                    IntentKind::SaveObject { object_id, path: path.clone() }
                }
                ObjectAction::Retry => IntentKind::RetryTransfer { object_id },
                ObjectAction::Cancel => IntentKind::CancelTransfer { object_id },
                ObjectAction::Pause => IntentKind::PauseTransfer { object_id },
                ObjectAction::Resume => IntentKind::ResumeTransfer { object_id },
                ObjectAction::Open => IntentKind::OpenObject { object_id },
                ObjectAction::Remove => IntentKind::RemoveTransferLocally { object_id },
            }
        }
        UiEventKind::RevokeGrantPressed { grant_id } => {
            IntentKind::RevokeGrant { grant_id: grant_id.clone() }
        }
        UiEventKind::RevokeStandingPressed { approval_id } => {
            IntentKind::RevokeStandingApproval { approval_id: approval_id.clone() }
        }
        UiEventKind::AgentApprovalPressed { owner_id, approval_id, approved } => {
            IntentKind::AgentApprovalDecide {
                owner_id: owner_id.clone(),
                approval_id: approval_id.clone(),
                approved: *approved,
            }
        }
        UiEventKind::AddNodeRequested { url } => IntentKind::AddNode { url: url.clone() },
        UiEventKind::ConfirmNodePressed { node_id, operator_key } => IntentKind::ConfirmNode {
            node_id: node_id.clone(),
            // A key typed under "Technical details" is an operator pin.
            pin_source: if operator_key.is_some() {
                ramflux_desktop_core::PinSource::Operator
            } else {
                store.node(node_id)?.pin_source
            },
            operator_key: operator_key.clone(),
        },
        UiEventKind::NodeActionPressed { node_id, action } => {
            let node_id = node_id.clone();
            match action {
                NodeAction::Probe => IntentKind::ProbeNode { node_id },
                NodeAction::Remove => IntentKind::RemoveNode { node_id },
                NodeAction::SetDefault => IntentKind::SetDefaultNode { node_id },
                NodeAction::SetEnabled(enabled) => {
                    IntentKind::SetNodeEnabled { node_id, enabled: *enabled }
                }
            }
        }
        UiEventKind::AppLockConfigureRequested { account_id, enabled, timeout_ms } => {
            IntentKind::ConfigureAppLock {
                account_id: account_id.clone(),
                enabled: *enabled,
                timeout_ms: *timeout_ms,
            }
        }
        UiEventKind::AppLockNowPressed { account_id } => {
            IntentKind::LockAppNow { account_id: account_id.clone() }
        }
        UiEventKind::RevokeDevicePressed { device_id } => {
            IntentKind::RevokeDevice { device_id: device_id.clone() }
        }
        UiEventKind::RenameDevicePressed { device_id, label } => {
            IntentKind::RenameDevice { device_id: device_id.clone(), label: label.clone() }
        }
        UiEventKind::DeviceSyncRequested { direction, path } => {
            IntentKind::SyncDevices { direction: *direction, path: path.clone() }
        }
        UiEventKind::DiagnosticsExportRequested { path } => {
            IntentKind::ExportDiagnostics { path: path.clone() }
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use ramflux_desktop_core::{ContextId, MomentId, Scope};
    use ramflux_desktop_test::{ScenarioPlayer, load_fixture};

    use super::*;

    fn player(name: &str, ms: u64) -> ScenarioPlayer {
        let mut player = ScenarioPlayer::new(&load_fixture(name).expect("fixture"));
        player.advance(ms);
        player
    }

    fn at(context: &str, moment: &str, block: &str, kind: UiEventKind) -> UiEvent {
        UiEvent::new(Scope::Block(BlockId::new(block)), kind)
            .within(Scope::Moment(MomentId::new(moment)))
            .within(Scope::Context(ContextId::new(context)))
            .within(Scope::Workspace)
    }

    #[test]
    fn approvals_map_to_the_grant_of_their_intervention_or_step() {
        let s03 = player("s03_intervention", 1_000);
        let intervention = at("c-ops", "m-approve", "decision", UiEventKind::ApprovePressed);
        assert!(matches!(
            intent_for(&intervention, s03.store()),
            Some(IntentKind::Approve { grant_id }) if grant_id == GrantId::new("g-rotate")
        ));
        // A card's approval is answered through its slot, never as a grant.
        let card = at("c-ops", "m-window", "b-notice", UiEventKind::DenyPressed);
        assert!(intent_for(&card, s03.store()).is_none());
    }

    #[test]
    fn view_local_and_untargeted_events_map_to_nothing() {
        let s03 = player("s03_intervention", 1_000);
        let expand =
            at("c-ops", "m-approve", "details", UiEventKind::ExpandToggled { expanded: true });
        assert!(intent_for(&expand, s03.store()).is_none());
        let orphan =
            UiEvent::new(Scope::Workspace, UiEventKind::SubmitMessage { text: "x".into() });
        assert!(intent_for(&orphan, s03.store()).is_none());
        let wrong_kind = at("c-ops", "m-approve", "decision", UiEventKind::CancelPressed);
        assert!(intent_for(&wrong_kind, s03.store()).is_none());
    }

    #[test]
    fn confirm_node_takes_the_discovered_pin_source() {
        let s01 = player("s01_first_launch", 3_000);
        let event = UiEvent::new(
            Scope::Panel("entry".into()),
            UiEventKind::ConfirmNodePressed { node_id: "n-harbor".into(), operator_key: None },
        )
        .within(Scope::Workspace);
        assert!(matches!(
            intent_for(&event, s01.store()),
            Some(IntentKind::ConfirmNode {
                pin_source: ramflux_desktop_core::PinSource::Invite,
                ..
            })
        ));
    }

    /// One lock concept (D-6, lead decision 10.12): the manual lock the user
    /// is offered is the app lock's "Lock now" (`account.app_lock.lock`).
    #[test]
    fn the_manual_lock_is_the_app_lock() {
        let s09 = player("s09_multi_account_day", 1_000);
        let account = ramflux_desktop_core::AccountId::new("a-personal");
        let event = UiEvent::new(
            Scope::Panel("settings".into()),
            UiEventKind::AppLockNowPressed { account_id: account.clone() },
        )
        .within(Scope::Workspace);
        assert!(matches!(
            intent_for(&event, s09.store()),
            Some(IntentKind::LockAppNow { account_id }) if account_id == account
        ));
    }

    /// A tripwire, not a proof (R3-F2): no source file of the UI or of the
    /// core model names the session lock (`account.lock`) by its intent
    /// variant, in any form (a path, an import, a glob match or an alias all
    /// carry the bare `LockAccount` token, and its serde name
    /// `lock_account`), except the variant's own definition and policy, the
    /// inspector's name table and the dispatcher's routing of an intent a
    /// test helper submits. The structural guard is that no `UiEventKind`
    /// maps to it (`LockPressed` is deleted) and that no source deserialises
    /// an `IntentKind`; this scan only catches a new reference early.
    #[test]
    fn no_user_path_builds_the_session_lock() {
        let needles = [["Lock", "Account"].concat(), ["lock", "_account"].concat()];
        let allowed = [
            "ramflux-desktop-ui/src/app/names.rs",
            "ramflux-desktop-ui/src/app/live.rs",
            "ramflux-desktop-ui/src/root/intent_map.rs",
            "ramflux-desktop-core/src/intent/kind.rs",
            "ramflux-desktop-core/src/policy/accounts.rs",
        ];
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut stack = vec![
            crates.join("ramflux-desktop-ui").join("src"),
            crates.join("ramflux-desktop-core").join("src"),
        ];
        let mut offenders = Vec::new();
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("source dir") {
                let path = entry.expect("entry").path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                let relative = path.strip_prefix(&crates).expect("under crates");
                let relative = relative.to_string_lossy().replace('\\', "/");
                if path.extension().is_some_and(|e| e == "rs")
                    && !allowed.contains(&relative.as_str())
                {
                    let text = std::fs::read_to_string(&path).expect("source");
                    // A word match: `LockAccount` but not `AppLockAccount…`.
                    let named = needles.iter().any(|needle| {
                        text.match_indices(needle.as_str()).any(|(at, _)| {
                            let before = text[..at].chars().next_back();
                            let after = text[at + needle.len()..].chars().next();
                            let word = |c: Option<char>| {
                                c.is_some_and(|c| c.is_alphanumeric() || c == '_')
                            };
                            !word(before) && !word(after)
                        })
                    });
                    if named {
                        offenders.push(relative);
                    }
                }
            }
        }
        assert!(offenders.is_empty(), "session lock built by {offenders:?}");
    }
}
