// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The audio side of a call, driven by the store.
//!
//! The store says where a call is; the store handle makes the audio follow
//! (on every clock tick, for the rendered account):
//!
//! - an incoming call rings (and no call is under way): the ring tone plays
//!   until it stops ringing;
//! - a call becomes `active`: the handle asks the source for its live PCM
//!   transport (`call.transport.*`), once per call, and starts the audio
//!   driver (`cpal` 48 kHz mono 20 ms capture/playback) on it;
//! - muting zero-fills outbound PCM cleanly;
//! - the call ends (or another one takes its place, or the account locks):
//!   the audio driver stops and drops the transport, which closes
//!   `call.transport.close` on the daemon.
//!
//! Audio is a [`CallAudio`] the application installs: the computer's
//! microphone and speaker ([`DeviceAudio`]), or a stand-in in tests. Without
//! one nothing is played or captured, and the in-call bar says so.

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::thread::JoinHandle;
use std::time::Duration;

use parking_lot::Mutex;
use ramflux_desktop_core::{
    AccountId, CALL_PCM_SAMPLES, CallId, CallTransport, CallTransportStats, CallVideoTransport,
};
use ramflux_desktop_media::device::{self, DeviceChoice, Ringer, Streams};
use ramflux_desktop_media::{Capture as _, Playback as _, Quality};

/// Poll timeout for capture/playback worker threads so shutdown is responsive.
const IO_POLL_TIMEOUT: Duration = Duration::from_millis(50);
/// Consecutive all-zero captured frames before reporting microphone blocked (~2 s at 20 ms).
const SILENCE_BLOCKED_FRAMES: u32 = 100;

/// How a call sounds, as the in-call bar shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallQuality {
    /// Nothing heard from the peer yet.
    Connecting,
    /// Little loss and jitter.
    Good,
    /// Noticeable loss or jitter.
    Fair,
    /// Heavy loss or jitter.
    Poor,
    /// Nothing heard for a few seconds.
    Lost,
}

impl From<Quality> for CallQuality {
    fn from(quality: Quality) -> Self {
        match quality {
            Quality::Connecting => Self::Connecting,
            Quality::Good => Self::Good,
            Quality::Fair => Self::Fair,
            Quality::Poor => Self::Poor,
            Quality::Lost => Self::Lost,
        }
    }
}

/// Maps transport diagnostics from `call.transport.*` into a UI quality badge.
pub fn quality_from_stats(stats: &CallTransportStats) -> CallQuality {
    if stats.closed || stats.connection == "failed" || stats.connection == "disconnected" {
        return CallQuality::Lost;
    }
    if stats.decoded == 0 {
        return CallQuality::Connecting;
    }
    let total = stats.decoded.saturating_add(stats.packets_lost).max(1);
    let loss_pct = stats.packets_lost.saturating_mul(100) / total;
    let rtt = stats.ice_rtt_ms.unwrap_or(0);
    if loss_pct >= 8 || rtt >= 400 {
        CallQuality::Poor
    } else if loss_pct >= 3 || rtt >= 200 {
        CallQuality::Fair
    } else {
        CallQuality::Good
    }
}

/// What a running call's audio reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveStatus {
    /// How it sounds.
    pub quality: CallQuality,
    /// The microphone delivers only silence (access denied).
    pub microphone_blocked: bool,
}

/// A call's running audio. Dropping it stops it.
pub trait LiveCall {
    /// Mutes or unmutes the microphone.
    fn set_muted(&mut self, muted: bool);
    /// What it reports now.
    fn status(&self) -> LiveStatus;
}

/// The audio an application provides for calls.
pub trait CallAudio {
    /// Starts a call's audio over its live daemon PCM transport.
    ///
    /// # Errors
    ///
    /// Why the audio could not start (shown in the in-call bar).
    fn start(&self, transport: CallTransport) -> Result<Box<dyn LiveCall>, String>;

    /// Starts the ring tone; dropping the guard stops it. `None` when it
    /// cannot ring (the call still shows).
    fn ring(&self) -> Option<Box<dyn std::any::Any>>;
}

/// What the in-call bar shows about the audio of the current call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallAudioView {
    /// The call.
    pub call_id: CallId,
    /// The microphone is muted.
    pub muted: bool,
    /// The running audio's report; `None` before it runs.
    pub live: Option<LiveStatus>,
    /// Why there is no audio (no audio installed, the transport or the
    /// devices failed).
    pub error: Option<String>,
    /// Camera access was denied for a video-negotiated call.
    pub camera_blocked: bool,
}

/// Returns whether a video transport / capture error indicates denied camera access.
pub(super) fn is_camera_permission_error(reason: &str) -> bool {
    let lower = reason.to_ascii_lowercase();
    lower.contains("privacy_camera")
        || lower.contains("camera_permission")
        || lower.contains("camera_denied")
        || (lower.contains("camera")
            && (lower.contains("denied")
                || lower.contains("permission")
                || lower.contains("not authorized")
                || lower.contains("unauthorized")))
}

/// The audio and optional video link of the current call.
pub(super) struct CallLink {
    pub(super) account: AccountId,
    pub(super) call_id: CallId,
    pub(super) live: Option<Box<dyn LiveCall>>,
    pub(super) muted: bool,
    pub(super) error: Option<String>,
    /// The PCM transport was asked for (once per call).
    pub(super) requested: bool,
    /// The H.264 AVCC video transport was asked for (once per video-negotiated call).
    pub(super) video_requested: bool,
    /// Active video transport handle; dropped automatically on call end, lock, or switch.
    pub(super) video_transport: Option<CallVideoTransport>,
    /// Camera permission was denied during this call.
    pub(super) camera_blocked: bool,
}

impl CallLink {
    pub(super) fn new(account: AccountId, call_id: CallId) -> Self {
        Self {
            account,
            call_id,
            live: None,
            muted: false,
            error: None,
            requested: false,
            video_requested: false,
            video_transport: None,
            camera_blocked: false,
        }
    }

    pub(super) fn view(&self) -> CallAudioView {
        CallAudioView {
            call_id: self.call_id.clone(),
            muted: self.muted,
            live: self.live.as_ref().map(|live| live.status()),
            error: self.error.clone(),
            camera_blocked: self.camera_blocked,
        }
    }

    /// The transport arrived (or could not be opened): start the audio.
    pub(super) fn transport(
        &mut self,
        answer: Result<CallTransport, String>,
        audio: Option<&Rc<dyn CallAudio>>,
    ) {
        let started = match (answer, audio) {
            (Err(reason), _) => Err(reason),
            (Ok(_), None) => Err(NO_AUDIO.to_owned()),
            (Ok(transport), Some(audio)) => audio.start(transport),
        };
        match started {
            Ok(mut live) => {
                live.set_muted(self.muted);
                self.live = Some(live);
                self.error = None;
            }
            Err(reason) => self.error = Some(reason),
        }
    }

    pub(super) fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        if let Some(live) = self.live.as_mut() {
            live.set_muted(muted);
        }
    }
}

/// Locale key: no audio is installed (scenarios, tests).
pub const NO_AUDIO: &str = "call.audio.none";

/// The computer's default microphone and speaker.
#[derive(Debug, Default)]
pub struct DeviceAudio {
    choice: DeviceChoice,
}

impl DeviceAudio {
    /// Audio on the chosen devices (`DeviceChoice::default()`: the system's).
    pub fn new(choice: DeviceChoice) -> Self {
        Self { choice }
    }
}

struct DeviceCall {
    muted: Arc<AtomicBool>,
    mic_blocked: Arc<AtomicBool>,
    stats: Arc<Mutex<CallTransportStats>>,
    stop: Arc<AtomicBool>,
    capture_thread: Option<JoinHandle<()>>,
    playback_thread: Option<JoinHandle<()>>,
    _streams: Streams,
}

impl Drop for DeviceCall {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let capture = self.capture_thread.take();
        let playback = self.playback_thread.take();
        if capture.is_some() || playback.is_some() {
            // Join audio worker threads off the GPUI UI thread so call teardown
            // never blocks rendering while waiting for IO_POLL_TIMEOUT.
            let _ = std::thread::Builder::new().name("rf-call-audio-drop".to_owned()).spawn(
                move || {
                    if let Some(handle) = capture {
                        let _ = handle.join();
                    }
                    if let Some(handle) = playback {
                        let _ = handle.join();
                    }
                },
            );
        }
    }
}

impl LiveCall for DeviceCall {
    fn set_muted(&mut self, muted: bool) {
        self.muted.store(muted, Ordering::SeqCst);
    }

    fn status(&self) -> LiveStatus {
        let stats = self.stats.lock().clone();
        LiveStatus {
            quality: quality_from_stats(&stats),
            microphone_blocked: self.mic_blocked.load(Ordering::Relaxed),
        }
    }
}

impl CallAudio for DeviceAudio {
    fn start(&self, transport: CallTransport) -> Result<Box<dyn LiveCall>, String> {
        let (mut capture, mut playback, streams) =
            device::open(&self.choice).map_err(|error| error.to_string())?;
        let muted = Arc::new(AtomicBool::new(false));
        let mic_blocked = Arc::new(AtomicBool::new(false));
        let stats = transport.stats.clone();
        let stop = transport.stop.clone();

        // Take ownership of the channels; keep `stop` armed on drop.
        let capture_tx = transport.capture_tx.clone();
        let stop_cap = stop.clone();
        let muted_cap = muted.clone();
        let blocked_cap = mic_blocked.clone();
        let capture_thread = std::thread::Builder::new()
            .name("rf-call-capture".to_owned())
            .spawn(move || {
                let mut silent_frames: u32 = 0;
                while !stop_cap.load(Ordering::SeqCst) {
                    let Some(raw) = capture.next_frame(IO_POLL_TIMEOUT) else {
                        continue;
                    };
                    let frame = if muted_cap.load(Ordering::SeqCst) {
                        silent_frames = 0;
                        blocked_cap.store(false, Ordering::Relaxed);
                        [0_i16; CALL_PCM_SAMPLES]
                    } else {
                        if raw.iter().all(|s| *s == 0) {
                            silent_frames = silent_frames.saturating_add(1);
                            if silent_frames >= SILENCE_BLOCKED_FRAMES {
                                blocked_cap.store(true, Ordering::Relaxed);
                            }
                        } else {
                            silent_frames = 0;
                            blocked_cap.store(false, Ordering::Relaxed);
                        }
                        raw
                    };
                    if capture_tx.try_send(frame).is_err() && stop_cap.load(Ordering::SeqCst) {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        let stop_play = stop.clone();
        let playback_thread = std::thread::Builder::new()
            .name("rf-call-playback".to_owned())
            .spawn(move || {
                // Move `transport` here so `playback_rx` stays alive until shutdown
                // and `CallTransport::drop` sets `stop` on exit.
                let transport = transport;
                while !stop_play.load(Ordering::SeqCst) {
                    match transport.playback_rx.recv_timeout(IO_POLL_TIMEOUT) {
                        Ok(frame) => playback.play(&frame),
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        Ok(Box::new(DeviceCall {
            muted,
            mic_blocked,
            stats,
            stop,
            capture_thread: Some(capture_thread),
            playback_thread: Some(playback_thread),
            _streams: streams,
        }))
    }

    fn ring(&self) -> Option<Box<dyn std::any::Any>> {
        Ringer::start(self.choice.output.as_deref())
            .ok()
            .map(|ringer| Box::new(ringer) as Box<dyn std::any::Any>)
    }
}
