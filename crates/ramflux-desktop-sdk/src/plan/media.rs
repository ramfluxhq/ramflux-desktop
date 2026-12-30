// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Attachments on the prepared-media path: what to send, download, pause,
//! resume, retry or cancel, as a job the bridge runs step by step (see
//! `bridge::media`).
//!
//! - `object.send` `{context_id, path}`: one file, its exact bytes, as one
//!   message. `{context_id, paths, text}`: pictures and videos (1 to 16) as
//!   one message with `text` as the caption; still images are re-encoded,
//!   animated images and videos keep their bytes, and each item carries its
//!   size, duration, animation flag and thumbnail (see `importer`). Each
//!   file is streamed into the daemon with `attachment.prepare.begin`,
//!   `.chunk` (unpadded base64url, at most the chunk size `begin` answers)
//!   and `.finish` (length, the unkeyed BLAKE3 digest and the facts), then
//!   the message is sent as one `conversation.send` naming every prepare
//!   (with the group for a group conversation) under a durable operation
//!   id, so a retry resumes the upload where the daemon's journal left it.
//! - `object.get` `{object_id}`: a received file is downloaded with
//!   `attachment.import.begin` (the message id the read model lists and the
//!   file's index in it), `.status` until ready, `.read` chunk by chunk into
//!   the desktop's private media folder, then `.finish`.
//! - `object.save` `{object_id, path}`: the downloaded copy is copied to the
//!   chosen path (downloaded first when it is not here yet).
//! - `object.transfer.pause` `{object_id}`: the send's upload stops before
//!   its next slice (`attachment.transfer.pause` for each of its prepares).
//! - `object.transfer.resume` `{object_id}`: a paused send continues; a
//!   failed send is sent again from its outbox under the same operation (the
//!   daemon resumes the prepares it holds); a failed download starts again.
//! - `object.transfer.pause` `{object_id}` on a download: the daemon's
//!   download form of `attachment.transfer.pause` (declared unsupported
//!   until the daemon has it).
//! - `object.transfer.cancel` `{object_id}`: before the message send was
//!   issued, the staging stops and the daemon's prepares are cancelled; once
//!   it was issued, the message is deleted for everyone (see
//!   `bridge::media_delete`). A download's import handle is cancelled.
//! - `object.transfer.resume` `{object_id}` on a delete for everyone that
//!   did not finish: the delete tries again.
//! - `object.remove_local` `{object_id}`: such a send is removed from this
//!   device only.
//! - `object.open` `{object_id}`: a received, downloaded file whose content
//!   checks out as an MP4 or QuickTime video is handed to the system's
//!   player, as a link under a hashed name with the extension its content
//!   calls for (see `importer::received`); nothing else is opened.
//!
//! An album carries only pictures and videos that are cleaned on the way
//! out (`importer::assess`): an item that cannot be cleaned, or an animated
//! picture over its cap, is refused here, so it is never sent silently or
//! inside an album. The composer sends those apart, as the person chose.
//!
//! Both ends need the account's attachment authority pinned once
//! (`attachment.enable {from_node: true}`); a repeated pin answers
//! `duplicate_operation`, which counts as pinned.

use std::path::{Path, PathBuf};

use ramflux_desktop_core::{ContextId, ContextKind, MediaKind, ObjectId, TransferState, methods};
use serde_json::Value;

use super::{Known, Plan, refuse, refuse_invalid, text};
use crate::capabilities;
use crate::importer::{self, ALBUM_LIMIT, FILE_LIMIT};
use crate::translate::reason::{key, keyed};

/// The largest chunk the desktop streams (the daemon's own maximum).
pub const CHUNK: usize = 524_288;

/// The largest file the desktop offers to send, in bytes (2 GiB on every
/// client; the 200 MB figure is the cap of a video sent as a video).
pub const SEND_LIMIT: u64 = FILE_LIMIT;

/// What the source knows about one attachment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaRef {
    /// A file this device is sending (or failed to send).
    Outgoing(Box<SendJob>),
    /// A file a listed DM/legacy message carries: the daemon's message id and
    /// the file's index in it.
    Listed {
        /// The read model's message id.
        message_id: String,
        /// Index in the message's media.
        index: u64,
        /// When the attachment's own availability ends (Unix seconds).
        expires_at: Option<u64>,
    },
    /// A file an MLS group post carries (`group.history` / `group.event`).
    MlsGroup {
        /// The MLS group id.
        group_id: String,
        /// The MLS post id.
        post_id: String,
        /// Index in the post's attachments.
        index: u64,
        /// When the attachment's own availability ends (Unix seconds).
        expires_at: Option<u64>,
    },
}

/// One file of a send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendItem {
    /// The object shown for it (`<message>#<index>`).
    pub object: ObjectId,
    /// The chosen file.
    pub source: PathBuf,
    /// Its name as chosen.
    pub name: String,
    /// Its media type, from its first bytes.
    pub mime: String,
    /// Its size in bytes.
    pub size: u64,
    /// The kind it was chosen as (a file is always a file).
    pub kind: MediaKind,
    /// Pre-baked static WebP sticker bytes and inline thumbnail (bypasses `still::reencode`).
    pub prebaked: Option<importer::PrebakedSticker>,
}

/// Recorded voice message metadata attached to a [`SendJob`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceNoteSend {
    /// Canonical voice note MIME type (`"audio/mp4"` or `"audio/ogg"`).
    pub mime_type: String,
    /// Duration in milliseconds (`500..=86_400_000`).
    pub duration_ms: u64,
    /// Normalized amplitude waveform (`1..=100` bars in `0..=100`, canonically 64).
    pub waveform: Vec<u8>,
    /// Optional wire message/post id replied to.
    pub reply_to: Option<String>,
}

/// Metadata for an attachment or voice message that starts a brand-new 1:1 DM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedDirect {
    /// Resolved peer principal id.
    pub participant_id: String,
    /// Optional contact display name for the new conversation row.
    pub title: Option<String>,
}

/// A send of one message with one or more files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendJob {
    /// The id this device gave the message.
    pub message: String,
    /// The conversation.
    pub context: ContextId,
    /// The group, for a group conversation.
    pub group: Option<String>,
    /// The files, in order.
    pub items: Vec<SendItem>,
    /// The caption (an album's message text; empty for a file).
    pub caption: String,
    /// Mentioned anchors (MLS group media captions).
    pub mentions: Vec<String>,
    /// Whether the items go as media (re-encoded, with facts) or as files.
    pub as_media: bool,
    /// The operation id of the send; item `i`'s prepare is
    /// `<operation>:<i>` and the message send `<operation>:send`.
    pub operation: String,
    /// Voice message metadata when this job sends a voice note.
    pub voice_note: Option<VoiceNoteSend>,
    /// Present when this send creates/starts an unstarted 1:1 DM.
    pub started_direct: Option<StartedDirect>,
}

impl SendJob {
    /// The objects of the send, in order.
    pub fn objects(&self) -> impl Iterator<Item = &ObjectId> {
        self.items.iter().map(|item| &item.object)
    }

    /// The item shown as `object`.
    pub fn item(&self, object: &ObjectId) -> Option<(usize, &SendItem)> {
        self.items.iter().enumerate().find(|(_, item)| &item.object == object)
    }
}

/// Which conversation / post an import downloads from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportTarget {
    /// A DM or legacy conversation read-model message.
    Direct {
        /// The read model's message id.
        message_id: String,
    },
    /// An MLS group attachment post (`group_id` + `post_id`).
    MlsGroup {
        /// The MLS group id.
        group_id: String,
        /// The MLS post id.
        post_id: String,
    },
}

/// A download of one received file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportJob {
    /// The object.
    pub object: ObjectId,
    /// The message or MLS group post carrying the attachment.
    pub target: ImportTarget,
    /// Index in the message's media.
    pub index: u64,
    /// When the attachment's own availability ends (Unix seconds).
    pub expires_at: Option<u64>,
    /// Where the user chose to save it, besides the private copy.
    pub save_to: Option<PathBuf>,
}

/// One attachment job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Job {
    /// Prepare and send a message's files.
    Send(Box<SendJob>),
    /// Download a received file.
    Import(ImportJob),
    /// Copy a downloaded file to the chosen path.
    Copy {
        /// The object.
        object: ObjectId,
        /// The private copy.
        from: PathBuf,
        /// The chosen path.
        to: PathBuf,
    },
    /// Stop a running job and cancel its daemon handles.
    Cancel {
        /// The object.
        object: ObjectId,
    },
    /// Pause the send `object` belongs to.
    Pause {
        /// The object.
        object: ObjectId,
    },
    /// Resume the paused send `object` belongs to.
    Resume {
        /// The object.
        object: ObjectId,
    },
    /// Hand a received video to the system's player.
    Open {
        /// The object.
        object: ObjectId,
        /// The hand-over link of its private copy (never the copy itself).
        path: PathBuf,
    },
    /// Try again a delete for everyone of the send `object` belongs to that
    /// did not finish.
    RetryDelete {
        /// The object.
        object: ObjectId,
    },
    /// Remove the send `object` belongs to, whose delete for everyone did
    /// not finish, from this device.
    RemoveLocally {
        /// The object.
        object: ObjectId,
    },
}

/// The object id of file `index` of message `message`.
pub fn object_id(message: &str, index: u64) -> ObjectId {
    ObjectId::new(format!("{message}#{index}"))
}

/// Plans `object.send`.
pub(super) fn send(body: &Value, known: &impl Known) -> Plan {
    let raw_context = ContextId::new(text(body, "context_id"));
    let (context, group, started_direct) = match known.context_kind(&raw_context) {
        Some(ContextKind::Direct) => {
            if let Some(directory) = known.directory()
                && !directory.conversations.contains_key(&raw_context)
                && !known.is_started_context(&raw_context)
            {
                let hint = Some(text(body, "participant_id"))
                    .filter(|s| !s.is_empty())
                    .or_else(|| raw_context.as_str().strip_prefix("dm:").filter(|s| !s.is_empty()));
                if let Some(peer) = hint {
                    match resolve_unstarted_direct(&raw_context, peer, body, known) {
                        Ok((wire_ctx, started)) => (wire_ctx, None, Some(started)),
                        Err(plan) => return *plan,
                    }
                } else {
                    (raw_context, None, None)
                }
            } else {
                (raw_context, None, None)
            }
        }
        Some(ContextKind::Group) => {
            match known.directory().and_then(|d| d.group_of(&raw_context)) {
                Some(group) => (raw_context, Some(group.to_owned()), None),
                None => return refuse(key::NO_GROUP_LINK),
            }
        }
        Some(ContextKind::MlsGroup) => {
            let group = match ramflux_desktop_core::mls_group::group_of(&raw_context) {
                Some(group) => group.to_owned(),
                None => return refuse(key::NO_GROUP_LINK),
            };
            (raw_context, Some(group), None)
        }
        Some(ContextKind::Notepad) => (raw_context, None, None),
        Some(kind) => {
            return refuse(
                capabilities::reason_for(&methods::in_context(methods::ATTACH_OBJECT, kind))
                    .unwrap_or(key::NO_ROUTE),
            );
        }
        None => {
            let hint = Some(text(body, "participant_id"))
                .filter(|s| !s.is_empty())
                .or_else(|| raw_context.as_str().strip_prefix("dm:").filter(|s| !s.is_empty()));
            let Some(peer) = hint else {
                return refuse_invalid("unknown conversation");
            };
            match resolve_unstarted_direct(&raw_context, peer, body, known) {
                Ok((wire_ctx, started)) => (wire_ctx, None, Some(started)),
                Err(plan) => return *plan,
            }
        }
    };
    if let Some(sticker) = body.get("sticker").and_then(Value::as_object) {
        return plan_sticker(context, group, started_direct, sticker);
    }
    if let Some(voice_note) = body.get("voice_note").and_then(Value::as_object) {
        return plan_voice_note(context, group, started_direct, body, voice_note, known);
    }
    let (paths, as_media): (Vec<PathBuf>, bool) = match body["paths"].as_array() {
        Some(paths) => (paths.iter().filter_map(Value::as_str).map(PathBuf::from).collect(), true),
        None => (vec![PathBuf::from(text(body, "path"))], false),
    };
    if paths.is_empty() || paths.len() > ALBUM_LIMIT {
        let limit = ALBUM_LIMIT.to_string();
        return refuse(&keyed(key::MEDIA_TOO_MANY, &[("limit", &limit)]));
    }
    let message = match super::message::fresh_id("desk-msg-") {
        Ok(id) => id,
        Err(error) => return refuse_invalid(&error),
    };
    let operation = match super::message::fresh_id("desk-media-") {
        Ok(id) => id,
        Err(error) => return refuse_invalid(&error),
    };
    let album = as_media && paths.len() > 1;
    let mut items = Vec::with_capacity(paths.len());
    for (index, path) in paths.into_iter().enumerate() {
        let index = u64::try_from(index).unwrap_or(u64::MAX);
        match item(&path, object_id(&message, index), as_media) {
            Ok(item) => items.push(item),
            Err(reason) => return refuse(&reason),
        }
        if as_media && let Err(reason) = cleanable(&path, album) {
            return refuse(reason);
        }
    }
    let caption = if as_media { text(body, "text").to_owned() } else { String::new() };
    let mentions: Vec<String> = body
        .get("mentions")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
        .unwrap_or_default();
    Plan::Media(Job::Send(Box::new(SendJob {
        message,
        context,
        group,
        items,
        caption,
        mentions,
        as_media,
        operation,
        voice_note: None,
        started_direct,
    })))
}

/// Resolves an unstarted 1:1 `dm:<peer>` / `participant_id` target against
/// `identity.directory` and `conversation.directory`, matching `plan::conversation::start`
/// so first-message attachments and voice notes target the canonical
/// `dm:<scope>` conversation id without `"conversation absent"`.
fn resolve_unstarted_direct(
    context: &ContextId,
    peer_hint: &str,
    body: &Value,
    known: &impl Known,
) -> Result<(ContextId, StartedDirect), Box<Plan>> {
    if context.as_str().is_empty() || peer_hint.is_empty() {
        return Err(Box::new(refuse_invalid("no conversation or contact named")));
    }
    let Some(directory) = known.directory() else {
        return Err(Box::new(refuse(key::NO_SELF)));
    };
    let (principal, identity) = match directory.identities.get_key_value(peer_hint) {
        Some((k, id)) => (k.as_str(), Some(id)),
        None => directory
            .identities
            .iter()
            .find(|(_, id)| !id.is_self && id.commitment.as_deref() == Some(peer_hint))
            .map_or((peer_hint, None), |(k, id)| (k.as_str(), Some(id))),
    };
    let title = body["title"].as_str().map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned);
    let name = title.as_deref().unwrap_or(principal);
    if let Err(reason) = super::conversation::check_direct_route(identity, name) {
        return Err(Box::new(refuse(&reason)));
    }
    if identity.and_then(|i| i.commitment.as_ref()).is_none() {
        return Err(Box::new(refuse(key::NO_COMMITMENT)));
    }
    if directory.self_principal.is_none() || known.self_device().is_none() {
        return Err(Box::new(refuse(key::NO_SELF)));
    }
    let wire_context = match directory.resolve_direct_conversation_id(principal, context) {
        Ok(id) => id,
        Err(reason) => return Err(Box::new(refuse_invalid(&reason))),
    };
    Ok((wire_context, StartedDirect { participant_id: principal.to_owned(), title }))
}

/// Checks one chosen file: a readable file within the 2 GiB limit; in an
/// album, a picture or a video (other files go one per message). The error
/// is the reason shown.
fn item(path: &Path, object: ObjectId, as_media: bool) -> Result<SendItem, String> {
    let size = match std::fs::metadata(path) {
        Ok(meta) if !meta.is_file() => {
            return Err(keyed(key::FILE, &[("reason", "not a file")]));
        }
        Ok(meta) if meta.len() > SEND_LIMIT => {
            let limit = SEND_LIMIT.to_string();
            return Err(keyed(key::ATTACHMENT_TOO_LARGE, &[("limit", &limit)]));
        }
        Ok(meta) => meta.len(),
        Err(error) => return Err(keyed(key::FILE, &[("reason", &error.to_string())])),
    };
    let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
        return Err(keyed(key::FILE, &[("reason", "the file name is not readable")]));
    };
    let sniffed = match importer::sniff(path) {
        Ok(sniffed) => sniffed,
        Err(error) => return Err(keyed(key::FILE, &[("reason", &error.to_string())])),
    };
    if as_media && sniffed.kind == MediaKind::File {
        return Err(keyed(key::MEDIA_NOT_MEDIA, &[("name", &name)]));
    }
    Ok(SendItem {
        object,
        source: path.to_path_buf(),
        name,
        mime: sniffed.mime.to_owned(),
        size,
        kind: if as_media { sniffed.kind } else { MediaKind::File },
        prebaked: None,
    })
}

/// Validates and plans a direct pre-baked static WebP sticker send.
fn plan_sticker(
    context: ContextId,
    group: Option<String>,
    started_direct: Option<StartedDirect>,
    sticker: &serde_json::Map<String, Value>,
) -> Plan {
    let file_name = sticker.get("file_name").and_then(Value::as_str).unwrap_or_default();
    if !ramflux_desktop_core::is_sticker_filename(file_name) {
        return refuse_invalid("invalid sticker file name");
    }
    let width = sticker.get("width").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok());
    let height = sticker.get("height").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok());
    let (Some(width), Some(height)) = (width, height) else {
        return refuse_invalid("missing sticker dimensions");
    };
    if !ramflux_desktop_core::is_sticker_dimensions(Some(width), Some(height)) {
        return refuse_invalid("invalid sticker dimensions");
    }
    let thumb_width =
        sticker.get("thumb_width").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok());
    let thumb_height =
        sticker.get("thumb_height").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok());
    let (Some(thumb_width), Some(thumb_height)) = (thumb_width, thumb_height) else {
        return refuse_invalid("missing sticker thumbnail dimensions");
    };
    let payload_b64 = sticker.get("payload_base64").and_then(Value::as_str).unwrap_or_default();
    let thumb_b64 = sticker.get("thumb_base64").and_then(Value::as_str).unwrap_or_default();
    let Ok(bytes) = ramflux_protocol::decode_base64url(payload_b64) else {
        return refuse_invalid("invalid sticker payload encoding");
    };
    let Ok(thumb_bytes) = ramflux_protocol::decode_base64url(thumb_b64) else {
        return refuse_invalid("invalid sticker thumbnail encoding");
    };
    let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if bytes.len() < 21
        || size > ramflux_desktop_core::STICKER_MAX_BYTES
        || &bytes[..4] != b"RIFF"
        || &bytes[8..12] != b"WEBP"
        || (&bytes[12..16] == b"VP8X" && bytes[20] & 0x02 != 0)
    {
        return refuse_invalid("invalid static WebP sticker payload");
    }
    if !importer::received::thumbnail_drawable(
        "image/webp",
        &thumb_bytes,
        thumb_width,
        thumb_height,
    ) {
        return refuse_invalid("invalid static WebP sticker thumbnail");
    }
    let message = match super::message::fresh_id("desk-msg-") {
        Ok(id) => id,
        Err(error) => return refuse_invalid(&error),
    };
    let operation = match super::message::fresh_id("desk-media-") {
        Ok(id) => id,
        Err(error) => return refuse_invalid(&error),
    };
    Plan::Media(Job::Send(Box::new(SendJob {
        items: vec![SendItem {
            object: object_id(&message, 0),
            source: PathBuf::new(),
            name: file_name.to_owned(),
            mime: "image/webp".to_owned(),
            size,
            kind: MediaKind::Image,
            prebaked: Some(importer::PrebakedSticker {
                bytes,
                thumb_bytes,
                width,
                height,
                thumb_width,
                thumb_height,
            }),
        }],
        message,
        context,
        group,
        caption: String::new(),
        mentions: Vec::new(),
        as_media: true,
        operation,
        voice_note: None,
        started_direct,
    })))
}

/// Validates and plans a recorded voice message send.
fn plan_voice_note(
    context: ContextId,
    group: Option<String>,
    started_direct: Option<StartedDirect>,
    body: &Value,
    vn: &serde_json::Map<String, Value>,
    known: &impl Known,
) -> Plan {
    let raw_path = vn.get("path").and_then(Value::as_str).unwrap_or_default().trim();
    if raw_path.is_empty() {
        return refuse_invalid("missing voice note path");
    }
    let path = PathBuf::from(raw_path);
    let size = match std::fs::metadata(&path) {
        Ok(meta) if !meta.is_file() => {
            return refuse(&keyed(key::FILE, &[("reason", "not a file")]));
        }
        Ok(meta) if meta.len() == 0 => {
            return refuse_invalid("empty voice note file");
        }
        Ok(meta) if meta.len() > SEND_LIMIT => {
            let limit = SEND_LIMIT.to_string();
            return refuse(&keyed(key::ATTACHMENT_TOO_LARGE, &[("limit", &limit)]));
        }
        Ok(meta) => meta.len(),
        Err(error) => return refuse(&keyed(key::FILE, &[("reason", &error.to_string())])),
    };
    let mime_type = vn.get("mime_type").and_then(Value::as_str).unwrap_or_default().trim();
    if !ramflux_desktop_core::is_voice_note_mime(mime_type) {
        return refuse_invalid("unsupported voice note mime_type");
    }
    let Some(duration_ms) = vn.get("duration_ms").and_then(Value::as_u64) else {
        return refuse_invalid("missing voice note duration_ms");
    };
    if !(ramflux_desktop_core::VOICE_NOTE_MIN_DURATION_MS
        ..=ramflux_desktop_core::VOICE_NOTE_MAX_DURATION_MS)
        .contains(&duration_ms)
    {
        return refuse_invalid("voice note duration_ms out of range");
    }
    let Some(raw_waveform) = vn.get("waveform").and_then(Value::as_array) else {
        return refuse_invalid("missing voice note waveform");
    };
    if raw_waveform.is_empty() || raw_waveform.len() > ramflux_desktop_core::MAX_WAVEFORM_SAMPLES {
        return refuse_invalid("invalid voice note waveform length");
    }
    let mut waveform = Vec::with_capacity(raw_waveform.len());
    for entry in raw_waveform {
        let Some(v) = entry.as_u64() else {
            return refuse_invalid("non-integer voice note waveform sample");
        };
        if v > 100 {
            return refuse_invalid("voice note waveform sample exceeds 100");
        }
        waveform.push(v as u8);
    }
    let lower_mime = mime_type.to_ascii_lowercase();
    let ext = if lower_mime.contains("ogg") || lower_mime.contains("opus") { "ogg" } else { "m4a" };
    let unix_ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let wire_name = format!("voice-{unix_ts}.{ext}");

    let message = match super::message::fresh_id("desk-msg-") {
        Ok(id) => id,
        Err(error) => return refuse_invalid(&error),
    };
    let operation = match super::message::fresh_id("desk-media-") {
        Ok(id) => id,
        Err(error) => return refuse_invalid(&error),
    };
    let caption = text(body, "text").to_owned();
    let mentions: Vec<String> = body
        .get("mentions")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
        .unwrap_or_default();
    let reply_to =
        body.get("reply_to").and_then(Value::as_str).filter(|s| !s.is_empty()).map(|raw| {
            if group.is_some() {
                raw.to_owned()
            } else {
                let mid = ramflux_desktop_core::MomentId::new(raw);
                known.message_target(&mid).map(|t| t.daemon_id.clone()).unwrap_or_else(|| {
                    let prefix = format!("msg:{}:", context.as_str());
                    raw.strip_prefix(&prefix).unwrap_or(raw).to_owned()
                })
            }
        });

    Plan::Media(Job::Send(Box::new(SendJob {
        items: vec![SendItem {
            object: object_id(&message, 0),
            source: path,
            name: wire_name,
            mime: mime_type.to_owned(),
            size,
            kind: MediaKind::File,
            prebaked: None,
        }],
        message,
        context,
        group,
        caption,
        mentions,
        as_media: true,
        operation,
        voice_note: Some(VoiceNoteSend {
            mime_type: mime_type.to_owned(),
            duration_ms,
            waveform,
            reply_to,
        }),
        started_direct,
    })))
}

/// Whether the picture or video at `path` goes out cleaned: in an album only
/// as a cleaned picture or video; alone, also as an animated picture over
/// its cap (cleaned, sent as a file). The error is the reason shown.
fn cleanable(path: &Path, album: bool) -> Result<(), &'static str> {
    match importer::assess(path) {
        Ok(importer::Assessment::Media(_)) => Ok(()),
        Ok(importer::Assessment::AnimatedAsFile) if !album => Ok(()),
        _ => Err(importer::NOT_CLEANED_REASON),
    }
}

/// Plans `object.open`: any complete local file (inbound or outbound, DM or
/// MLS group) whose content checks out as a playable video or safe
/// non-executable attachment is handed over as its hashed link with a verified
/// extension.
fn open(object: ObjectId, known: &impl Known) -> Plan {
    if known.media(&object).is_none()
        || !matches!(known.transfer_state(&object), Some(TransferState::Complete))
    {
        return refuse(key::NO_DIRECTION);
    }
    let Some(local) = known.media_file(&object) else { return refuse(key::NO_DIRECTION) };
    let (declared_name, declared_mime) = known.media_meta(&object).unwrap_or((None, None));
    let handed = match known.media_folder() {
        Some(folder) => importer::received::hand_over_safe_in(
            local,
            folder,
            object.as_str(),
            declared_name,
            declared_mime,
        ),
        None => {
            importer::received::hand_over_safe(local, object.as_str(), declared_name, declared_mime)
        }
    };
    match handed {
        Ok(path) => Plan::Media(Job::Open { object, path }),
        Err(_) => refuse(OPEN_REFUSED),
    }
}

/// The refusal of an Open whose file is not a video this device hands over.
pub const OPEN_REFUSED: &str = "backend.media.open_refused";

/// Plans `object.get`, `object.save`, `object.transfer.pause`,
/// `object.transfer.resume`, `object.transfer.cancel`, `object.remove_local`
/// and `object.open`.
pub(super) fn object_call(method: &str, body: &Value, known: &impl Known) -> Plan {
    let object = ObjectId::new(text(body, "object_id"));
    if object.as_str().is_empty() {
        return refuse_invalid("no object named");
    }
    match method {
        methods::OBJECT_CANCEL => return Plan::Media(Job::Cancel { object }),
        methods::OBJECT_PAUSE => return Plan::Media(Job::Pause { object }),
        methods::OBJECT_REMOVE_LOCAL => return Plan::Media(Job::RemoveLocally { object }),
        methods::OBJECT_OPEN => return open(object, known),
        _ => {}
    }
    if method == methods::OBJECT_RETRY {
        match known.transfer_state(&object) {
            Some(TransferState::Paused { .. }) => return Plan::Media(Job::Resume { object }),
            Some(TransferState::NotDeleted { .. }) => {
                return Plan::Media(Job::RetryDelete { object });
            }
            _ => {}
        }
    }
    let save_to = (method == methods::OBJECT_SAVE).then(|| PathBuf::from(text(body, "path")));
    if save_to.as_ref().is_some_and(|p| p.as_os_str().is_empty()) {
        return refuse_invalid("no path chosen");
    }
    if let (Some(to), Some(from)) = (&save_to, known.media_file(&object)) {
        return Plan::Media(Job::Copy { object, from: from.to_path_buf(), to: to.clone() });
    }
    match known.media(&object) {
        Some(MediaRef::Outgoing(job)) if method == methods::OBJECT_RETRY => {
            Plan::Media(Job::Send(job.clone()))
        }
        Some(MediaRef::Listed { message_id, index, expires_at }) => {
            Plan::Media(Job::Import(ImportJob {
                object,
                target: ImportTarget::Direct { message_id: message_id.clone() },
                index: *index,
                expires_at: *expires_at,
                save_to,
            }))
        }
        Some(MediaRef::MlsGroup { group_id, post_id, index, expires_at }) => {
            Plan::Media(Job::Import(ImportJob {
                object,
                target: ImportTarget::MlsGroup {
                    group_id: group_id.clone(),
                    post_id: post_id.clone(),
                },
                index: *index,
                expires_at: *expires_at,
                save_to,
            }))
        }
        Some(MediaRef::Outgoing(_)) | None => refuse(key::NO_DIRECTION),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[derive(Default)]
    struct Fake {
        media: HashMap<ObjectId, MediaRef>,
        files: HashMap<ObjectId, PathBuf>,
        states: HashMap<ObjectId, TransferState>,
        meta: HashMap<ObjectId, (Option<String>, Option<String>)>,
    }

    impl Known for Fake {
        fn context_kind(&self, _: &ContextId) -> Option<ContextKind> {
            None
        }
        fn self_device(&self) -> Option<&str> {
            None
        }
        fn daemon_grant_id(&self, _: &str) -> Option<&str> {
            None
        }
        fn media(&self, object: &ObjectId) -> Option<&MediaRef> {
            self.media.get(object)
        }
        fn media_file(&self, object: &ObjectId) -> Option<&Path> {
            self.files.get(object).map(PathBuf::as_path)
        }
        fn media_meta(&self, object: &ObjectId) -> Option<(Option<&str>, Option<&str>)> {
            self.meta.get(object).map(|(n, m)| (n.as_deref(), m.as_deref()))
        }
        fn transfer_state(&self, object: &ObjectId) -> Option<&TransferState> {
            self.states.get(object)
        }
    }

    fn folder(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join(format!("rf-plan-media-{tag}-{}", std::process::id()))
            .join("acct");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        dir
    }

    fn known(object: &ObjectId, path: &Path, state: TransferState, listed: bool) -> Fake {
        let mut fake = Fake::default();
        let reference = if listed {
            MediaRef::Listed { message_id: "d-1".to_owned(), index: 0, expires_at: None }
        } else {
            MediaRef::Outgoing(Box::new(SendJob {
                message: "m".to_owned(),
                context: ContextId::new("c"),
                group: None,
                items: Vec::new(),
                caption: String::new(),
                mentions: Vec::new(),
                as_media: false,
                operation: "op".to_owned(),
                voice_note: None,
                started_direct: None,
            }))
        };
        fake.media.insert(object.clone(), reference);
        fake.files.insert(object.clone(), path.to_path_buf());
        fake.states.insert(object.clone(), state);
        fake
    }

    fn open_plan(fake: &Fake, object: &ObjectId) -> Plan {
        object_call(methods::OBJECT_OPEN, &serde_json::json!({ "object_id": object }), fake)
    }

    #[test]
    fn open_hands_over_inbound_and_outbound_complete_videos_by_content_only() {
        let dir = folder("open");
        let object = object_id("m-1", 0);
        let copy = dir.join("m-1_0");
        std::fs::write(&copy, importer::sample_video()).expect("write");
        let fake = known(&object, &copy, TransferState::Complete, true);
        match open_plan(&fake, &object) {
            Plan::Media(Job::Open { path, .. }) => {
                assert_ne!(path, copy, "never the private copy itself");
                assert!(path.starts_with(dir.join("open")));
                assert!(path.extension().is_some_and(|e| e == "mp4"));
            }
            other => panic!("{other:?}"),
        }
        // Outbound complete playable video opens too (handed over with verified extension).
        let own = known(&object, &copy, TransferState::Complete, false);
        match open_plan(&own, &object) {
            Plan::Media(Job::Open { path, .. }) => {
                assert_ne!(path, copy);
                assert!(path.extension().is_some_and(|e| e == "mp4"));
            }
            other => panic!("expected outbound video open plan: {other:?}"),
        }
        // Whatever the sender called it, content that is not a video stays refused.
        std::fs::write(&copy, b"#!/bin/sh\necho hi\n").expect("write");
        assert!(matches!(open_plan(&fake, &object), Plan::Refuse { .. }));
        assert!(matches!(open_plan(&own, &object), Plan::Refuse { .. }));
        // Not downloaded / incomplete transfer stays refused.
        std::fs::write(&copy, importer::sample_video()).expect("write");
        let partial = known(&object, &copy, TransferState::Transferring { transferred: 1 }, true);
        assert!(matches!(open_plan(&partial, &object), Plan::Refuse { .. }));

        // Safe non-video attachments (inbound & self-sent PDF, audio, images, plain text) open.
        for (tag, name, mime, bytes, ext, listed) in [
            ("pdf-in", "report.pdf", "application/pdf", b"%PDF-1.7\nbody".as_slice(), "pdf", true),
            ("pdf-out", "sent.pdf", "application/pdf", b"%PDF-1.7\nbody".as_slice(), "pdf", false),
            ("audio", "clip.mp3", "audio/mpeg", b"ID3\x04\x00\x00".as_slice(), "mp3", true),
            ("text", "notes.txt", "text/plain", b"safe plain text".as_slice(), "txt", false),
        ] {
            std::fs::write(&copy, bytes).expect("write");
            let mut f = known(&object, &copy, TransferState::Complete, listed);
            f.meta.insert(object.clone(), (Some(name.to_owned()), Some(mime.to_owned())));
            match open_plan(&f, &object) {
                Plan::Media(Job::Open { path, .. }) => {
                    assert!(
                        path.extension().is_some_and(|e| e == ext),
                        "{tag}: expected .{ext}, got {}",
                        path.display()
                    );
                }
                other => panic!("{tag}: expected open plan, got {other:?}"),
            }
        }

        // Security negative controls: dangerous/executable file types stay strictly OPEN_REFUSED.
        for (name, mime, bytes) in [
            ("evil.sh", "text/plain", b"echo hi".as_slice()),
            ("evil.app", "application/octet-stream", b"bundle".as_slice()),
            ("evil.command", "text/plain", b"ls".as_slice()),
            ("evil.exe", "application/x-dosexec", b"MZ\x90\x00".as_slice()),
            ("evil.dmg", "application/x-apple-diskimage", b"%PDF-1.7".as_slice()),
            ("evil.pkg", "application/x-xar", b"xar!".as_slice()),
            ("evil.js", "application/javascript", b"alert(1)".as_slice()),
            ("evil.jar", "application/java-archive", b"PK\x03\x04".as_slice()),
            ("evil.dylib", "application/x-mach-binary", &[0xCF, 0xFA, 0xED, 0xFE]),
            ("evil.so", "application/x-executable", b"\x7fELF".as_slice()),
            ("report.pdf", "application/x-executable", b"%PDF-1.7".as_slice()),
        ] {
            std::fs::write(&copy, bytes).expect("write");
            let mut f = known(&object, &copy, TransferState::Complete, true);
            f.meta.insert(object.clone(), (Some(name.to_owned()), Some(mime.to_owned())));
            match open_plan(&f, &object) {
                Plan::Refuse { message, .. } => assert_eq!(message, OPEN_REFUSED, "{name}"),
                other => panic!("MUST REFUSE {name}, got {other:?}"),
            }
        }
        let _ = std::fs::remove_dir_all(dir.parent().expect("parent"));
    }

    #[test]
    fn mls_group_attachment_plans_group_import_and_open() {
        let dir = folder("mls-open");
        let object = ramflux_desktop_core::mls_group::attachment_object_id("grp-1", "post-9", 0);
        let mut fake = Fake::default();
        fake.media.insert(
            object.clone(),
            MediaRef::MlsGroup {
                group_id: "grp-1".to_owned(),
                post_id: "post-9".to_owned(),
                index: 0,
                expires_at: None,
            },
        );
        fake.states.insert(object.clone(), TransferState::Queued);
        match object_call(methods::OBJECT_PULL, &serde_json::json!({ "object_id": object }), &fake)
        {
            Plan::Media(Job::Import(job)) => {
                assert_eq!(
                    job.target,
                    ImportTarget::MlsGroup {
                        group_id: "grp-1".to_owned(),
                        post_id: "post-9".to_owned(),
                    }
                );
                assert_eq!(job.index, 0);
            }
            other => panic!("expected MLS group import job: {other:?}"),
        }
        let copy = dir.join("mls_grp_1_post_9_0");
        std::fs::write(&copy, importer::sample_video()).expect("write");
        fake.files.insert(object.clone(), copy.clone());
        fake.states.insert(object.clone(), TransferState::Complete);
        match open_plan(&fake, &object) {
            Plan::Media(Job::Open { path, .. }) => {
                assert!(path.extension().is_some_and(|e| e == "mp4"));
            }
            other => panic!("expected MLS group video open plan: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(dir.parent().expect("parent"));
    }

    #[test]
    fn an_album_takes_only_what_is_cleaned_on_the_way() {
        let dir = folder("album");
        let video = dir.join("a.mp4");
        std::fs::write(&video, importer::camera_video()).expect("write");
        let webm = dir.join("b.webm");
        std::fs::write(&webm, [0x1A, 0x45, 0xDF, 0xA3, 0x9F]).expect("write");
        assert_eq!(cleanable(&video, true), Ok(()));
        assert_eq!(cleanable(&webm, true), Err(importer::NOT_CLEANED_REASON));
        assert_eq!(cleanable(&webm, false), Err(importer::NOT_CLEANED_REASON));
        let _ = std::fs::remove_dir_all(dir.parent().expect("parent"));
    }

    #[test]
    fn sticker_plan_works_for_direct_and_mls_group_and_rejects_bad_inputs() {
        struct ContextFake(ContextKind);
        impl Known for ContextFake {
            fn context_kind(&self, _: &ContextId) -> Option<ContextKind> {
                Some(self.0)
            }
            fn self_device(&self) -> Option<&str> {
                None
            }
            fn daemon_grant_id(&self, _: &str) -> Option<&str> {
                None
            }
        }
        let mut main_webp = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut main_webp)
            .encode(&[10, 20, 30, 255].repeat(4 * 4), 4, 4, image::ExtendedColorType::Rgba8)
            .expect("main webp");
        let mut thumb_webp = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut thumb_webp)
            .encode(&[10, 20, 30, 255].repeat(2 * 2), 2, 2, image::ExtendedColorType::Rgba8)
            .expect("thumb webp");
        let payload_b64 = ramflux_desktop_core::encode_base64url(&main_webp);
        let thumb_b64 = ramflux_desktop_core::encode_base64url(&thumb_webp);

        let body = serde_json::json!({
            "context_id": "c-dm",
            "sticker": {
                "file_name": "rf-sticker-fluent3d-rofl.webp",
                "payload_base64": payload_b64,
                "thumb_base64": thumb_b64,
                "width": 256,
                "height": 256,
                "thumb_width": 2,
                "thumb_height": 2,
            }
        });
        match send(&body, &ContextFake(ContextKind::Direct)) {
            Plan::Media(Job::Send(job)) => {
                assert_eq!(job.group, None);
                assert!(job.caption.is_empty());
                assert_eq!(job.items.len(), 1);
                assert_eq!(job.items[0].name, "rf-sticker-fluent3d-rofl.webp");
                assert_eq!(job.items[0].mime, "image/webp");
                assert!(job.items[0].prebaked.is_some());
            }
            other => panic!("expected direct sticker job: {other:?}"),
        }

        let mls_body = serde_json::json!({
            "context_id": "mls:grp-1",
            "sticker": {
                "file_name": "rf-sticker-blobs-happy.webp",
                "payload_base64": payload_b64,
                "thumb_base64": thumb_b64,
                "width": 256,
                "height": 256,
                "thumb_width": 2,
                "thumb_height": 2,
            }
        });
        match send(&mls_body, &ContextFake(ContextKind::MlsGroup)) {
            Plan::Media(Job::Send(job)) => {
                assert_eq!(job.group.as_deref(), Some("grp-1"));
                assert!(job.caption.is_empty());
                assert_eq!(job.items[0].name, "rf-sticker-blobs-happy.webp");
                assert!(job.items[0].prebaked.is_some());
            }
            other => panic!("expected mls sticker job: {other:?}"),
        }

        // Invalid filename is refused.
        let mut bad = body.clone();
        bad["sticker"]["file_name"] = serde_json::json!("not-a-sticker.webp");
        assert!(matches!(send(&bad, &ContextFake(ContextKind::Direct)), Plan::Refuse { .. }));
    }
}
