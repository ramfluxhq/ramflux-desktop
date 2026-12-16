// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Phone -> Desktop device pairing joiner flow (`device.pair.join_qr*` and
//! manual `device.pair.join` fallback, `JOINER-QR-RENDEZVOUS-CONTRACT-01` §3).
//!
//! ```text
//! Instant QR (primary):
//!   join_qr -> show QR + countdown + poll join_qr.status ->
//!   state == delivered -> device name + 6-digit account code ->
//!   join_qr.accept (attended CodeGate::arm_join_setup) ->
//!   compare 7 SAS symbols -> waiting for phone approval -> linked workspace
//!
//! Manual fallback:
//!   paste link code & name -> set 6-digit account code -> device.pair.join ->
//!   compare 7 SAS symbols -> waiting for phone approval -> linked workspace
//! ```
//!
//! Secret hygiene:
//! - The invitation link code and the 6-digit account code are entered only in
//!   masked `secret_field::no_copy` inputs, cleared immediately upon advancing
//!   or submitting.
//! - The parsed invitation token lives only in a zeroizing [`PairingCodeInput`]
//!   between Step 1 and Step 2, and is wiped on cancel, back, error, close, or
//!   drop.
//! - `device.pair.join` and `device.pair.join_qr.accept` pass the account code
//!   through the attended one-shot `CodeGate` (`action == "setup"`) on the
//!   bridge thread; neither the token nor the account code ever enters `Store`
//!   or logs.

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
    Render, Role, Subscription, Task, Window, div, px,
};
use ramflux_desktop_core::{
    AccountCodeProblem, AccountId, IntentKind, NodeId, SecretInput, check_account_code, methods,
};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, h_flex};
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary, text_subheading};
use ramflux_desktop_sdk::bus::BusError;
use ramflux_desktop_sdk::plan::pairing::{
    DEFAULT_NODE_ORIGIN, PairingCodeInput, PairingInputError, PairingLocalResult, RendezvousState,
    RendezvousStatus, STATUS_POLL, SasSymbol, account_status_probe_request, bus_error_code,
    busy_retry_delay, cancel_request, confirm_request, device_label, fresh_join_account_id,
    join_qr_accept_request, join_qr_cancel_request, join_qr_request, join_qr_status_request,
    join_request, normalize_node_origin, platform, sas_symbols, should_hide_cancel, status_request,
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

/// Joiner device-pairing ceremony state (`JOINER-QR-RENDEZVOUS-CONTRACT-01` §3
/// & `PAIR-01` §5 J1–J9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JoinerPhase {
    /// Instant-QR 1a: Opening a QR rendezvous slot (`device.pair.join_qr`).
    QrLoading { account_id: String, node_origin: String },
    /// Instant-QR 1b: Displaying the QR code and polling `device.pair.join_qr.status`.
    QrWaiting {
        account_id: String,
        rendezvous_id: String,
        qr_payload: String,
        node_origin: String,
        expires_at: u64,
    },
    /// Instant-QR 1c: QR slot expired or was cancelled before scan; user can refresh.
    QrExpired { node_origin: String },
    /// Instant-QR 1d: Failed to open or poll QR slot (including unsupported daemon).
    QrError { node_origin: String, message_key: &'static str, unsupported: bool },
    /// Instant-QR 2: Phone scanned (`state == "delivered"`); user names this
    /// computer and chooses a 6-digit local account code before accepting.
    QrDeliveredSetup {
        account_id: String,
        rendezvous_id: String,
        node_origin: String,
        expires_at: u64,
    },
    /// Instant-QR 3a: Submitting `device.pair.join_qr.accept` with attended code setup.
    Accepting { account_id: String, rendezvous_id: String, expires_at: u64 },
    /// Manual fallback Step 1: Enter/paste pairing link code and name this device.
    EnterInvitation,
    /// Manual fallback Step 2: Choose and confirm the 6-digit local account code.
    SetAccountCode,
    /// Manual fallback Step 3a: Waiting for `node.set_default` (if needed) or `device.pair.join`.
    Joining { account_id: String, fallback_op_id: Option<String>, expires_at: u64 },
    /// Shared Step 3b: Ceremony started (`invited` / `commitments` / `revealed`).
    Connecting { account_id: String, operation_id: String, generation: u64 },
    /// Shared Step 3c: `sas_pending` — compare 7 symbols with the primary device.
    VerifySymbols {
        account_id: String,
        operation_id: String,
        generation: u64,
        peer_name: String,
        symbols: Vec<SasSymbol>,
        transcript_hash: String,
    },
    /// Shared Step 4a: SAS confirmed locally; waiting for peer confirm & approval.
    WaitingApproval {
        account_id: String,
        operation_id: String,
        generation: u64,
        confirmed_transcript: String,
    },
    /// Shared Step 4b: Finalizing (`prepared`..=`locally_installed`); Cancel is hidden.
    Finishing { account_id: String, operation_id: String, generation: u64, phase: String },
    /// Shared Step 4c: `completed` — account linked; refreshing into workspace.
    Completed { account_id: String, peer_name: String },
    /// Terminal refusal, cancellation, or expiry.
    Refused { message_key: &'static str, can_retry: bool },
}

impl Default for JoinerPhase {
    fn default() -> Self {
        Self::QrLoading { account_id: String::new(), node_origin: DEFAULT_NODE_ORIGIN.to_owned() }
    }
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

    /// Whether a daemon-side pairing ceremony is actively running (post-join /
    /// post-accept, not yet terminal).
    #[must_use]
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Accepting { .. }
                | Self::Joining { .. }
                | Self::Connecting { .. }
                | Self::VerifySymbols { .. }
                | Self::WaitingApproval { .. }
                | Self::Finishing { .. }
        )
    }

    /// Whether the panel is displaying a live QR code and waiting for scan delivery.
    #[must_use]
    pub fn is_qr_waiting(&self) -> bool {
        matches!(self, Self::QrWaiting { .. })
    }

    /// Whether the ceremony completed successfully.
    #[must_use]
    pub fn is_completed(&self) -> bool {
        matches!(self, Self::Completed { .. })
    }

    /// Returns `(account_id, rendezvous_id)` for an active QR rendezvous slot
    /// that should be cancelled with `device.pair.join_qr.cancel` on teardown.
    #[must_use]
    pub fn active_rendezvous(&self) -> Option<(&str, &str)> {
        match self {
            Self::QrWaiting { account_id, rendezvous_id, .. }
            | Self::QrDeliveredSetup { account_id, rendezvous_id, .. }
            | Self::Accepting { account_id, rendezvous_id, .. } => {
                Some((account_id.as_str(), rendezvous_id.as_str()))
            }
            _ => None,
        }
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

    /// Returns the node origin associated with the current QR phase, if any.
    #[must_use]
    pub fn qr_node_origin(&self) -> Option<&str> {
        match self {
            Self::QrLoading { node_origin, .. }
            | Self::QrWaiting { node_origin, .. }
            | Self::QrExpired { node_origin }
            | Self::QrError { node_origin, .. }
            | Self::QrDeliveredSetup { node_origin, .. } => Some(node_origin.as_str()),
            _ => None,
        }
    }

    /// Applies the daemon's `device.pair.join_qr` response to [`Self::QrLoading`].
    pub fn apply_rendezvous_ready(&mut self, account_id: &str, result: PairingLocalResult) {
        let Self::QrLoading { node_origin, .. } = self else {
            return;
        };
        let fallback_origin = node_origin.clone();
        if let Some(code) = result.error_code.as_deref() {
            if code == "Expired" {
                *self = Self::QrExpired { node_origin: fallback_origin };
            } else {
                *self = Self::QrError {
                    node_origin: fallback_origin,
                    message_key: refusal_message_key(code, false),
                    unsupported: false,
                };
            }
            return;
        }
        if let Some(ready) = result.rendezvous {
            *self = Self::QrWaiting {
                account_id: account_id.to_owned(),
                rendezvous_id: ready.rendezvous_id,
                qr_payload: ready.qr_payload,
                node_origin: ready.node_origin,
                expires_at: ready.expires_at,
            };
        } else {
            *self = Self::QrError {
                node_origin: fallback_origin,
                message_key: "pairing.error.generic",
                unsupported: false,
            };
        }
    }

    /// Applies a `ramflux.pairing.RendezvousStatus.v2` update while in [`Self::QrWaiting`].
    pub fn apply_rendezvous_status(&mut self, status: RendezvousStatus) {
        let Self::QrWaiting { account_id, rendezvous_id, node_origin, expires_at, .. } = self
        else {
            return;
        };
        if status.rendezvous_id != *rendezvous_id {
            return;
        }
        match status.state {
            RendezvousState::Waiting => {
                *expires_at = status.expires_at;
            }
            RendezvousState::Delivered => {
                *self = Self::QrDeliveredSetup {
                    account_id: account_id.clone(),
                    rendezvous_id: rendezvous_id.clone(),
                    node_origin: node_origin.clone(),
                    expires_at: status.expires_at,
                };
            }
            RendezvousState::Expired | RendezvousState::Cancelled => {
                *self = Self::QrExpired { node_origin: node_origin.clone() };
            }
        }
    }

    /// Applies a bus error during `device.pair.join_qr` or `device.pair.join_qr.status`.
    pub fn apply_rendezvous_error(&mut self, error: &BusError) {
        let node_origin = self.qr_node_origin().unwrap_or(DEFAULT_NODE_ORIGIN).to_owned();
        if error.is_unknown_method() {
            *self = Self::QrError {
                node_origin,
                message_key: "pairing.joiner.qr_unsupported",
                unsupported: true,
            };
            return;
        }
        let code = bus_error_code(error);
        if code == "Expired" {
            *self = Self::QrExpired { node_origin };
        } else {
            *self = Self::QrError {
                node_origin,
                message_key: refusal_message_key(code, false),
                unsupported: false,
            };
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

/// Deferred pairing submission waiting for `node.set_default` to settle.
enum PendingNodeWork {
    ManualJoin {
        invitation: PairingCodeInput,
        account_code: SecretInput,
        device_name: String,
    },
    QrAccept {
        account_id: String,
        rendezvous_id: String,
        expires_at: u64,
        account_code: SecretInput,
        device_name: String,
    },
}

struct PendingNodeJoin {
    node: NodeId,
    failures_mark: (u64, u64),
    work: PendingNodeWork,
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
    /// Deferred join or QR accept waiting for `node.set_default` before submission.
    pending_node_join: Option<PendingNodeJoin>,
    /// QR rendezvous origin whose newly discovered node should be marked default
    /// as soon as it appears in the store (when not yet present at accept time).
    pending_post_pair_node_origin: Option<String>,
    /// Inline validation error shown on Step 1 when Continue is pressed or input fails.
    step1_error: Option<&'static str>,
    /// Active polling / join background task (aborted when replaced or dropped).
    task: Option<Task<()>>,
    /// In-flight confirm submission flag to prevent double clicks.
    confirming_sas: bool,
    /// Whether the user was in manual link-code mode before reaching a refusal.
    last_mode_manual: bool,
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
                InputEvent::PressEnter { .. } => {
                    if matches!(this.phase, JoinerPhase::EnterInvitation) {
                        this.continue_invitation(window, cx);
                    } else if matches!(this.phase, JoinerPhase::QrDeliveredSetup { .. }) {
                        this.submit_qr_accept(window, cx);
                    }
                }
                InputEvent::Change => {
                    this.step1_error = None;
                    cx.notify();
                }
                _ => {}
            }),
            cx.subscribe_in(&repeat, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    if matches!(this.phase, JoinerPhase::QrDeliveredSetup { .. }) {
                        this.submit_qr_accept(window, cx);
                    } else {
                        this.submit_join(window, cx);
                    }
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
            phase: JoinerPhase::default(),
            pending_invitation: None,
            pending_node_join: None,
            pending_post_pair_node_origin: None,
            step1_error: None,
            task: None,
            confirming_sas: false,
            last_mode_manual: false,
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

    /// Opens the panel fresh directly in the Instant-QR Rendezvous phase.
    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.send_cancel_if_active(cx);
        self.reset_state(window, cx);
        self.last_mode_manual = false;
        self.device_name.update(cx, |input, cx| input.set_value(device_label(), window, cx));
        self.start_qr_rendezvous(window, cx);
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
        self.pending_post_pair_node_origin = None;
        self.step1_error = None;
        self.confirming_sas = false;
        self.phase = JoinerPhase::default();
        self.clear_secret_inputs(window, cx);
    }

    fn send_cancel_if_active(&mut self, cx: &mut Context<Self>) {
        if self.phase.hides_cancel() {
            return;
        }
        if let Some((account_id, rendezvous_id)) = self.phase.active_rendezvous() {
            let req = join_qr_cancel_request(account_id, rendezvous_id);
            let _ = self.store.read(cx).call_pairing(req);
        }
        if let Some((account_id, op_id, generation)) = self.phase.cancellable_ceremony() {
            self.nonce = self.nonce.wrapping_add(1);
            let mutation_id = format!("desk-pair-join-cancel-{}-{}", now_unix_secs(), self.nonce);
            let req = cancel_request(account_id, mutation_id, op_id, generation);
            let _ = self.store.read(cx).call_pairing(req);
        }
    }

    fn resolve_qr_node_origin(&self, cx: &App) -> String {
        let handle = self.store.read(cx);
        let extract = |node: &ramflux_desktop_core::Node| -> Option<String> {
            node.discovery_url
                .as_deref()
                .and_then(normalize_node_origin)
                .or_else(|| node.endpoints.iter().find_map(|ep| normalize_node_origin(ep)))
        };
        for store in [handle.entry_store(), handle.store()] {
            if let Some(id) = self.node.as_ref()
                && let Some(origin) = store.node(id).and_then(extract)
            {
                return origin;
            }
            if let Some(origin) =
                store.nodes().find(|n| n.is_default && n.confirmed && n.enabled).and_then(extract)
            {
                return origin;
            }
            if let Some(origin) = store.nodes().find(|n| n.confirmed && n.enabled).and_then(extract)
            {
                return origin;
            }
        }
        DEFAULT_NODE_ORIGIN.to_owned()
    }

    /// Starts a fresh Instant-QR rendezvous slot via `device.pair.join_qr`.
    pub fn start_qr_rendezvous(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.task = None;
        self.pending_invitation = None;
        self.pending_node_join = None;
        self.pending_post_pair_node_origin = None;
        self.step1_error = None;
        self.confirming_sas = false;
        self.last_mode_manual = false;
        self.clear_secret_inputs(window, cx);

        let node_origin = self.resolve_qr_node_origin(cx);
        let Ok(account_id) = fresh_join_account_id() else {
            self.phase = JoinerPhase::QrError {
                node_origin,
                message_key: "pairing.error.generic",
                unsupported: false,
            };
            cx.notify();
            return;
        };
        self.phase = JoinerPhase::QrLoading {
            account_id: account_id.clone(),
            node_origin: node_origin.clone(),
        };
        let req = join_qr_request(&account_id, &node_origin);
        let Some(call) = self.store.read(cx).call_pairing(req) else {
            self.phase = JoinerPhase::QrError {
                node_origin,
                message_key: "pairing.joiner.qr_unavailable",
                unsupported: false,
            };
            cx.notify();
            return;
        };
        let store = self.store.clone();
        self.task = Some(cx.spawn_in(window, async move |panel, cx| {
            let answer = await_pairing_call(call, cx).await;
            let waiting_slot = panel
                .update(cx, |panel, cx| {
                    match answer {
                        Ok(val) => {
                            let parsed = PairingLocalResult::parse(&val);
                            panel.handle_rendezvous_ready(&account_id, parsed, cx);
                        }
                        Err(err) => {
                            panel.handle_rendezvous_error(&err, cx);
                        }
                    }
                    match &panel.phase {
                        JoinerPhase::QrWaiting { rendezvous_id, expires_at, .. } => {
                            Some((rendezvous_id.clone(), *expires_at))
                        }
                        _ => None,
                    }
                })
                .ok()
                .flatten();

            if let Some((rendezvous_id, expires_at)) = waiting_slot {
                qr_poll_loop(panel, store, account_id, rendezvous_id, expires_at, cx).await;
            }
        }));
        cx.notify();
    }

    /// Applies a `RendezvousStatus` update (from polling or a live daemon event),
    /// clearing secret fields and focusing the heading when transitioning into
    /// [`JoinerPhase::QrDeliveredSetup`].
    pub fn handle_rendezvous_status(
        &mut self,
        status: RendezvousStatus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was_delivered = matches!(self.phase, JoinerPhase::QrDeliveredSetup { .. });
        self.phase.apply_rendezvous_status(status);
        if !was_delivered && matches!(self.phase, JoinerPhase::QrDeliveredSetup { .. }) {
            self.step1_error = None;
            self.clear_secret_inputs(window, cx);
            window.focus(&self.heading_focus, cx);
        }
        cx.notify();
    }

    /// Applies a `device.pair.join_qr` result to [`JoinerPhase::QrLoading`].
    pub fn handle_rendezvous_ready(
        &mut self,
        account_id: &str,
        result: PairingLocalResult,
        cx: &mut Context<Self>,
    ) {
        self.phase.apply_rendezvous_ready(account_id, result);
        if self.phase.is_qr_waiting() {
            // Refresh the daemon snapshot (including `node.list`) so any node
            // newly discovered by `device.pair.join_qr` is visible before accept.
            self.store.read(cx).refresh_daemon();
        }
        cx.notify();
    }

    /// Applies a bus error during QR rendezvous setup or polling.
    pub fn handle_rendezvous_error(&mut self, error: &BusError, cx: &mut Context<Self>) {
        self.phase.apply_rendezvous_error(error);
        cx.notify();
    }

    /// Cancels any active rendezvous slot and requests a fresh QR code.
    pub fn refresh_qr(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.send_cancel_if_active(cx);
        self.start_qr_rendezvous(window, cx);
    }

    /// Cancels any active QR rendezvous slot and switches to the manual
    /// `ramflux-pair-v2:` link-code paste fallback.
    pub fn switch_to_manual(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.send_cancel_if_active(cx);
        self.task = None;
        self.pending_invitation = None;
        self.pending_node_join = None;
        self.pending_post_pair_node_origin = None;
        self.step1_error = None;
        self.confirming_sas = false;
        self.last_mode_manual = true;
        self.clear_secret_inputs(window, cx);
        self.phase = JoinerPhase::EnterInvitation;
        window.focus(&self.heading_focus, cx);
        cx.notify();
    }

    /// Switches from the manual link-code fallback back to the Instant-QR flow.
    pub fn switch_to_qr(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.send_cancel_if_active(cx);
        self.start_qr_rendezvous(window, cx);
        window.focus(&self.heading_focus, cx);
        cx.notify();
    }

    /// Submits `device.pair.join_qr.accept` after the phone scanned the QR code
    /// (`state == "delivered"`), ensuring the rendezvous node is selected as the
    /// daemon's default node before arming `CodeGate::arm_join_setup` with the
    /// user's chosen 6-digit account code.
    pub fn submit_qr_accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let JoinerPhase::QrDeliveredSetup { account_id, rendezvous_id, node_origin, expires_at } =
            &self.phase
        else {
            return;
        };
        let raw_name = self.device_name.read(cx).value().to_string();
        let Some(device_name) = valid_device_name(&raw_name) else {
            self.step1_error = Some("pairing.joiner.invalid_device_name");
            cx.notify();
            return;
        };
        let typed = self.passphrase.read(cx).value();
        let repeated = self.repeat.read(cx).value();
        if check_account_code(&typed).is_err() || typed != repeated {
            return;
        }
        let account_code = SecretInput::new(typed.to_string());
        drop(typed);
        drop(repeated);
        let (account_id, rendezvous_id, node_origin, expires_at) =
            (account_id.clone(), rendezvous_id.clone(), node_origin.clone(), *expires_at);
        self.step1_error = None;
        self.clear_secret_inputs(window, cx);

        if let Some(node_id) = self.resolve_node_for_origin(&node_origin, cx) {
            let handle = self.store.read(cx);
            let is_default = handle.store().node(&node_id).is_some_and(|known| known.is_default)
                || handle.entry_store().node(&node_id).is_some_and(|known| known.is_default);
            if is_default {
                self.pending_post_pair_node_origin = None;
                self.launch_qr_accept(
                    account_id,
                    rendezvous_id,
                    expires_at,
                    account_code,
                    device_name,
                    window,
                    cx,
                );
            } else {
                let failures_mark =
                    (handle.store().failures_total(), handle.entry_store().failures_total());
                self.pending_node_join = Some(PendingNodeJoin {
                    node: node_id.clone(),
                    failures_mark,
                    work: PendingNodeWork::QrAccept {
                        account_id: account_id.clone(),
                        rendezvous_id: rendezvous_id.clone(),
                        expires_at,
                        account_code,
                        device_name,
                    },
                });
                self.phase = JoinerPhase::Accepting { account_id, rendezvous_id, expires_at };
                let result = self.root.update(cx, |root, cx| {
                    root.submit_secret(IntentKind::SetDefaultNode { node_id }, window, cx)
                });
                if !result.starts_with("submitted") {
                    self.pending_node_join = None;
                    self.phase = JoinerPhase::Refused {
                        message_key: "pairing.error.generic",
                        can_retry: true,
                    };
                }
                cx.notify();
            }
        } else {
            // Node may have been newly discovered by `device.pair.join_qr` and
            // not yet listed in the store: proceed with accept and ensure the
            // node is marked default as soon as `node.list` delivers it.
            self.pending_post_pair_node_origin = Some(node_origin);
            self.launch_qr_accept(
                account_id,
                rendezvous_id,
                expires_at,
                account_code,
                device_name,
                window,
                cx,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn launch_qr_accept(
        &mut self,
        account_id: String,
        rendezvous_id: String,
        expires_at: u64,
        account_code: SecretInput,
        device_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let req = join_qr_accept_request(
            &account_id,
            &rendezvous_id,
            &device_name,
            Some(device_label()),
            Some(platform()),
        );
        self.phase = JoinerPhase::Accepting {
            account_id: account_id.clone(),
            rendezvous_id: rendezvous_id.clone(),
            expires_at,
        };
        let Some(accept_call) = self.store.read(cx).call_pairing_join(req, account_code) else {
            self.phase =
                JoinerPhase::Refused { message_key: "pairing.error.generic", can_retry: true };
            cx.notify();
            return;
        };
        let store = self.store.clone();
        self.task = Some(cx.spawn_in(window, async move |panel, cx| {
            let answer = await_pairing_call(accept_call, cx).await;
            let mut op_for_poll: Option<(String, u64)> = None;
            let action = panel
                .update_in(cx, |panel, window, cx| match answer {
                    Ok(val) => {
                        let parsed = PairingLocalResult::parse(&val);
                        if let Some(id) = parsed.operation_id.clone() {
                            op_for_poll = Some((id, parsed.generation.max(1)));
                        }
                        panel.phase.apply_result(&account_id, parsed);
                        if panel.phase.is_completed() {
                            let wait_open = panel.prepare_completed(&account_id, window, cx);
                            cx.notify();
                            return if wait_open {
                                PollAction::Completed
                            } else {
                                PollAction::Stop
                            };
                        }
                        let active = panel.phase.is_active();
                        cx.notify();
                        if active { PollAction::Continue } else { PollAction::Stop }
                    }
                    Err(err) => {
                        let code = bus_error_code(&err);
                        panel.phase = JoinerPhase::Refused {
                            message_key: refusal_message_key(code, false),
                            can_retry: true,
                        };
                        cx.notify();
                        PollAction::Stop
                    }
                })
                .unwrap_or(PollAction::Stop);

            match action {
                PollAction::Continue => {
                    poll_loop(panel, store, account_id, op_for_poll, cx).await;
                }
                PollAction::Completed => {
                    finish_completed_refresh(panel, store, account_id, cx).await;
                }
                PollAction::Stop => {}
            }
        }));
        cx.notify();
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

        let handle = self.store.read(cx);
        let is_default = handle.store().node(&node_id).is_some_and(|known| known.is_default)
            || handle.entry_store().node(&node_id).is_some_and(|known| known.is_default);
        if is_default {
            self.launch_join(invitation, account_code, device_name, window, cx);
        } else {
            let failures_mark =
                (handle.store().failures_total(), handle.entry_store().failures_total());
            let fallback_op_id = invitation.request_id.clone();
            let expires_at = invitation.expires_at;
            self.pending_node_join = Some(PendingNodeJoin {
                node: node_id.clone(),
                failures_mark,
                work: PendingNodeWork::ManualJoin { invitation, account_code, device_name },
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

    fn resolve_node_for_origin(&self, node_origin: &str, cx: &App) -> Option<NodeId> {
        let handle = self.store.read(cx);
        for store in [handle.store(), handle.entry_store()] {
            if let Some(matched) = store
                .nodes()
                .find(|n| n.confirmed && n.enabled && node_matches_origin(n, node_origin))
            {
                return Some(matched.id.clone());
            }
            if let Some(id) = self.node.as_ref()
                && let Some(node) = store.node(id)
                && node.confirmed
                && node.enabled
                && node.discovery_url.is_none()
                && node.endpoints.is_empty()
            {
                return Some(node.id.clone());
            }
        }
        None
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
        if let Some(ref pending) = self.pending_node_join {
            let handle = self.store.read(cx);
            let node_set = handle.store().node(&pending.node).is_some_and(|n| n.is_default)
                || handle.entry_store().node(&pending.node).is_some_and(|n| n.is_default);
            let node_failed = handle
                .store()
                .failures_since(pending.failures_mark.0)
                .iter()
                .chain(handle.entry_store().failures_since(pending.failures_mark.1).iter())
                .any(|f| f.method == methods::NODE_SET_DEFAULT);
            if node_set {
                if let Some(pending) = self.pending_node_join.take() {
                    match pending.work {
                        PendingNodeWork::ManualJoin { invitation, account_code, device_name } => {
                            self.launch_join(invitation, account_code, device_name, window, cx);
                        }
                        PendingNodeWork::QrAccept {
                            account_id,
                            rendezvous_id,
                            expires_at,
                            account_code,
                            device_name,
                        } => {
                            self.launch_qr_accept(
                                account_id,
                                rendezvous_id,
                                expires_at,
                                account_code,
                                device_name,
                                window,
                                cx,
                            );
                        }
                    }
                }
            } else if node_failed {
                self.pending_node_join = None;
                self.phase =
                    JoinerPhase::Refused { message_key: "pairing.error.generic", can_retry: true };
                cx.notify();
            }
        }
        self.ensure_post_pair_default_node(window, cx);
    }

    fn ensure_post_pair_default_node(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(origin) = self.pending_post_pair_node_origin.clone() else {
            return;
        };
        let has_default = {
            let handle = self.store.read(cx);
            [handle.store(), handle.entry_store()]
                .into_iter()
                .any(|s| s.nodes().any(|n| n.confirmed && n.enabled && n.is_default))
        };
        if has_default {
            self.pending_post_pair_node_origin = None;
            return;
        }
        let Some(node_id) = self.resolve_node_for_origin(&origin, cx) else {
            return;
        };
        let result = self.root.update(cx, |root, cx| {
            root.submit_secret(IntentKind::SetDefaultNode { node_id }, window, cx)
        });
        if result.starts_with("submitted") {
            self.pending_post_pair_node_origin = None;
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
            let action = panel
                .update_in(cx, |panel, window, cx| match answer {
                    Ok(val) => {
                        let parsed = PairingLocalResult::parse(&val);
                        if let Some(id) = parsed.operation_id.clone().or(fallback_op_id.clone()) {
                            op_for_poll = Some((id, parsed.generation.max(1)));
                        }
                        panel.phase.apply_result(&account_id, parsed);
                        if panel.phase.is_completed() {
                            let wait_open = panel.prepare_completed(&account_id, window, cx);
                            cx.notify();
                            return if wait_open {
                                PollAction::Completed
                            } else {
                                PollAction::Stop
                            };
                        }
                        let active = panel.phase.is_active();
                        cx.notify();
                        if active { PollAction::Continue } else { PollAction::Stop }
                    }
                    Err(err) => {
                        let code = bus_error_code(&err);
                        panel.phase = JoinerPhase::Refused {
                            message_key: refusal_message_key(code, false),
                            can_retry: true,
                        };
                        cx.notify();
                        PollAction::Stop
                    }
                })
                .unwrap_or(PollAction::Stop);

            match action {
                PollAction::Continue => {
                    poll_loop(panel, store, account_id, op_for_poll, cx).await;
                }
                PollAction::Completed => {
                    finish_completed_refresh(panel, store, account_id, cx).await;
                }
                PollAction::Stop => {}
            }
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

            let action = panel
                .update_in(cx, |panel, window, cx| {
                    panel.confirming_sas = false;
                    if !matches {
                        panel.phase = JoinerPhase::Refused {
                            message_key: "pairing.error.sas_mismatch",
                            can_retry: true,
                        };
                        cx.notify();
                        return PollAction::Stop;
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
                                let wait_open = panel.prepare_completed(&account_id, window, cx);
                                cx.notify();
                                return if wait_open {
                                    PollAction::Completed
                                } else {
                                    PollAction::Stop
                                };
                            }
                            let active = panel.phase.is_active();
                            cx.notify();
                            if active { PollAction::Continue } else { PollAction::Stop }
                        }
                        Err(err) => {
                            let code = bus_error_code(&err);
                            panel.phase = JoinerPhase::Refused {
                                message_key: refusal_message_key(code, false),
                                can_retry: true,
                            };
                            cx.notify();
                            PollAction::Stop
                        }
                    }
                })
                .unwrap_or(PollAction::Stop);

            match action {
                PollAction::Continue => {
                    poll_loop(panel, store, account_id, Some((op_id, generation)), cx).await;
                }
                PollAction::Completed => {
                    finish_completed_refresh(panel, store, account_id, cx).await;
                }
                PollAction::Stop => {}
            }
        }));
        cx.notify();
    }

    fn prepare_completed(
        &mut self,
        account_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.ensure_post_pair_default_node(window, cx);
        let id = AccountId::new(account_id);
        let is_live = self.store.read(cx).is_live();
        self.store.update(cx, |handle, _| {
            handle.prefer_account(id);
            if !is_live {
                handle.refresh_daemon();
            }
        });
        if !is_live {
            self.task = None;
        }
        is_live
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

    /// Resets from a refusal screen back to the active pairing mode (Instant QR
    /// by default, or manual link code if the user switched to manual).
    pub fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let manual = self.last_mode_manual;
        self.reset_state(window, cx);
        if manual {
            self.last_mode_manual = true;
            self.phase = JoinerPhase::EnterInvitation;
        } else {
            self.start_qr_rendezvous(window, cx);
        }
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

    fn render_qr_step(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let node_origin = self.phase.qr_node_origin().unwrap_or(DEFAULT_NODE_ORIGIN);
        let node_label = tr_args("ceremony.name.node", &[("node", node_origin)]);
        let (stage_id, unsupported_daemon, center_body): (&'static str, bool, AnyElement) =
            match &self.phase {
                JoinerPhase::QrLoading { .. } => (
                    "pairing-join-qr-loading",
                    false,
                    v_flex()
                        .id("pairing-join-qr-card")
                        .test_support()
                        .size(px(240.0))
                        .items_center()
                        .justify_center()
                        .gap(space(2.))
                        .rounded(px(12.0))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.secondary)
                        .p(space(4.))
                        .child(Spinner::new().small())
                        .child(
                            div()
                                .text_size(text_secondary())
                                .text_color(theme.muted_foreground)
                                .child(tr("pairing.joiner.qr_loading")),
                        )
                        .into_any_element(),
                ),
                JoinerPhase::QrWaiting { qr_payload, expires_at, .. } => {
                    let remaining = expires_at.saturating_sub(now_unix_secs());
                    let mins = remaining / 60;
                    let secs = remaining % 60;
                    let countdown = tr_args(
                        "pairing.inviter.expires_in",
                        &[("time", &format!("{mins}:{secs:02}"))],
                    );
                    let waiting_text = tr("pairing.joiner.qr_waiting");
                    (
                        "pairing-join-qr-waiting",
                        false,
                        v_flex()
                            .items_center()
                            .gap(space(3.))
                            .child(
                                div()
                                    .id("pairing-join-qr-frame")
                                    .test_support()
                                    .size(px(240.0))
                                    .rounded(px(12.0))
                                    .overflow_hidden()
                                    .border_1()
                                    .border_color(theme.border)
                                    .children(crate::qr::render(
                                        "pairing-join-qr-code",
                                        qr_payload,
                                        tr("pairing.qr_label"),
                                    )),
                            )
                            .child(
                                div()
                                    .id("pairing-join-qr-countdown")
                                    .test_support()
                                    .text_size(text_caption())
                                    .text_color(theme.muted_foreground)
                                    .child(countdown),
                            )
                            .child(announced(
                                "pairing-join-qr-status",
                                Role::Status,
                                waiting_text.clone(),
                                h_flex()
                                    .items_center()
                                    .gap(space(2.))
                                    .text_size(text_secondary())
                                    .text_color(theme.muted_foreground)
                                    .child(Spinner::new().small())
                                    .child(waiting_text),
                            ))
                            .into_any_element(),
                    )
                }
                JoinerPhase::QrExpired { .. } => {
                    let expired_text = tr("pairing.joiner.qr_expired");
                    (
                        "pairing-join-qr-expired",
                        false,
                        v_flex()
                            .w_full()
                            .items_center()
                            .gap(space(3.))
                            .child(announced(
                                "pairing-join-qr-expired-alert",
                                Role::Alert,
                                expired_text.clone(),
                                Alert::warning("pairing-join-qr-expired-box", expired_text).small(),
                            ))
                            .child(
                                Button::new("pairing-join-qr-refresh")
                                    .design_primary(cx)
                                    .design_label(tr("pairing.joiner.qr_refresh"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.refresh_qr(window, cx);
                                    })),
                            )
                            .into_any_element(),
                    )
                }
                JoinerPhase::QrError { message_key, unsupported, .. } => {
                    let err_text = tr(message_key);
                    let unsupported = *unsupported;
                    let primary_action = if unsupported {
                        Button::new("pairing-join-switch-manual")
                            .design_primary(cx)
                            .design_label(tr("pairing.joiner.enter_code_manually"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.switch_to_manual(window, cx);
                            }))
                    } else {
                        Button::new("pairing-join-qr-refresh")
                            .design_primary(cx)
                            .design_label(tr("pairing.joiner.qr_refresh"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.refresh_qr(window, cx);
                            }))
                    };
                    (
                        "pairing-join-qr-error",
                        unsupported,
                        v_flex()
                            .w_full()
                            .items_center()
                            .gap(space(3.))
                            .child(announced(
                                "pairing-join-qr-error-alert",
                                Role::Alert,
                                err_text.clone(),
                                Alert::error("pairing-join-qr-error-box", err_text).small(),
                            ))
                            .child(primary_action)
                            .into_any_element(),
                    )
                }
                _ => ("pairing-join-qr-loading", false, div().into_any_element()),
            };

        v_flex()
            .id(stage_id)
            .test_support()
            .gap(space(3.))
            .child(self.heading("pairing.joiner.title", window, cx))
            .child(muted(tr("pairing.joiner.qr_instructions"), cx))
            .child(announced(
                "pairing-join-qr-node",
                Role::Status,
                node_label.clone(),
                muted(node_label, cx),
            ))
            .child(v_flex().w_full().items_center().py(space(2.)).child(center_body))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(space(2.))
                    .child(if unsupported_daemon {
                        div().into_any_element()
                    } else {
                        Button::new("pairing-join-switch-manual")
                            .design_text(cx)
                            .design_label(tr("pairing.joiner.enter_code_manually"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.switch_to_manual(window, cx);
                            }))
                            .into_any_element()
                    })
                    .child(
                        Button::new("pairing-join-back")
                            .design_secondary(cx)
                            .design_label(tr("ceremony.back"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.cancel_and_close(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_qr_delivered_setup_step(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name_ok = valid_device_name(self.device_name.read(cx).value().as_ref()).is_some();
        let typed = self.passphrase.read(cx).value();
        let repeated = self.repeat.read(cx).value();
        let problem = check_account_code(&typed).err();
        let mismatch = !repeated.is_empty() && repeated != typed;
        let ready = name_ok && problem.is_none() && repeated == typed;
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
            .id("pairing-join-qr-delivered-setup")
            .test_support()
            .gap(space(3.))
            .child(self.heading("pairing.joiner.qr_scanned_title", window, cx))
            .child(muted(tr("pairing.joiner.qr_scanned_help"), cx))
            .child(
                v_flex()
                    .gap(space(1.))
                    .child(muted(tr("pairing.joiner.device_name_label"), cx))
                    .child(
                        Input::new(&self.device_name)
                            .id("pairing-join-device-name")
                            .aria_label(tr("pairing.joiner.device_name_label")),
                    )
                    .children((!name_ok || self.step1_error.is_some()).then(|| {
                        let key = self.step1_error.unwrap_or("pairing.joiner.invalid_device_name");
                        announced(
                            "pairing-join-device-name-error",
                            Role::Alert,
                            tr(key),
                            div()
                                .text_size(text_secondary())
                                .text_color(cx.theme().danger)
                                .child(tr(key)),
                        )
                    })),
            )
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
                        Button::new("pairing-join-qr-setup-cancel")
                            .design_secondary(cx)
                            .design_label(tr("common.cancel"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.cancel_and_close(window, cx);
                            })),
                    )
                    .child(
                        Button::new("pairing-join-submit")
                            .design_primary(cx)
                            .design_label(tr("pairing.joiner.link_button"))
                            .design_disabled(!ready, cx)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit_qr_accept(window, cx);
                            })),
                    ),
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
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(space(2.))
                    .child(
                        Button::new("pairing-join-switch-qr")
                            .design_text(cx)
                            .design_label(tr("pairing.joiner.scan_qr_instead"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.switch_to_qr(window, cx);
                            })),
                    )
                    .child(
                        h_flex()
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
            JoinerPhase::QrLoading { .. }
            | JoinerPhase::QrWaiting { .. }
            | JoinerPhase::QrExpired { .. }
            | JoinerPhase::QrError { .. } => self.render_qr_step(window, cx),
            JoinerPhase::QrDeliveredSetup { .. } => self.render_qr_delivered_setup_step(window, cx),
            JoinerPhase::EnterInvitation => self.render_invitation_step(window, cx),
            JoinerPhase::SetAccountCode => self.render_account_code_step(window, cx),
            JoinerPhase::Accepting { .. }
            | JoinerPhase::Joining { .. }
            | JoinerPhase::Connecting { .. } => self.render_status_step(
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum PollAction {
    Continue,
    Completed,
    Stop,
}

/// Maximum probes waiting for a newly paired account to finish opening on the
/// daemon before triggering `RefreshDaemon` (~1 s total).
const ACCOUNT_OPEN_MAX_PROBES: u8 = 20;
const ACCOUNT_OPEN_PROBE_INTERVAL: Duration = Duration::from_millis(50);

fn is_account_not_open(error: &BusError) -> bool {
    matches!(
        error,
        BusError::Daemon { code, message, .. }
            if code == "AccountNotOpen"
                || message.to_ascii_lowercase().contains("account not open")
    )
}

fn canonical_origin(raw: &str) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    let normalized = normalize_node_origin(&lower)?;
    let stripped = normalized
        .strip_prefix("https://")
        .and_then(|host| host.strip_suffix(":443").map(|h| format!("https://{h}")))
        .or_else(|| {
            normalized
                .strip_prefix("http://")
                .and_then(|host| host.strip_suffix(":80").map(|h| format!("http://{h}")))
        })
        .unwrap_or(normalized);
    Some(stripped)
}

fn node_matches_origin(node: &ramflux_desktop_core::Node, target_origin: &str) -> bool {
    let Some(target) = canonical_origin(target_origin) else {
        return false;
    };
    node.discovery_url.as_deref().and_then(canonical_origin).as_deref() == Some(target.as_str())
        || node.endpoints.iter().any(|ep| canonical_origin(ep).as_deref() == Some(target.as_str()))
}

async fn finish_completed_refresh(
    panel: gpui_kit::WeakEntity<PairingJoinPanel>,
    store: Entity<StoreHandle>,
    account_id: String,
    cx: &mut AsyncWindowContext,
) {
    // Wait briefly until `account.status` stops reporting `AccountNotOpen` so
    // `RefreshDaemon` does not trigger an account snapshot burst 15 ms before
    // the newly enrolled account finishes opening on the daemon.
    for attempt in 0..ACCOUNT_OPEN_MAX_PROBES {
        if attempt > 0 {
            cx.background_executor().timer(ACCOUNT_OPEN_PROBE_INTERVAL).await;
        }
        let req = account_status_probe_request(&account_id);
        let maybe_call = store.read_with(cx, |s, _| s.call_pairing(req));
        let Some(call) = maybe_call else { break };
        match await_pairing_call(call, cx).await {
            Ok(_) => break,
            Err(ref err) if is_account_not_open(err) => continue,
            Err(_) => break,
        }
    }
    store.read_with(cx, |handle, _| handle.refresh_daemon());
    let _ = panel.update(cx, |panel, _| {
        panel.task = None;
    });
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

async fn qr_poll_loop(
    panel: gpui_kit::WeakEntity<PairingJoinPanel>,
    store: Entity<StoreHandle>,
    account_id: String,
    rendezvous_id: String,
    mut current_expires_at: u64,
    cx: &mut AsyncWindowContext,
) {
    let mut consecutive_errors: u8 = 0;
    let mut tick: u64 = 0;
    let poll_every_secs = STATUS_POLL.as_secs().max(1);
    loop {
        cx.background_executor().timer(Duration::from_secs(1)).await;
        tick = tick.wrapping_add(1);

        let still_waiting = panel
            .update(cx, |panel, cx| {
                let Some((active_acct, active_rid)) = panel.phase.active_rendezvous() else {
                    return false;
                };
                if !panel.phase.is_qr_waiting()
                    || active_acct != account_id
                    || active_rid != rendezvous_id
                {
                    return false;
                }
                if now_unix_secs() >= current_expires_at {
                    let node_origin =
                        panel.phase.qr_node_origin().unwrap_or(DEFAULT_NODE_ORIGIN).to_owned();
                    let cancel = join_qr_cancel_request(&account_id, &rendezvous_id);
                    let _ = panel.store.read(cx).call_pairing(cancel);
                    panel.phase = JoinerPhase::QrExpired { node_origin };
                    cx.notify();
                    return false;
                }
                cx.notify();
                true
            })
            .unwrap_or(false);
        if !still_waiting {
            break;
        }
        if !tick.is_multiple_of(poll_every_secs) {
            continue;
        }

        let req = join_qr_status_request(&account_id, &rendezvous_id);
        let maybe_call = store.read_with(cx, |s, _| s.call_pairing(req));
        let Some(call) = maybe_call else { break };
        let polled = await_pairing_call(call, cx).await;
        let cont = panel
            .update_in(cx, |panel, window, cx| {
                if !panel.phase.is_qr_waiting() {
                    return false;
                }
                match polled {
                    Ok(val) => {
                        let parsed = PairingLocalResult::parse(&val);
                        if let Some(code) = parsed.error_code.as_deref() {
                            if code == "Expired" {
                                let node_origin = panel
                                    .phase
                                    .qr_node_origin()
                                    .unwrap_or(DEFAULT_NODE_ORIGIN)
                                    .to_owned();
                                panel.phase = JoinerPhase::QrExpired { node_origin };
                                cx.notify();
                                return false;
                            }
                            if matches!(code, "Busy" | "PublicationPending" | "Offline")
                                && consecutive_errors < 15
                            {
                                consecutive_errors = consecutive_errors.saturating_add(1);
                                return true;
                            }
                            let node_origin = panel
                                .phase
                                .qr_node_origin()
                                .unwrap_or(DEFAULT_NODE_ORIGIN)
                                .to_owned();
                            panel.phase = JoinerPhase::QrError {
                                node_origin,
                                message_key: refusal_message_key(code, false),
                                unsupported: false,
                            };
                            cx.notify();
                            return false;
                        }
                        if let Some(status) = parsed.rendezvous_status {
                            consecutive_errors = 0;
                            current_expires_at = status.expires_at;
                            panel.handle_rendezvous_status(status, window, cx);
                            return panel.phase.is_qr_waiting();
                        }
                        true
                    }
                    Err(err) => {
                        if err.is_unknown_method() {
                            panel.handle_rendezvous_error(&err, cx);
                            return false;
                        }
                        let code = bus_error_code(&err);
                        if matches!(code, "Busy" | "PublicationPending" | "Offline")
                            && consecutive_errors < 15
                        {
                            consecutive_errors = consecutive_errors.saturating_add(1);
                            return true;
                        }
                        panel.handle_rendezvous_error(&err, cx);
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
        let action = panel
            .update_in(cx, |panel, window, cx| {
                if !panel.phase.is_active() {
                    return PollAction::Stop;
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
                            let wait_open = panel.prepare_completed(&account_id, window, cx);
                            cx.notify();
                            return if wait_open {
                                PollAction::Completed
                            } else {
                                PollAction::Stop
                            };
                        }
                        cx.notify();
                        if panel.phase.is_active() {
                            PollAction::Continue
                        } else {
                            PollAction::Stop
                        }
                    }
                    Err(err) => {
                        let code = bus_error_code(&err);
                        if matches!(code, "Busy" | "PublicationPending" | "Offline")
                            && consecutive_errors < 15
                        {
                            consecutive_errors = consecutive_errors.saturating_add(1);
                            return PollAction::Continue;
                        }
                        panel.phase = JoinerPhase::Refused {
                            message_key: refusal_message_key(code, false),
                            can_retry: true,
                        };
                        cx.notify();
                        PollAction::Stop
                    }
                }
            })
            .unwrap_or(PollAction::Stop);
        match action {
            PollAction::Continue => {}
            PollAction::Completed => {
                finish_completed_refresh(panel, store, account_id, cx).await;
                break;
            }
            PollAction::Stop => break,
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

    #[test]
    fn instant_qr_state_machine_flows_from_loading_to_completed() {
        let mut phase = JoinerPhase::QrLoading {
            account_id: "acct-qr-1".into(),
            node_origin: "https://node.ramflux.org".into(),
        };
        assert!(!phase.is_qr_waiting());
        assert!(phase.active_rendezvous().is_none());

        // QrLoading -> QrWaiting
        let ready = PairingLocalResult::parse(&json!({
            "schema": "ramflux.pairing.LocalResult.v2",
            "version": 2,
            "outcome": {
                "tag": "rendezvous",
                "value": {
                    "schema": "ramflux.pairing.RendezvousReady.v2",
                    "version": 2,
                    "rendezvous_id": "rid-1",
                    "qr_payload": "ramflux-pair-qr-v2:eyJ2IjoyfQ",
                    "node_origin": "https://node.ramflux.org",
                    "expires_at": 1_800_000_000_u64
                }
            }
        }));
        phase.apply_rendezvous_ready("acct-qr-1", ready);
        assert!(phase.is_qr_waiting());
        assert_eq!(phase.active_rendezvous(), Some(("acct-qr-1", "rid-1")));

        // Waiting status updates expires_at and ignores mismatched rendezvous_id.
        phase.apply_rendezvous_status(RendezvousStatus {
            rendezvous_id: "rid-other".into(),
            state: RendezvousState::Delivered,
            expires_at: 1_800_000_100,
        });
        assert!(phase.is_qr_waiting());

        phase.apply_rendezvous_status(RendezvousStatus {
            rendezvous_id: "rid-1".into(),
            state: RendezvousState::Waiting,
            expires_at: 1_800_000_050,
        });
        assert!(matches!(phase, JoinerPhase::QrWaiting { expires_at: 1_800_000_050, .. }));

        // Phone scanned -> delivered -> QrDeliveredSetup
        phase.apply_rendezvous_status(RendezvousStatus {
            rendezvous_id: "rid-1".into(),
            state: RendezvousState::Delivered,
            expires_at: 1_800_000_050,
        });
        assert!(matches!(
            phase,
            JoinerPhase::QrDeliveredSetup { ref account_id, ref rendezvous_id, .. }
                if account_id == "acct-qr-1" && rendezvous_id == "rid-1"
        ));
        assert_eq!(phase.active_rendezvous(), Some(("acct-qr-1", "rid-1")));

        // Submitting accept -> Accepting (still cancellable via rendezvous_id until op_id arrives)
        phase = JoinerPhase::Accepting {
            account_id: "acct-qr-1".into(),
            rendezvous_id: "rid-1".into(),
            expires_at: 1_800_000_050,
        };
        assert!(phase.is_active());
        assert_eq!(phase.active_rendezvous(), Some(("acct-qr-1", "rid-1")));

        // Accept returns Outcome::Update (sas_pending) -> enters shared SAS flow
        let sas = PairingLocalResult::parse(&json!({
            "schema": "ramflux.pairing.LocalResult.v2",
            "version": 2,
            "outcome": {
                "tag": "update",
                "value": {
                    "operation_id": "op-qr-1",
                    "generation": 1,
                    "phase": "sas_pending",
                    "expires_at": 1_800_000_050_u64,
                    "transcript_hash": "th-qr-1",
                    "emoji_indices": [0, 1, 2, 3, 4, 5, 6],
                    "peer_name": "iPhone"
                }
            }
        }));
        phase.apply_result("acct-qr-1", sas);
        assert!(matches!(
            phase,
            JoinerPhase::VerifySymbols { ref operation_id, ref peer_name, .. }
                if operation_id == "op-qr-1" && peer_name == "iPhone"
        ));
        assert!(phase.active_rendezvous().is_none());
        assert_eq!(phase.cancellable_ceremony(), Some(("acct-qr-1", "op-qr-1", 1)));

        // SAS confirmed -> WaitingApproval -> Completed
        phase = JoinerPhase::WaitingApproval {
            account_id: "acct-qr-1".into(),
            operation_id: "op-qr-1".into(),
            generation: 1,
            confirmed_transcript: "th-qr-1".into(),
        };
        let completed = PairingLocalResult::parse(&json!({
            "phase": "completed",
            "operation_id": "op-qr-1",
            "generation": 1,
            "peer_name": "iPhone"
        }));
        phase.apply_result("acct-qr-1", completed);
        assert!(phase.is_completed());
    }

    #[test]
    fn instant_qr_handles_expiry_cancellation_node_mismatch_and_unsupported_daemon() {
        let mut phase = JoinerPhase::QrWaiting {
            account_id: "acct-qr-2".into(),
            rendezvous_id: "rid-2".into(),
            qr_payload: "ramflux-pair-qr-v2:payload".into(),
            node_origin: "https://node.ramflux.org".into(),
            expires_at: 1_800_000_000,
        };
        phase.apply_rendezvous_status(RendezvousStatus {
            rendezvous_id: "rid-2".into(),
            state: RendezvousState::Expired,
            expires_at: 1_800_000_000,
        });
        assert_eq!(
            phase,
            JoinerPhase::QrExpired { node_origin: "https://node.ramflux.org".into() }
        );

        let mut cancelled_phase = JoinerPhase::QrWaiting {
            account_id: "acct-qr-2".into(),
            rendezvous_id: "rid-3".into(),
            qr_payload: "ramflux-pair-qr-v2:payload".into(),
            node_origin: "https://node.ramflux.org".into(),
            expires_at: 1_800_000_000,
        };
        cancelled_phase.apply_rendezvous_status(RendezvousStatus {
            rendezvous_id: "rid-3".into(),
            state: RendezvousState::Cancelled,
            expires_at: 1_800_000_000,
        });
        assert_eq!(
            cancelled_phase,
            JoinerPhase::QrExpired { node_origin: "https://node.ramflux.org".into() }
        );

        // Unknown daemon method falls back with `unsupported: true`.
        let mut loading = JoinerPhase::QrLoading {
            account_id: "acct-qr-3".into(),
            node_origin: "https://node.ramflux.org".into(),
        };
        loading.apply_rendezvous_error(&BusError::daemon(
            "LocalBus",
            "local bus error: unsupported local bus method: device.pair.join_qr",
        ));
        assert_eq!(
            loading,
            JoinerPhase::QrError {
                node_origin: "https://node.ramflux.org".into(),
                message_key: "pairing.joiner.qr_unsupported",
                unsupported: true,
            }
        );

        // NodeMismatch maps cleanly to node_mismatch copy.
        let mut mismatch = JoinerPhase::QrLoading {
            account_id: "acct-qr-4".into(),
            node_origin: "https://other.example".into(),
        };
        mismatch.apply_rendezvous_error(&BusError::daemon("LocalBus", "pairing NodeMismatch"));
        assert_eq!(
            mismatch,
            JoinerPhase::QrError {
                node_origin: "https://other.example".into(),
                message_key: "pairing.error.node_mismatch",
                unsupported: false,
            }
        );
    }

    #[test]
    fn qr_renderer_encodes_realistic_join_qr_payload() {
        let realistic = format!("ramflux-pair-qr-v2:{}", "A".repeat(310));
        let rows = crate::qr::modules(&realistic).expect("realistic 329-char payload fits QR");
        assert!(rows.len() >= 21 && rows.iter().all(|r| r.len() == rows.len()));
    }

    #[gpui_kit::test]
    fn instant_qr_panel_renders_waiting_expired_and_delivered_setup(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::test::TestWindowExt as _;

        cx.update(gpui_kit::init);
        cx.update(crate::init);
        let store = cx.new(|_| StoreHandle::new());
        let panel_slot: std::rc::Rc<std::cell::RefCell<Option<Entity<PairingJoinPanel>>>> =
            std::rc::Rc::default();
        let slot_init = panel_slot.clone();
        let handle = cx.add_window(|window, cx| {
            let root = IntentRoot::attach(store.clone(), window, cx);
            let panel = cx.new(|cx| PairingJoinPanel::new(store.clone(), root, window, cx));
            *slot_init.borrow_mut() = Some(panel.clone());
            gpui_kit::base::Root::new(panel, window, cx)
        });
        cx.run_until_parked();
        let panel = panel_slot.borrow().clone().expect("panel created");

        // 1. QrLoading renders spinner card + manual-code switch.
        let _ = handle.update(cx, |_, window, cx| {
            panel.update(cx, |panel, cx| {
                panel.phase = JoinerPhase::QrLoading {
                    account_id: "acct-ui-1".into(),
                    node_origin: DEFAULT_NODE_ORIGIN.to_owned(),
                };
                cx.notify();
            });
            window.refresh();
        });
        cx.run_until_parked();
        let has_loading = handle
            .update(cx, |_, window, _| {
                window.try_find("pairing-join-qr-loading").is_some()
                    && window.try_find("pairing-join-qr-card").is_some()
                    && window.try_find("pairing-join-switch-manual").is_some()
            })
            .expect("window ok");
        assert!(has_loading, "QrLoading should render loading card and manual switch");

        // 2. QrLoading -> QrWaiting renders crisp QR code + countdown + waiting status.
        let ready = PairingLocalResult::parse(&json!({
            "schema": "ramflux.pairing.LocalResult.v2",
            "version": 2,
            "outcome": {
                "tag": "rendezvous",
                "value": {
                    "schema": "ramflux.pairing.RendezvousReady.v2",
                    "version": 2,
                    "rendezvous_id": "rid-ui-1",
                    "qr_payload": "ramflux-pair-qr-v2:eyJ2IjoyLCJyaWQiOiJyaWQtdWktMSJ9",
                    "node_origin": "https://node.ramflux.org",
                    "expires_at": 4_102_444_800_u64
                }
            }
        }));
        let _ = handle.update(cx, |_, window, cx| {
            panel.update(cx, |panel, cx| {
                panel.handle_rendezvous_ready("acct-ui-1", ready, cx);
            });
            window.refresh();
        });
        cx.run_until_parked();
        let has_waiting = handle
            .update(cx, |_, window, _| {
                window.try_find("pairing-join-qr-waiting").is_some()
                    && window.try_find("pairing-join-qr-frame").is_some()
                    && window.try_find("pairing-join-qr-code").is_some()
                    && window.try_find("pairing-join-qr-countdown").is_some()
                    && window.try_find("pairing-join-qr-status").is_some()
                    && window.try_find("pairing-join-switch-manual").is_some()
            })
            .expect("window ok");
        assert!(has_waiting, "QrWaiting should render QR code, countdown, and status");

        // 3. Delivered status transitions into QrDeliveredSetup with device name + 6-digit code fields.
        let _ = handle.update(cx, |_, window, cx| {
            panel.update(cx, |panel, cx| {
                panel.handle_rendezvous_status(
                    RendezvousStatus {
                        rendezvous_id: "rid-ui-1".into(),
                        state: RendezvousState::Delivered,
                        expires_at: 4_102_444_800,
                    },
                    window,
                    cx,
                );
            });
            window.refresh();
        });
        cx.run_until_parked();
        let has_delivered = handle
            .update(cx, |_, window, _| {
                window.try_find("pairing-join-qr-delivered-setup").is_some()
                    && window.try_find("pairing-join-device-name").is_some()
                    && window.try_find("pairing-join-passphrase-input").is_some()
                    && window.try_find("pairing-join-passphrase-repeat").is_some()
                    && window.try_find("pairing-join-submit").is_some()
                    && window.try_find("pairing-join-qr-setup-cancel").is_some()
            })
            .expect("window ok");
        assert!(has_delivered, "QrDeliveredSetup should render device name and 6-digit code setup");

        // 4. Typed secrets in QrDeliveredSetup are cleared on cancel_and_close.
        let _ = handle.update(cx, |_, window, cx| {
            let [pass, rep] = panel.read(cx).passphrase_inputs();
            let (pass, rep) = (pass.clone(), rep.clone());
            pass.update(cx, |i, cx| i.set_value("482913", window, cx));
            rep.update(cx, |i, cx| i.set_value("482913", window, cx));
            panel.update(cx, |panel, cx| panel.cancel_and_close(window, cx));
        });
        cx.run_until_parked();
        let all_cleared = cx.update(|cx| {
            panel.read(cx).secret_inputs().iter().all(|i| i.read(cx).value().is_empty())
        });
        assert!(all_cleared, "cancel_and_close must clear all secret inputs");

        // 5. QrExpired renders warning + Refresh QR + manual switch.
        let _ = handle.update(cx, |_, window, cx| {
            panel.update(cx, |panel, cx| {
                panel.phase =
                    JoinerPhase::QrExpired { node_origin: DEFAULT_NODE_ORIGIN.to_owned() };
                cx.notify();
            });
            window.refresh();
        });
        cx.run_until_parked();
        let has_expired = handle
            .update(cx, |_, window, _| {
                window.try_find("pairing-join-qr-expired").is_some()
                    && window.try_find("pairing-join-qr-refresh").is_some()
                    && window.try_find("pairing-join-switch-manual").is_some()
            })
            .expect("window ok");
        assert!(has_expired, "QrExpired should render Refresh QR and manual switch");
    }

    #[test]
    fn canonical_origin_and_node_matching_handle_ports_case_and_endpoints() {
        assert_eq!(
            canonical_origin("https://node.ramflux.org:443/.well-known/ramflux-node.json")
                .as_deref(),
            Some("https://node.ramflux.org")
        );
        assert_eq!(
            canonical_origin("HTTP://LOCAL.EXAMPLE.TEST:80/status").as_deref(),
            Some("http://local.example.test")
        );
        assert_eq!(
            canonical_origin("https://node.example.org:8443/").as_deref(),
            Some("https://node.example.org:8443")
        );

        let node = ramflux_desktop_core::Node {
            id: NodeId::new("n-main"),
            endpoints: vec!["https://edge.ramflux.org:8443".into()],
            fingerprint: None,
            public_key: Some("pk-1".into()),
            discovery_url: Some("https://NODE.RAMFLUX.ORG:443/".into()),
            pin_source: ramflux_desktop_core::PinSource::Bootstrap,
            health: ramflux_desktop_core::NodeHealth::Healthy,
            capabilities: Vec::new(),
            expires_at: None,
            confirmed: true,
            key_changed: false,
            builtin: true,
            enabled: true,
            is_default: false,
            probe: None,
        };
        assert!(node_matches_origin(&node, "https://node.ramflux.org"));
        assert!(node_matches_origin(&node, "https://edge.ramflux.org:8443/"));
        assert!(!node_matches_origin(&node, "https://other.ramflux.org"));
    }

    #[test]
    fn account_not_open_detector_matches_code_and_message() {
        assert!(is_account_not_open(&BusError::daemon("AccountNotOpen", "account not open: a")));
        assert!(is_account_not_open(&BusError::daemon(
            "ValidationFailed",
            "local bus error: account not open: acct-1"
        )));
        assert!(!is_account_not_open(&BusError::daemon("Unavailable", "node unreachable")));
    }

    fn test_node(id: &str, url: &str, is_default: bool) -> ramflux_desktop_core::Node {
        ramflux_desktop_core::Node {
            id: NodeId::new(id),
            endpoints: vec![url.to_owned()],
            fingerprint: None,
            public_key: Some("pk-test".into()),
            discovery_url: Some(url.to_owned()),
            pin_source: ramflux_desktop_core::PinSource::Bootstrap,
            health: ramflux_desktop_core::NodeHealth::Healthy,
            capabilities: Vec::new(),
            expires_at: None,
            confirmed: true,
            key_changed: false,
            builtin: true,
            enabled: true,
            is_default,
            probe: None,
        }
    }

    fn setup_qr_panel(
        cx: &mut gpui_kit::TestAppContext,
        initial_nodes: Vec<ramflux_desktop_core::Node>,
    ) -> (gpui_kit::WindowHandle<gpui_kit::base::Root>, Entity<StoreHandle>, Entity<PairingJoinPanel>)
    {
        cx.update(gpui_kit::init);
        cx.update(crate::init);
        let scenario = ramflux_desktop_test::Scenario {
            name: "qr-node-test".into(),
            description: "Instant-QR default node selection test".into(),
            epoch: ramflux_desktop_core::Timestamp(0),
            timeline: initial_nodes
                .into_iter()
                .map(|node| (0, ramflux_desktop_core::DomainEvent::NodeUpserted(node)))
                .collect(),
            responses: Vec::new(),
            companions: Vec::new(),
        };
        let store = cx.new(|cx| {
            let mut handle = StoreHandle::new();
            handle.load_scenario(&scenario, cx);
            handle
        });
        cx.update(|cx| store.update(cx, |h, cx| h.advance(0, cx)));
        let panel_slot: std::rc::Rc<std::cell::RefCell<Option<Entity<PairingJoinPanel>>>> =
            std::rc::Rc::default();
        let slot_init = panel_slot.clone();
        let handle = cx.add_window(|window, cx| {
            let root = IntentRoot::attach(store.clone(), window, cx);
            let panel = cx.new(|cx| PairingJoinPanel::new(store.clone(), root, window, cx));
            *slot_init.borrow_mut() = Some(panel.clone());
            gpui_kit::base::Root::new(panel, window, cx)
        });
        cx.run_until_parked();
        let panel = panel_slot.borrow().clone().expect("panel created");
        (handle, store, panel)
    }

    fn set_delivered_and_submit(
        cx: &mut gpui_kit::TestAppContext,
        handle: gpui_kit::WindowHandle<gpui_kit::base::Root>,
        panel: &Entity<PairingJoinPanel>,
        node_origin: &str,
    ) {
        let origin = node_origin.to_owned();
        let _ = handle.update(cx, |_, window, cx| {
            panel.update(cx, |panel, cx| {
                panel.phase = JoinerPhase::QrDeliveredSetup {
                    account_id: "acct-qr-node".into(),
                    rendezvous_id: "rid-node".into(),
                    node_origin: origin,
                    expires_at: 4_102_444_800,
                };
                cx.notify();
            });
            let [pass, rep] = panel.read(cx).passphrase_inputs();
            let (pass, rep) = (pass.clone(), rep.clone());
            pass.update(cx, |i, cx| i.set_value("482913", window, cx));
            rep.update(cx, |i, cx| i.set_value("482913", window, cx));
            panel.update(cx, |panel, cx| panel.submit_qr_accept(window, cx));
        });
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn submit_qr_accept_sets_default_node_when_not_yet_default(cx: &mut gpui_kit::TestAppContext) {
        let (handle, store, panel) =
            setup_qr_panel(cx, vec![test_node("n-main", "https://node.ramflux.org", false)]);
        set_delivered_and_submit(cx, handle, &panel, "https://node.ramflux.org");

        let set_default_effects: Vec<String> = cx.update(|cx| {
            store
                .read(cx)
                .session()
                .expect("session")
                .effects()
                .filter(|(label, _)| *label == methods::NODE_SET_DEFAULT)
                .map(|(_, body)| body["node_id"].as_str().unwrap_or_default().to_owned())
                .collect()
        });
        assert_eq!(
            set_default_effects,
            vec!["n-main".to_owned()],
            "submit_qr_accept must submit SetDefaultNode when the target node is not yet default"
        );
        assert!(
            cx.update(|cx| panel.read(cx).pending_node_join.is_some()),
            "QR accept waits for node.set_default to settle before launching join_qr.accept"
        );

        // Once the daemon echoes NodeSettingsChanged { is_default: true }, the
        // pending QR accept drains cleanly and the node is marked default.
        cx.update(|cx| store.update(cx, |h, cx| h.advance(100, cx)));
        cx.run_until_parked();
        assert!(
            cx.update(|cx| store
                .read(cx)
                .store()
                .node(&NodeId::new("n-main"))
                .is_some_and(|n| n.is_default)),
            "target node must become default"
        );
        assert!(
            cx.update(|cx| panel.read(cx).pending_node_join.is_none()),
            "pending QR accept drains once SetDefaultNode settles"
        );
    }

    #[gpui_kit::test]
    fn submit_qr_accept_skips_set_default_when_already_default(cx: &mut gpui_kit::TestAppContext) {
        let (handle, store, panel) =
            setup_qr_panel(cx, vec![test_node("n-main", "https://node.ramflux.org", true)]);
        set_delivered_and_submit(cx, handle, &panel, "https://node.ramflux.org");

        let set_default_count = cx.update(|cx| {
            store
                .read(cx)
                .session()
                .expect("session")
                .effects()
                .filter(|(label, _)| *label == methods::NODE_SET_DEFAULT)
                .count()
        });
        assert_eq!(
            set_default_count, 0,
            "submit_qr_accept must not resend SetDefaultNode when target node is already default"
        );
        assert!(cx.update(|cx| panel.read(cx).pending_node_join.is_none()));
    }

    #[gpui_kit::test]
    fn submit_qr_accept_sets_default_when_newly_discovered_node_arrives_later(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let (handle, store, panel) = setup_qr_panel(cx, Vec::new());
        set_delivered_and_submit(cx, handle, &panel, "https://node.ramflux.org");

        assert_eq!(
            cx.update(|cx| panel.read(cx).pending_post_pair_node_origin.clone()),
            Some("https://node.ramflux.org".to_owned()),
            "unknown origin arms post-pair default-node binding"
        );

        // Simulate `node.list` arriving after `device.pair.join_qr` discovered the node.
        cx.update(|cx| {
            store.update(cx, |h, _| {
                h.mock_mut().expect("mock").inject(
                    0,
                    ramflux_desktop_core::DomainEvent::NodeUpserted(test_node(
                        "n-discovered",
                        "https://node.ramflux.org",
                        false,
                    )),
                );
            });
            store.update(cx, |h, cx| h.advance(0, cx));
        });
        cx.run_until_parked();

        let set_default_effects: Vec<String> = cx.update(|cx| {
            store
                .read(cx)
                .session()
                .expect("session")
                .effects()
                .filter(|(label, _)| *label == methods::NODE_SET_DEFAULT)
                .map(|(_, body)| body["node_id"].as_str().unwrap_or_default().to_owned())
                .collect()
        });
        assert_eq!(
            set_default_effects,
            vec!["n-discovered".to_owned()],
            "arriving node matching the QR origin is automatically set as default"
        );
        assert!(cx.update(|cx| panel.read(cx).pending_post_pair_node_origin.is_none()));
    }
}
