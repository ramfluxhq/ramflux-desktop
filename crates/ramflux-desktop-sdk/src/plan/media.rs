// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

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
//! - `object.open` `{object_id}`: the downloaded copy is handed to the
//!   system's own application (a video to the system player).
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
    /// A file a listed message carries: the daemon's message id and the
    /// file's index in it.
    Listed {
        /// The read model's message id.
        message_id: String,
        /// Index in the message's media.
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
    /// Whether the items go as media (re-encoded, with facts) or as files.
    pub as_media: bool,
    /// The operation id of the send; item `i`'s prepare is
    /// `<operation>:<i>` and the message send `<operation>:send`.
    pub operation: String,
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

/// A download of one received file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportJob {
    /// The object.
    pub object: ObjectId,
    /// The read model's message id.
    pub message_id: String,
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
    /// Hand the private copy to the system's application.
    Open {
        /// The object.
        object: ObjectId,
        /// The private copy.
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
    let context = ContextId::new(text(body, "context_id"));
    let group = match known.context_kind(&context) {
        Some(ContextKind::Direct) => None,
        Some(ContextKind::Group) => match known.directory().and_then(|d| d.group_of(&context)) {
            Some(group) => Some(group.to_owned()),
            None => return refuse(key::NO_GROUP_LINK),
        },
        Some(kind) => {
            return refuse(
                capabilities::reason_for(&methods::in_context(methods::ATTACH_OBJECT, kind))
                    .unwrap_or(key::NO_ROUTE),
            );
        }
        None => return refuse_invalid("unknown conversation"),
    };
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
    let mut items = Vec::with_capacity(paths.len());
    for (index, path) in paths.into_iter().enumerate() {
        let index = u64::try_from(index).unwrap_or(u64::MAX);
        match item(&path, object_id(&message, index), as_media) {
            Ok(item) => items.push(item),
            Err(reason) => return refuse(&reason),
        }
    }
    let caption = if as_media { text(body, "text").to_owned() } else { String::new() };
    Plan::Media(Job::Send(Box::new(SendJob {
        message,
        context,
        group,
        items,
        caption,
        as_media,
        operation,
    })))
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
    })
}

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
        methods::OBJECT_OPEN => {
            return match known.media_file(&object) {
                Some(path) => Plan::Media(Job::Open { object, path: path.to_path_buf() }),
                None => refuse(key::NO_DIRECTION),
            };
        }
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
                message_id: message_id.clone(),
                index: *index,
                expires_at: *expires_at,
                save_to,
            }))
        }
        Some(MediaRef::Outgoing(_)) | None => refuse(key::NO_DIRECTION),
    }
}
