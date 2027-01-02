// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Task moments: what an AI participant does for the user inside the
//! conversation, from proposal to result.
//!
//! The card names the task, who works on it and its state, then its steps
//! and the result. A proposal shows the plan with Start and Decline (only
//! for the requester; agents never confirm). A running task shows its
//! active steps (all of them when expanded, view-local) and, for its
//! requester, Cancel.
//!
//! A step that needs the user asks in exactly one place. An approval is
//! decided right inside the step: the grant it waits on, with Approve and
//! Deny scoped to that step (`Block(step-N)`), through the same grant flow
//! and confirm strip as any approval. A choice or an input lives in
//! the agent's surface; the step only points there and brings it into view.
//! Only the requester decides a step; on someone else's task the step says
//! who decides.
//!
//! Trust is stated, not implied: the card shows the assignee's kind as the
//! source authenticated it for the task (a root-signed profile and its
//! current device, or only a claim; see [`crate::identity`]), and the
//! requester's on "Asked by". A stalled assignee, a compacted history and the source's
//! answer to the user's last request are shown in the card
//! (`task_status`).

use crate::style::DesignButton as _;
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Hsla, IntoElement, SharedString, div, px, relative};
use ramflux_desktop_core::selectors::TaskEndingKind;
use ramflux_desktop_core::{
    Actor, BlockId, Grant, GrantState, MomentId, NeedsMe, Scope, StepState, Task, TaskState,
    TaskStep, UiEventKind,
};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, forward_icon, h_flex};
use ramflux_desktop_navigation::scale::{
    DesignText as _, design_px, space, style, text_caption, text_secondary,
};

use super::{RowRefs, RowState};
use crate::bubble::EventSink;
use crate::i18n::{self, tr, tr_args};
use crate::ids::domain_id;
use crate::root::step_block_id;

/// Renders a task progress body.
pub fn render(refs: &RowRefs, sink: &EventSink, state: &RowState, cx: &App) -> impl IntoElement {
    let Some(task) = refs.task.clone() else {
        return v_flex()
            .id("task-progress")
            .test_support()
            .text_size(text_secondary())
            .text_color(cx.theme().muted_foreground)
            .child(tr("moment.task.missing"));
    };
    let assignee = refs.name(&task.assignee);
    let mine = task.requester == Actor::Human;
    let proposal = task.state == TaskState::Proposed;
    let done = task.finished_steps();
    let total = task.steps.len();
    let expanded = state.expanded || proposal;
    let steps: Vec<AnyElement> = task
        .steps
        .iter()
        .enumerate()
        .filter(|(_, step)| {
            expanded
                || matches!(step.state, StepState::Running | StepState::NeedsMe | StepState::Failed)
        })
        .map(|(ix, step)| step_row(ix, step, &assignee, refs, sink, cx))
        .collect();
    // Lossy by design: the hairline bar is only displayed for active states.
    #[allow(clippy::cast_precision_loss)]
    let fraction = if total == 0 { 0.0 } else { (done as f32 / total as f32).clamp(0.0, 1.0) };
    let show_bar = show_progress_bar(task.state);
    let attention = matches!(task.state, TaskState::NeedsMe | TaskState::Proposed);
    let stalled = task.flags.stalled && !task.state.is_terminal();
    // Proportional white card with soft hairline border and single status badge.
    // hairline border, no bulky progress bar on completed tasks, and status
    // shown exactly once.
    let palette = ramflux_desktop_navigation::palette(cx);
    let (_, tone) = state_tone(task.state, cx);
    v_flex()
        .id("task-progress")
        .test_support()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .gap(space(2.))
        .p(space(3.))
        .border_1()
        .border_color(if attention { palette.warning.opacity(0.55) } else { palette.line_soft })
        .rounded(design_px(palette.radius_card))
        .bg(palette.surface_white)
        .child(header(&task, &assignee, cx))
        .when(proposal, |col| {
            col.child(
                div()
                    .text_size(text_caption())
                    .text_color(cx.theme().muted_foreground)
                    .child(tr_args("moment.task.proposal_hint", &[("name", &assignee)])),
            )
        })
        // Omit the progress bar for proposed, cancelled, and completed tasks;
        // render a subtle 2 px hairline track while active or awaiting action.
        .when(show_bar, |col| {
            col.child(
                div()
                    .id("task-bar")
                    .test_support()
                    .aria_label(task.title.clone())
                    .w_full()
                    .h(px(2.0))
                    .rounded_full()
                    .bg(palette.surface)
                    .overflow_hidden()
                    .child(
                        div().h_full().w(relative(fraction)).rounded_full().bg(tone.opacity(0.75)),
                    ),
            )
        })
        .when(stalled, |col| col.child(super::task_status::stalled(&assignee, mine, cx)))
        .children(steps)
        .when_some(task.answer.as_ref(), |col, answer| {
            col.child(super::task_status::answer(answer, &assignee, mine.then_some(sink), cx))
        })
        .when(task.flags.compacted, |col| col.child(super::task_status::compacted(cx)))
        .child(footer(&task, mine, &requester(&task, refs), state.expanded, sink, cx))
        .when_some(result(&task, refs.result_surface.clone(), sink, cx), |col, result| {
            col.child(result)
        })
        .when_some(ending(&task, refs, cx), |col, ending| col.child(ending))
}

/// How a failed or cancelled task without a result ended, by whom: the
/// typed record of its end (a denied step, a decline, a cancel), never an
/// empty summary.
fn ending(task: &Task, refs: &RowRefs, cx: &App) -> Option<AnyElement> {
    if task.result.is_some() {
        return None;
    }
    let (ending, mine) = refs.ending.as_ref()?;
    let name = if *mine { tr("moment.task.ending.you") } else { refs.name(&ending.by) };
    let key = match ending.how {
        TaskEndingKind::Denied | TaskEndingKind::Declined => "moment.task.ending.declined_by",
        TaskEndingKind::Cancelled => "moment.task.ending.cancelled_by",
    };
    let (icon, color) = match ending.how {
        TaskEndingKind::Cancelled => (IconName::Dash, cx.theme().muted_foreground),
        TaskEndingKind::Denied | TaskEndingKind::Declined => (IconName::CircleX, cx.theme().danger),
    };
    let text = tr_args(key, &[("name", &name)]);
    Some(
        h_flex()
            .id("task-ending")
            .aria_label(text.clone())
            .gap(space(2.))
            .text_size(text_secondary())
            .child(Icon::new(icon).small().text_color(color))
            .child(div().flex_1().min_w_0().child(text))
            .test_support()
            .into_any_element(),
    )
}

fn header(task: &Task, assignee: &SharedString, cx: &App) -> impl IntoElement {
    let palette = ramflux_desktop_navigation::palette(cx);
    let (pill_bg, pill_ink) = state_tone(task.state, cx);
    // A tool name (one token, no spaces) reads in the mono face.
    let tool_like = !task.title.trim().is_empty() && !task.title.contains(char::is_whitespace);
    h_flex()
        .gap(space(2.))
        .items_start()
        .child(
            div().pt(design_px(2.0)).child(
                Icon::new(IconName::Bot).size(design_px(16.0)).text_color(palette.secondary),
            ),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(design_px(2.0))
                .child(
                    div()
                        .truncate()
                        .design_text(style::button().weight(gpui_kit::FontWeight::SEMIBOLD))
                        .when(tool_like, |title| title.font_family(palette.font_mono))
                        .text_color(palette.text)
                        .child(task.title.clone()),
                )
                .child(
                    h_flex()
                        .id("task-state")
                        .gap(space(1.))
                        .text_size(text_caption())
                        .child(
                            div().text_color(cx.theme().muted_foreground).child(assignee.clone()),
                        )
                        .child(div().text_color(cx.theme().muted_foreground).child("·"))
                        .child(crate::identity::actor_kind_mark(
                            "task-kind",
                            task.actors.assignee.as_ref().and_then(|a| a.kind),
                            task.assignee_kind_verified(),
                            cx,
                        ))
                        .child(
                            div()
                                .id("row-state")
                                .test_support()
                                .flex()
                                .items_center()
                                .flex_none()
                                .h(design_px(20.0))
                                .px(design_px(7.0))
                                .rounded_full()
                                .bg(pill_bg)
                                .text_color(pill_ink)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .child(i18n::task_state(task.state)),
                        )
                        .test_support(),
                ),
        )
        .when(!matches!(task.state, TaskState::Proposed | TaskState::Cancelled), |row| {
            row.child(
                div().text_size(text_caption()).text_color(cx.theme().muted_foreground).child(
                    tr_args(
                        "moment.task.count",
                        &[
                            ("done", &task.finished_steps().to_string()),
                            ("total", &task.steps.len().to_string()),
                        ],
                    ),
                ),
            )
        })
}

/// A task state's status pill: fill and ink (done: success, needs me:
/// warning, failed: danger, otherwise neutral).
fn state_tone(state: TaskState, cx: &App) -> (Hsla, Hsla) {
    let p = ramflux_desktop_navigation::palette(cx);
    match state {
        TaskState::Done => (p.success_bg, p.success),
        TaskState::NeedsMe | TaskState::Proposed => (p.warning_bg, p.warning),
        TaskState::Failed => (p.danger_bg, p.danger),
        _ => (p.surface, p.secondary),
    }
}

/// A status color made readable as text on the card's background.
fn card_text(color: Hsla, cx: &App) -> Hsla {
    crate::tone::on(color, cx.theme().group_box)
}

/// The color of a task state, on the card and in its row header.
pub(super) fn state_color(state: TaskState, cx: &App) -> Hsla {
    match state {
        TaskState::Proposed | TaskState::NeedsMe => cx.theme().warning,
        TaskState::Done => cx.theme().success,
        TaskState::Failed => cx.theme().danger,
        TaskState::Running | TaskState::Cancelled => cx.theme().muted_foreground,
    }
}

/// Start / Decline for a proposal, Cancel for a running task (both only
/// for the requester), and the steps disclosure.
fn footer(
    task: &Task,
    mine: bool,
    requester: &SharedString,
    expanded: bool,
    sink: &EventSink,
    cx: &App,
) -> AnyElement {
    let proposal = task.state == TaskState::Proposed;
    let disclosure = sink.scoped(Scope::Block(BlockId::new("steps")));
    let cancel = sink.scoped(Scope::Block(BlockId::new("cancel")));
    let start = sink.scoped(Scope::Block(BlockId::new("start")));
    h_flex()
        .id("task-footer")
        .gap(space(2.))
        .when(proposal && mine, |row| {
            row.child(
                Button::new("task-start")
                    .design_primary(cx)
                    .small()
                    .design_label(tr("moment.task.start"))
                    .on_click(move |_, window, cx| {
                        start.emit(UiEventKind::ProposalAccepted, window, cx)
                    }),
            )
        })
        .when(!proposal, |row| {
            row.child(
                Button::new("task-steps")
                    .ghost()
                    .xsmall()
                    .text_color(ramflux_desktop_navigation::palette(cx).secondary)
                    .icon(if expanded { IconName::ChevronDown } else { forward_icon() })
                    .label(tr(if expanded {
                        "moment.task.hide_steps"
                    } else {
                        "moment.task.show_steps"
                    }))
                    .on_click(move |_, window, cx| {
                        disclosure.emit(
                            UiEventKind::ExpandToggled { expanded: !expanded },
                            window,
                            cx,
                        );
                    }),
            )
        })
        .when(mine && !task.state.is_terminal(), |row| {
            let label = if proposal { "moment.task.decline" } else { "moment.task.cancel" };
            let button =
                Button::new("task-cancel").label(tr(label)).on_click(move |_, window, cx| {
                    cancel.emit(UiEventKind::CancelPressed, window, cx);
                });
            row.child(if proposal {
                button.design_secondary(cx).small()
            } else {
                button.ghost().xsmall()
            })
        })
        .when(!mine && proposal, |row| {
            row.child(
                div()
                    .text_size(text_caption())
                    .text_color(cx.theme().muted_foreground)
                    .child(tr("moment.task.not_yours")),
            )
        })
        .when(!mine && !proposal && !task.state.is_terminal(), |row| {
            row.child(
                div()
                    .id("task-asked-by")
                    .text_size(text_caption())
                    .text_color(cx.theme().muted_foreground)
                    .child(tr_args("moment.task.asked_by", &[("name", requester)]))
                    .test_support(),
            )
            .children(task.actors.requester.as_ref().map(|actor| {
                crate::identity::actor_kind_mark(
                    "task-requester-kind",
                    actor.kind,
                    actor.kind_verified,
                    cx,
                )
            }))
        })
        .into_any_element()
}

/// Who asked for the task, by name (empty for this account).
fn requester(task: &Task, refs: &RowRefs) -> SharedString {
    match &task.requester {
        Actor::Agent(id) | Actor::Member(id) => refs.name(id),
        Actor::Human => SharedString::default(),
    }
}

/// Whether the hairline progress bar should be shown for `state`.
/// Completed, proposed, and cancelled tasks omit the bar cleanly.
fn show_progress_bar(state: TaskState) -> bool {
    matches!(state, TaskState::Running | TaskState::NeedsMe | TaskState::Failed)
}

/// Whether `text` merely echoes the task's own status badge (for example
/// `"done"` on a `Done` task) rather than adding a meaningful result summary.
fn is_redundant_status_result(state: TaskState, text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    let localized = i18n::task_state(state);
    if trimmed.eq_ignore_ascii_case(localized.as_ref()) {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    match state {
        TaskState::Done => matches!(lower.as_str(), "done" | "completed" | "ok" | "success"),
        TaskState::Failed => matches!(lower.as_str(), "failed" | "error"),
        TaskState::Cancelled => matches!(lower.as_str(), "cancelled" | "canceled"),
        _ => false,
    }
}

fn result(
    task: &Task,
    surface: Option<MomentId>,
    sink: &EventSink,
    cx: &App,
) -> Option<AnyElement> {
    let text = task.result.clone()?;
    if surface.is_none() && is_redundant_status_result(task.state, &text) {
        return None;
    }
    let (icon, color) = match task.state {
        TaskState::Done => (IconName::CircleCheck, cx.theme().success),
        TaskState::Cancelled => (IconName::Dash, cx.theme().muted_foreground),
        _ => (IconName::CircleX, cx.theme().danger),
    };
    let show = surface.map(|target| {
        let sink = sink.scoped(Scope::Block(BlockId::new("result")));
        Button::new("task-show-result")
            .ghost()
            .xsmall()
            .label(tr("moment.task.show_result"))
            .on_click(move |_, window, cx| {
                sink.emit(
                    UiEventKind::FocusMomentRequested { moment_id: target.clone() },
                    window,
                    cx,
                );
            })
    });
    Some(
        h_flex()
            .id("task-result")
            .gap(space(2.))
            .text_size(text_secondary())
            .child(Icon::new(icon).small().text_color(color))
            .child(div().flex_1().min_w_0().child(text))
            .children(show)
            .test_support()
            .into_any_element(),
    )
}

fn step_row(
    ix: usize,
    step: &TaskStep,
    assignee: &SharedString,
    refs: &RowRefs,
    sink: &EventSink,
    cx: &App,
) -> AnyElement {
    let (icon, color) = match step.state {
        StepState::Done => (IconName::CircleCheck, cx.theme().success),
        StepState::Running => (IconName::LoaderCircle, cx.theme().foreground),
        StepState::NeedsMe => (IconName::TriangleAlert, cx.theme().warning),
        StepState::Failed => (IconName::CircleX, cx.theme().danger),
        StepState::Pending | StepState::Skipped => (IconName::Dash, cx.theme().muted_foreground),
    };
    let asking = (step.state == StepState::NeedsMe).then_some(step.needs_me.as_ref()).flatten();
    let mine = refs.task.as_ref().is_some_and(|t| t.requester == Actor::Human);
    let place = asking.map(|needs_me| match needs_me {
        NeedsMe::Approval { .. } if !mine => {
            let name = refs.task.as_ref().map(|t| requester(t, refs)).unwrap_or_default();
            not_mine(&name, cx)
        }
        NeedsMe::Approval { grant_id } => match refs.grants.get(grant_id) {
            Some(grant) => decision(ix, grant, sink, cx),
            None => missing_place(cx),
        },
        NeedsMe::Choice { .. } | NeedsMe::Input { .. } => {
            pointer(ix, needs_me, assignee, refs.decision_surface.clone(), sink, cx)
        }
    });
    v_flex()
        .id(domain_id("step", &step.id))
        .min_w_0()
        .overflow_hidden()
        .gap(space(1.))
        .child(
            h_flex()
                .min_w_0()
                .overflow_hidden()
                .gap(space(2.))
                .text_size(text_secondary())
                .child(Icon::new(icon).xsmall().text_color(color))
                .child(div().flex_1().min_w_0().overflow_hidden().child(step.label.clone()))
                .child(
                    div()
                        .flex_none()
                        .text_size(text_caption())
                        .text_color(card_text(color, cx))
                        .child(i18n::step_state(step.state)),
                ),
        )
        .children(place)
        .test_support()
        .into_any_element()
}

/// A step of someone else's task: its requester decides.
fn not_mine(requester: &SharedString, cx: &App) -> AnyElement {
    div()
        .id("step-not-mine")
        .margin_start(gpui_kit::rems(1.25))
        .text_size(text_caption())
        .text_color(cx.theme().muted_foreground)
        .child(tr_args("moment.task.decided_by", &[("name", requester)]))
        .test_support()
        .into_any_element()
}

fn missing_place(cx: &App) -> AnyElement {
    div()
        .margin_start(gpui_kit::rems(1.25))
        .text_size(text_caption())
        .text_color(cx.theme().muted_foreground)
        .child(tr("moment.task.place_missing"))
        .into_any_element()
}

/// A choice or an input is answered in the agent's surface: the step says
/// so and brings that surface into view (it never repeats the controls).
fn pointer(
    ix: usize,
    needs_me: &NeedsMe,
    assignee: &SharedString,
    surface: Option<MomentId>,
    sink: &EventSink,
    cx: &App,
) -> AnyElement {
    let key = match needs_me {
        NeedsMe::Choice { .. } => "moment.task.choose_in_view",
        _ => "moment.task.answer_in_view",
    };
    let sink = sink.scoped(Scope::Block(step_block_id(ix)));
    h_flex()
        .id("step-pointer")
        .margin_start(gpui_kit::rems(1.25))
        .gap(space(2.))
        .text_size(text_caption())
        .text_color(card_text(cx.theme().warning, cx))
        .child(div().flex_1().min_w_0().child(tr_args(key, &[("name", assignee)])))
        .when_some(surface, |row, target| {
            row.child(
                Button::new("step-show-view")
                    .ghost()
                    .xsmall()
                    .label(tr("moment.task.show_view"))
                    .on_click(move |_, window, cx| {
                        sink.emit(
                            UiEventKind::FocusMomentRequested { moment_id: target.clone() },
                            window,
                            cx,
                        );
                    }),
            )
        })
        .test_support()
        .into_any_element()
}

fn decision(ix: usize, grant: &Grant, sink: &EventSink, cx: &App) -> AnyElement {
    let step_sink = sink.scoped(Scope::Block(step_block_id(ix)));
    let deny_sink = step_sink.clone();
    let open = grant.state == GrantState::Pending && grant.failure.is_none();
    v_flex()
        .id("step-decision")
        .min_w_0()
        .overflow_hidden()
        .margin_start(gpui_kit::rems(1.25))
        .gap(space(2.))
        .p(space(2.))
        .border_1()
        .border_color(cx.theme().warning)
        .rounded(cx.theme().radius)
        // No risk badge (D-7): the step above says what it does; the scope
        // stays as the grant's evidence.
        .child(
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
        .child(match grant.failure {
            Some(failure) => super::grant_failure::render(failure, cx),
            // Deny first, the granting action rightmost (D-7).
            None if open => h_flex()
                .min_w_0()
                .flex_wrap()
                .gap(space(2.))
                .child(
                    Button::new("step-deny")
                        .design_secondary(cx)
                        .small()
                        .design_label(tr("moment.intervention.deny"))
                        .on_click(move |_, window, cx| {
                            deny_sink.emit(UiEventKind::DenyPressed, window, cx)
                        }),
                )
                .child(
                    Button::new("step-approve")
                        .design_primary(cx)
                        .small()
                        .design_label(tr(if grant.risk.requires_confirmation() {
                            "moment.intervention.approve_ask"
                        } else {
                            "moment.intervention.approve"
                        }))
                        .on_click(move |_, window, cx| {
                            step_sink.emit(UiEventKind::ApprovePressed, window, cx)
                        }),
                )
                .into_any_element(),
            None => div()
                .text_size(text_caption())
                .text_color(cx.theme().muted_foreground)
                .child(i18n::grant_state(grant.state))
                .into_any_element(),
        })
        .test_support()
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_bar_omits_completed_proposed_and_cancelled_tasks() {
        assert!(!show_progress_bar(TaskState::Done));
        assert!(!show_progress_bar(TaskState::Proposed));
        assert!(!show_progress_bar(TaskState::Cancelled));
        // Negative controls: active/attention/failed tasks retain the hairline bar.
        assert!(show_progress_bar(TaskState::Running));
        assert!(show_progress_bar(TaskState::NeedsMe));
        assert!(show_progress_bar(TaskState::Failed));
    }

    #[test]
    fn redundant_status_result_is_suppressed_while_meaningful_results_remain() {
        assert!(is_redundant_status_result(TaskState::Done, "done"));
        assert!(is_redundant_status_result(TaskState::Done, "Done"));
        assert!(is_redundant_status_result(TaskState::Done, " completed "));
        assert!(is_redundant_status_result(TaskState::Done, ""));
        assert!(is_redundant_status_result(TaskState::Failed, "Failed"));
        assert!(is_redundant_status_result(TaskState::Cancelled, "cancelled"));
        // Negative controls: real summaries are preserved.
        assert!(!is_redundant_status_result(TaskState::Done, "Booked flight for 10:00"));
        assert!(!is_redundant_status_result(TaskState::Failed, "Timed out waiting for node"));
        assert!(!is_redundant_status_result(TaskState::Running, "done"));
    }
}
