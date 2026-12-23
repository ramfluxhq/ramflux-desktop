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
//! - **Open** hands a downloaded or outbound local file to another app only
//!   when its content and declared metadata check out as a verified safe
//!   non-executable media or document format (playable MP4/QuickTime/WebM
//!   video, PDF, safe raster image, audio, plain text, or non-macro office
//!   document); executables, scripts, installers, libraries, archives, active
//!   markup (HTML/SVG), and mislabelled/corrupt videos are strictly refused.
//!   The file handed over is a hard link (or a copy) in the account's `open`
//!   folder, named from a hash of the account and the object, with the
//!   verified extension its content calls for. Those links go with the private
//!   copy and are cleared when the account's media folder is opened again.

use std::io::Read as _;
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
    /// The content or type is not on the safe non-executable open allowlist.
    #[error("the file type cannot be opened safely in another app")]
    UnsafeType,
    /// The link could not be made.
    #[error("the file could not be prepared for another app")]
    Io,
}

/// Verified non-executable file types that may be handed to the OS viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafeOpenKind {
    /// MP4 video (verified by `mp4::playable`).
    Mp4,
    /// QuickTime video (verified by `mp4::playable`).
    QuickTime,
    /// WebM video (verified by `mp4::playable`).
    Webm,
    /// PDF document (`%PDF-`).
    Pdf,
    /// JPEG image.
    Jpeg,
    /// PNG image.
    Png,
    /// GIF image.
    Gif,
    /// WebP image.
    Webp,
    /// BMP image.
    Bmp,
    /// HEIC image.
    Heic,
    /// AVIF image.
    Avif,
    /// MP3 audio.
    Mp3,
    /// M4A / AAC-in-MP4 audio.
    M4a,
    /// WAV audio.
    Wav,
    /// FLAC audio.
    Flac,
    /// Ogg Opus / Vorbis audio.
    Ogg,
    /// AIFF audio.
    Aiff,
    /// Plain text.
    Txt,
    /// Markdown text.
    Md,
    /// CSV text.
    Csv,
    /// JSON text.
    Json,
    /// Log text.
    Log,
    /// Rich Text Format document.
    Rtf,
    /// OOXML Word document (non-macro).
    Docx,
    /// OOXML Excel workbook (non-macro).
    Xlsx,
    /// OOXML PowerPoint presentation (non-macro).
    Pptx,
    /// OpenDocument text.
    Odt,
    /// OpenDocument spreadsheet.
    Ods,
    /// OpenDocument presentation.
    Odp,
}

impl SafeOpenKind {
    /// All extensions that `hand_over_safe_in` may produce (cleaned by `forget`).
    const ALL_EXTENSIONS: [&'static str; 29] = [
        "mp4", "mov", "webm", "pdf", "jpg", "png", "gif", "webp", "bmp", "heic", "avif", "mp3",
        "m4a", "wav", "flac", "ogg", "aiff", "txt", "md", "csv", "json", "log", "rtf", "docx",
        "xlsx", "pptx", "odt", "ods", "odp",
    ];

    /// The verified extension handed to the OS viewer.
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::QuickTime => "mov",
            Self::Webm => "webm",
            Self::Pdf => "pdf",
            Self::Jpeg => "jpg",
            Self::Png => "png",
            Self::Gif => "gif",
            Self::Webp => "webp",
            Self::Bmp => "bmp",
            Self::Heic => "heic",
            Self::Avif => "avif",
            Self::Mp3 => "mp3",
            Self::M4a => "m4a",
            Self::Wav => "wav",
            Self::Flac => "flac",
            Self::Ogg => "ogg",
            Self::Aiff => "aiff",
            Self::Txt => "txt",
            Self::Md => "md",
            Self::Csv => "csv",
            Self::Json => "json",
            Self::Log => "log",
            Self::Rtf => "rtf",
            Self::Docx => "docx",
            Self::Xlsx => "xlsx",
            Self::Pptx => "pptx",
            Self::Odt => "odt",
            Self::Ods => "ods",
            Self::Odp => "odp",
        }
    }
}

/// Extensions that are strictly refused for external open under all circumstances.
const DANGEROUS_EXTENSIONS: &[&str] = &[
    "app",
    "sh",
    "bash",
    "zsh",
    "csh",
    "ksh",
    "fish",
    "command",
    "tool",
    "exe",
    "bat",
    "cmd",
    "com",
    "pif",
    "scr",
    "msi",
    "msp",
    "mst",
    "vbs",
    "vbe",
    "js",
    "mjs",
    "cjs",
    "jse",
    "wsf",
    "wsh",
    "ps1",
    "psm1",
    "psd1",
    "dmg",
    "pkg",
    "mpkg",
    "jar",
    "jnlp",
    "war",
    "ear",
    "class",
    "dylib",
    "so",
    "dll",
    "ocx",
    "cpl",
    "sys",
    "drv",
    "bin",
    "run",
    "elf",
    "out",
    "deb",
    "rpm",
    "apk",
    "ipa",
    "appimage",
    "hta",
    "html",
    "htm",
    "xhtml",
    "mhtml",
    "svg",
    "svgz",
    "desktop",
    "lnk",
    "url",
    "webloc",
    "inetloc",
    "action",
    "workflow",
    "scpt",
    "scptd",
    "applescript",
    "terminal",
    "py",
    "pyc",
    "pyw",
    "rb",
    "pl",
    "php",
    "cgi",
    "wasm",
    "reg",
    "inf",
    "iso",
    "img",
    "cab",
    "docm",
    "xlsm",
    "pptm",
    "dotm",
    "xltm",
    "potm",
    "xlam",
    "ppam",
    "sldm",
    "chm",
    "zip",
    "tar",
    "gz",
    "tgz",
    "bz2",
    "xz",
    "7z",
    "rar",
];

/// MIME types that are strictly refused for external open under all circumstances.
const DANGEROUS_MIMES: &[&str] = &[
    "application/x-executable",
    "application/x-mach-binary",
    "application/x-dosexec",
    "application/x-msdownload",
    "application/x-msdos-program",
    "application/x-msi",
    "application/x-bat",
    "application/x-sh",
    "application/x-shellscript",
    "text/x-shellscript",
    "text/x-sh",
    "application/x-csh",
    "application/javascript",
    "text/javascript",
    "application/x-javascript",
    "text/ecmascript",
    "application/ecmascript",
    "application/java-archive",
    "application/x-java-archive",
    "application/x-apple-diskimage",
    "application/x-xar",
    "application/x-newton-compatible-pkg",
    "application/x-sharedlib",
    "application/x-object",
    "application/x-elf",
    "application/vnd.microsoft.portable-executable",
    "text/html",
    "application/xhtml+xml",
    "image/svg+xml",
    "application/x-desktop",
    "application/x-python-code",
    "text/x-python",
    "application/x-ruby",
    "application/x-perl",
    "application/x-php",
    "application/wasm",
    "application/x-ms-shortcut",
    "application/vnd.ms-word.document.macroenabled.12",
    "application/vnd.ms-excel.sheet.macroenabled.12",
    "application/vnd.ms-powerpoint.presentation.macroenabled.12",
];

fn normalize_mime(mime: Option<&str>) -> Option<String> {
    mime.map(|m| m.split(';').next().unwrap_or_default().trim().to_ascii_lowercase())
        .filter(|m| !m.is_empty())
}

fn extension_of_name(name: &str) -> Option<String> {
    let trimmed = name.trim().trim_end_matches(['/', '\\']);
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    let (_, ext) = base.rsplit_once('.')?;
    let ext = ext.trim().to_ascii_lowercase();
    (!ext.is_empty()).then_some(ext)
}

fn name_has_dangerous_extension(name: &str) -> bool {
    let trimmed = name.trim().trim_end_matches(['/', '\\']);
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with(".app") || lower.contains(".app/") || lower.contains(".app\\") {
        return true;
    }
    extension_of_name(trimmed).is_some_and(|ext| DANGEROUS_EXTENSIONS.contains(&ext.as_str()))
}

fn is_dangerous_magic(header: &[u8]) -> bool {
    if header.is_empty() {
        return true;
    }
    // ELF, Mach-O (32/64, LE/BE, universal fat), PE/MZ, shebang, Apple XAR/PKG.
    if header.starts_with(b"\x7fELF")
        || header.starts_with(&[0xCF, 0xFA, 0xED, 0xFE])
        || header.starts_with(&[0xCE, 0xFA, 0xED, 0xFE])
        || header.starts_with(&[0xFE, 0xED, 0xFA, 0xCF])
        || header.starts_with(&[0xFE, 0xED, 0xFA, 0xCE])
        || header.starts_with(&[0xCA, 0xFE, 0xBA, 0xBE])
        || header.starts_with(&[0xBE, 0xBA, 0xFE, 0xCA])
        || header.starts_with(b"MZ")
        || header.starts_with(b"#!")
        || header.starts_with(b"xar!")
    {
        return true;
    }
    // Strip optional UTF-8 BOM and leading ASCII whitespace before checking active markup.
    let stripped = header.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(header);
    let start = stripped.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(stripped.len());
    let head = &stripped[start..stripped.len().min(start + 64)];
    let lower: Vec<u8> = head.iter().map(u8::to_ascii_lowercase).collect();
    lower.starts_with(b"<!doctype html")
        || lower.starts_with(b"<html")
        || lower.starts_with(b"<script")
        || lower.starts_with(b"<svg")
        || lower.starts_with(b"<?xml")
        || lower.starts_with(b"<?php")
        || lower.starts_with(b"[desktop entry]")
}

fn read_prefix(path: &Path, limit: usize) -> Option<Vec<u8>> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = vec![0_u8; limit];
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(_) => return None,
        }
    }
    buf.truncate(filled);
    Some(buf)
}

fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
}

/// Verifies that a ZIP-container office document (`docx`/`xlsx`/`pptx` or
/// `odt`/`ods`/`odp`) has the expected office marker and contains no macros
/// (`vbaProject.bin`) or Java JAR manifest (`META-INF/MANIFEST.MF`).
fn zip_office_safe(path: &Path, ooxml: bool) -> bool {
    let Ok(meta) = std::fs::metadata(path) else { return false };
    let len = meta.len();
    if len < 30 {
        return false;
    }
    let head = read_prefix(path, 65_536).unwrap_or_default();
    if !head.starts_with(b"PK\x03\x04") {
        return false;
    }
    // Also read the tail (up to 64 KiB) where the ZIP central directory lives.
    let mut tail = Vec::new();
    if len > 65_536
        && let Ok(mut file) = std::fs::File::open(path)
    {
        use std::io::Seek as _;
        let start = len.saturating_sub(65_536);
        if file.seek(std::io::SeekFrom::Start(start)).is_ok() {
            let mut buf = vec![0_u8; 65_536];
            let mut filled = 0;
            while filled < buf.len() {
                match file.read(&mut buf[filled..]) {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(_) => return false,
                }
            }
            buf.truncate(filled);
            tail = buf;
        }
    }
    let has = |pat: &[u8]| contains_ascii_ci(&head, pat) || contains_ascii_ci(&tail, pat);
    if has(b"vbaProject.bin") || has(b"META-INF/MANIFEST.MF") {
        return false;
    }
    if ooxml { has(b"[Content_Types].xml") } else { has(b"mimetype") }
}

/// Checks that a file declared as safe plain text is valid UTF-8 (within a
/// bounded 64 KiB prefix) and contains no NUL bytes.
fn valid_plain_text(path: &Path) -> bool {
    let Some(bytes) = read_prefix(path, 65_536) else { return false };
    if bytes.is_empty() || bytes.contains(&0) {
        return false;
    }
    if is_dangerous_magic(&bytes) {
        return false;
    }
    match std::str::from_utf8(&bytes) {
        Ok(_) => true,
        Err(err) => {
            // Allow an incomplete multibyte UTF-8 sequence only at the 64 KiB read cap.
            err.error_len().is_none() && bytes.len() == 65_536
        }
    }
}

/// Classifies `path` for safe external opening using content verification plus
/// optional `declared_name` and `declared_mime` metadata.
///
/// Returns `None` for any executable, script, installer, dynamic library,
/// archive, HTML/SVG/active markup, macro-enabled document, corrupt video,
/// symlink, relative path, or unrecognized binary.
pub fn classify_safe_open(
    path: &Path,
    declared_name: Option<&str>,
    declared_mime: Option<&str>,
) -> Option<SafeOpenKind> {
    if !plain_file(path) {
        return None;
    }
    let mime = normalize_mime(declared_mime);
    if mime.as_deref().is_some_and(|m| DANGEROUS_MIMES.contains(&m)) {
        return None;
    }
    if declared_name.is_some_and(name_has_dangerous_extension) {
        return None;
    }
    if path.file_name().and_then(|n| n.to_str()).is_some_and(name_has_dangerous_extension) {
        return None;
    }
    let header = read_prefix(path, 512)?;
    if is_dangerous_magic(&header) {
        return None;
    }
    // 1. Playable videos (verified strictly by container/track parser).
    if let Some(playable) = mp4::playable(path) {
        return Some(match playable {
            Playable::Mp4 => SafeOpenKind::Mp4,
            Playable::QuickTime => SafeOpenKind::QuickTime,
            Playable::Webm => SafeOpenKind::Webm,
        });
    }
    let ext = declared_name
        .and_then(extension_of_name)
        .or_else(|| path.file_name().and_then(|n| n.to_str()).and_then(extension_of_name));
    // A file claiming to be a video that failed `mp4::playable` fails closed.
    if mime.as_deref().is_some_and(|m| m.starts_with("video/"))
        || matches!(ext.as_deref(), Some("mp4" | "mov" | "m4v" | "webm" | "mkv" | "3gp"))
    {
        return None;
    }
    // 2. PDF documents.
    if header.starts_with(b"%PDF-") {
        return Some(SafeOpenKind::Pdf);
    }
    // 3. Safe raster images (never SVG).
    if header.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(SafeOpenKind::Jpeg);
    }
    if header.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some(SafeOpenKind::Png);
    }
    if header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a") {
        return Some(SafeOpenKind::Gif);
    }
    if header.starts_with(b"RIFF") && header.get(8..12) == Some(b"WEBP".as_slice()) {
        return Some(SafeOpenKind::Webp);
    }
    if header.starts_with(b"BM") && header.len() >= 26 {
        return Some(SafeOpenKind::Bmp);
    }
    if header.get(4..8) == Some(b"ftyp".as_slice()) {
        let brand = header.get(8..12).unwrap_or_default();
        if matches!(brand, b"heic" | b"heix" | b"mif1" | b"msf1") {
            return Some(SafeOpenKind::Heic);
        }
        if matches!(brand, b"avif" | b"avis") {
            return Some(SafeOpenKind::Avif);
        }
        if matches!(brand, b"M4A " | b"M4B ") {
            return Some(SafeOpenKind::M4a);
        }
    }
    // 4. Safe audio formats.
    if header.starts_with(b"ID3")
        || (header.len() >= 2
            && header[0] == 0xFF
            && (header[1] & 0xE0) == 0xE0
            && (header[1] & 0x18) != 0x08
            && (header[1] & 0x06) != 0x00)
    {
        return Some(SafeOpenKind::Mp3);
    }
    if header.starts_with(b"RIFF") && header.get(8..12) == Some(b"WAVE".as_slice()) {
        return Some(SafeOpenKind::Wav);
    }
    if header.starts_with(b"fLaC") {
        return Some(SafeOpenKind::Flac);
    }
    if header.starts_with(b"OggS")
        && (header.windows(8).any(|w| w == b"OpusHead")
            || header.windows(7).any(|w| w == b"\x01vorbis"))
    {
        return Some(SafeOpenKind::Ogg);
    }
    if header.starts_with(b"FORM") && matches!(header.get(8..12), Some(b"AIFF" | b"AIFC")) {
        return Some(SafeOpenKind::Aiff);
    }
    // 5. Safe non-macro office documents (RTF, OOXML, OpenDocument).
    if header.starts_with(b"{\\rtf") {
        return Some(SafeOpenKind::Rtf);
    }
    if header.starts_with(b"PK\x03\x04") {
        let office = match ext.as_deref() {
            Some("docx") => Some((SafeOpenKind::Docx, true)),
            Some("xlsx") => Some((SafeOpenKind::Xlsx, true)),
            Some("pptx") => Some((SafeOpenKind::Pptx, true)),
            Some("odt") => Some((SafeOpenKind::Odt, false)),
            Some("ods") => Some((SafeOpenKind::Ods, false)),
            Some("odp") => Some((SafeOpenKind::Odp, false)),
            _ => match mime.as_deref() {
                Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document") => {
                    Some((SafeOpenKind::Docx, true))
                }
                Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet") => {
                    Some((SafeOpenKind::Xlsx, true))
                }
                Some(
                    "application/vnd.openxmlformats-officedocument.presentationml.presentation",
                ) => Some((SafeOpenKind::Pptx, true)),
                Some("application/vnd.oasis.opendocument.text") => Some((SafeOpenKind::Odt, false)),
                Some("application/vnd.oasis.opendocument.spreadsheet") => {
                    Some((SafeOpenKind::Ods, false))
                }
                Some("application/vnd.oasis.opendocument.presentation") => {
                    Some((SafeOpenKind::Odp, false))
                }
                _ => None,
            },
        };
        if let Some((kind, ooxml)) = office
            && zip_office_safe(path, ooxml)
        {
            return Some(kind);
        }
        return None;
    }
    // 6. Plain text formats (explicitly allow-listed extension or MIME + UTF-8 check).
    let text_kind = match ext.as_deref() {
        Some("txt") => Some(SafeOpenKind::Txt),
        Some("md") => Some(SafeOpenKind::Md),
        Some("csv") => Some(SafeOpenKind::Csv),
        Some("json") => Some(SafeOpenKind::Json),
        Some("log") => Some(SafeOpenKind::Log),
        None => match mime.as_deref() {
            Some("text/plain") => Some(SafeOpenKind::Txt),
            Some("text/markdown") => Some(SafeOpenKind::Md),
            Some("text/csv") => Some(SafeOpenKind::Csv),
            Some("application/json") => Some(SafeOpenKind::Json),
            _ => None,
        },
        Some(_) => None,
    };
    if let Some(kind) = text_kind
        && valid_plain_text(path)
    {
        return Some(kind);
    }
    None
}

/// Whether `path` checks out as a safe non-executable file that may be opened
/// in an external viewer.
pub fn is_safe_open(path: &Path, declared_name: Option<&str>, declared_mime: Option<&str>) -> bool {
    classify_safe_open(path, declared_name, declared_mime).is_some()
}

/// The hand-over name of `object` in the media folder named `account_folder`
/// with a verified safe `extension`.
fn open_name_with_ext(account_folder: &str, object: &str, extension: &str) -> String {
    let mut digest = ramflux_sdk::PlaintextDigester::new();
    digest.update(b"ramflux-desktop-open\0");
    digest.update(account_folder.as_bytes());
    digest.update(&[0]);
    digest.update(object.as_bytes());
    let hash = digest.finalize();
    let hex: String = hash[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("{hex}.{extension}")
}

/// The hand-over name of `object` in the media folder named
/// `account_folder`: 32 hex digits of its hash, then the extension.
pub fn open_name(account_folder: &str, object: &str, playable: Playable) -> String {
    open_name_with_ext(account_folder, object, playable.extension())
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
fn link_hand_over(
    source: &Path,
    media_folder: &Path,
    object: &str,
    extension: &str,
) -> Result<PathBuf, OpenRefusal> {
    let account =
        media_folder.file_name().and_then(|n| n.to_str()).ok_or(OpenRefusal::NotPrivate)?;
    let open = media_folder.join(OPEN_FOLDER);
    super::private_folder(&open).map_err(|_| OpenRefusal::Io)?;
    let target = open.join(open_name_with_ext(account, object, extension));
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

pub fn hand_over_in(
    source: &Path,
    media_folder: &Path,
    object: &str,
) -> Result<PathBuf, OpenRefusal> {
    if !plain_file(source) {
        return Err(OpenRefusal::NotPrivate);
    }
    let playable = mp4::playable(source).ok_or(OpenRefusal::NotVideo)?;
    link_hand_over(source, media_folder, object, playable.extension())
}

/// Makes the hand-over link of a verified safe file at `private` inside its
/// parent media folder.
///
/// # Errors
///
/// Returns [`OpenRefusal`] if `private` is not a plain file at an absolute
/// path, fails safe-type content verification, or cannot be linked.
pub fn hand_over_safe(
    private: &Path,
    object: &str,
    declared_name: Option<&str>,
    declared_mime: Option<&str>,
) -> Result<PathBuf, OpenRefusal> {
    let folder = private.parent().ok_or(OpenRefusal::NotPrivate)?;
    hand_over_safe_in(private, folder, object, declared_name, declared_mime)
}

/// Makes the hand-over link of a verified safe local file at `source` inside
/// `media_folder/open` under a hashed filename with the verified extension its
/// content calls for.
///
/// # Errors
///
/// Returns [`OpenRefusal`] if `source` is not a plain file at an absolute
/// path, fails safe-type verification (including all executable, script,
/// archive, and active-markup types), or cannot be linked.
pub fn hand_over_safe_in(
    source: &Path,
    media_folder: &Path,
    object: &str,
    declared_name: Option<&str>,
    declared_mime: Option<&str>,
) -> Result<PathBuf, OpenRefusal> {
    if !plain_file(source) {
        return Err(OpenRefusal::NotPrivate);
    }
    let kind =
        classify_safe_open(source, declared_name, declared_mime).ok_or(OpenRefusal::UnsafeType)?;
    link_hand_over(source, media_folder, object, kind.extension())
}

/// Removes the hand-over links of `object` from the media folder `folder`.
pub fn forget(folder: &Path, object: &str) {
    let Some(account) = folder.file_name().and_then(|n| n.to_str()) else { return };
    for extension in SafeOpenKind::ALL_EXTENSIONS {
        let _ = std::fs::remove_file(
            folder.join(OPEN_FOLDER).join(open_name_with_ext(account, object, extension)),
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

    #[test]
    fn safe_open_allows_verified_non_video_and_blocks_executables_and_active_content() {
        let folder = private("safe-open");
        let copy = folder.join("m-2_0");

        // Positive controls: PDF, PNG, JPEG, MP3, WAV, M4A, Ogg Opus, plain text, RTF, non-macro DOCX.
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(&[0; 12], 2, 2, image::ExtendedColorType::Rgb8)
            .expect("png");
        let mut m4a = mp4::tests::sample_mp4(3, 640, 360);
        m4a[8..12].copy_from_slice(b"M4A ");
        let docx =
            [b"PK\x03\x04".as_slice(), &[0_u8; 26], b"[Content_Types].xml", b"word/document.xml"]
                .concat();
        let odt =
            [b"PK\x03\x04".as_slice(), &[0_u8; 26], b"mimetypeapplication/vnd.oasis"].concat();

        type SafeCase<'a> = (&'a str, Option<&'a str>, Option<&'a str>, Vec<u8>, &'a str);
        let safe_cases: &[SafeCase<'_>] = &[
            ("pdf", Some("report.pdf"), Some("application/pdf"), b"%PDF-1.7\nbody".to_vec(), "pdf"),
            ("png", Some("shot.png"), Some("image/png"), png, "png"),
            ("jpeg", Some("photo.jpg"), Some("image/jpeg"), jpeg(16, 16), "jpg"),
            ("mp3", Some("clip.mp3"), Some("audio/mpeg"), b"ID3\x04\x00\x00\x00".to_vec(), "mp3"),
            (
                "wav",
                Some("voice.wav"),
                Some("audio/wav"),
                b"RIFF\x24\0\0\0WAVEfmt ".to_vec(),
                "wav",
            ),
            (
                "flac",
                Some("song.flac"),
                Some("audio/flac"),
                b"fLaC\x00\x00\x00\x22".to_vec(),
                "flac",
            ),
            (
                "ogg",
                Some("note.ogg"),
                Some("audio/ogg"),
                b"OggS\x00\x02OpusHead\x01".to_vec(),
                "ogg",
            ),
            ("m4a", Some("memo.m4a"), Some("audio/mp4"), m4a, "m4a"),
            ("txt", Some("notes.txt"), Some("text/plain"), b"hello safe world\n".to_vec(), "txt"),
            ("md", Some("readme.md"), Some("text/markdown"), b"# Heading\nbody".to_vec(), "md"),
            (
                "json",
                Some("data.json"),
                Some("application/json"),
                b"{\"ok\":true}".to_vec(),
                "json",
            ),
            ("rtf", Some("doc.rtf"), Some("application/rtf"), b"{\\rtf1 hello}".to_vec(), "rtf"),
            ("docx", Some("spec.docx"), None, docx.clone(), "docx"),
            ("odt", Some("spec.odt"), None, odt, "odt"),
        ];
        for (label, name, mime, bytes, expected_ext) in safe_cases {
            std::fs::write(&copy, bytes).expect("write");
            let linked = hand_over_safe(&copy, "m-2#0", *name, *mime)
                .unwrap_or_else(|e| panic!("expected {label} to open: {e}"));
            assert!(
                linked.extension().is_some_and(|e| e == *expected_ext),
                "{label}: got {}",
                linked.display()
            );
            assert!(is_safe_open(&copy, *name, *mime), "{label}");
        }
        forget(&folder, "m-2#0");
        assert_eq!(std::fs::read_dir(folder.join(OPEN_FOLDER)).expect("dir").count(), 0);

        // Critical security negative controls: every dangerous/executable/active/macro type MUST refuse!
        let macro_docx = [docx.as_slice(), b"word/vbaProject.bin"].concat();
        let jar_bytes = [b"PK\x03\x04".as_slice(), &[0_u8; 26], b"META-INF/MANIFEST.MF"].concat();
        type DangerousCase<'a> = (&'a str, Option<&'a str>, Option<&'a str>, Vec<u8>);
        let dangerous_cases: &[DangerousCase<'_>] = &[
            ("sh ext", Some("run.sh"), Some("text/plain"), b"echo hi\n".to_vec()),
            (
                "shebang as txt",
                Some("notes.txt"),
                Some("text/plain"),
                b"#!/bin/sh\necho hi".to_vec(),
            ),
            ("app ext", Some("Evil.app"), None, b"hello".to_vec()),
            ("command ext", Some("run.command"), Some("text/plain"), b"ls".to_vec()),
            ("exe ext", Some("setup.exe"), None, b"MZ\x90\x00".to_vec()),
            ("pe magic as txt", Some("notes.txt"), Some("text/plain"), b"MZ\x90\x00hello".to_vec()),
            ("bat ext", Some("go.bat"), Some("text/plain"), b"@echo off".to_vec()),
            ("cmd ext", Some("go.cmd"), Some("text/plain"), b"dir".to_vec()),
            ("dmg ext", Some("disk.dmg"), None, b"%PDF-1.7".to_vec()),
            ("pkg ext", Some("inst.pkg"), None, b"xar!\x00\x1c".to_vec()),
            ("js ext", Some("app.js"), Some("text/plain"), b"console.log(1)".to_vec()),
            ("mjs ext", Some("mod.mjs"), Some("text/plain"), b"export const x = 1;".to_vec()),
            ("vbs ext", Some("script.vbs"), Some("text/plain"), b"MsgBox 1".to_vec()),
            ("msi ext", Some("app.msi"), None, b"%PDF-1.7".to_vec()),
            ("scr ext", Some("screen.scr"), None, b"MZ\x90\x00".to_vec()),
            ("jar ext", Some("lib.jar"), None, jar_bytes.clone()),
            ("jar spoofed as docx", Some("evil.docx"), None, jar_bytes),
            ("macro docx", Some("macro.docx"), None, macro_docx),
            ("docm ext", Some("macro.docm"), None, docx),
            ("dylib ext", Some("lib.dylib"), None, vec![0xCF, 0xFA, 0xED, 0xFE, 0, 0, 0, 0]),
            ("so ext", Some("lib.so"), None, b"\x7fELF\x02\x01\x01\x00".to_vec()),
            ("dll ext", Some("lib.dll"), None, b"MZ\x90\x00".to_vec()),
            (
                "elf as pdf",
                Some("report.pdf"),
                Some("application/pdf"),
                b"\x7fELF\x02\x01".to_vec(),
            ),
            (
                "macho as png",
                Some("pic.png"),
                Some("image/png"),
                vec![0xCF, 0xFA, 0xED, 0xFE, 0, 0, 0, 0],
            ),
            (
                "x-executable mime",
                Some("report.pdf"),
                Some("application/x-executable"),
                b"%PDF-1.7".to_vec(),
            ),
            (
                "x-mach-binary mime",
                Some("report.pdf"),
                Some("application/x-mach-binary"),
                b"%PDF-1.7".to_vec(),
            ),
            (
                "html",
                Some("page.html"),
                Some("text/html"),
                b"<!doctype html><script>1</script>".to_vec(),
            ),
            (
                "html as txt",
                Some("notes.txt"),
                Some("text/plain"),
                b"<html><script>1</script>".to_vec(),
            ),
            (
                "svg",
                Some("icon.svg"),
                Some("image/svg+xml"),
                b"<svg xmlns='http://www.w3.org/2000/svg'/>".to_vec(),
            ),
            (
                "desktop entry",
                Some("notes.txt"),
                Some("text/plain"),
                b"[Desktop Entry]\nExec=sh".to_vec(),
            ),
            (
                "plain zip",
                Some("archive.zip"),
                Some("application/zip"),
                b"PK\x03\x04\x14\x00".to_vec(),
            ),
            ("corrupt mp4", Some("evil.mp4"), Some("video/mp4"), b"not a valid video".to_vec()),
            ("empty txt", Some("empty.txt"), Some("text/plain"), Vec::new()),
            ("binary as txt", Some("bin.txt"), Some("text/plain"), vec![0x61, 0x00, 0x62, 0x63]),
        ];
        for (label, name, mime, bytes) in dangerous_cases {
            std::fs::write(&copy, bytes).expect("write");
            assert_eq!(
                hand_over_safe(&copy, "m-bad#0", *name, *mime),
                Err(OpenRefusal::UnsafeType),
                "MUST REFUSE dangerous case: {label}"
            );
            assert!(!is_safe_open(&copy, *name, *mime), "MUST REFUSE is_safe_open: {label}");
        }
        let _ = std::fs::remove_dir_all(folder.parent().expect("parent"));
    }
}
