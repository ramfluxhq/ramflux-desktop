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

    fn evict_group_avatar_disk(&self, group_id: &str) {
        if group_id.is_empty() {
            return;
        }
        let account_id = self.account_id_str().unwrap_or("default").to_owned();
        let subject = format!("mls:{group_id}");
        if let Some(root) = self.group_avatar_cache_root() {
            avatar_cache::evict_subject(&root, &account_id, &subject);
        }
    }

    fn evict_group_avatar_file(&mut self, group_id: &str) {
        self.mls_avatar_ids.remove(group_id);
        self.evict_group_avatar_disk(group_id);
    }

    fn lookup_cached_group_avatar(
        &self,
        group_id: &str,
        avatar: &ramflux_desktop_core::mls_group::MlsAvatar,
    ) -> Option<String> {
        let root = self.group_avatar_cache_root()?;
        let account_id = self.account_id_str().unwrap_or("default");
        let subject = format!("mls:{group_id}");
        let seq = avatar.updated_at.and_then(|t| u64::try_from(t.0).ok()).unwrap_or(0);
        avatar_cache::lookup(&root, account_id, &subject, &avatar.avatar_id, seq)
            .or_else(|| {
                (seq != 0)
                    .then(|| {
                        avatar_cache::lookup(&root, account_id, &subject, &avatar.avatar_id, 0)
                    })
                    .flatten()
            })
            .map(|p| p.to_string_lossy().into_owned())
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
    /// paths, appends any warm-disk `AvatarCache` hits directly, and returns any
    /// remaining `Fetch::GroupAvatar` reads needed for missing or changed avatars.
    pub fn process_mls_avatar_events(
        &mut self,
        events: &mut Vec<DomainEvent>,
        reply: Option<&Value>,
    ) -> Vec<Fetch> {
        let updated_at = reply
            .and_then(|r| {
                r.get("avatar").and_then(|a| a.get("updated_at")).or_else(|| r.get("updated_at"))
            })
            .and_then(Value::as_u64)
            .unwrap_or(0);
        self.rewrite_mls_avatar_outcomes(events, updated_at);
        let (cached_events, follow) = self.mls_avatar_sync(events);
        events.extend(cached_events);
        follow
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
                AvatarResult::Path { avatar_id, path: None } => {
                    // Evict any stale PNG on disk, but preserve the checked
                    // `avatar_id` so subsequent `group.info`/`group.list` rows
                    // carrying the same id do not re-fetch `group.avatar.get`
                    // in a loop.
                    self.evict_group_avatar_disk(group_id);
                    if let Some(id) = avatar_id.as_deref().filter(|s| !s.is_empty()) {
                        self.mls_avatar_ids.insert(group_id.clone(), id.to_owned());
                    }
                }
                AvatarResult::Cleared { .. } => {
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
    /// `MlsAvatarOutcome::Set`), hydrates any warm-disk `AvatarCache` hits as
    /// immediate `MlsAvatarOutcome::Path` events, and returns `Fetch::GroupAvatar`
    /// only for groups whose avatar is missing from disk or explicitly reset.
    pub fn mls_avatar_sync(&mut self, events: &[DomainEvent]) -> (Vec<DomainEvent>, Vec<Fetch>) {
        use ramflux_desktop_core::mls_group::{AvatarResult, GroupEventKind, MlsAvatar, PostBody};
        let mut cached_events = Vec::new();
        let mut follow = Vec::new();
        let check_avatar = |this: &mut Self,
                            cached_events: &mut Vec<DomainEvent>,
                            follow: &mut Vec<Fetch>,
                            group_id: &str,
                            avatar: Option<&MlsAvatar>| {
            if group_id.is_empty() {
                return;
            }
            match avatar.filter(|a| !a.avatar_id.is_empty()) {
                Some(avatar) => {
                    let new_id = avatar.avatar_id.as_str();
                    if this.mls_avatar_ids.get(group_id).map(String::as_str) != Some(new_id) {
                        // Record requested `avatar_id` so concurrent listings do not
                        // queue duplicate fetches before `group.avatar.get` answers.
                        this.mls_avatar_ids.insert(group_id.to_owned(), new_id.to_owned());
                        if let Some(cached_path) = this.lookup_cached_group_avatar(group_id, avatar)
                        {
                            cached_events.push(DomainEvent::MlsAvatarOutcome {
                                group_id: group_id.to_owned(),
                                result: AvatarResult::Path {
                                    avatar_id: Some(new_id.to_owned()),
                                    path: Some(cached_path),
                                },
                            });
                        } else {
                            let fetch = Fetch::GroupAvatar(group_id.to_owned());
                            if !follow.contains(&fetch) {
                                follow.push(fetch);
                            }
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
                            check_avatar(
                                self,
                                &mut cached_events,
                                &mut follow,
                                &row.group_id,
                                row.avatar.as_ref(),
                            );
                        }
                    }
                }
                DomainEvent::MlsGroupInfoRead { summary, .. } => {
                    if !summary.dissolved {
                        check_avatar(
                            self,
                            &mut cached_events,
                            &mut follow,
                            &summary.group_id,
                            summary.avatar.as_ref(),
                        );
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
                        check_avatar(
                            self,
                            &mut cached_events,
                            &mut follow,
                            group_id,
                            avatar_change.as_ref(),
                        );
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
        (cached_events, follow)
    }

    /// Returns follow-up `Fetch::GroupAvatar` reads for `events`.
    pub fn mls_avatar_fetches(&mut self, events: &[DomainEvent]) -> Vec<Fetch> {
        self.mls_avatar_sync(events).1
    }
}

#[cfg(test)]
mod tests {
    use ramflux_desktop_core::mls_group::{AvatarResult, MlsAvatar};
    use ramflux_desktop_core::{AccountId, DomainEvent, Timestamp};
    use serde_json::json;

    use super::*;
    use crate::plan::fetch::Paged;
    use crate::translate::Scope;

    #[test]
    fn warm_disk_cache_hydrates_mls_group_avatar_without_rpc_and_misses_on_new_id() {
        let root = std::env::temp_dir().join(format!(
            "rf-mls-avatar-warm-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::remove_dir_all(&root);
        let cached_path = avatar_cache::store(&root, "acct-warm", "mls:g-1", "av-1", 1_000, b"png")
            .expect("seed warm disk cache");

        // Fresh Translator simulates app restart (in-memory `mls_avatar_ids` empty).
        let mut translator = Translator::new(Scope::Account(AccountId::new("acct-warm")), "sock");
        translator.set_media_folder(Some(root.clone()));

        let listed = translator.fetched(
            &Fetch::first(Paged::Groups),
            &json!({
                "groups": [{
                    "group_id": "g-1",
                    "name": "Warm Group",
                    "tier": 1000,
                    "members": 2,
                    "approval": false,
                    "my_role": "owner",
                    "host_node": "n",
                    "push": "all",
                    "avatar": { "avatar_id": "av-1", "updated_at": 1000 }
                }],
                "next_cursor": null
            }),
            Timestamp(2_000),
        );
        assert!(
            listed.follow.is_empty(),
            "warm disk cache hit must avoid Fetch::GroupAvatar RPC: {:?}",
            listed.follow
        );
        assert!(
            listed.events.iter().any(|e| matches!(
                e,
                DomainEvent::MlsAvatarOutcome {
                    group_id,
                    result: AvatarResult::Path { avatar_id: Some(id), path: Some(path) }
                } if group_id == "g-1" && id == "av-1" && path == &cached_path.to_string_lossy()
            )),
            "warm disk hit must emit MlsAvatarOutcome::Path directly: {:?}",
            listed.events
        );

        // Negative control 1: changed `avatar_id` not on disk MUST trigger `Fetch::GroupAvatar`.
        let rotated = translator.fetched(
            &Fetch::first(Paged::Groups),
            &json!({
                "groups": [{
                    "group_id": "g-1",
                    "name": "Warm Group",
                    "tier": 1000,
                    "members": 2,
                    "approval": false,
                    "my_role": "owner",
                    "host_node": "n",
                    "push": "all",
                    "avatar": { "avatar_id": "av-2", "updated_at": 2000 }
                }],
                "next_cursor": null
            }),
            Timestamp(3_000),
        );
        assert_eq!(
            rotated.follow,
            vec![Fetch::GroupAvatar("g-1".to_owned())],
            "unseen avatar_id must fetch from daemon"
        );
        assert!(
            !rotated.events.iter().any(|e| matches!(e, DomainEvent::MlsAvatarOutcome { .. })),
            "cache miss must not emit a bogus cached path"
        );

        // Negative control 2: `MlsAvatarOutcome::Set` always fetches canonical bytes even when
        // an entry with the same `avatar_id` exists on disk.
        let mut set_events = vec![DomainEvent::MlsAvatarOutcome {
            group_id: "g-1".to_owned(),
            result: AvatarResult::Set {
                log_seq: Some(9),
                avatar: Some(MlsAvatar {
                    avatar_id: "av-1".to_owned(),
                    updated_at: Some(Timestamp(1_000)),
                }),
            },
        }];
        let set_follow = translator.process_mls_avatar_events(&mut set_events, None);
        assert_eq!(set_follow, vec![Fetch::GroupAvatar("g-1".to_owned())]);

        let _ = std::fs::remove_dir_all(&root);
    }
}
