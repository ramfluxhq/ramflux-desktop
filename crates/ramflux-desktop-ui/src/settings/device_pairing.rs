// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Native device-pairing modal and shared SAS symbol strip (`PAIR-01`).
//!
//! Renders the inviter ceremony (I1–I9) over Settings → Devices and provides
//! the shared 1-based 1–64 LTR SAS symbol strip reused by both inviter (I4s)
//! and joiner (J6). The invitation bearer token stays in a zeroizing
//! [`SecretInput`] buffer only while I2 is active and is dropped immediately
//! on leaving I2, on account switch, on app-lock engage, or on modal close.

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, FocusHandle, IntoElement, Role, SharedString, Window, div, px};
use ramflux_desktop_core::SecretInput;
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::{space, text_caption, text_secondary};
use ramflux_desktop_sdk::plan::pairing::{
    PairingLocalResult, SasSymbol, encode_link_code, is_transient_pairing_network_code,
    sas_symbols, should_hide_cancel,
};

use crate::i18n::{tr, tr_args};
use crate::modal::{self, Modal};
use crate::style::DesignButton as _;

/// Inviter ceremony state (`PAIR-01` §4 I1–I9).
#[derive(Default)]
pub enum InviterPhase {
    /// No ceremony open.
    #[default]
    Idle,
    /// I1: `device.pair.begin` in flight.
    Preparing,
    /// I2: Invitation QR shown; token held in zeroizing buffer only while here.
    Invited { operation_id: String, generation: u64, expires_at: u64, token: SecretInput },
    /// I3: `revealed` — connecting to the new device.
    Connecting { operation_id: String, generation: u64 },
    /// I4s: `sas_pending` — compare 7 symbols (1-based 1–64).
    VerifySymbols {
        operation_id: String,
        generation: u64,
        peer_name: String,
        symbols: Vec<SasSymbol>,
        transcript_hash: String,
    },
    /// I5: Waiting for the new device after own confirm.
    WaitingPeer { operation_id: String, generation: u64 },
    /// I6: `proposal_pending` — native review before one-tap approve.
    ReviewProposal {
        operation_id: String,
        generation: u64,
        peer_name: String,
        transcript_hash: String,
        proposal_hash: String,
    },
    /// I7: Finalizing (`prepared`..=`locally_installed`); Cancel is hidden.
    Finishing { operation_id: String, generation: u64, phase: String },
    /// I8: `completed`.
    Completed { peer_name: String },
    /// I9: Terminal refusal or expiry.
    Refused { message_key: &'static str, allow_new_code: bool },
}

impl InviterPhase {
    /// Whether the modal is open.
    #[must_use]
    pub fn is_open(&self) -> bool {
        !matches!(self, Self::Idle)
    }

    /// Whether Cancel must be hidden (`PAIR-01` §4 I7).
    #[must_use]
    pub fn hides_cancel(&self) -> bool {
        match self {
            Self::Finishing { phase, .. } => should_hide_cancel(phase),
            Self::Completed { .. } | Self::Refused { .. } => true,
            _ => false,
        }
    }

    /// Current ceremony operation id, if any.
    #[must_use]
    pub fn operation_id(&self) -> Option<&str> {
        match self {
            Self::Invited { operation_id, .. }
            | Self::Connecting { operation_id, .. }
            | Self::VerifySymbols { operation_id, .. }
            | Self::WaitingPeer { operation_id, .. }
            | Self::ReviewProposal { operation_id, .. }
            | Self::Finishing { operation_id, .. } => Some(operation_id.as_str()),
            _ => None,
        }
    }

    /// Current ceremony generation, if any.
    #[must_use]
    pub fn generation(&self) -> u64 {
        match self {
            Self::Invited { generation, .. }
            | Self::Connecting { generation, .. }
            | Self::VerifySymbols { generation, .. }
            | Self::WaitingPeer { generation, .. }
            | Self::ReviewProposal { generation, .. }
            | Self::Finishing { generation, .. } => (*generation).max(1),
            _ => 1,
        }
    }

    /// Drops any in-memory secret token and returns to [`Self::Idle`].
    /// Called on modal close, account switch, app lock engage, or window close.
    pub fn teardown(&mut self) -> Option<(String, u64)> {
        let op = self.operation_id().map(|id| (id.to_owned(), self.generation()));
        *self = Self::Idle;
        op
    }

    /// Derives the `ramflux-pair-v2:` link code on explicit tap in I2.
    #[must_use]
    pub fn link_code(&self) -> Option<SecretInput> {
        match self {
            Self::Invited { token, .. } => Some(encode_link_code(token)),
            _ => None,
        }
    }

    /// Advances state from a polled `PairingLocalResult` (`PAIR-01` §4).
    pub fn apply_result(&mut self, mut result: PairingLocalResult) {
        let op = result.operation_id.clone().unwrap_or_default();
        if let Some(code) = result.error_code.as_deref()
            && code != "PublicationPending"
        {
            let key = refusal_message_key(code, true);
            *self = Self::Refused { message_key: key, allow_new_code: code == "Expired" };
            return;
        }
        let generation = result.generation.max(1);
        match result.phase.as_str() {
            "invited" | "commitments" => {
                if let Some(token) = result.take_invite_token() {
                    *self = Self::Invited {
                        operation_id: op,
                        generation,
                        expires_at: result.expires_at.unwrap_or(0),
                        token,
                    };
                }
            }
            "revealed" => {
                *self = Self::Connecting { operation_id: op, generation };
            }
            "sas_pending" => {
                if let (Some(symbols), Some(th)) =
                    (sas_symbols(&result.emoji_indices), result.transcript_hash.clone())
                {
                    *self = Self::VerifySymbols {
                        operation_id: op,
                        generation,
                        peer_name: result
                            .peer_display_name
                            .clone()
                            .unwrap_or_else(|| tr("settings.devices.other_device").to_string()),
                        symbols,
                        transcript_hash: th,
                    };
                }
            }
            "mutually_confirmed" => {
                *self = Self::WaitingPeer { operation_id: op, generation };
            }
            "proposal_pending" => {
                if let (Some(th), Some(ph)) =
                    (result.transcript_hash.clone(), result.proposal_hash.clone())
                {
                    *self = Self::ReviewProposal {
                        operation_id: op,
                        generation,
                        peer_name: result
                            .peer_display_name
                            .clone()
                            .unwrap_or_else(|| tr("settings.devices.other_device").to_string()),
                        transcript_hash: th,
                        proposal_hash: ph,
                    };
                }
            }
            "prepared" | "submitted" | "acknowledged" | "accepted" | "published"
            | "locally_installed" => {
                *self =
                    Self::Finishing { operation_id: op, generation, phase: result.phase.clone() };
            }
            "completed" => {
                *self = Self::Completed {
                    peer_name: result
                        .peer_display_name
                        .clone()
                        .unwrap_or_else(|| tr("settings.devices.other_device").to_string()),
                };
            }
            "expired" => {
                *self = Self::Refused {
                    message_key: "pairing.error.expired_inviter",
                    allow_new_code: true,
                };
            }
            "cancelled" => {
                *self = Self::Refused {
                    message_key: "pairing.error.cancelled_by_peer",
                    allow_new_code: false,
                };
            }
            "rejected" => {
                *self = Self::Refused {
                    message_key: "pairing.error.declined_inviter",
                    allow_new_code: false,
                };
            }
            _ => {}
        }
    }
}

/// Maps SDK pairing refusal codes to locale keys (`PAIR-01` §8, no oracle).
#[must_use]
pub fn refusal_message_key(code: &str, is_inviter: bool) -> &'static str {
    if is_transient_pairing_network_code(code) {
        return "backend.failure.network";
    }
    match code {
        "Expired" => {
            if is_inviter {
                "pairing.error.expired_inviter"
            } else {
                "pairing.error.expired_joiner"
            }
        }
        "SasMismatch" => "pairing.error.sas_mismatch",
        "Replay" | "Retired" | "NotFound" | "InvalidInput" | "WrongRole" => {
            if is_inviter && code == "NotFound" {
                "pairing.error.server_unsupported"
            } else {
                "pairing.error.code_unusable"
            }
        }
        "WrongContext" => {
            if is_inviter {
                "pairing.error.changed"
            } else {
                "pairing.error.wrong_device"
            }
        }
        "HeadChanged" => "pairing.error.devices_changed",
        "NodeMismatch" => "pairing.error.node_mismatch",
        "PrimaryRequired" => "pairing.error.primary_required",
        "Busy" => "pairing.error.busy",
        "UpdateRequired" => "pairing.error.update_required",
        "VaultUnavailable" => "pairing.error.vault_unavailable",
        "Offline" => "backend.failure.network",
        "NoNodeSelected" => "entry.node.add_first",
        "AlreadyLinked" => "pairing.joiner.already_linked",
        "Cancelled" | "cancelled_by_peer" => {
            if is_inviter {
                "pairing.error.cancelled_by_peer"
            } else {
                "pairing.joiner.cancelled_by_peer"
            }
        }
        "Rejected" | "Declined" => {
            if is_inviter {
                "pairing.error.declined_inviter"
            } else {
                "pairing.joiner.declined"
            }
        }
        _ => "pairing.error.generic",
    }
}

/// Renders the seven SAS symbols always left-to-right with 1-based numbering
/// (1–64) under each glyph (`PAIR-01` §6).
pub fn sas_symbol_strip(id: &'static str, symbols: &[SasSymbol], cx: &App) -> AnyElement {
    let palette = ramflux_desktop_navigation::palette(cx);
    // Wrap in LTR isolate characters in accessible labels so Arabic/RTL never
    // reverses symbol order.
    let items: Vec<AnyElement> = symbols
        .iter()
        .enumerate()
        .map(|(ix, sym)| {
            let a11y = SharedString::from(format!("\u{2066}{}, {}\u{2069}", sym.name, sym.number));
            v_flex()
                .id(SharedString::from(format!("{id}-{ix}")))
                .test_support()
                .aria_label(a11y)
                .items_center()
                .gap(space(1.))
                .px(space(2.))
                .py(space(2.))
                .rounded(px(8.0))
                .bg(cx.theme().secondary)
                .child(div().text_size(gpui_kit::rems(1.5)).child(sym.glyph))
                .child(
                    div()
                        .text_size(text_caption())
                        .text_color(palette.secondary)
                        .child(SharedString::from(sym.number.to_string())),
                )
                .into_any_element()
        })
        .collect();
    h_flex().id(id).test_support().flex_wrap().gap(space(2.)).children(items).into_any_element()
}

/// Display state passed to [`render_inviter_modal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PairingModalView {
    /// Whether the desktop window currently has focus (unfocused covers the QR).
    pub window_focused: bool,
    /// Current Unix timestamp in seconds for the expiry countdown.
    pub now_secs: u64,
}

/// Callback invoked by an interactive control inside [`render_inviter_modal`].
pub type PairingModalAction = std::rc::Rc<dyn Fn(&mut Window, &mut App)>;

/// Callbacks invoked by interactive controls inside [`render_inviter_modal`].
pub struct PairingModalActions {
    /// Cancel or close the pairing modal.
    pub on_cancel: PairingModalAction,
    /// Copy the one-line `ramflux-pair-v2:` link code on explicit tap (I2).
    pub on_copy_code: PairingModalAction,
    /// Confirm SAS symbol match (I4s).
    pub on_confirm_sas: PairingModalAction,
    /// Approve linking proposal (I6).
    pub on_approve: PairingModalAction,
}

/// Renders the inviter pairing modal (`PAIR-01` §4 I1–I9).
pub fn render_inviter_modal(
    phase: &InviterPhase,
    view: PairingModalView,
    focus: FocusHandle,
    actions: PairingModalActions,
    cx: &App,
) -> Option<AnyElement> {
    if !phase.is_open() {
        return None;
    }
    let theme = cx.theme();
    let title = match phase {
        InviterPhase::ReviewProposal { peer_name, .. } => {
            tr_args("pairing.inviter.review_title", &[("name", peer_name)])
        }
        _ => tr("pairing.inviter.title"),
    };
    let on_cancel = actions.on_cancel;
    let on_copy_code = actions.on_copy_code;
    let on_confirm_sas = actions.on_confirm_sas;
    let on_approve = actions.on_approve;
    let body: AnyElement = match phase {
        InviterPhase::Idle => return None,
        InviterPhase::Preparing => div()
            .id("pairing-preparing")
            .test_support()
            .role(Role::Status)
            .text_size(text_secondary())
            .text_color(theme.muted_foreground)
            .child(tr("pairing.inviter.preparing"))
            .into_any_element(),
        InviterPhase::Invited { expires_at, token, .. } => {
            let remaining = expires_at.saturating_sub(view.now_secs);
            let mins = remaining / 60;
            let secs = remaining % 60;
            let countdown =
                tr_args("pairing.inviter.expires_in", &[("time", &format!("{mins}:{secs:02}"))]);
            let qr_box = if !view.window_focused {
                // I2c: cover QR when window loses focus.
                v_flex()
                    .id("pairing-qr-covered")
                    .test_support()
                    .role(Role::Status)
                    .size(px(240.0))
                    .items_center()
                    .justify_center()
                    .gap(space(2.))
                    .rounded(px(12.0))
                    .bg(theme.secondary)
                    .p(space(4.))
                    .child(Icon::new(IconName::EyeOff).size(px(24.0)))
                    .child(
                        div()
                            .text_size(text_secondary())
                            .text_color(theme.muted_foreground)
                            .child(tr("pairing.inviter.hidden_background")),
                    )
                    .into_any_element()
            } else {
                div()
                    .id("pairing-qr-frame")
                    .test_support()
                    .size(px(240.0))
                    .children(crate::qr::render(
                        "pairing-invite-qr",
                        token.expose(),
                        tr("pairing.qr_label"),
                    ))
                    .into_any_element()
            };
            let copy = on_copy_code.clone();
            v_flex()
                .gap(space(3.))
                .items_center()
                .child(qr_box)
                .child(
                    div()
                        .text_size(text_secondary())
                        .text_color(theme.muted_foreground)
                        .child(tr("pairing.inviter.scan_hint")),
                )
                .child(
                    div()
                        .id("pairing-countdown")
                        .test_support()
                        .text_size(text_caption())
                        .text_color(theme.muted_foreground)
                        .child(countdown),
                )
                .child(
                    Button::new("pairing-copy-link-code")
                        .design_secondary(cx)
                        .design_label(tr("pairing.inviter.copy_code"))
                        .on_click(move |_, window, cx| copy(window, cx)),
                )
                .into_any_element()
        }
        InviterPhase::Connecting { .. } => div()
            .id("pairing-connecting")
            .test_support()
            .role(Role::Status)
            .text_size(text_secondary())
            .child(tr("pairing.inviter.connecting"))
            .into_any_element(),
        InviterPhase::VerifySymbols { peer_name, symbols, .. } => v_flex()
            .id("pairing-verify-symbols")
            .test_support()
            .gap(space(3.))
            .child(
                div()
                    .text_size(text_secondary())
                    .child(tr_args("pairing.inviter.new_device", &[("name", peer_name)])),
            )
            .child(sas_symbol_strip("pairing-sas-strip", symbols, cx))
            .child(
                div()
                    .text_size(text_secondary())
                    .text_color(theme.muted_foreground)
                    .child(tr("pairing.inviter.compare_hint")),
            )
            .into_any_element(),
        InviterPhase::WaitingPeer { .. } => div()
            .id("pairing-waiting-peer")
            .test_support()
            .role(Role::Status)
            .text_size(text_secondary())
            .child(tr("pairing.inviter.waiting_peer"))
            .into_any_element(),
        InviterPhase::ReviewProposal { .. } => div()
            .id("pairing-review-proposal")
            .test_support()
            .text_size(text_secondary())
            .child(tr("pairing.inviter.review_body"))
            .into_any_element(),
        InviterPhase::Finishing { .. } => div()
            .id("pairing-finishing")
            .test_support()
            .role(Role::Status)
            .text_size(text_secondary())
            .child(tr("pairing.inviter.finishing"))
            .into_any_element(),
        InviterPhase::Completed { peer_name } => div()
            .id("pairing-completed")
            .test_support()
            .role(Role::Status)
            .text_size(text_secondary())
            .child(tr_args("pairing.inviter.completed", &[("name", peer_name)]))
            .into_any_element(),
        InviterPhase::Refused { message_key, .. } => div()
            .id("pairing-refused")
            .test_support()
            .role(Role::Status)
            .text_size(text_secondary())
            .text_color(theme.danger)
            .child(tr(message_key))
            .into_any_element(),
    };
    let close = on_cancel.clone();
    let mut modal_view =
        Modal::new("device-pairing-dialog", title, &focus, move |window, cx| close(window, cx))
            .width(modal::width::NARROW)
            .closable(!phase.hides_cancel())
            .child(body);
    if !phase.hides_cancel() {
        let cancel_cb = on_cancel.clone();
        modal_view = modal_view.button(modal::cancel_button(
            "pairing-cancel",
            tr("common.cancel"),
            cx,
            move |window, cx| cancel_cb(window, cx),
        ));
    }
    match phase {
        InviterPhase::VerifySymbols { .. } => {
            modal_view = modal_view.button(
                Button::new("pairing-confirm-sas")
                    .design_primary(cx)
                    .design_label(tr("confirm.accept"))
                    .on_click(move |_, window, cx| on_confirm_sas(window, cx)),
            );
        }
        InviterPhase::ReviewProposal { .. } => {
            modal_view = modal_view.button(
                Button::new("pairing-approve")
                    .design_primary(cx)
                    .design_label(tr("settings.devices.approve.approve"))
                    .on_click(move |_, window, cx| on_approve(window, cx)),
            );
        }
        InviterPhase::Completed { .. } | InviterPhase::Refused { .. } => {
            modal_view = modal_view.button(
                Button::new("pairing-done")
                    .design_primary(cx)
                    .design_label(tr("common.close"))
                    .on_click(move |_, window, cx| on_cancel(window, cx)),
            );
        }
        _ => {}
    }
    Some(modal_view.render(cx))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn inviter_hides_cancel_when_finalizing_and_teardown_clears_token() {
        let mut phase = InviterPhase::Preparing;
        let invited = PairingLocalResult::parse(&json!({
            "operation_id": "op-1",
            "phase": "invited",
            "expires_at": 9_999,
            "invite_token": {"schema": "ramflux.pairing.InviteToken.v2", "secret": "s"}
        }));
        phase.apply_result(invited);
        assert!(phase.link_code().is_some());
        assert!(!phase.hides_cancel());

        let finishing = PairingLocalResult::parse(&json!({
            "operation_id": "op-1",
            "phase": "prepared"
        }));
        phase.apply_result(finishing);
        assert!(phase.hides_cancel(), "Cancel must be hidden once finalizing");
        assert!(phase.link_code().is_none(), "token dropped on leaving I2");

        let cancelled_op = phase.teardown();
        assert_eq!(cancelled_op.as_ref().map(|(id, _)| id.as_str()), Some("op-1"));
        assert!(!phase.is_open());
    }

    #[test]
    fn refusal_table_uses_one_sentence_for_joiner_oracle_codes() {
        let codes = ["Replay", "Retired", "NotFound", "InvalidInput", "WrongRole"];
        let first = refusal_message_key(codes[0], false);
        for code in codes {
            assert_eq!(refusal_message_key(code, false), first);
        }
        assert_eq!(refusal_message_key("NodeMismatch", false), "pairing.error.node_mismatch");
        assert_eq!(refusal_message_key("NodeMismatch", true), "pairing.error.node_mismatch");
        for transient in ["Offline", "ResumeRequired", "resume_required", "Timeout", "TimedOut"] {
            assert_eq!(refusal_message_key(transient, false), "backend.failure.network");
            assert_eq!(refusal_message_key(transient, true), "backend.failure.network");
        }
    }
}
