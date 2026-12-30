// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The approvals dock: agents' approvals (D40), pending requests (decided in place, through the same
//! policy as the inline intervention), decided grants (an approved, unused
//! grant can be revoked with a confirmation), standing approvals (revocable with a
//! confirmation) and the read-only audit trail.

use crate::style::{ButtonKind, DesignButton as _};
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Entity, IntoElement, Render, SharedString, Subscription, Window, div,
};
use ramflux_desktop_core::{
    AccountId, Actor, AgentApproval, AuditEntry, Grant, GrantFilter, GrantState, ListState,
    Listing, MomentKind, Scope, StandingApproval, Store, UiEventKind, selectors,
};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary};

use super::{empty_line, section};
use crate::app::{StoreEvent, StoreHandle};
use crate::bubble::EventSink;
use crate::i18n::{self, tr, tr_args};
use crate::ids::domain_id;

/// Audit records shown (newest first).
pub const AUDIT_SHOWN: usize = 20;

/// Characters of an agent's name, tool and preview shown in an approval row.
const NAME_SHOWN: usize = 48;
const TOOL_SHOWN: usize = 48;
const PREVIEW_SHOWN: usize = 160;

/// The approvals dock content.
pub struct ApprovalsDock {
    store: Entity<StoreHandle>,
    sink: EventSink,
    _subscription: Subscription,
}

impl ApprovalsDock {
    /// A dock over `store`; `sink` is the root sink (the dock adds its scopes).
    pub fn new(store: Entity<StoreHandle>, sink: EventSink, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(&store, |_, _, event: &StoreEvent, cx| {
            if let StoreEvent::Changed(changes) = event
                && changes.touches_docks()
            {
                cx.notify();
            }
        });
        Self { store, sink, _subscription: subscription }
    }
}

fn grant_line(grant: &Grant, cx: &App) -> AnyElement {
    h_flex()
        .min_w_0()
        .overflow_hidden()
        .gap(space(2.))
        .text_size(text_caption())
        .text_color(cx.theme().muted_foreground)
        .child(div().flex_none().child(i18n::risk(grant.risk)))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .truncate()
                .font_family(cx.theme().mono_font_family.clone())
                .child(grant.args_hash.clone()),
        )
        .when_some(grant.expiry, |row, at| {
            row.child(
                div()
                    .flex_none()
                    .child(tr_args("dock.approvals.expires", &[("time", &i18n::date_time(at))])),
            )
        })
        .into_any_element()
}

/// A pending grant with Approve / Deny scoped to the moment that presents it.
fn pending_row(store: &Store, grant: &Grant, sink: &EventSink, cx: &App) -> AnyElement {
    let moment = selectors::presenting_moment(store, &grant.id);
    let summary = moment
        .and_then(|m| match &m.kind {
            MomentKind::Intervention(p) => Some(p.summary.clone()),
            _ => None,
        })
        .unwrap_or_else(|| grant.scope.clone());
    let decide = moment.map(|m| {
        let scoped =
            sink.scoped(Scope::Context(m.context_id.clone())).scoped(Scope::Moment(m.id.clone()));
        let deny = scoped.clone();
        // Deny first, the granting action rightmost (D-7).
        h_flex()
            .gap(space(2.))
            .child(
                Button::new("deny")
                    .xsmall()
                    .design_secondary(cx)
                    .design_label(tr("moment.intervention.deny"))
                    .on_click(move |_, window, cx| deny.emit(UiEventKind::DenyPressed, window, cx)),
            )
            .child(
                Button::new("approve")
                    .xsmall()
                    .design_primary(cx)
                    .design_label(tr(if grant.risk.requires_confirmation() {
                        "moment.intervention.approve_ask"
                    } else {
                        "moment.intervention.approve"
                    }))
                    .on_click(move |_, window, cx| {
                        scoped.emit(UiEventKind::ApprovePressed, window, cx)
                    }),
            )
    });
    // A failed grant is closed: its failure replaces the decision.
    let failure = grant.failure.map(|failure| crate::moments::grant_failure::render(failure, cx));
    let decide = if failure.is_some() { None } else { decide };
    v_flex()
        .id(domain_id("approvals-pending", &grant.id))
        .min_w_0()
        .overflow_hidden()
        .gap(space(1.))
        .px(space(3.))
        .py(space(1.))
        .child(
            div()
                .w_full()
                .min_w_0()
                .truncate()
                .text_size(text_secondary())
                .font_medium()
                .child(summary),
        )
        .child(grant_line(grant, cx))
        .children(failure)
        .children(decide)
        .into_any_element()
}

fn grant_row(grant: &Grant, sink: &EventSink, cx: &App) -> AnyElement {
    let revoke = (grant.state == GrantState::Approved).then(|| {
        let sink = sink.clone();
        let grant_id = grant.id.clone();
        Button::new("revoke")
            .xsmall()
            .design_secondary(cx)
            .design_label(tr("dock.approvals.revoke"))
            .on_click(move |_, window, cx| {
                sink.emit(
                    UiEventKind::RevokeGrantPressed { grant_id: grant_id.clone() },
                    window,
                    cx,
                )
            })
    });
    h_flex()
        .id(domain_id("approvals-grant", &grant.id))
        .min_w_0()
        .overflow_hidden()
        .gap(space(2.))
        .px(space(3.))
        .py(space(1.))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .text_size(text_secondary())
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(grant.scope.clone()),
                )
                .child(
                    div()
                        .text_size(text_caption())
                        .text_color(cx.theme().muted_foreground)
                        .child(i18n::grant_state(grant.state)),
                )
                .when_some(grant.failure, |col, failure| {
                    col.child(
                        div()
                            .id("grant-failure-note")
                            .text_size(text_caption())
                            .text_color(cx.theme().danger)
                            .child(crate::moments::grant_failure::reason(failure)),
                    )
                }),
        )
        .children(revoke)
        .into_any_element()
}

fn standing_row(approval: &StandingApproval, sink: &EventSink, cx: &App) -> AnyElement {
    let revoke = (!approval.revoked).then(|| {
        let sink = sink.clone();
        let approval_id = approval.id.clone();
        Button::new("revoke")
            .xsmall()
            .design_secondary(cx)
            .design_label(tr("dock.approvals.revoke"))
            .on_click(move |_, window, cx| {
                sink.emit(
                    UiEventKind::RevokeStandingPressed { approval_id: approval_id.clone() },
                    window,
                    cx,
                );
            })
    });
    let detail = tr_args(
        "dock.approvals.standing_detail",
        &[("risk", &i18n::risk(approval.max_risk)), ("uses", &approval.uses.to_string())],
    );
    h_flex()
        .id(domain_id("approvals-standing", &approval.id))
        .min_w_0()
        .overflow_hidden()
        .gap(space(2.))
        .px(space(3.))
        .py(space(1.))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .text_size(text_secondary())
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(approval.scope.clone()),
                )
                .child(
                    div().text_size(text_caption()).text_color(cx.theme().muted_foreground).child(
                        if approval.revoked { tr("dock.approvals.revoked") } else { detail },
                    ),
                ),
        )
        .children(revoke)
        .into_any_element()
}

/// An agent's approval in a conversation (D40): allow or deny while it is
/// pending, else its state.
///
/// The agent's name comes from the owner's roster (matched by anchor, or by
/// the runtime name PRX uses); an agent the roster does not hold is shown as
/// unknown. The tool and the preview are text the agent supplied: they are
/// shown as plain single lines, clipped, and marked as the agent's own words.
/// An expired approval offers no answer.
fn agent_approval_row(
    handle: &StoreHandle,
    owner: Option<&AccountId>,
    approval: &AgentApproval,
    now_ms: i64,
    sink: &EventSink,
    cx: &App,
) -> AnyElement {
    let store = handle.store();
    let expired = approval.is_expired(now_ms);
    let optimistically_decided = handle.is_approval_optimistically_decided(&approval.approval_id);
    let pending = approval.is_actionable_pending(now_ms) && !optimistically_decided;
    let name = store
        .agent_of_approval(approval)
        .map(|record| record.persona.name.trim())
        .filter(|name| !name.is_empty())
        .map_or_else(|| tr("dock.approvals.agent_unknown"), |name| clip(name, NAME_SHOWN).into());
    let effective_status = approval.decision.as_deref().unwrap_or(approval.status.as_str());
    let state = match effective_status {
        "pending" if expired => tr("dock.approvals.agent_expired"),
        "pending" if pending => tr("dock.approvals.agent_pending"),
        "approved" => tr("dock.approvals.agent_allowed"),
        "denied" => tr("dock.approvals.agent_denied"),
        _ => tr("dock.approvals.agent_other"),
    };
    let decide = |approved: bool, key: &'static str, id: &String, owner: AccountId| {
        let sink = sink.clone();
        let approval_id = id.clone();
        Button::new(domain_id(
            if approved { "agent-approval-allow" } else { "agent-approval-deny" },
            id,
        ))
        .xsmall()
        // Allow is the primary action (it must not read as disabled).
        .design(if approved { ButtonKind::Primary } else { ButtonKind::Secondary }, cx)
        .design_label(tr(key))
        .on_click(move |_, window, cx| {
            sink.emit(
                UiEventKind::AgentApprovalPressed {
                    owner_id: owner.clone(),
                    approval_id: approval_id.clone(),
                    approved,
                },
                window,
                cx,
            );
        })
    };
    h_flex()
        .id(domain_id("agent-approval", &approval.approval_id))
        .min_w_0()
        .overflow_hidden()
        .gap(space(2.))
        .px(space(3.))
        .py(space(1.))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .child(div().min_w_0().truncate().text_size(text_secondary()).child(name))
                .children((!approval.tool.is_empty()).then(|| {
                    agent_text_line(
                        "dock.approvals.agent_tool",
                        "tool",
                        &clip(&approval.tool, TOOL_SHOWN),
                        cx,
                    )
                }))
                .children((!approval.preview.is_empty()).then(|| {
                    agent_text_line(
                        "dock.approvals.agent_preview",
                        "preview",
                        &clip(&approval.preview, PREVIEW_SHOWN),
                        cx,
                    )
                })),
        )
        .child(
            div()
                .flex_none()
                .text_size(text_caption())
                .text_color(cx.theme().muted_foreground)
                .child(state),
        )
        .when_some(owner.filter(|_| pending), |row, owner| {
            // Only an agent the owner's roster holds can be allowed; an
            // unknown agent can be denied.
            // Deny first, Allow rightmost (D-7).
            let known = store.agent_of_approval(approval).is_some();
            row.child(decide(false, "dock.approvals.deny", &approval.approval_id, owner.clone()))
                .children(known.then(|| {
                    decide(true, "dock.approvals.allow", &approval.approval_id, owner.clone())
                }))
        })
        .into_any_element()
}

/// One line of text the agent supplied, under a label that says so.
fn agent_text_line(label: &str, key: &str, text: &str, cx: &App) -> AnyElement {
    div()
        .id(SharedString::from(format!("agent-approval-{key}")))
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .truncate()
        .text_size(text_caption())
        .text_color(cx.theme().muted_foreground)
        .child(tr_args(label, &[(key, text)]))
        .into_any_element()
}

/// `text` cut to `max` characters, with an ellipsis when it was longer.
fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('\u{2026}');
    out
}

/// The wall clock in unix milliseconds (0 when it reads before the epoch).
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .unwrap_or(0)
}

fn audit_row(store: &Store, entry: &AuditEntry, cx: &App) -> AnyElement {
    let who = match &entry.proposed_by {
        Actor::Human => tr("audit.you"),
        Actor::Agent(id) | Actor::Member(id) => {
            store.participant(id).map_or_else(|| id.short().into(), |p| p.display.clone().into())
        }
    };
    let confirmed =
        if entry.human_confirmed { tr("audit.confirmed") } else { tr("audit.not_confirmed") };
    h_flex()
        .min_w_0()
        .overflow_hidden()
        .gap(space(2.))
        .px(space(3.))
        .py(space(1.))
        .text_size(text_caption())
        .child(div().text_color(cx.theme().muted_foreground).child(i18n::date_time(entry.at)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .font_family(cx.theme().mono_font_family.clone())
                .truncate()
                .child(format!("{} {}", entry.action, entry.subject)),
        )
        .child(
            div()
                .text_color(cx.theme().muted_foreground)
                .child(tr_args("audit.by", &[("who", &who), ("confirmed", &confirmed)])),
        )
        .into_any_element()
}

impl Render for ApprovalsDock {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let handle = self.store.read(cx);
        let store = handle.store();
        let sink = self.sink.scoped(Scope::Panel(super::DockTool::Approvals.scope_name()));
        let pending: Vec<Grant> =
            selectors::grants(store, GrantFilter::Pending).into_iter().cloned().collect();
        let decided: Vec<Grant> = selectors::grants(store, GrantFilter::All)
            .into_iter()
            .filter(|g| g.state != GrantState::Pending)
            .cloned()
            .collect();
        let standing: Vec<StandingApproval> = store.standing_approvals().cloned().collect();
        let agents: Vec<AgentApproval> = store
            .agent_approvals()
            .iter()
            .filter(|a| !handle.is_approval_optimistically_decided(&a.approval_id))
            .cloned()
            .collect();
        let owner = handle.active_account().cloned();
        let now = now_ms();
        let audit: Vec<AuditEntry> =
            store.audit().iter().rev().take(AUDIT_SHOWN).cloned().collect();
        let agent_waiting = agents.iter().any(|a| a.is_actionable_pending(now));
        let grants_state = crate::list_state::of(store, Listing::Approvals, pending.is_empty());
        v_flex()
            .id("dock-approvals")
            .size_full()
            .overflow_y_scroll()
            .child(section("dock.approvals.agents", cx))
            .when(agents.is_empty(), |col| col.child(empty_line("dock.approvals.none", cx)))
            .children(
                agents
                    .iter()
                    .map(|a| agent_approval_row(handle, owner.as_ref(), a, now, &sink, cx)),
            )
            // "Nothing is waiting" never sits under an agent's request that
            // waits for the user: with no grant pending, the section is left
            // out while an agent request is pending.
            .when(!(agent_waiting && grants_state == ListState::Empty), |col| {
                col.child(section("dock.approvals.pending", cx))
                    .children(crate::list_state::placeholder(
                        "approvals-list-state",
                        grants_state,
                        "dock.approvals.none_pending",
                        cx,
                    ))
                    .children(pending.iter().map(|g| pending_row(store, g, &sink, cx)))
            })
            .child(section("dock.approvals.grants", cx))
            .when(decided.is_empty(), |col| col.child(empty_line("dock.approvals.none", cx)))
            .children(decided.iter().map(|g| grant_row(g, &sink, cx)))
            .child(section("dock.approvals.standing", cx))
            .when(standing.is_empty(), |col| col.child(empty_line("dock.approvals.none", cx)))
            .children(standing.iter().map(|a| standing_row(a, &sink, cx)))
            .child(section("dock.approvals.audit", cx))
            .when(audit.is_empty(), |col| col.child(empty_line("dock.approvals.none", cx)))
            .children(audit.iter().map(|e| audit_row(store, e, cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::clip;

    #[test]
    fn clip_keeps_short_text_and_marks_a_cut() {
        assert_eq!(clip("shell", 48), "shell");
        let cut = clip(&"x".repeat(60), 10);
        assert_eq!(cut.chars().count(), 10);
        assert!(cut.ends_with('\u{2026}'));
    }
}
