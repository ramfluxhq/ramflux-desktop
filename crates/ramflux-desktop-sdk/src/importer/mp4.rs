// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! A bounded MP4 (ISO base media, QuickTime) header reader: the duration
//! from `moov/mvhd` and the pixel size from the video track's `tkhd`.
//!
//! It reads box headers only and seeks past everything else (`mdat` is
//! never read), so its cost does not depend on the file size: at most
//! [`TOP_LEVEL_BOXES`] top-level boxes are visited, `moov` is read into
//! memory only up to [`MOOV_LIMIT`], and inside it at most [`INNER_BOXES`]
//! boxes are walked, [`MAX_DEPTH`] levels deep. Every box must lie inside
//! its parent and be at least a header long, so a crafted size can neither
//! loop nor read past the end.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Top-level boxes visited before giving up on finding `moov`.
pub const TOP_LEVEL_BOXES: usize = 64;
/// The largest `moov` read.
pub const MOOV_LIMIT: u64 = 16 * 1024 * 1024;
/// Boxes walked inside `moov`.
pub const INNER_BOXES: usize = 4_096;
/// Nesting walked inside `moov`.
pub const MAX_DEPTH: usize = 8;

/// What the header says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mp4Header {
    /// The movie's duration, in milliseconds.
    pub duration_ms: Option<u64>,
    /// The video track's width in pixels.
    pub width: Option<u32>,
    /// The video track's height in pixels.
    pub height: Option<u32>,
    /// Whether the movie has a video track.
    pub video: bool,
}

/// Reads the header of the file at `path`.
///
/// # Errors
///
/// The file cannot be read, or it has no readable `moov` within the bounds.
pub fn read_header(path: &Path) -> std::io::Result<Mp4Header> {
    let mut file = std::fs::File::open(path)?;
    let length = file.metadata()?.len();
    read_from(&mut file, length)
}

fn invalid(what: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, what.to_owned())
}

/// Reads the header from `reader` holding `length` bytes.
fn read_from(reader: &mut (impl Read + Seek), length: u64) -> std::io::Result<Mp4Header> {
    let mut offset = 0_u64;
    for _ in 0..TOP_LEVEL_BOXES {
        if offset.saturating_add(8) > length {
            break;
        }
        reader.seek(SeekFrom::Start(offset))?;
        let mut head = [0_u8; 16];
        reader.read_exact(&mut head[..8])?;
        let small = u64::from(u32::from_be_bytes([head[0], head[1], head[2], head[3]]));
        let kind = [head[4], head[5], head[6], head[7]];
        let (size, header) = match small {
            0 => (length - offset, 8),
            1 => {
                reader.read_exact(&mut head[8..16])?;
                let large = u64::from_be_bytes([
                    head[8], head[9], head[10], head[11], head[12], head[13], head[14], head[15],
                ]);
                (large, 16)
            }
            n => (n, 8),
        };
        if size < header || offset.saturating_add(size) > length {
            return Err(invalid("a box runs past the file"));
        }
        if &kind == b"moov" {
            let body = size - header;
            if body > MOOV_LIMIT {
                return Err(invalid("the movie header is too large"));
            }
            let mut moov = vec![0_u8; usize::try_from(body).map_err(|_| invalid("size"))?];
            reader.read_exact(&mut moov)?;
            return Ok(parse_moov(&moov));
        }
        offset += size;
    }
    Err(invalid("no movie header"))
}

/// One box inside a buffer: its type and body.
struct Child<'a> {
    kind: [u8; 4],
    body: &'a [u8],
}

/// The boxes directly inside `data`, stopping at the first malformed one
/// or when `budget` runs out.
fn children<'a>(data: &'a [u8], budget: &mut usize) -> Vec<Child<'a>> {
    let mut out = Vec::new();
    let mut at = 0_usize;
    while at + 8 <= data.len() && *budget > 0 {
        *budget -= 1;
        let small = u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]);
        let kind = [data[at + 4], data[at + 5], data[at + 6], data[at + 7]];
        let (size, header) = match small {
            0 => (data.len() - at, 8),
            1 => {
                let Some(large) = data.get(at + 8..at + 16) else { break };
                let mut bytes = [0_u8; 8];
                bytes.copy_from_slice(large);
                match usize::try_from(u64::from_be_bytes(bytes)) {
                    Ok(size) => (size, 16),
                    Err(_) => break,
                }
            }
            n => match usize::try_from(n) {
                Ok(size) => (size, 8),
                Err(_) => break,
            },
        };
        if size < header || at.saturating_add(size) > data.len() {
            break;
        }
        out.push(Child { kind, body: &data[at + header..at + size] });
        at += size;
    }
    out
}

fn parse_moov(moov: &[u8]) -> Mp4Header {
    let mut budget = INNER_BOXES;
    let mut header = Mp4Header::default();
    for child in children(moov, &mut budget) {
        match &child.kind {
            b"mvhd" => header.duration_ms = mvhd_duration(child.body),
            b"trak" if header.width.is_none() => {
                let (video, size) = video_track(child.body, &mut budget, 1);
                header.video |= video;
                if let Some((width, height)) = size {
                    header.width = Some(width);
                    header.height = Some(height);
                }
            }
            b"trak" => header.video |= video_track(child.body, &mut budget, 1).0,
            _ => {}
        }
    }
    header
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at + 4)?;
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn be64(data: &[u8], at: usize) -> Option<u64> {
    let bytes = data.get(at..at + 8)?;
    let mut out = [0_u8; 8];
    out.copy_from_slice(bytes);
    Some(u64::from_be_bytes(out))
}

/// `mvhd`: version 0 has 32-bit times, version 1 64-bit ones.
fn mvhd_duration(body: &[u8]) -> Option<u64> {
    let version = *body.first()?;
    let (timescale, duration) = if version == 1 {
        (u64::from(be32(body, 20)?), be64(body, 24)?)
    } else {
        (u64::from(be32(body, 12)?), u64::from(be32(body, 16)?))
    };
    if timescale == 0 || duration == u64::MAX || (version == 0 && duration == u64::from(u32::MAX)) {
        return None;
    }
    let millis = u128::from(duration) * 1_000 / u128::from(timescale);
    u64::try_from(millis).ok()
}

/// Whether a `trak`'s media handler is `vide`, and its size then.
fn video_track(trak: &[u8], budget: &mut usize, depth: usize) -> (bool, Option<(u32, u32)>) {
    if depth > MAX_DEPTH {
        return (false, None);
    }
    let mut size = None;
    let mut video = false;
    for child in children(trak, budget) {
        match &child.kind {
            b"tkhd" => size = tkhd_size(child.body),
            b"mdia" => video = handler_is_video(child.body, budget),
            _ => {}
        }
    }
    (video, size.filter(|(w, h)| video && *w > 0 && *h > 0))
}

/// The largest side declared (core refuses larger ones).
pub const MAX_SIDE: u32 = 32_768;

/// `tkhd`: width and height are 16.16 fixed point at the end of the box,
/// after the display matrix; a matrix that turns the picture a quarter
/// (a portrait phone video) swaps them. A side over [`MAX_SIDE`] is no size.
fn tkhd_size(body: &[u8]) -> Option<(u32, u32)> {
    let version = *body.first()?;
    let (matrix, at) = if version == 1 { (52, 88) } else { (40, 76) };
    let (width, height) = (be32(body, at)? >> 16, be32(body, at + 4)? >> 16);
    if width > MAX_SIDE || height > MAX_SIDE {
        return None;
    }
    let (a, b) = (be32(body, matrix)?, be32(body, matrix + 4)?);
    let (c, d) = (be32(body, matrix + 12)?, be32(body, matrix + 16)?);
    let quarter = a == 0 && d == 0 && b != 0 && c != 0;
    Some(if quarter { (height, width) } else { (width, height) })
}

/// What a local file's content is, when it is a playable video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Playable {
    /// ISO base media (MP4, M4V, 3GP).
    Mp4,
    /// QuickTime.
    QuickTime,
    /// WebM (EBML with `webm` DocType and Segment).
    Webm,
}

impl Playable {
    /// The file name extension the content calls for.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::QuickTime => "mov",
            Self::Webm => "webm",
        }
    }
}

/// Brands of a playable video (major or compatible).
const VIDEO_BRANDS: [&[u8; 4]; 30] = [
    b"isom", b"iso2", b"iso3", b"iso4", b"iso5", b"iso6", b"mp41", b"mp42", b"mp71", b"avc1",
    b"hvc1", b"hev1", b"av01", b"M4V ", b"M4VH", b"M4VP", b"qt  ", b"3gp4", b"3gp5", b"3gp6",
    b"3gp7", b"3gp8", b"3gp9", b"3g2a", b"3g2b", b"3g2c", b"f4v ", b"dash", b"msdh", b"msix",
];
/// Brands of a still picture or an audio file in the same box layout.
const NOT_VIDEO_BRANDS: [&[u8; 4]; 8] =
    [b"heic", b"heix", b"mif1", b"msf1", b"avif", b"avis", b"M4A ", b"M4B "];

/// Reads an EBML variable-size integer (VINT) from `bytes` starting at `at`.
/// Returns `(value, next_offset)` on success, or `None` if malformed/truncated.
fn read_ebml_vint(bytes: &[u8], at: usize) -> Option<(u64, usize)> {
    let first = *bytes.get(at)?;
    let width = usize::try_from(first.leading_zeros()).ok()? + 1;
    if width > 8 || at + width > bytes.len() {
        return None;
    }
    let mask = if width == 8 { 0 } else { 0xFF_u8 >> width };
    let mut value = u64::from(first & mask);
    for &b in &bytes[at + 1..at + width] {
        value = (value << 8) | u64::from(b);
    }
    Some((value, at + width))
}

/// Reads an EBML element ID (preserving the leading marker bit) from `bytes` at `at`.
fn read_ebml_id(bytes: &[u8], at: usize) -> Option<(u32, usize)> {
    let first = *bytes.get(at)?;
    let width = usize::try_from(first.leading_zeros()).ok()? + 1;
    if width > 4 || at + width > bytes.len() {
        return None;
    }
    let mut id = 0_u32;
    for &b in &bytes[at..at + width] {
        id = (id << 8) | u32::from(b);
    }
    Some((id, at + width))
}

/// Checks whether `file` is a valid WebM container (bounded EBML header with
/// `DocType == "webm"` followed by a Matroska/WebM `Segment` element).
fn playable_webm(file: &mut std::fs::File, length: u64) -> bool {
    const PREFIX_CAP: usize = 4_096;
    const EBML_ID: [u8; 4] = [0x1A, 0x45, 0xDF, 0xA3];
    const SEGMENT_ID: [u8; 4] = [0x18, 0x53, 0x80, 0x67];
    const DOC_TYPE_ID: u32 = 0x4282;

    if length < 16 {
        return false;
    }
    if file.seek(SeekFrom::Start(0)).is_err() {
        return false;
    }
    let to_read = usize::try_from(length.min(PREFIX_CAP as u64)).unwrap_or(PREFIX_CAP);
    let mut buf = vec![0_u8; to_read];
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(_) => return false,
        }
    }
    let data = &buf[..filled];
    if data.get(..4) != Some(EBML_ID.as_slice()) {
        return false;
    }
    let Some((header_len, body_start)) = read_ebml_vint(data, 4) else {
        return false;
    };
    let Ok(header_len) = usize::try_from(header_len) else {
        return false;
    };
    let Some(header_end) = body_start.checked_add(header_len) else {
        return false;
    };
    if header_len < 4 || header_end > data.len() {
        return false;
    }
    // Walk direct children of the EBML header looking for DocType == "webm".
    let mut at = body_start;
    let mut is_webm = false;
    let mut steps = 0_usize;
    while at < header_end && steps < 64 {
        steps += 1;
        let Some((id, after_id)) = read_ebml_id(data, at) else {
            return false;
        };
        let Some((len, payload_start)) = read_ebml_vint(data, after_id) else {
            return false;
        };
        let Ok(len) = usize::try_from(len) else {
            return false;
        };
        let Some(payload_end) = payload_start.checked_add(len) else {
            return false;
        };
        if payload_end > header_end {
            return false;
        }
        if id == DOC_TYPE_ID {
            let doc = &data[payload_start..payload_end];
            // Strip optional trailing NUL padding per EBML string spec.
            let trimmed = doc.strip_suffix(b"\0").unwrap_or(doc);
            is_webm = trimmed == b"webm";
        }
        at = payload_end;
    }
    if !is_webm {
        return false;
    }
    // Require a Matroska/WebM Segment element right after the EBML header so a
    // bare header stub never passes.
    data.get(header_end..header_end + 4) == Some(SEGMENT_ID.as_slice())
}

/// Whether the file at `path` is, by its content alone, a video a player
/// can take: an `ftyp` first with a video brand and no still-picture or
/// audio-book brand followed by a movie box with at least one video track,
/// OR a valid WebM container (EBML header with `DocType == "webm"` followed
/// by a Segment). The name and the declared type play no part.
pub fn playable(path: &Path) -> Option<Playable> {
    let mut file = std::fs::File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    let mut head = [0_u8; 8];
    file.read_exact(&mut head).ok()?;
    if head[..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        return playable_webm(&mut file, length).then_some(Playable::Webm);
    }
    if &head[4..8] != b"ftyp" {
        return None;
    }
    let size = u64::from(u32::from_be_bytes([head[0], head[1], head[2], head[3]]));
    if !(16..=4_096).contains(&size) || size > length {
        return None;
    }
    let mut brands = vec![0_u8; usize::try_from(size - 8).ok()?];
    file.read_exact(&mut brands).ok()?;
    // Major brand, minor version, then compatible brands.
    let listed: Vec<&[u8]> = std::iter::once(&brands[..4])
        .chain(brands[8..].as_chunks::<4>().0.iter().map(<[u8; 4]>::as_slice))
        .collect();
    if listed.iter().any(|brand| NOT_VIDEO_BRANDS.iter().any(|b| b.as_slice() == *brand)) {
        return None;
    }
    if !listed.iter().any(|brand| VIDEO_BRANDS.iter().any(|b| b.as_slice() == *brand)) {
        return None;
    }
    let header = read_from(&mut file, length).ok()?;
    header.video.then_some(if &brands[..4] == b"qt  " {
        Playable::QuickTime
    } else {
        Playable::Mp4
    })
}

fn handler_is_video(mdia: &[u8], budget: &mut usize) -> bool {
    children(mdia, budget)
        .iter()
        .any(|child| &child.kind == b"hdlr" && child.body.get(8..12) == Some(b"vide".as_slice()))
}

/// Reads the header of a file held in memory (tests).
#[cfg(test)]
pub(crate) fn read_from_bytes(bytes: &[u8]) -> std::io::Result<Mp4Header> {
    read_from(&mut std::io::Cursor::new(bytes), bytes.len() as u64)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Cursor;

    use super::*;

    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = u32::try_from(body.len() + 8).expect("small").to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    fn mvhd(timescale: u32, duration: u32) -> Vec<u8> {
        let mut body = vec![0_u8; 100];
        body[12..16].copy_from_slice(&timescale.to_be_bytes());
        body[16..20].copy_from_slice(&duration.to_be_bytes());
        boxed(b"mvhd", &body)
    }

    fn trak(handler: &[u8; 4], width: u32, height: u32) -> Vec<u8> {
        let mut tkhd = vec![0_u8; 84];
        tkhd[76..80].copy_from_slice(&(width << 16).to_be_bytes());
        tkhd[80..84].copy_from_slice(&(height << 16).to_be_bytes());
        let mut hdlr = vec![0_u8; 24];
        hdlr[8..12].copy_from_slice(handler);
        let mdia = boxed(b"mdia", &boxed(b"hdlr", &hdlr));
        let mut body = boxed(b"tkhd", &tkhd);
        body.extend(mdia);
        boxed(b"trak", &body)
    }

    /// A minimal MP4: `ftyp`, a large `mdat`, then `moov` with an audio and
    /// a video track (the layout of a camera file).
    pub(crate) fn sample_mp4(seconds: u32, width: u32, height: u32) -> Vec<u8> {
        let mut file = boxed(b"ftyp", b"isom\0\0\x02\0isomiso2");
        file.extend(boxed(b"mdat", &vec![0xAB; 4_096]));
        let mut moov = mvhd(600, seconds * 600);
        moov.extend(trak(b"soun", 0, 0));
        moov.extend(trak(b"vide", width, height));
        file.extend(boxed(b"moov", &moov));
        file
    }

    fn read(bytes: &[u8]) -> std::io::Result<Mp4Header> {
        read_from(&mut Cursor::new(bytes), bytes.len() as u64)
    }

    #[test]
    fn duration_and_video_size_come_from_the_header() {
        let header = read(&sample_mp4(30, 1_280, 720)).expect("header");
        assert_eq!(
            header,
            Mp4Header {
                duration_ms: Some(30_000),
                width: Some(1_280),
                height: Some(720),
                video: true
            }
        );
    }

    #[test]
    fn a_box_that_runs_past_the_file_is_refused() {
        let mut bytes = boxed(b"ftyp", b"isom");
        bytes.extend_from_slice(&0xFFFF_FFF0_u32.to_be_bytes());
        bytes.extend_from_slice(b"mdat");
        assert!(read(&bytes).is_err());
    }

    #[test]
    fn a_zero_sized_or_undersized_box_cannot_loop() {
        // A size of 4 is shorter than its own header.
        let mut bytes = boxed(b"ftyp", b"isom");
        bytes.extend_from_slice(&4_u32.to_be_bytes());
        bytes.extend_from_slice(b"free");
        assert!(read(&bytes).is_err());
        // Endless empty boxes give up after the top-level bound.
        let many: Vec<u8> = (0..1_000).flat_map(|_| boxed(b"free", &[])).collect();
        assert!(read(&many).is_err());
        // Crafted inner boxes stop at the first malformed one.
        let mut moov = mvhd(1_000, 5_000);
        moov.extend_from_slice(&3_u32.to_be_bytes());
        moov.extend_from_slice(b"trak");
        let header = read(&boxed(b"moov", &moov)).expect("header");
        assert_eq!(header.duration_ms, Some(5_000));
        assert_eq!(header.width, None);
    }

    #[test]
    fn a_huge_movie_header_is_not_read() {
        let mut bytes = (u32::try_from(MOOV_LIMIT).expect("fits") + 100).to_be_bytes().to_vec();
        bytes.extend_from_slice(b"moov");
        bytes.resize(usize::try_from(MOOV_LIMIT).expect("fits") + 100, 0);
        assert!(read(&bytes).is_err());
    }

    /// A minimal valid WebM container: EBML header with DocType `"webm"` and a
    /// Segment header.
    pub(crate) fn sample_webm() -> Vec<u8> {
        let mut bytes = Vec::new();
        // EBML header ID + VINT size 7: DocType ID (0x42 0x82) + VINT len 4 (0x84) + "webm"
        bytes.extend_from_slice(&[0x1A, 0x45, 0xDF, 0xA3, 0x87]);
        bytes.extend_from_slice(&[0x42, 0x82, 0x84, b'w', b'e', b'b', b'm']);
        // Matroska/WebM Segment ID + VINT size + minimal payload
        bytes.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x84, 0x00, 0x00, 0x00, 0x00]);
        bytes
    }

    #[test]
    fn phone_hevc_brands_and_webm_pass_while_corrupt_and_matroska_fail_closed() {
        let dir = std::env::temp_dir().join(format!("rf-mp4-playable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");

        // Extensionless phone-recorded HEVC MP4 (`hvc1` major brand, no compatible brands).
        let mut hevc = boxed(b"ftyp", b"hvc1\0\0\0\0");
        hevc.extend(boxed(b"mdat", &[0x01; 64]));
        let mut moov = mvhd(1_000, 2_000);
        moov.extend(trak(b"vide", 1_920, 1_080));
        hevc.extend(boxed(b"moov", &moov));
        let extless_mp4 = dir.join("cache_blob_0");
        std::fs::write(&extless_mp4, &hevc).expect("write");
        assert_eq!(playable(&extless_mp4), Some(Playable::Mp4));

        // Valid extensionless WebM.
        let extless_webm = dir.join("cache_blob_1");
        std::fs::write(&extless_webm, sample_webm()).expect("write");
        assert_eq!(playable(&extless_webm), Some(Playable::Webm));

        // Negative controls: bare EBML stub, non-webm Matroska DocType, and WebM without Segment.
        let bare = dir.join("bare.webm");
        std::fs::write(&bare, [0x1A, 0x45, 0xDF, 0xA3, 0x9F]).expect("write");
        assert_eq!(playable(&bare), None, "truncated EBML stub must fail closed");

        let mkv = dir.join("other.webm");
        let mut mkv_bytes = vec![0x1A, 0x45, 0xDF, 0xA3, 0x8B, 0x42, 0x82, 0x88];
        mkv_bytes.extend_from_slice(b"matroska");
        mkv_bytes.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x81, 0x00]);
        std::fs::write(&mkv, &mkv_bytes).expect("write");
        assert_eq!(playable(&mkv), None, "non-webm DocType must fail closed");

        let no_segment = dir.join("noseg.webm");
        std::fs::write(
            &no_segment,
            [0x1A, 0x45, 0xDF, 0xA3, 0x87, 0x42, 0x82, 0x84, b'w', b'e', b'b', b'm', 0, 0, 0, 0],
        )
        .expect("write");
        assert_eq!(playable(&no_segment), None, "EBML without Segment must fail closed");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deep_nesting_is_bounded() {
        let mut inner = trak(b"vide", 640, 480);
        for _ in 0..(INNER_BOXES + 10) {
            inner = boxed(b"free", &inner);
            if inner.len() > 200_000 {
                break;
            }
        }
        let header = read(&boxed(b"moov", &inner)).expect("header");
        assert_eq!(header, Mp4Header::default(), "nothing outside the known path is walked");
    }
}
