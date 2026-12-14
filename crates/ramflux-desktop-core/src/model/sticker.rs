// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Sticker wire contract and strict client presentation guard (`STICKER-MEDIA-SPEC-01`).
//!
//! A message renders in chromeless transparent sticker mode if and only if:
//! 1. `message.text` is empty (trimmed) and the body is loaded;
//! 2. `message.media.len() == 1` (and no legacy single-object attachment);
//! 3. `attachment.name` matches `^rf-sticker-[a-z0-9-]+-[a-z0-9-]+\.(webp|png)$`;
//! 4. `attachment.mime` is `"image/webp"` or `"image/png"` (not animated);
//! 5. `attachment.facts.width` and `height` are both present, `0.5 <= w/h <= 2.0`,
//!    and `max(w, h) <= 1024`;
//! 6. `attachment.size <= 524_288` (512 KiB).

use super::message_v1::MediaView;
use super::moment::MessagePayload;

/// Maximum sticker payload size in bytes (512 KiB).
pub const STICKER_MAX_BYTES: u64 = 524_288;

/// Maximum pixel dimension (width or height) for a sticker attachment.
pub const STICKER_MAX_DIMENSION: u32 = 1_024;

/// Maximum inline thumbnail size in bytes (16 KiB).
pub const STICKER_THUMB_MAX_BYTES: usize = 16_384;

/// Rendered square display size for chromeless stickers, in logical pixels.
pub const STICKER_DISPLAY_PX: f32 = 160.0;

/// Checks whether `name` matches `^rf-sticker-[a-z0-9-]+-[a-z0-9-]+\.(webp|png)$`.
#[must_use]
pub fn is_sticker_filename(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("rf-sticker-") else {
        return false;
    };
    let Some(stem) = rest.strip_suffix(".webp").or_else(|| rest.strip_suffix(".png")) else {
        return false;
    };
    if stem.len() < 3 {
        return false;
    }
    if !stem.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
        return false;
    }
    stem.as_bytes()[1..stem.len() - 1].contains(&b'-')
}

/// Checks whether `mime` is an allowed sticker image MIME type (`image/webp` or `image/png`).
#[must_use]
pub fn is_sticker_mime(mime: &str) -> bool {
    mime.eq_ignore_ascii_case("image/webp") || mime.eq_ignore_ascii_case("image/png")
}

/// Checks whether declared pixel dimensions satisfy `0.5 <= w / h <= 2.0` and `max(w, h) <= 1024`.
#[must_use]
pub fn is_sticker_dimensions(width: Option<u32>, height: Option<u32>) -> bool {
    let (Some(w), Some(h)) = (width, height) else {
        return false;
    };
    if w == 0 || h == 0 || w.max(h) > STICKER_MAX_DIMENSION {
        return false;
    }
    let w64 = u64::from(w);
    let h64 = u64::from(h);
    w64 <= h64 * 2 && h64 <= w64 * 2
}

/// Strict anti-spoofing check on a single media attachment (`STICKER-MEDIA-SPEC-01` §3).
#[must_use]
pub fn is_sticker_attachment(media: &MediaView) -> bool {
    is_sticker_filename(&media.name)
        && is_sticker_mime(&media.mime)
        && media.facts.animated != Some(true)
        && is_sticker_dimensions(media.facts.width, media.facts.height)
        && media.size <= STICKER_MAX_BYTES
}

/// Strict anti-spoofing check on a message (`STICKER-MEDIA-SPEC-01` §3).
///
/// `loaded_text` is the message body resolved from the store's body cache
/// (`MomentRow.body`). When `None` (body evicted or not loaded), returns `false`
/// so a message with unverified text never renders in chromeless sticker mode.
#[must_use]
pub fn is_sticker_message(loaded_text: Option<&str>, payload: &MessagePayload) -> bool {
    if payload.tombstone || payload.attachment.is_some() {
        return false;
    }
    if !payload.text.trim().is_empty() {
        return false;
    }
    let Some(text) = loaded_text else {
        return false;
    };
    if !text.trim().is_empty() {
        return false;
    }
    let [single] = payload.media.as_slice() else {
        return false;
    };
    is_sticker_attachment(single)
}

/// Encodes `bytes` as unpadded RFC 4648 URL-safe base64 (`base64url`).
#[must_use]
pub fn encode_base64url(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map_or(0, u32::from);
        let b2 = chunk.get(2).copied().map_or(0, u32::from);
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3F) as usize] as char);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::ObjectId;
    use crate::model::message_v1::{MediaFacts, MediaState};

    fn valid_sticker_media() -> MediaView {
        MediaView {
            object_id: ObjectId::new("m-1#0"),
            name: "rf-sticker-fluent3d-rofl.webp".to_owned(),
            mime: "image/webp".to_owned(),
            size: 7_242,
            state: MediaState::Available,
            thumbnail: None,
            facts: MediaFacts {
                width: Some(256),
                height: Some(256),
                duration_ms: None,
                animated: Some(false),
            },
        }
    }

    #[test]
    fn filename_guard_matches_spec_regex() {
        assert!(is_sticker_filename("rf-sticker-fluent3d-rofl.webp"));
        assert!(is_sticker_filename("rf-sticker-blobs-heart-eyes.webp"));
        assert!(is_sticker_filename("rf-sticker-pack1-item2.png"));
        assert!(!is_sticker_filename("IMG_20261214_120000.webp"));
        assert!(!is_sticker_filename("rf-sticker-nodash.webp"));
        assert!(!is_sticker_filename("rf-sticker-Fluent3D-rofl.webp"));
        assert!(!is_sticker_filename("rf-sticker-fluent3d-rofl.jpg"));
        assert!(!is_sticker_filename("rf-sticker-fluent3d-rofl.gif"));
        assert!(!is_sticker_filename("rf-sticker-a-.webp"));
        assert!(!is_sticker_filename("rf-sticker--b.webp"));
        assert!(!is_sticker_filename("rf-sticker-../a-b.webp"));
        assert!(!is_sticker_filename("rf-sticker-a_b-c.webp"));
    }

    #[test]
    fn anti_spoofing_guard_enforces_every_condition() {
        let valid_payload =
            MessagePayload { media: vec![valid_sticker_media()], ..MessagePayload::default() };
        assert!(is_sticker_message(Some(""), &valid_payload));
        assert!(is_sticker_message(Some("   \n\t "), &valid_payload));

        // Missing loaded body (evicted) -> refused.
        assert!(!is_sticker_message(None, &valid_payload));

        // Non-empty text -> refused.
        assert!(!is_sticker_message(Some("hello"), &valid_payload));
        let with_payload_text =
            MessagePayload { text: "caption".to_owned(), ..valid_payload.clone() };
        assert!(!is_sticker_message(Some(""), &with_payload_text));

        // Tombstone -> refused.
        let tombstone = MessagePayload { tombstone: true, ..valid_payload.clone() };
        assert!(!is_sticker_message(Some(""), &tombstone));

        // Multiple attachments -> refused.
        let album = MessagePayload {
            media: vec![valid_sticker_media(), valid_sticker_media()],
            ..MessagePayload::default()
        };
        assert!(!is_sticker_message(Some(""), &album));

        // Oversized (> 512 KiB) -> refused.
        let mut oversized = valid_sticker_media();
        oversized.size = STICKER_MAX_BYTES + 1;
        assert!(!is_sticker_attachment(&oversized));

        // Wrong MIME -> refused.
        let mut jpeg = valid_sticker_media();
        jpeg.mime = "image/jpeg".to_owned();
        assert!(!is_sticker_attachment(&jpeg));

        // Animated -> refused.
        let mut animated = valid_sticker_media();
        animated.facts.animated = Some(true);
        assert!(!is_sticker_attachment(&animated));

        // Missing or out-of-bounds dimensions / aspect ratio -> refused.
        let mut no_dims = valid_sticker_media();
        no_dims.facts.width = None;
        assert!(!is_sticker_attachment(&no_dims));

        let mut too_big = valid_sticker_media();
        too_big.facts.width = Some(1_025);
        too_big.facts.height = Some(1_024);
        assert!(!is_sticker_attachment(&too_big));

        let mut bad_ratio = valid_sticker_media();
        bad_ratio.facts.width = Some(600);
        bad_ratio.facts.height = Some(200);
        assert!(!is_sticker_attachment(&bad_ratio));

        // Boundary valid ratio (2:1 and 1:2, 1024px, 512 KiB).
        let mut edge = valid_sticker_media();
        edge.size = STICKER_MAX_BYTES;
        edge.facts.width = Some(1_024);
        edge.facts.height = Some(512);
        assert!(is_sticker_attachment(&edge));
        edge.facts.width = Some(512);
        edge.facts.height = Some(1_024);
        assert!(is_sticker_attachment(&edge));
    }

    #[test]
    fn base64url_matches_rfc4648_vectors() {
        assert_eq!(encode_base64url(b""), "");
        assert_eq!(encode_base64url(b"f"), "Zg");
        assert_eq!(encode_base64url(b"fo"), "Zm8");
        assert_eq!(encode_base64url(b"foo"), "Zm9v");
        assert_eq!(encode_base64url(b"foobar"), "Zm9vYmFy");
        assert_eq!(encode_base64url(&[0xfb, 0xff, 0xfe]), "-__-");
    }
}
