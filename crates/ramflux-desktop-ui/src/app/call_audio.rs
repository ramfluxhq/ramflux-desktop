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
use std::time::Duration;

use parking_lot::{Condvar, Mutex};
use ramflux_desktop_core::{
    AccountId, CALL_PCM_SAMPLES, CallId, CallTransport, CallTransportStats, CallVideoTransport,
};
use ramflux_desktop_media::device::{self, DeviceChoice, Ringer};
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
    /// Asynchronous audio device startup error, if opening the device failed.
    fn error(&self) -> Option<String> {
        None
    }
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
        let async_error = self.live.as_ref().and_then(|live| live.error());
        let error = self.error.clone().or(async_error);
        CallAudioView {
            call_id: self.call_id.clone(),
            muted: self.muted,
            live: if error.is_some() { None } else { self.live.as_ref().map(|live| live.status()) },
            error,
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
    open_error: Arc<Mutex<Option<String>>>,
}

impl Drop for DeviceCall {
    fn drop(&mut self) {
        // Signal the background audio opener/worker thread to stop and tear down
        // cpal streams off the GPUI UI thread (zero main-thread stall).
        self.stop.store(true, Ordering::SeqCst);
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

    fn error(&self) -> Option<String> {
        self.open_error.lock().clone()
    }
}

/// Guard that opens and runs `Ringer` on a background thread so CoreAudio/ALSA
/// device enumeration never blocks the GPUI UI thread.
struct AsyncRinger {
    stopped: Arc<(Mutex<bool>, Condvar)>,
}

impl Drop for AsyncRinger {
    fn drop(&mut self) {
        let (lock, condvar) = &*self.stopped;
        *lock.lock() = true;
        condvar.notify_all();
    }
}

impl CallAudio for DeviceAudio {
    fn start(&self, transport: CallTransport) -> Result<Box<dyn LiveCall>, String> {
        let choice = self.choice.clone();
        let muted = Arc::new(AtomicBool::new(false));
        let mic_blocked = Arc::new(AtomicBool::new(false));
        let stats = transport.stats.clone();
        let stop = transport.stop.clone();
        let open_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

        let stop_bg = stop.clone();
        let muted_bg = muted.clone();
        let blocked_bg = mic_blocked.clone();
        let error_bg = open_error.clone();
        // Open CoreAudio/ALSA devices off the GPUI UI thread so Bluetooth/HFP
        // initialization (100–400 ms) never stalls rendering.
        std::thread::Builder::new()
            .name("rf-call-audio-open".to_owned())
            .spawn(move || {
                if stop_bg.load(Ordering::SeqCst) {
                    return;
                }
                let (mut capture, mut playback, _streams) = match device::open(&choice) {
                    Ok(opened) => opened,
                    Err(error) => {
                        *error_bg.lock() = Some(error.to_string());
                        stop_bg.store(true, Ordering::SeqCst);
                        return;
                    }
                };
                if stop_bg.load(Ordering::SeqCst) {
                    return;
                }
                let capture_tx = transport.capture_tx.clone();
                let stop_cap = stop_bg.clone();
                let capture_thread = std::thread::Builder::new()
                    .name("rf-call-capture".to_owned())
                    .spawn(move || {
                        let mut silent_frames: u32 = 0;
                        while !stop_cap.load(Ordering::SeqCst) {
                            let Some(raw) = capture.next_frame(IO_POLL_TIMEOUT) else {
                                continue;
                            };
                            let frame = if muted_bg.load(Ordering::SeqCst) {
                                silent_frames = 0;
                                blocked_bg.store(false, Ordering::Relaxed);
                                [0_i16; CALL_PCM_SAMPLES]
                            } else {
                                if raw.iter().all(|s| *s == 0) {
                                    silent_frames = silent_frames.saturating_add(1);
                                    if silent_frames >= SILENCE_BLOCKED_FRAMES {
                                        blocked_bg.store(true, Ordering::Relaxed);
                                    }
                                } else {
                                    silent_frames = 0;
                                    blocked_bg.store(false, Ordering::Relaxed);
                                }
                                raw
                            };
                            if capture_tx.try_send(frame).is_err()
                                && stop_cap.load(Ordering::SeqCst)
                            {
                                break;
                            }
                        }
                    })
                    .ok();

                // Run playback loop on this thread; keep `transport` and
                // `_streams` alive until shutdown.
                let transport = transport;
                while !stop_bg.load(Ordering::SeqCst) {
                    match transport.playback_rx.recv_timeout(IO_POLL_TIMEOUT) {
                        Ok(frame) => playback.play(&frame),
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
                if let Some(handle) = capture_thread {
                    let _ = handle.join();
                }
            })
            .map_err(|e| e.to_string())?;

        Ok(Box::new(DeviceCall { muted, mic_blocked, stats, stop, open_error }))
    }

    fn ring(&self) -> Option<Box<dyn std::any::Any>> {
        let output = self.choice.output.clone();
        let stopped = Arc::new((Mutex::new(false), Condvar::new()));
        let stopped_bg = stopped.clone();
        std::thread::Builder::new()
            .name("rf-call-ringer".to_owned())
            .spawn(move || {
                let (lock, condvar) = &*stopped_bg;
                if *lock.lock() {
                    return;
                }
                let Ok(_ringer) = Ringer::start(output.as_deref()) else {
                    return;
                };
                let mut guard = lock.lock();
                while !*guard {
                    condvar.wait(&mut guard);
                }
            })
            .ok()?;
        Some(Box::new(AsyncRinger { stopped }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FailingLive(Option<String>);

    impl LiveCall for FailingLive {
        fn set_muted(&mut self, _: bool) {}
        fn status(&self) -> LiveStatus {
            LiveStatus { quality: CallQuality::Good, microphone_blocked: false }
        }
        fn error(&self) -> Option<String> {
            self.0.clone()
        }
    }

    #[test]
    fn call_link_view_surfaces_async_device_open_error() {
        let mut link = CallLink::new(AccountId::new("a"), CallId::new("c-1"));
        link.live = Some(Box::new(FailingLive(None)));
        let ok_view = link.view();
        assert!(ok_view.error.is_none());
        assert!(ok_view.live.is_some());

        link.live = Some(Box::new(FailingLive(Some("audio device unavailable".to_owned()))));
        let err_view = link.view();
        assert_eq!(err_view.error.as_deref(), Some("audio device unavailable"));
        assert!(err_view.live.is_none(), "live status cleared when async open fails");
    }
}
