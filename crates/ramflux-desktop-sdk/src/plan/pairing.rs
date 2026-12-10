// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Device pairing (`device.pair.*`) request builders, link-code parser,
//! confirmation QR encoder, SAS symbol table (1-based 1–64), and result parser.
//!
//! Invitation tokens are temporary bearer credentials: they live only in
//! zeroizing [`SecretInput`] buffers, never enter `Store`, and are redacted in
//! every [`fmt::Debug`] representation.

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ramflux_crypto::custody::pairing::SAS_EMOJI;
use ramflux_desktop_core::SecretInput;
use serde_json::{Map, Value, json};

use crate::bus::BusRequest;

/// Text prefix of a copied device-pairing link code (`PAIR-01` §2).
pub const LINK_CODE_PREFIX: &str = "ramflux-pair-v2:";

/// Maximum accepted byte length of a link code or scanned invitation JSON.
pub const MAX_TOKEN_BYTES: usize = 32 * 1024;

/// Maximum byte length of a confirmation QR payload (`SasComparison.v1`).
pub const MAX_CONFIRMATION_QR_BYTES: usize = 4 * 1024;

/// Capabilities granted to a linked device (all five, `PAIR-01` §3).
pub const CAPABILITIES: [&str; 5] = ["call", "group", "message", "register", "sync"];

/// Branch lease duration for a linked device: 30 days (`PAIR-01` §3).
pub const LEASE_SECS: u64 = 2_592_000;

/// Schema name of the confirmation QR payload (`PAIR-01` §2).
pub const SAS_COMPARISON_SCHEMA: &str = "ramflux.pairing.SasComparison.v1";

/// Polling interval while a pairing modal is visible (`PAIR-01` §1).
pub const STATUS_POLL: Duration = Duration::from_secs(2);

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
/// Only the four public fields permitted by `PAIR-01` §2 are extracted; the
/// full canonical token JSON stays in a zeroizing [`SecretInput`] buffer and is
/// never printed in [`fmt::Debug`].
pub struct PairingCodeInput {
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
            .field("has_origin", &self.public_origin.is_some())
            .field("token", &"[REDACTED]")
            .finish()
    }
}

impl PairingCodeInput {
    /// Parses a trimmed QR JSON string or `ramflux-pair-v2:` link code,
    /// enforcing size limits, header schema, expiry, and duplicate-account
    /// checks (`PAIR-01` §2 & §5 J2).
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
        let json_bytes = if let Some(encoded) = trimmed.strip_prefix(LINK_CODE_PREFIX) {
            let decoded = ramflux_protocol::decode_base64url(encoded)
                .map_err(|_| PairingInputError::NotALinkCode)?;
            if decoded.len() > MAX_TOKEN_BYTES {
                return Err(PairingInputError::NotALinkCode);
            }
            String::from_utf8(decoded).map_err(|_| PairingInputError::NotALinkCode)?
        } else if trimmed.starts_with('{') {
            trimmed.to_owned()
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
        let expires_at = obj
            .get("invitation")
            .and_then(|inv| inv.get("body"))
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
        let account_anchor = obj
            .get("account_anchor")
            .and_then(Value::as_str)
            .or_else(|| {
                obj.get("invitation")
                    .and_then(|inv| inv.get("body"))
                    .and_then(|b| b.get("account_anchor"))
                    .and_then(Value::as_str)
            })
            .map(str::to_owned);
        if let Some(anchor) = account_anchor.as_deref()
            && existing_anchors.contains(&anchor)
        {
            return Err(PairingInputError::AlreadyLinked);
        }
        let public_origin = obj
            .get("public_origin")
            .and_then(Value::as_str)
            .or_else(|| {
                obj.get("invitation")
                    .and_then(|inv| inv.get("body"))
                    .and_then(|b| b.get("public_origin"))
                    .and_then(Value::as_str)
            })
            .map(str::to_owned);
        let node_key = obj
            .get("node_key")
            .and_then(Value::as_str)
            .or_else(|| {
                obj.get("invitation")
                    .and_then(|inv| inv.get("body"))
                    .and_then(|b| b.get("node_key"))
                    .and_then(Value::as_str)
            })
            .map(str::to_owned);
        Ok(Self {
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
    /// `mutually_confirmed`, `proposal_pending`, `prepared`, `accepted`,
    /// `published`, `locally_installed`, `completed`, `expired`, `cancelled`,
    /// `rejected`).
    pub phase: String,
    /// Untrusted peer device label reported by the peer.
    pub peer_display_name: Option<String>,
    /// Seven SAS emoji indices when in `sas_pending`.
    pub emoji_indices: Vec<u8>,
    /// Transcript hash bound to `confirm`.
    pub transcript_hash: Option<String>,
    /// Proposal hash bound to `approve`.
    pub proposal_hash: Option<String>,
    /// Unix timestamp (seconds) when the invitation expires.
    pub expires_at: Option<u64>,
    /// SDK error / refusal code when the ceremony failed or refused.
    pub error_code: Option<String>,
    /// Suggested backoff (milliseconds) when `error_code == Some("Busy")`.
    pub retry_after_ms: Option<u64>,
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
            .field("has_invite_token", &self.invite_token.is_some())
            .finish()
    }
}

impl PairingLocalResult {
    /// Parses a `device.pair.*` daemon answer (`ramflux.pairing.LocalResult.v2`).
    #[must_use]
    pub fn parse(value: &Value) -> Self {
        let operation_id = value.get("operation_id").and_then(Value::as_str).map(str::to_owned);
        let generation = value.get("generation").and_then(Value::as_u64).unwrap_or(0);
        let phase = value.get("phase").and_then(Value::as_str).unwrap_or_default().to_owned();
        let peer_display_name = value
            .get("peer_display_name")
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

/// Whether Cancel must be hidden because the ceremony is already finalizing
/// (`PAIR-01` §4 I7 & §5 J8).
#[must_use]
pub fn should_hide_cancel(phase: &str) -> bool {
    matches!(phase, "prepared" | "accepted" | "published" | "locally_installed" | "completed")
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

/// Builds a `device.pair.begin` request with `device_label`, `platform`, all
/// five capabilities, and a 30-day lease (`PAIR-01` §3).
#[must_use]
pub fn begin_request(account: &str, operation_id: String) -> BusRequest {
    let now = now_unix_secs();
    BusRequest::new(
        Some(account),
        "device",
        "device.pair.begin",
        json!({
            "display_name": device_label(),
            "device_label": device_label(),
            "platform": platform(),
            "capabilities": CAPABILITIES,
            "lease_not_before": now,
            "lease_expires_at": now.saturating_add(LEASE_SECS),
        }),
    )
    .with_operation_id(operation_id)
}

/// Builds a `device.pair.join` request carrying the parsed token as a secret
/// body (`PAIR-01` §3 & §10).
#[must_use]
pub fn join_request(account_id: &str, operation_id: String, token: SecretInput) -> BusRequest {
    let now = now_unix_secs();
    BusRequest::new(
        Some(account_id),
        "device",
        "device.pair.join",
        json!({
            "account_id": account_id,
            "display_name": device_label(),
            "device_label": device_label(),
            "platform": platform(),
            "capabilities": CAPABILITIES,
            "lease_not_before": now,
            "lease_expires_at": now.saturating_add(LEASE_SECS),
        }),
    )
    .with_operation_id(operation_id)
    .with_secret("token", token)
}

/// Builds a `device.pair.status` poll request.
#[must_use]
pub fn status_request(account: &str, ceremony_id: Option<&str>) -> BusRequest {
    let body = match ceremony_id {
        Some(id) => json!({ "operation_id": id }),
        None => json!({}),
    };
    BusRequest::new(Some(account), "device", "device.pair.status", body)
}

/// Builds a `device.pair.confirm` request bound to the re-read `transcript_hash`.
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
            "operation_id": ceremony_id,
            "generation": generation,
            "transcript_hash": transcript_hash,
            "match": matches,
        }),
    )
    .with_operation_id(mutation_id)
}

/// Builds a `device.pair.approve` request bound to the re-read `proposal_hash`.
#[must_use]
pub fn approve_request(
    account: &str,
    mutation_id: String,
    ceremony_id: &str,
    generation: u64,
    proposal_hash: &str,
    approved: bool,
) -> BusRequest {
    BusRequest::new(
        Some(account),
        "device",
        "device.pair.approve",
        json!({
            "operation_id": ceremony_id,
            "generation": generation,
            "proposal_hash": proposal_hash,
            "approved": approved,
        }),
    )
    .with_operation_id(mutation_id)
}

/// Builds a `device.pair.cancel` request.
#[must_use]
pub fn cancel_request(account: &str, mutation_id: String, ceremony_id: Option<&str>) -> BusRequest {
    let body = match ceremony_id {
        Some(id) => json!({ "operation_id": id }),
        None => json!({}),
    };
    BusRequest::new(Some(account), "device", "device.pair.cancel", body)
        .with_operation_id(mutation_id)
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn pairing_code_parses_link_code_checks_expiry_and_redacts_debug() {
        let raw_json = r#"{"schema":"ramflux.pairing.InviteToken.v2","invitation":{"body":{"expires_at":2000,"account_anchor":"anchor-1","public_origin":"https://node.example","node_key":"nk-1"}}}"#;
        let link = encode_link_code(&SecretInput::new(raw_json.to_owned()));
        assert!(link.expose().starts_with(LINK_CODE_PREFIX));

        let parsed = PairingCodeInput::parse(link.expose(), 1000, &[]).expect("valid");
        assert_eq!(parsed.expires_at, 2000);
        assert_eq!(parsed.account_anchor.as_deref(), Some("anchor-1"));
        let dbg = format!("{parsed:?}");
        assert!(!dbg.contains("anchor-1"), "debug must not leak account anchor");
        assert!(!dbg.contains("InviteToken"), "debug must not leak token");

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
    fn begin_request_includes_device_label_platform_and_thirty_day_lease() {
        let req = begin_request("acct-1", "op-1".into());
        assert_eq!(req.method, "device.pair.begin");
        assert_eq!(req.body["device_label"], device_label());
        assert_eq!(req.body["display_name"], device_label());
        assert_eq!(req.body["platform"], platform());
        assert_eq!(req.body["capabilities"].as_array().map(Vec::len), Some(5));
        let start = req.body["lease_not_before"].as_u64().unwrap();
        let end = req.body["lease_expires_at"].as_u64().unwrap();
        assert_eq!(end - start, LEASE_SECS);
    }
}
