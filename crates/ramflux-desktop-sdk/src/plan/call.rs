// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Voice call effects (CALL-01 §6): `call.invite {conversation_id}` and
//! `call.answer` / `call.reject` / `call.hangup {call_id}`. Each answers
//! with the call row, which the translator reports at once; later changes
//! arrive as `call.changed` events. Live audio flows through the daemon's
//! `call.transport.*` local bus methods while the call is `active`.

use ramflux_desktop_core::methods;
use serde_json::{Value, json};

use super::fetch::Fetch;
use super::{Plan, call, refuse_invalid, text};
use crate::bus::BusRequest;

/// The `sdk_api` label of call requests.
pub const API: &str = "call";

/// Plans a call effect.
pub fn call_effect(acct: Option<&str>, method: &str, body: &Value) -> Plan {
    match method {
        methods::CALL_INVITE => {
            let conversation = text(body, "context_id");
            if conversation.is_empty() {
                return refuse_invalid("a call needs a conversation");
            }
            let video = body.get("video").and_then(Value::as_bool).unwrap_or(false);
            let params = if video {
                json!({ "conversation_id": conversation, "video": true })
            } else {
                json!({ "conversation_id": conversation })
            };
            call(BusRequest::new(acct, API, "call.invite", params))
        }
        methods::CALL_ANSWER => {
            let call_id = text(body, "call_id");
            if call_id.is_empty() {
                return refuse_invalid("no call named");
            }
            let video = body.get("video").and_then(Value::as_bool).unwrap_or(false);
            let params = if video {
                json!({ "call_id": call_id, "video": true })
            } else {
                json!({ "call_id": call_id })
            };
            call(BusRequest::new(acct, API, "call.answer", params))
        }
        methods::CALL_REJECT | methods::CALL_HANGUP => {
            let call_id = text(body, "call_id");
            if call_id.is_empty() {
                return refuse_invalid("no call named");
            }
            call(BusRequest::new(acct, API, method, json!({ "call_id": call_id })))
        }
        methods::CALL_SET_VIDEO => {
            let call_id = text(body, "call_id");
            if call_id.is_empty() {
                return refuse_invalid("no call named");
            }
            let Some(enabled) = body.get("enabled").and_then(Value::as_bool) else {
                return refuse_invalid("video state missing");
            };
            call(crate::bridge::call_video_transport::build_set_video_request(
                acct, call_id, enabled,
            ))
        }
        methods::CALL_SET_TRANSLATION => {
            let call_id = text(body, "call_id");
            if call_id.is_empty() {
                return refuse_invalid("no call named");
            }
            let Some(enabled) = body.get("enabled").and_then(Value::as_bool) else {
                return refuse_invalid("translation state missing");
            };
            let params = if enabled {
                let mut map = serde_json::Map::new();
                map.insert("call_id".into(), json!(call_id));
                map.insert("enabled".into(), json!(true));
                for field in
                    ["near_lang", "far_lang", "near_mix_policy", "far_mix_policy", "voice_id"]
                {
                    let val = text(body, field);
                    if !val.is_empty() {
                        map.insert(field.into(), json!(val));
                    }
                }
                if let Some(cloning) = body.get("peer_voice_cloning").and_then(Value::as_bool) {
                    map.insert("peer_voice_cloning".into(), json!(cloning));
                }
                Value::Object(map)
            } else {
                json!({ "call_id": call_id, "enabled": false })
            };
            call(BusRequest::new(acct, API, "call.media.set_translation", params))
        }
        methods::CALL_SETTINGS_SET => {
            let Some(always_relay) = body.get("always_relay").and_then(Value::as_bool) else {
                return refuse_invalid("always_relay setting missing");
            };
            Plan::Call {
                request: BusRequest::new(
                    acct,
                    API,
                    "call.settings.set",
                    json!({ "always_relay": always_relay }),
                ),
                refresh: vec![Fetch::CallSettings],
            }
        }
        _ => refuse_invalid("no daemon counterpart"),
    }
}
