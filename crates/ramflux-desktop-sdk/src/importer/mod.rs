// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! The media importer: what a chosen file is, and what goes to the daemon
//! for it.
//!
//! | kind | sent as | facts on finish | thumbnail |
//! |---|---|---|---|
//! | still image (≤ 100 MP, ≤ 50 MB) | re-encoded: long edge ≤ 2,560 px, JPEG quality 82 (PNG when the source has alpha), orientation applied, no metadata, a generated name | width, height, `animated: false` | ≤ 320 px JPEG ≤ 16 KiB |
//! | animated image (GIF, WebP, APNG; ≤ 15 MB) | its own bytes | width, height, `animated: true` | from the first frame |
//! | video (MP4 or QuickTime, ≤ 200 MB) | its own bytes as `video/*` (no transcode) | width, height, duration from the header | none (no poster) |
//! | anything else, or over its kind's cap | its own bytes as a file (≤ 2 GiB) | none | none |
//!
//! A re-encoded image is written into the send's outbox folder only (owner
//! only); the source file is never changed and its name never leaves this
//! device for a re-encoded image. The work is CPU-bound: the bridge runs it
//! off its own task and can cancel it between steps.

mod mp4;
mod still;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use ramflux_desktop_core::{MediaFacts, MediaKind};

pub use mp4::{Mp4Header, read_header};

/// The largest file the desktop sends, in bytes (2 GiB).
pub const FILE_LIMIT: u64 = 2 * 1024 * 1024 * 1024;
/// The largest video sent as a video (larger ones go as a file).
pub const VIDEO_LIMIT: u64 = 200 * 1024 * 1024;
/// The largest animated image kept as one (larger ones go as a file).
pub const ANIMATED_LIMIT: u64 = 15 * 1024 * 1024;
/// The largest still image source re-encoded (larger ones go as a file).
pub const IMAGE_SOURCE_LIMIT: u64 = 50 * 1024 * 1024;
/// The most pixels of a still image source re-encoded.
pub const IMAGE_SOURCE_PIXELS: u64 = 100_000_000;
/// The longest edge of a re-encoded image, in pixels.
pub const IMAGE_EDGE: u32 = 2_560;
/// The JPEG quality of a re-encoded image.
pub const IMAGE_QUALITY: u8 = 82;
/// The longest edge of a thumbnail, in pixels.
pub const THUMBNAIL_EDGE: u32 = 320;
/// The most bytes of one thumbnail.
pub const THUMBNAIL_BYTES: usize = 16_384;
/// The thumbnail budget of one message before the daemon publishes its
/// own (`attachment.limits`).
pub const THUMBNAIL_BUDGET: usize = 96 * 1024;
/// The most files in one message.
pub const ALBUM_LIMIT: usize = 16;

/// Why a file could not be prepared.
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    /// The file could not be read or the outbox written.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// The work was cancelled.
    #[error("cancelled")]
    Cancelled,
}

/// A thumbnail for `attachment.prepare.finish`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThumbnailOut {
    /// Always `image/jpeg`.
    pub mime: &'static str,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// The encoded bytes (≤ 16 KiB).
    pub bytes: Vec<u8>,
}

/// One file as it goes to the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    /// The bytes to stream: the source, or the re-encoded copy in the outbox.
    pub path: PathBuf,
    /// The name recipients see.
    pub name: String,
    /// The media type.
    pub mime: String,
    /// The size of `path`, in bytes.
    pub size: u64,
    /// How it is shown.
    pub kind: MediaKind,
    /// Its declared facts.
    pub facts: MediaFacts,
    /// Its thumbnail, when one was made.
    pub thumbnail: Option<ThumbnailOut>,
}

/// What a file is, from its first bytes, then its extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sniffed {
    /// The media type.
    pub mime: &'static str,
    /// The kind it would be sent as, before the caps.
    pub kind: MediaKind,
}

/// Sniffs the file at `path` (its first bytes, then its extension).
///
/// # Errors
///
/// The file cannot be opened or read.
pub fn sniff(path: &Path) -> std::io::Result<Sniffed> {
    let mut file = std::fs::File::open(path)?;
    let mut header = [0_u8; 64];
    let read = read_up_to(&mut file, &mut header)?;
    Ok(sniff_bytes(&header[..read], path))
}

fn read_up_to(file: &mut std::fs::File, buffer: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match std::io::Read::read(file, &mut buffer[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

fn sniff_bytes(header: &[u8], path: &Path) -> Sniffed {
    let image = |mime| Sniffed { mime, kind: MediaKind::Image };
    if header.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return image("image/jpeg");
    }
    if header.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        return image("image/png");
    }
    if header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a") {
        return image("image/gif");
    }
    if header.starts_with(b"RIFF") && header.get(8..12) == Some(b"WEBP".as_slice()) {
        return image("image/webp");
    }
    if header.starts_with(b"BM") && header.len() >= 26 {
        return image("image/bmp");
    }
    if header.get(4..8) == Some(b"ftyp".as_slice()) {
        let brand = header.get(8..12).unwrap_or_default();
        let mime = if brand == b"qt  " { "video/quicktime" } else { "video/mp4" };
        // HEIF/AVIF stills share the box layout; they go as files.
        if matches!(brand, b"heic" | b"heix" | b"mif1" | b"msf1" | b"avif" | b"avis") {
            return Sniffed { mime: "application/octet-stream", kind: MediaKind::File };
        }
        return Sniffed { mime, kind: MediaKind::Video };
    }
    if header.starts_with(b"%PDF-") {
        return Sniffed { mime: "application/pdf", kind: MediaKind::File };
    }
    let extension =
        path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).unwrap_or_default();
    let mime = match extension.as_str() {
        "txt" | "log" => "text/plain",
        "md" => "text/markdown",
        "csv" => "text/csv",
        "json" => "application/json",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    };
    Sniffed { mime, kind: MediaKind::File }
}

/// What the local clock says, for the generated name of a re-encoded image
/// (`IMG_20261129_181530`).
pub fn generated_stem() -> String {
    chrono::Local::now().format("IMG_%Y%m%d_%H%M%S").to_string()
}

/// Where a re-encoded copy goes: the send's outbox folder, the item's
/// index in the send, and the generated name's stem.
#[derive(Debug, Clone, Copy)]
pub struct Target<'a> {
    /// The send's outbox folder.
    pub outbox: &'a Path,
    /// The item's index in the send.
    pub index: usize,
    /// The generated name of a re-encoded image, without extension.
    pub stem: &'a str,
}

/// Prepares the file at `source` (chosen as `name`) for `target`.
/// `as_media` is false for a file sent as a file (exact bytes whatever it
/// is).
///
/// # Errors
///
/// The source cannot be read, the outbox cannot be written, or `cancel` was
/// set.
pub fn prepare(
    source: &Path,
    name: &str,
    as_media: bool,
    target: Target<'_>,
    cancel: &AtomicBool,
) -> Result<Prepared, ImportError> {
    let size = std::fs::metadata(source)?.len();
    let sniffed = sniff(source)?;
    let as_file = |mime: &str| Prepared {
        path: source.to_path_buf(),
        name: name.to_owned(),
        mime: mime.to_owned(),
        size,
        kind: MediaKind::File,
        facts: MediaFacts::default(),
        thumbnail: None,
    };
    if !as_media {
        return Ok(as_file(sniffed.mime));
    }
    check(cancel)?;
    match sniffed.kind {
        MediaKind::Video if size <= VIDEO_LIMIT => {
            let header = read_header(source).ok();
            let facts = MediaFacts {
                width: header.and_then(|h| h.width),
                height: header.and_then(|h| h.height),
                duration_ms: header.and_then(|h| h.duration_ms),
                animated: None,
            };
            Ok(Prepared {
                path: source.to_path_buf(),
                name: name.to_owned(),
                mime: sniffed.mime.to_owned(),
                size,
                kind: MediaKind::Video,
                facts,
                thumbnail: None,
            })
        }
        MediaKind::Image => {
            let animated = still::is_animated(source, sniffed.mime);
            if animated {
                if size > ANIMATED_LIMIT {
                    return Ok(as_file(sniffed.mime));
                }
                let first = still::first_frame(source, sniffed.mime, cancel)?;
                check(cancel)?;
                return Ok(Prepared {
                    path: source.to_path_buf(),
                    name: name.to_owned(),
                    mime: sniffed.mime.to_owned(),
                    size,
                    kind: MediaKind::Animated,
                    facts: MediaFacts {
                        width: first.as_ref().map(image::DynamicImage::width),
                        height: first.as_ref().map(image::DynamicImage::height),
                        duration_ms: None,
                        animated: Some(true),
                    },
                    thumbnail: first.as_ref().and_then(still::thumbnail),
                });
            }
            if size > IMAGE_SOURCE_LIMIT {
                return Ok(as_file(sniffed.mime));
            }
            match still::reencode(source, target.outbox, target.index, target.stem, cancel)? {
                Some(encoded) => Ok(encoded),
                // Too many pixels or not decodable: its own bytes, as a file.
                None => Ok(as_file(sniffed.mime)),
            }
        }
        _ => Ok(as_file(sniffed.mime)),
    }
}

fn check(cancel: &AtomicBool) -> Result<(), ImportError> {
    if cancel.load(Ordering::Relaxed) { Err(ImportError::Cancelled) } else { Ok(()) }
}

/// Drops thumbnails, largest first, until their sum fits the message budget
/// (the fixed budget less the caption and 1,024 bytes per item).
pub fn fit_thumbnails(items: &mut [Prepared], caption: &str) {
    let overhead = caption.len().saturating_add(1_024 * items.len());
    let budget = THUMBNAIL_BUDGET.saturating_sub(overhead);
    loop {
        let total: usize =
            items.iter().filter_map(|i| i.thumbnail.as_ref()).map(|t| t.bytes.len()).sum();
        if total <= budget {
            return;
        }
        let Some(largest) = items
            .iter_mut()
            .filter(|i| i.thumbnail.is_some())
            .max_by_key(|i| i.thumbnail.as_ref().map_or(0, |t| t.bytes.len()))
        else {
            return;
        };
        largest.thumbnail = None;
    }
}

/// Creates `folder` (and its parents) owner-only.
///
/// # Errors
///
/// The folder cannot be created.
pub fn private_folder(folder: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)?;
    restrict(folder, 0o700);
    Ok(())
}

#[cfg(unix)]
pub(crate) fn restrict(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
pub(crate) fn restrict(_path: &Path, _mode: u32) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn thumb(len: usize) -> Option<ThumbnailOut> {
        Some(ThumbnailOut { mime: "image/jpeg", width: 1, height: 1, bytes: vec![0; len] })
    }

    fn item(len: usize) -> Prepared {
        Prepared {
            path: PathBuf::from("x"),
            name: "x".to_owned(),
            mime: "image/jpeg".to_owned(),
            size: 1,
            kind: MediaKind::Image,
            facts: MediaFacts::default(),
            thumbnail: thumb(len),
        }
    }

    #[test]
    fn files_are_told_apart_by_their_first_bytes() {
        let at = Path::new("anything.bin");
        assert_eq!(sniff_bytes(&[0xFF, 0xD8, 0xFF, 0xE0], at).mime, "image/jpeg");
        assert_eq!(sniff_bytes(b"GIF89a....", at).kind, MediaKind::Image);
        let mp4 = [0, 0, 0, 0x20, b'f', b't', b'y', b'p', b'i', b's', b'o', b'm'];
        assert_eq!(sniff_bytes(&mp4, at), Sniffed { mime: "video/mp4", kind: MediaKind::Video });
        let mov = [0, 0, 0, 0x14, b'f', b't', b'y', b'p', b'q', b't', b' ', b' '];
        assert_eq!(sniff_bytes(&mov, at).mime, "video/quicktime");
        let heic = [0, 0, 0, 0x18, b'f', b't', b'y', b'p', b'h', b'e', b'i', b'c'];
        assert_eq!(sniff_bytes(&heic, at).kind, MediaKind::File);
        assert_eq!(sniff_bytes(b"hello", Path::new("notes.txt")).mime, "text/plain");
        assert_eq!(sniff_bytes(b"hello", at).mime, "application/octet-stream");
    }

    #[test]
    fn thumbnails_over_the_budget_go_largest_first() {
        // 16 items: 96 KiB less 16 KiB of overhead leaves 80 KiB.
        let mut items: Vec<_> =
            (0..16).map(|i| item(if i == 3 { 16_000 } else { 6_000 })).collect();
        fit_thumbnails(&mut items, "");
        assert!(items[3].thumbnail.is_none(), "the largest went first");
        let kept: usize =
            items.iter().filter_map(|i| i.thumbnail.as_ref()).map(|t| t.bytes.len()).sum();
        assert!(kept <= THUMBNAIL_BUDGET - 16 * 1_024, "{kept}");
        let mut small = vec![item(10_000), item(10_000)];
        fit_thumbnails(&mut small, "caption");
        assert!(small.iter().all(|i| i.thumbnail.is_some()), "within budget nothing is dropped");
    }

    #[test]
    fn a_file_sent_as_a_file_keeps_its_bytes_and_name() {
        let dir = std::env::temp_dir().join(format!("rf-importer-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let source = dir.join("report.pdf");
        std::fs::write(&source, b"%PDF-1.7 body").expect("write");
        let never = AtomicBool::new(false);
        let target = Target { outbox: &dir, index: 0, stem: "IMG_x" };
        let prepared = prepare(&source, "report.pdf", true, target, &never).expect("prepared");
        assert_eq!(prepared.path, source);
        assert_eq!((prepared.mime.as_str(), prepared.kind), ("application/pdf", MediaKind::File));
        assert_eq!(prepared.facts, MediaFacts::default());
        let cancelled = AtomicBool::new(true);
        let gif = dir.join("a.gif");
        std::fs::write(&gif, b"GIF89a").expect("write");
        assert!(matches!(
            prepare(&gif, "a.gif", true, target, &cancelled),
            Err(ImportError::Cancelled)
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
