// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Secure OS-keychain storage for Desktop local account codes.
//!
//! Plaintext account unlock codes are never written to settings files or JSON
//! on disk:
//! - On macOS, codes are stored in the Data Protection Keychain with
//!   `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly` and local-only
//!   (`synchronizable = false`), falling back automatically to the macOS Login
//!   Keychain on unentitled development builds (`errSecMissingEntitlement`).
//! - On Linux, codes are stored in the Freedesktop Secret Service via `keyring`.
//! - Headless tests and in-memory scenarios use [`CredentialStore::in_memory`]
//!   so automated test runs never touch the developer's OS Keychain.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use parking_lot::Mutex;
use ramflux_desktop_core::{SecretInput, check_account_code};
use sha2::{Digest as _, Sha256};
use zeroize::{Zeroize as _, Zeroizing};

/// Maximum rejection-sampling batches when generating a 6-digit account code.
const CODE_GEN_BATCHES: usize = 32;

/// Uniform rejection threshold for `u32 % 1_000_000` (`4_294 * 1_000_000`).
const UNIFORM_LIMIT: u32 = 4_294_000_000;

/// Failures when generating or accessing local account credentials.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CredentialError {
    /// No OS secure credential store is available on this platform.
    #[error("secure credential store is unavailable on this platform")]
    Unavailable,
    /// The platform credential store returned an error (never contains secret bytes).
    #[error("secure credential store error: {0}")]
    Backend(String),
    /// The CSPRNG failed to produce a valid 6-digit account code.
    #[error("could not generate a valid account code")]
    GenerationFailed,
}

/// Canonical credential scope for a daemon socket path.
#[must_use]
pub fn scope_for_socket(socket_path: &Path) -> String {
    socket_path.to_string_lossy().into_owned()
}

/// Generates a cryptographically strong, non-trivial 6-digit numeric local
/// account code that passes [`check_account_code`].
///
/// # Errors
///
/// Returns [`CredentialError::GenerationFailed`] if OS randomness is
/// unavailable or no non-trivial code was sampled within bounded attempts.
pub fn generate_account_code() -> Result<SecretInput, CredentialError> {
    for _ in 0..CODE_GEN_BATCHES {
        let mut bytes =
            ramflux_crypto::random_32().map_err(|_| CredentialError::GenerationFailed)?;
        for &chunk in bytes.as_chunks::<4>().0 {
            let raw = u32::from_be_bytes(chunk);
            if raw >= UNIFORM_LIMIT {
                continue;
            }
            let candidate = SecretInput::new(format!("{:06}", raw % 1_000_000));
            if check_account_code(candidate.expose()).is_ok() {
                bytes.zeroize();
                return Ok(candidate);
            }
        }
        bytes.zeroize();
    }
    Err(CredentialError::GenerationFailed)
}

/// Domain-separated SHA-256 entry key for `(scope, account_id)`.
///
/// Hashing avoids leaking local socket paths or account ids into OS Keychain
/// metadata and keeps multiple daemons/sockets cleanly isolated.
#[must_use]
pub fn entry_key(scope: &str, account_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"ramflux-desktop-account-code-v1\0");
    hasher.update(scope.as_bytes());
    hasher.update(b"\0");
    hasher.update(account_id.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Handle to the local account credential store.
///
/// Cheap to clone (`Arc`). [`Debug`] never prints secrets.
#[derive(Clone)]
pub struct CredentialStore {
    inner: Arc<Backend>,
}

enum Backend {
    InMemory(Mutex<BTreeMap<String, Zeroizing<String>>>),
    OsKeychain {
        /// Cached presence hint keyed by [`entry_key`] so UI render paths
        /// never invoke synchronous OS Keychain calls on the main thread.
        known_present: Mutex<BTreeMap<String, bool>>,
    },
}

impl fmt::Debug for CredentialStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.inner.as_ref() {
            Backend::InMemory(_) => f.write_str("CredentialStore::InMemory(<redacted>)"),
            Backend::OsKeychain { .. } => f.write_str("CredentialStore::OsKeychain(<redacted>)"),
        }
    }
}

impl Default for CredentialStore {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl CredentialStore {
    /// An isolated in-memory credential store (for headless tests and demo scenarios).
    #[must_use]
    pub fn in_memory() -> Self {
        Self { inner: Arc::new(Backend::InMemory(Mutex::new(BTreeMap::new()))) }
    }

    /// The operating system's secure credential store (macOS Keychain / Linux Secret Service).
    #[must_use]
    pub fn os_keychain() -> Self {
        Self { inner: Arc::new(Backend::OsKeychain { known_present: Mutex::new(BTreeMap::new()) }) }
    }

    /// Whether this store is an in-memory store rather than the OS Keychain.
    #[must_use]
    pub fn is_in_memory(&self) -> bool {
        matches!(self.inner.as_ref(), Backend::InMemory(_))
    }

    /// Stores `secret` for `(scope, account_id)`, replacing any existing value.
    ///
    /// # Errors
    ///
    /// Returns [`CredentialError`] if the OS Keychain is unavailable or refuses
    /// the write.
    pub fn store(
        &self,
        scope: &str,
        account_id: &str,
        secret: &SecretInput,
    ) -> Result<(), CredentialError> {
        let key = entry_key(scope, account_id);
        match self.inner.as_ref() {
            Backend::InMemory(entries) => {
                entries.lock().insert(key, Zeroizing::new(secret.expose().to_owned()));
                Ok(())
            }
            Backend::OsKeychain { known_present } => {
                platform::store(&key, secret)?;
                known_present.lock().insert(key, true);
                Ok(())
            }
        }
    }

    /// Loads the stored credential for `(scope, account_id)`, if present.
    ///
    /// # Errors
    ///
    /// Returns [`CredentialError`] if the OS Keychain fails to answer.
    pub fn load(
        &self,
        scope: &str,
        account_id: &str,
    ) -> Result<Option<SecretInput>, CredentialError> {
        let key = entry_key(scope, account_id);
        match self.inner.as_ref() {
            Backend::InMemory(entries) => Ok(entries
                .lock()
                .get(&key)
                .map(|value| SecretInput::new(value.as_str().to_owned()))),
            Backend::OsKeychain { known_present } => {
                let loaded = platform::load(&key)?;
                known_present.lock().insert(key, loaded.is_some());
                Ok(loaded)
            }
        }
    }

    /// Deletes any stored credential for `(scope, account_id)`.
    ///
    /// Missing entries are treated as already deleted (`Ok(())`).
    ///
    /// # Errors
    ///
    /// Returns [`CredentialError`] if the OS Keychain refuses the deletion.
    pub fn delete(&self, scope: &str, account_id: &str) -> Result<(), CredentialError> {
        let key = entry_key(scope, account_id);
        match self.inner.as_ref() {
            Backend::InMemory(entries) => {
                entries.lock().remove(&key);
                Ok(())
            }
            Backend::OsKeychain { known_present } => {
                let result = platform::delete(&key);
                if result.is_ok() {
                    known_present.lock().insert(key, false);
                }
                result
            }
        }
    }

    /// Non-blocking cached presence check safe for UI render paths.
    ///
    /// Always returns `Some(bool)` for [`Self::in_memory`]. For
    /// [`Self::os_keychain`], returns `None` until [`Self::store`],
    /// [`Self::load`], [`Self::delete`], or [`Self::probe`] has run for this
    /// account.
    #[must_use]
    pub fn cached_present(&self, scope: &str, account_id: &str) -> Option<bool> {
        let key = entry_key(scope, account_id);
        match self.inner.as_ref() {
            Backend::InMemory(entries) => Some(entries.lock().contains_key(&key)),
            Backend::OsKeychain { known_present } => known_present.lock().get(&key).copied(),
        }
    }

    /// Checks whether a credential exists for `(scope, account_id)` and updates
    /// the cached presence flag, immediately zeroizing any secret read.
    ///
    /// # Errors
    ///
    /// Returns [`CredentialError`] if the OS Keychain fails to answer.
    pub fn probe(&self, scope: &str, account_id: &str) -> Result<bool, CredentialError> {
        let found = self.load(scope, account_id)?;
        Ok(found.is_some())
    }
}

/// Converts raw secret bytes into a [`SecretInput`], zeroizing the byte vector.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn bytes_to_secret(mut bytes: Vec<u8>) -> Result<SecretInput, CredentialError> {
    match String::from_utf8(bytes) {
        Ok(text) => Ok(SecretInput::new(text)),
        Err(err) => {
            bytes = err.into_bytes();
            bytes.zeroize();
            Err(CredentialError::Backend("stored credential is not valid UTF-8".to_owned()))
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use security_framework::access_control::{ProtectionMode, SecAccessControl};
    use security_framework::passwords::{
        PasswordOptions, delete_generic_password_options, generic_password,
        set_generic_password_options,
    };

    use super::{CredentialError, SecretInput, bytes_to_secret};

    const PROTECTED_SERVICE: &str = "org.ramflux.desktop.account-code.v1";
    const LOGIN_SERVICE: &str = "org.ramflux.desktop.account-code.login.v1";

    const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
    const ERR_SEC_MISSING_ENTITLEMENT: i32 = -34018;

    fn protected_query(key: &str) -> PasswordOptions {
        let mut opts = PasswordOptions::new_generic_password(PROTECTED_SERVICE, key);
        opts.set_access_synchronized(Some(false));
        opts.use_protected_keychain();
        opts
    }

    fn login_query(key: &str) -> PasswordOptions {
        let mut opts = PasswordOptions::new_generic_password(LOGIN_SERVICE, key);
        opts.set_access_synchronized(Some(false));
        opts
    }

    fn store_login(key: &str, secret: &SecretInput) -> Result<(), CredentialError> {
        let _ = delete_generic_password_options(login_query(key));
        set_generic_password_options(secret.expose().as_bytes(), login_query(key))
            .map_err(|err| CredentialError::Backend(format!("osstatus {}", err.code())))
    }

    pub(super) fn store(key: &str, secret: &SecretInput) -> Result<(), CredentialError> {
        // Delete before add so `SecItemUpdate` never sees `kSecAttrAccessControl`.
        let _ = delete_generic_password_options(protected_query(key));
        let access = SecAccessControl::create_with_protection(
            Some(ProtectionMode::AccessibleAfterFirstUnlockThisDeviceOnly),
            0,
        )
        .map_err(|err| CredentialError::Backend(format!("osstatus {}", err.code())))?;
        let mut opts = protected_query(key);
        opts.set_access_control(access);
        match set_generic_password_options(secret.expose().as_bytes(), opts) {
            Ok(()) => {
                // Remove any legacy login-keychain copy once the protected store succeeds.
                let _ = delete_generic_password_options(login_query(key));
                Ok(())
            }
            Err(err) if err.code() == ERR_SEC_MISSING_ENTITLEMENT => store_login(key, secret),
            Err(err) => Err(CredentialError::Backend(format!("osstatus {}", err.code()))),
        }
    }

    pub(super) fn load(key: &str) -> Result<Option<SecretInput>, CredentialError> {
        match generic_password(protected_query(key)) {
            Ok(bytes) => return bytes_to_secret(bytes).map(Some),
            Err(err)
                if err.code() == ERR_SEC_ITEM_NOT_FOUND
                    || err.code() == ERR_SEC_MISSING_ENTITLEMENT => {}
            Err(err) => return Err(CredentialError::Backend(format!("osstatus {}", err.code()))),
        }
        match generic_password(login_query(key)) {
            Ok(bytes) => bytes_to_secret(bytes).map(Some),
            Err(err) if err.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(None),
            Err(err) => Err(CredentialError::Backend(format!("osstatus {}", err.code()))),
        }
    }

    pub(super) fn delete(key: &str) -> Result<(), CredentialError> {
        let mut first_error = None;
        if let Err(err) = delete_generic_password_options(protected_query(key))
            && err.code() != ERR_SEC_ITEM_NOT_FOUND
            && err.code() != ERR_SEC_MISSING_ENTITLEMENT
        {
            first_error = Some(CredentialError::Backend(format!("osstatus {}", err.code())));
        }
        if let Err(err) = delete_generic_password_options(login_query(key))
            && err.code() != ERR_SEC_ITEM_NOT_FOUND
            && first_error.is_none()
        {
            first_error = Some(CredentialError::Backend(format!("osstatus {}", err.code())));
        }
        match first_error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use keyring::{Entry, Error as KeyringError};

    use super::{CredentialError, SecretInput, bytes_to_secret};

    const SERVICE: &str = "org.ramflux.desktop.account-code.v1";

    fn entry(key: &str) -> Result<Entry, CredentialError> {
        Entry::new(SERVICE, key).map_err(|err| CredentialError::Backend(err.to_string()))
    }

    pub(super) fn store(key: &str, secret: &SecretInput) -> Result<(), CredentialError> {
        entry(key)?
            .set_secret(secret.expose().as_bytes())
            .map_err(|err| CredentialError::Backend(err.to_string()))
    }

    pub(super) fn load(key: &str) -> Result<Option<SecretInput>, CredentialError> {
        match entry(key)?.get_secret() {
            Ok(bytes) => bytes_to_secret(bytes).map(Some),
            Err(KeyringError::NoEntry) => Ok(None),
            Err(err) => Err(CredentialError::Backend(err.to_string())),
        }
    }

    pub(super) fn delete(key: &str) -> Result<(), CredentialError> {
        match entry(key)?.delete_credential() {
            Ok(()) | Err(KeyringError::NoEntry) => Ok(()),
            Err(err) => Err(CredentialError::Backend(err.to_string())),
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod platform {
    use super::{CredentialError, SecretInput};

    pub(super) fn store(_key: &str, _secret: &SecretInput) -> Result<(), CredentialError> {
        Err(CredentialError::Unavailable)
    }

    pub(super) fn load(_key: &str) -> Result<Option<SecretInput>, CredentialError> {
        Ok(None)
    }

    pub(super) fn delete(_key: &str) -> Result<(), CredentialError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn generated_codes_are_six_digits_and_pass_policy() {
        let mut distinct = std::collections::BTreeSet::new();
        for _ in 0..32 {
            let code = generate_account_code().expect("CSPRNG generates valid code");
            assert_eq!(code.expose().len(), 6);
            assert!(code.expose().bytes().all(|b| b.is_ascii_digit()));
            assert!(
                check_account_code(code.expose()).is_ok(),
                "generated code must pass check_account_code"
            );
            distinct.insert(code.expose().to_owned());
        }
        assert!(distinct.len() > 20, "generated codes should be well distributed");
    }

    #[test]
    fn entry_keys_are_scoped_hashed_and_deterministic() {
        let a = entry_key("/tmp/a/rfd.sock", "acct-1");
        let b = entry_key("/tmp/b/rfd.sock", "acct-1");
        let c = entry_key("/tmp/a/rfd.sock", "acct-2");
        assert_eq!(a.len(), 64);
        assert_eq!(a, entry_key("/tmp/a/rfd.sock", "acct-1"));
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert!(!a.contains("acct-1") && !a.contains("rfd.sock"));
    }

    #[test]
    fn in_memory_store_isolates_scopes_and_redacts_debug() {
        let store = CredentialStore::in_memory();
        assert!(store.is_in_memory());
        let scope = scope_for_socket(Path::new("/tmp/test-a/rfd.sock"));
        let other = scope_for_socket(Path::new("/tmp/test-b/rfd.sock"));
        assert_eq!(store.cached_present(&scope, "acct-1"), Some(false));
        assert!(store.load(&scope, "acct-1").expect("load").is_none());

        let code = SecretInput::new("482913");
        store.store(&scope, "acct-1", &code).expect("store");
        assert_eq!(store.cached_present(&scope, "acct-1"), Some(true));
        assert_eq!(store.cached_present(&other, "acct-1"), Some(false));
        assert_eq!(
            store.load(&scope, "acct-1").expect("load").as_ref().map(SecretInput::expose),
            Some("482913")
        );
        assert!(store.load(&other, "acct-1").expect("other").is_none());
        assert!(!format!("{store:?}").contains("482913"));

        store.delete(&scope, "acct-1").expect("delete");
        assert_eq!(store.cached_present(&scope, "acct-1"), Some(false));
        assert!(store.load(&scope, "acct-1").expect("load after delete").is_none());
    }
}
