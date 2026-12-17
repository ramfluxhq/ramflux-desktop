// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! How the SDK source reaches the daemon, follows its event stream, and how
//! it reconnects when the stream is unavailable.

use std::path::PathBuf;
use std::time::Duration;

pub use crate::bus::deadline::Deadlines;

/// Default daemon socket (the reference CLI's default).
pub const DEFAULT_SOCKET: &str = "/tmp/ramflux/rfd.sock";

/// Default waits, in milliseconds, before repeating a node lookup that
/// macOS Local Network privacy may have blocked: the system refreshes its
/// record of the app (or shows its prompt) on the blocked attempt, so a
/// repeat a moment later goes through.
pub const LOCAL_NETWORK_RETRY_MS: [u16; 2] = [2_000, 4_000];

/// Which message schema this build opens (S10c D1). This build reads the
/// message read model of storage generation 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SchemaSupport {
    /// Generation 0 only (a daemon that reports none, or 0); kept for the
    /// gate's own tests, never built for the app.
    #[cfg(feature = "test-support")]
    Legacy,
    /// Generation 1: the read model (`message.read`).
    #[default]
    V1,
}

/// Settings of the SDK source.
#[derive(Debug, Clone)]
pub struct SdkConfig {
    /// Which message schema this build opens.
    pub schema_support: SchemaSupport,
    /// Test-only ordering of a late phrase handoff after its ready event.
    #[cfg(feature = "test-support")]
    pub phrase_handoff_gate: Option<std::sync::Arc<crate::test_support::PhraseHandoffGate>>,
    /// Freeze Tokio time for deterministic test-driven deadline advancement.
    #[cfg(feature = "test-support")]
    pub pause_test_time: bool,
    /// The daemon's local-bus socket.
    pub socket_path: PathBuf,
    /// Longest wait for the daemon socket to accept a connection.
    pub connect_timeout: Duration,
    /// Deadlines of requests, by what the method does.
    pub deadlines: Deadlines,
    /// Wait before re-attaching after the daemon went away.
    pub reconnect_backoff: Duration,
    /// The desktop settings file holding pinned contexts; `None` keeps pins
    /// in memory only.
    pub settings_path: Option<PathBuf>,
    /// Waits, in milliseconds, before each repeat of a node lookup that
    /// macOS Local Network privacy may have blocked; a zero ends the
    /// repeats. (Milliseconds keep the settings as small as before.)
    pub local_network_retry_ms: [u16; 2],
    /// Whether voice calls may be used (on by default). On, each account
    /// snapshot reads `call.list`: a daemon that answers it has the CALL-01
    /// call API (`call.invite`, `call.answer`, `call.reject`, `call.hangup`
    /// and the `call.changed` event), and the call
    /// methods are declared supported; until then, with a daemon without
    /// it, or off, they are declared unsupported (`backend.gap.calls`).
    pub call_api: bool,
    /// Whether full backup and restore may be used (on by default). On,
    /// each account snapshot reads `account.backup.jobs`: a daemon that
    /// answers it has the BACKUP-01 job API (`account.backup.create`,
    /// `account.restore.verify`, `account.restore.install`,
    /// `account.backup.cancel`, and `account.backup.job.changed` on the
    /// daemon-level job stream), the backup methods are declared supported
    /// and the scope opens its job link ([`crate::bus::jobs`]); until then,
    /// with a daemon without it, or off, they are declared unsupported
    /// (`backend.gap.full_backup`).
    pub backup_api: bool,
    /// Whether an inline media thumbnail may be shown (the local opt-in; off
    /// by default). Off, a message's media always shows as a file row and no
    /// thumbnail is checked or decoded.
    pub inline_thumbnails: bool,
    /// Secure local credential store for automatic account unlock when App Lock
    /// is off. Defaults to [`crate::local::CredentialStore::in_memory`] so tests
    /// never touch the developer's OS Keychain; production desktop launches set
    /// [`crate::local::CredentialStore::os_keychain`].
    pub credentials: crate::local::CredentialStore,
}

impl SdkConfig {
    /// Defaults for `socket_path`.
    pub fn new(socket_path: impl Into<PathBuf>) -> Self {
        Self {
            #[cfg(feature = "test-support")]
            phrase_handoff_gate: None,
            #[cfg(feature = "test-support")]
            pause_test_time: false,
            socket_path: socket_path.into(),
            connect_timeout: Duration::from_secs(2),
            deadlines: Deadlines::standard(),
            reconnect_backoff: Duration::from_secs(1),
            settings_path: None,
            local_network_retry_ms: LOCAL_NETWORK_RETRY_MS,
            call_api: true,
            backup_api: true,
            inline_thumbnails: false,
            credentials: crate::local::CredentialStore::in_memory(),
            schema_support: SchemaSupport::V1,
        }
    }
}

impl Default for SdkConfig {
    fn default() -> Self {
        Self::new(DEFAULT_SOCKET)
    }
}
