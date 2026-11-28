// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! Which full-screen page the store calls for. Derived, never stored.

use ramflux_desktop_core::{Account, AccountId, AccountKind, LockState, SourceStatus, Store};

/// A step of the entry page (P0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryStep {
    /// The local daemon is not reachable yet.
    Daemon,
    /// No usable node yet, or a discovered node awaits confirmation.
    Node,
    /// Unlocking an existing account, or creating, joining or restoring one
    /// on a confirmed node.
    Account,
}

/// The page to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// P0 entry at a step.
    Entry(EntryStep),
    /// P1 workspace.
    Workspace,
    /// An account is held closed (by its app lock, or locked with no app
    /// lock): a lock page naming that account, with the account code field
    /// and nothing else of the accounts.
    Lock,
    /// Nothing of the accounts is shown yet: an open account's app lock is
    /// not known (at start, or while the window comes back to the front).
    Cover,
}

/// Where the window stands for the accounts: lead decision 10.17 of
/// UX-FIX-01 (`task/UX-FIX-01-common.md`), the one rule for which account
/// the window shows, covers and binds to. Every routing question about
/// locks is answered from this value; nothing else reads lock states to
/// route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Accounts {
    /// Row 1: the presented account is held by its app lock
    /// ([`Store::app_lock_holds`]). The lock page covers the whole window,
    /// bound to that account only: no picker, no way back, no other path.
    Cover(AccountId),
    /// Row 2: an open person account's app lock is not read yet: the blank
    /// cover, until the daemon answers.
    Unread,
    /// Rows 3-5: this person account is open and shown (the presented one,
    /// else the first open one by id): its workspace, or its session-failed
    /// page while its session has not loaded.
    Open(AccountId),
    /// Rows 6-7: no person account is open; this many person accounts are
    /// closed (one or more): the picker for two or more, else that
    /// account's lock page.
    Closed(usize),
    /// Row 8: no person account is listed (agents may be).
    NoPerson,
}

/// What the user asked for from the account switcher of the workspace, or
/// from the page of an account whose session did not load (lead decision
/// 10.17, rows 3 and 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountsRequest {
    /// The lock page of this closed account.
    Unlock(AccountId),
    /// "Add another account": the create and restore paths.
    Add,
    /// "Back to accounts": the picker of the closed accounts (or the one
    /// closed account's lock page).
    Picker,
}

/// Whether `account` is a person's (an AI participant is started by its
/// host: it is never presented, bound or covering).
fn person(account: &Account) -> bool {
    account.kind != AccountKind::HeadlessAi
}

/// Whether `account` is open and usable: listed unlocked by the daemon and
/// not held by its app lock.
fn open(locks: &Store, account: &Account) -> bool {
    person(account) && account.lock_state == LockState::Unlocked && !locks.app_locked(&account.id)
}

/// Whether `account` is a person's account that a lock page can unlock: its
/// session is closed, or its app lock holds it.
pub fn closed(locks: &Store, account: &Account) -> bool {
    person(account) && (account.lock_state == LockState::Locked || locks.app_locked(&account.id))
}

/// The number of person accounts a lock page can unlock.
pub fn closed_people(locks: &Store) -> usize {
    locks.accounts().filter(|a| closed(locks, a)).count()
}

/// Applies lead decision 10.17 to the daemon's view of the accounts
/// (`locks`: on a live daemon its store, else the rendered store) and the
/// account the window presents (`presented`, "P": the one the user last
/// opened, switched to or added; it stays P while its app lock holds it).
/// `app_lock_reads`: the app locks are read from a daemon (row 2 applies).
pub fn accounts(locks: &Store, presented: Option<&AccountId>, app_lock_reads: bool) -> Accounts {
    if let Some(p) = presented
        && locks.account(p).is_some_and(person)
        && locks.app_lock_holds(p)
    {
        return Accounts::Cover(p.clone());
    }
    if app_lock_reads
        && locks.accounts().any(|a| {
            person(a) && a.lock_state == LockState::Unlocked && locks.app_lock(&a.id).is_none()
        })
    {
        return Accounts::Unread;
    }
    let shown = presented
        .and_then(|p| locks.account(p))
        .filter(|a| open(locks, a))
        .or_else(|| locks.accounts().find(|a| open(locks, a)));
    if let Some(account) = shown {
        return Accounts::Open(account.id.clone());
    }
    match closed_people(locks) {
        0 => Accounts::NoPerson,
        n => Accounts::Closed(n),
    }
}

/// Derives the page from the store and the rule ([`accounts`]).
///
/// The cover (row 1) and a closed state (rows 6-7) show the lock page; an
/// unread app lock (row 2) the blank cover. An open account (rows 3-5) shows
/// the workspace once its own session (`store`) lists it, else the entry
/// steps say where its session is (the shell turns that into the account's
/// loading or failed page). Without a person account the workspace opens
/// only when the source declares no account at all but already serves
/// contexts (a single implicit account); else entry stays on the node step
/// until a node is confirmed and no discovered node waits for a decision.
///
/// The app locks are read from `locks` (on a live daemon, its store: it keeps
/// reporting a held account after the rendered session is gone); the rest of
/// the routing reads `store`.
pub fn page_for(
    store: &Store,
    locks: &Store,
    presented: Option<&AccountId>,
    app_lock_reads: bool,
) -> Page {
    match accounts(locks, presented, app_lock_reads) {
        Accounts::Cover(_) | Accounts::Closed(_) => return Page::Lock,
        Accounts::Unread => return Page::Cover,
        Accounts::Open(_) => {
            if store.accounts().any(|a| a.lock_state == LockState::Unlocked) {
                return Page::Workspace;
            }
        }
        Accounts::NoPerson => {
            if store.accounts().next().is_none() && store.contexts().next().is_some() {
                return Page::Workspace;
            }
        }
    }
    let pending_node = store.nodes().any(|n| !n.confirmed);
    let usable_node = store.nodes().any(|n| n.confirmed && n.enabled);
    let step = if store.accounts().next().is_some() {
        EntryStep::Account
    } else if store.source_status() == SourceStatus::Disconnected && store.nodes().next().is_none()
    {
        EntryStep::Daemon
    } else if pending_node || !usable_node {
        EntryStep::Node
    } else {
        EntryStep::Account
    };
    Page::Entry(step)
}

#[cfg(test)]
mod tests {
    use ramflux_desktop_test::{ScenarioPlayer, load_fixture};

    use super::*;

    #[test]
    fn implicit_account_scenarios_open_the_workspace_and_stay_there() {
        let mut p = ScenarioPlayer::new(&load_fixture("s08_failures").expect("s08"));
        p.advance(100);
        assert_eq!(page_for(p.store(), p.store(), None, false), Page::Workspace);
        p.advance(5_000);
        assert_eq!(
            page_for(p.store(), p.store(), None, false),
            Page::Workspace,
            "a disconnect is shown, not routed"
        );
    }

    #[test]
    fn a_lock_the_daemon_starts_shows_the_lock_page_without_a_focus_change() {
        use ramflux_desktop_core::{
            Account, AccountId, AccountKind, AppLock, AppLockState, DomainEvent, EventEnvelope,
            LockState, Networking, SecureSessions, Timestamp,
        };

        let id = AccountId::new("a-1");
        let account = Account {
            id: id.clone(),
            label: "a-1".to_owned(),
            kind: AccountKind::HumanInteractive,
            node_id: None,
            device_id: None,
            lock_state: LockState::Unlocked,
            self_participant_id: None,
            secure_sessions: SecureSessions::Ready,
            networking_session: None,
            networking_custody: None,
            authority_blocked: false,
            networking_failure: None,
            networking_reason: None,
            networking: Networking::Live,
        };
        let lock = |state, seq| {
            EventEnvelope::new(
                seq,
                Timestamp(seq as i64),
                DomainEvent::AppLockChanged {
                    account_id: id.clone(),
                    lock: AppLock {
                        enabled: true,
                        timeout_ms: 1_000,
                        state,
                        reason: None,
                        generation: 1,
                        armed: false,
                        ..AppLock::default()
                    },
                },
            )
        };
        let opened = EventEnvelope::new(1, Timestamp(1), DomainEvent::AccountUpdated(account));
        // The rendered account's own session never hears of the daemon's
        // timer: the page is routed from the daemon session's store.
        let mut session = Store::new();
        session.apply(&opened).expect("session account");
        let mut daemon = Store::new();
        daemon.apply(&opened).expect("daemon account");
        daemon.apply(&lock(AppLockState::Unlocked, 2)).expect("unlocked");
        assert_eq!(page_for(&session, &daemon, Some(&id), true), Page::Workspace);
        // The daemon's timer closed the lock while the window stayed unfocused:
        // the next read of its state is all the daemon's store gets.
        daemon.apply(&lock(AppLockState::Locked, 3)).expect("locked");
        assert_eq!(page_for(&session, &daemon, Some(&id), true), Page::Lock);
        assert!(session.app_lock(&id).is_none(), "the session store is not told");
    }

    /// The account classes of the state table in lead decision 10.17, as
    /// the daemon's listing and app lock reads report them.
    #[derive(Clone, Copy, Debug)]
    enum Class {
        /// Open, app lock off.
        Open,
        /// Open, app lock on and unlocked.
        OpenLockOn,
        /// Open, app lock closed (engaged; core has not closed the session yet).
        Engaged,
        /// Session closed, app lock off.
        Closed,
        /// Session closed, app lock on, never opened since the daemon started.
        ClosedCold,
        /// Session closed by an engaged app lock (`timeout`, `manual`).
        ClosedHeld,
        /// Session closed, app lock on, reason unknown (fail closed).
        ClosedUnknown,
        /// Open, app lock not read yet.
        Unread,
    }

    fn table_store(rows: &[(&str, Class, bool)]) -> Store {
        use ramflux_desktop_core::{
            AppLock, AppLockState, DomainEvent, EventEnvelope, Networking, SecureSessions,
            Timestamp,
        };
        let mut store = Store::new();
        let mut seq = 0;
        let mut apply = |store: &mut Store, event| {
            seq += 1;
            store.apply(&EventEnvelope::new(seq, Timestamp(seq as i64), event)).expect("applied");
        };
        for (id, class, agent) in rows {
            let lock_state = match class {
                Class::Open | Class::OpenLockOn | Class::Engaged | Class::Unread => {
                    LockState::Unlocked
                }
                _ => LockState::Locked,
            };
            apply(
                &mut store,
                DomainEvent::AccountUpdated(Account {
                    id: AccountId::new(*id),
                    label: (*id).to_owned(),
                    kind: if *agent {
                        AccountKind::HeadlessAi
                    } else {
                        AccountKind::HumanInteractive
                    },
                    node_id: None,
                    device_id: None,
                    lock_state,
                    self_participant_id: None,
                    secure_sessions: SecureSessions::Ready,
                    networking_session: None,
                    networking_custody: None,
                    authority_blocked: false,
                    networking_failure: None,
                    networking_reason: None,
                    networking: Networking::Live,
                }),
            );
            let lock = |enabled, state, reason: Option<&str>| AppLock {
                enabled,
                timeout_ms: 0,
                state,
                reason: reason.map(str::to_owned),
                ..AppLock::default()
            };
            let lock = match class {
                Class::Unread => None,
                Class::Open | Class::Closed => {
                    Some(lock(false, AppLockState::Unlocked, Some("authenticated")))
                }
                Class::OpenLockOn => {
                    Some(lock(true, AppLockState::Unlocked, Some("authenticated")))
                }
                Class::Engaged => Some(lock(true, AppLockState::Locked, Some("timeout"))),
                Class::ClosedCold => Some(lock(true, AppLockState::Locked, Some("cold_start"))),
                Class::ClosedHeld => Some(lock(true, AppLockState::Locked, Some("manual"))),
                Class::ClosedUnknown => Some(lock(true, AppLockState::Locked, None)),
            };
            if let Some(lock) = lock {
                apply(
                    &mut store,
                    DomainEvent::AppLockChanged { account_id: AccountId::new(*id), lock },
                );
            }
        }
        store
    }

    /// Every cell of the state table of lead decision 10.17 (two accounts,
    /// person and agent, presented account A, B or none), with the page each
    /// one routes to.
    #[test]
    fn the_lock_rule_holds_in_every_cell_of_its_table() {
        use Class::*;
        let a = || AccountId::new("a");
        let b = || AccountId::new("b");
        // (A, B, B is an agent, presented, expected)
        type Cell = (Class, Option<Class>, bool, Option<&'static str>, Accounts);
        let cells: Vec<Cell> = vec![
            // Row 3/5: open accounts; nothing closed covers.
            (Open, Some(Open), false, Some("a"), Accounts::Open(a())),
            (Open, Some(Open), false, Some("b"), Accounts::Open(b())),
            (Open, Some(Open), false, None, Accounts::Open(a())),
            (OpenLockOn, Some(Open), false, Some("a"), Accounts::Open(a())),
            // R3-M1: a merely closed account (cold start, app lock on) never
            // covers the open one, presented or not.
            (ClosedCold, Some(OpenLockOn), false, Some("b"), Accounts::Open(b())),
            (ClosedCold, Some(OpenLockOn), false, None, Accounts::Open(b())),
            (Open, Some(ClosedCold), false, Some("b"), Accounts::Open(a())),
            (Open, Some(Closed), false, Some("a"), Accounts::Open(a())),
            (Open, Some(Closed), false, Some("b"), Accounts::Open(a())),
            // An app lock engaged on an account that is not presented: the
            // presented account stays usable; the held one is met on its own
            // lock page from the switcher.
            (Open, Some(Engaged), false, Some("a"), Accounts::Open(a())),
            (Open, Some(ClosedHeld), false, Some("a"), Accounts::Open(a())),
            (Open, Some(ClosedHeld), false, None, Accounts::Open(a())),
            // Row 1: the presented account is held: the cover, bound to it,
            // whatever the other account is (also once core closed its session).
            (Open, Some(Engaged), false, Some("b"), Accounts::Cover(b())),
            (Open, Some(ClosedHeld), false, Some("b"), Accounts::Cover(b())),
            (Open, Some(ClosedUnknown), false, Some("b"), Accounts::Cover(b())),
            (Engaged, Some(Closed), false, Some("a"), Accounts::Cover(a())),
            (Engaged, Some(ClosedCold), false, Some("a"), Accounts::Cover(a())),
            (Engaged, Some(Engaged), false, Some("b"), Accounts::Cover(b())),
            (ClosedHeld, Some(ClosedHeld), false, Some("a"), Accounts::Cover(a())),
            (ClosedHeld, Some(Unread), false, Some("a"), Accounts::Cover(a())),
            // A presented account that is merely closed gives way.
            (ClosedCold, Some(ClosedCold), false, Some("a"), Accounts::Closed(2)),
            (Closed, None, false, Some("a"), Accounts::Closed(1)),
            // Rows 6-7: nothing open.
            (Closed, Some(Closed), false, None, Accounts::Closed(2)),
            (Closed, Some(ClosedCold), false, None, Accounts::Closed(2)),
            (ClosedCold, Some(ClosedCold), false, None, Accounts::Closed(2)),
            (ClosedHeld, Some(ClosedCold), false, None, Accounts::Closed(2)),
            (Engaged, Some(Engaged), false, None, Accounts::Closed(2)),
            (ClosedCold, None, false, None, Accounts::Closed(1)),
            // Row 2: an open account's lock is not known yet.
            (Unread, Some(Closed), false, None, Accounts::Unread),
            // Agents never cover, bind or hide a person account.
            (Closed, Some(Engaged), true, None, Accounts::Closed(1)),
            (Closed, Some(Engaged), true, Some("b"), Accounts::Closed(1)),
            (Open, Some(Engaged), true, Some("b"), Accounts::Open(a())),
            (Open, Some(ClosedHeld), true, None, Accounts::Open(a())),
            (Closed, Some(Unread), true, None, Accounts::Closed(1)),
        ];
        for (ca, cb, agent, presented, expected) in cells {
            let mut rows = vec![("a", ca, false)];
            if let Some(cb) = cb {
                rows.push(("b", cb, agent));
            }
            let store = table_store(&rows);
            let presented = presented.map(AccountId::new);
            let got = accounts(&store, presented.as_ref(), true);
            assert_eq!(
                got, expected,
                "A {ca:?}, B {cb:?} (agent {agent}), presented {presented:?}"
            );
            let page = page_for(&store, &store, presented.as_ref(), true);
            let want = match expected {
                Accounts::Cover(_) | Accounts::Closed(_) => Page::Lock,
                Accounts::Unread => Page::Cover,
                Accounts::Open(_) => Page::Workspace,
                Accounts::NoPerson => Page::Entry(EntryStep::Account),
            };
            assert_eq!(page, want, "page for A {ca:?}, B {cb:?}, presented {presented:?}");
        }
        // Row 8: agents only, or nothing at all.
        let agents = table_store(&[("x", Open, true)]);
        assert_eq!(accounts(&agents, None, true), Accounts::NoPerson);
        assert_eq!(accounts(&Store::new(), None, true), Accounts::NoPerson);
    }
}
