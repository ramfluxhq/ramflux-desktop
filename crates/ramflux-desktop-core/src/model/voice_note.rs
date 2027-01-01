// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Voice message domain model, MIME allowlist, duration formatting, and
//! 64-bar waveform normalization.

use serde::{Deserialize, Serialize};

use crate::ids::ObjectId;

/// Allowlisted voice message MIME types.
pub const VOICE_NOTE_AUDIO_MIMES: [&str; 8] = [
    "audio/ogg",
    "audio/ogg; codecs=opus",
    "audio/opus",
    "audio/mp4",
    "audio/mp4; codecs=\"mp4a.40.2\"",
    "audio/m4a",
    "audio/x-m4a",
    "audio/aac",
];

/// Client-side minimum voice message duration (`< 500 ms` discarded as accidental tap).
pub const VOICE_NOTE_MIN_DURATION_MS: u64 = 500;
/// Protocol maximum voice message duration (`24h = 86,400,000 ms`).
pub const VOICE_NOTE_MAX_DURATION_MS: u64 = 86_400_000;
/// Canonical waveform bar count rendered and sent on wire.
pub const DEFAULT_WAVEFORM_SAMPLES: usize = 64;
/// Maximum waveform array length accepted by `validate_media_fields`.
pub const MAX_WAVEFORM_SAMPLES: usize = 100;

/// Returns whether `mime` is an allowlisted voice message MIME type.
#[must_use]
pub fn is_voice_note_mime(mime: &str) -> bool {
    let trimmed = mime.trim().to_ascii_lowercase();
    if VOICE_NOTE_AUDIO_MIMES.contains(&trimmed.as_str()) {
        return true;
    }
    let base = trimmed.split(';').next().unwrap_or("").trim();
    matches!(
        base,
        "audio/ogg" | "audio/opus" | "audio/mp4" | "audio/m4a" | "audio/x-m4a" | "audio/aac"
    )
}

/// Formats a voice message duration in milliseconds into `"m:ss"` (or `"h:mm:ss"`).
///
/// `1..=999 ms` rounds up to `"0:01"`.
#[must_use]
pub fn format_voice_duration(duration_ms: u64) -> String {
    let secs = if duration_ms == 0 {
        0
    } else if duration_ms < 1000 {
        1
    } else {
        duration_ms / 1000
    };
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, (secs % 3600) / 60, secs % 60)
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}

/// Parses `"m:ss"` or `"h:mm:ss"` duration text into milliseconds as a fallback
/// when an incoming payload omits integer `duration_ms`.
#[must_use]
pub fn parse_duration_text_ms(text: &str) -> Option<u64> {
    let parts: Vec<&str> = text.trim().split(':').collect();
    match parts.as_slice() {
        [m, s] => {
            let mins: u64 = m.parse().ok()?;
            let secs: u64 = s.parse().ok()?;
            if secs >= 60 {
                return None;
            }
            Some((mins.saturating_mul(60).saturating_add(secs)).saturating_mul(1000))
        }
        [h, m, s] => {
            let hours: u64 = h.parse().ok()?;
            let mins: u64 = m.parse().ok()?;
            let secs: u64 = s.parse().ok()?;
            if mins >= 60 || secs >= 60 {
                return None;
            }
            Some(
                (hours
                    .saturating_mul(3600)
                    .saturating_add(mins.saturating_mul(60))
                    .saturating_add(secs))
                .saturating_mul(1000),
            )
        }
        _ => None,
    }
}

/// Normalizes any incoming or recorded waveform slice to `64` bars in `0..=100`.
#[must_use]
pub fn normalize_waveform_bars(raw: &[u8]) -> Vec<u8> {
    if raw.is_empty() {
        return vec![0; DEFAULT_WAVEFORM_SAMPLES];
    }
    if raw.len() == DEFAULT_WAVEFORM_SAMPLES {
        return raw.iter().map(|&b| b.min(100)).collect();
    }
    (0..DEFAULT_WAVEFORM_SAMPLES)
        .map(|i| {
            let start = (i * raw.len()) / DEFAULT_WAVEFORM_SAMPLES;
            let end = (((i + 1) * raw.len()) / DEFAULT_WAVEFORM_SAMPLES)
                .max(start.saturating_add(1))
                .min(raw.len());
            let slice = &raw[start..end];
            if slice.is_empty() {
                0
            } else {
                let sum: u32 = slice.iter().map(|&b| u32::from(b.min(100))).sum();
                ((sum + (slice.len() as u32 / 2)) / (slice.len() as u32)).min(100) as u8
            }
        })
        .collect()
}

/// Voice message metadata attached to a [`super::MessagePayload`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VoiceNoteView {
    /// Underlying encrypted attachment object identifier.
    pub object_id: ObjectId,
    /// Declared voice note MIME type (`"audio/mp4"`, `"audio/ogg"`, etc.).
    pub mime_type: String,
    /// Encrypted/plaintext attachment size in bytes.
    pub size: u64,
    /// Duration in milliseconds (`>= 1`).
    pub duration_ms: u64,
    /// Optional server-formatted duration string (`"0:12"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_text: Option<String>,
    /// 64 normalized amplitude bars (`0..=100`).
    #[serde(default)]
    pub waveform: Vec<u8>,
}

/// Progress sub-phase of an in-flight on-device voice transcription.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceTranscriptPhase {
    /// Downloading or decrypting the E2EE voice attachment locally.
    FetchingAudio,
    /// Fetching and SHA-256 verifying the first-time speech model bundle or language pack.
    DownloadingModel,
    /// Running on-device VAD, language identification, and speech-to-text inference.
    #[default]
    Transcribing,
}

impl VoiceTranscriptPhase {
    /// Parses a wire `"phase"` or `"status"` token into a [`VoiceTranscriptPhase`].
    #[must_use]
    pub fn from_token(token: &str) -> Option<Self> {
        match token.trim() {
            "fetching_audio" => Some(Self::FetchingAudio),
            "downloading_model" => Some(Self::DownloadingModel),
            "transcribing" => Some(Self::Transcribing),
            _ => None,
        }
    }
}

/// On-device voice message speech-to-text transcript state.
///
/// `Debug` redacts `Ready::text` (`text_len`) so transcript plaintext never
/// leaks into `tracing` or diagnostic logs.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum VoiceTranscriptView {
    /// Transcription is currently running.
    Loading {
        /// Current sub-phase (`fetching_audio`, `downloading_model`, or `transcribing`).
        #[serde(default)]
        phase: VoiceTranscriptPhase,
        /// Optional bounded progress percentage (`0..=100`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        progress_pct: Option<u8>,
    },
    /// Completed speech-to-text transcript stored in the encrypted account vault.
    Ready {
        /// Transcribed plaintext (never logged in `Debug`).
        text: String,
        /// Detected or hinted spoken language code (`"zh"`, `"en"`, etc.).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
        /// Language pack identifier used for inference (`"zh"`, `"en-ru-uk"`, etc.).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_pack: Option<String>,
        /// Unix timestamp (milliseconds) when the transcript was persisted.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        transcribed_at_ms: Option<i64>,
    },
    /// Silero VAD or beam decoding found no intelligible speech in the clip.
    NoSpeech,
    /// Transcription failed closed (corrupt audio, offline missing attachment, or digest refusal).
    Failed {
        /// Optional typed error code (`"voice_audio_invalid"`, `"attachment_unavailable_offline"`, etc.).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_code: Option<String>,
    },
}

/// Alias for [`VoiceTranscriptView`] matching state terminology across clients.
pub type VoiceTranscriptState = VoiceTranscriptView;

impl std::fmt::Debug for VoiceTranscriptView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Loading { phase, progress_pct } => f
                .debug_struct("Loading")
                .field("phase", phase)
                .field("progress_pct", progress_pct)
                .finish(),
            Self::Ready { text, language, model_pack, transcribed_at_ms } => f
                .debug_struct("Ready")
                .field("text_len", &text.len())
                .field("language", language)
                .field("model_pack", model_pack)
                .field("transcribed_at_ms", transcribed_at_ms)
                .finish(),
            Self::NoSpeech => f.write_str("NoSpeech"),
            Self::Failed { error_code } => {
                f.debug_struct("Failed").field("error_code", error_code).finish()
            }
        }
    }
}

impl VoiceTranscriptView {
    /// Returns `true` when this transcript is in the [`Self::Ready`] state.
    #[must_use]
    pub const fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }

    /// Returns the transcribed text when [`Self::Ready`].
    #[must_use]
    pub fn ready_text(&self) -> Option<&str> {
        match self {
            Self::Ready { text, .. } => Some(text.as_str()),
            _ => None,
        }
    }

    /// Parses a wire `"voice_transcript"` JSON projection, RPC response, or
    /// `"voice.transcript.updated"` frame into [`Self`].
    ///
    /// Returns `None` when `value` is not an object, carries an unrecognized
    /// status, or is a metadata-only `"ready"` journal frame that omits `"text"`
    /// (allowing the stream translator to trigger a targeted read instead of
    /// clobbering or inventing text).
    #[must_use]
    pub fn from_wire(value: &serde_json::Value) -> Option<Self> {
        let obj = value.as_object()?;
        let status = obj
            .get("status")
            .and_then(serde_json::Value::as_str)
            .or_else(|| obj.get("phase").and_then(serde_json::Value::as_str))?
            .trim();
        let opt_str = |key: &str| {
            obj.get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let progress_pct = obj
            .get("progress_pct")
            .or_else(|| obj.get("progressPct"))
            .and_then(serde_json::Value::as_u64)
            .map(|n| u8::try_from(n.min(100)).unwrap_or(100));
        match status {
            "fetching_audio" | "downloading_model" | "transcribing" | "loading" => {
                let phase = obj
                    .get("phase")
                    .and_then(serde_json::Value::as_str)
                    .and_then(VoiceTranscriptPhase::from_token)
                    .or_else(|| VoiceTranscriptPhase::from_token(status))
                    .unwrap_or(VoiceTranscriptPhase::Transcribing);
                Some(Self::Loading { phase, progress_pct })
            }
            "ready" => {
                let raw_text = obj.get("text")?.as_str()?.trim();
                if raw_text.is_empty() {
                    return Some(Self::NoSpeech);
                }
                let transcribed_at_ms = obj
                    .get("transcribed_at_ms")
                    .or_else(|| obj.get("transcribedAtMs"))
                    .or_else(|| obj.get("updated_at_ms"))
                    .and_then(serde_json::Value::as_i64);
                Some(Self::Ready {
                    text: raw_text.to_owned(),
                    language: opt_str("language"),
                    model_pack: opt_str("model_pack").or_else(|| opt_str("modelPack")),
                    transcribed_at_ms,
                })
            }
            "no_speech" => Some(Self::NoSpeech),
            "failed" | "error" => Some(Self::Failed {
                error_code: opt_str("error_code")
                    .or_else(|| opt_str("errorCode"))
                    .or_else(|| opt_str("reason_code"))
                    .or_else(|| opt_str("code"))
                    .or_else(|| opt_str("reason")),
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_duration_rounds_subsecond_to_one_second() {
        assert_eq!(format_voice_duration(0), "0:00");
        assert_eq!(format_voice_duration(1), "0:01");
        assert_eq!(format_voice_duration(999), "0:01");
        assert_eq!(format_voice_duration(1_000), "0:01");
        assert_eq!(format_voice_duration(12_340), "0:12");
        assert_eq!(format_voice_duration(65_900), "1:05");
        assert_eq!(format_voice_duration(3_661_000), "1:01:01");
    }

    #[test]
    fn waveform_resamples_and_clamps_to_64_bars() {
        assert_eq!(normalize_waveform_bars(&[]).len(), 64);
        let short = vec![10, 50, 120, 90];
        let norm = normalize_waveform_bars(&short);
        assert_eq!(norm.len(), 64);
        assert!(norm.iter().all(|&b| b <= 100));
        assert!(norm.contains(&100));
    }

    #[test]
    fn mime_allowlist_accepts_ogg_opus_and_mp4_aac_only() {
        for ok in VOICE_NOTE_AUDIO_MIMES {
            assert!(is_voice_note_mime(ok), "must accept {ok}");
        }
        assert!(is_voice_note_mime("AUDIO/MP4"));
        assert!(!is_voice_note_mime("video/mp4"));
        assert!(!is_voice_note_mime("image/webp"));
        assert!(!is_voice_note_mime("application/octet-stream"));
    }

    #[test]
    fn voice_transcript_wire_parsing_and_debug_redaction() {
        use serde_json::json;

        let dl = VoiceTranscriptView::from_wire(&json!({
            "status": "downloading_model",
            "phase": "downloading_model",
            "progress_pct": 45
        }));
        assert_eq!(
            dl,
            Some(VoiceTranscriptView::Loading {
                phase: VoiceTranscriptPhase::DownloadingModel,
                progress_pct: Some(45),
            })
        );

        let ready = VoiceTranscriptView::from_wire(&json!({
            "status": "ready",
            "text": "  Secret meeting notes at 4pm  ",
            "language": "en",
            "model_pack": "en-ru-uk",
            "transcribed_at_ms": 1_798_700_000_123_i64
        }))
        .expect("ready transcript");
        assert_eq!(ready.ready_text(), Some("Secret meeting notes at 4pm"));
        let dbg = format!("{ready:?}");
        assert!(
            !dbg.contains("Secret meeting notes"),
            "Debug must redact transcript plaintext: {dbg}"
        );
        assert!(dbg.contains("text_len"));

        // Metadata-only journal frame without `"text"` returns None so caller fetches full row.
        assert_eq!(
            VoiceTranscriptView::from_wire(&json!({
                "status": "ready",
                "language": "zh"
            })),
            None
        );

        // Empty `"ready"` text normalizes to `NoSpeech` (zero fake text).
        assert_eq!(
            VoiceTranscriptView::from_wire(&json!({
                "status": "ready",
                "text": "   "
            })),
            Some(VoiceTranscriptView::NoSpeech)
        );
        assert_eq!(
            VoiceTranscriptView::from_wire(&json!({ "status": "no_speech", "text": "" })),
            Some(VoiceTranscriptView::NoSpeech)
        );
        assert_eq!(
            VoiceTranscriptView::from_wire(&json!({
                "status": "failed",
                "error_code": "voice_audio_invalid"
            })),
            Some(VoiceTranscriptView::Failed { error_code: Some("voice_audio_invalid".into()) })
        );
    }
}
