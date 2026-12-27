// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The media importer: what a chosen file is, and what goes to the daemon
//! for it.
//!
//! | kind | sent as | facts on finish | thumbnail |
//! |---|---|---|---|
//! | still image (≤ 100 MP, ≤ 50 MB) | re-encoded: long edge ≤ 2,560 px, JPEG quality 82 (PNG when the source has alpha), orientation applied, no metadata, a generated name | width, height, `animated: false` | ≤ 320 px JPEG ≤ 16 KiB |
//! | animated image (GIF, WebP, APNG; ≤ 15 MB) | its frames byte for byte through the allow-list cleaner (`clean`), a generated name | width, height, `animated: true` | from the first frame |
//! | animated image over 15 MB | the same cleaned copy, as its own file message after the album | none | none |
//! | video (MP4 or QuickTime, ≤ 200 MB) | a copy with its metadata, times and foreign tracks neutralised (`video`), a generated name (no transcode) | width, height (turned with the display matrix), duration | none (no poster) |
//! | a picture or video that cannot be cleaned (over its cap, undecodable, malformed, WebM, Matroska, AVI and the like) | never as media: the person chooses "Send as file" (its own bytes and name, its own message) or "Remove" | — | — |
//! | a file sent as a file | its own bytes and name (≤ 2 GiB) | none | none |
//!
//! Nothing that should be cleaned is ever sent as it is: when a clean fails
//! at send time the send is refused. Every copy is written into the send's
//! outbox folder only (owner only); the source file is never changed, and
//! its name never leaves this device for anything sent as media. The work
//! is CPU-bound: the bridge runs it off its own task and can cancel it
//! between steps. [`assess`] answers at pick time, with bounded reads, what
//! [`prepare`] will do, so the composer can show it before Send.
//!
//! Media received from others is checked in [`received`] before it is drawn
//! or handed to another app.

pub mod avatar;
mod clean;
mod mp4;
pub mod received;
mod still;
mod video;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use ramflux_desktop_core::{MediaFacts, MediaKind};

pub use clean::Format as AnimatedFormat;
pub use mp4::{Mp4Header, Playable, playable, read_header};

/// The largest file the desktop sends, in bytes (2 GiB).
pub const FILE_LIMIT: u64 = 2 * 1024 * 1024 * 1024;
/// The largest video sent as a video (a larger one is offered as a file).
pub const VIDEO_LIMIT: u64 = 200 * 1024 * 1024;
/// The largest animated image sent in an album (a larger one is cleaned and
/// sent as its own file after the album).
pub const ANIMATED_LIMIT: u64 = 15 * 1024 * 1024;
/// The largest still image source re-encoded (a larger one is offered as a
/// file).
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

/// The refusal shown when a picture or video that must be cleaned cannot be
/// at send time (the send is refused, nothing leaves).
pub const NOT_CLEANED_REASON: &str = "backend.media.not_cleaned";

/// Why a picture or video is not sent as media.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotCleaned {
    /// A still or animated picture.
    Picture,
    /// A video.
    Video,
}

/// What sending a chosen file as media will do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Assessment {
    /// Cleaned and sent in the album as this kind.
    Media(MediaKind),
    /// An animated picture over [`ANIMATED_LIMIT`]: cleaned, then sent as
    /// its own file message after the album.
    AnimatedAsFile,
    /// Cannot be cleaned: never sent as media (the person may send the
    /// original as a file, or remove it).
    NotCleaned(NotCleaned),
    /// Not a picture or a video at all.
    File,
}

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
    /// `image/jpeg` for normal photos, or `image/webp` for pre-baked transparent stickers.
    pub mime: &'static str,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// The encoded bytes (≤ 16 KiB).
    pub bytes: Vec<u8>,
}

/// Pre-baked static WebP sticker bytes and inline thumbnail that bypass photo re-encoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrebakedSticker {
    /// Static RGBA WebP main payload (`<= 512 KiB`).
    pub bytes: Vec<u8>,
    /// Static RGBA WebP inline thumbnail (`<= 16 KiB`).
    pub thumb_bytes: Vec<u8>,
    /// Main image width in pixels.
    pub width: u32,
    /// Main image height in pixels.
    pub height: u32,
    /// Inline thumbnail width in pixels.
    pub thumb_width: u32,
    /// Inline thumbnail height in pixels.
    pub thumb_height: u32,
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
    let mut header = [0_u8; 192];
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
    // Video containers the cleaner cannot read: shown as videos that cannot
    // be cleaned, never sent as media.
    if header.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return Sniffed { mime: "video/webm", kind: MediaKind::Video };
    }
    if header.starts_with(b"RIFF") && header.get(8..12) == Some(b"AVI ".as_slice()) {
        return Sniffed { mime: "video/x-msvideo", kind: MediaKind::Video };
    }
    if header.starts_with(b"FLV\x01") {
        return Sniffed { mime: "video/x-flv", kind: MediaKind::Video };
    }
    if header.starts_with(&[0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11]) {
        return Sniffed { mime: "video/x-ms-asf", kind: MediaKind::Video };
    }
    if header.first() == Some(&0x47) && header.get(188) == Some(&0x47) {
        return Sniffed { mime: "video/mp2t", kind: MediaKind::Video };
    }
    if header.starts_with(b"OggS") {
        if header.get(28..36) == Some(b"OpusHead".as_slice()) {
            return Sniffed { mime: "audio/ogg", kind: MediaKind::File };
        }
        return Sniffed { mime: "video/ogg", kind: MediaKind::Video };
    }
    if header.get(4..8) == Some(b"ftyp".as_slice()) {
        let brand = header.get(8..12).unwrap_or_default();
        if matches!(brand, b"M4A " | b"M4B ") {
            return Sniffed { mime: "audio/mp4", kind: MediaKind::File };
        }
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

/// Whether a sniffed video is ISO base media, which the cleaner reads.
fn iso_video(sniffed: Sniffed) -> bool {
    matches!(sniffed.mime, "video/mp4" | "video/quicktime")
}

/// The generated name of a video from an image stem (`VID_…`).
fn video_stem(stem: &str) -> String {
    match stem.strip_prefix("IMG_") {
        Some(rest) => format!("VID_{rest}"),
        None => format!("VID_{stem}"),
    }
}

/// Whether the still picture at `path` decodes within the caps, from its
/// header only.
fn still_fits(path: &Path) -> bool {
    still::header_size(path)
        .is_some_and(|(width, height)| u64::from(width) * u64::from(height) <= IMAGE_SOURCE_PIXELS)
}

/// What sending the file at `path` as media will do, from bounded reads
/// (headers, the video walk, the cleaner's dry run for an animated picture
/// within its cap): the composer shows it before Send.
///
/// # Errors
///
/// The file cannot be opened or read.
pub fn assess(path: &Path) -> std::io::Result<Assessment> {
    let size = std::fs::metadata(path)?.len();
    let sniffed = sniff(path)?;
    let picture = Assessment::NotCleaned(NotCleaned::Picture);
    let video = Assessment::NotCleaned(NotCleaned::Video);
    Ok(match sniffed.kind {
        MediaKind::Video if !iso_video(sniffed) || size > VIDEO_LIMIT => video,
        MediaKind::Video => match video::check(path) {
            Ok(()) => Assessment::Media(MediaKind::Video),
            Err(video::VideoError::Io(error)) => return Err(error),
            Err(video::VideoError::NotCleanable(_) | video::VideoError::Cancelled) => video,
        },
        MediaKind::Image | MediaKind::Animated if still::is_animated(path, sniffed.mime) => {
            let Some(format) = clean::Format::of(sniffed.mime) else { return Ok(picture) };
            if size > ANIMATED_LIMIT {
                return Ok(Assessment::AnimatedAsFile);
            }
            match clean::check(format, path) {
                Ok(_) => Assessment::Media(MediaKind::Animated),
                Err(clean::CleanError::Io(error)) => return Err(error),
                Err(clean::CleanError::NotCleanable(_) | clean::CleanError::Cancelled) => picture,
            }
        }
        MediaKind::Image | MediaKind::Animated if size > IMAGE_SOURCE_LIMIT => picture,
        MediaKind::Image | MediaKind::Animated if !still_fits(path) => picture,
        MediaKind::Image | MediaKind::Animated => Assessment::Media(MediaKind::Image),
        MediaKind::File => Assessment::File,
    })
}

fn not_cleaned() -> ImportError {
    ImportError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, NOT_CLEANED_REASON))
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
    check_target(target.outbox, cancel)?;
    let result = prepare_media(source, size, sniffed, target, cancel);
    // A copy written while the account closed, began to be removed, or the
    // send was cancelled is not kept.
    if let Err(ImportError::Cancelled) = check_target(target.outbox, cancel) {
        if let Ok(prepared) = &result
            && prepared.path.starts_with(target.outbox)
        {
            let _ = std::fs::remove_file(&prepared.path);
        }
        if crate::bridge::media_gate::erasing(target.outbox) {
            let _ = std::fs::remove_dir_all(target.outbox);
        }
        return Err(ImportError::Cancelled);
    }
    result
}

/// Stages a pre-baked static RGBA WebP sticker directly into the outbox
/// without calling `still::reencode`, preserving its alpha channel, `image/webp`
/// MIME type, `rf-sticker-*` filename, dimensions, and pre-baked `image/webp`
/// inline thumbnail verbatim.
///
/// # Errors
///
/// The outbox cannot be written, or `cancel` was set.
pub fn prepare_sticker(
    sticker: &PrebakedSticker,
    name: &str,
    target: Target<'_>,
    cancel: &AtomicBool,
) -> Result<Prepared, ImportError> {
    check_target(target.outbox, cancel)?;
    private_folder(target.outbox)?;
    let path = target.outbox.join(format!("{}.webp", target.index));
    std::fs::write(&path, &sticker.bytes)?;
    restrict(&path, 0o600);
    if let Err(ImportError::Cancelled) = check_target(target.outbox, cancel) {
        let _ = std::fs::remove_file(&path);
        if crate::bridge::media_gate::erasing(target.outbox) {
            let _ = std::fs::remove_dir_all(target.outbox);
        }
        return Err(ImportError::Cancelled);
    }
    Ok(Prepared {
        path,
        name: name.to_owned(),
        mime: "image/webp".to_owned(),
        size: u64::try_from(sticker.bytes.len()).unwrap_or(u64::MAX),
        kind: MediaKind::Image,
        facts: MediaFacts {
            width: Some(sticker.width),
            height: Some(sticker.height),
            duration_ms: None,
            animated: Some(false),
        },
        thumbnail: Some(ThumbnailOut {
            mime: "image/webp",
            width: sticker.thumb_width,
            height: sticker.thumb_height,
            bytes: sticker.thumb_bytes.clone(),
        }),
    })
}

/// Copies a recorded voice message (`.m4a` or `.ogg`) into an owner-only outbox
/// slot without photo/video re-encoding.
///
/// # Errors
///
/// The source file cannot be read, the outbox cannot be written, or `cancel`
/// was set.
pub fn prepare_voice_note(
    source: &Path,
    mime_type: &str,
    duration_ms: u64,
    name: &str,
    target: Target<'_>,
    cancel: &AtomicBool,
) -> Result<Prepared, ImportError> {
    check_target(target.outbox, cancel)?;
    private_folder(target.outbox)?;
    let lower = mime_type.trim().to_ascii_lowercase();
    let ext = if lower.contains("ogg") || lower.contains("opus") { "ogg" } else { "m4a" };
    let path = target.outbox.join(format!("{}.{ext}", target.index));
    let bytes = std::fs::read(source)?;
    std::fs::write(&path, &bytes)?;
    restrict(&path, 0o600);
    // Once the voice recording is safely stored in the private `0600` outbox,
    // immediately unlink the temporary staging clip (and remove its empty
    // `ramflux-voice-rec-*` staging directory) so plaintext audio never lingers
    // in the OS temp folder.
    let _ = std::fs::remove_file(source);
    if let Some(parent) = source.parent()
        && parent
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("ramflux-voice-rec-"))
    {
        let _ = std::fs::remove_dir(parent);
    }
    if let Err(ImportError::Cancelled) = check_target(target.outbox, cancel) {
        let _ = std::fs::remove_file(&path);
        if crate::bridge::media_gate::erasing(target.outbox) {
            let _ = std::fs::remove_dir_all(target.outbox);
        }
        return Err(ImportError::Cancelled);
    }
    Ok(Prepared {
        path,
        name: name.to_owned(),
        mime: mime_type.to_owned(),
        size: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        kind: MediaKind::File,
        facts: MediaFacts {
            width: None,
            height: None,
            duration_ms: Some(duration_ms),
            animated: None,
        },
        thumbnail: None,
    })
}

fn prepare_media(
    source: &Path,
    size: u64,
    sniffed: Sniffed,
    target: Target<'_>,
    cancel: &AtomicBool,
) -> Result<Prepared, ImportError> {
    match sniffed.kind {
        MediaKind::Video if iso_video(sniffed) && size <= VIDEO_LIMIT => {
            let extension = if sniffed.mime == "video/quicktime" { "mov" } else { "mp4" };
            let path = match video::clean(source, target.outbox, target.index, extension, cancel) {
                Ok(path) => path,
                Err(video::VideoError::Cancelled) => return Err(ImportError::Cancelled),
                Err(video::VideoError::Io(error)) => return Err(ImportError::Io(error)),
                Err(video::VideoError::NotCleanable(_)) => return Err(not_cleaned()),
            };
            check(cancel)?;
            let header = read_header(&path).ok();
            let size = std::fs::metadata(&path)?.len();
            Ok(Prepared {
                path,
                name: format!("{}.{extension}", video_stem(target.stem)),
                mime: sniffed.mime.to_owned(),
                size,
                kind: MediaKind::Video,
                facts: MediaFacts {
                    width: header.and_then(|h| h.width),
                    height: header.and_then(|h| h.height),
                    duration_ms: header.and_then(|h| h.duration_ms),
                    animated: None,
                },
                thumbnail: None,
            })
        }
        MediaKind::Image if still::is_animated(source, sniffed.mime) => {
            let format = clean::Format::of(sniffed.mime).ok_or_else(not_cleaned)?;
            let (path, _) = match clean::clean(format, source, target.outbox, target.index, cancel)
            {
                Ok(done) => done,
                Err(clean::CleanError::Cancelled) => return Err(ImportError::Cancelled),
                Err(clean::CleanError::Io(error)) => return Err(ImportError::Io(error)),
                Err(clean::CleanError::NotCleanable(_)) => return Err(not_cleaned()),
            };
            check(cancel)?;
            let cleaned_size = std::fs::metadata(&path)?.len();
            let name = format!("{}.{}", target.stem, format.extension());
            // Over the album cap: the cleaned copy goes as its own file.
            if size > ANIMATED_LIMIT {
                return Ok(Prepared {
                    path,
                    name,
                    mime: sniffed.mime.to_owned(),
                    size: cleaned_size,
                    kind: MediaKind::File,
                    facts: MediaFacts::default(),
                    thumbnail: None,
                });
            }
            let first = still::first_frame(&path, sniffed.mime, cancel)?;
            check(cancel)?;
            Ok(Prepared {
                path,
                name,
                mime: sniffed.mime.to_owned(),
                size: cleaned_size,
                kind: MediaKind::Animated,
                facts: MediaFacts {
                    width: first.as_ref().map(image::DynamicImage::width),
                    height: first.as_ref().map(image::DynamicImage::height),
                    duration_ms: None,
                    animated: Some(true),
                },
                thumbnail: first.as_ref().and_then(still::thumbnail),
            })
        }
        MediaKind::Image if size <= IMAGE_SOURCE_LIMIT => {
            still::reencode(source, target.outbox, target.index, target.stem, cancel)?
                .ok_or_else(not_cleaned)
        }
        // Over its cap, not ISO base media, or not a picture or a video:
        // never sent as it is in place of a cleaned copy.
        _ => Err(not_cleaned()),
    }
}

fn check(cancel: &AtomicBool) -> Result<(), ImportError> {
    if cancel.load(Ordering::Relaxed) { Err(ImportError::Cancelled) } else { Ok(()) }
}

/// `cancel` is set, or the outbox is in a media folder that is sealed or
/// being erased.
fn check_target(outbox: &Path, cancel: &AtomicBool) -> Result<(), ImportError> {
    check(cancel)?;
    if closed(outbox) { Err(ImportError::Cancelled) } else { Ok(()) }
}

/// Whether `path` is in a media folder that is sealed (its account closed)
/// or being erased (its account being removed).
fn closed(path: &Path) -> bool {
    crate::bridge::media_gate::sealed(path) || crate::bridge::media_gate::erasing(path)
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

/// Creates `folder` (and its parents) owner-only. A folder in an account's
/// media folder that is sealed or being erased is refused; when that
/// happens while it is created, what was created is removed again.
///
/// # Errors
///
/// The folder cannot be created, or it is refused.
pub fn private_folder(folder: &Path) -> std::io::Result<()> {
    let refused = || std::io::Error::other("the media folder is closed");
    if closed(folder) {
        return Err(refused());
    }
    let created = folder.ancestors().take_while(|path| !path.exists()).last().map(Path::to_owned);
    std::fs::create_dir_all(folder)?;
    restrict(folder, 0o700);
    if closed(folder) {
        if let Some(created) = created {
            let _ = std::fs::remove_dir_all(created);
        }
        return Err(refused());
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn restrict(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
pub(crate) fn restrict(_path: &Path, _mode: u32) {}

/// A small playable MP4 (tests elsewhere in the crate).
#[cfg(test)]
pub(crate) fn sample_video() -> Vec<u8> {
    mp4::tests::sample_mp4(3, 640, 360)
}

/// A camera-like MP4 carrying location, device and time metadata (tests
/// elsewhere in the crate).
#[cfg(test)]
pub(crate) fn camera_video() -> Vec<u8> {
    video::tests::camera_mp4(0)
}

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

    fn dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rf-importer-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        dir
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn a_file_sent_as_a_file_keeps_its_bytes_and_name() {
        let dir = dir("file");
        let source = dir.join("report.pdf");
        std::fs::write(&source, b"%PDF-1.7 body").expect("write");
        let never = AtomicBool::new(false);
        let target = Target { outbox: &dir, index: 0, stem: "IMG_x" };
        let prepared = prepare(&source, "report.pdf", false, target, &never).expect("prepared");
        assert_eq!(prepared.path, source);
        assert_eq!(prepared.name, "report.pdf");
        assert_eq!((prepared.mime.as_str(), prepared.kind), ("application/pdf", MediaKind::File));
        assert_eq!(prepared.facts, MediaFacts::default());
        // Asked as media, it is never sent as it is.
        assert!(prepare(&source, "report.pdf", true, target, &never).is_err());
        let cancelled = AtomicBool::new(true);
        let gif = dir.join("a.gif");
        std::fs::write(&gif, b"GIF89a").expect("write");
        assert!(matches!(
            prepare(&gif, "a.gif", true, target, &cancelled),
            Err(ImportError::Cancelled)
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn other_video_containers_are_videos_that_cannot_be_cleaned() {
        let at = Path::new("clip.bin");
        let webm = [0x1A, 0x45, 0xDF, 0xA3, 0x9F];
        assert_eq!(sniff_bytes(&webm, at).kind, MediaKind::Video);
        assert_eq!(sniff_bytes(b"RIFF\0\0\0\0AVI LIST", at).mime, "video/x-msvideo");
        assert_eq!(sniff_bytes(b"OggS\0\x02", at).mime, "video/ogg");
        let dir = dir("containers");
        for (name, bytes) in
            [("a.webm", webm.to_vec()), ("a.avi", b"RIFF\0\0\0\0AVI LIST".to_vec())]
        {
            let path = dir.join(name);
            std::fs::write(&path, &bytes).expect("write");
            assert_eq!(assess(&path).expect("assess"), Assessment::NotCleaned(NotCleaned::Video));
            let never = AtomicBool::new(false);
            let target = Target { outbox: &dir.join("outbox"), index: 0, stem: "IMG_x" };
            assert!(prepare(&path, name, true, target, &never).is_err(), "{name}");
            assert!(
                !dir.join("outbox").exists()
                    || std::fs::read_dir(dir.join("outbox")).expect("dir").count() == 0
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_video_goes_as_a_cleaned_copy_under_a_generated_name() {
        let dir = dir("video");
        let source = dir.join("IMG_4031 at home.mp4");
        let bytes = video::tests::camera_mp4(0);
        std::fs::write(&source, &bytes).expect("write");
        assert_eq!(assess(&source).expect("assess"), Assessment::Media(MediaKind::Video));
        let never = AtomicBool::new(false);
        let outbox = dir.join("outbox");
        let target = Target { outbox: &outbox, index: 1, stem: "IMG_20261129_120000_2" };
        let prepared = prepare(&source, "IMG_4031 at home.mp4", true, target, &never).expect("ok");
        assert_eq!(prepared.name, "VID_20261129_120000_2.mp4");
        assert_eq!(prepared.path, outbox.join("1.mp4"));
        assert_eq!((prepared.kind, prepared.mime.as_str()), (MediaKind::Video, "video/mp4"));
        assert_eq!(prepared.facts.duration_ms, Some(10_000));
        assert_eq!((prepared.facts.width, prepared.facts.height), (Some(1_080), Some(1_920)));
        let out = std::fs::read(&prepared.path).expect("read");
        for marker in video::tests::MARKERS {
            assert!(!contains(&out, marker));
        }
        assert_eq!(std::fs::read(&source).expect("read"), bytes, "the source is unchanged");
        // Over the cap, it is offered as a file instead.
        let large = dir.join("large.mp4");
        let file = std::fs::File::create(&large).expect("create");
        file.set_len(VIDEO_LIMIT + 1).expect("length");
        drop(file);
        let mut head = std::fs::OpenOptions::new().write(true).open(&large).expect("open");
        std::io::Write::write_all(&mut head, &bytes[..32]).expect("write");
        drop(head);
        assert_eq!(assess(&large).expect("assess"), Assessment::NotCleaned(NotCleaned::Video));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn animated_pictures_are_cleaned_and_a_large_one_goes_as_its_own_file() {
        let dir = dir("animated");
        let gif = clean::tests::gif_with_metadata();
        let small = dir.join("party.gif");
        std::fs::write(&small, &gif).expect("write");
        assert_eq!(assess(&small).expect("assess"), Assessment::Media(MediaKind::Animated));
        let never = AtomicBool::new(false);
        let outbox = dir.join("outbox");
        let target = Target { outbox: &outbox, index: 0, stem: "IMG_20261129_120000" };
        let prepared = prepare(&small, "party.gif", true, target, &never).expect("ok");
        assert_eq!(prepared.name, "IMG_20261129_120000.gif");
        assert_eq!(prepared.kind, MediaKind::Animated);
        assert_eq!(prepared.facts.animated, Some(true));
        let out = std::fs::read(&prepared.path).expect("read");
        assert!(!contains(&out, b"XMP-MARKER") && !contains(&out, b"COMMENT-MARKER"));
        // Over 15 MB (bytes after the trailer): cleaned, then its own file.
        let mut big = gif.clone();
        big.resize(usize::try_from(ANIMATED_LIMIT).expect("fits") + 1, 0x58);
        let large = dir.join("large.gif");
        std::fs::write(&large, &big).expect("write");
        assert_eq!(assess(&large).expect("assess"), Assessment::AnimatedAsFile);
        let target = Target { outbox: &outbox, index: 2, stem: "IMG_20261129_120000" };
        let prepared = prepare(&large, "large.gif", true, target, &never).expect("ok");
        assert_eq!(
            (prepared.kind, prepared.name.as_str()),
            (MediaKind::File, "IMG_20261129_120000.gif")
        );
        let out = std::fs::read(&prepared.path).expect("read");
        assert!(!contains(&out, b"XMP-MARKER") && out.len() < gif.len());
        // A malformed animated picture cannot be cleaned.
        let broken = dir.join("broken.gif");
        std::fs::write(&broken, &gif[..gif.len() - 14]).expect("write");
        assert_eq!(assess(&broken).expect("assess"), Assessment::NotCleaned(NotCleaned::Picture));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_over_cap_or_undecodable_still_is_not_sent_as_a_picture() {
        let dir = dir("still");
        // A JPEG header followed by 50 MB of padding.
        let huge = dir.join("huge.jpg");
        let file = std::fs::File::create(&huge).expect("create");
        file.set_len(IMAGE_SOURCE_LIMIT + 1).expect("length");
        drop(file);
        let mut head = std::fs::OpenOptions::new().write(true).open(&huge).expect("open");
        std::io::Write::write_all(&mut head, &[0xFF, 0xD8, 0xFF, 0xE0]).expect("write");
        drop(head);
        assert_eq!(assess(&huge).expect("assess"), Assessment::NotCleaned(NotCleaned::Picture));
        let broken = dir.join("broken.jpg");
        std::fs::write(&broken, [0xFF, 0xD8, 0xFF, 0xE0, 0, 0x10, b'J', b'F']).expect("write");
        assert_eq!(assess(&broken).expect("assess"), Assessment::NotCleaned(NotCleaned::Picture));
        let never = AtomicBool::new(false);
        let target = Target { outbox: &dir.join("outbox"), index: 0, stem: "IMG_x" };
        for path in [&huge, &broken] {
            match prepare(path, "x.jpg", true, target, &never) {
                Err(ImportError::Io(error)) => assert_eq!(error.to_string(), NOT_CLEANED_REASON),
                other => panic!("{other:?}"),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every file under `folder` (none when it is gone).
    fn files_under(folder: &Path) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(folder) else { return Vec::new() };
        entries
            .flatten()
            .flat_map(|entry| {
                let path = entry.path();
                if path.is_dir() { files_under(&path) } else { vec![path] }
            })
            .collect()
    }

    #[test]
    fn removal_in_the_middle_of_an_album_leaves_nothing_in_the_media_folder() {
        use crate::bridge::media_gate;
        let dir = dir("album-removal");
        let media = dir.join("media").join("a");
        let outbox = media.join("outbox").join("op-1");
        let picture = dir.join("beach.jpg");
        image::RgbImage::from_pixel(32, 24, image::Rgb([200, 120, 40]))
            .save(&picture)
            .expect("picture");
        let video = dir.join("camera.mp4");
        std::fs::write(&video, camera_video()).expect("video");
        let never = AtomicBool::new(false);
        let target = |index| Target { outbox: &outbox, index, stem: "IMG_x" };
        // Item 0 is prepared, then the account is removed: its folder is
        // marked and erased.
        prepare(&picture, "beach.jpg", true, target(0), &never).expect("item 0");
        media_gate::begin_erasure(&media);
        std::fs::remove_dir_all(&media).expect("erased");
        // The importer goes on with the next items (not cancelled).
        for (index, source) in [(1, &video), (2, &picture)] {
            let result = prepare(source, "x", true, target(index), &never);
            assert!(matches!(result, Err(ImportError::Cancelled)), "item {index}: {result:?}");
        }
        assert!(private_folder(&outbox).is_err(), "the folder is not created again");
        let left = files_under(&media);
        media_gate::end_erasure(&media);
        assert!(left.is_empty(), "left in an erased folder: {left:?}");
        assert!(!media.exists(), "the media folder is not recreated");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prepare_sticker_preserves_webp_filename_and_thumbnail_verbatim() {
        let dir = dir("sticker");
        let outbox = dir.join("outbox");
        let mut main_webp = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut main_webp)
            .encode(&[0, 255, 0, 128].repeat(4 * 4), 4, 4, image::ExtendedColorType::Rgba8)
            .expect("encode main webp");
        let mut thumb_webp = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut thumb_webp)
            .encode(&[0, 255, 0, 128].repeat(2 * 2), 2, 2, image::ExtendedColorType::Rgba8)
            .expect("encode thumb webp");
        let sticker = PrebakedSticker {
            bytes: main_webp.clone(),
            thumb_bytes: thumb_webp.clone(),
            width: 256,
            height: 256,
            thumb_width: 192,
            thumb_height: 192,
        };
        let never = AtomicBool::new(false);
        let target = Target { outbox: &outbox, index: 0, stem: "IMG_ignored" };
        let prepared = prepare_sticker(&sticker, "rf-sticker-fluent3d-rofl.webp", target, &never)
            .expect("prepared sticker");
        assert_eq!(prepared.name, "rf-sticker-fluent3d-rofl.webp");
        assert_eq!(prepared.mime, "image/webp");
        assert_eq!(prepared.kind, MediaKind::Image);
        assert_eq!(prepared.size, main_webp.len() as u64);
        assert_eq!(prepared.facts.width, Some(256));
        assert_eq!(prepared.facts.height, Some(256));
        assert_eq!(prepared.facts.animated, Some(false));
        assert_eq!(std::fs::read(&prepared.path).expect("read outbox copy"), main_webp);
        let thumb = prepared.thumbnail.expect("sticker thumbnail");
        assert_eq!(thumb.mime, "image/webp");
        assert_eq!((thumb.width, thumb.height), (192, 192));
        assert_eq!(thumb.bytes, thumb_webp);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
