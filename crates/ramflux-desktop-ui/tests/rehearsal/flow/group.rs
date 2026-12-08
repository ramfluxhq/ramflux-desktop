// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The group step (deferred to the dedicated MLS group suite).

use super::Demo;
use crate::rehearsal::daemon::DemoDaemon;
use crate::rehearsal::host::Host;
use crate::rehearsal::steps::Notes;

/// The group step.
pub fn group<H: Host, D: DemoDaemon>(
    _demo: &mut Demo<'_, H, D>,
    notes: &mut Notes,
) -> Result<(), String> {
    notes.add("not run: MLS group rehearsal runs in the dedicated MLS suite");
    Ok(())
}
