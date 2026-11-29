// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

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
                if let Some((width, height)) = video_track(child.body, &mut budget, 1) {
                    header.width = Some(width);
                    header.height = Some(height);
                }
            }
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
    if timescale == 0 || duration == u64::MAX || (version == 0 && duration == u64::from(u32::MAX))
    {
        return None;
    }
    let millis = u128::from(duration) * 1_000 / u128::from(timescale);
    u64::try_from(millis).ok()
}

/// The size of a `trak` whose media handler is `vide`.
fn video_track(trak: &[u8], budget: &mut usize, depth: usize) -> Option<(u32, u32)> {
    if depth > MAX_DEPTH {
        return None;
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
    size.filter(|(w, h)| video && *w > 0 && *h > 0)
}

/// `tkhd`: width and height are 16.16 fixed point at the end of the box.
fn tkhd_size(body: &[u8]) -> Option<(u32, u32)> {
    let version = *body.first()?;
    let at = if version == 1 { 88 } else { 76 };
    Some((be32(body, at)? >> 16, be32(body, at + 4)? >> 16))
}

fn handler_is_video(mdia: &[u8], budget: &mut usize) -> bool {
    children(mdia, budget)
        .iter()
        .any(|child| &child.kind == b"hdlr" && child.body.get(8..12) == Some(b"vide".as_slice()))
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
            Mp4Header { duration_ms: Some(30_000), width: Some(1_280), height: Some(720) }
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
