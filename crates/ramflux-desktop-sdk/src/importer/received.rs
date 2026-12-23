// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! What the desktop does with media it received from someone else, before
//! it draws or hands over a single byte.
//!
//! - **Inline thumbnails** are drawn only as JPEG or WebP stills of at most
//!   [`THUMBNAIL_BYTES`] encoded bytes whose own header says at most
//!   [`THUMBNAIL_SIDE`] × [`THUMBNAIL_SIDE`] pixels and the very size the
//!   sender declared. The header is read with a decoder under fixed limits
//!   before anything is drawn, so a small file claiming a huge picture
//!   never makes the renderer allocate it. PNG and animated WebP are
//!   refused.
//! - **Open** hands a downloaded file to another app only when its content
//!   checks out as an MP4 or QuickTime video (see `mp4::playable`); the
//!   sender's file name and declared type play no part. The file handed
//!   over is a hard link (or a copy) in the account's `open` folder, named
//!   from a hash of the account and the object, with the extension the
//!   content calls for. Those links go with the private copy and are
//!   cleared when the account's media folder is opened again.

use std::path::{Path, PathBuf};

use image::{ImageFormat, ImageReader, Limits};

use super::mp4::{self, Playable};

/// The longest side of a received thumbnail.
pub const THUMBNAIL_SIDE: u32 = 320;
/// The most encoded bytes of a received thumbnail.
pub const THUMBNAIL_BYTES: usize = 16_384;
/// The longest base64 text of a received thumbnail (16,384 bytes, padded).
pub const THUMBNAIL_TEXT: usize = THUMBNAIL_BYTES.div_ceil(3) * 4;
/// The memory the header read may use.
const HEADER_ALLOC: u64 = 2 * 1024 * 1024;
/// The folder of hand-over links in an account's media folder.
pub const OPEN_FOLDER: &str = "open";

/// The codec of a received thumbnail, when it is one the desktop draws.
fn still_codec(mime: &str, bytes: &[u8]) -> Option<ImageFormat> {
    match mime {
        "image/jpeg" if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) => Some(ImageFormat::Jpeg),
        "image/webp" => {
            if bytes.len() < 21 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
                return None;
            }
            match &bytes[12..16] {
                b"VP8 " | b"VP8L" => Some(ImageFormat::WebP),
                // An extended WebP with its animation flag is no still.
                b"VP8X" if bytes[20] & 0x02 == 0 => Some(ImageFormat::WebP),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Whether a received thumbnail of type `mime` (its decoded `bytes`) may be
/// drawn as `width` × `height`.
pub fn thumbnail_drawable(mime: &str, bytes: &[u8], width: u32, height: u32) -> bool {
    let side = 1..=THUMBNAIL_SIDE;
    if !side.contains(&width) || !side.contains(&height) {
        return false;
    }
    if bytes.is_empty() || bytes.len() > THUMBNAIL_BYTES {
        return false;
    }
    let Some(format) = still_codec(mime, bytes) else { return false };
    let mut limits = Limits::default();
    limits.max_image_width = Some(THUMBNAIL_SIDE);
    limits.max_image_height = Some(THUMBNAIL_SIDE);
    limits.max_alloc = Some(HEADER_ALLOC);
    let mut reader = ImageReader::with_format(std::io::Cursor::new(bytes), format);
    reader.limits(limits);
    reader.into_dimensions().is_ok_and(|found| found == (width, height))
}

/// Why a file is not handed to another app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum OpenRefusal {
    /// The private copy's path is not absolute, or not a plain file.
    #[error("the private copy is not a plain file at an absolute path")]
    NotPrivate,
    /// The content is not a playable MP4 or QuickTime video.
    #[error("the file is not a video this device can hand over")]
    NotVideo,
    /// The link could not be made.
    #[error("the file could not be prepared for another app")]
    Io,
}

/// The hand-over name of `object` in the media folder named
/// `account_folder`: 32 hex digits of its hash, then the extension.
pub fn open_name(account_folder: &str, object: &str, playable: Playable) -> String {
    let mut digest = ramflux_sdk::PlaintextDigester::new();
    digest.update(b"ramflux-desktop-open\0");
    digest.update(account_folder.as_bytes());
    digest.update(&[0]);
    digest.update(object.as_bytes());
    let hash = digest.finalize();
    let hex: String = hash[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("{hex}.{}", playable.extension())
}

/// Whether the private copy at `path` is a video that may be handed over.
pub fn is_playable(path: &Path) -> bool {
    plain_file(path) && mp4::playable(path).is_some()
}

fn plain_file(path: &Path) -> bool {
    path.is_absolute() && std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
}

/// Makes the hand-over link of the private copy at `private` (object
/// `object`) inside `private`'s parent folder and answers its path.
///
/// # Errors
///
/// The copy is not a plain file at an absolute path, its content is not a
/// playable video, or the link cannot be made.
pub fn hand_over(private: &Path, object: &str) -> Result<PathBuf, OpenRefusal> {
    let folder = private.parent().ok_or(OpenRefusal::NotPrivate)?;
    hand_over_in(private, folder, object)
}

/// Makes the hand-over link of a verified local video at `source` (inbound
/// private cache copy or outbound local file) inside `media_folder/open`
/// under a hashed filename with the extension its bytes call for.
///
/// # Errors
///
/// `source` is not a plain file at an absolute path, its content is not a
/// playable video, `media_folder` has no name, or the link/copy cannot be
/// made.
pub fn hand_over_in(
    source: &Path,
    media_folder: &Path,
    object: &str,
) -> Result<PathBuf, OpenRefusal> {
    if !plain_file(source) {
        return Err(OpenRefusal::NotPrivate);
    }
    let playable = mp4::playable(source).ok_or(OpenRefusal::NotVideo)?;
    let account =
        media_folder.file_name().and_then(|n| n.to_str()).ok_or(OpenRefusal::NotPrivate)?;
    let open = media_folder.join(OPEN_FOLDER);
    super::private_folder(&open).map_err(|_| OpenRefusal::Io)?;
    let target = open.join(open_name(account, object, playable));
    let _ = std::fs::remove_file(&target);
    let copied = if std::fs::hard_link(source, &target).is_err() {
        std::fs::copy(source, &target).map_err(|_| OpenRefusal::Io)?;
        true
    } else {
        false
    };
    if copied || source.parent() == Some(media_folder) {
        super::restrict(&target, 0o600);
    }
    Ok(target)
}

/// Removes the hand-over links of `object` from the media folder `folder`.
pub fn forget(folder: &Path, object: &str) {
    let Some(account) = folder.file_name().and_then(|n| n.to_str()) else { return };
    for playable in [Playable::Mp4, Playable::QuickTime, Playable::Webm] {
        let _ = std::fs::remove_file(
            folder.join(OPEN_FOLDER).join(open_name(account, object, playable)),
        );
    }
}

/// Removes every hand-over link of the media folder `folder`.
pub fn clear(folder: &Path) {
    let _ = std::fs::remove_dir_all(folder.join(OPEN_FOLDER));
}

#[cfg(test)]
mod tests {
    use image::{ImageEncoder as _, Rgb, RgbImage};

    use super::*;

    fn jpeg(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 50)
            .write_image(
                RgbImage::from_pixel(width, height, Rgb([90, 90, 90])).as_raw(),
                width,
                height,
                image::ExtendedColorType::Rgb8,
            )
            .expect("encode");
        bytes
    }

    /// Rewrites the frame size of a baseline JPEG (its SOF0 segment).
    fn claim(mut bytes: Vec<u8>, width: u16, height: u16) -> Vec<u8> {
        let at = bytes.windows(2).position(|w| w == [0xFF, 0xC0]).expect("SOF0");
        bytes[at + 5..at + 7].copy_from_slice(&height.to_be_bytes());
        bytes[at + 7..at + 9].copy_from_slice(&width.to_be_bytes());
        bytes
    }

    #[test]
    fn a_small_jpeg_of_the_declared_size_is_drawn() {
        let bytes = jpeg(320, 180);
        assert!(bytes.len() <= THUMBNAIL_BYTES);
        assert!(thumbnail_drawable("image/jpeg", &bytes, 320, 180));
    }

    #[test]
    fn a_16_kib_jpeg_claiming_a_huge_picture_is_refused_before_decode() {
        let mut bytes = claim(jpeg(64, 64), 11_000, 11_000);
        bytes.resize(THUMBNAIL_BYTES, 0);
        let started = std::time::Instant::now();
        assert!(!thumbnail_drawable("image/jpeg", &bytes, 320, 320));
        assert!(!thumbnail_drawable("image/jpeg", &bytes, 11_000, 11_000), "the side cap");
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "no pixels were made");
    }

    #[test]
    fn a_header_that_differs_from_the_declared_size_is_refused() {
        let bytes = jpeg(200, 100);
        assert!(!thumbnail_drawable("image/jpeg", &bytes, 100, 200));
        assert!(!thumbnail_drawable("image/jpeg", &bytes, 200, 101));
        assert!(!thumbnail_drawable("image/jpeg", &bytes[..40], 200, 100), "a cut header");
    }

    #[test]
    fn png_animated_webp_and_mislabelled_bytes_are_refused() {
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(&[0; 12], 2, 2, image::ExtendedColorType::Rgb8)
            .expect("encode");
        assert!(!thumbnail_drawable("image/png", &png, 2, 2), "PNG is not a thumbnail codec");
        assert!(!thumbnail_drawable("image/jpeg", &png, 2, 2), "the bytes are not the type");
        // An extended WebP whose animation flag is set.
        let mut animated = b"RIFF\x16\0\0\0WEBPVP8X\x0a\0\0\0".to_vec();
        animated.extend_from_slice(&[0x02, 0, 0, 0, 1, 0, 0, 1, 0, 0]);
        assert!(!thumbnail_drawable("image/webp", &animated, 2, 2));
        // A still WebP of the declared size passes.
        let mut webp = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut webp)
            .encode(&[0; 4 * 4 * 3], 4, 4, image::ExtendedColorType::Rgb8)
            .expect("encode");
        assert!(thumbnail_drawable("image/webp", &webp, 4, 4));
        assert!(!thumbnail_drawable("image/gif", b"GIF89a", 1, 1));
        let over = vec![0xFF_u8; THUMBNAIL_BYTES + 1];
        assert!(!thumbnail_drawable("image/jpeg", &over, 1, 1));
    }

    fn private(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join(format!("rf-open-{tag}-{}", std::process::id()))
            .join("acct_main");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        dir
    }

    #[test]
    fn a_video_is_handed_over_under_a_hashed_name_with_the_extension_of_its_content() {
        let folder = private("video");
        let copy = folder.join("m-1_0");
        std::fs::write(&copy, mp4::tests::sample_mp4(3, 640, 360)).expect("write");
        let linked = hand_over(&copy, "m-1#0").expect("handed over");
        assert_eq!(linked.parent(), Some(folder.join(OPEN_FOLDER).as_path()));
        let name = linked.file_name().and_then(|n| n.to_str()).expect("name").to_owned();
        assert_eq!(name.len(), 32 + 4, "{name}");
        assert!(name.ends_with(".mp4") && !name.contains("m-1"));
        assert_eq!(std::fs::read(&linked).expect("read"), std::fs::read(&copy).expect("read"));
        // A QuickTime brand gives .mov.
        let mut mov = mp4::tests::sample_mp4(3, 640, 360);
        mov[8..12].copy_from_slice(b"qt  ");
        std::fs::write(&copy, &mov).expect("write");
        assert!(
            hand_over(&copy, "m-1#0").expect("handed over").to_string_lossy().ends_with(".mov")
        );
        // A valid WebM gives .webm.
        std::fs::write(&copy, mp4::tests::sample_webm()).expect("write");
        assert!(
            hand_over(&copy, "m-1#0").expect("handed over").to_string_lossy().ends_with(".webm")
        );
        // An outbound file outside the media folder links into media_folder/open,
        // never creating an open/ directory beside the user's original file.
        let user_dir = folder.parent().expect("parent").join("user_movies");
        let _ = std::fs::remove_dir_all(&user_dir);
        std::fs::create_dir_all(&user_dir).expect("user dir");
        let user_clip = user_dir.join("holiday");
        std::fs::write(&user_clip, mp4::tests::sample_mp4(3, 640, 360)).expect("write");
        let out_link = hand_over_in(&user_clip, &folder, "out-1#0").expect("outbound handover");
        assert_eq!(out_link.parent(), Some(folder.join(OPEN_FOLDER).as_path()));
        assert!(out_link.to_string_lossy().ends_with(".mp4"));
        assert!(!user_dir.join(OPEN_FOLDER).exists(), "never pollute the user's folder");
        forget(&folder, "m-1#0");
        forget(&folder, "out-1#0");
        assert_eq!(std::fs::read_dir(folder.join(OPEN_FOLDER)).expect("dir").count(), 0);
        clear(&folder);
        assert!(!folder.join(OPEN_FOLDER).exists());
        let _ = std::fs::remove_dir_all(folder.parent().expect("parent"));
    }

    #[test]
    fn open_is_refused_for_content_that_is_not_a_video_whatever_it_was_called() {
        let folder = private("refused");
        let copy = folder.join("evil.mp4");
        let mut audio = mp4::tests::sample_mp4(3, 640, 360);
        audio[8..12].copy_from_slice(b"M4A ");
        let mut heic = mp4::tests::sample_mp4(3, 640, 360);
        heic[8..12].copy_from_slice(b"heic");
        let mut no_video = mp4::tests::sample_mp4(3, 640, 360);
        let at = no_video.windows(4).rposition(|w| w == b"vide").expect("handler");
        no_video[at..at + 4].copy_from_slice(b"soun");
        for (name, bytes) in [
            ("html", b"<!doctype html><script>alert(1)</script>".to_vec()),
            ("script", b"#!/bin/sh\nrm -rf ~\n".to_vec()),
            ("desktop entry", b"[Desktop Entry]\nExec=sh\n".to_vec()),
            ("svg", b"<svg xmlns='http://www.w3.org/2000/svg'/>".to_vec()),
            ("pdf", b"%PDF-1.7".to_vec()),
            ("zip", b"PK\x03\x04".to_vec()),
            ("audio", audio),
            ("heic", heic),
            ("no video track", no_video),
            ("empty", Vec::new()),
        ] {
            std::fs::write(&copy, &bytes).expect("write");
            assert_eq!(hand_over(&copy, "m#0"), Err(OpenRefusal::NotVideo), "{name}");
            assert!(!is_playable(&copy), "{name}");
        }
        assert!(!folder.join(OPEN_FOLDER).exists(), "nothing was linked");
        assert_eq!(hand_over(Path::new("relative/copy"), "m#0"), Err(OpenRefusal::NotPrivate));
        #[cfg(unix)]
        {
            let real = folder.join("real");
            std::fs::write(&real, mp4::tests::sample_mp4(3, 640, 360)).expect("write");
            let link = folder.join("link");
            std::os::unix::fs::symlink(&real, &link).expect("symlink");
            assert_eq!(hand_over(&link, "m#0"), Err(OpenRefusal::NotPrivate));
        }
        let _ = std::fs::remove_dir_all(folder.parent().expect("parent"));
    }
}
