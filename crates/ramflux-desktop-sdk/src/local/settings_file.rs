// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The desktop settings file: a small versioned JSON file holding desktop
//! preferences and local bookkeeping only (pinned contexts, launch and
//! appearance choices, event-stream cursors, ids of delivery receipts
//! sent), never content, keys or secrets.
//!
//! Every writer reads, changes its own part and replaces the file
//! atomically (write a sibling, then rename), so one writer never drops
//! another's part. A file written under a newer schema is left untouched:
//! it reads as empty and is never overwritten, so an older build cannot
//! destroy a newer one's state.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;
use ramflux_desktop_core::{AccountId, ContextId};
use serde::{Deserialize, Serialize};

/// Process-wide lock serializing every read-modify-write cycle of the desktop
/// settings file so concurrent writers (cursors, pins, renames, appearance)
/// never clobber one another's updates.
static SETTINGS_LOCK: Mutex<()> = Mutex::new(());

use super::appearance::AppearanceSettings;
use super::launch::LaunchSettings;
use super::notifications::NotificationSettings;

/// Schema of the settings file. Bump it on an incompatible change; new
/// optional fields with defaults do not need a bump.
pub const SETTINGS_SCHEMA: u32 = 1;

fn legacy_schema() -> u32 {
    1
}

/// The persisted desktop settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopSettings {
    /// Schema the file was written with.
    #[serde(default = "legacy_schema")]
    pub schema: u32,
    /// Pinned contexts per account, in pin order.
    #[serde(default)]
    pub pinned: BTreeMap<AccountId, Vec<ContextId>>,
    /// Source, socket, daemon binary and data directory choices.
    #[serde(default)]
    pub launch: LaunchSettings,
    /// Theme and language choices of this device.
    #[serde(default, skip_serializing_if = "AppearanceSettings::is_empty")]
    pub appearance: AppearanceSettings,
    /// How much operating-system notifications reveal on this device.
    #[serde(default, skip_serializing_if = "NotificationSettings::is_empty")]
    pub notifications: NotificationSettings,
    /// The last event-stream entry applied, per daemon socket and account
    /// (a sequence number, not content).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stream_cursors: BTreeMap<String, BTreeMap<AccountId, u64>>,
    /// Agent creation requests still in flight, per account (request ids,
    /// hashes and states only; removed when a request ends), so the polling
    /// of a creation that waits for the phone resumes after a restart.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agent_creations: BTreeMap<AccountId, Vec<ramflux_desktop_core::AgentCreation>>,
    /// Authenticated public renames shown in conversations, per daemon
    /// socket and account (public names only, see [`crate::renames`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub name_changes: BTreeMap<String, BTreeMap<AccountId, Vec<crate::renames::RenameRecord>>>,
}

/// Why the settings file was not written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SettingsError {
    /// The file was written by a newer build; it is kept as it is.
    #[error("the settings file was written by a newer version (schema {0})")]
    NewerSchema(u32),
    /// The file could not be written.
    #[error("cannot write the settings file: {0}")]
    Io(String),
}

/// The settings at `path` under the current schema; `None` when missing,
/// unreadable or written under another schema.
pub fn read(path: &Path) -> Option<DesktopSettings> {
    read_any(path).filter(|settings| settings.schema == SETTINGS_SCHEMA)
}

fn read_any(path: &Path) -> Option<DesktopSettings> {
    // Refuse symlinks or non-regular files.
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// Reads the file at `path`, lets `change` edit it and writes it back
/// atomically. An unreadable or older file starts from defaults.
///
/// # Errors
///
/// [`SettingsError::NewerSchema`] when a newer build wrote the file (it
/// is left untouched), [`SettingsError::Io`] when it cannot be written.
pub fn update(path: &Path, change: impl FnOnce(&mut DesktopSettings)) -> Result<(), SettingsError> {
    let _guard = SETTINGS_LOCK.lock();
    let mut settings = match read_any(path) {
        Some(settings) if settings.schema > SETTINGS_SCHEMA => {
            return Err(SettingsError::NewerSchema(settings.schema));
        }
        Some(settings) if settings.schema == SETTINGS_SCHEMA => settings,
        _ => DesktopSettings { schema: SETTINGS_SCHEMA, ..DesktopSettings::default() },
    };
    change(&mut settings);
    let text =
        serde_json::to_string_pretty(&settings).map_err(|e| SettingsError::Io(e.to_string()))?;
    if let Some(dir) = path.parent() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .map_err(|e| SettingsError::Io(e.to_string()))?;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
        #[cfg(not(unix))]
        std::fs::create_dir_all(dir).map_err(|e| SettingsError::Io(e.to_string()))?;
    }
    // A unique sibling per write: two writers never share a partial file.
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let n = WRITES.fetch_add(1, Ordering::Relaxed);
    let partial = path.with_extension(format!("json.{}-{n}.partial", std::process::id()));
    let _ = std::fs::remove_file(&partial);
    {
        use std::io::Write as _;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut file = opts.open(&partial).map_err(|e| SettingsError::Io(e.to_string()))?;
        file.write_all(text.as_bytes()).map_err(|e| {
            let _ = std::fs::remove_file(&partial);
            SettingsError::Io(e.to_string())
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
        file.sync_all().map_err(|e| {
            let _ = std::fs::remove_file(&partial);
            SettingsError::Io(e.to_string())
        })?;
    }
    std::fs::rename(&partial, path).map_err(|e| {
        let _ = std::fs::remove_file(&partial);
        SettingsError::Io(e.to_string())
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rf-settings-{name}-{}", std::process::id()))
    }

    #[test]
    fn writers_keep_each_others_parts() {
        let dir = dir("parts");
        let path = dir.join("desktop-settings.json");
        update(&path, |s| {
            s.pinned.insert(AccountId::new("a"), vec![ContextId::new("g-1")]);
        })
        .expect("pins");
        update(&path, |s| s.launch.socket_path = Some(PathBuf::from("/tmp/x.sock"))).expect("l");
        let settings = read(&path).expect("file");
        assert_eq!(settings.pinned.len(), 1);
        assert_eq!(settings.launch.socket_path.as_deref(), Some(Path::new("/tmp/x.sock")));
        let leftovers = std::fs::read_dir(&dir).expect("dir").count();
        assert_eq!(leftovers, 1, "no partial files are left behind");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_file_without_launch_choices_still_reads() {
        let dir = dir("old");
        let path = dir.join("desktop-settings.json");
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(&path, r#"{"schema":1,"pinned":{"a":["g-1"]}}"#).expect("file");
        let settings = read(&path).expect("file");
        assert_eq!(settings.launch, LaunchSettings::default());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_newer_file_is_refused_and_kept() {
        let dir = dir("newer");
        let path = dir.join("desktop-settings.json");
        std::fs::create_dir_all(&dir).expect("dir");
        let newer = r#"{"schema":2,"other":true}"#;
        std::fs::write(&path, newer).expect("file");
        assert_eq!(read(&path), None);
        assert_eq!(update(&path, |_| {}), Err(SettingsError::NewerSchema(2)));
        assert_eq!(std::fs::read_to_string(&path).ok().as_deref(), Some(newer));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn settings_file_uses_private_permissions_and_refuses_symlinks() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = dir("private");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("desktop-settings.json");
        update(&path, |s| s.appearance.theme = Some("dark".into())).expect("write");
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let link = dir.join("link-settings.json");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert_eq!(read(&link), None, "symlinks are refused");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn concurrent_updates_preserve_every_writers_field() {
        let dir = dir("concurrent");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("desktop-settings.json");
        let threads = 8_usize;
        std::thread::scope(|scope| {
            for idx in 0..threads {
                let path = path.clone();
                scope.spawn(move || {
                    for iter in 0..4_u64 {
                        update(&path, |s| {
                            s.stream_cursors
                                .entry(format!("sock-{idx}"))
                                .or_default()
                                .insert(AccountId::new(format!("acct-{idx}")), iter + 1);
                        })
                        .expect("serialized settings update");
                    }
                });
            }
        });
        let final_settings = read(&path).expect("readable after concurrent updates");
        assert_eq!(final_settings.stream_cursors.len(), threads);
        for idx in 0..threads {
            let cursor = final_settings
                .stream_cursors
                .get(&format!("sock-{idx}"))
                .and_then(|m| m.get(&AccountId::new(format!("acct-{idx}"))))
                .copied();
            assert_eq!(cursor, Some(4), "writer {idx} update preserved");
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
