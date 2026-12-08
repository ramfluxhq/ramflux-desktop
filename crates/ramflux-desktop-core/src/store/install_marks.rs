// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Restores whose install outcome is not known yet (rule 7 of the shared
//! backup and restore glossary).
//!
//! The install runs in the daemon, a separate process that outlives the
//! window, so the job id is marked here *before* `account.restore.install`
//! is handed to the daemon (see `Store::before_send`), by the session, not
//! by a panel. Policy refuses every further `InstallRestore` for a marked
//! job, whichever panel or caller sends it. The mark is one handle shared by
//! every store of the process (the daemon's and each account's), so it holds
//! across panels, session switches, a closed window and a restart.
//!
//! The set holds every marked job, each ended on its own, up to
//! [`MAX_INSTALL_MARKS`]; when it is full policy refuses installs of other
//! jobs and no mark is ever dropped.
//!
//! The mark ends only on positive evidence: the job is seen in any other
//! phase than checked (installing, done, failed or cancelled; a successful
//! install or cancel answers with such a row), the daemon answered the
//! install with a refusal (nothing started), the restored account was found
//! on the device, or [`INSTALL_MARK_SECS`] after it was set: core fails a
//! staged restore 30 minutes after its check, so by then the job can no
//! longer be installed. A list read that fails or does not show the job ends
//! nothing (an app-locked account's jobs are hidden from the list).
//!
//! It is also written to a small file in the application's state directory
//! (`[{"job_id": "...", "marked_at": <unix seconds>}]`, private permissions,
//! no secret and no path), loaded at start, so a restart inside the window
//! does not offer Install again.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::ids::BackupJobId;

/// How long a mark lasts: the 30 minutes core keeps a staged restore, plus
/// a 5-minute margin (shared rule 7).
pub const INSTALL_MARK_SECS: u64 = 35 * 60;

/// How many jobs may be marked at once. When the set is full, installs of
/// other jobs are refused (policy); a mark is never dropped to make room.
pub const MAX_INSTALL_MARKS: usize = 16;

/// The largest mark file read (16 rows fit in far less).
const MAX_FILE_BYTES: u64 = 64 * 1024;

/// File name of the mark file in the state directory.
pub const INSTALL_MARKS_FILE: &str = "restore-install-unknown.json";

#[derive(Debug, Serialize, Deserialize)]
struct Row {
    job_id: BackupJobId,
    marked_at: u64,
}

#[derive(Debug, Default)]
struct Inner {
    marks: BTreeMap<BackupJobId, u64>,
    file: Option<PathBuf>,
}

impl Inner {
    /// Drops the marks past the window. A mark stamped in the future (a
    /// clock that went back, or a damaged file) counts as made now, so no
    /// mark outlasts [`INSTALL_MARK_SECS`] from the moment it is seen. Whether
    /// anything changed.
    fn expire(&mut self, now: u64) -> bool {
        let before = self.marks.len();
        let mut changed = false;
        for at in self.marks.values_mut() {
            if *at > now {
                *at = now;
                changed = true;
            }
        }
        self.marks.retain(|_, at| now.saturating_sub(*at) < INSTALL_MARK_SECS);
        changed || self.marks.len() != before
    }

    /// Writes the file (best effort: a failed write leaves the memory mark,
    /// which still holds for this run).
    fn save(&self) {
        let Some(path) = self.file.as_deref() else { return };
        if self.marks.is_empty() {
            let _ = std::fs::remove_file(path);
            return;
        }
        let rows: Vec<Row> = self
            .marks
            .iter()
            .map(|(job_id, marked_at)| Row { job_id: job_id.clone(), marked_at: *marked_at })
            .collect();
        let Ok(text) = serde_json::to_vec(&rows) else { return };
        super::private_file::write_private(path, &text);
    }
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The shared set of restore jobs whose install outcome is unknown. Cloning
/// shares it.
#[derive(Debug, Clone, Default)]
pub struct InstallMarks {
    inner: Arc<Mutex<Inner>>,
}

impl InstallMarks {
    /// Marks kept in memory only (tests, screenshots).
    pub fn in_memory() -> Self {
        Self::default()
    }

    /// Marks kept in the file at `path`: the entries it holds are loaded now
    /// (an unreadable file holds none), those older than the window dropped.
    pub fn persistent(path: PathBuf) -> Self {
        Self::persistent_at(path, now_secs())
    }

    /// [`Self::persistent`] with the current time given in unix seconds.
    pub fn persistent_at(path: PathBuf, now: u64) -> Self {
        // Only a small regular file is read (no symlink is followed), and
        // one holding more rows than the set allows is refused whole.
        let rows: Vec<Row> = super::private_file::read_regular(&path, MAX_FILE_BYTES)
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .filter(|rows: &Vec<Row>| rows.len() <= MAX_INSTALL_MARKS)
            .unwrap_or_default();
        let mut inner = Inner {
            marks: rows.into_iter().map(|row| (row.job_id, row.marked_at)).collect(),
            file: Some(path),
        };
        if inner.expire(now) {
            inner.save();
        }
        Self { inner: Arc::new(Mutex::new(inner)) }
    }

    /// Marks `job`: its install request is about to be sent (or was sent
    /// and got no answer).
    pub fn mark(&self, job: &BackupJobId) {
        self.mark_at(job, now_secs());
    }

    /// [`Self::mark`] at `now` unix seconds.
    pub fn mark_at(&self, job: &BackupJobId, now: u64) {
        let mut inner = self.inner.lock();
        if inner.marks.contains_key(job) {
            return;
        }
        inner.expire(now);
        inner.marks.insert(job.clone(), now);
        inner.save();
    }

    /// Whether the outcome of `job`'s install is unknown (and no second
    /// install may be sent).
    pub fn is_marked(&self, job: &BackupJobId) -> bool {
        self.is_marked_at(job, now_secs())
    }

    /// [`Self::is_marked`] at `now` unix seconds.
    pub fn is_marked_at(&self, job: &BackupJobId, now: u64) -> bool {
        let mut inner = self.inner.lock();
        if inner.expire(now) {
            inner.save();
        }
        inner.marks.contains_key(job)
    }

    /// Whether the set holds [`MAX_INSTALL_MARKS`] jobs: no new install may
    /// start until one ends.
    pub fn is_full(&self) -> bool {
        let mut inner = self.inner.lock();
        if inner.expire(now_secs()) {
            inner.save();
        }
        inner.marks.len() >= MAX_INSTALL_MARKS
    }

    /// Ends the mark of `job` (positive evidence of its outcome).
    pub fn clear(&self, job: &BackupJobId) {
        let mut inner = self.inner.lock();
        if inner.marks.remove(job).is_some() {
            inner.save();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rf-marks-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_mark_is_shared_by_every_clone_and_ends_on_clear() {
        let marks = InstallMarks::in_memory();
        let other = marks.clone();
        let id = BackupJobId::new("j-1");
        assert!(!other.is_marked(&id));
        marks.mark(&id);
        assert!(other.is_marked(&id));
        other.clear(&id);
        assert!(!marks.is_marked(&id));
    }

    #[test]
    fn marks_are_a_set_ended_one_by_one_and_never_dropped_when_full() {
        let marks = InstallMarks::in_memory();
        let ids: Vec<BackupJobId> =
            (0..MAX_INSTALL_MARKS).map(|n| BackupJobId::new(format!("j-{n}"))).collect();
        for id in &ids {
            assert!(!marks.is_full());
            marks.mark(id);
        }
        assert!(marks.is_full());
        marks.mark(&BackupJobId::new("j-extra"));
        assert!(ids.iter().all(|id| marks.is_marked(id)), "nothing was dropped");
        marks.clear(&ids[3]);
        assert!(!marks.is_marked(&ids[3]));
        assert!(ids.iter().filter(|id| **id != ids[3]).all(|id| marks.is_marked(id)));
    }

    #[test]
    fn a_mark_ends_thirty_five_minutes_after_it_was_set() {
        let marks = InstallMarks::in_memory();
        let id = BackupJobId::new("j-1");
        marks.mark_at(&id, 1_000);
        assert!(marks.is_marked_at(&id, 1_000 + INSTALL_MARK_SECS - 1));
        assert!(!marks.is_marked_at(&id, 1_000 + INSTALL_MARK_SECS));
        // The shared rule: core's 30-minute staging window plus 5 minutes.
        assert_eq!(INSTALL_MARK_SECS, 35 * 60);
        marks.mark_at(&id, 1_000);
        assert!(marks.is_marked_at(&id, 1_000 + 34 * 60), "still held past 30 minutes");
        assert!(!marks.is_marked_at(&id, 1_000 + 35 * 60), "gone at 35 minutes");
    }

    #[test]
    fn a_mark_survives_a_restart_inside_the_window_and_holds_nothing_secret() {
        let dir = dir("restart");
        let path = dir.join("state").join(INSTALL_MARKS_FILE);
        let id = BackupJobId::new("j-7");
        InstallMarks::persistent_at(path.clone(), 5_000).mark_at(&id, 5_000);
        let text = std::fs::read_to_string(&path).expect("the file");
        assert_eq!(text, r#"[{"job_id":"j-7","marked_at":5000}]"#);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode();
            assert_eq!(mode(&path) & 0o777, 0o600);
            assert_eq!(mode(path.parent().unwrap()) & 0o777, 0o700);
        }
        let restarted = InstallMarks::persistent_at(path.clone(), 5_000 + 60);
        assert!(restarted.is_marked_at(&id, 5_000 + 60));
        // Past the window the entry is dropped from memory and file.
        let late = InstallMarks::persistent_at(path.clone(), 5_000 + INSTALL_MARK_SECS);
        assert!(!late.is_marked_at(&id, 5_000 + INSTALL_MARK_SECS));
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clearing_removes_the_entry_from_the_file_and_garbage_holds_nothing() {
        let dir = dir("clear");
        let path = dir.join(INSTALL_MARKS_FILE);
        let id = BackupJobId::new("j-1");
        let marks = InstallMarks::persistent_at(path.clone(), 10);
        marks.mark_at(&id, 10);
        assert!(path.exists());
        marks.clear(&id);
        assert!(!path.exists());
        std::fs::write(&path, b"not json").unwrap();
        assert!(!InstallMarks::persistent_at(path, 10).is_marked_at(&id, 10));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_future_stamp_counts_as_now_so_no_mark_outlasts_the_window() {
        let dir = dir("future");
        let path = dir.join(INSTALL_MARKS_FILE);
        let id = BackupJobId::new("j-f");
        std::fs::create_dir_all(&dir).unwrap();
        let day = 86_400;
        std::fs::write(&path, format!(r#"[{{"job_id":"j-f","marked_at":{}}}]"#, 1_000 + day))
            .unwrap();
        let marks = InstallMarks::persistent_at(path.clone(), 1_000);
        assert!(marks.is_marked_at(&id, 1_000 + INSTALL_MARK_SECS - 1), "held until then");
        assert!(!marks.is_marked_at(&id, 1_000 + INSTALL_MARK_SECS), "gone a window on");
        // The clock going back after a mark was made does the same.
        let marks = InstallMarks::in_memory();
        marks.mark_at(&id, 50_000);
        assert!(marks.is_marked_at(&id, 10_000));
        assert!(!marks.is_marked_at(&id, 10_000 + INSTALL_MARK_SECS));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_or_oversized_or_overfull_file_is_refused() {
        let dir = dir("refuse");
        std::fs::create_dir_all(&dir).unwrap();
        let row = r#"[{"job_id":"j-1","marked_at":10}]"#;
        let id = BackupJobId::new("j-1");
        // A symlink to a valid file is not followed.
        let real = dir.join("real.json");
        std::fs::write(&real, row).unwrap();
        let link = dir.join(INSTALL_MARKS_FILE);
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(!InstallMarks::persistent_at(link.clone(), 10).is_marked_at(&id, 10));
        std::fs::remove_file(&link).unwrap();
        // The same content as a plain file is read.
        std::fs::write(&link, row).unwrap();
        assert!(InstallMarks::persistent_at(link.clone(), 10).is_marked_at(&id, 10));
        // Larger than the cap: refused, though every row is valid.
        let pad = " ".repeat(usize::try_from(MAX_FILE_BYTES).unwrap());
        std::fs::write(&link, format!("{row}{pad}")).unwrap();
        assert!(!InstallMarks::persistent_at(link.clone(), 10).is_marked_at(&id, 10));
        // More rows than the set holds: refused whole.
        let rows: Vec<String> = (0..=MAX_INSTALL_MARKS)
            .map(|n| format!(r#"{{"job_id":"j-{n}","marked_at":10}}"#))
            .collect();
        std::fs::write(&link, format!("[{}]", rows.join(","))).unwrap();
        assert!(!InstallMarks::persistent_at(link, 10).is_marked_at(&id, 10));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn writing_never_goes_through_a_planted_link_and_tightens_the_directory() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = dir("plant");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, "keep me").unwrap();
        let path = dir.join(INSTALL_MARKS_FILE);
        std::os::unix::fs::symlink(&victim, path.with_extension("tmp")).unwrap();
        InstallMarks::persistent_at(path.clone(), 10).mark_at(&BackupJobId::new("j-1"), 10);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep me");
        assert!(std::fs::symlink_metadata(&path).unwrap().file_type().is_file());
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
