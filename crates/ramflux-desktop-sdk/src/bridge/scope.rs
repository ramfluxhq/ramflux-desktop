// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! One scope's task: snapshot, live events, effects and reconnects.
//!
//! The task is the single owner of its translator. Requests run as spawned
//! futures on the scope's multiplexed connection and report back through an
//! internal channel, so several requests of one scope are in flight at once
//! on one connection while translation stays sequential and deterministic (a
//! snapshot is translated in its fixed read order, whatever order the
//! answers arrive in). Every request ends by its deadline, so no effect or
//! read stays pending: a missed deadline is a `Timeout` failure.
//!
//! A listing is a snapshot of the daemon at the time it was read, and
//! answers on the shared connection arrive as they finish: an older listing
//! can arrive after a newer one. Each listing's first page is numbered when
//! it is sent, and an answer older than the listing last applied is dropped,
//! so a listing never undoes a newer one (a conversation just started and
//! listed is not removed by a listing read before the start).
//!
//! Lifecycle: attach, then snapshot. Local account status establishes
//! readiness before unrelated snapshot reads finish. After the snapshot,
//! an account follows the daemon's event stream from its cursor (see
//! [`super::live`]). Actions, account state events and stream opens refresh
//! the daemon status and account list. A lost connection reports
//! `Disconnected`; ordinary EOF on the daemon scope enters lost-state backoff
//! and independently re-snapshots, including nodes, after reconnect.

#[cfg(test)]
use std::sync::mpsc as std_mpsc;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ramflux_desktop_core::{
    AgentCreationState, ContextId, DomainEvent, Effect, MomentId, SchemaGate, SourceStatus,
};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::Instant;

use super::gate::{self, Admit, Gate};
use super::live::{SyncState, last_page};
use super::read_recovery::MAX_READS;
use super::{Delivery, now};
use crate::bus::BusError;
use crate::bus::client::BusClient;
use crate::bus::jobs::{JobLink, JobStreamed};
use crate::bus::stream::Streamed;
use crate::capabilities;
use crate::config::SdkConfig;
use crate::cursor::CursorStore;
use crate::pins::PinStore;
use crate::plan::fetch::{Fetch, Paged};
use crate::translate::{Scope, Translator};

/// What the bridge forwards to a scope.
pub(crate) enum ScopeCommand {
    /// Perform an effect.
    Effect(Box<Effect>),
    /// The user looks at a context.
    Focus(Option<ContextId>),
    /// A view needs these messages' bodies again.
    Bodies(Vec<MomentId>),
    /// A view reached the oldest message shown of a context.
    Older(ContextId),
    /// An object fetch failed, through the media test seam.
    #[cfg(feature = "test-support")]
    MediaFailed(String, crate::bus::BusError),
    /// Typed v1 updates, through the projection test seam.
    #[cfg(feature = "test-support")]
    Generated(Vec<ramflux_protocol::message::MessageUpdate>),
    /// Reads the daemon status again for the schema gate (tests).
    #[cfg(feature = "test-support")]
    RecheckSchema,
    /// Reports what the gate holds (tests).
    #[cfg(feature = "test-support")]
    GateProbe(std::sync::mpsc::Sender<GateProbe>),
    /// The audio driver needs a call's PCM transport pipe.
    CallTransport(
        ramflux_desktop_core::CallId,
        crate::completion::CompletionSender<super::TransportAnswer>,
    ),
    /// The video driver needs a call's H.264 AVCC video transport pipe.
    CallVideoTransport(
        ramflux_desktop_core::CallId,
        crate::completion::CompletionSender<super::VideoTransportAnswer>,
    ),
    /// Daemon scope only: whether an account scope is attached (its own
    /// link follows the backup jobs then, so the daemon scope's closes).
    AccountsLive(bool),
    RefreshDaemon,
    RefreshDaemonWithNodes,
    ConnectionStatus(SourceStatus),
    /// Account scope only: initial or daemon-observed networking state from
    /// `account.list` (`account_details[*].networking`).
    SeedNetworking(bool),
    /// The host woke from sleep: reset backoff timers and probe live links.
    SystemWoke,
}

/// Cap for exponential reconnect and lost-stream retries (`1s -> 2s -> 4s -> 8s -> 16s -> 30s`).
pub(super) const RECONNECT_BACKOFF_CAP: Duration = Duration::from_secs(30);

/// Cap for exponential retries when the daemon reports stream unsupported.
pub(super) const UNSUPPORTED_BACKOFF_CAP: Duration = Duration::from_secs(60);

/// Capped exponential backoff with deterministic bounded jitter (up to +12.5%
/// of the raw exponential delay, capped at `cap`). Pass `jitter_seed == 0` for
/// exact unjittered delays.
pub(super) fn exponential_backoff(
    base: Duration,
    streak: u32,
    cap: Duration,
    jitter_seed: u64,
) -> Duration {
    let shift = streak.min(6);
    let cap = cap.max(base);
    let raw = base.saturating_mul(1_u32 << shift).min(cap);
    let jitter_max_ms = raw.as_millis() / 8;
    let jitter_ms = if jitter_seed == 0 || jitter_max_ms == 0 {
        0
    } else {
        let mixed = jitter_seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(27);
        u64::try_from(u128::from(mixed) % (jitter_max_ms + 1)).unwrap_or(0)
    };
    raw.saturating_add(Duration::from_millis(jitter_ms)).min(cap)
}

/// What the schema gate holds, for tests.
#[cfg(feature = "test-support")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateProbe {
    /// The connection epoch.
    pub epoch: u64,
    /// The verdict.
    pub gate: SchemaGate,
    /// Message-class reads waiting.
    pub queued: usize,
    /// Cached message plaintexts in the translator.
    pub plaintext: usize,
}

/// Where a scope's ceremonies hand the recovery phrase and count it.
pub(crate) struct Ceremonies {
    pub(crate) phrases: crate::completion::CompletionSender<super::Handoff>,
    pub(crate) audit: Arc<super::PhraseAudit>,
}

/// A read's answer, with the listing number of a first page.
pub(super) type Read = (Fetch, Option<u64>, Result<Value, BusError>);

/// Which read attempt, in which gate epoch, produced a completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp {
    pub(super) epoch: u64,
    pub(super) attempt: u64,
}

/// Everything that reaches the scope's inbox. A completion of a read carries
/// the [`Stamp`] it was dispatched under; [`Internal::stamp`] is exhaustive,
/// so a new variant must say whether it is a read, and the one check in
/// `Task::internal` drops a superseded read before any bookkeeping,
/// translation or lock.
pub(super) enum Internal {
    /// A batch of snapshot reads.
    Snapshot(Stamp, Vec<Read>),
    /// The daemon's schema status for the gate, with the generation of the
    /// connection it travelled on.
    SchemaAnswer {
        stamp: Stamp,
        generation: u64,
        result: Result<Value, BusError>,
    },
    /// A single read's completion.
    FetchedAt {
        stamp: Stamp,
        read: Read,
    },
    /// Marks where a new gate epoch began in this channel: whatever was
    /// queued before it belongs to an older epoch.
    EpochStart,
    /// The request connection was opened (or found open) for an attach or a
    /// wake; it decides nothing by itself.
    Attached {
        snapshot: bool,
        result: Result<u64, BusError>,
    },
    SendDone {
        id: String,
        result: Result<Value, BusError>,
    },
    EffectDone {
        method: String,
        body: Value,
        /// The account the request's header named, if it named one.
        named: Option<ramflux_desktop_core::AccountId>,
        /// The retry key the request frame carried, when present.
        operation_id: Option<String>,
        result: Result<Value, BusError>,
        refresh: Vec<Fetch>,
        /// The attended gate a configure held; released once the answer is handled.
        code_arm: Option<crate::bus::attended::ArmGuard>,
    },
    /// A read mark completed (or was refused by the daemon).
    ReadDone {
        context: ContextId,
        message_id: String,
        result: Result<(), BusError>,
    },
    /// What a creation or recovery step came to.
    Custody(super::custody::Outcome),
    /// What a running attachment job reported.
    Media(super::media::Note),
}

impl Internal {
    /// The stamp of a read's completion; `None` for what is not a read.
    fn stamp(&self) -> Option<Stamp> {
        match self {
            Self::Snapshot(stamp, _)
            | Self::SchemaAnswer { stamp, .. }
            | Self::FetchedAt { stamp, .. } => Some(*stamp),
            // Not reads: an attach wake (guarded by `attach_pending`), the
            // epoch marker, and answers to sends, effects and
            // custody ceremonies, each keyed by its own record. Reads that
            // an effect asks for are spawned when it is handled, under the
            // stamp then current.
            Self::Attached { .. }
            | Self::EpochStart
            | Self::SendDone { .. }
            | Self::EffectDone { .. }
            | Self::ReadDone { .. }
            | Self::Custody(_)
            | Self::Media(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Link {
    Attaching,
    Live,
    Lost,
    Locked,
}

pub(super) struct Task {
    pub(super) sends: BTreeMap<String, super::sends::PendingSend>,
    pub(super) accepted_sends: BTreeMap<String, super::sends::AcceptedSend>,
    pub(super) config: SdkConfig,
    pub(super) scope: Scope,
    pub(super) client: BusClient,
    pub(super) translator: Translator,
    pub(super) pins: PinStore,
    /// The agent creations in flight (also kept in the settings file), by
    /// request id.
    creations: BTreeMap<String, ramflux_desktop_core::AgentCreation>,
    /// The persisted creations were handed to the store.
    creations_restored: bool,
    pub(super) outbox: crate::completion::CompletionSender<Delivery>,
    pub(super) internal: mpsc::UnboundedSender<Internal>,
    pub(super) streamed: mpsc::UnboundedSender<Streamed>,
    pub(super) cursors: CursorStore,
    pub(super) sync: SyncState,
    pub(super) link: Link,
    pub(super) daemon_refresh: Option<mpsc::UnboundedSender<super::DaemonNotice>>,
    /// Per-fetch bounded recovery and cancellable reads.
    pub(super) read_recovery: super::read_recovery::ReadRecovery,
    snapshot_task: Option<tokio::task::AbortHandle>,
    /// The username claim running in this scope (aborted with the scope or
    /// the account's lock: its state is cleared with it).
    pub(super) claim_job: Option<tokio::task::AbortHandle>,
    /// The `@name` lookup still running, if any (aborted with the claim).
    pub(super) resolve_job: Option<tokio::task::AbortHandle>,
    /// The schema gate of this connection (account scopes).
    pub(super) gate: Gate,
    /// What the store was last told of the gate.
    gate_told: (SchemaGate, Option<i64>),
    /// When a failed status read is repeated.
    gate_retry_at: Option<Instant>,
    /// When the app lock is read again on the bridge's own account.
    pub(super) app_lock_watch: super::app_lock::AppLockWatch,
    /// The account code the window was asked for, and the configure it serves.
    pub(super) app_lock_code: super::app_lock::AppLockCode,
    /// The request-connection generation the current epoch's status was
    /// read on; a newer generation starts a new epoch.
    gate_connection: Option<u64>,
    /// Whether a `SchemaStatus` RPC for the current `(epoch, read_attempt)` is
    /// already in flight (prevents duplicate `daemon.status` calls on resync).
    schema_status_in_flight: bool,
    /// Epoch markers not yet seen in the internal channel: while any is
    /// pending, a completion is an older epoch's.
    pending_markers: u32,
    /// Snapshot batches of this epoch still in flight.
    pub(super) batch_pending: u32,
    /// Priority 2 (deferred secondary wave) snapshot reads held until Priority 1
    /// critical path reads complete (or the gate settles non-open).
    pub(super) deferred_snapshot: Vec<Fetch>,
    /// The creation requests whose `agent.operation.get` is in flight: a
    /// new read of one waits for the answer to the previous one.
    pub(super) operations_in_flight: super::effects::ReadsInFlight,
    /// The card runtime calls: one at a time, in the order the user made them.
    pub(super) card_calls: super::effects::CardCalls,
    /// Numbers the current read attempt: every cancellation (a new epoch, a
    /// retry in the same epoch, a lost link) starts a new one, and a batch
    /// completion of an earlier attempt is dropped before any bookkeeping,
    /// whatever its epoch.
    read_attempt: u64,
    /// The newest request-connection generation a recovery has been run for.
    /// Recovery is a pure function of the client's monotonic generation
    /// counter: whenever the counter is ahead of this, `recover_connection`
    /// runs (once) and takes the generation it observed. Notifications only
    /// wake that check; they never decide.
    recovered_generation: u64,
    /// A snapshot has asked for a connection and no recovery has run since
    /// (cleared by every recovery, whichever handler ran it).
    pub(super) attach_pending: bool,
    /// The generation of every recovery run, in order (tests).
    #[cfg(any(test, feature = "test-support"))]
    pub(super) recoveries: Vec<u64>,
    /// Message-class reads sent while the pipeline was not clear (tests).
    #[cfg(any(test, feature = "test-support"))]
    pub(super) guard_violations: u32,
    pub(super) reconnect_at: Instant,
    /// Consecutive `Link::Lost` retries since the last live connection or wake.
    pub(super) reconnect_streak: u32,
    pub(super) alive: bool,
    /// Numbers listings' first pages in the order they are sent.
    pub(super) listings_sent: Arc<AtomicU64>,
    /// The number of the listing last applied, per list.
    pub(super) listing_applied: BTreeMap<Paged, u64>,
    /// Authenticated renames shown in conversations (account scope).
    pub(super) renames: Option<crate::renames::RenameStore>,
    /// Which person's account custodies each AI participant this desktop
    /// made (remembered across restarts).
    /// The daemon answered `call.list` (it has the call API, and calls are
    /// not turned off in the settings; until then the call methods are
    /// declared unsupported), whether it refused `contact.requests.list`
    /// as an unknown method (then the request methods are), and whether it
    /// answered `account.backup.jobs` (the full backup job API; until then
    /// the backup methods are declared unsupported). Only an unknown method
    /// says an API is missing; other refusals are read failures.
    pub(super) found: capabilities::Found,
    /// The daemon refused `account.backup.jobs` with `CapabilityDenied` on
    /// this scope (for example, a secondary device); skip re-polling backup
    /// jobs on subsequent snapshots and resyncs.
    pub(super) backup_denied: bool,
    /// The attended connection with the daemon-level job stream; the job
    /// requests are sent on it.
    pub(super) job_link: JobLink,
    /// Where the job link is, and when to open it.
    pub(super) jobs: super::jobs::Jobs,
    pub(super) jobs_open_at: Option<Instant>,
    /// Daemon scope: an account scope is attached, which follows the jobs
    /// itself; this scope's link stays closed meanwhile.
    pub(super) accounts_live: bool,
    /// The creation and recovery ceremonies of this scope, each on a
    /// connection of its own.
    pub(super) custody: super::custody::Custody,
    /// Revision of the newest applied networking event.
    pub(super) networking_revision: u64,
    /// The request connection reported down and has not reported live since.
    pub(super) transport_disconnected: bool,
    pub(super) ceremonies: Ceremonies,
    /// Stop flags for live `call.transport.*` PCM pumps on this scope.
    pub(super) call_transports:
        BTreeMap<ramflux_desktop_core::CallId, Arc<std::sync::atomic::AtomicBool>>,
    /// Stop flags for live `call.transport.video_*` pumps on this scope.
    pub(super) call_video_transports:
        BTreeMap<ramflux_desktop_core::CallId, Arc<std::sync::atomic::AtomicBool>>,
    /// The running attachment jobs.
    pub(super) media_jobs: super::media::MediaJobs,
    /// Monotonic floor for locally originated outgoing moment timestamps so
    /// sub-millisecond message bursts never tie on `(order: None, at)` and sort
    /// by random `desk-msg-*` ids instead of FIFO send order.
    pub(super) last_outgoing_at: ramflux_desktop_core::Timestamp,
    /// FIFO chain ensuring rapid burst `conversation.send` calls hit the
    /// daemon socket in exact user send order rather than tokio spawn race order.
    pub(super) send_tail: Option<tokio::sync::oneshot::Receiver<()>>,
}

/// Whether a `Fetch::BackupJobs` refusal means the daemon lacks the backup job
/// API or permanently denies it for this scope (e.g. a secondary or non-human
/// account).
fn is_backup_unsupported(error: &BusError) -> bool {
    error.is_unknown_method()
        || matches!(
            error,
            BusError::Daemon { code, message, reason_code, .. }
                if code == "CapabilityDenied"
                    || reason_code.as_deref() == Some("daemon_scope_jobs_only")
                    || message.contains("daemon_scope_jobs_only")
        )
}

/// Sends one read; a listing's first page gets the next listing number
/// just before it is sent. `Fetch::BackupJobs` travels on the attended
/// [`JobLink`] because core `authorize_backup` requires `attended_frontend: true`.
async fn read(
    client: &BusClient,
    job_link: &JobLink,
    fetch: Fetch,
    account: Option<&str>,
    sent: &AtomicU64,
    revision: u64,
) -> Read {
    let request = fetch.request(account);
    let number = if matches!(fetch, Fetch::AccountStatus(_)) {
        Some(revision)
    } else {
        matches!(fetch, Fetch::Page(_, None)).then(|| sent.fetch_add(1, Ordering::SeqCst))
    };
    let result = if matches!(fetch, Fetch::BackupJobs) {
        job_link.call(&request).await
    } else {
        client.call(&request).await
    };
    (fetch, number, result)
}

/// What a scope's task listens to besides its commands.
pub(super) struct Inbox {
    pub(super) internal: mpsc::UnboundedReceiver<Internal>,
    pub(super) connection_states: mpsc::UnboundedReceiver<crate::bus::client::ConnectionState>,
    pub(super) lock_events: mpsc::UnboundedReceiver<crate::bus::client::AppLockEvent>,
    pub(super) code_requests: mpsc::UnboundedReceiver<crate::bus::attended::CodeRequest>,
    pub(super) streamed: mpsc::UnboundedReceiver<Streamed>,
    pub(super) jobs: mpsc::UnboundedReceiver<JobStreamed>,
}

/// A scope's task, not started, with what it listens to.
pub(super) fn build(
    config: SdkConfig,
    scope: Scope,
    outbox: impl Into<crate::completion::CompletionSender<Delivery>>,
    ceremonies: Ceremonies,
) -> (Task, Inbox) {
    let outbox = outbox.into();
    let (internal, internal_rx) = mpsc::unbounded_channel();
    let (connection_states, connection_rx) = mpsc::unbounded_channel();
    let (lock_events, lock_events_rx) = mpsc::unbounded_channel();
    let (code_requests, code_requests_rx) = mpsc::unbounded_channel();
    let (streamed, streamed_rx) = mpsc::unbounded_channel();
    let (jobs_out, jobs_rx) = mpsc::unbounded_channel::<JobStreamed>();
    let socket = config.socket_path.to_string_lossy().into_owned();
    let cursors = CursorStore::new(config.settings_path.clone(), socket.clone());
    let cursor = scope.account().and_then(|account| cursors.load(account));
    let client = BusClient::with_status(
        config.socket_path.clone(),
        config.connect_timeout,
        config.deadlines,
        Some(connection_states),
        Some(lock_events),
        Some(crate::bus::attended::CodeGate::new(code_requests)),
    );
    let job_link = JobLink::new(
        config.socket_path.clone(),
        config.connect_timeout,
        config.deadlines,
        jobs_out,
    );
    let start = Instant::now();
    let pins = PinStore::new(config.settings_path.clone());
    let mut translator = Translator::new(scope.clone(), socket.clone());
    translator.set_inline_thumbnails(config.inline_thumbnails);
    if let Some(account) = scope.account() {
        translator.set_media_folder(super::media::media_folder(&config, account.as_str()));
    }
    if let Some(recorded) = scope.account().and_then(|account| pins.load(account)) {
        translator.set_pins(recorded);
    }
    let renames = scope.account().map(|account| {
        crate::renames::RenameStore::new(
            config.settings_path.clone(),
            socket.clone(),
            account.clone(),
        )
    });
    if let Some(renames) = &renames {
        translator.restore_renames(renames.records());
    }
    let reconnect_backoff = config.reconnect_backoff;
    let gate = Gate::new(scope.account().is_some(), config.schema_support);
    if gate.enabled() {
        // Fail closed from the start: before any connection has been checked
        // the gate is unresolved and the wire refuses message-class traffic.
        client.approval().enforce();
    }
    let task = Task {
        gate,
        gate_told: (SchemaGate::Open, None),
        gate_retry_at: None,
        app_lock_watch: super::app_lock::AppLockWatch::default(),
        app_lock_code: super::app_lock::AppLockCode::default(),
        gate_connection: None,
        schema_status_in_flight: false,
        pending_markers: 0,
        batch_pending: 0,
        deferred_snapshot: Vec::new(),
        operations_in_flight: super::effects::ReadsInFlight::default(),
        card_calls: super::effects::CardCalls::default(),
        read_attempt: 0,
        recovered_generation: 0,
        #[cfg(any(test, feature = "test-support"))]
        recoveries: Vec::new(),
        attach_pending: false,
        #[cfg(any(test, feature = "test-support"))]
        guard_violations: 0,
        translator,
        creations: scope
            .account()
            .map(|account| pins.creations(account))
            .unwrap_or_default()
            .into_iter()
            .map(|creation| (creation.request_id.clone(), creation))
            .collect(),
        creations_restored: false,
        last_outgoing_at: ramflux_desktop_core::Timestamp(0),
        send_tail: None,
        pins,
        config,
        scope,
        client,
        outbox,
        internal,
        streamed,
        cursors,
        sync: SyncState::new(cursor),
        link: Link::Attaching,
        daemon_refresh: None,
        read_recovery: super::read_recovery::ReadRecovery::default(),
        snapshot_task: None,
        claim_job: None,
        resolve_job: None,
        reconnect_at: start,
        reconnect_streak: 0,
        alive: true,
        listings_sent: Arc::new(AtomicU64::new(0)),
        listing_applied: BTreeMap::new(),
        renames,
        found: capabilities::Found::default(),
        backup_denied: false,
        job_link,
        jobs: super::jobs::Jobs::Closed,
        jobs_open_at: None,
        accounts_live: false,
        custody: super::custody::Custody::new(),
        media_jobs: {
            let mut jobs = super::media::MediaJobs::default();
            if reconnect_backoff < jobs.timing.authority {
                jobs.timing.authority = reconnect_backoff;
            }
            jobs
        },
        sends: BTreeMap::new(),
        accepted_sends: BTreeMap::new(),
        networking_revision: 0,
        transport_disconnected: false,
        ceremonies,
        call_transports: BTreeMap::new(),
        call_video_transports: BTreeMap::new(),
    };
    (
        task,
        Inbox {
            internal: internal_rx,
            connection_states: connection_rx,
            lock_events: lock_events_rx,
            code_requests: code_requests_rx,
            streamed: streamed_rx,
            jobs: jobs_rx,
        },
    )
}

/// Runs one scope until its command channel closes or its source is gone.
pub(crate) async fn run(
    config: SdkConfig,
    scope: Scope,
    outbox: crate::completion::CompletionSender<Delivery>,
    ceremonies: Ceremonies,
    mut commands: mpsc::UnboundedReceiver<ScopeCommand>,
    daemon_refresh: mpsc::UnboundedSender<super::DaemonNotice>,
) {
    let (mut task, inbox) = build(config, scope, outbox, ceremonies);
    task.daemon_refresh = Some(daemon_refresh);
    // The account session opened: the daemon session lists the accounts
    // again (it may have listed them before this account was open).
    if task.scope.account().is_some() {
        task.refresh_daemon();
    }
    let Inbox {
        internal: mut internal_rx,
        connection_states: mut connection_rx,
        lock_events: mut lock_events_rx,
        code_requests: mut code_requests_rx,
        streamed: mut streamed_rx,
        jobs: mut jobs_rx,
    } = inbox;
    let declared = capabilities::capabilities(capabilities::Found::default());
    task.emit(vec![DomainEvent::CapabilitiesUpdated(declared)]);
    task.show_sync(true);
    task.snapshot();
    while task.alive {
        let wake = task.next_wake();
        tokio::select! {
            command = commands.recv() => match command {
                Some(command) => task.command(command),
                None => break,
            },
            Some(internal) = internal_rx.recv() => task.internal(internal),
            Some(status) = connection_rx.recv() => task.connection_changed(status),
            Some(event) = lock_events_rx.recv() => {
                if event.method == crate::bus::client::SESSION_CHANGED {
                    task.session_changed(event.account.as_deref(), &event.body);
                } else {
                    task.app_lock_changed(event.account.as_deref(), &event.body);
                }
            }
            Some(request) = code_requests_rx.recv() => task.code_requested(request),
            Some(jobs) = jobs_rx.recv() => task.on_jobs(jobs),
            Some(streamed) = streamed_rx.recv() => {
                task.on_streamed(streamed);
                // Apply what else has arrived before the reads it calls for
                // start, so a burst (a replay) is coalesced.
                while task.alive {
                    let Ok(streamed) = streamed_rx.try_recv() else { break };
                    task.on_streamed(streamed);
                }
            }
            () = tokio::time::sleep_until(wake) => task.tick(),
        }
    }
    // A delivery that failed (the source is gone) ends the loop above before
    // the commands the source sent last may have been read, or even
    // forwarded: the bridge forwards them in order, before the detach that
    // closes this channel. The card disposes among them are still sent;
    // everything else is dropped with the scope.
    while let Some(command) = commands.recv().await {
        if let ScopeCommand::Effect(effect) = command
            && effect.method() == Some(ramflux_desktop_core::methods::CARD_SESSION_DISPOSE)
        {
            task.effect(*effect);
        }
    }
    // The account's card sessions released just before the source went
    // away are still disposed.
    task.flush_card_disposes();
}

impl Drop for Task {
    fn drop(&mut self) {
        // The account's scope ends: its media jobs stop with it.
        self.close_media();
        self.cancel_reads();
        // The claim job is not left running past its account's scope, and
        // the username state it showed is cleared with the scope.
        self.cancel_username_claim();
        if let Some(account) = self.scope.account().cloned() {
            self.emit(crate::translate::username::account_cleared(&account));
        }
        self.save_cursor(true);
        self.sync.stop();
    }
}

impl Task {
    pub(super) fn account(&self) -> Option<String> {
        self.scope.account().map(ToString::to_string)
    }

    /// Delivers events; returns whether there were any.
    pub(super) fn emit(&mut self, mut events: Vec<DomainEvent>) -> bool {
        // A reply dispatched before EOF cannot make the closed connection live.
        if self.transport_disconnected {
            events.retain(|event| {
                !matches!(event, DomainEvent::SourceStatusChanged(SourceStatus::Connected))
            });
        }
        if let Some(id) = self.scope.account() {
            events.extend(Self::networking_failures(&events, id));
        }
        let mut own_networking_live: Option<bool> = None;
        for event in &events {
            if let DomainEvent::CallUpserted(call) = event
                && call.state.is_ended()
            {
                self.stop_call_transport(&call.id);
            }
            if let DomainEvent::AccountUpdated(account) = event
                && let Some(live) = crate::translate::account::explicit_networking(account)
            {
                if self.scope.account().is_some_and(|own| *own == account.id) {
                    own_networking_live = Some(live);
                } else if self.scope == Scope::Daemon
                    && let Some(tx) = &self.daemon_refresh
                {
                    let _ = tx.send(super::DaemonNotice::AccountNetworking {
                        account: account.id.clone(),
                        live,
                    });
                }
            }
        }
        self.persist_creations(&events);
        let any = !events.is_empty();
        let at = now();
        for event in events {
            if self.outbox.send(Delivery { at, event }).is_err() {
                self.alive = false;
                break;
            }
        }
        if let Some(live) = own_networking_live
            && self.media_jobs.node_live != live
        {
            self.media_networking(live);
        }
        if self.alive && self.scope.account().is_some() {
            for job in self.translator.take_voice_precaches() {
                self.enqueue_auto_precache(job);
            }
        }
        any
    }

    pub(super) fn networking_failures(
        events: &[DomainEvent],
        id: &ramflux_desktop_core::AccountId,
    ) -> Vec<DomainEvent> {
        events
            .iter()
            .filter_map(|event| {
                let DomainEvent::EffectFailed(failure) = event else {
                    return None;
                };
                let ramflux_desktop_core::FailureCode::Daemon(code) = &failure.code else {
                    return None;
                };
                matches!(
                    code.as_str(),
                    "CustodyForkFenced"
                        | "AuthorityUnavailable"
                        | "OperationReconciliationRequired"
                )
                .then(|| DomainEvent::AccountNetworkingFailed {
                    account_id: id.clone(),
                    code: failure.code.clone(),
                })
            })
            .collect()
    }

    pub(super) fn refresh_daemon(&mut self) {
        if self.scope == Scope::Daemon {
            self.spawn_fetches(vec![Fetch::DaemonStatus, Fetch::AccountList]);
        } else if let Some(tx) = &self.daemon_refresh {
            let _ = tx.send(super::DaemonNotice::Refresh);
        }
    }

    pub(super) fn refresh_daemon_with_nodes(&mut self) {
        if self.scope == Scope::Daemon {
            self.spawn_fetches(vec![Fetch::DaemonStatus, Fetch::NodeList, Fetch::AccountList]);
        } else if let Some(tx) = &self.daemon_refresh {
            let _ = tx.send(super::DaemonNotice::Refresh);
        }
    }

    /// A fixture that never attaches: an open gate whose check is inert.
    #[cfg(test)]
    pub(super) fn open_gate_for_tests(&mut self) {
        self.gate.begin_epoch();
        let epoch = self.gate.epoch();
        let _ = self.gate.resolve(epoch, Ok(&serde_json::json!({ "schema_generation": 0 })));
        self.client.approval().approve_any();
        self.recovered_generation = u64::MAX;
    }

    /// Begins a connection epoch: the gate's approval is revoked, what it
    /// held is dropped, and the daemon is asked for its schema generation.
    pub(super) fn begin_gate_epoch(&mut self) {
        if !self.gate.enabled() {
            return;
        }
        self.client.approval().enforce();
        self.client.approval().revoke();
        let epoch = self.gate.begin_epoch();
        self.gate_retry_at = None;
        self.gate_connection = None;
        self.batch_pending = 0;
        // Everything queued in the channel before this marker is an older
        // epoch's: its completions are dropped untranslated.
        self.pending_markers += 1;
        let _ = self.internal.send(Internal::EpochStart);
        self.gate_changed();
        self.spawn_schema_status(epoch);
    }

    /// Reads the daemon status for the gate of `epoch`, remembering which
    /// connection carried it.
    fn spawn_schema_status(&mut self, epoch: u64) {
        self.schema_status_in_flight = true;
        let (client, internal) = (self.client.clone(), self.internal.clone());
        let request = Fetch::SchemaStatus(epoch).request(None);
        let stamp = Stamp { epoch, attempt: self.read_attempt };
        tokio::spawn(async move {
            let (generation, result) = client.call_on_connection(&request).await;
            let _ = internal.send(Internal::SchemaAnswer { stamp, generation, result });
        });
    }

    /// Reads the daemon status again in this epoch; a different generation
    /// re-evaluates the gate.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn recheck_schema(&mut self) {
        if self.gate.enabled() && !matches!(self.link, Link::Locked | Link::Lost) {
            self.spawn_schema_status(self.gate.epoch());
        }
    }

    /// A status read for the gate came back.
    fn on_schema_status(&mut self, epoch: u64, generation: u64, result: &Result<Value, BusError>) {
        // An answer of an older epoch, or one that travelled on a connection
        // that is no longer the current one, decides nothing.
        if self.pending_markers > 0 || epoch != self.gate.epoch() {
            return;
        }
        self.schema_status_in_flight = false;
        if generation > 0 && generation != self.client.connections_opened() {
            // The connection changed under the status read (its answer or its
            // failure is the old connection's). It decides nothing: the
            // generation check recovers the newer connection on its own.
            return;
        }
        if generation > 0 {
            self.gate_connection = Some(generation);
        }
        let answer = result.as_ref().map_err(|_| ());
        if !self.gate.resolve(epoch, answer) {
            return;
        }
        if self.gate.verdict() == SchemaGate::Failed {
            self.gate_retry_at = Some(Instant::now() + self.config.reconnect_backoff);
        } else {
            self.gate_retry_at = None;
        }
        if self.gate.is_open() {
            // Messages may travel on this connection, and only on it.
            self.client.approval().approve(generation);
        } else {
            self.client.approval().revoke();
        }
        self.gate_changed();
        self.maybe_flush_deferred_snapshot();
    }

    /// Tells the store the gate's verdict when it changed; closing drops what
    /// was remembered of message content, opening releases what was held.
    fn gate_changed(&mut self) {
        if !self.gate.is_open() {
            self.client.approval().revoke();
        }
        let told = (self.gate.verdict(), self.gate.generation());
        if told == self.gate_told {
            return;
        }
        let was_open = self.gate_told.0.is_open();
        self.gate_told = told;
        if let Some(account) = self.scope.account().cloned() {
            self.emit(vec![DomainEvent::SchemaGateChanged {
                account_id: account,
                gate: told.0,
                generation: told.1,
            }]);
        }
        if was_open && !told.0.is_open() {
            self.translator.drop_message_state();
        } else if !was_open && told.0.is_open() {
            self.flush_gate();
        }
    }

    /// Sends what the gate held, in order, once it is open and the
    /// prerequisite reads (identities, devices, ...) that messages depend on
    /// are in. Called wherever either of those can become true.
    fn flush_gate(&mut self) {
        if !self.gate.pipeline_clear() {
            return;
        }
        let (queue, dropped) = self.gate.release();
        if !queue.is_empty() || dropped {
            self.run_release(queue, dropped);
        }
    }

    fn run_release(&mut self, queue: Vec<(Fetch, bool)>, dropped: bool) {
        let (batch, single): (Vec<_>, Vec<_>) = queue.into_iter().partition(|(_, batch)| *batch);
        self.run_batch(batch.into_iter().map(|(fetch, _)| fetch).collect());
        self.spawn_fetches(single.into_iter().map(|(fetch, _)| fetch).collect());
        if dropped {
            // Reads were dropped while closed (or their results rejected):
            // the messages are read again.
            let mut again: Vec<Fetch> =
                self.reads_for_snapshot().into_iter().filter(gate::is_message_read).collect();
            again.extend(self.translator.watched_reads());
            self.request_reads(again);
        }
    }

    /// Repeats a failed status read when its backoff is over.
    fn retry_gate(&mut self, now: Instant) {
        if self.gate_retry_at.is_some_and(|at| now >= at) {
            self.gate_retry_at = None;
            self.gate.retry();
            self.gate_changed();
            self.spawn_schema_status(self.gate.epoch());
        }
    }

    pub(super) fn connection_status(&mut self, status: SourceStatus) {
        // Initial readiness still comes from account.status, not a subscription.
        if status == SourceStatus::Connected && !self.transport_disconnected {
            return;
        }
        self.transport_disconnected = status == SourceStatus::Disconnected;
        if status == SourceStatus::Connected
            && self.scope.account().is_some()
            && self.link == Link::Live
        {
            // A recovered connection may be a new daemon with changed local
            // state even when its cursor is still valid. This only wakes the
            // generation check: the request connection is opened if it is
            // dead, and the counter, not this notification, decides.
            self.observe_connection();
            self.spawn_attach(false);
        }
        self.emit(vec![DomainEvent::SourceStatusChanged(status)]);
        if self.scope.account().is_some()
            && let Some(tx) = &self.daemon_refresh
        {
            let _ = tx.send(super::DaemonNotice::Status(status));
        }
    }

    pub(super) fn connection_changed(&mut self, status: crate::bus::client::ConnectionState) {
        self.observe_connection();
        if status.generation != self.client.connections_opened() {
            return;
        }
        if status.connected {
            if self.transport_disconnected {
                self.connection_status(SourceStatus::Connected);
            }
        } else {
            self.transport_disconnected = true;
            if self.scope == Scope::Daemon {
                // No account/job stream is required to recover the daemon.
                self.lost();
            } else {
                self.connection_status(SourceStatus::Disconnected);
            }
        }
    }

    fn next_wake(&self) -> Instant {
        let far =
            self.next_send_due().unwrap_or_else(|| Instant::now() + Duration::from_secs(3_600));
        let far = self.gate_retry_at.map_or(far, |at| far.min(at));
        let far = self.app_lock_watch.next_due(Instant::now()).map_or(far, |at| far.min(at));
        match self.link {
            Link::Lost => self.reconnect_at.min(far),
            Link::Live => {
                let mut wake = far;
                if let Some(open_at) = self.sync.open_at {
                    wake = wake.min(open_at);
                }
                if let Some(open_at) = self.jobs_open_at {
                    wake = wake.min(open_at);
                }
                if let Some(due) = self.read_recovery.next_due() {
                    wake = wake.min(due);
                }
                wake
            }
            Link::Attaching | Link::Locked => far,
        }
    }

    fn tick(&mut self) {
        self.observe_connection();
        self.retry_sends(false);
        let now = Instant::now();
        if !matches!(self.link, Link::Lost | Link::Locked) {
            self.retry_gate(now);
        }
        let app_lock_due = self.app_lock_watch.take_due(now, crate::clock::since_boot());
        match self.link {
            Link::Lost if now >= self.reconnect_at => self.snapshot(),
            Link::Live => {
                // Each account's lock is read by the session that observed its
                // deadline (the daemon session reads any account's lock).
                if !app_lock_due.is_empty() {
                    self.request_reads(app_lock_due.into_iter().map(Fetch::AppLock).collect());
                }
                if self.sync.open_at.is_some_and(|at| now >= at) {
                    self.open_stream();
                }
                if self.jobs_open_at.is_some_and(|at| now >= at) {
                    self.open_jobs();
                }
                let retries = self.read_recovery.due(now);
                self.spawn_reads(retries, false);
                self.send_reads();
            }
            _ => {}
        }
    }

    /// Splits the scope's snapshot reads into Priority 1 (first-screen
    /// critical path) and Priority 2 (deferred secondary wave).
    pub(super) fn snapshot_waves(&self) -> (Vec<Fetch>, Vec<Fetch>) {
        match &self.scope {
            Scope::Daemon => {
                let mut primary = Fetch::daemon_snapshot();
                // Jobs are the daemon's: a restore runs with no account open
                // (the entry page). The answer also says whether the daemon
                // has the full backup job API.
                if self.config.backup_api && !self.backup_denied && !self.jobs_yield() {
                    primary.push(Fetch::BackupJobs);
                }
                (primary, Vec::new())
            }
            Scope::Account(id) => {
                let mut primary = Fetch::account_snapshot_primary(id);
                // Calls and call records come back with Priority 1 so active
                // or ringing calls surface immediately; the answer also says
                // whether the daemon has the call API.
                if self.config.call_api {
                    primary.push(Fetch::Calls);
                }
                let mut secondary = Fetch::account_snapshot_secondary();
                // Jobs come back in Priority 2 so backup queries never stall
                // first-screen conversations; the answer also says whether the
                // daemon has the full backup job API.
                if self.config.backup_api && !self.backup_denied && !self.jobs_yield() {
                    secondary.push(Fetch::BackupJobs);
                }
                (primary, secondary)
            }
        }
    }

    pub(super) fn reads_for_snapshot(&self) -> Vec<Fetch> {
        let (mut primary, secondary) = self.snapshot_waves();
        primary.extend(secondary);
        primary
    }

    /// Launches deferred Priority 2 snapshot reads once Priority 1 critical
    /// batches finish (or once the schema gate resolves non-open so secondary
    /// non-message reads still converge).
    fn maybe_flush_deferred_snapshot(&mut self) {
        if self.deferred_snapshot.is_empty()
            || matches!(self.link, Link::Locked | Link::Lost)
            || self.batch_pending > 0
            || self.gate.prerequisites_pending()
        {
            return;
        }
        if self.gate.enabled() && self.gate.verdict() == SchemaGate::Unresolved {
            return;
        }
        let deferred = std::mem::take(&mut self.deferred_snapshot);
        self.spawn_fetches(deferred);
    }

    /// Whether the daemon has the call API, as its `call.list` answer
    /// says: the call methods are declared supported or not accordingly.
    fn calls_answered(&mut self, live: bool) {
        let found = capabilities::Found { calls: live, ..self.found };
        self.found_now(found);
    }

    /// Whether the daemon has contact requests, as its
    /// `contact.requests.list` answer says.
    fn requests_answered(&mut self, live: bool) {
        let found = capabilities::Found { requests_missing: !live, ..self.found };
        self.found_now(found);
    }

    fn found_now(&mut self, found: capabilities::Found) {
        if found != self.found {
            self.found = found;
            self.emit(vec![DomainEvent::CapabilitiesUpdated(capabilities::capabilities(found))]);
        }
    }

    /// Whether the daemon has the full backup job API, as its
    /// `account.backup.jobs` answer says.
    fn backup_answered(&mut self, live: bool) {
        let found = capabilities::Found { backup: live, ..self.found };
        self.found_now(found);
        self.jobs_found(live);
    }

    /// Attaches the scope: recovery for the generation observed now. A live
    /// connection is recovered at once; a dead one is opened first and the
    /// generation it gets is recovered by the check (or by `Attached`).
    fn snapshot(&mut self) {
        self.link = Link::Attaching;
        self.cancel_reads();
        if self.client.is_connected() {
            self.attach_live();
        } else {
            self.attach_pending = true;
            self.spawn_attach(true);
        }
    }

    /// The connection is open: a generation not yet recovered is recovered;
    /// one that already has been is not recovered again (that would be a
    /// second decision for it), its reads are only read again in its epoch.
    pub(super) fn attach_live(&mut self) {
        if self.gate.enabled() && self.client.connections_opened() <= self.recovered_generation {
            self.attach_pending = false;
            self.cancel_reads();
            self.batch_pending = 0;
            self.start_epoch_reads(false);
        } else {
            self.recover_connection();
        }
    }

    /// A resync on the connection already recovered: the snapshot is read
    /// again through the ordered pipeline in the open epoch. Nothing is
    /// cancelled (reads in flight on this connection stay valid, whatever
    /// context they were issued for), and the gate is not closed.
    pub(super) fn resync(&mut self) {
        if self.gate.enabled() && self.client.connections_opened() <= self.recovered_generation {
            self.start_epoch_reads(false);
        } else {
            self.recover_connection();
        }
    }

    /// Opens the request connection if it is dead; the answer only wakes
    /// the generation check (and finishes a snapshot's attach).
    pub(super) fn spawn_attach(&self, snapshot: bool) {
        let (client, internal) = (self.client.clone(), self.internal.clone());
        tokio::spawn(async move {
            let result = client.attach().await;
            let _ = internal.send(Internal::Attached { snapshot, result });
        });
    }

    /// The one recovery routine. It always takes the generation observed at
    /// its start: outstanding reads are cancelled, a new epoch asks the
    /// daemon for its schema, and the prerequisite reads run before the
    /// messages.
    pub(super) fn recover_connection(&mut self) {
        self.recovered_generation = self.client.connections_opened();
        #[cfg(any(test, feature = "test-support"))]
        self.recoveries.push(self.recovered_generation);
        self.attach_pending = false;
        self.cancel_reads();
        self.start_epoch_reads(true);
    }

    /// The generation check, run on entry to every handler and on every
    /// notification: a request connection newer than the last one recovered
    /// is recovered, whatever the state of any status or notification.
    /// Returns `true` when this call ran [`Self::recover_connection`].
    pub(super) fn observe_connection(&mut self) -> bool {
        if !self.gate.enabled() || matches!(self.link, Link::Locked | Link::Lost) {
            return false;
        }
        if self.client.connections_opened() > self.recovered_generation {
            self.recover_connection();
            return true;
        }
        false
    }

    /// A new epoch's reads: its status, the local account state at once, the
    /// Priority 1 non-message prerequisites as a batch, Priority 1 message-class
    /// reads held until the gate opens and that batch is in, and Priority 2
    /// secondary reads deferred until Priority 1 lands.
    fn start_epoch_reads(&mut self, new_epoch: bool) {
        if new_epoch {
            self.begin_gate_epoch();
        } else {
            // The same epoch reads again.
            if self.gate.enabled()
                && self.gate.verdict() == SchemaGate::Unresolved
                && !self.schema_status_in_flight
            {
                self.spawn_schema_status(self.gate.epoch());
            }
        }
        let (mut reads, secondary) = self.snapshot_waves();
        // Local unlocked state opens the workspace before unrelated lists finish.
        if let Some(account) = self.scope.account().cloned() {
            reads.retain(|fetch| !matches!(fetch, Fetch::AccountStatus(_)));
            self.spawn_fetches(vec![Fetch::AccountStatus(account)]);
        }
        reads.extend(self.translator.recovery_reads());
        self.deferred_snapshot = secondary;
        // Message-class reads wait for the schema gate and for the
        // prerequisite batch (held in its queue, in order, and read as a
        // batch of their own once both are done).
        // The barrier stands before any read is admitted, so this holds on
        // every path, including a retry on an already open gate.
        self.gate.set_prerequisites(true);
        reads.retain(|fetch| self.gate.admit(fetch, true) == Admit::Run);
        self.gate.set_prerequisites(!reads.is_empty());
        self.run_batch(reads);
        self.flush_gate();
        self.maybe_flush_deferred_snapshot();
    }

    /// Reads `reads` together; they are translated in this order.
    fn run_batch(&mut self, reads: Vec<Fetch>) {
        if reads.is_empty() {
            return;
        }
        let reserved = reads.clone();
        #[cfg(any(test, feature = "test-support"))]
        for fetch in &reads {
            if gate::is_message_read(fetch) && !self.gate.pipeline_clear() {
                self.guard_violations += 1;
            }
        }
        let stamp = self.stamp();
        self.batch_pending += 1;
        let client = self.client.clone();
        let job_link = self.job_link.clone();
        let account = self.account();
        let internal = self.internal.clone();
        let sent = self.listings_sent.clone();
        let revision = self.networking_revision;
        let task = tokio::spawn(async move {
            let mut set = JoinSet::new();
            for (index, fetch) in reads.into_iter().enumerate() {
                let (client, job_link, account, sent) =
                    (client.clone(), job_link.clone(), account.clone(), sent.clone());
                set.spawn(async move {
                    (
                        index,
                        read(&client, &job_link, fetch, account.as_deref(), &sent, revision).await,
                    )
                });
            }
            let mut results = Vec::new();
            while let Some(Ok(answer)) = set.join_next().await {
                results.push(answer);
            }
            results.sort_by_key(|(index, _)| *index);
            let results = results.into_iter().map(|(_, read)| read).collect();
            let _ = internal.send(Internal::Snapshot(stamp, results));
        });
        let handle = task.abort_handle();
        for fetch in reserved {
            self.read_recovery.running.insert(fetch, handle.clone());
        }
        self.snapshot_task = Some(handle);
    }

    pub(super) fn lost(&mut self) {
        self.cancel_reads();
        self.drop_card_calls();
        if self.link != Link::Lost {
            self.emit(vec![DomainEvent::SourceStatusChanged(SourceStatus::Disconnected)]);
        }
        self.link = Link::Lost;
        // The daemon went away (it drained the account's sends): the media
        // engine stops until the account's stream opens again.
        self.close_media();
        self.sync.stop();
        if self.sync.mode == ramflux_desktop_core::SyncMode::Stream {
            self.sync.mode = ramflux_desktop_core::SyncMode::Connecting;
            self.show_sync(true);
        }
        let wait = exponential_backoff(
            self.config.reconnect_backoff,
            self.reconnect_streak,
            RECONNECT_BACKOFF_CAP,
            self.backoff_jitter_seed(self.reconnect_streak),
        );
        self.reconnect_streak = self.reconnect_streak.saturating_add(1);
        self.reconnect_at = Instant::now() + wait;
    }

    /// Deterministic per-scope jitter seed (0 when paused test time is enabled
    /// so deterministic fake-clock tests see exact exponential boundaries).
    pub(super) fn backoff_jitter_seed(&self, streak: u32) -> u64 {
        #[cfg(feature = "test-support")]
        if self.config.pause_test_time {
            return 0;
        }
        let mut h: u64 = 0x517C_C1B7_2722_0A95 ^ u64::from(streak).wrapping_add(1);
        if let Some(account) = self.scope.account() {
            for b in account.as_str().bytes() {
                h = h.wrapping_mul(0x1000_0000_01B3) ^ u64::from(b);
            }
        }
        h.max(1)
    }

    /// Resets reconnect backoffs on host wake, notifies the daemon of the
    /// network change (on `Scope::Daemon`), and immediately probes live links.
    pub(super) fn system_woke(&mut self) {
        self.reconnect_streak = 0;
        self.sync.lost_streak = 0;
        self.sync.unsupported_streak = 0;
        self.sync.locked_streak = 0;
        self.sync.dropped_streak = 0;
        self.observe_connection();
        if self.scope == Scope::Daemon {
            self.notify_daemon_network_changed();
        }
        match self.link {
            Link::Lost => {
                self.reconnect_at = Instant::now();
                self.snapshot();
            }
            Link::Live => {
                if self.sync.task.is_none()
                    && !self.sync.terminated
                    && self.scope.account().is_some()
                {
                    self.sync.open_at = Some(Instant::now());
                    self.open_stream();
                }
                if self.jobs_open_at.is_some() {
                    self.jobs_open_at = Some(Instant::now());
                    self.open_jobs();
                }
                let due = self.app_lock_watch.take_due(Instant::now(), crate::clock::since_boot());
                if !due.is_empty() {
                    self.request_reads(due.into_iter().map(Fetch::AppLock).collect());
                }
                if self.scope == Scope::Daemon {
                    self.refresh_daemon();
                }
            }
            Link::Attaching | Link::Locked => {}
        }
    }

    /// Fires a best-effort non-blocking `network.changed` RPC to `rf daemon`
    /// on host wake so it immediately aborts stale half-open sockets and
    /// redials via `ConnectionRace::Raced`.
    fn notify_daemon_network_changed(&self) {
        let client = self.client.clone();
        tokio::spawn(async move {
            let request = crate::bus::BusRequest::new(
                None,
                "bus",
                "network.changed",
                serde_json::json!({ "kind": "changed" }),
            );
            if let Err(error) = client.call(&request).await {
                let reason = match &error {
                    BusError::Daemon { code, .. } => code.as_str(),
                    BusError::Timeout => "timeout",
                    BusError::Transport(_) => "transport",
                };
                crate::local::app_log::warn(&format!("network.changed on wake failed: {reason}"));
            }
        });
    }

    pub(super) fn locked(&mut self) {
        self.sends.clear();
        self.accepted_sends.clear();
        self.close_media();
        self.cancel_reads();
        self.cancel_username_claim();
        self.gate_retry_at = None;
        self.app_lock_watch.clear();
        self.link = Link::Locked;
        self.sync.stop();
        self.save_cursor(true);
        let events = self.translator.own_account_locked();
        self.emit(events);
        if let Some(account) = self.scope.account().cloned() {
            self.emit(crate::translate::username::account_cleared(&account));
        }
    }

    /// Tears down active transport, media, reads, sends, and timers when the
    /// account's session terminates (deleted, remote_deleted, unlinked, removed).
    pub(super) fn end_session(&mut self) {
        self.sends.clear();
        self.accepted_sends.clear();
        self.close_media();
        self.cancel_reads();
        self.cancel_username_claim();
        self.gate_retry_at = None;
        self.app_lock_watch.clear();
        self.link = Link::Locked;
        self.sync.stop();
        self.sync.terminated = true;
    }

    /// Aborts the username claim and lookup jobs still running, if any.
    /// Their answers would otherwise land after the account was locked or its
    /// scope ended.
    pub(super) fn cancel_username_claim(&mut self) {
        for job in [self.claim_job.take(), self.resolve_job.take()].into_iter().flatten() {
            job.abort();
        }
    }

    /// Keeps the agent creations in flight in the settings file: one starts
    /// when its request is sent and ends with its terminal state.
    fn persist_creations(&mut self, events: &[DomainEvent]) {
        let Some(account) = self.scope.account().cloned() else { return };
        let mut changed = false;
        for event in events {
            let DomainEvent::AgentCreationUpdated(creation) = event else { continue };
            if creation.state.is_terminal() || creation.state == AgentCreationState::Draft {
                changed |= self.creations.remove(&creation.request_id).is_some();
            } else if self.creations.get(&creation.request_id) != Some(creation) {
                self.creations.insert(creation.request_id.clone(), creation.clone());
                changed = true;
            }
        }
        if changed {
            let held: Vec<_> = self.creations.values().cloned().collect();
            self.pins.save_creations(&account, &held);
        }
    }

    /// Hands the creations the last run left in flight to the store, once,
    /// so the polling of those that wait for the phone resumes.
    fn restore_creations(&mut self) {
        if self.creations_restored {
            return;
        }
        self.creations_restored = true;
        let events: Vec<DomainEvent> =
            self.creations.values().cloned().map(DomainEvent::AgentCreationUpdated).collect();
        self.emit(events);
    }

    /// Marks the persisted pins on contexts that are known now.
    fn restore_pins(&mut self) {
        let events = self.translator.restore_pins();
        self.persist_pins();
        self.emit(events);
    }

    /// Saves the pins when they changed (a local pin, or one the daemon
    /// reported). Called before the change is emitted: once the store shows
    /// a pin order, the settings file already holds it (a reader of the
    /// file, or a restart right after, never sees an older order).
    pub(super) fn persist_pins(&mut self) {
        if let Some(account) = self.scope.account()
            && self.translator.take_pins_changed()
        {
            self.pins.save(account, self.translator.pins());
        }
    }

    pub(super) fn spawn_fetches(&mut self, fetches: Vec<Fetch>) {
        self.spawn_reads(fetches, true);
    }

    fn spawn_reads(&mut self, fetches: Vec<Fetch>, rearm: bool) {
        if matches!(self.link, Link::Locked | Link::Lost) {
            return;
        }
        // Duplicates within one trigger are one request. A later trigger is
        // different: its committed change may not be in the running answer.
        let mut seen = BTreeSet::new();
        for fetch in fetches {
            // Agent reads are strictly owner-account scoped; never issue them
            // on the daemon scope while no human account is unlocked.
            if self.scope.account().is_none()
                && matches!(
                    fetch,
                    Fetch::AgentList
                        | Fetch::AgentListPage(_)
                        | Fetch::AgentApprovals
                        | Fetch::AgentJobs(_)
                        | Fetch::AgentOperation(_)
                        | Fetch::AgentCatalog
                        | Fetch::AgentGet(_)
                )
            {
                continue;
            }
            if let Fetch::IdentityStatus { contact, .. } = &fetch
                && !crate::plan::fetch::is_valid_commitment(contact)
            {
                continue;
            }
            if !seen.insert(fetch.clone()) {
                continue;
            }
            // A message-class read waits for (or is dropped by) the schema gate.
            if self.gate.admit(&fetch, false) != Admit::Run {
                continue;
            }
            if self.read_recovery.running.contains_key(&fetch) {
                if rearm {
                    self.read_recovery.rerun.insert(fetch);
                }
                continue;
            }
            if !rearm && self.read_recovery.blocks_timer(&fetch) {
                continue;
            }
            if rearm {
                self.read_recovery.rearm(&fetch);
            }
            // Bound spawned reads as well as requests on the bus. Recovery of
            // many loaded tasks/surfaces queues ids, rather than futures.
            if self.read_recovery.running.len() >= MAX_READS {
                self.read_recovery.enqueue(fetch);
                continue;
            }
            self.read_recovery.unqueue(&fetch);
            #[cfg(any(test, feature = "test-support"))]
            if gate::is_message_read(&fetch) && !self.gate.pipeline_clear() {
                self.guard_violations += 1;
            }
            let (client, job_link, account) =
                (self.client.clone(), self.job_link.clone(), self.account());
            let (internal, sent) = (self.internal.clone(), self.listings_sent.clone());
            let key = fetch.clone();
            let revision = self.networking_revision;
            let stamp = self.stamp();
            let task = tokio::spawn(async move {
                let read =
                    read(&client, &job_link, fetch, account.as_deref(), &sent, revision).await;
                let _ = internal.send(Internal::FetchedAt { stamp, read });
            });
            self.read_recovery.running.insert(key, task.abort_handle());
        }
    }

    /// Merge direct refreshes with a stream-requested follow-up that may
    /// already have started in read_ended. Never queue a third read for it.
    fn rerun_fetch(&mut self, fetch: &Fetch) {
        if self.read_recovery.rerun.remove(fetch) && !self.read_recovery.running.contains_key(fetch)
        {
            self.spawn_fetches(vec![fetch.clone()]);
        }
    }

    /// A read's completion as if dispatched now (fixtures).
    #[cfg(test)]
    pub(super) fn fetched_now(&self, read: Read) -> Internal {
        Internal::FetchedAt { stamp: self.stamp(), read }
    }

    /// The stamp reads are dispatched under now.
    pub(super) fn stamp(&self) -> Stamp {
        Stamp { epoch: self.gate.epoch(), attempt: self.read_attempt }
    }

    /// Allocates a strictly monotonic outgoing timestamp so multiple sends
    /// dispatched within the same millisecond preserve exact FIFO order.
    pub(super) fn next_outgoing_at(&mut self) -> ramflux_desktop_core::Timestamp {
        let candidate = super::now();
        let next = if candidate.0 > self.last_outgoing_at.0 {
            candidate
        } else {
            ramflux_desktop_core::Timestamp(self.last_outgoing_at.0.saturating_add(1))
        };
        self.last_outgoing_at = next;
        next
    }

    fn internal(&mut self, internal: Internal) {
        self.observe_connection();
        // The one place a superseded read is rejected: before bookkeeping
        // (running handles, pending counts, the barrier), before any
        // translation, before an error can lock the scope.
        if internal.stamp().is_some_and(|stamp| stamp != self.stamp()) {
            return;
        }
        match internal {
            Internal::Snapshot(stamp, results) => self.on_snapshot(stamp.epoch, results),
            Internal::SchemaAnswer { stamp, generation, result } => {
                if !matches!(self.link, Link::Locked | Link::Lost) {
                    self.on_schema_status(stamp.epoch, generation, &result);
                }
            }
            Internal::Attached { snapshot, result } => {
                // The check above has recovered a new generation already
                // (clearing `attach_pending`); this only finishes an attach
                // that opened nothing new, or reports that it failed.
                if snapshot && self.attach_pending && self.link == Link::Attaching {
                    match result {
                        Ok(_) => self.attach_live(),
                        Err(_) => self.lost(),
                    }
                }
            }
            Internal::EpochStart => {
                self.pending_markers = self.pending_markers.saturating_sub(1);
            }
            Internal::SendDone { id, result } => self.send_done(&id, result),
            Internal::FetchedAt { read: (fetch, number, result), .. } => {
                self.read_recovery.running.remove(&fetch);
                if matches!(self.link, Link::Locked | Link::Lost) {
                    return;
                }
                // A completion queued before this epoch began belongs to an
                // older connection; a message-class one that arrives while
                // the gate is closed is not translated either (it is read
                // again once the gate opens).
                if self.pending_markers > 0 {
                    return;
                }
                if self.gate.enabled() && !self.gate.is_open() && gate::is_message_read(&fetch) {
                    self.gate.note_dropped();
                    self.read_ended(&fetch, true);
                    return;
                }
                if self.link == Link::Attaching && matches!(fetch, Fetch::AccountStatus(_)) {
                    self.link = Link::Live;
                    self.reconnect_streak = 0;
                    if result.is_ok() {
                        // This local reply proves the daemon is reachable before
                        // unrelated snapshot lists (including backup jobs) finish.
                        self.emit(vec![DomainEvent::SourceStatusChanged(SourceStatus::Connected)]);
                    }
                }
                let finished = last_page(&fetch, &result);
                if !self.outdated(&fetch, number, &result) {
                    self.on_read(&fetch, result);
                    if matches!(fetch, Fetch::Page(Paged::Conversations | Paged::Groups, _)) {
                        self.restore_pins();
                    }
                } else if matches!(fetch, Fetch::AccountStatus(_)) {
                    self.on_stale_status(&fetch, result);
                }
                self.read_ended(&fetch, finished);
                self.rerun_fetch(&fetch);
            }
            Internal::EffectDone {
                method,
                body,
                named,
                operation_id,
                result,
                refresh,
                code_arm,
            } => {
                self.on_effect_done_with_op(
                    &method,
                    &body,
                    (named.as_ref(), operation_id),
                    result,
                    refresh,
                );
                // The configure's record is reset: the gate is free for the next one.
                drop(code_arm);
            }
            Internal::ReadDone { context, message_id, result } => match result {
                Ok(()) => {
                    self.translator.read_succeeded(&context);
                    self.spawn_fetches(vec![Fetch::first(Paged::Conversations)]);
                }
                Err(error) => {
                    self.translator.read_failed(&context, &message_id, &error);
                }
            },
            Internal::Custody(outcome) => self.on_custody(outcome),
            Internal::Media(note) => self.on_media(note),
        }
        if !matches!(self.link, Link::Locked | Link::Lost) {
            let slots = MAX_READS.saturating_sub(self.read_recovery.running.len());
            let queued: Vec<_> =
                (0..slots).filter_map(|_| self.read_recovery.pop_queued()).collect();
            self.spawn_reads(queued, false);
        }
        self.send_reads();
    }

    /// Sends the read marks that are due: the conversation shown is marked
    /// read through its newest peer message (see
    /// [`crate::translate::Translator::take_reads`]). Nothing waits for it.
    fn send_reads(&mut self) {
        if self.link == Link::Live && self.gate.is_open() {
            for request in self.translator.take_reads() {
                let context = request.body["conversation_id"]
                    .as_str()
                    .map(ContextId::new)
                    .unwrap_or_else(|| ContextId::new(""));
                let message_id = request.body["message_id"].as_str().unwrap_or_default().to_owned();
                let (client, internal) = (self.client.clone(), self.internal.clone());
                tokio::spawn(async move {
                    let result = client.call(&request).await.map(|_| ());
                    let _ = internal.send(Internal::ReadDone { context, message_id, result });
                });
            }
        }
    }

    fn on_snapshot(&mut self, epoch: u64, mut results: Vec<Read>) {
        for (fetch, _, _) in &results {
            self.read_recovery.running.remove(fetch);
        }
        // A batch of an older epoch is never translated: its status (and
        // every other answer) belongs to a connection that is gone.
        if epoch != self.gate.epoch() || self.pending_markers > 0 {
            return;
        }
        self.snapshot_task = None;
        self.batch_pending = self.batch_pending.saturating_sub(1);
        if matches!(self.link, Link::Locked | Link::Lost) {
            return;
        }
        if self.gate.enabled() && !self.gate.is_open() {
            let before = results.len();
            results.retain(|(fetch, _, _)| !gate::is_message_read(fetch));
            if results.len() != before {
                self.gate.note_dropped();
            }
        }
        let unanswered = |r: &Result<Value, BusError>| {
            r.as_ref().is_err_and(|e| e.is_connection_lost() || *e == BusError::Timeout)
        };
        // A daemon that accepts the connection but answers none of the reads
        // in time is treated as gone (and retried), not as an empty one.
        if results.iter().any(|(_, _, r)| r.as_ref().is_err_and(BusError::is_connection_lost))
            || (self.scope.account().is_none() && results.iter().all(|(_, _, r)| unanswered(r)))
        {
            self.lost();
            return;
        }
        self.link = Link::Live;
        self.reconnect_streak = 0;
        for (fetch, number, result) in results {
            let finished = last_page(&fetch, &result);
            if !self.outdated(&fetch, number, &result) {
                self.on_read(&fetch, result);
            } else if matches!(fetch, Fetch::AccountStatus(_)) {
                self.on_stale_status(&fetch, result);
            }
            self.read_ended(&fetch, finished);
            self.rerun_fetch(&fetch);
        }
        // Every list is known now, so pins come back in their saved order.
        self.restore_pins();
        self.restore_creations();
        if self.link == Link::Live {
            self.live_after_snapshot();
        }
        if self.batch_pending == 0 {
            self.gate.set_prerequisites(false);
            self.flush_gate();
            self.maybe_flush_deferred_snapshot();
        }
    }

    /// Whether this answer is a listing older than the one last applied of
    /// its list (it is dropped); a newer one becomes the last applied.
    /// Failures are never dropped.
    fn outdated(
        &mut self,
        fetch: &Fetch,
        number: Option<u64>,
        result: &Result<Value, BusError>,
    ) -> bool {
        if matches!(fetch, Fetch::AccountStatus(_)) && result.is_ok() {
            return number.is_some_and(|revision| revision < self.networking_revision);
        }
        let (Fetch::Page(paged, None), Some(number), Ok(_)) = (fetch, number, result) else {
            return false;
        };
        if self.listing_applied.get(paged).is_some_and(|applied| *applied > number) {
            return true;
        }
        self.listing_applied.insert(*paged, number);
        false
    }

    /// A late status still establishes local readiness and identity. Only its
    /// networking half is superseded by the event applied after dispatch.
    fn on_stale_status(&mut self, fetch: &Fetch, result: Result<Value, BusError>) {
        let local = result.map(|mut value| {
            if let Some(body) = value.as_object_mut() {
                for field in [
                    "networking",
                    "networking_snapshot",
                    "session",
                    "networking_reason",
                    "node_binding",
                    "authority_blocked",
                ] {
                    body.remove(field);
                }
            }
            value
        });
        self.on_read(fetch, local);
    }

    /// Translates one read; returns whether it produced events.
    pub(super) fn on_read(&mut self, fetch: &Fetch, result: Result<Value, BusError>) -> bool {
        // A change cursor the daemon refuses (pruned, or ahead of its
        // journal) is dropped and the newest page read again; an older page
        // that failed may be asked for again.
        if let (Fetch::MessageChanges(context, _), Err(BusError::Daemon { .. })) = (fetch, &result)
        {
            self.translator.forget_read_cursor(context);
            self.spawn_fetches(vec![Fetch::Messages(context.clone())]);
            return false;
        }
        if let (Fetch::MessagesBefore(context, before), Err(_)) = (fetch, &result) {
            self.translator.older_failed(context, before);
        }
        // A daemon without a provisioned username directory refuses the
        // status: that is the honest state of the feature, not an error of
        // the moment (no status-strip failure, no retry).
        // A status asked for one operation that the directory no longer
        // knows as the current one is asked again for the current state.
        if let (Fetch::UsernameStatus(Some(_)), Err(BusError::Daemon { .. })) = (fetch, &result) {
            self.read_recovery.succeeded(fetch);
            self.spawn_fetches(vec![Fetch::UsernameStatus(None)]);
            return false;
        }
        if let (Fetch::UsernameStatus(_), Err(error)) = (fetch, &result)
            && !error.is_connection_lost()
        {
            self.read_recovery.succeeded(fetch);
            // The typed code only: the daemon's message is not for a label.
            let reason = match error {
                BusError::Daemon { reason_code: Some(code), .. } => code.clone(),
                BusError::Daemon { code, .. } => code.clone(),
                BusError::Transport(_) | BusError::Timeout => "unreachable".to_owned(),
            };
            return self.emit(crate::translate::account::username_unavailable(reason));
        }
        // A daemon without a provisioned username directory refuses
        // `account.reach.get`; hide the reach switch quietly without noise.
        if let (Fetch::AccountReach, Err(error)) = (fetch, &result)
            && !error.is_connection_lost()
        {
            self.read_recovery.succeeded(fetch);
            return self.emit(vec![DomainEvent::AccountReachUpdated(None)]);
        }
        // A daemon that does not expose `call.settings.get` leaves the relay
        // switch quietly off/disabled without surfacing a read-recovery banner.
        if let (Fetch::CallSettings, Err(error)) = (fetch, &result)
            && !error.is_connection_lost()
        {
            self.read_recovery.succeeded(fetch);
            return self.emit(vec![DomainEvent::CallAlwaysRelayUpdated(None)]);
        }
        // A failed group avatar read settles cleanly via `MlsAvatarOutcome`
        // without triggering global read-recovery spin.
        if let (Fetch::GroupAvatar(group_id), Err(error)) = (fetch, &result)
            && !error.is_connection_lost()
        {
            self.read_recovery.succeeded(fetch);
            let events = crate::translate::mls_group::outcome(
                ramflux_desktop_core::methods::MLS_GROUP_AVATAR_GET,
                &serde_json::json!({ "group_id": group_id }),
                &Err(error.clone()),
            );
            return self.emit(events);
        }
        // A daemon that does not expose `aura.host.manage` or refuses status
        // reports an explicit fail-closed `Unready` state without read-recovery spin.
        if let (Fetch::AuraRuntimeStatus, Err(error)) = (fetch, &result)
            && !error.is_connection_lost()
        {
            self.read_recovery.succeeded(fetch);
            return self.emit(vec![DomainEvent::AuraHostUpdated(
                crate::translate::agents::aura_host_refusal(error),
            )]);
        }
        // The daemon refuses an account's reads while its app lock holds the
        // account closed: the lock screen takes over, and nothing is retried
        // or reported as a failure.
        if let Err(BusError::Daemon { code, .. }) = &result
            && code == "app_locked"
        {
            let account = self.account().map(ramflux_desktop_core::AccountId::new);
            self.app_lock_refused(account);
            return false;
        }
        // An app lock state that cannot be read stays closed (the account
        // code opens it), not open.
        if let (Fetch::AppLock(id), Err(error)) = (fetch, &result)
            && !error.is_connection_lost()
        {
            self.app_lock_watch.unreadable(id, self.config.reconnect_backoff, Instant::now());
            let events = self.translator.app_lock_unreadable(id);
            return self.emit(events);
        }
        if let (Fetch::AppLock(id), Ok(body)) = (fetch, &result) {
            // What the read says, and when it came: the show gate for
            // notifications trusts an open lock only while this vouches.
            let report =
                self.app_lock_watch.observe(id, body, Instant::now(), crate::clock::since_boot());
            self.emit(vec![DomainEvent::AppLockReported { account_id: id.clone(), report }]);
        }
        // An account made by an older development build cannot be opened:
        // nothing is retried and nothing is written to it.
        if let Err(BusError::Daemon { code, .. }) = &result
            && code == "SchemaResetRequired"
            && self.gate.enabled()
        {
            self.gate.reset_required();
            self.gate_changed();
            self.maybe_flush_deferred_snapshot();
            return false;
        }
        if let Err(error) = &result
            && !error.is_connection_lost()
            && !error.is_unknown_method()
            && !(matches!(fetch, Fetch::BackupJobs)
                && (!error.is_retryable() || is_backup_unsupported(error)))
            && !(matches!(fetch, Fetch::AccountStatus(_))
                && matches!(error, BusError::Daemon { message, .. } if message.contains("account not open")))
        {
            if !self.read_recovery.failed(fetch, Instant::now()) {
                return false;
            }
            if matches!(fetch, Fetch::ContactRequests) {
                let events = self.translator.requests_read_failed(error);
                return self.emit(events);
            }
            let context_id = match fetch {
                Fetch::Messages(ctx)
                | Fetch::MessagesBefore(ctx, _)
                | Fetch::MessageChanges(ctx, _)
                | Fetch::Tasks(ctx, _)
                | Fetch::Task(ctx, _)
                | Fetch::Surfaces(ctx, _)
                | Fetch::GroupHistory(ctx)
                | Fetch::GroupHistoryBefore(ctx, _) => Some(ctx.as_str().to_owned()),
                _ => None,
            };
            let failure = ramflux_desktop_core::EffectFailure {
                method: fetch.request(self.account().as_deref()).method,
                code: match error {
                    BusError::Timeout => ramflux_desktop_core::FailureCode::Timeout,
                    BusError::Transport(_) => ramflux_desktop_core::FailureCode::Transport,
                    BusError::Daemon { code, .. } => {
                        ramflux_desktop_core::FailureCode::Daemon(code.clone())
                    }
                },
                message: error.message(),
                context_id,
            };
            return self.emit(vec![DomainEvent::EffectFailed(failure)]);
        }
        self.read_recovery.succeeded(fetch);
        let handled = self.on_read_inner(fetch, result);
        // A stream the daemon closed for good on this account's lock opens
        // afresh once its lock reads open again (after the account code).
        if let Fetch::AppLock(id) = fetch {
            self.resubscribe_after_unlock(id);
        }
        handled
    }

    fn on_read_inner(&mut self, fetch: &Fetch, result: Result<Value, BusError>) -> bool {
        if matches!(fetch, Fetch::Calls | Fetch::ContactRequests) {
            let calls = matches!(fetch, Fetch::Calls);
            // Only a method the daemon does not know says the API is
            // missing; any other failure leaves what was found.
            let live = match &result {
                Ok(_) => Some(true),
                Err(error) if error.is_unknown_method() => Some(false),
                Err(_) => None,
            };
            match (live, calls) {
                (Some(live), true) => self.calls_answered(live),
                (Some(live), false) => self.requests_answered(live),
                (None, _) => {}
            }
        }
        if matches!(fetch, Fetch::DaemonStatus)
            && let Ok(status) = &result
        {
            // Only the daemon's own word offers creation with a phrase and
            // local-bus 1:1 video transport.
            let offered = status["born_v3_creation"].as_bool() == Some(true);
            let video_transport = status["call_video_transport"].as_bool() == Some(true);
            self.found_now(capabilities::Found {
                born_v3: offered,
                call_video_transport: video_transport,
                ..self.found
            });
            // Once this epoch's status is known, a later one that differs
            // re-evaluates the gate (never before: an answer of an older
            // connection could otherwise open it).
            if self.gate.reevaluate(status) {
                self.gate_changed();
            }
        }
        if matches!(fetch, Fetch::BackupJobs) {
            // Only a method the daemon does not know says the API is
            // missing (a daemon refusing backups to a non-human or secondary
            // account too); any other refusal is a read failure.
            match &result {
                Ok(_) => {
                    self.backup_denied = false;
                    self.backup_answered(true);
                }
                Err(error) if is_backup_unsupported(error) => {
                    if matches!(error, BusError::Daemon { code, .. } if code == "CapabilityDenied")
                    {
                        self.backup_denied = true;
                    }
                    self.backup_answered(false);
                }
                Err(_) => {}
            }
            // A refusal that trying again will not change is the answer: the
            // listing is not coming, and nobody should wait for it. (A lost
            // connection or a missed deadline is retried, not given up.)
            if result.as_ref().is_err_and(|error| !error.is_retryable()) {
                let given_up = self.translator.backup_jobs_given_up();
                self.emit(given_up);
            }
        }
        match result {
            Ok(value) => {
                let translated = self.translator.fetched(fetch, &value, now());
                self.spawn_fetches(translated.follow);
                let emitted = self.emit(translated.events);
                if let Fetch::AccountStatus(id) = fetch
                    && self.scope.account() == Some(id)
                    && self.translator.own_explicit_networking().is_none()
                    && value.get("local_account_id").is_some()
                {
                    self.spawn_fetches(vec![Fetch::AccountName(id.clone())]);
                }
                if let Fetch::SendStatus(operation_id) = fetch {
                    self.text_send_status(operation_id, &value);
                    self.media_send_status(operation_id, &value);
                }
                if matches!(fetch, Fetch::PendingSends) {
                    self.reconcile_accepted_sends(&value);
                }
                // A surface answer to a task step, now with its receipt.
                for body in self.translator.take_task_resolutions() {
                    self.effect(ramflux_desktop_core::Effect::Call {
                        method: ramflux_desktop_core::methods::TASK_RESOLVE.to_owned(),
                        body,
                    });
                }
                emitted
            }
            Err(error) if error.is_connection_lost() => {
                self.lost();
                false
            }
            Err(BusError::Daemon { message, .. })
                if matches!(fetch, Fetch::AccountStatus(_))
                    && self.scope.account().is_some()
                    && message.contains("account not open") =>
            {
                // The daemon's listing may predate the account's state.
                self.refresh_daemon();
                self.locked();
                true
            }
            Err(error) if matches!(fetch, Fetch::AgentList) => {
                // Report roster load failure so the UI leaves the loading state.
                let refusal = crate::translate::agents::refusal_of(&error);
                self.emit(vec![DomainEvent::AgentRosterStateChanged(
                    ramflux_desktop_core::AgentRosterState::Failed(refusal),
                )])
            }
            // A refused read (for example a receive while the node is
            // unreachable) changes nothing; a later event or action can retry.
            Err(_) => false,
        }
    }

    fn cancel_reads(&mut self) {
        // Completions already queued by the reads being cancelled belong to
        // the attempt that ends here.
        self.read_attempt += 1;
        self.schema_status_in_flight = false;
        self.read_recovery.cancel();
        self.deferred_snapshot.clear();
        self.sync.clear_reads();
        if let Some(task) = self.snapshot_task.take() {
            task.abort();
        }
    }

    /// Stops and removes the active PCM and video transport pumps for `call_id`, if any.
    pub(super) fn stop_call_transport(&mut self, call_id: &ramflux_desktop_core::CallId) {
        if let Some(stop) = self.call_transports.remove(call_id) {
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        if let Some(stop) = self.call_video_transports.remove(call_id) {
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Stops all active PCM and video transport pumps on this scope (lock, detach, drop).
    pub(super) fn stop_all_call_transports(&mut self) {
        for (_, stop) in std::mem::take(&mut self.call_transports) {
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        for (_, stop) in std::mem::take(&mut self.call_video_transports) {
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Opens a live H.264 AVCC video transport pipe (`call.transport.video_*`) for an active call.
    fn call_video_transport(
        &mut self,
        call_id: ramflux_desktop_core::CallId,
        reply: crate::completion::CompletionSender<super::VideoTransportAnswer>,
    ) {
        let Some(account) = self.account() else {
            let _ = reply.send((call_id, Err(capabilities::reason::CALLS.to_owned())));
            return;
        };
        if !self.found.calls {
            let _ = reply.send((call_id, Err(capabilities::reason::CALLS.to_owned())));
            return;
        }
        if !self.found.call_video_transport {
            let _ =
                reply.send((call_id, Err(capabilities::reason::CALL_VIDEO_TRANSPORT.to_owned())));
            return;
        }
        if let Some(stop) = self.call_video_transports.remove(&call_id) {
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        let (transport, stop) =
            super::call_video_transport::spawn(self.client.clone(), account, call_id.clone());
        self.call_video_transports.insert(call_id.clone(), stop);
        let _ = reply.send((call_id, Ok(transport)));
    }

    /// Opens a live PCM transport pipe (`call.transport.*`) for an active call.
    fn call_transport(
        &mut self,
        call_id: ramflux_desktop_core::CallId,
        reply: crate::completion::CompletionSender<super::TransportAnswer>,
    ) {
        let Some(account) = self.account() else {
            let _ = reply.send((call_id, Err(capabilities::reason::CALLS.to_owned())));
            return;
        };
        if !self.found.calls {
            let _ = reply.send((call_id, Err(capabilities::reason::CALLS.to_owned())));
            return;
        }
        if let Some(stop) = self.call_transports.remove(&call_id) {
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        let (transport, stop) =
            super::call_transport::spawn(self.client.clone(), account, call_id.clone());
        self.call_transports.insert(call_id.clone(), stop);
        let _ = reply.send((call_id, Ok(transport)));
    }

    fn command(&mut self, command: ScopeCommand) {
        self.observe_connection();
        match command {
            ScopeCommand::Focus(context) => {
                if let Some(context) = &context
                    && self.link == Link::Live
                {
                    let reads = self.translator.context_reads(context);
                    for fetch in &reads {
                        self.read_recovery.prioritize(fetch);
                    }
                    self.request_reads(reads);
                }
                self.translator.set_focus(context);
                self.send_reads();
            }
            ScopeCommand::Effect(effect) => self.effect(*effect),
            ScopeCommand::Bodies(moments) => {
                let reads = self.translator.request_bodies(&moments);
                self.spawn_fetches(reads);
            }
            ScopeCommand::Older(context) => {
                if self.link == Link::Live
                    && let Some(read) = self.translator.older_read(&context)
                {
                    self.spawn_fetches(vec![read]);
                }
            }
            #[cfg(feature = "test-support")]
            ScopeCommand::MediaFailed(object_id, failure) => {
                let translated = crate::translate::v1::candidate::media_failed(
                    &mut self.translator,
                    &object_id,
                    &failure,
                );
                self.emit(translated.events);
            }
            #[cfg(feature = "test-support")]
            ScopeCommand::Generated(updates) => {
                if !self.gate.is_open() {
                    return;
                }
                let translated =
                    crate::translate::v1::candidate::apply(&mut self.translator, &updates);
                self.emit(translated.events);
            }
            #[cfg(feature = "test-support")]
            ScopeCommand::RecheckSchema => self.recheck_schema(),
            #[cfg(feature = "test-support")]
            ScopeCommand::GateProbe(reply) => {
                let _ = reply.send(GateProbe {
                    epoch: self.gate.epoch(),
                    gate: self.gate.verdict(),
                    queued: self.gate.queued(),
                    plaintext: self.translator.plaintext_len(),
                });
            }
            ScopeCommand::CallTransport(call_id, reply) => self.call_transport(call_id, reply),
            ScopeCommand::CallVideoTransport(call_id, reply) => {
                self.call_video_transport(call_id, reply)
            }
            ScopeCommand::AccountsLive(live) => self.accounts_live(live),
            ScopeCommand::RefreshDaemon => self.refresh_daemon(),
            ScopeCommand::RefreshDaemonWithNodes => self.refresh_daemon_with_nodes(),
            ScopeCommand::ConnectionStatus(status) => self.connection_status(status),
            ScopeCommand::SeedNetworking(live) => {
                let effective = live && !self.translator.own_networking_pending();
                if self.media_jobs.node_live != effective {
                    self.media_networking(effective);
                }
            }
            ScopeCommand::SystemWoke => self.system_woke(),
        }
    }
}

#[cfg(test)]
#[path = "requests_retry_tests.rs"]
mod requests_retry_tests;

#[cfg(test)]
#[path = "review_retry_tests.rs"]
mod review_retry_tests;

#[cfg(test)]
#[path = "networking_tests.rs"]
mod networking_tests;

#[cfg(test)]
#[path = "idle_tests.rs"]
mod idle_tests;

#[cfg(test)]
#[path = "app_lock_tests.rs"]
mod app_lock_tests;

#[cfg(test)]
#[path = "gate_tests.rs"]
mod gate_tests;
