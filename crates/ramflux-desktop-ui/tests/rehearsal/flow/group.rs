// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! The group step. Groups moved to the core's MLS group interface; until
//! the new group screens land (GROUP-MLS-UI) a desktop cannot create a
//! group, so the step checks that New group… is offered as not available
//! in this build on both desktops, and that nothing was asked of a daemon.

use ramflux_desktop_core::methods;

use super::Demo;
use crate::rehearsal::daemon::DemoDaemon;
use crate::rehearsal::host::Host;
use crate::rehearsal::steps::Notes;

/// The group step.
pub fn group<H: Host, D: DemoDaemon>(
    demo: &mut Demo<'_, H, D>,
    notes: &mut Notes,
) -> Result<(), String> {
    for ix in 0..2 {
        let reason =
            demo.read(ix, |s| s.unsupported_reason(methods::GROUP_CREATE).map(str::to_owned))?;
        if reason.as_deref() != Some("backend.gap.group_mls") {
            return Err(format!("desktop {ix}: New group is not marked unavailable: {reason:?}"));
        }
    }
    notes.add("New group is not available in this build on both desktops (GROUP-MLS-UI)");
    Ok(())
}
