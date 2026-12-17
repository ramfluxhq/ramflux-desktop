// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Local-bus requests and their failures, independent of any connection.
//!
//! - [`client`]: one multiplexed request connection for one scope.
//! - [`deadline`]: the deadline every request carries.
//! - [`idempotency`]: the retry key every mutating request carries.
//! - [`jobs`]: the daemon-level backup job stream, and the attended
//!   connection the job requests travel on.
//! - [`stream`]: the event stream of an account (`bus.subscribe`).
//! - [`subscription`]: the push subscription of an account on a daemon
//!   without the stream.

pub mod approval;
pub(crate) mod attended;
pub mod client;
pub mod deadline;
pub mod idempotency;
pub mod jobs;
pub mod stream;
pub mod trace;

use ramflux_desktop_core::{AppLockCodeRefusal, SecretInput, VaultReason};
use ramflux_sdk::SdkError;
use serde_json::Value;
use zeroize::{Zeroize, Zeroizing};

/// One request to the daemon.
///
/// Secret fields stay out of `body` until the moment the frame is written:
/// the worker splices them in, sends, and wipes the copies it made.
#[derive(Debug)]
pub struct BusRequest {
    /// Account the request runs for; `None` for daemon-level methods.
    pub account: Option<String>,
    /// The `sdk_api` routing label of the frame.
    pub sdk_api: &'static str,
    /// Daemon method.
    pub method: String,
    /// Non-secret body.
    pub body: Value,
    /// Secret fields added to the body only when sending.
    pub secrets: Vec<(&'static str, SecretField)>,
    /// The retry key of a mutating request (the frame's `operation_id`);
    /// `None` for reads.
    pub operation_id: Option<String>,
}

/// A secret body field.
pub enum SecretField {
    /// A passphrase or other secret string.
    Text(SecretInput),
    /// A 32-byte seed, sent as an array of numbers.
    Seed(Zeroizing<[u8; 32]>),
    /// A structured value (a card token or event), sent as it is. Wiped
    /// when the request is dropped.
    Json(Value),
}

impl Drop for SecretField {
    fn drop(&mut self) {
        if let Self::Json(value) = self {
            wipe(std::mem::take(value));
        }
    }
}

impl std::fmt::Debug for SecretField {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

impl BusRequest {
    /// A request without secrets.
    pub fn new(
        account: Option<&str>,
        sdk_api: &'static str,
        method: impl Into<String>,
        body: Value,
    ) -> Self {
        Self {
            account: account.map(str::to_owned),
            sdk_api,
            method: method.into(),
            body,
            secrets: Vec::new(),
            operation_id: None,
        }
    }

    /// Sets the retry key.
    #[must_use]
    pub fn with_operation_id(mut self, key: String) -> Self {
        self.operation_id = Some(key);
        self
    }

    /// Adds a secret string field.
    #[must_use]
    pub fn with_secret(mut self, field: &'static str, secret: SecretInput) -> Self {
        self.secrets.push((field, SecretField::Text(secret)));
        self
    }

    /// Adds a secret structured field (a card token or event).
    #[must_use]
    pub fn with_json(mut self, field: &'static str, value: Value) -> Self {
        self.secrets.push((field, SecretField::Json(value)));
        self
    }

    /// Adds a secret seed field.
    #[must_use]
    pub fn with_seed(mut self, field: &'static str, seed: Zeroizing<[u8; 32]>) -> Self {
        self.secrets.push((field, SecretField::Seed(seed)));
        self
    }

    /// The body with the secrets spliced in. The caller must pass the result
    /// to [`wipe`] after use.
    pub fn wire_body(&self) -> Value {
        let mut body = self.body.clone();
        if let Value::Object(map) = &mut body {
            for (field, secret) in &self.secrets {
                let value = match secret {
                    SecretField::Text(text) => Value::String(text.expose().to_owned()),
                    SecretField::Seed(seed) => {
                        Value::Array(seed.iter().map(|b| Value::from(*b)).collect())
                    }
                    SecretField::Json(value) => value.clone(),
                };
                map.insert((*field).to_owned(), value);
            }
        }
        body
    }
}

/// Overwrites every string and number in a body that carried secrets, then
/// drops it.
pub fn wipe(mut body: Value) {
    fn walk(value: &mut Value) {
        match value {
            Value::String(text) => text.zeroize(),
            Value::Number(_) => *value = Value::from(0),
            Value::Array(items) => items.iter_mut().for_each(walk),
            Value::Object(map) => map.values_mut().for_each(walk),
            _ => {}
        }
    }
    walk(&mut body);
}

/// The operating-system cause the daemon reports for an I/O refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IoCause {
    /// Rust `io::ErrorKind` debug name, for example `AlreadyExists`.
    pub kind: String,
    /// The errno, when the source gave one.
    pub raw_os_error: Option<i32>,
}

/// The attempts a wrong account code leaves, as the daemon counted them
/// after the attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodeAttempts {
    /// Free attempts left before the next wait (`code_attempts_before_wait`);
    /// 0 when this attempt started a wait or one is running.
    pub before_wait: Option<u32>,
    /// Attempts left before the code is exhausted
    /// (`code_attempts_before_exhausted`).
    pub before_exhausted: u32,
}

impl CodeAttempts {
    /// The counters of a refusal body; `None` without the exhaustion count.
    fn of(body: &Value) -> Option<Self> {
        let count = |name: &str| body[name].as_u64().and_then(|n| u32::try_from(n).ok());
        Some(Self {
            before_wait: count("code_attempts_before_wait"),
            before_exhausted: count("code_attempts_before_exhausted")?,
        })
    }

    /// Whether the attempt left the code accepted at once: neither a wait
    /// nor exhaustion follows it, so the counters say all there is to say.
    pub fn free(self) -> bool {
        self.before_exhausted > 0 && self.before_wait.is_some_and(|left| left > 0)
    }
}

/// Why a request failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BusError {
    /// The daemon answered with an error frame.
    Daemon {
        /// Suggested delay for a pre-acceptance refusal.
        retry_after_ms: Option<u64>,
        /// Daemon error code.
        code: String,
        /// Daemon message.
        message: String,
        /// The typed reason of the refusal (`reason_code` on the error
        /// frame), when the daemon gave one.
        reason_code: Option<String>,
        /// Structured details of the refusal (`details` on the error
        /// frame), e.g. both roots of a root replacement to confirm.
        details: Option<Box<Value>>,
        /// The operating-system cause of an I/O refusal (`cause` on the
        /// error frame): the kind and errno, never text.
        cause: Option<Box<IoCause>>,
        /// The attempt counters of a wrong account code, read from the
        /// refusal body the error frame carries (only these two numbers are
        /// kept; the body itself is dropped).
        code_attempts: Option<CodeAttempts>,
    },
    /// No connection, or it broke.
    Transport(String),
    /// No answer in time.
    Timeout,
}

impl BusError {
    /// A daemon refusal without a typed reason.
    pub fn daemon(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Daemon {
            retry_after_ms: None,
            code: code.into(),
            message: message.into(),
            reason_code: None,
            details: None,
            cause: None,
            code_attempts: None,
        }
    }

    /// A daemon error frame as the refusal it is: its typed error, plus the
    /// attempt counters of a wrong account code from the frame's `body`.
    /// Nothing else of the body is kept.
    pub fn from_error_frame(error: Option<ramflux_sdk::LocalBusErrorBody>, body: &Value) -> Self {
        let mut refusal = Self::from_error_body(error);
        if let Self::Daemon { code, reason_code, code_attempts, .. } = &mut refusal
            && (code == "wrong_passphrase" || reason_code.as_deref() == Some("wrong_passphrase"))
        {
            *code_attempts = CodeAttempts::of(body);
        }
        refusal
    }

    /// The attempt counters a wrong account code refusal carried.
    pub fn code_attempts(&self) -> Option<CodeAttempts> {
        match self {
            Self::Daemon { code_attempts, .. } => *code_attempts,
            _ => None,
        }
    }

    /// A daemon error frame's body as the refusal it is. A missed deadline
    /// is a timeout, whichever side noticed it.
    pub fn from_error_body(error: Option<ramflux_sdk::LocalBusErrorBody>) -> Self {
        let Some(error) = error else {
            return Self::daemon("ValidationFailed", "unknown local bus error");
        };
        if error.message.contains(DEADLINE_EXCEEDED) {
            return Self::Timeout;
        }
        Self::Daemon {
            retry_after_ms: error.retry_after_ms,
            code: error.code,
            message: error.message,
            reason_code: error.reason_code,
            details: error.details,
            cause: error.cause.map(|cause| {
                Box::new(IoCause { kind: cause.kind, raw_os_error: cause.raw_os_error })
            }),
            code_attempts: None,
        }
    }

    /// The typed reason of a daemon refusal.
    pub fn reason_code(&self) -> Option<&str> {
        match self {
            Self::Daemon { reason_code, .. } => reason_code.as_deref(),
            _ => None,
        }
    }

    /// The account-code refusal of an app lock change or an unlock, read from
    /// the typed error code or reason (never from the message). A refused
    /// code prompt (`reauth_required`) is reported as `TimedOut`; the window
    /// turns it into `Cancelled` when the user dismissed the sheet.
    pub fn code_refusal(&self) -> Option<AppLockCodeRefusal> {
        let Self::Daemon { code, reason_code, .. } = self else { return None };
        let is = |name: &str| code == name || reason_code.as_deref() == Some(name);
        if is("wrong_passphrase") {
            Some(AppLockCodeRefusal::Wrong)
        } else if is("UnlockRetryLater") || is("unlock_retry_later") {
            Some(AppLockCodeRefusal::RetryLater)
        } else if is("UnlockAttemptsExhausted") || is("unlock_attempts_exhausted") {
            Some(AppLockCodeRefusal::Exhausted)
        } else if is("reauth_required") {
            Some(AppLockCodeRefusal::TimedOut)
        } else {
            None
        }
    }

    /// Whether the daemon refused the request as a method it does not know
    /// (its API lacks it): `LocalBus("unsupported local bus method: …")`,
    /// which reaches the bus untyped. Only this says a feature is missing;
    /// any other refusal is about this request.
    pub fn is_unknown_method(&self) -> bool {
        matches!(self, Self::Daemon { message, .. } if message.contains(UNKNOWN_METHOD))
    }

    /// Whether the connection to the daemon is gone (not a per-request refusal).
    pub fn is_connection_lost(&self) -> bool {
        matches!(self, Self::Transport(_))
    }

    /// The reason the key vault named for a refusal: `reason_code` read
    /// against the error code that carried it (an unknown reason, or one on
    /// another code, is none).
    pub fn vault_reason(&self) -> Option<VaultReason> {
        match self {
            Self::Daemon { code, reason_code, .. } => {
                VaultReason::from_wire(code, reason_code.as_deref())
            }
            _ => None,
        }
    }

    /// Whether trying the same request again later may work: a transient
    /// outage, a lost link or a missed deadline. A refusal, an
    /// unauthenticated session and a failed trust check are not retried. A
    /// vault refusal is retried only when the vault is busy.
    pub fn is_retryable(&self) -> bool {
        if let Some(reason) = self.vault_reason() {
            return reason.retryable();
        }
        match self {
            Self::Daemon { code, .. } => RETRYABLE_CODES.contains(&code.as_str()),
            Self::Transport(_) | Self::Timeout => true,
        }
    }

    /// Short text for the user.
    pub fn message(&self) -> String {
        if let Some(reason) = self.vault_reason() {
            return vault_failure_key(reason).to_owned();
        }
        match self {
            Self::Daemon { code, .. } if code == RECONCILE_CODE => RECONCILE_KEY.to_owned(),
            Self::Daemon { code, .. } if code == "Unauthenticated" => {
                UNAUTHENTICATED_KEY.to_owned()
            }
            Self::Daemon { code, .. } if code == "TransportSecurity" => {
                TRANSPORT_SECURITY_KEY.to_owned()
            }
            Self::Daemon { code, .. } if code == "NoNodeSelected" => {
                NO_NODE_SELECTED_KEY.to_owned()
            }
            Self::Daemon { code, .. } if code == "NetworkingPending" => {
                NETWORKING_PENDING_KEY.to_owned()
            }
            Self::Daemon { code, .. } if code == "CustodySetupFailed" => {
                CUSTODY_SETUP_FAILED_KEY.to_owned()
            }
            Self::Daemon { message, .. } => message.clone(),
            // Transport text (a socket path, an OS error) is never a label.
            Self::Transport(_) => NETWORK_KEY.to_owned(),
            Self::Timeout => TIMEOUT_KEY.to_owned(),
        }
    }
}

/// The locale key that says why the key vault refused a request, one per
/// reason (no reason falls back to a generic string).
#[must_use]
pub fn vault_failure_key(reason: VaultReason) -> &'static str {
    use crate::translate::reason::key;
    match reason {
        VaultReason::Missing => key::VAULT_MISSING,
        VaultReason::InitPending => key::VAULT_INIT_PENDING,
        VaultReason::ImportPending => key::VAULT_IMPORT_PENDING,
        VaultReason::Corrupt => key::VAULT_CORRUPT,
        VaultReason::Permission => key::VAULT_PERMISSION,
        VaultReason::Locked => key::VAULT_LOCKED,
        VaultReason::Busy => key::VAULT_BUSY,
        VaultReason::PrimaryUnavailable => key::VAULT_PRIMARY_UNAVAILABLE,
        VaultReason::ModeMismatch => key::VAULT_MODE_MISMATCH,
    }
}

/// Locale key of the timeout message (translated by the UI).
pub const TIMEOUT_KEY: &str = "backend.failure.timeout";

/// Locale key of the message for a broken or missing connection.
pub const NETWORK_KEY: &str = "backend.failure.network";

/// Locale key of the message for a session the node refused as
/// unauthenticated (not retried).
pub const UNAUTHENTICATED_KEY: &str = "backend.failure.unauthenticated";

/// Locale key of the message for a failed TLS or pin check (not retried).
pub const TRANSPORT_SECURITY_KEY: &str = "backend.failure.transport_security";

/// Locale key of the message for an operation the daemon cannot replay.
pub const RECONCILE_KEY: &str = "backend.failure.reconcile";

/// Locale key of the message when no default node has been selected yet.
pub const NO_NODE_SELECTED_KEY: &str = "backend.failure.no_node_selected";

/// Locale key of the message when the account's node registration is still pending.
pub const NETWORKING_PENDING_KEY: &str = "backend.failure.networking_pending";

/// Locale key of the message when an account did not finish setup and cannot be unlocked.
pub const CUSTODY_SETUP_FAILED_KEY: &str = "backend.failure.custody_setup_failed";

/// Typed refusal when the daemon cannot safely replay an operation.
const RECONCILE_CODE: &str = "OperationReconciliationRequired";

/// How the daemon describes a method it does not know (product
/// `bus/daemon.rs`, `SdkError::LocalBus`).
const UNKNOWN_METHOD: &str = "unsupported local bus method";

/// How the client and the daemon describe a missed deadline.
const DEADLINE_EXCEEDED: &str = "request deadline exceeded";

/// Error codes the daemon puts on error frames (besides the typed surface
/// refusal codes, [`daemon_code`]). The transport codes are the product's
/// `docs/local_bus_errors.md`: `Unavailable` is a transient outage (a
/// retry may work), `Unauthenticated` and `TransportSecurity` are not
/// retried (sign in again, or repair the trusted binding, first).
const DAEMON_CODES: [&str; 16] = [
    "ValidationFailed",
    // The app lock holds the account closed (the lock screen, never a failure).
    "app_locked",
    RECONCILE_CODE,
    "Unavailable",
    "Unauthenticated",
    "TransportSecurity",
    "NoNodeSelected",
    "NetworkingPending",
    "CustodySetupFailed",
    "CapabilityDenied",
    "GrantInvalidated",
    "SignatureVerificationFailed",
    "RemoteAppApprovalRequired",
    CALL_CONTROL_CAPACITY,
    GROUP_STATE_CAPACITY,
    TRANSFER_REQUIRES_SYNC,
];

/// The typed refusal of an inbound call control past the per-call receipt
/// cap (`SdkError::CallControlReceiptCapacity`, CALL-FU-01 N3). It is final:
/// the daemon raises it only for the peer's incoming call updates, and the
/// receipts are released only when the call ends, so asking again never
/// helps. No local bus request is known to return it; the code is known so
/// that it is read as the daemon's answer, never as a lost connection.
pub const CALL_CONTROL_CAPACITY: &str = "CallControlReceiptCapacity";

/// The typed refusal of a group state change past a signed-state budget
/// (members, devices, bytes, requests or removal fences, GRP-SYNC-01). The
/// state is unchanged and nothing was discarded; a smaller change can work.
pub const GROUP_STATE_CAPACITY: &str = "GroupStateCapacity";

/// The typed refusal of a group change while the group's head is held for a
/// pending ownership transfer, or while the devices have not yet confirmed
/// the head (`transfer_requires_sync`, product `check_group_transfer_lease`).
/// Nothing was changed. It is not retried by the desktop: the hold ends when
/// the transfer completes or expires (up to about five minutes) and the user
/// asks again. Its `reason_code` says which hold it is.
pub const TRANSFER_REQUIRES_SYNC: &str = "transfer_requires_sync";

/// The daemon codes a retry may fix: a transient outage.
const RETRYABLE_CODES: [&str; 1] = ["Unavailable"];

/// The typed task refusal codes (`docs/conversation_tasks.md` of the
/// product) and the over-cap task delivery code.
const TASK_CODES: [&str; 18] = [
    "invalid_request",
    "invalid_event",
    "not_requester",
    "not_assignee",
    "not_member",
    "not_eligible_acceptor",
    "human_required",
    "stale_revision",
    "terminal",
    "task_stalled",
    "not_found",
    "already_exists",
    "no_local_role",
    "quota_exhausted",
    "rate_limited",
    "decision_consumed",
    "decision_mismatch",
    "TaskDeliveryTooLarge",
];

/// Whether `code` is a code the daemon puts on error frames: one of
/// [`DAEMON_CODES`], a typed task refusal ([`TASK_CODES`]) or a typed
/// surface refusal (`not_out_of_sync`, `too_large`, …, as the SDK defines
/// them).
fn daemon_code(code: &str) -> bool {
    DAEMON_CODES.contains(&code)
        || TASK_CODES.contains(&code)
        || serde_json::from_value::<ramflux_sdk::SurfaceRefusalCode>(serde_json::Value::from(code))
            .is_ok()
}

impl From<SdkError> for BusError {
    fn from(error: SdkError) -> Self {
        match error {
            // Both the client (no answer by the deadline) and the daemon (the
            // deadline passed before the request was applied) say so.
            SdkError::LocalBus(text) if text.contains(DEADLINE_EXCEEDED) => Self::Timeout,
            // An error frame reaches the client as `LocalBus("<code>: <message>")`.
            SdkError::LocalBus(text) => match text.split_once(": ") {
                Some((code, message)) if daemon_code(code) => Self::daemon(code, message),
                _ => Self::Transport(text),
            },
            // The vault named why it refused: kept as the typed refusal the
            // daemon sends, so the bus classifies it by its reason.
            SdkError::CustodyVault(reason) => {
                let mapped = vault_reason_of(reason);
                Self::Daemon {
                    retry_after_ms: reason.retry_after_ms(),
                    code: reason.wire_code().to_owned(),
                    message: reason.as_str().to_owned(),
                    reason_code: Some(mapped.code().to_owned()),
                    details: None,
                    cause: None,
                    code_attempts: None,
                }
            }
            other => Self::Transport(other.to_string()),
        }
    }
}

/// The desktop's vault reason for the product's, one arm per reason (a new
/// product reason does not compile until it is handled here).
#[must_use]
pub fn vault_reason_of(reason: ramflux_sdk::custody::CustodyVaultReason) -> VaultReason {
    use ramflux_sdk::custody::CustodyVaultReason as R;
    match reason {
        R::Missing => VaultReason::Missing,
        R::InitPending => VaultReason::InitPending,
        R::ImportPending => VaultReason::ImportPending,
        R::Corrupt => VaultReason::Corrupt,
        R::Permission => VaultReason::Permission,
        R::Locked => VaultReason::Locked,
        R::Busy => VaultReason::Busy,
        R::PrimaryUnavailable => VaultReason::PrimaryUnavailable,
        R::ModeMismatch => VaultReason::ModeMismatch,
        // Agent custody keys only: the desktop holds no primary for them.
        R::KeyUnavailable => VaultReason::PrimaryUnavailable,
        // No Secret Service reachable (Linux): there is no vault to use.
        R::Unavailable => VaultReason::Missing,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn only_an_unknown_method_says_an_api_is_missing() {
        let unknown = BusError::daemon(
            "ValidationFailed",
            "local bus error: unsupported local bus method: contact.requests.list",
        );
        assert!(unknown.is_unknown_method());
        let locked = BusError::daemon("ValidationFailed", "local bus error: account not open: a");
        assert!(!locked.is_unknown_method());
        assert!(!BusError::daemon("Unavailable", "down").is_unknown_method());
        assert!(!BusError::Timeout.is_unknown_method());
    }

    #[test]
    fn error_frames_become_daemon_errors_and_the_rest_transport() {
        let daemon = BusError::from(SdkError::LocalBus(
            "ValidationFailed: local bus error: account not open: a".to_owned(),
        ));
        assert_eq!(
            daemon,
            BusError::daemon("ValidationFailed", "local bus error: account not open: a")
        );
        assert!(!daemon.is_connection_lost());
        let broken = BusError::from(SdkError::Io(std::io::Error::other("broken pipe")));
        assert!(broken.is_connection_lost());
        let odd = BusError::from(SdkError::LocalBus("unexpected local bus frame".to_owned()));
        assert!(odd.is_connection_lost());
        let closed = BusError::from(SdkError::LocalBus("local bus connection closed".to_owned()));
        assert!(closed.is_connection_lost());
        // A typed surface refusal is the daemon's answer, not a lost link.
        let refused = BusError::from(SdkError::LocalBus(
            "not_out_of_sync: surface is not out of sync".to_owned(),
        ));
        assert_eq!(refused, BusError::daemon("not_out_of_sync", "surface is not out of sync"));
        assert!(!refused.is_connection_lost());
    }

    #[test]
    fn error_frames_keep_their_typed_reason_and_details() {
        let body = |message: &str| ramflux_sdk::LocalBusErrorBody {
            details: Some(Box::new(json!({ "principal_id": "ana" }))),
            reason_code: Some("root_replacement_confirmation_required".to_owned()),
            code: "ValidationFailed".to_owned(),
            message: message.to_owned(),
            retry_after_ms: None,
            cause: None,
        };
        let refused = BusError::from_error_body(Some(body("contact root replacement")));
        assert_eq!(refused.reason_code(), Some("root_replacement_confirmation_required"));
        assert!(
            matches!(&refused, BusError::Daemon { details: Some(d), .. } if d["principal_id"] == "ana")
        );
        assert!(!refused.is_connection_lost());
        let late = BusError::from_error_body(Some(body("request deadline exceeded")));
        assert_eq!(late, BusError::Timeout);
        // A retryable lookup failure is the daemon's answer, not a lost link.
        let unavailable =
            BusError::from(SdkError::LocalBus("Unavailable: contact lookup unavailable".into()));
        assert!(matches!(&unavailable, BusError::Daemon { code, .. } if code == "Unavailable"));
        // The transport codes are answers too; only an outage is retried.
        let outage = BusError::from(SdkError::LocalBus("Unavailable: QUIC deadline".into()));
        assert!(!outage.is_connection_lost() && outage.is_retryable());
        for code in ["Unauthenticated", "TransportSecurity"] {
            let refused = BusError::from(SdkError::LocalBus(format!("{code}: tls")));
            assert!(matches!(&refused, BusError::Daemon { code: c, .. } if c == code));
            assert!(!refused.is_connection_lost() && !refused.is_retryable(), "{code}");
            assert!(refused.message().starts_with("backend.failure."), "{code}: a clear text");
        }
        // The new typed capacity refusals are answers, not a lost link, and
        // neither is worth asking again.
        let capped = BusError::from(SdkError::LocalBus(
            "CallControlReceiptCapacity: voice call control receipt capacity exhausted at 128 receipts"
                .to_owned(),
        ));
        assert!(!capped.is_connection_lost() && !capped.is_retryable());
        let full = BusError::from(SdkError::LocalBus("GroupStateCapacity: full".to_owned()));
        assert!(!full.is_connection_lost() && !full.is_retryable());
        // So is a typed task refusal, and an over-cap task delivery.
        for code in ["stale_revision", "quota_exhausted", "TaskDeliveryTooLarge"] {
            let refused = BusError::from(SdkError::LocalBus(format!("{code}: no")));
            assert_eq!(refused, BusError::daemon(code, "no"));
        }
    }

    #[test]
    fn every_sdk_task_refusal_code_is_a_daemon_code() {
        use ramflux_sdk::TaskRefusalCode as C;
        let all = [
            C::RateLimited,
            C::InvalidRequest,
            C::InvalidEvent,
            C::NotRequester,
            C::NotAssignee,
            C::NotMember,
            C::NotEligibleAcceptor,
            C::HumanRequired,
            C::StaleRevision,
            C::Terminal,
            C::TaskStalled,
            C::NotFound,
            C::AlreadyExists,
            C::NoLocalRole,
            C::SignerQuotaExhausted,
            C::TaskQuotaExhausted,
            C::DecisionConsumed,
            C::DecisionMismatch,
        ];
        for code in all {
            assert!(daemon_code(code.as_str()), "{}", code.as_str());
        }
    }

    #[test]
    fn missed_deadlines_on_either_side_are_timeouts() {
        let client = BusError::from(SdkError::LocalBus("request deadline exceeded".to_owned()));
        assert_eq!(client, BusError::Timeout);
        let daemon = BusError::from(SdkError::LocalBus(
            "ValidationFailed: local bus error: request deadline exceeded or outside supported \
             clock range"
                .to_owned(),
        ));
        assert_eq!(daemon, BusError::Timeout);
        assert!(!daemon.is_connection_lost());
        assert_eq!(daemon.message(), TIMEOUT_KEY);
    }

    #[test]
    fn a_retry_the_daemon_cannot_replay_asks_the_user_to_check() {
        let refused = BusError::from(SdkError::LocalBus(
            "OperationReconciliationRequired: storage error: operation requires \
             reconciliation: desk-op-1"
                .to_owned(),
        ));
        assert!(matches!(&refused, BusError::Daemon { code, .. } if code == RECONCILE_CODE));
        assert_eq!(refused.message(), RECONCILE_KEY);
    }

    #[test]
    fn reconciliation_refusal_is_matched_by_code() {
        let error = BusError::from_error_body(Some(ramflux_sdk::LocalBusErrorBody {
            code: RECONCILE_CODE.to_owned(),
            message: "storage error: operation requires reconciliation: desk-op-1".to_owned(),
            reason_code: None,
            details: None,
            retry_after_ms: None,
            cause: None,
        }));
        assert_eq!(error.message(), RECONCILE_KEY);
        assert!(!error.is_retryable());
        assert!(!error.is_connection_lost());
        let flattened = BusError::from(SdkError::LocalBus(format!(
            "{RECONCILE_CODE}: storage error: operation requires reconciliation: desk-op-1"
        )));
        assert_eq!(flattened.message(), RECONCILE_KEY);
        let unrelated = BusError::daemon(
            "ValidationFailed",
            "storage error: event id conflict: operation requires reconciliation: ordinary-event-id",
        );
        assert_eq!(
            unrelated.message(),
            "storage error: event id conflict: operation requires reconciliation: ordinary-event-id"
        );
    }

    #[test]
    fn no_node_selected_and_networking_pending_map_to_locale_keys() {
        let no_node = BusError::daemon("NoNodeSelected", "no default node selected");
        assert_eq!(no_node.message(), NO_NODE_SELECTED_KEY);
        assert!(!no_node.is_connection_lost());

        let pending = BusError::daemon(
            "NetworkingPending",
            "born-v3 network registration is pending; legacy proofs are forbidden",
        );
        assert_eq!(pending.message(), NETWORKING_PENDING_KEY);
        assert!(!pending.is_connection_lost());

        let flattened_no_node =
            BusError::from(SdkError::LocalBus("NoNodeSelected: no node selected".to_owned()));
        assert_eq!(flattened_no_node.message(), NO_NODE_SELECTED_KEY);

        let flattened_pending = BusError::from(SdkError::LocalBus(
            "NetworkingPending: born-v3 network registration is pending".to_owned(),
        ));
        assert_eq!(flattened_pending.message(), NETWORKING_PENDING_KEY);

        let setup_failed = BusError::daemon(
            "CustodySetupFailed",
            "account acct-1 did not finish setup; its reservation is latched and cannot be unlocked",
        );
        assert_eq!(setup_failed.message(), CUSTODY_SETUP_FAILED_KEY);
        assert!(!setup_failed.is_connection_lost());
        assert!(!setup_failed.is_retryable());

        let flattened_setup_failed = BusError::from(SdkError::LocalBus(
            "CustodySetupFailed: account acct-1 did not finish setup".to_owned(),
        ));
        assert_eq!(flattened_setup_failed.message(), CUSTODY_SETUP_FAILED_KEY);
    }

    #[test]
    fn secrets_are_spliced_only_into_the_wire_body() {
        let request = BusRequest::new(Some("a"), "account", "account.unlock", json!({}))
            .with_secret("passphrase", SecretInput::new("river"));
        assert_eq!(request.body, json!({}));
        assert!(!format!("{request:?}").contains("river"));
        let wire = request.wire_body();
        assert_eq!(wire["passphrase"], "river");
        wipe(wire);
    }
}
