// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! The PRX runtime panel (derived #32): its state on this computer, and the
//! install, status, restart, stop and uninstall actions. The provider key
//! is typed into a masked field (shown as dots, kept out of the clipboard;
//! the eye toggle only reveals it on request), taken once into a [`SecretInput`] for the
//! install, and cleared from the field at once. It is never shown again,
//! never logged and never kept by this panel.

use std::time::Duration;

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::v_flex;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Entity, Role, SharedString, Window, div};
use ramflux_desktop_core::{
    AgentHostState, AgentRefusal, AgentRuntimeAction, AgentUnavailable, IntentKind, SecretInput,
    Store,
};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary};
use ramflux_desktop_sdk::translate::agents::{RESTART_HINT_KEYS, refusal_key};

use super::AgentsPanel;
use super::rows::unavailable_line;
use crate::i18n::{tr, tr_args};
use crate::root::{CONFIRMATION_REQUIRED, SUBMITTED};
use crate::style::{ButtonKind, DesignButton as _};

/// How long a restart the panel submitted may go unanswered. Past it the
/// panel leaves "starting", reads the status once and shows the runtime as
/// unreachable unless that read finds it healthy.
pub const RESTART_WAIT: Duration = Duration::from_secs(30);

/// The install form's fields.
pub struct Inputs {
    pub provider: Entity<InputState>,
    pub model: Entity<InputState>,
    pub key: Entity<InputState>,
}

impl Inputs {
    /// The fields, empty.
    pub fn new(window: &mut Window, cx: &mut Context<AgentsPanel>) -> Self {
        Self {
            provider: crate::i18n::localized_input(
                "agent_wizard.provider_placeholder",
                window,
                cx,
                |i| i,
            ),
            model: crate::i18n::localized_input(
                "agent_wizard.model_placeholder",
                window,
                cx,
                |i| i,
            ),
            // Masked: the text is dots, and a masked field stays out of the clipboard.
            key: crate::i18n::localized_input("agents.runtime.key_placeholder", window, cx, |i| {
                i.masked(true)
            }),
        }
    }
}

/// One line of the runtime's state, for the panel and the wizard.
pub fn status_line(store: &Store) -> SharedString {
    let Some(host) = store.agent_host() else { return tr("agents.runtime.checking") };
    match host.state {
        AgentHostState::Unknown => tr("agents.runtime.checking"),
        AgentHostState::Absent => tr("agents.runtime.absent"),
        AgentHostState::Installing => tr("agents.runtime.installing"),
        AgentHostState::Stopped => tr("agents.runtime.stopped"),
        AgentHostState::Stale => tr("agents.runtime.stale"),
        AgentHostState::Starting => tr("agents.runtime.starting"),
        AgentHostState::Unreachable => tr("agents.runtime.unreachable"),
        AgentHostState::Running => match host.prx_version.as_deref() {
            Some(version) => tr_args("agents.runtime.running", &[("version", version)]),
            None => tr("agents.runtime.running_unknown_version"),
        },
    }
}

/// Whether the runtime is installed on this computer in the state shown.
fn is_installed(state: Option<AgentHostState>) -> bool {
    matches!(
        state,
        Some(
            AgentHostState::Running
                | AgentHostState::Stopped
                | AgentHostState::Stale
                | AgentHostState::Starting
                | AgentHostState::Unreachable
        )
    )
}

/// The status of the runtime. An unreachable runtime is one warning that
/// says the failure once (the refusal's own words when there is one); any
/// other state is its line, with the refusal under it when one is present.
fn runtime_status(
    state: Option<AgentHostState>,
    line: SharedString,
    refusal: Option<AgentRefusal>,
) -> AnyElement {
    if state == Some(AgentHostState::Unreachable) {
        let text = refusal.as_ref().map_or_else(|| line.clone(), |r| tr(refusal_key(r)));
        return div()
            .id("agent-runtime-unreachable")
            .role(Role::Status)
            .aria_label(text.clone())
            .test_support()
            .child(Alert::warning("agent-runtime-unreachable-alert", text).small())
            .into_any_element();
    }
    let busy = matches!(state, Some(AgentHostState::Installing | AgentHostState::Starting));
    v_flex()
        .gap(space(2.))
        .child(
            h_flex()
                .gap(space(2.))
                .items_center()
                .text_size(text_secondary())
                .id("agent-runtime-status")
                .role(Role::Status)
                .aria_label(line.clone())
                .test_support()
                .children(busy.then(|| Spinner::new().small()))
                .child(line),
        )
        .children(refusal.map(|refusal| {
            let text = tr(refusal_key(&refusal));
            div()
                .id("agent-runtime-refusal")
                .role(Role::Alert)
                .aria_label(text.clone())
                .test_support()
                .child(Alert::error("agent-runtime-refusal-alert", text).small())
        }))
        .into_any_element()
}

impl AgentsPanel {
    /// The state the panel shows for the runtime: what the owner has just
    /// asked for (an install or a restart under way) over the stored status,
    /// and a restart nobody answered as unreachable. The refusal shown is the
    /// stored one, except while a new action is under way (it is stale then).
    pub(super) fn host_view(&self, cx: &App) -> (Option<AgentHostState>, Option<AgentRefusal>) {
        let stored =
            self.store.read(cx).store().agent_host().map(|host| (host.state, host.refusal.clone()));
        if self.installing() {
            return (Some(AgentHostState::Installing), None);
        }
        if self.starting() {
            return (Some(AgentHostState::Starting), None);
        }
        let (state, refusal) = match stored {
            Some((state, refusal)) => (Some(state), refusal),
            None => (None, None),
        };
        if self.stalled.is_some() {
            return (Some(AgentHostState::Unreachable), refusal);
        }
        (state, refusal)
    }

    /// A restart the panel submitted got no answer within [`RESTART_WAIT`]:
    /// the wait ends, the status is read once, and the runtime shows as
    /// unreachable until that read answers healthy. The restart's own answer
    /// still adopts the runtime when it comes (see `late_restart`).
    fn restart_timed_out(&mut self, nonce: u64, window: &mut Window, cx: &mut Context<Self>) {
        if !self.host_action.is_some_and(|action| action.starting() && action.nonce() == nonce) {
            return;
        }
        if let Some(wait) = self.restart_wait.take() {
            wait.detach();
        }
        self.runtime_action(AgentRuntimeAction::Status, window, cx);
        self.stalled = Some(self.host_nonce);
        cx.notify();
    }

    /// Starts the wait of the restart just submitted.
    fn start_restart_wait(&mut self, nonce: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.restart_wait = Some(cx.spawn_in(window, async move |panel, cx| {
            cx.background_executor().timer(RESTART_WAIT).await;
            let _ =
                panel.update_in(cx, |panel, window, cx| panel.restart_timed_out(nonce, window, cx));
        }));
    }

    /// The runtime panel: its state, the install form when it is absent,
    /// and the actions the state allows.
    pub(super) fn render_runtime(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let (host_state, refusal) = self.host_view(cx);
        let line = match host_state {
            Some(AgentHostState::Installing) => tr("agents.runtime.installing"),
            Some(AgentHostState::Starting) => tr("agents.runtime.starting"),
            Some(AgentHostState::Unreachable) => tr("agents.runtime.unreachable"),
            _ => status_line(self.store.read(cx).store()),
        };
        // The hint carries its own Restart button only where the action row
        // has none: an installed runtime already offers it there.
        let installed = is_installed(host_state);
        let restart_hint = !installed
            && self.last_failure(cx).is_some_and(|key| RESTART_HINT_KEYS.contains(&key.as_str()));
        let can_install = !self.runtime_inputs.provider.read(cx).value().trim().is_empty()
            && !self.runtime_inputs.model.read(cx).value().trim().is_empty()
            && !self.runtime_inputs.key.read(cx).value().trim().is_empty();
        v_flex()
            .id("agent-runtime")
            .test_support()
            .role(Role::Group)
            .aria_label(tr("agents.runtime.title"))
            .gap(space(2.))
            .child(runtime_status(host_state, line, refusal))
            .children(restart_hint.then(|| {
                v_flex()
                    .gap(space(1.))
                    .child(
                        div()
                            .id("agent-runtime-restart-hint")
                            .text_size(text_caption())
                            .text_color(cx.theme().muted_foreground)
                            .whitespace_normal()
                            .child(tr("agents.runtime.restart_hint")),
                    )
                    .child(self.runtime_button(
                        ("agent-runtime-restart-now", "agents.runtime.restart"),
                        AgentRuntimeAction::Restart,
                        true,
                        ButtonKind::Secondary,
                        cx,
                    ))
            }))
            .children((host_state == Some(AgentHostState::Absent)).then(|| {
                v_flex()
                    .gap(space(2.))
                    .child(
                        div()
                            .text_size(text_caption())
                            .text_color(cx.theme().muted_foreground)
                            .whitespace_normal()
                            .child(tr("agents.runtime.install_help")),
                    )
                    .child(
                        Input::new(&self.runtime_inputs.provider)
                            .id("agent-runtime-provider")
                            .aria_label(tr("agent_wizard.provider")),
                    )
                    .child(
                        Input::new(&self.runtime_inputs.model)
                            .id("agent-runtime-model")
                            .aria_label(tr("agent_wizard.model")),
                    )
                    .child(crate::secret_field::no_copy(
                        Input::new(&self.runtime_inputs.key)
                            .id("agent-runtime-key")
                            .aria_label(tr("agents.runtime.key"))
                            .mask_toggle(),
                    ))
                    .child(
                        Button::new("agent-runtime-install")
                            .small()
                            .design_primary(cx)
                            .design_label(tr("agents.runtime.install"))
                            .design_disabled(!can_install, cx)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.install_runtime(window, cx)),
                            ),
                    )
            }))
            .child(self.runtime_actions(host_state, cx))
            .child(unavailable_line("agent-runtime-update", AgentUnavailable::RuntimeUpdate, cx))
            .into_any_element()
    }

    /// The actions the runtime state allows: status, restart, stop and
    /// uninstall. Restart is always there once a runtime is installed.
    fn runtime_actions(
        &mut self,
        state: Option<AgentHostState>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let installed = is_installed(state);
        // Stop needs a runtime that answers; an unreachable one is restarted.
        let running = state == Some(AgentHostState::Running);
        let installing = state == Some(AgentHostState::Installing);
        // A restart under way offers only the status read: it is the way out
        // of a wait that does not end.
        let starting = state == Some(AgentHostState::Starting);
        let others = !installing && !starting;
        h_flex()
            .gap(space(2.))
            .flex_wrap()
            .child(self.runtime_button(
                ("agent-runtime-status-check", "agents.runtime.check"),
                AgentRuntimeAction::Status,
                !installing,
                ButtonKind::Secondary,
                cx,
            ))
            .children((installed && others).then(|| {
                self.runtime_button(
                    ("agent-runtime-restart", "agents.runtime.restart"),
                    AgentRuntimeAction::Restart,
                    true,
                    ButtonKind::Secondary,
                    cx,
                )
            }))
            .children((running && others).then(|| {
                self.runtime_button(
                    ("agent-runtime-stop", "agents.runtime.stop"),
                    AgentRuntimeAction::Stop,
                    true,
                    ButtonKind::Secondary,
                    cx,
                )
            }))
            .children((installed && others).then(|| {
                self.runtime_button(
                    ("agent-runtime-uninstall", "agents.runtime.uninstall"),
                    AgentRuntimeAction::Uninstall,
                    true,
                    ButtonKind::DangerQuiet,
                    cx,
                )
            }))
            .into_any_element()
    }

    fn runtime_button(
        &mut self,
        (id, key): (&'static str, &'static str),
        action: AgentRuntimeAction,
        enabled: bool,
        kind: ButtonKind,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        Button::new(id)
            .small()
            .design(kind, cx)
            .design_label(tr(key))
            .design_disabled(!enabled, cx)
            .on_click(
                cx.listener(move |this, _, window, cx| this.runtime_action(action, window, cx)),
            )
            .into_any_element()
    }

    /// Install: the key is taken from its field once and cleared there.
    fn install_runtime(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let provider = self.runtime_inputs.provider.read(cx).value().trim().to_owned();
        let model = self.runtime_inputs.model.read(cx).value().trim().to_owned();
        let key = SecretInput::new(self.runtime_inputs.key.read(cx).value().trim().to_owned());
        self.runtime_inputs.key.update(cx, |input, cx| input.set_value("", window, cx));
        let nonce = self.next_host_nonce();
        // A new install supersedes a restart still owed an answer.
        self.late_restart = None;
        let kind = IntentKind::AgentRuntime {
            action: AgentRuntimeAction::Install,
            provider,
            model,
            key: Some(key),
            nonce,
            confirmed_path: None,
        };
        self.arm_host_action(nonce, true, false);
        self.submit_host(kind, window, cx);
    }

    /// A runtime action without a key (status, restart, stop, uninstall).
    fn runtime_action(
        &mut self,
        action: AgentRuntimeAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let nonce = self.next_host_nonce();
        let kind = IntentKind::AgentRuntime {
            action,
            provider: String::new(),
            model: String::new(),
            key: None,
            nonce,
            confirmed_path: None,
        };
        let restart = action == AgentRuntimeAction::Restart;
        if restart {
            // A new restart supersedes one still owed an answer.
            self.late_restart = None;
        } else if let Some(running) = self.host_action.filter(|action| action.starting()) {
            // A status read sent while a restart runs stops following the
            // restart, but its answer still adopts the runtime.
            self.late_restart = Some(running.nonce());
        }
        self.stalled = None;
        self.restart_wait = None;
        self.arm_host_action(nonce, false, restart);
        self.submit_host(kind, window, cx);
        if self.starting() {
            self.start_restart_wait(nonce, window, cx);
        }
    }

    /// Submits a runtime action through the root. One held for the owner's
    /// confirmation waits for it; one that was not submitted (refused, no
    /// account) is not followed: no answer will come for it.
    fn submit_host(&mut self, kind: IntentKind, window: &mut Window, cx: &mut Context<Self>) {
        let result = self.root.update(cx, |root, cx| root.submit_secret(kind, window, cx));
        if result == CONFIRMATION_REQUIRED {
            if let Some(action) = self.host_action.as_mut() {
                action.await_confirmation();
            }
        } else if !result.starts_with(SUBMITTED) {
            self.host_action = None;
        }
        cx.notify();
    }
}
