// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The terminal status strip in the window title bar: the account switcher
//! (with background accounts' attention), device, node, projection and
//! source state, plus the palette and "needs me" commands.
//!
//! The strip re-renders only when accounts, nodes, the source status or
//! attention change.

use std::collections::BTreeMap;

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, IconName, Sizable as _, tooltip::Tooltip};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Context, Entity, Hsla, IntoElement, Render, SharedString, Subscription, Window, div,
};
use ramflux_desktop_core::{
    ContextId, EffectFailure, GrantState, LockState, NodeHealth, SchemaGate, SourceStatus, Store,
    TransferState,
};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::space;

use crate::app::{StoreEvent, StoreHandle};
use crate::i18n::{self, tr, tr_args};

/// Tracks dismissed and auto-cleared failure thresholds without hiding
/// unrelated global account/network errors when switching conversations.
#[derive(Debug, Default, Clone)]
struct FailureFilter {
    /// All failures with 1-based sequence `<= dismissed_all` are hidden
    /// (explicitly dismissed by the user).
    dismissed_all: u64,
    /// Context-scoped failures (`context_id.is_some()`) with sequence
    /// `<= dismissed_context` are hidden (cleared when switching conversations).
    dismissed_context: u64,
    /// Per action family (`message`, `grant`, `task`, `object`, `group`, ...),
    /// failures with sequence `<= seq` are hidden after a subsequent success
    /// of the same family.
    dismissed_families: BTreeMap<&'static str, u64>,
}

impl FailureFilter {
    fn reset(&mut self) {
        self.dismissed_all = 0;
        self.dismissed_context = 0;
        self.dismissed_families.clear();
    }

    fn dismiss_all(&mut self, total: u64) {
        self.dismissed_all = self.dismissed_all.max(total);
    }

    fn dismiss_context(&mut self, total: u64) {
        self.dismissed_context = self.dismissed_context.max(total);
    }

    fn dismiss_family(&mut self, family: &'static str, total: u64) {
        if family == "other" {
            return;
        }
        let entry = self.dismissed_families.entry(family).or_insert(0);
        *entry = (*entry).max(total);
    }

    fn visible<'a>(
        &self,
        store: &'a Store,
        active_context: Option<&ContextId>,
    ) -> Option<&'a EffectFailure> {
        store.failures_with_seq().rev().find_map(|(seq, f)| {
            if seq <= self.dismissed_all {
                return None;
            }
            // Agent wizard creation and background catalog failures are rendered inline
            // inside Settings -> Agents and must not leak onto the main workspace strip.
            if matches!(
                f.method.as_str(),
                ramflux_desktop_core::methods::AGENT_CREATE
                    | ramflux_desktop_core::methods::AGENT_CATALOG
            ) {
                return None;
            }
            let family = i18n::action_family(&f.method);
            if self.dismissed_families.get(family).is_some_and(|&cleared| seq <= cleared) {
                return None;
            }
            if let Some(ctx) = &f.context_id {
                if seq <= self.dismissed_context {
                    return None;
                }
                if active_context.map(ContextId::as_str) != Some(ctx.as_str()) {
                    return None;
                }
            }
            Some(f)
        })
    }
}

/// The status strip view.
pub struct StatusStrip {
    store: Entity<StoreHandle>,
    show_commands: bool,
    filter: FailureFilter,
    last_context: Option<ContextId>,
    _subscription: Subscription,
}

impl StatusStrip {
    /// A strip reading `store`.
    pub fn new(store: Entity<StoreHandle>, cx: &mut Context<Self>) -> Self {
        let last_context = store.read(cx).focused_context().cloned();
        let subscription =
            cx.subscribe(&store, |this, handle, event: &StoreEvent, cx| match event {
                StoreEvent::FocusChanged(next) => {
                    if &this.last_context != next {
                        if this.last_context.is_some() {
                            let total = handle.read(cx).store().failures_total();
                            this.filter.dismiss_context(total);
                        }
                        this.last_context.clone_from(next);
                        cx.notify();
                    }
                }
                StoreEvent::Changed(changes) => {
                    if changes.is_reset() {
                        this.filter.reset();
                        this.last_context = handle.read(cx).focused_context().cloned();
                        cx.notify();
                        return;
                    }
                    let store = handle.read(cx).store();
                    let total = store.failures_total();
                    let mut cleared_any = false;
                    // Auto-clear failures for any action family whose subsequent
                    // effect succeeded (not only `send_message`).
                    for method in &changes.domain().succeeded_methods {
                        let family = i18n::action_family(method);
                        let before =
                            this.filter.dismissed_families.get(family).copied().unwrap_or(0);
                        this.filter.dismiss_family(family, total);
                        if this.filter.dismissed_families.get(family).copied().unwrap_or(0) > before
                        {
                            cleared_any = true;
                        }
                    }
                    // Direct message send completions settle via moment receipt.
                    if changes.moments().any(|id| {
                        store.moment(id).is_some_and(|m| {
                            matches!(
                                &m.kind,
                                ramflux_desktop_core::MomentKind::Message(msg)
                                    if matches!(
                                        msg.receipt,
                                        ramflux_desktop_core::Receipt::Sent
                                            | ramflux_desktop_core::Receipt::Delivered
                                            | ramflux_desktop_core::Receipt::Read
                                    )
                            )
                        })
                    }) {
                        this.filter.dismiss_family("message", total);
                        cleared_any = true;
                    }
                    // Grant resolutions clear prior grant failures.
                    if changes
                        .domain()
                        .grants
                        .iter()
                        .any(|id| store.grant(id).is_some_and(|g| g.state != GrantState::Pending))
                    {
                        this.filter.dismiss_family("grant", total);
                        cleared_any = true;
                    }
                    // Completed object transfers clear prior object failures.
                    if changes.domain().objects.iter().any(|id| {
                        store
                            .object(id)
                            .is_some_and(|o| matches!(o.transfer, TransferState::Complete))
                    }) {
                        this.filter.dismiss_family("object", total);
                        cleared_any = true;
                    }
                    // Confirmed MLS group read clears prior group failures.
                    if !changes.domain().mls_marked_read.is_empty() {
                        this.filter.dismiss_family("group", total);
                        cleared_any = true;
                    }
                    if cleared_any || changes.touches_status() || changes.is_clock_moved() {
                        cx.notify();
                    }
                }
                StoreEvent::BackgroundChanged(_) => cx.notify(),
                _ => {}
            });
        Self {
            store,
            show_commands: false,
            filter: FailureFilter::default(),
            last_context,
            _subscription: subscription,
        }
    }

    fn dismiss_failure(&mut self, cx: &mut Context<Self>) {
        let total = self.store.read(cx).store().failures_total();
        self.filter.dismiss_all(total);
        cx.notify();
    }

    /// Shows the workspace commands (needs me) only on the workspace page.
    pub fn set_show_commands(&mut self, show: bool, cx: &mut Context<Self>) {
        if self.show_commands != show {
            self.show_commands = show;
            cx.notify();
        }
    }
}

struct Field {
    id: &'static str,
    label: SharedString,
    value: SharedString,
    color: Option<Hsla>,
    /// Needs the user's attention (a problem), not just a fact.
    attention: bool,
}

fn fields(handle: &StoreHandle, filter: &FailureFilter, cx: &App) -> Vec<Field> {
    let store: &Store = handle.store();
    let theme = cx.theme();
    let account = store
        .accounts()
        .find(|a| a.lock_state == LockState::Unlocked)
        .or_else(|| store.accounts().next());
    let device: SharedString = account
        .and_then(|a| a.device_id.clone())
        .map_or_else(|| tr("status.none"), SharedString::from);
    let node = account
        .and_then(|a| a.node_id.as_ref())
        .and_then(|id| store.node(id))
        .or_else(|| store.nodes().next());
    let (node_value, node_color) = match node {
        Some(node) => {
            let color = match node.health {
                NodeHealth::Healthy => None,
                NodeHealth::Unknown => Some(theme.muted_foreground),
                NodeHealth::Degraded => Some(theme.warning),
                NodeHealth::Unreachable => Some(theme.danger),
            };
            (
                tr_args(
                    "status.node.value",
                    &[("node", node.id.as_str()), ("health", &i18n::node_health(node.health))],
                ),
                color,
            )
        }
        None => (tr("status.none"), None),
    };
    let node_attention =
        node.is_some_and(|n| matches!(n.health, NodeHealth::Degraded | NodeHealth::Unreachable));
    let source = handle.shown_source_status();
    let source_color = match source {
        SourceStatus::Connected => None,
        SourceStatus::Locked => Some(theme.warning),
        SourceStatus::Disconnected => Some(theme.danger),
    };
    let rejected = store.rejections().len();
    let projection = if rejected == 0 {
        tr_args("status.projection.value", &[("seq", &store.last_seq().to_string())])
    } else {
        tr_args(
            "status.projection.rejected",
            &[("seq", &store.last_seq().to_string()), ("count", &rejected.to_string())],
        )
    };
    let failure = filter.visible(store, handle.focused_context()).map(|f| Field {
        id: "status-failure",
        label: tr("backend.failure.label"),
        value: i18n::failure(f),
        color: Some(theme.danger),
        attention: true,
    });
    let mut fields = vec![
        Field {
            id: "status-device",
            label: tr("status.label.device"),
            value: device,
            color: None,
            attention: false,
        },
        Field {
            id: "status-node",
            label: tr("status.label.node"),
            value: node_value,
            color: node_color,
            attention: node_attention,
        },
        Field {
            id: "status-projection",
            label: tr("status.label.projection"),
            value: projection,
            color: (rejected > 0).then_some(theme.warning),
            attention: rejected > 0,
        },
        Field {
            id: "status-source",
            label: tr("status.label.source"),
            value: i18n::source_status(source),
            color: source_color,
            attention: source != SourceStatus::Connected,
        },
    ];
    fields.extend(schema_line(handle, cx));
    fields.extend(failure);
    fields
}

/// The account-status schema line: the generation the daemon reports, or
/// why the gate is closed.
fn schema_line(handle: &StoreHandle, cx: &App) -> Option<Field> {
    let (account, gate) = super::schema_gate::active(handle)?;
    let generation = handle.store().schema_generation(&account);
    if generation.is_none() && gate.is_open() {
        return None;
    }
    let value = match (generation, gate) {
        (Some(n), _) => tr_args("status.schema.generation", &[("generation", &n.to_string())]),
        (None, SchemaGate::Unresolved) => tr("status.schema.checking"),
        (None, SchemaGate::Failed | SchemaGate::ResetRequired) => tr("status.schema.unavailable"),
        (None, _) => tr("status.schema.unknown"),
    };
    Some(Field {
        id: "status-schema",
        label: tr("status.label.schema"),
        value,
        color: (!gate.is_open()).then(|| cx.theme().warning),
        attention: !gate.is_open(),
    })
}

impl Render for StatusStrip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Design B38 / 10: nothing while all is well; otherwise one quiet
        // strip at the top of the content area naming what needs attention
        // (networking, a node or the daemon not fine, a rejected projection,
        // the latest failure, other accounts' attention, decisions waiting).
        let handle = self.store.read(cx);
        let fields = fields(handle, &self.filter, cx);
        let account = handle
            .active_account()
            .and_then(|id| handle.store().account(id))
            .or_else(|| handle.store().accounts().find(|a| a.lock_state == LockState::Unlocked));
        let (network_title, network_detail) = if self.show_commands && account.is_none() {
            (tr("network_header.connecting"), None)
        } else {
            super::networking_header::header(
                account.filter(|_| self.show_commands),
                account.and_then(|a| a.networking_failure.as_ref()),
                account.and_then(|a| handle.session()?.networking_retry_remaining(&a.id)),
            )
        };
        let healthy_title = network_title == tr("app.name");
        let palette = ramflux_desktop_navigation::palette(cx);
        let muted = palette.secondary;
        let foreground = palette.text;
        let chips: Vec<_> = fields
            .into_iter()
            .filter(|f| f.attention)
            .map(|field| {
                // A failure appears while the user is elsewhere: a status region
                // lets a screen reader announce it without moving focus.
                let full = field.value.clone();
                let is_failure = field.id == "status-failure";
                h_flex()
                    .id(field.id)
                    .when(is_failure, |chip| chip.role(gpui_kit::Role::Status).flex_1())
                    .when(!is_failure, |chip| chip.flex_none())
                    .test_support()
                    .gap(space(1.))
                    .min_w_0()
                    .overflow_hidden()
                    .child(
                        div().flex_none().whitespace_nowrap().text_color(muted).child(field.label),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("{}-value", field.id)))
                            .aria_label(field.value.clone())
                            .test_support()
                            .min_w_0()
                            .when(is_failure, |value| value.flex_1())
                            .when(!is_failure, |value| value.max_w(gpui_kit::rems(24.)))
                            .truncate()
                            .text_color(field.color.unwrap_or(foreground))
                            .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
                            .child(field.value),
                    )
                    .when(is_failure, |chip| {
                        chip.child(
                            Button::new("status-failure-dismiss")
                                .flex_none()
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .accessibility_label(tr("common.close"))
                                .tooltip(tr("common.close"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.dismiss_failure(cx);
                                })),
                        )
                    })
                    .into_any_element()
            })
            .collect();
        // Design B38: only a connection or failure state is a banner; other
        // accounts' attention is in the identity popover, and interactive
        // approvals live in their conversations.
        let shown = !healthy_title || !chips.is_empty();
        // The connection state stays a status region even while it is fine,
        // so assistive technology can always read it.
        let title = div()
            .id("workspace-networking-title")
            .role(gpui_kit::Role::Status)
            .aria_label(network_title.clone())
            .test_support()
            .flex_none()
            .when(healthy_title, |title| title.size_0().overflow_hidden())
            .when(!healthy_title, |title| title.font_medium().child(network_title));
        h_flex()
            .id("status-strip")
            .test_support()
            .w_full()
            .min_w_0()
            .gap(space(3.))
            .overflow_hidden()
            .when(shown, |strip| {
                strip
                    .min_h(gpui_kit::rems(34.0 / 15.0))
                    .px(space(4.))
                    .bg(palette.surface)
                    .text_size(gpui_kit::rems(palette.size_secondary / 15.0))
                    .child(gpui_kit::component::Icon::new(IconName::Info).small().text_color(muted))
            })
            .child(title)
            .children(network_detail.map(|detail| {
                div()
                    .id("workspace-networking-detail")
                    .aria_label(detail.clone())
                    .test_support()
                    .min_w_0()
                    .truncate()
                    .text_color(muted)
                    .child(detail)
            }))
            .children(chips)
    }
}

#[cfg(test)]
mod tests {
    use ramflux_desktop_core::{
        ContextId, DomainEvent, EVENT_SCHEMA, EffectFailure, EventEnvelope, FailureCode, Store,
        Timestamp, methods,
    };

    use super::FailureFilter;

    fn apply_event(store: &mut Store, seq: u64, event: DomainEvent) {
        let env = EventEnvelope {
            schema: EVENT_SCHEMA.to_owned(),
            seq,
            at: Timestamp(seq as i64 * 1000),
            event,
        };
        store.apply(&env).expect("apply test event");
    }

    #[test]
    fn failure_filter_scopes_by_context_clears_on_switch_and_family_success_and_keeps_global() {
        let mut store = Store::new();
        let ctx_a = ContextId::new("c-a");
        let ctx_b = ContextId::new("c-b");
        let mut filter = FailureFilter::default();

        // Context A failure renders only when Context A is active.
        apply_event(
            &mut store,
            1,
            DomainEvent::EffectFailed(EffectFailure {
                method: methods::SEND_MESSAGE.to_owned(),
                code: FailureCode::Timeout,
                message: "backend.failure.timeout".to_owned(),
                context_id: Some("c-a".to_owned()),
            }),
        );
        assert!(filter.visible(&store, Some(&ctx_a)).is_some());
        assert!(
            filter.visible(&store, Some(&ctx_b)).is_none(),
            "context A error must not leak onto context B"
        );
        assert!(filter.visible(&store, None).is_none());

        // Switching conversations dismisses prior context errors even if returning to A.
        filter.dismiss_context(store.failures_total());
        assert!(
            filter.visible(&store, Some(&ctx_a)).is_none(),
            "context switch clears prior context error"
        );

        // Negative control: global account/network error (`context_id: None`) still renders
        // across conversation switches and context clears.
        apply_event(
            &mut store,
            2,
            DomainEvent::EffectFailed(EffectFailure {
                method: methods::ACCOUNT_LOCK.to_owned(),
                code: FailureCode::Daemon("NetworkUnreachable".to_owned()),
                message: "backend.failure.network".to_owned(),
                context_id: None,
            }),
        );
        filter.dismiss_context(store.failures_total());
        assert_eq!(
            filter.visible(&store, Some(&ctx_b)).map(|f| f.method.as_str()),
            Some(methods::ACCOUNT_LOCK),
            "global failure must stay visible across context switches"
        );

        // Subsequent same-family success clears prior failures in that family.
        apply_event(
            &mut store,
            3,
            DomainEvent::EffectFailed(EffectFailure {
                method: methods::GRANT_APPROVE.to_owned(),
                code: FailureCode::Daemon("approval_expired".to_owned()),
                message: "approval_expired".to_owned(),
                context_id: Some("c-a".to_owned()),
            }),
        );
        assert_eq!(
            filter.visible(&store, Some(&ctx_a)).map(|f| f.method.as_str()),
            Some(methods::GRANT_APPROVE)
        );
        filter.dismiss_family("grant", store.failures_total());
        assert_ne!(
            filter.visible(&store, Some(&ctx_a)).map(|f| f.method.as_str()),
            Some(methods::GRANT_APPROVE),
            "grant family success clears prior grant failure"
        );
        // Global account error from a different family remains visible until dismissed.
        assert_eq!(
            filter.visible(&store, Some(&ctx_a)).map(|f| f.method.as_str()),
            Some(methods::ACCOUNT_LOCK)
        );
    }
}
