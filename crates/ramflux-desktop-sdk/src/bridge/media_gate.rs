// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! When the media engine may act for an account, and the accounts whose
//! media is being erased.
//!
//! An account's media engine acts only while the account is open: from the
//! moment its stream opens (the daemon is reachable and the account is
//! unlocked) until it locks, times out, its stream reports it not open, the
//! daemon goes away, its scope ends, or it is removed. Each open starts a
//! new epoch. Every automatic step takes the epoch when it starts and asks
//! [`MediaGate::is_open`] immediately before each call it makes and
//! immediately after each await; nothing else decides it. The gate starts
//! with no account open, so it refuses by default.
//!
//! While an account is being removed its media folder is marked for
//! erasure (process-wide, by folder): the gate stays shut for it, the
//! outbox and the download folder refuse to be written, and the removal
//! cancels the downloads registered here before the folder goes, and the
//! sends watched here.
//!
//! One process at a time acts for an account's media: the engine holds an
//! exclusive lock on a file in the account's media folder while the
//! account is open, and a process that cannot take it keeps the gate shut.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use parking_lot::Mutex;

/// The accounts an engine may act for, each with the epoch of its open.
#[derive(Debug, Default)]
pub(super) struct MediaGate {
    state: Mutex<GateState>,
}

#[derive(Debug, Default)]
struct GateState {
    /// The open accounts and the epoch each was opened under.
    open: BTreeMap<String, u64>,
    /// The last epoch of every account seen (an epoch never repeats).
    epochs: BTreeMap<String, u64>,
    /// Each account's media folder (for the erasure mark).
    folders: BTreeMap<String, PathBuf>,
}

impl MediaGate {
    /// Opens `account` (its media in `folder`) under a new epoch; answers it.
    pub(super) fn open(&self, account: &str, folder: Option<PathBuf>) -> u64 {
        let mut state = self.state.lock();
        let epoch = state.epochs.get(account).copied().unwrap_or(0).saturating_add(1);
        state.epochs.insert(account.to_owned(), epoch);
        state.open.insert(account.to_owned(), epoch);
        match folder {
            Some(folder) => state.folders.insert(account.to_owned(), folder),
            None => state.folders.remove(account),
        };
        epoch
    }

    /// Closes `account`: every step under an earlier epoch stops at its next
    /// check. Only `account`'s entries change.
    pub(super) fn close(&self, account: &str) {
        let mut state = self.state.lock();
        state.open.remove(account);
        let next = state.epochs.get(account).copied().unwrap_or(0).saturating_add(1);
        state.epochs.insert(account.to_owned(), next);
    }

    /// The epoch `account` is open under, if it is open.
    pub(super) fn epoch(&self, account: &str) -> Option<u64> {
        let state = self.state.lock();
        let epoch = state.open.get(account).copied()?;
        let erasing = state.folders.get(account).is_some_and(|f| erasing(f));
        (!erasing).then_some(epoch)
    }

    /// The one check: `account` is open, under `epoch`, and its media is not
    /// being erased.
    pub(super) fn is_open(&self, account: &str, epoch: u64) -> bool {
        self.epoch(account) == Some(epoch)
    }
}

/// The media folders of closed accounts: neither read nor written until
/// their account opens again.
static SEALED: Mutex<std::collections::BTreeSet<PathBuf>> =
    parking_lot::const_mutex(std::collections::BTreeSet::new());

/// Seals `folder` (its account closed).
pub(super) fn seal(folder: &Path) {
    SEALED.lock().insert(folder.to_path_buf());
}

/// Unseals `folder` (its account opened).
pub(super) fn unseal(folder: &Path) {
    SEALED.lock().remove(folder);
}

/// Whether `path` is in a sealed media folder.
pub(crate) fn sealed(path: &Path) -> bool {
    SEALED.lock().iter().any(|folder| path.starts_with(folder))
}

/// The erasure marks, by media folder.
static ERASING: Mutex<BTreeMap<PathBuf, Erasure>> = parking_lot::const_mutex(BTreeMap::new());

#[derive(Debug, Default)]
struct Erasure {
    /// The removal is under way, or it happened (the folder must not be
    /// written).
    active: bool,
    /// The removal happened: the mark stays until the account opens again.
    done: bool,
    /// The downloads running for the folder (their daemon handles).
    imports: BTreeSet<String>,
}

/// Marks `folder` as being erased: from now on nothing writes into it,
/// and every send watched for it is cancelled.
pub(crate) fn begin_erasure(folder: &Path) {
    ERASING.lock().entry(folder.to_path_buf()).or_default().active = true;
    let mut cancels = CANCELS.lock();
    if let Some(flags) = cancels.remove(folder) {
        for flag in flags.iter().filter_map(Weak::upgrade) {
            flag.store(true, Ordering::SeqCst);
        }
    }
}

/// The cancel flags of the sends running for each media folder, in every
/// scope of the process.
static CANCELS: Mutex<BTreeMap<PathBuf, Vec<Weak<AtomicBool>>>> =
    parking_lot::const_mutex(BTreeMap::new());

/// Watches the cancel flag of a send running for `folder`: a removal of
/// its account sets it (at once when one is under way).
pub(super) fn watch_cancel(folder: &Path, cancel: &Arc<AtomicBool>) {
    if erasing(folder) {
        cancel.store(true, Ordering::SeqCst);
        return;
    }
    let mut cancels = CANCELS.lock();
    let flags = cancels.entry(folder.to_path_buf()).or_default();
    flags.retain(|flag| flag.strong_count() > 0);
    flags.push(Arc::downgrade(cancel));
}

/// The name of the lock file in an account's media folder.
const LOCK_FILE: &str = ".media.lock";

/// The media locks this process holds, by folder (a removal releases one).
static LOCKS: Mutex<BTreeMap<PathBuf, Weak<File>>> = parking_lot::const_mutex(BTreeMap::new());

/// The exclusive lock on an account's media folder: held while the value
/// lives (or until its account is removed).
#[derive(Debug)]
pub(super) struct MediaLock {
    file: Arc<File>,
}

/// Takes the exclusive lock on `folder` (created owner-only when missing).
/// `Ok(None)` when another process (or another scope) holds it.
///
/// # Errors
///
/// The folder or its lock file cannot be created or locked.
pub(super) fn take_lock(folder: &Path) -> std::io::Result<Option<MediaLock>> {
    std::fs::create_dir_all(folder)?;
    crate::importer::restrict(folder, 0o700);
    let path = folder.join(LOCK_FILE);
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)?;
    crate::importer::restrict(&path, 0o600);
    match file.try_lock() {
        Ok(()) => {
            let file = Arc::new(file);
            LOCKS.lock().insert(folder.to_path_buf(), Arc::downgrade(&file));
            Ok(Some(MediaLock { file }))
        }
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}

/// Whether this process holds the lock on `folder` (a scope's lock that is
/// still alive).
pub(super) fn held_here(folder: &Path) -> bool {
    LOCKS.lock().get(folder).is_some_and(|file| file.strong_count() > 0)
}

/// The account of `folder` was removed: the lock this process holds on it
/// is released.
pub(super) fn release_lock(folder: &Path) {
    if let Some(file) = LOCKS.lock().remove(folder).and_then(|file| file.upgrade()) {
        let _ = file.unlock();
    }
}

impl Drop for MediaLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Lifts the mark on `folder` (a removal that did not happen, or an
/// account opened again).
pub(crate) fn end_erasure(folder: &Path) {
    let mut marks = ERASING.lock();
    if let Some(mark) = marks.get_mut(folder) {
        mark.active = false;
        if mark.imports.is_empty() {
            marks.remove(folder);
        }
    }
}

/// The removal of `folder`'s account happened: nothing writes into it
/// until the account opens again.
pub(super) fn finish_erasure(folder: &Path) {
    if let Some(mark) = ERASING.lock().get_mut(folder) {
        mark.done = true;
    }
}

/// The account of `folder` opened: the mark of a removal that happened is
/// lifted (the account exists again); one under way stays.
pub(super) fn reopened(folder: &Path) {
    let mut marks = ERASING.lock();
    if marks.get(folder).is_some_and(|mark| mark.done) {
        marks.remove(folder);
    }
}

/// Whether `path` is in (or is) a media folder being erased.
pub(crate) fn erasing(path: &Path) -> bool {
    ERASING.lock().iter().any(|(folder, mark)| mark.active && path.starts_with(folder))
}

/// Registers a running download of `folder` (its daemon import handle).
pub(super) fn note_import(folder: &Path, import: &str) {
    ERASING.lock().entry(folder.to_path_buf()).or_default().imports.insert(import.to_owned());
}

/// Forgets a download of `folder` that ended.
pub(super) fn forget_import(folder: &Path, import: &str) {
    let mut marks = ERASING.lock();
    if let Some(mark) = marks.get_mut(folder) {
        mark.imports.remove(import);
        if !mark.active && mark.imports.is_empty() {
            marks.remove(folder);
        }
    }
}

/// The downloads registered for `folder`.
pub(super) fn imports(folder: &Path) -> Vec<String> {
    ERASING
        .lock()
        .get(folder)
        .map(|mark| mark.imports.iter().cloned().collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gate_refuses_by_default_and_each_open_is_a_new_epoch() {
        let gate = MediaGate::default();
        assert_eq!(gate.epoch("a"), None, "nothing is open before the first open");
        assert!(!gate.is_open("a", 0));
        let first = gate.open("a", None);
        assert!(gate.is_open("a", first));
        gate.close("a");
        assert!(!gate.is_open("a", first));
        let second = gate.open("a", None);
        assert_ne!(first, second);
        assert!(!gate.is_open("a", first), "a step of the earlier open stays stopped");
        assert!(gate.is_open("a", second));
    }

    #[test]
    fn closing_one_account_leaves_another_open() {
        let gate = MediaGate::default();
        let a = gate.open("a", None);
        let b = gate.open("b", None);
        gate.close("b");
        assert!(gate.is_open("a", a));
        assert!(!gate.is_open("b", b));
    }

    #[test]
    fn a_folder_being_erased_shuts_the_gate_and_refuses_writes() {
        let folder = std::env::temp_dir().join(format!("rf-gate-erase-{}", std::process::id()));
        let gate = MediaGate::default();
        let epoch = gate.open("a", Some(folder.clone()));
        note_import(&folder, "imp-1");
        begin_erasure(&folder);
        assert!(!gate.is_open("a", epoch));
        assert!(erasing(&folder.join("outbox").join("op")));
        assert_eq!(imports(&folder), vec!["imp-1".to_owned()]);
        forget_import(&folder, "imp-1");
        end_erasure(&folder);
        assert!(!erasing(&folder));
        assert!(gate.is_open("a", epoch));
        // A removal that happened keeps the folder shut until an open.
        begin_erasure(&folder);
        reopened(&folder);
        assert!(erasing(&folder), "a removal under way stays");
        finish_erasure(&folder);
        assert!(erasing(&folder));
        reopened(&folder);
        assert!(!erasing(&folder));
    }

    #[test]
    fn a_removal_cancels_the_sends_watched_for_its_folder() {
        let folder = std::env::temp_dir().join(format!("rf-gate-cancel-{}", std::process::id()));
        let other = folder.with_extension("other");
        let (send, elsewhere) =
            (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        watch_cancel(&folder, &send);
        watch_cancel(&other, &elsewhere);
        begin_erasure(&folder);
        assert!(send.load(Ordering::SeqCst), "the removal cancels the send");
        assert!(!elsewhere.load(Ordering::SeqCst), "another account's send goes on");
        let late = Arc::new(AtomicBool::new(false));
        watch_cancel(&folder, &late);
        assert!(late.load(Ordering::SeqCst), "a send started during the removal is cancelled");
        end_erasure(&folder);
    }
}
