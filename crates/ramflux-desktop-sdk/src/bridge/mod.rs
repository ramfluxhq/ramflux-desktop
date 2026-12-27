// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The bridge thread: the only place a tokio runtime runs.
//!
//! The GPUI side talks to it through two runtime-agnostic channels: commands
//! go in through an unbounded sender (a plain, non-blocking `send`), and each
//! source drains its own `std::sync::mpsc` outbox. Every scope (the daemon,
//! each unlocked account) runs as its own task with its own request connection
//! and event stream (or, as a fallback, poll timer), so scopes never wait on
//! one another.
//! A graceful daemon stop runs on a connection of its own.
//!
//! - `scope`: one scope's task.
//! - `live`: how an account scope stays up to date (stream or polling).
//! - `effects`: performing a scope's effects.

mod app_lock;
mod call_transport;
pub(crate) mod call_video_transport;
mod card_image;
mod custody;
mod effects;
mod gate;
mod jobs;
mod live;
mod media;
mod media_delete;
pub(crate) mod media_gate;
pub(crate) use media::file_safe;
mod outbox;
mod scope;
#[cfg(feature = "test-support")]
pub use scope::GateProbe;
mod sends;
mod username;

#[cfg(test)]
mod s5_lifecycle_tests;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::mpsc as std_mpsc;

use ramflux_desktop_core::{
    CallId, CallTransport, CallVideoTransport, ContextId, DomainEvent, Effect, MomentId, Timestamp,
};
use serde_json::json;
use tokio::sync::mpsc;

use crate::bus::client::BusClient;
use crate::bus::{BusError, BusRequest};
use crate::config::SdkConfig;
use crate::translate::Scope;

pub(crate) use custody::{Handoff, NativeAccount};
pub use custody::{PhraseAudit, refusal as ceremony_refusal};

/// Account connection notices shared across daemon and account scopes without data polling.
pub(super) enum DaemonNotice {
    Refresh,
    Status(ramflux_desktop_core::SourceStatus),
    AccountNetworking { account: ramflux_desktop_core::AccountId, live: bool },
}

/// One fact for a source, stamped when the bridge observed it.
#[derive(Debug)]
pub struct Delivery {
    /// Observation time.
    pub at: Timestamp,
    /// The fact.
    pub event: DomainEvent,
}

/// A call's live PCM transport, or why it could not be opened (a locale key).
pub type TransportAnswer = (CallId, Result<CallTransport, String>);

/// A call's live H.264 AVCC video transport, or why it could not be opened (a locale key).
pub type VideoTransportAnswer = (CallId, Result<CallVideoTransport, String>);

/// A request from a source to the bridge.
pub(crate) enum Command {
    #[cfg(feature = "test-support")]
    AdvanceTestTime(std::time::Duration),
    /// Start serving `scope`, delivering into `outbox`.
    Attach {
        scope: Scope,
        outbox: crate::completion::CompletionSender<Delivery>,
        phrases: crate::completion::CompletionSender<Handoff>,
    },
    /// Perform an effect in `scope`.
    Effect { scope: Scope, effect: Effect },
    /// The user looks at `context` in `scope`.
    Focus { scope: Scope, context: Option<ContextId> },
    /// A view needs these messages' bodies again in `scope`.
    Bodies { scope: Scope, moments: Vec<MomentId> },
    /// A view reached the oldest message shown of `context` in `scope`.
    Older { scope: Scope, context: ContextId },
    /// The audio driver needs a call's PCM transport pipe in `scope`.
    CallTransport {
        scope: Scope,
        call_id: CallId,
        reply: crate::completion::CompletionSender<TransportAnswer>,
    },
    /// The video driver needs a call's H.264 AVCC video transport pipe in `scope`.
    CallVideoTransport {
        scope: Scope,
        call_id: CallId,
        reply: crate::completion::CompletionSender<VideoTransportAnswer>,
    },
    /// Typed v1 updates for `scope`, through the projection test seam.
    #[cfg(feature = "test-support")]
    Generated { scope: Scope, updates: Vec<ramflux_protocol::message::MessageUpdate> },
    /// Read the daemon status again for `scope`'s schema gate (tests).
    #[cfg(feature = "test-support")]
    RecheckSchema { scope: Scope },
    /// Report what `scope`'s schema gate holds (tests).
    #[cfg(feature = "test-support")]
    GateProbe { scope: Scope, reply: std_mpsc::Sender<GateProbe> },
    /// An object fetch failed in `scope`, through the media test seam.
    #[cfg(feature = "test-support")]
    MediaFailed { scope: Scope, object_id: String, failure: BusError },
    /// Stop serving `scope`.
    Detach { scope: Scope },
    /// Ask the daemon to stop (`daemon.stop`) and report its answer.
    StopDaemon { reply: std_mpsc::Sender<Result<(), BusError>> },
    /// Run one `device.pair.*` request on the bridge runtime (with an optional
    /// one-shot attended setup account code for `device.pair.join`) and report
    /// its raw answer.
    PairingCall {
        request: BusRequest,
        account_code: Option<ramflux_desktop_core::SecretInput>,
        reply: std_mpsc::Sender<Result<serde_json::Value, BusError>>,
    },
    /// Ask the daemon scope to refresh its account/node snapshot immediately.
    RefreshDaemon,
    /// The host woke from sleep: reset reconnect backoffs and probe live links immediately.
    SystemWoke,
}

/// Handle to the bridge thread. Dropping every handle stops it.
#[derive(Clone)]
pub struct Bridge {
    commands: mpsc::UnboundedSender<Command>,
    audit: Arc<PhraseAudit>,
}

impl Bridge {
    /// Starts the bridge thread.
    ///
    /// # Errors
    ///
    /// Returns the I/O error when the thread or its runtime cannot start.
    pub fn start(config: SdkConfig) -> std::io::Result<Self> {
        #[cfg(feature = "test-support")]
        let paused = config.pause_test_time;
        #[cfg(not(feature = "test-support"))]
        let paused = false;
        let runtime = if paused {
            let mut builder = tokio::runtime::Builder::new_current_thread();
            builder.enable_all();
            #[cfg(feature = "test-support")]
            builder.start_paused(true);
            builder.build()?
        } else {
            // Bounded 2-worker runtime so disk fsync / avatar file I/O on one
            // worker never stalls 10 ms PCM / 16 ms H.264 call pumps or live
            // event dispatch on the other.
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("ramflux-sdk-bridge-worker")
                .enable_all()
                .build()?
        };
        let (commands, inbox) = mpsc::unbounded_channel();
        #[cfg(feature = "test-support")]
        crate::test_support::register_bridge(&config.socket_path, &commands);
        let audit = Arc::new(PhraseAudit::default());
        let shared = audit.clone();
        std::thread::Builder::new()
            .name("ramflux-sdk-bridge".to_owned())
            .spawn(move || runtime.block_on(serve(config, shared, inbox)))?;
        Ok(Self { commands, audit })
    }

    /// How the recovery phrase and typed secrets were handled (a test hook).
    pub fn audit(&self) -> &Arc<PhraseAudit> {
        &self.audit
    }

    /// Queues a command; a stopped bridge drops it.
    pub(crate) fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }
}

async fn serve(
    config: SdkConfig,
    audit: Arc<PhraseAudit>,
    mut inbox: mpsc::UnboundedReceiver<Command>,
) {
    // Paused Tokio runtimes normally auto-advance when idle. Keep this test
    // runtime runnable so only an explicit command advances the clock.
    #[cfg(feature = "test-support")]
    if config.pause_test_time {
        tokio::spawn(async {
            loop {
                tokio::task::yield_now().await;
            }
        });
    }
    let mut scopes: BTreeMap<Scope, mpsc::UnboundedSender<scope::ScopeCommand>> = BTreeMap::new();
    let mut daemon_networking: BTreeMap<ramflux_desktop_core::AccountId, bool> = BTreeMap::new();
    // The daemon scope follows the backup jobs only while no account scope
    // is attached (an account's own link follows them then): it is told
    // whenever the first account scope attaches or the last one detaches.
    let mut account_scopes = 0_usize;
    let accounts_live = |scopes: &BTreeMap<Scope, mpsc::UnboundedSender<scope::ScopeCommand>>,
                         live: bool| {
        if let Some(tx) = scopes.get(&Scope::Daemon) {
            let _ = tx.send(scope::ScopeCommand::AccountsLive(live));
        }
    };
    let (refresh, mut refresh_rx) = mpsc::unbounded_channel();
    loop {
        let command = tokio::select! {
            command = inbox.recv() => match command { Some(command) => command, None => break },
            Some(notice) = refresh_rx.recv() => {
                match notice {
                    DaemonNotice::Refresh => {
                        if let Some(tx) = scopes.get(&Scope::Daemon) {
                            let _ = tx.send(scope::ScopeCommand::RefreshDaemon);
                        }
                    }
                    DaemonNotice::Status(status) => {
                        if let Some(tx) = scopes.get(&Scope::Daemon) {
                            let _ = tx.send(scope::ScopeCommand::ConnectionStatus(status));
                        }
                    }
                    DaemonNotice::AccountNetworking { account, live } => {
                        daemon_networking.insert(account.clone(), live);
                        if let Some(tx) = scopes.get(&Scope::Account(account)) {
                            let _ = tx.send(scope::ScopeCommand::SeedNetworking(live));
                        }
                    }
                }
                continue;
            }
        };
        match command {
            #[cfg(feature = "test-support")]
            Command::AdvanceTestTime(duration) => tokio::time::advance(duration).await,
            Command::Attach { scope, outbox, phrases } => {
                let (tx, rx) = mpsc::unbounded_channel();
                let ceremonies = scope::Ceremonies { phrases, audit: audit.clone() };
                tokio::spawn(scope::run(
                    config.clone(),
                    scope.clone(),
                    outbox,
                    ceremonies,
                    rx,
                    refresh.clone(),
                ));
                if let Scope::Account(account) = &scope
                    && let Some(&live) = daemon_networking.get(account)
                {
                    let _ = tx.send(scope::ScopeCommand::SeedNetworking(live));
                }
                let daemon = scope == Scope::Daemon;
                scopes.insert(scope, tx);
                if daemon {
                    if account_scopes > 0 {
                        accounts_live(&scopes, true);
                    }
                } else {
                    account_scopes += 1;
                    if account_scopes == 1 {
                        accounts_live(&scopes, true);
                    }
                }
            }
            Command::Effect { scope, effect } => {
                if let Some(tx) = scopes.get(&scope) {
                    let _ = tx.send(scope::ScopeCommand::Effect(Box::new(effect)));
                }
            }
            Command::Focus { scope, context } => {
                if let Some(tx) = scopes.get(&scope) {
                    let _ = tx.send(scope::ScopeCommand::Focus(context));
                }
            }
            Command::Bodies { scope, moments } => {
                if let Some(tx) = scopes.get(&scope) {
                    let _ = tx.send(scope::ScopeCommand::Bodies(moments));
                }
            }
            Command::Older { scope, context } => {
                if let Some(tx) = scopes.get(&scope) {
                    let _ = tx.send(scope::ScopeCommand::Older(context));
                }
            }
            Command::CallTransport { scope, call_id, reply } => match scopes.get(&scope) {
                Some(tx) => {
                    let _ = tx.send(scope::ScopeCommand::CallTransport(call_id, reply));
                }
                None => {
                    let _ = reply.send((call_id, Err("backend.call.media".to_owned())));
                }
            },
            Command::CallVideoTransport { scope, call_id, reply } => match scopes.get(&scope) {
                Some(tx) => {
                    let _ = tx.send(scope::ScopeCommand::CallVideoTransport(call_id, reply));
                }
                None => {
                    let _ = reply.send((
                        call_id,
                        Err(crate::capabilities::reason::CALL_VIDEO_TRANSPORT.to_owned()),
                    ));
                }
            },
            #[cfg(feature = "test-support")]
            Command::Generated { scope, updates } => {
                if let Some(tx) = scopes.get(&scope) {
                    let _ = tx.send(scope::ScopeCommand::Generated(updates));
                }
            }
            #[cfg(feature = "test-support")]
            Command::RecheckSchema { scope } => {
                if let Some(tx) = scopes.get(&scope) {
                    let _ = tx.send(scope::ScopeCommand::RecheckSchema);
                }
            }
            #[cfg(feature = "test-support")]
            Command::GateProbe { scope, reply } => {
                if let Some(tx) = scopes.get(&scope) {
                    let _ = tx.send(scope::ScopeCommand::GateProbe(reply));
                }
            }
            #[cfg(feature = "test-support")]
            Command::MediaFailed { scope, object_id, failure } => {
                if let Some(tx) = scopes.get(&scope) {
                    let _ = tx.send(scope::ScopeCommand::MediaFailed(object_id, failure));
                }
            }
            Command::Detach { scope } => {
                if scopes.remove(&scope).is_some() && scope != Scope::Daemon {
                    account_scopes = account_scopes.saturating_sub(1);
                    if account_scopes == 0 {
                        accounts_live(&scopes, false);
                    }
                }
            }
            Command::StopDaemon { reply } => {
                let client = BusClient::new(
                    config.socket_path.clone(),
                    config.connect_timeout,
                    config.deadlines,
                );
                tokio::spawn(async move {
                    let request = BusRequest::new(None, "daemon", "daemon.stop", json!({}));
                    let answer = client.call(&request).await.and_then(stopping);
                    let _ = reply.send(answer);
                });
            }
            Command::PairingCall { request, account_code, reply } => {
                let (gate, code_rx) = if account_code.is_some() {
                    let (tx, rx) = mpsc::unbounded_channel();
                    (Some(crate::bus::attended::CodeGate::new(tx)), Some(rx))
                } else {
                    (None, None)
                };
                let client = BusClient::with_status(
                    config.socket_path.clone(),
                    config.connect_timeout,
                    config.deadlines,
                    None,
                    None,
                    gate.clone(),
                );
                tokio::spawn(async move {
                    let mut guard = None;
                    let mut responder = None;
                    if let (Some(gate), Some(mut rx), Some(secret)) = (gate, code_rx, account_code)
                    {
                        let account = ramflux_desktop_core::AccountId::new(
                            request.account.as_deref().unwrap_or_default(),
                        );
                        match gate.arm_join_setup(account) {
                            Ok(armed) => guard = Some(armed),
                            Err(_) => {
                                let _ = reply.send(Err(BusError::daemon("Busy", "pairing Busy")));
                                return;
                            }
                        }
                        let mut one_shot = Some(secret);
                        responder = Some(tokio::spawn(async move {
                            if let Some(prompt) = rx.recv().await
                                && let Some(code) = one_shot.take()
                            {
                                let _ = prompt.reply.send(code);
                            }
                        }));
                    }
                    let answer = client.call(&request).await;
                    drop(guard);
                    if let Some(handle) = responder {
                        handle.abort();
                    }
                    let _ = reply.send(answer);
                });
            }
            Command::RefreshDaemon => {
                if let Some(tx) = scopes.get(&Scope::Daemon) {
                    let _ = tx.send(scope::ScopeCommand::RefreshDaemonWithNodes);
                }
            }
            Command::SystemWoke => {
                for tx in scopes.values() {
                    let _ = tx.send(scope::ScopeCommand::SystemWoke);
                }
            }
        }
    }
}

/// Checks the answer to `daemon.stop`.
fn stopping(answer: serde_json::Value) -> Result<(), BusError> {
    if answer.get("stopping").and_then(serde_json::Value::as_bool) == Some(true) {
        // The daemon answers after its shutdown ran; it says when a stage had
        // to be forced or overran its budget (no pid or path is kept).
        for (field, what) in [("forced", "forced"), ("overran", "overran its budget")] {
            if answer.get(field).and_then(serde_json::Value::as_bool) == Some(true) {
                crate::local::app_log::warn(&format!("daemon.stop: the shutdown {what}"));
            }
        }
        Ok(())
    } else {
        Err(BusError::Transport(format!("unexpected answer to daemon.stop: {answer}")))
    }
}

/// Wall-clock time as a contract timestamp.
pub(crate) fn now() -> Timestamp {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    Timestamp(i64::try_from(millis).unwrap_or(i64::MAX))
}

mod read_recovery;
