// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Own profile avatar (`profile.avatar.*`) and contact avatar (`contact.avatar.get`)
//! request planning with strict `reject_unknown` payloads.
//!
//! - `profile.avatar.get`: `{"include_bytes": bool}`
//! - `profile.avatar.set`: `{"bytes_base64": "<canonical standard base64 PNG>", "expected_revision": {"writer_epoch": "<u64>", "seq": "<u64>"}}`
//! - `profile.avatar.remove`: `{"expected_revision": {"writer_epoch": "<u64>", "seq": "<u64>"}}`
//! - `contact.avatar.get`: `{"contact": "<anchor>", "include_bytes": bool}`
//!
//! Core `bd16a383d` rejects JSON `null` for `expected_revision`; when no prior
//! avatar exists, `{"writer_epoch": "0", "seq": "0"}` is sent.

use std::path::Path;

use base64::Engine as _;
use ramflux_desktop_core::methods;
use serde_json::{Value, json};

use super::{Plan, call, refuse_invalid, text};
use crate::bus::BusRequest;

/// The `sdk_api` label of profile avatar requests.
pub const PROFILE_API: &str = "profile";
/// The `sdk_api` label of contact avatar requests.
pub const CONTACT_API: &str = "contact";

fn expected_revision_json(body: &Value) -> Value {
    let rev = body.get("expected_revision");
    let writer_epoch = rev
        .and_then(|r| r.get("writer_epoch"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("0");
    let seq = rev
        .and_then(|r| r.get("seq"))
        .and_then(|v| v.as_str().map(str::to_owned).or_else(|| v.as_u64().map(|n| n.to_string())))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "0".to_owned());
    json!({
        "writer_epoch": writer_epoch,
        "seq": seq,
    })
}

/// Plans an own or contact avatar effect.
pub fn avatar_effect(acct: Option<&str>, method: &str, body: &Value) -> Plan {
    match method {
        methods::PROFILE_AVATAR_GET => {
            let include_bytes = body.get("include_bytes").and_then(Value::as_bool).unwrap_or(true);
            call(BusRequest::new(
                acct,
                PROFILE_API,
                "profile.avatar.get",
                json!({ "include_bytes": include_bytes }),
            ))
        }
        methods::PROFILE_AVATAR_SET => {
            let source_path = text(body, "source_path");
            if source_path.is_empty() {
                return refuse_invalid("avatar_invalid_image");
            }
            let png =
                match crate::importer::avatar::encode_square_avatar_png(Path::new(source_path)) {
                    Ok(bytes) => bytes,
                    Err(err) => {
                        let code = if err.contains("maximum size") {
                            "avatar_too_large"
                        } else {
                            "avatar_invalid_image"
                        };
                        return refuse_invalid(code);
                    }
                };
            let bytes_base64 = base64::engine::general_purpose::STANDARD.encode(&png);
            let expected_revision = expected_revision_json(body);
            call(BusRequest::new(
                acct,
                PROFILE_API,
                "profile.avatar.set",
                json!({
                    "bytes_base64": bytes_base64,
                    "expected_revision": expected_revision,
                }),
            ))
        }
        methods::PROFILE_AVATAR_REMOVE => {
            let expected_revision = expected_revision_json(body);
            call(BusRequest::new(
                acct,
                PROFILE_API,
                "profile.avatar.remove",
                json!({ "expected_revision": expected_revision }),
            ))
        }
        methods::CONTACT_AVATAR_GET => {
            let contact = text(body, "contact");
            if contact.is_empty() {
                return refuse_invalid("contact is required");
            }
            let include_bytes = body.get("include_bytes").and_then(Value::as_bool).unwrap_or(true);
            call(BusRequest::new(
                acct,
                CONTACT_API,
                "contact.avatar.get",
                json!({
                    "contact": contact,
                    "include_bytes": include_bytes,
                }),
            ))
        }
        _ => refuse_invalid("no daemon counterpart"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgb};

    #[test]
    fn set_encodes_canonical_standard_base64_and_default_zero_revision() {
        let dir = std::env::temp_dir().join(format!("rf-plan-avatar-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let src = dir.join("pic.png");
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> =
            ImageBuffer::from_fn(128, 128, |x, y| Rgb([(x % 200) as u8, (y % 200) as u8, 80]));
        img.save(&src).expect("save");

        let plan = avatar_effect(
            Some("acc-1"),
            methods::PROFILE_AVATAR_SET,
            &json!({ "source_path": src.to_string_lossy() }),
        );
        let Plan::Call { request, .. } = plan else {
            panic!("expected Plan::Call");
        };
        assert_eq!(request.method, "profile.avatar.set");
        let obj = request.body.as_object().expect("object body");
        assert_eq!(obj.len(), 2, "strict reject_unknown keys");
        assert_eq!(obj["expected_revision"], json!({ "writer_epoch": "0", "seq": "0" }));
        let b64 = obj["bytes_base64"].as_str().expect("bytes_base64");
        let decoded = base64::engine::general_purpose::STANDARD.decode(b64).expect("std base64");
        assert_eq!(base64::engine::general_purpose::STANDARD.encode(&decoded), b64);
        assert!(decoded.starts_with(&[0x89, b'P', b'N', b'G']));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_and_contact_get_emit_strict_keys() {
        let Plan::Call { request: remove_req, .. } = avatar_effect(
            Some("acc-1"),
            methods::PROFILE_AVATAR_REMOVE,
            &json!({ "expected_revision": { "writer_epoch": "3", "seq": "5" } }),
        ) else {
            panic!("expected call");
        };
        assert_eq!(
            remove_req.body,
            json!({ "expected_revision": { "writer_epoch": "3", "seq": "5" } })
        );

        let Plan::Call { request: contact_req, .. } = avatar_effect(
            Some("acc-1"),
            methods::CONTACT_AVATAR_GET,
            &json!({ "contact": "peer-anchor", "include_bytes": true }),
        ) else {
            panic!("expected call");
        };
        assert_eq!(contact_req.body, json!({ "contact": "peer-anchor", "include_bytes": true }));
    }
}
