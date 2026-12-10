// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The username centre this computer uses: the host-provisioned directory
//! authority that signs username answers.
//!
//! The pin ships with the app as a bundled configuration file beside the
//! desktop executable (`username-center.json`, the same four fields the
//! `RAMFLUX_USERNAME_CENTER_*` variables carry). Those variables override
//! it when all of them are set, which is how a development build points at
//! another centre. Without either, usernames are not set up here, and the
//! app says so; messaging is unaffected.
//!
//! The pin is only ever read from these two sources. Nothing a directory
//! answers can establish or replace it.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use ramflux_protocol::username_directory::NativeDirectoryPin;
use ramflux_sdk::username_directory::{configured_center, validate_center};

/// The bundled configuration file's name, beside the desktop executable.
pub const BUNDLED_FILE: &str = "username-center.json";

/// The largest bundled file read; a pin is a few hundred bytes.
const MAX_FILE_LEN: u64 = 4096;

/// The built-in public beta username centre pin (`vd2`), used when neither
/// the `RAMFLUX_USERNAME_CENTER_*` environment variables nor a beside-binary
/// `username-center.json` overrides it.
const BUILTIN_PIN_JSON: &str = include_str!("../data/username-center.json");

/// The centre this computer uses now: the environment override when it is
/// complete and valid, else the bundled file beside the executable when
/// present and valid, else the built-in public beta default.
pub fn current() -> Option<NativeDirectoryPin> {
    if let Ok(pin) = configured_center() {
        return Some(pin);
    }
    bundled().and_then(|path| load(&path)).or_else(builtin)
}

/// Parses and validates the built-in default pin.
pub fn builtin() -> Option<NativeDirectoryPin> {
    let pin: NativeDirectoryPin = serde_json::from_str(BUILTIN_PIN_JSON).ok()?;
    validate_center(&pin).ok()?;
    Some(pin)
}

/// The bundled configuration file, if the app ships one (beside the
/// executable, or in `../Resources/` inside a macOS `.app` bundle).
pub fn bundled() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let beside = dir.join(BUNDLED_FILE);
    if beside.is_file() {
        return Some(beside);
    }
    let resources = dir.parent()?.join("Resources").join(BUNDLED_FILE);
    resources.is_file().then_some(resources)
}

/// Reads and validates a pin file (a small JSON object with `url`, `id`,
/// `public_key` and `generation`). A file that is missing, too large,
/// malformed or refused by the SDK's own pin checks yields `None`.
pub fn load(path: &Path) -> Option<NativeDirectoryPin> {
    let file = std::fs::File::open(path).ok()?;
    let mut text = String::new();
    file.take(MAX_FILE_LEN + 1).read_to_string(&mut text).ok()?;
    if text.len() as u64 > MAX_FILE_LEN {
        return None;
    }
    let pin: NativeDirectoryPin = serde_json::from_str(&text).ok()?;
    validate_center(&pin).ok()?;
    Some(pin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_pin_is_valid_vd2_default() {
        let pin = builtin().expect("built-in vd2 username-center pin must be valid");
        assert_eq!(pin.url, "https://central-rf.sylvode.org:59484");
        assert_eq!(pin.id, "central-rf.sylvode.org");
        assert_eq!(pin.public_key, "pYz74XngVfs3Tnq1NWz1czykQrY_W5xikG10vPawcBw");
        assert_eq!(pin.generation, 1);
    }
}
