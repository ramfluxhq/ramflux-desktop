// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! Group governance: membership, roles, invitations and leaving.
//!
//! Every group is an MLS group on the pinned daemon. Members are named by
//! their group anchor (`group.members`), invitations are links
//! (`group.invite.*`, `group.join`), and the old device-addressed member
//! calls and the invitation answers are gone from the daemon. This desktop
//! does not offer the MLS member, role and invitation interface yet (batch
//! GROUP-MLS-UI), so those intents are declared unsupported
//! ([`crate::capabilities::GROUP_MLS_METHODS`]) and refused here as well,
//! without reaching the daemon.
//!
//! Leaving stays: `group.leave` `{group_id}`. The daemon answers
//! `{state: "left"}`; an owner is refused (`owner_protected`) until
//! ownership is transferred, and a leave the group's commit pacing holds
//! back is refused `rate_limited`, which the desktop shows as a leave in
//! progress, not as a failure.

use ramflux_desktop_core::ContextId;
use serde_json::Value;

use super::fetch::{Fetch, Paged};
use super::{Known, Plan, refuse, text};
use crate::bus::BusRequest;
use crate::capabilities::reason::GROUP_MLS;
use crate::translate::reason::key;

/// Plans a governance effect: refused, the MLS member interface is not
/// offered yet.
pub(super) fn governance() -> Plan {
    refuse(GROUP_MLS)
}

/// Plans leaving a group: `group.leave` `{group_id}`.
pub(super) fn leave(acct: Option<&str>, body: &Value, known: &impl Known) -> Plan {
    let context = ContextId::new(text(body, "context_id"));
    let Some(group) = known.directory().and_then(|d| d.group_of(&context)).map(str::to_owned)
    else {
        return refuse(key::NO_GROUP_LINK);
    };
    Plan::Call {
        request: BusRequest::new(
            acct,
            "group",
            "group.leave",
            serde_json::json!({ "group_id": group }),
        ),
        refresh: vec![Fetch::first(Paged::Groups)],
    }
}

/// Plans an answer to a group invitation: refused, MLS groups are joined by
/// link (`group.join`), which this desktop does not offer yet.
pub(super) fn invitation() -> Plan {
    refuse(GROUP_MLS)
}
