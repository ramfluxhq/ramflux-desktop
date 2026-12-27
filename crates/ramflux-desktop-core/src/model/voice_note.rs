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
}
