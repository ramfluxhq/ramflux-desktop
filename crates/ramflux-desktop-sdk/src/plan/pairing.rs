// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Device pairing (`device.pair.*`) request builders, link-code parser,
//! confirmation QR encoder, SAS symbol table (1-based 1–64), and result parser.
//!
//! Invitation tokens are temporary bearer credentials: they live only in
//! zeroizing [`SecretInput`] buffers or [`BusRequest::with_json`] secret fields
//! (which wipe on drop), never enter `Store`, and are redacted in every
//! [`fmt::Debug`] representation.

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ramflux_crypto::custody::pairing::SAS_EMOJI;
use ramflux_desktop_core::SecretInput;
use serde_json::{Map, Value, json};
use unicode_general_category::{GeneralCategory, get_general_category};
use zeroize::Zeroizing;

use crate::bus::{BusError, BusRequest};

/// Text prefix of a copied device-pairing link code (`PAIR-01` §2).
pub const LINK_CODE_PREFIX: &str = "ramflux-pair-v2:";

/// Text prefix of a joiner-initiated QR rendezvous payload (`JOINER-QR-RENDEZVOUS-CONTRACT-01`).
pub const JOIN_QR_PREFIX: &str = "ramflux-pair-qr-v2:";

/// Default official Ramflux node origin used when no custom node URL is selected.
pub const DEFAULT_NODE_ORIGIN: &str = "https://node.ramflux.org";

/// Optional URI prefix accepted if a copied pairing code is wrapped as a URI.
pub const LINK_URI_PREFIX: &str = "ramflux://pair";

/// Maximum accepted byte length of a link code or scanned invitation JSON.
pub const MAX_TOKEN_BYTES: usize = 32 * 1024;

/// Maximum byte length of a confirmation QR payload (`SasComparison.v1`).
pub const MAX_CONFIRMATION_QR_BYTES: usize = 4 * 1024;

/// Maximum UTF-8 byte length of a pairing device display name (`local_dto::name`).
pub const MAX_DEVICE_NAME_BYTES: usize = 128;

/// Capabilities granted to a linked device (all five, sorted lexicographically).
pub const CAPABILITIES: [&str; 5] = ["call", "group", "message", "register", "sync"];

/// Branch lease duration for a linked device: 30 days (`PAIR-01` §3).
pub const LEASE_SECS: u64 = 2_592_000;

/// Schema name of the confirmation QR payload (`PAIR-01` §2).
pub const SAS_COMPARISON_SCHEMA: &str = "ramflux.pairing.SasComparison.v1";

/// Polling interval while a pairing modal or screen is visible (`PAIR-01` §1).
pub const STATUS_POLL: Duration = Duration::from_secs(2);

/// Backoff delay before retrying a transient `device.pair.join_qr` open failure
/// (`ResumeRequired`, `Offline`, or transport/request timeout) once automatically.
pub const JOIN_QR_RETRY_BACKOFF: Duration = Duration::from_millis(500);

/// Model label for this desktop platform (`PAIR-01` §3; never the host name).
#[must_use]
pub const fn device_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Mac"
    } else if cfg!(target_os = "windows") {
        "Windows PC"
    } else {
        "Linux computer"
    }
}

/// Platform identifier from the closed set (`macos`, `linux`, `windows`).
#[must_use]
pub const fn platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    }
}

/// Extracts the canonical HTTP(S) origin (`scheme://authority`) from a node URL
/// or discovery URL, stripping any path, query, fragment, or trailing slash.
#[must_use]
pub fn normalize_node_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let (scheme, rest) = if let Some(rest) = trimmed.strip_prefix("https://") {
        ("https://", rest)
    } else {
        ("http://", trimmed.strip_prefix("http://")?)
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default().trim();
    if authority.is_empty() {
        return None;
    }
    Some(format!("{scheme}{authority}"))
}

/// Validates and trims a device display name according to Core's `local_dto::name`
/// rules: non-empty, at most 128 UTF-8 bytes, and free of Unicode control (`Cc`)
/// or format (`Cf`) characters.
#[must_use]
pub fn valid_device_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_DEVICE_NAME_BYTES {
        return None;
    }
    if trimmed.chars().any(|ch| {
        matches!(get_general_category(ch), GeneralCategory::Control | GeneralCategory::Format)
    }) {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Generates a fresh local account identifier (`acct-<32 hex chars>`) for a
/// joining device ceremony.
///
/// # Errors
///
/// Returns a message when the operating system cannot supply randomness.
pub fn fresh_join_account_id() -> Result<String, String> {
    let random = Zeroizing::new(
        ramflux_crypto::random_32().map_err(|error| format!("no randomness: {error}"))?,
    );
    let hex: String = random.iter().take(16).map(|b| format!("{b:02x}")).collect();
    Ok(format!("acct-{hex}"))
}

/// One of the seven SAS verification symbols with 1-based numbering (1–64).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SasSymbol {
    /// Emoji glyph from `ramflux_crypto::custody::pairing::SAS_EMOJI`.
    pub glyph: &'static str,
    /// English emoji name.
    pub name: &'static str,
    /// 1-based number (`index + 1`, 1..=64) shown in tabular figures.
    pub number: u8,
}

/// Maps seven `emoji_indices` (0..64) into [`SasSymbol`] entries with 1-based
/// numbering (1–64). Returns `None` if there are not exactly 7 valid indices.
#[must_use]
pub fn sas_symbols(indices: &[u8]) -> Option<Vec<SasSymbol>> {
    if indices.len() != 7 {
        return None;
    }
    let mut out = Vec::with_capacity(7);
    for &idx in indices {
        let (glyph, name) = *SAS_EMOJI.get(usize::from(idx))?;
        out.push(SasSymbol { glyph, name, number: idx + 1 });
    }
    Some(out)
}

/// Local validation refusal when parsing a pasted or scanned link code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairingInputError {
    /// Not a valid Ramflux link code or invitation JSON.
    NotALinkCode,
    /// The invitation's `expires_at` has already passed.
    Expired,
    /// This device is already linked to the invitation's account anchor.
    AlreadyLinked,
}

/// Parsed invitation token held on the joiner until `device.pair.join` returns.
///
/// Only the public metadata fields permitted by `PAIR-01` §2 are extracted; the
/// full canonical token JSON stays in a zeroizing [`SecretInput`] buffer and is
/// never printed in [`fmt::Debug`].
pub struct PairingCodeInput {
    /// Public invitation request id (matches the pairing `operation_id`).
    pub request_id: Option<String>,
    /// Public expiry timestamp (unix seconds).
    pub expires_at: u64,
    /// Public account anchor (checked only against local accounts, never shown).
    pub account_anchor: Option<String>,
    /// Public node discovery origin, when present.
    pub public_origin: Option<String>,
    /// Expected node key, when present.
    pub node_key: Option<String>,
    /// Raw canonical invitation JSON passed unchanged to `device.pair.join`.
    token: SecretInput,
}

impl fmt::Debug for PairingCodeInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingCodeInput")
            .field("expires_at", &self.expires_at)
            .field("has_request_id", &self.request_id.is_some())
            .field("has_origin", &self.public_origin.is_some())
            .field("token", &"[REDACTED]")
            .finish()
    }
}

/// Unwraps an optional `ramflux://pair?code=...` or `ramflux://pair/...` URI
/// wrapper, returning the inner payload slice to decode.
fn unwrap_pairing_uri(trimmed: &str) -> &str {
    let Some(rest) = trimmed.strip_prefix(LINK_URI_PREFIX) else {
        return trimmed;
    };
    if let Some(query) = rest.strip_prefix('?') {
        for pair in query.split('&') {
            if let Some((key, value)) = pair.split_once('=')
                && matches!(key, "code" | "token" | "invite")
                && !value.is_empty()
            {
                return value;
            }
        }
    }
    if let Some(path) = rest.strip_prefix('/')
        && !path.is_empty()
    {
        return path;
    }
    trimmed
}

impl PairingCodeInput {
    /// Parses a trimmed QR JSON string, `ramflux-pair-v2:` link code, or
    /// `ramflux://pair` wrapped link code, enforcing size limits, header schema,
    /// expiry, and duplicate-account checks (`PAIR-01` §2 & §5 J2).
    ///
    /// # Errors
    ///
    /// Returns [`PairingInputError`] if the input is malformed, expired, or
    /// already linked on this device.
    pub fn parse(
        raw: &str,
        now_secs: u64,
        existing_anchors: &[&str],
    ) -> Result<Self, PairingInputError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() > MAX_TOKEN_BYTES {
            return Err(PairingInputError::NotALinkCode);
        }
        let candidate = unwrap_pairing_uri(trimmed);
        let json_bytes = if let Some(encoded) = candidate.strip_prefix(LINK_CODE_PREFIX) {
            let decoded = ramflux_protocol::decode_base64url(encoded)
                .map_err(|_| PairingInputError::NotALinkCode)?;
            if decoded.len() > MAX_TOKEN_BYTES {
                return Err(PairingInputError::NotALinkCode);
            }
            String::from_utf8(decoded).map_err(|_| PairingInputError::NotALinkCode)?
        } else if candidate.starts_with('{') {
            candidate.to_owned()
        } else {
            return Err(PairingInputError::NotALinkCode);
        };
        let value: Value =
            serde_json::from_str(&json_bytes).map_err(|_| PairingInputError::NotALinkCode)?;
        let Some(obj) = value.as_object() else {
            return Err(PairingInputError::NotALinkCode);
        };
        // Header check: must be an InviteToken schema or carry invitation.body.expires_at.
        let schema_ok =
            obj.get("schema").and_then(Value::as_str).is_some_and(|s| s.contains("InviteToken"));
        let inv_body = obj.get("invitation").and_then(|inv| inv.get("body"));
        let expires_at = inv_body
            .and_then(|b| b.get("expires_at"))
            .and_then(Value::as_u64)
            .or_else(|| obj.get("expires_at").and_then(Value::as_u64));
        let Some(expires_at) = expires_at else {
            return Err(PairingInputError::NotALinkCode);
        };
        if !schema_ok && obj.get("invitation").is_none() {
            return Err(PairingInputError::NotALinkCode);
        }
        if expires_at <= now_secs {
            return Err(PairingInputError::Expired);
        }
        let request_id = inv_body
            .and_then(|b| b.get("request_id"))
            .and_then(Value::as_str)
            .or_else(|| obj.get("request_id").and_then(Value::as_str))
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let account_anchor = obj
            .get("account_anchor")
            .and_then(Value::as_str)
            .or_else(|| inv_body.and_then(|b| b.get("account_anchor")).and_then(Value::as_str))
            .map(str::to_owned);
        if let Some(anchor) = account_anchor.as_deref()
            && existing_anchors.contains(&anchor)
        {
            return Err(PairingInputError::AlreadyLinked);
        }
        let public_origin = obj
            .get("public_origin")
            .and_then(Value::as_str)
            .or_else(|| inv_body.and_then(|b| b.get("public_origin")).and_then(Value::as_str))
            .map(str::to_owned);
        let node_key = obj
            .get("node_key")
            .and_then(Value::as_str)
            .or_else(|| inv_body.and_then(|b| b.get("node_key")).and_then(Value::as_str))
            .map(str::to_owned);
        Ok(Self {
            request_id,
            expires_at,
            account_anchor,
            public_origin,
            node_key,
            token: SecretInput::new(json_bytes),
        })
    }

    /// Consumes this input and returns the zeroizing token buffer.
    #[must_use]
    pub fn into_token(self) -> SecretInput {
        self.token
    }

    /// Borrows the zeroizing token buffer.
    #[must_use]
    pub fn token(&self) -> &SecretInput {
        &self.token
    }
}

/// Encodes canonical invitation JSON bytes into a one-line `ramflux-pair-v2:`
/// link code held in a zeroizing buffer (`PAIR-01` §2).
#[must_use]
pub fn encode_link_code(canonical_json: &SecretInput) -> SecretInput {
    let encoded = ramflux_protocol::encode_base64url(canonical_json.expose().as_bytes());
    SecretInput::new(format!("{LINK_CODE_PREFIX}{encoded}"))
}

/// Encodes the joiner's confirmation QR payload (`ramflux.pairing.SasComparison.v1`,
/// sorted keys, no whitespace, ≤ 4,096 bytes, `PAIR-01` §2).
///
/// # Errors
///
/// Returns an error if `emoji_indices` is invalid or the encoded payload exceeds
/// [`MAX_CONFIRMATION_QR_BYTES`].
pub fn encode_confirmation_qr(
    operation_id: &str,
    generation: u64,
    transcript_hash: &str,
    emoji_indices: &[u8],
) -> Result<String, String> {
    let symbols = sas_symbols(emoji_indices)
        .ok_or_else(|| "confirmation QR requires 7 valid SAS indices".to_owned())?;
    let names: Vec<&'static str> = symbols.iter().map(|s| s.name).collect();
    // Keys inserted in lexicographical order for canonical JSON.
    let mut map = Map::new();
    map.insert("generation".into(), json!(generation));
    map.insert("names".into(), json!(names));
    map.insert("operation_id".into(), json!(operation_id));
    map.insert("role".into(), json!("responder"));
    map.insert("schema".into(), json!(SAS_COMPARISON_SCHEMA));
    map.insert("transcript_hash".into(), json!(transcript_hash));
    map.insert("version".into(), json!(1));
    let encoded = serde_json::to_string(&Value::Object(map))
        .map_err(|e| format!("cannot encode confirmation QR: {e}"))?;
    if encoded.len() > MAX_CONFIRMATION_QR_BYTES {
        return Err("confirmation QR exceeds 4096 bytes".to_owned());
    }
    Ok(encoded)
}

/// Closed state enum for a Joiner-Initiated QR Rendezvous slot
/// (`ramflux.pairing.RendezvousStatus.v2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RendezvousState {
    /// Waiting for the primary device to scan the QR code.
    Waiting,
    /// The primary device scanned the QR code and delivered an invitation.
    Delivered,
    /// The QR slot expired before being accepted.
    Expired,
    /// The QR slot was cancelled.
    Cancelled,
}

impl RendezvousState {
    /// Parses the closed wire string (`"waiting" | "delivered" | "expired" | "cancelled"`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "waiting" => Some(Self::Waiting),
            "delivered" => Some(Self::Delivered),
            "expired" => Some(Self::Expired),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }
}

/// Parsed `ramflux.pairing.RendezvousReady.v2` outcome (`tag: "rendezvous"`).
#[derive(Clone, PartialEq, Eq)]
pub struct RendezvousReady {
    /// 43-char base64url rendezvous slot identifier.
    pub rendezvous_id: String,
    /// Compact QR payload (`ramflux-pair-qr-v2:<base64url>`).
    pub qr_payload: String,
    /// Target node origin URL.
    pub node_origin: String,
    /// Unix timestamp (seconds) when the QR slot expires.
    pub expires_at: u64,
}

impl fmt::Debug for RendezvousReady {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RendezvousReady")
            .field("rendezvous_id", &self.rendezvous_id)
            .field("node_origin", &self.node_origin)
            .field("expires_at", &self.expires_at)
            .field("qr_payload_len", &self.qr_payload.len())
            .finish()
    }
}

impl RendezvousReady {
    /// Parses a `ramflux.pairing.RendezvousReady.v2` value (either the inner
    /// object or an outer `LocalResult.v2` envelope with `outcome.tag == "rendezvous"`).
    #[must_use]
    pub fn parse(value: &Value) -> Option<Self> {
        let body = value
            .get("outcome")
            .filter(|o| o.get("tag").and_then(Value::as_str) == Some("rendezvous"))
            .and_then(|o| o.get("value"))
            .unwrap_or(value);
        let rendezvous_id =
            body.get("rendezvous_id").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
        let qr_payload =
            body.get("qr_payload").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
        let node_origin =
            body.get("node_origin").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
        let expires_at = body.get("expires_at").and_then(Value::as_u64)?;
        Some(Self { rendezvous_id, qr_payload, node_origin, expires_at })
    }
}

/// Parsed `ramflux.pairing.RendezvousStatus.v2` outcome (`tag: "rendezvous_status"`
/// or `device.pairing.event` `tag: "rendezvous"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RendezvousStatus {
    /// 43-char base64url rendezvous slot identifier.
    pub rendezvous_id: String,
    /// Current state of the rendezvous slot.
    pub state: RendezvousState,
    /// Unix timestamp (seconds) when the QR slot expires.
    pub expires_at: u64,
}

impl RendezvousStatus {
    /// Parses a `ramflux.pairing.RendezvousStatus.v2` value (either the inner
    /// object or an outer `LocalResult.v2` / `LocalEvent.v2` envelope).
    #[must_use]
    pub fn parse(value: &Value) -> Option<Self> {
        let body = value
            .get("outcome")
            .filter(|o| {
                matches!(
                    o.get("tag").and_then(Value::as_str),
                    Some("rendezvous_status" | "rendezvous")
                )
            })
            .and_then(|o| o.get("value"))
            .unwrap_or(value);
        let rendezvous_id =
            body.get("rendezvous_id").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
        let state = body.get("state").and_then(Value::as_str).and_then(RendezvousState::parse)?;
        let expires_at = body.get("expires_at").and_then(Value::as_u64)?;
        Some(Self { rendezvous_id, state, expires_at })
    }
}

/// Parsed `ramflux.pairing.LocalResult.v2` daemon response.
///
/// Any `invite_token` stays in a zeroizing [`SecretInput`] and is redacted in
/// [`fmt::Debug`].
#[derive(Default)]
pub struct PairingLocalResult {
    /// Ceremony operation id, when present.
    pub operation_id: Option<String>,
    /// Ceremony generation counter.
    pub generation: u64,
    /// Current phase (`invited`, `commitments`, `revealed`, `sas_pending`,
    /// `mutually_confirmed`, `proposal_pending`, `prepared`, `submitted`,
    /// `acknowledged`, `accepted`, `published`, `locally_installed`,
    /// `completed`, `expired`, `cancelled`, `rejected`).
    pub phase: String,
    /// Untrusted peer device label reported by the peer.
    pub peer_display_name: Option<String>,
    /// Seven SAS emoji indices when in `sas_pending`.
    pub emoji_indices: Vec<u8>,
    /// Transcript hash bound to `confirm` and `approve`.
    pub transcript_hash: Option<String>,
    /// Proposal hash bound to `approve`.
    pub proposal_hash: Option<String>,
    /// Unix timestamp (seconds) when the invitation expires.
    pub expires_at: Option<u64>,
    /// SDK error / refusal code when the ceremony failed or refused.
    pub error_code: Option<String>,
    /// Suggested backoff (milliseconds) when `error_code == Some("Busy")`.
    pub retry_after_ms: Option<u64>,
    /// Parsed QR rendezvous slot opened by `device.pair.join_qr`.
    pub rendezvous: Option<RendezvousReady>,
    /// Parsed QR rendezvous status returned by `device.pair.join_qr.status` (or event).
    pub rendezvous_status: Option<RendezvousStatus>,
    /// Canonical invitation token JSON returned by `device.pair.begin`.
    invite_token: Option<SecretInput>,
}

impl fmt::Debug for PairingLocalResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingLocalResult")
            .field("operation_id", &self.operation_id)
            .field("generation", &self.generation)
            .field("phase", &self.phase)
            .field("error_code", &self.error_code)
            .field("has_rendezvous", &self.rendezvous.is_some())
            .field("rendezvous_status", &self.rendezvous_status)
            .field("has_invite_token", &self.invite_token.is_some())
            .finish()
    }
}

impl PairingLocalResult {
    /// Parses a `device.pair.*` daemon answer (`ramflux.pairing.LocalResult.v2`).
    ///
    /// Supports Core's tagged `outcome` envelope (`begin` / `update` /
    /// `full_status` / `rendezvous` / `rendezvous_status` / `error`) and flat
    /// object fixtures.
    #[must_use]
    pub fn parse(value: &Value) -> Self {
        if let Some(outcome) = value.get("outcome") {
            return match outcome.get("tag").and_then(Value::as_str) {
                Some("error") => {
                    let err = outcome.get("error").unwrap_or(outcome);
                    Self {
                        error_code: err
                            .get("code")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned),
                        retry_after_ms: err.get("retry_after_ms").and_then(Value::as_u64),
                        ..Self::default()
                    }
                }
                Some("begin") => {
                    let body = outcome.get("value").unwrap_or(outcome);
                    let mut parsed = Self::parse_fields(body);
                    if parsed.phase.is_empty() {
                        parsed.phase = "invited".to_owned();
                    }
                    parsed
                }
                Some("update" | "full_status") => {
                    let body = outcome.get("value").unwrap_or(outcome);
                    Self::parse_fields(body)
                }
                Some("rendezvous") => {
                    let body = outcome.get("value").unwrap_or(outcome);
                    if let Some(ready) = RendezvousReady::parse(body) {
                        Self {
                            expires_at: Some(ready.expires_at),
                            rendezvous: Some(ready),
                            ..Self::default()
                        }
                    } else if let Some(status) = RendezvousStatus::parse(body) {
                        Self {
                            expires_at: Some(status.expires_at),
                            rendezvous_status: Some(status),
                            ..Self::default()
                        }
                    } else {
                        Self::parse_fields(body)
                    }
                }
                Some("rendezvous_status") => {
                    let body = outcome.get("value").unwrap_or(outcome);
                    if let Some(status) = RendezvousStatus::parse(body) {
                        Self {
                            expires_at: Some(status.expires_at),
                            rendezvous_status: Some(status),
                            ..Self::default()
                        }
                    } else {
                        Self::parse_fields(body)
                    }
                }
                _ => Self::parse_fields(value),
            };
        }
        Self::parse_fields(value)
    }

    fn parse_fields(value: &Value) -> Self {
        let operation_id = value.get("operation_id").and_then(Value::as_str).map(str::to_owned);
        let generation = value.get("generation").and_then(Value::as_u64).unwrap_or(0);
        let phase = value.get("phase").and_then(Value::as_str).unwrap_or_default().to_owned();
        let peer_display_name = value
            .get("peer_name")
            .or_else(|| value.get("peer_display_name"))
            .or_else(|| value.get("peer_device_label"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let emoji_indices = value
            .get("emoji_indices")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter().filter_map(|v| v.as_u64().and_then(|n| u8::try_from(n).ok())).collect()
            })
            .unwrap_or_default();
        let transcript_hash =
            value.get("transcript_hash").and_then(Value::as_str).map(str::to_owned);
        let proposal_hash = value.get("proposal_hash").and_then(Value::as_str).map(str::to_owned);
        let expires_at = value.get("expires_at").and_then(Value::as_u64).or_else(|| {
            value
                .get("invite_token")
                .and_then(|t| t.get("invitation"))
                .and_then(|inv| inv.get("body"))
                .and_then(|b| b.get("expires_at"))
                .and_then(Value::as_u64)
        });
        let error_code = value
            .get("error_code")
            .or_else(|| value.get("result"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let retry_after_ms = value.get("retry_after_ms").and_then(Value::as_u64);
        let invite_token = value
            .get("invite_token")
            .and_then(|tok| serde_json::to_string(tok).ok().map(SecretInput::new));
        Self {
            operation_id,
            generation,
            phase,
            peer_display_name,
            emoji_indices,
            transcript_hash,
            proposal_hash,
            expires_at,
            error_code,
            retry_after_ms,
            rendezvous: None,
            rendezvous_status: None,
            invite_token,
        }
    }

    /// Borrows the zeroizing invitation token buffer, if present.
    #[must_use]
    pub fn invite_token(&self) -> Option<&SecretInput> {
        self.invite_token.as_ref()
    }

    /// Takes ownership of the zeroizing invitation token buffer without cloning.
    #[must_use]
    pub fn take_invite_token(&mut self) -> Option<SecretInput> {
        self.invite_token.take()
    }

    /// Clears the in-memory invitation token buffer (called on leaving I2).
    pub fn clear_invite_token(&mut self) {
        self.invite_token = None;
    }
}

/// Whether a pairing refusal or error code denotes a transient network or
/// timeout condition (`ResumeRequired`, `Offline`, or timeout) that may
/// succeed after a brief retry.
#[must_use]
pub fn is_transient_pairing_network_code(code: &str) -> bool {
    code.eq_ignore_ascii_case("ResumeRequired")
        || code.eq_ignore_ascii_case("resume_required")
        || code.eq_ignore_ascii_case("Offline")
        || code.eq_ignore_ascii_case("Timeout")
        || code.eq_ignore_ascii_case("TimedOut")
}

fn is_generic_bus_wrapper(code: &str) -> bool {
    code.is_empty() || matches!(code, "LocalBus" | "ValidationFailed" | "abi.failed")
}

/// Extracts a typed pairing refusal code from a [`BusError`].
///
/// Core's `SdkError::PairingCode(code)` reports `"pairing <Code>"` in `message`
/// when no structured `reason_code` is attached (including `"NodeMismatch"`),
/// unknown daemon methods map to `"UnsupportedMethod"`, and transient transport,
/// timeout, or `"ResumeRequired"` failures map to `"Offline"`.
#[must_use]
pub fn bus_error_code(error: &BusError) -> &str {
    if error.is_unknown_method() {
        return "UnsupportedMethod";
    }
    match error {
        BusError::Transport(_) | BusError::Timeout => "Offline",
        BusError::Daemon { reason_code, code, message, details, cause, .. } => {
            let raw = if let Some(reason) = reason_code.as_deref().filter(|s| !s.is_empty()) {
                reason
            } else if let Some(pairing_code) = message.strip_prefix("pairing ")
                && let Some(token) =
                    pairing_code.split_whitespace().next().filter(|s| !s.is_empty())
            {
                token
            } else if is_generic_bus_wrapper(code)
                && let Some(detail_code) = details
                    .as_deref()
                    .and_then(|d| d.get("pairing").or_else(|| d.get("name")))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            {
                detail_code
            } else if is_generic_bus_wrapper(code)
                && cause.as_deref().is_some_and(|c| c.kind.eq_ignore_ascii_case("TimedOut"))
            {
                return "Offline";
            } else if !code.is_empty() {
                code.as_str()
            } else {
                "Generic"
            };
            if is_transient_pairing_network_code(raw) { "Offline" } else { raw }
        }
    }
}

/// Whether a `device.pair.join_qr` bus failure is a transient network or
/// timeout error (`ResumeRequired`, `Offline`, or transport/request timeout)
/// eligible for a single automatic retry.
///
/// Permanent errors (`NodeMismatch`, `Unsupported`, `UnsupportedMethod`,
/// `InvalidNodeUrl`, `PairingDisabled`, `Cancelled`, `CustodySetupFailed`,
/// etc.) always return `false`.
#[must_use]
pub fn is_retryable_join_qr_error(error: &BusError) -> bool {
    !error.is_unknown_method() && bus_error_code(error) == "Offline"
}

/// Whether a parsed `PairingLocalResult` from `device.pair.join_qr` reports a
/// transient retryable network or timeout code (`ResumeRequired` / `Offline`).
#[must_use]
pub fn is_retryable_join_qr_result(result: &PairingLocalResult) -> bool {
    result.error_code.as_deref().is_some_and(is_transient_pairing_network_code)
}

/// Whether Cancel must be hidden because the ceremony is already finalizing
/// (`PAIR-01` §4 I7 & §5 J8).
#[must_use]
pub fn should_hide_cancel(phase: &str) -> bool {
    matches!(
        phase,
        "prepared"
            | "submitted"
            | "acknowledged"
            | "accepted"
            | "published"
            | "locally_installed"
            | "completed"
    )
}

/// Silent retry-once delay when the daemon or node answers `Busy` (`PAIR-01` §8).
///
/// `attempt == 0` returns `Some(delay)` (clamped to 100 ms..=10 s); subsequent
/// attempts return `None` so the UI shows the busy refusal instead of looping.
#[must_use]
pub fn busy_retry_delay(result: &PairingLocalResult, attempt: u8) -> Option<Duration> {
    if attempt > 0 || result.error_code.as_deref() != Some("Busy") {
        return None;
    }
    let ms = result.retry_after_ms.unwrap_or(1_000).clamp(100, 10_000);
    Some(Duration::from_millis(ms))
}

/// Verifies that the re-read `status` still carries the exact `proposal_hash`
/// shown on the I6 review screen before sending `device.pair.approve`
/// (`PAIR-01` §10 Replay).
#[must_use]
pub fn proposal_hash_matches(displayed: &str, refreshed: &PairingLocalResult) -> bool {
    !displayed.is_empty()
        && refreshed.phase == "proposal_pending"
        && refreshed.proposal_hash.as_deref() == Some(displayed)
}

/// Verifies that the re-read `status` still carries the exact `transcript_hash`
/// shown on the I4s/J6 verification screen before sending `device.pair.confirm`.
#[must_use]
pub fn transcript_hash_matches(displayed: &str, refreshed: &PairingLocalResult) -> bool {
    !displayed.is_empty()
        && refreshed.phase == "sas_pending"
        && refreshed.transcript_hash.as_deref() == Some(displayed)
}

fn now_unix_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Builds a `device.pair.begin` request conforming to `ramflux.pairing.Begin.v2`
/// with all five capabilities and a 30-day lease (`PAIR-01` §3).
#[must_use]
pub fn begin_request(account: &str, operation_id: String) -> BusRequest {
    let now = now_unix_secs();
    BusRequest::new(
        Some(account),
        "device",
        "device.pair.begin",
        json!({
            "schema": "ramflux.pairing.Begin.v2",
            "version": 2,
            "display_name": device_label(),
            "capabilities": CAPABILITIES,
            "lease_not_before": now,
            "lease_expires_at": now.saturating_add(LEASE_SECS),
        }),
    )
    .with_operation_id(operation_id)
}

/// Builds a `device.pair.join` request conforming to `ramflux.pairing.Join.v2`,
/// carrying the parsed invitation JSON object as a zeroized secret field
/// (`PAIR-01` §3 & §10).
///
/// # Errors
///
/// Returns [`PairingInputError::NotALinkCode`] if `token` does not parse as a
/// JSON object.
pub fn join_request(
    account_id: &str,
    operation_id: String,
    token: SecretInput,
    display_name: &str,
) -> Result<BusRequest, PairingInputError> {
    let token_value: Value =
        serde_json::from_str(token.expose()).map_err(|_| PairingInputError::NotALinkCode)?;
    if !token_value.is_object() {
        return Err(PairingInputError::NotALinkCode);
    }
    let name = valid_device_name(display_name).unwrap_or_else(|| device_label().to_owned());
    Ok(BusRequest::new(
        Some(account_id),
        "device",
        "device.pair.join",
        json!({
            "schema": "ramflux.pairing.Join.v2",
            "version": 2,
            "display_name": name,
        }),
    )
    .with_operation_id(operation_id)
    .with_json("token", token_value))
}

/// Builds a `device.pair.join_qr` request conforming to
/// `ramflux.pairing.JoinQr.v2` (`JOINER-QR-RENDEZVOUS-CONTRACT-01` §3.1).
#[must_use]
pub fn join_qr_request(account: &str, node_origin: &str) -> BusRequest {
    BusRequest::new(
        Some(account),
        "device",
        "device.pair.join_qr",
        json!({
            "schema": "ramflux.pairing.JoinQr.v2",
            "version": 2,
            "node_origin": node_origin,
        }),
    )
}

/// Builds a `device.pair.join_qr.status` poll request conforming to
/// `ramflux.pairing.JoinQrStatus.v2` (`JOINER-QR-RENDEZVOUS-CONTRACT-01` §3.2).
#[must_use]
pub fn join_qr_status_request(account: &str, rendezvous_id: &str) -> BusRequest {
    BusRequest::new(
        Some(account),
        "device",
        "device.pair.join_qr.status",
        json!({
            "schema": "ramflux.pairing.JoinQrStatus.v2",
            "version": 2,
            "rendezvous_id": rendezvous_id,
        }),
    )
}

/// Builds a `device.pair.join_qr.accept` attended request conforming to
/// `ramflux.pairing.JoinQrAccept.v2` (`JOINER-QR-RENDEZVOUS-CONTRACT-01` §3.3).
///
/// Must be dispatched through `SdkHub::pairing_join_call` so `CodeGate::arm_join_setup`
/// answers the daemon's synchronous `"setup"` account-code callback.
#[must_use]
pub fn join_qr_accept_request(
    account: &str,
    rendezvous_id: &str,
    display_name: &str,
    device_label: Option<&str>,
    platform: Option<&str>,
) -> BusRequest {
    let name = valid_device_name(display_name).unwrap_or_else(|| self::device_label().to_owned());
    let mut body = Map::new();
    body.insert("schema".into(), json!("ramflux.pairing.JoinQrAccept.v2"));
    body.insert("version".into(), json!(2));
    body.insert("rendezvous_id".into(), json!(rendezvous_id));
    body.insert("display_name".into(), json!(name));
    if let Some(label) = device_label.map(str::trim).filter(|s| !s.is_empty()) {
        body.insert("device_label".into(), json!(label));
    }
    if let Some(plat) = platform.map(str::trim).filter(|s| !s.is_empty()) {
        body.insert("platform".into(), json!(plat));
    }
    BusRequest::new(Some(account), "device", "device.pair.join_qr.accept", Value::Object(body))
}

/// Builds a `device.pair.join_qr.cancel` request conforming to
/// `ramflux.pairing.JoinQrCancel.v2` (`JOINER-QR-RENDEZVOUS-CONTRACT-01` §3.4).
#[must_use]
pub fn join_qr_cancel_request(account: &str, rendezvous_id: &str) -> BusRequest {
    BusRequest::new(
        Some(account),
        "device",
        "device.pair.join_qr.cancel",
        json!({
            "schema": "ramflux.pairing.JoinQrCancel.v2",
            "version": 2,
            "rendezvous_id": rendezvous_id,
        }),
    )
}

/// Builds a lightweight `account.status` readiness probe for a newly paired
/// account so the joiner waits until the account finishes opening before
/// triggering a full daemon refresh and account snapshot.
#[must_use]
pub fn account_status_probe_request(account: &str) -> BusRequest {
    BusRequest::new(Some(account), "account", "account.status", json!({}))
}

/// Builds a `device.pair.status` poll request conforming to
/// `ramflux.pairing.StatusRequest.v2`.
#[must_use]
pub fn status_request(account: &str, ceremony_id: &str, generation: u64) -> BusRequest {
    BusRequest::new(
        Some(account),
        "device",
        "device.pair.status",
        json!({
            "schema": "ramflux.pairing.StatusRequest.v2",
            "version": 2,
            "operation_id": ceremony_id,
            "generation": generation.max(1),
        }),
    )
}

/// Builds a `device.pair.confirm` request conforming to
/// `ramflux.pairing.Confirm.v2`, bound to the re-read `transcript_hash`.
#[must_use]
pub fn confirm_request(
    account: &str,
    mutation_id: String,
    ceremony_id: &str,
    generation: u64,
    transcript_hash: &str,
    matches: bool,
) -> BusRequest {
    BusRequest::new(
        Some(account),
        "device",
        "device.pair.confirm",
        json!({
            "schema": "ramflux.pairing.Confirm.v2",
            "version": 2,
            "operation_id": ceremony_id,
            "generation": generation.max(1),
            "transcript_hash": transcript_hash,
            "match": matches,
        }),
    )
    .with_operation_id(mutation_id)
}

/// Bound ceremony proposal parameters for [`approve_request`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PairingApproval<'a> {
    /// Active ceremony operation id.
    pub operation_id: &'a str,
    /// Active ceremony generation (`>= 1`).
    pub generation: u64,
    /// Re-read transcript hash from `device.pair.status`.
    pub transcript_hash: &'a str,
    /// Re-read proposal hash from `device.pair.status`.
    pub proposal_hash: &'a str,
    /// Whether the user approved (`true`) or declined (`false`).
    pub approved: bool,
}

/// Builds a `device.pair.approve` request conforming to
/// `ramflux.pairing.Approve.v2`, bound to the re-read `transcript_hash` and
/// `proposal_hash`.
#[must_use]
pub fn approve_request(
    account: &str,
    mutation_id: String,
    approval: PairingApproval<'_>,
) -> BusRequest {
    BusRequest::new(
        Some(account),
        "device",
        "device.pair.approve",
        json!({
            "schema": "ramflux.pairing.Approve.v2",
            "version": 2,
            "operation_id": approval.operation_id,
            "generation": approval.generation.max(1),
            "transcript_hash": approval.transcript_hash,
            "proposal_hash": approval.proposal_hash,
            "approved": approval.approved,
        }),
    )
    .with_operation_id(mutation_id)
}

/// Builds a `device.pair.cancel` request conforming to `ramflux.pairing.Cancel.v2`.
#[must_use]
pub fn cancel_request(
    account: &str,
    mutation_id: String,
    ceremony_id: &str,
    generation: u64,
) -> BusRequest {
    BusRequest::new(
        Some(account),
        "device",
        "device.pair.cancel",
        json!({
            "schema": "ramflux.pairing.Cancel.v2",
            "version": 2,
            "operation_id": ceremony_id,
            "generation": generation.max(1),
        }),
    )
    .with_operation_id(mutation_id)
}

#[cfg(test)]
mod tests {
    use ramflux_protocol::custody::pairing::{PairingWire as _, local_dto};

    use super::*;

    fn b32_sample(byte: u8) -> String {
        ramflux_protocol::encode_base64url([byte; 32])
    }

    #[test]
    fn sas_symbols_are_one_based_from_one_to_sixty_four() {
        let symbols = sas_symbols(&[0, 1, 2, 3, 4, 5, 63]).expect("7 valid indices");
        assert_eq!(symbols[0].number, 1);
        assert_eq!(symbols[0].name, "Dog");
        assert_eq!(symbols[6].number, 64);
        assert!(sas_symbols(&[0, 1, 2]).is_none());
        assert!(sas_symbols(&[0, 1, 2, 3, 4, 5, 64]).is_none());
    }

    #[test]
    fn pairing_code_parses_link_code_raw_json_and_uri_and_redacts_debug() {
        let raw_json = r#"{"schema":"ramflux.pairing.InviteToken.v2","invitation":{"body":{"request_id":"req-1","expires_at":2000,"account_anchor":"anchor-1","public_origin":"https://node.example","node_key":"nk-1"}}}"#;
        let link = encode_link_code(&SecretInput::new(raw_json.to_owned()));
        assert!(link.expose().starts_with(LINK_CODE_PREFIX));

        let parsed = PairingCodeInput::parse(link.expose(), 1000, &[]).expect("valid link code");
        assert_eq!(parsed.request_id.as_deref(), Some("req-1"));
        assert_eq!(parsed.expires_at, 2000);
        assert_eq!(parsed.account_anchor.as_deref(), Some("anchor-1"));
        assert_eq!(parsed.node_key.as_deref(), Some("nk-1"));
        let dbg = format!("{parsed:?}");
        assert!(!dbg.contains("anchor-1"), "debug must not leak account anchor");
        assert!(!dbg.contains("InviteToken"), "debug must not leak token");
        assert!(!dbg.contains("req-1"), "debug must not leak request_id");

        // Raw JSON invitation (e.g. from QR decode) is accepted directly.
        let from_json = PairingCodeInput::parse(raw_json, 1000, &[]).expect("valid raw json");
        assert_eq!(from_json.request_id.as_deref(), Some("req-1"));

        // URI-wrapped link code is also accepted cleanly.
        let uri = format!("ramflux://pair?code={}", link.expose());
        let from_uri = PairingCodeInput::parse(&uri, 1000, &[]).expect("valid uri");
        assert_eq!(from_uri.request_id.as_deref(), Some("req-1"));

        assert_eq!(
            PairingCodeInput::parse(link.expose(), 2000, &[]).unwrap_err(),
            PairingInputError::Expired
        );
        assert_eq!(
            PairingCodeInput::parse(link.expose(), 1000, &["anchor-1"]).unwrap_err(),
            PairingInputError::AlreadyLinked
        );
        assert_eq!(
            PairingCodeInput::parse("hello", 1000, &[]).unwrap_err(),
            PairingInputError::NotALinkCode
        );
    }

    #[test]
    fn valid_device_name_enforces_length_and_control_character_rules() {
        assert_eq!(valid_device_name("  My Mac  ").as_deref(), Some("My Mac"));
        assert_eq!(valid_device_name(""), None);
        assert_eq!(valid_device_name("   "), None);
        assert_eq!(valid_device_name(&"a".repeat(129)), None);
        assert_eq!(valid_device_name("Mac\nBook"), None);
        assert_eq!(valid_device_name("Mac\u{202E}Book"), None);
    }

    #[test]
    fn local_result_parses_tagged_v2_outcomes() {
        let begin = PairingLocalResult::parse(&json!({
            "schema": "ramflux.pairing.LocalResult.v2",
            "version": 2,
            "outcome": {
                "tag": "begin",
                "value": {
                    "schema": "ramflux.pairing.BeginResult.v2",
                    "version": 2,
                    "operation_id": "op-begin",
                    "generation": 1,
                    "expires_at": 9999,
                    "invite_token": {"schema": "ramflux.pairing.InviteToken.v2"}
                }
            }
        }));
        assert_eq!(begin.phase, "invited");
        assert_eq!(begin.operation_id.as_deref(), Some("op-begin"));
        assert_eq!(begin.generation, 1);
        assert_eq!(begin.expires_at, Some(9999));
        assert!(begin.invite_token().is_some());

        let update = PairingLocalResult::parse(&json!({
            "schema": "ramflux.pairing.LocalResult.v2",
            "version": 2,
            "outcome": {
                "tag": "update",
                "value": {
                    "operation_id": "op-join",
                    "generation": 2,
                    "phase": "sas_pending",
                    "expires_at": 8888,
                    "transcript_hash": "th-1",
                    "emoji_indices": [0, 1, 2, 3, 4, 5, 6],
                    "peer_name": "iPhone"
                }
            }
        }));
        assert_eq!(update.phase, "sas_pending");
        assert_eq!(update.operation_id.as_deref(), Some("op-join"));
        assert_eq!(update.generation, 2);
        assert_eq!(update.peer_display_name.as_deref(), Some("iPhone"));
        assert_eq!(update.emoji_indices, vec![0, 1, 2, 3, 4, 5, 6]);

        let err = PairingLocalResult::parse(&json!({
            "schema": "ramflux.pairing.LocalResult.v2",
            "version": 2,
            "outcome": {
                "tag": "error",
                "error": {
                    "code": "Busy",
                    "retry_after_ms": 750
                }
            }
        }));
        assert_eq!(err.error_code.as_deref(), Some("Busy"));
        assert_eq!(err.retry_after_ms, Some(750));
    }

    #[test]
    fn confirmation_qr_encodes_canonical_sas_comparison_v1() {
        let qr =
            encode_confirmation_qr("op-1", 2, "th-abc", &[0, 1, 2, 3, 4, 5, 6]).expect("encoded");
        let v: Value = serde_json::from_str(&qr).expect("json");
        assert_eq!(v["schema"], SAS_COMPARISON_SCHEMA);
        assert_eq!(v["version"], 1);
        assert_eq!(v["role"], "responder");
        assert_eq!(v["operation_id"], "op-1");
        assert_eq!(v["generation"], 2);
        assert_eq!(v["transcript_hash"], "th-abc");
        assert_eq!(v["names"].as_array().map(Vec::len), Some(7));
        assert_eq!(v["names"][0], "Dog");
    }

    #[test]
    fn busy_retry_runs_once_and_cancel_hides_when_finalizing() {
        let busy = PairingLocalResult::parse(&json!({
            "phase": "invited",
            "error_code": "Busy",
            "retry_after_ms": 500
        }));
        assert_eq!(busy_retry_delay(&busy, 0), Some(Duration::from_millis(500)));
        assert_eq!(busy_retry_delay(&busy, 1), None);

        assert!(!should_hide_cancel("invited"));
        assert!(!should_hide_cancel("proposal_pending"));
        assert!(should_hide_cancel("prepared"));
        assert!(should_hide_cancel("submitted"));
        assert!(should_hide_cancel("acknowledged"));
        assert!(should_hide_cancel("locally_installed"));
        assert!(should_hide_cancel("completed"));
    }

    #[test]
    fn proposal_hash_reread_guards_approve() {
        let ok = PairingLocalResult::parse(&json!({
            "phase": "proposal_pending",
            "proposal_hash": "hash-1"
        }));
        assert!(proposal_hash_matches("hash-1", &ok));
        assert!(!proposal_hash_matches("hash-2", &ok));
    }

    #[test]
    fn request_builders_conform_to_core_local_dto_v2() {
        let op = b32_sample(1);
        let th = b32_sample(2);
        let ph = b32_sample(3);

        let begin = begin_request("acct-1", "mut-1".into());
        assert_eq!(begin.method, "device.pair.begin");
        let decoded_begin: local_dto::Begin =
            serde_json::from_value(begin.wire_body()).expect("valid Begin DTO");
        decoded_begin.validate().expect("Begin validates");
        assert_eq!(decoded_begin.display_name, device_label());
        assert_eq!(decoded_begin.capabilities.len(), 5);
        assert_eq!(decoded_begin.lease_expires_at - decoded_begin.lease_not_before, LEASE_SECS);

        let status = status_request("acct-1", &op, 1);
        let decoded_status: local_dto::StatusRequest =
            serde_json::from_value(status.wire_body()).expect("valid StatusRequest DTO");
        decoded_status.validate().expect("StatusRequest validates");

        let confirm = confirm_request("acct-1", "mut-2".into(), &op, 1, &th, true);
        let decoded_confirm: local_dto::Confirm =
            serde_json::from_value(confirm.wire_body()).expect("valid Confirm DTO");
        decoded_confirm.validate().expect("Confirm validates");

        let approve = approve_request(
            "acct-1",
            "mut-3".into(),
            PairingApproval {
                operation_id: &op,
                generation: 1,
                transcript_hash: &th,
                proposal_hash: &ph,
                approved: true,
            },
        );
        let decoded_approve: local_dto::Approve =
            serde_json::from_value(approve.wire_body()).expect("valid Approve DTO");
        decoded_approve.validate().expect("Approve validates");

        let cancel = cancel_request("acct-1", "mut-4".into(), &op, 1);
        let decoded_cancel: local_dto::Cancel =
            serde_json::from_value(cancel.wire_body()).expect("valid Cancel DTO");
        decoded_cancel.validate().expect("Cancel validates");

        let join = join_request(
            "acct-join",
            "mut-5".into(),
            SecretInput::new(r#"{"schema":"ramflux.pairing.InviteToken.v2"}"#.to_owned()),
            "My Mac",
        )
        .expect("join request builds");
        assert_eq!(join.method, "device.pair.join");
        assert_eq!(join.account.as_deref(), Some("acct-join"));
        let wire = join.wire_body();
        assert_eq!(wire["schema"], "ramflux.pairing.Join.v2");
        assert_eq!(wire["version"], 2);
        assert_eq!(wire["display_name"], "My Mac");
        assert!(wire["token"].is_object(), "token must be serialized as a JSON object");
        assert!(!format!("{join:?}").contains("InviteToken"), "BusRequest debug must redact token");
    }

    #[test]
    fn bus_error_code_extracts_core_pairing_codes_and_offline() {
        assert_eq!(bus_error_code(&BusError::Timeout), "Offline");
        assert_eq!(bus_error_code(&BusError::Transport("eof".into())), "Offline");
        assert_eq!(
            bus_error_code(&BusError::daemon("LocalBus", "pairing WrongContext")),
            "WrongContext"
        );
        assert_eq!(
            bus_error_code(&BusError::daemon("LocalBus", "pairing NodeMismatch")),
            "NodeMismatch"
        );
        assert_eq!(
            bus_error_code(&BusError::daemon("NodeMismatch", "node mismatch")),
            "NodeMismatch"
        );
        assert_eq!(
            bus_error_code(&BusError::daemon(
                "LocalBus",
                "local bus error: unsupported local bus method: device.pair.join_qr",
            )),
            "UnsupportedMethod"
        );
        assert_eq!(
            bus_error_code(&BusError::daemon("NoNodeSelected", "no node selected")),
            "NoNodeSelected"
        );
    }

    #[test]
    fn resume_required_and_transient_timeouts_map_to_offline_and_are_retryable() {
        use crate::bus::IoCause;

        let core_wire_resume = BusError::Daemon {
            retry_after_ms: None,
            code: "ResumeRequired".into(),
            message: "pairing ResumeRequired".into(),
            reason_code: Some("ResumeRequired".into()),
            details: Some(Box::new(json!({ "pairing": "ResumeRequired" }))),
            cause: None,
            code_attempts: None,
        };
        let abi_failed_details_resume = BusError::Daemon {
            retry_after_ms: None,
            code: "abi.failed".into(),
            message: "request failed".into(),
            reason_code: None,
            details: Some(Box::new(json!({ "name": "ResumeRequired" }))),
            cause: None,
            code_attempts: None,
        };
        let io_timeout = BusError::Daemon {
            retry_after_ms: None,
            code: "ValidationFailed".into(),
            message: "I/O error: pairing HTTPS deadline expired".into(),
            reason_code: None,
            details: None,
            cause: Some(Box::new(IoCause { kind: "TimedOut".into(), raw_os_error: None })),
            code_attempts: None,
        };

        let retryable_cases = [
            BusError::Timeout,
            BusError::Transport("connection reset".into()),
            core_wire_resume,
            abi_failed_details_resume,
            io_timeout,
            BusError::daemon("LocalBus", "pairing ResumeRequired"),
            BusError::daemon("ResumeRequired", "pairing ResumeRequired"),
            BusError::daemon("resumerequired", "timeout"),
            BusError::daemon("resume_required", "timeout"),
            BusError::daemon("Offline", "node offline"),
            BusError::daemon("offline", "node offline"),
            BusError::daemon("TimedOut", "timed out"),
        ];
        for err in &retryable_cases {
            assert_eq!(bus_error_code(err), "Offline", "expected Offline for {err:?}");
            assert!(is_retryable_join_qr_error(err), "expected retryable for {err:?}");
        }

        // Permanent errors must keep their code and must never be auto-retried.
        let non_retryable_cases = [
            (BusError::daemon("LocalBus", "pairing NodeMismatch"), "NodeMismatch"),
            (BusError::daemon("NodeMismatch", "node mismatch"), "NodeMismatch"),
            (BusError::daemon("Unsupported", "unsupported"), "Unsupported"),
            (
                BusError::daemon(
                    "LocalBus",
                    "local bus error: unsupported local bus method: device.pair.join_qr",
                ),
                "UnsupportedMethod",
            ),
            (BusError::daemon("InvalidNodeUrl", "bad url"), "InvalidNodeUrl"),
            (BusError::daemon("PairingDisabled", "disabled"), "PairingDisabled"),
            (BusError::daemon("Cancelled", "cancelled"), "Cancelled"),
            (BusError::daemon("CustodySetupFailed", "setup failed"), "CustodySetupFailed"),
            (BusError::daemon("Busy", "busy"), "Busy"),
            (BusError::daemon("UntrustedPeer", "bad cert"), "UntrustedPeer"),
            (
                BusError::Daemon {
                    retry_after_ms: None,
                    code: "abi.failed".into(),
                    message: "failed".into(),
                    reason_code: None,
                    details: Some(Box::new(json!({ "name": "NodeMismatch" }))),
                    cause: None,
                    code_attempts: None,
                },
                "NodeMismatch",
            ),
        ];
        for (err, expected_code) in &non_retryable_cases {
            assert_eq!(bus_error_code(err), *expected_code, "code mismatch for {err:?}");
            assert!(!is_retryable_join_qr_error(err), "must not retry {err:?}");
        }

        // Result-level retryability predicate.
        let resume_res = PairingLocalResult::parse(&json!({
            "schema": "ramflux.pairing.LocalResult.v2",
            "version": 2,
            "outcome": { "tag": "error", "error": { "code": "ResumeRequired" } }
        }));
        let offline_res = PairingLocalResult::parse(&json!({
            "outcome": { "tag": "error", "error": { "code": "Offline" } }
        }));
        let mismatch_res = PairingLocalResult::parse(&json!({
            "outcome": { "tag": "error", "error": { "code": "NodeMismatch" } }
        }));
        assert!(is_retryable_join_qr_result(&resume_res));
        assert!(is_retryable_join_qr_result(&offline_res));
        assert!(!is_retryable_join_qr_result(&mismatch_res));
        assert!(!is_retryable_join_qr_result(&PairingLocalResult::default()));
    }

    #[test]
    fn join_qr_request_builders_match_frozen_v2_schemas() {
        let rid = b32_sample(9);

        let open = join_qr_request("acct-qr-1", DEFAULT_NODE_ORIGIN);
        assert_eq!(open.account.as_deref(), Some("acct-qr-1"));
        assert_eq!(open.sdk_api, "device");
        assert_eq!(open.method, "device.pair.join_qr");
        assert_eq!(
            open.wire_body(),
            json!({
                "schema": "ramflux.pairing.JoinQr.v2",
                "version": 2,
                "node_origin": "https://node.ramflux.org",
            })
        );

        let status = join_qr_status_request("acct-qr-1", &rid);
        assert_eq!(status.method, "device.pair.join_qr.status");
        assert_eq!(
            status.wire_body(),
            json!({
                "schema": "ramflux.pairing.JoinQrStatus.v2",
                "version": 2,
                "rendezvous_id": rid,
            })
        );

        let accept_full = join_qr_accept_request(
            "acct-qr-1",
            &rid,
            "  MacBook Pro  ",
            Some("Mac"),
            Some("macos"),
        );
        assert_eq!(accept_full.method, "device.pair.join_qr.accept");
        assert_eq!(
            accept_full.wire_body(),
            json!({
                "schema": "ramflux.pairing.JoinQrAccept.v2",
                "version": 2,
                "rendezvous_id": rid,
                "display_name": "MacBook Pro",
                "device_label": "Mac",
                "platform": "macos",
            })
        );

        let accept_minimal = join_qr_accept_request("acct-qr-1", &rid, "Work Mac", None, None);
        assert_eq!(
            accept_minimal.wire_body(),
            json!({
                "schema": "ramflux.pairing.JoinQrAccept.v2",
                "version": 2,
                "rendezvous_id": rid,
                "display_name": "Work Mac",
            })
        );

        let cancel = join_qr_cancel_request("acct-qr-1", &rid);
        assert_eq!(cancel.method, "device.pair.join_qr.cancel");
        assert_eq!(
            cancel.wire_body(),
            json!({
                "schema": "ramflux.pairing.JoinQrCancel.v2",
                "version": 2,
                "rendezvous_id": rid,
            })
        );
    }

    #[test]
    fn local_result_parses_rendezvous_ready_and_status_outcomes() {
        let rid = b32_sample(11);
        let ready_json = json!({
            "schema": "ramflux.pairing.LocalResult.v2",
            "version": 2,
            "outcome": {
                "tag": "rendezvous",
                "value": {
                    "schema": "ramflux.pairing.RendezvousReady.v2",
                    "version": 2,
                    "rendezvous_id": rid,
                    "qr_payload": "ramflux-pair-qr-v2:eyJleHAiOjE3NjU4NzIwMDB9",
                    "node_origin": "https://node.ramflux.org",
                    "expires_at": 1_765_872_000_u64
                }
            }
        });
        let parsed_ready = PairingLocalResult::parse(&ready_json);
        let ready = parsed_ready.rendezvous.as_ref().expect("rendezvous ready parsed");
        assert_eq!(ready.rendezvous_id, rid);
        assert_eq!(ready.qr_payload, "ramflux-pair-qr-v2:eyJleHAiOjE3NjU4NzIwMDB9");
        assert_eq!(ready.node_origin, "https://node.ramflux.org");
        assert_eq!(ready.expires_at, 1_765_872_000);
        assert_eq!(parsed_ready.expires_at, Some(1_765_872_000));
        assert!(!format!("{ready:?}").contains("eyJleHAi"), "debug must not leak qr_payload");

        for (wire, expected) in [
            ("waiting", RendezvousState::Waiting),
            ("delivered", RendezvousState::Delivered),
            ("expired", RendezvousState::Expired),
            ("cancelled", RendezvousState::Cancelled),
        ] {
            let status_json = json!({
                "schema": "ramflux.pairing.LocalResult.v2",
                "version": 2,
                "outcome": {
                    "tag": "rendezvous_status",
                    "value": {
                        "schema": "ramflux.pairing.RendezvousStatus.v2",
                        "version": 2,
                        "rendezvous_id": rid,
                        "state": wire,
                        "expires_at": 1_765_872_000_u64
                    }
                }
            });
            let parsed = PairingLocalResult::parse(&status_json);
            let st = parsed.rendezvous_status.expect("rendezvous_status parsed");
            assert_eq!(st.rendezvous_id, rid);
            assert_eq!(st.state, expected);
            assert_eq!(st.expires_at, 1_765_872_000);
        }

        // Event envelope (`LocalEvent.v2` `tag: "rendezvous"` carrying `RendezvousStatus.v2`).
        let event_json = json!({
            "schema": "ramflux.pairing.LocalEvent.v2",
            "version": 2,
            "outcome": {
                "tag": "rendezvous",
                "value": {
                    "schema": "ramflux.pairing.RendezvousStatus.v2",
                    "version": 2,
                    "rendezvous_id": rid,
                    "state": "delivered",
                    "expires_at": 1_765_872_000_u64
                }
            }
        });
        let parsed_event = PairingLocalResult::parse(&event_json);
        let st = parsed_event.rendezvous_status.expect("event rendezvous status parsed");
        assert_eq!(st.state, RendezvousState::Delivered);
    }

    #[test]
    fn normalize_node_origin_extracts_scheme_and_authority() {
        assert_eq!(
            normalize_node_origin("https://node.ramflux.org").as_deref(),
            Some("https://node.ramflux.org")
        );
        assert_eq!(
            normalize_node_origin("  https://node.ramflux.org/.well-known/ramflux-node.json  ")
                .as_deref(),
            Some("https://node.ramflux.org")
        );
        assert_eq!(
            normalize_node_origin("https://vd2-rf.sylvode.org:8443/").as_deref(),
            Some("https://vd2-rf.sylvode.org:8443")
        );
        assert_eq!(
            normalize_node_origin("http://127.0.0.1:8443?foo=bar").as_deref(),
            Some("http://127.0.0.1:8443")
        );
        assert_eq!(normalize_node_origin("example.org"), None);
        assert_eq!(normalize_node_origin("https://"), None);
    }
}
