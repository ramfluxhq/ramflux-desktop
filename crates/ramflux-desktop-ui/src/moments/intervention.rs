// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Intervention moments: an approval bound to a grant.
//!
//! The body has three blocks: `summary`, `details` (a disclosure, view-local)
//! and `decision` (Approve / Deny). Approving a high-risk grant never commits
//! here: the root receives the request and policy opens the confirmation
//! strip above the composer.
//!
//! When a task step owns the grant, the decision lives only in that step
//! (one moment, one place) and this moment collapses to a one-line
//! reference ([`task_reference`]) that brings the task step into view.

use crate::style::DesignButton as _;
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::description_list::DescriptionList;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{App, IntoElement, SharedString, Window, div};
use ramflux_desktop_core::{
    AuditEntry, BlockId, Grant, GrantState, InterventionPayload, Lifecycle, Risk, Scope,
    UiEventKind,
};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, forward_icon, h_flex};
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary};

/// Block id of the reference to the owning task step.
pub const TASK_REFERENCE_BLOCK: &str = "task-reference";

use super::{OwningStep, RowRefs};
use crate::bubble::EventSink;
use crate::i18n::{self, tr, tr_args};

/// Block id of the disclosure.
pub const DETAILS_BLOCK: &str = "details";
/// Block id of the Approve / Deny controls.
pub const DECISION_BLOCK: &str = "decision";

/// The body of an intervention moment.
#[derive(IntoElement)]
pub struct InterventionBody {
    payload: InterventionPayload,
    grant: Option<Grant>,
    audit: Option<AuditEntry>,
    proposer: SharedString,
    lifecycle: Lifecycle,
    sink: EventSink,
    expanded: bool,
}

impl InterventionBody {
    /// A body emitting through the moment-scoped `sink`.
    pub fn new(
        payload: InterventionPayload,
        refs: &RowRefs,
        lifecycle: Lifecycle,
        sink: EventSink,
    ) -> Self {
        let grant = refs.grants.get(&payload.grant_id).cloned();
        let audit = refs
            .audit
            .iter()
            .rev()
            .find(|entry| entry.subject == payload.grant_id.as_str())
            .cloned();
        Self {
            payload,
            grant,
            audit,
            proposer: SharedString::default(),
            lifecycle,
            sink,
            expanded: false,
        }
    }

    /// Display name of the participant who asked.
    pub fn proposed_by(mut self, proposer: SharedString) -> Self {
        self.proposer = proposer;
        self
    }

    /// Whether the details disclosure is open.
    pub fn expanded(mut self, expanded: bool) -> Self {
        self.expanded = expanded;
        self
    }

    fn is_open(&self) -> bool {
        self.lifecycle == Lifecycle::NeedsMe
            && self
                .grant
                .as_ref()
                .is_none_or(|grant| grant.state == GrantState::Pending && grant.failure.is_none())
    }
}

impl RenderOnce for InterventionBody {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let risk_color = if self.payload.risk.requires_confirmation() {
            cx.theme().danger
        } else {
            cx.theme().muted_foreground
        };
        let open = self.is_open();
        let details_sink = self.sink.scoped(Scope::Block(BlockId::new(DETAILS_BLOCK)));
        let decision_sink = self.sink.scoped(Scope::Block(BlockId::new(DECISION_BLOCK)));
        let expanded = self.expanded;
        let failed = self.grant.as_ref().is_some_and(|g| g.failure.is_some());
        v_flex()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .gap(space(2.))
            .p(space(3.))
            .border_1()
            .border_color(if open || failed { risk_color } else { cx.theme().border })
            .rounded(cx.theme().radius_lg)
            .bg(cx.theme().group_box)
            .child(
                h_flex()
                    .min_w_0()
                    .overflow_hidden()
                    .gap(space(2.))
                    .items_start()
                    .child(Icon::new(IconName::TriangleAlert).small().text_color(risk_color))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .gap(space(1.))
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .truncate()
                                    .text_size(text_secondary())
                                    .text_color(cx.theme().foreground)
                                    .child(self.payload.summary.clone()),
                            )
                            // No risk badge (D-7): the request in plain
                            // words carries the weight; the scope stays.
                            .when_some(self.grant.as_ref(), |col, grant| {
                                col.child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .truncate()
                                        .text_size(text_caption())
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_color(cx.theme().muted_foreground)
                                        .text_ltr()
                                        .child(i18n::bidi::ltr(&grant.scope)),
                                )
                            }),
                    )
                    .child(
                        Button::new("details")
                            .flex_none()
                            .ghost()
                            .xsmall()
                            .icon(if expanded { IconName::ChevronDown } else { forward_icon() })
                            .label(tr("moment.intervention.details"))
                            .on_click(move |_, window, cx| {
                                details_sink.emit(
                                    UiEventKind::ExpandToggled { expanded: !expanded },
                                    window,
                                    cx,
                                );
                            }),
                    ),
            )
            .when(expanded, |body| body.child(details(self.grant.as_ref(), self.payload.risk)))
            .child(match self.grant.as_ref().and_then(|g| g.failure) {
                Some(failure) => super::grant_failure::render(failure, cx),
                None if open => decision(decision_sink, self.payload.risk, cx).into_any_element(),
                None => resolution(self.grant.as_ref(), self.lifecycle, cx).into_any_element(),
            })
            .child(audit_line(&self.proposer, self.audit.as_ref(), cx))
    }
}

fn details(grant: Option<&Grant>, risk: Risk) -> impl IntoElement {
    let mut list = DescriptionList::new().columns(1).item(tr("grant.risk"), i18n::risk(risk), 1);
    if let Some(grant) = grant {
        let expiry: SharedString =
            grant.expiry.map_or_else(|| tr("grant.no_expiry"), |at| i18n::time_of_day(at).into());
        list = list
            .item(tr("grant.scope"), SharedString::from(grant.scope.clone()), 1)
            .item(tr("grant.args_hash"), SharedString::from(grant.args_hash.clone()), 1)
            .item(
                tr("grant.single_use"),
                tr(if grant.single_use { "common.yes" } else { "common.no" }),
                1,
            )
            .item(tr("grant.expiry"), expiry, 1);
    }
    list
}

/// The host-drawn decision: Deny then Allow in the RF approval controls.
/// The trusted facts it binds stay visible in the header (the scope) and
/// in full in the details disclosure, so the card keeps its height in the
/// conversation. Allowing a high-risk grant opens the host's confirm strip
/// first; nothing here authorizes on its own.
fn decision(sink: EventSink, risk: Risk, cx: &App) -> impl IntoElement {
    use ramflux_desktop_navigation::generated::catalog;
    let approve_sink = sink.clone();
    // Approving a high-risk grant needs the confirm strip first, so
    // the label carries an ellipsis.
    let approve_label = tr(if risk.requires_confirmation() {
        "moment.intervention.approve_ask"
    } else {
        "moment.intervention.approve"
    });
    div().id("approval-controls").test_support().child(catalog::approval_controls(
        Button::new("deny")
            .design_secondary(cx)
            .small()
            .design_label(tr("moment.intervention.deny"))
            .on_click(move |_, window, cx| {
                sink.emit(UiEventKind::DenyPressed, window, cx);
            }),
        Button::new("approve").design_primary(cx).small().design_label(approve_label).on_click(
            move |_, window, cx| {
                approve_sink.emit(UiEventKind::ApprovePressed, window, cx);
            },
        ),
        ramflux_desktop_navigation::palette(cx),
    ))
}

fn resolution(grant: Option<&Grant>, lifecycle: Lifecycle, cx: &App) -> impl IntoElement {
    let key = match grant.map(|g| g.state) {
        Some(GrantState::Approved) => "moment.intervention.approved",
        Some(GrantState::Denied) => "moment.intervention.denied",
        Some(GrantState::Expired) => "moment.intervention.expired",
        Some(GrantState::Revoked) => "moment.intervention.revoked",
        Some(GrantState::Pending) | None => match lifecycle {
            Lifecycle::Dismissed => "moment.intervention.denied",
            _ => "moment.intervention.closed",
        },
    };
    div().text_size(text_caption()).text_color(cx.theme().muted_foreground).child(tr(key))
}

/// Who proposed the request and, once decided with a confirmation, that the
/// attended human confirmed it (and when).
fn audit_line(proposer: &SharedString, audit: Option<&AuditEntry>, cx: &App) -> impl IntoElement {
    let confirmed = audit.filter(|entry| entry.human_confirmed).map(|entry| {
        tr_args("moment.intervention.confirmed_by", &[("time", &i18n::time_of_day(entry.at))])
    });
    h_flex()
        .id("intervention-audit")
        .min_w_0()
        .overflow_hidden()
        .flex_wrap()
        .gap(space(2.))
        .text_size(text_caption())
        .text_color(cx.theme().muted_foreground)
        .child(tr_args("moment.intervention.proposed_by", &[("name", proposer)]))
        .when_some(confirmed, |row, confirmed| row.child(confirmed))
        .test_support()
}

/// The one-line reference shown instead of a decision when a task step owns
/// the grant. Its button asks the conversation field (view-local) to bring
/// the task moment into view with its steps open.
pub fn task_reference(owner: Option<&OwningStep>, sink: &EventSink, cx: &App) -> impl IntoElement {
    let Some(owner) = owner.cloned() else {
        return h_flex().id("intervention-task-reference");
    };
    let sink = sink.scoped(Scope::Block(BlockId::new(TASK_REFERENCE_BLOCK)));
    let target = owner.moment_id.clone();
    h_flex()
        .id("intervention-task-reference")
        .gap(space(2.))
        .text_size(text_caption())
        .text_color(cx.theme().muted_foreground)
        .child(Icon::new(IconName::LayoutDashboard).xsmall())
        .child(div().flex_1().min_w_0().truncate().child(tr_args(
            "moment.intervention.in_task",
            &[("task", &owner.title), ("step", &owner.number.to_string()), ("label", &owner.label)],
        )))
        .child(
            Button::new("intervention-open-task")
                .ghost()
                .xsmall()
                .label(tr("moment.intervention.open_task"))
                .on_click(move |_, window, cx| {
                    sink.emit(
                        UiEventKind::FocusMomentRequested { moment_id: target.clone() },
                        window,
                        cx,
                    );
                }),
        )
}
