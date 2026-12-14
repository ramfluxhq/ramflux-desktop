// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The runtime-agnostic source abstraction.
//!
//! A source executes effects and produces domain events. A scenario-driven
//! mock and an SDK-backed implementation both satisfy this trait; neither the
//! trait nor core depends on an async runtime.

use crate::event::EventEnvelope;
use crate::ids::{CallId, ContextId, MomentId, Timestamp};
use crate::intent::Effect;
use crate::model::{CallTransport, CallVideoTransport};
use crate::recovery::RecoveryPhrase;

/// Executes effects and yields sequenced domain events.
pub trait Source {
    /// Accepts one effect for execution. Results arrive later through [`Source::drain`].
    fn submit(&mut self, effect: Effect);

    /// Returns every envelope due at or before `now`, in sequence order.
    fn drain(&mut self, now: Timestamp) -> Vec<EventEnvelope>;

    /// The context the user is looking at changed. A source that pulls
    /// (instead of being pushed) keeps that context fresh; others ignore it.
    fn focus(&mut self, _context: Option<&ContextId>) {}

    /// A view shows these message moments but their bodies are no longer in
    /// the store's bounded body cache. A source that can deliver them again
    /// does so (as `MomentUpdated` carrying the message payload); others
    /// ignore it, and the view keeps its placeholder.
    fn request_bodies(&mut self, _moments: &[MomentId]) {}

    /// A view reached the oldest message shown of `context`. A source that
    /// pages history delivers the older page (as `MomentAdded`); others
    /// ignore it.
    fn request_older(&mut self, _context: &ContextId) {}

    /// The audio driver needs a live PCM transport pipe for `call`
    /// (`call.transport.*`). It arrives through [`Source::take_call_transport`].
    /// A source without calls ignores it.
    fn request_call_transport(&mut self, _call: &CallId) {}

    /// A call transport asked for with [`Source::request_call_transport`] that
    /// has arrived, or why it could not be opened (a locale key).
    /// `None` while nothing arrived.
    fn take_call_transport(&mut self) -> Option<(CallId, Result<CallTransport, String>)> {
        None
    }

    /// The video driver needs a live H.264 AVCC video transport pipe for `call`
    /// (`call.transport.video_*`). It arrives through
    /// [`Source::take_call_video_transport`]. A source without video transport
    /// ignores it.
    fn request_call_video_transport(&mut self, _call: &CallId) {}

    /// A call video transport asked for with [`Source::request_call_video_transport`]
    /// that has arrived, or why it could not be opened (a locale key).
    /// `None` while nothing arrived.
    fn take_call_video_transport(
        &mut self,
    ) -> Option<(CallId, Result<CallVideoTransport, String>)> {
        None
    }

    /// Whether a phrase is waiting, without moving or copying its words.
    fn recovery_phrase_ready(&self) -> bool {
        false
    }

    /// The recovery phrase the daemon handed out once for the running
    /// creation ceremony (after the ceremony reported `PhraseReady`). It is
    /// secret, so it never travels as an event: the screen takes it here
    /// and drops it when the user hides it. `None` while nothing is
    /// waiting, and after it was taken: a source gives it out once.
    fn take_recovery_phrase(&mut self) -> Option<RecoveryPhrase> {
        None
    }
}

/// Coalesced completion notification, independent of any executor or clock.
/// The readiness bit and waiter are protected by the same lock so a send
/// between draining and registering cannot be lost.
#[derive(Clone, Default)]
pub struct SourceWake(std::sync::Arc<parking_lot::Mutex<WakeState>>);

impl std::fmt::Debug for SourceWake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SourceWake").finish_non_exhaustive()
    }
}

#[derive(Default)]
struct WakeState {
    ready: bool,
    waiter: Option<std::task::Waker>,
}

impl SourceWake {
    /// Announces a completion after publishing it to its channel.
    pub fn notify(&self) {
        let waiter = {
            let mut state = self.0.lock();
            state.ready = true;
            state.waiter.take()
        };
        if let Some(waiter) = waiter {
            waiter.wake();
        }
    }

    /// Waits for a completion, including one sent before registration.
    pub async fn notified(&self) {
        std::future::poll_fn(|cx| {
            let mut state = self.0.lock();
            if std::mem::take(&mut state.ready) {
                std::task::Poll::Ready(())
            } else {
                state.waiter = Some(cx.waker().clone());
                std::task::Poll::Pending
            }
        })
        .await
    }
}
