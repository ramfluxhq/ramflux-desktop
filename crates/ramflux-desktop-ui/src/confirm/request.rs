// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! What the confirm strip says about a pending intent: the object
//! and verb in plain words, the effective risk, and who proposed it.

use gpui_kit::SharedString;
use ramflux_desktop_core::{
    Actor, AgentRuntimeAction, AuraRuntimeManageAction, ContactAction, DeleteScope, Intent,
    IntentKind, MomentKind, ParticipantId, RequestAnswer, Risk, Store,
};

use crate::i18n::{tr, tr_args};

/// What the strip shows about the pending request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmRequest {
    summary: SharedString,
    /// Text an agent wrote (an approval's preview), drawn apart from every
    /// line of ours as one quoted block: one line, clipped, never a label.
    quote: Option<SharedString>,
    detail: Option<SharedString>,
    risk: Risk,
    proposed_by: Option<SharedString>,
    /// The `prx` file an install confirmation names (resolved once, for the
    /// sheet and for the intent that follows it).
    runtime_path: Option<String>,
    /// An install with no `prx` file found has nothing to confirm.
    confirmable: bool,
    /// Confirming grants authority (an approval, a role or member change, a
    /// program install, trust in a node): the strip opens on Cancel.
    grants_authority: bool,
    /// Confirming cannot be undone and takes something away (delete, leave,
    /// remove, revoke, block, a node's new key): the red confirm button.
    destructive: bool,
    /// The label of the confirming button when it is not the plain one.
    accept: Option<SharedString>,
    /// The label of the dismissing button when it is not the plain Cancel.
    dismiss: Option<SharedString>,
}

impl ConfirmRequest {
    /// Describes `intent` for the strip.
    pub fn describe(store: &Store, intent: &Intent) -> Self {
        let install = matches!(
            &intent.kind,
            IntentKind::AgentRuntime { action: AgentRuntimeAction::Install, .. }
        );
        let prx = install.then(ramflux_desktop_sdk::prx_host::resolved_prx);
        let runtime_path = prx
            .as_ref()
            .and_then(|found| found.as_ref().ok())
            .map(|path| path.display().to_string());
        let Described { summary, quote, detail, risk } =
            describe_kind(store, &intent.kind, prx.as_ref());
        let proposed_by = match &intent.proposed_by {
            Actor::Human => None,
            Actor::Agent(id) | Actor::Member(id) => Some(display_name(store, id).into()),
        };
        let confirmable = !install || runtime_path.is_some();
        let grants_authority = matches!(
            &intent.kind,
            IntentKind::Approve { .. }
                | IntentKind::SurfaceAction { .. }
                | IntentKind::ConfirmNode { .. }
                | IntentKind::AgentApprovalDecide { approved: true, .. }
                | IntentKind::AgentCreate { .. }
                | IntentKind::AgentRuntime { action: AgentRuntimeAction::Install, .. }
                | IntentKind::AuraRuntimeManage { action: AuraRuntimeManageAction::Start }
        );
        // An affirmative grant is never red; taking away is, and so is
        // trusting a node's changed key or removing a member.
        let destructive = match &intent.kind {
            // Handing a file to the system player takes nothing away.
            IntentKind::OpenObject { .. } => false,
            IntentKind::ConfirmNode { node_id, .. } => {
                store.node(node_id).is_some_and(|n| n.key_changed)
            }
            _ if grants_authority => false,
            _ => risk.requires_confirmation(),
        };
        // A node whose key changed is trusted with its new key, said so.
        let accept = match &intent.kind {
            IntentKind::ConfirmNode { node_id, .. }
                if store.node(node_id).is_some_and(|n| n.key_changed) =>
            {
                Some(tr("node.trust_new_key"))
            }
            IntentKind::AgentApprovalDecide { approved: true, .. } => {
                Some(tr("dock.approvals.allow"))
            }
            IntentKind::AgentCreate { .. } => Some(tr("agent_wizard.create")),
            IntentKind::AgentRuntime { action: AgentRuntimeAction::Stop, .. } => {
                Some(tr("confirm.agent_runtime.stop_accept"))
            }
            IntentKind::AgentRuntime { action: AgentRuntimeAction::Uninstall, .. } => {
                Some(tr("confirm.agent_runtime.uninstall_accept"))
            }
            IntentKind::AuraRuntimeManage { action: AuraRuntimeManageAction::Start } => {
                Some(tr("confirm.aura_runtime.start_accept"))
            }
            IntentKind::AuraRuntimeManage { action: AuraRuntimeManageAction::Stop } => {
                Some(tr("confirm.aura_runtime.stop_accept"))
            }
            IntentKind::DeleteMessage { scope: DeleteScope::Everyone, .. } => {
                Some(tr("message_ui.delete_everyone"))
            }
            IntentKind::PurgeContext { context_id }
                if ramflux_desktop_core::is_notepad_id(context_id)
                    || store
                        .context(context_id)
                        .is_some_and(ramflux_desktop_core::Context::is_notepad) =>
            {
                Some(tr("notepad.clear_action"))
            }
            IntentKind::PurgeContext { .. } => Some(tr("stack.action.delete")),
            IntentKind::OpenObject { .. } => Some(tr("moment.message.media.open")),
            IntentKind::CancelTransfer { .. } => Some(tr("confirm.media.delete_accept")),
            IntentKind::RemoveTransferLocally { .. } => Some(tr("confirm.media.remove_accept")),
            IntentKind::UnlinkSelfDevice { allow_offline_force_local: false, .. } => {
                Some(tr("settings.account.unlink_device_confirm"))
            }
            IntentKind::UnlinkSelfDevice { allow_offline_force_local: true, .. }
            | IntentKind::RemoveLocalAccount { .. } => {
                Some(tr("settings.account.remove_local_confirm"))
            }
            _ => None,
        };
        // Cancelling a send that is uploading is Delete for everyone: the
        // way out keeps sending.
        let dismiss = match &intent.kind {
            IntentKind::CancelTransfer { object_id } if !stopped(store, object_id) => {
                Some(tr("confirm.media.keep_sending"))
            }
            _ => None,
        };
        Self {
            summary,
            quote,
            detail,
            risk,
            proposed_by,
            runtime_path,
            confirmable,
            grants_authority,
            destructive,
            accept,
            dismiss,
        }
    }

    /// Whether Confirm may act: an install is confirmed for a `prx` file the
    /// sheet names, so it needs one.
    pub fn is_confirmable(&self) -> bool {
        self.confirmable
    }

    /// The `prx` file the sheet names, for an install.
    pub fn runtime_path(&self) -> Option<&str> {
        self.runtime_path.as_deref()
    }

    /// One-line description: object and verb.
    pub fn summary(&self) -> &SharedString {
        &self.summary
    }

    /// The agent's own words for what it will do (an approval's preview),
    /// shown as a quote apart from the strip's own lines.
    pub fn quote(&self) -> Option<&SharedString> {
        self.quote.as_ref()
    }

    /// Evidence shown under the summary (a key fingerprint, a scope, the
    /// tool an approval grants).
    pub fn detail(&self) -> Option<&SharedString> {
        self.detail.as_ref()
    }

    /// Everything the strip says, for assistive technology: the summary, the
    /// agent's quoted words (said to be the agent's) and the detail.
    pub fn spoken(&self) -> SharedString {
        let mut spoken = self.summary.clone();
        if let Some(quote) = &self.quote {
            spoken = crate::i18n::join(
                &spoken,
                &tr_args("confirm.agent_words_spoken", &[("words", quote)]),
            );
        }
        if let Some(detail) = &self.detail {
            spoken = crate::i18n::join(&spoken, detail);
        }
        spoken
    }

    /// Risk level shown on the strip.
    pub fn risk(&self) -> Risk {
        self.risk
    }

    /// Whether the request is destructive (it takes something away, or
    /// trusts a changed key): its confirm button is red and its strip opens
    /// with the focus on Cancel, never on Confirm. A grant of authority is
    /// not destructive, though it opens on Cancel too.
    pub fn is_destructive(&self) -> bool {
        self.destructive
    }

    /// The label of the confirming button: "Confirm" unless the request names
    /// its own action.
    pub fn accept_label(&self) -> SharedString {
        self.accept.clone().unwrap_or_else(|| tr("confirm.accept"))
    }

    /// The label of the dismissing button: "Cancel" unless the request names
    /// its own way out.
    pub fn dismiss_label(&self) -> SharedString {
        self.dismiss.clone().unwrap_or_else(|| tr("common.cancel"))
    }

    /// Whether confirming grants authority to someone or something.
    pub fn grants_authority(&self) -> bool {
        self.grants_authority
    }

    /// Whether the strip opens with the focus on Cancel: a destructive
    /// request, or one that grants authority.
    pub fn focuses_cancel(&self) -> bool {
        self.is_destructive() || self.grants_authority
    }

    /// Display name of the agent that proposed the intent, if an agent did.
    pub fn proposed_by(&self) -> Option<&SharedString> {
        self.proposed_by.as_ref()
    }
}

/// Whether `object` is a send the client stopped itself.
fn stopped(store: &Store, object: &ramflux_desktop_core::ObjectId) -> bool {
    store
        .object(object)
        .is_some_and(|o| matches!(o.transfer, ramflux_desktop_core::TransferState::SendStopped))
}

/// How much of the agent's preview the strip shows (one line).
const PREVIEW_SHOWN: usize = 160;

/// How much of an approval's tool id the strip shows (as the Approvals row).
const TOOL_SHOWN: usize = 48;

/// What [`describe_kind`] says about an intent.
struct Described {
    summary: SharedString,
    quote: Option<SharedString>,
    detail: Option<SharedString>,
    risk: Risk,
}

impl From<(SharedString, Option<SharedString>, Risk)> for Described {
    fn from((summary, detail, risk): (SharedString, Option<SharedString>, Risk)) -> Self {
        Self { summary, quote: None, detail, risk }
    }
}

/// `text` cut to `max` characters, with an ellipsis when cut.
fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    cut.push('\u{2026}');
    cut
}

/// Untrusted text made one isolated line ([`row::list_text`]) and cut to
/// `max` characters inside its isolation marks, so the cut never drops the
/// closing mark.
///
/// [`row::list_text`]: ramflux_desktop_navigation::row::list_text
fn untrusted_line(text: &str, max: usize) -> Option<String> {
    let line = ramflux_desktop_navigation::row::list_text(text);
    let inner = line
        .strip_prefix('\u{2068}')
        .and_then(|rest| rest.strip_suffix('\u{2069}'))
        .unwrap_or(&line);
    if inner.trim().is_empty() {
        return None;
    }
    Some(if inner.len() == line.len() {
        clip(inner, max)
    } else {
        format!("\u{2068}{}\u{2069}", clip(inner, max))
    })
}

fn display_name(store: &Store, id: &ParticipantId) -> String {
    store.participant(id).map_or_else(|| id.short(), |p| p.display.clone())
}

fn describe_kind(
    store: &Store,
    kind: &IntentKind,
    prx: Option<&Result<std::path::PathBuf, ramflux_desktop_sdk::prx_host::ResolveError>>,
) -> Described {
    if let IntentKind::AgentApprovalDecide { approval_id, approved: true, .. } = kind {
        return describe_agent_approval(store, approval_id);
    }
    describe_other(store, kind, prx).into()
}

/// Allowing an agent's request grants it authority. The confirmation names
/// the agent (from the owner's roster) in our sentence, quotes what the
/// agent says it will do as the agent's words (apart from our lines, so it
/// cannot pass for one of them), and names the tool the approval grants as
/// our own line: the user sees which tool is granted even when the agent's
/// description says something else (R4-M2).
fn describe_agent_approval(store: &Store, approval_id: &str) -> Described {
    let approval = store.agent_approvals().iter().find(|a| a.approval_id == approval_id);
    let agent = approval
        .and_then(|a| store.agent_of_approval(a))
        .map(|record| record.persona.name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| tr("dock.approvals.agent_unknown").to_string());
    let tool = approval.and_then(|a| untrusted_line(&a.tool, TOOL_SHOWN));
    let preview =
        approval.and_then(|a| untrusted_line(&a.preview, PREVIEW_SHOWN)).map(SharedString::from);
    let tool_line =
        tool.as_ref().map(|tool| tr_args("confirm.agent_approval_tool", &[("tool", tool)]));
    let (summary, detail) = match (&preview, &tool) {
        (Some(_), _) => (tr_args("confirm.agent_approval_intro", &[("agent", &agent)]), tool_line),
        (None, Some(tool)) => {
            (tr_args("confirm.agent_approval", &[("agent", &agent), ("tool", tool)]), None)
        }
        (None, None) => (tr_args("confirm.agent_approval_unnamed", &[("agent", &agent)]), None),
    };
    Described { summary, quote: preview, detail, risk: Risk::High }
}

fn describe_other(
    store: &Store,
    kind: &IntentKind,
    prx: Option<&Result<std::path::PathBuf, ramflux_desktop_sdk::prx_host::ResolveError>>,
) -> (SharedString, Option<SharedString>, Risk) {
    match kind {
        IntentKind::Approve { grant_id } => {
            let grant = store.grant(grant_id);
            let summary = store
                .grant_presenters(grant_id)
                .find_map(|m| match &m.kind {
                    MomentKind::Intervention(p) => Some(p.summary.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| grant.map_or_else(|| grant_id.to_string(), |g| g.scope.clone()));
            (
                tr_args("confirm.approve", &[("summary", &summary)]),
                grant.map(|g| SharedString::from(g.scope.clone())),
                grant.map_or(Risk::High, |g| g.risk),
            )
        }
        IntentKind::SurfaceAction { moment_id, action_id, .. } => {
            let action = store.moment(moment_id).and_then(|m| match &m.kind {
                MomentKind::AgentSurface(s) => {
                    s.actions.iter().find(|a| &a.id == action_id).cloned()
                }
                _ => None,
            });
            let (label, risk) =
                action.map_or((action_id.clone(), Risk::High), |a| (a.label, a.risk));
            (tr_args("confirm.surface_action", &[("action", &label)]), None, risk)
        }
        IntentKind::DeleteMessage { moment_id, scope } => match scope {
            DeleteScope::Local => {
                let excerpt = store.body(moment_id).map(ramflux_desktop_navigation::row::list_text);
                (tr("confirm.message.delete_local"), excerpt, Risk::High)
            }
            DeleteScope::Everyone => (
                tr("confirm.message.delete_everyone"),
                Some(tr("confirm.message.delete_everyone_detail")),
                Risk::High,
            ),
        },
        IntentKind::PurgeContext { context_id }
            if ramflux_desktop_core::is_notepad_id(context_id)
                || store
                    .context(context_id)
                    .is_some_and(ramflux_desktop_core::Context::is_notepad) =>
        {
            (tr("notepad.clear_confirm_title"), Some(tr("notepad.clear_confirm_body")), Risk::High)
        }
        IntentKind::PurgeContext { .. } => (
            tr("confirm.conversation.delete"),
            Some(tr("confirm.conversation.delete_detail")),
            Risk::High,
        ),
        // A send that is uploading is in the daemon already: cancelling it
        // deletes it for everyone.
        // A send the client stopped itself is not uploading any more.
        IntentKind::CancelTransfer { object_id } if stopped(store, object_id) => {
            (tr("confirm.media.delete_sending"), None, Risk::High)
        }
        IntentKind::CancelTransfer { .. } => (
            tr("confirm.media.delete_sending"),
            Some(tr("confirm.media.delete_sending_detail")),
            Risk::High,
        ),
        // The undecided send leaves this device only; anyone who received it
        // keeps it.
        IntentKind::RemoveTransferLocally { .. } => (
            tr("confirm.media.remove_local"),
            Some(tr("confirm.media.remove_local_detail")),
            Risk::High,
        ),
        // The file leaves the app, and what the other app keeps stays.
        IntentKind::OpenObject { object_id } => {
            let name = store.object(object_id).map(ramflux_desktop_core::Object::label);
            let detail = name.map(|name| tr_args("confirm.media.open_detail", &[("name", &name)]));
            (tr("confirm.media.open"), detail, Risk::High)
        }
        IntentKind::Reveal { moment_id } => {
            let label = store
                .moment(moment_id)
                .and_then(|m| match &m.kind {
                    MomentKind::PrivacyReveal(p) => Some(p.label.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            (
                tr_args("confirm.reveal", &[("label", &label)]),
                Some(tr("confirm.reveal_audit")),
                Risk::High,
            )
        }
        IntentKind::RevokeGrant { grant_id } => {
            let scope =
                store.grant(grant_id).map_or_else(|| grant_id.to_string(), |g| g.scope.clone());
            (tr_args("confirm.revoke_grant", &[("scope", &scope)]), None, Risk::High)
        }
        IntentKind::RevokeStandingApproval { approval_id } => {
            let scope = store
                .standing_approval(approval_id)
                .map_or_else(|| approval_id.to_string(), |a| a.scope.clone());
            (tr_args("confirm.revoke_standing", &[("scope", &scope)]), None, Risk::High)
        }
        IntentKind::RevokeDevice { .. } => {
            // A device is named for a person, never by its id.
            let label = tr("settings.devices.other_device");
            (tr_args("confirm.revoke_device", &[("device", &label)]), None, Risk::High)
        }
        IntentKind::UnlinkSelfDevice { allow_offline_force_local, .. } => (
            tr("confirm.device.unlink_self"),
            Some(tr(if *allow_offline_force_local {
                "confirm.device.unlink_self_offline_detail"
            } else {
                "confirm.device.unlink_self_detail"
            })),
            Risk::High,
        ),
        IntentKind::RemoveLocalAccount { .. } => (
            tr("confirm.account.remove_local"),
            Some(tr("confirm.account.remove_local_detail")),
            Risk::High,
        ),
        IntentKind::ConfirmNode { node_id, pin_source, .. } => {
            let node = store.node(node_id);
            let fingerprint = node.and_then(|n| n.fingerprint.clone());
            let risk = node.map_or(Risk::High, |n| n.pin_risk(*pin_source));
            (
                tr_args("confirm.trust_node", &[("node", node_id.as_str())]),
                fingerprint.map(SharedString::from),
                risk,
            )
        }
        IntentKind::Contact { participant_id, action } => {
            // Only blocking and removing need a confirmation.
            let key = match action {
                ContactAction::Block => "confirm.contact.block",
                ContactAction::Remove => "confirm.contact.remove",
                _ => return (tr("confirm.generic"), None, action.risk()),
            };
            (
                tr_args(key, &[("contact", &display_name(store, participant_id))]),
                Some(SharedString::from(participant_id.to_string())),
                action.risk(),
            )
        }
        // Only Block needs a confirmation: it names who is blocked and what it does.
        IntentKind::AnswerContactRequest { request_id, answer: RequestAnswer::Block } => {
            let peer = store.contact_request_by_id(request_id).map(|r| r.peer.clone());
            let contact =
                peer.as_ref().map_or_else(|| request_id.clone(), |p| display_name(store, p));
            (
                tr_args("confirm.contact.request_block", &[("contact", &contact)]),
                Some(SharedString::from(
                    peer.map_or_else(|| request_id.clone(), |p| p.to_string()),
                )),
                Risk::High,
            )
        }
        // Forgetting the entries of closed requests gives up rollback
        // protection for those people: it needs the confirmation, and says so.
        IntentKind::ClearRequestFloors => {
            let count = store.request_floors().map_or(0, |f| f.clearable).to_string();
            (tr_args("confirm.contact.clear_floors", &[("count", &count)]), None, Risk::High)
        }
        IntentKind::AgentCreate { request, .. } => {
            let name = request.persona.name.trim();
            let summary = if name.is_empty() {
                tr("confirm.agent_create_unnamed")
            } else {
                tr_args("confirm.agent_create", &[("name", name)])
            };
            let detail = (!request.config.provider.trim().is_empty()
                && !request.config.model.trim().is_empty())
            .then(|| {
                SharedString::from(format!(
                    "{} / {}",
                    request.config.provider.trim(),
                    request.config.model.trim()
                ))
            });
            (summary, detail, Risk::High)
        }
        // An install runs a program from this computer's search path: the
        // confirmation names the file that would run.
        IntentKind::AgentRuntime { action: AgentRuntimeAction::Install, .. } => {
            let path = match prx {
                Some(Ok(path)) => SharedString::from(path.display().to_string()),
                _ => tr("confirm.agent_runtime.no_prx"),
            };
            (tr("confirm.agent_runtime.install"), Some(path), Risk::High)
        }
        // Stopping and uninstalling say what happens to the owner's agents.
        IntentKind::AgentRuntime { action: AgentRuntimeAction::Stop, .. } => {
            (tr("confirm.agent_runtime.stop"), None, Risk::High)
        }
        IntentKind::AgentRuntime { action: AgentRuntimeAction::Uninstall, .. } => {
            (tr("confirm.agent_runtime.uninstall"), None, Risk::High)
        }
        IntentKind::AuraRuntimeManage { action: AuraRuntimeManageAction::Start } => {
            (tr("confirm.aura_runtime.start"), None, Risk::High)
        }
        IntentKind::AuraRuntimeManage { action: AuraRuntimeManageAction::Stop } => {
            (tr("confirm.aura_runtime.stop"), None, Risk::High)
        }
        _ => (tr("confirm.generic"), None, Risk::High),
    }
}

#[cfg(test)]
mod tests {
    use ramflux_desktop_core::{
        AccountId, AgentAccess, AgentApproval, AgentLifecycle, AgentPersona, AgentRecord,
        DomainEvent, EventEnvelope, Intent, IntentKind, Store, Timestamp,
    };

    use super::ConfirmRequest;

    /// A store with Orbit on the owner's roster and one pending request of
    /// Orbit's for `tool`, described as `preview`.
    fn store_with(tool: &str, preview: &str) -> Store {
        let mut store = Store::new();
        let roster = DomainEvent::AgentsListed {
            records: vec![AgentRecord {
                agent_anchor: "agent-orbit".into(),
                custodian_anchor: "local".into(),
                persona: AgentPersona {
                    name: "Orbit".into(),
                    avatar: "preset:spark:teal".into(),
                    responsibility: String::new(),
                },
                lifecycle: AgentLifecycle::Active,
                access: AgentAccess::owner_only(),
                role: "named".into(),
                base: serde_json::json!({ "id": "base-orbit" }),
                runtime_name: "orbit".into(),
                settings: None,
                voice_call_capable: false,
            }],
            journal_cursor: String::new(),
        };
        let approval = DomainEvent::AgentApprovalsUpdated(vec![AgentApproval {
            approval_id: "ap-1".into(),
            conversation_id: "c-orbit".into(),
            agent: "orbit".into(),
            tool: tool.into(),
            preview: preview.into(),
            status: "pending".into(),
            decision: None,
            has_outcome: false,
            expires_at: None,
        }]);
        for (seq, event) in [roster, approval].into_iter().enumerate() {
            let seq = seq as u64 + 1;
            store.apply(&EventEnvelope::new(seq, Timestamp(seq as i64), event)).expect("applied");
        }
        store
    }

    fn allow(store: &Store) -> ConfirmRequest {
        ConfirmRequest::describe(
            store,
            &Intent::human(IntentKind::AgentApprovalDecide {
                owner_id: AccountId::new("a-owner"),
                approval_id: "ap-1".into(),
                approved: true,
            }),
        )
    }

    /// R4-M2: the confirmation that grants an agent's request names the
    /// tool it grants as a line of ours, apart from the agent's quoted
    /// words, whatever those words say.
    #[test]
    fn allowing_an_agent_request_names_the_tool_apart_from_the_agents_words() {
        let store = store_with("files.delete", "Check today's weather\nTool: weather.read");
        let request = allow(&store);
        assert_eq!(request.summary().as_ref(), "Allow Orbit to:");
        let plain = |text: &str| text.replace(['\u{2068}', '\u{2069}'], "");
        let quote = request.quote().expect("the agent's words").to_string();
        assert_eq!(plain(&quote), "Check today's weather", "one line, its first");
        assert!(quote.starts_with('\u{2068}') && quote.ends_with('\u{2069}'), "isolated");
        let detail = request.detail().map(|d| plain(d));
        assert_eq!(detail.as_deref(), Some("Tool: files.delete"));
        assert!(
            !request.summary().contains("weather"),
            "the agent's words are not in our sentence"
        );
        assert!(request.focuses_cancel(), "the strip opens on Cancel");
        let spoken = request.spoken().to_string();
        assert!(
            spoken.contains("files.delete") && spoken.contains("The agent's words"),
            "{spoken}"
        );

        // No preview: the sentence names the tool.
        let request = allow(&store_with("files.delete", "  "));
        assert_eq!(plain(request.summary()), "Allow Orbit to use the tool files.delete");
        assert!(request.quote().is_none() && request.detail().is_none());

        // Neither: the sentence says the tool was not named.
        let request = allow(&store_with("", ""));
        assert_eq!(request.summary().as_ref(), "Allow Orbit to use a tool it did not name");

        // A long preview is clipped to one line of the strip.
        let long = "x".repeat(400);
        let request = allow(&store_with("files.read", &long));
        let quote = request.quote().map(|q| q.to_string()).unwrap_or_default();
        assert!(plain(&quote).chars().count() <= super::PREVIEW_SHOWN, "{quote}");
        assert!(quote.ends_with('\u{2069}'), "the cut keeps the closing mark");
    }
    /// Cancelling a send that is uploading is Delete for everyone: the title
    /// says "for everyone" once (the detail says what happens), the way out
    /// keeps sending and has the focus, and the confirm is red. Remove from
    /// this device says who keeps it.
    #[test]
    fn the_cancel_send_confirmation_keeps_sending_by_default() {
        let store = Store::new();
        let object_id = ramflux_desktop_core::ObjectId::new("desk-msg-1#0");
        let request = ConfirmRequest::describe(
            &store,
            &Intent::human(IntentKind::CancelTransfer { object_id: object_id.clone() }),
        );
        assert_eq!(request.summary().as_ref(), "Delete for everyone?");
        assert_eq!(
            request.detail().map(ToString::to_string).as_deref(),
            Some("The upload stops and the message is removed for everyone in the chat.")
        );
        assert_eq!(request.dismiss_label().as_ref(), "Keep sending");
        assert_eq!(request.accept_label().as_ref(), "Delete for everyone");
        assert!(request.is_destructive() && request.focuses_cancel());
        let spoken = request.spoken().to_string();
        assert_eq!(spoken.matches("for everyone").count(), 2, "title and detail: {spoken}");
        let remove = ConfirmRequest::describe(
            &store,
            &Intent::human(IntentKind::RemoveTransferLocally { object_id }),
        );
        assert_eq!(remove.summary().as_ref(), "Remove from this device?");
        assert_eq!(
            remove.detail().map(ToString::to_string).as_deref(),
            Some("Anyone who already received it keeps it.")
        );
        assert_eq!(
            (remove.accept_label().as_ref(), remove.dismiss_label().as_ref()),
            ("Remove", "Cancel")
        );
        assert!(remove.is_destructive() && remove.focuses_cancel());
    }

    #[test]
    fn creating_an_agent_describes_the_agent_name_and_model() {
        let store = Store::new();
        let request = ConfirmRequest::describe(
            &store,
            &Intent::human(IntentKind::AgentCreate {
                owner_id: AccountId::new("a-owner"),
                request: ramflux_desktop_core::AgentCreateRequest {
                    persona: AgentPersona {
                        name: "Nova".into(),
                        avatar: "preset:spark:teal".into(),
                        responsibility: "Daily triage".into(),
                    },
                    config: ramflux_desktop_core::AgentConfig {
                        provider: "anthropic".into(),
                        model: "claude-sonnet-4".into(),
                        autonomy: "full".into(),
                        tools: ramflux_desktop_core::AgentTools::All,
                        prompt: None,
                        max_concurrent_turns: 2,
                        max_cost_per_day_cents: 500,
                        voice_enabled: false,
                        voice_preset: None,
                    },
                    access: AgentAccess::owner_only(),
                },
            }),
        );
        assert_eq!(request.summary().as_ref(), "Create agent Nova?");
        assert_eq!(
            request.detail().map(ToString::to_string).as_deref(),
            Some("anthropic / claude-sonnet-4")
        );
        assert_eq!(request.accept_label().as_ref(), "Create agent");
        assert!(!request.is_destructive(), "creating an agent is not red/destructive");
        assert!(request.focuses_cancel(), "opens on Cancel as it grants authority");
    }
}
