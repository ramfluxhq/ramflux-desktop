// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Reusable static square PNG avatar encoder (`64..=512 px`, `<= 40,960 B`,
//! EXIF/metadata stripped). Shared by group avatars and profile/contact avatars.

use std::io::{BufReader, Write as _};
use std::path::{Path, PathBuf};

use image::codecs::gif::GifDecoder;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::imageops::FilterType as ResizeFilter;
use image::{
    AnimationDecoder as _, ColorType, DynamicImage, ImageDecoder as _, ImageEncoder as _,
    ImageFormat, ImageReader, Limits,
};

/// Minimum side length of a prepared square avatar, in pixels.
pub const AVATAR_MIN_SIDE: u32 = 64;
/// Maximum side length of a prepared square avatar, in pixels.
pub const AVATAR_MAX_SIDE: u32 = 512;
/// Maximum encoded PNG byte length of a prepared avatar (40 KiB).
pub const AVATAR_MAX_BYTES: usize = 40_960;

const MAX_DECODE_SIDE: u32 = 65_535;
const MAX_DECODE_ALLOC: u64 = 512 * 1024 * 1024;
const CANDIDATE_SIDES: [u32; 7] = [512, 384, 256, 192, 128, 96, 64];

fn decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_SIDE);
    limits.max_image_height = Some(MAX_DECODE_SIDE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    limits
}

fn decode_first_frame(source: &Path) -> Result<DynamicImage, String> {
    let file = std::fs::File::open(source).map_err(|e| format!("open avatar source: {e}"))?;
    let reader = ImageReader::new(BufReader::new(file))
        .with_guessed_format()
        .map_err(|e| format!("read avatar format: {e}"))?;
    if reader.format() == Some(ImageFormat::Gif) {
        let gif_file =
            std::fs::File::open(source).map_err(|e| format!("open gif avatar source: {e}"))?;
        let mut decoder = GifDecoder::new(BufReader::new(gif_file))
            .map_err(|e| format!("decode gif avatar header: {e}"))?;
        decoder.set_limits(decode_limits()).map_err(|e| format!("gif avatar limits: {e}"))?;
        let frame = decoder
            .into_frames()
            .next()
            .ok_or_else(|| "empty gif image".to_owned())?
            .map_err(|e| format!("decode gif avatar frame: {e}"))?;
        return Ok(DynamicImage::ImageRgba8(frame.into_buffer()));
    }
    let mut reader = reader;
    reader.limits(decode_limits());
    let mut decoder =
        reader.into_decoder().map_err(|e| format!("decode avatar image header: {e}"))?;
    let orientation = decoder.orientation().ok();
    let mut decoded =
        DynamicImage::from_decoder(decoder).map_err(|e| format!("decode avatar image: {e}"))?;
    if let Some(orientation) = orientation {
        decoded.apply_orientation(orientation);
    }
    Ok(decoded)
}

/// Decodes `source` (`PNG`, `JPEG`, `WebP`, or `GIF` first frame), center-crops
/// to a `1:1` square, strips all EXIF/XMP/metadata, and encodes a static sRGB
/// PNG sized `64..=512 px` and `<= 40,960` bytes, returning `(png_bytes, edge)`.
///
/// # Errors
///
/// Returns an error string when the source cannot be decoded or cannot fit
/// within `AVATAR_MAX_BYTES` even at `AVATAR_MIN_SIDE`.
pub fn encode_square_avatar_png_with_edge(source: &Path) -> Result<(Vec<u8>, u32), String> {
    let decoded = decode_first_frame(source)?;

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
            return Ok((out, edge));
        }
    }
    Err("avatar exceeds maximum size even at 64x64".to_owned())
}

/// Decodes `source`, center-crops to a square, strips all EXIF/XMP/metadata,
/// and encodes a static PNG sized `64..=512 px` and `<= 40,960` bytes.
///
/// # Errors
///
/// Returns an error string when the source cannot be decoded or cannot fit
/// within `AVATAR_MAX_BYTES` even at `AVATAR_MIN_SIDE`.
pub fn encode_square_avatar_png(source: &Path) -> Result<Vec<u8>, String> {
    encode_square_avatar_png_with_edge(source).map(|(bytes, _)| bytes)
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

pub(crate) fn private_avatar_staging_dir() -> Result<PathBuf, String> {
    let dir = crate::local::platform_dirs::resolve(
        crate::local::platform_dirs::Platform::current(),
        &crate::local::platform_dirs::Env::from_process(),
    )
    .map(|dirs| dirs.cache.join("avatar-staging"))
    .unwrap_or_else(|| {
        #[cfg(unix)]
        let tag = rustix::process::getuid().as_raw().to_string();
        #[cfg(not(unix))]
        let tag = std::process::id().to_string();
        std::env::temp_dir().join(format!("ramflux-avatar-staging-{tag}"))
    });
    crate::local::platform_dirs::ensure_private_dir(&dir)
        .map_err(|e| format!("prepare private avatar staging dir: {e}"))?;
    Ok(dir)
}

fn fresh_uuid_v4() -> Result<String, String> {
    let mut bytes = zeroize::Zeroizing::new(
        ramflux_crypto::random_32().map_err(|e| format!("no randomness: {e}"))?,
    );
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().take(16).map(|b| format!("{b:02x}")).collect();
    Ok(format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32]))
}

/// Encodes `source` with [`encode_square_avatar_png`] and writes the PNG into
/// a unique UUID-named file inside a private (`0700`) staging directory using
/// exclusive creation (`O_CREAT | O_EXCL`, mode `0600` on Unix).
///
/// Call [`remove_temp_avatar_file`] once the daemon has finished consuming it.
///
/// # Errors
///
/// Returns an error string on decode, encode, staging-directory, or write failure.
pub fn write_temp_square_avatar_png(source: &Path) -> Result<PathBuf, String> {
    let bytes = encode_square_avatar_png(source)?;
    let dir = private_avatar_staging_dir()?;
    write_unique_staged_png(&dir, &bytes)
}

fn write_unique_staged_png(dir: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    let dest = dir.join(format!("rf-group-avatar-{}.png", fresh_uuid_v4()?));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(&dest).map_err(|e| format!("create staged avatar png: {e}"))?;
    if let Err(error) = file.write_all(bytes).and_then(|()| file.flush()) {
        drop(file);
        let _ = std::fs::remove_file(&dest);
        return Err(format!("write staged avatar png: {error}"));
    }
    Ok(dest)
}

/// Best-effort cleanup of a staged avatar PNG produced by
/// [`write_temp_square_avatar_png`].
pub fn remove_temp_avatar_file(path: &Path) {
    let _ = std::fs::remove_file(path);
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

    #[test]
    fn temp_avatar_staging_uses_unique_uuid_paths_in_private_dir_and_cleans_up() {
        let dir = std::env::temp_dir().join(format!(
            "rf-avatar-staging-test-{}-{}",
            std::process::id(),
            fresh_uuid_v4().expect("uuid")
        ));
        crate::local::platform_dirs::ensure_private_dir(&dir).expect("private dir");
        let src = dir.join("source.png");
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> =
            ImageBuffer::from_fn(128, 128, |x, y| Rgb([x as u8, y as u8, 64]));
        img.save(&src).expect("save source");

        let bytes = encode_square_avatar_png(&src).expect("encode");
        let first = write_unique_staged_png(&dir, &bytes).expect("first staged");
        let second = write_unique_staged_png(&dir, &bytes).expect("second staged");

        assert_ne!(first, second, "each staged file gets a unique UUID filename");
        assert!(first.starts_with(&dir));
        assert!(second.starts_with(&dir));
        let first_name = first.file_name().and_then(|n| n.to_str()).expect("name");
        assert!(first_name.starts_with("rf-group-avatar-"));
        assert!(first_name.ends_with(".png"));
        assert_ne!(first_name, format!("rf-group-avatar-{}.png", std::process::id()));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let dir_mode = std::fs::metadata(&dir).expect("dir meta").permissions().mode() & 0o777;
            let file_mode =
                std::fs::metadata(&first).expect("file meta").permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700, "staging directory is owner-only");
            assert_eq!(file_mode, 0o600, "staged avatar file is owner-only");
        }

        remove_temp_avatar_file(&first);
        remove_temp_avatar_file(&second);
        assert!(!first.exists(), "first staged file removed");
        assert!(!second.exists(), "second staged file removed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decodes_gif_first_frame_and_webp_and_refuses_corrupt_files() {
        use image::codecs::gif::GifEncoder;
        use image::{Delay, Frame, Rgba, RgbaImage};

        let dir = std::env::temp_dir().join(format!("rf-avatar-gif-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");

        // 2-frame non-square GIF (160x100): frame 0 red, frame 1 blue -> must extract frame 0 center square!
        let gif_path = dir.join("anim.gif");
        {
            let mut file = std::fs::File::create(&gif_path).expect("create gif");
            let mut enc = GifEncoder::new(&mut file);
            let f0 = RgbaImage::from_fn(160, 100, |_, _| Rgba([220, 20, 30, 255]));
            let f1 = RgbaImage::from_fn(160, 100, |_, _| Rgba([20, 30, 220, 255]));
            enc.encode_frames([
                Frame::from_parts(f0, 0, 0, Delay::from_numer_denom_ms(100, 1)),
                Frame::from_parts(f1, 0, 0, Delay::from_numer_denom_ms(100, 1)),
            ])
            .expect("encode gif");
        }
        let (gif_png, edge) = encode_square_avatar_png_with_edge(&gif_path).expect("encode gif");
        assert_eq!(edge, 100);
        assert!(gif_png.len() <= AVATAR_MAX_BYTES);
        let decoded = image::load_from_memory(&gif_png).expect("decode gif png").to_rgb8();
        assert_eq!(decoded.dimensions(), (100, 100));
        assert!(decoded.get_pixel(50, 50)[0] > 180, "frame 0 red channel preserved");

        // Non-square WebP (200x120) -> 120x120 square PNG.
        let webp_path = dir.join("sample.webp");
        let webp_img: ImageBuffer<Rgb<u8>, Vec<u8>> =
            ImageBuffer::from_fn(200, 120, |x, y| Rgb([(x % 200) as u8, (y % 120) as u8, 90]));
        webp_img.save(&webp_path).expect("save webp");
        let (webp_png, webp_edge) =
            encode_square_avatar_png_with_edge(&webp_path).expect("encode webp");
        assert_eq!(webp_edge, 120);
        assert!(webp_png.len() <= AVATAR_MAX_BYTES);

        // Negative control: corrupt payload fails closed.
        let bad_path = dir.join("corrupt.png");
        std::fs::write(&bad_path, b"not-an-image").expect("write bad");
        assert!(encode_square_avatar_png(&bad_path).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
