// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! The outbox of attachment sends: one owner-only folder per send in the
//! account's private media folder (`outbox/<operation>/`), holding the
//! re-encoded copies and `send.json`: the conversation, the chosen files,
//! the caption, the prepared files (name, type, size, facts, thumbnail),
//! the prepares the daemon holds and whether the user paused the send.
//!
//! It is one of the places plaintext may be kept (the caption, the
//! re-encoded copies): owner-only, erased as soon as the send is sent,
//! cancelled or deleted, and with the whole media folder when the account
//! is removed. It lets a send continue under its own operation after the
//! desktop restarts.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use ramflux_desktop_core::{ContextId, MediaFacts, MediaKind, ObjectId};
use serde::{Deserialize, Serialize};

use super::media::{Prepare, file_safe};
use crate::importer::{Prepared, ThumbnailOut};
use crate::plan::media::{SendItem, SendJob};

/// The manifest's file name.
const FILE: &str = "send.json";
/// The manifest's version.
const VERSION: u32 = 1;
/// The most outbox entries read at once.
const MAX_ENTRIES: usize = 256;
/// The largest manifest read.
const MAX_MANIFEST: u64 = 1024 * 1024;

/// The outbox folder of the send under `operation`.
pub(super) fn folder(media: &Path, operation: &str) -> PathBuf {
    media.join("outbox").join(file_safe(operation))
}

/// One send as it is kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Manifest {
    version: u32,
    message: String,
    context: String,
    #[serde(default)]
    group: Option<String>,
    operation: String,
    #[serde(default)]
    caption: String,
    as_media: bool,
    items: Vec<Item>,
    /// Paused by the user.
    #[serde(default)]
    pub(super) paused: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Item {
    object: String,
    source: PathBuf,
    name: String,
    mime: String,
    size: u64,
    kind: MediaKind,
    #[serde(default)]
    prepared: Option<KeptPrepared>,
    #[serde(default)]
    prepare: Option<KeptPrepare>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct KeptPrepared {
    path: PathBuf,
    name: String,
    mime: String,
    size: u64,
    kind: MediaKind,
    facts: MediaFacts,
    #[serde(default)]
    thumbnail: Option<KeptThumbnail>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct KeptThumbnail {
    width: u32,
    height: u32,
    /// Unpadded base64url.
    bytes: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct KeptPrepare {
    id: String,
    generation: u64,
}

impl Manifest {
    /// The manifest of `job` with what is known of its prepares.
    pub(super) fn of(job: &SendJob, prepares: &[Option<Prepare>], paused: bool) -> Self {
        let mut manifest = Self {
            version: VERSION,
            message: job.message.clone(),
            context: job.context.to_string(),
            group: job.group.clone(),
            operation: job.operation.clone(),
            caption: job.caption.clone(),
            as_media: job.as_media,
            items: job
                .items
                .iter()
                .map(|item| Item {
                    object: item.object.to_string(),
                    source: item.source.clone(),
                    name: item.name.clone(),
                    mime: item.mime.clone(),
                    size: item.size,
                    kind: item.kind,
                    prepared: None,
                    prepare: None,
                })
                .collect(),
            paused,
        };
        manifest.update(job, prepares, paused);
        manifest
    }

    /// Takes the operation, prepares and pause of `job` as they are now.
    pub(super) fn update(&mut self, job: &SendJob, prepares: &[Option<Prepare>], paused: bool) {
        self.operation.clone_from(&job.operation);
        self.paused = paused;
        for (item, prepare) in self.items.iter_mut().zip(prepares) {
            item.prepare = prepare
                .as_ref()
                .map(|p| KeptPrepare { id: p.id.clone(), generation: p.generation });
        }
    }

    /// Keeps the prepared files.
    pub(super) fn set_prepared(&mut self, prepared: &[Prepared]) {
        for (item, prepared) in self.items.iter_mut().zip(prepared) {
            item.prepared = Some(KeptPrepared {
                path: prepared.path.clone(),
                name: prepared.name.clone(),
                mime: prepared.mime.clone(),
                size: prepared.size,
                kind: prepared.kind,
                facts: prepared.facts,
                thumbnail: prepared.thumbnail.as_ref().map(|t| KeptThumbnail {
                    width: t.width,
                    height: t.height,
                    bytes: ramflux_protocol::encode_base64url(&t.bytes),
                }),
            });
        }
    }

    /// The prepared files, when every one was kept and still has its bytes
    /// (a re-encoded copy whose file is gone is prepared again).
    pub(super) fn prepared(&self, job: &SendJob) -> Option<Vec<Prepared>> {
        if self.operation != job.operation || self.items.len() != job.items.len() {
            return None;
        }
        self.items
            .iter()
            .map(|item| {
                let kept = item.prepared.as_ref()?;
                let size = std::fs::metadata(&kept.path).ok()?.len();
                if size != kept.size {
                    return None;
                }
                let thumbnail = match &kept.thumbnail {
                    Some(t) => Some(ThumbnailOut {
                        mime: "image/jpeg",
                        width: t.width,
                        height: t.height,
                        bytes: ramflux_protocol::decode_base64url(&t.bytes).ok()?,
                    }),
                    None => None,
                };
                Some(Prepared {
                    path: kept.path.clone(),
                    name: kept.name.clone(),
                    mime: kept.mime.clone(),
                    size,
                    kind: kept.kind,
                    facts: kept.facts,
                    thumbnail,
                })
            })
            .collect()
    }

    /// The prepares kept, one slot per file.
    pub(super) fn prepares(&self) -> Vec<Option<Prepare>> {
        self.items
            .iter()
            .map(|item| {
                item.prepare
                    .as_ref()
                    .map(|p| Prepare { id: p.id.clone(), generation: p.generation })
            })
            .collect()
    }

    /// The send this manifest keeps, as the job it was.
    pub(super) fn job(&self) -> Option<SendJob> {
        if self.version != VERSION || self.items.is_empty() {
            return None;
        }
        Some(SendJob {
            message: self.message.clone(),
            context: ContextId::new(&self.context),
            group: self.group.clone(),
            items: self
                .items
                .iter()
                .map(|item| SendItem {
                    object: ObjectId::new(&item.object),
                    source: item.source.clone(),
                    name: item.name.clone(),
                    mime: item.mime.clone(),
                    size: item.size,
                    kind: item.kind,
                })
                .collect(),
            caption: self.caption.clone(),
            as_media: self.as_media,
            operation: self.operation.clone(),
        })
    }
}

/// Reads the manifest in `dir`, if there is a valid one.
pub(super) fn load(dir: &Path) -> Option<Manifest> {
    let path = dir.join(FILE);
    if std::fs::metadata(&path).ok()?.len() > MAX_MANIFEST {
        return None;
    }
    let text = zeroize::Zeroizing::new(std::fs::read(&path).ok()?);
    serde_json::from_slice(&text).ok()
}

/// Writes `manifest` into `dir` (created owner-only), replacing it whole.
///
/// # Errors
///
/// The folder or the file cannot be written.
pub(super) fn save(dir: &Path, manifest: &Manifest) -> std::io::Result<()> {
    crate::importer::private_folder(dir)?;
    let text =
        zeroize::Zeroizing::new(serde_json::to_vec(manifest).map_err(std::io::Error::other)?);
    let partial = dir.join(format!("{FILE}.part"));
    let _ = std::fs::remove_file(&partial);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(&partial)?;
    file.write_all(&text)?;
    file.sync_all()?;
    std::fs::rename(&partial, dir.join(FILE))
}

/// Erases the send kept in `dir` (its manifest and re-encoded copies).
pub(super) fn erase(dir: &Path) {
    if let Err(error) = std::fs::remove_dir_all(dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::local::app_log::warn("attachment outbox entry not erased");
    }
}

/// Moves the entry of `from` to the operation `to` (a send staged again
/// under a new operation keeps its re-encoded copies).
pub(super) fn rename(media: &Path, from: &str, to: &str) {
    let (old, new) = (folder(media, from), folder(media, to));
    if let Some(mut manifest) = load(&old) {
        manifest.operation = to.to_owned();
        for item in &mut manifest.items {
            item.prepare = None;
            if let Some(prepared) = &mut item.prepared
                && let Ok(rest) = prepared.path.strip_prefix(&old)
            {
                prepared.path = new.join(rest);
            }
        }
        if std::fs::rename(&old, &new).is_ok() && save(&new, &manifest).is_ok() {
            return;
        }
    }
    erase(&old);
}

/// Every send kept for the account whose media folder is `media`.
pub(super) fn list(media: &Path) -> Vec<Manifest> {
    let Ok(entries) = std::fs::read_dir(media.join("outbox")) else { return Vec::new() };
    let mut manifests: Vec<Manifest> = entries
        .flatten()
        .take(MAX_ENTRIES)
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|entry| load(&entry.path()))
        .collect();
    manifests.sort_by(|a, b| a.message.cmp(&b.message));
    manifests
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job() -> SendJob {
        SendJob {
            message: "desk-msg-1".to_owned(),
            context: ContextId::new("c-ana"),
            group: None,
            items: vec![SendItem {
                object: ObjectId::new("desk-msg-1#0"),
                source: PathBuf::from("/nowhere/photo.jpg"),
                name: "photo.jpg".to_owned(),
                mime: "image/jpeg".to_owned(),
                size: 10,
                kind: MediaKind::Image,
            }],
            caption: "look".to_owned(),
            as_media: true,
            operation: "desk-media-1".to_owned(),
        }
    }

    #[test]
    fn a_send_survives_a_restart_through_its_manifest() {
        let media = std::env::temp_dir().join(format!("rf-outbox-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&media);
        let job = job();
        let dir = folder(&media, &job.operation);
        let prepare = Some(Prepare { id: "p-1".to_owned(), generation: 2 });
        let mut manifest = Manifest::of(&job, std::slice::from_ref(&prepare), true);
        let copy = dir.join("0.jpg");
        crate::importer::private_folder(&dir).expect("dir");
        std::fs::write(&copy, b"0123456789").expect("copy");
        manifest.set_prepared(&[Prepared {
            path: copy.clone(),
            name: "IMG_1.jpg".to_owned(),
            mime: "image/jpeg".to_owned(),
            size: 10,
            kind: MediaKind::Image,
            facts: MediaFacts { width: Some(4), height: Some(3), ..MediaFacts::default() },
            thumbnail: Some(ThumbnailOut {
                mime: "image/jpeg",
                width: 4,
                height: 3,
                bytes: vec![1],
            }),
        }]);
        save(&dir, &manifest).expect("save");
        let listed = list(&media);
        assert_eq!(listed.len(), 1);
        let back = &listed[0];
        assert!(back.paused);
        assert_eq!(back.job().as_ref(), Some(&job));
        assert_eq!(back.prepares(), vec![prepare]);
        let prepared = back.prepared(&job).expect("prepared");
        assert_eq!((prepared[0].name.as_str(), prepared[0].facts.width), ("IMG_1.jpg", Some(4)));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |p: &Path| std::fs::metadata(p).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode(&dir), 0o700);
            assert_eq!(mode(&dir.join(FILE)), 0o600);
        }
        // A copy that lost its bytes is prepared again.
        std::fs::write(&copy, b"short").expect("copy");
        assert!(back.prepared(&job).is_none());
        rename(&media, &job.operation, "desk-media-2");
        assert!(!dir.exists());
        let moved = load(&folder(&media, "desk-media-2")).expect("moved");
        assert_eq!(moved.prepares(), vec![None], "a new operation holds no prepare");
        erase(&folder(&media, "desk-media-2"));
        assert!(list(&media).is_empty());
        let _ = std::fs::remove_dir_all(&media);
    }
}
