// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Own profile avatar (`profile.avatar.*`) and contact avatar (`contact.avatar.get`)
//! translation and account-scoped cache management.

use base64::Engine as _;
use ramflux_desktop_core::{
    AvatarRevision, ContactAvatarState, DomainEvent, OwnAvatarState, ParticipantId,
};
use serde_json::Value;

use super::{Translated, Translator, text};
use crate::local::avatar_cache;
use crate::plan::fetch::Fetch;

/// Stream topic emitted when own avatar changes.
pub const PROFILE_AVATAR_CHANGED: &str = "profile.avatar.changed";

const OWN_SUBJECT: &str = "self";

fn parse_revision(avatar: &Value) -> AvatarRevision {
    let rev = &avatar["revision"];
    let writer_epoch = rev
        .get("writer_epoch")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("0")
        .to_owned();
    let seq = rev
        .get("seq")
        .and_then(|v| v.as_str().and_then(|s| s.parse::<u64>().ok()).or_else(|| v.as_u64()))
        .unwrap_or(0);
    AvatarRevision { writer_epoch, seq }
}

fn decode_png_b64(answer: &Value) -> Option<Vec<u8>> {
    let encoded = answer.get("bytes_base64").and_then(Value::as_str).filter(|s| !s.is_empty())?;
    base64::engine::general_purpose::STANDARD.decode(encoded).ok()
}

impl Translator {
    fn account_id_str(&self) -> Option<&str> {
        self.scope.account().map(ramflux_desktop_core::AccountId::as_str)
    }

    /// Translates `profile.avatar.get`, `profile.avatar.set`, or `profile.avatar.remove`.
    pub fn own_avatar_answer(&mut self, answer: &Value) -> Translated {
        let avatar = &answer["avatar"];
        let revision = parse_revision(avatar);
        let has_avatar = avatar.get("has_avatar").and_then(Value::as_bool).unwrap_or(false);
        let publication = {
            let p = text(answer, "publication");
            if p.is_empty() { "published".to_owned() } else { p.to_owned() }
        };

        let mut local_path = None;
        let mut follow = Vec::new();

        if let (Some(folder), Some(account_id)) =
            (self.media_folder.as_deref(), self.account_id_str())
        {
            if !has_avatar {
                avatar_cache::evict_subject(folder, account_id, OWN_SUBJECT);
            } else if let Some(png) = decode_png_b64(answer) {
                if let Some(path) = avatar_cache::store(
                    folder,
                    account_id,
                    OWN_SUBJECT,
                    &revision.writer_epoch,
                    revision.seq,
                    &png,
                ) {
                    local_path = Some(path.to_string_lossy().into_owned());
                }
            } else {
                // `profile.avatar.set` returns metadata without `bytes_base64`:
                // fetch the canonical bytes once to populate the cache.
                follow.push(Fetch::OwnAvatar);
            }
        }

        let state = OwnAvatarState {
            revision,
            has_avatar,
            publication,
            local_path,
            busy: false,
            error: None,
        };
        Translated { events: vec![DomainEvent::OwnAvatarUpdated(state)], follow }
    }

    /// Translates a `profile.avatar.changed` stream event.
    pub fn own_avatar_changed(&mut self, body: &Value) -> Translated {
        let avatar = &body["avatar"];
        let revision = parse_revision(avatar);
        let has_avatar = avatar.get("has_avatar").and_then(Value::as_bool).unwrap_or(false);
        let publication = {
            let p = text(body, "publication");
            if p.is_empty() { "published".to_owned() } else { p.to_owned() }
        };

        if !has_avatar {
            if let (Some(folder), Some(account_id)) =
                (self.media_folder.as_deref(), self.account_id_str())
            {
                avatar_cache::evict_subject(folder, account_id, OWN_SUBJECT);
            }
            return Translated::events(vec![DomainEvent::OwnAvatarUpdated(OwnAvatarState {
                revision,
                has_avatar: false,
                publication,
                local_path: None,
                busy: false,
                error: None,
            })]);
        }

        // Evict stale revision and fetch the new bytes via `profile.avatar.get`.
        if let (Some(folder), Some(account_id)) =
            (self.media_folder.as_deref(), self.account_id_str())
        {
            avatar_cache::evict_subject(folder, account_id, OWN_SUBJECT);
        }
        Translated {
            events: vec![DomainEvent::OwnAvatarUpdated(OwnAvatarState {
                revision,
                has_avatar: true,
                publication,
                local_path: None,
                busy: false,
                error: None,
            })],
            follow: vec![Fetch::OwnAvatar],
        }
    }

    /// Translates a `contact.avatar.get` answer for `contact`.
    pub fn contact_avatar_answer(&mut self, contact: &str, answer: &Value) -> Translated {
        if contact.is_empty() {
            return Translated::default();
        }
        let avatar = &answer["avatar"];
        let revision = parse_revision(avatar);
        let has_avatar = avatar.get("has_avatar").and_then(Value::as_bool).unwrap_or(false);
        let availability = {
            let a = text(avatar, "availability");
            if a.is_empty() { "none".to_owned() } else { a.to_owned() }
        };

        let mut local_path = None;
        if let (Some(folder), Some(account_id)) =
            (self.media_folder.as_deref(), self.account_id_str())
        {
            if !has_avatar || availability != "ready" {
                avatar_cache::evict_subject(folder, account_id, contact);
            } else if let Some(png) = decode_png_b64(answer)
                && let Some(path) = avatar_cache::store(
                    folder,
                    account_id,
                    contact,
                    &revision.writer_epoch,
                    revision.seq,
                    &png,
                )
            {
                local_path = Some(path.to_string_lossy().into_owned());
            }
        }

        Translated::events(vec![DomainEvent::ContactAvatarUpdated(ContactAvatarState {
            contact: ParticipantId::new(contact),
            revision,
            has_avatar,
            availability,
            local_path,
        })])
    }

    /// Evicts a contact's cached avatar on contact removal or block.
    pub fn evict_contact_avatar(&self, contact: &str) -> Vec<DomainEvent> {
        if contact.is_empty() {
            return Vec::new();
        }
        if let (Some(folder), Some(account_id)) =
            (self.media_folder.as_deref(), self.account_id_str())
        {
            avatar_cache::evict_subject(folder, account_id, contact);
        }
        vec![DomainEvent::ContactAvatarEvicted { contact: ParticipantId::new(contact) }]
    }
}
