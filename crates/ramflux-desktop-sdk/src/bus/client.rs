// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! One multiplexed request connection for one scope (the daemon, or one
//! account).
//!
//! The SDK's `LocalBusClient` keeps many requests in flight on one
//! connection and hands each answer to its request by request id, so a
//! scope needs one connection, not a pool. The connection opens lazily and
//! is replaced after it broke; a request that missed its deadline leaves it
//! open (a late answer is dropped by its id, never read as another
//! request's).
//!
//! Every frame carries its deadline and, when it changes state, its retry
//! key. A keyed request whose answer was lost (broken connection, missed
//! deadline) is sent once more with the same key: the daemon then answers
//! from its saved body or joins the live lifecycle execution. Requests without a key are
//! not resent here; read recovery, events and explicit actions own later attempts.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ramflux_desktop_core::AccountId;
use ramflux_sdk::custody::pairing::LocalCredentialProvider;
use ramflux_sdk::{LocalBusClient, LocalBusFrame, LocalBusFrameKind};
use serde_json::Value;
use tokio::sync::{Mutex, Semaphore, mpsc};

use super::attended::{ArmGuard, CodeBusy, CodeGate};
use super::deadline::{Deadlines, deadline_ms};
use super::{BusError, BusRequest};

/// Requests one connection keeps in flight (the SDK client refuses more).
pub const MAX_IN_FLIGHT: usize = 64;

/// Extra wait past a deadline before the client gives up by itself (the SDK
/// client already stops at the deadline; this only bounds a client that
/// never resolves).
const DEADLINE_GRACE: Duration = Duration::from_millis(500);

/// The request connection of one scope. Cheap to clone.
#[derive(Clone)]
pub struct BusClient {
    inner: Arc<Inner>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ConnectionState {
    pub(crate) generation: u64,
    pub(crate) connected: bool,
}

/// The event the daemon sends to every connection attached to an account
/// whose app lock changed (another client locked or unlocked it, or its
/// deadline passed).
pub(crate) const APP_LOCK_CHANGED: &str = "account.app_lock.changed";

/// Connection-wide account session fan-out (`deleted`, `remote_deleted`,
/// `unlinked`, `removed`, `locked`, `unlocked`).
pub(crate) const SESSION_CHANGED: &str = "account.session.changed";

/// An `account.app_lock.changed` or `account.session.changed` event that
/// reached a request connection.
#[derive(Debug, Clone)]
pub(crate) struct AppLockEvent {
    /// The event method (`APP_LOCK_CHANGED` or `SESSION_CHANGED`).
    pub(crate) method: String,
    /// The account the frame named.
    pub(crate) account: Option<String>,
    pub(crate) body: Value,
}

struct OpenConnection {
    generation: u64,
    client: LocalBusClient,
    observer: Option<tokio::task::AbortHandle>,
    /// Whether this connection's loss has been reported. A loss is reported
    /// exactly once, by whoever finds it first: the observer on the end of
    /// the stream, or `forget` when a request finds the connection broken
    /// (which aborts the observer before it can).
    down: Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for OpenConnection {
    fn drop(&mut self) {
        if let Some(observer) = &self.observer {
            observer.abort();
        }
    }
}

struct Inner {
    socket: PathBuf,
    connect_timeout: Duration,
    deadlines: Deadlines,
    /// The open connection and its generation.
    link: Mutex<Option<OpenConnection>>,
    status: Option<mpsc::UnboundedSender<ConnectionState>>,
    /// Where the app lock events of this connection go (an observer is
    /// only started for a client with a status or an event receiver).
    lock_events: Option<mpsc::UnboundedSender<AppLockEvent>>,
    /// The attended account code of this connection (the daemon may ask for
    /// it on any connection of the scope).
    gate: Option<Arc<CodeGate>>,
    generations: AtomicU64,
    next_id: AtomicU64,
    slots: Semaphore,
    approval: super::approval::Approval,
}

impl BusClient {
    /// A client of `socket`; nothing connects until the first request.
    pub fn new(socket: PathBuf, connect_timeout: Duration, deadlines: Deadlines) -> Self {
        Self::with_status(socket, connect_timeout, deadlines, None, None, None)
    }

    pub(crate) fn with_status(
        socket: PathBuf,
        connect_timeout: Duration,
        deadlines: Deadlines,
        status: Option<mpsc::UnboundedSender<ConnectionState>>,
        lock_events: Option<mpsc::UnboundedSender<AppLockEvent>>,
        gate: Option<Arc<CodeGate>>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                socket,
                connect_timeout,
                deadlines,
                link: Mutex::new(None),
                status,
                lock_events,
                gate,
                generations: AtomicU64::new(0),
                next_id: AtomicU64::new(1),
                slots: Semaphore::new(MAX_IN_FLIGHT),
                approval: super::approval::Approval::default(),
            }),
        }
    }

    /// The approval this client checks before transmitting message-class
    /// requests (not enforced until [`Approval::enforce`]).
    pub(crate) fn approval(&self) -> &super::approval::Approval {
        &self.inner.approval
    }

    /// Requests that hold a slot now: sent and not yet answered (tests).
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn in_flight(&self) -> usize {
        MAX_IN_FLIGHT - self.inner.slots.available_permits()
    }

    /// The budgets this client puts on its requests.
    pub fn deadlines(&self) -> Deadlines {
        self.inner.deadlines
    }

    /// How many connections this client has opened so far (one, unless a
    /// connection broke).
    pub fn connections_opened(&self) -> u64 {
        self.inner.generations.load(Ordering::Relaxed)
    }

    /// Whether a connection is open now (not while one is being opened).
    pub(crate) fn is_connected(&self) -> bool {
        self.inner.link.try_lock().is_ok_and(|link| {
            link.as_ref()
                .is_some_and(|open| open.observer.as_ref().is_none_or(|task| !task.is_finished()))
        })
    }

    /// Drops the open connection, as a broken one is (tests).
    #[cfg(test)]
    pub(crate) async fn drop_connection(&self) {
        self.inner.link.lock().await.take();
    }

    /// Arms the attended account code for one configure of `account`; the
    /// daemon's code prompt is answered only while the guard lives, and only
    /// when `prompt` (the configure weakens the lock). `Ok(None)` when this
    /// connection has no gate. Refused while another configure holds it.
    pub(crate) fn arm_code(
        &self,
        account: AccountId,
        prompt: bool,
    ) -> Result<Option<ArmGuard>, CodeBusy> {
        self.inner.gate.as_ref().map(|gate| gate.arm(account, prompt)).transpose()
    }

    /// Whether a configure holds the attended gate (see [`Self::arm_code`]).
    pub(crate) fn code_busy(&self) -> bool {
        self.inner.gate.as_ref().is_some_and(|gate| gate.is_armed())
    }

    /// Opens the connection if there is none and returns its generation.
    pub(crate) async fn attach(&self) -> Result<u64, BusError> {
        self.connection().await.map(|(generation, _)| generation)
    }

    /// Sends one request and waits for its answer, at most until its
    /// deadline (twice, when a keyed request is resent).
    pub async fn call(&self, request: &BusRequest) -> Result<Value, BusError> {
        match self.once(request).await.1 {
            Err(error) if request.operation_id.is_some() && answer_lost(&error) => {
                self.once(request).await.1
            }
            other => other,
        }
    }

    /// Like [`call`](Self::call) without the keyed resend, and with the
    /// generation of the connection the request travelled on (0 when none
    /// was opened).
    pub(crate) async fn call_on_connection(
        &self,
        request: &BusRequest,
    ) -> (u64, Result<Value, BusError>) {
        self.once(request).await
    }

    async fn once(&self, request: &BusRequest) -> (u64, Result<Value, BusError>) {
        let _slot = match self.inner.slots.acquire().await {
            Ok(slot) => slot,
            Err(_) => {
                return (0, Err(BusError::Transport("request connection closed".to_owned())));
            }
        };
        let (generation, client) = match self.connection().await {
            Ok(open) => open,
            Err(error) => return (0, Err(error)),
        };
        // The approval names one connection: a request that reconnected is
        // checked against the connection it actually got.
        if !self.inner.approval.permits(&request.method, generation) {
            return (
                generation,
                Err(BusError::Daemon {
                    code: super::approval::GATE_CLOSED.to_owned(),
                    message: "messages are not approved on this connection".to_owned(),
                    retry_after_ms: None,
                    reason_code: None,
                    details: None,
                    cause: None,
                    code_attempts: None,
                }),
            );
        }
        (generation, self.exchange_once(request, generation, &client).await)
    }

    async fn exchange_once(
        &self,
        request: &BusRequest,
        generation: u64,
        client: &LocalBusClient,
    ) -> Result<Value, BusError> {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let answer = exchange(
            client,
            request,
            self.inner.deadlines,
            &format!("desk_{id}"),
            &self.inner.socket,
            "ordinary",
        )
        .await;
        if answer.as_ref().is_err_and(BusError::is_connection_lost) {
            self.forget(generation).await;
        }
        answer
    }

    async fn connection(&self) -> Result<(u64, LocalBusClient), BusError> {
        let mut link = self.inner.link.lock().await;
        if let Some(open) = link
            .as_ref()
            .filter(|open| open.observer.as_ref().is_none_or(|task| !task.is_finished()))
        {
            return Ok((open.generation, open.client.clone()));
        }
        link.take();
        let socket = &self.inner.socket;
        let connect = async {
            match &self.inner.gate {
                Some(gate) => {
                    let provider: Arc<dyn LocalCredentialProvider> = gate.clone();
                    LocalBusClient::connect_with_provider(socket, provider).await
                }
                None => LocalBusClient::connect(socket).await,
            }
        };
        let client = tokio::time::timeout(self.inner.connect_timeout, connect)
            .await
            .map_err(|_| {
                BusError::Transport("the daemon socket did not accept in time".to_owned())
            })?
            .map_err(BusError::from)?;
        let generation = self.inner.generations.fetch_add(1, Ordering::Relaxed) + 1;
        let down = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let observer =
            (self.inner.status.is_some() || self.inner.lock_events.is_some()).then(|| {
                let out = self.inner.status.clone();
                let locks = self.inner.lock_events.clone();
                if let Some(out) = &out {
                    let _ = out.send(ConnectionState { generation, connected: true });
                }
                let mut client = client.clone();
                let down = down.clone();
                tokio::spawn(async move {
                    // Ordinary connections have no subscription; their event receiver
                    // also closes on EOF, without a probe or a periodic request. The
                    // only events kept are the app lock's: the daemon sends them to
                    // every connection attached to the account, and a window with
                    // no account stream learns of a lock from them.
                    while let Ok(frame) = client.next_event().await {
                        if matches!(frame.method.as_str(), APP_LOCK_CHANGED | SESSION_CHANGED)
                            && let Some(locks) = &locks
                        {
                            let _ = locks.send(AppLockEvent {
                                method: frame.method,
                                account: frame.account_id.clone(),
                                body: frame.body,
                            });
                        }
                    }
                    if !down.swap(true, Ordering::SeqCst)
                        && let Some(out) = &out
                    {
                        let _ = out.send(ConnectionState { generation, connected: false });
                    }
                })
                .abort_handle()
            });
        *link = Some(OpenConnection { generation, client: client.clone(), observer, down });
        Ok((generation, client))
    }

    /// Drops the connection of `generation` if it is still the open one.
    async fn forget(&self, generation: u64) {
        let mut link = self.inner.link.lock().await;
        if link.as_ref().is_some_and(|open| open.generation == generation)
            && let Some(open) = link.take()
        {
            // Dropping it aborts the observer, which may not have seen the
            // end yet: the loss is reported here if nobody has.
            if !open.down.swap(true, Ordering::SeqCst)
                && let Some(out) = &self.inner.status
            {
                let _ = out.send(ConnectionState { generation, connected: false });
            }
        }
    }
}

/// Sends `request` as frame `request_id` on `client` and waits for its
/// answer, at most until its deadline.
pub(super) async fn exchange(
    client: &LocalBusClient,
    request: &BusRequest,
    deadlines: Deadlines,
    request_id: &str,
    socket: &Path,
    connection_class: &str,
) -> Result<Value, BusError> {
    let budget = deadlines.request_budget(&request.method, &request.body);
    // The secret-bearing body moves into the SDK client, which encodes and
    // drops it.
    let mut frame = LocalBusFrame::request(
        request_id,
        request.account.clone(),
        request.sdk_api,
        request.method.clone(),
        request.wire_body(),
    );
    frame.deadline_ms = Some(deadline_ms(budget));
    frame.operation_id.clone_from(&request.operation_id);
    // The whole response frame: a refusal keeps its typed reason and
    // details, which the convenience `request_frame` flattens to text.
    super::trace::record(socket, connection_class, &frame);
    tokio::time::timeout(budget + DEADLINE_GRACE, client.request_frame_response(frame))
        .await
        .unwrap_or_else(|_| {
            Err(ramflux_sdk::SdkError::LocalBus("request deadline exceeded".to_owned()))
        })
        .map_err(BusError::from)
        .and_then(|response| match response.kind {
            LocalBusFrameKind::Error => {
                Err(BusError::from_error_frame(response.error, &response.body))
            }
            _ => Ok(response.body),
        })
}

/// Whether the answer may have been lost after the daemon applied the
/// request.
fn answer_lost(error: &BusError) -> bool {
    matches!(error, BusError::Transport(_) | BusError::Timeout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ramflux_desktop_test::fake_bus::{FakeBus, Reply, socket_path};
    use serde_json::json;

    #[tokio::test]
    async fn a_connection_found_broken_by_a_request_is_still_reported_once() {
        let path = socket_path("client-report");
        let fake = FakeBus::start(&path, |_, _, _| Reply::Ok(json!({})));
        let (out, mut states) = mpsc::unbounded_channel();
        let client = BusClient::with_status(
            path,
            Duration::from_secs(5),
            Deadlines::uniform(Duration::from_secs(5)),
            Some(out),
            None,
            None,
        );
        let generation = client.attach().await.expect("connects");
        let first = states.recv().await.expect("a state");
        assert_eq!((first.generation, first.connected), (generation, true));
        // A request finds the connection broken and forgets it before the
        // observer has seen the end: the loss must still be reported.
        client.forget(generation).await;
        let lost = tokio::time::timeout(Duration::from_secs(10), states.recv())
            .await
            .expect("the loss is reported")
            .expect("the channel is open");
        assert_eq!((lost.generation, lost.connected), (generation, false));
        // Once: closing the daemon later reports nothing more for it.
        fake.shutdown();
        let next = client.attach().await;
        assert!(next.is_err(), "no daemon to connect to");
        assert!(states.try_recv().is_err(), "the loss is reported once");
    }

    #[tokio::test]
    async fn an_app_lock_event_on_a_request_connection_is_forwarded_and_others_are_not() {
        let path = socket_path("client-lock-event");
        let fake = FakeBus::start(&path, |_, _, _| Reply::Ok(json!({})));
        let (events, mut locks) = mpsc::unbounded_channel();
        let client = BusClient::with_status(
            path,
            Duration::from_secs(5),
            Deadlines::uniform(Duration::from_secs(5)),
            None,
            Some(events),
            None,
        );
        client.attach().await.expect("connects");
        // The fake may not have registered the connection yet: push again
        // until the event arrives.
        let mut received = None;
        for _ in 0..100 {
            fake.push_to_connections("acct", "message.received", json!({"x": 1}));
            fake.push_to_connections("acct", APP_LOCK_CHANGED, json!({"state": "locked"}));
            if let Ok(event) = tokio::time::timeout(Duration::from_millis(100), locks.recv()).await
            {
                received = event;
                break;
            }
        }
        let event = received.expect("the event is forwarded");
        assert_eq!(event.method, APP_LOCK_CHANGED);
        assert_eq!(event.account.as_deref(), Some("acct"));
        assert_eq!(event.body["state"], "locked");
        while let Ok(more) = locks.try_recv() {
            assert_eq!(more.body["state"], "locked", "an event of another topic is dropped");
        }
        // `account.session.changed` is also forwarded on request connections.
        let mut session_event = None;
        for _ in 0..100 {
            fake.push_to_connections("acct", "message.received", json!({"x": 2}));
            fake.push_to_connections(
                "acct",
                SESSION_CHANGED,
                json!({"local_account_id": "acct", "state": "remote_deleted", "reason": "account_deleted"}),
            );
            if let Ok(event) = tokio::time::timeout(Duration::from_millis(100), locks.recv()).await
            {
                session_event = event;
                break;
            }
        }
        let session = session_event.expect("session changed is forwarded");
        assert_eq!(session.method, SESSION_CHANGED);
        assert_eq!(session.account.as_deref(), Some("acct"));
        assert_eq!(session.body["state"], "remote_deleted");
        fake.shutdown();
    }
}
