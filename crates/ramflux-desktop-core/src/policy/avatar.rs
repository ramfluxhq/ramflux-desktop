// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Own profile avatar (`profile.avatar.*`) and contact avatar (`contact.avatar.get`)
//! policy decisions.

use serde_json::json;

use super::{Decision, Policy};
use crate::intent::{IntentKind, methods};
use crate::policy::IntentError;

pub(super) fn decide(
    policy: &Policy<'_>,
    kind: &IntentKind,
) -> Option<Result<Decision, IntentError>> {
    match kind {
        IntentKind::LoadOwnAvatar => {
            Some(Ok(Decision::Call(methods::PROFILE_AVATAR_GET, json!({ "include_bytes": true }))))
        }
        IntentKind::SetOwnAvatar { source_path } => Some(set_own(policy, source_path)),
        IntentKind::RemoveOwnAvatar => Some(remove_own(policy)),
        IntentKind::LoadContactAvatar { contact } => Some(Ok(Decision::Call(
            methods::CONTACT_AVATAR_GET,
            json!({ "contact": contact.as_str(), "include_bytes": true }),
        ))),
        _ => None,
    }
}

fn set_own(policy: &Policy<'_>, source_path: &str) -> Result<Decision, IntentError> {
    policy.human_only("set own avatar")?;
    let rev = &policy.store.own_avatar().revision;
    let writer_epoch = if rev.writer_epoch.is_empty() { "0" } else { rev.writer_epoch.as_str() };
    Ok(Decision::Call(
        methods::PROFILE_AVATAR_SET,
        json!({
            "source_path": source_path,
            "expected_revision": {
                "writer_epoch": writer_epoch,
                "seq": rev.seq.to_string(),
            }
        }),
    ))
}

fn remove_own(policy: &Policy<'_>) -> Result<Decision, IntentError> {
    policy.human_only("remove own avatar")?;
    let rev = &policy.store.own_avatar().revision;
    let writer_epoch = if rev.writer_epoch.is_empty() { "0" } else { rev.writer_epoch.as_str() };
    Ok(Decision::Call(
        methods::PROFILE_AVATAR_REMOVE,
        json!({
            "expected_revision": {
                "writer_epoch": writer_epoch,
                "seq": rev.seq.to_string(),
            }
        }),
    ))
}
