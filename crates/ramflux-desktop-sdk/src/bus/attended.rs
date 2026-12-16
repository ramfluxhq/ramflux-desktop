// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The attended account code of an app lock change.
//!
//! Turning the app lock off, or choosing a longer timeout, makes the daemon
//! ask for the account code on the same request connection. The code comes
//! from the window through [`CodeRequest`]: it is never a frame field, and it
//! is zeroized on every path. Only a weakening configure this client is
//! running (an [`ArmGuard`] armed with `prompt` for its account) can be
//! answered; any other prompt is refused.

use std::sync::Arc;

use parking_lot::Mutex;
use ramflux_desktop_core::{AccountId, SecretInput};
use ramflux_protocol::custody::pairing::local_dto::CredentialRequest;
use ramflux_sdk::SdkError;
use ramflux_sdk::custody::pairing::{CredentialOutcome, LocalCredentialProvider, SecretUtf8};
use tokio::sync::mpsc;

use std::time::Duration;

/// How long the window may take to answer the code sheet. Past it the
/// prompt is refused and the daemon answers the configure with a refusal.
pub(crate) const CODE_WAIT: Duration = Duration::from_secs(60);

/// One code the daemon asked for, to the window. The answer goes to `reply`:
/// an empty secret, or no answer at all, refuses the prompt.
pub(crate) struct CodeRequest {
    pub(crate) reply: std::sync::mpsc::SyncSender<SecretInput>,
}

/// A configure is already running on this client: the second one is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CodeBusy;

/// What kind of attended credential call holds the gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArmKind {
    /// App-lock configure weakening (`action == "unlock"`, single copy).
    Unlock { prompt: bool },
    /// `device.pair.join` account-code setup (`action == "setup"`, passphrase + confirmation).
    JoinSetup,
}

/// The call that holds the gate.
struct Armed {
    /// The account the call targets.
    account: AccountId,
    /// Which attended action is allowed for this call.
    kind: ArmKind,
}

/// The attended provider of one scope's request connection.
pub(crate) struct CodeGate {
    /// The configure that is running (one at a time).
    armed: Mutex<Option<Armed>>,
    requests: mpsc::UnboundedSender<CodeRequest>,
}

/// Keeps the gate armed for one account while one configure runs.
pub(crate) struct ArmGuard(Arc<CodeGate>);

impl CodeGate {
    /// A gate that forwards its prompts to `requests` (the window's inbox).
    pub(crate) fn new(requests: mpsc::UnboundedSender<CodeRequest>) -> Arc<Self> {
        Arc::new(Self { armed: Mutex::new(None), requests })
    }

    /// Arms the gate for one configure of `account` until the returned guard
    /// is dropped; its code prompt is answered only when `prompt` (the
    /// configure weakens the lock). Refused with [`CodeBusy`] while another
    /// configure holds the gate.
    pub(crate) fn arm(
        self: &Arc<Self>,
        account: AccountId,
        prompt: bool,
    ) -> Result<ArmGuard, CodeBusy> {
        let mut slot = self.armed.lock();
        if slot.is_some() {
            return Err(CodeBusy);
        }
        *slot = Some(Armed { account, kind: ArmKind::Unlock { prompt } });
        Ok(ArmGuard(Arc::clone(self)))
    }

    /// Arms the gate for `device.pair.join` (`action == "setup"`) on the
    /// joining `account` until the returned guard is dropped.
    pub(crate) fn arm_join_setup(
        self: &Arc<Self>,
        account: AccountId,
    ) -> Result<ArmGuard, CodeBusy> {
        let mut slot = self.armed.lock();
        if slot.is_some() {
            return Err(CodeBusy);
        }
        *slot = Some(Armed { account, kind: ArmKind::JoinSetup });
        Ok(ArmGuard(Arc::clone(self)))
    }

    /// Whether a configure holds the gate. The slot is the only record of
    /// it: the guard clears it however the configure task ends.
    pub(crate) fn is_armed(&self) -> bool {
        self.armed.lock().is_some()
    }
}

impl Drop for ArmGuard {
    fn drop(&mut self) {
        *self.0.armed.lock() = None;
    }
}

impl LocalCredentialProvider for CodeGate {
    fn provide(&self, request: &CredentialRequest) -> Result<CredentialOutcome, SdkError> {
        let armed_kind = self.armed.lock().as_ref().and_then(|armed| {
            (armed.account.as_str() == request.local_account_id).then_some(armed.kind)
        });
        let need_confirmation = match (armed_kind, request.action.as_str()) {
            (Some(ArmKind::Unlock { prompt: true }), "unlock") => false,
            (Some(ArmKind::JoinSetup), "setup") => true,
            _ => return Ok(CredentialOutcome::Refused),
        };
        let (reply, answer) = std::sync::mpsc::sync_channel(1);
        if self.requests.send(CodeRequest { reply }).is_err() {
            return Ok(CredentialOutcome::Refused);
        }
        match answer.recv_timeout(CODE_WAIT) {
            Ok(secret) if !secret.is_empty() => {
                let passphrase = SecretUtf8::from_bytes(secret.expose().as_bytes())?;
                let confirmation = if need_confirmation {
                    Some(SecretUtf8::from_bytes(secret.expose().as_bytes())?)
                } else {
                    None
                };
                Ok(CredentialOutcome::Provided { passphrase, confirmation })
            }
            _ => Ok(CredentialOutcome::Refused),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(account: &str, action: &str) -> CredentialRequest {
        CredentialRequest {
            local_account_id: account.to_owned(),
            reservation_id: "res-1".to_owned(),
            frontend_generation: 1,
            action: action.to_owned(),
        }
    }

    #[test]
    fn arm_join_setup_provides_passphrase_and_confirmation_only_for_setup_on_target_account() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let gate = CodeGate::new(tx);
        let _guard = gate.arm_join_setup(AccountId::new("acct-join")).expect("armed");

        // Wrong account or wrong action must be refused without prompting.
        assert!(matches!(
            gate.provide(&req("acct-other", "setup")).expect("ok"),
            CredentialOutcome::Refused
        ));
        assert!(matches!(
            gate.provide(&req("acct-join", "unlock")).expect("ok"),
            CredentialOutcome::Refused
        ));
        assert!(rx.try_recv().is_err());

        let responder = std::thread::spawn(move || {
            let prompt = rx.blocking_recv().expect("code prompt");
            prompt.reply.send(SecretInput::new("482913".to_owned())).expect("sent");
        });
        let outcome = gate.provide(&req("acct-join", "setup")).expect("provided");
        responder.join().expect("responder joined");
        match outcome {
            CredentialOutcome::Provided { passphrase, confirmation } => {
                assert_eq!(passphrase.as_bytes(), b"482913");
                assert_eq!(confirmation.as_ref().map(|c| c.as_bytes()), Some(&b"482913"[..]));
            }
            CredentialOutcome::Refused => panic!("expected setup credential to be provided"),
        }
    }
}
