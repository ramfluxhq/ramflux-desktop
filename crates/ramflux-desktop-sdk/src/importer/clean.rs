// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The animated-picture cleaners: GIF, APNG and animated WebP are copied
//! file to file through an allow-list, frames byte for byte, so nothing but
//! pixels and animation leaves the device.
//!
//! | format | kept | dropped |
//! |---|---|---|
//! | GIF | header, colour tables, graphic control (exactly 4 bytes), the `NETSCAPE2.0` loop count (exactly one 3-byte sub-block), image data, trailer | comments, plain text, every other application extension (XMP among them), anything after the trailer |
//! | PNG / APNG | `IHDR`, `PLTE`, `IDAT`, `IEND`, `acTL`, `fcTL`, `fdAT`, `tRNS`, `gAMA`, `cHRM`, `sRGB`, `sBIT`, `pHYs`, `bKGD` (fixed-size ones at their size) | `iCCP`, `tEXt`, `zTXt`, `iTXt`, `eXIf`, `tIME`, every other chunk |
//! | WebP | `VP8X` (10 bytes; only the alpha and animation flags kept), `ANIM`, `ANMF` (its own allow-list, size written again), `ALPH`, `VP8 `, `VP8L` | `ICCP`, `EXIF`, `XMP `, every other chunk |
//!
//! The input is read in headers and fixed pieces ([`PIECE`]), never whole,
//! so a file of any size needs a fixed amount of memory; no length read
//! from the file sizes an allocation. Every length is checked against what
//! is left of its container and of the file, and a truncated, malformed or
//! doubtful file is refused (the person then sees that it cannot be
//! cleaned). A dry run ([`check`]) walks the same path without writing.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// The size of one copied piece.
pub const PIECE: usize = 64 * 1024;
/// The longest kept `tRNS` (one alpha byte per palette entry).
const TRNS_LIMIT: u32 = 256;
/// The longest kept `PLTE` (256 entries of 3 bytes).
const PLTE_LIMIT: u32 = 768;
/// The largest PNG chunk length the format allows.
const PNG_CHUNK_LIMIT: u32 = 0x7FFF_FFFF;

/// An animated picture format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// GIF87a or GIF89a.
    Gif,
    /// PNG or APNG.
    Png,
    /// WebP.
    Webp,
}

impl Format {
    /// The format of a media type.
    pub fn of(mime: &str) -> Option<Self> {
        match mime {
            "image/gif" => Some(Self::Gif),
            "image/png" => Some(Self::Png),
            "image/webp" => Some(Self::Webp),
            _ => None,
        }
    }

    /// The extension of a cleaned copy.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Gif => "gif",
            Self::Png => "png",
            Self::Webp => "webp",
        }
    }
}

/// Why a picture is not cleaned.
#[derive(Debug, thiserror::Error)]
pub enum CleanError {
    /// The file could not be read or the copy written.
    #[error("{0}")]
    Io(std::io::Error),
    /// The file is not a well-formed picture of its format (for logs only).
    #[error("not cleanable: {0}")]
    NotCleanable(&'static str),
    /// The send was cancelled (nothing is left in the outbox).
    #[error("cancelled")]
    Cancelled,
}

impl From<std::io::Error> for CleanError {
    fn from(error: std::io::Error) -> Self {
        // A file that ends early is malformed, not an I/O failure.
        if error.kind() == std::io::ErrorKind::UnexpectedEof {
            Self::NotCleanable("the file ends early")
        } else {
            Self::Io(error)
        }
    }
}

fn refuse<T>(why: &'static str) -> Result<T, CleanError> {
    Err(CleanError::NotCleanable(why))
}

/// Sequential input in exact reads.
struct Input<R> {
    inner: R,
    piece: Vec<u8>,
}

impl<R: Read> Input<R> {
    fn new(inner: R) -> Self {
        Self { inner, piece: vec![0; PIECE] }
    }

    fn exact<const N: usize>(&mut self) -> Result<[u8; N], CleanError> {
        let mut out = [0_u8; N];
        self.inner.read_exact(&mut out)?;
        Ok(out)
    }

    fn byte(&mut self) -> Result<u8, CleanError> {
        Ok(self.exact::<1>()?[0])
    }

    /// Copies `count` bytes to `out`, or skips them, in fixed pieces.
    fn pass(&mut self, count: u64, mut out: Option<&mut Output<'_>>) -> Result<(), CleanError> {
        let mut left = count;
        while left > 0 {
            let piece = usize::try_from(left.min(PIECE as u64)).unwrap_or(PIECE);
            self.inner.read_exact(&mut self.piece[..piece])?;
            if let Some(out) = out.as_deref_mut() {
                out.write(&self.piece[..piece])?;
            }
            left -= piece as u64;
        }
        Ok(())
    }
}

/// The copy being written (or only counted, for a dry run).
struct Output<'a> {
    file: Option<&'a mut File>,
    position: u64,
}

impl Output<'_> {
    fn write(&mut self, bytes: &[u8]) -> Result<(), CleanError> {
        if let Some(file) = self.file.as_deref_mut() {
            file.write_all(bytes)?;
        }
        self.position += bytes.len() as u64;
        Ok(())
    }

    /// Writes `bytes` again at `at`, which was written before.
    fn patch(&mut self, at: u64, bytes: &[u8]) -> Result<(), CleanError> {
        if at + bytes.len() as u64 > self.position {
            return refuse("a patch past the copy");
        }
        if let Some(file) = self.file.as_deref_mut() {
            file.seek(SeekFrom::Start(at))?;
            file.write_all(bytes)?;
            file.seek(SeekFrom::Start(self.position))?;
        }
        Ok(())
    }
}

/// What a clean found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cleaned {
    /// Frames kept.
    pub frames: u64,
    /// Bytes written.
    pub length: u64,
}

fn run(format: Format, source: &Path, file: Option<&mut File>) -> Result<Cleaned, CleanError> {
    let mut input = Input::new(BufReader::new(File::open(source)?));
    let mut output = Output { file, position: 0 };
    let frames = match format {
        Format::Gif => gif(&mut input, &mut output)?,
        Format::Png => png(&mut input, &mut output)?,
        Format::Webp => webp(&mut input, &mut output)?,
    };
    if frames == 0 {
        return refuse("no frame");
    }
    Ok(Cleaned { frames, length: output.position })
}

/// Walks the picture at `source` as `format` without writing.
///
/// # Errors
///
/// The file cannot be read or is not a well-formed picture of that format.
pub fn check(format: Format, source: &Path) -> Result<Cleaned, CleanError> {
    run(format, source, None)
}

/// Writes the cleaned copy of `source` into `outbox` as
/// `<index>.<extension>` (through `<index>.part`, owner only) and answers
/// its path and what it kept. The source is only read.
///
/// # Errors
///
/// The source cannot be read, the copy cannot be written, the file is not
/// a well-formed picture of `format`, or `cancel` was set (nothing is left
/// in the outbox).
pub fn clean(
    format: Format,
    source: &Path,
    outbox: &Path,
    index: usize,
    cancel: &AtomicBool,
) -> Result<(PathBuf, Cleaned), CleanError> {
    let cancelled =
        || if cancel.load(Ordering::Relaxed) { Err(CleanError::Cancelled) } else { Ok(()) };
    cancelled()?;
    super::private_folder(outbox)?;
    let partial = outbox.join(format!("{index}.part"));
    let target = outbox.join(format!("{index}.{}", format.extension()));
    let _ = std::fs::remove_file(&partial);
    let result = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&partial)?;
        let cleaned = run(format, source, Some(&mut file))?;
        file.sync_all()?;
        drop(file);
        cancelled()?;
        let _ = std::fs::remove_file(&target);
        std::fs::rename(&partial, &target)?;
        Ok(cleaned)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    result.map(|cleaned| (target, cleaned))
}

// GIF -----------------------------------------------------------------

fn gif<R: Read>(input: &mut Input<R>, out: &mut Output<'_>) -> Result<u64, CleanError> {
    let screen = input.exact::<13>()?;
    if &screen[..6] != b"GIF87a" && &screen[..6] != b"GIF89a" {
        return refuse("not a GIF");
    }
    out.write(&screen)?;
    let flags = screen[10];
    if flags & 0x80 != 0 {
        input.pass(3 << ((flags & 0x07) + 1), Some(out))?;
    }
    let mut frames = 0_u64;
    loop {
        match input.byte()? {
            // Trailer: anything after it is not copied.
            0x3B => {
                out.write(&[0x3B])?;
                return Ok(frames);
            }
            0x2C => {
                let descriptor = input.exact::<9>()?;
                out.write(&[0x2C])?;
                out.write(&descriptor)?;
                let local = descriptor[8];
                if local & 0x80 != 0 {
                    input.pass(3 << ((local & 0x07) + 1), Some(out))?;
                }
                let code_size = input.byte()?;
                if !(1..=11).contains(&code_size) {
                    return refuse("an image code size out of range");
                }
                out.write(&[code_size])?;
                sub_blocks(input, Some(out))?;
                frames += 1;
            }
            0x21 => match input.byte()? {
                0xF9 => {
                    let control = input.exact::<6>()?;
                    // Block size 4, four bytes, terminator.
                    if control[0] != 4 || control[5] != 0 {
                        return refuse("a graphic control block of the wrong size");
                    }
                    out.write(&[0x21, 0xF9])?;
                    out.write(&control)?;
                }
                0xFF => application(input, out)?,
                // Comments, plain text and anything else.
                _ => sub_blocks(input, None)?,
            },
            _ => return refuse("an unknown GIF block"),
        }
    }
}

/// An application extension: the loop count is kept when it has its exact
/// form; everything else (XMP and other data) is dropped.
fn application<R: Read>(input: &mut Input<R>, out: &mut Output<'_>) -> Result<(), CleanError> {
    let size = input.byte()?;
    if size == 0 {
        return Ok(());
    }
    if size != 11 {
        input.pass(u64::from(size), None)?;
        return sub_blocks(input, None);
    }
    let name = input.exact::<11>()?;
    if &name != b"NETSCAPE2.0" {
        return sub_blocks(input, None);
    }
    let length = input.byte()?;
    if length == 0 {
        return Ok(());
    }
    if length != 3 {
        input.pass(u64::from(length), None)?;
        return sub_blocks(input, None);
    }
    let data = input.exact::<3>()?;
    let terminator = input.byte()?;
    if data[0] != 1 || terminator != 0 {
        // Not the loop count alone: drop it with whatever follows.
        return if terminator == 0 { Ok(()) } else { skip_after(input, terminator) };
    }
    out.write(&[0x21, 0xFF, 11])?;
    out.write(&name)?;
    out.write(&[3])?;
    out.write(&data)?;
    out.write(&[0])
}

/// Skips the rest of a sub-block chain whose next length was `length`.
fn skip_after<R: Read>(input: &mut Input<R>, length: u8) -> Result<(), CleanError> {
    input.pass(u64::from(length), None)?;
    sub_blocks(input, None)
}

/// Copies (or skips) a sub-block chain through its zero terminator.
fn sub_blocks<R: Read>(
    input: &mut Input<R>,
    mut out: Option<&mut Output<'_>>,
) -> Result<(), CleanError> {
    loop {
        let length = input.byte()?;
        if let Some(out) = out.as_deref_mut() {
            out.write(&[length])?;
        }
        if length == 0 {
            return Ok(());
        }
        input.pass(u64::from(length), out.as_deref_mut())?;
    }
}

// PNG -----------------------------------------------------------------

/// Whether a kept PNG chunk of this length is well formed.
fn png_kept(kind: &[u8; 4], length: u32) -> Option<bool> {
    Some(match kind {
        b"IHDR" => length == 13,
        b"PLTE" => length > 0 && length <= PLTE_LIMIT && length.is_multiple_of(3),
        b"IDAT" | b"fdAT" => true,
        b"IEND" => length == 0,
        b"acTL" => length == 8,
        b"fcTL" => length == 26,
        b"tRNS" => length <= TRNS_LIMIT,
        b"gAMA" => length == 4,
        b"cHRM" => length == 32,
        b"sRGB" | b"sBIT" if length == 1 => true,
        b"sBIT" => (2..=4).contains(&length),
        b"sRGB" => false,
        b"pHYs" => length == 9,
        b"bKGD" => matches!(length, 1 | 2 | 6),
        _ => return None,
    })
}

fn png<R: Read>(input: &mut Input<R>, out: &mut Output<'_>) -> Result<u64, CleanError> {
    let signature = input.exact::<8>()?;
    if signature != [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
        return refuse("not a PNG");
    }
    out.write(&signature)?;
    let mut first = true;
    let mut frames = 0_u64;
    let mut idat = false;
    loop {
        let header = input.exact::<8>()?;
        let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let kind = [header[4], header[5], header[6], header[7]];
        if length > PNG_CHUNK_LIMIT || !kind.iter().all(u8::is_ascii_alphabetic) {
            return refuse("a malformed PNG chunk");
        }
        if first != (&kind == b"IHDR") {
            return refuse("the header chunk is not first");
        }
        first = false;
        let keep = match png_kept(&kind, length) {
            Some(true) => true,
            Some(false) => return refuse("a kept PNG chunk of the wrong size"),
            // An unknown critical chunk cannot be dropped safely.
            None if kind[0].is_ascii_uppercase() => return refuse("an unknown critical chunk"),
            None => false,
        };
        match &kind {
            b"fcTL" => frames += 1,
            b"IDAT" if !idat => {
                idat = true;
                frames = frames.max(1);
            }
            _ => {}
        }
        if keep {
            out.write(&header)?;
        }
        // The payload and its check value.
        input.pass(u64::from(length) + 4, keep.then_some(&mut *out))?;
        if &kind == b"IEND" {
            return Ok(frames);
        }
    }
}

// WebP ----------------------------------------------------------------

/// One RIFF chunk header.
struct Chunk {
    kind: [u8; 4],
    header: [u8; 8],
    size: u64,
    pad: u64,
}

/// The next chunk inside `left` bytes; `left` loses the chunk and its pad
/// (the last chunk may omit the pad).
fn next_chunk<R: Read>(input: &mut Input<R>, left: &mut u64) -> Result<Chunk, CleanError> {
    if *left < 8 {
        return refuse("a chunk header is cut short");
    }
    let header = input.exact::<8>()?;
    let kind = [header[0], header[1], header[2], header[3]];
    let size = u64::from(u32::from_le_bytes([header[4], header[5], header[6], header[7]]));
    if !kind.iter().all(|b| (0x20..=0x7E).contains(b)) || size > *left - 8 {
        return refuse("a malformed WebP chunk");
    }
    let pad = (size & 1).min(*left - 8 - size);
    *left -= 8 + size + pad;
    Ok(Chunk { kind, header, size, pad })
}

fn copy_chunk<R: Read>(
    input: &mut Input<R>,
    out: &mut Output<'_>,
    chunk: &Chunk,
) -> Result<(), CleanError> {
    out.write(&chunk.header)?;
    input.pass(chunk.size, Some(out))?;
    input.pass(chunk.pad, None)?;
    if chunk.size % 2 == 1 {
        out.write(&[0])?;
    }
    Ok(())
}

fn webp<R: Read>(input: &mut Input<R>, out: &mut Output<'_>) -> Result<u64, CleanError> {
    let head = input.exact::<12>()?;
    if &head[..4] != b"RIFF" || &head[8..12] != b"WEBP" {
        return refuse("not a WebP");
    }
    let riff = u64::from(u32::from_le_bytes([head[4], head[5], head[6], head[7]]));
    if riff < 4 {
        return refuse("an empty WebP");
    }
    out.write(&head)?;
    let mut left = riff - 4;
    let mut frames = 0_u64;
    let mut still = false;
    while left > 0 {
        let chunk = next_chunk(input, &mut left)?;
        match &chunk.kind {
            b"VP8X" => {
                if chunk.size != 10 {
                    return refuse("an extended header of the wrong size");
                }
                let mut payload = input.exact::<10>()?;
                // Keep alpha (0x10) and animation (0x02); the ICC, EXIF and
                // XMP flags announce chunks that are gone, and the reserved
                // bits and bytes carry nothing.
                payload[0] &= 0x12;
                payload[1..4].fill(0);
                out.write(&chunk.header)?;
                out.write(&payload)?;
            }
            b"ANMF" => {
                frame(input, out, &chunk)?;
                frames += 1;
            }
            b"ANIM" if chunk.size != 6 => return refuse("an animation header of the wrong size"),
            b"ANIM" | b"ALPH" => copy_chunk(input, out, &chunk)?,
            b"VP8 " | b"VP8L" => {
                copy_chunk(input, out, &chunk)?;
                still = true;
            }
            _ => input.pass(chunk.size + chunk.pad, None)?,
        }
    }
    let size = out.position - 8;
    let size = u32::try_from(size).map_err(|_| CleanError::NotCleanable("too large"))?;
    out.patch(4, &size.to_le_bytes())?;
    Ok(if frames == 0 && still { 1 } else { frames })
}

/// One animation frame: its 16-byte header, then only `ALPH`, `VP8 ` and
/// `VP8L`; its size is written again for what was kept.
fn frame<R: Read>(
    input: &mut Input<R>,
    out: &mut Output<'_>,
    chunk: &Chunk,
) -> Result<(), CleanError> {
    if chunk.size < 16 {
        return refuse("a frame header is cut short");
    }
    let start = out.position;
    let header = input.exact::<16>()?;
    out.write(&chunk.header)?;
    out.write(&header)?;
    let mut inner = chunk.size - 16;
    let mut image = false;
    while inner > 0 {
        let nested = next_chunk(input, &mut inner)?;
        match &nested.kind {
            b"ALPH" => copy_chunk(input, out, &nested)?,
            b"VP8 " | b"VP8L" => {
                copy_chunk(input, out, &nested)?;
                image = true;
            }
            _ => input.pass(nested.size + nested.pad, None)?,
        }
    }
    if !image {
        return refuse("a frame without an image");
    }
    input.pass(chunk.pad, None)?;
    let size = u32::try_from(out.position - start - 8)
        .map_err(|_| CleanError::NotCleanable("too large"))?;
    out.patch(start + 4, &size.to_le_bytes())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::PathBuf;

    use image::{AnimationDecoder as _, Rgba, RgbaImage};

    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rf-clean-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        dir
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    /// A two-frame GIF with a comment, an XMP application extension, a
    /// plain-text extension, a loop count and bytes after the trailer.
    pub(crate) fn gif_with_metadata() -> Vec<u8> {
        let mut plain = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut plain);
            encoder.set_repeat(image::codecs::gif::Repeat::Infinite).expect("repeat");
            for n in 0..2_u8 {
                let frame =
                    image::Frame::new(RgbaImage::from_pixel(8, 6, Rgba([n * 120, 40, 40, 255])));
                encoder.encode_frame(frame).expect("frame");
            }
        }
        let trailer = plain.len() - 1;
        let mut out = plain[..13].to_vec();
        let flags = plain[10];
        let table = if flags & 0x80 != 0 { 3 << ((flags & 7) + 1) } else { 0 };
        out.extend_from_slice(&plain[13..13 + table]);
        out.extend_from_slice(&[0x21, 0xFE, 14]);
        out.extend_from_slice(b"COMMENT-MARKER");
        out.push(0);
        out.extend_from_slice(&[0x21, 0xFF, 11]);
        out.extend_from_slice(b"XMP DataXMP");
        out.push(26);
        out.extend_from_slice(b"<x>XMP-MARKER 41.7151</x>!");
        out.push(0);
        out.extend_from_slice(&[0x21, 0x01, 12, 0, 0, 0, 0, 8, 0, 8, 0, 1, 1, 0, 0, 10]);
        out.extend_from_slice(b"PLAIN-TEXT");
        out.push(0);
        out.extend_from_slice(&plain[13 + table..trailer]);
        out.push(0x3B);
        out.extend_from_slice(b"AFTER-TRAILER");
        out
    }

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFF_u32;
        for byte in bytes {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            }
        }
        !crc
    }

    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = u32::try_from(data.len()).expect("small").to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&crc32(&out[4..]).to_be_bytes());
        out
    }

    /// A PNG from the encoder with text, EXIF, ICC and time chunks added.
    pub(crate) fn png_with_metadata() -> Vec<u8> {
        use image::ImageEncoder as _;
        let mut plain = Vec::new();
        let picture = RgbaImage::from_pixel(4, 4, Rgba([10, 200, 10, 255]));
        image::codecs::png::PngEncoder::new(&mut plain)
            .write_image(picture.as_raw(), 4, 4, image::ExtendedColorType::Rgba8)
            .expect("encode");
        // Signature and IHDR (8 + 25), then the rest.
        let mut out = plain[..33].to_vec();
        out.extend(png_chunk(b"tEXt", b"Comment\0TEXT-MARKER"));
        out.extend(png_chunk(b"iTXt", b"XML:com.adobe.xmp\0\0\0\0\0XMP-MARKER"));
        out.extend(png_chunk(b"eXIf", b"MM\0*EXIF-MARKER"));
        out.extend(png_chunk(b"iCCP", b"ICC-MARKER\0\0xyz"));
        out.extend(png_chunk(b"tIME", &[7, 234, 11, 29, 12, 0, 0]));
        out.extend(png_chunk(b"prVt", b"PRIVATE-MARKER"));
        out.extend(png_chunk(b"gAMA", &[0, 0, 0xB1, 0x8F]));
        out.extend_from_slice(&plain[33..]);
        out
    }

    fn riff_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = kind.to_vec();
        out.extend_from_slice(&u32::try_from(data.len()).expect("small").to_le_bytes());
        out.extend_from_slice(data);
        if data.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    fn riff(chunks: &[Vec<u8>]) -> Vec<u8> {
        let body: Vec<u8> = chunks.concat();
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&u32::try_from(body.len() + 4).expect("small").to_le_bytes());
        out.extend_from_slice(b"WEBP");
        out.extend(body);
        out
    }

    /// A lossless still WebP image chunk from the encoder.
    fn vp8l(width: u32, height: u32) -> Vec<u8> {
        let mut plain = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut plain)
            .encode(
                RgbaImage::from_pixel(width, height, Rgba([30, 30, 200, 255])).as_raw(),
                width,
                height,
                image::ExtendedColorType::Rgba8,
            )
            .expect("encode");
        // The image chunk follows the 12-byte RIFF header.
        plain[12..].to_vec()
    }

    /// An animated WebP of two frames with EXIF, XMP and ICC chunks, all
    /// flags set, and a stray chunk inside a frame.
    pub(crate) fn webp_with_metadata() -> Vec<u8> {
        let image = vp8l(4, 4);
        let mut vp8x = vec![0xFF_u8, 0xAA, 0xBB, 0xCC];
        vp8x.extend_from_slice(&[3, 0, 0, 3, 0, 0]);
        let frame = |extra: bool| {
            let mut body = vec![0_u8; 16];
            body[6..9].copy_from_slice(&[3, 0, 0]);
            body[9..12].copy_from_slice(&[3, 0, 0]);
            body[12..15].copy_from_slice(&[100, 0, 0]);
            if extra {
                body.extend(riff_chunk(b"XMP ", b"FRAME-MARKER"));
            }
            body.extend_from_slice(&image);
            riff_chunk(b"ANMF", &body)
        };
        riff(&[
            riff_chunk(b"VP8X", &vp8x),
            riff_chunk(b"ICCP", b"ICC-MARKER profile"),
            riff_chunk(b"ANIM", &[0, 0, 0, 0, 0, 0]),
            frame(true),
            frame(false),
            riff_chunk(b"EXIF", b"MM\0*EXIF-MARKER GPS"),
            riff_chunk(b"XMP ", b"<x>XMP-MARKER</x>"),
        ])
    }

    fn cleaned(format: Format, bytes: &[u8], tag: &str) -> Result<(Vec<u8>, Cleaned), CleanError> {
        let dir = dir(tag);
        let source = dir.join("holiday.bin");
        std::fs::write(&source, bytes)?;
        let checked = check(format, &source);
        let result = clean(format, &source, &dir.join("outbox"), 3, &AtomicBool::new(false));
        assert_eq!(std::fs::read(&source)?, bytes, "the source is never written");
        let out = match result {
            Ok((path, found)) => {
                assert_eq!(path, dir.join("outbox").join(format!("3.{}", format.extension())));
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    let mode = std::fs::metadata(&path)?.permissions().mode();
                    assert_eq!(mode & 0o777, 0o600);
                }
                assert_eq!(checked.as_ref().ok(), Some(&found), "the dry run agrees");
                Ok((std::fs::read(&path)?, found))
            }
            Err(error) => {
                assert!(checked.is_err(), "the dry run agrees");
                let left = std::fs::read_dir(dir.join("outbox"))?.count();
                assert_eq!(left, 0, "nothing is left in the outbox");
                Err(error)
            }
        };
        let _ = std::fs::remove_dir_all(&dir);
        out
    }

    #[test]
    fn a_cancelled_clean_writes_nothing() {
        let dir = dir("cancel");
        let source = dir.join("party.gif");
        std::fs::write(&source, gif_with_metadata()).expect("write");
        let result = clean(Format::Gif, &source, &dir.join("outbox"), 0, &AtomicBool::new(true));
        assert!(matches!(result, Err(CleanError::Cancelled)), "{result:?}");
        assert!(!dir.join("outbox").exists(), "nothing is written");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_gif_keeps_its_frames_and_loop_and_loses_comments_text_and_xmp() {
        let source = gif_with_metadata();
        let (out, found) = cleaned(Format::Gif, &source, "gif").expect("clean");
        for marker in [
            b"COMMENT-MARKER".as_slice(),
            b"XMP-MARKER",
            b"PLAIN-TEXT",
            b"AFTER-TRAILER",
            b"XMP Data",
        ] {
            assert!(contains(&source, marker));
            assert!(!contains(&out, marker), "{}", String::from_utf8_lossy(marker));
        }
        assert!(contains(&out, b"NETSCAPE2.0"), "the loop count stays");
        assert_eq!(found.frames, 2);
        let decoded = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(&out))
            .expect("decoder")
            .into_frames()
            .collect_frames()
            .expect("frames");
        assert_eq!(decoded.len(), 2, "the output decodes, frame for frame");
    }

    #[test]
    fn a_png_keeps_pixels_and_colour_and_loses_text_exif_icc_and_time() {
        let source = png_with_metadata();
        let (out, found) = cleaned(Format::Png, &source, "png").expect("clean");
        for marker in [
            b"TEXT-MARKER".as_slice(),
            b"XMP-MARKER",
            b"EXIF-MARKER",
            b"ICC-MARKER",
            b"tIME",
            b"PRIVATE-MARKER",
        ] {
            assert!(contains(&source, marker));
            assert!(!contains(&out, marker), "{}", String::from_utf8_lossy(marker));
        }
        assert!(contains(&out, b"gAMA"));
        assert_eq!(found.frames, 1);
        let decoded = image::load_from_memory(&out).expect("decodes");
        assert_eq!((decoded.width(), decoded.height()), (4, 4));
    }

    #[test]
    fn a_webp_loses_exif_xmp_and_icc_and_its_flags_are_cleared() {
        let source = webp_with_metadata();
        let (out, found) = cleaned(Format::Webp, &source, "webp").expect("clean");
        for marker in [
            b"EXIF-MARKER".as_slice(),
            b"XMP-MARKER",
            b"ICC-MARKER",
            b"FRAME-MARKER",
            b"ICCP",
            b"EXIF",
        ] {
            assert!(contains(&source, marker));
            assert!(!contains(&out, marker), "{}", String::from_utf8_lossy(marker));
        }
        assert_eq!(found.frames, 2);
        let flags = &out[20..24];
        assert_eq!(flags, &[0x12, 0, 0, 0], "only alpha and animation stay");
        let size = u32::from_le_bytes([out[4], out[5], out[6], out[7]]) as usize;
        assert_eq!(size + 8, out.len(), "the RIFF size is written again");
        let decoder =
            image::codecs::webp::WebPDecoder::new(std::io::Cursor::new(&out)).expect("decoder");
        let frames = decoder.into_frames().collect_frames().expect("frames");
        assert_eq!(frames.len(), 2, "the output decodes, frame for frame");
    }

    #[test]
    fn truncated_and_malformed_pictures_are_refused() {
        let gif = gif_with_metadata();
        let png = png_with_metadata();
        let webp = webp_with_metadata();
        let cases: Vec<(&str, Format, Vec<u8>)> = vec![
            ("gif cut", Format::Gif, gif[..gif.len() / 2].to_vec()),
            ("gif no trailer", Format::Gif, gif[..gif.len() - 14].to_vec()),
            ("gif bad block", Format::Gif, [&gif[..13], &[0x99][..]].concat()),
            (
                "gif bad control",
                Format::Gif,
                [&gif[..13], &[0x21, 0xF9, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x3B][..]].concat(),
            ),
            ("png cut", Format::Png, png[..png.len() - 6].to_vec()),
            (
                "png huge chunk",
                Format::Png,
                [&png[..33], &[0xFF, 0xFF, 0xFF, 0xFF], b"IDAT"].concat(),
            ),
            (
                "png not first",
                Format::Png,
                [&png[..8], &png_chunk(b"gAMA", &[0, 0, 0, 1])[..]].concat(),
            ),
            ("png bad gamma", Format::Png, [&png[..33], &png_chunk(b"gAMA", &[0; 9])[..]].concat()),
            (
                "png unknown critical",
                Format::Png,
                [&png[..33], &png_chunk(b"ABCD", &[0; 4])[..]].concat(),
            ),
            ("webp cut", Format::Webp, webp[..webp.len() - 9].to_vec()),
            (
                "webp chunk past riff",
                Format::Webp,
                riff(&[[b"VP8L".as_slice(), &0xFFFF_FF00_u32.to_le_bytes()].concat()]),
            ),
            ("webp short vp8x", Format::Webp, riff(&[riff_chunk(b"VP8X", &[0; 4])])),
            ("webp empty frame", Format::Webp, riff(&[riff_chunk(b"ANMF", &[0; 16])])),
            ("webp no image", Format::Webp, riff(&[riff_chunk(b"EXIF", b"x")])),
            ("garbage", Format::Gif, vec![0x47; 5]),
        ];
        for (name, format, bytes) in cases {
            let result = cleaned(format, &bytes, &name.replace(' ', "-"));
            assert!(matches!(result, Err(CleanError::NotCleanable(_))), "{name}: {result:?}");
        }
    }

    #[test]
    fn a_huge_declared_length_allocates_nothing() {
        // A comment chain of many maximal sub-blocks cut short, and a WebP
        // chunk claiming 4 GiB: both are refused with the fixed piece.
        let mut gif = gif_with_metadata()[..13].to_vec();
        gif.extend_from_slice(&[0x21, 0xFE]);
        for _ in 0..1_000 {
            gif.push(255);
            gif.extend_from_slice(&[0x41; 255]);
        }
        assert!(matches!(cleaned(Format::Gif, &gif, "gif-long"), Err(CleanError::NotCleanable(_))));
        let mut webp = b"RIFF\xFF\xFF\xFF\xFFWEBP".to_vec();
        webp.extend_from_slice(b"VP8L\xF0\xFF\xFF\xFF");
        assert!(matches!(
            cleaned(Format::Webp, &webp, "webp-long"),
            Err(CleanError::NotCleanable(_))
        ));
    }
}
