// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The record of a daemon the desktop started and has not stopped yet.
//!
//! Written when a start succeeds and removed when that daemon stops or
//! exits. If the application ends without removing it (a crash), the next
//! start finds the record: a daemon answering on the recorded socket was
//! left behind by the desktop, and the user can stop it (`daemon.stop`). A
//! daemon the user started without the desktop leaves no record and is never
//! offered for stopping.
//!
//! The record is a small JSON file next to the settings file; it holds a
//! process id and a socket path only.

use std::path::{Path, PathBuf};

use ramflux_desktop_core::store::private_file;
use serde::{Deserialize, Serialize};

use super::paths;

/// File name of the record in the state directory.
pub const OWNED_DAEMON_FILE: &str = "owned-daemon.json";

/// A daemon the desktop started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnedDaemon {
    /// Its process id.
    pub pid: u32,
    /// The socket it listens on.
    pub socket: PathBuf,
}

/// Where the record lives.
#[derive(Debug, Clone, Default)]
pub struct OwnedDaemonFile {
    path: Option<PathBuf>,
}

impl OwnedDaemonFile {
    /// Nowhere (tests, screenshots): nothing is recorded.
    pub fn in_memory() -> Self {
        Self { path: None }
    }

    /// At `path`.
    pub fn at(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    /// In the platform state directory.
    pub fn default_location() -> Self {
        Self { path: paths::state_dir().map(|dir| dir.join(OWNED_DAEMON_FILE)) }
    }

    /// The file, if any.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// The recorded daemon, if a record exists and reads.
    pub fn load(&self) -> Option<OwnedDaemon> {
        // A small regular file only; a symlink is never followed.
        let bytes = private_file::read_regular(self.path.as_deref()?, 4096)?;
        serde_json::from_slice(&bytes).ok()
    }

    /// Records `daemon` (best effort: without a record a crash leaves an
    /// unoffered daemon, nothing worse).
    pub fn record(&self, daemon: &OwnedDaemon) {
        let Some(path) = self.path.as_deref() else { return };
        if let Ok(text) = serde_json::to_vec(daemon) {
            private_file::write_private(path, &text);
        }
    }

    /// Removes the record.
    pub fn clear(&self) {
        if let Some(path) = self.path.as_deref() {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_survives_until_cleared() {
        let dir = std::env::temp_dir().join(format!("rf-owned-{}", std::process::id()));
        let file = OwnedDaemonFile::at(dir.join(OWNED_DAEMON_FILE));
        assert_eq!(file.load(), None);
        let daemon = OwnedDaemon { pid: 42, socket: PathBuf::from("/tmp/x.sock") };
        file.record(&daemon);
        assert_eq!(OwnedDaemonFile::at(dir.join(OWNED_DAEMON_FILE)).load(), Some(daemon));
        file.clear();
        assert_eq!(file.load(), None);
        assert_eq!(OwnedDaemonFile::in_memory().load(), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_or_oversized_record_is_refused_and_the_write_is_exclusive() {
        let dir = std::env::temp_dir().join(format!("rf-owned-refuse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(OWNED_DAEMON_FILE);
        let daemon = OwnedDaemon { pid: 7, socket: PathBuf::from("/tmp/y.sock") };
        let text = serde_json::to_string(&daemon).unwrap();
        let real = dir.join("real.json");
        std::fs::write(&real, &text).unwrap();
        std::os::unix::fs::symlink(&real, &path).unwrap();
        assert_eq!(OwnedDaemonFile::at(path.clone()).load(), None, "a symlink is not followed");
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, format!("{text}{}", " ".repeat(5000))).unwrap();
        assert_eq!(OwnedDaemonFile::at(path.clone()).load(), None, "an oversized file");
        std::fs::remove_file(&path).unwrap();
        // A link planted at the temp name is replaced, not written through.
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, "keep me").unwrap();
        std::os::unix::fs::symlink(&victim, path.with_extension("tmp")).unwrap();
        let file = OwnedDaemonFile::at(path);
        file.record(&daemon);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep me");
        assert_eq!(file.load(), Some(daemon));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
