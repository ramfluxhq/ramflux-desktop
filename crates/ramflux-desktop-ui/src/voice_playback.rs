// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Application-wide voice message playback controller and audio backend registry.
//!
//! Coordinates single-active-clip playback across conversation timelines,
//! download-then-play queuing, global `1x / 1.5x / 2x` speed cycling,
//! sample-accurate waveform scrubbing, automatic pause/refusal during active
//! 1:1 calls or account locks, and sequential auto-play of the next
//! chronological voice message upon natural `100%` completion.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::{App, AppContext as _, Context, Entity, Global, Task};
use ramflux_desktop_core::{
    CallState, ContextId, MomentId, ObjectId, Store, TransferState, methods,
};
use ramflux_desktop_media::voice_note::{
    CpalVoiceBackend, PlaybackRate, PlayerSnapshot, VoiceAudioBackend, VoicePlayer,
};

use crate::app::ChangeSet;

const PLAYBACK_POLL_INTERVAL: Duration = Duration::from_millis(40);

/// Returns whether `store` currently has an active or connecting 1:1 voice/video call.
#[must_use]
pub fn has_live_call(store: &Store) -> bool {
    store.calls().any(|c| matches!(c.state, CallState::Connecting | CallState::Active))
}

/// Reason a voice message could not play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoicePlayFailure {
    /// A live 1:1 voice or video call is currently active.
    InCall,
    /// Audio file or speaker device could not be opened/decoded.
    DecodeOrDevice,
    /// Pulling or retrying the voice message failed or was refused.
    TransferFailed,
}

/// Request to toggle or start playback of a specific voice message bubble.
#[derive(Debug, Clone)]
pub struct PlayRequest {
    /// Owning conversation context.
    pub context_id: ContextId,
    /// Owning message moment.
    pub moment_id: MomentId,
    /// Underlying encrypted media object id.
    pub object_id: ObjectId,
    /// Local decrypted audio file path, if already downloaded.
    pub local_path: Option<String>,
    /// True if a live 1:1 call is currently running.
    pub in_active_call: bool,
    /// True when a download for this object is already actively in flight
    /// (`Preparing` or `Transferring`), so no new `PullObject` intent is emitted.
    pub already_in_flight: bool,
}

/// Parameters identifying a voice message scrub operation.
#[derive(Debug, Clone)]
pub struct SeekRequest<'a> {
    /// Owning conversation or MLS group context.
    pub context_id: ContextId,
    /// Moment ID of the voice message bubble.
    pub moment_id: MomentId,
    /// Backing attachment object ID.
    pub object_id: ObjectId,
    /// Cached decrypted file path on disk, if downloaded.
    pub local_path: Option<&'a str>,
    /// Target scrub fraction (`0.0..=1.0`).
    pub fraction: f32,
}

/// Outcome of pressing Play/Pause on a voice message bubble.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToggleOutcome {
    /// Playback started or resumed immediately from local disk.
    Playing,
    /// Active playback was paused.
    Paused,
    /// File is not yet on local disk; queued for auto-play as soon as download completes.
    AwaitingDownload,
    /// Refused because a 1:1 voice/video call is active.
    BlockedInCall,
    /// Decoding or opening the speaker failed.
    Failed,
}

/// Snapshot of how a specific moment's voice message bubble should render.
#[derive(Debug, Clone, PartialEq)]
pub struct BubblePlaybackState {
    /// Actively playing on the speaker right now.
    pub playing: bool,
    /// Queued to auto-play as soon as attachment download finishes.
    pub awaiting_download: bool,
    /// Loaded in the player (playing or paused mid-clip).
    pub is_current: bool,
    /// Current elapsed position in milliseconds.
    pub position_ms: u64,
    /// Normalized playhead progress in `0.0..=1.0`.
    pub progress: f32,
    /// Global playback speed (`1x`, `1.5x`, `2x`).
    pub rate: PlaybackRate,
    /// Failure associated with the last play attempt on this moment, if any.
    pub failure: Option<VoicePlayFailure>,
}

struct ActiveClip {
    context_id: ContextId,
    moment_id: MomentId,
    object_id: ObjectId,
    player: VoicePlayer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingStage {
    /// Queued by play tap; awaiting synchronous `IntentRoot` dispatch acknowledgement.
    AwaitingDispatch,
    /// `PullObject`, `RetryTransfer`, or `ResumeTransfer` was accepted by policy;
    /// awaiting the object's next `ObjectUpserted` or bridge `EffectFailed`.
    Submitted,
    /// Active transfer progress (`Preparing`, `Transferring`, or `Waiting`) was observed.
    InFlight,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingClip {
    context_id: ContextId,
    moment_id: MomentId,
    object_id: ObjectId,
    stage: PendingStage,
    failures_seen: u64,
}

/// GPUI entity managing voice message playback for one application context.
pub struct VoicePlayback {
    backend: Arc<dyn VoiceAudioBackend>,
    rate: PlaybackRate,
    active: Option<ActiveClip>,
    pending: Option<PendingClip>,
    auto_advance_from: Option<(ContextId, MomentId)>,
    started_after_download: Option<(ContextId, MomentId)>,
    failure: Option<(MomentId, VoicePlayFailure)>,
    poll_task: Option<Task<()>>,
}

struct VoiceRuntime {
    backend: Arc<dyn VoiceAudioBackend>,
    playback: Entity<VoicePlayback>,
}

impl Global for VoiceRuntime {}

/// Installs a custom [`VoiceAudioBackend`] (such as `MemoryVoiceBackend` in
/// headless GPUI tests) for `cx`. Stops any existing playback cleanly.
pub fn install_voice_backend(backend: Arc<dyn VoiceAudioBackend>, cx: &mut App) {
    if cx.has_global::<VoiceRuntime>() {
        let prev = cx.global::<VoiceRuntime>().playback.clone();
        prev.update(cx, |p, cx| {
            p.stop_all(cx);
            p.backend = backend.clone();
        });
        cx.global_mut::<VoiceRuntime>().backend = backend;
        return;
    }
    let b = backend.clone();
    let playback = cx.new(|_| VoicePlayback::new(b));
    cx.set_global(VoiceRuntime { backend, playback });
}

fn ensure_runtime(cx: &mut App) {
    if !cx.has_global::<VoiceRuntime>() {
        let backend: Arc<dyn VoiceAudioBackend> = Arc::new(CpalVoiceBackend::new());
        let b = backend.clone();
        let playback = cx.new(|_| VoicePlayback::new(b));
        cx.set_global(VoiceRuntime { backend, playback });
    }
}

/// Returns the active [`VoiceAudioBackend`] for `cx`.
#[must_use]
pub fn audio_backend(cx: &mut App) -> Arc<dyn VoiceAudioBackend> {
    ensure_runtime(cx);
    cx.global::<VoiceRuntime>().backend.clone()
}

/// Returns the shared [`VoicePlayback`] entity for `cx`.
#[must_use]
pub fn playback_entity(cx: &mut App) -> Entity<VoicePlayback> {
    ensure_runtime(cx);
    cx.global::<VoiceRuntime>().playback.clone()
}

impl VoicePlayback {
    fn new(backend: Arc<dyn VoiceAudioBackend>) -> Self {
        Self {
            backend,
            rate: PlaybackRate::Rate1x,
            active: None,
            pending: None,
            auto_advance_from: None,
            started_after_download: None,
            failure: None,
            poll_task: None,
        }
    }

    /// Global speed setting (`1x`, `1.5x`, `2x`).
    #[must_use]
    pub fn rate(&self) -> PlaybackRate {
        self.rate
    }

    /// Cycles global playback speed `1x -> 1.5x -> 2x -> 1x` and applies it to
    /// any loaded clip immediately.
    pub fn cycle_rate(&mut self, cx: &mut Context<Self>) -> PlaybackRate {
        self.rate = self.rate.cycle();
        if let Some(active) = self.active.as_mut() {
            active.player.set_rate(self.rate);
        }
        cx.notify();
        self.rate
    }

    /// Stops any playing clip and clears pending auto-play state.
    pub fn stop_all(&mut self, cx: &mut Context<Self>) {
        let changed = self.active.is_some()
            || self.pending.is_some()
            || self.auto_advance_from.is_some()
            || self.started_after_download.is_some();
        self.active = None;
        self.pending = None;
        self.auto_advance_from = None;
        self.started_after_download = None;
        self.poll_task = None;
        if changed {
            cx.notify();
        }
    }

    /// Pauses any currently playing voice message (for example when starting
    /// microphone recording in the composer).
    pub fn pause_active(&mut self, cx: &mut Context<Self>) {
        self.pending = None;
        self.auto_advance_from = None;
        self.poll_task = None;
        if let Some(active) = self.active.as_mut() {
            active.player.pause();
            cx.notify();
        }
    }

    /// Reads the render state for `moment_id` and `object_id`.
    pub fn bubble_state(
        &mut self,
        moment_id: &MomentId,
        object_id: &ObjectId,
    ) -> BubblePlaybackState {
        let awaiting_download = self
            .pending
            .as_ref()
            .is_some_and(|p| &p.moment_id == moment_id || &p.object_id == object_id);
        let failure =
            self.failure.as_ref().and_then(|(mid, err)| (mid == moment_id).then_some(*err));

        if let Some(active) = self.active.as_mut()
            && (&active.moment_id == moment_id || &active.object_id == object_id)
        {
            let snap: PlayerSnapshot = active.player.snapshot();
            return BubblePlaybackState {
                playing: snap.playing,
                awaiting_download,
                is_current: true,
                position_ms: snap.position_ms,
                progress: snap.progress,
                rate: self.rate,
                failure,
            };
        }

        BubblePlaybackState {
            playing: false,
            awaiting_download,
            is_current: false,
            position_ms: 0,
            progress: 0.0,
            rate: self.rate,
            failure,
        }
    }

    /// Toggles Play/Pause for `req` (or queues download-then-play if `local_path` is absent).
    pub fn toggle_play(&mut self, req: PlayRequest, cx: &mut Context<Self>) -> ToggleOutcome {
        self.auto_advance_from = None;
        if req.in_active_call {
            self.stop_all(cx);
            self.failure = Some((req.moment_id, VoicePlayFailure::InCall));
            cx.notify();
            return ToggleOutcome::BlockedInCall;
        }

        if self.failure.as_ref().is_some_and(|(mid, _)| mid == &req.moment_id) {
            self.failure = None;
        }

        if let Some(active) = self.active.as_mut()
            && active.moment_id == req.moment_id
        {
            self.pending = None;
            if active.player.snapshot().playing {
                active.player.pause();
                self.poll_task = None;
                cx.notify();
                return ToggleOutcome::Paused;
            }
            return match active.player.play() {
                Ok(()) => {
                    self.arm_poll(cx);
                    cx.notify();
                    ToggleOutcome::Playing
                }
                Err(_) => {
                    self.active = None;
                    self.poll_task = None;
                    self.failure = Some((req.moment_id, VoicePlayFailure::DecodeOrDevice));
                    cx.notify();
                    ToggleOutcome::Failed
                }
            };
        }

        // Starting another voice note pauses/replaces any currently playing one.
        self.active = None;
        self.poll_task = None;

        if let Some(path) = req.local_path.as_deref().filter(|p| Path::new(p).is_file()) {
            self.pending = None;
            self.start_from_file(req.context_id, req.moment_id, req.object_id, Path::new(path), cx)
        } else {
            if self.pending.as_ref().is_some_and(|p| p.moment_id == req.moment_id) {
                self.pending = None;
                cx.notify();
                return ToggleOutcome::Paused;
            }
            self.pending = Some(PendingClip {
                context_id: req.context_id,
                moment_id: req.moment_id,
                object_id: req.object_id,
                stage: if req.already_in_flight {
                    PendingStage::InFlight
                } else {
                    PendingStage::AwaitingDispatch
                },
                failures_seen: u64::MAX,
            });
            cx.notify();
            ToggleOutcome::AwaitingDownload
        }
    }

    /// Starts playing `moment_id` unconditionally (used for sequential auto-play
    /// and download-complete continuation).
    pub fn start_or_queue(&mut self, req: PlayRequest, cx: &mut Context<Self>) -> ToggleOutcome {
        self.auto_advance_from = None;
        if req.in_active_call {
            self.stop_all(cx);
            return ToggleOutcome::BlockedInCall;
        }
        self.active = None;
        self.poll_task = None;
        if let Some(path) = req.local_path.as_deref().filter(|p| Path::new(p).is_file()) {
            self.pending = None;
            self.start_from_file(req.context_id, req.moment_id, req.object_id, Path::new(path), cx)
        } else {
            self.pending = Some(PendingClip {
                context_id: req.context_id,
                moment_id: req.moment_id,
                object_id: req.object_id,
                stage: if req.already_in_flight {
                    PendingStage::InFlight
                } else {
                    PendingStage::AwaitingDispatch
                },
                failures_seen: u64::MAX,
            });
            cx.notify();
            ToggleOutcome::AwaitingDownload
        }
    }

    /// Records that `IntentRoot` accepted and submitted a `PullObject`,
    /// `RetryTransfer`, or `ResumeTransfer` for `object_id`.
    pub fn transfer_request_submitted(
        &mut self,
        object_id: &ObjectId,
        failures_total: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.pending.as_mut() else { return };
        if &pending.object_id != object_id {
            return;
        }
        pending.stage = PendingStage::Submitted;
        pending.failures_seen = failures_total;
        cx.notify();
    }

    /// Records that `IntentRoot` refused a `PullObject`, `RetryTransfer`, or
    /// `ResumeTransfer` for `object_id`, immediately clearing `pending` and
    /// surfacing a visible playback failure rather than leaving a stuck spinner.
    pub fn transfer_request_refused(&mut self, object_id: &ObjectId, cx: &mut Context<Self>) {
        let Some(pending) = self.pending.as_ref() else { return };
        if &pending.object_id != object_id {
            return;
        }
        let moment_id = pending.moment_id.clone();
        self.pending = None;
        self.failure = Some((moment_id, VoicePlayFailure::TransferFailed));
        cx.notify();
    }

    fn start_from_file(
        &mut self,
        context_id: ContextId,
        moment_id: MomentId,
        object_id: ObjectId,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> ToggleOutcome {
        let mut player = match VoicePlayer::open_file(self.backend.clone(), path, self.rate) {
            Ok(p) => p,
            Err(_) => {
                self.failure = Some((moment_id, VoicePlayFailure::DecodeOrDevice));
                cx.notify();
                return ToggleOutcome::Failed;
            }
        };
        if player.play().is_err() {
            self.failure = Some((moment_id, VoicePlayFailure::DecodeOrDevice));
            cx.notify();
            return ToggleOutcome::Failed;
        }
        self.failure = None;
        self.active = Some(ActiveClip { context_id, moment_id, object_id, player });
        self.arm_poll(cx);
        cx.notify();
        ToggleOutcome::Playing
    }

    /// Scrubs `req.moment_id` to `req.fraction` (`0.0..=1.0`). If `req.moment_id`
    /// is not currently loaded but `req.local_path` exists on disk, loads it
    /// paused at `req.fraction` so scrubbing works before or during playback.
    pub fn seek_clip(&mut self, req: SeekRequest<'_>, cx: &mut Context<Self>) {
        if let Some(active) = self.active.as_mut()
            && active.moment_id == req.moment_id
        {
            active.player.seek_fraction(req.fraction);
            cx.notify();
            return;
        }
        if let Some(path) = req.local_path.filter(|p| Path::new(p).is_file()) {
            self.active = None;
            self.poll_task = None;
            if let Ok(mut player) =
                VoicePlayer::open_file(self.backend.clone(), Path::new(path), self.rate)
            {
                player.seek_fraction(req.fraction);
                self.active = Some(ActiveClip {
                    context_id: req.context_id,
                    moment_id: req.moment_id,
                    object_id: req.object_id,
                    player,
                });
                cx.notify();
            }
        }
    }

    /// Reconciles pending downloads and live-call interruptions against `store`.
    pub fn reconcile_store(
        &mut self,
        store: &Store,
        changes: Option<&ChangeSet>,
        cx: &mut Context<Self>,
    ) {
        if !ramflux_desktop_core::projection::conversations::is_visible(store)
            || has_live_call(store)
        {
            self.stop_all(cx);
            return;
        }

        let Some(mut pending) = self.pending.clone() else { return };
        let object_changed = changes
            .is_none_or(|set| set.is_reset() || set.domain().objects.contains(&pending.object_id));

        if pending.failures_seen < store.failures_total() {
            let pull_failed = store.failures_since(pending.failures_seen).iter().any(|failure| {
                matches!(failure.method.as_str(), methods::OBJECT_PULL | methods::OBJECT_RETRY)
            });
            if pull_failed {
                self.pending = None;
                self.failure = Some((pending.moment_id, VoicePlayFailure::TransferFailed));
                cx.notify();
                return;
            }
        }

        let Some(obj) = store.object(&pending.object_id) else {
            if pending.stage != PendingStage::AwaitingDispatch && object_changed {
                self.pending = None;
                self.failure = Some((pending.moment_id, VoicePlayFailure::TransferFailed));
                cx.notify();
            }
            return;
        };

        if matches!(
            obj.transfer,
            TransferState::Preparing { .. }
                | TransferState::Transferring { .. }
                | TransferState::Waiting
        ) {
            if pending.stage != PendingStage::InFlight {
                pending.stage = PendingStage::InFlight;
                self.pending = Some(pending);
            }
            return;
        }

        match &obj.transfer {
            TransferState::Complete => {
                if let Some(path) = obj.local_path.as_deref().filter(|p| Path::new(p).is_file()) {
                    self.pending = None;
                    let outcome = self.start_from_file(
                        pending.context_id.clone(),
                        pending.moment_id.clone(),
                        pending.object_id,
                        Path::new(path),
                        cx,
                    );
                    if outcome == ToggleOutcome::Playing {
                        self.started_after_download = Some((pending.context_id, pending.moment_id));
                    }
                } else if pending.stage != PendingStage::Submitted || object_changed {
                    // Never leave a spinner stuck on `Complete` without a readable file on disk.
                    self.pending = None;
                    self.failure = Some((pending.moment_id, VoicePlayFailure::DecodeOrDevice));
                    cx.notify();
                }
            }
            TransferState::Expired | TransferState::Removed | TransferState::NotOnThisDevice => {
                self.pending = None;
                cx.notify();
            }
            TransferState::Failed { .. } => {
                if pending.stage == PendingStage::Submitted && !object_changed {
                    return;
                }
                self.pending = None;
                self.failure = Some((pending.moment_id, VoicePlayFailure::TransferFailed));
                cx.notify();
            }
            _ => {}
        }
    }

    /// Consumes and returns `moment_id` once when a queued download completed
    /// and started playing in `expected_context`, allowing `Conversation` to
    /// mark incoming voice notes as played only when audio actually plays.
    pub fn take_started_after_download(
        &mut self,
        expected_context: &ContextId,
    ) -> Option<MomentId> {
        if self.started_after_download.as_ref().is_some_and(|(ctx, _)| ctx == expected_context) {
            self.started_after_download.take().map(|(_, mid)| mid)
        } else {
            None
        }
    }

    /// Consumes and returns `(context_id, completed_moment_id)` once when the
    /// active voice message reached 100% naturally, allowing `Conversation` to
    /// auto-play the next chronological voice message.
    pub fn take_auto_advance(&mut self, expected_context: &ContextId) -> Option<MomentId> {
        if self.auto_advance_from.as_ref().is_some_and(|(ctx, _)| ctx == expected_context) {
            self.auto_advance_from.take().map(|(_, mid)| mid)
        } else {
            None
        }
    }

    /// Advances playback state once (called by the 40 ms timer and available
    /// to deterministic headless GPUI tests after stepping `MemoryVoiceBackend`).
    pub fn poll_tick(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(active) = self.active.as_mut() else {
            self.poll_task = None;
            return false;
        };
        if active.player.take_finished_naturally() {
            let finished = (active.context_id.clone(), active.moment_id.clone());
            self.active = None;
            self.poll_task = None;
            self.auto_advance_from = Some(finished);
            cx.notify();
            return false;
        }
        let still_playing = active.player.snapshot().playing;
        cx.notify();
        if !still_playing {
            self.poll_task = None;
        }
        still_playing
    }

    fn arm_poll(&mut self, cx: &mut Context<Self>) {
        let task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(PLAYBACK_POLL_INTERVAL).await;
                let keep_going =
                    this.update(cx, |playback, cx| playback.poll_tick(cx)).unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        });
        self.poll_task = Some(task);
    }
}
