// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The PRX runtime on this computer, managed in process (as `rf prx` does).
//!
//! The provider key of an install is handed to the SDK host controller only
//! through its key callback, which answers for the provider the owner chose
//! and for nothing else. It is never logged, never stored, never put in a
//! body or an event, and its copy is wiped when the call ends. Refusals of
//! the host come back as the host's typed codes; nothing else from the host
//! (paths, command output) is kept.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ramflux_desktop_core::{AgentRuntimeAction, SecretInput};
use ramflux_sdk::SdkError;
use ramflux_sdk::prx_host::{self, Action, Request, Status};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::bus::BusError;

/// Maximum time the launch-time background probe spends checking loopback
/// capabilities of an existing local PRX runtime before falling back to
/// starting the daemon without PRX.
const FRESH_DETECT_TIMEOUT: Duration = Duration::from_secs(2);

/// The Ramflux-managed PRX state directory (`~/.local/share/ramflux/prx`).
pub fn managed_state_dir() -> Option<PathBuf> {
    home_dir().map(|home| managed_state_dir_in(&home))
}

/// The standard standalone OpenPRX state directory (`~/.openprx`).
pub fn external_openprx_state_dir() -> Option<PathBuf> {
    home_dir().map(|home| external_openprx_state_dir_in(&home))
}

/// Candidate PRX state directories checked in priority order: Ramflux-managed
/// first, then standalone `~/.openprx`.
pub fn candidate_state_dirs() -> Vec<PathBuf> {
    home_dir().map(|home| candidate_state_dirs_in(&home)).unwrap_or_default()
}

/// Compares two directory paths by canonical target when both resolve on disk,
/// falling back to lexical equality when either path does not yet exist.
///
/// Recognizing canonical targets ensures a symlink pointing at `~/.openprx`
/// (or a path reached through a symlinked ancestor) is still classified as
/// external and blocked from mutating runtime actions.
fn same_dir_path(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(real_a), Ok(real_b)) => real_a == real_b,
        _ => a == b,
    }
}

/// Whether `dir` is the user's standalone `~/.openprx` state directory rather
/// than the Ramflux-managed runtime directory.
pub fn is_external_state_dir(dir: &Path) -> bool {
    external_openprx_state_dir().is_some_and(|external| same_dir_path(&external, dir))
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from).filter(|path| path.is_absolute())
}

fn managed_state_dir_in(home: &Path) -> PathBuf {
    home.join(".local").join("share").join("ramflux").join("prx")
}

fn external_openprx_state_dir_in(home: &Path) -> PathBuf {
    home.join(".openprx")
}

fn candidate_state_dirs_in(home: &Path) -> Vec<PathBuf> {
    vec![managed_state_dir_in(home), external_openprx_state_dir_in(home)]
}

fn has_runtime_files(dir: &Path) -> bool {
    dir.is_dir() && dir.join("runtime.json").is_file() && dir.join("owner.token").is_file()
}

/// Detects an already-running, fresh, trusted PRX state directory
/// (`~/.local/share/ramflux/prx` first, then `~/.openprx`) using the same
/// ownership, permission, PID, and `host_bootstrap_v1` verification that
/// `rf daemon start --prx-state-dir` enforces.
pub async fn detect_fresh_state_dir() -> Option<PathBuf> {
    let candidates = candidate_state_dirs();
    detect_fresh_state_dir_in(&candidates).await
}

async fn detect_fresh_state_dir_in(candidates: &[PathBuf]) -> Option<PathBuf> {
    for dir in candidates {
        if !has_runtime_files(dir) {
            continue;
        }
        if prx_host::adopt(dir).await.is_ok() {
            return Some(dir.clone());
        }
    }
    None
}

/// Blocking variant of [`detect_fresh_state_dir`] for background launch threads
/// outside a Tokio runtime (such as GPUI's background executor).
///
/// Returns `None` immediately without creating a Tokio runtime when no
/// candidate directory contains both `runtime.json` and `owner.token`.
pub fn detect_fresh_state_dir_blocking() -> Option<PathBuf> {
    let candidates = candidate_state_dirs();
    if !candidates.iter().any(|dir| has_runtime_files(dir)) {
        return None;
    }
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
    runtime.block_on(async move {
        tokio::time::timeout(FRESH_DETECT_TIMEOUT, detect_fresh_state_dir_in(&candidates))
            .await
            .ok()
            .flatten()
    })
}

/// Stops only the Ramflux-managed PRX runtime (`~/.local/share/ramflux/prx`)
/// if present, leaving an external standalone `~/.openprx` daemon untouched.
///
/// # Errors
///
/// [`BusError::Daemon`] when stopping the managed runtime fails.
pub async fn stop_managed() -> Result<Value, BusError> {
    let Some(dir) = managed_state_dir() else {
        return Ok(Value::Null);
    };
    if is_external_state_dir(&dir) {
        return Ok(Value::Null);
    }
    if !dir.join("runtime.json").is_file() {
        return Ok(Value::Null);
    }
    let binary = resolve_prx(default_search_path().as_deref()).map_err(resolve_error)?;
    let request = Request {
        action: Action::Stop,
        provider: None,
        model: None,
        native_tools: false,
        no_native_tools: false,
        target_version: None,
        binary,
        state_dir: Some(dir),
        confirmed: true,
    };
    let status = prx_host::manage(request, no_key_callback()).await.map_err(bus_error)?;
    encode_status(&status)
}

/// Runs one runtime action and answers the host status as JSON (no secret).
///
/// `confirmed_path` is the `prx` file the owner confirmed (an install): the
/// path is resolved again here and refused as `prx_path_changed` when it is
/// not that file (an install with none is refused the same way).
///
/// # Errors
///
/// [`BusError::Daemon`] carrying the host's typed refusal code.
pub async fn run(
    action: AgentRuntimeAction,
    provider: &str,
    model: &str,
    key: Option<SecretInput>,
    confirmed_path: Option<&str>,
) -> Result<Value, BusError> {
    // An install is confirmed for a named file; none named is no confirmation.
    if action == AgentRuntimeAction::Install && confirmed_path.is_none() {
        return Err(path_changed());
    }
    let candidates = candidate_state_dirs();
    if action == AgentRuntimeAction::Status {
        return run_status(&candidates).await;
    }
    // Mutating actions (Install, Restart, Stop, Uninstall) must never touch
    // an external standalone `~/.openprx` runtime; only read-only Status may
    // detect and adopt it.
    let external = external_openprx_state_dir();
    if managed_state_dir().as_deref().is_some_and(is_external_state_dir) {
        return Err(external_runtime_refusal());
    }
    let managed_state_dir = select_managed_mutating_dir_in(&candidates, external.as_deref())?;
    let secret = key.map(SecretInput::into_zeroizing);
    // Resolved once: the host runs this exact file, not whatever `prx` the
    // search path names by the time it spawns.
    let binary = resolve_prx(default_search_path().as_deref()).map_err(resolve_error)?;
    if confirmed_path.is_some_and(|confirmed| Path::new(confirmed) != binary) {
        return Err(path_changed());
    }
    if action == AgentRuntimeAction::Restart {
        return run_restart(binary, managed_state_dir).await;
    }
    let state_dir = match action {
        AgentRuntimeAction::Stop => managed_state_dir,
        AgentRuntimeAction::Install
        | AgentRuntimeAction::Uninstall
        | AgentRuntimeAction::Status
        | AgentRuntimeAction::Restart => None,
    };
    let request = Request {
        action: host_action(action),
        provider: (!provider.is_empty()).then(|| provider.to_owned()),
        model: (!model.is_empty()).then(|| model.to_owned()),
        native_tools: false,
        no_native_tools: false,
        target_version: None,
        binary,
        state_dir,
        // The owner's confirmation was taken by the core for install, stop
        // and uninstall; the desktop's own Restart button is the confirmation
        // for a restart. Status needs none.
        confirmed: true,
    };
    let status = prx_host::manage(request, key_callback(secret, provider.to_owned()))
        .await
        .map_err(bus_error)?;
    encode_status(&status)
}

async fn run_status(candidates: &[PathBuf]) -> Result<Value, BusError> {
    if let Some(status) = inspect_status_in(candidates).await {
        if status.fresh {
            return encode_status(&status);
        }
        // A stopped or stale runtime needs a trusted `prx` binary to restart.
        let _ = resolve_prx(default_search_path().as_deref()).map_err(resolve_error)?;
        return encode_status(&status);
    }
    let binary = resolve_prx(default_search_path().as_deref()).map_err(resolve_error)?;
    let request = Request {
        action: Action::Status,
        provider: None,
        model: None,
        native_tools: false,
        no_native_tools: false,
        target_version: None,
        binary,
        state_dir: None,
        confirmed: false,
    };
    let status = prx_host::manage(request, no_key_callback()).await.map_err(bus_error)?;
    encode_status(&status)
}

async fn run_restart(binary: PathBuf, state_dir: Option<PathBuf>) -> Result<Value, BusError> {
    if state_dir.as_deref().is_some_and(is_external_state_dir) {
        return Err(external_runtime_refusal());
    }
    let needs_bootstrap = state_dir.as_ref().is_some_and(|dir| {
        dir.join("config.toml").is_file()
            && (!dir.join("runtime.json").is_file() || !dir.join("owner.token").is_file())
    });
    if needs_bootstrap {
        let status = bootstrap_existing_config(binary, state_dir).await.map_err(bus_error)?;
        return encode_status(&status);
    }
    let request = Request {
        action: Action::Restart,
        provider: None,
        model: None,
        native_tools: false,
        no_native_tools: false,
        target_version: None,
        binary: binary.clone(),
        state_dir: state_dir.clone(),
        confirmed: true,
    };
    match prx_host::manage(request, no_key_callback()).await {
        Ok(status) => encode_status(&status),
        Err(SdkError::LocalBusRefused { ref code, .. })
            if code == "prx_command"
                && state_dir.as_ref().is_some_and(|dir| dir.join("config.toml").is_file()) =>
        {
            // An existing `prx init` config may not yet have an OS service
            // definition installed; `Action::Install` skips `prx init` when
            // `config.toml` already exists and registers/starts the service.
            let status = bootstrap_existing_config(binary, state_dir).await.map_err(bus_error)?;
            encode_status(&status)
        }
        Err(error) => Err(bus_error(error)),
    }
}

async fn bootstrap_existing_config(
    binary: PathBuf,
    state_dir: Option<PathBuf>,
) -> Result<Status, SdkError> {
    if state_dir.as_deref().is_some_and(is_external_state_dir) {
        return Err(prx_host::refused(
            "external_runtime",
            "standalone ~/.openprx runtime is managed externally",
        ));
    }
    let request = Request {
        action: Action::Install,
        provider: None,
        model: None,
        native_tools: false,
        no_native_tools: false,
        target_version: None,
        binary,
        state_dir,
        confirmed: true,
    };
    prx_host::manage(request, no_key_callback()).await
}

/// Inspects candidate PRX state directories (`managed` first, then standalone
/// `~/.openprx`). Returns the first fresh (`running`) runtime immediately,
/// otherwise the first valid stopped/stale/configured runtime, or `None` when
/// no candidate is configured. Directories failing ancestor ownership or
/// permission checks are skipped (fail closed).
async fn inspect_status_in(candidates: &[PathBuf]) -> Option<Status> {
    let mut fallback: Option<Status> = None;
    for dir in candidates {
        if !dir.is_dir() || prx_host::validate_directory_ancestors(dir).is_err() {
            continue;
        }
        let runtime_file = dir.join("runtime.json");
        if runtime_file.is_file() {
            let request = Request {
                action: Action::Status,
                provider: None,
                model: None,
                native_tools: false,
                no_native_tools: false,
                target_version: None,
                binary: PathBuf::from("prx"),
                state_dir: Some(dir.clone()),
                confirmed: false,
            };
            if let Ok(status) = prx_host::manage(request, no_key_callback()).await {
                if status.fresh {
                    return Some(status);
                }
                if status.state != "absent" && fallback.is_none() {
                    fallback = Some(status);
                }
            }
            continue;
        }
        if dir.join("config.toml").is_file() && fallback.is_none() {
            fallback = Some(Status {
                state: "stopped".to_owned(),
                prx_version: String::new(),
                capabilities: Vec::new(),
                api_base: String::new(),
                pid: 0,
                owner_id: String::new(),
                started_at: String::new(),
                fresh: false,
                runtime_path: runtime_file.display().to_string(),
            });
        }
    }
    fallback
}

/// Picks the managed candidate directory for mutating actions (`Stop`,
/// `Restart`, `Install`, `Uninstall`).
///
/// - If a non-external managed directory passes ancestor checks and holds
///   `runtime.json` or `config.toml`, returns `Ok(Some(managed_dir))`.
/// - Otherwise, if an external standalone `~/.openprx` directory holds
///   `runtime.json` or `config.toml`, refuses with `external_runtime` so
///   mutating actions never stop, restart, or install onto `~/.openprx`.
/// - Otherwise returns `Ok(None)` (no runtime configured anywhere yet).
fn select_managed_mutating_dir_in(
    candidates: &[PathBuf],
    external: Option<&Path>,
) -> Result<Option<PathBuf>, BusError> {
    let mut external_present = false;
    for dir in candidates {
        if !dir.is_dir() || prx_host::validate_directory_ancestors(dir).is_err() {
            continue;
        }
        if !dir.join("runtime.json").is_file() && !dir.join("config.toml").is_file() {
            continue;
        }
        if external.is_some_and(|ext| same_dir_path(ext, dir)) {
            external_present = true;
            continue;
        }
        return Ok(Some(dir.clone()));
    }
    if external_present {
        return Err(external_runtime_refusal());
    }
    Ok(None)
}

fn external_runtime_refusal() -> BusError {
    BusError::Daemon {
        retry_after_ms: None,
        code: "external_runtime".to_owned(),
        message: "external ~/.openprx runtime is managed outside Ramflux".to_owned(),
        reason_code: Some("external_runtime".to_owned()),
        details: None,
        cause: None,
        code_attempts: None,
    }
}

fn encode_status(status: &Status) -> Result<Value, BusError> {
    serde_json::to_value(status).map_err(|_| BusError::Daemon {
        retry_after_ms: None,
        code: "prx_status".to_owned(),
        message: "the PRX status could not be read".to_owned(),
        reason_code: None,
        details: None,
        cause: None,
        code_attempts: None,
    })
}

fn no_key_callback() -> impl FnMut(&str) -> Result<Zeroizing<String>, SdkError> {
    |_| Err(prx_host::refused("credential_unavailable", "the provider key is not held"))
}

/// Why `prx` could not be resolved to a file this computer trusts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveError {
    /// No executable `prx` on the search path.
    Missing,
    /// A `prx` exists only where it is not trusted (see [`resolve_prx`]).
    Unsafe,
}

/// Resolves `prx` on `search_path` to an absolute, canonical file path.
///
/// Relative and empty search path entries are refused (they name the
/// current folder). A candidate is accepted only when the search path entry
/// it was found through, every folder above the canonical file, and the
/// file itself are owned by root or by the current user (the process user)
/// and are not writable by group or others, and the canonical file is still
/// named `prx` once symbolic links are followed; an unsafe candidate is
/// skipped, and the search goes on. Without a match the answer is
/// [`ResolveError::Unsafe`] when something was skipped, else
/// [`ResolveError::Missing`].
///
/// # Errors
///
/// [`ResolveError`] as above.
pub fn resolve_prx(search_path: Option<&std::ffi::OsStr>) -> Result<PathBuf, ResolveError> {
    let Some(search_path) = search_path.filter(|path| !path.is_empty()) else {
        return Err(ResolveError::Missing);
    };
    let mut skipped = false;
    let trusted = trusted_owners();
    for dir in std::env::split_paths(search_path) {
        if !dir.is_absolute() {
            skipped = true;
            continue;
        }
        let candidate = dir.join("prx");
        let Ok(real) = std::fs::canonicalize(&candidate) else { continue };
        if !real.is_file() {
            continue;
        }
        if real.file_name().is_some_and(|name| name == "prx")
            && trusted_dir(&dir, &trusted)
            && trusted_file(&real, &trusted)
        {
            return Ok(real);
        }
        skipped = true;
    }
    Err(if skipped { ResolveError::Unsafe } else { ResolveError::Missing })
}

/// The `prx` the runtime panel would run, for the confirmation to show.
pub fn resolved_prx() -> Result<PathBuf, ResolveError> {
    resolve_prx(default_search_path().as_deref())
}

/// The process `PATH` augmented with standard user/package-manager bin folders
/// that macOS Finder / LaunchServices omits when launching an `.app` bundle.
fn default_search_path() -> Option<std::ffi::OsString> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|raw| std::env::split_paths(&raw).collect())
        .unwrap_or_default();
    #[cfg(unix)]
    {
        let mut extras: Vec<PathBuf> = Vec::new();
        #[cfg(target_os = "macos")]
        {
            extras.push(PathBuf::from("/opt/homebrew/bin"));
            extras.push(PathBuf::from("/usr/local/bin"));
        }
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
            && home.is_absolute()
        {
            extras.push(home.join(".cargo").join("bin"));
            extras.push(home.join(".local").join("bin"));
        }
        for dir in extras {
            if !dirs.iter().any(|existing| existing == &dir) {
                dirs.push(dir);
            }
        }
    }
    if dirs.is_empty() { None } else { std::env::join_paths(dirs).ok() }
}

/// The owners trusted for the file and the folders above it: root and the
/// user this process runs as (never the owner of some folder the
/// environment names).
#[cfg(unix)]
fn trusted_owners() -> Vec<u32> {
    vec![0, rustix::process::getuid().as_raw()]
}

#[cfg(not(unix))]
fn trusted_owners() -> Vec<u32> {
    Vec::new()
}

/// Whether the file and every folder above it are trusted (owned by an
/// accepted owner, not writable by group or others).
#[cfg(unix)]
fn trusted_file(file: &Path, owners: &[u32]) -> bool {
    file.ancestors().skip(1).all(|dir| trusted_dir(dir, owners))
        && trusted_entry(file, owners, true)
}

/// Whether a folder (a search path entry, or one above the file) is trusted:
/// the entry as named and what it points at are both owned by an accepted
/// owner and not writable by group or others.
#[cfg(unix)]
fn trusted_dir(dir: &Path, owners: &[u32]) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    // A symbolic link in the path is owned by whoever made it: its owner
    // counts too.
    std::fs::symlink_metadata(dir).is_ok_and(|meta| owners.contains(&meta.uid()))
        && trusted_entry(dir, owners, false)
}

/// Groups whose write bit on a trusted-owner directory is still trusted:
/// `root`/`wheel` (gid 0), and on macOS the `admin` group (gid 80) that
/// Homebrew uses for `/opt/homebrew/bin` (`0775`, `<user>:admin`).
#[cfg(unix)]
fn trusted_group(gid: u32) -> bool {
    #[cfg(target_os = "macos")]
    {
        gid == 0 || gid == 80
    }
    #[cfg(not(target_os = "macos"))]
    {
        gid == 0
    }
}

/// Owner and mode of what `path` points at.
#[cfg(unix)]
fn trusted_entry(path: &Path, owners: &[u32], executable: bool) -> bool {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    std::fs::metadata(path).is_ok_and(|meta| {
        let mode = meta.permissions().mode();
        let owner_ok = owners.contains(&meta.uid());
        let world_ok = mode & 0o002 == 0;
        let group_ok = mode & 0o020 == 0 || (!executable && trusted_group(meta.gid()));
        let exec_ok = !executable || mode & 0o111 != 0;
        owner_ok && world_ok && group_ok && exec_ok
    })
}

#[cfg(not(unix))]
fn trusted_file(_file: &Path, _owners: &[u32]) -> bool {
    true
}

#[cfg(not(unix))]
fn trusted_dir(_dir: &Path, _owners: &[u32]) -> bool {
    true
}

/// The `prx` that would run is not the file the owner confirmed.
fn path_changed() -> BusError {
    BusError::Daemon {
        retry_after_ms: None,
        code: "prx_path_changed".to_owned(),
        message: "the runtime program changed since it was confirmed".to_owned(),
        reason_code: Some("prx_path_changed".to_owned()),
        details: None,
        cause: None,
        code_attempts: None,
    }
}

fn resolve_error(error: ResolveError) -> BusError {
    let (code, message) = match error {
        ResolveError::Missing => ("prx_missing", "PRX is not installed on this computer"),
        ResolveError::Unsafe => ("prx_path_unsafe", "PRX was found only in an untrusted place"),
    };
    BusError::Daemon {
        retry_after_ms: None,
        code: code.to_owned(),
        message: message.to_owned(),
        reason_code: Some(code.to_owned()),
        details: None,
        cause: None,
        code_attempts: None,
    }
}

/// The state directory of the runtime a status names (its `runtime.json`
/// lives there). The owned daemon restarts with it as `--prx-state-dir`
/// after an install or a restart, so it adopts the runtime.
pub fn state_dir_of(status: &Value) -> Option<PathBuf> {
    let runtime = status["runtime_path"].as_str().filter(|path| !path.is_empty())?;
    Path::new(runtime).parent().map(Path::to_path_buf)
}

fn host_action(action: AgentRuntimeAction) -> Action {
    match action {
        AgentRuntimeAction::Install => Action::Install,
        AgentRuntimeAction::Restart => Action::Restart,
        AgentRuntimeAction::Stop => Action::Stop,
        AgentRuntimeAction::Uninstall => Action::Uninstall,
        AgentRuntimeAction::Status => Action::Status,
    }
}

/// The key callback: the key of `provider`, and nothing for any other name.
fn key_callback(
    secret: Option<Zeroizing<String>>,
    provider: String,
) -> impl FnMut(&str) -> Result<Zeroizing<String>, SdkError> {
    move |name: &str| match secret.as_ref() {
        Some(key) if name == provider => Ok(Zeroizing::new(key.as_str().to_owned())),
        _ => Err(prx_host::refused("credential_unavailable", "the provider key is not held")),
    }
}

/// Maps the host's refusal to the bus error shape the translator reads. The
/// message is the host's own short text; the code is the typed token.
fn bus_error(error: SdkError) -> BusError {
    let (code, message) = match error {
        SdkError::LocalBusRefused { code, message, .. } => (code, message),
        _ => ("prx_failed".to_owned(), "the PRX host failed".to_owned()),
    };
    BusError::Daemon {
        retry_after_ms: None,
        code: code.clone(),
        message,
        reason_code: Some(code),
        details: None,
        cause: None,
        code_attempts: None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_key_is_answered_for_its_provider_only() {
        let mut callback = key_callback(Some(Zeroizing::new("k-test".to_owned())), "p".into());
        assert_eq!(callback("p").expect("the provider's key").as_str(), "k-test");
        let refused = callback("other").expect_err("another provider gets nothing");
        assert!(matches!(
            refused,
            SdkError::LocalBusRefused { ref code, .. } if code == "credential_unavailable"
        ));
        let mut none = key_callback(None, "p".into());
        assert!(none("p").is_err(), "no key held means no key");
    }

    #[cfg(unix)]
    mod resolve {
        use std::os::unix::fs::PermissionsExt as _;

        use super::*;

        fn prx_in(dir: &Path, mode: u32) {
            std::fs::create_dir_all(dir).expect("dir");
            let file = dir.join("prx");
            std::fs::write(&file, "#!/bin/sh\n").expect("file");
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).expect("mode");
        }

        fn dir_mode(dir: &Path, mode: u32) {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).expect("mode");
        }

        /// A private folder for one test, under a base whose folders are all
        /// trusted by the rule under test, so only what the test sets decides.
        /// The shared temporary folder is that base where it is per user (macOS);
        /// where it is open to everyone (`/tmp` on Linux, mode 1777) the rule
        /// rightly refuses everything below it, and the folder of the test
        /// program is used instead.
        fn scratch(tag: &str) -> PathBuf {
            let trusted = trusted_owners();
            let mut bases = vec![std::env::temp_dir()];
            if let Some(deps) =
                std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf))
            {
                bases.push(deps);
            }
            let base = bases
                .iter()
                .filter_map(|base| std::fs::canonicalize(base).ok())
                .find(|base| base.ancestors().all(|dir| trusted_dir(dir, &trusted)))
                .unwrap_or_else(|| {
                    panic!("no fixture base with trusted folders among {bases:?}; point TMPDIR at a private folder")
                });
            let dir = base.join(format!("rfd-prx-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("scratch");
            // Whatever the umask, the scratch folder itself is private.
            dir_mode(&dir, 0o700);
            dir
        }

        #[test]
        fn a_prx_in_a_private_absolute_folder_resolves_to_its_real_path() {
            let root = scratch("ok");
            let bin = root.join("bin");
            prx_in(&bin, 0o755);
            dir_mode(&bin, 0o755);
            let path = std::env::join_paths([&bin]).expect("path");
            let found = resolve_prx(Some(&path)).expect("resolves");
            assert!(found.is_absolute());
            assert_eq!(found, std::fs::canonicalize(bin.join("prx")).expect("real"));
            let _ = std::fs::remove_dir_all(root);
        }

        #[test]
        fn relative_empty_and_missing_entries_never_resolve() {
            let root = scratch("rel");
            let bin = root.join("bin");
            prx_in(&bin, 0o755);
            let relative = std::env::join_paths(["", ".", "bin"]).expect("path");
            // Relative entries are refused whatever the current folder holds.
            assert_eq!(resolve_prx(Some(&relative)), Err(ResolveError::Unsafe));
            assert_eq!(resolve_prx(None), Err(ResolveError::Missing));
            let _ = std::fs::remove_dir_all(root);
        }

        #[test]
        fn a_folder_or_file_others_can_write_is_skipped() {
            let root = scratch("open");
            let loose = root.join("loose");
            prx_in(&loose, 0o755);
            dir_mode(&loose, 0o777);
            let path = std::env::join_paths([&loose]).expect("path");
            assert_eq!(resolve_prx(Some(&path)), Err(ResolveError::Unsafe));
            let tight = root.join("tight");
            prx_in(&tight, 0o777);
            dir_mode(&tight, 0o755);
            let path = std::env::join_paths([&tight]).expect("path");
            assert_eq!(resolve_prx(Some(&path)), Err(ResolveError::Unsafe));
            // The search goes on past an unsafe candidate to a safe one.
            let good = root.join("good");
            prx_in(&good, 0o755);
            dir_mode(&good, 0o755);
            let path = std::env::join_paths([&loose, &good]).expect("path");
            assert_eq!(
                resolve_prx(Some(&path)),
                Ok(std::fs::canonicalize(good.join("prx")).expect("real"))
            );
            dir_mode(&loose, 0o755);
            let _ = std::fs::remove_dir_all(root);
        }

        #[test]
        fn a_file_that_is_not_executable_is_not_a_prx() {
            let root = scratch("noexec");
            let bin = root.join("bin");
            prx_in(&bin, 0o644);
            dir_mode(&bin, 0o755);
            let path = std::env::join_paths([&bin]).expect("path");
            assert_eq!(resolve_prx(Some(&path)), Err(ResolveError::Unsafe));
            let _ = std::fs::remove_dir_all(root);
        }

        #[test]
        fn trusted_group_accepts_wheel_and_macos_admin_only() {
            assert!(trusted_group(0));
            #[cfg(target_os = "macos")]
            assert!(trusted_group(80));
            assert!(!trusted_group(20)); // staff
            assert!(!trusted_group(65534)); // nobody
        }

        fn write_private(path: &Path, content: &str) {
            std::fs::write(path, content).expect("write");
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("mode");
        }

        async fn spawn_capabilities_server(
            expected_token: String,
        ) -> (String, tokio::task::JoinHandle<()>) {
            use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let addr = listener.local_addr().expect("addr");
            let handle = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else { break };
                    let expected = expected_token.clone();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let auth_header = format!("authorization: bearer {expected}");
                        let authorized =
                            req.lines().any(|line| line.trim().eq_ignore_ascii_case(&auth_header));
                        let response = if authorized {
                            let body = r#"{"prx_version":"0.9.27","commit":"unknown","api":1,"capabilities":["host_bootstrap_v1"],"available":[]}"#;
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            )
                        } else {
                            let body = r#"{"error":{"code":"auth_failed"}}"#;
                            format!(
                                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            )
                        };
                        let _ = stream.write_all(response.as_bytes()).await;
                    });
                }
            });
            (format!("http://127.0.0.1:{}", addr.port()), handle)
        }

        #[tokio::test]
        async fn detects_fresh_openprx_and_rejects_bad_token_untrusted_dir_and_config_only() {
            let root = scratch("detect");
            let candidates = candidate_state_dirs_in(&root);
            let managed = candidates[0].clone();
            let openprx = candidates[1].clone();
            assert_eq!(managed, root.join(".local/share/ramflux/prx"));
            assert_eq!(openprx, root.join(".openprx"));

            // Negative control: empty home detects nothing.
            assert_eq!(detect_fresh_state_dir_in(&candidates).await, None);
            assert!(inspect_status_in(&candidates).await.is_none());
            assert_eq!(
                select_managed_mutating_dir_in(&candidates, Some(&openprx)).expect("empty"),
                None
            );

            // Positive control: fresh standalone ~/.openprx with valid bearer token.
            let token = "test-owner-token-valid";
            let (api_base, server) = spawn_capabilities_server(token.to_owned()).await;
            std::fs::create_dir_all(&openprx).expect("openprx dir");
            dir_mode(&openprx, 0o700);
            let started_at = chrono::Utc::now().to_rfc3339();
            let runtime_json = json!({
                "prx_version": "0.9.27",
                "api_base": api_base,
                "pid": std::process::id(),
                "owner_id": "api:install:test",
                "started_at": started_at,
                "capabilities_url": format!("{api_base}/api/capabilities"),
            })
            .to_string();
            write_private(&openprx.join("runtime.json"), &runtime_json);
            write_private(&openprx.join("owner.token"), token);

            assert_eq!(detect_fresh_state_dir_in(&candidates).await, Some(openprx.clone()));
            let status = inspect_status_in(&candidates).await.expect("running status");
            assert_eq!(status.state, "running");
            assert!(status.fresh);
            assert_eq!(status.prx_version, "0.9.27");
            let encoded = encode_status(&status).expect("json");
            assert_eq!(state_dir_of(&encoded), Some(openprx.clone()));
            // Mutating selection refuses standalone ~/.openprx (read-only adoption only).
            let err = select_managed_mutating_dir_in(&candidates, Some(&openprx))
                .expect_err("external ~/.openprx must be refused for mutating actions");
            assert!(matches!(
                err,
                BusError::Daemon { ref code, reason_code: Some(ref reason), .. }
                    if code == "external_runtime" && reason == "external_runtime"
            ));

            // Fresh external runtime beats a stopped config-only managed dir for Status,
            // while mutating selection only ever targets the managed directory.
            std::fs::create_dir_all(&managed).expect("managed dir");
            dir_mode(&managed, 0o700);
            write_private(&managed.join("config.toml"), "default_provider = \"openai\"\n");
            let preferred = inspect_status_in(&candidates).await.expect("fresh beats stopped");
            assert_eq!(preferred.state, "running");
            assert!(preferred.fresh);
            assert_eq!(
                state_dir_of(&encode_status(&preferred).expect("json")),
                Some(openprx.clone())
            );
            assert_eq!(
                select_managed_mutating_dir_in(&candidates, Some(&openprx)).expect("managed dir"),
                Some(managed.clone()),
                "mutating actions must target only the managed dir, never ~/.openprx"
            );
            let _ = std::fs::remove_dir_all(&managed);

            // Negative control: wrong owner token must fail freshness check.
            write_private(&openprx.join("owner.token"), "wrong-token");
            assert_eq!(detect_fresh_state_dir_in(&candidates).await, None);
            let stale = inspect_status_in(&candidates).await.expect("stale status");
            assert!(!stale.fresh);
            assert_ne!(stale.state, "running");

            // Negative control: group/world-writable state dir is rejected outright.
            write_private(&openprx.join("owner.token"), token);
            dir_mode(&openprx, 0o777);
            assert_eq!(detect_fresh_state_dir_in(&candidates).await, None);
            assert!(inspect_status_in(&candidates).await.is_none());
            assert_eq!(
                select_managed_mutating_dir_in(&candidates, Some(&openprx)).expect("untrusted"),
                None
            );
            dir_mode(&openprx, 0o700);

            // Config-only external dir reports stopped (not absent), never fresh for daemon
            // adoption, and is strictly refused for mutating actions (never bootstrapped via Install).
            let _ = std::fs::remove_file(openprx.join("runtime.json"));
            let _ = std::fs::remove_file(openprx.join("owner.token"));
            write_private(&openprx.join("config.toml"), "default_provider = \"openai\"\n");
            assert_eq!(detect_fresh_state_dir_in(&candidates).await, None);
            let stopped = inspect_status_in(&candidates).await.expect("stopped from config");
            assert_eq!(stopped.state, "stopped");
            assert!(!stopped.fresh);
            assert_eq!(
                state_dir_of(&encode_status(&stopped).expect("json")),
                Some(openprx.clone())
            );
            assert!(matches!(
                select_managed_mutating_dir_in(&candidates, Some(&openprx)),
                Err(BusError::Daemon { ref code, .. }) if code == "external_runtime"
            ));

            server.abort();
            let _ = std::fs::remove_dir_all(root);
        }

        #[test]
        fn symlink_to_external_openprx_is_recognized_as_external_and_refused_for_mutations() {
            let root = scratch("symlink-external");
            let managed = managed_state_dir_in(&root);
            let openprx = external_openprx_state_dir_in(&root);

            std::fs::create_dir_all(&openprx).expect("openprx dir");
            dir_mode(&openprx, 0o700);
            write_private(&openprx.join("config.toml"), "default_provider = \"openai\"\n");

            // Point the Ramflux-managed path at standalone ~/.openprx via symlink.
            let managed_parent = managed.parent().expect("managed parent");
            std::fs::create_dir_all(managed_parent).expect("managed parent dir");
            dir_mode(managed_parent, 0o700);
            std::os::unix::fs::symlink(&openprx, &managed).expect("symlink managed -> openprx");

            // Negative control: symlinked path resolves to external ~/.openprx and
            // must be blocked from mutating Stop/Restart/Install/Uninstall.
            assert!(
                same_dir_path(&openprx, &managed),
                "symlink pointing to ~/.openprx must match external path canonically"
            );
            let candidates = candidate_state_dirs_in(&root);
            let err = select_managed_mutating_dir_in(&candidates, Some(&openprx))
                .expect_err("symlinked managed dir targeting ~/.openprx must be refused");
            assert!(matches!(
                err,
                BusError::Daemon { ref code, reason_code: Some(ref reason), .. }
                    if code == "external_runtime" && reason == "external_runtime"
            ));

            // Positive control: replacing the symlink with an independent managed
            // directory allows mutating selection to target only the managed dir.
            std::fs::remove_file(&managed).expect("remove symlink");
            std::fs::create_dir_all(&managed).expect("real managed dir");
            dir_mode(&managed, 0o700);
            write_private(&managed.join("config.toml"), "default_provider = \"openai\"\n");
            assert!(!same_dir_path(&openprx, &managed));
            assert_eq!(
                select_managed_mutating_dir_in(&candidates, Some(&openprx)).expect("managed dir"),
                Some(managed)
            );

            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn candidate_dirs_and_external_classification_match_standard_paths() {
        let home = PathBuf::from("/example/home");
        let managed = managed_state_dir_in(&home);
        let external = external_openprx_state_dir_in(&home);
        assert_eq!(candidate_state_dirs_in(&home), vec![managed.clone(), external.clone()]);
        assert_eq!(managed, PathBuf::from("/example/home/.local/share/ramflux/prx"));
        assert_eq!(external, PathBuf::from("/example/home/.openprx"));
        assert_ne!(external, PathBuf::from("/mock/prx"));
    }

    #[test]
    fn the_state_dir_is_the_folder_of_the_runtime_file() {
        let status = json!({"runtime_path": "/state/prx/runtime.json"});
        assert_eq!(state_dir_of(&status), Some(PathBuf::from("/state/prx")));
        assert_eq!(state_dir_of(&json!({"runtime_path": ""})), None);
        assert_eq!(state_dir_of(&json!({})), None);
    }

    #[test]
    fn a_host_refusal_keeps_its_typed_code() {
        let error = bus_error(prx_host::refused("prx_missing", "runtime.json"));
        assert!(matches!(
            error,
            BusError::Daemon { ref code, reason_code: Some(ref reason), .. }
                if code == "prx_missing" && reason == "prx_missing"
        ));
    }
}
