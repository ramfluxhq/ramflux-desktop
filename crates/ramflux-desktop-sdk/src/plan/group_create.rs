// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! Creating a group and renaming a group conversation.
//!
//! An MLS group is created by name alone (`group.create {name, tier,
//! approval}`) and its members join by invitation link; its name changes
//! through `group.settings.set`. The device-addressed member add and the
//! group name call this desktop used are gone from the daemon, and the MLS
//! creation and invitation interface is not offered yet (batch
//! GROUP-MLS-UI): both intents are declared unsupported
//! ([`crate::capabilities::GROUP_MLS_METHODS`]) and refused here as well,
//! without reaching the daemon.

use super::{Plan, refuse};
use crate::capabilities::reason::GROUP_MLS;

/// Plans `group.create`: refused until the MLS creation interface.
pub(super) fn create() -> Plan {
    refuse(GROUP_MLS)
}

/// Plans `conversation.rename` of a group conversation: refused until the
/// MLS group settings interface.
pub(super) fn rename() -> Plan {
    refuse(GROUP_MLS)
}
