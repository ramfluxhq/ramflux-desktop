// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Private account-scoped BLAKE3 corruption-detection index for cached voice
//! and media files (`voice-media-index.v1.json`).
//!
//! Every cached file in an account's `media_folder` (`0700` directory, `0600`
//! files) is keyed solely by `file_safe(object_id)` — raw user filenames are
//! never interpolated into paths or stored on disk. Digests stored here are
//! self-computed at local ingest (or backfilled on legacy files after audio
//! container magic verification) and therefore provide local on-disk corruption
//! and truncation detection rather than wire authenticity; cryptographic
//! verification against the encrypted manifest `plaintext_digest` is enforced
//! by the core SDK (`ramflux-sdk`) during import and offline `TinyASR`
//! transcription (`conversation.transcribe_voice`). Any 1-byte mutation,
//! 0-byte truncation, declared-size mismatch, or invalid audio container header
//! immediately deletes the corrupt file and its index entry fail-closed.

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::bridge::{file_safe, media_gate};
use crate::importer::received;

/// Filename of the versioned verified media index inside an account's `media_folder`.
pub const INDEX_FILE: &str = "voice-media-index.v1.json";

/// Upper bound on the JSON index file size (`16 MiB`).
const MAX_INDEX_BYTES: u64 = 16 * 1024 * 1024;

/// Streaming buffer size used for BLAKE3 hashing and atomic outbound copies.
const STREAM_CHUNK_BYTES: usize = 64 * 1024;

/// Process-wide serialization lock for atomic read-modify-write updates to
/// `voice-media-index.v1.json`.
static INDEX_WRITE_LOCK: parking_lot::Mutex<()> = parking_lot::const_mutex(());

/// One verified media cache entry keyed by `file_safe(object_id)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaIndexEntry {
    /// Verified plaintext byte length on disk (`> 0`).
    pub byte_len: u64,
    /// Lowercase 64-character hexadecimal BLAKE3 digest of the file bytes.
    pub blake3: String,
    /// Normalized lowercase ASCII MIME type (`"audio/ogg"`, `"audio/mp4"`, etc.).
    pub mime: String,
}

type IndexMap = BTreeMap<String, MediaIndexEntry>;

fn normalize_mime(mime: Option<&str>) -> String {
    mime.unwrap_or_default().trim().to_ascii_lowercase()
}

fn valid_hex_64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn index_path(media_folder: &Path) -> PathBuf {
    media_folder.join(INDEX_FILE)
}

fn folder_closed_or_erasing(media_folder: &Path) -> bool {
    media_gate::sealed(media_folder) || media_gate::erasing(media_folder)
}

fn is_reserved_top_level_name(name: &str) -> bool {
    name == INDEX_FILE
        || name.starts_with('.')
        || std::path::Path::new(name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("tmp") || ext.eq_ignore_ascii_case("part"))
}

fn read_index_unlocked(media_folder: &Path) -> IndexMap {
    if folder_closed_or_erasing(media_folder) {
        return BTreeMap::new();
    }
    let path = index_path(media_folder);
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return BTreeMap::new();
    };
    if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > MAX_INDEX_BYTES {
        return BTreeMap::new();
    }
    let Ok(mut file) = std::fs::File::open(&path) else {
        return BTreeMap::new();
    };
    let mut bytes = Vec::new();
    if std::io::Read::by_ref(&mut file).take(MAX_INDEX_BYTES + 1).read_to_end(&mut bytes).is_err() {
        return BTreeMap::new();
    }
    if u64::try_from(bytes.len()).map_or(true, |n| n > MAX_INDEX_BYTES) {
        return BTreeMap::new();
    }
    let Ok(mut parsed) = serde_json::from_slice::<IndexMap>(&bytes) else {
        return BTreeMap::new();
    };
    parsed.retain(|k, v| !k.is_empty() && v.byte_len > 0 && valid_hex_64(&v.blake3));
    parsed
}

fn write_index_unlocked(media_folder: &Path, map: &IndexMap) -> std::io::Result<()> {
    if folder_closed_or_erasing(media_folder) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "media folder is closed or erasing",
        ));
    }
    crate::importer::private_folder(media_folder)?;
    let target = index_path(media_folder);
    let tmp = media_folder.join(format!("{INDEX_FILE}.tmp"));
    let _ = std::fs::remove_file(&tmp);
    let payload = serde_json::to_vec(map).map_err(std::io::Error::other)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let written = options.open(&tmp).and_then(|mut file| {
        file.write_all(&payload)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        file.sync_all()
    });
    if let Err(err) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// Reads the verified media index of `media_folder`.
#[must_use]
pub fn load_index(media_folder: &Path) -> BTreeMap<String, MediaIndexEntry> {
    let _guard = INDEX_WRITE_LOCK.lock();
    read_index_unlocked(media_folder)
}

/// Streams a regular non-empty file at `path` through BLAKE3, returning
/// `(byte_len, lower_hex_digest)` or `None` if missing, empty, non-regular
/// (e.g. symlink or directory), or unreadable.
#[must_use]
pub fn compute_file_blake3(path: &Path) -> Option<(u64, String)> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let expected_len = meta.len();
    if expected_len == 0 {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0_u8; STREAM_CHUNK_BYTES];
    let mut total = 0_u64;
    loop {
        let read = file.read(&mut buf).ok()?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
        total = total.checked_add(u64::try_from(read).ok()?)?;
        if total > expected_len {
            return None;
        }
    }
    if total == 0 || total != expected_len {
        return None;
    }
    Some((total, hasher.finalize().to_hex().to_string()))
}

/// Checks whether `path` begins with a valid voice/audio container signature:
/// - Ogg (`OggS`)
/// - ISO-BMFF / MP4 / M4A (`ftyp` at offset 4..8, excluding non-audio dangerous headers)
/// - RIFF WAVE (`RIFF....WAVE`)
#[must_use]
pub fn has_valid_voice_audio_magic(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_file() || meta.len() < 12 {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut header = [0_u8; 512];
    let mut filled = 0;
    while filled < header.len() {
        match file.read(&mut header[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(_) => return false,
        }
    }
    let prefix = &header[..filled];
    if prefix.len() < 12 {
        return false;
    }
    if prefix.starts_with(b"OggS") {
        return true;
    }
    if &prefix[..4] == b"RIFF" && &prefix[8..12] == b"WAVE" {
        return true;
    }
    if &prefix[4..8] == b"ftyp" {
        let brand = &prefix[8..12];
        // Reject still-image HEIF/AVIF brands masquerading as voice audio.
        if matches!(brand, b"heic" | b"heix" | b"mif1" | b"msf1" | b"avif" | b"avis") {
            return false;
        }
        return brand.iter().all(|b| b.is_ascii_graphic() || *b == b' ');
    }
    false
}

/// Records an already-computed `(byte_len, blake3_hex)` entry for `object_id`
/// in `voice-media-index.v1.json`.
pub fn record_digest(
    media_folder: &Path,
    object_id: &str,
    byte_len: u64,
    blake3_hex: &str,
    mime: Option<&str>,
) -> bool {
    if object_id.is_empty() || byte_len == 0 || !valid_hex_64(blake3_hex) {
        return false;
    }
    let safe_key = file_safe(object_id);
    let entry = MediaIndexEntry {
        byte_len,
        blake3: blake3_hex.to_ascii_lowercase(),
        mime: normalize_mime(mime),
    };
    let _guard = INDEX_WRITE_LOCK.lock();
    if folder_closed_or_erasing(media_folder) {
        return false;
    }
    let mut map = read_index_unlocked(media_folder);
    if map.get(&safe_key) == Some(&entry) {
        return true;
    }
    map.insert(safe_key, entry);
    write_index_unlocked(media_folder, &map).is_ok()
}

/// Hashes the regular file at `path` and records its BLAKE3 entry under
/// `file_safe(object_id)` in `voice-media-index.v1.json`.
pub fn record_verified_file(
    media_folder: &Path,
    object_id: &str,
    path: &Path,
    mime: Option<&str>,
) -> Option<MediaIndexEntry> {
    if folder_closed_or_erasing(media_folder) {
        return None;
    }
    let (byte_len, blake3) = compute_file_blake3(path)?;
    let normalized_mime = normalize_mime(mime);
    if !record_digest(media_folder, object_id, byte_len, &blake3, Some(&normalized_mime)) {
        return None;
    }
    Some(MediaIndexEntry { byte_len, blake3, mime: normalized_mime })
}

/// Atomically copies/persists an outbound attachment or voice note from
/// `source_path` into `media_folder/<file_safe(canonical_object_id)>` (`0600`)
/// while computing and recording its BLAKE3 entry in `voice-media-index.v1.json`.
pub fn persist_outbound_file(
    media_folder: &Path,
    canonical_object_id: &str,
    source_path: &Path,
    mime: Option<&str>,
) -> Option<PathBuf> {
    if canonical_object_id.is_empty() || folder_closed_or_erasing(media_folder) {
        return None;
    }
    let src_meta = std::fs::symlink_metadata(source_path).ok()?;
    if !src_meta.file_type().is_file() || src_meta.len() == 0 {
        return None;
    }
    crate::importer::private_folder(media_folder).ok()?;
    let safe_key = file_safe(canonical_object_id);
    let target = media_folder.join(&safe_key);
    let (byte_len, blake3) = if source_path == target {
        crate::importer::restrict(&target, 0o600);
        compute_file_blake3(&target)?
    } else {
        let tmp = media_folder.join(format!("{safe_key}.out.tmp"));
        let _ = std::fs::remove_file(&tmp);
        let mut src = std::fs::File::open(source_path).ok()?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut dst = options.open(&tmp).ok()?;
        let mut hasher = blake3::Hasher::new();
        let mut buf = [0_u8; STREAM_CHUNK_BYTES];
        let mut total = 0_u64;
        loop {
            let read = match src.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(_) => {
                    let _ = std::fs::remove_file(&tmp);
                    return None;
                }
            };
            if dst.write_all(&buf[..read]).is_err() {
                let _ = std::fs::remove_file(&tmp);
                return None;
            }
            hasher.update(&buf[..read]);
            let Some(next) = u64::try_from(read).ok().and_then(|n| total.checked_add(n)) else {
                let _ = std::fs::remove_file(&tmp);
                return None;
            };
            total = next;
        }
        if total == 0 || total != src_meta.len() {
            let _ = std::fs::remove_file(&tmp);
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = dst.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
        if dst.sync_all().is_err() || folder_closed_or_erasing(media_folder) {
            let _ = std::fs::remove_file(&tmp);
            return None;
        }
        drop(dst);
        if std::fs::rename(&tmp, &target).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return None;
        }
        (total, hasher.finalize().to_hex().to_string())
    };
    if !record_digest(media_folder, canonical_object_id, byte_len, &blake3, mime) {
        return None;
    }
    Some(target)
}

fn evict_file_and_index_unlocked(
    media_folder: &Path,
    map: &mut IndexMap,
    object_id: Option<&str>,
    safe_key: &str,
) -> bool {
    let path = media_folder.join(safe_key);
    if let Ok(meta) = std::fs::symlink_metadata(&path)
        && (meta.file_type().is_file() || meta.file_type().is_symlink())
    {
        let _ = std::fs::remove_file(&path);
    }
    if let Some(oid) = object_id {
        received::forget(media_folder, oid);
    }
    map.remove(safe_key).is_some()
}

/// Removes a single cached file, its external handover links, and its
/// `voice-media-index.v1.json` entry.
pub fn remove_entry(media_folder: &Path, object_id: &str) {
    if object_id.is_empty() || folder_closed_or_erasing(media_folder) {
        return;
    }
    let safe_key = file_safe(object_id);
    let _guard = INDEX_WRITE_LOCK.lock();
    let mut map = read_index_unlocked(media_folder);
    let changed = evict_file_and_index_unlocked(media_folder, &mut map, Some(object_id), &safe_key);
    if changed {
        let _ = write_index_unlocked(media_folder, &map);
    }
}

/// Removes all cached files and `voice-media-index.v1.json` entries whose
/// canonical `object_id` starts with `object_prefix` (e.g. `"<message_id>#"`
/// or `"mls:<group_id>:<post_id>#"` or `"mls:<group_id>:"`).
pub fn purge_prefix(media_folder: &Path, object_prefix: &str) {
    if object_prefix.is_empty() || folder_closed_or_erasing(media_folder) {
        return;
    }
    let safe_prefix = file_safe(object_prefix);
    if safe_prefix.is_empty() {
        return;
    }
    let _guard = INDEX_WRITE_LOCK.lock();
    let mut map = read_index_unlocked(media_folder);
    let matching_keys: Vec<String> =
        map.keys().filter(|k| k.starts_with(&safe_prefix)).cloned().collect();
    let mut changed = false;
    for key in matching_keys {
        changed |= evict_file_and_index_unlocked(media_folder, &mut map, None, &key);
    }
    if let Ok(entries) = std::fs::read_dir(media_folder) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else { continue };
            if is_reserved_top_level_name(name_str) || !name_str.starts_with(&safe_prefix) {
                continue;
            }
            if let Ok(ft) = entry.file_type()
                && (ft.is_file() || ft.is_symlink())
            {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    if changed {
        let _ = write_index_unlocked(media_folder, &map);
    }
}

/// Deletes `voice-media-index.v1.json` during account erasure.
pub fn clear_index(media_folder: &Path) {
    let _guard = INDEX_WRITE_LOCK.lock();
    let _ = std::fs::remove_file(index_path(media_folder));
    let _ = std::fs::remove_file(media_folder.join(format!("{INDEX_FILE}.tmp")));
}

/// Sweeps `media_folder` on startup (`set_media_folder`):
/// - Deletes any 0-byte or symlink top-level cache files;
/// - Verifies every entry in `voice-media-index.v1.json` against its on-disk
///   file (`byte_len > 0` + exact BLAKE3 match), deleting tampered or missing
///   entries fail-closed.
pub fn verify_and_prune_folder(media_folder: &Path) {
    if folder_closed_or_erasing(media_folder) || !media_folder.exists() {
        return;
    }
    let _guard = INDEX_WRITE_LOCK.lock();
    let mut map = read_index_unlocked(media_folder);
    let mut changed = false;

    if let Ok(entries) = std::fs::read_dir(media_folder) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else { continue };
            if is_reserved_top_level_name(name_str) {
                continue;
            }
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
            if meta.file_type().is_dir() {
                continue;
            }
            if meta.file_type().is_symlink() || (meta.file_type().is_file() && meta.len() == 0) {
                let _ = std::fs::remove_file(&path);
                if map.remove(name_str).is_some() {
                    changed = true;
                }
            }
        }
    }

    let keys: Vec<String> = map.keys().cloned().collect();
    for key in keys {
        let Some(expected) = map.get(&key).cloned() else { continue };
        let path = media_folder.join(&key);
        let valid = compute_file_blake3(&path).is_some_and(|(actual_len, actual_b3)| {
            actual_len == expected.byte_len && actual_b3.eq_ignore_ascii_case(&expected.blake3)
        }) && (!ramflux_desktop_core::is_voice_note_mime(&expected.mime)
            || has_valid_voice_audio_magic(&path));
        if !valid {
            evict_file_and_index_unlocked(media_folder, &mut map, None, &key);
            changed = true;
        }
    }

    if changed {
        let _ = write_index_unlocked(media_folder, &map);
    }
}

/// Probes `media_folder.join(file_safe(object_id))` fail-closed:
/// 1. Must be a regular non-empty file (`byte_len > 0`), matching
///    `declared_size` when `declared_size` is `Some(s) if s > 0`;
/// 2. If present in `voice-media-index.v1.json`, its recomputed BLAKE3 digest
///    and byte length must match identically (and voice notes must carry valid
///    audio container magic);
/// 3. If unindexed (legacy build), must pass audio container magic (for voice
///    notes) or `received::is_playable` / `received::is_safe_open` (for general
///    media), and its BLAKE3 entry is immediately backfilled into
///    `voice-media-index.v1.json`;
/// 4. On any mismatch, 0-byte truncation, or corruption, deletes both the file
///    and its index entry fail-closed and returns `None`.
pub fn probe_verified_cached_file(
    media_folder: &Path,
    object_id: &str,
    declared_size: Option<u64>,
    declared_name: Option<&str>,
    declared_mime: Option<&str>,
    is_voice_note: bool,
) -> Option<PathBuf> {
    if object_id.is_empty() || folder_closed_or_erasing(media_folder) {
        return None;
    }
    let safe_key = file_safe(object_id);
    let path = media_folder.join(&safe_key);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(_) => return None,
    };
    if meta.file_type().is_dir() {
        return None;
    }
    let evict = || {
        let _guard = INDEX_WRITE_LOCK.lock();
        let mut map = read_index_unlocked(media_folder);
        if evict_file_and_index_unlocked(media_folder, &mut map, Some(object_id), &safe_key) {
            let _ = write_index_unlocked(media_folder, &map);
        }
    };
    if !meta.file_type().is_file() {
        evict();
        return None;
    }
    let len = meta.len();
    if len == 0 || declared_size.filter(|&s| s > 0).is_some_and(|s| s != len) {
        evict();
        return None;
    }
    let Some((actual_len, actual_b3)) = compute_file_blake3(&path) else {
        evict();
        return None;
    };
    if actual_len != len {
        evict();
        return None;
    }

    let voice_kind =
        is_voice_note || declared_mime.is_some_and(ramflux_desktop_core::is_voice_note_mime);
    let existing = {
        let _guard = INDEX_WRITE_LOCK.lock();
        read_index_unlocked(media_folder).get(&safe_key).cloned()
    };

    if let Some(entry) = existing {
        let digest_ok =
            entry.byte_len == actual_len && entry.blake3.eq_ignore_ascii_case(&actual_b3);
        let magic_ok = !(voice_kind || ramflux_desktop_core::is_voice_note_mime(&entry.mime))
            || has_valid_voice_audio_magic(&path);
        if !digest_ok || !magic_ok {
            evict();
            return None;
        }
        return Some(path);
    }

    // Legacy unindexed file from an earlier client build: validate container
    // signature strictly before backfilling BLAKE3 into `voice-media-index.v1.json`.
    let legacy_valid = if voice_kind {
        has_valid_voice_audio_magic(&path)
    } else {
        has_valid_voice_audio_magic(&path)
            || received::is_playable(&path)
            || received::is_safe_open(&path, declared_name, declared_mime)
    };
    if !legacy_valid {
        evict();
        return None;
    }
    let _ = record_digest(media_folder, object_id, actual_len, &actual_b3, declared_mime);
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_media_dir(tag: &str) -> PathBuf {
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("rf-media-idx-{tag}-{pid}-{nanos}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        dir
    }

    fn valid_ogg_bytes() -> Vec<u8> {
        let mut bytes = Vec::from(
            &b"OggS\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x01\x13OpusHead\x01\x01\x38\x01\x80\xbb\x00\x00\x00\x00\x00"[..],
        );
        bytes.resize(512, 0x42);
        bytes
    }

    #[test]
    fn outbound_persistence_blake3_verification_and_1_byte_mutation_rejection() {
        let folder = temp_media_dir("b3-verify");
        let src = folder.join("staged.ogg");
        let ogg = valid_ogg_bytes();
        std::fs::write(&src, &ogg).expect("write ogg");

        let obj_id = "w-msg-77#0";
        let persisted = persist_outbound_file(&folder, obj_id, &src, Some("AUDIO/OGG"))
            .expect("persist outbound");
        assert!(persisted.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&persisted).expect("meta").permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                std::fs::metadata(index_path(&folder)).expect("idx meta").permissions().mode()
                    & 0o777,
                0o600
            );
        }

        let idx = load_index(&folder);
        let safe = file_safe(obj_id);
        let entry = idx.get(&safe).expect("indexed entry");
        assert_eq!(entry.byte_len, ogg.len() as u64);
        assert_eq!(entry.mime, "audio/ogg");
        assert_eq!(entry.blake3, blake3::hash(&ogg).to_hex().as_str());

        // Positive lookup succeeds when intact.
        assert_eq!(
            probe_verified_cached_file(
                &folder,
                obj_id,
                Some(ogg.len() as u64),
                Some("voice.ogg"),
                Some("audio/ogg"),
                true,
            ),
            Some(persisted.clone())
        );

        // Negative control 1: Flip a single bit (1 byte) in the cached file ->
        // probe MUST reject and delete both the corrupt file and its index entry!
        let mut tampered = std::fs::read(&persisted).expect("read cached");
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        std::fs::write(&persisted, &tampered).expect("overwrite tampered");

        assert_eq!(
            probe_verified_cached_file(
                &folder,
                obj_id,
                Some(ogg.len() as u64),
                Some("voice.ogg"),
                Some("audio/ogg"),
                true,
            ),
            None,
            "NEGATIVE CONTROL: 1-byte mutation must fail BLAKE3 verification"
        );
        assert!(!persisted.exists(), "tampered cached file must be deleted on mismatch");
        assert!(
            !load_index(&folder).contains_key(&safe),
            "tampered entry must be evicted from voice-media-index.v1.json"
        );

        // Negative control 2: 0-byte truncated file is rejected and deleted on startup sweep.
        let trunc_id = "w-msg-trunc#0";
        let trunc_path =
            persist_outbound_file(&folder, trunc_id, &src, Some("audio/ogg")).expect("persist");
        std::fs::write(&trunc_path, b"").expect("truncate to 0 bytes");
        verify_and_prune_folder(&folder);
        assert!(!trunc_path.exists(), "0-byte truncated file must be deleted on startup");
        assert!(!load_index(&folder).contains_key(&file_safe(trunc_id)));

        // Legacy backfill control: valid unindexed Ogg file is verified by header and backfilled,
        // whereas unindexed HTML garbage claiming to be voice is rejected and deleted!
        let legacy_ok_id = "legacy-ok#0";
        let legacy_ok_path = folder.join(file_safe(legacy_ok_id));
        std::fs::write(&legacy_ok_path, &ogg).expect("write legacy ogg");
        assert_eq!(
            probe_verified_cached_file(
                &folder,
                legacy_ok_id,
                Some(ogg.len() as u64),
                Some("voice.ogg"),
                Some("audio/ogg"),
                true,
            ),
            Some(legacy_ok_path.clone())
        );
        assert!(load_index(&folder).contains_key(&file_safe(legacy_ok_id)));

        let legacy_bad_id = "legacy-html#0";
        let legacy_bad_path = folder.join(file_safe(legacy_bad_id));
        let html = b"<!doctype html><script>alert(1)</script>";
        std::fs::write(&legacy_bad_path, html).expect("write fake html");
        assert_eq!(
            probe_verified_cached_file(
                &folder,
                legacy_bad_id,
                Some(html.len() as u64),
                Some("voice.ogg"),
                Some("audio/ogg"),
                true,
            ),
            None,
            "NEGATIVE CONTROL: HTML masquerading as legacy voice file must be rejected"
        );
        assert!(!legacy_bad_path.exists(), "corrupt legacy file must be deleted");

        let _ = std::fs::remove_dir_all(&folder);
    }
}
