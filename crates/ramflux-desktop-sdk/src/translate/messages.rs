// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Stored messages of conversations and groups, as message moments.
//!
//! The source reads a conversation through the daemon's message read model
//! (`message.read` with `read_model: true`, schema
//! `ramflux.message.read_model.v1`): a newest-first page of rendered rows
//! rebuilt from the durable account store, direct and group conversations
//! alike. Each row names its original event (`id`, base64url, the same id
//! `message.submit` answers with), its author device, whether this account
//! wrote it (`is_own`), its state (`content`, `unsupported` or `tombstone`),
//! its kind, the text in force after edits, and the per-device receipts.
//!
//! Only `message` rows become message moments here. Calls, tasks and
//! surfaces have their own reads (`call.list`, `task.list`, `surface.list`)
//! that come with every message read, and control kinds (edits, reactions,
//! receipts, typing) are already folded into the rows they change.

use ramflux_desktop_core::{
    ContextId, DomainEvent, FallbackPayload, Lifecycle, MessagePayload, Moment, MomentId,
    MomentKind, ParticipantId, Receipt, Timestamp, UnsupportedInfo,
};
use serde_json::Value;

use super::conversation::message_moment_id;
use super::{Translated, Translator, list, text};
use crate::plan::fetch::Fetch;

/// Extracts provenance / forward metadata (`source_label`, `saved_from.label`,
/// `source.label`, or `forward.original_display_name`) from a `message.read` row.
fn extract_row_forward(row: &Value) -> Option<ramflux_desktop_core::ForwardRef> {
    let label = row
        .get("source_label")
        .and_then(Value::as_str)
        .or_else(|| row.get("saved_from").and_then(|v| v.get("label")).and_then(Value::as_str))
        .or_else(|| row.get("source").and_then(|v| v.get("label")).and_then(Value::as_str))
        .or_else(|| {
            row.get("forward")
                .and_then(|v| v.get("original_display_name").or_else(|| v.get("from_name")))
                .and_then(Value::as_str)
        })
        .or_else(|| {
            row.get("content")
                .and_then(|v| v.get("message"))
                .and_then(|v| v.get("forward"))
                .and_then(|v| v.get("original_display_name"))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let from_context = row
        .get("saved_from")
        .or_else(|| row.get("source"))
        .and_then(|v| v.get("conversation_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ContextId::new);
    let from_message = row
        .get("saved_from")
        .or_else(|| row.get("source"))
        .and_then(|v| v.get("message_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(MomentId::new);
    if label.is_none() && from_context.is_none() && from_message.is_none() {
        return None;
    }
    Some(ramflux_desktop_core::ForwardRef {
        from_context,
        from_message,
        from_name: label.map(str::to_owned),
    })
}

/// The contract every read-model page carries.
pub(crate) const READ_MODEL_SCHEMA: &str = "ramflux.message.read_model.v1";

/// The newest peer content row (message or call summary) seen in a
/// conversation, used to advance the read cursor via `message.receipt.read`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PeerReadMark {
    pub(super) at: u64,
    pub(super) id: String,
    pub(super) is_call: bool,
}

/// An optimistic 1:1 / Agent DM reaction toggle held until `message.read`
/// catches up (or the short hold window expires).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PendingDmReaction {
    pub(super) remove: bool,
    pub(super) baseline_count: u32,
    pub(super) baseline_mine: bool,
    pub(super) recorded_at: std::time::Instant,
}

impl Translator {
    /// Remembers the text of a message this device sent, shown until the
    /// read model lists it.
    pub(crate) fn remember_sent(&mut self, message_id: &str, body: &str) {
        self.plaintext.insert(&MomentId::new(message_id), body.to_owned());
    }

    /// One read-model page of a known context (its newest page, or an
    /// older one). A page of another schema is not read. The page's
    /// snapshot becomes the conversation's change cursor; its `next_before`
    /// is where older history continues (the newest page sets it only
    /// while no older page was read).
    pub(super) fn messages(
        &mut self,
        context: &ContextId,
        fetch: &Fetch,
        value: &Value,
        now: Timestamp,
    ) -> Translated {
        let page_cursor = match fetch {
            Fetch::MessagesBefore(_, before) => Some(before.clone()),
            _ => None,
        };
        let older = page_cursor.is_some();
        let is_pagination =
            older && self.older.get(context).and_then(Option::as_deref) == page_cursor.as_deref();
        if is_pagination {
            self.older_reading.remove(context);
        }
        if !self.contexts.contains_key(context) || text(value, "schema") != READ_MODEL_SCHEMA {
            return Translated::default();
        }
        let snapshot = value["snapshot_sequence"].as_u64();
        if let Some(snapshot) = snapshot {
            let cursor = self.read_cursors.entry(context.clone()).or_insert(snapshot);
            *cursor = (*cursor).max(snapshot);
        }
        let next = match &value["next_before"] {
            Value::Null => None,
            before => Some(before.to_string()),
        };
        if is_pagination || !self.older.contains_key(context) {
            self.older.insert(context.clone(), next);
        }
        // Oldest first, so moments are added in the order they were written.
        let rows: Vec<Value> = list(value, "messages").iter().rev().cloned().collect();
        // An older page is history whatever its rows' journal positions say
        // (a reaction moves an old row's position forward): its rows carry
        // none, so they are never taken for arrivals.
        let mut events: Vec<DomainEvent> = snapshot
            .map(|sequence| DomainEvent::JournalSnapshot { sequence })
            .into_iter()
            .collect();
        events.extend(self.message_rows(context, &rows, !older, now));
        for row in &rows {
            let id = text(row, "id");
            if !id.is_empty() {
                let moment_id = message_moment_id(context, self.local_id(id));
                if self.moments.contains_key(&moment_id) {
                    self.moment_page_cursor.insert(moment_id, page_cursor.clone());
                }
            }
        }
        Translated { events, follow: Vec::new() }
    }

    /// The rows of a known context changed after its cursor, oldest change
    /// first; the cursor moves to `next_after`, and while `more` remains
    /// the next changes are read.
    pub(super) fn message_changes(
        &mut self,
        context: &ContextId,
        value: &Value,
        now: Timestamp,
    ) -> Translated {
        if !self.contexts.contains_key(context) || text(value, "schema") != READ_MODEL_SCHEMA {
            return Translated::default();
        }
        let rows: Vec<Value> = list(value, "changes").to_vec();
        let mut events: Vec<DomainEvent> = value["snapshot_sequence"]
            .as_u64()
            .map(|sequence| DomainEvent::JournalSnapshot { sequence })
            .into_iter()
            .collect();
        events.extend(self.message_rows(context, &rows, true, now));
        let mut follow = Vec::new();
        if let Some(after) = value["next_after"].as_u64() {
            let cursor = self.read_cursors.entry(context.clone()).or_insert(after);
            *cursor = (*cursor).max(after);
            if value["more"].as_bool().unwrap_or(false) {
                follow.push(Fetch::MessageChanges(context.clone(), *cursor));
            }
        }
        Translated { events, follow }
    }

    /// The read of the page older than what is shown of `context`, unless
    /// its beginning was read, no page was read yet, or one is on its way.
    pub fn older_read(&mut self, context: &ContextId) -> Option<Fetch> {
        let before = self.older.get(context)?.clone()?;
        let read = Fetch::MessagesBefore(context.clone(), before);
        self.older_reading.insert(context.clone()).then_some(read)
    }

    /// The older page of `context` could not be read: it may be asked for
    /// again (only clears the pagination guard when `before` matches the
    /// active pagination cursor, so body-reload failures leave pagination intact).
    pub fn older_failed(&mut self, context: &ContextId, before: &str) {
        if self.older.get(context).and_then(Option::as_deref) == Some(before) {
            self.older_reading.remove(context);
        }
    }

    /// The change cursor of `context` is no longer usable (pruned, or
    /// ahead of the journal): its newest page is read again.
    pub fn forget_read_cursor(&mut self, context: &ContextId) {
        self.read_cursors.remove(context);
        self.older.remove(context);
        self.older_reading.remove(context);
        let prefix = message_moment_id(context, "");
        self.moment_page_cursor.retain(|id, _| !id.as_str().starts_with(prefix.as_str()));
    }

    /// Projects read-model rows (oldest first) of a known context; with
    /// `positioned` each moment carries its row's journal sequence.
    fn message_rows(
        &mut self,
        context: &ContextId,
        rows: &[Value],
        positioned: bool,
        now: Timestamp,
    ) -> Vec<DomainEvent> {
        if !self.contexts.contains_key(context) {
            return Vec::new();
        }
        let mut events = Vec::new();
        for row in rows {
            let state = text(row, "state");
            let id = text(row, "id");
            if id.is_empty() || self.superseded_ids.contains(id) {
                continue;
            }
            // Erased on this device only (a delete for me): the row leaves
            // the conversation here, and no other device is changed.
            if state == "tombstone" {
                if let Some(own) = self.own_messages.get_mut(context) {
                    own.remove(id);
                }
                if let Some((surface_mid, sref)) = self.surface_row_targets.remove(id) {
                    self.message_targets.remove(&surface_mid);
                    self.last_dm_reactions.remove(&surface_mid);
                    self.last_surface_reactions.remove(&surface_mid);
                    self.last_reaction_actors.remove(&surface_mid);
                    self.pending_dm_reactions.retain(|(mid, _), _| mid != &surface_mid);
                    self.surfaces.remove(&sref);
                    events.push(DomainEvent::Surface(
                        ramflux_desktop_core::SurfaceEvent::Removed {
                            surface_id: ramflux_desktop_core::SurfaceId::new(&sref),
                        },
                    ));
                    if row["erasure"]["scope"].as_str() == Some("local") {
                        continue;
                    }
                }
                if row["erasure"]["scope"].as_str() == Some("local") {
                    let moment_id = message_moment_id(context, self.local_id(id));
                    self.message_targets.remove(&moment_id);
                    if self.moments.remove(&moment_id).is_some() {
                        events.push(DomainEvent::MomentRemoved { moment_id });
                    }
                    continue;
                }
            }
            let is_own = row["is_own"].as_bool().unwrap_or(false)
                || ramflux_desktop_core::is_notepad_id(context);
            if state == "unsupported" && is_internal_nonchat_unsupported(row, is_own) {
                let at = row_read_order_ms(row);
                if is_own {
                    self.record_own_message(context, id, at);
                } else {
                    self.record_peer_read_mark(context, id, at, false);
                }
                continue;
            }
            if state == "content" {
                let kind = text(row, "kind");
                if matches!(kind, "call" | "task" | "surface" | "service") {
                    // Incoming call summaries (rendered via `call.list`) and
                    // peer task/surface/service rows (rendered via `task.list` /
                    // `surface.list`) still increment Core's DM `unread_count`
                    // and must advance the read mark when focused.
                    if !is_own {
                        self.record_peer_read_mark(
                            context,
                            id,
                            row_read_order_ms(row),
                            kind == "call",
                        );
                    }
                    if kind == "surface"
                        && let Some(sref) = self.resolve_dm_surface_ref(context, row, is_own)
                    {
                        let surface_mid = super::surfaces::surface_moment_id(context, &sref);
                        self.surface_row_targets.insert(id.to_owned(), (surface_mid.clone(), sref));
                        self.message_targets.insert(
                            surface_mid.clone(),
                            crate::plan::message::MessageTarget {
                                daemon_id: id.to_owned(),
                                revision: row["revision"].as_u64().unwrap_or(0),
                            },
                        );
                        let authoritative = self.row_reactions(row);
                        let reactions = self.reconcile_dm_reactions(&surface_mid, authoritative);
                        if self.last_surface_reactions.get(&surface_mid) != Some(&reactions) {
                            self.last_surface_reactions
                                .insert(surface_mid.clone(), reactions.clone());
                            events.push(DomainEvent::SurfaceReactionsUpdated {
                                moment_id: surface_mid.clone(),
                                reactions,
                            });
                        }
                        events.extend(self.emit_row_reaction_actors(&surface_mid, row));
                    }
                    continue;
                }
                if kind != "message" {
                    continue;
                }
            }
            // An own row the daemon lists before it answered the send is
            // that send: it is shown once its id is known (the send's
            // refresh reads it again), never as a second message. Sibling
            // devices (a message sent from this user's phone while Desktop
            // has a local send in flight) carry a distinct non-empty
            // `author.device_id` and must never be held back or hijacked.
            let row_device = author_device(row);
            let authored_by_this_device = row_device.is_empty()
                || self.self_device.as_deref().is_none_or(|me| row_device == me);
            let sending_in_context =
                self.sending.values().any(|ctx| ctx == context || ctx.as_str().is_empty());
            if is_own
                && authored_by_this_device
                && sending_in_context
                && !self.local_ids.contains_key(id)
                && !self.moments.contains_key(&message_moment_id(context, id))
            {
                continue;
            }
            // If `message.submit` failed after persisting the message locally in
            // the DM journal, reconcile the journal row onto the existing failed
            // local moment instead of spawning a second `✓` bubble.
            if is_own
                && authored_by_this_device
                && !id.is_empty()
                && !self.local_ids.contains_key(id)
                && !self.moments.contains_key(&message_moment_id(context, id))
                && let Some(row_text) = row["text"].as_str()
                && let Some(pos) = self
                    .failed_sends
                    .iter()
                    .position(|(ctx, _, txt)| ctx == context && txt == row_text)
            {
                let (_, local_id, _) = self.failed_sends.remove(pos);
                self.sent_as(&local_id, id);
            }
            // The newest content row a peer wrote is the conversation's read
            // mark (by its clock: a page of older history never moves it
            // back). Own messages are tracked separately as fallback anchors
            // in case an `hlc = 0` incoming call summary read is refused.
            if state == "content" {
                let at = row_read_order_ms(row);
                if is_own {
                    self.record_own_message(context, id, at);
                } else {
                    self.record_peer_read_mark(context, id, at, false);
                }
            }
            let (mut moment, objects) = self.message_moment(context, row, now);
            if positioned {
                moment.journal = row["journal_sequence"].as_u64();
            }
            events.extend(objects);
            events.extend(self.report_moment(moment));
        }
        events
    }

    /// The participant a sending device stands for.
    pub(super) fn origin(&self, sender: &str) -> ParticipantId {
        let own = self.self_device.as_deref() == Some(sender);
        let principal = if own {
            self.directory.self_principal.as_deref()
        } else {
            self.directory.principal_of_device(sender)
        };
        ParticipantId::new(principal.unwrap_or(sender))
    }

    /// Emits a stored message the first time, when its payload changed, or
    /// when the view asked for its body again; remembers only a digest.
    pub(super) fn report_moment(&mut self, moment: Moment) -> Option<DomainEvent> {
        let is_message = matches!(moment.kind, MomentKind::Message(_));
        let digest = super::digest(&moment.kind);
        let wanted = self.resend.remove(&moment.id);
        let known = self.moments.get(&moment.id);
        let event = match known {
            Some(seen) if seen.message && !is_message => return None,
            Some(seen) if seen.digest == digest && !wanted => return None,
            Some(_) => DomainEvent::MomentUpdated {
                moment_id: moment.id.clone(),
                lifecycle: Some(moment.lifecycle),
                kind: Some(moment.kind.clone()),
            },
            None => DomainEvent::MomentAdded(Box::new(moment.clone())),
        };
        self.moments.insert(
            moment.id,
            super::Reported { digest, message: is_message, context_id: moment.context_id },
        );
        Some(event)
    }

    fn message_moment(
        &mut self,
        context: &ContextId,
        row: &Value,
        now: Timestamp,
    ) -> (Moment, Vec<DomainEvent>) {
        // A message this device sent keeps the moment it was shown as.
        let daemon_id = text(row, "id").to_owned();
        let message = self.local_id(&daemon_id).to_owned();
        let own = row["is_own"].as_bool().unwrap_or(false)
            || ramflux_desktop_core::is_notepad_id(context);
        let origin = if own { self.own_origin() } else { self.origin(author_device(row)) };
        let thumbnails = self.thumbnails_from(&origin, own);
        let (media, mut objects) = match text(row, "state") {
            "content" => self.row_media(&message, &daemon_id, (own, thumbnails), row),
            // Deleted: the private copies of its files are erased at once.
            "tombstone" => (Vec::new(), self.purge_message_media(&message)),
            _ => (Vec::new(), Vec::new()),
        };
        let message = message.as_str();
        let moment_id = message_moment_id(context, message);
        if !daemon_id.is_empty() {
            self.message_targets.insert(
                moment_id.clone(),
                crate::plan::message::MessageTarget {
                    daemon_id: daemon_id.clone(),
                    revision: row["revision"].as_u64().unwrap_or(0),
                },
            );
        }
        let reply_to = reply_target(row).map(|target| ramflux_desktop_core::ReplyRef {
            message_id: message_moment_id(context, self.local_id(&target)),
        });
        let row_failed = text(row, "delivery_state") == "failed"
            || text(row, "status") == "failed"
            || (own
                && self.failed_ids.contains(message)
                && !matches!(receipt(row), Receipt::Delivered | Receipt::Read));
        let row_pending = own
            && !row_failed
            && matches!(text(row, "delivery_state"), "pending" | "submitting")
            && !matches!(receipt(row), Receipt::Delivered | Receipt::Read);
        if own && !row_pending {
            self.sending.remove(message);
            self.sending.remove(&daemon_id);
        }
        let kind = match text(row, "state") {
            "tombstone" => {
                self.voice_transcripts.remove(&(context.clone(), moment_id.as_str().to_owned()));
                if !daemon_id.is_empty() {
                    self.voice_transcripts.remove(&(context.clone(), daemon_id.clone()));
                }
                self.transcribing_in_flight
                    .remove(&(context.clone(), moment_id.as_str().to_owned()));
                if !daemon_id.is_empty() {
                    self.transcribing_in_flight.remove(&(context.clone(), daemon_id.clone()));
                }
                MomentKind::Message(MessagePayload { tombstone: true, ..Default::default() })
            }
            "content" => {
                let body = row["text"]
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| {
                        self.plaintext.get(&MomentId::new(message)).map(ToString::to_string)
                    })
                    .unwrap_or_default();
                let authoritative = self.row_reactions(row);
                let reactions = self.reconcile_dm_reactions(&moment_id, authoritative);
                objects.extend(self.emit_row_reaction_actors(&moment_id, row));
                let (voice_note, extra_voice_events) =
                    self.extract_dm_voice_note(row, message, &daemon_id, own, &media);
                objects.extend(extra_voice_events);
                if let Some(vn) = &voice_note
                    && self.voice_precache_allowed(context, &origin, own)
                {
                    self.schedule_voice_precache(&vn.object_id, vn.size);
                }
                let voice_played = own
                    || row["voice_played"].as_bool().unwrap_or(false)
                    || row["voicePlayed"].as_bool().unwrap_or(false)
                    || self.voice_played.contains(&moment_id);
                let hydrated_transcript = row
                    .get("voice_transcript")
                    .or_else(|| row.get("voiceTranscript"))
                    .or_else(|| {
                        row.get("voice_note").or_else(|| row.get("voiceNote")).and_then(|v| {
                            v.get("voice_transcript").or_else(|| v.get("voiceTranscript"))
                        })
                    })
                    .and_then(ramflux_desktop_core::VoiceTranscriptView::from_wire);
                let voice_transcript = if voice_note.is_some() {
                    if let Some(t) = hydrated_transcript {
                        self.voice_transcripts
                            .insert((context.clone(), moment_id.as_str().to_owned()), t.clone());
                        if !daemon_id.is_empty() {
                            self.voice_transcripts
                                .insert((context.clone(), daemon_id.clone()), t.clone());
                        }
                        Some(t)
                    } else {
                        self.voice_transcripts
                            .get(&(context.clone(), moment_id.as_str().to_owned()))
                            .or_else(|| {
                                (!daemon_id.is_empty())
                                    .then(|| {
                                        self.voice_transcripts
                                            .get(&(context.clone(), daemon_id.clone()))
                                    })
                                    .flatten()
                            })
                            .cloned()
                    }
                } else {
                    None
                };
                let (attachment, shown_media) = if voice_note.is_some() && media.len() <= 1 {
                    (None, Vec::new())
                } else {
                    (super::objects::single_file_attachment(&media), media)
                };
                MomentKind::Message(MessagePayload {
                    text: body,
                    receipt: if own {
                        if row_failed {
                            Receipt::Failed { retryable: true }
                        } else if row_pending {
                            Receipt::Sending
                        } else {
                            receipt(row)
                        }
                    } else {
                        Receipt::default()
                    },
                    attachment,
                    media: shown_media,
                    voice_note,
                    voice_played,
                    voice_transcript: voice_transcript.map(Box::new),
                    revision: row["revision"].as_u64().unwrap_or(0),
                    reply_to,
                    forward: extract_row_forward(row),
                    reactions,
                    ..Default::default()
                })
            }
            _ => MomentKind::Fallback(FallbackPayload {
                reason: "backend.message.unsupported_kind".to_owned(),
                text: String::new(),
                unsupported: Some(UnsupportedInfo {
                    kind: row["unsupported"]["kind"].to_string(),
                    layer: row["unsupported"]["layer"].to_string(),
                    reason: text(&row["unsupported"], "reason").to_owned(),
                    raw_length: row["unsupported"]["raw_length"].as_u64().unwrap_or(0),
                }),
            }),
        };
        let moment = Moment {
            journal: None,
            order: None,
            id: moment_id,
            context_id: context.clone(),
            origin,
            at: row["hlc_ms"]
                .as_u64()
                .filter(|&ms| ms > 0)
                .map_or(now, |ms| Timestamp(ms.try_into().unwrap_or(0))),
            kind,
            lifecycle: if row_failed {
                Lifecycle::Failed
            } else if row_pending {
                Lifecycle::InProgress
            } else {
                Lifecycle::Done
            },
        };
        (moment, objects)
    }

    pub(crate) fn optimistic_voice_played(&mut self, body: &Value) -> Vec<DomainEvent> {
        let context_id = ContextId::new(text(body, "context_id"));
        let moment_id = MomentId::new(text(body, "moment_id"));
        if context_id.as_str().is_empty() || moment_id.as_str().is_empty() {
            return Vec::new();
        }
        self.voice_played.insert(moment_id.clone());
        if let Some(reported) = self.moments.get_mut(&moment_id) {
            reported.digest = 0;
        }
        vec![DomainEvent::VoiceNotePlayed { context_id, moment_id }]
    }

    fn transcribe_effect_target(
        &self,
        body: &Value,
    ) -> Option<(ContextId, String, Option<String>)> {
        let context_raw = text(body, "context_id");
        if context_raw.is_empty() {
            return None;
        }
        let context_id = ContextId::new(context_raw);
        let moment_raw = text(body, "moment_id");
        let post_or_msg = {
            let p = text(body, "post_id");
            if p.is_empty() { text(body, "message_id") } else { p }
        };
        if ramflux_desktop_core::mls_group::group_of(&context_id).is_some() {
            let key = if !post_or_msg.is_empty() { post_or_msg } else { moment_raw };
            if key.is_empty() {
                return None;
            }
            let alt = (!moment_raw.is_empty() && moment_raw != key).then(|| moment_raw.to_owned());
            Some((context_id, key.to_owned(), alt))
        } else {
            let key = if !moment_raw.is_empty() {
                moment_raw.to_owned()
            } else if !post_or_msg.is_empty() {
                message_moment_id(&context_id, self.local_id(post_or_msg)).as_str().to_owned()
            } else {
                return None;
            };
            let wire_alt = self
                .message_targets
                .get(&MomentId::new(&key))
                .map(|t| t.daemon_id.clone())
                .or_else(|| (!post_or_msg.is_empty()).then(|| post_or_msg.to_owned()));
            Some((context_id, key, wire_alt))
        }
    }

    fn record_voice_transcript(
        &mut self,
        context_id: &ContextId,
        primary_id: &str,
        alt_id: Option<&str>,
        transcript: &ramflux_desktop_core::VoiceTranscriptView,
    ) {
        self.voice_transcripts
            .insert((context_id.clone(), primary_id.to_owned()), transcript.clone());
        if let Some(alt) = alt_id.filter(|s| !s.is_empty()) {
            self.voice_transcripts.insert((context_id.clone(), alt.to_owned()), transcript.clone());
        }
        if let Some(reported) = self.moments.get_mut(&MomentId::new(primary_id)) {
            reported.digest = 0;
        }
    }

    pub(crate) fn optimistic_voice_transcribe(&mut self, body: &Value) -> Vec<DomainEvent> {
        let Some((context_id, target_id, alt_id)) = self.transcribe_effect_target(body) else {
            return Vec::new();
        };
        let loading = ramflux_desktop_core::VoiceTranscriptView::Loading {
            phase: ramflux_desktop_core::VoiceTranscriptPhase::Transcribing,
            progress_pct: None,
        };
        self.transcribing_in_flight.insert((context_id.clone(), target_id.clone()));
        if let Some(alt) = alt_id.as_deref() {
            self.transcribing_in_flight.insert((context_id.clone(), alt.to_owned()));
        }
        self.record_voice_transcript(&context_id, &target_id, alt_id.as_deref(), &loading);
        vec![DomainEvent::VoiceTranscriptUpdated {
            context_id,
            message_id: target_id,
            transcript: loading,
        }]
    }

    pub(crate) fn voice_transcribe_done(
        &mut self,
        body: &Value,
        answer: &Value,
    ) -> Vec<DomainEvent> {
        let Some((context_id, target_id, alt_id)) = self.transcribe_effect_target(body) else {
            return Vec::new();
        };
        self.transcribing_in_flight.remove(&(context_id.clone(), target_id.clone()));
        if let Some(alt) = alt_id.as_deref() {
            self.transcribing_in_flight.remove(&(context_id.clone(), alt.to_owned()));
        }
        let transcript = ramflux_desktop_core::VoiceTranscriptView::from_wire(answer)
            .unwrap_or_else(|| ramflux_desktop_core::VoiceTranscriptView::Failed {
                error_code: Some("invalid_transcript_response".to_owned()),
            });
        self.record_voice_transcript(&context_id, &target_id, alt_id.as_deref(), &transcript);
        vec![DomainEvent::VoiceTranscriptUpdated { context_id, message_id: target_id, transcript }]
    }

    pub(crate) fn voice_transcribe_refused(
        &mut self,
        body: &Value,
        error: &crate::bus::BusError,
    ) -> Vec<DomainEvent> {
        let recognized_message_prefix = |msg: &str| {
            let head = msg.split([':', ' ']).next().unwrap_or_default().trim();
            matches!(
                head.to_ascii_lowercase().as_str(),
                "attachment_unavailable_offline"
                    | "networking_pending"
                    | "networkingpending"
                    | "offline"
                    | "authority_unavailable"
                    | "expired"
                    | "attachment_expired"
                    | "voice_audio_invalid"
            )
            .then(|| head.to_owned())
        };
        let error_code = match error {
            crate::bus::BusError::Daemon { reason_code: Some(reason), .. }
                if !reason.trim().is_empty() =>
            {
                Some(reason.clone())
            }
            crate::bus::BusError::Daemon { details: Some(details), code, message, .. } => details
                .get("error_code")
                .or_else(|| details.get("reason_code"))
                .or_else(|| details.get("code"))
                .or_else(|| details.get("reason"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
                .or_else(|| recognized_message_prefix(message))
                .or_else(|| (!code.trim().is_empty()).then(|| code.clone())),
            crate::bus::BusError::Daemon { code, message, .. } => {
                recognized_message_prefix(message)
                    .or_else(|| (!code.trim().is_empty()).then(|| code.clone()))
            }
            crate::bus::BusError::Timeout => Some("timeout".to_owned()),
            crate::bus::BusError::Transport(_) => Some("transport".to_owned()),
        };
        self.voice_transcribe_failed_code(body, error_code)
    }

    pub(crate) fn voice_transcribe_failed_code(
        &mut self,
        body: &Value,
        error_code: Option<String>,
    ) -> Vec<DomainEvent> {
        let Some((context_id, target_id, alt_id)) = self.transcribe_effect_target(body) else {
            return Vec::new();
        };
        self.transcribing_in_flight.remove(&(context_id.clone(), target_id.clone()));
        if let Some(alt) = alt_id.as_deref() {
            self.transcribing_in_flight.remove(&(context_id.clone(), alt.to_owned()));
        }
        let transcript = ramflux_desktop_core::VoiceTranscriptView::Failed { error_code };
        self.record_voice_transcript(&context_id, &target_id, alt_id.as_deref(), &transcript);
        vec![DomainEvent::VoiceTranscriptUpdated { context_id, message_id: target_id, transcript }]
    }

    pub(crate) fn streamed_voice_transcript(
        &mut self,
        body: &Value,
    ) -> (Vec<DomainEvent>, Vec<Fetch>) {
        let group_raw = text(body, "group_id");
        let conv_raw = text(body, "conversation_id");
        let context_id = if !group_raw.is_empty() {
            ramflux_desktop_core::mls_group::context_id(group_raw)
        } else if let Some(gid) =
            conv_raw.strip_prefix("mls:").or_else(|| conv_raw.strip_prefix("group:"))
        {
            ramflux_desktop_core::mls_group::context_id(gid)
        } else if !conv_raw.is_empty() {
            ContextId::new(conv_raw)
        } else {
            return (Vec::new(), Vec::new());
        };
        let raw_mid = {
            let m = text(body, "message_id");
            if m.is_empty() { text(body, "post_id") } else { m }
        };
        if raw_mid.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let is_mls = ramflux_desktop_core::mls_group::group_of(&context_id).is_some();
        let target_id = if is_mls {
            raw_mid.to_owned()
        } else {
            message_moment_id(&context_id, self.local_id(raw_mid)).as_str().to_owned()
        };
        let status = {
            let s = text(body, "status");
            if s.is_empty() { text(body, "phase") } else { s }
        };
        let in_flight =
            self.transcribing_in_flight.contains(&(context_id.clone(), target_id.clone()))
                || self.transcribing_in_flight.contains(&(context_id.clone(), raw_mid.to_owned()));

        if status == "ready" && body.get("text").and_then(Value::as_str).is_none() {
            let already_ready = self
                .voice_transcripts
                .get(&(context_id.clone(), target_id.clone()))
                .is_some_and(ramflux_desktop_core::VoiceTranscriptView::is_ready);
            if already_ready && !in_flight {
                return (Vec::new(), Vec::new());
            }
            if !is_mls && let Some(reported) = self.moments.get_mut(&MomentId::new(&target_id)) {
                reported.digest = 0;
            }
            let fetch =
                if is_mls { Fetch::GroupHistory(context_id) } else { Fetch::Messages(context_id) };
            return (Vec::new(), vec![fetch]);
        }

        let Some(transcript) = ramflux_desktop_core::VoiceTranscriptView::from_wire(body) else {
            return (Vec::new(), Vec::new());
        };
        if matches!(transcript, ramflux_desktop_core::VoiceTranscriptView::Loading { .. }) {
            let already_ready = self
                .voice_transcripts
                .get(&(context_id.clone(), target_id.clone()))
                .is_some_and(ramflux_desktop_core::VoiceTranscriptView::is_ready);
            if already_ready && !in_flight {
                return (Vec::new(), Vec::new());
            }
        } else {
            self.transcribing_in_flight.remove(&(context_id.clone(), target_id.clone()));
            self.transcribing_in_flight.remove(&(context_id.clone(), raw_mid.to_owned()));
        }
        self.record_voice_transcript(&context_id, &target_id, Some(raw_mid), &transcript);
        (
            vec![DomainEvent::VoiceTranscriptUpdated {
                context_id,
                message_id: target_id,
                transcript,
            }],
            Vec::new(),
        )
    }

    fn extract_dm_voice_note(
        &mut self,
        row: &Value,
        local_message: &str,
        daemon_id: &str,
        own: bool,
        media: &[ramflux_desktop_core::MediaView],
    ) -> (Option<Box<ramflux_desktop_core::VoiceNoteView>>, Vec<DomainEvent>) {
        let parse_u64 =
            |v: &Value| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()));
        let parse_wf = |v: &Value| -> Vec<u8> {
            let raw: Vec<u8> = v
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(parse_u64)
                        .map(|n| u8::try_from(n.min(100)).unwrap_or(100))
                        .collect()
                })
                .unwrap_or_default();
            ramflux_desktop_core::normalize_waveform_bars(&raw)
        };

        let top_vn = row
            .get("voice_note")
            .filter(|v| v.is_object())
            .or_else(|| row.get("voiceNote").filter(|v| v.is_object()));

        // Fallback: check `row["media"]` or `row["content"]["message"]["media"]` for `voice_note == true`.
        let fallback_media_item = || -> Option<(usize, &Value)> {
            if let Some(arr) = row.get("media").and_then(Value::as_array)
                && let Some(found) = arr.iter().enumerate().find(|(_, item)| {
                    item["voice_note"].as_bool() == Some(true)
                        || item["voiceNote"].as_bool() == Some(true)
                })
            {
                return Some(found);
            }
            if let Some(arr) = row["content"]["message"]["media"].as_array() {
                return arr.iter().enumerate().find(|(_, item)| {
                    item["voice_note"].as_bool() == Some(true)
                        || item["voiceNote"].as_bool() == Some(true)
                });
            }
            None
        };

        let (idx, src, fallback_mime, fallback_size) = if let Some(vn) = top_vn {
            let m0 = media.first();
            (0_usize, vn, m0.map_or("audio/mp4", |m| m.mime.as_str()), m0.map_or(0, |m| m.size))
        } else if let Some((i, item)) = fallback_media_item() {
            let mv = media.get(i);
            (i, item, mv.map_or("audio/mp4", |m| m.mime.as_str()), mv.map_or(0, |m| m.size))
        } else {
            return (None, Vec::new());
        };

        let mime_type = src
            .get("mime_type")
            .or_else(|| src.get("mimeType"))
            .or_else(|| src.get("mime"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_mime)
            .to_ascii_lowercase();
        let size = src.get("size").and_then(parse_u64).unwrap_or(fallback_size);
        let duration_text = src
            .get("duration_text")
            .or_else(|| src.get("durationText"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let duration_ms = src
            .get("duration_ms")
            .or_else(|| src.get("durationMs"))
            .and_then(parse_u64)
            .or_else(|| media.get(idx).and_then(|m| m.facts.duration_ms))
            .or_else(|| {
                duration_text.as_deref().and_then(ramflux_desktop_core::parse_duration_text_ms)
            })
            .unwrap_or(0);
        let waveform = parse_wf(&src["waveform"]);

        let expires_at = src
            .get("expires_at")
            .or_else(|| src.get("expiresAt"))
            .or_else(|| {
                src.get("large_manifest")
                    .or_else(|| src.get("largeManifest"))
                    .and_then(|m| m.get("expires_at").or_else(|| m.get("expiresAt")))
            })
            .and_then(parse_u64)
            .filter(|&at| at > 0);
        let wire_expired = src.get("state").and_then(Value::as_str) == Some("expired")
            || expires_at.is_some_and(|at| {
                let now_s = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                at <= now_s
            });

        let mut extra_events = Vec::new();
        let object_id = if let Some(mv) = media.get(idx) {
            mv.object_id.clone()
        } else {
            let oid = crate::plan::media::object_id(local_message, idx as u64);
            let canonical_alt = (!daemon_id.is_empty() && daemon_id != local_message)
                .then(|| crate::plan::media::object_id(daemon_id, idx as u64));
            if !daemon_id.is_empty()
                && !matches!(self.media.get(&oid), Some(crate::plan::media::MediaRef::Outgoing(_)))
            {
                self.media.insert(
                    oid.clone(),
                    crate::plan::media::MediaRef::Listed {
                        message_id: daemon_id.to_owned(),
                        index: idx as u64,
                        expires_at,
                    },
                );
            }
            let ext =
                if mime_type.contains("ogg") || mime_type.contains("opus") { "ogg" } else { "m4a" };
            let default_name = format!("voice.{ext}");
            if let Some(existing) = self.media_files.get(&oid).cloned()
                && !existing.is_file()
            {
                self.media_files.remove(&oid);
            }
            if !self.media_files.contains_key(&oid)
                && let Some(kept) = self.probe_cached_media_file(
                    &oid,
                    canonical_alt.as_ref(),
                    (size > 0).then_some(size),
                    Some(&default_name),
                    Some(&mime_type),
                    true,
                )
            {
                self.media_files.insert(oid.clone(), kept);
            }
            let local = self.media_files.get(&oid).map(|p| p.display().to_string());
            let known = self.objects.get(&oid);
            let held = known.filter(|o| {
                o.transfer.is_under_way()
                    || o.transfer.is_final()
                    || (matches!(o.transfer, ramflux_desktop_core::TransferState::Failed { .. })
                        && local.is_none())
            });
            let transfer = match (held, &local) {
                (Some(object), _) => object.transfer.clone(),
                (None, Some(_)) => ramflux_desktop_core::TransferState::Complete,
                (None, None) if wire_expired => ramflux_desktop_core::TransferState::Expired,
                (None, None) => ramflux_desktop_core::TransferState::Queued,
            };
            let safe_open = local.is_some()
                && self.media_files.get(&oid).is_some_and(|p| {
                    crate::importer::received::is_safe_open(
                        p,
                        Some(&default_name),
                        Some(&mime_type),
                    )
                });
            let obj = ramflux_desktop_core::Object {
                id: oid.clone(),
                name: known.and_then(|o| o.name.clone()).or(Some(default_name)),
                size: Some(size),
                direction: if own {
                    ramflux_desktop_core::Direction::Outbound
                } else {
                    ramflux_desktop_core::Direction::Inbound
                },
                transfer,
                saved_to: known.and_then(|o| o.saved_to.clone()),
                preview: None,
                mime: Some(mime_type.clone()),
                local_path: local,
                playable: false,
                safe_open,
            };
            extra_events.extend(self.put_object(obj));
            oid
        };

        (
            Some(Box::new(ramflux_desktop_core::VoiceNoteView {
                object_id,
                mime_type,
                size,
                duration_ms,
                duration_text,
                waveform,
            })),
            extra_events,
        )
    }

    fn resolve_dm_surface_ref(
        &self,
        context: &ContextId,
        row: &Value,
        own: bool,
    ) -> Option<String> {
        if let Some(sref) = row["surface_ref"]
            .as_str()
            .or_else(|| row["content"]["surface"]["surface_ref"].as_str())
            .filter(|s| !s.trim().is_empty())
        {
            return Some(sref.to_owned());
        }
        let surface_id = row["surface_id"]
            .as_str()
            .or_else(|| row["content"]["surface"]["surface_id"].as_str())
            .filter(|s| !s.trim().is_empty())?;
        let origin = if own { self.own_origin() } else { self.origin(author_device(row)) };
        if let Some((sref, _)) = self.surfaces.iter().find(|(_, known)| {
            known.target.conversation_id == context.as_str()
                && known.target.surface_id == surface_id
                && (known.target.author_principal_id == origin.as_str()
                    || origin.as_str().is_empty())
        }) {
            return Some(sref.clone());
        }
        if !origin.as_str().is_empty() {
            return crate::surface::surface_ref(context.as_str(), origin.as_str(), surface_id);
        }
        self.surfaces
            .iter()
            .find(|(_, known)| {
                known.target.conversation_id == context.as_str()
                    && known.target.surface_id == surface_id
            })
            .map(|(sref, _)| sref.clone())
    }

    pub(super) fn optimistic_dm_reaction(
        &mut self,
        moment_id: &MomentId,
        token: &str,
        remove: bool,
    ) -> Vec<DomainEvent> {
        if token.is_empty() {
            return Vec::new();
        }
        let is_surface = moment_id.as_str().starts_with("surface:");
        if is_surface {
            if !self.message_targets.contains_key(moment_id) {
                return Vec::new();
            }
            self.last_surface_reactions.remove(moment_id);
        } else {
            let Some(reported) = self.moments.get_mut(moment_id) else {
                return Vec::new();
            };
            if !reported.message {
                return Vec::new();
            }
            // Invalidate the cached digest so the following `message.read` always
            // reconciles the authoritative reaction counts back into `Store`.
            reported.digest = 0;
        }
        let baseline = self
            .last_dm_reactions
            .get(moment_id)
            .and_then(|list| list.iter().find(|r| r.token == token));
        let baseline_count = baseline.map_or(0, |r| r.count);
        let baseline_mine = baseline.is_some_and(|r| r.mine);
        self.pending_dm_reactions.insert(
            (moment_id.clone(), token.to_owned()),
            PendingDmReaction {
                remove,
                baseline_count,
                baseline_mine,
                recorded_at: std::time::Instant::now(),
            },
        );
        vec![DomainEvent::MomentReactionToggled {
            moment_id: moment_id.clone(),
            token: token.to_owned(),
            remove,
        }]
    }

    fn reconcile_dm_reactions(
        &mut self,
        moment_id: &MomentId,
        authoritative: Vec<ramflux_desktop_core::ReactionCount>,
    ) -> Vec<ramflux_desktop_core::ReactionCount> {
        const HOLD_TTL: std::time::Duration = std::time::Duration::from_secs(15);
        self.last_dm_reactions.insert(moment_id.clone(), authoritative.clone());
        self.pending_dm_reactions.retain(|_, pending| pending.recorded_at.elapsed() < HOLD_TTL);
        let matching_keys: Vec<(MomentId, String)> =
            self.pending_dm_reactions.keys().filter(|(mid, _)| mid == moment_id).cloned().collect();
        if matching_keys.is_empty() {
            return authoritative;
        }
        let mut merged = authoritative;
        for key in matching_keys {
            let Some(pending) = self.pending_dm_reactions.get(&key).copied() else {
                continue;
            };
            let token = &key.1;
            if pending.remove {
                if let Some(pos) = merged.iter().position(|r| r.token == *token) {
                    let (was_mine, was_count) = (merged[pos].mine, merged[pos].count);
                    let caught_up =
                        !was_mine && (!pending.baseline_mine || was_count < pending.baseline_count);
                    if caught_up {
                        self.pending_dm_reactions.remove(&key);
                    } else {
                        merged[pos].mine = false;
                        if was_mine || was_count >= pending.baseline_count {
                            merged[pos].count = merged[pos].count.saturating_sub(1);
                        }
                        if merged[pos].count == 0 {
                            merged.remove(pos);
                        }
                    }
                } else {
                    self.pending_dm_reactions.remove(&key);
                }
            } else if let Some(existing) = merged.iter_mut().find(|r| r.token == *token) {
                if existing.mine {
                    self.pending_dm_reactions.remove(&key);
                } else if !pending.baseline_mine && existing.count > pending.baseline_count {
                    // Authoritative count already reflects our reaction even if
                    // `mine` was omitted by an older read model; keep `mine = true`.
                    existing.mine = true;
                } else {
                    existing.mine = true;
                    if !pending.baseline_mine {
                        existing.count =
                            existing.count.max(pending.baseline_count.saturating_add(1));
                    }
                }
            } else {
                merged.push(ramflux_desktop_core::ReactionCount {
                    token: token.clone(),
                    count: pending.baseline_count.saturating_add(1).max(1),
                    mine: true,
                });
            }
        }
        merged
    }

    fn row_reactions(&self, row: &Value) -> Vec<ramflux_desktop_core::ReactionCount> {
        let Some(items) = row["reactions"].as_array() else { return Vec::new() };
        let self_anchor = self
            .scope
            .account()
            .and_then(|id| self.accounts.get(id))
            .and_then(|a| a.account_anchor.as_deref())
            .filter(|s| !s.is_empty());
        let self_commitment = self.directory.self_commitment.as_deref().filter(|s| !s.is_empty());
        let self_principal = self.directory.self_principal.as_deref().filter(|s| !s.is_empty());
        let own_row_anchor = row["is_own"]
            .as_bool()
            .unwrap_or(false)
            .then(|| text(&row["author"], "account_anchor"))
            .filter(|s| !s.is_empty());
        let is_self_actor = |raw: &str| {
            let stripped = raw.strip_prefix("principal-").unwrap_or(raw);
            !raw.is_empty()
                && (Some(raw) == self_anchor
                    || Some(stripped) == self_anchor
                    || Some(raw) == self_commitment
                    || Some(stripped) == self_commitment
                    || Some(raw) == self_principal
                    || (self_principal
                        .is_some_and(|p| p.strip_prefix("principal-").unwrap_or(p) == stripped))
                    || Some(raw) == own_row_anchor
                    || Some(stripped) == own_row_anchor)
        };
        let list_has_self = |arr: Option<&Vec<Value>>| {
            arr.is_some_and(|actors| {
                actors.iter().any(|actor| {
                    actor
                        .as_str()
                        .or_else(|| actor["anchor"].as_str())
                        .or_else(|| actor["account_anchor"].as_str())
                        .or_else(|| actor["principal_id"].as_str())
                        .or_else(|| actor["principal"].as_str())
                        .is_some_and(&is_self_actor)
                })
            })
        };
        items
            .iter()
            .filter_map(|item| {
                let token = item["token"]
                    .as_str()
                    .or_else(|| item["emoji"].as_str())
                    .filter(|s| !s.is_empty())?;
                let count = item["count"].as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0);
                if count == 0 {
                    return None;
                }
                let mine = item["mine"].as_bool().unwrap_or(false)
                    || item["is_me"].as_bool().unwrap_or(false)
                    || item["me"].as_bool().unwrap_or(false)
                    || item["reacted_by_me"].as_bool().unwrap_or(false)
                    || list_has_self(item["actors"].as_array())
                    || list_has_self(item["by"].as_array());
                Some(ramflux_desktop_core::ReactionCount { token: token.to_owned(), count, mine })
            })
            .collect()
    }

    fn emit_row_reaction_actors(&mut self, moment_id: &MomentId, row: &Value) -> Vec<DomainEvent> {
        let mut actors_map = std::collections::BTreeMap::new();
        if let Some(items) = row["reactions"].as_array() {
            for item in items {
                let Some(token) = item["token"]
                    .as_str()
                    .or_else(|| item["emoji"].as_str())
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let raw_list = item["actors"].as_array().or_else(|| item["by"].as_array());
                if let Some(arr) = raw_list {
                    let mut names = Vec::new();
                    for entry in arr {
                        let resolved = entry.as_str().map(str::to_owned).or_else(|| {
                            entry["display_name"]
                                .as_str()
                                .or_else(|| entry["display"].as_str())
                                .or_else(|| entry["principal_id"].as_str())
                                .or_else(|| entry["principal"].as_str())
                                .or_else(|| entry["anchor"].as_str())
                                .or_else(|| entry["account_anchor"].as_str())
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                        });
                        if let Some(actor) = resolved
                            && !names.contains(&actor)
                        {
                            names.push(actor);
                        }
                    }
                    if !names.is_empty() {
                        actors_map.insert(token.to_owned(), names);
                    }
                }
            }
        }
        if actors_map.is_empty() {
            if self.last_reaction_actors.remove(moment_id).is_some() {
                return vec![DomainEvent::ReactionActorsUpdated {
                    moment_id: moment_id.clone(),
                    actors: actors_map,
                }];
            }
            return Vec::new();
        }
        if self.last_reaction_actors.get(moment_id) == Some(&actors_map) {
            return Vec::new();
        }
        self.last_reaction_actors.insert(moment_id.clone(), actors_map.clone());
        vec![DomainEvent::ReactionActorsUpdated {
            moment_id: moment_id.clone(),
            actors: actors_map,
        }]
    }
}

/// The daemon id of the message a read-model row replies to (its typed
/// content's `reply_to`), base64url like every read-model id.
fn reply_target(row: &Value) -> Option<String> {
    if row["content"].is_null() {
        return None;
    }
    let content: ramflux_protocol::message::Content =
        serde_json::from_value(row["content"].clone()).ok()?;
    match content.value? {
        ramflux_protocol::message::content::Value::Message(message) => message
            .reply_to
            .filter(|target| !target.id.is_empty())
            .map(|target| ramflux_protocol::encode_base64url(&target.id)),
        _ => None,
    }
}

/// The device that wrote a read-model row, or empty.
fn author_device(row: &Value) -> &str {
    text(&row["author"], "device_id")
}

/// The best receipt any recipient device reported for an own message.
fn receipt(row: &Value) -> Receipt {
    let states: Vec<&str> = list(row, "receipts").iter().map(|r| text(r, "state")).collect();
    if states.contains(&"read") {
        Receipt::Read
    } else if states.contains(&"delivered") {
        Receipt::Delivered
    } else {
        Receipt::Sent
    }
}

impl Translator {
    fn record_peer_read_mark(&mut self, context: &ContextId, id: &str, at: u64, is_call: bool) {
        match self.newest_peer.get_mut(context) {
            Some(seen) if seen.id == id => {
                if at > seen.at {
                    seen.at = at;
                }
                return;
            }
            Some(seen) if at < seen.at || (at == seen.at && id <= seen.id.as_str()) => return,
            _ => {}
        }
        self.newest_peer.insert(context.clone(), PeerReadMark { at, id: id.to_owned(), is_call });
        self.refused_call_reads.remove(context);
        self.read_fallback.remove(context);
        self.read_retry_on_focus.remove(context);
    }

    fn record_own_message(&mut self, context: &ContextId, id: &str, at: u64) {
        self.own_messages.entry(context.clone()).or_default().insert(id.to_owned(), at);
        if let Some((call_at, call_id)) = self.refused_call_reads.get(context).cloned()
            && self.newest_peer.get(context).is_some_and(|mark| mark.id == call_id && mark.is_call)
            && at > call_at
        {
            self.refused_call_reads.remove(context);
            self.read_fallback.insert(context.clone(), id.to_owned());
        }
    }

    fn earliest_own_message_after(&self, context: &ContextId, after_ms: u64) -> Option<String> {
        self.own_messages
            .get(context)?
            .iter()
            .filter(|(_, at)| **at > after_ms)
            .min_by(|(id_a, at_a), (id_b, at_b)| at_a.cmp(at_b).then_with(|| id_a.cmp(id_b)))
            .map(|(id, _)| id.clone())
    }

    /// Clears any pending refocus retry after `message.receipt.read` succeeds.
    pub fn read_succeeded(&mut self, context: &ContextId) {
        self.read_retry_on_focus.remove(context);
    }

    /// Handles a failed `message.receipt.read` request.
    ///
    /// Shared call-summary rows carry `hlc = 0` in Core's storage identity, so
    /// `message.receipt.read` on an incoming call summary can be refused with
    /// `authorization_rejected` when an earlier read cursor has a higher order
    /// key. Falling back to the earliest subsequent own non-deleted message row
    /// advances the local read cursor and clears the unread badge without
    /// marking unseen incoming messages.
    ///
    /// Any non-fallback failure (such as `own-device retry capacity exceeded`,
    /// `Internal`, or `Timeout`) is logged to `desktop.log` without locally
    /// faking unread counts; transient/non-authorization failures are armed to
    /// retry on the next refocus rather than looping immediately.
    pub fn read_failed(
        &mut self,
        context: &ContextId,
        message_id: &str,
        error: &crate::bus::BusError,
    ) {
        if is_call_read_refused(error)
            && let Some(mark) = self.newest_peer.get(context).cloned()
            && mark.is_call
            && mark.id == message_id
        {
            if let Some(fallback) = self.earliest_own_message_after(context, mark.at) {
                self.refused_call_reads.remove(context);
                self.read_fallback.insert(context.clone(), fallback);
            } else {
                self.refused_call_reads.insert(context.clone(), (mark.at, mark.id));
            }
            return;
        }
        if !is_call_read_refused(error) {
            self.read_retry_on_focus.insert(context.clone());
        }
        super::log_read_failure("message.receipt.read", "context", context.as_str(), error);
    }

    /// The read receipts due: the conversation shown (focused) is marked
    /// read through its newest message or call summary a peer wrote, once per
    /// new mark (`message.receipt.read` `{conversation_id, message_id, reader_id}`).
    /// The SDK routes the receipt to the author's device, so the peer sees
    /// the message read. Own messages are never the mark unless an `hlc = 0`
    /// call-summary read was refused and fell back to the earliest subsequent
    /// own message row to clear the local unread cursor.
    pub fn take_reads(&mut self) -> Vec<crate::bus::BusRequest> {
        let (Some(reader), Some(account)) =
            (self.self_device.clone(), self.scope.account().map(ToString::to_string))
        else {
            return Vec::new();
        };
        let mut requests = Vec::new();
        for (context, fallback_id) in std::mem::take(&mut self.read_fallback) {
            requests.push(read_receipt_request(&account, &context, &fallback_id, &reader));
        }
        if let Some(context) = self.focus.clone()
            && let Some(mark) = self.newest_peer.get(&context).cloned()
            && self.read_sent.get(&context) != Some(&mark.id)
        {
            self.read_sent.insert(context.clone(), mark.id.clone());
            requests.push(read_receipt_request(&account, &context, &mark.id, &reader));
        }
        requests
    }
}

fn read_receipt_request(
    account: &str,
    context: &ContextId,
    message_id: &str,
    reader: &str,
) -> crate::bus::BusRequest {
    let body = serde_json::json!({
        "conversation_id": context,
        "message_id": message_id,
        "reader_id": reader,
    });
    let key = format!(
        "desk-read-{}",
        ramflux_protocol::hash_hex(
            "ramflux.desktop.read",
            format!("{context}\n{message_id}").as_bytes()
        )
    );
    crate::bus::BusRequest::new(Some(account), "message", "message.receipt.read", body)
        .with_operation_id(key.chars().take(64).collect())
}

fn is_call_read_refused(error: &crate::bus::BusError) -> bool {
    let crate::bus::BusError::Daemon { code, reason_code, .. } = error else {
        return false;
    };
    let matches = |value: &str| {
        matches!(
            value,
            "authorization_rejected"
                | "AuthorizationRejected"
                | "permission_denied"
                | "PermissionDenied"
        )
    };
    matches(code.as_str()) || reason_code.as_deref().is_some_and(matches)
}

fn row_read_order_ms(row: &Value) -> u64 {
    let hlc_ms = row["hlc_ms"].as_u64().unwrap_or(0);
    if hlc_ms > 0 {
        return hlc_ms;
    }
    if text(row, "kind") != "call" {
        return 0;
    }
    call_summary_timestamp_ms(row).unwrap_or(0)
}

fn call_summary_timestamp_ms(row: &Value) -> Option<u64> {
    if !row["content"].is_null()
        && let Ok(content) =
            serde_json::from_value::<ramflux_protocol::message::Content>(row["content"].clone())
        && let Some(ramflux_protocol::message::content::Value::Call(call)) = content.value
        && let Some(ramflux_protocol::message::call::Payload::Summary(summary)) = call.payload
    {
        for raw in [Some(summary.created_at), Some(summary.ended_at), summary.answered_at]
            .into_iter()
            .flatten()
        {
            if let Ok(ts) = u64::try_from(raw)
                && ts > 0
            {
                return Some(normalize_epoch_ms(ts));
            }
        }
    }
    let call = &row["content"]["call"];
    let summary = if call["summary"].is_object() { &call["summary"] } else { call };
    const KEYS: [&str; 12] = [
        "started_at_ms",
        "startedAtMs",
        "created_at_ms",
        "createdAtMs",
        "createdAt",
        "created_at",
        "ended_at_ms",
        "endedAtMs",
        "endedAt",
        "ended_at",
        "answeredAt",
        "answered_at",
    ];
    for container in [summary, call, row] {
        for key in KEYS {
            if let Some(ts) = json_positive_u64(&container[key]) {
                let ms = if key.ends_with("_ms") || key.ends_with("Ms") {
                    ts
                } else {
                    normalize_epoch_ms(ts)
                };
                return Some(ms);
            }
        }
    }
    None
}

fn json_positive_u64(value: &Value) -> Option<u64> {
    let parsed = value
        .as_u64()
        .or_else(|| value.as_i64().and_then(|v| u64::try_from(v).ok()))
        .or_else(|| value.as_str().and_then(|s| s.parse::<u64>().ok()))?;
    (parsed > 0).then_some(parsed)
}

fn normalize_epoch_ms(raw: u64) -> u64 {
    if raw > 10_000_000_000 { raw } else { raw.saturating_mul(1_000) }
}

fn is_internal_nonchat_unsupported(row: &Value, is_own: bool) -> bool {
    if is_own {
        return true;
    }
    let high_bit_courier_seq = row["device_sequence"]
        .as_str()
        .and_then(|s| s.parse::<u64>().ok())
        .or_else(|| row["device_sequence"].as_u64())
        .is_some_and(|seq| seq >= (1_u64 << 63));
    if high_bit_courier_seq {
        return true;
    }
    let Some(unsup) = row.get("unsupported").filter(|v| v.is_object()) else {
        return false;
    };
    let layer = unsup["layer"].as_u64().unwrap_or(0);
    let kind = unsup["kind"].as_u64().unwrap_or(0);
    let reason = unsup["reason"].as_str().unwrap_or("");
    (layer == 0 && kind == 0 && (reason.is_empty() || reason == "body_undecodable"))
        || matches!(kind, 2..=10 | 12)
}

#[cfg(test)]
mod tests {
    use ramflux_desktop_core::{
        AccountId, ContextId, DomainEvent, Lifecycle, MomentKind, Receipt, Timestamp,
    };
    use serde_json::json;

    use crate::bus::BusError;
    use crate::plan::fetch::{Fetch, Paged};
    use crate::translate::messages::READ_MODEL_SCHEMA;
    use crate::translate::{Scope, Translator};

    fn translator_with_dm(context: &str) -> Translator {
        let mut translator = Translator::new(Scope::Account(AccountId::new("acct-1")), "test.sock");
        translator.self_device = Some("dev-self".to_owned());
        let _ = translator.fetched(
            &Fetch::first(Paged::Conversations),
            &json!({
                "conversations": [{
                    "id": context,
                    "kind": "direct",
                    "title": "Peer",
                    "last_activity": 200,
                    "unread_count": 1
                }],
                "next_cursor": null
            }),
            Timestamp(0),
        );
        translator
    }

    #[test]
    fn failed_send_reconciles_journal_row_without_duplicate_sent_bubble() {
        let mut translator = Translator::new(Scope::Account(AccountId::new("acct-1")), "test.sock");
        let context = ContextId::new("dm:peer-1");
        let body = json!({ "context_id": "dm:peer-1", "text": "hello agent" });
        let _ = translator.outgoing_message(&body, "local-1", Receipt::Sending, Timestamp(100));
        let _ = translator.outgoing_message(
            &body,
            "local-1",
            Receipt::Failed { retryable: false },
            Timestamp(100),
        );
        let journal = json!({
            "messages": [{
                "id": "daemon-99",
                "is_own": true,
                "state": "content",
                "kind": "message",
                "text": "hello agent",
                "hlc_ms": 100,
                "journal_sequence": 29,
                "receipts": [],
                "author": { "device_id": "dev-self" }
            }]
        });
        let translated = translator.fetched(&Fetch::Messages(context), &journal, Timestamp(101));
        assert!(
            !translated.events.iter().any(|ev| matches!(ev, DomainEvent::MomentAdded(_))),
            "journal row for failed send must not spawn a duplicate bubble: {:?}",
            translated.events
        );
        for ev in &translated.events {
            if let DomainEvent::MomentUpdated { lifecycle, kind, .. } = ev {
                assert_eq!(*lifecycle, Some(Lifecycle::Failed));
                if let Some(MomentKind::Message(msg)) = kind {
                    assert!(matches!(msg.receipt, Receipt::Failed { .. }));
                }
            }
        }
    }

    #[test]
    fn incoming_call_summary_advances_read_mark_without_spawning_message_moment() {
        let context = ContextId::new("dm:peer-1");
        let mut translator = translator_with_dm("dm:peer-1");
        // Core lists newest-first by `order_key`, placing `hlc_ms = 0` shared call
        // summary rows after timed messages.
        let page = json!({
            "schema": READ_MODEL_SCHEMA,
            "snapshot_sequence": 12,
            "next_before": null,
            "messages": [
                {
                    "id": "msg-earlier",
                    "is_own": false,
                    "state": "content",
                    "kind": "message",
                    "text": "hello",
                    "hlc_ms": 100_000,
                    "journal_sequence": 10,
                    "receipts": [],
                    "author": { "device_id": "dev-peer" }
                },
                {
                    "id": "call-missed",
                    "is_own": false,
                    "state": "content",
                    "kind": "call",
                    "text": "incoming",
                    "hlc_ms": 0,
                    "journal_sequence": 12,
                    "content": {
                        "call": {
                            "summary": {
                                "createdAt": "200",
                                "endedAt": "200"
                            }
                        }
                    },
                    "receipts": [],
                    "author": { "device_id": "dev-peer" }
                }
            ]
        });
        let translated =
            translator.fetched(&Fetch::Messages(context.clone()), &page, Timestamp(250));
        let added_ids: Vec<String> = translated
            .events
            .iter()
            .filter_map(|ev| match ev {
                DomainEvent::MomentAdded(moment) => Some(moment.id.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(added_ids.len(), 1);
        assert!(added_ids[0].contains("msg-earlier"));

        translator.set_focus(Some(context));
        let reads = translator.take_reads();
        assert_eq!(reads.len(), 1);
        assert_eq!(reads[0].method, "message.receipt.read");
        assert_eq!(reads[0].body["message_id"], "call-missed");
        assert_eq!(reads[0].body["reader_id"], "dev-self");
        assert!(translator.take_reads().is_empty());
    }

    #[test]
    fn refused_call_summary_read_falls_back_to_earliest_subsequent_own_message() {
        let context = ContextId::new("dm:peer-1");
        let mut translator = translator_with_dm("dm:peer-1");
        let page = json!({
            "schema": READ_MODEL_SCHEMA,
            "snapshot_sequence": 20,
            "next_before": null,
            "messages": [
                {
                    "id": "own-2",
                    "is_own": true,
                    "state": "content",
                    "kind": "message",
                    "text": "second reply",
                    "hlc_ms": 400_000,
                    "journal_sequence": 20,
                    "receipts": [],
                    "author": { "device_id": "dev-self" }
                },
                {
                    "id": "own-1",
                    "is_own": true,
                    "state": "content",
                    "kind": "message",
                    "text": "first reply",
                    "hlc_ms": 300_000,
                    "journal_sequence": 19,
                    "receipts": [],
                    "author": { "device_id": "dev-self" }
                },
                {
                    "id": "own-deleted",
                    "is_own": true,
                    "state": "tombstone",
                    "kind": "tombstone",
                    "hlc_ms": 250_000,
                    "journal_sequence": 18,
                    "receipts": [],
                    "author": { "device_id": "dev-self" }
                },
                {
                    "id": "msg-1",
                    "is_own": false,
                    "state": "content",
                    "kind": "message",
                    "text": "earlier",
                    "hlc_ms": 100_000,
                    "journal_sequence": 15,
                    "receipts": [],
                    "author": { "device_id": "dev-peer" }
                },
                {
                    "id": "own-0",
                    "is_own": true,
                    "state": "content",
                    "kind": "message",
                    "text": "before call",
                    "hlc_ms": 50_000,
                    "journal_sequence": 14,
                    "receipts": [],
                    "author": { "device_id": "dev-self" }
                },
                {
                    "id": "own-call",
                    "is_own": true,
                    "state": "content",
                    "kind": "call",
                    "hlc_ms": 0,
                    "journal_sequence": 17,
                    "content": { "call": { "summary": { "created_at": 260, "ended_at": 260 } } },
                    "receipts": [],
                    "author": { "device_id": "dev-self" }
                },
                {
                    "id": "call-missed",
                    "is_own": false,
                    "state": "content",
                    "kind": "call",
                    "hlc_ms": 0,
                    "journal_sequence": 16,
                    "content": { "call": { "summary": { "created_at": 200, "ended_at": 200 } } },
                    "receipts": [],
                    "author": { "device_id": "dev-peer" }
                }
            ]
        });
        let _ = translator.fetched(&Fetch::Messages(context.clone()), &page, Timestamp(450));
        translator.set_focus(Some(context.clone()));

        let first = translator.take_reads();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].body["message_id"], "call-missed");

        // Core refuses `hlc = 0` call summary read with `authorization_rejected`.
        translator.read_failed(
            &context,
            "call-missed",
            &BusError::daemon("authorization_rejected", "read cursor cannot rewind"),
        );

        let fallback = translator.take_reads();
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].method, "message.receipt.read");
        assert_eq!(fallback[0].body["message_id"], "own-1");

        // Subsequent calls must not loop on either the call summary or the fallback.
        translator.read_failed(
            &context,
            "own-1",
            &BusError::daemon("authorization_rejected", "refused"),
        );
        assert!(translator.take_reads().is_empty());
    }

    #[test]
    fn refused_call_summary_read_triggers_when_subsequent_own_message_arrives() {
        let context = ContextId::new("dm:peer-1");
        let mut translator = translator_with_dm("dm:peer-1");
        let page = json!({
            "schema": READ_MODEL_SCHEMA,
            "snapshot_sequence": 10,
            "next_before": null,
            "messages": [{
                "id": "call-1",
                "is_own": false,
                "state": "content",
                "kind": "call",
                "hlc_ms": 0,
                "journal_sequence": 10,
                "content": { "call": { "summary": { "created_at": 200, "ended_at": 200 } } },
                "receipts": [],
                "author": { "device_id": "dev-peer" }
            }]
        });
        let _ = translator.fetched(&Fetch::Messages(context.clone()), &page, Timestamp(210));
        translator.set_focus(Some(context.clone()));
        assert_eq!(translator.take_reads()[0].body["message_id"], "call-1");

        // Refused before any subsequent own message exists: no fallback emitted yet.
        translator.read_failed(
            &context,
            "call-1",
            &BusError::daemon("authorization_rejected", "read cursor cannot rewind"),
        );
        assert!(translator.take_reads().is_empty());

        // Later own message arrives via changes feed and immediately unlocks fallback.
        let changes = json!({
            "schema": READ_MODEL_SCHEMA,
            "snapshot_sequence": 11,
            "next_after": 11,
            "more": false,
            "changes": [{
                "id": "own-after",
                "is_own": true,
                "state": "content",
                "kind": "message",
                "text": "calling back",
                "hlc_ms": 300_000,
                "journal_sequence": 11,
                "receipts": [],
                "author": { "device_id": "dev-self" }
            }]
        });
        let _ = translator.fetched(
            &Fetch::MessageChanges(context.clone(), 10),
            &changes,
            Timestamp(310),
        );
        let fallback = translator.take_reads();
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].body["message_id"], "own-after");

        // A later peer message supersedes the call mark normally.
        let peer_changes = json!({
            "schema": READ_MODEL_SCHEMA,
            "snapshot_sequence": 12,
            "next_after": 12,
            "more": false,
            "changes": [{
                "id": "peer-later",
                "is_own": false,
                "state": "content",
                "kind": "message",
                "text": "got it",
                "hlc_ms": 500_000,
                "journal_sequence": 12,
                "receipts": [],
                "author": { "device_id": "dev-peer" }
            }]
        });
        let _ =
            translator.fetched(&Fetch::MessageChanges(context, 11), &peer_changes, Timestamp(510));
        let next = translator.take_reads();
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].body["message_id"], "peer-later");
    }

    #[test]
    fn own_message_rows_with_pending_or_submitting_delivery_state_stay_in_progress() {
        let mut translator = translator_with_dm("dm-ana");
        let context = ContextId::new("dm-ana");
        let page = json!({
            "schema": READ_MODEL_SCHEMA,
            "snapshot_sequence": 3,
            "messages": [
                {
                    "id": "m-pending",
                    "is_own": true,
                    "state": "content",
                    "kind": "message",
                    "text": "on the way",
                    "hlc_ms": 1_000,
                    "journal_sequence": 1,
                    "delivery_state": "pending",
                    "receipts": [],
                    "author": { "device_id": "dev-self" }
                },
                {
                    "id": "m-submitting",
                    "is_own": true,
                    "state": "content",
                    "kind": "message",
                    "text": "still submitting",
                    "hlc_ms": 2_000,
                    "journal_sequence": 2,
                    "delivery_state": "submitting",
                    "receipts": [],
                    "author": { "device_id": "dev-self" }
                },
                {
                    "id": "m-submitted",
                    "is_own": true,
                    "state": "content",
                    "kind": "message",
                    "text": "sent",
                    "hlc_ms": 3_000,
                    "journal_sequence": 3,
                    "delivery_state": "submitted",
                    "receipts": [],
                    "author": { "device_id": "dev-self" }
                }
            ]
        });
        let translated = translator.fetched(&Fetch::Messages(context), &page, Timestamp(4_000));
        let added: Vec<_> = translated
            .events
            .iter()
            .filter_map(|e| match e {
                DomainEvent::MomentAdded(m) => Some(m),
                _ => None,
            })
            .collect();
        assert_eq!(added.len(), 3);
        for (id, expected_lifecycle, expected_receipt) in [
            ("msg:dm-ana:m-pending", Lifecycle::InProgress, Receipt::Sending),
            ("msg:dm-ana:m-submitting", Lifecycle::InProgress, Receipt::Sending),
            ("msg:dm-ana:m-submitted", Lifecycle::Done, Receipt::Sent),
        ] {
            let moment = added.iter().find(|m| m.id.as_str() == id).expect(id);
            assert_eq!(moment.lifecycle, expected_lifecycle, "{id}");
            assert!(
                matches!(&moment.kind, MomentKind::Message(p) if p.receipt == expected_receipt),
                "{id}: {:?}",
                moment.kind
            );
        }
    }

    #[test]
    fn request_bodies_reloads_older_page_without_clobbering_pagination_cursor() {
        let mut translator = translator_with_dm("dm-ana");
        let context = ContextId::new("dm-ana");
        let row = |id: &str, text: &str, ms: u64| {
            json!({
                "id": id,
                "is_own": false,
                "state": "content",
                "kind": "message",
                "text": text,
                "hlc_ms": ms,
                "journal_sequence": ms,
                "receipts": [],
                "author": { "device_id": "dev-peer" }
            })
        };
        let newest = json!({
            "schema": READ_MODEL_SCHEMA,
            "snapshot_sequence": 10,
            "next_before": { "cursor": "p1" },
            "messages": [row("m-new", "newest", 300)]
        });
        let page1 = json!({
            "schema": READ_MODEL_SCHEMA,
            "snapshot_sequence": 10,
            "next_before": { "cursor": "p2" },
            "messages": [row("m-old-1", "older page 1", 200)]
        });
        let page2 = json!({
            "schema": READ_MODEL_SCHEMA,
            "snapshot_sequence": 10,
            "next_before": { "cursor": "p3" },
            "messages": [row("m-old-2", "older page 2", 100)]
        });

        translator.fetched(&Fetch::Messages(context.clone()), &newest, Timestamp(1));
        let fetch_p1 = translator.older_read(&context).expect("cursor p1");
        let Fetch::MessagesBefore(_, cursor_p1) = fetch_p1.clone() else {
            panic!("expected MessagesBefore");
        };
        translator.fetched(&fetch_p1, &page1, Timestamp(2));
        let fetch_p2 = translator.older_read(&context).expect("cursor p2");
        translator.fetched(&fetch_p2, &page2, Timestamp(3));

        // Now ask to reload an evicted body from page 1.
        let m_old_1 = super::message_moment_id(&context, "m-old-1");
        let reloads = translator.request_bodies(std::slice::from_ref(&m_old_1));
        assert_eq!(reloads, vec![Fetch::MessagesBefore(context.clone(), cursor_p1.clone())]);

        // Re-fetching page 1 for body reload re-emits m-old-1's body...
        let reloaded = translator.fetched(&reloads[0], &page1, Timestamp(4));
        assert!(
            reloaded.events.iter().any(|e| matches!(
                e,
                DomainEvent::MomentUpdated { moment_id, kind: Some(MomentKind::Message(p)), .. }
                    if moment_id == &m_old_1 && p.text == "older page 1"
            )),
            "evicted older-page body must be re-emitted: {:?}",
            reloaded.events
        );
        // ...and MUST NOT overwrite the pagination cursor (which is already at p3).
        let next_older = translator.older_read(&context).expect("cursor p3 intact");
        assert_eq!(next_older, Fetch::MessagesBefore(context, "{\"cursor\":\"p3\"}".to_owned()));
    }

    #[test]
    fn non_fallback_read_receipt_failure_logs_warning_and_retries_only_on_refocus() {
        let context = ContextId::new("dm:peer-retry-256");
        let mut translator = translator_with_dm("dm:peer-retry-256");
        let page = json!({
            "schema": READ_MODEL_SCHEMA,
            "snapshot_sequence": 20,
            "next_before": null,
            "messages": [{
                "id": "m-peer-9",
                "is_own": false,
                "state": "content",
                "kind": "message",
                "text": "hello",
                "hlc_ms": 500_000,
                "journal_sequence": 20,
                "receipts": [],
                "author": { "device_id": "dev-peer" }
            }]
        });
        let _ = translator.fetched(&Fetch::Messages(context.clone()), &page, Timestamp(500_100));
        translator.set_focus(Some(context.clone()));

        let first = translator.take_reads();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].method, "message.receipt.read");
        assert_eq!(first[0].body["message_id"], "m-peer-9");

        // Core rejects due to own-device retry queue capacity: must emit a clear
        // warning to app_log and must not tight-loop while staying focused.
        let cursor = crate::local::app_log::capture_cursor();
        translator.read_failed(
            &context,
            "m-peer-9",
            &BusError::daemon("Internal", "own-device retry capacity exceeded"),
        );
        let lines = crate::local::app_log::captured_since(cursor);
        assert!(
            lines.iter().any(|l| {
                l.contains(" WARN ")
                    && l.contains("message.receipt.read failed:")
                    && l.contains("context=dm:peer-retry-256")
                    && l.contains("err=Internal")
                    && l.contains("own-device retry capacity exceeded")
            }),
            "expected diagnostic warning for message.receipt.read failure, got: {lines:?}"
        );
        assert!(
            translator.take_reads().is_empty(),
            "failed message.receipt.read must not immediately tight-loop while focused"
        );

        // Switching focus away and returning retries cleanly once.
        translator.set_focus(None);
        translator.set_focus(Some(context.clone()));
        let retry = translator.take_reads();
        assert_eq!(retry.len(), 1);
        assert_eq!(retry[0].method, "message.receipt.read");
        assert_eq!(retry[0].body["message_id"], "m-peer-9");

        // Negative control: once succeeded, no failure warning is logged and refocusing
        // does not redundantly resend the same read mark.
        let ok_cursor = crate::local::app_log::capture_cursor();
        translator.read_succeeded(&context);
        let ok_lines = crate::local::app_log::captured_since(ok_cursor);
        assert!(
            !ok_lines
                .iter()
                .any(|l| { l.contains("message.receipt.read") && l.contains("dm:peer-retry-256") }),
            "negative control: succeeded read must not emit warning: {ok_lines:?}"
        );
        translator.set_focus(None);
        translator.set_focus(Some(context));
        assert!(
            translator.take_reads().is_empty(),
            "confirmed read mark must not resend on refocus"
        );
    }

    #[test]
    fn call_summary_fallback_does_not_emit_spurious_failure_warning() {
        let context = ContextId::new("dm:peer-call-quiet");
        let mut translator = translator_with_dm("dm:peer-call-quiet");
        let page = json!({
            "schema": READ_MODEL_SCHEMA,
            "snapshot_sequence": 12,
            "next_before": null,
            "messages": [
                {
                    "id": "own-after-call",
                    "is_own": true,
                    "state": "content",
                    "kind": "message",
                    "text": "called back",
                    "hlc_ms": 300_000,
                    "journal_sequence": 12,
                    "receipts": [],
                    "author": { "device_id": "dev-self" }
                },
                {
                    "id": "call-missed-quiet",
                    "is_own": false,
                    "state": "content",
                    "kind": "call",
                    "hlc_ms": 0,
                    "journal_sequence": 11,
                    "content": { "call": { "summary": { "created_at": 200, "ended_at": 200 } } },
                    "receipts": [],
                    "author": { "device_id": "dev-peer" }
                }
            ]
        });
        let _ = translator.fetched(&Fetch::Messages(context.clone()), &page, Timestamp(400));
        translator.set_focus(Some(context.clone()));
        assert_eq!(translator.take_reads()[0].body["message_id"], "call-missed-quiet");

        let cursor = crate::local::app_log::capture_cursor();
        translator.read_failed(
            &context,
            "call-missed-quiet",
            &BusError::daemon("authorization_rejected", "read cursor cannot rewind"),
        );
        let lines = crate::local::app_log::captured_since(cursor);
        assert!(
            !lines.iter().any(|l| {
                l.contains("message.receipt.read") && l.contains("dm:peer-call-quiet")
            }),
            "expected call-summary fallback must not emit spurious warning: {lines:?}"
        );
        let fallback = translator.take_reads();
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].body["message_id"], "own-after-call");
    }

    #[test]
    fn own_sibling_unsupported_frame_is_hidden_while_peer_unsupported_renders_fallback() {
        let context = ContextId::new("dm:agent-sibling-unsup");
        let mut translator = translator_with_dm("dm:agent-sibling-unsup");
        let page = json!({
            "schema": READ_MODEL_SCHEMA,
            "snapshot_sequence": 20,
            "next_before": null,
            "messages": [
                {
                    "id": "own-sibling-task-frame",
                    "is_own": true,
                    "state": "unsupported",
                    "kind": "unsupported",
                    "hlc_ms": 500_000,
                    "journal_sequence": 20,
                    "unsupported": {
                        "kind": 77,
                        "layer": 1,
                        "reason": "unknown_kind",
                        "raw_length": 128
                    },
                    "receipts": [],
                    "author": { "device_id": "dev-ios-sibling" }
                },
                {
                    "id": "peer-high-bit-courier-frame",
                    "is_own": false,
                    "state": "unsupported",
                    "kind": "unsupported",
                    "device_sequence": "09223372036854776604",
                    "hlc_ms": 495_000,
                    "journal_sequence": 20,
                    "unsupported": {
                        "kind": 1,
                        "layer": 2,
                        "reason": "unsupported_layer",
                        "raw_length": 349
                    },
                    "receipts": [],
                    "author": { "device_id": "dev-agent-courier" }
                },
                {
                    "id": "peer-empty-body-projection",
                    "is_own": false,
                    "state": "unsupported",
                    "kind": "unsupported",
                    "device_sequence": "00000000000000000042",
                    "hlc_ms": 492_000,
                    "journal_sequence": 20,
                    "unsupported": {
                        "kind": 0,
                        "layer": 0,
                        "reason": "body_undecodable",
                        "raw_length": 0
                    },
                    "receipts": [],
                    "author": { "device_id": "dev-agent-courier" }
                },
                {
                    "id": "peer-future-msg",
                    "is_own": false,
                    "state": "unsupported",
                    "kind": "unsupported",
                    "device_sequence": "00000000000000000043",
                    "hlc_ms": 490_000,
                    "journal_sequence": 19,
                    "unsupported": {
                        "kind": 99,
                        "layer": 1,
                        "reason": "unknown_kind",
                        "raw_length": 256
                    },
                    "receipts": [],
                    "author": { "device_id": "dev-peer" }
                }
            ]
        });
        let translated = translator.fetched(&Fetch::Messages(context), &page, Timestamp(600));
        let added_ids: Vec<String> = translated
            .events
            .iter()
            .filter_map(|e| match e {
                DomainEvent::MomentAdded(m) => Some(m.id.as_str().to_owned()),
                _ => None,
            })
            .collect();
        // Positive + Negative control: own sibling, high-bit courier (`>= 1 << 63`), and empty-body
        // projection `state == "unsupported"` internal frames are omitted (while advancing peer read mark),
        // whereas genuine peer `!is_own` future chat message (`layer >= 1, kind == 99`) still renders fallback.
        assert_eq!(added_ids, vec!["msg:dm:agent-sibling-unsup:peer-future-msg"]);
    }
}
