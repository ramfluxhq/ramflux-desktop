// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Conversations and groups as contexts, their pins and settings.
//!
//! A context is a conversation of `conversation.directory`, or an MLS group
//! of `group.list` (see `mls_group`: its context id is the group id). Its
//! kind, title, participants (principals), unread count, mute and
//! disappearing timer are the row's; a null title shows the conversation
//! id. A group conversation names its group (`group_id`); this account's
//! role in it (`my_role`) is shown on its own participant. A row without a
//! classification and without a group is a direct conversation. Archived
//! and hidden conversations are not shown.

use std::collections::BTreeMap;

use ramflux_desktop_core::{
    Context, ContextId, ContextKind, ContextPreview, DomainEvent, MomentId, ParticipantId, Role,
    Timestamp,
};
use serde_json::Value;

use super::{Translated, Translator, text};
use crate::directory::{Conversation, Group, field};

/// Moment id of a stored message.
pub(crate) fn message_moment_id(context: &ContextId, message: &str) -> MomentId {
    MomentId::new(format!("msg:{context}:{message}"))
}

fn role(name: &str) -> Option<Role> {
    match name {
        "owner" => Some(Role::Owner),
        "admin" => Some(Role::Admin),
        "member" => Some(Role::Member),
        "bot" => Some(Role::Bot),
        _ => None,
    }
}

impl Translator {
    /// Emits the context when it differs from what was reported.
    pub(super) fn put_context(&mut self, context: Context) -> Vec<DomainEvent> {
        if self.contexts.get(&context.id) == Some(&context) {
            return Vec::new();
        }
        self.contexts.insert(context.id.clone(), context.clone());
        vec![DomainEvent::ContextUpserted(context)]
    }

    fn remove_context(&mut self, id: &ContextId) -> DomainEvent {
        // A removed context keeps its pin: should it come back, it is
        // restored pinned.
        self.contexts.remove(id);
        let prefix = message_moment_id(id, "");
        self.moments.retain(|moment, _| !moment.as_str().starts_with(prefix.as_str()));
        DomainEvent::ContextRemoved { context_id: id.clone() }
    }

    /// A complete `group.list`.
    pub(super) fn groups(&mut self, rows: &[Value], _now: Timestamp) -> Vec<DomainEvent> {
        self.directory.groups = rows
            .iter()
            .filter_map(|row| Some((field(row, "group_id").or_else(|| field(row, "id"))?, row)))
            .map(|(id, row)| (id, Group::from_row(row)))
            .collect();
        self.index_conversations();
        let mut events = self.rebuild_contexts().events;
        let mls_rows: Vec<_> = rows.iter().filter_map(super::mls_group::summary).collect();
        self.mls_groups =
            mls_rows.iter().filter(|row| !row.dissolved).map(|row| row.group_id.clone()).collect();
        if !mls_rows.is_empty() {
            events.push(DomainEvent::MlsGroupsListed {
                rows: mls_rows,
                cursor: None,
                first_page: true,
            });
        }
        events
    }

    /// A complete `conversation.directory`.
    pub(super) fn conversations(&mut self, rows: &[Value]) -> Translated {
        self.conversation_rows = Some(rows.to_vec());
        self.index_conversations();
        let directory = &self.directory;
        self.renames.retain(|id, title| directory.title_of(id) != Some(title.as_str()));
        self.rebuild_contexts()
    }

    /// The directory's conversations: the directory rows and the listed
    /// MLS groups.
    fn index_conversations(&mut self) {
        let rows = self.conversation_rows.iter().flatten().chain(self.group_rows.iter());
        self.directory.conversations = rows
            .filter_map(|row| {
                Some((ContextId::new(field(row, "id")?), Conversation::from_row(row)))
            })
            .collect();
    }

    /// Contexts from the latest conversation rows and groups; removes the
    /// ones no longer listed.
    fn rebuild_contexts(&mut self) -> Translated {
        let mut out = Translated::default();
        let Some(mut rows) = self.conversation_rows.clone() else { return out };
        rows.extend(self.group_rows.iter().cloned());
        let mut listed = Vec::new();
        for row in &rows {
            let Some(id) = field(row, "id").map(ContextId::new) else { continue };
            if self.left.contains(&id) {
                continue;
            }
            let (context, named) = self.context_from_row(&id, row);
            for name in named {
                out.events.extend(self.named(&name));
            }
            let kind = context.kind;
            let hidden = context.hidden;
            if kind == ContextKind::Direct
                && let Some(capable) = row
                    .get("voice_call_capable")
                    .or_else(|| row.get("voiceCallCapable"))
                    .and_then(Value::as_bool)
                && let Some(peer) = self.direct_row_peer(row, &context.participants)
            {
                out.events.extend(self.set_conversation_voice_capable(&peer, capable, true));
            }
            out.events.extend(self.put_context(context));
            if row.get("pinned").and_then(Value::as_bool) == Some(true)
                || row.get("pin_order").and_then(Value::as_i64).is_some()
            {
                self.add_pin(&id);
            }
            if kind != ContextKind::Group
                && !hidden
                && (self.pins.contains(&id) || self.focus.as_ref() == Some(&id))
            {
                out.follow.push(self.message_read(&id));
            }
            listed.push(id);
        }
        // A conversation this device started stays until the directory has
        // listed it once: a listing that was read before the start (and
        // answered after it) does not know it yet.
        self.started.retain(|id| !listed.contains(id));
        let gone: Vec<ContextId> = self
            .contexts
            .keys()
            .filter(|id| !listed.contains(id) && !self.started.contains(*id))
            .cloned()
            .collect();
        for id in gone {
            out.events.push(self.remove_context(&id));
        }
        out.events.extend(self.place_interventions());
        out
    }

    /// One context, and the participant ids it names.
    fn context_from_row(&self, id: &ContextId, row: &Value) -> (Context, Vec<String>) {
        let conversation = Conversation::from_row(row);
        let kind = if ramflux_desktop_core::is_notepad_id(id)
            || row["is_notepad"].as_bool() == Some(true)
            || row["peer_kind"].as_str() == Some("notepad")
        {
            ContextKind::Notepad
        } else {
            match (conversation.kind, &conversation.group_id) {
                (Some(kind), _) => kind,
                (None, Some(_)) => ContextKind::Group,
                (None, None) => ContextKind::Direct,
            }
        };
        let mut participants: Vec<String> = row["participants"]
            .as_array()
            .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default();
        // A direct row names its peer (`peer_principal_id`) since the
        // read model resolves the route's commitment.
        if kind == ContextKind::Direct
            && let Some(peer) = field(row, "peer_principal_id")
            && !participants.contains(&peer)
        {
            participants.push(peer);
        }
        let group = conversation.group_id.as_ref().and_then(|g| self.directory.groups.get(g));
        let mut roles = BTreeMap::new();
        // An MLS group names this account's role only (`my_role`).
        if let (Some(group_id), Some(me)) =
            (&conversation.group_id, self.directory.self_principal.as_deref())
            && let Some(mine) = self.group_roles.get(group_id).and_then(|r| role(r))
        {
            if !participants.iter().any(|p| p == me) {
                participants.push(me.to_owned());
            }
            roles.insert(ParticipantId::new(me), mine);
        }
        if let Some(group) = group {
            let mut by_member: BTreeMap<String, Vec<Option<Role>>> = BTreeMap::new();
            for member in &group.members {
                let name = member.principal_id.clone().unwrap_or_else(|| member.member_id.clone());
                if !participants.contains(&name) {
                    participants.push(name.clone());
                }
                let role = group.roles.get(&member.member_id).and_then(|r| role(r));
                by_member.entry(name).or_default().push(role);
            }
            for (name, found) in by_member {
                if let Some(Some(first)) = found.first()
                    && found.iter().all(|r| r.as_ref() == Some(first))
                {
                    roles.insert(ParticipantId::new(name.as_str()), *first);
                }
            }
        }
        let known = self.contexts.get(id);
        let preview_obj = &row["preview"];
        let is_voice_preview = preview_obj["voice_note"].as_bool() == Some(true)
            || preview_obj["kind"].as_str() == Some("voice_note");
        let preview = if is_voice_preview {
            let duration_ms = preview_obj["duration_ms"]
                .as_u64()
                .or_else(|| preview_obj["duration_ms"].as_str().and_then(|s| s.parse().ok()))
                .or_else(|| {
                    preview_obj["duration_text"]
                        .as_str()
                        .and_then(ramflux_desktop_core::parse_duration_text_ms)
                });
            Some(ContextPreview::VoiceNote { duration_ms })
        } else {
            match preview_obj["kind"].as_str() {
                Some("text") => Some(ContextPreview::Text(text(preview_obj, "text").to_owned())),
                Some("attachment") => Some(ContextPreview::Attachment),
                Some("system") => Some(ContextPreview::Activity),
                Some(_) => Some(ContextPreview::Unsupported),
                None => None,
            }
        };
        let row_pin_order = row.get("pin_order").and_then(Value::as_i64);
        let row_pinned =
            row.get("pinned").and_then(Value::as_bool).or_else(|| row_pin_order.map(|_| true));
        let pinned =
            row_pinned.unwrap_or_else(|| known.is_some_and(|c| c.pinned) || self.pins.contains(id));
        let pin_order =
            if pinned { row_pin_order.or_else(|| known.and_then(|c| c.pin_order)) } else { None };
        let unread = if kind == ContextKind::Notepad {
            0
        } else {
            row["unread_count"].as_u64().map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX))
        };
        let context = Context {
            preview,
            last_activity: conversation.last_activity,
            id: id.clone(),
            kind,
            // The SDK names a direct conversation after its peer
            // (`peer_display_name`) when no title was kept.
            title: field(row, "title")
                .or_else(|| {
                    (kind == ContextKind::Direct).then(|| field(row, "peer_display_name")).flatten()
                })
                .unwrap_or_else(|| id.to_string()),
            participants: participants.iter().map(|p| ParticipantId::new(p.as_str())).collect(),
            pinned,
            pin_order,
            unread,
            muted: row["muted"].as_bool().unwrap_or(false),
            archived: row["archived"].as_bool().unwrap_or(false),
            hidden: row["hidden"].as_bool().unwrap_or(false),
            disappearing_secs: row["disappearing"]["timer_seconds"]
                .as_u64()
                .and_then(|s| u32::try_from(s).ok())
                .filter(|s| *s > 0),
            roles,
            epoch: group.and_then(|g| g.epoch),
        };
        (context, participants)
    }

    fn add_pin(&mut self, context: &ContextId) {
        if !self.pins.contains(context) {
            self.pins.push(context.clone());
            self.pins_changed = true;
        }
    }

    /// Applies a confirmed or local pin state (and optional `pin_order`) and
    /// returns the settings event.
    pub(super) fn local_pin(&mut self, context: &ContextId, pinned: bool) -> Vec<DomainEvent> {
        self.local_pin_with_order(context, pinned, None)
    }

    pub(super) fn local_pin_with_order(
        &mut self,
        context: &ContextId,
        pinned: bool,
        pin_order: Option<i64>,
    ) -> Vec<DomainEvent> {
        let is_mls = ramflux_desktop_core::mls_group::group_of(context).is_some();
        if !self.contexts.contains_key(context) && !is_mls {
            return Vec::new();
        }
        if pinned {
            self.add_pin(context);
        } else if self.pins.contains(context) {
            self.pins.retain(|id| id != context);
            self.pins_changed = true;
        }
        if !self.contexts.contains_key(context) && is_mls {
            return vec![DomainEvent::ContextSettingsChanged {
                context_id: context.clone(),
                pinned: Some(pinned),
                muted: None,
                disappearing: None,
                archived: None,
                hidden: None,
            }];
        }
        self.show_pin_with_order(context, pinned, pin_order)
    }

    /// Marks known, not yet pinned contexts of the persisted pins as pinned,
    /// in pin order. Called after the snapshot and when the lists change.
    pub fn restore_pins(&mut self) -> Vec<DomainEvent> {
        let due: Vec<ContextId> = self
            .pins
            .iter()
            .filter(|id| self.contexts.get(*id).is_some_and(|c| !c.pinned))
            .cloned()
            .collect();
        due.iter().flat_map(|id| self.show_pin_with_order(id, true, None)).collect()
    }

    fn show_pin_with_order(
        &mut self,
        context: &ContextId,
        pinned: bool,
        pin_order: Option<i64>,
    ) -> Vec<DomainEvent> {
        let Some(mut ctx) = self.contexts.get(context).cloned() else { return Vec::new() };
        ctx.pinned = pinned;
        ctx.pin_order = if pinned { pin_order.or(ctx.pin_order) } else { None };
        let changed = self.contexts.get(context) != Some(&ctx);
        self.contexts.insert(context.clone(), ctx.clone());
        let mut events = vec![DomainEvent::ContextSettingsChanged {
            context_id: context.clone(),
            pinned: Some(pinned),
            muted: None,
            disappearing: None,
            archived: None,
            hidden: None,
        }];
        if changed && pin_order.is_some() {
            events.push(DomainEvent::ContextUpserted(ctx));
        }
        events
    }

    /// Applies a confirmed context setting and returns its event.
    pub(super) fn context_setting(
        &mut self,
        context: &ContextId,
        muted: Option<bool>,
        disappearing: Option<ramflux_desktop_core::Disappearing>,
        archived: Option<bool>,
        hidden: Option<bool>,
    ) -> Vec<DomainEvent> {
        let is_mls = ramflux_desktop_core::mls_group::group_of(context).is_some();
        if let Some(mut ctx) = self.contexts.get(context).cloned() {
            if let Some(muted) = muted {
                ctx.muted = muted;
            }
            if let Some(timer) = disappearing {
                ctx.disappearing_secs = match timer {
                    ramflux_desktop_core::Disappearing::Off => None,
                    ramflux_desktop_core::Disappearing::After(secs) => Some(secs),
                };
            }
            if let Some(archived) = archived {
                ctx.archived = archived;
            }
            if let Some(hidden) = hidden {
                ctx.hidden = hidden;
            }
            self.contexts.insert(context.clone(), ctx);
        } else if !is_mls {
            return Vec::new();
        }
        vec![DomainEvent::ContextSettingsChanged {
            context_id: context.clone(),
            pinned: None,
            muted,
            disappearing,
            archived,
            hidden,
        }]
    }

    /// Clears cached read-model and surface state for a purged conversation or group
    /// and emits [`DomainEvent::ContextPurged`].
    pub(super) fn context_purged(&mut self, context: &ContextId) -> Vec<DomainEvent> {
        let is_mls = ramflux_desktop_core::mls_group::group_of(context).is_some();
        if !self.contexts.contains_key(context) && !is_mls {
            return Vec::new();
        }
        self.forget_read_cursor(context);
        let msg_prefix = message_moment_id(context, "");
        let surf_prefix = format!("surface:{context}:");
        let matches_ctx = |mid: &MomentId| {
            mid.as_str().starts_with(msg_prefix.as_str()) || mid.as_str().starts_with(&surf_prefix)
        };
        let mut purged_msg_ids: Vec<String> = self
            .moments
            .iter()
            .filter(|(mid, rep)| &rep.context_id == context || matches_ctx(mid))
            .filter_map(|(mid, _)| {
                mid.as_str().strip_prefix(msg_prefix.as_str()).map(str::to_owned)
            })
            .collect();
        for (mid, target) in &self.message_targets {
            if matches_ctx(mid) && !target.daemon_id.is_empty() {
                purged_msg_ids.push(target.daemon_id.clone());
            }
        }
        if let Some(own_map) = self.own_messages.get(context) {
            purged_msg_ids.extend(own_map.keys().cloned());
        }
        let mut events = Vec::new();
        for msg_id in purged_msg_ids {
            if !msg_id.is_empty() {
                events.extend(self.purge_message_media(&msg_id));
            }
        }
        self.moments.retain(|mid, rep| &rep.context_id != context && !matches_ctx(mid));
        self.message_targets.retain(|mid, _| !matches_ctx(mid));
        self.last_dm_reactions.retain(|mid, _| !matches_ctx(mid));
        self.last_surface_reactions.retain(|mid, _| !matches_ctx(mid));
        self.last_reaction_actors.retain(|mid, _| !matches_ctx(mid));
        self.pending_dm_reactions.retain(|(mid, _), _| !matches_ctx(mid));
        self.surface_row_targets.retain(|_, (mid, _)| !matches_ctx(mid));
        self.voice_played.retain(|mid| !matches_ctx(mid));
        self.voice_transcripts.retain(|(cid, _), _| cid != context);
        self.transcribing_in_flight.retain(|(cid, _)| cid != context);
        self.newest_peer.remove(context);
        self.own_messages.remove(context);
        self.read_sent.remove(context);
        self.read_retry_on_focus.remove(context);
        self.read_fallback.remove(context);
        self.refused_call_reads.remove(context);
        self.surfaces.retain(|_, s| s.target.conversation_id != context.as_str());
        if let Some(group_id) = ramflux_desktop_core::mls_group::group_of(context) {
            let mls_obj_prefix =
                format!("{}{group_id}:", ramflux_desktop_core::mls_group::CONTEXT_PREFIX);
            if let Some(folder) = &self.media_folder {
                crate::local::media_index::purge_prefix(folder, &mls_obj_prefix);
            }
            let mls_obj_ids: Vec<ramflux_desktop_core::ObjectId> = self
                .objects
                .keys()
                .filter(|oid| oid.as_str().starts_with(&mls_obj_prefix))
                .cloned()
                .collect();
            for oid in mls_obj_ids {
                self.media_files.remove(&oid);
                self.media.remove(&oid);
                self.voice_precache_candidates.remove(&oid);
                self.voice_precache_attempted.remove(&oid);
                if self.objects.remove(&oid).is_some() {
                    events.push(DomainEvent::ObjectRemoved { object_id: oid });
                }
            }
            self.pending_voice_precaches
                .retain(|j| !j.object.as_str().starts_with(&mls_obj_prefix));
            self.seen_mls_posts.retain(|(g, _)| g != group_id);
            self.mls_staged_sends.retain(|(g, _), _| g != group_id);
        }
        let is_notepad = ramflux_desktop_core::is_notepad_id(context)
            || self.contexts.get(context).is_some_and(Context::is_notepad);
        if !is_notepad && self.pins.contains(context) {
            self.pins.retain(|id| id != context);
            self.pins_changed = true;
        }
        if let Some(mut ctx) = self.contexts.get(context).cloned() {
            if !is_notepad {
                ctx.pinned = false;
                ctx.pin_order = None;
                ctx.hidden = true;
            } else {
                ctx.hidden = false;
            }
            ctx.archived = false;
            ctx.unread = 0;
            ctx.preview = None;
            ctx.last_activity = None;
            self.contexts.insert(context.clone(), ctx);
        }
        events.push(DomainEvent::ContextPurged { context_id: context.clone() });
        events
    }

    /// Materializes or refreshes the account's deterministic Notepad context from
    /// a `"conversation.notepad.get"` response.
    pub(crate) fn materialize_notepad(
        &mut self,
        answer: &Value,
    ) -> (Option<ContextId>, Vec<DomainEvent>) {
        let conv_row = answer.get("conversation").filter(|v| v.is_object()).unwrap_or(answer);
        let Some(cid) = field(conv_row, "id")
            .or_else(|| field(answer, "conversation_id"))
            .filter(|s| !s.is_empty())
        else {
            return (None, Vec::new());
        };
        let id = ContextId::new(&cid);
        let mut dir_conv = Conversation::from_row(conv_row);
        dir_conv.kind = Some(ContextKind::Notepad);
        self.directory.conversations.insert(id.clone(), dir_conv);
        self.started.insert(id.clone());
        let (mut ctx, named) = self.context_from_row(&id, conv_row);
        ctx.kind = ContextKind::Notepad;
        ctx.unread = 0;
        let mut events = Vec::new();
        for name in named {
            events.extend(self.named(&name));
        }
        events.extend(self.put_context(ctx));
        (Some(id), events)
    }

    /// Unhides (or materializes) the Notepad context after `"conversation.save_to_notepad"`.
    pub(crate) fn notepad_saved(
        &mut self,
        answer: &Value,
    ) -> (Option<ContextId>, Vec<DomainEvent>) {
        let cid = field(answer, "conversation_id").or_else(|| {
            self.contexts
                .keys()
                .find(|id| ramflux_desktop_core::is_notepad_id(id))
                .map(|id| id.as_str().to_owned())
        });
        let Some(cid) = cid.filter(|s| !s.is_empty()) else {
            return (None, Vec::new());
        };
        let id = ContextId::new(&cid);
        if self.contexts.contains_key(&id) {
            let events = self.context_setting(&id, None, None, None, Some(false));
            (Some(id), events)
        } else {
            let participants: Vec<ParticipantId> = self
                .directory
                .self_principal
                .iter()
                .map(|p| ParticipantId::new(p.as_str()))
                .collect();
            let mut dir_conv = Conversation::from_row(&serde_json::json!({
                "id": cid,
                "kind": "notepad",
                "is_notepad": true,
            }));
            dir_conv.kind = Some(ContextKind::Notepad);
            dir_conv.participants = self.directory.self_principal.iter().cloned().collect();
            self.directory.conversations.insert(id.clone(), dir_conv);
            self.started.insert(id.clone());
            let ctx = Context {
                id: id.clone(),
                kind: ContextKind::Notepad,
                title: id.to_string(),
                participants,
                pinned: false,
                pin_order: None,
                unread: 0,
                muted: false,
                archived: false,
                hidden: false,
                disappearing_secs: None,
                roles: BTreeMap::new(),
                epoch: None,
                last_activity: None,
                preview: None,
            };
            let events = self.put_context(ctx);
            (Some(id), events)
        }
    }

    /// Resolves the remote peer `ParticipantId` of a direct conversation row,
    /// returning `None` when the peer cannot yet be distinguished from self.
    fn direct_row_peer(
        &self,
        row: &Value,
        participants: &[ParticipantId],
    ) -> Option<ParticipantId> {
        let row_self = field(row, "self_principal_id");
        let self_known = row_self.is_some()
            || self.directory.self_principal.is_some()
            || self.directory.self_commitment.is_some();
        let is_self = |id: &str| {
            row_self.as_deref() == Some(id)
                || self.directory.self_principal.as_deref() == Some(id)
                || self.directory.self_commitment.as_deref() == Some(id)
        };
        if let Some(peer) = field(row, "peer_principal_id").filter(|p| !is_self(p)) {
            return Some(ParticipantId::new(peer));
        }
        if self_known {
            let mut non_self = participants.iter().filter(|p| !is_self(p.as_str()));
            let first = non_self.next()?;
            if non_self.next().is_none() {
                return Some(first.clone());
            }
        }
        None
    }

    /// Applies any direct-chat `voice_call_capable` flags from buffered
    /// `conversation_rows` once `self_principal` becomes known after an
    /// out-of-order initial snapshot.
    pub(super) fn sync_deferred_conversation_voice_capabilities(&mut self) -> Vec<DomainEvent> {
        let Some(rows) = self.conversation_rows.clone() else { return Vec::new() };
        let mut events = Vec::new();
        for row in &rows {
            let Some(capable) = row
                .get("voice_call_capable")
                .or_else(|| row.get("voiceCallCapable"))
                .and_then(Value::as_bool)
            else {
                continue;
            };
            let Some(id) = field(row, "id").map(ContextId::new) else { continue };
            let Some(participants) =
                self.contexts.get(&id).map(|c| (c.kind, c.participants.clone()))
            else {
                continue;
            };
            if participants.0 != ContextKind::Direct {
                continue;
            }
            if let Some(peer) = self.direct_row_peer(row, &participants.1)
                && self
                    .people
                    .get(&peer)
                    .is_none_or(|p| p.conversation_voice_call_capable.is_none())
            {
                events.extend(self.set_conversation_voice_capable(&peer, capable, false));
            }
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::fetch::{Fetch, Paged};
    use crate::translate::Scope;
    use ramflux_desktop_core::projection::conversations::{Preview, conversations};
    use ramflux_desktop_core::{AccountId, EventEnvelope, Store};

    #[test]
    fn directory_activity_reaches_the_account_store_without_loading_history() {
        let mut translator = Translator::new(Scope::Account(AccountId::new("owner")), "unused");
        let translated=translator.fetched(&Fetch::first(Paged::Conversations),&serde_json::json!({"conversations":[{"id":"c","kind":"direct","title":"Peer","last_activity":10}],"next_cursor":null}),Timestamp(0));
        let mut store = Store::new();
        for (ix, event) in translated.events.into_iter().enumerate() {
            let seq = u64::try_from(ix + 1).expect("test: bounded event sequence");
            store
                .apply(&EventEnvelope::new(seq, Timestamp(0), event))
                .expect("test: translated source fact");
        }
        let page = conversations(&store, "", 0, 100).expect("test: directory presentation");
        let row = page.rows.first().expect("test: unloaded conversation row");
        assert_eq!(
            row.at,
            Some(Timestamp(10_000)),
            "directory time must cross Source-to-Store as contract milliseconds"
        );
        assert_eq!(
            row.preview,
            Preview::Unavailable,
            "unloaded source activity must not acquire a fabricated preview"
        );
        assert_eq!(row.receipt, None, "unloaded source activity has no outgoing receipt fact");
    }

    #[test]
    fn direct_conversation_row_voice_call_capable_updates_peer_participant_positively_and_negatively()
     {
        use ramflux_desktop_core::{Intent, IntentError, IntentKind, handle_intent};
        use serde_json::json;

        fn apply_all(store: &mut Store, seq: &mut u64, events: Vec<DomainEvent>) {
            for event in events {
                *seq += 1;
                store.apply(&EventEnvelope::new(*seq, Timestamp(100), event)).expect("apply event");
            }
        }

        let mut translator = Translator::new(Scope::Account(AccountId::new("secondary")), "unused");
        let mut store = Store::new();
        let mut seq = 0_u64;
        apply_all(
            &mut store,
            &mut seq,
            vec![DomainEvent::CapabilitiesUpdated(ramflux_desktop_core::Capabilities {
                call_video_transport: true,
                ..Default::default()
            })],
        );
        let status_fetched = translator.fetched(
            &Fetch::AccountStatus(AccountId::new("secondary")),
            &json!({
                "local_account_id": "secondary",
                "state": "unlocked",
                "principal_id": "principal-me"
            }),
            Timestamp(95),
        );
        apply_all(&mut store, &mut seq, status_fetched.events);

        // Paired secondary Desktop device: no local `AgentRecord` in `store.agents()`,
        // and `identity.directory` / `contact.list` omit `voice_call_capable` (or report false).
        let id_fetched = translator.fetched(
            &Fetch::first(Paged::Identities),
            &json!({
                "identities": [
                    {
                        "principal_id": "principal-me",
                        "display_name": "Alex",
                        "kind": "human",
                        "kind_verified": true,
                        "is_self": true,
                        "devices": [{
                            "device_id": "dev-me-sec",
                            "signing_public_key": "pk-me",
                            "target_delivery_id": "del-me"
                        }]
                    },
                    {
                        "principal_id": "principal-remote-agent",
                        "display_name": "Orbit",
                        "kind": "headless_ai",
                        "kind_verified": true,
                        "verified_classification": "ai_agent",
                        "is_self": false,
                        "devices": [{
                            "device_id": "dev-orbit-1",
                            "signing_public_key": "pk-orbit",
                            "target_delivery_id": "del-orbit"
                        }]
                    }
                ]
            }),
            Timestamp(100),
        );
        apply_all(&mut store, &mut seq, id_fetched.events);
        let contact_fetched = translator.fetched(
            &Fetch::ContactList,
            &json!({
                "contacts": [{
                    "link_id": "lnk-orbit",
                    "requester_id": "principal-me",
                    "target_id": "principal-remote-agent",
                    "principal_id": "principal-remote-agent",
                    "state": "accepted",
                    "display_name": "Orbit",
                    "reachable": true,
                    "kind_asserted": "headless_ai",
                    "kind_verified": true,
                    "verified_classification": "ai_agent",
                    "root_source": "card"
                }]
            }),
            Timestamp(100),
        );
        apply_all(&mut store, &mut seq, contact_fetched.events);

        let me = ParticipantId::new("principal-me");
        let peer = ParticipantId::new("principal-remote-agent");
        let ctx = ContextId::new("dm:remote-agent");

        // 1. POSITIVE CONTROL: `conversation.directory` projects `"voice_call_capable": true`
        // onto the direct conversation row -> unlocks `peer` audio call (never touching `me`,
        // and keeping video call strictly refused for AI agents!).
        let conv_true = translator.fetched(
            &Fetch::first(Paged::Conversations),
            &json!({
                "conversations": [{
                    "id": "dm:remote-agent",
                    "kind": "direct",
                    "title": "Orbit",
                    "participants": ["principal-remote-agent", "principal-me"],
                    "self_principal_id": "principal-me",
                    "voice_call_capable": true,
                    "last_activity": 25
                }],
                "next_cursor": null
            }),
            Timestamp(110),
        );
        apply_all(&mut store, &mut seq, conv_true.events);

        assert_eq!(store.agents().count(), 0, "secondary device holds zero owned AgentRecords");
        assert!(
            store.participant_voice_call_capable(&peer),
            "conversation.directory voice_call_capable=true must project onto direct peer"
        );
        assert!(
            !store.participant(&me).is_some_and(|p| p.voice_call_capable),
            "self participant must never inherit peer voice_call_capable"
        );
        assert!(
            handle_intent(
                &store,
                Intent::human(IntentKind::StartCall { context_id: ctx.clone(), video: false }),
                Timestamp(120),
            )
            .is_ok(),
            "secondary device audio call to voice-capable remote agent must be allowed"
        );
        assert_eq!(
            handle_intent(
                &store,
                Intent::human(IntentKind::StartCall { context_id: ctx.clone(), video: true }),
                Timestamp(120),
            )
            .err(),
            Some(IntentError::AgentVideoCallUnsupported(peer.clone())),
            "video call to AI agent must still be refused"
        );

        // 2. NEGATIVE CONTROL: `conversation.directory` refreshes with `"voice_call_capable": false`
        // -> immediately clears `peer` `voice_call_capable` and refuses audio call!
        let conv_false = translator.fetched(
            &Fetch::first(Paged::Conversations),
            &json!({
                "conversations": [{
                    "id": "dm:remote-agent",
                    "kind": "direct",
                    "title": "Orbit",
                    "participants": ["principal-remote-agent", "principal-me"],
                    "self_principal_id": "principal-me",
                    "voice_call_capable": false,
                    "last_activity": 30
                }],
                "next_cursor": null
            }),
            Timestamp(130),
        );
        apply_all(&mut store, &mut seq, conv_false.events);

        assert!(
            !store.participant_voice_call_capable(&peer),
            "conversation.directory voice_call_capable=false must immediately revoke capability"
        );
        assert_eq!(
            handle_intent(
                &store,
                Intent::human(IntentKind::StartCall { context_id: ctx, video: false }),
                Timestamp(140),
            )
            .err(),
            Some(IntentError::AgentVoiceCallUnsupported(peer)),
            "audio call must be refused once conversation.directory reports voice_call_capable=false"
        );
    }

    #[test]
    fn deferred_self_principal_resolution_applies_conversation_voice_call_capable_to_peer_only() {
        use serde_json::json;

        // Out-of-order snapshot: `conversation.directory` arrives BEFORE `identity.directory`
        // (and omits both `self_principal_id` and `peer_principal_id`).
        fn apply_all(store: &mut Store, seq: &mut u64, events: Vec<DomainEvent>) {
            for event in events {
                *seq += 1;
                store.apply(&EventEnvelope::new(*seq, Timestamp(100), event)).expect("apply event");
            }
        }

        let mut translator = Translator::new(Scope::Account(AccountId::new("secondary")), "unused");
        let mut store = Store::new();
        let mut seq = 0_u64;

        let conv_first = translator.fetched(
            &Fetch::first(Paged::Conversations),
            &json!({
                "conversations": [{
                    "id": "dm:early-agent",
                    "kind": "direct",
                    "title": "Orbit",
                    "participants": ["principal-me", "principal-early-agent"],
                    "voice_call_capable": true
                }],
                "next_cursor": null
            }),
            Timestamp(100),
        );
        apply_all(&mut store, &mut seq, conv_first.events);
        assert!(
            !store.participant_voice_call_capable(&ParticipantId::new("principal-early-agent")),
            "before self_principal is known, ambiguous 2-party direct row must not guess which principal is self"
        );

        let id_second = translator.fetched(
            &Fetch::first(Paged::Identities),
            &json!({
                "identities": [
                    {
                        "principal_id": "principal-me",
                        "display_name": "Alex",
                        "kind": "human",
                        "kind_verified": true,
                        "is_self": true,
                        "devices": []
                    },
                    {
                        "principal_id": "principal-early-agent",
                        "display_name": "Orbit",
                        "kind": "headless_ai",
                        "kind_verified": true,
                        "is_self": false,
                        "devices": []
                    }
                ]
            }),
            Timestamp(105),
        );
        apply_all(&mut store, &mut seq, id_second.events);

        assert!(
            store.participant_voice_call_capable(&ParticipantId::new("principal-early-agent")),
            "deferred self-principal resolution must apply voice_call_capable=true to the peer"
        );
        assert!(
            !store
                .participant(&ParticipantId::new("principal-me"))
                .is_some_and(|p| p.voice_call_capable),
            "self must never be marked voice_call_capable"
        );
    }
}
