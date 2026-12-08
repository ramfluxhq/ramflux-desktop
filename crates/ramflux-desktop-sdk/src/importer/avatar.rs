// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Reusable static square PNG avatar encoder (`64..=512 px`, `<= 40,960 B`,
//! EXIF/metadata stripped). Shared by group avatars and profile/contact avatars.

use std::io::BufReader;
use std::path::Path;

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::imageops::FilterType as ResizeFilter;
use image::{ColorType, ImageEncoder as _, ImageReader, Limits};

/// Minimum side length of a prepared square avatar, in pixels.
pub const AVATAR_MIN_SIDE: u32 = 64;
/// Maximum side length of a prepared square avatar, in pixels.
pub const AVATAR_MAX_SIDE: u32 = 512;
/// Maximum encoded PNG byte length of a prepared avatar (40 KiB).
pub const AVATAR_MAX_BYTES: usize = 40_960;

const MAX_DECODE_SIDE: u32 = 65_535;
const MAX_DECODE_ALLOC: u64 = 512 * 1024 * 1024;
const CANDIDATE_SIDES: [u32; 6] = [512, 384, 256, 192, 128, 64];

fn decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_SIDE);
    limits.max_image_height = Some(MAX_DECODE_SIDE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    limits
}

/// Decodes `source`, center-crops to a square, strips all EXIF/XMP/metadata,
/// and encodes a static PNG sized `64..=512 px` and `<= 40,960` bytes.
///
/// # Errors
///
/// Returns an error string when the source cannot be decoded or cannot fit
/// within `AVATAR_MAX_BYTES` even at `AVATAR_MIN_SIDE`.
pub fn encode_square_avatar_png(source: &Path) -> Result<Vec<u8>, String> {
    let file = std::fs::File::open(source).map_err(|e| format!("open avatar source: {e}"))?;
    let mut reader = ImageReader::new(BufReader::new(file))
        .with_guessed_format()
        .map_err(|e| format!("read avatar format: {e}"))?;
    reader.limits(decode_limits());
    let decoded = reader.decode().map_err(|e| format!("decode avatar image: {e}"))?;

    let (w, h) = (decoded.width(), decoded.height());
    if w == 0 || h == 0 {
        return Err("empty image".to_owned());
    }
    let side = w.min(h);
    let x = (w - side) / 2;
    let y = (h - side) / 2;
    let cropped = decoded.crop_imm(x, y, side, side);

    let target_cap = side.clamp(AVATAR_MIN_SIDE, AVATAR_MAX_SIDE);
    let mut tried = Vec::new();
    for &candidate in &CANDIDATE_SIDES {
        let edge = candidate.min(target_cap).max(AVATAR_MIN_SIDE);
        if tried.contains(&edge) {
            continue;
        }
        tried.push(edge);
        let resized = cropped.resize_exact(edge, edge, ResizeFilter::Lanczos3);
        let rgb = resized.to_rgb8();
        let mut out = Vec::new();
        let encoder =
            PngEncoder::new_with_quality(&mut out, CompressionType::Best, FilterType::Adaptive);
        encoder
            .write_image(rgb.as_raw(), edge, edge, ColorType::Rgb8.into())
            .map_err(|e| format!("encode avatar png: {e}"))?;
        if out.len() <= AVATAR_MAX_BYTES {
            return Ok(out);
        }
    }
    Err("avatar exceeds maximum size even at 64x64".to_owned())
}

/// Encodes `source` with [`encode_square_avatar_png`] and writes the resulting
/// PNG bytes to `dest`.
///
/// # Errors
///
/// Returns an error string on decode, encode, or write failure.
pub fn write_square_avatar_png(source: &Path, dest: &Path) -> Result<usize, String> {
    let bytes = encode_square_avatar_png(source)?;
    std::fs::write(dest, &bytes).map_err(|e| format!("write avatar png: {e}"))?;
    Ok(bytes.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgb};

    #[test]
    fn encodes_rectangular_image_into_bounded_square_png() {
        let dir = std::env::temp_dir().join(format!("rf-avatar-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let src = dir.join("wide.png");
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(800, 400, |x, y| {
            Rgb([(x % 255) as u8, (y % 255) as u8, ((x + y) % 255) as u8])
        });
        img.save(&src).expect("save source");

        let png = encode_square_avatar_png(&src).expect("encode avatar");
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));
        assert!(png.len() <= AVATAR_MAX_BYTES, "len {} > {}", png.len(), AVATAR_MAX_BYTES);
        let decoded = image::load_from_memory(&png).expect("decode output");
        assert_eq!(decoded.width(), decoded.height());
        assert!((AVATAR_MIN_SIDE..=AVATAR_MAX_SIDE).contains(&decoded.width()));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
