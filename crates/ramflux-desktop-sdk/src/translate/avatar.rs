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

    fn group_avatar_cache_root(&self) -> Option<std::path::PathBuf> {
        self.media_folder
            .clone()
            .or_else(|| crate::importer::avatar::private_avatar_staging_dir().ok())
    }

    fn cache_group_avatar_file(
        &mut self,
        group_id: &str,
        avatar_id_hint: Option<&str>,
        updated_at: u64,
        source_path: &str,
    ) -> (Option<String>, Option<String>) {
        if group_id.is_empty() || source_path.is_empty() {
            return (avatar_id_hint.map(str::to_owned), None);
        }
        let Ok(png_bytes) = std::fs::read(source_path) else {
            // Preserve synthetic non-existent test paths as-is.
            let id = avatar_id_hint.filter(|s| !s.is_empty()).map(str::to_owned);
            if let Some(ref aid) = id {
                self.mls_avatar_ids.insert(group_id.to_owned(), aid.clone());
            }
            return (id, Some(source_path.to_owned()));
        };
        let effective_id = match avatar_id_hint.filter(|s| !s.is_empty()) {
            Some(id) => id.to_owned(),
            None => {
                use sha2::{Digest as _, Sha256};
                let digest = Sha256::digest(&png_bytes);
                let mut hex = String::with_capacity(32);
                for &b in digest.iter().take(16) {
                    use std::fmt::Write as _;
                    let _ = write!(hex, "{b:02x}");
                }
                hex
            }
        };
        let account_id = self.account_id_str().unwrap_or("default").to_owned();
        let subject = format!("mls:{group_id}");
        if let Some(root) = self.group_avatar_cache_root()
            && let Some(cached) = avatar_cache::store(
                &root,
                &account_id,
                &subject,
                &effective_id,
                updated_at,
                &png_bytes,
            )
        {
            self.mls_avatar_ids.insert(group_id.to_owned(), effective_id.clone());
            return (Some(effective_id), Some(cached.to_string_lossy().into_owned()));
        }
        self.mls_avatar_ids.insert(group_id.to_owned(), effective_id.clone());
        (Some(effective_id), Some(source_path.to_owned()))
    }

    fn evict_group_avatar_file(&mut self, group_id: &str) {
        self.mls_avatar_ids.remove(group_id);
        if group_id.is_empty() {
            return;
        }
        let account_id = self.account_id_str().unwrap_or("default").to_owned();
        let subject = format!("mls:{group_id}");
        if let Some(root) = self.group_avatar_cache_root() {
            avatar_cache::evict_subject(&root, &account_id, &subject);
        }
    }

    /// Translates a `Fetch::GroupAvatar(group_id)` (`group.avatar.get`) read
    /// and versions the cached PNG path by `avatar_id` in `AvatarCache`.
    pub fn mls_group_avatar_get_read(&mut self, group_id: &str, reply: &Value) -> Vec<DomainEvent> {
        let mut events = super::mls_group::outcome(
            ramflux_desktop_core::methods::MLS_GROUP_AVATAR_GET,
            &serde_json::json!({ "group_id": group_id }),
            &Ok(reply.clone()),
        );
        let updated_at = reply
            .get("avatar")
            .and_then(|a| a.get("updated_at"))
            .or_else(|| reply.get("updated_at"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        self.rewrite_mls_avatar_outcomes(&mut events, updated_at);
        events
    }

    /// Rewrites `MlsAvatarOutcome` events with `avatar_id`-versioned `AvatarCache`
    /// paths and returns any follow-up `Fetch::GroupAvatar` reads needed when
    /// an MLS group's `avatar_id` is new or changed.
    pub fn process_mls_avatar_events(
        &mut self,
        events: &mut [DomainEvent],
        reply: Option<&Value>,
    ) -> Vec<Fetch> {
        let updated_at = reply
            .and_then(|r| {
                r.get("avatar").and_then(|a| a.get("updated_at")).or_else(|| r.get("updated_at"))
            })
            .and_then(Value::as_u64)
            .unwrap_or(0);
        self.rewrite_mls_avatar_outcomes(events, updated_at);
        self.mls_avatar_fetches(events)
    }

    fn rewrite_mls_avatar_outcomes(&mut self, events: &mut [DomainEvent], updated_at: u64) {
        use ramflux_desktop_core::mls_group::AvatarResult;
        for event in events.iter_mut() {
            let DomainEvent::MlsAvatarOutcome { group_id, result } = event else {
                continue;
            };
            match result {
                AvatarResult::Path { avatar_id, path: Some(raw_path) } => {
                    let (new_id, new_path) = self.cache_group_avatar_file(
                        group_id,
                        avatar_id.as_deref(),
                        updated_at,
                        raw_path,
                    );
                    *avatar_id = new_id;
                    if let Some(cached) = new_path {
                        *raw_path = cached;
                    }
                }
                AvatarResult::Path { path: None, .. } | AvatarResult::Cleared { .. } => {
                    self.evict_group_avatar_file(group_id);
                }
                AvatarResult::Set { .. } => {
                    // Force `mls_avatar_fetches` to re-fetch `group.avatar.get` immediately.
                    self.mls_avatar_ids.remove(group_id.as_str());
                }
                AvatarResult::Failed { .. } => {}
            }
        }
    }

    /// Inspects `events` (`MlsGroupsListed`, `MlsGroupInfoRead`, `MlsGroupEvent`,
    /// `MlsAvatarOutcome::Set`) and returns `Fetch::GroupAvatar(group_id)` for
    /// any group whose `avatar_id` is new or changed.
    pub fn mls_avatar_fetches(&mut self, events: &[DomainEvent]) -> Vec<Fetch> {
        use ramflux_desktop_core::mls_group::{AvatarResult, GroupEventKind, MlsAvatar, PostBody};
        let mut follow = Vec::new();
        let check_avatar = |this: &mut Self,
                            follow: &mut Vec<Fetch>,
                            group_id: &str,
                            avatar: Option<&MlsAvatar>| {
            if group_id.is_empty() {
                return;
            }
            match avatar.map(|a| a.avatar_id.as_str()).filter(|id| !id.is_empty()) {
                Some(new_id) => {
                    if this.mls_avatar_ids.get(group_id).map(String::as_str) != Some(new_id) {
                        // Record requested `avatar_id` so concurrent listings do not
                        // queue duplicate fetches before `group.avatar.get` answers.
                        this.mls_avatar_ids.insert(group_id.to_owned(), new_id.to_owned());
                        let fetch = Fetch::GroupAvatar(group_id.to_owned());
                        if !follow.contains(&fetch) {
                            follow.push(fetch);
                        }
                    }
                }
                None => {
                    if this.mls_avatar_ids.contains_key(group_id) {
                        this.evict_group_avatar_file(group_id);
                    }
                }
            }
        };
        for event in events {
            match event {
                DomainEvent::MlsGroupsListed { rows, .. } => {
                    for row in rows {
                        if !row.dissolved {
                            check_avatar(self, &mut follow, &row.group_id, row.avatar.as_ref());
                        }
                    }
                }
                DomainEvent::MlsGroupInfoRead { summary, .. } => {
                    if !summary.dissolved {
                        check_avatar(self, &mut follow, &summary.group_id, summary.avatar.as_ref());
                    }
                }
                DomainEvent::MlsGroupEvent {
                    group_id,
                    kind: GroupEventKind::Settings(post) | GroupEventKind::Post(post),
                    ..
                } => {
                    if let PostBody::Settings { change, .. } = &post.body
                        && let Some(ref avatar_change) = change.avatar
                    {
                        check_avatar(self, &mut follow, group_id, avatar_change.as_ref());
                    }
                }
                DomainEvent::MlsAvatarOutcome { group_id, result: AvatarResult::Set { .. } }
                    if !group_id.is_empty() =>
                {
                    let fetch = Fetch::GroupAvatar(group_id.clone());
                    if !follow.contains(&fetch) {
                        follow.push(fetch);
                    }
                }
                _ => {}
            }
        }
        follow
    }
}
