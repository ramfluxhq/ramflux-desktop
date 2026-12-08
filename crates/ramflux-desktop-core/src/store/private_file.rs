// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Small private state files (the install marks, the owned-daemon record).
//!
//! Reading refuses anything that is not a plain regular file (a symlink is
//! never followed) or that is larger than the caller's cap. Writing makes
//! the directory private even when it already exists, creates the temporary
//! file exclusively (never through a planted link) and renames it over the
//! target.

use std::io::Read as _;
use std::path::Path;

/// The largest state file read: 64 KiB.
pub const MAX_STATE_FILE_BYTES: u64 = 64 * 1024;

/// The bytes of the regular file at `path`, or `None` when it is missing,
/// is a symlink or anything but a regular file, is larger than `max` bytes,
/// or cannot be read.
pub fn read_regular(path: &Path, max: u64) -> Option<Vec<u8>> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() || meta.len() > max {
        return None;
    }
    let mut bytes = Vec::new();
    // One byte more than the cap: a file that grew after the check is
    // refused too.
    std::fs::File::open(path).ok()?.take(max + 1).read_to_end(&mut bytes).ok()?;
    (u64::try_from(bytes.len()).ok()? <= max).then_some(bytes)
}

/// Writes `bytes` to `path` with private permissions (best effort).
#[cfg(unix)]
pub fn write_private(path: &Path, bytes: &[u8]) {
    use std::io::Write as _;
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
    if let Some(dir) = path.parent() {
        let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir);
        // An existing directory is tightened too.
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    let temp = path.with_extension("tmp");
    // A stale temp file (or a planted link) is removed, never written
    // through: the new one must not exist (`create_new` is O_EXCL).
    let _ = std::fs::remove_file(&temp);
    let written =
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temp).and_then(
            |mut file| {
                file.write_all(bytes)?;
                file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
                file.sync_all()
            },
        );
    if written.is_ok() && std::fs::rename(&temp, path).is_ok() {
        return;
    }
    let _ = std::fs::remove_file(&temp);
}

/// Writes `bytes` to `path` (best effort).
#[cfg(not(unix))]
pub fn write_private(path: &Path, bytes: &[u8]) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let temp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&temp);
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .and_then(|mut file| std::io::Write::write_all(&mut file, bytes));
    if written.is_ok() && std::fs::rename(&temp, path).is_ok() {
        return;
    }
    let _ = std::fs::remove_file(&temp);
}
