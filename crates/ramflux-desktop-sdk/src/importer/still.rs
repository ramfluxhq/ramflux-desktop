// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Still and animated images: animation detection, the first frame, the
//! re-encoded copy and the thumbnail.
//!
//! Decoding is bounded: the decoder refuses an image whose pixels or memory
//! exceed the limits before it allocates. A re-encoded image carries no
//! metadata at all (the encoders write none), so EXIF, GPS and XMP never
//! leave the device; the orientation is applied to the pixels first.

use std::io::{BufReader, Write as _};
use std::path::Path;
use std::sync::atomic::AtomicBool;

use image::codecs::gif::GifDecoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngDecoder;
use image::codecs::webp::WebPDecoder;
use image::{AnimationDecoder as _, DynamicImage, ImageDecoder as _, ImageReader, Limits};
use ramflux_desktop_core::{MediaFacts, MediaKind};

use super::{
    IMAGE_EDGE, IMAGE_QUALITY, IMAGE_SOURCE_PIXELS, ImportError, Prepared, THUMBNAIL_BYTES,
    THUMBNAIL_EDGE, ThumbnailOut, check,
};

/// The decoder's memory ceiling (a 100 MP RGBA image and some slack).
const MAX_ALLOC: u64 = 512 * 1024 * 1024;
/// The widest or tallest image decoded.
const MAX_SIDE: u32 = 65_535;

fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_ALLOC);
    limits
}

fn reader(path: &Path) -> std::io::Result<BufReader<std::fs::File>> {
    Ok(BufReader::new(std::fs::File::open(path)?))
}

/// Whether the image at `path` (of type `mime`) has more than one frame.
pub(super) fn is_animated(path: &Path, mime: &str) -> bool {
    let Ok(file) = reader(path) else { return false };
    match mime {
        // Bounded like every decode: a crafted canvas size is refused
        // before a frame is allocated.
        "image/gif" => GifDecoder::new(file)
            .and_then(|mut decoder| decoder.set_limits(limits()).map(|()| decoder))
            .map(|decoder| decoder.into_frames().take(2).filter(Result::is_ok).count() > 1)
            .unwrap_or(false),
        "image/webp" => WebPDecoder::new(file).is_ok_and(|decoder| decoder.has_animation()),
        "image/png" => PngDecoder::new(file).and_then(|decoder| decoder.is_apng()).unwrap_or(false),
        _ => false,
    }
}

/// The pixel size of the picture at `path`, from its header only (under the
/// decoder's limits).
pub(super) fn header_size(path: &Path) -> Option<(u32, u32)> {
    let mut reader = ImageReader::new(reader(path).ok()?).with_guessed_format().ok()?;
    reader.limits(limits());
    reader.into_dimensions().ok()
}

/// The first frame of an animated image, for its size and thumbnail.
pub(super) fn first_frame(
    path: &Path,
    mime: &str,
    cancel: &AtomicBool,
) -> Result<Option<DynamicImage>, ImportError> {
    check(cancel)?;
    let file = reader(path)?;
    let frame = match mime {
        "image/gif" => GifDecoder::new(file).ok().and_then(|mut decoder| {
            decoder.set_limits(limits()).ok()?;
            let frame = decoder.into_frames().next()?.ok()?;
            Some(DynamicImage::ImageRgba8(frame.into_buffer()))
        }),
        _ => {
            let mut reader = ImageReader::new(file).with_guessed_format()?;
            reader.limits(limits());
            reader.decode().ok()
        }
    };
    Ok(frame)
}

/// A thumbnail of `image`: at most 320 px on its long edge, JPEG, at most
/// 16 KiB (the quality steps down, then the size, until it fits).
pub(super) fn thumbnail(image: &DynamicImage) -> Option<ThumbnailOut> {
    let mut edge = THUMBNAIL_EDGE;
    while edge >= 40 {
        let small = flatten(&image.thumbnail(edge, edge));
        for quality in [70_u8, 55, 40, 30] {
            let bytes = jpeg(&small, quality)?;
            if bytes.len() <= THUMBNAIL_BYTES {
                return Some(ThumbnailOut {
                    mime: "image/jpeg",
                    width: small.width(),
                    height: small.height(),
                    bytes,
                });
            }
        }
        edge = edge * 3 / 4;
    }
    None
}

/// Pixels over white (JPEG has no alpha).
fn flatten(image: &DynamicImage) -> DynamicImage {
    if !image.color().has_alpha() {
        return DynamicImage::ImageRgb8(image.to_rgb8());
    }
    let rgba = image.to_rgba8();
    let mut rgb = image::RgbImage::new(rgba.width(), rgba.height());
    for (out, pixel) in rgb.pixels_mut().zip(rgba.pixels()) {
        let alpha = u16::from(pixel[3]);
        for channel in 0..3 {
            let value = u16::from(pixel[channel]) * alpha + 255 * (255 - alpha);
            // At most 255 after the division.
            #[allow(clippy::cast_possible_truncation)]
            let blended = (value / 255) as u8;
            out[channel] = blended;
        }
    }
    DynamicImage::ImageRgb8(rgb)
}

fn jpeg(image: &DynamicImage, quality: u8) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let encoder = JpegEncoder::new_with_quality(&mut bytes, quality);
    image.write_with_encoder(encoder).ok()?;
    Some(bytes)
}

/// Re-encodes the still image at `source` into `outbox` as item `index`.
/// `None` when it has too many pixels or does not decode (it is then not
/// sent as a picture).
pub(super) fn reencode(
    source: &Path,
    outbox: &Path,
    index: usize,
    stem: &str,
    cancel: &AtomicBool,
) -> Result<Option<Prepared>, ImportError> {
    let mut reader = ImageReader::new(reader(source)?).with_guessed_format()?;
    reader.limits(limits());
    let Ok(mut decoder) = reader.into_decoder() else { return Ok(None) };
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > IMAGE_SOURCE_PIXELS {
        return Ok(None);
    }
    let orientation = decoder.orientation().ok();
    let alpha = decoder.color_type().has_alpha();
    check(cancel)?;
    let Ok(mut image) = DynamicImage::from_decoder(decoder) else { return Ok(None) };
    if let Some(orientation) = orientation {
        image.apply_orientation(orientation);
    }
    check(cancel)?;
    if image.width().max(image.height()) > IMAGE_EDGE {
        image = image.resize(IMAGE_EDGE, IMAGE_EDGE, image::imageops::FilterType::Lanczos3);
    }
    check(cancel)?;
    let (bytes, mime, extension) = if alpha {
        let mut bytes = Vec::new();
        let encoder = image::codecs::png::PngEncoder::new(&mut bytes);
        image.write_with_encoder(encoder).map_err(std::io::Error::other)?;
        (bytes, "image/png", "png")
    } else {
        let flat = flatten(&image);
        let bytes = jpeg(&flat, IMAGE_QUALITY)
            .ok_or_else(|| std::io::Error::other("the image could not be encoded"))?;
        (bytes, "image/jpeg", "jpg")
    };
    check(cancel)?;
    super::private_folder(outbox)?;
    let path = outbox.join(format!("{index}.{extension}"));
    write_private(&path, &bytes)?;
    let thumbnail = thumbnail(&image);
    Ok(Some(Prepared {
        size: bytes.len() as u64,
        path,
        name: format!("{stem}.{extension}"),
        mime: mime.to_owned(),
        kind: MediaKind::Image,
        facts: MediaFacts {
            width: Some(image.width()),
            height: Some(image.height()),
            duration_ms: None,
            animated: Some(false),
        },
        thumbnail,
    }))
}

/// Writes `bytes` to a new owner-only file at `path` (replacing an older
/// copy of the same item).
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let _ = std::fs::remove_file(path);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use image::{ImageEncoder as _, Rgb, RgbImage, Rgba, RgbaImage};

    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rf-still-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        dir
    }

    /// A JPEG with an EXIF segment carrying orientation 6 (rotate 90°) and
    /// a GPS marker string.
    fn jpeg_with_exif(width: u32, height: u32) -> Vec<u8> {
        let image = RgbImage::from_pixel(width, height, Rgb([200, 30, 30]));
        let mut plain = Vec::new();
        JpegEncoder::new_with_quality(&mut plain, 90)
            .write_image(image.as_raw(), width, height, image::ExtendedColorType::Rgb8)
            .expect("encode");
        // TIFF header (big endian), one IFD entry: orientation = 6.
        let mut tiff = b"MM\0\x2a\0\0\0\x08".to_vec();
        tiff.extend_from_slice(&[0, 1, 0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0, 0, 0, 0, 0, 0, 0, 0]);
        tiff.extend_from_slice(b"GPSLatitude 41.7151");
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(&tiff);
        let length = u16::try_from(app1.len() + 2).expect("short");
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
        out.extend_from_slice(&length.to_be_bytes());
        out.extend_from_slice(&app1);
        out.extend_from_slice(&plain[2..]);
        out
    }

    #[test]
    fn a_still_image_is_rotated_shrunk_and_stripped_of_metadata() {
        let dir = dir("jpeg");
        let source = dir.join("holiday.jpg");
        std::fs::write(&source, jpeg_with_exif(3_000, 1_000)).expect("write");
        let outbox = dir.join("outbox");
        let never = AtomicBool::new(false);
        let prepared = reencode(&source, &outbox, 2, "IMG_20261129_120000", &never)
            .expect("ok")
            .expect("some");
        assert_eq!(prepared.name, "IMG_20261129_120000.jpg", "a generated name");
        assert_eq!(prepared.path, outbox.join("2.jpg"), "written into the outbox");
        assert_eq!(prepared.mime, "image/jpeg");
        // Orientation 6 turns 3,000 x 1,000 into 1,000 x 3,000, then the long
        // edge is brought to 2,560.
        assert_eq!(prepared.facts.height, Some(2_560));
        assert!(prepared.facts.width.is_some_and(|w| (852..=854).contains(&w)));
        assert_eq!(prepared.facts.animated, Some(false));
        let bytes = std::fs::read(&prepared.path).expect("read");
        assert!(!bytes.windows(4).any(|w| w == b"Exif"), "no EXIF segment");
        assert!(!bytes.windows(3).any(|w| w == b"GPS"), "no GPS text");
        assert_eq!(bytes.len() as u64, prepared.size);
        let thumb = prepared.thumbnail.expect("a thumbnail");
        assert!(thumb.width.max(thumb.height) <= THUMBNAIL_EDGE);
        assert!(thumb.bytes.len() <= THUMBNAIL_BYTES);
        assert!(thumb.bytes.starts_with(&[0xFF, 0xD8, 0xFF]));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&prepared.path).expect("meta").permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "owner only");
            let mode = std::fs::metadata(&outbox).expect("meta").permissions().mode();
            assert_eq!(mode & 0o777, 0o700, "owner only");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_png_with_alpha_stays_png_and_a_cancel_stops_the_work() {
        let dir = dir("png");
        let source = dir.join("logo.png");
        RgbaImage::from_pixel(64, 32, Rgba([0, 0, 255, 128])).save(&source).expect("save");
        let never = AtomicBool::new(false);
        let prepared =
            reencode(&source, &dir.join("o"), 0, "IMG_x", &never).expect("ok").expect("some");
        assert_eq!((prepared.mime.as_str(), prepared.name.as_str()), ("image/png", "IMG_x.png"));
        assert_eq!((prepared.facts.width, prepared.facts.height), (Some(64), Some(32)));
        let cancelled = AtomicBool::new(true);
        assert!(matches!(
            reencode(&source, &dir.join("o"), 0, "IMG_x", &cancelled),
            Err(ImportError::Cancelled)
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_crafted_gif_canvas_is_refused_before_it_is_allocated() {
        let dir = dir("crafted");
        let path = dir.join("huge.gif");
        // A logical screen of 65,535 x 65,535 and no frames.
        let mut bytes = b"GIF89a".to_vec();
        bytes.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0x3B]);
        std::fs::write(&path, bytes).expect("write");
        let started = std::time::Instant::now();
        assert!(!is_animated(&path, "image/gif"));
        let never = AtomicBool::new(false);
        assert!(first_frame(&path, "image/gif", &never).expect("ok").is_none());
        assert!(started.elapsed() < std::time::Duration::from_secs(5), "{:?}", started.elapsed());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_animated_gif_is_told_from_a_still_one() {
        let dir = dir("gif");
        let animated = dir.join("a.gif");
        let still = dir.join("s.gif");
        for (path, frames) in [(&animated, 2), (&still, 1)] {
            let file = std::fs::File::create(path).expect("create");
            let mut encoder = image::codecs::gif::GifEncoder::new(file);
            for n in 0..frames {
                let frame =
                    image::Frame::new(RgbaImage::from_pixel(20, 10, Rgba([n * 100, 0, 0, 255])));
                encoder.encode_frame(frame).expect("frame");
            }
        }
        assert!(is_animated(&animated, "image/gif"));
        assert!(!is_animated(&still, "image/gif"));
        let never = AtomicBool::new(false);
        let first = first_frame(&animated, "image/gif", &never).expect("ok").expect("frame");
        assert_eq!((first.width(), first.height()), (20, 10));
        assert!(thumbnail(&first).is_some_and(|t| t.bytes.len() <= THUMBNAIL_BYTES));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
