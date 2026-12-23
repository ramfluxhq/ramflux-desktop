// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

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
    AgentHostState, AgentRefusal, AgentRuntimeAction, IntentKind, SecretInput, Store, Submitted,
};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary};
use ramflux_desktop_sdk::translate::agents::{RESTART_HINT_KEYS, refusal_key};

use super::AgentsPanel;
use crate::i18n::{tr, tr_args};
use crate::root::{CONFIRMATION_REQUIRED, SUBMITTED};
use crate::style::{ButtonKind, DesignButton as _};

/// How long a restart the panel submitted may go unanswered. Past it the
/// panel leaves "starting", reads the status once and shows the runtime as
/// unreachable unless that read finds it healthy.
pub const RESTART_WAIT: Duration = Duration::from_secs(30);

/// How long after it was sent the answer of a restart may still adopt the
/// runtime. Past it a late answer no longer restarts the owned daemon; the
/// owner restarts the runtime again.
pub const ADOPT_LIMIT: Duration = Duration::from_secs(300);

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
    let catalog_version =
        store.agent_catalog().map(|c| c.prx_version.as_str()).filter(|v| !v.is_empty());
    let running_from_catalog = || match catalog_version {
        Some(version) => tr_args("agents.runtime.running", &[("version", version)]),
        None => tr("agents.runtime.running_unknown_version"),
    };
    let Some(host) = store.agent_host() else {
        return if store.agent_catalog().is_some() {
            running_from_catalog()
        } else {
            tr("agents.runtime.checking")
        };
    };
    match host.state {
        AgentHostState::Unknown | AgentHostState::Absent if store.agent_catalog().is_some() => {
            running_from_catalog()
        }
        AgentHostState::Unknown => tr("agents.runtime.checking"),
        AgentHostState::Absent => tr("agents.runtime.absent"),
        AgentHostState::Installing => tr("agents.runtime.installing"),
        AgentHostState::Stopped => tr("agents.runtime.stopped"),
        AgentHostState::Stale => tr("agents.runtime.stale"),
        AgentHostState::Starting => tr("agents.runtime.starting"),
        AgentHostState::Unreachable => tr("agents.runtime.unreachable"),
        AgentHostState::Running => match host.prx_version.as_deref().or(catalog_version) {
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
    /// The state the panel shows for the runtime (the rule is
    /// [`ramflux_desktop_core::RuntimeActions::view`]): an install or a
    /// restart under way over the stored status, and a restart nobody
    /// answered as unreachable. When `rfd` already serves a live PRX catalog,
    /// a missing/untrusted local `prx` lookup or an absent managed runtime
    /// does not block agent creation or show a false error banner.
    pub(super) fn host_view(&self, cx: &App) -> (Option<AgentHostState>, Option<AgentRefusal>) {
        let store = self.store.read(cx).store();
        let (state, refusal) = self.runtime.view(store.agent_host());
        if store.agent_catalog().is_some()
            && matches!(state, None | Some(AgentHostState::Unknown | AgentHostState::Absent))
            && matches!(
                refusal,
                None | Some(AgentRefusal::PrxPathUnsafe | AgentRefusal::PrxMissing)
            )
        {
            return (Some(AgentHostState::Running), None);
        }
        // While the initial `agent.catalog` probe is still in flight, suppress
        // flashing "PRX is not installed" and the install form until the probe settles.
        if self.catalog_probe.is_some()
            && store.agent_catalog().is_none()
            && matches!(state, None | Some(AgentHostState::Unknown | AgentHostState::Absent))
            && matches!(
                refusal,
                None | Some(AgentRefusal::PrxPathUnsafe | AgentRefusal::PrxMissing)
            )
        {
            return (Some(AgentHostState::Unknown), None);
        }
        (state, refusal)
    }

    /// A restart the panel submitted got no answer within [`RESTART_WAIT`]:
    /// the panel stops following it, reads the status once, and shows the
    /// runtime as unreachable until that read answers healthy. The
    /// restart's own answer still adopts the runtime when it comes.
    fn restart_timed_out(&mut self, nonce: u64, window: &mut Window, cx: &mut Context<Self>) {
        if !self.runtime.timed_out(nonce) {
            return;
        }
        if let Some(read) = self.runtime_action(AgentRuntimeAction::Status, window, cx) {
            self.runtime.stall_on(read);
        }
        cx.notify();
    }

    /// Starts the deadlines of the restart just submitted: its wait, then
    /// its adoption limit. Replacing the previous restart's deadlines is
    /// safe: a newer restart has superseded that one's adoption.
    fn start_restart_deadline(&mut self, nonce: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.restart_deadline = Some(cx.spawn_in(window, async move |panel, cx| {
            cx.background_executor().timer(RESTART_WAIT).await;
            let timed_out =
                panel.update_in(cx, |panel, window, cx| panel.restart_timed_out(nonce, window, cx));
            if timed_out.is_err() {
                return;
            }
            cx.background_executor().timer(ADOPT_LIMIT.saturating_sub(RESTART_WAIT)).await;
            let _ = panel.update(cx, |panel, _| panel.runtime.expired(nonce));
        }));
    }

    /// Whether the detected PRX runtime is an external standalone `~/.openprx`
    /// installation that Ramflux adopts read-only and must never mutate.
    fn is_external_runtime(&self, cx: &App) -> bool {
        self.store
            .read(cx)
            .store()
            .agent_host()
            .and_then(|h| h.state_dir.as_deref())
            .is_some_and(ramflux_desktop_sdk::prx_host::is_external_state_dir)
    }

    /// The runtime panel: its state, the install form when it is absent,
    /// and the actions the state allows.
    pub(super) fn render_runtime(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let (host_state, refusal) = self.host_view(cx);
        let external = self.is_external_runtime(cx);
        let line = match host_state {
            Some(AgentHostState::Unknown) => tr("agents.runtime.checking"),
            Some(AgentHostState::Installing) => tr("agents.runtime.installing"),
            Some(AgentHostState::Starting) => tr("agents.runtime.starting"),
            Some(AgentHostState::Unreachable) => tr("agents.runtime.unreachable"),
            _ => status_line(self.store.read(cx).store()),
        };
        // The hint carries its own Restart button only where the action row
        // has none: an installed runtime already offers it there, and an
        // external `~/.openprx` runtime is read-only.
        let installed = is_installed(host_state);
        let restart_hint = !installed
            && !external
            && self.last_failure(cx).is_some_and(|key| RESTART_HINT_KEYS.contains(&key.as_str()));
        let can_install = !external
            && !self.runtime_inputs.provider.read(cx).value().trim().is_empty()
            && !self.runtime_inputs.model.read(cx).value().trim().is_empty()
            && !self.runtime_inputs.key.read(cx).value().trim().is_empty();
        let confirming = self.runtime_confirmation_pending(cx);
        v_flex()
            .id("agent-runtime")
            .test_support()
            .role(Role::Group)
            .aria_label(tr("agents.runtime.title"))
            .gap(space(2.))
            .child(runtime_status(host_state, line, refusal))
            .children(external.then(|| {
                div()
                    .id("agent-runtime-external-note")
                    .role(Role::Status)
                    .test_support()
                    .text_size(text_caption())
                    .text_color(cx.theme().muted_foreground)
                    .whitespace_normal()
                    .child(tr("agents.runtime.external_managed"))
            }))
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
            .children((host_state == Some(AgentHostState::Absent) && !external).then(|| {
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
                            .design_disabled(!can_install || confirming, cx)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.install_runtime(window, cx)),
                            ),
                    )
            }))
            .child(self.runtime_actions(host_state, cx))
            .into_any_element()
    }

    /// The actions the runtime state allows: status, restart, stop and
    /// uninstall. Restart is always there once a runtime is installed locally.
    fn runtime_actions(
        &mut self,
        state: Option<AgentHostState>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let host = self.store.read(cx).store().agent_host();
        let managed = is_installed(host.map(|h| h.state));
        let external = self.is_external_runtime(cx);
        let installed = is_installed(state) && managed;
        // Stop needs a runtime that answers; an unreachable one is restarted.
        let running = state == Some(AgentHostState::Running) && managed;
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
            .children((installed && others && !external).then(|| {
                self.runtime_button(
                    ("agent-runtime-restart", "agents.runtime.restart"),
                    AgentRuntimeAction::Restart,
                    true,
                    ButtonKind::Secondary,
                    cx,
                )
            }))
            .children((running && others && !external).then(|| {
                self.runtime_button(
                    ("agent-runtime-stop", "agents.runtime.stop"),
                    AgentRuntimeAction::Stop,
                    true,
                    ButtonKind::Secondary,
                    cx,
                )
            }))
            .children((installed && others && !external).then(|| {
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
        // A runtime action waiting for its confirmation disables the others.
        let enabled = enabled && !self.runtime_confirmation_pending(cx);
        Button::new(id)
            .small()
            .design(kind, cx)
            .design_label(tr(key))
            .design_disabled(!enabled, cx)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.runtime_action(action, window, cx);
            }))
            .into_any_element()
    }

    /// Install: the key is taken from its field once and cleared there.
    /// Nothing happens while a runtime action waits for its confirmation.
    fn install_runtime(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.store.read(cx);
        if (handle.is_live() && handle.active_account().is_none())
            || self.runtime_confirmation_pending(cx)
            || self.is_external_runtime(cx)
        {
            return;
        }
        let provider = self.runtime_inputs.provider.read(cx).value().trim().to_owned();
        let model = self.runtime_inputs.model.read(cx).value().trim().to_owned();
        let key = SecretInput::new(self.runtime_inputs.key.read(cx).value().trim().to_owned());
        self.runtime_inputs.key.update(cx, |input, cx| input.set_value("", window, cx));
        let nonce = self.next_host_nonce();
        let kind = IntentKind::AgentRuntime {
            action: AgentRuntimeAction::Install,
            provider,
            model,
            key: Some(key),
            nonce,
            confirmed_path: None,
        };
        self.submit_host(nonce, AgentRuntimeAction::Install, kind, window, cx);
    }

    /// A runtime action without a key (status, restart, stop, uninstall).
    /// Returns the number it was sent with, or `None` when a runtime action
    /// waits for its confirmation: then nothing is sent.
    fn runtime_action(
        &mut self,
        action: AgentRuntimeAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let handle = self.store.read(cx);
        if (handle.is_live() && handle.active_account().is_none())
            || self.runtime_confirmation_pending(cx)
            || (action != AgentRuntimeAction::Status && self.is_external_runtime(cx))
        {
            return None;
        }
        let nonce = self.next_host_nonce();
        let kind = IntentKind::AgentRuntime {
            action,
            provider: String::new(),
            model: String::new(),
            key: None,
            nonce,
            confirmed_path: None,
        };
        let submitted = self.submit_host(nonce, action, kind, window, cx);
        if action == AgentRuntimeAction::Restart && submitted == Submitted::Running {
            self.start_restart_deadline(nonce, window, cx);
        }
        Some(nonce)
    }

    /// Runs the runtime action handler directly, as a button press would,
    /// past the view's disabled state (tests of the handler's own guard).
    #[cfg(feature = "demo")]
    #[doc(hidden)]
    pub fn press_runtime_for_test(
        &mut self,
        action: AgentRuntimeAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        self.runtime_action(action, window, cx)
    }

    /// Runs the install handler directly, as the Install button would, past
    /// the view's disabled state (tests of the handler's own guard).
    #[cfg(feature = "demo")]
    #[doc(hidden)]
    pub fn install_runtime_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.install_runtime(window, cx);
    }

    /// Submits a runtime action through the root and records what that did:
    /// one held for the owner's confirmation waits for it; one that was not
    /// submitted (refused, no account) is not followed, as no answer will
    /// come for it.
    fn submit_host(
        &mut self,
        nonce: u64,
        action: AgentRuntimeAction,
        kind: IntentKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Submitted {
        let result = self.root.update(cx, |root, cx| root.submit_secret(kind, window, cx));
        let submitted = if result == CONFIRMATION_REQUIRED {
            Submitted::AwaitingConfirmation
        } else if result.starts_with(SUBMITTED) {
            Submitted::Running
        } else {
            Submitted::NotSubmitted
        };
        self.runtime.sent(nonce, action, submitted);
        cx.notify();
        submitted
    }
}
