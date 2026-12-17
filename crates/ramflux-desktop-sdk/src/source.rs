// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! [`SdkSource`]: the core `Source` over the bridge, and [`SdkHub`] that
//! hands one out per scope.
//!
//! The source assigns each delivered fact the next sequence number of its
//! scope (deterministic per account: one counter, facts in bridge order) and
//! keeps the counter across reconnects, so the store's cursor keeps moving
//! forward when the bridge re-snapshots. It never blocks: `submit` and
//! `focus` queue a command, `drain` takes what has arrived.

use std::sync::mpsc as std_mpsc;

use ramflux_desktop_core::{
    AccountId, CallId, CallTransport, CallVideoTransport, CeremonyPhase, ContextId, DomainEvent,
    Effect, EventEnvelope, MomentId, RecoveryPhrase, Source, Timestamp,
};

use crate::bridge::{
    Bridge, Command, Delivery, Handoff, PhraseAudit, TransportAnswer, VideoTransportAnswer,
};
use crate::bus::BusError;
use crate::config::SdkConfig;
use crate::translate::Scope;

/// Starts the bridge and creates sources for its scopes.
#[derive(Clone)]
pub struct SdkHub {
    bridge: Bridge,
    socket: String,
    credentials: crate::local::CredentialStore,
    wake: ramflux_desktop_core::source::SourceWake,
}

impl SdkHub {
    /// Advances a bridge configured with paused test time, independently of UI ticks.
    #[cfg(feature = "test-support")]
    pub fn advance_test_time(&self, duration: std::time::Duration) {
        self.bridge.send(Command::AdvanceTestTime(duration));
    }

    /// Starts the bridge thread for `config`.
    ///
    /// # Errors
    ///
    /// Returns the I/O error when the bridge thread cannot start.
    pub fn start(config: SdkConfig) -> std::io::Result<Self> {
        let socket = crate::local::scope_for_socket(&config.socket_path);
        let credentials = config.credentials.clone();
        Ok(Self { bridge: Bridge::start(config)?, socket, credentials, wake: Default::default() })
    }

    /// Completion notification shared by every scope and completion channel.
    pub fn wake(&self) -> ramflux_desktop_core::source::SourceWake {
        self.wake.clone()
    }

    /// The daemon socket the hub attaches to.
    pub fn socket(&self) -> &str {
        &self.socket
    }

    /// Secure credential store shared between the SDK bridge and UI.
    pub fn credentials(&self) -> &crate::local::CredentialStore {
        &self.credentials
    }

    /// How the recovery phrase and typed secrets were handled by the bridge
    /// (a test hook: every buffer it made must end erased).
    pub fn phrase_audit(&self) -> std::sync::Arc<PhraseAudit> {
        self.bridge.audit().clone()
    }

    /// A source for the daemon scope (status, nodes, accounts; the entry page).
    pub fn daemon_source(&self) -> SdkSource {
        SdkSource::attach(self.bridge.clone(), Scope::Daemon, self.wake.clone())
    }

    /// A source for one unlocked account.
    pub fn account_source(&self, account: AccountId) -> SdkSource {
        SdkSource::attach(self.bridge.clone(), Scope::Account(account), self.wake.clone())
    }

    /// Asks the daemon on the hub's socket to stop (`daemon.stop`: it
    /// stops accepting, drains, closes its databases and removes its
    /// socket). Returns at once; the answer arrives on the handle.
    pub fn stop_daemon(&self) -> DaemonStop {
        let (reply, answer) = std_mpsc::channel();
        self.bridge.send(Command::StopDaemon { reply });
        DaemonStop { answer, result: None }
    }

    /// Sends one `device.pair.*` request through the bridge runtime.
    /// Returns at once; the answer arrives on the handle.
    pub fn pairing_call(&self, request: crate::bus::BusRequest) -> PairingCall {
        let (reply, answer) = std_mpsc::channel();
        self.bridge.send(Command::PairingCall { request, account_code: None, reply });
        PairingCall { answer }
    }

    /// Sends a `device.pair.join` request with an attended one-shot account code
    /// through the bridge runtime. Both secrets are wiped when finished.
    pub fn pairing_join_call(
        &self,
        request: crate::bus::BusRequest,
        account_code: ramflux_desktop_core::SecretInput,
    ) -> PairingCall {
        let (reply, answer) = std_mpsc::channel();
        self.bridge.send(Command::PairingCall { request, account_code: Some(account_code), reply });
        PairingCall { answer }
    }

    /// Asks the daemon scope to refresh its account and node snapshot right away.
    pub fn refresh_daemon(&self) {
        self.bridge.send(Command::RefreshDaemon);
    }

    /// Notifies every attached scope that the host woke from sleep, resetting
    /// reconnect backoff timers immediately and probing live links.
    pub fn system_woke(&self) {
        self.bridge.send(Command::SystemWoke);
    }
}

/// A pending `device.pair.*` request on the bridge runtime.
#[derive(Debug)]
pub struct PairingCall {
    answer: std_mpsc::Receiver<Result<serde_json::Value, BusError>>,
}

impl PairingCall {
    /// Non-blocking poll for the daemon's answer; `None` while in flight.
    pub fn poll(&self) -> Option<Result<serde_json::Value, BusError>> {
        match self.answer.try_recv() {
            Ok(answer) => Some(answer),
            Err(std_mpsc::TryRecvError::Empty) => None,
            Err(std_mpsc::TryRecvError::Disconnected) => {
                Some(Err(BusError::Transport("the bridge stopped".to_owned())))
            }
        }
    }
}

/// A pending `daemon.stop`.
#[derive(Debug)]
pub struct DaemonStop {
    answer: std_mpsc::Receiver<Result<(), BusError>>,
    result: Option<Result<(), String>>,
}

impl DaemonStop {
    /// The daemon's answer once it arrived: `Ok` when it accepted the stop,
    /// else why not. `None` while it is pending.
    pub fn poll(&mut self) -> Option<Result<(), String>> {
        if self.result.is_none() {
            self.result = match self.answer.try_recv() {
                Ok(answer) => Some(answer.map_err(|error| error.message())),
                Err(std_mpsc::TryRecvError::Empty) => None,
                Err(std_mpsc::TryRecvError::Disconnected) => {
                    Some(Err("the bridge stopped".to_owned()))
                }
            };
        }
        self.result.clone()
    }

    /// Waits up to `limit` for the answer (application quit only).
    pub fn wait(&mut self, limit: std::time::Duration) -> Option<Result<(), String>> {
        if self.result.is_none()
            && let Ok(answer) = self.answer.recv_timeout(limit)
        {
            self.result = Some(answer.map_err(|error| error.message()));
        }
        self.poll()
    }
}

/// The SDK-backed source of one scope.
pub struct SdkSource {
    bridge: Bridge,
    scope: Scope,
    inbox: std_mpsc::Receiver<Delivery>,
    transport:
        (crate::completion::CompletionSender<TransportAnswer>, std_mpsc::Receiver<TransportAnswer>),
    video_transport: (
        crate::completion::CompletionSender<VideoTransportAnswer>,
        std_mpsc::Receiver<VideoTransportAnswer>,
    ),
    last_seq: u64,
    /// Phrases the bridge moved here, not yet taken.
    phrases: std_mpsc::Receiver<Handoff>,
    /// The phrase of the running creation ceremony, once handed over.
    parked: Option<Handoff>,
    /// The creation ceremony last reported, while its phrase may be out.
    running: Option<String>,
    /// The ceremony whose phrase was given to the screen (once each).
    given: Option<String>,
    audit: std::sync::Arc<PhraseAudit>,
}

impl std::fmt::Debug for SdkSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SdkSource")
            .field("scope", &self.scope)
            .field("last_seq", &self.last_seq)
            .finish()
    }
}

impl SdkSource {
    fn attach(
        bridge: Bridge,
        scope: Scope,
        wake: ramflux_desktop_core::source::SourceWake,
    ) -> Self {
        let (outbox, inbox) = std_mpsc::channel();
        let (handoff, phrases) = std_mpsc::channel();
        bridge.send(Command::Attach {
            scope: scope.clone(),
            outbox: crate::completion::CompletionSender::new(outbox, wake.clone()),
            phrases: crate::completion::CompletionSender::new(handoff, wake.clone()),
        });
        let audit = bridge.audit().clone();
        let (transport_tx, transport_rx) = std_mpsc::channel();
        let (video_transport_tx, video_transport_rx) = std_mpsc::channel();
        Self {
            bridge,
            scope,
            inbox,
            transport: (
                crate::completion::CompletionSender::new(transport_tx, wake.clone()),
                transport_rx,
            ),
            video_transport: (
                crate::completion::CompletionSender::new(video_transport_tx, wake),
                video_transport_rx,
            ),
            last_seq: 0,
            phrases,
            parked: None,
            running: None,
            given: None,
            audit,
        }
    }

    /// Moves what the bridge handed over into the one parked slot, erasing
    /// every phrase that is not the running ceremony's (an earlier
    /// ceremony's, a second of the same, or one that ended unseen).
    fn settle_phrases(&mut self) {
        while let Ok(handoff) = self.phrases.try_recv() {
            let wanted = self.running.as_deref() == Some(handoff.ceremony_id.as_str())
                && self.given.as_deref() != Some(handoff.ceremony_id.as_str());
            if wanted {
                if let Some(older) = self.parked.replace(handoff) {
                    self.audit.wipe(older.phrase);
                }
            } else {
                self.audit.wipe(handoff.phrase);
            }
        }
        let stale = self
            .parked
            .as_ref()
            .is_some_and(|parked| self.running.as_deref() != Some(parked.ceremony_id.as_str()));
        if stale && let Some(parked) = self.parked.take() {
            self.audit.wipe(parked.phrase);
        }
    }

    /// The scope served.
    pub fn scope(&self) -> &Scope {
        &self.scope
    }

    /// The last sequence number handed out (the scope's cursor).
    pub fn last_seq(&self) -> u64 {
        self.last_seq
    }
}

impl Source for SdkSource {
    fn submit(&mut self, effect: Effect) {
        self.bridge.send(Command::Effect { scope: self.scope.clone(), effect });
    }

    fn drain(&mut self, _now: Timestamp) -> Vec<EventEnvelope> {
        let mut envelopes = Vec::new();
        while let Ok(delivery) = self.inbox.try_recv() {
            self.last_seq += 1;
            if let DomainEvent::CeremonyUpdated(ceremony) = &delivery.event {
                // The words are the screen's only while the phrase is out:
                // from the hide on (or once the ceremony ends) they are not.
                let showing =
                    matches!(ceremony.phase, CeremonyPhase::Prepared | CeremonyPhase::PhraseReady);
                self.running = showing.then(|| ceremony.ceremony_id.clone());
                if matches!(ceremony.phase, CeremonyPhase::Prepared) {
                    self.given = None;
                }
            }
            envelopes.push(EventEnvelope::new(self.last_seq, delivery.at, delivery.event));
        }
        // After the events, so a phrase that arrived with its ceremony is
        // kept and one whose ceremony ended meanwhile is erased now.
        self.settle_phrases();
        envelopes
    }

    fn focus(&mut self, context: Option<&ContextId>) {
        self.bridge.send(Command::Focus { scope: self.scope.clone(), context: context.cloned() });
    }

    fn request_bodies(&mut self, moments: &[MomentId]) {
        if !moments.is_empty() {
            self.bridge
                .send(Command::Bodies { scope: self.scope.clone(), moments: moments.to_vec() });
        }
    }

    fn request_older(&mut self, context: &ContextId) {
        self.bridge.send(Command::Older { scope: self.scope.clone(), context: context.clone() });
    }

    fn request_call_transport(&mut self, call: &CallId) {
        self.bridge.send(Command::CallTransport {
            scope: self.scope.clone(),
            call_id: call.clone(),
            reply: self.transport.0.clone(),
        });
    }

    fn take_call_transport(&mut self) -> Option<(CallId, Result<CallTransport, String>)> {
        self.transport.1.try_recv().ok()
    }

    fn request_call_video_transport(&mut self, call: &CallId) {
        self.bridge.send(Command::CallVideoTransport {
            scope: self.scope.clone(),
            call_id: call.clone(),
            reply: self.video_transport.0.clone(),
        });
    }

    fn take_call_video_transport(
        &mut self,
    ) -> Option<(CallId, Result<CallVideoTransport, String>)> {
        self.video_transport.1.try_recv().ok()
    }

    /// The phrase the bridge moved here for the running creation ceremony,
    /// once. It is parsed in place (no copy); a phrase that is not 24 list
    /// words is erased and never shown.
    fn recovery_phrase_ready(&self) -> bool {
        self.parked.is_some()
    }

    fn take_recovery_phrase(&mut self) -> Option<RecoveryPhrase> {
        self.settle_phrases();
        let handoff = self.parked.take()?;
        self.given = Some(handoff.ceremony_id);
        match RecoveryPhrase::parse(handoff.phrase) {
            Ok(phrase) => {
                self.audit.take();
                Some(phrase)
            }
            Err(_) => {
                // Dropped inside `parse`, which erases it.
                self.audit.reject();
                None
            }
        }
    }
}

impl Drop for SdkSource {
    fn drop(&mut self) {
        self.running = None;
        self.settle_phrases();
        self.bridge.send(Command::Detach { scope: self.scope.clone() });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::completion::CompletionSender;
    use ramflux_desktop_core::SourceStatus;
    use ramflux_desktop_core::source::SourceWake;
    use std::{
        future::Future,
        pin::pin,
        sync::Arc,
        task::{Context, Waker},
    };

    #[test]
    fn every_completion_channel_notifies_and_phrase_ownership_survives_late_handoff() {
        let wake = SourceWake::default();
        let (out, inbox) = std_mpsc::channel();
        let (phrase_tx, phrases) = std_mpsc::channel();
        let (media_tx, media_rx) = std_mpsc::channel();
        let (video_tx, video_rx) = std_mpsc::channel();
        let mut source = SdkSource {
            bridge: Bridge::start(SdkConfig::new("/nonexistent/wake.sock")).expect("bridge"),
            scope: Scope::Daemon,
            inbox,
            transport: (CompletionSender::new(media_tx, wake.clone()), media_rx),
            video_transport: (CompletionSender::new(video_tx, wake.clone()), video_rx),
            last_seq: 0,
            phrases,
            parked: None,
            running: None,
            given: None,
            audit: Arc::default(),
        };
        let delivery = CompletionSender::new(out, wake.clone());
        let handoff = CompletionSender::new(phrase_tx, wake.clone());
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        let mut waiter = pin!(wake.notified());
        assert!(waiter.as_mut().poll(&mut cx).is_pending());
        delivery
            .send(Delivery {
                at: Timestamp(0),
                event: DomainEvent::SourceStatusChanged(SourceStatus::Connected),
            })
            .expect("delivery");
        assert!(waiter.as_mut().poll(&mut cx).is_ready());
        assert_eq!(source.drain(Timestamp(0)).len(), 1);
        // A phrase whose ceremony was superseded is wiped, never parked.
        source.running = Some("running".into());
        handoff
            .send(Handoff {
                ceremony_id: "stale".into(),
                phrase: ramflux_desktop_test::fake_custody::phrase().into(),
            })
            .expect("stale");
        assert!(pin!(wake.notified()).as_mut().poll(&mut cx).is_ready());
        assert!(source.drain(Timestamp(0)).is_empty());
        assert!(!source.recovery_phrase_ready());
        handoff
            .send(Handoff {
                ceremony_id: "running".into(),
                phrase: ramflux_desktop_test::fake_custody::phrase().into(),
            })
            .expect("phrase");
        assert!(pin!(wake.notified()).as_mut().poll(&mut cx).is_ready());
        assert!(source.drain(Timestamp(0)).is_empty(), "phrase-only completion");
        assert!(source.recovery_phrase_ready());
        assert!(source.take_recovery_phrase().is_some());
        assert!(source.take_recovery_phrase().is_none());
        assert_eq!(source.audit.taken(), 1);
        source.transport.0.send((CallId::new("call"), Err("unavailable".into()))).expect("media");
        assert!(pin!(wake.notified()).as_mut().poll(&mut cx).is_ready());
        assert!(source.drain(Timestamp(0)).is_empty());
        assert!(source.take_call_transport().is_some());
    }
}
