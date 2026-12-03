// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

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
    Timestamp, methods,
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
    pub(super) fn groups(&mut self, rows: &[Value], now: Timestamp) -> Vec<DomainEvent> {
        let before = std::mem::take(&mut self.directory.groups);
        self.directory.groups = rows
            .iter()
            .filter_map(|row| Some((field(row, "group_id").or_else(|| field(row, "id"))?, row)))
            .map(|(id, row)| (id, Group::from_row(row)))
            .collect();
        self.group_rows = Self::group_conversation_rows(rows);
        self.group_roles = super::mls_group::own_roles(rows);
        self.index_conversations();
        let mut events = self.rebuild_contexts().events;
        let baseline = std::mem::replace(&mut self.groups_listed, true);
        events.extend(self.group_sync_moments(baseline.then_some(&before), now));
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

    /// Notes a rename on its way, so group calls carry the new name until
    /// the directory lists it.
    pub fn rename_sent(&mut self, method: &str, body: &Value) {
        if method == methods::CONTEXT_RENAME
            && let Some(title) = body["title"].as_str()
        {
            self.renames.insert(ContextId::new(text(body, "context_id")), title.to_owned());
        }
    }

    /// This account left the group conversation `context`: it is no longer
    /// listed (the daemon keeps the group's record).
    pub(super) fn left_group(&mut self, context: &ContextId) -> Vec<DomainEvent> {
        self.left.insert(context.clone());
        if self.contexts.contains_key(context) {
            vec![self.remove_context(context)]
        } else {
            Vec::new()
        }
    }

    /// Forgets a rename the daemon refused.
    pub(super) fn rename_failed(&mut self, body: &Value) {
        self.renames.remove(&ContextId::new(text(body, "context_id")));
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
            if self.left.contains(&id)
                || row["archived"].as_bool().unwrap_or(false)
                || row["hidden"].as_bool().unwrap_or(false)
            {
                continue;
            }
            let (context, named) = self.context_from_row(&id, row);
            for name in named {
                out.events.extend(self.named(&name));
            }
            let kind = context.kind;
            out.events.extend(self.put_context(context));
            if kind != ContextKind::Group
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
        let kind = match (conversation.kind, &conversation.group_id) {
            (Some(kind), _) => kind,
            (None, Some(_)) => ContextKind::Group,
            (None, None) => ContextKind::Direct,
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
        let preview = match row["preview"]["kind"].as_str() {
            Some("text") => Some(ContextPreview::Text(text(&row["preview"], "text").to_owned())),
            Some("attachment") => Some(ContextPreview::Attachment),
            Some("system") => Some(ContextPreview::Activity),
            Some(_) => Some(ContextPreview::Unsupported),
            None => None,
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
            // Pins are restored in pin order once the lists are known.
            pinned: known.is_some_and(|c| c.pinned),
            unread: row["unread_count"]
                .as_u64()
                .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX)),
            muted: row["muted"].as_bool().unwrap_or(false),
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

    /// Applies a desktop-local pin (the daemon has no pin method) and
    /// returns the settings event.
    pub(super) fn local_pin(&mut self, context: &ContextId, pinned: bool) -> Vec<DomainEvent> {
        if !self.contexts.contains_key(context) {
            return Vec::new();
        }
        if pinned {
            self.add_pin(context);
        } else if self.pins.contains(context) {
            self.pins.retain(|id| id != context);
            self.pins_changed = true;
        }
        self.show_pin(context, pinned)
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
        due.iter().flat_map(|id| self.show_pin(id, true)).collect()
    }

    fn show_pin(&mut self, context: &ContextId, pinned: bool) -> Vec<DomainEvent> {
        let Some(mut ctx) = self.contexts.get(context).cloned() else { return Vec::new() };
        ctx.pinned = pinned;
        self.contexts.insert(context.clone(), ctx);
        vec![DomainEvent::ContextSettingsChanged {
            context_id: context.clone(),
            pinned: Some(pinned),
            muted: None,
            disappearing: None,
        }]
    }

    /// Applies a confirmed context setting and returns its event.
    pub(super) fn context_setting(
        &mut self,
        context: &ContextId,
        muted: Option<bool>,
        disappearing: Option<ramflux_desktop_core::Disappearing>,
    ) -> Vec<DomainEvent> {
        let Some(mut ctx) = self.contexts.get(context).cloned() else { return Vec::new() };
        if let Some(muted) = muted {
            ctx.muted = muted;
        }
        if let Some(timer) = disappearing {
            ctx.disappearing_secs = match timer {
                ramflux_desktop_core::Disappearing::Off => None,
                ramflux_desktop_core::Disappearing::After(secs) => Some(secs),
            };
        }
        self.contexts.insert(context.clone(), ctx);
        vec![DomainEvent::ContextSettingsChanged {
            context_id: context.clone(),
            pinned: None,
            muted,
            disappearing,
        }]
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
}
