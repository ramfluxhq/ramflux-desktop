// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Account event streams with cursor replay, gap recovery and bounded reopen.
//!
//! Attach subscribes before reloading at the head. Events coalesce local reads;
//! replayed sequences are ignored. Lost or refused subscriptions reopen after
//! reconnect backoff without data polling. A subscription the daemon dropped
//! ([`StreamEnd::Dropped`]) reopens from the head with a bounded backoff and
//! reloads; it never locks. Logical read retries remain bounded.
//! SyncStatusChanged reports subscription health and the daemon's sync status.

use std::collections::BTreeSet;
use std::time::Duration;

use ramflux_desktop_core::{DomainEvent, SyncMode, SyncStatus};
use serde_json::Value;
use tokio::time::Instant;

use super::scope::{Link, Task};
use crate::bus::BusError;
use crate::bus::stream::{self, StreamEnd, Streamed, Subscription};
use crate::plan::fetch::Fetch;
use crate::translate::stream::{DaemonSync, locks, topics};

/// Failed stream attempts before reporting the stream as unavailable.
pub(super) const STREAM_ATTEMPTS: u32 = 3;

/// Least time between two writes of the cursor to the settings file.
const CURSOR_SAVE_EVERY: Duration = Duration::from_secs(2);

/// Least time between two reports that differ only in cursor or last run.
const STATUS_EVERY: Duration = Duration::from_secs(5);

/// The event stream state of an account scope.
pub(super) struct SyncState {
    pub(super) mode: SyncMode,
    pub(super) reason: Option<String>,
    /// The last stream entry applied.
    pub(super) cursor: Option<u64>,
    /// The cursor last written to the settings file.
    saved: Option<u64>,
    saved_at: Instant,
    /// Subscribe from the head and reload once the stream is open.
    pub(super) reload_on_open: bool,
    /// Failed attempts since the stream was last open.
    failures: u32,
    /// Consecutive `StreamEnd::Lost` disconnects (drives exponential backoff).
    pub(super) lost_streak: u32,
    /// Consecutive `StreamEnd::Unsupported` responses (backs off up to 60s).
    pub(super) unsupported_streak: u32,
    /// Refusals of the stream by the app lock in a row (the retry backs off).
    pub(super) locked_streak: u32,
    /// Subscriptions the daemon dropped in a row with no event delivered
    /// between them (the reopen backs off).
    pub(super) dropped_streak: u32,
    /// The daemon closed the stream for good (terminal `stream.lagged`):
    /// nothing reopens it until the account reads open again.
    pub(super) terminated: bool,
    /// The running stream connection.
    pub(super) task: Option<tokio::task::AbortHandle>,
    /// When to open the stream; `None` while it is open or not wanted.
    pub(super) open_at: Option<Instant>,
    /// The cursor when the stream last opened (to tell lag from no progress).
    opened_with: Option<u64>,
    daemon: Option<DaemonSync>,
    shown: Option<SyncStatus>,
    shown_at: Instant,
    /// Lists being read for the stream (first-page key) and those that
    /// changed meanwhile.
    reading: BTreeSet<Fetch>,
    stale: BTreeSet<Fetch>,
    /// Duplicates dropped (diagnostics and tests).
    pub(super) duplicates: u64,
}

impl SyncState {
    pub(super) fn new(cursor: Option<u64>) -> Self {
        let now = Instant::now();
        Self {
            mode: SyncMode::Connecting,
            reason: None,
            cursor,
            saved: cursor,
            saved_at: now,
            reload_on_open: false,
            failures: 0,
            lost_streak: 0,
            unsupported_streak: 0,
            locked_streak: 0,
            dropped_streak: 0,
            terminated: false,
            task: None,
            open_at: None,
            opened_with: None,
            daemon: None,
            shown: None,
            shown_at: now,
            reading: BTreeSet::new(),
            stale: BTreeSet::new(),
            duplicates: 0,
        }
    }

    fn status(&self) -> SyncStatus {
        SyncStatus {
            mode: self.mode,
            reason: self.reason.clone(),
            cursor: self.cursor,
            daemon_sync: self.daemon.and_then(|d| d.state),
            last_run: self.daemon.and_then(|d| d.last_run),
            unrouted: self.daemon.and_then(|d| d.unrouted),
        }
    }

    /// Clears coalescing state when the scope cancels its reads.
    pub(super) fn clear_reads(&mut self) {
        self.reading.clear();
        self.stale.clear();
    }

    /// Stops the stream connection, if any.
    pub(super) fn stop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.open_at = None;
    }
}

/// The key under which a read is coalesced: a paged list by its first page.
fn read_key(fetch: &Fetch) -> Fetch {
    match fetch {
        Fetch::Page(paged, _) => Fetch::first(*paged),
        Fetch::Surfaces(context, _) => Fetch::Surfaces(context.clone(), None),
        Fetch::Tasks(context, _) => Fetch::Tasks(context.clone(), None),
        other => other.clone(),
    }
}

impl Task {
    /// Follow the stream and read watched contexts after a snapshot.
    pub(super) fn live_after_snapshot(&mut self) {
        if self.scope.account().is_none() {
            return;
        }
        if self.sync.task.is_none() && !self.sync.terminated {
            self.sync.open_at = Some(Instant::now());
        }
        let reads = self.translator.watched_reads();
        for fetch in &reads {
            self.read_recovery.prioritize(fetch);
        }
        self.request_reads(reads);
    }

    /// Opens the stream from the cursor (or from the head before a reload).
    pub(super) fn open_stream(&mut self) {
        let Some(account) = self.account() else { return };
        self.sync.stop();
        if self.sync.terminated {
            return;
        }
        let since_seq = if self.sync.reload_on_open { None } else { self.sync.cursor };
        if since_seq.is_none() {
            // Without a cursor the daemon starts at its head: reload once it
            // is open, so what happened before is read.
            self.sync.reload_on_open = true;
        }
        let mut topics = topics();
        topics.extend(crate::translate::contact_requests::TOPICS);
        topics.push(crate::translate::account::SECURE_SESSIONS_TOPIC);
        topics.push("account.networking.changed");
        for topic in crate::translate::stream::PUSHED_TOPICS {
            if !topics.contains(&topic) {
                topics.push(topic);
            }
        }
        if self.config.call_api {
            topics.push(crate::translate::stream::CALL_TOPIC);
            topics.push(crate::translate::stream::CALL_TRANSLATION_TOPIC);
        }
        if self.config.backup_api {
            topics.push(crate::translate::backup::RESTORED_TOPIC);
        }
        let subscription = Subscription { account, topics, since_seq };
        let socket = self.config.socket_path.clone();
        let (connect, deadlines) = (self.config.connect_timeout, self.config.deadlines);
        let out = self.streamed.clone();
        let task = tokio::spawn(async move {
            stream::run(&socket, subscription, connect, deadlines, out).await;
        });
        self.sync.task = Some(task.abort_handle());
        self.sync.opened_with = self.sync.cursor;
    }

    pub(super) fn on_streamed(&mut self, streamed: Streamed) {
        let recovered_here = self.observe_connection();
        match streamed {
            Streamed::Opened { head_seq, .. } => self.stream_opened(head_seq, recovered_here),
            Streamed::Event { seq, at, topic, body } => self.stream_event(seq, at, &topic, &body),
            Streamed::Ended(end) => self.stream_ended(end),
        }
    }

    /// The data stream is a second connection. When the request connection
    /// is already down, a late `Opened` (the data stream connected as the
    /// daemon went away) must not report `Connected`: that overwrote
    /// `Disconnected` and left the account "connected" to a dead daemon.
    /// Re-attach instead; the request connection's observer reports live
    /// when that connection actually is.
    fn stream_opened(&mut self, head_seq: u64, recovered_here: bool) {
        let mut recovered = recovered_here;
        if self.transport_disconnected {
            if self.scope.account().is_some() && self.link == Link::Live {
                recovered |= self.observe_connection();
                self.spawn_attach(false);
            }
        } else {
            self.connection_status(ramflux_desktop_core::SourceStatus::Connected);
        }
        self.refresh_daemon();
        self.sync.mode = SyncMode::Stream;
        self.sync.reason = None;
        self.sync.failures = 0;
        self.sync.lost_streak = 0;
        self.sync.unsupported_streak = 0;
        self.sync.locked_streak = 0;
        self.reconnect_streak = 0;

        if std::mem::take(&mut self.sync.reload_on_open) {
            self.sync.cursor = Some(head_seq);
            self.save_cursor(true);
            // Avoid double-snapshot on reconnect: if `observe_connection`
            // just started a fresh epoch recovery on this wake, or the request
            // connection is still down / re-attaching (`transport_disconnected`
            // or `attach_pending`), that recovery already owns the post-open
            // snapshot. Otherwise run head recovery (which joins queued reads
            // and refreshes lists read before `bus.subscribe` opened).
            if !recovered && !self.transport_disconnected && !self.attach_pending {
                self.reload();
            }
        }
        self.show_sync(true);
        // The daemon is reachable again: sends that waited for it, and those
        // an earlier run of the desktop left in the outbox, continue.
        self.resume_media();
    }

    /// Reads everything again (after a gap in the stream), through the
    /// ordered pipeline, so the prerequisite reads (identities, devices)
    /// precede the messages here as everywhere. The request connection is
    /// unchanged by a resync: a generation not yet recovered is recovered,
    /// otherwise the reads are only repeated in the open epoch, which keeps
    /// the gate (and the approval) as the schema check left them, and reads
    /// already in flight on the same connection are left alone.
    fn reload(&mut self) {
        self.resync();
    }

    pub(super) fn networking_event(&mut self, body: &Value) {
        if body["account_id"].as_str() != self.account().as_deref() {
            return;
        }
        self.networking_revision = self.networking_revision.saturating_add(1);
        let was_pending = self.translator.own_networking_pending();
        let events = self.translator.networking_changed(body);
        let live = events.iter().any(|event| matches!(event, DomainEvent::AccountUpdated(a) if a.networking == ramflux_desktop_core::Networking::Live));
        self.emit(events);
        self.media_networking(live);
        if live {
            self.retry_sends(true);
            if was_pending {
                self.request_reads(vec![Fetch::AgentList]);
            }
        }
    }

    /// Handles connection-wide `account.session.changed` events pushed by the
    /// daemon (`deleted`, `remote_deleted`, `unlinked`, `removed`, `locked`,
    /// `unlocked`).
    pub(super) fn session_changed(&mut self, account: Option<&str>, body: &Value) {
        let own = self.account();
        let named = body["local_account_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .or_else(|| account.filter(|id| !id.is_empty()).map(str::to_owned))
            .or_else(|| own.clone());
        let Some(named) = named else { return };
        if own.as_ref().is_some_and(|own| *own != named) {
            return;
        }
        let state = body["state"].as_str().unwrap_or_default();
        let removal = match state {
            "deleted" => Some(ramflux_desktop_core::AccountRemovalReason::Deleted),
            "remote_deleted" => Some(ramflux_desktop_core::AccountRemovalReason::RemoteDeleted),
            "unlinked" => Some(ramflux_desktop_core::AccountRemovalReason::Unlinked),
            "removed" => Some(ramflux_desktop_core::AccountRemovalReason::Removed),
            _ => None,
        };
        if let Some(reason) = removal {
            if own.is_some() {
                self.end_session();
            }
            self.account_removed(&named);
            let account_id = ramflux_desktop_core::AccountId::new(&named);
            let events = self.translator.account_session_ended(&account_id, reason);
            self.emit(events);
            self.refresh_daemon();
            return;
        }
        match state {
            "locked" => {
                if own.is_some() {
                    self.locked();
                }
                self.refresh_daemon();
            }
            "unlocked" => {
                self.refresh_daemon();
            }
            _ => {}
        }
    }

    fn stream_event(&mut self, seq: Option<u64>, at: Option<i64>, topic: &str, body: &Value) {
        // A delivered entry shows the reopened stream keeps up again.
        self.sync.dropped_streak = 0;
        if let Some(seq) = seq {
            if self.sync.cursor.is_some_and(|cursor| seq <= cursor) {
                self.sync.duplicates += 1;
                return;
            }
            self.sync.cursor = Some(seq);
        }
        match topic {
            "account.networking.changed" => self.networking_event(body),
            crate::translate::objects::TRANSFER_TOPIC => self.transfer_changed(body),
            crate::translate::stream::SEND_CHANGED_TOPIC => self.send_changed(body),
            crate::bus::client::APP_LOCK_CHANGED => self.app_lock_changed(None, body),
            crate::bus::client::SESSION_CHANGED => self.session_changed(None, body),
            "sync.status" => {
                self.sync.daemon = Some(DaemonSync::from_body(body));
                self.show_sync(false);
            }
            topic if crate::translate::contact_requests::TOPICS.contains(&topic) => {
                let translated = self.translator.contact_request_event(topic, body);
                self.request_reads(translated.follow);
                self.emit(translated.events);
            }
            crate::translate::stream::CALL_TOPIC => {
                let translated = self.translator.call_row(body);
                self.request_reads(translated.follow);
                self.emit(translated.events);
            }
            crate::translate::stream::CALL_TRANSLATION_TOPIC => {
                if let Some(event) = crate::translate::calls::call_translation_subtitle(body) {
                    self.emit(vec![event]);
                }
            }
            crate::translate::backup::RESTORED_TOPIC => {
                // A restore installed into this account: whether its secure
                // sessions are being re-established, then what it holds now
                // is read again.
                let changed = self.translator.secure_sessions_changed(body);
                self.emit(changed);
                if self.account().is_some_and(|account| {
                    crate::translate::text(body, "local_account_id") == account
                }) {
                    self.reload();
                }
            }
            crate::translate::account::SECURE_SESSIONS_TOPIC => {
                let changed = self.translator.secure_sessions_changed(body);
                self.emit(changed);
            }
            topic if crate::translate::stream::PUSHED_TOPICS.contains(&topic) => {
                // Decisions must resolve an existing approval directly: a later
                // pending-only listing cannot recover a granted/denied decision.
                if topic != "mcp.approval.request" || body.get("server_id").is_some() {
                    let events = self.translator.pushed(topic, body, super::now());
                    self.emit(events);
                }
                let reads = self.translator.stream_reads(topic, body);
                self.request_reads(reads);
            }
            "account.state" => {
                self.refresh_daemon();
                // A `locked` entry may be replayed after the account was
                // unlocked again (a source resuming from a cursor saved
                // before the lock): the daemon's account status decides; it
                // answers "account not open" while locked, which locks.
                if let Some(account) = self.account().filter(|account| locks(body, account)) {
                    let account = ramflux_desktop_core::AccountId::new(account);
                    self.request_reads(vec![Fetch::AccountStatus(account)]);
                }
            }
            _ => {
                let frame = crate::translate::stream::Frame { seq, at };
                let streamed = self.translator.streamed(topic, body, frame, super::now());
                if let Some(renames) = &mut self.renames {
                    for record in self.translator.take_new_renames() {
                        renames.remember(record);
                    }
                }
                self.emit(streamed.events);
                self.request_reads(streamed.follow);
            }
        }
        self.save_cursor(false);
    }

    fn stream_ended(&mut self, end: StreamEnd) {
        self.sync.task = None;
        if self.link != Link::Live {
            return;
        }
        // After a terminal close only the unlock reopens the stream: a late
        // end (a drop, a lag, a lost connection) plans no resubscription.
        if self.sync.terminated {
            return;
        }
        let now = Instant::now();
        match end {
            StreamEnd::ResyncRequired => {
                self.sync.reload_on_open = true;
                self.sync.open_at = Some(now);
            }
            StreamEnd::Lagged { .. } => {
                // Resume at once when the stream moved forward; otherwise
                // back off so a stream that cannot keep up does not spin.
                let moved = self.sync.cursor > self.sync.opened_with;
                self.sync.open_at =
                    Some(if moved { now } else { now + self.config.reconnect_backoff });
            }
            StreamEnd::Dropped => {
                // The daemon dropped the subscription (a backlog it would not
                // keep, with or without a lag notice): what it held is gone,
                // so the stream opens again from the head and everything is
                // read again. Not a failure and not a lock. The first reopen
                // is at once; drops in a row back off up to the cap.
                self.sync.reload_on_open = true;
                let wait = match self.sync.dropped_streak {
                    0 => Duration::ZERO,
                    streak => {
                        super::app_lock::stream_backoff(self.config.reconnect_backoff, streak - 1)
                    }
                };
                self.sync.dropped_streak = self.sync.dropped_streak.saturating_add(1);
                self.sync.open_at = Some(now + wait);
            }
            StreamEnd::NotOpen => {
                self.locked();
                // The lock screen is routed from the daemon's store.
                self.app_lock_refused(None);
            }
            StreamEnd::AppLocked => {
                // The daemon closed the stream when its app lock closed the
                // account, and refuses the next one: the lock screen takes
                // over (nothing here is an error to show). The stream is
                // tried again with growing backoff (up to a cap), so it
                // resumes once the account code opens the account.
                self.close_media();
                self.sync.stop();
                self.sync.failures = 0;
                let wait = super::app_lock::stream_backoff(
                    self.config.reconnect_backoff,
                    self.sync.locked_streak,
                );
                self.sync.locked_streak = self.sync.locked_streak.saturating_add(1);
                self.sync.open_at = Some(now + wait);
                let account = self.account().map(ramflux_desktop_core::AccountId::new);
                self.app_lock_refused(account);
            }
            StreamEnd::Terminated { locked_account_id } => {
                self.stream_terminated(locked_account_id)
            }
            StreamEnd::Unsupported(reason) => {
                let wait = super::scope::exponential_backoff(
                    self.config.reconnect_backoff,
                    self.sync.unsupported_streak,
                    super::scope::UNSUPPORTED_BACKOFF_CAP,
                    self.backoff_jitter_seed(self.sync.unsupported_streak),
                );
                self.sync.unsupported_streak = self.sync.unsupported_streak.saturating_add(1);
                self.fall_back(reason, wait);
            }
            StreamEnd::Lost(error) => {
                self.sync.failures += 1;
                let wait = super::scope::exponential_backoff(
                    self.config.reconnect_backoff,
                    self.sync.lost_streak,
                    super::scope::RECONNECT_BACKOFF_CAP,
                    self.backoff_jitter_seed(self.sync.lost_streak),
                );
                self.sync.lost_streak = self.sync.lost_streak.saturating_add(1);
                if self.sync.failures >= STREAM_ATTEMPTS {
                    self.fall_back(lost_reason(&error), wait);
                } else {
                    self.sync.mode = SyncMode::Connecting;
                    self.sync.open_at = Some(now + wait);
                    self.show_sync(true);
                }
            }
        }
    }

    /// The daemon closed the stream for good: the account locked (it names
    /// it, or it is this scope's own), or a permission check failed. The lock
    /// screen takes over for that account only, and nothing reopens the
    /// stream (no backoff retry) until the account reads open again
    /// ([`Self::resubscribe_after_unlock`]). A close that names another
    /// account leaves this one open: its stream reopens afresh at once.
    fn stream_terminated(&mut self, locked_account_id: Option<String>) {
        let own = self.account();
        let named = locked_account_id.or_else(|| own.clone());
        // The fresh subscription starts at the head and reloads; the
        // daemon's `last_delivered_seq` is null and the cursor is not resumed.
        self.sync.reload_on_open = true;
        self.sync.failures = 0;
        self.sync.locked_streak = 0;
        self.sync.dropped_streak = 0;
        if named.is_some() && named != own {
            // An account session only follows its own account's lock; the
            // daemon session lists the accounts again and routes the other
            // account's lock screen.
            self.sync.open_at = Some(Instant::now());
            self.app_lock_refused(None);
            return;
        }
        self.close_media();
        self.sync.stop();
        self.sync.terminated = true;
        if let Some(account) = named.map(ramflux_desktop_core::AccountId::new) {
            let dismissed = self.app_lock_code.dismiss(&account);
            self.emit(dismissed.into_iter().collect());
            self.app_lock_refused(Some(account));
        }
    }

    /// The account of a stream the daemon closed for good reads open again
    /// (after its account code): a fresh subscription opens now, from the
    /// head, with a reload. Nothing happens unless such a close is held.
    pub(super) fn resubscribe_after_unlock(&mut self, account: &ramflux_desktop_core::AccountId) {
        if !self.sync.terminated || self.account().as_deref() != Some(account.as_str()) {
            return;
        }
        if !self.translator.app_lock_open(account) {
            return;
        }
        self.sync.terminated = false;
        self.sync.dropped_streak = 0;
        self.sync.reload_on_open = true;
        self.sync.open_at = Some(Instant::now());
    }

    /// Retry subscription failures with bounded backoff, without data polls.
    fn fall_back(&mut self, reason: String, wait: Duration) {
        self.sync.stop();
        self.sync.failures = 0;
        self.sync.reason = Some(reason);
        self.sync.open_at = Some(Instant::now() + wait);
        self.sync.mode = SyncMode::Off;
        self.show_sync(true);
    }

    /// Reports the sync status when it changed (a change of only the
    /// cursor or the last run is reported at most every five seconds).
    pub(super) fn show_sync(&mut self, force: bool) {
        if self.scope.account().is_none() {
            return;
        }
        let status = self.sync.status();
        let shown = self.sync.shown.as_ref();
        if shown == Some(&status) {
            return;
        }
        let quiet = shown.is_some_and(|old| {
            let mut old = old.clone();
            old.cursor = status.cursor;
            old.last_run = status.last_run;
            old == status
        });
        if quiet && !force && self.sync.shown_at.elapsed() < STATUS_EVERY {
            return;
        }
        self.sync.shown = Some(status.clone());
        self.sync.shown_at = Instant::now();
        self.emit(vec![DomainEvent::SyncStatusChanged(status)]);
    }

    /// Writes the cursor (at most every two seconds unless `force`).
    /// Periodic saves are offloaded to Tokio's blocking pool so disk `fsync`
    /// never stalls call pumps or event dispatch.
    pub(super) fn save_cursor(&mut self, force: bool) {
        let (Some(account), Some(cursor)) = (self.scope.account(), self.sync.cursor) else {
            return;
        };
        if self.sync.saved == Some(cursor)
            || (!force && self.sync.saved_at.elapsed() < CURSOR_SAVE_EVERY)
        {
            return;
        }
        if force {
            self.cursors.save(account, cursor);
        } else {
            let cursors = self.cursors.clone();
            let account = account.clone();
            tokio::task::spawn_blocking(move || cursors.save(&account, cursor));
        }
        self.sync.saved = Some(cursor);
        self.sync.saved_at = Instant::now();
    }

    /// Starts the reads, coalescing those already running: a list being
    /// read is read once more after that read ends.
    pub(super) fn request_reads(&mut self, reads: Vec<Fetch>) {
        let mut seen = BTreeSet::new();
        let mut fresh = Vec::new();
        for fetch in reads {
            // A queued read has not captured a snapshot yet, so an action
            // needs neither another queue entry nor a stale follow-up.
            if self.read_recovery.queued.contains(&fetch) {
                continue;
            }
            let key = read_key(&fetch);
            // Deduplicate within a single batch so two copies of the same read
            // in one trigger do not mark `stale` and cause an immediate
            // redundant follow-up read.
            if !seen.insert(key.clone()) {
                continue;
            }
            if self.sync.reading.contains(&key) {
                self.sync.stale.insert(key);
            } else {
                self.sync.reading.insert(key);
                fresh.push(fetch);
            }
        }
        self.spawn_fetches(fresh);
    }

    /// A read ended (`finished`: its last page arrived or it failed).
    pub(super) fn read_ended(&mut self, fetch: &Fetch, finished: bool) {
        let key = read_key(fetch);
        if finished && self.sync.reading.remove(&key) && self.sync.stale.remove(&key) {
            self.request_reads(vec![key]);
        }
    }
}

/// Whether a read's answer was its last page.
pub(super) fn last_page(fetch: &Fetch, answer: &Result<Value, BusError>) -> bool {
    match (fetch, answer) {
        (Fetch::Page(..) | Fetch::Surfaces(..) | Fetch::Tasks(..), Ok(value)) => {
            value.get("next_cursor").and_then(Value::as_str).is_none_or(str::is_empty)
        }
        _ => true,
    }
}

fn lost_reason(error: &BusError) -> String {
    match error {
        BusError::Timeout => "the event stream did not answer in time".to_owned(),
        other => other.message(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc as std_mpsc;

    use serde_json::json;

    use super::*;
    use crate::bridge::scope::build;
    use crate::bus::client::ConnectionState;
    use crate::config::SdkConfig;
    use crate::plan::fetch::Paged;
    use crate::translate::Scope;
    use ramflux_desktop_core::{AccountId, DomainEvent, SourceStatus};

    #[test]
    fn reads_are_coalesced_by_list() {
        let next = Fetch::Page(Paged::Conversations, Some("c".to_owned()));
        assert_eq!(read_key(&next), Fetch::first(Paged::Conversations));
        assert!(!last_page(&next, &Ok(json!({ "next_cursor": "d" }))));
        assert!(last_page(&next, &Ok(json!({ "next_cursor": null }))));
        let task_next = Fetch::Tasks(ramflux_desktop_core::ContextId::new("c-1"), Some("t".into()));
        assert_eq!(
            read_key(&task_next),
            Fetch::Tasks(ramflux_desktop_core::ContextId::new("c-1"), None)
        );
        assert!(!last_page(&task_next, &Ok(json!({ "next_cursor": "t2" }))));
        assert!(last_page(&task_next, &Ok(json!({ "next_cursor": "" }))));
        assert!(last_page(&Fetch::Grants, &Ok(json!({}))));
        assert!(last_page(&next, &Err(BusError::Timeout)));
    }

    #[test]
    fn request_reads_deduplicates_same_batch_without_marking_stale() {
        runtime().block_on(async {
            let (outbox, _deliveries) = std_mpsc::channel();
            let (mut task, _inbox) = build(
                SdkConfig::new("/nonexistent/rfd.sock"),
                Scope::Account(AccountId::new("acct-main")),
                outbox,
                ceremonies(),
            );
            task.link = Link::Live;
            task.open_gate_for_tests();

            // Positive: duplicate fetches inside one trigger batch must NOT mark `stale`.
            task.request_reads(vec![Fetch::ContactList, Fetch::ContactList]);
            assert!(task.sync.reading.contains(&Fetch::ContactList));
            assert!(
                !task.sync.stale.contains(&Fetch::ContactList),
                "same-batch duplicate must not trigger a redundant stale re-fetch"
            );

            // Negative control: a second distinct trigger while in flight DOES mark `stale`.
            task.request_reads(vec![Fetch::ContactList]);
            assert!(
                task.sync.stale.contains(&Fetch::ContactList),
                "a later trigger while in flight must schedule one follow-up read"
            );
        });
    }

    fn ceremonies() -> crate::bridge::scope::Ceremonies {
        let (phrases, _) = std_mpsc::channel();
        crate::bridge::scope::Ceremonies {
            phrases: phrases.into(),
            audit: std::sync::Arc::default(),
        }
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime")
    }

    #[test]
    fn a_data_stream_open_does_not_clear_a_lost_request_connection() {
        runtime().block_on(async {
            let (outbox, deliveries) = std_mpsc::channel();
            let (mut task, _inbox) = build(
                SdkConfig::new("/nonexistent/rfd.sock"),
                Scope::Account(AccountId::new("acct-main")),
                outbox,
                ceremonies(),
            );
            task.link = Link::Live;
            task.connection_changed(ConnectionState { generation: 0, connected: false });
            let lost: Vec<_> = deliveries.try_iter().map(|d| d.event).collect();
            assert!(
                lost.iter().any(|e| matches!(
                    e,
                    DomainEvent::SourceStatusChanged(SourceStatus::Disconnected)
                )),
                "the request connection reported down: {lost:?}"
            );
            task.on_streamed(Streamed::Opened { head_seq: 0, floor_seq: 0 });
            let after: Vec<_> = deliveries.try_iter().map(|d| d.event).collect();
            assert!(
                !after.iter().any(|e| matches!(
                    e,
                    DomainEvent::SourceStatusChanged(SourceStatus::Connected)
                )),
                "a late data-stream open does not claim the request connection live: {after:?}"
            );
            assert_eq!(task.sync.mode, SyncMode::Stream);
            assert!(task.transport_disconnected);

            task.connection_changed(ConnectionState { generation: 0, connected: true });
            let recovered: Vec<_> = deliveries.try_iter().map(|d| d.event).collect();
            let connected = recovered
                .iter()
                .filter(|e| matches!(e, DomainEvent::SourceStatusChanged(SourceStatus::Connected)))
                .count();
            assert_eq!(
                connected, 1,
                "a real reconnect still yields exactly one Connected: {recovered:?}"
            );
            assert!(!task.transport_disconnected);
        });
    }

    #[test]
    fn session_changed_tears_down_session_and_emits_reason() {
        use ramflux_desktop_core::AccountRemovalReason;
        runtime().block_on(async {
            for (state, expected) in [
                ("deleted", AccountRemovalReason::Deleted),
                ("remote_deleted", AccountRemovalReason::RemoteDeleted),
                ("unlinked", AccountRemovalReason::Unlinked),
                ("removed", AccountRemovalReason::Removed),
            ] {
                let (outbox, deliveries) = std_mpsc::channel();
                let mut config = SdkConfig::new("/nonexistent/rfd.sock");
                config.settings_path = None;
                let (mut task, _inbox) = build(
                    config,
                    Scope::Account(AccountId::new("acct-main")),
                    outbox,
                    ceremonies(),
                );
                task.link = Link::Live;
                task.session_changed(
                    Some("acct-main"),
                    &json!({ "local_account_id": "acct-main", "state": state }),
                );
                let events: Vec<_> = deliveries.try_iter().map(|d| d.event).collect();
                assert!(
                    events.iter().any(|e| matches!(
                        e,
                        DomainEvent::AccountSessionEnded { account_id, reason }
                            if account_id.as_str() == "acct-main" && *reason == expected
                    )),
                    "state={state}: missing AccountSessionEnded in {events:?}"
                );
                assert!(
                    events.iter().any(|e| matches!(
                        e,
                        DomainEvent::AccountRemoved { account_id }
                            if account_id.as_str() == "acct-main"
                    )),
                    "state={state}: missing AccountRemoved in {events:?}"
                );
                assert!(task.sync.terminated, "state={state}: sync should terminate");
                assert_eq!(task.link, Link::Locked);
            }
        });
    }
}
