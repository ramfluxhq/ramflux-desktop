// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Account-scoped private avatar PNG cache.
//!
//! Files are stored under `<account_media_folder>/avatars/` (mode `0700` on
//! Unix) and named exclusively from SHA-256 digests of
//! `(account_id, subject, sha256(writer_epoch), seq)` — unvalidated strings
//! such as `writer_epoch` or `subject` are NEVER interpolated into file paths.

use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

/// Subdirectory inside an account's private media folder.
const AVATAR_DIR: &str = "avatars";

fn hex_prefix(bytes: &[u8], hex_chars: usize) -> String {
    let mut out = String::with_capacity(hex_chars);
    for &b in bytes.iter().take(hex_chars / 2) {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn sha256_bytes(parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            hasher.update([0_u8]);
        }
        hasher.update(part);
    }
    hasher.finalize().into()
}

/// Deterministic, path-safe filename prefix for `(account_id, subject)`.
fn subject_prefix(account_id: &str, subject: &str) -> String {
    let digest = sha256_bytes(&[account_id.as_bytes(), subject.as_bytes()]);
    hex_prefix(&digest, 24)
}

/// Deterministic, path-safe filename for `(account_id, subject, sha256(writer_epoch), seq)`.
pub fn cache_filename(account_id: &str, subject: &str, writer_epoch: &str, seq: u64) -> String {
    let epoch_hash = sha256_bytes(&[writer_epoch.as_bytes()]);
    let key_hash =
        sha256_bytes(&[account_id.as_bytes(), subject.as_bytes(), &epoch_hash, &seq.to_be_bytes()]);
    format!("{}-{}.png", subject_prefix(account_id, subject), hex_prefix(&key_hash, 24))
}

/// Returns the account-scoped avatar cache directory inside `media_folder`.
pub fn cache_dir(media_folder: &Path) -> PathBuf {
    media_folder.join(AVATAR_DIR)
}

/// Returns the cached avatar file path if the exact `(account_id, subject,
/// writer_epoch, seq)` entry already exists on disk.
pub fn lookup(
    media_folder: &Path,
    account_id: &str,
    subject: &str,
    writer_epoch: &str,
    seq: u64,
) -> Option<PathBuf> {
    let target =
        cache_dir(media_folder).join(cache_filename(account_id, subject, writer_epoch, seq));
    target.is_file().then_some(target)
}

fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Stores `png_bytes` in the account-scoped avatar cache, evicting any older
/// cached revision of the same `(account_id, subject)`.
pub fn store(
    media_folder: &Path,
    account_id: &str,
    subject: &str,
    writer_epoch: &str,
    seq: u64,
    png_bytes: &[u8],
) -> Option<PathBuf> {
    let dir = cache_dir(media_folder);
    ensure_private_dir(&dir).ok()?;
    let target_name = cache_filename(account_id, subject, writer_epoch, seq);
    let target = dir.join(&target_name);
    if target.exists() {
        return Some(target);
    }
    // Evict stale revisions of the same subject before writing the new one.
    evict_subject(media_folder, account_id, subject);
    let tmp = dir.join(format!(".{target_name}.tmp"));
    std::fs::write(&tmp, png_bytes).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    if std::fs::rename(&tmp, &target).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    Some(target)
}

/// Evicts all cached avatar files for `(account_id, subject)`.
pub fn evict_subject(media_folder: &Path, account_id: &str, subject: &str) {
    let dir = cache_dir(media_folder);
    let prefix = format!("{}-", subject_prefix(account_id, subject));
    let Ok(entries) = std::fs::read_dir(&dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with(&prefix) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Evicts the entire avatar cache for an account (on lock, sign-out, or remove).
pub fn evict_account(media_folder: &Path) {
    let dir = cache_dir(media_folder);
    if dir.exists() {
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_filename_never_interpolates_raw_writer_epoch_or_subject() {
        let name = cache_filename("acc-1", "../../../etc/passwd", "../../evil/epoch", 7);
        assert!(!name.contains(".."));
        assert!(!name.contains('/'));
        assert!(!name.contains("evil"));
        assert!(!name.contains("passwd"));
        assert!(name.ends_with(".png"));
    }

    #[test]
    fn store_evicts_older_revision_and_evict_account_clears_dir() {
        let root = std::env::temp_dir().join(format!("rf-avatar-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let p1 = store(&root, "acc-1", "self", "1", 1, b"png-1").expect("store v1");
        assert!(p1.exists());
        let p2 = store(&root, "acc-1", "self", "1", 2, b"png-2").expect("store v2");
        assert!(p2.exists());
        assert!(!p1.exists(), "older revision must be evicted");
        evict_subject(&root, "acc-1", "self");
        assert!(!p2.exists());
        let p3 = store(&root, "acc-1", "peer-a", "1", 1, b"png-3").expect("store peer");
        assert!(p3.exists());
        evict_account(&root);
        assert!(!cache_dir(&root).exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
