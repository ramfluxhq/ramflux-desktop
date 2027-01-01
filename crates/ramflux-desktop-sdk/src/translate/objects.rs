// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Attachments as objects: the files a message carries, and what the
//! desktop did with them (sending, downloading, saved).
//!
//! A read-model row carries its files in `content.message.media` (generated
//! content: protobuf JSON, camelCase; the snake_case spelling is read too):
//! name, declared type, size, the large manifest's expiry, and what the
//! sender declared about the media (`width`, `height`, `durationMs`,
//! `animated`, an inline thumbnail). The read model holds no key slot,
//! grant or read capability; a file is opened through the daemon's
//! importer only. Each file becomes an object named `<message>#<index>`
//! (the message id this device gave a message it sent, else the daemon's)
//! and a media row of its message:
//!
//! | file | object |
//! |---|---|
//! | a send being staged here | preparing, with the share accepted |
//! | a send uploading here | transferring, with the share uploaded |
//! | a send the user paused | paused, at its share |
//! | a download running here | transferring, with the bytes moved |
//! | downloaded here (or sent from this device) | complete, with the private copy |
//! | received, not downloaded, still in its window | queued (Download) |
//! | received, its window ended | expired |
//! | removed by its sender | removed (the private copy is erased) |
//! | not shared with this device | not on this device |
//! | this account's own, sent from another device | complete |
//!
//! An inline thumbnail is shown for this account's own messages and a
//! contact's, and for anyone else's only under the local switch; it is
//! checked before it is kept (JPEG or WebP still, byte size, and a header
//! read under fixed limits that must give the declared sides, see
//! `importer::received`) and is never drawn otherwise. A downloaded copy
//! is marked playable only when its content checks out as a video; only
//! then may it be opened in another app.
//!
//! A file being sent is shown before the daemon lists its message: the
//! message (receipt "sending") carries its media rows, and each object
//! counts the share staged into the daemon, then the share uploaded (from
//! the daemon's `attachment.transfer.changed` snapshots, never going back
//! within a generation). A refusal marks them not sent with a fixed reason
//! (never the daemon's own text); a missing attachment authority waits for
//! the connection first, and only a second refusal while connected says to
//! exchange contact cards. A send the user deleted for everyone shows as
//! deleting, then leaves the conversation, or shows as not deleted (with
//! Retry and Remove from this device) when nothing decides it.

use std::path::PathBuf;

/// Returns the object id when `media` consists of a single non-visual file
/// attachment (such as `application/pdf`), so callers inspecting either
/// `MessagePayload::attachment` or `MessagePayload::media` resolve it while
/// the message bubble renders strictly one file row.
pub(super) fn single_file_attachment(
    media: &[ramflux_desktop_core::MediaView],
) -> Option<ramflux_desktop_core::ObjectId> {
    let [single] = media else { return None };
    let mime = single.mime.to_ascii_lowercase();
    let is_visual = mime.starts_with("video/")
        || single.facts.animated == Some(true)
        || matches!(
            mime.as_str(),
            "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/bmp"
        )
        || ((mime.is_empty() || mime == "application/octet-stream")
            && ramflux_desktop_core::is_video_filename(&single.name));
    (!is_visual).then(|| single.object_id.clone())
}

use ramflux_desktop_core::{
    ContactLink, ContextId, Direction, DomainEvent, Fraction, Lifecycle, MediaFacts, MediaState,
    MediaView, MessagePayload, Moment, MomentKind, Object, ObjectId, ParticipantId, Receipt,
    Thumbnail, Timestamp, TransferState,
};
use serde_json::Value;

use super::Translator;
use super::conversation::message_moment_id;
use super::reason::{key, keyed};
use crate::bus::BusError;
use crate::importer::received;
use crate::plan::media::{MediaRef, SendJob, object_id};

/// The topic of the daemon's transfer snapshots.
pub const TRANSFER_TOPIC: &str = "attachment.transfer.changed";

/// Refusal codes of the attachment API (each is mapped below).
const KNOWN_CODES: [&str; 27] = [
    "path_refused",
    "file_too_large",
    "manifest_too_large",
    "stream_closed",
    "stream_offset",
    "digest_mismatch",
    "quota_exceeded",
    "disk_full",
    "peer_upgrade_required",
    "recipient_limit",
    "authority_unavailable",
    "recipient_empty",
    "not_grantee",
    "layout_invalid",
    "seal_failed",
    "upload_rejected",
    "expired",
    "stale_generation",
    "not_owner",
    "not_ready",
    "cancelled",
    "duplicate_operation",
    "attachment_deleted",
    "retirement_pending",
    "large_attachments",
    "integrity_failed",
    "object_revoked",
];

/// The most devices an attachment is shared with until the daemon
/// publishes its own figure (`attachment.limits`).
pub const MAX_DEVICES: u32 = 64;

/// Maximum voice-note payload size eligible for automatic background pre-caching (`16 MiB`).
pub const MAX_AUTO_PRECACHE_VOICE_BYTES: u64 = 16 * 1024 * 1024;

fn is_offline_import_error(error: &BusError) -> bool {
    match error {
        BusError::Transport(_) => true,
        BusError::Daemon { code, message, reason_code, details, .. } => {
            let matches_token = |raw: &str| {
                matches!(
                    raw.trim().to_ascii_lowercase().as_str(),
                    "networking_pending"
                        | "networkingpending"
                        | "offline"
                        | "unavailable"
                        | "authority_unavailable"
                        | "authorityunavailable"
                        | "attachment_unavailable_offline"
                        | "host_unreachable"
                        | "hostunreachable"
                        | "home_node_unreachable"
                        | "not_ready"
                        | "notready"
                        | "stream_closed"
                        | "streamclosed"
                )
            };
            matches_token(code)
                || reason_code.as_deref().is_some_and(matches_token)
                || details
                    .as_ref()
                    .and_then(|d| d["code"].as_str().or_else(|| d["reason_code"].as_str()))
                    .is_some_and(matches_token)
                || details.as_ref().and_then(|d| d["reason"].as_str()).is_some_and(matches_token)
                || message.split([':', ' ']).next().is_some_and(matches_token)
        }
        BusError::Timeout => false,
    }
}

fn is_expired_import_error(error: &BusError) -> bool {
    let BusError::Daemon { code, message, reason_code, details, .. } = error else {
        return false;
    };
    let matches_token = |raw: &str| {
        matches!(raw.trim().to_ascii_lowercase().as_str(), "expired" | "attachment_expired")
    };
    matches_token(code)
        || reason_code.as_deref().is_some_and(matches_token)
        || details
            .as_ref()
            .and_then(|d| d["code"].as_str().or_else(|| d["reason_code"].as_str()))
            .is_some_and(matches_token)
        || message.split([':', ' ']).next().is_some_and(matches_token)
}

/// The attachment refusal code of a failure: from the typed reason, the
/// error code, `details.code`, or a known code at the start of the message.
pub fn media_code(error: &BusError) -> Option<String> {
    let BusError::Daemon { code, message, reason_code, details, .. } = error else {
        return None;
    };
    let candidates = [
        reason_code.as_deref(),
        Some(code.as_str()),
        details.as_ref().and_then(|d| d["code"].as_str()),
        details.as_ref().and_then(|d| d["reason"].as_str()),
        message.split([':', ' ']).next(),
    ];
    candidates.into_iter().flatten().find(|c| KNOWN_CODES.contains(c)).map(str::to_owned)
}

/// The reason shown for a send that failed with `error`: a fixed text for
/// its code; an unknown code says the send failed (the code goes to the
/// diagnostic log only, never the daemon's own words).
pub fn media_reason(error: &BusError) -> String {
    if matches!(error, BusError::Daemon { code, .. } if code == "not_cleaned") {
        return crate::importer::NOT_CLEANED_REASON.to_owned();
    }
    match media_code(error).as_deref() {
        Some(code) => send_reason(code),
        None => key::MEDIA_SEND_FAILED.to_owned(),
    }
}

/// The reason shown for a send the daemon refused with `code`.
pub fn send_reason(code: &str) -> String {
    match code {
        // Mostly transient (no gateway connection yet): the bridge waits
        // and retries, and says to exchange cards only when it repeats.
        "authority_unavailable" => key::MEDIA_WAITING.to_owned(),
        "expired" => key::MEDIA_EXPIRED.to_owned(),
        "attachment_deleted" | "retirement_pending" => key::MEDIA_DELETED.to_owned(),
        "cancelled" => key::MEDIA_CANCELLED.to_owned(),
        "peer_upgrade_required" => key::MEDIA_PEER_UPGRADE.to_owned(),
        "recipient_limit" => {
            keyed(key::MEDIA_RECIPIENT_LIMIT, &[("max_devices", &MAX_DEVICES.to_string())])
        }
        "file_too_large" => key::MEDIA_FILE_TOO_LARGE.to_owned(),
        "manifest_too_large" => key::MEDIA_MANIFEST_TOO_LARGE.to_owned(),
        "quota_exceeded" => key::MEDIA_QUOTA.to_owned(),
        "disk_full" => key::MEDIA_DISK_FULL.to_owned(),
        "stream_closed" | "not_ready" => key::MEDIA_WAITING.to_owned(),
        "large_attachments" => key::MEDIA_NOT_ENABLED.to_owned(),
        "integrity_failed" => key::MEDIA_INTEGRITY.to_owned(),
        "contact_request_pending" | "ContactRequestPending" | "reach_closed" => {
            key::OPEN_REACH_CLOSED.to_owned()
        }
        "conversation_absent" | "unknown_conversation" | "policy_rejected" => {
            key::NO_ROUTE.to_owned()
        }
        "recipient_blocked" => key::OPEN_RECIPIENT_BLOCKED.to_owned(),
        "send_cost_required" | "send_cost_rejected" => key::OPEN_SEND_COST.to_owned(),
        "home_profile_stale" => key::CONTACT_HOME_STALE.to_owned(),
        _ => key::MEDIA_SEND_FAILED.to_owned(),
    }
}

/// What a download refused with `code` becomes.
fn download_state(code: Option<&str>, expires: Option<u64>) -> TransferState {
    let failed = |reason: &str| TransferState::Failed { reason: reason.to_owned() };
    match code {
        Some("attachment_deleted" | "retirement_pending") => TransferState::Removed,
        Some("not_grantee") => TransferState::NotOnThisDevice,
        // The attachment's own window ended; otherwise only the import's
        // lease did (the importer already started once more).
        Some("expired") if expires.is_none_or(|at| at <= now_seconds()) => TransferState::Expired,
        Some("cancelled") => TransferState::Queued,
        Some("disk_full") => failed(key::MEDIA_DISK_FULL),
        Some("integrity_failed") => failed(key::MEDIA_INTEGRITY),
        Some("large_attachments") => failed(key::MEDIA_NOT_ENABLED),
        Some("authority_unavailable" | "stream_closed" | "not_ready") => failed(key::MEDIA_WAITING),
        _ => failed(key::MEDIA_DOWNLOAD_FAILED),
    }
}

/// A string or number field of generated JSON (64-bit integers are
/// strings there).
fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str().and_then(|s| s.parse().ok()))
}

/// A field under its camelCase or snake_case name.
fn either<'a>(value: &'a Value, camel: &str, snake: &str) -> &'a Value {
    match &value[camel] {
        Value::Null => &value[snake],
        found => found,
    }
}

fn now_seconds() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// What a sender declared about one file.
fn facts_of(item: &Value) -> MediaFacts {
    let side = |camel, snake| {
        number(either(item, camel, snake)).and_then(|n| u32::try_from(n).ok()).filter(|n| *n > 0)
    };
    let (width, height) = match (side("width", "width"), side("height", "height")) {
        (Some(width), Some(height)) => (Some(width), Some(height)),
        _ => (None, None),
    };
    MediaFacts {
        width,
        height,
        duration_ms: number(either(item, "durationMs", "duration_ms")),
        animated: either(item, "animated", "animated").as_bool(),
    }
}

/// Validates and decodes an inline thumbnail wire object (`inlineThumbnail` /
/// `thumb`) under strict codec, dimension, and byte-size limits.
pub(super) fn thumbnail_from_wire(wire: &Value) -> Option<Thumbnail> {
    if !wire.is_object() {
        return None;
    }
    let mime = either(wire, "mimeType", "mime_type").as_str()?;
    let side = |name| number(&wire[name]).and_then(|n| u32::try_from(n).ok());
    let (width, height) = (side("width")?, side("height")?);
    let encoded = either(wire, "encodedImage", "encoded_image").as_str()?;
    // Protobuf JSON bytes: standard base64; the encoded length bounds the
    // decoded one before anything is allocated.
    if encoded.len() > received::THUMBNAIL_TEXT {
        return None;
    }
    let bytes = decode_base64(encoded)?;
    received::thumbnail_drawable(mime, &bytes, width, height).then_some(Thumbnail {
        width,
        height,
        bytes,
    })
}

/// The inline thumbnail of one file, when it may be drawn: a JPEG or WebP
/// still whose header (read under fixed limits) gives the declared sides,
/// at most 320 px and 16,384 bytes (`importer::received`); `None`
/// otherwise, and the box keeps its fixed shape.
fn thumbnail_of(item: &Value) -> Option<Thumbnail> {
    thumbnail_from_wire(either(item, "inlineThumbnail", "inline_thumbnail"))
}

/// Standard or URL-safe base64, padded or not.
fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let url: String = text
        .trim_end_matches('=')
        .chars()
        .map(|c| match c {
            '+' => '-',
            '/' => '_',
            other => other,
        })
        .collect();
    ramflux_protocol::decode_base64url(&url).ok()
}

impl Translator {
    /// Whether thumbnails of `origin`'s messages are shown: this account's
    /// own and a contact's always; anyone else's under the local switch.
    pub(super) fn thumbnails_from(&self, origin: &ParticipantId, own: bool) -> bool {
        own || self.inline_thumbnails
            || self.reported_people.get(origin).is_some_and(|p| p.contact)
            || self.links.get(origin).is_some_and(|l| l.state == ContactLink::Accepted)
    }

    /// The media rows of a read-model row whose message this device names
    /// `message` (the daemon's id is `daemon`), with their objects.
    pub(super) fn row_media(
        &mut self,
        message: &str,
        daemon: &str,
        (own, thumbnails): (bool, bool),
        row: &Value,
    ) -> (Vec<MediaView>, Vec<DomainEvent>) {
        let items = match either(&row["content"], "message", "message") {
            Value::Object(_) => either(&row["content"]["message"], "media", "media"),
            _ => &Value::Null,
        };
        let Some(items) = items.as_array() else { return (Vec::new(), Vec::new()) };
        let mut views = Vec::new();
        let mut events = Vec::new();
        let has_top_voice_note = row["voice_note"].is_object() || row["voiceNote"].is_object();
        for (index, item) in items.iter().enumerate() {
            let index = u64::try_from(index).unwrap_or(u64::MAX);
            let id = object_id(message, index);
            let canonical_id =
                (!daemon.is_empty() && daemon != message).then(|| object_id(daemon, index));
            let name = either(item, "fileName", "file_name").as_str().unwrap_or_default();
            let mime = either(item, "mimeType", "mime_type").as_str().unwrap_or_default();
            let manifest = either(item, "largeManifest", "large_manifest");
            let size = number(&item["size"])
                .or_else(|| number(either(manifest, "plaintextLength", "plaintext_length")));
            let expires = number(either(manifest, "expiresAt", "expires_at")).filter(|at| *at > 0);
            if !matches!(self.media.get(&id), Some(MediaRef::Outgoing(_))) {
                self.media.insert(
                    id.clone(),
                    MediaRef::Listed { message_id: daemon.to_owned(), index, expires_at: expires },
                );
            }
            let name_opt = (!name.is_empty()).then_some(name);
            let mime_lower = (!mime.is_empty()).then(|| mime.to_ascii_lowercase());
            let is_voice_item = item["voice_note"].as_bool() == Some(true)
                || item["voiceNote"].as_bool() == Some(true)
                || (index == 0 && has_top_voice_note);
            // A file downloaded or sent before (another run of the desktop) is
            // verified fail-closed via `voice-media-index.v1.json` (BLAKE3 +
            // byte length + audio container magic) before admission.
            let mut found = None;
            if let Some(existing) = self.media_files.get(&id).cloned()
                && !existing.is_file()
            {
                self.media_files.remove(&id);
            }
            if !self.media_files.contains_key(&id)
                && let Some(kept) = self.probe_cached_media_file(
                    &id,
                    canonical_id.as_ref(),
                    size,
                    name_opt,
                    mime_lower.as_deref(),
                    is_voice_item,
                )
            {
                found = Some(received::is_playable(&kept));
                self.media_files.insert(id.clone(), kept);
            }
            let local = self.media_files.get(&id).map(|p| p.display().to_string());
            let known = self.objects.get(&id);
            let playable = match (&local, found) {
                (None, _) => false,
                (Some(_), Some(ok)) => ok,
                (Some(path), None) => match known {
                    Some(prev) if prev.local_path.as_deref() == Some(path.as_str()) => {
                        prev.playable
                    }
                    _ => self.media_files.get(&id).is_some_and(|p| received::is_playable(p)),
                },
            };
            let safe_open = match &local {
                None => false,
                Some(path) => match known {
                    Some(prev)
                        if prev.local_path.as_deref() == Some(path.as_str())
                            && prev.name.as_deref() == name_opt
                            && prev.mime == mime_lower =>
                    {
                        prev.safe_open
                    }
                    _ => self.media_files.get(&id).is_some_and(|p| {
                        received::is_safe_open(p, name_opt, mime_lower.as_deref())
                    }),
                },
            };
            let held = known.filter(|o| {
                o.transfer.is_under_way()
                    || o.transfer.is_final()
                    || (matches!(o.transfer, TransferState::Failed { .. }) && local.is_none())
            });
            let transfer = match (held, &local) {
                (Some(object), _) => object.transfer.clone(),
                (None, Some(_)) => TransferState::Complete,
                (None, None) if expires.is_some_and(|at| at <= now_seconds()) => {
                    TransferState::Expired
                }
                (None, None) => TransferState::Queued,
            };
            let object = Object {
                id: id.clone(),
                name: name_opt.map(str::to_owned),
                size,
                direction: if own { Direction::Outbound } else { Direction::Inbound },
                transfer,
                saved_to: known.and_then(|o| o.saved_to.clone()),
                preview: None,
                mime: mime_lower,
                local_path: local,
                playable,
                safe_open,
            };
            events.extend(self.put_object(object));
            views.push(MediaView {
                object_id: id,
                name: name.to_owned(),
                mime: mime.to_ascii_lowercase(),
                size: size.unwrap_or(0),
                state: MediaState::Available,
                thumbnail: if thumbnails { thumbnail_of(item) } else { None },
                facts: facts_of(item),
            });
        }
        (views, events)
    }

    /// The private copies of a message's files, when it was deleted: they
    /// are erased at once and the files show as removed. Only copies in the
    /// private media folder are erased, never a file this device sent from
    /// where the user keeps it.
    pub(super) fn purge_message_media(&mut self, message: &str) -> Vec<DomainEvent> {
        let prefix = format!("{message}#");
        if let Some(folder) = &self.media_folder {
            crate::local::media_index::purge_prefix(folder, &prefix);
        }
        self.voice_precache_candidates.retain(|id| !id.as_str().starts_with(&prefix));
        self.voice_precache_attempted.retain(|id| !id.as_str().starts_with(&prefix));
        self.pending_voice_precaches.retain(|j| !j.object.as_str().starts_with(&prefix));
        let ids: Vec<ObjectId> =
            self.objects.keys().filter(|id| id.as_str().starts_with(&prefix)).cloned().collect();
        let mut events = Vec::new();
        for id in ids {
            if let Some(path) = self.media_files.get(&id).cloned()
                && self.media_folder.as_ref().is_some_and(|folder| path.starts_with(folder))
            {
                let _ = std::fs::remove_file(&path);
                self.media_files.remove(&id);
            }
            if let Some(folder) = &self.media_folder {
                crate::local::media_index::remove_entry(folder, id.as_str());
                received::forget(folder, id.as_str());
            }
            if let Some(mut object) = self.objects.get(&id).cloned() {
                object.transfer = TransferState::Removed;
                object.local_path = None;
                object.playable = false;
                object.safe_open = false;
                events.extend(self.put_object(object));
            }
        }
        events
    }

    /// A send is starting (or restarting): its message (receipt "sending")
    /// with its files as media rows, and their objects, preparing.
    pub fn media_sending(&mut self, job: &SendJob, now: Timestamp) -> Vec<DomainEvent> {
        self.sending.insert(job.message.clone(), job.context.clone());
        let mut events = Vec::new();
        if let Some(started) = &job.started_direct
            && !job.context.as_str().is_empty()
            && !self.contexts.contains_key(&job.context)
        {
            let mut participants: std::collections::BTreeSet<String> =
                self.directory.self_principal.iter().cloned().collect();
            participants.insert(started.participant_id.clone());
            self.started.insert(job.context.clone());
            let title = started.title.clone().unwrap_or_else(|| job.context.to_string());
            events.extend(self.put_context(ramflux_desktop_core::Context {
                id: job.context.clone(),
                kind: ramflux_desktop_core::ContextKind::Direct,
                title,
                participants: participants.iter().map(|p| ParticipantId::new(p.as_str())).collect(),
                pinned: false,
                pin_order: None,
                unread: 0,
                muted: false,
                archived: false,
                hidden: false,
                disappearing_secs: None,
                roles: std::collections::BTreeMap::new(),
                epoch: None,
                last_activity: None,
                preview: None,
            }));
        }
        for item in &job.items {
            self.media.insert(item.object.clone(), MediaRef::Outgoing(Box::new(job.clone())));
            let local_path = (!item.source.as_os_str().is_empty()).then(|| {
                self.media_files.insert(item.object.clone(), item.source.clone());
                item.source.display().to_string()
            });
            let playable =
                !item.source.as_os_str().is_empty() && received::is_playable(&item.source);
            let safe_open = !item.source.as_os_str().is_empty()
                && received::is_safe_open(&item.source, Some(&item.name), Some(&item.mime));
            self.upload_marks.remove(&item.object);
            let object = Object {
                id: item.object.clone(),
                name: Some(item.name.clone()),
                size: Some(item.size),
                direction: Direction::Outbound,
                transfer: TransferState::Preparing { fraction: Fraction::ZERO },
                saved_to: None,
                preview: None,
                mime: Some(item.mime.clone()),
                local_path,
                playable,
                safe_open,
            };
            events.extend(self.put_object(object));
        }
        events.extend(self.media_message(job, Receipt::Sending, now));
        events
    }

    fn media_message(
        &mut self,
        job: &SendJob,
        receipt: Receipt,
        now: Timestamp,
    ) -> Option<DomainEvent> {
        let moment = Moment {
            journal: None,
            order: None,
            id: message_moment_id(&job.context, &job.message),
            context_id: job.context.clone(),
            origin: self.own_origin(),
            at: now,
            lifecycle: match receipt {
                Receipt::Failed { .. } => Lifecycle::Failed,
                Receipt::Sending => Lifecycle::InProgress,
                _ => Lifecycle::Done,
            },
            kind: if let (Some(vn), Some(first)) = (&job.voice_note, job.items.first()) {
                let reply_to = vn.reply_to.as_deref().map(|target| {
                    let mid = if job
                        .context
                        .as_str()
                        .starts_with(ramflux_desktop_core::mls_group::CONTEXT_PREFIX)
                    {
                        ramflux_desktop_core::MomentId::new(target)
                    } else {
                        message_moment_id(&job.context, self.local_id(target))
                    };
                    ramflux_desktop_core::ReplyRef { message_id: mid }
                });
                MomentKind::Message(MessagePayload {
                    text: job.caption.clone(),
                    receipt,
                    reply_to,
                    voice_note: Some(Box::new(ramflux_desktop_core::VoiceNoteView {
                        object_id: first.object.clone(),
                        mime_type: vn.mime_type.clone(),
                        size: first.size,
                        duration_ms: vn.duration_ms,
                        duration_text: Some(ramflux_desktop_core::format_voice_duration(
                            vn.duration_ms,
                        )),
                        waveform: ramflux_desktop_core::normalize_waveform_bars(&vn.waveform),
                    })),
                    voice_played: true,
                    ..Default::default()
                })
            } else {
                let media: Vec<MediaView> = job
                    .items
                    .iter()
                    .map(|item| MediaView {
                        object_id: item.object.clone(),
                        name: item.name.clone(),
                        mime: item.mime.clone(),
                        size: item.size,
                        state: MediaState::Available,
                        thumbnail: item.prebaked.as_ref().map(|p| Thumbnail {
                            width: p.thumb_width,
                            height: p.thumb_height,
                            bytes: p.thumb_bytes.clone(),
                        }),
                        facts: item.prebaked.as_ref().map_or_else(MediaFacts::default, |p| {
                            MediaFacts {
                                width: Some(p.width),
                                height: Some(p.height),
                                duration_ms: None,
                                animated: Some(false),
                            }
                        }),
                    })
                    .collect();
                let attachment = single_file_attachment(&media);
                MomentKind::Message(MessagePayload {
                    text: job.caption.clone(),
                    receipt,
                    attachment,
                    media,
                    ..Default::default()
                })
            },
        };
        if !job.caption.is_empty() {
            self.plaintext.insert(&moment.id, job.caption.clone());
        }
        self.report_moment(moment)
    }

    fn set_transfer(&mut self, object: &ObjectId, transfer: TransferState) -> Vec<DomainEvent> {
        let Some(mut known) = self.objects.get(object).cloned() else { return Vec::new() };
        if matches!(
            transfer,
            TransferState::Queued | TransferState::Waiting | TransferState::Failed { .. }
        ) && known
            .local_path
            .as_deref()
            .is_some_and(|path| !std::path::Path::new(path).is_file())
        {
            self.media_files.remove(object);
            if let Some(folder) = &self.media_folder {
                crate::local::media_index::remove_entry(folder, object.as_str());
            }
            known.local_path = None;
            known.playable = false;
            known.safe_open = false;
        }
        known.transfer = transfer;
        self.put_object(known)
    }

    /// Clears any stale `local_path` whose backing file no longer exists on
    /// disk and demotes `TransferState::Complete` back to `Queued` so a new
    /// pull/import can cleanly proceed.
    pub fn clear_missing_local_file(&mut self, object: &ObjectId) -> Vec<DomainEvent> {
        let cached_missing = self.media_files.get(object).is_some_and(|p| !p.is_file());
        if cached_missing {
            self.media_files.remove(object);
            if let Some(folder) = &self.media_folder {
                crate::local::media_index::remove_entry(folder, object.as_str());
            }
        }
        let Some(mut known) = self.objects.get(object).cloned() else { return Vec::new() };
        let path_missing =
            known.local_path.as_deref().is_some_and(|path| !std::path::Path::new(path).is_file());
        let complete_without_file = matches!(known.transfer, TransferState::Complete)
            && (known.local_path.is_none() || path_missing);
        if !path_missing && !complete_without_file {
            return Vec::new();
        }
        if path_missing {
            self.media_files.remove(object);
            if let Some(folder) = &self.media_folder {
                crate::local::media_index::remove_entry(folder, object.as_str());
            }
        }
        known.local_path = None;
        known.playable = false;
        known.safe_open = false;
        if matches!(known.transfer, TransferState::Complete) {
            known.transfer = TransferState::Queued;
        }
        self.put_object(known)
    }

    /// Updates the local staging file path of an outgoing item once the
    /// importer copies or re-encodes it into the private outbox.
    pub fn media_prepared_path(&mut self, object: &ObjectId, path: PathBuf) -> Vec<DomainEvent> {
        if path.as_os_str().is_empty() || !path.is_file() {
            return Vec::new();
        }
        self.media_files.insert(object.clone(), path.clone());
        let Some(mut known) = self.objects.get(object).cloned() else { return Vec::new() };
        known.local_path = Some(path.display().to_string());
        known.playable = received::is_playable(&path);
        known.safe_open =
            received::is_safe_open(&path, known.name.as_deref(), known.mime.as_deref());
        self.put_object(known)
    }

    /// The share of a send's file the daemon accepted while staging.
    pub fn media_staged(&mut self, object: &ObjectId, fraction: Fraction) -> Vec<DomainEvent> {
        self.set_transfer(object, TransferState::Preparing { fraction })
    }

    /// Every file is staged and the message send is on its way: the upload
    /// shows as running, without a share until the daemon reports one.
    pub fn media_uploading(&mut self, job: &SendJob) -> Vec<DomainEvent> {
        let mut events = Vec::new();
        for object in job.objects() {
            let shown = self.upload_marks.get(object).map(|(_, f)| *f).unwrap_or_default();
            let bytes = self.bytes_of(object, shown);
            events.extend(
                self.set_transfer(object, TransferState::Transferring { transferred: bytes }),
            );
        }
        events
    }

    fn bytes_of(&self, object: &ObjectId, fraction: Fraction) -> u64 {
        self.objects.get(object).and_then(|o| o.size).map_or(0, |size| fraction.of_bytes(size))
    }

    /// The share an object shows now (the last upload mark, else its own).
    fn shown_share(&self, object: &ObjectId) -> Fraction {
        self.upload_marks
            .get(object)
            .map(|(_, f)| *f)
            .or_else(|| self.objects.get(object).and_then(Object::fraction))
            .unwrap_or_default()
    }

    /// A transfer snapshot of an upload: its uploaded share (ciphertext
    /// counts), never going back within a generation; paused while the
    /// daemon or the user says so.
    pub fn media_upload_changed(
        &mut self,
        object: &ObjectId,
        body: &Value,
        user_paused: bool,
    ) -> Vec<DomainEvent> {
        let generation = body["generation"].as_u64().unwrap_or(0);
        let total = body["total_bytes"].as_u64().unwrap_or(0);
        let done = body["uploaded_bytes"].as_u64().unwrap_or(0);
        let phase = body["phase"].as_str().unwrap_or_default();
        let reported =
            if phase == "uploaded" { Fraction::WHOLE } else { Fraction::of(done, total) };
        let fraction = match self.upload_marks.get(object) {
            Some((seen, shown)) if *seen == generation => reported.max(*shown),
            _ => reported,
        };
        self.upload_marks.insert(object.clone(), (generation, fraction));
        // Only the user's pause shows as paused: a pause the daemon made
        // (a drain) is resumed by the bridge, and the upload shows as moving.
        match phase {
            "paused" | "uploading" | "uploaded" if user_paused => {
                self.set_transfer(object, TransferState::Paused { fraction })
            }
            "paused" | "uploading" | "uploaded" => {
                let bytes = self.bytes_of(object, fraction);
                self.set_transfer(object, TransferState::Transferring { transferred: bytes })
            }
            // A failure is reported by the message send's own answer.
            _ => Vec::new(),
        }
    }

    /// The user paused a send: its files hold at their share.
    pub fn media_paused(&mut self, job: &SendJob) -> Vec<DomainEvent> {
        let mut events = Vec::new();
        for object in job.objects() {
            let fraction = self.shown_share(object);
            events.extend(self.set_transfer(object, TransferState::Paused { fraction }));
        }
        events
    }

    /// A paused file's share as the daemon's journal reports it.
    pub fn media_paused_at(&mut self, object: &ObjectId, fraction: Fraction) -> Vec<DomainEvent> {
        if !matches!(
            self.objects.get(object).map(|o| &o.transfer),
            Some(TransferState::Paused { .. })
        ) {
            return Vec::new();
        }
        self.upload_marks.insert(object.clone(), (0, fraction));
        self.set_transfer(object, TransferState::Paused { fraction })
    }

    /// The user resumed a send: its files run again from their share.
    pub fn media_resumed(&mut self, job: &SendJob) -> Vec<DomainEvent> {
        let mut events = Vec::new();
        for object in job.objects() {
            let bytes = self.bytes_of(object, self.shown_share(object));
            events.extend(
                self.set_transfer(object, TransferState::Transferring { transferred: bytes }),
            );
        }
        events
    }

    /// Bytes moved for a download.
    pub fn media_progress(&mut self, object: &ObjectId, transferred: u64) -> Vec<DomainEvent> {
        self.set_transfer(object, TransferState::Transferring { transferred })
    }

    /// The daemon answered a send (`conversation.send` or
    /// `conversation.send.changed`): submitted, still pending, or failed with
    /// the refusal code.
    pub fn media_sent(
        &mut self,
        job: &SendJob,
        answer: &Value,
        now: Timestamp,
    ) -> Vec<DomainEvent> {
        let is_mls =
            job.context.as_str().starts_with(ramflux_desktop_core::mls_group::CONTEXT_PREFIX);
        let mut events = Vec::new();
        if let Some(cmi) = answer["client_message_id"].as_str().filter(|id| !id.is_empty())
            && !is_mls
        {
            self.sent_as(&job.message, cmi);
        }
        let wire_daemon_id = answer["message_id"]
            .as_str()
            .or_else(|| answer["post_id"].as_str())
            .filter(|id| !id.is_empty());
        if let Some(daemon) = wire_daemon_id {
            if is_mls {
                self.sent_as(&job.message, daemon);
            } else {
                let (dedup_events, _) = self.reconcile_wire_message_id(
                    &job.context,
                    &job.message,
                    daemon,
                    &job.caption,
                );
                events.extend(dedup_events);
                events.extend(self.persist_outbound_dm_items(job, daemon));
            }
        }
        if answer["delivery_state"].as_str() == Some("pending") {
            return events;
        }
        self.clear_sending(&job.message);
        let mls_submitted = is_mls
            && matches!(
                answer["state"].as_str(),
                Some("sent" | "posted" | "queued" | "delayed_privacy" | "committed")
            );
        if answer["delivery_state"].as_str() == Some("submitted") || mls_submitted {
            let mls_group = job.group.as_deref().or_else(|| {
                job.context.as_str().strip_prefix(ramflux_desktop_core::mls_group::CONTEXT_PREFIX)
            });
            let mls_post = mls_group.zip(
                answer["post_id"]
                    .as_str()
                    .or_else(|| answer["message_id"].as_str())
                    .filter(|id| !id.is_empty()),
            );
            let already_projected = mls_post.is_some_and(|(group_id, post_id)| {
                self.seen_mls_posts.contains(&(group_id.to_owned(), post_id.to_owned()))
            });
            for (index, item) in job.items.iter().enumerate() {
                self.upload_marks.remove(&item.object);
                let source_candidate =
                    self.media_files.get(&item.object).cloned().filter(|p| p.is_file()).or_else(
                        || {
                            (!item.source.as_os_str().is_empty() && item.source.is_file())
                                .then(|| item.source.clone())
                        },
                    );
                if let Some((group_id, post_id)) = mls_post
                    && let Some(src_path) = source_candidate
                {
                    let mls_id = ramflux_desktop_core::mls_group::attachment_object_id(
                        group_id, post_id, index,
                    );
                    let path = self
                        .media_folder
                        .as_ref()
                        .and_then(|folder| {
                            crate::local::media_index::persist_outbound_file(
                                folder,
                                mls_id.as_str(),
                                &src_path,
                                Some(&item.mime),
                            )
                        })
                        .unwrap_or(src_path);
                    self.media_files.insert(mls_id.clone(), path.clone());
                    self.media_files.insert(item.object.clone(), path.clone());
                    self.voice_precache_candidates.remove(&mls_id);
                    self.media.insert(
                        mls_id.clone(),
                        MediaRef::MlsGroup {
                            group_id: group_id.to_owned(),
                            post_id: post_id.to_owned(),
                            index: u64::try_from(index).unwrap_or(u64::MAX),
                            expires_at: None,
                        },
                    );
                    if let Some(mut known) = self.objects.get(&mls_id).cloned() {
                        known.transfer = TransferState::Complete;
                        known.local_path = Some(path.display().to_string());
                        known.playable = received::is_playable(&path);
                        known.safe_open = received::is_safe_open(
                            &path,
                            known.name.as_deref(),
                            known.mime.as_deref(),
                        );
                        events.extend(self.put_object(known));
                    }
                    if !already_projected
                        && let Some(mut staged_known) = self.objects.get(&item.object).cloned()
                    {
                        staged_known.local_path = Some(path.display().to_string());
                        staged_known.playable = received::is_playable(&path);
                        staged_known.safe_open = received::is_safe_open(
                            &path,
                            staged_known.name.as_deref(),
                            staged_known.mime.as_deref(),
                        );
                        events.extend(self.put_object(staged_known));
                    }
                }
                if !already_projected {
                    events.extend(self.set_transfer(&item.object, TransferState::Complete));
                }
            }
            if let Some((group_id, post_id)) = mls_post {
                let staged_objects: Vec<ObjectId> =
                    job.items.iter().map(|i| i.object.clone()).collect();
                if already_projected {
                    events.extend(self.retire_mls_staged_send(
                        &job.context,
                        &job.message,
                        &staged_objects,
                    ));
                    self.local_ids.remove(post_id);
                    return events;
                }
                self.mls_staged_sends.insert(
                    (group_id.to_owned(), post_id.to_owned()),
                    (job.context.clone(), job.message.clone(), staged_objects),
                );
            }
            events.extend(self.media_message(job, Receipt::Sent, now));
            return events;
        }
        let code = answer["error_code"]
            .as_str()
            .filter(|code| !code.is_empty())
            .or_else(|| {
                answer["deliveries"].as_array().and_then(|rows| {
                    rows.iter()
                        .find_map(|row| row["error_code"].as_str().filter(|code| !code.is_empty()))
                })
            })
            .unwrap_or("upload_rejected");
        let reason = self.named_reason(job, &send_reason(code));
        events.extend(self.media_send_failed(job, &reason, now));
        events
    }

    /// `reason` with the contact's name, for the refusal that names it.
    fn named_reason(&self, job: &SendJob, reason: &str) -> String {
        if reason == key::MEDIA_PEER_UPGRADE
            && let Some(name) = self.context_title(&job.context).filter(|n| !n.is_empty())
        {
            return keyed(key::MEDIA_PEER_UPGRADE_NAMED, &[("name", &name)]);
        }
        reason.to_owned()
    }

    /// Maps a `BusError` from an attachment or voice-note send into a
    /// localized failure key, recognizing both attachment refusal codes and
    /// DM conversation refusals (`contact_request_pending`, `conversation_absent`,
    /// `reach_closed`, `recipient_blocked`, timeouts, etc.).
    pub fn media_error_reason(&self, error: &BusError) -> String {
        if matches!(error, BusError::Timeout) {
            return crate::bus::TIMEOUT_KEY.to_owned();
        }
        let by_attachment = media_reason(error);
        if by_attachment != key::MEDIA_SEND_FAILED {
            return by_attachment;
        }
        let mapped = self.failure_message(ramflux_desktop_core::methods::SEND_MESSAGE, error);
        if mapped != error.message() {
            return mapped;
        }
        if let BusError::Daemon { code, reason_code, .. } = error {
            let token = reason_code.as_deref().unwrap_or(code.as_str());
            let by_code = send_reason(token);
            if by_code != key::MEDIA_SEND_FAILED {
                return by_code;
            }
        }
        by_attachment
    }

    /// A send failed with `reason`: the message and its files show it.
    pub fn media_send_failed(
        &mut self,
        job: &SendJob,
        reason: &str,
        now: Timestamp,
    ) -> Vec<DomainEvent> {
        self.sending.remove(&job.message);
        let reason = self.named_reason(job, reason);
        let mut events = Vec::new();
        for object in job.objects() {
            events.extend(
                self.set_transfer(object, TransferState::Failed { reason: reason.clone() }),
            );
        }
        // Not the message's own retry (a text send): each file row has its
        // Retry, which sends the message again.
        events.extend(self.media_message(job, Receipt::Failed { retryable: false }, now));
        if job.voice_note.is_some() {
            events.push(DomainEvent::EffectFailed(ramflux_desktop_core::EffectFailure {
                method: ramflux_desktop_core::methods::ATTACH_OBJECT.to_owned(),
                code: ramflux_desktop_core::FailureCode::Daemon(
                    "voice_note_send_failed".to_owned(),
                ),
                message: reason,
                context_id: Some(job.context.as_str().to_owned()),
            }));
        }
        events
    }

    /// A send was cancelled before its upload began: its files say so, and
    /// a retry starts under `fresh` (the cancelled prepares are spent).
    pub fn media_send_cancelled(
        &mut self,
        job: &SendJob,
        fresh: Option<String>,
        now: Timestamp,
    ) -> Vec<DomainEvent> {
        if let Some(fresh) = fresh {
            let mut next = job.clone();
            next.operation = fresh;
            self.media_reoperated(&next);
        }
        self.media_send_failed(job, key::MEDIA_CANCELLED, now)
    }

    /// A send continues under a new operation (its retry uses it).
    pub fn media_reoperated(&mut self, job: &SendJob) {
        for object in job.objects() {
            self.media.insert(object.clone(), MediaRef::Outgoing(Box::new(job.clone())));
        }
    }

    /// A send deleted for everyone (or proven never delivered, or removed
    /// from this device): its message leaves the conversation and its files
    /// show as removed.
    pub fn media_send_deleted(&mut self, job: &SendJob) -> Vec<DomainEvent> {
        self.sending.remove(&job.message);
        let mut events = Vec::new();
        for object in job.objects() {
            self.upload_marks.remove(object);
            self.media.remove(object);
            self.media_files.remove(object);
            events.extend(self.set_transfer(object, TransferState::Removed));
        }
        let moment_id = message_moment_id(&job.context, &job.message);
        self.plaintext.remove(&moment_id);
        if self.moments.remove(&moment_id).is_some() {
            events.push(DomainEvent::MomentRemoved { moment_id });
        }
        events
    }

    /// The user confirmed Delete for everyone on an unfinished send: its
    /// files show the delete at work.
    pub fn media_deleting(&mut self, job: &SendJob) -> Vec<DomainEvent> {
        self.sending.remove(&job.message);
        let mut events = Vec::new();
        for object in job.objects() {
            self.upload_marks.remove(object);
            events.extend(self.set_transfer(object, TransferState::Deleting));
        }
        events
    }

    /// A delete for everyone did not finish: `undecided` when nothing tells
    /// whether the message reached the chat.
    pub fn media_not_deleted(&mut self, job: &SendJob, undecided: bool) -> Vec<DomainEvent> {
        let mut events = Vec::new();
        for object in job.objects() {
            events.extend(self.set_transfer(object, TransferState::NotDeleted { undecided }));
        }
        events
    }

    /// The engine stopped a send it had issued, and nothing proves it never
    /// reached the chat: its files show as stopped.
    pub fn media_send_stopped(&mut self, job: &SendJob) -> Vec<DomainEvent> {
        self.sending.remove(&job.message);
        let mut events = Vec::new();
        for object in job.objects() {
            self.upload_marks.remove(object);
            events.extend(self.set_transfer(object, TransferState::SendStopped));
        }
        events
    }

    /// A send waits for the connection: its files show as moving, at the
    /// share they had.
    pub fn media_waiting(&mut self, job: &SendJob) -> Vec<DomainEvent> {
        let mut events = Vec::new();
        for object in job.objects() {
            let bytes = self.bytes_of(object, self.shown_share(object));
            events.extend(
                self.set_transfer(object, TransferState::Transferring { transferred: bytes }),
            );
        }
        events
    }

    /// The share a transfer shows now.
    pub fn transfer_fraction(&self, object: &ObjectId) -> Fraction {
        self.shown_share(object)
    }

    /// The user paused a transfer of one file: it holds at `fraction`.
    pub fn media_paused_at_share(
        &mut self,
        object: &ObjectId,
        fraction: Fraction,
    ) -> Vec<DomainEvent> {
        self.set_transfer(object, TransferState::Paused { fraction })
    }

    /// The user resumed the transfer of one file: it moves again from its
    /// share.
    pub fn media_resumed_object(&mut self, object: &ObjectId) -> Vec<DomainEvent> {
        let bytes = self.bytes_of(object, self.shown_share(object));
        self.set_transfer(object, TransferState::Transferring { transferred: bytes })
    }

    /// Files of a send an earlier run of the desktop left, which nothing
    /// decides: shown in Files (no conversation is known for them) as not
    /// deleted for everyone (the user had deleted it) or as stopped.
    pub fn media_restored(
        &mut self,
        files: &[(ObjectId, String, u64)],
        deleting: bool,
    ) -> Vec<DomainEvent> {
        let transfer = if deleting {
            TransferState::NotDeleted { undecided: true }
        } else {
            TransferState::SendStopped
        };
        let mut events = Vec::new();
        for (id, mime, size) in files {
            events.extend(self.put_object(Object {
                id: id.clone(),
                name: None,
                size: Some(*size),
                direction: Direction::Outbound,
                transfer: transfer.clone(),
                saved_to: None,
                preview: None,
                mime: Some(mime.clone()),
                local_path: None,
                playable: false,
                safe_open: false,
            }));
        }
        events
    }

    /// Such files are being settled again.
    pub fn media_restored_deleting(&mut self, objects: &[ObjectId]) -> Vec<DomainEvent> {
        objects.iter().flat_map(|o| self.set_transfer(o, TransferState::Deleting)).collect()
    }

    /// Such files are gone (settled, or removed from this device).
    pub fn media_restored_removed(&mut self, objects: &[ObjectId]) -> Vec<DomainEvent> {
        objects.iter().flat_map(|o| self.set_transfer(o, TransferState::Removed)).collect()
    }

    /// A download waits for its turn (three run at once).
    pub fn media_import_waiting(&mut self, object: &ObjectId) -> Vec<DomainEvent> {
        self.set_transfer(object, TransferState::Waiting)
    }

    /// A download failed with `reason`.
    pub fn media_import_failed(&mut self, object: &ObjectId, reason: &str) -> Vec<DomainEvent> {
        self.set_transfer(object, TransferState::Failed { reason: reason.to_owned() })
    }

    fn resolved_import_refusal_state(&self, object: &ObjectId, error: &BusError) -> TransferState {
        let expires = match self.media.get(object) {
            Some(MediaRef::Listed { expires_at, .. } | MediaRef::MlsGroup { expires_at, .. }) => {
                *expires_at
            }
            _ => None,
        };
        let code = media_code(error);
        match (code.as_deref(), error) {
            (None, BusError::Daemon { code, .. }) if code == "io" => {
                TransferState::Failed { reason: error.message() }
            }
            (None, err) if is_expired_import_error(err) => {
                if expires.is_none_or(|at| at <= now_seconds()) {
                    TransferState::Expired
                } else {
                    TransferState::Failed { reason: key::MEDIA_DOWNLOAD_FAILED.to_owned() }
                }
            }
            (None, err) if is_offline_import_error(err) => {
                TransferState::Failed { reason: key::MEDIA_WAITING.to_owned() }
            }
            (code, _) => download_state(code, expires),
        }
    }

    fn scrub_removed_media(&mut self, object: &ObjectId) {
        self.voice_precache_candidates.remove(object);
        self.voice_precache_attempted.remove(object);
        if let Some(path) = self.media_files.remove(object)
            && self.media_folder.as_ref().is_some_and(|f| path.starts_with(f))
        {
            let _ = std::fs::remove_file(path);
        }
        if let Some(folder) = &self.media_folder {
            crate::local::media_index::remove_entry(folder, object.as_str());
            received::forget(folder, object.as_str());
        }
    }

    /// A download was refused with `error`: removed, not on this device,
    /// expired, or failed with the reason (rule table of the clients).
    pub fn media_import_refused(
        &mut self,
        object: &ObjectId,
        error: &BusError,
    ) -> Vec<DomainEvent> {
        let state = self.resolved_import_refusal_state(object, error);
        if matches!(state, TransferState::Removed) {
            self.scrub_removed_media(object);
        } else if state.is_final() {
            self.voice_precache_candidates.remove(object);
            self.voice_precache_attempted.remove(object);
        }
        self.set_transfer(object, state)
    }

    /// Handles a silent background auto-precache refusal: applies terminal
    /// states (`Expired`, `Removed`, `NotOnThisDevice`) while leaving transient
    /// or offline failures in `Queued` until the user explicitly taps Play or
    /// connectivity returns.
    pub fn media_auto_precache_refused(
        &mut self,
        object: &ObjectId,
        error: &BusError,
    ) -> Vec<DomainEvent> {
        let state = self.resolved_import_refusal_state(object, error);
        if matches!(state, TransferState::Removed) {
            self.scrub_removed_media(object);
            return self.set_transfer(object, state);
        }
        if state.is_final() {
            self.voice_precache_candidates.remove(object);
            self.voice_precache_attempted.remove(object);
            return self.set_transfer(object, state);
        }
        Vec::new()
    }

    /// A download was cancelled: back to not downloaded.
    pub fn media_import_cancelled(&mut self, object: &ObjectId) -> Vec<DomainEvent> {
        self.set_transfer(object, TransferState::Queued)
    }

    /// A download finished into the private copy at `path`; `saved` is
    /// where the user chose to save it too.
    pub fn media_imported(
        &mut self,
        object: &ObjectId,
        path: PathBuf,
        saved: Option<String>,
    ) -> Vec<DomainEvent> {
        self.voice_precache_candidates.remove(object);
        self.voice_precache_attempted.remove(object);
        let Some(mut known) = self.objects.get(object).cloned() else { return Vec::new() };
        if let Some(folder) = self.media_folder.as_ref().filter(|f| path.starts_with(f)) {
            let _ = crate::local::media_index::record_verified_file(
                folder,
                object.as_str(),
                &path,
                known.mime.as_deref(),
            );
        }
        known.transfer = TransferState::Complete;
        known.local_path = Some(path.display().to_string());
        // Only the content (and safe allowlist) decides whether it may be opened elsewhere.
        known.playable = received::is_playable(&path);
        known.safe_open =
            received::is_safe_open(&path, known.name.as_deref(), known.mime.as_deref());
        if saved.is_some() {
            known.saved_to = saved;
        }
        self.media_files.insert(object.clone(), path);
        self.put_object(known)
    }

    /// Registers `Object` entries and `MediaRef::MlsGroup` download handles for
    /// any MLS group attachment posts carried in `events`, and purges local
    /// cached copies when an MLS post is deleted.
    pub fn register_mls_events(&mut self, events: &[DomainEvent]) -> Vec<DomainEvent> {
        use ramflux_desktop_core::mls_group::{GroupEventKind, JoinOutcome, LeaveResult};
        let mut out = Vec::new();
        for event in events {
            match event {
                DomainEvent::MlsGroupsListed { rows, first_page, .. } => {
                    if *first_page {
                        self.mls_groups.clear();
                    }
                    for row in rows {
                        if !row.dissolved {
                            self.mls_groups.insert(row.group_id.clone());
                        }
                    }
                }
                DomainEvent::MlsGroupInfoRead { summary, .. } => {
                    if summary.dissolved {
                        self.mls_groups.remove(&summary.group_id);
                    } else {
                        self.mls_groups.insert(summary.group_id.clone());
                    }
                }
                DomainEvent::MlsCreated { group_id, .. } => {
                    if !group_id.is_empty() {
                        self.mls_groups.insert(group_id.clone());
                    }
                }
                DomainEvent::MlsJoinOutcome {
                    outcome: JoinOutcome::Joined { group_id, .. },
                    ..
                } => {
                    if !group_id.is_empty() {
                        self.mls_groups.insert(group_id.clone());
                    }
                }
                DomainEvent::MlsRefreshed { group_id, .. } => {
                    if !group_id.is_empty() {
                        self.mls_groups.insert(group_id.clone());
                    }
                }
                DomainEvent::MlsLeft { group_id, result: LeaveResult::Committed } => {
                    self.mls_groups.remove(group_id);
                }
                DomainEvent::MlsHistoryPage { group_id, posts, .. } => {
                    if !group_id.is_empty() {
                        self.mls_groups.insert(group_id.clone());
                    }
                    for post in posts {
                        out.extend(self.register_mls_post(group_id, post));
                    }
                }
                DomainEvent::MlsGroupEvent {
                    group_id, kind: GroupEventKind::Post(post), ..
                } => {
                    if !group_id.is_empty() {
                        self.mls_groups.insert(group_id.clone());
                    }
                    out.extend(self.register_mls_post(group_id, post));
                }
                DomainEvent::MlsGroupEvent {
                    group_id,
                    kind: GroupEventKind::PostDeleted { post_id, .. },
                    ..
                } => {
                    let prefix = format!(
                        "{}{group_id}:{post_id}",
                        ramflux_desktop_core::mls_group::CONTEXT_PREFIX
                    );
                    out.extend(self.purge_message_media(&prefix));
                }
                DomainEvent::MlsGroupEvent {
                    group_id,
                    kind: GroupEventKind::Dissolved { .. },
                    ..
                } => {
                    self.mls_groups.remove(group_id);
                    self.seen_mls_posts.retain(|(g, _)| g != group_id);
                    self.mls_staged_sends.retain(|(g, _), _| g != group_id);
                }
                DomainEvent::MlsGroupEvent { group_id, .. } if !group_id.is_empty() => {
                    self.mls_groups.insert(group_id.clone());
                }
                _ => {}
            }
        }
        out
    }

    fn retire_mls_staged_send(
        &mut self,
        context: &ContextId,
        local_message: &str,
        staged_objects: &[ObjectId],
    ) -> Vec<DomainEvent> {
        let mut events = Vec::new();
        for obj_id in staged_objects {
            self.upload_marks.remove(obj_id);
            self.media.remove(obj_id);
            self.media_files.remove(obj_id);
            if self.objects.remove(obj_id).is_some() {
                events.push(DomainEvent::ObjectRemoved { object_id: obj_id.clone() });
            }
        }
        let moment_id = message_moment_id(context, local_message);
        self.plaintext.remove(&moment_id);
        if self.moments.remove(&moment_id).is_some() {
            events.push(DomainEvent::MomentRemoved { moment_id });
        }
        events
    }

    fn register_mls_post(
        &mut self,
        group_id: &str,
        post: &ramflux_desktop_core::mls_group::Post,
    ) -> Vec<DomainEvent> {
        use ramflux_desktop_core::mls_group::{PostBody, PostState};
        let mut events = Vec::new();
        if !group_id.is_empty() && !post.post_id.is_empty() {
            if self.seen_mls_posts.len() >= 4_096
                && let Some(oldest) = self.seen_mls_posts.iter().next().cloned()
            {
                self.seen_mls_posts.remove(&oldest);
            }
            let key = (group_id.to_owned(), post.post_id.clone());
            self.seen_mls_posts.insert(key.clone());
            if let Some((ctx, local_msg, staged_objs)) = self.mls_staged_sends.remove(&key) {
                if let PostBody::Attachment { attachments, .. } = &post.body {
                    for (index, att) in attachments.iter().enumerate() {
                        if let Some(staged_obj) = staged_objs.get(index)
                            && let Some(src_path) =
                                self.media_files.get(staged_obj).cloned().filter(|p| p.is_file())
                        {
                            let mls_id = ramflux_desktop_core::mls_group::attachment_object_id(
                                group_id,
                                &post.post_id,
                                index,
                            );
                            let path = self
                                .media_folder
                                .as_ref()
                                .and_then(|folder| {
                                    crate::local::media_index::persist_outbound_file(
                                        folder,
                                        mls_id.as_str(),
                                        &src_path,
                                        Some(&att.mime),
                                    )
                                })
                                .unwrap_or(src_path);
                            self.media_files.entry(mls_id).or_insert(path);
                        }
                    }
                }
                events.extend(self.retire_mls_staged_send(&ctx, &local_msg, &staged_objs));
                self.local_ids.remove(&post.post_id);
            } else if let Some(local_msg) = self.local_ids.remove(&post.post_id)
                && local_msg != post.post_id
            {
                let ctx = ramflux_desktop_core::mls_group::context_id(group_id);
                events.extend(self.retire_mls_staged_send(&ctx, &local_msg, &[]));
            }
        }
        if post.state == PostState::Deleted {
            let prefix = format!(
                "{}{group_id}:{}",
                ramflux_desktop_core::mls_group::CONTEXT_PREFIX,
                post.post_id
            );
            events.extend(self.purge_message_media(&prefix));
            return events;
        }
        let PostBody::Attachment { attachments, .. } = &post.body else {
            return events;
        };
        let own = post.author.as_ref().is_some_and(|a| a.is_me);
        for (index, att) in attachments.iter().enumerate() {
            let id = ramflux_desktop_core::mls_group::attachment_object_id(
                group_id,
                &post.post_id,
                index,
            );
            let index_u64 = u64::try_from(index).unwrap_or(u64::MAX);
            if !matches!(self.media.get(&id), Some(MediaRef::Outgoing(_))) {
                self.media.insert(
                    id.clone(),
                    MediaRef::MlsGroup {
                        group_id: group_id.to_owned(),
                        post_id: post.post_id.clone(),
                        index: index_u64,
                        expires_at: None,
                    },
                );
            }
            let name_opt = (!att.name.is_empty()).then_some(att.name.as_str());
            let mime_lower = (!att.mime.is_empty()).then(|| att.mime.to_ascii_lowercase());
            let mut found = None;
            if let Some(existing) = self.media_files.get(&id).cloned()
                && !existing.is_file()
            {
                self.media_files.remove(&id);
            }
            if !self.media_files.contains_key(&id)
                && let Some(kept) = self.probe_cached_media_file(
                    &id,
                    None,
                    (att.size > 0).then_some(att.size),
                    name_opt,
                    mime_lower.as_deref(),
                    att.voice_note,
                )
            {
                found = Some(received::is_playable(&kept));
                self.media_files.insert(id.clone(), kept);
            }
            let local = self.media_files.get(&id).map(|p| p.display().to_string());
            let known = self.objects.get(&id);
            let playable = match (&local, found) {
                (None, _) => false,
                (Some(_), Some(ok)) => ok,
                (Some(path), None) => match known {
                    Some(prev) if prev.local_path.as_deref() == Some(path.as_str()) => {
                        prev.playable
                    }
                    _ => self.media_files.get(&id).is_some_and(|p| received::is_playable(p)),
                },
            };
            let safe_open = match &local {
                None => false,
                Some(path) => match known {
                    Some(prev)
                        if prev.local_path.as_deref() == Some(path.as_str())
                            && prev.name.as_deref() == name_opt
                            && prev.mime == mime_lower =>
                    {
                        prev.safe_open
                    }
                    _ => self.media_files.get(&id).is_some_and(|p| {
                        received::is_safe_open(p, name_opt, mime_lower.as_deref())
                    }),
                },
            };
            let held = known.filter(|o| {
                o.transfer.is_under_way()
                    || o.transfer.is_final()
                    || (matches!(o.transfer, TransferState::Failed { .. }) && local.is_none())
            });
            let transfer = match (held, &local) {
                (Some(object), _) => object.transfer.clone(),
                (None, Some(_)) => TransferState::Complete,
                (None, None) if att.state == "expired" => TransferState::Expired,
                (None, None) => TransferState::Queued,
            };
            let should_precache = att.voice_note
                && local.is_none()
                && !transfer.is_final()
                && att.size <= MAX_AUTO_PRECACHE_VOICE_BYTES;
            let precache_id = id.clone();
            let object = Object {
                id,
                name: name_opt.map(str::to_owned),
                size: Some(att.size),
                direction: if own { Direction::Outbound } else { Direction::Inbound },
                transfer,
                saved_to: known.and_then(|o| o.saved_to.clone()),
                preview: None,
                mime: mime_lower,
                local_path: local,
                playable,
                safe_open,
            };
            events.extend(self.put_object(object));
            if should_precache {
                self.schedule_voice_precache(&precache_id, att.size);
            }
        }
        events
    }

    /// A downloaded file was copied to `path`, where the user chose.
    pub fn media_saved(&mut self, object: &ObjectId, path: &str) -> Vec<DomainEvent> {
        let Some(mut known) = self.objects.get(object).cloned() else { return Vec::new() };
        known.saved_to = Some(path.to_owned());
        self.put_object(known)
    }

    /// Where this account's downloaded files are kept. Links handed to
    /// another app by an earlier run are cleared, and indexed cache files
    /// are BLAKE3-verified fail-closed on startup.
    pub fn set_media_folder(&mut self, folder: Option<std::path::PathBuf>) {
        if let Some(folder) = &folder {
            received::clear(folder);
            crate::local::media_index::verify_and_prune_folder(folder);
        }
        self.media_folder = folder;
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn probe_cached_media_file(
        &self,
        id: &ObjectId,
        canonical_alt: Option<&ObjectId>,
        declared_size: Option<u64>,
        declared_name: Option<&str>,
        declared_mime: Option<&str>,
        is_voice_note: bool,
    ) -> Option<PathBuf> {
        let folder = self.media_folder.as_ref()?;
        crate::local::media_index::probe_verified_cached_file(
            folder,
            id.as_str(),
            declared_size,
            declared_name,
            declared_mime,
            is_voice_note,
        )
        .or_else(|| {
            let alt = canonical_alt?;
            crate::local::media_index::probe_verified_cached_file(
                folder,
                alt.as_str(),
                declared_size,
                declared_name,
                declared_mime,
                is_voice_note,
            )
        })
    }

    fn persist_outbound_dm_items(&mut self, job: &SendJob, daemon: &str) -> Vec<DomainEvent> {
        let mut events = Vec::new();
        if daemon.is_empty() {
            return events;
        }
        for (index, item) in job.items.iter().enumerate() {
            let index_u64 = u64::try_from(index).unwrap_or(u64::MAX);
            let canonical_id = object_id(daemon, index_u64);
            let source_candidate =
                self.media_files.get(&item.object).cloned().filter(|p| p.is_file()).or_else(|| {
                    (!item.source.as_os_str().is_empty() && item.source.is_file())
                        .then(|| item.source.clone())
                });
            let Some(src_path) = source_candidate else { continue };
            let persisted = self
                .media_folder
                .as_ref()
                .and_then(|folder| {
                    crate::local::media_index::persist_outbound_file(
                        folder,
                        canonical_id.as_str(),
                        &src_path,
                        Some(&item.mime),
                    )
                })
                .unwrap_or(src_path);
            self.media_files.insert(canonical_id.clone(), persisted.clone());
            self.media_files.insert(item.object.clone(), persisted.clone());
            self.voice_precache_candidates.remove(&canonical_id);
            self.voice_precache_candidates.remove(&item.object);
            for target_oid in [&item.object, &canonical_id] {
                if let Some(mut known) = self.objects.get(target_oid).cloned() {
                    known.local_path = Some(persisted.display().to_string());
                    known.playable = received::is_playable(&persisted);
                    known.safe_open = received::is_safe_open(
                        &persisted,
                        known.name.as_deref(),
                        known.mime.as_deref(),
                    );
                    events.extend(self.put_object(known));
                }
            }
        }
        events
    }

    pub(super) fn voice_precache_allowed(
        &self,
        context: &ContextId,
        origin: &ParticipantId,
        own: bool,
    ) -> bool {
        if own
            || ramflux_desktop_core::is_notepad_id(context)
            || ramflux_desktop_core::mls_group::group_of(context).is_some()
            || self.inline_thumbnails
            || self.contexts.get(context).is_some_and(|c| {
                matches!(
                    c.kind,
                    ramflux_desktop_core::ContextKind::Notepad
                        | ramflux_desktop_core::ContextKind::MlsGroup
                        | ramflux_desktop_core::ContextKind::Group
                )
            })
        {
            return true;
        }
        let is_blocked_or_pending_stranger = |pid: &ParticipantId| {
            self.links.get(pid).is_some_and(|l| {
                matches!(
                    l.state,
                    ContactLink::Blocked
                        | ContactLink::Incoming
                        | ContactLink::Rejected
                        | ContactLink::Removed
                )
            })
        };
        if is_blocked_or_pending_stranger(origin) {
            return false;
        }
        let trusted_peer = |pid: &ParticipantId| {
            self.reported_people.get(pid).is_some_and(|p| {
                p.contact
                    || p.kind == ramflux_desktop_core::ParticipantKind::Agent
                    || matches!(
                        p.kind_claim,
                        ramflux_desktop_core::KindClaim::Verified(
                            ramflux_desktop_core::PeerKind::HeadlessAi
                                | ramflux_desktop_core::PeerKind::Bot
                        ) | ramflux_desktop_core::KindClaim::Asserted(
                            ramflux_desktop_core::PeerKind::HeadlessAi
                                | ramflux_desktop_core::PeerKind::Bot
                        )
                    )
            }) || self.links.get(pid).is_some_and(|l| l.state == ContactLink::Accepted)
                || self.directory.identities.get(pid.as_str()).is_some_and(|id| id.is_self)
        };
        if trusted_peer(origin) {
            return true;
        }
        let self_origin = self.own_origin();
        self.contexts.get(context).is_some_and(|c| {
            let mut has_non_self = false;
            for p in &c.participants {
                if p == &self_origin {
                    continue;
                }
                has_non_self = true;
                if is_blocked_or_pending_stranger(p) {
                    return false;
                }
                if trusted_peer(p) {
                    return true;
                }
            }
            // Active direct conversation already listed in `conversation.directory`
            // with no blocked/pending-incoming stranger flag.
            has_non_self && self.directory.conversations.contains_key(context)
        })
    }

    pub(super) fn schedule_voice_precache(&mut self, object_id: &ObjectId, size: u64) {
        if size > MAX_AUTO_PRECACHE_VOICE_BYTES {
            return;
        }
        if self.media_files.get(object_id).is_some_and(|p| p.is_file()) {
            self.voice_precache_candidates.remove(object_id);
            return;
        }
        if self.objects.get(object_id).is_some_and(|o| {
            o.transfer.is_final()
                || (matches!(o.transfer, TransferState::Complete) && o.local_path.is_some())
        }) {
            self.voice_precache_candidates.remove(object_id);
            return;
        }
        let Some(import_job) = self.build_auto_precache_job(object_id) else { return };
        self.voice_precache_candidates.insert(object_id.clone());
        if self.voice_precache_attempted.insert(object_id.clone()) {
            self.pending_voice_precaches.push(import_job);
        }
    }

    fn build_auto_precache_job(
        &self,
        object_id: &ObjectId,
    ) -> Option<crate::plan::media::ImportJob> {
        let now_s = now_seconds();
        match self.media.get(object_id)? {
            MediaRef::Listed { message_id, index, expires_at } => {
                if message_id.is_empty() || expires_at.is_some_and(|at| at <= now_s) {
                    return None;
                }
                Some(crate::plan::media::ImportJob {
                    object: object_id.clone(),
                    target: crate::plan::media::ImportTarget::Direct {
                        message_id: message_id.clone(),
                    },
                    index: *index,
                    expires_at: *expires_at,
                    save_to: None,
                })
            }
            MediaRef::MlsGroup { group_id, post_id, index, expires_at } => {
                if group_id.is_empty()
                    || post_id.is_empty()
                    || expires_at.is_some_and(|at| at <= now_s)
                {
                    return None;
                }
                Some(crate::plan::media::ImportJob {
                    object: object_id.clone(),
                    target: crate::plan::media::ImportTarget::MlsGroup {
                        group_id: group_id.clone(),
                        post_id: post_id.clone(),
                    },
                    index: *index,
                    expires_at: *expires_at,
                    save_to: None,
                })
            }
            MediaRef::Outgoing(_) => None,
        }
    }

    /// Drains newly queued background voice-note precache jobs.
    pub(crate) fn take_voice_precaches(&mut self) -> Vec<crate::plan::media::ImportJob> {
        std::mem::take(&mut self.pending_voice_precaches)
    }

    /// Clears per-session offline auto-precache attempt latches when node
    /// connectivity transitions back to live and re-arms uncached candidates.
    pub(crate) fn rearm_voice_precaches(&mut self) -> Vec<crate::plan::media::ImportJob> {
        self.voice_precache_attempted.clear();
        let candidates: Vec<ObjectId> = self.voice_precache_candidates.iter().cloned().collect();
        for oid in candidates {
            let size = self.objects.get(&oid).and_then(|o| o.size).unwrap_or(0);
            self.schedule_voice_precache(&oid, size);
        }
        self.take_voice_precaches()
    }

    /// Emits the object when it differs from what was reported.
    /// Knows a received file that is not downloaded (a test seam).
    #[cfg(test)]
    pub(crate) fn know_inbound_for_tests(&mut self, id: &ObjectId) {
        self.put_object(Object {
            id: id.clone(),
            name: None,
            size: Some(5),
            direction: Direction::Inbound,
            transfer: TransferState::Queued,
            saved_to: None,
            preview: None,
            mime: Some("application/octet-stream".to_owned()),
            local_path: None,
            playable: false,
            safe_open: false,
        });
    }

    pub(super) fn put_object(&mut self, object: Object) -> Vec<DomainEvent> {
        if self.objects.get(&object.id) == Some(&object) {
            return Vec::new();
        }
        self.objects.insert(object.id.clone(), object.clone());
        vec![DomainEvent::ObjectUpserted(object)]
    }

    /// The context of an attachment this device is sending.
    pub fn media_context(&self, object: &ObjectId) -> Option<ContextId> {
        match self.media.get(object) {
            Some(MediaRef::Outgoing(job)) => Some(job.context.clone()),
            _ => None,
        }
    }

    /// The conversation or MLS group context an attachment belongs to, when known.
    pub fn object_context_id(&self, object: &ObjectId) -> Option<String> {
        match self.media.get(object) {
            Some(MediaRef::Outgoing(job)) => Some(job.context.as_str().to_owned()),
            Some(MediaRef::MlsGroup { group_id, .. }) => {
                Some(ramflux_desktop_core::mls_group::context_id(group_id).as_str().to_owned())
            }
            Some(MediaRef::Listed { message_id, .. }) => self
                .moments
                .get(&ramflux_desktop_core::MomentId::new(message_id))
                .map(|r| r.context_id.as_str().to_owned()),
            None => None,
        }
    }

    /// The transfer state of an object, as last reported.
    pub fn transfer_of(&self, object: &ObjectId) -> Option<&TransferState> {
        self.objects.get(object).map(|o| &o.transfer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::media::SendItem;
    use ramflux_desktop_core::{AccountId, MediaKind};

    fn translator() -> Translator {
        Translator::new(crate::translate::Scope::Account(AccountId::new("acct")), "/tmp/x.sock")
    }

    fn job(items: usize) -> SendJob {
        SendJob {
            message: "desk-msg-1".to_owned(),
            context: ContextId::new("c-ana"),
            group: None,
            items: (0..items)
                .map(|i| SendItem {
                    object: object_id("desk-msg-1", i as u64),
                    source: PathBuf::from(format!("/nowhere/{i}.jpg")),
                    name: format!("{i}.jpg"),
                    mime: "image/jpeg".to_owned(),
                    size: 1_000,
                    kind: MediaKind::Image,
                    prebaked: None,
                })
                .collect(),
            caption: "three".to_owned(),
            mentions: Vec::new(),
            as_media: true,
            operation: "desk-media-1".to_owned(),
            voice_note: None,
            started_direct: None,
        }
    }

    fn state(t: &Translator, object: &ObjectId) -> TransferState {
        t.transfer_of(object).cloned().expect("object")
    }

    fn snapshot(generation: u64, phase: &str, done: u64, total: u64) -> Value {
        serde_json::json!({
            "direction": "upload", "phase": phase, "generation": generation,
            "uploaded_bytes": done, "total_bytes": total,
        })
    }

    #[test]
    fn an_album_is_one_message_whose_files_prepare_then_upload() {
        let mut t = translator();
        let job = job(3);
        let events = t.media_sending(&job, Timestamp(1));
        let added = events.iter().find_map(|e| match e {
            DomainEvent::MomentAdded(m) => Some(m.clone()),
            _ => None,
        });
        let MomentKind::Message(payload) = added.expect("message").kind else { panic!("kind") };
        assert_eq!((payload.media.len(), payload.text.as_str()), (3, "three"));
        let first = &job.items[0].object;
        assert_eq!(state(&t, first), TransferState::Preparing { fraction: Fraction::ZERO });
        t.media_staged(first, Fraction::of(1, 2));
        assert_eq!(state(&t, first), TransferState::Preparing { fraction: Fraction::of(1, 2) });
        t.media_uploading(&job);
        assert_eq!(state(&t, first), TransferState::Transferring { transferred: 0 });
    }

    #[test]
    fn upload_shares_never_go_back_within_a_generation_and_pause_holds_them() {
        let mut t = translator();
        let job = job(1);
        let object = &job.items[0].object;
        t.media_sending(&job, Timestamp(1));
        t.media_uploading(&job);
        t.media_upload_changed(object, &snapshot(1, "uploading", 600, 1_000), false);
        assert_eq!(state(&t, object), TransferState::Transferring { transferred: 600 });
        // A lower count in the same generation does not move it back.
        t.media_upload_changed(object, &snapshot(1, "uploading", 500, 1_000), false);
        assert_eq!(state(&t, object), TransferState::Transferring { transferred: 600 });
        // A pause the daemon made (not the user's) keeps showing the upload.
        t.media_upload_changed(object, &snapshot(1, "paused", 600, 1_000), false);
        assert_eq!(state(&t, object), TransferState::Transferring { transferred: 600 });
        t.media_upload_changed(object, &snapshot(1, "paused", 600, 1_000), true);
        assert_eq!(state(&t, object), TransferState::Paused { fraction: Fraction::of(6, 10) });
        t.media_resumed(&job);
        assert_eq!(state(&t, object), TransferState::Transferring { transferred: 600 });
        // A new generation starts from its own value.
        t.media_upload_changed(object, &snapshot(2, "uploading", 100, 1_000), false);
        assert_eq!(state(&t, object), TransferState::Transferring { transferred: 100 });
        t.media_paused(&job);
        assert_eq!(state(&t, object), TransferState::Paused { fraction: Fraction::of(1, 10) });
        // A snapshot still uploading while the user paused stays paused.
        t.media_upload_changed(object, &snapshot(2, "uploading", 200, 1_000), true);
        assert_eq!(state(&t, object), TransferState::Paused { fraction: Fraction::of(2, 10) });
        let events = t.media_sent(
            &job,
            &serde_json::json!({ "message_id": "m-1", "delivery_state": "submitted" }),
            Timestamp(2),
        );
        assert!(!events.is_empty());
        assert_eq!(state(&t, object), TransferState::Complete);
    }

    #[test]
    fn refusals_follow_the_rule_table() {
        let reason = |code: &str| send_reason(code);
        assert_eq!(reason("peer_upgrade_required"), key::MEDIA_PEER_UPGRADE);
        assert!(reason("recipient_limit").starts_with(key::MEDIA_RECIPIENT_LIMIT));
        assert!(reason("recipient_limit").contains("\"max_devices\":\"64\""));
        assert_eq!(reason("manifest_too_large"), key::MEDIA_MANIFEST_TOO_LARGE);
        assert_eq!(reason("quota_exceeded"), key::MEDIA_QUOTA);
        assert_eq!(reason("disk_full"), key::MEDIA_DISK_FULL);
        assert_eq!(reason("file_too_large"), key::MEDIA_FILE_TOO_LARGE);
        assert_eq!(reason("large_attachments"), key::MEDIA_NOT_ENABLED);
        assert_eq!(reason("seal_failed"), key::MEDIA_SEND_FAILED);
        assert_eq!(download_state(Some("attachment_deleted"), None), TransferState::Removed);
        assert_eq!(download_state(Some("retirement_pending"), None), TransferState::Removed);
        assert_eq!(download_state(Some("not_grantee"), None), TransferState::NotOnThisDevice);
        assert_eq!(download_state(Some("expired"), Some(1)), TransferState::Expired);
        // The import lease ran out while the attachment is still available.
        let later = now_seconds() + 3_600;
        assert_eq!(
            download_state(Some("expired"), Some(later)),
            TransferState::Failed { reason: key::MEDIA_DOWNLOAD_FAILED.to_owned() }
        );
        assert_eq!(
            download_state(Some("integrity_failed"), None),
            TransferState::Failed { reason: key::MEDIA_INTEGRITY.to_owned() }
        );
        assert_eq!(download_state(Some("cancelled"), None), TransferState::Queued);
        let unknown = BusError::daemon("weird", "weird");
        assert_eq!(media_code(&unknown), None);
        // An unknown code never shows the daemon's own words.
        let raw = BusError::daemon("Unavailable", "transport: shutdown draining");
        assert_eq!(media_reason(&raw), key::MEDIA_SEND_FAILED);
        let locked = BusError::daemon("app_locked", "the app lock holds the account closed");
        assert_eq!(media_reason(&locked), key::MEDIA_SEND_FAILED);
        // A picture or video that could not be cleaned says so.
        let unclean = BusError::daemon("not_cleaned", crate::importer::NOT_CLEANED_REASON);
        assert_eq!(media_reason(&unclean), crate::importer::NOT_CLEANED_REASON);
        // A missing authority is mostly transient: it reads as waiting.
        assert_eq!(reason("authority_unavailable"), key::MEDIA_WAITING);
        assert_eq!(
            media_reason(&BusError::daemon("ValidationFailed", "authority_unavailable: none")),
            key::MEDIA_WAITING
        );
        let typed = BusError::daemon("InvalidArgument", "quota_exceeded: the relay is full");
        assert_eq!(media_code(&typed).as_deref(), Some("quota_exceeded"));
    }

    #[test]
    fn a_send_cancelled_while_uploading_leaves_the_conversation() {
        let mut t = translator();
        let job = job(2);
        t.media_sending(&job, Timestamp(1));
        let events = t.media_send_deleted(&job);
        assert!(events.iter().any(|e| matches!(e, DomainEvent::MomentRemoved { .. })));
        assert_eq!(state(&t, &job.items[1].object), TransferState::Removed);
        let mut t = translator();
        t.media_sending(&job, Timestamp(1));
        t.media_send_cancelled(&job, Some("desk-media-2".to_owned()), Timestamp(2));
        match t.media.get(&job.items[0].object) {
            Some(MediaRef::Outgoing(next)) => assert_eq!(next.operation, "desk-media-2"),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            state(&t, &job.items[0].object),
            TransferState::Failed { reason: key::MEDIA_CANCELLED.to_owned() }
        );
    }

    /// A real 32 x 18 JPEG, standard base64.
    fn small_jpeg() -> (Vec<u8>, String) {
        use image::ImageEncoder as _;
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 40)
            .write_image(&[120; 32 * 18 * 3], 32, 18, image::ExtendedColorType::Rgb8)
            .expect("encode");
        let url = ramflux_protocol::encode_base64url(&jpeg);
        let standard: String = url
            .chars()
            .map(|c| match c {
                '-' => '+',
                '_' => '/',
                other => other,
            })
            .collect();
        (jpeg, standard)
    }

    #[test]
    fn a_delete_for_everyone_shows_deleting_then_not_deleted() {
        let mut t = translator();
        let job = job(2);
        t.media_sending(&job, Timestamp(1));
        t.media_uploading(&job);
        t.media_deleting(&job);
        assert_eq!(state(&t, &job.items[1].object), TransferState::Deleting);
        t.media_not_deleted(&job, true);
        assert_eq!(state(&t, &job.items[0].object), TransferState::NotDeleted { undecided: true });
        t.media_not_deleted(&job, false);
        assert_eq!(state(&t, &job.items[0].object), TransferState::NotDeleted { undecided: false });
    }

    #[test]
    fn declared_facts_and_checked_thumbnails_are_read_from_a_row() {
        assert_eq!(
            decode_base64("/9j/4AECAw==").as_deref(),
            Some([0xff_u8, 0xd8, 0xff, 0xe0, 1, 2, 3].as_slice())
        );
        let (jpeg, encoded) = small_jpeg();
        let item = serde_json::json!({
            "width": 1280, "height": 720, "durationMs": "30000", "animated": false,
            "inlineThumbnail": { "mimeType": "image/jpeg", "width": 32, "height": 18,
                "encodedImage": encoded },
        });
        let facts = facts_of(&item);
        assert_eq!(
            facts,
            MediaFacts {
                width: Some(1_280),
                height: Some(720),
                duration_ms: Some(30_000),
                animated: Some(false)
            }
        );
        assert_eq!(thumbnail_of(&item).map(|t| t.bytes), Some(jpeg.to_vec()));
        let mut big = item.clone();
        big["inlineThumbnail"]["width"] = serde_json::json!(321);
        assert!(thumbnail_of(&big).is_none(), "a side over 320 px is refused");
        let mut other = item.clone();
        other["inlineThumbnail"]["width"] = serde_json::json!(30);
        assert!(thumbnail_of(&other).is_none(), "a header that is not the declared size");
        let mut png = item.clone();
        png["inlineThumbnail"]["mimeType"] = serde_json::json!("image/png");
        assert!(thumbnail_of(&png).is_none(), "PNG is refused");
        let mut gif = item.clone();
        gif["inlineThumbnail"]["mimeType"] = serde_json::json!("image/gif");
        assert!(thumbnail_of(&gif).is_none(), "an unknown codec is refused");
        let mut fake = item;
        fake["inlineThumbnail"]["encodedImage"] = serde_json::json!("aGVsbG8=");
        assert!(thumbnail_of(&fake).is_none(), "bytes that are not the codec are refused");
        let half = serde_json::json!({ "width": 10 });
        assert_eq!(facts_of(&half).width, None, "a lone side is no size");
    }

    #[test]
    fn only_content_that_checks_out_as_a_video_is_marked_playable() {
        let dir = std::env::temp_dir()
            .join(format!("rf-objects-playable-{}", std::process::id()))
            .join("acct");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let mut t = translator();
        t.set_media_folder(Some(dir.clone()));
        let sample = crate::importer::sample_video();
        let sample_size = sample.len().to_string();
        let row = serde_json::json!({ "content": { "message": { "media": [
            { "fileName": "clip.mp4", "mimeType": "video/mp4", "size": sample_size },
            { "fileName": "clip2.mp4", "mimeType": "video/mp4", "size": "10" },
        ] } } });
        t.row_media("m-1", "d-1", (false, false), &row);
        let (video, fake) = (object_id("m-1", 0), object_id("m-1", 1));
        let video_path = dir.join(crate::bridge::file_safe(video.as_str()));
        let fake_path = dir.join(crate::bridge::file_safe(fake.as_str()));
        std::fs::write(&video_path, crate::importer::sample_video()).expect("write");
        std::fs::write(&fake_path, b"<!doctype html><script>x()</script>").expect("write");
        t.media_imported(&video, video_path.clone(), None);
        t.media_imported(&fake, fake_path, None);
        assert!(t.objects.get(&video).is_some_and(Object::openable));
        assert!(
            t.objects.get(&fake).is_some_and(|o| !o.playable && !o.openable()),
            "declared a video, but its content is not one"
        );
        // A hand-over link goes with the message's private copies.
        let link = received::hand_over(&video_path, video.as_str()).expect("link");
        assert!(link.exists());
        t.purge_message_media("m-1");
        assert!(!link.exists() && !video_path.exists());
        assert!(t.objects.get(&video).is_some_and(|o| !o.playable));
        // A new run of the media folder clears earlier links.
        std::fs::write(&video_path, crate::importer::sample_video()).expect("write");
        let link = received::hand_over(&video_path, video.as_str()).expect("link");
        t.set_media_folder(Some(dir.clone()));
        assert!(!link.exists());
        // A copy found from an earlier run is checked when it is found.
        let mut later = translator();
        later.set_media_folder(Some(dir.clone()));
        later.row_media("m-1", "d-1", (false, false), &row);
        assert!(later.objects.get(&video).is_some_and(|o| o.playable));
        assert!(later.objects.get(&fake).is_some_and(|o| !o.playable));

        // Outbound playable video (sent from this device) is also marked playable
        // and openable once complete, while an outbound non-video stays closed.
        let out_video_path = dir.join("sent_clip.mp4");
        let out_fake_path = dir.join("sent_fake.mp4");
        std::fs::write(&out_video_path, crate::importer::sample_video()).expect("write");
        std::fs::write(&out_fake_path, b"not a video").expect("write");
        let out_job = SendJob {
            message: "desk-out-1".to_owned(),
            context: ContextId::new("c-ana"),
            group: None,
            items: vec![
                SendItem {
                    object: object_id("desk-out-1", 0),
                    source: out_video_path,
                    name: "sent_clip.mp4".to_owned(),
                    mime: "video/mp4".to_owned(),
                    size: 1_000,
                    kind: MediaKind::Video,
                    prebaked: None,
                },
                SendItem {
                    object: object_id("desk-out-1", 1),
                    source: out_fake_path,
                    name: "sent_fake.mp4".to_owned(),
                    mime: "video/mp4".to_owned(),
                    size: 11,
                    kind: MediaKind::Video,
                    prebaked: None,
                },
            ],
            caption: String::new(),
            mentions: Vec::new(),
            as_media: true,
            operation: "desk-media-out-1".to_owned(),
            voice_note: None,
            started_direct: None,
        };
        t.media_sending(&out_job, Timestamp(1));
        assert!(
            t.objects.get(&out_job.items[0].object).is_some_and(|o| o.playable && !o.openable()),
            "outbound video is playable while preparing, opens once complete"
        );
        t.media_sent(
            &out_job,
            &serde_json::json!({ "message_id": "d-out-1", "delivery_state": "submitted" }),
            Timestamp(2),
        );
        assert!(
            t.objects.get(&out_job.items[0].object).is_some_and(Object::openable),
            "outbound complete playable video is openable"
        );
        assert!(
            t.objects.get(&out_job.items[1].object).is_some_and(|o| !o.playable && !o.openable()),
            "outbound corrupt bytes stay unopenable"
        );
        // Subsequent read-model refresh keeps outbound playable video openable.
        t.row_media("desk-out-1", "d-out-1", (true, true), &row);
        assert!(
            t.objects.get(&out_job.items[0].object).is_some_and(Object::openable),
            "outbound video stays openable after row_media refresh"
        );

        let _ = std::fs::remove_dir_all(dir.parent().expect("parent"));
    }

    #[test]
    fn mls_group_attachment_registers_media_ref_and_opens_after_import() {
        let dir = std::env::temp_dir()
            .join(format!("rf-objects-mls-video-{}", std::process::id()))
            .join("acct");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let mut t = translator();
        t.set_media_folder(Some(dir.clone()));

        let post = crate::translate::mls_group::post(&serde_json::json!({
            "log_seq": 4,
            "post_id": "p-vid-9",
            "kind": "attachment",
            "state": "visible",
            "body": "demo",
            "author": { "anchor": "anc-bob", "display": "Bob", "ai_flag": false, "is_me": false },
            "attachments": [{
                "attachment_id": "att-9",
                "name": "demo.mp4",
                "mime": "video/mp4",
                "size": 512,
                "state": "available"
            }]
        }))
        .expect("mls post");
        let history = DomainEvent::MlsHistoryPage {
            group_id: "g-1".to_owned(),
            direction: ramflux_desktop_core::mls_group::HistoryDirection::Newest,
            posts: vec![post],
            floor_log_seq: None,
            last_log_seq: 4,
            more: false,
        };
        let obj_events = t.register_mls_events(&[history]);
        assert_eq!(obj_events.len(), 1);
        let obj_id = ramflux_desktop_core::mls_group::attachment_object_id("g-1", "p-vid-9", 0);
        assert!(matches!(
            t.media.get(&obj_id),
            Some(MediaRef::MlsGroup { group_id, post_id, index: 0, .. })
                if group_id == "g-1" && post_id == "p-vid-9"
        ));
        assert!(t.objects.get(&obj_id).is_some_and(|o| {
            o.direction == Direction::Inbound
                && matches!(o.transfer, TransferState::Queued)
                && !o.openable()
        }));

        // After download completes into extensionless cache file, object becomes openable.
        let cached = dir.join(crate::bridge::file_safe(obj_id.as_str()));
        std::fs::write(&cached, crate::importer::sample_video()).expect("write");
        t.media_imported(&obj_id, cached, None);
        assert!(
            t.objects.get(&obj_id).is_some_and(Object::openable),
            "downloaded MLS group video must be openable"
        );
        let _ = std::fs::remove_dir_all(dir.parent().expect("parent"));
    }

    #[test]
    fn safe_non_video_attachments_become_openable_while_dangerous_files_stay_closed() {
        let dir = std::env::temp_dir()
            .join(format!("rf-objects-safe-open-{}", std::process::id()))
            .join("acct");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let mut t = translator();
        t.set_media_folder(Some(dir.clone()));

        let row = serde_json::json!({ "content": { "message": { "media": [
            { "fileName": "report.pdf", "mimeType": "application/pdf", "size": "12" },
            { "fileName": "evil.sh", "mimeType": "text/plain", "size": "12" },
        ] } } });
        t.row_media("m-doc", "d-doc", (false, false), &row);
        let pdf_id = object_id("m-doc", 0);
        let sh_id = object_id("m-doc", 1);
        let pdf_path = dir.join(crate::bridge::file_safe(pdf_id.as_str()));
        let sh_path = dir.join(crate::bridge::file_safe(sh_id.as_str()));
        std::fs::write(&pdf_path, b"%PDF-1.7\nhello").expect("write");
        std::fs::write(&sh_path, b"#!/bin/sh\necho hi").expect("write");
        t.media_imported(&pdf_id, pdf_path, None);
        t.media_imported(&sh_id, sh_path, None);

        let pdf = t.objects.get(&pdf_id).expect("pdf");
        assert!(!pdf.playable, "PDF must not be marked as video");
        assert!(pdf.safe_open && pdf.openable(), "verified PDF must be openable");

        let sh = t.objects.get(&sh_id).expect("sh");
        assert!(!sh.playable && !sh.safe_open && !sh.openable(), "shell script must stay closed");

        let _ = std::fs::remove_dir_all(dir.parent().expect("parent"));
    }

    #[test]
    fn media_sent_handles_send_02_pending_submitted_and_failed_shapes() {
        let mut t = translator();
        let job = job(1);
        let object = &job.items[0].object;
        t.media_sending(&job, Timestamp(1));
        t.media_uploading(&job);

        // Exact SEND-02 immediate `conversation.send` response: stays in-flight.
        let pending = serde_json::json!({
            "client_message_id": "VT3bvEhz",
            "conversation_id": "dm:OXhDd7a",
            "deliveries": [],
            "delivery_state": "pending",
            "message_id": null,
            "reason": "submitting",
        });
        assert!(t.media_sent(&job, &pending, Timestamp(2)).is_empty());
        assert!(matches!(state(&t, object), TransferState::Transferring { .. }));
        assert!(t.sending.contains_key(&job.message));

        // Intermediate parked state: still in-flight, never fails.
        let parked = serde_json::json!({
            "operation_id": "desk-media-1:send",
            "client_message_id": "VT3bvEhz",
            "conversation_id": "dm:OXhDd7a",
            "delivery_state": "pending",
            "message_id": null,
            "reason": "awaiting_device_add",
        });
        assert!(t.media_sent(&job, &parked, Timestamp(3)).is_empty());
        assert!(matches!(state(&t, object), TransferState::Transferring { .. }));

        // Terminal `conversation.send.changed` submitted frame.
        let submitted = serde_json::json!({
            "operation_id": "desk-media-1:send",
            "client_message_id": "VT3bvEhz",
            "conversation_id": "dm:OXhDd7a",
            "delivery_state": "submitted",
            "message_id": "n7TX9YtG",
            "deliveries": [
                { "target": "device-_", "state": "submitted", "message_id": "n7TX9YtG" },
                { "target": "tvNmi-8A", "state": "submitted", "message_id": "n7TX9YtG" },
            ],
        });
        let events = t.media_sent(&job, &submitted, Timestamp(4));
        assert!(!events.is_empty());
        assert_eq!(state(&t, object), TransferState::Complete);
        assert_eq!(t.local_id("n7TX9YtG"), job.message);
        assert!(!t.sending.contains_key(&job.message));

        // Terminal failures: top-level `error_code` (`expired`, `NetworkingPending`)
        // and per-target `deliveries[].error_code` fallback.
        for (payload, expected_reason) in [
            (
                serde_json::json!({
                    "operation_id": "desk-media-1:send",
                    "delivery_state": "failed",
                    "error_code": "expired",
                    "deliveries": [],
                }),
                key::MEDIA_EXPIRED,
            ),
            (
                serde_json::json!({
                    "operation_id": "desk-media-1:send",
                    "delivery_state": "failed",
                    "error_code": "NetworkingPending",
                    "deliveries": [],
                }),
                key::MEDIA_SEND_FAILED,
            ),
            (
                serde_json::json!({
                    "operation_id": "desk-media-1:send",
                    "delivery_state": "failed",
                    "deliveries": [{ "target": "d-1", "error_code": "quota_exceeded" }],
                }),
                key::MEDIA_QUOTA,
            ),
        ] {
            let mut t = translator();
            t.media_sending(&job, Timestamp(1));
            t.media_uploading(&job);
            let events = t.media_sent(&job, &payload, Timestamp(5));
            assert!(!events.is_empty());
            assert_eq!(
                state(&t, object),
                TransferState::Failed { reason: expected_reason.to_owned() }
            );
        }
    }

    #[test]
    fn clear_missing_local_file_evicts_stale_path_and_demotes_complete_to_queued() {
        let dir =
            std::env::temp_dir().join(format!("ramflux-stale-local-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let missing = dir.join("gone.ogg");

        let mut t = translator();
        t.set_media_folder(Some(dir.clone()));
        let oid = ObjectId::new("m-stale#0");
        t.media_files.insert(oid.clone(), missing.clone());
        t.put_object(Object {
            id: oid.clone(),
            name: Some("voice.ogg".to_owned()),
            size: Some(64),
            direction: Direction::Inbound,
            transfer: TransferState::Complete,
            saved_to: None,
            preview: None,
            mime: Some("audio/ogg".to_owned()),
            local_path: Some(missing.display().to_string()),
            playable: true,
            safe_open: true,
        });

        // Known::media_file refuses non-existent paths immediately.
        assert!(crate::plan::Known::media_file(&t, &oid).is_none());

        // Clearing stale local file demotes Complete -> Queued and clears local_path.
        let events = t.clear_missing_local_file(&oid);
        assert_eq!(events.len(), 1);
        let obj = t.objects.get(&oid).expect("object kept");
        assert_eq!(obj.transfer, TransferState::Queued);
        assert_eq!(obj.local_path, None);
        assert!(!obj.playable);
        assert!(!obj.safe_open);
        assert!(!t.media_files.contains_key(&oid));

        // Negative control: existing regular file is NOT cleared or demoted.
        let present = dir.join("present.ogg");
        std::fs::write(&present, b"OggS\x00\x02dummy").expect("write present");
        let oid_ok = ObjectId::new("m-present#0");
        t.media_files.insert(oid_ok.clone(), present.clone());
        t.put_object(Object {
            id: oid_ok.clone(),
            name: Some("present.ogg".to_owned()),
            size: Some(11),
            direction: Direction::Inbound,
            transfer: TransferState::Complete,
            saved_to: None,
            preview: None,
            mime: Some("audio/ogg".to_owned()),
            local_path: Some(present.display().to_string()),
            playable: true,
            safe_open: true,
        });
        assert!(t.clear_missing_local_file(&oid_ok).is_empty());
        assert_eq!(t.objects.get(&oid_ok).expect("present").transfer, TransferState::Complete);
        assert!(crate::plan::Known::media_file(&t, &oid_ok).is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
