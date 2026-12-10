// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! What the Linux sender knows about the freedesktop notification server,
//! kept pure so it is tested on every platform.
//!
//! Any process on the session bus can broadcast a signal that looks like
//! the server's `NotificationClosed` or `ActionInvoked`, and server ids are
//! small and sequential. A forged close would make the app forget a card it
//! must take back when the account locks; a forged click would raise the
//! window and open a conversation. So a signal counts only when it comes
//! from the connection that owns the server's well-known name right now and
//! from the server's object path ([`accepts`]). The owner is learnt from the
//! bus (`GetNameOwner`, then `NameOwnerChanged`) or from the sender of the
//! server's own reply to `Notify`; when it changes, the old server's ids
//! mean nothing to the new one, so every card it showed counts as gone
//! ([`Server::owner_changed`]).

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::collections::HashMap;

use super::Tag;

/// The server's object path.
pub const OBJECT_PATH: &str = "/org/freedesktop/Notifications";

/// Whether a signal from `sender` at `path` comes from the server, whose
/// name `owner` owns now. Nothing is accepted while the owner is unknown.
pub fn accepts(owner: Option<&str>, sender: Option<&str>, path: Option<&str>) -> bool {
    matches!((owner, sender), (Some(owner), Some(sender)) if !owner.is_empty() && owner == sender)
        && path == Some(OBJECT_PATH)
}

/// The server's current owner and the ids it gave to live notifications,
/// both ways.
#[derive(Debug, Default)]
pub struct Server {
    owner: Option<String>,
    by_tag: HashMap<Tag, u32>,
    by_id: HashMap<u32, Tag>,
}

impl Server {
    /// The unique bus name that owns the server's name, when known.
    pub fn owner(&self) -> Option<&str> {
        self.owner.as_deref()
    }

    /// Whether a signal from `sender` at `path` is the server's.
    pub fn accepts(&self, sender: Option<&str>, path: Option<&str>) -> bool {
        accepts(self.owner(), sender, path)
    }

    /// The server's name has a new owner (`None` or empty: nobody). When it
    /// differs from the one known, every live notification is forgotten and
    /// returned: it is gone (the old server ended) or its id means nothing
    /// to the new server.
    pub fn owner_changed(&mut self, owner: Option<&str>) -> Vec<Tag> {
        let owner = owner.filter(|owner| !owner.is_empty());
        if self.owner.as_deref() == owner {
            return Vec::new();
        }
        let had_owner = self.owner.is_some();
        self.owner = owner.map(str::to_owned);
        if !had_owner && self.by_tag.is_empty() {
            return Vec::new();
        }
        self.by_id.clear();
        let mut gone: Vec<Tag> = self.by_tag.drain().map(|(tag, _)| tag).collect();
        gone.sort_unstable();
        gone
    }

    /// The owner learnt from the server's own reply, when none is known
    /// yet. A reply comes from whoever owns the name, so it can be trusted.
    pub fn replied_from(&mut self, sender: Option<&str>) {
        if self.owner.is_none()
            && let Some(sender) = sender.filter(|sender| !sender.is_empty())
        {
            self.owner = Some(sender.to_owned());
        }
    }

    /// The server id of `tag`, if it is live.
    pub fn id_of(&self, tag: Tag) -> Option<u32> {
        self.by_tag.get(&tag).copied()
    }

    /// `tag` is live as `id` (a replaced id is forgotten).
    pub fn insert(&mut self, tag: Tag, id: u32) {
        if let Some(old) = self.by_tag.insert(tag, id) {
            self.by_id.remove(&old);
        }
        self.by_id.insert(id, tag);
    }

    /// Forgets `tag`; its id, if it was live.
    pub fn remove_tag(&mut self, tag: Tag) -> Option<u32> {
        let id = self.by_tag.remove(&tag)?;
        self.by_id.remove(&id);
        Some(id)
    }

    /// Forgets `id`; its tag, if it was live.
    pub fn remove_id(&mut self, id: u32) -> Option<Tag> {
        let tag = self.by_id.remove(&id)?;
        self.by_tag.remove(&tag);
        Some(tag)
    }

    /// Forgets every live id; the ids, to close.
    pub fn drain_ids(&mut self) -> Vec<u32> {
        self.by_tag.clear();
        let mut ids: Vec<u32> = self.by_id.drain().map(|(id, _)| id).collect();
        ids.sort_unstable();
        ids
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVER: &str = ":1.42";

    #[test]
    fn only_the_current_owner_at_the_server_path_is_accepted() {
        let path = Some(OBJECT_PATH);
        assert!(accepts(Some(SERVER), Some(SERVER), path));
        // Another process on the bus, with the right path or not.
        assert!(!accepts(Some(SERVER), Some(":1.99"), path));
        assert!(!accepts(Some(SERVER), Some(":1.99"), Some("/")));
        // The owner, at another path.
        assert!(!accepts(Some(SERVER), Some(SERVER), Some("/org/freedesktop/Other")));
        assert!(!accepts(Some(SERVER), Some(SERVER), None));
        // No sender, or no known owner: dropped.
        assert!(!accepts(Some(SERVER), None, path));
        assert!(!accepts(None, Some(SERVER), path));
        assert!(!accepts(None, None, path));
        assert!(!accepts(Some(""), Some(""), path));
        // The well-known name itself is never a sender.
        assert!(!accepts(Some(SERVER), Some("org.freedesktop.Notifications"), path));
    }

    #[test]
    fn ids_are_released_both_ways() {
        let mut server = Server::default();
        server.insert(1, 40);
        server.insert(1, 41);
        assert_eq!(server.by_id.len(), 1, "a replaced id is forgotten");
        assert_eq!(server.remove_id(41), Some(1));
        assert!(server.by_tag.is_empty() && server.by_id.is_empty());
        server.insert(2, 50);
        assert_eq!(server.id_of(2), Some(50));
        assert_eq!(server.remove_tag(2), Some(50));
        assert_eq!(server.remove_tag(2), None);
        server.insert(3, 60);
        server.insert(4, 61);
        assert_eq!(server.drain_ids(), vec![60, 61]);
        assert_eq!(server.remove_id(60), None);
    }

    #[test]
    fn a_new_owner_forgets_the_old_servers_cards() {
        let mut server = Server::default();
        // Learnt from the first reply; a reply never replaces a known owner.
        server.replied_from(Some(SERVER));
        assert_eq!(server.owner(), Some(SERVER));
        server.replied_from(Some(":1.77"));
        assert_eq!(server.owner(), Some(SERVER));
        server.insert(1, 7);
        server.insert(2, 8);
        assert!(server.owner_changed(Some(SERVER)).is_empty(), "the same owner");
        assert!(server.accepts(Some(SERVER), Some(OBJECT_PATH)));
        // The server restarts under a new unique name: its cards are gone,
        // and the old name's signals are dropped.
        assert_eq!(server.owner_changed(Some(":1.50")), vec![1, 2]);
        assert_eq!(server.remove_id(7), None);
        assert!(!server.accepts(Some(SERVER), Some(OBJECT_PATH)));
        assert!(server.accepts(Some(":1.50"), Some(OBJECT_PATH)));
        // The server goes away: nothing is accepted until one appears.
        server.insert(3, 1);
        assert_eq!(server.owner_changed(Some("")), vec![3]);
        assert_eq!(server.owner(), None);
        assert!(!server.accepts(Some(":1.50"), Some(OBJECT_PATH)));
        assert!(server.owner_changed(None).is_empty());
        // The first owner to appear forgets nothing (nothing was shown).
        assert!(server.owner_changed(Some(":1.60")).is_empty());
    }
}
