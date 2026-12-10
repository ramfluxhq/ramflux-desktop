// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The video cleaner: an MP4 or QuickTime file (ISO base media) loses its
//! metadata in a copy, in place, without changing its length, so every
//! sample offset stays valid and no frame is touched.
//!
//! | box or field | what happens |
//! |---|---|
//! | `udta`, `meta`, `uuid`, `prft`, `emsg`, and any box not needed to play (top level, `moov`, `trak`) | renamed `free`, body zeroed |
//! | `udta`, `meta`, `uuid`, `prft`, `emsg` in `mdia`, `minf`, `moof`, `traf` | renamed `free`, body zeroed |
//! | `free`, `skip`, `wide` | body zeroed |
//! | creation and modification times of `mvhd`, `tkhd`, `mdhd` | set to 0 |
//! | a track whose handler is not `vide` or `soun` (timed metadata, GPS, timecode, text) | the `trak` renamed `free` and zeroed, and each of its samples zeroed in `mdat` |
//! | everything else (`ftyp`, `mdat`, the sample tables, codec data with colour, the rotation matrix, edit lists, fragments) | kept byte for byte |
//!
//! Nothing here trusts a length: every box must lie inside its parent and
//! the file, 64-bit sizes and size 0 ("to the end") are read, the walk
//! follows a fixed path (`moov` → `trak` → `mdia` → `minf` → `stbl`, and
//! `moof` → `traf`), so it never goes deeper than a sample table (six
//! levels) whatever the file nests, and each
//! container, the file and the sample tables have their own ceiling (the
//! constants below). Memory is bounded: `moov` is read up to
//! [`MOOV_LIMIT`], a `moof` up to [`MOOF_LIMIT`], everything else is
//! skipped by seeking or zeroed in fixed pieces. A file that breaks any
//! rule is not cleanable, and is then never sent as a video.
//!
//! The work runs on a copy (a clone where the file system has one) in the
//! send's outbox: the person's own file is only read. After patching, the
//! copy is walked again and must show no metadata box, no foreign track and
//! no time left.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Top-level boxes walked.
pub const TOP_LEVEL_BOXES: usize = 1_000_000;
/// The largest `moov` read.
pub const MOOV_LIMIT: u64 = super::mp4::MOOV_LIMIT;
/// The largest `moof` read.
pub const MOOF_LIMIT: u64 = 1024 * 1024;
/// Boxes directly inside one container.
pub const CONTAINER_BOXES: usize = 4_096;
/// Boxes walked inside one `moov` or `moof`, all levels together.
pub const WALK_BOXES: usize = 262_144;
/// `mdat` boxes in one file.
pub const MDAT_BOXES: usize = 4_096;
/// Samples of one removed track.
pub const TRACK_SAMPLES: u64 = 16 * 1024 * 1024;
/// Byte ranges zeroed for removed tracks, after merging neighbours.
pub const ZERO_RANGES: usize = 262_144;

/// The size of one zeroing write.
const PIECE: usize = 64 * 1024;

/// Why a video is not cleaned.
#[derive(Debug, thiserror::Error)]
pub enum VideoError {
    /// The copy could not be read or written.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// The file breaks a rule of the walk (the reason is for logs only).
    #[error("not cleanable: {0}")]
    NotCleanable(&'static str),
    /// The send was cancelled (nothing is left in the outbox).
    #[error("cancelled")]
    Cancelled,
}

fn refuse<T>(why: &'static str) -> Result<T, VideoError> {
    Err(VideoError::NotCleanable(why))
}

/// One change to the copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Patch {
    /// The four type bytes at this offset become `free`.
    Free(u64),
    /// This many bytes from this offset become zero.
    Zero { at: u64, len: u64 },
}

/// What a walk found and what must change.
#[derive(Debug, Default)]
struct Walk {
    patches: Vec<Patch>,
    /// Boxes renamed (metadata, foreign tracks, unknown boxes).
    renamed: usize,
    /// Times that are not zero yet.
    times: usize,
    /// Whether the file is fragmented (`mvex` in `moov`, or a `moof`).
    fragmented: bool,
    /// Whether a foreign track was found.
    foreign: bool,
    /// The `mdat` bodies, as `[start, end)`.
    mdats: Vec<(u64, u64)>,
    /// Sample ranges of foreign tracks, `[start, end)`, merged.
    samples: Vec<(u64, u64)>,
}

impl Walk {
    fn rename(&mut self, start: u64, header: u64, end: u64) {
        self.renamed += 1;
        self.patches.push(Patch::Free(start + 4));
        self.zero(start + header, end);
    }

    fn zero(&mut self, from: u64, to: u64) {
        if to > from {
            self.patches.push(Patch::Zero { at: from, len: to - from });
        }
    }
}

/// One box header.
#[derive(Debug, Clone, Copy)]
struct Head {
    kind: [u8; 4],
    /// Header length (8, 16 with a 64-bit size).
    header: u64,
    /// Whole box length.
    size: u64,
}

/// Reads the box header at the start of `bytes`, `remaining` bytes being
/// left in the parent (or the file). `None` when it does not fit.
fn head(bytes: &[u8], remaining: u64) -> Result<Head, VideoError> {
    if remaining < 8 || bytes.len() < 8 {
        return refuse("a box header is cut short");
    }
    let small = u64::from(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
    let kind = [bytes[4], bytes[5], bytes[6], bytes[7]];
    let (size, header) = match small {
        0 => (remaining, 8),
        1 => {
            let Some(large) = bytes.get(8..16) else { return refuse("a large size is cut short") };
            let mut raw = [0_u8; 8];
            raw.copy_from_slice(large);
            (u64::from_be_bytes(raw), 16)
        }
        n => (n, 8),
    };
    if size < header || size > remaining {
        return refuse("a box runs past its parent");
    }
    Ok(Head { kind, header, size })
}

/// Walks the file `reader` of `length` bytes.
fn walk(reader: &mut (impl Read + Seek), length: u64) -> Result<Walk, VideoError> {
    let mut walk = Walk::default();
    let mut moov = false;
    let mut at = 0_u64;
    let mut boxes = 0_usize;
    while at < length {
        boxes += 1;
        if boxes > TOP_LEVEL_BOXES {
            return refuse("too many top-level boxes");
        }
        let remaining = length - at;
        let mut raw = [0_u8; 16];
        let wanted = usize::try_from(remaining.min(16)).unwrap_or(16);
        reader.seek(SeekFrom::Start(at))?;
        reader.read_exact(&mut raw[..wanted])?;
        let head = head(&raw[..wanted], remaining)?;
        let body = (at + head.header, at + head.size);
        match &head.kind {
            b"ftyp" | b"styp" | b"sidx" | b"ssix" | b"mfra" => {}
            b"mdat" => {
                if walk.mdats.len() >= MDAT_BOXES {
                    return refuse("too many media data boxes");
                }
                walk.mdats.push(body);
            }
            b"moov" => {
                if moov {
                    return refuse("two movie boxes");
                }
                moov = true;
                let buffer = read_body(reader, body, MOOV_LIMIT)?;
                walk_moov(&buffer, body.0, &mut walk)?;
            }
            b"moof" => {
                walk.fragmented = true;
                let buffer = read_body(reader, body, MOOF_LIMIT)?;
                walk_moof(&buffer, body.0, &mut walk)?;
            }
            b"free" | b"skip" | b"wide" => walk.zero(body.0, body.1),
            // Metadata, and any box a player does not need.
            _ => walk.rename(at, head.header, at + head.size),
        }
        at += head.size;
    }
    if !moov {
        return refuse("no movie box");
    }
    if walk.foreign && walk.fragmented {
        return refuse("a foreign track in a fragmented file");
    }
    for &(from, to) in &walk.samples {
        if !walk.mdats.iter().any(|&(start, end)| from >= start && to <= end) {
            return refuse("a sample lies outside the media data");
        }
    }
    let samples = std::mem::take(&mut walk.samples);
    for (from, to) in samples {
        walk.zero(from, to);
    }
    Ok(walk)
}

fn read_body(
    reader: &mut (impl Read + Seek),
    (from, to): (u64, u64),
    limit: u64,
) -> Result<Vec<u8>, VideoError> {
    let len = to - from;
    if len > limit {
        return refuse("a box is larger than its ceiling");
    }
    let mut buffer =
        vec![0_u8; usize::try_from(len).map_err(|_| VideoError::NotCleanable("size"))?];
    reader.seek(SeekFrom::Start(from))?;
    reader.read_exact(&mut buffer)?;
    Ok(buffer)
}

/// One child box inside a buffer: positions are buffer offsets.
#[derive(Debug, Clone, Copy)]
struct Child {
    kind: [u8; 4],
    start: usize,
    header: usize,
    end: usize,
}

impl Child {
    fn body<'a>(&self, buffer: &'a [u8]) -> &'a [u8] {
        &buffer[self.start + self.header..self.end]
    }
}

/// The boxes directly inside `buffer[from..to]`. Trailing zero bytes
/// shorter than a header are allowed (some writers pad); anything else that
/// does not parse refuses the file.
fn children(
    buffer: &[u8],
    (from, to): (usize, usize),
    budget: &mut usize,
) -> Result<Vec<Child>, VideoError> {
    let mut out = Vec::new();
    let mut at = from;
    while at < to {
        let remaining = to - at;
        if remaining < 8 {
            if buffer[at..to].iter().all(|b| *b == 0) {
                break;
            }
            return refuse("trailing bytes in a container");
        }
        if out.len() >= CONTAINER_BOXES {
            return refuse("too many boxes in a container");
        }
        if *budget == 0 {
            return refuse("too many boxes in a movie box");
        }
        *budget -= 1;
        let head = head(&buffer[at..to], remaining as u64)?;
        let (header, size) = (
            usize::try_from(head.header).map_err(|_| VideoError::NotCleanable("size"))?,
            usize::try_from(head.size).map_err(|_| VideoError::NotCleanable("size"))?,
        );
        out.push(Child { kind: head.kind, start: at, header, end: at + size });
        at += size;
    }
    Ok(out)
}

/// The buffer of a walked box and its offset in the file.
struct Area<'a> {
    buffer: &'a [u8],
    base: u64,
}

impl Area<'_> {
    fn file(&self, at: usize) -> u64 {
        self.base + at as u64
    }

    fn rename(&self, child: &Child, walk: &mut Walk) {
        walk.rename(self.file(child.start), child.header as u64, self.file(child.end));
    }

    fn zero_body(&self, child: &Child, walk: &mut Walk) {
        walk.zero(self.file(child.start + child.header), self.file(child.end));
    }

    /// Zeroes the creation and modification times of a `mvhd`, `tkhd` or
    /// `mdhd` (version 0: 32-bit at body offsets 4 and 8; version 1: 64-bit
    /// at 4 and 12).
    fn times(&self, child: &Child, walk: &mut Walk) -> Result<(), VideoError> {
        let body = child.body(self.buffer);
        let width = match body.first() {
            Some(0) => 4,
            Some(1) => 8,
            _ => return refuse("an unknown header version"),
        };
        if body.len() < 4 + 2 * width {
            return refuse("a header is cut short");
        }
        for offset in [4, 4 + width] {
            if body[offset..offset + width].iter().any(|b| *b != 0) {
                walk.times += 1;
                let at = self.file(child.start + child.header + offset);
                walk.patches.push(Patch::Zero { at, len: width as u64 });
            }
        }
        Ok(())
    }
}

fn is_metadata(kind: &[u8; 4]) -> bool {
    matches!(kind, b"udta" | b"meta" | b"uuid" | b"prft" | b"emsg")
}

fn is_padding(kind: &[u8; 4]) -> bool {
    matches!(kind, b"free" | b"skip" | b"wide")
}

fn walk_moov(buffer: &[u8], base: u64, walk: &mut Walk) -> Result<(), VideoError> {
    let area = Area { buffer, base };
    let mut budget = WALK_BOXES;
    for child in children(buffer, (0, buffer.len()), &mut budget)? {
        match &child.kind {
            b"mvhd" => area.times(&child, walk)?,
            b"trak" => walk_trak(&area, &child, &mut budget, walk)?,
            b"mvex" => walk.fragmented = true,
            b"iods" => {}
            kind if is_padding(kind) => area.zero_body(&child, walk),
            _ => area.rename(&child, walk),
        }
    }
    Ok(())
}

/// The sample tables of a track, as buffer children.
#[derive(Debug, Default, Clone, Copy)]
struct Tables {
    stsc: Option<Child>,
    stsz: Option<Child>,
    stz2: Option<Child>,
    stco: Option<Child>,
    co64: Option<Child>,
}

fn walk_trak(
    area: &Area<'_>,
    trak: &Child,
    budget: &mut usize,
    walk: &mut Walk,
) -> Result<(), VideoError> {
    // The track's own changes are kept apart: a foreign track is zeroed
    // whole instead.
    let mut own = Walk::default();
    let mut handler = None;
    let mut tables = Tables::default();
    for child in children(area.buffer, (trak.start + trak.header, trak.end), budget)? {
        match &child.kind {
            b"tkhd" => area.times(&child, &mut own)?,
            b"mdia" => walk_mdia(area, &child, budget, &mut own, &mut handler, &mut tables)?,
            b"edts" | b"tref" | b"tapt" | b"load" => {}
            kind if is_padding(kind) => area.zero_body(&child, &mut own),
            _ => area.rename(&child, &mut own),
        }
    }
    if matches!(handler, Some(kind) if &kind == b"vide" || &kind == b"soun") {
        walk.renamed += own.renamed;
        walk.times += own.times;
        walk.patches.extend(own.patches);
        return Ok(());
    }
    walk.foreign = true;
    area.rename(trak, walk);
    sample_ranges(area.buffer, &tables, &mut walk.samples)
}

fn walk_mdia(
    area: &Area<'_>,
    mdia: &Child,
    budget: &mut usize,
    walk: &mut Walk,
    handler: &mut Option<[u8; 4]>,
    tables: &mut Tables,
) -> Result<(), VideoError> {
    for child in children(area.buffer, (mdia.start + mdia.header, mdia.end), budget)? {
        match &child.kind {
            b"mdhd" => area.times(&child, walk)?,
            b"hdlr" => {
                if handler.is_some() {
                    return refuse("two media handlers");
                }
                let body = child.body(area.buffer);
                let Some(kind) = body.get(8..12) else { return refuse("a handler is cut short") };
                *handler = Some([kind[0], kind[1], kind[2], kind[3]]);
            }
            b"minf" => {
                for inner in children(area.buffer, (child.start + child.header, child.end), budget)?
                {
                    match &inner.kind {
                        b"stbl" => {
                            *tables = stbl(area.buffer, &inner, budget)?;
                        }
                        kind if is_metadata(kind) => area.rename(&inner, walk),
                        kind if is_padding(kind) => area.zero_body(&inner, walk),
                        _ => {}
                    }
                }
            }
            kind if is_metadata(kind) => area.rename(&child, walk),
            kind if is_padding(kind) => area.zero_body(&child, walk),
            _ => {}
        }
    }
    Ok(())
}

fn stbl(buffer: &[u8], stbl: &Child, budget: &mut usize) -> Result<Tables, VideoError> {
    let mut tables = Tables::default();
    for child in children(buffer, (stbl.start + stbl.header, stbl.end), budget)? {
        let slot = match &child.kind {
            b"stsc" => &mut tables.stsc,
            b"stsz" => &mut tables.stsz,
            b"stz2" => &mut tables.stz2,
            b"stco" => &mut tables.stco,
            b"co64" => &mut tables.co64,
            _ => continue,
        };
        if slot.is_some() {
            return refuse("a sample table appears twice");
        }
        *slot = Some(child);
    }
    Ok(tables)
}

fn walk_moof(buffer: &[u8], base: u64, walk: &mut Walk) -> Result<(), VideoError> {
    let area = Area { buffer, base };
    let mut budget = WALK_BOXES;
    for child in children(buffer, (0, buffer.len()), &mut budget)? {
        match &child.kind {
            b"traf" => {
                for inner in children(buffer, (child.start + child.header, child.end), &mut budget)?
                {
                    match &inner.kind {
                        kind if is_metadata(kind) => area.rename(&inner, walk),
                        kind if is_padding(kind) => area.zero_body(&inner, walk),
                        _ => {}
                    }
                }
            }
            kind if is_metadata(kind) => area.rename(&child, walk),
            kind if is_padding(kind) => area.zero_body(&child, walk),
            _ => {}
        }
    }
    Ok(())
}

fn be32(data: &[u8], at: usize) -> Result<u32, VideoError> {
    match data.get(at..at + 4) {
        Some(b) => Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]])),
        None => refuse("a sample table is cut short"),
    }
}

fn be64(data: &[u8], at: usize) -> Result<u64, VideoError> {
    match data.get(at..at + 8) {
        Some(b) => {
            let mut raw = [0_u8; 8];
            raw.copy_from_slice(b);
            Ok(u64::from_be_bytes(raw))
        }
        None => refuse("a sample table is cut short"),
    }
}

/// The sample sizes of a track: one size for all, or a table.
enum Sizes<'a> {
    Constant(u64),
    /// Entries of `bits` bits each, packed big-endian.
    Table {
        data: &'a [u8],
        bits: usize,
    },
}

impl Sizes<'_> {
    fn get(&self, index: u64) -> Result<u64, VideoError> {
        match self {
            Self::Constant(size) => Ok(*size),
            Self::Table { data, bits } => {
                let index = usize::try_from(index).map_err(|_| VideoError::NotCleanable("size"))?;
                match bits {
                    32 => be32(data, index * 4).map(u64::from),
                    16 => match data.get(index * 2..index * 2 + 2) {
                        Some(b) => Ok(u64::from(u16::from_be_bytes([b[0], b[1]]))),
                        None => refuse("a sample table is cut short"),
                    },
                    8 => data
                        .get(index)
                        .map(|b| u64::from(*b))
                        .ok_or(VideoError::NotCleanable("size")),
                    _ => match data.get(index / 2) {
                        Some(b) => Ok(u64::from(if index % 2 == 0 { b >> 4 } else { b & 0x0F })),
                        None => refuse("a sample table is cut short"),
                    },
                }
            }
        }
    }
}

/// Collects the byte ranges of a removed track's samples into `out`.
fn sample_ranges(
    buffer: &[u8],
    tables: &Tables,
    out: &mut Vec<(u64, u64)>,
) -> Result<(), VideoError> {
    let offsets = tables.stco.or(tables.co64);
    let sizes = tables.stsz.or(tables.stz2);
    let (stsc, sizes, offsets) = match (tables.stsc, sizes, offsets) {
        (None, None, None) => return Ok(()),
        (Some(stsc), Some(sizes), Some(offsets)) => (stsc, sizes, offsets),
        _ => return refuse("a track's sample tables are incomplete"),
    };
    if tables.stco.is_some() && tables.co64.is_some() {
        return refuse("two chunk offset tables");
    }
    if tables.stsz.is_some() && tables.stz2.is_some() {
        return refuse("two sample size tables");
    }
    // Chunk offsets.
    let chunk_body = offsets.body(buffer);
    let wide = &offsets.kind == b"co64";
    let chunks = u64::from(be32(chunk_body, 4)?);
    let entry = if wide { 8 } else { 4 };
    if chunks.saturating_mul(entry) > (chunk_body.len() as u64).saturating_sub(8) {
        return refuse("more chunks than the table holds");
    }
    // Sample sizes.
    let size_body = sizes.body(buffer);
    let (sizes, count) = if &sizes.kind == b"stsz" {
        let constant = u64::from(be32(size_body, 4)?);
        let count = u64::from(be32(size_body, 8)?);
        if constant == 0 {
            if count.saturating_mul(4) > (size_body.len() as u64).saturating_sub(12) {
                return refuse("more samples than the table holds");
            }
            (Sizes::Table { data: &size_body[12..], bits: 32 }, count)
        } else {
            (Sizes::Constant(constant), count)
        }
    } else {
        let Some(&bits) = size_body.get(7) else { return refuse("a sample table is cut short") };
        if !matches!(bits, 4 | 8 | 16) {
            return refuse("an unknown sample size width");
        }
        let count = u64::from(be32(size_body, 8)?);
        let needed = count.saturating_mul(u64::from(bits)).div_ceil(8);
        if needed > (size_body.len() as u64).saturating_sub(12) {
            return refuse("more samples than the table holds");
        }
        (Sizes::Table { data: &size_body[12..], bits: usize::from(bits) }, count)
    };
    if count > TRACK_SAMPLES {
        return refuse("too many samples in a removed track");
    }
    // Samples per chunk.
    let stsc_body = stsc.body(buffer);
    let runs = u64::from(be32(stsc_body, 4)?);
    if runs.saturating_mul(12) > (stsc_body.len() as u64).saturating_sub(8) {
        return refuse("more chunk runs than the table holds");
    }
    let run = |index: u64| -> Result<(u64, u64), VideoError> {
        let at = 8 + usize::try_from(index * 12).map_err(|_| VideoError::NotCleanable("size"))?;
        Ok((u64::from(be32(stsc_body, at)?), u64::from(be32(stsc_body, at + 4)?)))
    };
    if chunks > 0 && (runs == 0 || run(0)?.0 != 1) {
        return refuse("the chunk runs do not start at the first chunk");
    }
    let mut current = 0_u64;
    let mut sample = 0_u64;
    for chunk in 1..=chunks {
        while current + 1 < runs {
            let (first, _) = run(current + 1)?;
            if first <= run(current)?.0 {
                return refuse("chunk runs out of order");
            }
            if first > chunk {
                break;
            }
            current += 1;
        }
        let per_chunk = run(current)?.1;
        if per_chunk > count - sample {
            return refuse("more samples in chunks than in the size table");
        }
        let index = usize::try_from(chunk - 1).map_err(|_| VideoError::NotCleanable("size"))?;
        let start = if wide {
            be64(chunk_body, 8 + index * 8)?
        } else {
            u64::from(be32(chunk_body, 8 + index * 4)?)
        };
        let length = match sizes {
            Sizes::Constant(size) => {
                size.checked_mul(per_chunk).ok_or(VideoError::NotCleanable("size"))?
            }
            Sizes::Table { .. } => {
                let mut total = 0_u64;
                for n in sample..sample + per_chunk {
                    total =
                        total.checked_add(sizes.get(n)?).ok_or(VideoError::NotCleanable("size"))?;
                }
                total
            }
        };
        sample += per_chunk;
        let end = start.checked_add(length).ok_or(VideoError::NotCleanable("size"))?;
        if length == 0 {
            continue;
        }
        match out.last_mut() {
            Some(last) if start >= last.0 && start <= last.1 => last.1 = last.1.max(end),
            _ => {
                if out.len() >= ZERO_RANGES {
                    return refuse("too many sample ranges");
                }
                out.push((start, end));
            }
        }
    }
    Ok(())
}

fn apply(file: &mut File, patches: &[Patch]) -> std::io::Result<()> {
    let zeros = vec![0_u8; PIECE];
    for patch in patches {
        match *patch {
            Patch::Free(at) => {
                file.seek(SeekFrom::Start(at))?;
                file.write_all(b"free")?;
            }
            Patch::Zero { at, len } => {
                file.seek(SeekFrom::Start(at))?;
                let mut left = len;
                while left > 0 {
                    let piece = usize::try_from(left.min(PIECE as u64)).unwrap_or(PIECE);
                    file.write_all(&zeros[..piece])?;
                    left -= piece as u64;
                }
            }
        }
    }
    Ok(())
}

/// Checks that the video at `path` can be cleaned, without writing.
///
/// # Errors
///
/// The file cannot be read, or it breaks a rule of the walk.
pub fn check(path: &Path) -> Result<(), VideoError> {
    let mut file = std::io::BufReader::new(File::open(path)?);
    let length = file.get_ref().metadata()?.len();
    walk(&mut file, length).map(|_| ())
}

/// Writes the cleaned copy of `source` into `outbox` as `<index>.<extension>`
/// (through `<index>.part`, owner only) and answers its path. The source is
/// only read.
///
/// # Errors
///
/// The source cannot be read, the copy cannot be written, the file breaks
/// a rule of the walk, or `cancel` was set (nothing is left in the outbox
/// then).
pub fn clean(
    source: &Path,
    outbox: &Path,
    index: usize,
    extension: &str,
    cancel: &AtomicBool,
) -> Result<PathBuf, VideoError> {
    cancelled(cancel)?;
    super::private_folder(outbox)?;
    let partial = outbox.join(format!("{index}.part"));
    let target = outbox.join(format!("{index}.{extension}"));
    let _ = std::fs::remove_file(&partial);
    let result = clean_into(source, &partial, &target, cancel);
    if result.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    result.map(|()| target)
}

fn cancelled(cancel: &AtomicBool) -> Result<(), VideoError> {
    if cancel.load(Ordering::Relaxed) { Err(VideoError::Cancelled) } else { Ok(()) }
}

fn clean_into(
    source: &Path,
    partial: &Path,
    target: &Path,
    cancel: &AtomicBool,
) -> Result<(), VideoError> {
    // A clone where the file system has one (APFS), else a plain copy; the
    // walk reads the copy, so a source changed meanwhile cannot slip past.
    std::fs::copy(source, partial)?;
    super::restrict(partial, 0o600);
    cancelled(cancel)?;
    let mut file = std::fs::OpenOptions::new().read(true).write(true).open(partial)?;
    let length = file.metadata()?.len();
    let found = walk(&mut std::io::BufReader::new(&mut file), length)?;
    apply(&mut file, &found.patches)?;
    file.sync_all()?;
    // The cleaned copy must show nothing left to clean.
    let again = walk(&mut std::io::BufReader::new(&mut file), length)?;
    if again.renamed != 0 || again.times != 0 || again.foreign || file.metadata()?.len() != length {
        return refuse("the cleaned copy still carries metadata");
    }
    drop(file);
    cancelled(cancel)?;
    let _ = std::fs::remove_file(target);
    std::fs::rename(partial, target)?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Cursor;

    use super::*;

    pub(crate) fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = u32::try_from(body.len() + 8).expect("small").to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    fn full(version: u8, rest: &[u8]) -> Vec<u8> {
        let mut body = vec![version, 0, 0, 0];
        body.extend_from_slice(rest);
        body
    }

    /// `mvhd`, `tkhd` or `mdhd` body with non-zero times.
    fn timed(version: u8, length: usize) -> Vec<u8> {
        let mut body = vec![0x5A_u8; length];
        body[..4].copy_from_slice(&[version, 0, 0, 0]);
        body
    }

    /// The rotation matrix of a portrait phone video (90°).
    pub(crate) const ROTATION: [u8; 36] = [
        0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0xFF, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0x40, 0, 0, 0,
    ];

    fn tkhd(version: u8, width: u32, height: u32) -> Vec<u8> {
        let (length, matrix) = if version == 1 { (92, 52) } else { (80, 40) };
        let mut body = timed(version, length + 4);
        body[matrix..matrix + 36].copy_from_slice(&ROTATION);
        let size = matrix + 36;
        body[size..size + 4].copy_from_slice(&(width << 16).to_be_bytes());
        body[size + 4..size + 8].copy_from_slice(&(height << 16).to_be_bytes());
        boxed(b"tkhd", &body)
    }

    fn mvhd(version: u8) -> Vec<u8> {
        let mut body = timed(version, if version == 1 { 112 } else { 100 });
        let (scale, duration) = if version == 1 { (20, 24) } else { (12, 16) };
        body[scale..scale + 4].copy_from_slice(&600_u32.to_be_bytes());
        if version == 1 {
            body[duration..duration + 8].copy_from_slice(&6_000_u64.to_be_bytes());
        } else {
            body[duration..duration + 4].copy_from_slice(&6_000_u32.to_be_bytes());
        }
        boxed(b"mvhd", &body)
    }

    fn hdlr(handler: &[u8; 4]) -> Vec<u8> {
        let mut body = vec![0_u8; 24];
        body[8..12].copy_from_slice(handler);
        body.extend_from_slice(b"Core Media Video\0");
        boxed(b"hdlr", &body)
    }

    /// Sample tables: one chunk at `offset` holding `sizes`.
    fn stbl(offset: u32, sizes: &[u32], codec: &[u8]) -> Vec<u8> {
        let mut stsd = full(0, &1_u32.to_be_bytes());
        stsd.extend(boxed(b"avc1", codec));
        let mut body = boxed(b"stsd", &stsd);
        let mut stsc = full(0, &1_u32.to_be_bytes());
        stsc.extend(
            [1_u32, u32::try_from(sizes.len()).expect("few"), 1]
                .iter()
                .flat_map(|v| v.to_be_bytes()),
        );
        body.extend(boxed(b"stsc", &stsc));
        let mut stsz = full(0, &0_u32.to_be_bytes());
        stsz.extend(u32::try_from(sizes.len()).expect("few").to_be_bytes());
        stsz.extend(sizes.iter().flat_map(|v| v.to_be_bytes()));
        body.extend(boxed(b"stsz", &stsz));
        let mut stco = full(0, &1_u32.to_be_bytes());
        stco.extend(offset.to_be_bytes());
        body.extend(boxed(b"stco", &stco));
        boxed(b"stbl", &body)
    }

    fn trak(version: u8, handler: &[u8; 4], offset: u32, sizes: &[u32], codec: &[u8]) -> Vec<u8> {
        let mut minf = boxed(b"vmhd", &[0; 12]);
        minf.extend(stbl(offset, sizes, codec));
        let mut mdia = boxed(b"mdhd", &timed(version, if version == 1 { 36 } else { 24 }));
        mdia.extend(hdlr(handler));
        mdia.extend(boxed(b"minf", &minf));
        let mut body = tkhd(version, 1_920, 1_080);
        body.extend(boxed(b"mdia", &mdia));
        boxed(b"trak", &body)
    }

    /// Codec data with a colour box and a pixel aspect box.
    pub(crate) fn codec() -> Vec<u8> {
        let mut codec = vec![0x11_u8; 78];
        codec.extend(boxed(b"colr", b"nclx\0\x01\0\x01\0\x01\x80"));
        codec.extend(boxed(b"pasp", &[0, 0, 0, 1, 0, 0, 0, 1]));
        codec
    }

    pub(crate) const MARKERS: [&[u8]; 8] = [
        b"+41.7151+044.8271/",
        b"LOCI-MARKER",
        b"MAKE-MARKER",
        b"MODEL-MARKER",
        b"com.apple.quicktime.location.ISO6709",
        b"XMP-MARKER",
        b"GPS-MARKER",
        b"FREE-LEFTOVER",
    ];

    /// A camera-like MP4: `ftyp`, an XMP `uuid`, `mdat` with video and GPS
    /// samples, a `free` with leftovers, then `moov` with `udta`, `meta`, a
    /// video track (version `v`) and a timed-metadata track (version 1-v).
    pub(crate) fn camera_mp4(v: u8) -> Vec<u8> {
        let mut file = boxed(b"ftyp", b"isom\0\0\x02\0isomiso2mp41");
        let mut xmp = vec![
            0xBE, 0x7A, 0xCF, 0xCB, 0x97, 0xA9, 0x42, 0xE8, 0x9C, 0x71, 0x99, 0x94, 0x91, 0xE3,
            0xAF, 0xAC,
        ];
        xmp.extend_from_slice(b"<x:xmpmeta>XMP-MARKER</x:xmpmeta>");
        file.extend(boxed(b"uuid", &xmp));
        let mdat_at = file.len() + 8;
        let video = vec![0x65_u8; 300];
        let mut gps = b"GPS-MARKER lat 41.7 GPS-MARKER".to_vec();
        gps.resize(64, b'G');
        let mut mdat = video.clone();
        mdat.extend_from_slice(&gps);
        file.extend(boxed(b"mdat", &mdat));
        file.extend(boxed(b"free", b"FREE-LEFTOVER of an old edit"));
        let video_at = u32::try_from(mdat_at).expect("small");
        let gps_at = video_at + 300;
        let mut moov = mvhd(v);
        moov.extend(trak(v, b"vide", video_at, &[100, 200], &codec()));
        moov.extend(trak(1 - v, b"meta", gps_at, &[32, 32], b"mebx"));
        let mut udta = boxed(b"\xA9xyz", b"\0\x12\x15\xC7+41.7151+044.8271/");
        udta.extend(boxed(b"loci", b"LOCI-MARKER"));
        udta.extend(boxed(b"\xA9mak", b"MAKE-MARKER"));
        udta.extend(boxed(b"\xA9mod", b"MODEL-MARKER"));
        moov.extend(boxed(b"udta", &udta));
        let mut meta = full(0, &boxed(b"hdlr", &[0, 0, 0, 0, b'm', b'd', b't', b'a', 0, 0, 0, 0]));
        meta.extend(boxed(
            b"keys",
            b"\0\0\0\0\0\0\0\x01\0\0\0\x2cmdtacom.apple.quicktime.location.ISO6709",
        ));
        meta.extend(boxed(b"ilst", b"+41.7151+044.8271/"));
        moov.extend(boxed(b"meta", &meta));
        file.extend(boxed(b"moov", &moov));
        file
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn a_cancelled_clean_writes_nothing() {
        let dir = std::env::temp_dir().join(format!("rf-video-cancel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let source = dir.join("camera.mp4");
        std::fs::write(&source, camera_mp4(0)).expect("write");
        let result = clean(&source, &dir.join("outbox"), 0, "mp4", &AtomicBool::new(true));
        assert!(matches!(result, Err(VideoError::Cancelled)), "{result:?}");
        assert!(!dir.join("outbox").exists(), "nothing is written");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn walked(bytes: &[u8]) -> Result<Walk, VideoError> {
        walk(&mut Cursor::new(bytes), bytes.len() as u64)
    }

    fn cleaned(bytes: &[u8]) -> Result<Vec<u8>, VideoError> {
        let dir =
            std::env::temp_dir().join(format!("rf-video-{}-{}", std::process::id(), rand_tag()));
        std::fs::create_dir_all(&dir)?;
        let source = dir.join("holiday.mp4");
        std::fs::write(&source, bytes)?;
        let result = clean(&source, &dir.join("outbox"), 0, "mp4", &AtomicBool::new(false))
            .and_then(|path| {
                assert!(!path.to_string_lossy().contains("holiday"), "the name never leaves");
                Ok(std::fs::read(path)?)
            });
        assert_eq!(std::fs::read(&source)?, bytes, "the source is never written");
        if result.is_err() {
            let left: Vec<_> = std::fs::read_dir(dir.join("outbox"))
                .map(|d| d.flatten().map(|e| e.file_name()).collect())
                .unwrap_or_default();
            assert!(left.is_empty(), "nothing is left in the outbox: {left:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
        result
    }

    fn rand_tag() -> u64 {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        NEXT.fetch_add(1, Ordering::Relaxed)
    }

    fn find(bytes: &[u8], kind: &[u8; 4]) -> Vec<usize> {
        bytes.windows(4).enumerate().filter(|(_, w)| *w == kind).map(|(i, _)| i).collect()
    }

    #[test]
    fn location_device_and_time_are_gone_and_playback_data_is_kept() {
        for version in [0, 1] {
            let source = camera_mp4(version);
            let out = cleaned(&source).expect("cleaned");
            assert_eq!(out.len(), source.len(), "same length");
            for marker in MARKERS {
                assert!(contains(&source, marker), "planted {}", String::from_utf8_lossy(marker));
                assert!(!contains(&out, marker), "gone: {}", String::from_utf8_lossy(marker));
            }
            // The video track's offsets, codec data with colour, aspect and
            // the rotation stay; the removed track's tables are zeroed.
            assert_eq!(find(&source, b"stco").len(), 2);
            assert_eq!(find(&out, b"stco"), find(&source, b"stco")[..1]);
            let stco = find(&out, b"stco")[0];
            assert_eq!(out[stco..stco + 16], source[stco..stco + 16]);
            for kept in [b"colr".as_slice(), b"pasp", b"nclx"] {
                assert!(contains(&out, kept));
            }
            assert!(contains(&out, &ROTATION), "the rotation matrix is kept");
            assert!(contains(&out, &[0x65; 300]), "video samples are kept");
            // One video track left, every time zero.
            let again = walked(&out).expect("walk");
            assert_eq!((again.renamed, again.times, again.foreign), (0, 0, false));
            let header = super::super::mp4::read_from_bytes(&out).expect("header");
            assert_eq!(header.duration_ms, Some(10_000));
            assert_eq!(header.width.zip(header.height), Some((1_080, 1_920)), "rotated");
            assert_eq!(header, super::super::mp4::read_from_bytes(&source).expect("header"));
        }
    }

    #[test]
    fn a_fragmented_file_is_cleaned_and_a_foreign_track_in_it_is_refused() {
        let mut file = boxed(b"ftyp", b"iso6\0\0\0\0iso6dash");
        let mut moov = mvhd(0);
        moov.extend(trak(0, b"vide", 0, &[], &codec()));
        moov.extend(boxed(b"mvex", &boxed(b"trex", &[0; 24])));
        file.extend(boxed(b"moov", &moov));
        let mut traf = boxed(b"tfhd", &[0, 0, 0, 0, 0, 0, 0, 1]);
        traf.extend(boxed(b"udta", b"LOCI-MARKER"));
        traf.extend(boxed(b"trun", &[0; 12]));
        let mut moof = boxed(b"mfhd", &[0; 8]);
        moof.extend(boxed(b"traf", &traf));
        file.extend(boxed(b"prft", b"\0\0\0\0\0\0\0\x01MAKE-MARKER"));
        file.extend(boxed(b"moof", &moof));
        file.extend(boxed(b"mdat", &[0x65; 64]));
        file.extend(boxed(b"emsg", b"MODEL-MARKER"));
        let out = cleaned(&file).expect("cleaned");
        for marker in [b"LOCI-MARKER".as_slice(), b"MAKE-MARKER", b"MODEL-MARKER"] {
            assert!(!contains(&out, marker));
        }
        assert!(contains(&out, b"trun") && contains(&out, b"tfhd") && contains(&out, b"trex"));
        // The same file with a GPS track.
        let mut moov = mvhd(0);
        moov.extend(trak(0, b"vide", 0, &[], &codec()));
        moov.extend(trak(0, b"gpmd", 0, &[], b"gpmd"));
        moov.extend(boxed(b"mvex", &[]));
        let mut file = boxed(b"ftyp", b"iso6\0\0\0\0");
        file.extend(boxed(b"moov", &moov));
        file.extend(boxed(b"moof", &boxed(b"mfhd", &[0; 8])));
        assert!(matches!(cleaned(&file), Err(VideoError::NotCleanable(_))));
    }

    #[test]
    fn a_sample_outside_the_media_data_is_refused() {
        let mut file = boxed(b"ftyp", b"isom");
        file.extend(boxed(b"mdat", &[0; 32]));
        let mut moov = mvhd(0);
        // The GPS samples claim to lie in the movie box itself.
        moov.extend(trak(0, b"meta", 2, &[16], b"mebx"));
        file.extend(boxed(b"moov", &moov));
        assert!(matches!(cleaned(&file), Err(VideoError::NotCleanable(_))));
        // An offset past the file is refused too.
        let mut moov = mvhd(0);
        moov.extend(trak(0, b"text", u32::MAX - 4, &[64], b"tx3g"));
        let mut file = boxed(b"ftyp", b"isom");
        file.extend(boxed(b"moov", &moov));
        assert!(matches!(walked(&file), Err(VideoError::NotCleanable(_))));
    }

    #[test]
    fn hostile_box_sizes_are_refused_before_anything_is_read() {
        let ftyp = boxed(b"ftyp", b"isom");
        // Past the end of the file.
        let mut past = ftyp.clone();
        past.extend_from_slice(&0xFFFF_FFF0_u32.to_be_bytes());
        past.extend_from_slice(b"mdat");
        // Shorter than its own header.
        let mut short = ftyp.clone();
        short.extend_from_slice(&4_u32.to_be_bytes());
        short.extend_from_slice(b"free");
        // A 64-bit size smaller than its header, and one far past the file.
        let mut large = ftyp.clone();
        large.extend_from_slice(&1_u32.to_be_bytes());
        large.extend_from_slice(b"mdat");
        large.extend_from_slice(&8_u64.to_be_bytes());
        let mut huge = ftyp.clone();
        huge.extend_from_slice(&1_u32.to_be_bytes());
        huge.extend_from_slice(b"mdat");
        huge.extend_from_slice(&u64::MAX.to_be_bytes());
        // A movie box over its ceiling (declared, not allocated).
        let mut big_moov = ftyp.clone();
        big_moov.extend_from_slice(&1_u32.to_be_bytes());
        big_moov.extend_from_slice(b"moov");
        big_moov.extend_from_slice(&(MOOV_LIMIT + 17).to_be_bytes());
        big_moov.resize(big_moov.len() + usize::try_from(MOOV_LIMIT + 1).expect("fits"), 0);
        // Overlapping children: the second claims more than its parent has.
        let mut inner = mvhd(0);
        inner.extend_from_slice(&500_u32.to_be_bytes());
        inner.extend_from_slice(b"trak");
        inner.extend_from_slice(&[0; 16]);
        let mut overlap = ftyp.clone();
        overlap.extend(boxed(b"moov", &inner));
        // Cut short in the middle of a header.
        let mut cut = ftyp.clone();
        cut.extend_from_slice(&[0, 0, 0]);
        // Two movie boxes.
        let mut two = ftyp.clone();
        two.extend(boxed(b"moov", &mvhd(0)));
        two.extend(boxed(b"moov", &mvhd(0)));
        // An unknown header version.
        let mut odd = mvhd(0);
        let at = 8;
        odd[at] = 7;
        let mut version = ftyp.clone();
        version.extend(boxed(b"moov", &odd));
        for (name, bytes) in [
            ("past", past),
            ("short", short),
            ("large", large),
            ("huge", huge),
            ("big moov", big_moov),
            ("overlap", overlap),
            ("cut", cut),
            ("two", two),
            ("version", version),
            ("no moov", ftyp.clone()),
        ] {
            assert!(matches!(walked(&bytes), Err(VideoError::NotCleanable(_))), "{name}");
        }
    }

    #[test]
    fn size_zero_runs_to_the_end_and_a_64_bit_size_is_read() {
        let mut file = boxed(b"ftyp", b"isom");
        let mut moov = mvhd(1);
        moov.extend(boxed(b"udta", b"MAKE-MARKER"));
        file.extend(boxed(b"moov", &moov));
        // A large-size free box, then an mdat to the end of the file.
        file.extend_from_slice(&1_u32.to_be_bytes());
        file.extend_from_slice(b"free");
        file.extend_from_slice(&(16_u64 + 13).to_be_bytes());
        file.extend_from_slice(b"FREE-LEFTOVER");
        file.extend_from_slice(&0_u32.to_be_bytes());
        file.extend_from_slice(b"mdat");
        file.extend_from_slice(&[0x65; 40]);
        let walk = walked(&file).expect("walk");
        assert_eq!(walk.mdats.len(), 1);
        assert_eq!(walk.mdats[0].1, file.len() as u64, "size 0 runs to the end");
        let out = cleaned(&file).expect("cleaned");
        assert!(!contains(&out, b"FREE-LEFTOVER") && !contains(&out, b"MAKE-MARKER"));
        assert!(contains(&out, &[0x65; 40]));
    }

    #[test]
    fn deep_wide_and_endless_structures_are_bounded() {
        // A nesting bomb inside an unknown box is renamed whole, never walked.
        let mut bomb = boxed(b"free", &[]);
        for _ in 0..2_000 {
            bomb = boxed(b"abcd", &bomb);
        }
        let mut moov = mvhd(0);
        moov.extend(bomb);
        let mut file = boxed(b"ftyp", b"isom");
        file.extend(boxed(b"moov", &moov));
        let walk = walked(&file).expect("walk");
        assert_eq!(walk.renamed, 1, "the outer box only");
        // Too many boxes in one container.
        let mut wide = mvhd(0);
        for _ in 0..=CONTAINER_BOXES {
            wide.extend(boxed(b"free", &[]));
        }
        let mut file = boxed(b"ftyp", b"isom");
        file.extend(boxed(b"moov", &wide));
        assert!(matches!(walked(&file), Err(VideoError::NotCleanable(_))));
        // Many empty top-level boxes are walked, not looped on.
        let mut many = boxed(b"ftyp", b"isom");
        for _ in 0..10_000 {
            many.extend(boxed(b"free", &[]));
        }
        many.extend(boxed(b"moov", &mvhd(0)));
        assert!(walked(&many).is_ok());
    }

    #[test]
    fn hostile_sample_tables_are_refused() {
        let table = |stsc: &[u32], count: u32, constant: u32, chunks: u32| {
            let mut body = boxed(b"stsd", &full(0, &0_u32.to_be_bytes()));
            let mut sc = full(0, &u32::try_from(stsc.len() / 3).expect("few").to_be_bytes());
            sc.extend(stsc.iter().flat_map(|v| v.to_be_bytes()));
            body.extend(boxed(b"stsc", &sc));
            let mut sz = full(0, &constant.to_be_bytes());
            sz.extend(count.to_be_bytes());
            body.extend(boxed(b"stsz", &sz));
            let mut co = full(0, &chunks.to_be_bytes());
            // Inside the media data body (the file's bytes 20 to 84).
            co.extend(24_u32.to_be_bytes());
            body.extend(boxed(b"stco", &co));
            let mut mdia = hdlr(b"tmcd");
            mdia.extend(boxed(b"minf", &boxed(b"stbl", &body)));
            let mut moov = mvhd(0);
            moov.extend(boxed(b"trak", &boxed(b"mdia", &mdia)));
            let mut file = boxed(b"ftyp", b"isom");
            file.extend(boxed(b"mdat", &[0; 64]));
            file.extend(boxed(b"moov", &moov));
            walked(&file)
        };
        // A sane timecode track: one chunk of one 4-byte sample.
        assert!(table(&[1, 1, 1], 1, 4, 1).is_ok());
        // More chunks than the table holds.
        assert!(table(&[1, 1, 1], 1, 4, 1_000).is_err());
        // Samples per chunk beyond the sample count.
        assert!(table(&[1, 5, 1], 1, 4, 1).is_err());
        // A huge sample count with a constant size.
        assert!(table(&[1, 1, 1], u32::MAX, 4, 1).is_err());
        // A size table that claims more entries than it holds.
        assert!(table(&[1, 1, 1], 1_000, 0, 1).is_err());
        // Runs that do not start at chunk 1.
        assert!(table(&[2, 1, 1], 1, 4, 1).is_err());
        // A chunk whose sample size runs past the media data.
        assert!(table(&[1, 1, 1], 1, u32::MAX, 1).is_err());
    }

    #[test]
    fn webm_avi_and_garbage_are_not_cleanable_and_leave_nothing() {
        let webm = [0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x86, 0x81, 0x01, 0, 0, 0, 0, 0, 0, 0];
        let mut avi = b"RIFF\0\0\0\0AVI LIST".to_vec();
        avi.extend_from_slice(&[0; 32]);
        for bytes in [webm.to_vec(), avi, vec![0xAB; 100]] {
            assert!(matches!(cleaned(&bytes), Err(VideoError::NotCleanable(_))));
        }
    }
}
