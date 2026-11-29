// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! The outbox of attachment sends: one owner-only folder per send in the
//! account's private media folder (`outbox/<operation>/`), holding the
//! re-encoded copies and `entry.json`.
//!
//! The entry keeps no message content: no caption, no conversation or
//! group, no thumbnail and no file name. It keeps the operation, when the
//! send started, whether the user paused it or deleted it for everyone,
//! and per file its object, kind, type, size, facts, the prepare the daemon
//! holds and the extension of its outbox copy (from a closed list). The
//! caption and the conversation live in the engine's memory only, so after
//! the desktop restarts a send cannot be sent again; the entry lets the
//! engine settle the prepares it left (see `bridge::media`).
//!
//! The path of a copy is never read from the entry: it is rebuilt from the
//! folder and the file's index, and must be a regular file (not a link).
//! An entry of the earlier format (`send.json`, which held the caption) is
//! deleted unread. Nothing is written while the account's media is being
//! erased.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use ramflux_desktop_core::{MediaFacts, MediaKind, ObjectId};
use serde::{Deserialize, Serialize};

use super::media::{Prepare, file_safe};
use super::media_gate;
use crate::importer::Prepared;
use crate::plan::media::SendJob;

/// The entry's file name.
const FILE: &str = "entry.json";
/// The earlier format's file name (deleted unread).
const OLD_FILE: &str = "send.json";
/// The entry's version.
const VERSION: u32 = 2;
/// The most outbox entries read at once.
const MAX_ENTRIES: usize = 256;
/// The largest entry read.
const MAX_ENTRY: u64 = 256 * 1024;
/// The extensions an outbox copy may have.
const COPY_EXTENSIONS: [&str; 6] = ["jpg", "png", "gif", "webp", "mp4", "mov"];

/// The outbox folder of the send under `operation`.
pub(super) fn folder(media: &Path, operation: &str) -> PathBuf {
    media.join("outbox").join(file_safe(operation))
}

/// One send as it is kept on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    version: u32,
    /// The opaque operation id of the send.
    pub(super) operation: String,
    /// When the send started (Unix seconds).
    created_at: u64,
    /// Paused by the user.
    #[serde(default)]
    pub(super) user_paused: bool,
    /// The user confirmed Delete for everyone.
    #[serde(default)]
    pub(super) deleting: bool,
    as_media: bool,
    items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Item {
    object: String,
    index: usize,
    kind: MediaKind,
    mime: String,
    size: u64,
    #[serde(default)]
    facts: MediaFacts,
    #[serde(default)]
    prepare: Option<KeptPrepare>,
    /// The extension of the outbox copy, when there is one.
    #[serde(default)]
    copy_ext: Option<String>,
    /// The user's own file, for a file sent as a file (it has no copy).
    #[serde(default)]
    source: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptPrepare {
    id: String,
    generation: u64,
}

impl Entry {
    /// The entry of `job` with what is known of its prepares.
    pub(super) fn of(job: &SendJob, prepares: &[Option<Prepare>]) -> Self {
        let created_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let mut entry = Self {
            version: VERSION,
            operation: job.operation.clone(),
            created_at,
            user_paused: false,
            deleting: false,
            as_media: job.as_media,
            items: job
                .items
                .iter()
                .enumerate()
                .map(|(index, item)| Item {
                    object: item.object.to_string(),
                    index,
                    kind: item.kind,
                    mime: item.mime.clone(),
                    size: item.size,
                    facts: MediaFacts::default(),
                    prepare: None,
                    copy_ext: None,
                    source: (item.kind == MediaKind::File).then(|| item.source.clone()),
                })
                .collect(),
        };
        entry.set_prepares(prepares);
        entry
    }

    /// Takes the operation and prepares as they are now.
    pub(super) fn update(&mut self, job: &SendJob, prepares: &[Option<Prepare>]) {
        self.operation.clone_from(&job.operation);
        self.set_prepares(prepares);
    }

    fn set_prepares(&mut self, prepares: &[Option<Prepare>]) {
        for (item, prepare) in self.items.iter_mut().zip(prepares) {
            item.prepare = prepare
                .as_ref()
                .map(|p| KeptPrepare { id: p.id.clone(), generation: p.generation });
        }
    }

    /// Records the prepared files of the send in `dir`: their facts, and
    /// the extension of each copy that lies in `dir` as `<index>.<ext>`.
    pub(super) fn set_prepared(&mut self, dir: &Path, prepared: &[Prepared]) {
        for (item, prepared) in self.items.iter_mut().zip(prepared) {
            item.facts = prepared.facts;
            item.copy_ext = copy_extension(dir, item.index, &prepared.path);
        }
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

    /// The objects of the send, in order.
    pub(super) fn objects(&self) -> Vec<ObjectId> {
        self.items.iter().map(|item| ObjectId::new(&item.object)).collect()
    }

    /// The files of the send: object, type and size, in order.
    pub(super) fn files(&self) -> Vec<(ObjectId, String, u64)> {
        self.items
            .iter()
            .map(|item| (ObjectId::new(&item.object), item.mime.clone(), item.size))
            .collect()
    }

    /// Whether this entry is of the current version.
    pub(super) fn is_current(&self) -> bool {
        self.version == VERSION && !self.items.is_empty()
    }
}

/// The extension of `path` when it is the outbox copy `<index>.<ext>` of
/// `dir`, with an extension from the closed list.
fn copy_extension(dir: &Path, index: usize, path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?;
    (COPY_EXTENSIONS.contains(&ext) && path == dir.join(format!("{index}.{ext}")))
        .then(|| ext.to_owned())
}

/// The outbox copy of file `index` of the send in `dir`, rebuilt from the
/// folder: only a regular file (never a link) with an extension from the
/// closed list.
pub(super) fn copy(dir: &Path, index: usize, ext: &str) -> Option<PathBuf> {
    if !COPY_EXTENSIONS.contains(&ext) {
        return None;
    }
    let path = dir.join(format!("{index}.{ext}"));
    let meta = std::fs::symlink_metadata(&path).ok()?;
    (meta.file_type().is_file()).then_some(path)
}

/// Reads the entry in `dir`, if there is a valid current one (never for a
/// closed account).
pub(super) fn load(dir: &Path) -> Option<Entry> {
    if media_gate::sealed(dir) {
        return None;
    }
    load_any(dir)
}

/// Reads the entry in `dir`, also for a closed account (the erasure of a
/// removed account only).
fn load_any(dir: &Path) -> Option<Entry> {
    #[cfg(test)]
    tests::touched(dir);
    let path = dir.join(FILE);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() || meta.len() > MAX_ENTRY {
        return None;
    }
    let text = zeroize::Zeroizing::new(std::fs::read(&path).ok()?);
    serde_json::from_slice::<Entry>(&text).ok().filter(Entry::is_current)
}

/// Writes `entry` into `dir` (created owner-only), replacing it whole.
///
/// # Errors
///
/// The folder or the file cannot be written, or the account's media is
/// being erased.
pub(super) fn save(dir: &Path, entry: &Entry) -> std::io::Result<()> {
    if media_gate::sealed(dir) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "the account is closed",
        ));
    }
    #[cfg(test)]
    tests::touched(dir);
    if media_gate::erasing(dir) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "the account's media is being erased",
        ));
    }
    crate::importer::private_folder(dir)?;
    let text = serde_json::to_vec(entry).map_err(std::io::Error::other)?;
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

/// Erases the send kept in `dir` (its entry and copies).
pub(super) fn erase(dir: &Path) {
    if let Err(error) = std::fs::remove_dir_all(dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::local::app_log::warn("attachment outbox entry not erased");
    }
}

/// Moves the entry of `from` to the operation `to` (a send staged again
/// under a new operation keeps its copies; its prepares are spent).
pub(super) fn rename(media: &Path, from: &str, to: &str) {
    let (old, new) = (folder(media, from), folder(media, to));
    if let Some(mut entry) = load(&old) {
        entry.operation = to.to_owned();
        for item in &mut entry.items {
            item.prepare = None;
        }
        if !media_gate::erasing(&new) && std::fs::rename(&old, &new).is_ok() {
            if save(&new, &entry).is_ok() {
                return;
            }
            erase(&new);
            return;
        }
    }
    erase(&old);
}

/// Every send kept for the account whose media folder is `media`. An entry
/// of the earlier format is deleted unread. Nothing for a closed account.
pub(super) fn list(media: &Path) -> Vec<(PathBuf, Entry)> {
    if media_gate::sealed(media) {
        return Vec::new();
    }
    list_any(media)
}

/// Every send kept, also for a closed account: only the erasure of a
/// removed account reads them so (to cancel their prepares).
pub(super) fn list_for_erasure(media: &Path) -> Vec<(PathBuf, Entry)> {
    list_any(media)
}

fn list_any(media: &Path) -> Vec<(PathBuf, Entry)> {
    let Ok(entries) = std::fs::read_dir(media.join("outbox")) else { return Vec::new() };
    let mut kept = Vec::new();
    for entry in entries.flatten().take(MAX_ENTRIES) {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let dir = entry.path();
        if dir.join(OLD_FILE).exists() {
            erase(&dir);
            continue;
        }
        if let Some(loaded) = load_any(&dir) {
            kept.push((dir, loaded));
        }
    }
    kept.sort_by(|a, b| a.1.operation.cmp(&b.1.operation));
    kept
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Loads and writes of entries, by folder (a test counter).
    static TOUCHED: parking_lot::Mutex<Vec<PathBuf>> = parking_lot::const_mutex(Vec::new());

    pub(in super::super) fn touched(dir: &Path) {
        TOUCHED.lock().push(dir.to_path_buf());
    }

    /// How many loads and writes touched entries under `media`.
    pub(in super::super) fn touches(media: &Path) -> usize {
        TOUCHED.lock().iter().filter(|dir| dir.starts_with(media)).count()
    }

    #[test]
    fn sealed_store_refuses_load_outside_unlock() {
        let media = dir("sealed");
        let dir = folder(&media, "op");
        let job = job(&media);
        save(&dir, &Entry::of(&job, &[None, None])).expect("open: written");
        media_gate::seal(&media);
        let before = touches(&media);
        assert!(save(&dir, &Entry::of(&job, &[None, None])).is_err(), "a typed refusal");
        assert!(load(&dir).is_none() && list(&media).is_empty());
        assert_eq!(touches(&media), before, "nothing loaded or written");
        assert_eq!(list_for_erasure(&media).len(), 1, "the erasure still reads it");
        media_gate::unseal(&media);
        assert!(save(&dir, &Entry::of(&job, &[None, None])).is_ok(), "after the open");
        let _ = std::fs::remove_dir_all(&media);
    }
    use crate::importer::ThumbnailOut;
    use crate::plan::media::SendItem;
    use ramflux_desktop_core::ContextId;

    const CAPTION: &str = "CAPTION-MARKER-7";
    const CONVERSATION: &str = "CONV-MARKER-7";
    const NAME: &str = "holiday-at-home-ORIGINAL.png";

    fn job(media: &Path) -> SendJob {
        SendJob {
            message: "desk-msg-1".to_owned(),
            context: ContextId::new(CONVERSATION),
            group: Some("GROUP-MARKER-7".to_owned()),
            items: vec![
                SendItem {
                    object: ObjectId::new("desk-msg-1#0"),
                    source: media.join(NAME),
                    name: NAME.to_owned(),
                    mime: "image/png".to_owned(),
                    size: 10,
                    kind: MediaKind::Image,
                },
                SendItem {
                    object: ObjectId::new("desk-msg-1#1"),
                    source: media.join("report.pdf"),
                    name: "report.pdf".to_owned(),
                    mime: "application/pdf".to_owned(),
                    size: 3,
                    kind: MediaKind::File,
                },
            ],
            caption: CAPTION.to_owned(),
            as_media: true,
            operation: "desk-media-1".to_owned(),
        }
    }

    fn dir(tag: &str) -> PathBuf {
        let media = std::env::temp_dir().join(format!("rf-outbox-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&media);
        media
    }

    fn prepared(dir: &Path) -> Vec<Prepared> {
        let copy = dir.join("0.jpg");
        std::fs::write(&copy, b"0123456789").expect("copy");
        vec![
            Prepared {
                path: copy,
                name: "IMG_1.jpg".to_owned(),
                mime: "image/jpeg".to_owned(),
                size: 10,
                kind: MediaKind::Image,
                facts: MediaFacts { width: Some(4), height: Some(3), ..MediaFacts::default() },
                thumbnail: Some(ThumbnailOut {
                    mime: "image/jpeg",
                    width: 4,
                    height: 3,
                    bytes: b"THUMB-MARKER-7".to_vec(),
                }),
            },
            Prepared {
                path: dir.join("..").join("report.pdf"),
                name: "report.pdf".to_owned(),
                mime: "application/pdf".to_owned(),
                size: 3,
                kind: MediaKind::File,
                facts: MediaFacts::default(),
                thumbnail: None,
            },
        ]
    }

    /// Every byte under `root`, concatenated.
    fn all_bytes(root: &Path) -> Vec<u8> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(path) = stack.pop() {
            if path.is_dir() {
                for entry in std::fs::read_dir(&path).expect("dir").flatten() {
                    stack.push(entry.path());
                }
            } else if let Ok(bytes) = std::fs::read(&path) {
                out.extend(bytes);
            }
        }
        out
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn the_entry_keeps_no_caption_conversation_thumbnail_or_name_on_disk() {
        let media = dir("content");
        let job = job(&media);
        let dir = folder(&media, &job.operation);
        crate::importer::private_folder(&dir).expect("dir");
        let prepare = Some(Prepare { id: "p-1".to_owned(), generation: 2 });
        let mut entry = Entry::of(&job, &[prepare.clone(), None]);
        entry.user_paused = true;
        entry.set_prepared(&dir, &prepared(&dir));
        save(&dir, &entry).expect("save");
        let bytes = all_bytes(&media);
        for marker in [CAPTION, CONVERSATION, "GROUP-MARKER-7", NAME, "IMG_1", "THUMB-MARKER-7"] {
            assert!(!contains(&bytes, marker.as_bytes()), "{marker} is on disk");
        }
        let base64 = ramflux_protocol::encode_base64url(b"THUMB-MARKER-7");
        assert!(!contains(&bytes, base64.as_bytes()), "a thumbnail is on disk");
        let listed = list(&media);
        assert_eq!(listed.len(), 1);
        let (_, back) = &listed[0];
        assert!(back.user_paused && !back.deleting);
        assert_eq!(back.prepares(), vec![prepare, None]);
        assert_eq!(back.items[0].copy_ext.as_deref(), Some("jpg"));
        assert_eq!(back.items[1].copy_ext, None, "a file sent as a file has no copy");
        assert_eq!(back.items[1].source.as_deref(), Some(media.join("report.pdf").as_path()));
        assert_eq!(back.items[0].source, None, "a picture keeps no path of the user's file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |p: &Path| std::fs::metadata(p).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode(&dir), 0o700);
            assert_eq!(mode(&dir.join(FILE)), 0o600);
        }
        rename(&media, &job.operation, "desk-media-2");
        assert!(!dir.exists());
        let (_, moved) = list(&media).pop().expect("moved");
        assert_eq!(moved.prepares(), vec![None, None], "a new operation holds no prepare");
        erase(&folder(&media, "desk-media-2"));
        assert!(list(&media).is_empty());
        let _ = std::fs::remove_dir_all(&media);
    }

    #[test]
    fn a_copy_path_is_rebuilt_and_a_link_or_unknown_extension_is_refused() {
        let media = dir("copy");
        let dir = folder(&media, "op");
        crate::importer::private_folder(&dir).expect("dir");
        std::fs::write(dir.join("0.jpg"), b"x").expect("copy");
        assert_eq!(copy(&dir, 0, "jpg"), Some(dir.join("0.jpg")));
        assert_eq!(copy(&dir, 0, "../../etc/passwd"), None, "only listed extensions");
        assert_eq!(copy(&dir, 1, "jpg"), None, "a missing copy");
        #[cfg(unix)]
        {
            let elsewhere = media.join("elsewhere.png");
            std::fs::write(&elsewhere, b"y").expect("elsewhere");
            std::os::unix::fs::symlink(&elsewhere, dir.join("1.png")).expect("link");
            assert_eq!(copy(&dir, 1, "png"), None, "a link is never the copy");
        }
        let _ = std::fs::remove_dir_all(&media);
    }

    #[test]
    fn an_entry_of_the_earlier_format_is_deleted_unread() {
        let media = dir("old");
        let dir = folder(&media, "op");
        crate::importer::private_folder(&dir).expect("dir");
        std::fs::write(dir.join(OLD_FILE), br#"{"version":1,"caption":"CAPTION-MARKER-7"}"#)
            .expect("old");
        assert!(list(&media).is_empty());
        assert!(!dir.exists(), "the old entry and its folder are gone");
        let _ = std::fs::remove_dir_all(&media);
    }

    #[test]
    fn nothing_is_written_while_the_media_folder_is_being_erased() {
        let media = dir("erasing");
        let job = job(&media);
        let dir = folder(&media, &job.operation);
        media_gate::begin_erasure(&media);
        assert!(save(&dir, &Entry::of(&job, &[None, None])).is_err());
        assert!(!dir.exists(), "the folder is not even created");
        media_gate::end_erasure(&media);
        assert!(save(&dir, &Entry::of(&job, &[None, None])).is_ok());
        let _ = std::fs::remove_dir_all(&media);
    }
}
