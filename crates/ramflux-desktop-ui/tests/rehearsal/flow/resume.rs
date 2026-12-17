// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Step 7: Alice locks and unlocks, then her daemon restarts; the
//! conversation's history is there each time.

use ramflux_desktop_core::{LockState, SourceStatus};
use ramflux_desktop_ui::route::Page;

use super::{Demo, probe};
use crate::rehearsal::daemon::DemoDaemon;
use crate::rehearsal::host::Host;
use crate::rehearsal::steps::Notes;

/// Step 7 on Alice's side.
pub fn lock_and_restart<H: Host, D: DemoDaemon>(
    demo: &mut Demo<'_, H, D>,
    notes: &mut Notes,
) -> Result<(), String> {
    let limit = demo.config.limits.answer;
    let desk = demo.sides[0].desk()?;
    desk.lock_account(demo.host)?;
    demo.wait(0, limit, "the lock page after lock", |desk, host| {
        desk.page(host) == Page::Lock
            && desk.store(host, |s| {
                probe::account(s).is_some_and(|a| a.lock_state == LockState::Locked)
            })
            // Account status can lock before the daemon listing removes its
            // session. Do not unlock into a session still being torn down.
            && desk.entry_store(host, |s| {
                probe::account(s).is_some_and(|a| a.lock_state == LockState::Locked)
            })
    })?;
    demo.sides[0].desk()?.close_settings(demo.host);
    notes.add("Alice locked: on her lock page");
    demo.shots(0, "07_locked", notes)?;
    unlock(demo)?;
    history(demo)?;
    notes.add("unlocked: history shown");

    demo.sides[0].daemon.restart()?;
    // A restarted daemon opens its accounts locked; when App Lock is off and
    // a stored credential exists, Desktop automatically unlocks it on reconnect.
    let discover = demo.config.limits.discover;
    let settled = demo.wait(0, discover.max(limit / 3), "the restarted daemon", |desk, host| {
        let locked = desk.store(host, |s| {
            s.source_status() == SourceStatus::Connected
                && probe::account(s).is_some_and(|a| a.lock_state == LockState::Locked)
        }) && desk.entry_store(host, |s| {
            probe::account(s).is_some_and(|a| a.lock_state == LockState::Locked)
        });
        locked || desk.page(host) == Page::Lock
    });
    let still_locked = settled.is_ok()
        && demo.sides[0].desk()?.entry_store(demo.host, |s| {
            probe::account(s).is_some_and(|a| a.lock_state == LockState::Locked)
        })
        && demo.sides[0].desk()?.page(demo.host) == Page::Lock;
    if still_locked {
        notes.add("daemon restarted: the account is locked again");
        demo.shots(0, "07_restarted_locked", notes)?;
        demo.sides[0].daemon.arm_restart_snapshot();
        unlock(demo)?;
    } else {
        demo.wait(0, limit, "the restarted daemon", |desk, host| {
            desk.page(host) == Page::Workspace
                && desk.store(host, |s| s.source_status() == SourceStatus::Connected)
        })?;
        notes.add("daemon restarted: the account auto-unlocked");
    }
    if demo.sides[0].daemon.restart_snapshot_ready().is_some() {
        let desk = demo.sides[0].desk()?;
        let context = demo.conversation.clone();
        desk.until(demo.host, limit, "the restarted conversation", |desk, host| {
            desk.store(host, |s| s.context(&context).is_some())
        })?;
        desk.show_context(demo.host, &context)?;
        let daemon = &demo.sides[0].daemon;
        desk.until(demo.host, limit, "history snapshot before subscribe", |_, _| {
            daemon.restart_snapshot_ready() == Some(true)
        })?;
        // Unlock/entry-listing race guard. The SDK tasks_contract test owns
        // recovery of loaded entities after focus moves away.
        daemon.release_restart_snapshot();
    }
    demo.wait(0, limit, "the reopened account stream", |desk, host| {
        desk.store(host, |s| {
            s.sync_status()
                .is_some_and(|status| status.mode == ramflux_desktop_core::SyncMode::Stream)
        })
    })?;
    history(demo)?;
    notes.add("history kept after the restart");
    demo.shots(0, "07_restarted", notes)
}

/// Unlocks Alice from the entry page with her passphrase.
fn unlock<H: Host, D: DemoDaemon>(demo: &mut Demo<'_, H, D>) -> Result<(), String> {
    let secret = demo.sides[0].passphrase.clone();
    let desk = demo.sides[0].desk()?;
    desk.type_into(demo.host, "passphrase", &secret)?;
    desk.click(demo.host, None, "unlock")?;
    let limit = demo.config.limits.answer;
    demo.wait(0, limit, "the workspace after unlock", |desk, host| {
        desk.page(host) == Page::Workspace && desk.store(host, probe::unlocked)
    })
    .map(drop)
}

/// Shows the conversation and waits for every message of step 5.
fn history<H: Host, D: DemoDaemon>(demo: &mut Demo<'_, H, D>) -> Result<(), String> {
    let context = demo.conversation.clone();
    let limit = demo.config.limits.answer;
    let texts = demo.texts.clone();
    let desk = demo.sides[0].desk()?;
    desk.until(demo.host, limit, "the conversation", |desk, host| {
        desk.store(host, |s| s.context(&context).is_some())
    })?;
    desk.show_context(demo.host, &context)?;
    demo.wait(0, limit, "the conversation's history", |desk, host| {
        desk.store(host, |s| texts.iter().all(|t| probe::message(s, &context, t).is_some()))
    })
    .map(drop)
}
