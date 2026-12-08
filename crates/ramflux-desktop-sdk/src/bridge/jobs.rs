// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! How a scope follows the daemon's backup and restore jobs (see
//! [`crate::bus::jobs`]).
//!
//! Once a snapshot found the job API (`account.backup.jobs` answered), the
//! scope opens its job link: the attended connection with the daemon-level
//! job stream, on which the job requests are sent too. Each time the stream
//! opens the jobs are read again (what changed while it was closed; after a
//! daemon restart, which jobs went with the daemon). A stream that fell
//! behind is opened again at once from its cursor; a lost one after the
//! reconnect back-off; a refused one only after the next snapshot finds the
//! API again. The daemon scope keeps its link only while no account scope
//! is attached: an account's link follows the jobs then.

use tokio::time::Instant;

use super::scope::{Link, Task};
use crate::bus::jobs::JobStreamed;
use crate::bus::stream::StreamEnd;
use crate::plan::fetch::Fetch;

/// Where the job link is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Jobs {
    /// Not open (and not being opened).
    Closed,
    /// Being opened; `epoch` is the link's close count when the open was
    /// asked for (see [`crate::bus::jobs::JobLink::epoch`]).
    Opening { epoch: u64 },
    /// The stream is open.
    Open,
}

impl Task {
    /// Whether this scope leaves the jobs to another: the daemon scope
    /// while an account scope is attached (that one follows them on its
    /// own link, so one attended connection and one set of job reads).
    pub(super) fn jobs_yield(&self) -> bool {
        self.accounts_live && self.scope.account().is_none()
    }

    /// Daemon scope: an account scope attached (`live`) or the last one
    /// detached. The link closes while one is attached and opens again
    /// once none is.
    pub(super) fn accounts_live(&mut self, live: bool) {
        self.accounts_live = live;
        if self.scope.account().is_some() {
            return;
        }
        if live {
            self.jobs_open_at = None;
            if self.jobs != Jobs::Closed {
                self.jobs = Jobs::Closed;
                self.job_link.close_soon();
            }
        } else if self.found.backup && self.jobs == Jobs::Closed {
            self.jobs_open_at = Some(Instant::now());
        }
    }

    /// The daemon has (or lacks) the job API: open the link if it is closed,
    /// or close it if the daemon lacks or denied the job API.
    pub(super) fn jobs_found(&mut self, live: bool) {
        if live && self.jobs == Jobs::Closed && self.jobs_open_at.is_none() && !self.jobs_yield() {
            self.jobs_open_at = Some(Instant::now());
        }
        if !live {
            self.jobs_open_at = None;
            if self.jobs != Jobs::Closed {
                self.jobs = Jobs::Closed;
                self.job_link.close_soon();
            }
        }
    }

    /// Opens the job link (when due).
    pub(super) fn open_jobs(&mut self) {
        self.jobs_open_at = None;
        if self.jobs != Jobs::Closed || !self.found.backup || self.jobs_yield() {
            return;
        }
        self.jobs = Jobs::Opening { epoch: self.job_link.epoch() };
        let link = self.job_link.clone();
        tokio::spawn(async move {
            // Its outcome arrives as `Opened` or `Ended`.
            let _ = link.ensure().await;
        });
    }

    pub(super) fn on_jobs(&mut self, streamed: JobStreamed) {
        match streamed {
            // A connection closed since it opened. When the open this scope
            // is waiting for was the one (a job request lost its connection
            // meanwhile): nothing is open, and no other notice follows, so
            // the link is open again. A notice of an earlier open (an
            // account attached and detached during it) is left alone: the
            // open this scope asked for after the detach follows.
            JobStreamed::Opened { epoch, .. } if epoch != self.job_link.epoch() => {
                if matches!(self.jobs, Jobs::Opening { epoch: asked } if epoch >= asked) {
                    self.jobs = Jobs::Closed;
                    self.job_link.close_soon();
                    if self.found.backup && !self.jobs_yield() {
                        self.jobs_open_at = Some(Instant::now());
                    }
                }
            }
            JobStreamed::Opened { .. } if self.jobs_yield() || self.backup_denied => {
                // An account scope attached while this link was opening, or
                // backup jobs were permanently denied for this scope: close
                // the link so it does not linger.
                self.jobs = Jobs::Closed;
                self.jobs_open_at = None;
                self.job_link.close_soon();
            }
            JobStreamed::Opened { resync, .. } => self.job_stream_opened(resync),
            JobStreamed::Row { body, .. } => {
                let translated = self.translator.backup_job_row(&body);
                self.request_reads(translated.follow);
                self.emit(translated.events);
            }
            JobStreamed::Ended(end) => {
                self.jobs = Jobs::Closed;
                self.job_link.close_soon();
                if self.link != Link::Live || !self.found.backup || self.jobs_yield() {
                    return;
                }
                let now = Instant::now();
                self.jobs_open_at = match end {
                    StreamEnd::Lagged { .. }
                    | StreamEnd::Dropped
                    | StreamEnd::ResyncRequired
                    | StreamEnd::NotOpen => Some(now),
                    // The daemon-scoped job stream closed by a lock is tried
                    // again after the backoff, as when a lock refuses it.
                    StreamEnd::Lost(_) | StreamEnd::AppLocked | StreamEnd::Terminated { .. } => {
                        Some(now + self.config.reconnect_backoff)
                    }
                    StreamEnd::Unsupported(_) => None,
                };
            }
        }
    }

    /// The job stream is a second connection. When the request connection
    /// is already down, a late `Opened` (the job link connected as the
    /// daemon went away) must not report `Connected`: that overwrote
    /// `Disconnected` and left the account "connected" to a dead daemon.
    /// Re-attach instead; the request connection's observer reports live
    /// when that connection actually is.
    fn job_stream_opened(&mut self, resync: bool) {
        if self.transport_disconnected {
            if self.scope.account().is_some() && self.link == Link::Live {
                self.observe_connection();
                self.spawn_attach(false);
            }
        } else {
            self.connection_status(ramflux_desktop_core::SourceStatus::Connected);
        }
        self.jobs = Jobs::Open;
        self.refresh_daemon();
        if resync {
            // The daemon holds nothing up to the cursor followed: it
            // restarted, and the jobs it ran are gone with it. The
            // listing below settles those reported as running.
            self.translator.backup_stream_resynced();
        }
        // Whatever changed while the stream was not open. Skip during the
        // initial `Fetch::BackupJobs` probe (before `found.backup` is set) so
        // opening the attended link for that probe does not queue a duplicate read.
        if self.found.backup && !self.backup_denied {
            self.request_reads(vec![Fetch::BackupJobs]);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc as std_mpsc;

    use super::*;
    use crate::bridge::scope::build;
    use crate::bus::client::ConnectionState;
    use crate::config::SdkConfig;
    use crate::translate::Scope;
    use ramflux_desktop_core::{AccountId, DomainEvent, SourceStatus};

    /// A daemon scope that found the job API and is live, its link being
    /// opened (asked for at the link's current close count). Nothing
    /// connects: the notices are fed by hand, in the order under test.
    fn opening_daemon_scope() -> (Task, std_mpsc::Receiver<crate::bridge::Delivery>) {
        let (outbox, deliveries) = std_mpsc::channel();
        let (mut task, _inbox) =
            build(SdkConfig::new("/nonexistent/rfd.sock"), Scope::Daemon, outbox, ceremonies());
        task.link = Link::Live;
        task.found.backup = true;
        task.jobs = Jobs::Opening { epoch: task.job_link.epoch() };
        (task, deliveries)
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
    fn a_notice_from_before_an_attach_and_detach_never_marks_the_link_open() {
        runtime().block_on(async {
            let (mut task, _deliveries) = opening_daemon_scope();
            // An account attaches and detaches while the open is in flight;
            // the scope handled both before the open's notice arrives.
            task.accounts_live(true);
            task.accounts_live(false);
            assert!(task.jobs_open_at.is_some(), "the last detach asks for a new open");
            task.on_jobs(JobStreamed::Opened { resync: false, epoch: 0 });
            assert_eq!(task.jobs, Jobs::Closed, "the notice is about a connection that closed");
            assert!(
                task.jobs_open_at.is_some(),
                "and the open asked for after the detach stays due"
            );
        });
    }

    #[test]
    fn a_discarded_notice_of_the_open_being_waited_for_schedules_a_reopen() {
        runtime().block_on(async {
            let (mut task, _deliveries) = opening_daemon_scope();
            // A job request lost its connection: the link was closed from
            // under the open in flight.
            task.job_link.close_soon();
            assert_eq!(task.jobs_open_at, None);
            task.on_jobs(JobStreamed::Opened { resync: false, epoch: 0 });
            assert_eq!(task.jobs, Jobs::Closed);
            assert!(task.jobs_open_at.is_some(), "nothing else reports that open: reopen");
        });
    }

    #[test]
    fn a_job_stream_open_does_not_clear_a_lost_request_connection() {
        runtime().block_on(async {
            let (outbox, deliveries) = std_mpsc::channel();
            let (mut task, _inbox) = build(
                SdkConfig::new("/nonexistent/rfd.sock"),
                Scope::Account(AccountId::new("acct-main")),
                outbox,
                ceremonies(),
            );
            task.link = Link::Live;
            task.found.backup = true;
            task.jobs = Jobs::Opening { epoch: task.job_link.epoch() };
            task.connection_changed(ConnectionState { generation: 0, connected: false });
            let lost: Vec<_> = deliveries.try_iter().map(|d| d.event).collect();
            assert!(
                lost.iter().any(|e| matches!(
                    e,
                    DomainEvent::SourceStatusChanged(SourceStatus::Disconnected)
                )),
                "the request connection reported down: {lost:?}"
            );
            task.on_jobs(JobStreamed::Opened { resync: false, epoch: task.job_link.epoch() });
            let after: Vec<_> = deliveries.try_iter().map(|d| d.event).collect();
            assert!(
                !after.iter().any(|e| matches!(
                    e,
                    DomainEvent::SourceStatusChanged(SourceStatus::Connected)
                )),
                "a late job-stream open does not claim the request connection live: {after:?}"
            );
            assert_eq!(task.jobs, Jobs::Open);
            assert!(task.transport_disconnected);
        });
    }
}
