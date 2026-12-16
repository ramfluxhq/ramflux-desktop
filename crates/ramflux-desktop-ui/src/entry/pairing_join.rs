// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Phone -> Desktop device pairing joiner flow (`device.pair.join`, `PAIR-01` §5).
//!
//! ```text
//! paste link code & name -> set 6-digit account code -> joining ->
//! compare 7 SAS symbols -> waiting for phone approval -> linked workspace
//! ```
//!
//! Secret hygiene:
//! - The invitation link code and the 6-digit account code are entered only in
//!   masked `secret_field::no_copy` inputs, cleared immediately upon advancing
//!   or submitting.
//! - The parsed invitation token lives only in a zeroizing [`PairingCodeInput`]
//!   between Step 1 and Step 2, and is wiped on cancel, back, error, close, or
//!   drop.
//! - `device.pair.join` passes the account code through the attended one-shot
//!   `CodeGate` (`action == "setup"`) on the bridge thread; neither the token
//!   nor the account code ever enters `Store` or logs.

use std::time::Duration;

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme as _, IconName, Sizable as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, AsyncWindowContext, Context, Entity, EventEmitter, FocusHandle, IntoElement,
    Render, Role, Subscription, Task, Window, div,
};
use ramflux_desktop_core::{
    AccountCodeProblem, AccountId, IntentKind, NodeId, SecretInput, check_account_code, methods,
};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, h_flex};
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary, text_subheading};
use ramflux_desktop_sdk::plan::pairing::{
    PairingCodeInput, PairingInputError, PairingLocalResult, STATUS_POLL, SasSymbol,
    bus_error_code, busy_retry_delay, cancel_request, confirm_request, device_label,
    fresh_join_account_id, join_request, sas_symbols, should_hide_cancel, status_request,
    transcript_hash_matches, valid_device_name,
};

use crate::app::{StoreEvent, StoreHandle};
use crate::entry::parts::{announced, muted, ringed};
use crate::i18n::{self, tr, tr_args};
use crate::root::IntentRoot;
use crate::settings::device_pairing::{refusal_message_key, sas_symbol_strip};
use crate::style::DesignButton as _;

/// Events emitted by [`PairingJoinPanel`] to the entry page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairingJoinEvent {
    /// The user left the joiner flow (back, cancel, or done).
    Closed,
}

/// Joiner device-pairing ceremony state (`PAIR-01` §5 J1–J9).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum JoinerPhase {
    /// Step 1: Enter/paste pairing link code and name this device.
    #[default]
    EnterInvitation,
    /// Step 2: Choose and confirm the 6-digit local account code for this device.
    SetAccountCode,
    /// Step 3a: Waiting for `node.set_default` (if needed) or `device.pair.join`.
    Joining { account_id: String, fallback_op_id: Option<String>, expires_at: u64 },
    /// Step 3b: Ceremony started (`invited` / `commitments` / `revealed`).
    Connecting { account_id: String, operation_id: String, generation: u64 },
    /// Step 3c: `sas_pending` — compare 7 symbols with the primary device.
    VerifySymbols {
        account_id: String,
        operation_id: String,
        generation: u64,
        peer_name: String,
        symbols: Vec<SasSymbol>,
        transcript_hash: String,
    },
    /// Step 4a: SAS confirmed locally; waiting for peer confirm & approval.
    WaitingApproval {
        account_id: String,
        operation_id: String,
        generation: u64,
        confirmed_transcript: String,
    },
    /// Step 4b: Finalizing (`prepared`..=`locally_installed`); Cancel is hidden.
    Finishing { account_id: String, operation_id: String, generation: u64, phase: String },
    /// Step 4c: `completed` — account linked; refreshing into workspace.
    Completed { account_id: String, peer_name: String },
    /// Terminal refusal, cancellation, or expiry.
    Refused { message_key: &'static str, can_retry: bool },
}

impl JoinerPhase {
    /// Whether Cancel must be hidden because the ceremony is already finalizing
    /// or finished (`PAIR-01` §5 J8).
    #[must_use]
    pub fn hides_cancel(&self) -> bool {
        match self {
            Self::Finishing { phase, .. } => should_hide_cancel(phase),
            Self::Completed { .. } | Self::Refused { .. } => true,
            _ => false,
        }
    }

    /// Whether a daemon-side ceremony is actively running (not yet terminal).
    #[must_use]
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Joining { .. }
                | Self::Connecting { .. }
                | Self::VerifySymbols { .. }
                | Self::WaitingApproval { .. }
                | Self::Finishing { .. }
        )
    }

    /// Whether the ceremony completed successfully.
    #[must_use]
    pub fn is_completed(&self) -> bool {
        matches!(self, Self::Completed { .. })
    }

    /// Returns `(account_id, operation_id, generation)` for an active ceremony
    /// that can still be cancelled on the daemon.
    #[must_use]
    pub fn cancellable_ceremony(&self) -> Option<(&str, &str, u64)> {
        match self {
            Self::Connecting { account_id, operation_id, generation }
            | Self::VerifySymbols { account_id, operation_id, generation, .. }
            | Self::WaitingApproval { account_id, operation_id, generation, .. } => {
                Some((account_id.as_str(), operation_id.as_str(), (*generation).max(1)))
            }
            Self::Joining { account_id, fallback_op_id: Some(op), .. } => {
                Some((account_id.as_str(), op.as_str(), 1))
            }
            _ => None,
        }
    }

    /// Advances the joiner state machine from a `PairingLocalResult` answer.
    pub fn apply_result(&mut self, account_id: &str, result: PairingLocalResult) {
        if let Some(code) = result.error_code.as_deref()
            && code != "PublicationPending"
        {
            *self =
                Self::Refused { message_key: refusal_message_key(code, false), can_retry: true };
            return;
        }
        let op = result.operation_id.clone().unwrap_or_default();
        let generation = result.generation.max(1);
        let peer_name = result
            .peer_display_name
            .clone()
            .unwrap_or_else(|| tr("settings.devices.other_device").to_string());
        match result.phase.as_str() {
            "invited" | "commitments" | "revealed" => {
                *self = Self::Connecting {
                    account_id: account_id.to_owned(),
                    operation_id: op,
                    generation,
                };
            }
            "sas_pending" => {
                if let Self::WaitingApproval { confirmed_transcript, .. } = self
                    && result.transcript_hash.as_deref() == Some(confirmed_transcript.as_str())
                {
                    return;
                }
                if let (Some(symbols), Some(th)) =
                    (sas_symbols(&result.emoji_indices), result.transcript_hash.clone())
                {
                    *self = Self::VerifySymbols {
                        account_id: account_id.to_owned(),
                        operation_id: op,
                        generation,
                        peer_name,
                        symbols,
                        transcript_hash: th,
                    };
                }
            }
            "mutually_confirmed" | "proposal_pending" => {
                let confirmed = match self {
                    Self::WaitingApproval { confirmed_transcript, .. } => {
                        confirmed_transcript.clone()
                    }
                    _ => result.transcript_hash.clone().unwrap_or_default(),
                };
                *self = Self::WaitingApproval {
                    account_id: account_id.to_owned(),
                    operation_id: op,
                    generation,
                    confirmed_transcript: confirmed,
                };
            }
            "prepared" | "submitted" | "acknowledged" | "accepted" | "published"
            | "locally_installed" => {
                *self = Self::Finishing {
                    account_id: account_id.to_owned(),
                    operation_id: op,
                    generation,
                    phase: result.phase.clone(),
                };
            }
            "completed" => {
                *self = Self::Completed { account_id: account_id.to_owned(), peer_name };
            }
            "expired" => {
                *self =
                    Self::Refused { message_key: "pairing.error.expired_joiner", can_retry: true };
            }
            "cancelled" => {
                *self = Self::Refused {
                    message_key: "pairing.joiner.cancelled_by_peer",
                    can_retry: true,
                };
            }
            "rejected" => {
                *self = Self::Refused { message_key: "pairing.joiner.declined", can_retry: true };
            }
            _ => {}
        }
    }
}

/// Deferred join submission waiting for `node.set_default` to settle.
struct PendingNodeJoin {
    node: NodeId,
    invitation: PairingCodeInput,
    account_code: SecretInput,
    device_name: String,
    failures_mark: u64,
}

/// The Phone -> Desktop joiner device-pairing panel hosted by [`super::EntryPage`].
pub struct PairingJoinPanel {
    store: Entity<StoreHandle>,
    root: Entity<IntentRoot>,
    device_name: Entity<InputState>,
    code_input: Entity<InputState>,
    passphrase: Entity<InputState>,
    repeat: Entity<InputState>,
    node: Option<NodeId>,
    phase: JoinerPhase,
    /// Parsed invitation held between Step 1 and Step 2 (zeroized on drop).
    pending_invitation: Option<PairingCodeInput>,
    /// Deferred join waiting for `node.set_default` before `device.pair.join`.
    pending_node_join: Option<PendingNodeJoin>,
    /// Inline validation error shown on Step 1 when Continue is pressed or input fails.
    step1_error: Option<&'static str>,
    /// Active polling / join background task (aborted when replaced or dropped).
    task: Option<Task<()>>,
    /// In-flight confirm submission flag to prevent double clicks.
    confirming_sas: bool,
    /// Monotonic counter for unique mutation operation ids.
    nonce: u64,
    heading_focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PairingJoinEvent> for PairingJoinPanel {}

impl PairingJoinPanel {
    /// Creates a joiner pairing panel bound to `store` and `root`.
    pub fn new(
        store: Entity<StoreHandle>,
        root: Entity<IntentRoot>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let device_name =
            i18n::localized_input("pairing.joiner.device_name_placeholder", window, cx, |input| {
                input.default_value(device_label())
            });
        let code_input =
            i18n::localized_input("pairing.joiner.code_placeholder", window, cx, |i| {
                i.masked(true)
            });
        let passphrase =
            i18n::localized_input("ceremony.passphrase.label", window, cx, |i| i.masked(true));
        let repeat =
            i18n::localized_input("ceremony.passphrase.repeat", window, cx, |i| i.masked(true));

        let mut subscriptions = vec![
            cx.subscribe_in(&store, window, |this, _, event: &StoreEvent, window, cx| {
                if matches!(event, StoreEvent::Changed(_)) {
                    this.sync_pending_node(window, cx);
                }
            }),
            cx.subscribe_in(&code_input, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => this.continue_invitation(window, cx),
                InputEvent::Change => {
                    this.step1_error = None;
                    cx.notify();
                }
                _ => {}
            }),
            cx.subscribe_in(&device_name, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => this.continue_invitation(window, cx),
                InputEvent::Change => {
                    this.step1_error = None;
                    cx.notify();
                }
                _ => {}
            }),
            cx.subscribe_in(&repeat, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit_join(window, cx);
                }
            }),
        ];
        for input in [&passphrase, &repeat] {
            subscriptions.push(cx.subscribe(input, |_, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }));
        }

        Self {
            store,
            root,
            device_name,
            code_input,
            passphrase,
            repeat,
            node: None,
            phase: JoinerPhase::EnterInvitation,
            pending_invitation: None,
            pending_node_join: None,
            step1_error: None,
            task: None,
            confirming_sas: false,
            nonce: 0,
            heading_focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    /// Current joiner ceremony phase.
    #[must_use]
    pub fn phase(&self) -> &JoinerPhase {
        &self.phase
    }

    /// Masked secret inputs owned by this panel (for secret-hygiene checks).
    pub fn secret_inputs(&self) -> [&Entity<InputState>; 3] {
        [&self.code_input, &self.passphrase, &self.repeat]
    }

    /// Device name input (for tests).
    pub fn device_name_input(&self) -> &Entity<InputState> {
        &self.device_name
    }

    /// Invitation code input (for tests).
    pub fn code_input(&self) -> &Entity<InputState> {
        &self.code_input
    }

    /// Passphrase and repeat inputs (for tests).
    pub fn passphrase_inputs(&self) -> [&Entity<InputState>; 2] {
        [&self.passphrase, &self.repeat]
    }

    /// Sets the target node selected on the entry page.
    pub fn set_node(&mut self, node: Option<NodeId>, cx: &mut Context<Self>) {
        self.node = node;
        cx.notify();
    }

    /// Opens the panel fresh at Step 1.
    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_state(window, cx);
        self.device_name.update(cx, |input, cx| input.set_value(device_label(), window, cx));
        window.focus(&self.heading_focus, cx);
        cx.notify();
    }

    /// Tears down any active joiner flow when the window closes or app lock engages.
    pub fn cancel_for_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.send_cancel_if_active(cx);
        self.reset_state(window, cx);
    }

    fn clear_secret_inputs(&self, window: &mut Window, cx: &mut Context<Self>) {
        for input in [&self.code_input, &self.passphrase, &self.repeat] {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    fn reset_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.task = None;
        self.pending_invitation = None;
        self.pending_node_join = None;
        self.step1_error = None;
        self.confirming_sas = false;
        self.phase = JoinerPhase::EnterInvitation;
        self.clear_secret_inputs(window, cx);
    }

    fn send_cancel_if_active(&mut self, cx: &mut Context<Self>) {
        if self.phase.hides_cancel() {
            return;
        }
        if let Some((account_id, op_id, generation)) = self.phase.cancellable_ceremony() {
            self.nonce = self.nonce.wrapping_add(1);
            let mutation_id = format!("desk-pair-join-cancel-{}-{}", now_unix_secs(), self.nonce);
            let req = cancel_request(account_id, mutation_id, op_id, generation);
            let _ = self.store.read(cx).call_pairing(req);
        }
    }

    /// Pastes the clipboard text into the masked link-code field without logging.
    pub fn paste_from_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else { return };
        let Some(text) = item.text() else { return };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        self.step1_error = None;
        self.code_input.update(cx, |input, cx| input.set_value(trimmed.to_owned(), window, cx));
        cx.notify();
    }

    /// Validates the pasted link code live (without mutating state).
    fn validate_current_code(&self, cx: &App) -> Option<Result<(), PairingInputError>> {
        let raw = self.code_input.read(cx).value();
        if raw.trim().is_empty() {
            return None;
        }
        let existing_anchors = self.existing_account_anchors(cx);
        let anchor_refs: Vec<&str> = existing_anchors.iter().map(String::as_str).collect();
        Some(PairingCodeInput::parse(&raw, now_unix_secs(), &anchor_refs).map(|_| ()))
    }

    fn existing_account_anchors(&self, cx: &App) -> Vec<String> {
        let handle = self.store.read(cx);
        handle.entry_store().accounts().map(|a| a.id.as_str().to_owned()).collect()
    }

    /// Step 1 -> Step 2: validates device name & link code, erases the link-code
    /// input, and transitions to 6-digit local account code setup.
    pub fn continue_invitation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.phase, JoinerPhase::EnterInvitation) {
            return;
        }
        if self.node.is_none() {
            self.step1_error = Some("entry.node.add_first");
            cx.notify();
            return;
        }
        let raw_name = self.device_name.read(cx).value().to_string();
        if valid_device_name(&raw_name).is_none() {
            self.step1_error = Some("pairing.joiner.invalid_device_name");
            cx.notify();
            return;
        }
        let raw_code = self.code_input.read(cx).value().to_string();
        let existing = self.existing_account_anchors(cx);
        let anchor_refs: Vec<&str> = existing.iter().map(String::as_str).collect();
        match PairingCodeInput::parse(&raw_code, now_unix_secs(), &anchor_refs) {
            Ok(parsed) => {
                self.pending_invitation = Some(parsed);
                self.step1_error = None;
                self.code_input.update(cx, |input, cx| input.set_value("", window, cx));
                self.passphrase.update(cx, |input, cx| input.set_value("", window, cx));
                self.repeat.update(cx, |input, cx| input.set_value("", window, cx));
                self.phase = JoinerPhase::SetAccountCode;
                window.focus(&self.heading_focus, cx);
                cx.notify();
            }
            Err(err) => {
                self.step1_error = Some(input_error_key(err));
                cx.notify();
            }
        }
    }

    /// Returns from Step 2 back to Step 1, erasing the held invitation & codes.
    pub fn back_to_invitation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_invitation = None;
        self.pending_node_join = None;
        self.step1_error = None;
        self.clear_secret_inputs(window, cx);
        self.phase = JoinerPhase::EnterInvitation;
        window.focus(&self.heading_focus, cx);
        cx.notify();
    }

    /// Whether the 6-digit account code in Step 2 is valid and repeated identically.
    pub fn can_submit_code(&self, cx: &App) -> bool {
        let typed = self.passphrase.read(cx).value();
        check_account_code(&typed).is_ok() && typed == self.repeat.read(cx).value()
    }

    /// Step 2 -> Step 3: validates the 6-digit account code, clears both secret
    /// fields, ensures the target node is default on the daemon, and launches
    /// `device.pair.join` with the attended setup credential.
    pub fn submit_join(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.phase, JoinerPhase::SetAccountCode) {
            return;
        }
        let typed = self.passphrase.read(cx).value();
        let repeated = self.repeat.read(cx).value();
        if check_account_code(&typed).is_err() || typed != repeated {
            return;
        }
        let account_code = SecretInput::new(typed.to_string());
        drop(typed);
        drop(repeated);
        self.clear_secret_inputs(window, cx);

        let Some(invitation) = self.pending_invitation.take() else {
            self.phase = JoinerPhase::Refused {
                message_key: "pairing.error.code_unusable",
                can_retry: true,
            };
            cx.notify();
            return;
        };
        let device_name = valid_device_name(self.device_name.read(cx).value().as_ref())
            .unwrap_or_else(|| device_label().to_owned());

        // Prefer a confirmed node whose key matches the invitation's node_key;
        // otherwise use the node selected on Entry.
        let target_node = self.resolve_node_for_invitation(&invitation, cx);
        let Some(node_id) = target_node else {
            self.phase =
                JoinerPhase::Refused { message_key: "entry.node.add_first", can_retry: true };
            cx.notify();
            return;
        };

        let is_default =
            self.store.read(cx).entry_store().node(&node_id).is_some_and(|known| known.is_default);
        if is_default {
            self.launch_join(invitation, account_code, device_name, window, cx);
        } else {
            let failures_mark = self.store.read(cx).entry_store().failures_total();
            let fallback_op_id = invitation.request_id.clone();
            let expires_at = invitation.expires_at;
            self.pending_node_join = Some(PendingNodeJoin {
                node: node_id.clone(),
                invitation,
                account_code,
                device_name,
                failures_mark,
            });
            self.phase =
                JoinerPhase::Joining { account_id: String::new(), fallback_op_id, expires_at };
            let result = self.root.update(cx, |root, cx| {
                root.submit_secret(IntentKind::SetDefaultNode { node_id }, window, cx)
            });
            if !result.starts_with("submitted") {
                self.pending_node_join = None;
                self.phase =
                    JoinerPhase::Refused { message_key: "pairing.error.generic", can_retry: true };
            }
            cx.notify();
        }
    }

    fn resolve_node_for_invitation(
        &self,
        invitation: &PairingCodeInput,
        cx: &App,
    ) -> Option<NodeId> {
        let store = self.store.read(cx).entry_store();
        if let Some(expected_key) = invitation.node_key.as_deref()
            && let Some(matched) = store
                .nodes()
                .find(|n| n.confirmed && n.enabled && n.public_key.as_deref() == Some(expected_key))
        {
            return Some(matched.id.clone());
        }
        self.node.clone().filter(|id| store.node(id).is_some_and(|n| n.confirmed && n.enabled))
    }

    fn sync_pending_node(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ref pending) = self.pending_node_join else { return };
        let store = self.store.read(cx).entry_store();
        let node_set = store.node(&pending.node).is_some_and(|n| n.is_default);
        let node_failed = store
            .failures_since(pending.failures_mark)
            .iter()
            .any(|f| f.method == methods::NODE_SET_DEFAULT);
        if node_set {
            if let Some(pending) = self.pending_node_join.take() {
                self.launch_join(
                    pending.invitation,
                    pending.account_code,
                    pending.device_name,
                    window,
                    cx,
                );
            }
        } else if node_failed {
            self.pending_node_join = None;
            self.phase =
                JoinerPhase::Refused { message_key: "pairing.error.generic", can_retry: true };
            cx.notify();
        }
    }

    fn launch_join(
        &mut self,
        invitation: PairingCodeInput,
        account_code: SecretInput,
        device_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(account_id) = fresh_join_account_id() else {
            self.phase =
                JoinerPhase::Refused { message_key: "pairing.error.generic", can_retry: true };
            cx.notify();
            return;
        };
        let fallback_op_id = invitation.request_id.clone();
        let expires_at = invitation.expires_at;
        self.nonce = self.nonce.wrapping_add(1);
        let op_id = format!("desk-pair-join-{}-{}", now_unix_secs(), self.nonce);
        let req = match join_request(&account_id, op_id, invitation.into_token(), &device_name) {
            Ok(req) => req,
            Err(err) => {
                self.phase =
                    JoinerPhase::Refused { message_key: input_error_key(err), can_retry: true };
                cx.notify();
                return;
            }
        };
        self.phase = JoinerPhase::Joining {
            account_id: account_id.clone(),
            fallback_op_id: fallback_op_id.clone(),
            expires_at,
        };
        let Some(join_call) = self.store.read(cx).call_pairing_join(req, account_code) else {
            self.phase =
                JoinerPhase::Refused { message_key: "pairing.error.generic", can_retry: true };
            cx.notify();
            return;
        };
        let store = self.store.clone();
        self.task = Some(cx.spawn_in(window, async move |panel, cx| {
            let mut answer = await_pairing_call(join_call, cx).await;
            // If `device.pair.join` timed out or dropped transport after staging,
            // probe `device.pair.status` with the invitation's `request_id` to recover.
            if let Err(ref err) = answer
                && matches!(
                    err,
                    ramflux_desktop_sdk::bus::BusError::Timeout
                        | ramflux_desktop_sdk::bus::BusError::Transport(_)
                )
                && let Some(ref req_id) = fallback_op_id
            {
                for attempt in 0..4_u8 {
                    if attempt > 0 {
                        cx.background_executor().timer(Duration::from_millis(500)).await;
                    }
                    let status_req = status_request(&account_id, req_id, 1);
                    let maybe_call = store.read_with(cx, |s, _| s.call_pairing(status_req));
                    let Some(call) = maybe_call else { break };
                    match await_pairing_call(call, cx).await {
                        Ok(val) => {
                            answer = Ok(val);
                            break;
                        }
                        Err(e) => {
                            let code = bus_error_code(&e);
                            if matches!(code, "NotFound" | "Busy" | "Offline") {
                                continue;
                            }
                            answer = Err(e);
                            break;
                        }
                    }
                }
            }

            let mut op_for_poll: Option<(String, u64)> = None;
            let keep_polling = panel
                .update(cx, |panel, cx| match answer {
                    Ok(val) => {
                        let parsed = PairingLocalResult::parse(&val);
                        if let Some(id) = parsed.operation_id.clone().or(fallback_op_id.clone()) {
                            op_for_poll = Some((id, parsed.generation.max(1)));
                        }
                        panel.phase.apply_result(&account_id, parsed);
                        if panel.phase.is_completed() {
                            panel.on_completed(&account_id, cx);
                            cx.notify();
                            return false;
                        }
                        let active = panel.phase.is_active();
                        cx.notify();
                        active
                    }
                    Err(err) => {
                        let code = bus_error_code(&err);
                        panel.phase = JoinerPhase::Refused {
                            message_key: refusal_message_key(code, false),
                            can_retry: true,
                        };
                        cx.notify();
                        false
                    }
                })
                .unwrap_or(false);

            if !keep_polling {
                return;
            }
            poll_loop(panel, store, account_id, op_for_poll, cx).await;
        }));
        cx.notify();
    }

    /// Step 3c: User clicked "They match" or "They don't match" on the SAS screen.
    pub fn confirm_sas(&mut self, matches: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirming_sas {
            return;
        }
        let JoinerPhase::VerifySymbols {
            account_id,
            operation_id,
            generation,
            transcript_hash,
            ..
        } = &self.phase
        else {
            return;
        };
        let (account_id, op_id, generation, th) =
            (account_id.clone(), operation_id.clone(), *generation, transcript_hash.clone());
        self.confirming_sas = true;
        self.nonce = self.nonce.wrapping_add(1);
        let mutation_id = format!("desk-pair-join-confirm-{}-{}", now_unix_secs(), self.nonce);
        let store = self.store.clone();
        self.task = Some(cx.spawn_in(window, async move |panel, cx| {
            // Replay guard (`PAIR-01` §10): before a positive confirmation, re-read
            // `device.pair.status` and ensure `transcript_hash` has not changed.
            if matches {
                let check_req = status_request(&account_id, &op_id, generation);
                let maybe_call = store.read_with(cx, |s, _| s.call_pairing(check_req));
                if let Some(call) = maybe_call {
                    match await_pairing_call(call, cx).await {
                        Ok(val) => {
                            let refreshed = PairingLocalResult::parse(&val);
                            if !transcript_hash_matches(&th, &refreshed) {
                                let _ = panel.update(cx, |panel, cx| {
                                    panel.confirming_sas = false;
                                    panel.phase.apply_result(&account_id, refreshed);
                                    if matches!(panel.phase, JoinerPhase::VerifySymbols { .. }) {
                                        // Transcript changed: stay on VerifySymbols showing new strip.
                                    } else if !panel.phase.is_active()
                                        && !panel.phase.is_completed()
                                    {
                                        // Terminal state already applied.
                                    }
                                    cx.notify();
                                });
                                return;
                            }
                        }
                        Err(err) => {
                            let code = bus_error_code(&err);
                            let _ = panel.update(cx, |panel, cx| {
                                panel.confirming_sas = false;
                                panel.phase = JoinerPhase::Refused {
                                    message_key: refusal_message_key(code, false),
                                    can_retry: true,
                                };
                                cx.notify();
                            });
                            return;
                        }
                    }
                }
            }

            let mut attempt: u8 = 0;
            let answer = loop {
                let req = confirm_request(
                    &account_id,
                    format!("{mutation_id}-{attempt}"),
                    &op_id,
                    generation,
                    &th,
                    matches,
                );
                let maybe_call = store.read_with(cx, |s, _| s.call_pairing(req));
                let Some(call) = maybe_call else {
                    let _ = panel.update(cx, |panel, cx| {
                        panel.confirming_sas = false;
                        panel.phase = JoinerPhase::Refused {
                            message_key: "pairing.error.generic",
                            can_retry: true,
                        };
                        cx.notify();
                    });
                    return;
                };
                match await_pairing_call(call, cx).await {
                    Ok(val) => {
                        let parsed = PairingLocalResult::parse(&val);
                        if let Some(delay) = busy_retry_delay(&parsed, attempt) {
                            attempt += 1;
                            cx.background_executor().timer(delay).await;
                            continue;
                        }
                        break Ok(parsed);
                    }
                    Err(err) => break Err(err),
                }
            };

            let keep_polling = panel
                .update(cx, |panel, cx| {
                    panel.confirming_sas = false;
                    if !matches {
                        panel.phase = JoinerPhase::Refused {
                            message_key: "pairing.error.sas_mismatch",
                            can_retry: true,
                        };
                        cx.notify();
                        return false;
                    }
                    match answer {
                        Ok(parsed) => {
                            panel.phase = JoinerPhase::WaitingApproval {
                                account_id: account_id.clone(),
                                operation_id: parsed
                                    .operation_id
                                    .clone()
                                    .unwrap_or_else(|| op_id.clone()),
                                generation: parsed.generation.max(generation),
                                confirmed_transcript: th.clone(),
                            };
                            panel.phase.apply_result(&account_id, parsed);
                            if panel.phase.is_completed() {
                                panel.on_completed(&account_id, cx);
                                cx.notify();
                                return false;
                            }
                            let active = panel.phase.is_active();
                            cx.notify();
                            active
                        }
                        Err(err) => {
                            let code = bus_error_code(&err);
                            panel.phase = JoinerPhase::Refused {
                                message_key: refusal_message_key(code, false),
                                can_retry: true,
                            };
                            cx.notify();
                            false
                        }
                    }
                })
                .unwrap_or(false);

            if keep_polling {
                poll_loop(panel, store, account_id, Some((op_id, generation)), cx).await;
            }
        }));
        cx.notify();
    }

    fn on_completed(&mut self, account_id: &str, cx: &mut Context<Self>) {
        self.task = None;
        let id = AccountId::new(account_id);
        self.store.update(cx, |handle, _| {
            handle.prefer_account(id);
            handle.refresh_daemon();
        });
    }

    /// Cancels an active ceremony (if cancellable) and exits back to the entry page.
    pub fn cancel_and_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.phase.hides_cancel() && !self.phase.is_completed() {
            // While finalizing, Cancel is hidden/refused (`PAIR-01` §5 J8).
            if matches!(self.phase, JoinerPhase::Finishing { .. }) {
                return;
            }
        }
        self.send_cancel_if_active(cx);
        self.reset_state(window, cx);
        cx.emit(PairingJoinEvent::Closed);
        cx.notify();
    }

    /// Resets from a refusal screen back to Step 1 to try a fresh code.
    pub fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_state(window, cx);
        window.focus(&self.heading_focus, cx);
        cx.notify();
    }

    fn heading(&self, key: &str, window: &Window, cx: &App) -> AnyElement {
        let text = tr(key);
        let focused = self.heading_focus.is_focused(window);
        ringed(
            div()
                .id("pairing-join-heading")
                .role(Role::Heading)
                .aria_label(text.clone())
                .track_focus(&self.heading_focus)
                .test_support()
                .px(space(1.))
                .rounded(cx.theme().radius)
                .text_size(text_subheading())
                .font_semibold()
                .child(text),
            focused,
            window,
            cx,
        )
        .into_any_element()
    }

    fn render_invitation_step(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let live_validation = self.validate_current_code(cx);
        let name_ok = valid_device_name(self.device_name.read(cx).value().as_ref()).is_some();
        let code_ok = matches!(live_validation, Some(Ok(())));
        let can_continue = self.node.is_some() && name_ok && code_ok;

        let validation_line = if let Some(err_key) = self.step1_error {
            Some((true, tr(err_key)))
        } else {
            match live_validation {
                Some(Ok(())) => Some((false, tr("pairing.joiner.code_valid"))),
                Some(Err(err)) => Some((true, tr(input_error_key(err)))),
                None => None,
            }
        };

        v_flex()
            .id("pairing-join-step-invitation")
            .test_support()
            .gap(space(3.))
            .child(self.heading("pairing.joiner.title", window, cx))
            .child(muted(tr("pairing.joiner.intro"), cx))
            .child(match &self.node {
                Some(node) => announced(
                    "pairing-join-node",
                    Role::Status,
                    tr_args("ceremony.name.node", &[("node", node.as_str())]),
                    muted(tr_args("ceremony.name.node", &[("node", node.as_str())]), cx),
                ),
                None => announced(
                    "pairing-join-no-node",
                    Role::Alert,
                    tr("entry.node.add_first"),
                    div()
                        .text_size(text_secondary())
                        .text_color(cx.theme().danger)
                        .child(tr("entry.node.add_first")),
                ),
            })
            .child(
                v_flex()
                    .gap(space(1.))
                    .child(muted(tr("pairing.joiner.device_name_label"), cx))
                    .child(
                        Input::new(&self.device_name)
                            .id("pairing-join-device-name")
                            .aria_label(tr("pairing.joiner.device_name_label")),
                    ),
            )
            .child(
                v_flex()
                    .gap(space(1.))
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap(space(2.))
                            .child(muted(tr("pairing.joiner.code_label"), cx))
                            .child(
                                Button::new("pairing-join-paste")
                                    .design_secondary(cx)
                                    .small()
                                    .icon(IconName::Copy)
                                    .design_label(tr("pairing.joiner.paste_code"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.paste_from_clipboard(window, cx);
                                    })),
                            ),
                    )
                    .child(crate::secret_field::no_copy(
                        Input::new(&self.code_input)
                            .id("pairing-join-code-input")
                            .aria_label(tr("pairing.joiner.code_label"))
                            .mask_toggle(),
                    ))
                    .child(
                        div()
                            .text_size(text_caption())
                            .text_color(cx.theme().muted_foreground)
                            .child(tr("pairing.joiner.code_help")),
                    ),
            )
            .children(validation_line.map(|(is_err, text)| {
                announced(
                    "pairing-join-code-status",
                    if is_err { Role::Alert } else { Role::Status },
                    text.clone(),
                    div()
                        .text_size(text_secondary())
                        .text_color(if is_err { cx.theme().danger } else { cx.theme().success })
                        .child(text),
                )
            }))
            .child(
                h_flex()
                    .justify_row_end()
                    .gap(space(2.))
                    .child(
                        Button::new("pairing-join-back")
                            .design_secondary(cx)
                            .design_label(tr("ceremony.back"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.cancel_and_close(window, cx);
                            })),
                    )
                    .child(
                        Button::new("pairing-join-continue")
                            .design_primary(cx)
                            .design_label(tr("ceremony.continue"))
                            .design_disabled(!can_continue, cx)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.continue_invitation(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_account_code_step(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let typed = self.passphrase.read(cx).value();
        let repeated = self.repeat.read(cx).value();
        let problem = check_account_code(&typed).err();
        let mismatch = !repeated.is_empty() && repeated != typed;
        let ready = problem.is_none() && repeated == typed;
        let hint = match problem {
            Some(AccountCodeProblem::NotSixDigits) => tr("ceremony.code.not_six_digits"),
            Some(AccountCodeProblem::Trivial) => tr("ceremony.code.trivial"),
            None => tr("ceremony.code.ok"),
        };
        let hint_color =
            if problem.is_some() { cx.theme().warning } else { cx.theme().muted_foreground };
        let field = |key: &'static str, input: &Entity<InputState>, id: &'static str| {
            v_flex().gap(space(1.)).child(muted(tr(key), cx)).child(crate::secret_field::no_copy(
                Input::new(input).id(id).aria_label(tr(key)).mask_toggle(),
            ))
        };

        v_flex()
            .id("pairing-join-step-code")
            .test_support()
            .gap(space(3.))
            .child(self.heading("pairing.joiner.code_setup_title", window, cx))
            .child(muted(tr("pairing.joiner.code_setup_help"), cx))
            .child(field(
                "ceremony.passphrase.label",
                &self.passphrase,
                "pairing-join-passphrase-input",
            ))
            .child(field(
                "ceremony.passphrase.repeat",
                &self.repeat,
                "pairing-join-passphrase-repeat",
            ))
            .child(
                v_flex()
                    .gap(space(1.))
                    .text_size(text_secondary())
                    .children((!typed.is_empty()).then(|| {
                        announced(
                            "pairing-join-code-strength",
                            Role::Status,
                            hint.clone(),
                            div().text_color(hint_color).child(hint.clone()),
                        )
                    }))
                    .children(mismatch.then(|| {
                        announced(
                            "pairing-join-code-mismatch",
                            Role::Alert,
                            tr("ceremony.code.mismatch"),
                            div().text_color(cx.theme().danger).child(tr("ceremony.code.mismatch")),
                        )
                    })),
            )
            .child(
                h_flex()
                    .justify_row_end()
                    .gap(space(2.))
                    .child(
                        Button::new("pairing-join-code-back")
                            .design_secondary(cx)
                            .design_label(tr("ceremony.back"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.back_to_invitation(window, cx);
                            })),
                    )
                    .child(
                        Button::new("pairing-join-submit")
                            .design_primary(cx)
                            .design_label(tr("pairing.joiner.link_button"))
                            .design_disabled(!ready, cx)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit_join(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_status_step(
        &self,
        step: StatusStep,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let body = tr(step.body_key);
        v_flex()
            .id(step.id)
            .test_support()
            .gap(space(3.))
            .child(self.heading(step.title_key, window, cx))
            .child(announced(
                "pairing-join-status-line",
                Role::Status,
                body.clone(),
                h_flex()
                    .gap(space(2.))
                    .items_center()
                    .text_size(text_secondary())
                    .text_color(cx.theme().muted_foreground)
                    .child(Spinner::new().small())
                    .child(div().flex_1().whitespace_normal().child(body)),
            ))
            .when(step.allow_cancel, |col| {
                col.child(
                    h_flex().justify_row_end().child(
                        Button::new("pairing-join-cancel")
                            .design_secondary(cx)
                            .design_label(tr("common.cancel"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.cancel_and_close(window, cx);
                            })),
                    ),
                )
            })
            .into_any_element()
    }

    fn render_verify_symbols_step(
        &self,
        peer_name: &str,
        symbols: &[SasSymbol],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        v_flex()
            .id("pairing-join-verify-symbols")
            .test_support()
            .gap(space(3.))
            .child(self.heading("pairing.joiner.compare_title", window, cx))
            .child(muted(tr_args("pairing.joiner.peer_device", &[("name", peer_name)]), cx))
            .child(sas_symbol_strip("pairing-join-sas-strip", symbols, cx))
            .child(muted(tr("pairing.joiner.compare_hint"), cx))
            .child(
                h_flex()
                    .justify_row_end()
                    .gap(space(2.))
                    .child(
                        Button::new("pairing-join-mismatch")
                            .design_secondary(cx)
                            .design_label(tr("pairing.joiner.symbols_different"))
                            .design_disabled(self.confirming_sas, cx)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm_sas(false, window, cx);
                            })),
                    )
                    .child(
                        Button::new("pairing-join-confirm-sas")
                            .design_primary(cx)
                            .loading(self.confirming_sas)
                            .design_label(tr("pairing.joiner.symbols_match"))
                            .design_disabled(self.confirming_sas, cx)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm_sas(true, window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_completed_step(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let text = tr("pairing.joiner.completed_body");
        v_flex()
            .id("pairing-join-completed")
            .test_support()
            .gap(space(3.))
            .child(self.heading("pairing.joiner.completed_title", window, cx))
            .child(announced(
                "pairing-join-completed-status",
                Role::Status,
                text.clone(),
                div().text_size(text_secondary()).text_color(cx.theme().success).child(text),
            ))
            .child(
                h_flex().justify_row_end().child(
                    Button::new("pairing-join-done")
                        .design_primary(cx)
                        .design_label(tr("common.close"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.cancel_and_close(window, cx);
                        })),
                ),
            )
            .into_any_element()
    }

    fn render_refused_step(
        &self,
        message_key: &'static str,
        can_retry: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let text = tr(message_key);
        v_flex()
            .id("pairing-join-refused")
            .test_support()
            .gap(space(3.))
            .child(self.heading("pairing.joiner.failed_title", window, cx))
            .child(announced(
                "pairing-join-refused-alert",
                Role::Alert,
                text.clone(),
                Alert::error("pairing-join-refused-box", text).small(),
            ))
            .child(
                h_flex()
                    .justify_row_end()
                    .gap(space(2.))
                    .child(
                        Button::new("pairing-join-refused-back")
                            .design_secondary(cx)
                            .design_label(tr("ceremony.back"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.cancel_and_close(window, cx);
                            })),
                    )
                    .when(can_retry, |row| {
                        row.child(
                            Button::new("pairing-join-retry")
                                .design_primary(cx)
                                .design_label(tr("entry.account.retry"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.retry(window, cx);
                                })),
                        )
                    }),
            )
            .into_any_element()
    }
}

impl Render for PairingJoinPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match &self.phase {
            JoinerPhase::EnterInvitation => self.render_invitation_step(window, cx),
            JoinerPhase::SetAccountCode => self.render_account_code_step(window, cx),
            JoinerPhase::Joining { .. } | JoinerPhase::Connecting { .. } => self
                .render_status_step(
                    StatusStep {
                        id: "pairing-join-connecting",
                        title_key: "pairing.joiner.title",
                        body_key: "pairing.joiner.connecting",
                        allow_cancel: true,
                    },
                    window,
                    cx,
                ),
            JoinerPhase::VerifySymbols { peer_name, symbols, .. } => {
                self.render_verify_symbols_step(peer_name, symbols, window, cx)
            }
            JoinerPhase::WaitingApproval { .. } => self.render_status_step(
                StatusStep {
                    id: "pairing-join-waiting-approval",
                    title_key: "pairing.joiner.waiting_approval_title",
                    body_key: "pairing.joiner.waiting_approval",
                    allow_cancel: true,
                },
                window,
                cx,
            ),
            JoinerPhase::Finishing { .. } => self.render_status_step(
                StatusStep {
                    id: "pairing-join-finishing",
                    title_key: "pairing.joiner.title",
                    body_key: "pairing.inviter.finishing",
                    allow_cancel: false,
                },
                window,
                cx,
            ),
            JoinerPhase::Completed { .. } => self.render_completed_step(window, cx),
            JoinerPhase::Refused { message_key, can_retry } => {
                self.render_refused_step(message_key, *can_retry, window, cx)
            }
        }
    }
}

#[derive(Clone, Copy)]
struct StatusStep {
    id: &'static str,
    title_key: &'static str,
    body_key: &'static str,
    allow_cancel: bool,
}

fn input_error_key(err: PairingInputError) -> &'static str {
    match err {
        PairingInputError::NotALinkCode => "pairing.joiner.invalid_code",
        PairingInputError::Expired => "pairing.error.expired_joiner",
        PairingInputError::AlreadyLinked => "pairing.joiner.already_linked",
    }
}

fn now_unix_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

async fn await_pairing_call(
    call: ramflux_desktop_sdk::PairingCall,
    cx: &mut AsyncWindowContext,
) -> Result<serde_json::Value, ramflux_desktop_sdk::bus::BusError> {
    loop {
        if let Some(answer) = call.poll() {
            return answer;
        }
        cx.background_executor().timer(Duration::from_millis(40)).await;
    }
}

async fn poll_loop(
    panel: gpui_kit::WeakEntity<PairingJoinPanel>,
    store: Entity<StoreHandle>,
    account_id: String,
    mut op_for_poll: Option<(String, u64)>,
    cx: &mut AsyncWindowContext,
) {
    let mut consecutive_errors: u8 = 0;
    loop {
        cx.background_executor().timer(STATUS_POLL).await;
        let still_active = panel.update(cx, |panel, _| panel.phase.is_active()).unwrap_or(false);
        if !still_active {
            break;
        }
        let Some((ref op_id, generation)) = op_for_poll else { break };
        let req = status_request(&account_id, op_id, generation);
        let maybe_call = store.read_with(cx, |s, _| s.call_pairing(req));
        let Some(call) = maybe_call else { break };
        let polled = await_pairing_call(call, cx).await;
        let cont = panel
            .update(cx, |panel, cx| {
                if !panel.phase.is_active() {
                    return false;
                }
                match polled {
                    Ok(val) => {
                        consecutive_errors = 0;
                        let parsed = PairingLocalResult::parse(&val);
                        if let Some(id) = parsed.operation_id.clone() {
                            op_for_poll = Some((id, parsed.generation.max(1)));
                        }
                        panel.phase.apply_result(&account_id, parsed);
                        if panel.phase.is_completed() {
                            panel.on_completed(&account_id, cx);
                            cx.notify();
                            return false;
                        }
                        cx.notify();
                        panel.phase.is_active()
                    }
                    Err(err) => {
                        let code = bus_error_code(&err);
                        if matches!(code, "Busy" | "PublicationPending" | "Offline")
                            && consecutive_errors < 15
                        {
                            consecutive_errors = consecutive_errors.saturating_add(1);
                            return true;
                        }
                        panel.phase = JoinerPhase::Refused {
                            message_key: refusal_message_key(code, false),
                            can_retry: true,
                        };
                        cx.notify();
                        false
                    }
                }
            })
            .unwrap_or(false);
        if !cont {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn joiner_phase_transitions_through_full_happy_path() {
        let mut phase = JoinerPhase::EnterInvitation;
        assert!(!phase.is_active());
        assert!(!phase.hides_cancel());

        phase = JoinerPhase::Joining {
            account_id: "acct-join-1".into(),
            fallback_op_id: Some("op-1".into()),
            expires_at: 9_999,
        };
        assert!(phase.is_active());
        assert_eq!(phase.cancellable_ceremony(), Some(("acct-join-1", "op-1", 1)));

        // Joining -> Connecting (`revealed`)
        let revealed = PairingLocalResult::parse(&json!({
            "schema": "ramflux.pairing.LocalResult.v2",
            "version": 2,
            "outcome": {
                "tag": "update",
                "value": {
                    "operation_id": "op-1",
                    "generation": 1,
                    "phase": "revealed",
                    "expires_at": 9_999
                }
            }
        }));
        phase.apply_result("acct-join-1", revealed);
        assert!(matches!(
            phase,
            JoinerPhase::Connecting { ref operation_id, generation: 1, .. } if operation_id == "op-1"
        ));

        // Connecting -> VerifySymbols (`sas_pending`)
        let sas = PairingLocalResult::parse(&json!({
            "schema": "ramflux.pairing.LocalResult.v2",
            "version": 2,
            "outcome": {
                "tag": "update",
                "value": {
                    "operation_id": "op-1",
                    "generation": 1,
                    "phase": "sas_pending",
                    "expires_at": 9_999,
                    "transcript_hash": "th-1",
                    "emoji_indices": [0, 1, 2, 3, 4, 5, 6],
                    "peer_name": "iPhone"
                }
            }
        }));
        phase.apply_result("acct-join-1", sas);
        match &phase {
            JoinerPhase::VerifySymbols { peer_name, symbols, transcript_hash, .. } => {
                assert_eq!(peer_name, "iPhone");
                assert_eq!(symbols.len(), 7);
                assert_eq!(transcript_hash, "th-1");
            }
            other => panic!("expected VerifySymbols, got {other:?}"),
        }

        // Own confirm moves to WaitingApproval; polling same sas_pending transcript stays WaitingApproval.
        phase = JoinerPhase::WaitingApproval {
            account_id: "acct-join-1".into(),
            operation_id: "op-1".into(),
            generation: 1,
            confirmed_transcript: "th-1".into(),
        };
        let same_sas = PairingLocalResult::parse(&json!({
            "phase": "sas_pending",
            "operation_id": "op-1",
            "generation": 1,
            "transcript_hash": "th-1",
            "emoji_indices": [0, 1, 2, 3, 4, 5, 6]
        }));
        phase.apply_result("acct-join-1", same_sas);
        assert!(matches!(phase, JoinerPhase::WaitingApproval { .. }));

        // Peer approved -> Finishing (`prepared` / `locally_installed`) hides Cancel.
        let finishing = PairingLocalResult::parse(&json!({
            "phase": "locally_installed",
            "operation_id": "op-1",
            "generation": 1
        }));
        phase.apply_result("acct-join-1", finishing);
        assert!(matches!(phase, JoinerPhase::Finishing { .. }));
        assert!(phase.hides_cancel(), "Cancel must be hidden during finalizing phases");
        assert!(phase.cancellable_ceremony().is_none());

        // Completed
        let completed = PairingLocalResult::parse(&json!({
            "phase": "completed",
            "operation_id": "op-1",
            "generation": 1,
            "peer_name": "iPhone"
        }));
        phase.apply_result("acct-join-1", completed);
        assert!(phase.is_completed());
        assert!(!phase.is_active());
    }

    #[test]
    fn joiner_phase_maps_refusals_and_terminal_cancellations() {
        let mut phase = JoinerPhase::Connecting {
            account_id: "acct-1".into(),
            operation_id: "op-1".into(),
            generation: 1,
        };
        let expired = PairingLocalResult::parse(&json!({
            "schema": "ramflux.pairing.LocalResult.v2",
            "version": 2,
            "outcome": { "tag": "error", "error": { "code": "Expired" } }
        }));
        phase.apply_result("acct-1", expired);
        assert_eq!(
            phase,
            JoinerPhase::Refused { message_key: "pairing.error.expired_joiner", can_retry: true }
        );

        let mut phase = JoinerPhase::WaitingApproval {
            account_id: "acct-1".into(),
            operation_id: "op-1".into(),
            generation: 1,
            confirmed_transcript: "th-1".into(),
        };
        let cancelled = PairingLocalResult::parse(&json!({
            "phase": "cancelled",
            "operation_id": "op-1",
            "generation": 1
        }));
        phase.apply_result("acct-1", cancelled);
        assert_eq!(
            phase,
            JoinerPhase::Refused {
                message_key: "pairing.joiner.cancelled_by_peer",
                can_retry: true
            }
        );

        let mut phase = JoinerPhase::WaitingApproval {
            account_id: "acct-1".into(),
            operation_id: "op-1".into(),
            generation: 1,
            confirmed_transcript: "th-1".into(),
        };
        let rejected = PairingLocalResult::parse(&json!({
            "phase": "rejected",
            "operation_id": "op-1",
            "generation": 1
        }));
        phase.apply_result("acct-1", rejected);
        assert_eq!(
            phase,
            JoinerPhase::Refused { message_key: "pairing.joiner.declined", can_retry: true }
        );
    }
}
