// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! The group step (rewritten onto MLS groups in GROUP-MLS-UI G5).

use super::Demo;
use crate::rehearsal::daemon::DemoDaemon;
use crate::rehearsal::host::Host;
use crate::rehearsal::steps::Notes;

/// The group step.
pub fn group<H: Host, D: DemoDaemon>(
    _demo: &mut Demo<'_, H, D>,
    notes: &mut Notes,
) -> Result<(), String> {
    notes.add("MLS group rehearsal flow pending G5");
    Ok(())
}
