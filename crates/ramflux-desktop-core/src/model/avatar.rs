// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Own profile avatar (`profile.avatar.*`) and contact avatar (`contact.avatar.get`)
//! domain models.

use serde::{Deserialize, Serialize};

use crate::ids::ParticipantId;

/// Monotonic revision of an avatar record (`writer_epoch` + `seq`).
///
/// Core `bd16a383d` rejects JSON `null` for `expected_revision`; when no prior
/// avatar exists, send `{"writer_epoch": "0", "seq": "0"}`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AvatarRevision {
    /// Writer authority epoch (decimal u64 string).
    pub writer_epoch: String,
    /// Sequence number within the writer epoch.
    pub seq: u64,
}

impl Default for AvatarRevision {
    fn default() -> Self {
        Self { writer_epoch: "0".to_owned(), seq: 0 }
    }
}

/// Own account avatar state held in the store.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnAvatarState {
    /// Current revision reported by the daemon.
    pub revision: AvatarRevision,
    /// Whether an active (non-tombstoned) avatar is set.
    pub has_avatar: bool,
    /// Publication status (`"published"` or `"pending"`).
    pub publication: String,
    /// Path to the cached PNG in the account-scoped private cache directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
    /// Whether an upload or removal is currently in flight.
    #[serde(default)]
    pub busy: bool,
    /// Localized error key from the last avatar operation, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// A contact's avatar state held in the store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactAvatarState {
    /// The contact's account anchor / participant id.
    pub contact: ParticipantId,
    /// Current revision reported by the daemon.
    pub revision: AvatarRevision,
    /// Whether the contact has an avatar set.
    pub has_avatar: bool,
    /// Availability reported by the daemon (`"ready"`, `"pending"`, or `"none"`).
    pub availability: String,
    /// Path to the cached PNG in the account-scoped private cache directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
}

/// Maps a Core avatar error code to a desktop locale key.
pub fn avatar_error_key(code: &str) -> &'static str {
    match code {
        "avatar_invalid_image" => "avatar.error.invalid_image",
        "avatar_too_large" => "avatar.error.too_large",
        "avatar_conflict" => "avatar.error.conflict",
        "avatar_writer_unavailable" => "avatar.error.writer_unavailable",
        "avatar_stale_authority" => "avatar.error.stale_authority",
        "avatar_busy" => "avatar.error.busy",
        "avatar_not_visible" => "avatar.error.not_visible",
        "avatar_operation_conflict" => "avatar.error.conflict",
        _ => "avatar.error.failed",
    }
}
