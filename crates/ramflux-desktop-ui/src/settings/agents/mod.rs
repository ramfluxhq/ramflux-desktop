// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Settings · Agents (AGENT-IDENTITY-01): the PRX runtime on this computer,
//! the new-agent wizard (D33–D38), the agents this account owns (persona,
//! access, PRX jobs, removal) and the features the build shows as
//! unavailable, each with its typed reason.
//!
//! What is shown comes from the store (the agent records, the creation
//! requests, the runtime status, the jobs). This panel holds only what the
//! owner is typing and which form is open. The provider key is typed into a
//! masked field, handed once to the runtime install and never kept here.
//!
//! - `wizard`: the new-agent wizard and the creation states (D38).
//! - `runtime`: the PRX runtime panel (install, status, restart, stop,
//!   uninstall).
//! - `rows`: the list of agents and their forms.

mod aura;
mod config;
mod rows;
mod runtime;
pub use runtime::{ADOPT_LIMIT, RESTART_WAIT};
pub mod wizard;

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::setting::{SettingGroup, SettingItem, SettingPage};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Entity, Subscription, Task, Window, div};
use ramflux_desktop_core::{
    AgentAccess, AgentAccessMode, AgentPersona, AuraHostMode, Changes, Intent, IntentKind,
    RuntimeActions, Store, methods,
};

use crate::app::{StoreEvent, StoreHandle};
use crate::i18n::tr;
use crate::launch::DaemonLauncher;
use crate::root::{Decline, IntentRoot, RootEvent};

/// A part of the section, rendered by its setting item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Runtime,
    AuraRuntime,
    Create,
    List,
}

/// The persona inputs of the edit form (name and responsibility).
pub(super) struct PersonaInputs {
    pub name: Entity<InputState>,
    pub responsibility: Entity<InputState>,
}

/// The form open under one agent's row.
pub(super) enum Form {
    /// Edit the persona (D08): name, avatar preset, responsibility.
    Edit { agent: String, glyph: Option<&'static str>, tone: Option<&'static str> },
    /// Edit who may reach the agent (D08 access).
    Access { agent: String, dm: AgentAccessMode, group_inviters: AgentAccessMode },
    /// The agent's PRX jobs (D10): pause, resume, remove.
    Jobs { agent: String },
    /// The configuration: model, autonomy, prompt and realtime voice (revisioned).
    Settings {
        agent: String,
        model: Option<(String, String)>,
        autonomy: Option<String>,
        reset_prompt: bool,
        voice_enabled: bool,
    },
}

/// Tracks an in-flight persona or access edit so the form closes only after
/// the daemon confirms success (preserving the user's input on failure or cancel).
pub(super) enum PendingFormSave {
    Persona { agent: String, expected: AgentPersona, failures_mark: u64 },
    Access { agent: String, expected: AgentAccess, failures_mark: u64 },
}

/// The agents section's view state.
pub struct AgentsPanel {
    store: Entity<StoreHandle>,
    root: Entity<IntentRoot>,
    /// The local daemon launcher: restarted to adopt the runtime after an
    /// install or a restart of it.
    launcher: Entity<DaemonLauncher>,
    /// The last number given to a runtime action.
    host_nonce: u64,
    /// The runtime actions: the one followed, the install or restart owed
    /// an adoption, and the stall of an unanswered restart.
    runtime: RuntimeActions,
    /// The deadlines of the last restart sent: its wait (see
    /// [`runtime::RESTART_WAIT`]), then its adoption limit (see
    /// [`runtime::ADOPT_LIMIT`]). A new restart replaces it.
    restart_deadline: Option<Task<()>>,
    /// The new-agent wizard.
    wizard: Option<wizard::Wizard>,
    /// The wizard's typed fields.
    wizard_inputs: wizard::Inputs,
    /// The runtime install form's fields (the key is masked).
    runtime_inputs: runtime::Inputs,
    /// The persona edit form's fields.
    persona_inputs: PersonaInputs,
    /// The form open under one agent's row.
    form: Option<Form>,
    /// In-flight persona/access edit waiting for confirmation or completion.
    form_save: Option<PendingFormSave>,
    /// The settings form's prompt field.
    prompt_input: Entity<InputState>,
    /// The settings form's synthesis voice preset field.
    voice_preset_input: Entity<InputState>,
    /// Selected workload mode for `aura.host.manage` model readiness checks.
    aura_check_mode: AuraHostMode,
    /// In-flight settings submit `(agent_anchor, failures_total_before_send)`:
    /// only new `agent.update` refusals for this agent apply to the form.
    settings_sent: Option<(String, u64)>,
    /// Agent anchor whose settings submit received `revision_conflict` and is
    /// still open for review.
    settings_conflict_agent: Option<String>,
    /// `failures_total()` when an initial `agent.catalog` probe was kicked off
    /// while `agent_catalog()` was `None`. While `Some`, suppress flashing
    /// "PRX is not installed" until the catalog probe settles.
    catalog_probe: Option<u64>,
    /// Safety timer that settles `catalog_probe` if `agent.catalog` is dropped
    /// silently (for example after backpressure retries).
    catalog_probe_timeout: Option<Task<()>>,
    /// State directory already auto-adopted from a `Status` detection in this
    /// live session so a failing adoption cannot trigger a restart loop.
    auto_adopted_dir: Option<PathBuf>,
    /// Active owner account that was connected on the previous observation,
    /// used to refresh `agent.catalog` once an unlocked owner connects (or
    /// reconnects after restarting the owned daemon with an adopted PRX state
    /// directory) without ever dispatching owner-scoped agent requests while
    /// no account is unlocked.
    was_connected_owner: Option<ramflux_desktop_core::AccountId>,
    _subscriptions: Vec<Subscription>,
}

impl AgentsPanel {
    /// The panel over `store`, submitting through `root`, restarting the
    /// owned daemon through `launcher`.
    pub fn new(
        store: Entity<StoreHandle>,
        root: Entity<IntentRoot>,
        launcher: Entity<DaemonLauncher>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let wizard_inputs = wizard::Inputs::new(window, cx);
        let runtime_inputs = runtime::Inputs::new(window, cx);
        let persona_inputs = PersonaInputs {
            name: crate::i18n::localized_input("agent_wizard.name_placeholder", window, cx, |i| i),
            responsibility: crate::i18n::localized_input(
                "agent_wizard.responsibility_placeholder",
                window,
                cx,
                |i| i,
            ),
        };
        let voice_preset_input =
            crate::i18n::localized_input("agents.voice.preset_placeholder", window, cx, |input| {
                input
            });
        let mut subscriptions = vec![
            cx.subscribe(&store, |this, _, event: &StoreEvent, cx| match event {
                StoreEvent::Changed(changes) => {
                    this.follow(changes.domain(), cx);
                    cx.notify();
                }
                // The session a restart was sent on answers in the background
                // after an account switch: its answer still adopts.
                StoreEvent::BackgroundChanged(_) => this.follow_runtime(cx),
                StoreEvent::Inspected | StoreEvent::CallAudio | StoreEvent::FocusChanged(_) => {}
            }),
            cx.subscribe(&root, |this, _, event: &RootEvent, cx| match event {
                RootEvent::ConfirmDeclined(decline) => this.confirmation_closed(Some(*decline), cx),
                RootEvent::ConfirmClosed => this.confirmation_closed(None, cx),
                RootEvent::SurfaceChanged(_)
                | RootEvent::ReviewIdentity(_)
                | RootEvent::MlsPanel(_) => {}
            }),
        ];
        for input in [
            &wizard_inputs.name,
            &wizard_inputs.responsibility,
            &wizard_inputs.provider,
            &wizard_inputs.model,
            &wizard_inputs.model_search,
            &wizard_inputs.turns,
            &wizard_inputs.cost,
            &wizard_inputs.voice_preset,
        ] {
            subscriptions.push(cx.subscribe(input, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    if let Some(wizard) = this.wizard.as_mut() {
                        wizard.refusal = None;
                    }
                    cx.notify();
                }
            }));
        }
        for input in [
            &runtime_inputs.provider,
            &runtime_inputs.model,
            &runtime_inputs.key,
            &persona_inputs.name,
            &persona_inputs.responsibility,
            &voice_preset_input,
        ] {
            subscriptions.push(cx.subscribe(input, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }));
        }
        let account = store.read(cx).active_account().cloned();
        let was_connected_owner = (store.read(cx).store().source_status()
            == ramflux_desktop_core::SourceStatus::Connected)
            .then(|| account.clone())
            .flatten();
        Self {
            store,
            root,
            launcher,
            host_nonce: 0,
            runtime: RuntimeActions::new(account),
            restart_deadline: None,
            wizard: None,
            wizard_inputs,
            runtime_inputs,
            persona_inputs,
            form: None,
            form_save: None,
            prompt_input: crate::i18n::localized_input(
                "agents.settings.prompt_placeholder",
                window,
                cx,
                |input| input,
            ),
            voice_preset_input,
            aura_check_mode: AuraHostMode::AgentWork,
            settings_sent: None,
            settings_conflict_agent: None,
            catalog_probe: None,
            catalog_probe_timeout: None,
            auto_adopted_dir: None,
            was_connected_owner,
            _subscriptions: subscriptions,
        }
    }

    /// Called when Settings › Agents becomes visible: on a live daemon
    /// session with an unlocked owner account, fetches the PRX catalog (which
    /// then refreshes the agent roster) and probes local PRX status when
    /// neither has loaded yet. While no account is unlocked, never dispatches
    /// agent or local PRX runtime probes onto `Scope::Daemon`.
    pub(super) fn on_open(&mut self, cx: &mut Context<Self>) {
        let handle = self.store.read(cx);
        if !handle.is_live() || handle.active_account().is_none() {
            return;
        }
        let store = handle.store();
        let need_catalog = store.agent_catalog().is_none()
            || store.agent_roster() == ramflux_desktop_core::AgentRosterState::Loading;
        let need_host = store.agent_host().is_none() && store.agent_catalog().is_none();
        let need_aura = store.aura_host().is_none();
        if need_catalog {
            if store.agent_catalog().is_none() {
                self.catalog_probe = Some(store.failures_total());
                self.catalog_probe_timeout = Some(cx.spawn(async move |panel, cx| {
                    cx.background_executor().timer(Duration::from_secs(5)).await;
                    let _ = panel.update(cx, |panel, cx| {
                        if panel.catalog_probe.take().is_some() {
                            cx.notify();
                        }
                    });
                }));
            }
            self.store.update(cx, |store, cx| {
                store.dispatch(Intent::human(IntentKind::AgentCatalogRefresh), cx);
            });
        }
        if need_host {
            let nonce = self.next_host_nonce();
            let kind = IntentKind::AgentRuntime {
                action: ramflux_desktop_core::AgentRuntimeAction::Status,
                provider: String::new(),
                model: String::new(),
                key: None,
                nonce,
                confirmed_path: None,
            };
            self.store.update(cx, |store, cx| {
                store.dispatch(Intent::human(kind), cx);
            });
        }
        if need_aura {
            self.store.update(cx, |store, cx| {
                store.dispatch(Intent::human(IntentKind::AuraRuntimeStatus), cx);
            });
        }
    }

    /// The agent state of the open account's session.
    fn state<'a>(&self, cx: &'a App) -> &'a Store {
        self.store.read(cx).store()
    }

    /// Submits an intent through the root (its confirmation strip answers
    /// the owner's yes or no, and resubmits when it is confirmed).
    fn submit(&self, kind: IntentKind, window: &mut Window, cx: &mut Context<Self>) -> String {
        let intent = Intent::human(kind);
        self.root.update(cx, |root, cx| root.submit(intent, window, cx))
    }

    /// Ends the wait of the wizard's creation once the store holds its
    /// answer, and follows the runtime actions the panel submitted.
    fn follow(&mut self, changes: &Changes, cx: &mut Context<Self>) {
        let (connected_owner, is_live, catalog_missing) = {
            let handle = self.store.read(cx);
            let store = handle.store();
            if let Some(since) = self.catalog_probe {
                let failed = store
                    .failures_since(since)
                    .iter()
                    .any(|f| f.method == ramflux_desktop_core::methods::AGENT_CATALOG);
                let disconnected =
                    store.source_status() != ramflux_desktop_core::SourceStatus::Connected;
                if store.agent_catalog().is_some() || failed || disconnected {
                    self.catalog_probe = None;
                    self.catalog_probe_timeout = None;
                }
            }
            if let Some(sent) = self.wizard.as_mut().and_then(|wizard| wizard.sent.as_mut()) {
                sent.observe(store);
            }
            let connected_owner = (store.source_status()
                == ramflux_desktop_core::SourceStatus::Connected)
                .then(|| handle.active_account().cloned())
                .flatten();
            (connected_owner, handle.is_live(), store.agent_catalog().is_none())
        };
        let reconnected = connected_owner.is_some() && connected_owner != self.was_connected_owner;
        self.was_connected_owner = connected_owner;
        if reconnected && is_live && catalog_missing {
            self.store.update(cx, |store, cx| {
                store.dispatch(Intent::human(IntentKind::AgentCatalogRefresh), cx);
            });
        }
        self.follow_runtime(cx);
        self.follow_settings(changes, cx);
        self.follow_form_save(changes, cx);
    }

    /// Closes an open persona/access edit form only after the daemon confirms
    /// success, keeping the user's input intact if the call fails.
    fn follow_form_save(&mut self, changes: &Changes, cx: &mut Context<Self>) {
        let Some(pending) = self.form_save.as_ref() else { return };
        let store = self.state(cx);
        let (method, agent, mark, matched) = match pending {
            PendingFormSave::Persona { agent, expected, failures_mark } => (
                methods::AGENT_PERSONA_EDIT,
                agent.as_str(),
                *failures_mark,
                changes.agents && store.agent(agent).is_some_and(|r| &r.persona == expected),
            ),
            PendingFormSave::Access { agent, expected, failures_mark } => (
                methods::AGENT_ACCESS_SET,
                agent.as_str(),
                *failures_mark,
                changes.agents && store.agent(agent).is_some_and(|r| &r.access == expected),
            ),
        };
        if changes.succeeded_methods.contains(method) || matched {
            let matches_open = match &self.form {
                Some(Form::Edit { agent: open, .. }) => open == agent,
                Some(Form::Access { agent: open, .. }) => open == agent,
                _ => false,
            };
            self.form_save = None;
            if matches_open {
                self.form = None;
            }
            return;
        }
        if store.failures_since(mark).iter().any(|f| f.method == method) {
            self.form_save = None;
        }
    }

    /// Follows the runtime actions (the rules are [`RuntimeActions`]): the
    /// rendered account first, then the answers in the rendered store and in
    /// the store of the session the owed install or restart was sent on.
    /// When that answer adopts, the owned daemon restarts with the runtime's
    /// state directory.
    fn follow_runtime(&mut self, cx: &mut Context<Self>) {
        let (is_live, catalog_missing, detected_running_dir, adopt) = {
            let handle = self.store.read(cx);
            let account = handle.active_account().cloned();
            self.runtime.account_changed(account.clone());
            let active = handle.store();
            let origin = match self.runtime.owed_origin() {
                // A closed session has no store, and a locked one counts as
                // closed: the answer it holds no longer adopts.
                Some(Some(origin)) => handle
                    .account_store(origin)
                    .filter(|_| !handle.entry_store().app_lock_holds(origin)),
                Some(None) => account.is_none().then_some(active),
                None => None,
            };
            let adopt = self.runtime.observe(active, origin);
            let detected_running_dir = active
                .agent_host()
                .filter(|host| host.state == ramflux_desktop_core::AgentHostState::Running)
                .and_then(|host| host.state_dir.clone());
            (handle.is_live(), active.agent_catalog().is_none(), detected_running_dir, adopt)
        };
        if !catalog_missing {
            self.auto_adopted_dir = None;
        }
        if let Some(state_dir) = adopt {
            self.auto_adopted_dir = Some(state_dir.clone());
            self.adopt_with(state_dir, cx);
            cx.notify();
            return;
        }
        // In live mode, if the owned daemon was started before PRX came up (so
        // it has no PRX catalog yet) and `Status` detects a running PRX
        // runtime, adopt it automatically once so agent creation works without
        // manual reconfiguration.
        if is_live
            && catalog_missing
            && self.runtime.owed_origin().is_none()
            && let Some(dir) = detected_running_dir
        {
            let launcher = self.launcher.read(cx);
            let should_adopt = launcher.owns_daemon()
                && launcher.runtime_state_dir() != Some(dir.as_path())
                && self.auto_adopted_dir.as_ref() != Some(&dir);
            if should_adopt {
                self.auto_adopted_dir = Some(dir.clone());
                self.adopt_with(dir, cx);
                cx.notify();
            }
        }
    }

    /// Gives the next runtime action its number.
    fn next_host_nonce(&mut self) -> u64 {
        self.host_nonce += 1;
        self.host_nonce
    }

    /// The number of the runtime action the root holds for the owner's
    /// confirmation, if it holds one.
    fn root_pending_runtime(&self, cx: &App) -> Option<u64> {
        match self.root.read(cx).pending_intent().map(|intent| &intent.kind) {
            Some(IntentKind::AgentRuntime { nonce, .. }) => Some(*nonce),
            _ => None,
        }
    }

    /// Whether a runtime action waits for the owner's confirmation. While
    /// one does, every runtime button is disabled and every runtime handler
    /// does nothing: a new action would take the waiting one's place.
    pub(super) fn runtime_confirmation_pending(&self, cx: &App) -> bool {
        self.runtime.awaiting_confirmation().is_some() || self.root_pending_runtime(cx).is_some()
    }

    /// The confirmation strip closed: a decline (`Some`) ends the action
    /// that waited for it, a confirmation (`None`) lets it run. A decline of
    /// another intent the root replaced with this panel's action is not this
    /// action's answer: the root still holds it.
    fn confirmation_closed(&mut self, decline: Option<Decline>, cx: &mut Context<Self>) {
        let waiting = self.runtime.awaiting_confirmation();
        if waiting.is_none() || waiting != self.root_pending_runtime(cx) {
            match decline {
                None => self.runtime.confirmation_closed(false),
                Some(Decline::Cancelled) => self.runtime.confirmation_closed(true),
                Some(Decline::Dropped) => self.runtime.confirmation_dropped(),
            }
        }
        if let Some(wizard) = self.wizard.as_mut()
            && let Some(pending) = wizard.awaiting_confirmation.take()
        {
            match decline {
                None => {
                    // Confirmed: now the request is actually being sent.
                    wizard.sent = Some(pending);
                }
                Some(_) => {
                    // Cancelled or dropped: remain cleanly on Step 5 Review.
                    wizard.sent = None;
                }
            }
        }
        if decline.is_some() {
            // Declining or dropping a confirmation keeps the open edit form
            // intact so the owner does not lose typed inputs.
            self.form_save = None;
        }
        cx.notify();
    }

    /// Restarts the owned daemon with the runtime's state directory.
    fn adopt_with(&mut self, state_dir: PathBuf, cx: &mut Context<Self>) {
        self.launcher.update(cx, |launcher, cx| launcher.restart_for_runtime(Some(state_dir), cx));
    }

    /// The last failed agent mutation/runtime request, as its translated message.
    /// Background `agent.catalog` reads and wizard `agent.create` requests surface
    /// their errors inline rather than duplicating them above the agent roster.
    fn last_failure(&self, cx: &App) -> Option<String> {
        self.state(cx)
            .failures()
            .iter()
            .rev()
            .find(|failure| {
                !matches!(
                    failure.method.as_str(),
                    ramflux_desktop_core::methods::AGENT_CATALOG
                        | ramflux_desktop_core::methods::AGENT_CREATE
                ) && (ramflux_desktop_sdk::plan::agents::is_agent_method(&failure.method)
                    || failure.method == ramflux_desktop_sdk::plan::agents::RUNTIME_METHOD)
            })
            .map(|failure| failure.message.clone())
    }

    /// The form open under an agent's row. The jobs form reads the agent's
    /// PRX jobs as it opens.
    fn open_form(&mut self, form: Option<Form>, cx: &mut Context<Self>) {
        let jobs_of = match &form {
            Some(Form::Jobs { agent }) => Some(agent.clone()),
            _ => None,
        };
        self.form = form;
        self.form_save = None;
        self.settings_sent = None;
        self.settings_conflict_agent = None;
        if let Some(agent) = jobs_of {
            let kind = IntentKind::AgentJobsRefresh { agent };
            self.store.update(cx, |store, cx| store.dispatch(Intent::human(kind), cx));
        }
        cx.notify();
    }

    /// One part of the page.
    fn render_part(&mut self, part: Part, cx: &mut Context<Self>) -> AnyElement {
        match part {
            Part::Runtime => self.render_runtime(cx),
            Part::AuraRuntime => self.render_aura_runtime(cx),
            Part::Create => self.render_create(cx),
            Part::List => self.render_list(cx),
        }
    }
}

fn item(panel: &Entity<AgentsPanel>, part: Part) -> SettingItem {
    let panel = panel.clone();
    SettingItem::render(move |_, _, cx: &mut App| {
        panel.update(cx, |panel, cx| panel.render_part(part, cx))
    })
}

/// The agents section.
pub fn page(panel: &Entity<AgentsPanel>) -> SettingPage {
    SettingPage::new(tr("settings.section.agents"))
        .group(
            SettingGroup::new().title(tr("agents.runtime.title")).item(item(panel, Part::Runtime)),
        )
        .group(SettingGroup::new().item(item(panel, Part::Create)))
        .group(
            SettingGroup::new().title(tr("agents.aura.title")).item(item(panel, Part::AuraRuntime)),
        )
        .group(
            SettingGroup::new()
                .title(tr("agent.settings.list_title"))
                .item(item(panel, Part::List)),
        )
}

/// A muted line of text.
pub(super) fn muted(text: gpui_kit::SharedString, cx: &App) -> AnyElement {
    use gpui_kit::component::ActiveTheme as _;
    use ramflux_desktop_navigation::scale::text_secondary;
    div()
        .text_size(text_secondary())
        .text_color(cx.theme().muted_foreground)
        .whitespace_normal()
        .child(text)
        .into_any_element()
}

/// Whether the grace period of a request has passed (unix seconds).
pub(super) fn seconds_left(expires_at: Option<u64>) -> Option<Duration> {
    let expires = expires_at?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    Some(Duration::from_secs(expires.saturating_sub(now)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_without_an_expiry_has_no_countdown() {
        assert_eq!(seconds_left(None), None);
    }

    #[test]
    fn a_passed_expiry_leaves_no_time() {
        assert_eq!(seconds_left(Some(1)), Some(Duration::ZERO));
    }
}
