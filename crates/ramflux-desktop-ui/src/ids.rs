// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Element ids derived from Ramflux ids, never from list positions.

use std::fmt::Display;

use gpui_kit::ElementId;

/// `"{prefix}-{id}"` as an element id, e.g. `moment-m-approve`.
pub fn domain_id(prefix: &str, id: &impl Display) -> ElementId {
    ElementId::from(format!("{prefix}-{id}"))
}

/// The short id line where two parties can share a name (a contact row, a
/// contact request), in the account picker's format: the first eight
/// characters after the type prefix (the part after the first `-`), in two
/// groups of four. The full id stays inside the profile's technical details.
pub fn short_id(id: &str) -> String {
    let tail = id.split_once('-').map_or(id, |(_, rest)| rest);
    let head: Vec<char> = tail.chars().filter(|c| !c.is_whitespace()).take(8).collect();
    let (first, second) = head.split_at(head.len().min(4));
    let first: String = first.iter().collect();
    let second: String = second.iter().collect();
    if second.is_empty() { first } else { format!("{first} {second}") }
}
