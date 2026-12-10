// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Shared helpers for the adapter tests.

#![allow(dead_code)]

pub mod fake_bus;
pub mod task_world;

use std::future::Future as _;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Wake, Waker};
use std::time::{Duration, Instant};

use ramflux_desktop_core::source::SourceWake;
use ramflux_desktop_core::{EventEnvelope, Source, Store, Timestamp};
use ramflux_desktop_sdk::{Deadlines, SdkConfig, SdkHub, SdkSource};

// Not every test target uses every helper (the live tests use none of the fake).
#[allow(unused_imports)]
pub use fake_bus::{FakeBus, Reply, frames, socket_path};

/// Fast timings for tests, with the desktop state (settings, media) in a
/// folder of the test's own (beside its socket), never the user's.
pub fn config(path: &std::path::Path) -> SdkConfig {
    let state = path.with_extension("state");
    let _ = std::fs::create_dir_all(&state);
    SdkConfig {
        settings_path: Some(state.join("settings.json")),
        connect_timeout: Duration::from_secs(2),
        deadlines: Deadlines::uniform(Duration::from_secs(3)),
        reconnect_backoff: Duration::from_millis(150),
        ..SdkConfig::new(path)
    }
}

/// The fixture answer for `method`, or an empty object.
pub fn fixture(method: &str) -> Reply {
    Reply::Ok(frames().get(method).cloned().unwrap_or_else(|| serde_json::json!({})))
}

/// How long a condition-based wait may take before the test fails. It only
/// bounds a failure; no test asserts speed.
pub const WAIT_LIMIT: Duration = Duration::from_secs(30);

/// The longest a woken wait sleeps without a completion before it checks its
/// condition again (for conditions on the fake daemon's side, which no
/// completion announces).
const WAKE_SLICE: Duration = Duration::from_millis(100);

/// Unparks the waiting test thread when the source announces a completion.
struct Unpark(std::thread::Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Blocks the current thread until `wake` announces a completion (one sent
/// before the call counts) or `slice` passes.
pub fn wait_for_wake(wake: &SourceWake, slice: Duration) {
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    if pin!(wake.notified()).poll(&mut cx).is_pending() {
        std::thread::park_timeout(slice);
    }
}

/// A store fed by one source, with every envelope kept.
pub struct Fed {
    pub source: SdkSource,
    pub store: Store,
    pub envelopes: Vec<EventEnvelope>,
    /// The hub's completion notification: waits block on it instead of
    /// sleeping between pumps.
    pub wake: Option<SourceWake>,
}

impl Fed {
    pub fn new(source: SdkSource) -> Self {
        Self { source, store: Store::new(), envelopes: Vec::new(), wake: None }
    }

    /// A store fed by `source`, woken by its hub's completions.
    pub fn woken(source: SdkSource, wake: SourceWake) -> Self {
        Self { wake: Some(wake), ..Self::new(source) }
    }

    /// Waits for the next completion (or a short pause without a wake).
    pub fn idle(&self) {
        match &self.wake {
            Some(wake) => wait_for_wake(wake, WAKE_SLICE),
            None => std::thread::sleep(Duration::from_millis(15)),
        }
    }

    /// Applies what has arrived.
    pub fn pump(&mut self) {
        for env in self.source.drain(Timestamp(0)) {
            let _ = self.store.apply(&env);
            self.envelopes.push(env);
        }
    }

    /// Pumps until `done` holds. The wall-clock limit only bounds a failure
    /// (a busy machine just takes longer); nothing is asserted about speed.
    /// With a wake, the loop is driven by the source's completions.
    pub fn until(&mut self, what: &str, done: impl Fn(&Store, &[EventEnvelope]) -> bool) {
        let deadline = Instant::now() + WAIT_LIMIT;
        loop {
            self.pump();
            if done(&self.store, &self.envelopes) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for: {what} (failures {:?}, rejections {:?}, status {:?}, source events {:?})",
                self.store.failures(),
                self.store.rejections(),
                self.store.source_status(),
                self.envelopes
                    .iter()
                    .filter(|e| matches!(
                        e.event,
                        ramflux_desktop_core::DomainEvent::SourceStatusChanged(_)
                    ))
                    .map(|e| format!("{}:{:?}", e.seq, e.event))
                    .collect::<Vec<_>>()
            );
            self.idle();
        }
    }

    /// Pumps for `ms` milliseconds.
    pub fn settle(&mut self, ms: u64) {
        let deadline = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < deadline {
            self.pump();
            std::thread::sleep(Duration::from_millis(15));
        }
        self.pump();
    }

    /// Names of every event received, in order.
    pub fn names(&self) -> Vec<String> {
        self.envelopes
            .iter()
            .map(|e| {
                format!("{:?}", e.event)
                    .split(['(', ' ', '{'])
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect()
    }
}

/// The directories a translator builds from the fixture's account answers
/// (nodes, account status, devices, identities, groups, conversations,
/// objects): what the planner reads routes from.
pub fn directory() -> ramflux_desktop_sdk::directory::Directory {
    use ramflux_desktop_sdk::plan::fetch::{Fetch, Paged};
    use ramflux_desktop_sdk::translate::Translator;
    let account = ramflux_desktop_core::AccountId::new("acct-main");
    let mut translator =
        Translator::new(ramflux_desktop_sdk::Scope::Account(account.clone()), "/tmp/rfd.sock");
    let frames = frames();
    for fetch in [
        Fetch::NodeList,
        Fetch::AccountStatus(account),
        Fetch::DeviceList,
        Fetch::first(Paged::Identities),
        Fetch::first(Paged::Groups),
        Fetch::first(Paged::Conversations),
    ] {
        let method = fetch.request(Some("acct-main")).method;
        let _ = translator.fetched(&fetch, &frames[&method], Timestamp(0));
    }
    translator.directory().clone()
}

/// Starts a hub on `path`.
pub fn hub(path: &std::path::Path) -> SdkHub {
    SdkHub::start(config(path)).expect("bridge")
}
