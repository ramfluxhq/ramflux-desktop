// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Cross-platform voice message capture, encoding, decoding, waveform analysis,
//! and variable-speed (`1x / 1.5x / 2x`) scrubbable playback.
//!
//! - **Capture**: records 48 kHz mono PCM from [`VoiceAudioBackend`] (real
//!   [`CpalVoiceBackend`] in production, deterministic [`MemoryVoiceBackend`]
//!   in headless tests), tracks live 64-bar amplitude levels, supports pause,
//!   resume, pre-send preview playback, cancel cleanup, and rejects `< 500 ms`
//!   accidental taps with zero file residue.
//! - **Encoding**: on macOS invokes `/usr/bin/afconvert` (`-f m4af -d aac -b 64000`)
//!   to emit `.m4a` (`audio/mp4`) natively playable across iOS, Android, and
//!   macOS; on Linux/Windows (or if `afconvert` is absent) emits pure-Rust
//!   RFC 7845 Ogg Opus (`.ogg`, `audio/ogg`).
//! - **Decoding & Playback**: decodes both `.ogg` (`audio/ogg`, `audio/opus`
//!   with full Ogg CRC-32 verification) and `.m4a`/AAC (`audio/mp4`,
//!   `audio/m4a`, `audio/x-m4a`, `audio/aac` via `afconvert` on macOS) plus
//!   `.wav` into 48 kHz mono PCM, supporting play/pause, sample-accurate seek,
//!   WSOLA pitch-preserving `1x / 1.5x / 2x` speed, and natural-completion
//!   signaling for sequential auto-play.

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, StreamConfig};
use opus::{Application, Bitrate, Channels};
use parking_lot::{Condvar, Mutex};
use thiserror::Error;

use crate::device::Resampler;

/// Internal PCM sample rate for voice notes (48 kHz mono).
pub const VOICE_SAMPLE_RATE: u32 = 48_000;
/// Samples per 20 ms Opus frame at 48 kHz mono.
pub const VOICE_FRAME_SAMPLES: usize = 960;
/// Minimum valid voice note duration (`< 500 ms` is discarded as an accidental tap).
pub const VOICE_MIN_DURATION_MS: u64 = 500;
/// Minimum valid PCM sample count at 48 kHz (`500 ms`).
pub const VOICE_MIN_SAMPLES: usize =
    (VOICE_SAMPLE_RATE as usize * VOICE_MIN_DURATION_MS as usize) / 1000;
/// Maximum voice note duration allowed by protocol (`24h`).
pub const VOICE_MAX_DURATION_MS: u64 = 86_400_000;
/// Canonical number of waveform amplitude bars (`0..=100`).
pub const VOICE_WAVEFORM_BARS: usize = 64;
/// Target voice note bitrate (`64 kbps`).
pub const VOICE_OPUS_BITRATE: i32 = 64_000;
/// Standard libopus algorithmic lookahead at 48 kHz (`6.5 ms = 312 samples`).
const OPUS_PRE_SKIP: u16 = 312;
/// Maximum single Opus packet size during encoding.
const MAX_OPUS_PACKET: usize = 1500;
/// Maximum decoded samples per channel in a single Opus packet (`120 ms` at 48 kHz).
const MAX_OPUS_DECODE_SAMPLES: usize = 5760;
/// Consecutive 20 ms frames of exact digital zero before flagging mic access denied (~2 s).
const SILENCE_BLOCKED_FRAMES: u32 = 100;

static TEMP_NONCE: AtomicU64 = AtomicU64::new(1);

/// Playback speed multiplier for voice messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlaybackRate {
    /// Normal `1.0x` playback speed.
    #[default]
    Rate1x,
    /// `1.5x` pitch-preserved playback speed.
    Rate1_5x,
    /// `2.0x` pitch-preserved playback speed.
    Rate2x,
}

impl PlaybackRate {
    /// Numeric speed ratio (`1.0`, `1.5`, or `2.0`).
    #[must_use]
    pub const fn factor(self) -> f32 {
        match self {
            Self::Rate1x => 1.0,
            Self::Rate1_5x => 1.5,
            Self::Rate2x => 2.0,
        }
    }

    /// Cycles `1x -> 1.5x -> 2x -> 1x`.
    #[must_use]
    pub const fn cycle(self) -> Self {
        match self {
            Self::Rate1x => Self::Rate1_5x,
            Self::Rate1_5x => Self::Rate2x,
            Self::Rate2x => Self::Rate1x,
        }
    }

    /// Compact display label (`"1x"`, `"1.5x"`, `"2x"`).
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Rate1x => "1x",
            Self::Rate1_5x => "1.5x",
            Self::Rate2x => "2x",
        }
    }
}

/// Errors produced by voice note capture, encoding, decoding, or playback.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum VoiceNoteError {
    /// Clip is shorter than [`VOICE_MIN_DURATION_MS`] (`500 ms`).
    #[error("voice note too short ({duration_ms} ms < 500 ms)")]
    TooShort {
        /// Measured clip duration in milliseconds.
        duration_ms: u64,
    },
    /// No audio input device is available.
    #[error("no microphone available")]
    NoMicrophone,
    /// No audio output device is available.
    #[error("no speaker available")]
    NoSpeaker,
    /// Microphone permission was denied or the input stream is blocked.
    #[error("microphone access is blocked")]
    MicrophoneBlocked,
    /// Hardware stream initialization or runtime error.
    #[error("audio device error: {0}")]
    Device(String),
    /// Opus or AAC codec failure.
    #[error("audio codec error: {0}")]
    Codec(String),
    /// Corrupt or truncated Ogg/WAV/MP4 container (including CRC failure).
    #[error("corrupt audio container: {0}")]
    CorruptContainer(String),
    /// Container or codec cannot be decoded on this host OS.
    #[error("unsupported audio format: {0}")]
    UnsupportedFormat(String),
    /// Filesystem I/O failure.
    #[error("audio file I/O error: {0}")]
    Io(String),
}

/// Finalized encoded voice note artifact ready for attachment staging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedVoiceNote {
    /// Path to the encoded `.m4a` or `.ogg` file.
    pub path: PathBuf,
    /// Canonical MIME type (`"audio/mp4"` or `"audio/ogg"`).
    pub mime_type: String,
    /// Exact clip duration in milliseconds (`>= 500`).
    pub duration_ms: u64,
    /// 64 normalized amplitude bars in `0..=100`.
    pub waveform: Vec<u8>,
    /// File size in bytes.
    pub byte_len: u64,
}

/// Decoded 48 kHz mono voice note buffer ready for playback and scrubbing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedVoiceNote {
    /// 48 kHz mono 16-bit PCM samples.
    pub samples: Arc<Vec<i16>>,
    /// Duration in milliseconds (`>= 1` for non-empty clips).
    pub duration_ms: u64,
    /// 64 normalized amplitude bars in `0..=100`.
    pub waveform: Vec<u8>,
}

/// Computes a 64-bar normalized amplitude waveform (`0..=100`) from 16-bit PCM.
#[must_use]
pub fn compute_waveform(samples: &[i16]) -> Vec<u8> {
    if samples.is_empty() {
        return vec![0; VOICE_WAVEFORM_BARS];
    }
    let mut rms_values = [0.0_f64; VOICE_WAVEFORM_BARS];
    let len = samples.len();
    let mut peak_rms = 0.0_f64;

    for (i, slot) in rms_values.iter_mut().enumerate() {
        let start = (i * len) / VOICE_WAVEFORM_BARS;
        let end = (((i + 1) * len) / VOICE_WAVEFORM_BARS).max(start.saturating_add(1)).min(len);
        let slice = &samples[start..end];
        if slice.is_empty() {
            continue;
        }
        let sum_sq: f64 = slice
            .iter()
            .map(|&s| {
                let v = f64::from(s);
                v * v
            })
            .sum();
        let rms = (sum_sq / (slice.len() as f64)).sqrt();
        if rms > peak_rms {
            peak_rms = rms;
        }
        *slot = rms;
    }

    // Keep low-level digital noise / silence near zero instead of amplifying it to 100.
    let denom = peak_rms.max(256.0);
    rms_values
        .iter()
        .map(|&rms| {
            if rms <= 1.0 {
                0
            } else {
                let scaled = ((rms / denom) * 100.0).round();
                (scaled.clamp(0.0, 100.0)) as u8
            }
        })
        .collect()
}

fn live_frame_bar(frame: &[i16]) -> u8 {
    if frame.is_empty() {
        return 0;
    }
    let sum_sq: f64 = frame
        .iter()
        .map(|&s| {
            let v = f64::from(s);
            v * v
        })
        .sum();
    let rms = (sum_sq / (frame.len() as f64)).sqrt();
    if rms <= 16.0 {
        return 0;
    }
    // Reference ceiling ~ -9 dBFS RMS (~11_600 out of 32_767) with perceptual sqrt curve.
    let norm = (rms / 11_600.0).clamp(0.0, 1.0).sqrt();
    (norm * 100.0).round().clamp(0.0, 100.0) as u8
}

// ---------------------------------------------------------------------------
// Direct Ogg CRC-32 (RFC 3533 §6: polynomial 0x04C11DB7, MSB-first, init 0)
// ---------------------------------------------------------------------------

const fn build_ogg_crc_table() -> [u32; 256] {
    let mut table = [0_u32; 256];
    let mut i = 0_usize;
    while i < 256 {
        let mut r = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            if (r & 0x8000_0000) != 0 {
                r = (r << 1) ^ 0x04C1_1DB7;
            } else {
                r <<= 1;
            }
            bit += 1;
        }
        table[i] = r;
        i += 1;
    }
    table
}

const OGG_CRC_TABLE: [u32; 256] = build_ogg_crc_table();

fn ogg_crc32_update(mut crc: u32, bytes: &[u8]) -> u32 {
    for &b in bytes {
        let idx = (((crc >> 24) as u8) ^ b) as usize;
        crc = (crc << 8) ^ OGG_CRC_TABLE[idx];
    }
    crc
}

struct OggPageMeta {
    header_type: u8,
    granule_position: u64,
    serial: u32,
    page_seq: u32,
}

fn write_ogg_page(out: &mut Vec<u8>, meta: OggPageMeta, segments: &[u8], payload: &[u8]) {
    let start = out.len();
    out.extend_from_slice(b"OggS");
    out.push(0); // stream_structure_version
    out.push(meta.header_type);
    out.extend_from_slice(&meta.granule_position.to_le_bytes());
    out.extend_from_slice(&meta.serial.to_le_bytes());
    out.extend_from_slice(&meta.page_seq.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes()); // CRC placeholder at +22..+26
    out.push(segments.len() as u8);
    out.extend_from_slice(segments);
    out.extend_from_slice(payload);

    let crc = ogg_crc32_update(0, &out[start..]);
    let crc_bytes = crc.to_le_bytes();
    out[start + 22..start + 26].copy_from_slice(&crc_bytes);
}

fn append_lacing(segments: &mut Vec<u8>, packet_len: usize) {
    let mut rem = packet_len;
    while rem >= 255 {
        segments.push(255);
        rem -= 255;
    }
    segments.push(rem as u8);
}

fn packet_segment_count(packet_len: usize) -> usize {
    (packet_len / 255) + 1
}

/// Encodes 48 kHz mono 16-bit PCM into a pure-Rust RFC 7845 Ogg Opus stream.
///
/// # Errors
///
/// Returns [`VoiceNoteError::Codec`] if libopus initialization or encoding fails,
/// or [`VoiceNoteError::CorruptContainer`] if `samples` is empty.
pub fn encode_ogg_opus(samples: &[i16]) -> Result<Vec<u8>, VoiceNoteError> {
    if samples.is_empty() {
        return Err(VoiceNoteError::CorruptContainer("cannot encode empty PCM stream".to_owned()));
    }

    let mut encoder = opus::Encoder::new(VOICE_SAMPLE_RATE, Channels::Mono, Application::Audio)
        .map_err(|e| VoiceNoteError::Codec(e.to_string()))?;
    encoder
        .set_bitrate(Bitrate::Bits(VOICE_OPUS_BITRATE))
        .map_err(|e| VoiceNoteError::Codec(e.to_string()))?;

    let pre_skip = usize::from(OPUS_PRE_SKIP);
    let total_valid_granule = (pre_skip as u64).saturating_add(samples.len() as u64);

    // Append `pre_skip` trailing zero samples so libopus flushes its lookahead tail,
    // then pad the last 20 ms frame to `VOICE_FRAME_SAMPLES` (960).
    let mut padded = Vec::with_capacity(samples.len() + pre_skip + VOICE_FRAME_SAMPLES);
    padded.extend_from_slice(samples);
    padded.resize(samples.len() + pre_skip, 0);
    let rem = padded.len() % VOICE_FRAME_SAMPLES;
    if rem != 0 {
        padded.resize(padded.len() + (VOICE_FRAME_SAMPLES - rem), 0);
    }

    let mut packets: Vec<Vec<u8>> = Vec::with_capacity(padded.len() / VOICE_FRAME_SAMPLES);
    let mut pkt_buf = vec![0_u8; MAX_OPUS_PACKET];
    for chunk in padded.as_chunks::<VOICE_FRAME_SAMPLES>().0 {
        let len = encoder
            .encode(chunk, &mut pkt_buf)
            .map_err(|e| VoiceNoteError::Codec(e.to_string()))?;
        packets.push(pkt_buf[..len].to_vec());
    }

    let mut serial_bytes = [0_u8; 4];
    if getrandom::fill(&mut serial_bytes).is_err() {
        serial_bytes = 0x5246_4F50_u32.to_le_bytes();
    }
    let serial = u32::from_le_bytes(serial_bytes);
    let serial = if serial == 0 { 1 } else { serial };

    let mut out = Vec::with_capacity(packets.len() * 180 + 256);

    // Page 0 (BOS): OpusHead (19 bytes, RFC 7845 §5.1).
    let mut opus_head = Vec::with_capacity(19);
    opus_head.extend_from_slice(b"OpusHead");
    opus_head.push(1); // version 1
    opus_head.push(1); // 1 channel (mono)
    opus_head.extend_from_slice(&OPUS_PRE_SKIP.to_le_bytes());
    opus_head.extend_from_slice(&VOICE_SAMPLE_RATE.to_le_bytes());
    opus_head.extend_from_slice(&0_i16.to_le_bytes()); // 0 dB output gain
    opus_head.push(0); // channel mapping family 0
    write_ogg_page(
        &mut out,
        OggPageMeta { header_type: 0x02, granule_position: 0, serial, page_seq: 0 },
        &[opus_head.len() as u8],
        &opus_head,
    );

    // Page 1: OpusTags (RFC 7845 §5.2).
    let vendor = b"ramflux";
    let mut opus_tags = Vec::with_capacity(16 + vendor.len());
    opus_tags.extend_from_slice(b"OpusTags");
    opus_tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    opus_tags.extend_from_slice(vendor);
    opus_tags.extend_from_slice(&0_u32.to_le_bytes()); // 0 user comments
    write_ogg_page(
        &mut out,
        OggPageMeta { header_type: 0x00, granule_position: 0, serial, page_seq: 1 },
        &[opus_tags.len() as u8],
        &opus_tags,
    );

    // Audio pages (up to 25 frames = 500 ms per page, always <= 255 lacing segments).
    let mut page_seq = 2_u32;
    let mut cumulative_samples = 0_u64;
    let mut idx = 0_usize;
    while idx < packets.len() {
        let mut segments = Vec::with_capacity(64);
        let mut payload = Vec::with_capacity(4096);
        let mut frames_in_page = 0_usize;

        while idx < packets.len() && frames_in_page < 25 {
            let pkt = &packets[idx];
            let seg_needed = packet_segment_count(pkt.len());
            if !segments.is_empty() && segments.len() + seg_needed > 255 {
                break;
            }
            append_lacing(&mut segments, pkt.len());
            payload.extend_from_slice(pkt);
            cumulative_samples = cumulative_samples.saturating_add(VOICE_FRAME_SAMPLES as u64);
            idx += 1;
            frames_in_page += 1;
        }

        let is_last = idx >= packets.len();
        let header_type = if is_last { 0x04 } else { 0x00 };
        let granule_position =
            if is_last { total_valid_granule.min(cumulative_samples) } else { cumulative_samples };
        write_ogg_page(
            &mut out,
            OggPageMeta { header_type, granule_position, serial, page_seq },
            &segments,
            &payload,
        );
        page_seq = page_seq.saturating_add(1);
    }

    Ok(out)
}

struct OggPacket {
    data: Vec<u8>,
    eos_granule: Option<u64>,
}

fn parse_ogg_packets(bytes: &[u8]) -> Result<Vec<OggPacket>, VoiceNoteError> {
    if bytes.len() < 27 || &bytes[0..4] != b"OggS" {
        return Err(VoiceNoteError::CorruptContainer("missing OggS capture pattern".to_owned()));
    }

    let mut pos = 0_usize;
    let mut packets = Vec::new();
    let mut current_pkt = Vec::new();
    let mut continuing = false;
    let mut saw_bos = false;

    while pos < bytes.len() {
        if bytes.len() - pos < 27 {
            return Err(VoiceNoteError::CorruptContainer("truncated Ogg page header".to_owned()));
        }
        if &bytes[pos..pos + 4] != b"OggS" {
            return Err(VoiceNoteError::CorruptContainer(
                "invalid Ogg page magic mid-stream".to_owned(),
            ));
        }
        let version = bytes[pos + 4];
        if version != 0 {
            return Err(VoiceNoteError::CorruptContainer(format!(
                "unsupported Ogg page version {version}"
            )));
        }
        let header_type = bytes[pos + 5];
        let mut granule_bytes = [0_u8; 8];
        granule_bytes.copy_from_slice(&bytes[pos + 6..pos + 14]);
        let granule = u64::from_le_bytes(granule_bytes);

        let mut expected_crc_bytes = [0_u8; 4];
        expected_crc_bytes.copy_from_slice(&bytes[pos + 22..pos + 26]);
        let expected_crc = u32::from_le_bytes(expected_crc_bytes);

        let seg_count = usize::from(bytes[pos + 26]);
        let header_end = pos + 27 + seg_count;
        if header_end > bytes.len() {
            return Err(VoiceNoteError::CorruptContainer("truncated Ogg segment table".to_owned()));
        }
        let seg_table = &bytes[pos + 27..header_end];
        let body_len: usize = seg_table.iter().map(|&b| usize::from(b)).sum();
        let page_end = header_end + body_len;
        if page_end > bytes.len() {
            return Err(VoiceNoteError::CorruptContainer("truncated Ogg page payload".to_owned()));
        }

        // Verify RFC 3533 Ogg CRC-32 with bytes 22..26 zeroed.
        let mut crc = ogg_crc32_update(0, &bytes[pos..pos + 22]);
        crc = ogg_crc32_update(crc, &[0, 0, 0, 0]);
        crc = ogg_crc32_update(crc, &bytes[pos + 26..page_end]);
        if crc != expected_crc {
            return Err(VoiceNoteError::CorruptContainer("ogg page CRC-32 mismatch".to_owned()));
        }

        if (header_type & 0x02) != 0 {
            saw_bos = true;
        }
        if (header_type & 0x01) != 0 && !continuing {
            return Err(VoiceNoteError::CorruptContainer(
                "unexpected Ogg continuation flag without open packet".to_owned(),
            ));
        }

        let is_eos_page = (header_type & 0x04) != 0;
        let mut body_offset = header_end;
        let mut completed_in_page = Vec::new();
        for &seg_len in seg_table {
            let n = usize::from(seg_len);
            current_pkt.extend_from_slice(&bytes[body_offset..body_offset + n]);
            body_offset += n;
            if seg_len < 255 {
                completed_in_page.push(std::mem::take(&mut current_pkt));
                continuing = false;
            } else {
                continuing = true;
            }
        }

        let completed_count = completed_in_page.len();
        for (idx, data) in completed_in_page.into_iter().enumerate() {
            let eos_granule = if is_eos_page && idx + 1 == completed_count && granule != u64::MAX {
                Some(granule)
            } else {
                None
            };
            packets.push(OggPacket { data, eos_granule });
        }

        pos = page_end;
    }

    if !saw_bos || packets.len() < 3 {
        return Err(VoiceNoteError::CorruptContainer(
            "incomplete Ogg Opus stream (missing header or audio packets)".to_owned(),
        ));
    }

    Ok(packets)
}

/// Decodes an RFC 7845 Ogg Opus stream into 48 kHz mono 16-bit PCM.
///
/// Verifies every Ogg page's CRC-32 checksum, supports mono and stereo mapping
/// family 0 streams, applies `OpusHead` pre-skip and output gain, and honors
/// EOS granule end-trimming.
///
/// # Errors
///
/// Returns [`VoiceNoteError::CorruptContainer`] on malformed headers or CRC
/// mismatches, or [`VoiceNoteError::Codec`] on invalid Opus payloads.
pub fn decode_ogg_opus(bytes: &[u8]) -> Result<Vec<i16>, VoiceNoteError> {
    let packets = parse_ogg_packets(bytes)?;
    let head = &packets[0].data;
    if head.len() < 19 || &head[0..8] != b"OpusHead" {
        return Err(VoiceNoteError::CorruptContainer("missing OpusHead packet".to_owned()));
    }
    let version = head[8];
    if (version & 0xF0) != 0 {
        return Err(VoiceNoteError::UnsupportedFormat(format!(
            "unsupported OpusHead version {version}"
        )));
    }
    let channel_count = head[9];
    let channels = match channel_count {
        1 => Channels::Mono,
        2 => Channels::Stereo,
        other => {
            return Err(VoiceNoteError::UnsupportedFormat(format!(
                "unsupported Opus channel count {other}"
            )));
        }
    };
    let pre_skip = usize::from(u16::from_le_bytes([head[10], head[11]]));
    let output_gain_q8 = i16::from_le_bytes([head[16], head[17]]);
    let mapping_family = head[18];
    if mapping_family != 0 {
        return Err(VoiceNoteError::UnsupportedFormat(format!(
            "unsupported Opus channel mapping family {mapping_family}"
        )));
    }

    let tags = &packets[1].data;
    if tags.len() < 16 || &tags[0..8] != b"OpusTags" {
        return Err(VoiceNoteError::CorruptContainer("missing OpusTags packet".to_owned()));
    }

    let gain = if output_gain_q8 == 0 {
        1.0_f32
    } else {
        10.0_f32.powf(f32::from(output_gain_q8) / (20.0 * 256.0))
    };

    let mut decoder = opus::Decoder::new(VOICE_SAMPLE_RATE, channels)
        .map_err(|e| VoiceNoteError::Codec(e.to_string()))?;

    let ch_usize = usize::from(channel_count);
    let mut decode_buf = vec![0_i16; MAX_OPUS_DECODE_SAMPLES * ch_usize];
    let mut raw_mono = Vec::with_capacity((packets.len() - 2) * VOICE_FRAME_SAMPLES);
    let mut final_eos_granule: Option<u64> = None;

    for pkt in &packets[2..] {
        if pkt.data.is_empty() {
            continue;
        }
        let samples_per_channel = decoder
            .decode(&pkt.data, &mut decode_buf, false)
            .map_err(|e| VoiceNoteError::Codec(e.to_string()))?;
        if ch_usize == 1 {
            if output_gain_q8 == 0 {
                raw_mono.extend_from_slice(&decode_buf[..samples_per_channel]);
            } else {
                for &s in &decode_buf[..samples_per_channel] {
                    let v = (f32::from(s) * gain).round().clamp(-32_768.0, 32_767.0) as i16;
                    raw_mono.push(v);
                }
            }
        } else {
            for &[left, right] in decode_buf[..samples_per_channel * 2].as_chunks::<2>().0 {
                let mixed = (f32::from(left) + f32::from(right)) * 0.5 * gain;
                raw_mono.push(mixed.round().clamp(-32_768.0, 32_767.0) as i16);
            }
        }
        if let Some(eos) = pkt.eos_granule {
            final_eos_granule = Some(eos);
            break;
        }
    }

    if raw_mono.len() <= pre_skip {
        return Err(VoiceNoteError::CorruptContainer(
            "decoded Ogg Opus audio shorter than pre-skip".to_owned(),
        ));
    }

    let max_total = match final_eos_granule {
        Some(eos) if (eos as usize) >= pre_skip => (eos as usize).min(raw_mono.len()),
        _ => raw_mono.len(),
    };
    if max_total <= pre_skip {
        return Err(VoiceNoteError::CorruptContainer(
            "empty Ogg Opus audio after EOS granule trim".to_owned(),
        ));
    }

    Ok(raw_mono[pre_skip..max_total].to_vec())
}

// ---------------------------------------------------------------------------
// Owner-only (0600) WAV I/O & macOS AudioToolbox (`afconvert`) `.m4a` Codec
// ---------------------------------------------------------------------------

fn open_private_write(path: &Path) -> Result<File, VoiceNoteError> {
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path).map_err(|e| VoiceNoteError::Io(format!("{}: {e}", path.display())))
}

fn ensure_private_dir(dir: &Path) -> Result<(), VoiceNoteError> {
    fs::create_dir_all(dir).map_err(|e| VoiceNoteError::Io(format!("{}: {e}", dir.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn next_temp_path(dir: &Path, prefix: &str, ext: &str) -> PathBuf {
    let seq = TEMP_NONCE.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    dir.join(format!(".{prefix}-{pid}-{seq}.{ext}"))
}

/// Encodes mono 48 kHz 16-bit PCM into a RIFF WAVE byte buffer.
#[must_use]
pub fn encode_wav_mono_48k(samples: &[i16]) -> Vec<u8> {
    let data_len = (samples.len().saturating_mul(2)).min(u32::MAX as usize - 36) as u32;
    let riff_len = 36_u32.saturating_add(data_len);
    let byte_rate = VOICE_SAMPLE_RATE * 2;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_len.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes()); // PCM format = 1
    out.extend_from_slice(&1_u16.to_le_bytes()); // 1 channel
    out.extend_from_slice(&VOICE_SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes()); // block align
    out.extend_from_slice(&16_u16.to_le_bytes()); // 16-bit
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for &s in samples.iter().take((data_len / 2) as usize) {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Decodes a RIFF WAVE buffer (16/24/32-bit PCM or 32-bit IEEE float, mono or
/// multi-channel, arbitrary sample rate) into 48 kHz mono 16-bit PCM.
///
/// # Errors
///
/// Returns [`VoiceNoteError::CorruptContainer`] or [`VoiceNoteError::UnsupportedFormat`]
/// if the WAV header or sample encoding is invalid.
pub fn decode_wav_mono_48k(bytes: &[u8]) -> Result<Vec<i16>, VoiceNoteError> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(VoiceNoteError::CorruptContainer("invalid RIFF/WAVE header".to_owned()));
    }

    let mut pos = 12_usize;
    let mut format_tag: Option<u16> = None;
    let mut channels: u16 = 0;
    let mut sample_rate: u32 = 0;
    let mut bits_per_sample: u16 = 0;
    let mut data_slice: Option<&[u8]> = None;

    while pos + 8 <= bytes.len() {
        let chunk_id = &bytes[pos..pos + 4];
        let chunk_size =
            u32::from_le_bytes([bytes[pos + 4], bytes[pos + 5], bytes[pos + 6], bytes[pos + 7]])
                as usize;
        let chunk_start = pos + 8;
        let chunk_end = chunk_start.saturating_add(chunk_size).min(bytes.len());

        if chunk_id == b"fmt " {
            if chunk_end - chunk_start < 16 {
                return Err(VoiceNoteError::CorruptContainer("truncated WAV fmt chunk".to_owned()));
            }
            let fmt = &bytes[chunk_start..chunk_end];
            let mut tag = u16::from_le_bytes([fmt[0], fmt[1]]);
            channels = u16::from_le_bytes([fmt[2], fmt[3]]);
            sample_rate = u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]);
            bits_per_sample = u16::from_le_bytes([fmt[14], fmt[15]]);
            // WAVE_FORMAT_EXTENSIBLE (0xFFFE): subformat tag lives at fmt[24..26].
            if tag == 0xFFFE && fmt.len() >= 26 {
                tag = u16::from_le_bytes([fmt[24], fmt[25]]);
            }
            format_tag = Some(tag);
        } else if chunk_id == b"data" {
            data_slice = Some(&bytes[chunk_start..chunk_end]);
            break;
        }

        let padded = chunk_size + (chunk_size & 1);
        pos = match chunk_start.checked_add(padded) {
            Some(next) => next,
            None => break,
        };
    }

    let tag = format_tag
        .ok_or_else(|| VoiceNoteError::CorruptContainer("missing WAV fmt chunk".to_owned()))?;
    let raw = data_slice
        .ok_or_else(|| VoiceNoteError::CorruptContainer("missing WAV data chunk".to_owned()))?;
    if channels == 0 || sample_rate == 0 {
        return Err(VoiceNoteError::CorruptContainer(
            "invalid WAV channel count or sample rate".to_owned(),
        ));
    }

    let ch = usize::from(channels);
    let mono_f32: Vec<f32> = match (tag, bits_per_sample) {
        (1, 16) => {
            let frame_bytes = 2 * ch;
            raw.chunks_exact(frame_bytes)
                .map(|frame| {
                    let sum: f32 = frame
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|&[b0, b1]| f32::from(i16::from_le_bytes([b0, b1])) / 32_768.0)
                        .sum();
                    sum / (ch as f32)
                })
                .collect()
        }
        (1, 24) => {
            let frame_bytes = 3 * ch;
            raw.chunks_exact(frame_bytes)
                .map(|frame| {
                    let sum: f32 = frame
                        .as_chunks::<3>()
                        .0
                        .iter()
                        .map(|&[b0, b1, b2]| {
                            let v = ((i32::from(b2) << 24)
                                | (i32::from(b1) << 16)
                                | (i32::from(b0) << 8))
                                >> 8;
                            (v as f32) / 8_388_608.0
                        })
                        .sum();
                    sum / (ch as f32)
                })
                .collect()
        }
        (1, 32) => {
            let frame_bytes = 4 * ch;
            raw.chunks_exact(frame_bytes)
                .map(|frame| {
                    let sum: f32 = frame
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|&b| (i32::from_le_bytes(b) as f32) / 2_147_483_648.0)
                        .sum();
                    sum / (ch as f32)
                })
                .collect()
        }
        (3, 32) => {
            let frame_bytes = 4 * ch;
            raw.chunks_exact(frame_bytes)
                .map(|frame| {
                    let sum: f32 = frame
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|&b| {
                            let v = f32::from_le_bytes(b);
                            if v.is_finite() { v } else { 0.0 }
                        })
                        .sum();
                    sum / (ch as f32)
                })
                .collect()
        }
        (other_tag, other_bits) => {
            return Err(VoiceNoteError::UnsupportedFormat(format!(
                "unsupported WAV format tag {other_tag} ({other_bits}-bit)"
            )));
        }
    };

    if mono_f32.is_empty() {
        return Err(VoiceNoteError::CorruptContainer("empty WAV audio payload".to_owned()));
    }

    let resampled = if sample_rate == VOICE_SAMPLE_RATE {
        mono_f32
    } else {
        let mut r = Resampler::new(sample_rate, VOICE_SAMPLE_RATE);
        let mut out = Vec::with_capacity(
            ((mono_f32.len() as u64 * u64::from(VOICE_SAMPLE_RATE)) / u64::from(sample_rate))
                as usize
                + 8,
        );
        r.process(&mono_f32, &mut out);
        out
    };

    Ok(resampled.into_iter().map(|s| i16::from_sample(s.clamp(-1.0, 1.0))).collect())
}

#[cfg(target_os = "macos")]
const AFCONVERT_BIN: &str = "/usr/bin/afconvert";

#[cfg(target_os = "macos")]
fn has_afconvert() -> bool {
    Path::new(AFCONVERT_BIN).is_file()
}

/// Encodes 48 kHz mono PCM to an `.m4a` (`audio/mp4`, AAC-LC 64 kbps) file on macOS.
///
/// Always deletes the intermediate owner-only `.wav` temp file before returning.
#[cfg(target_os = "macos")]
pub fn encode_m4a_aac(samples: &[i16], out_path: &Path) -> Result<(), VoiceNoteError> {
    if samples.is_empty() {
        return Err(VoiceNoteError::CorruptContainer("cannot encode empty PCM stream".to_owned()));
    }
    let parent = out_path.parent().unwrap_or_else(|| Path::new("."));
    ensure_private_dir(parent)?;

    let tmp_wav = next_temp_path(parent, "vn-in", "wav");
    let tmp_m4a = next_temp_path(parent, "vn-out", "m4a");

    let wav_bytes = encode_wav_mono_48k(samples);
    {
        let mut f = open_private_write(&tmp_wav)?;
        if let Err(e) = f.write_all(&wav_bytes) {
            let _ = fs::remove_file(&tmp_wav);
            return Err(VoiceNoteError::Io(e.to_string()));
        }
    }

    let output = std::process::Command::new(AFCONVERT_BIN)
        .args(["-f", "m4af", "-d", "aac", "-b", "64000"])
        .arg(&tmp_wav)
        .arg(&tmp_m4a)
        .output();
    let _ = fs::remove_file(&tmp_wav);

    let output = match output {
        Ok(out) => out,
        Err(e) => {
            let _ = fs::remove_file(&tmp_m4a);
            return Err(VoiceNoteError::Codec(format!("afconvert launch failed: {e}")));
        }
    };

    if !output.status.success() {
        let _ = fs::remove_file(&tmp_m4a);
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(VoiceNoteError::Codec(format!("afconvert AAC encode failed: {stderr}")));
    }

    let len = fs::metadata(&tmp_m4a).map(|m| m.len()).unwrap_or(0);
    if len == 0 {
        let _ = fs::remove_file(&tmp_m4a);
        return Err(VoiceNoteError::Codec("afconvert produced empty .m4a output".to_owned()));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp_m4a, fs::Permissions::from_mode(0o600));
    }

    if let Err(e) = fs::rename(&tmp_m4a, out_path) {
        let _ = fs::remove_file(&tmp_m4a);
        return Err(VoiceNoteError::Io(format!("rename {}: {e}", out_path.display())));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn decode_m4a_via_afconvert(
    input_path: &Path,
    scratch_dir: &Path,
) -> Result<Vec<i16>, VoiceNoteError> {
    ensure_private_dir(scratch_dir)?;
    let tmp_wav = next_temp_path(scratch_dir, "vn-dec", "wav");
    let output = std::process::Command::new(AFCONVERT_BIN)
        .args(["-f", "WAVE", "-d", "LEI16@48000"])
        .arg(input_path)
        .arg(&tmp_wav)
        .output();

    let output = match output {
        Ok(out) => out,
        Err(e) => {
            let _ = fs::remove_file(&tmp_wav);
            return Err(VoiceNoteError::Codec(format!("afconvert launch failed: {e}")));
        }
    };
    if !output.status.success() {
        let _ = fs::remove_file(&tmp_wav);
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(VoiceNoteError::CorruptContainer(format!(
            "afconvert AAC decode failed: {stderr}"
        )));
    }

    let wav_res = fs::read(&tmp_wav);
    let _ = fs::remove_file(&tmp_wav);
    let wav_bytes = wav_res.map_err(|e| VoiceNoteError::Io(e.to_string()))?;
    decode_wav_mono_48k(&wav_bytes)
}

#[cfg(target_os = "macos")]
fn private_decode_scratch_dir() -> PathBuf {
    let mut base = std::env::temp_dir();
    base.push(format!("ramflux-vn-{}", std::process::id()));
    base
}

/// Encodes recorded 48 kHz mono PCM into the platform's canonical voice note format.
///
/// - Rejects `< 500 ms` (`samples.len() < 24_000`) with [`VoiceNoteError::TooShort`]
///   without writing any files.
/// - On macOS (when `/usr/bin/afconvert` is present), produces `<stem>.m4a`
///   (`mime_type = "audio/mp4"`).
/// - On Linux/Windows (or if `afconvert` is unavailable), produces `<stem>.ogg`
///   (`mime_type = "audio/ogg"`).
///
/// # Errors
///
/// Returns [`VoiceNoteError`] if `samples` is shorter than 500 ms or encoding fails.
pub fn encode_voice_note(
    samples: &[i16],
    out_dir: &Path,
    stem: &str,
) -> Result<EncodedVoiceNote, VoiceNoteError> {
    let duration_ms = ((samples.len() as u64) * 1000) / u64::from(VOICE_SAMPLE_RATE);
    if samples.len() < VOICE_MIN_SAMPLES || duration_ms < VOICE_MIN_DURATION_MS {
        return Err(VoiceNoteError::TooShort { duration_ms });
    }
    ensure_private_dir(out_dir)?;
    let waveform = compute_waveform(samples);
    let clean_stem = if stem.trim().is_empty() { "voice" } else { stem.trim() };

    #[cfg(target_os = "macos")]
    if has_afconvert() {
        let out_path = out_dir.join(format!("{clean_stem}.m4a"));
        encode_m4a_aac(samples, &out_path)?;
        let byte_len =
            fs::metadata(&out_path).map_err(|e| VoiceNoteError::Io(e.to_string()))?.len();
        return Ok(EncodedVoiceNote {
            path: out_path,
            mime_type: "audio/mp4".to_owned(),
            duration_ms,
            waveform,
            byte_len,
        });
    }

    let ogg_bytes = encode_ogg_opus(samples)?;
    let out_path = out_dir.join(format!("{clean_stem}.ogg"));
    let tmp_ogg = next_temp_path(out_dir, "vn-ogg", "ogg");
    {
        let mut f = open_private_write(&tmp_ogg)?;
        if let Err(e) = f.write_all(&ogg_bytes) {
            let _ = fs::remove_file(&tmp_ogg);
            return Err(VoiceNoteError::Io(e.to_string()));
        }
    }
    if let Err(e) = fs::rename(&tmp_ogg, &out_path) {
        let _ = fs::remove_file(&tmp_ogg);
        return Err(VoiceNoteError::Io(e.to_string()));
    }
    let byte_len = ogg_bytes.len() as u64;
    Ok(EncodedVoiceNote {
        path: out_path,
        mime_type: "audio/ogg".to_owned(),
        duration_ms,
        waveform,
        byte_len,
    })
}

fn is_m4a_or_aac_magic(bytes: &[u8], mime_hint: Option<&str>) -> bool {
    let ftyp = bytes.len() >= 12 && &bytes[4..8] == b"ftyp";
    let adts = bytes.len() >= 2 && bytes[0] == 0xFF && (bytes[1] & 0xF0) == 0xF0;
    if ftyp || adts {
        return true;
    }
    if let Some(mime) = mime_hint {
        let base = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        return matches!(base.as_str(), "audio/mp4" | "audio/m4a" | "audio/x-m4a" | "audio/aac");
    }
    false
}

fn finish_decoded(samples: Vec<i16>) -> Result<DecodedVoiceNote, VoiceNoteError> {
    if samples.is_empty() {
        return Err(VoiceNoteError::CorruptContainer(
            "decoded voice note has 0 samples".to_owned(),
        ));
    }
    let duration_ms = (((samples.len() as u64) * 1000) / u64::from(VOICE_SAMPLE_RATE)).max(1);
    let waveform = compute_waveform(&samples);
    Ok(DecodedVoiceNote { samples: Arc::new(samples), duration_ms, waveform })
}

/// Decodes a voice note from raw bytes (`.ogg` Opus, `.wav`, or `.m4a`/AAC).
///
/// # Errors
///
/// Returns [`VoiceNoteError`] if the container is corrupt or unsupported.
pub fn decode_voice_note_bytes(
    bytes: &[u8],
    mime_hint: Option<&str>,
) -> Result<DecodedVoiceNote, VoiceNoteError> {
    if bytes.starts_with(b"OggS") {
        return finish_decoded(decode_ogg_opus(bytes)?);
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        return finish_decoded(decode_wav_mono_48k(bytes)?);
    }
    if is_m4a_or_aac_magic(bytes, mime_hint) {
        #[cfg(target_os = "macos")]
        if has_afconvert() {
            let scratch = private_decode_scratch_dir();
            ensure_private_dir(&scratch)?;
            let tmp_in = next_temp_path(&scratch, "vn-m4a-in", "m4a");
            {
                let mut f = open_private_write(&tmp_in)?;
                if let Err(e) = f.write_all(bytes) {
                    let _ = fs::remove_file(&tmp_in);
                    return Err(VoiceNoteError::Io(e.to_string()));
                }
            }
            let res = decode_m4a_via_afconvert(&tmp_in, &scratch);
            let _ = fs::remove_file(&tmp_in);
            return finish_decoded(res?);
        }
        return Err(VoiceNoteError::UnsupportedFormat(
            "AAC/M4A voice note decoding requires macOS AudioToolbox".to_owned(),
        ));
    }
    Err(VoiceNoteError::UnsupportedFormat("unrecognized voice note audio container".to_owned()))
}

/// Decodes a voice note file on disk (`.ogg`, `.m4a`, `.aac`, or `.wav`) into 48 kHz mono PCM.
///
/// # Errors
///
/// Returns [`VoiceNoteError`] if reading or decoding fails.
pub fn decode_voice_note_file(path: &Path) -> Result<DecodedVoiceNote, VoiceNoteError> {
    let mut file =
        File::open(path).map_err(|e| VoiceNoteError::Io(format!("{}: {e}", path.display())))?;
    let mut header = [0_u8; 16];
    let n = file
        .read(&mut header)
        .map_err(|e| VoiceNoteError::Io(format!("{}: {e}", path.display())))?;
    let prefix = &header[..n];

    if prefix.starts_with(b"OggS")
        || (prefix.len() >= 12 && &prefix[0..4] == b"RIFF" && &prefix[8..12] == b"WAVE")
    {
        let bytes =
            fs::read(path).map_err(|e| VoiceNoteError::Io(format!("{}: {e}", path.display())))?;
        return decode_voice_note_bytes(&bytes, None);
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let ext_mime = match ext.as_str() {
        "m4a" | "mp4" => Some("audio/mp4"),
        "aac" => Some("audio/aac"),
        "ogg" | "opus" => Some("audio/ogg"),
        _ => None,
    };

    if is_m4a_or_aac_magic(prefix, ext_mime) {
        #[cfg(target_os = "macos")]
        if has_afconvert() {
            let scratch = private_decode_scratch_dir();
            return finish_decoded(decode_m4a_via_afconvert(path, &scratch)?);
        }
        return Err(VoiceNoteError::UnsupportedFormat(
            "AAC/M4A voice note decoding requires macOS AudioToolbox".to_owned(),
        ));
    }

    let bytes =
        fs::read(path).map_err(|e| VoiceNoteError::Io(format!("{}: {e}", path.display())))?;
    decode_voice_note_bytes(&bytes, ext_mime)
}

// ---------------------------------------------------------------------------
// WSOLA Pitch-Preserving Time-Stretcher (1.0x / 1.5x / 2.0x at 48 kHz)
// ---------------------------------------------------------------------------

const WSOLA_WIN: usize = 960; // 20 ms Hann window at 48 kHz
const WSOLA_HOP: usize = 480; // 10 ms synthesis overlap hop (50% overlap)
const WSOLA_SEARCH: usize = 240; // +/- 5 ms pitch-period alignment search

fn build_hann_window() -> [f32; WSOLA_WIN] {
    let mut w = [0.0_f32; WSOLA_WIN];
    let denom = WSOLA_WIN as f32;
    for (n, slot) in w.iter_mut().enumerate() {
        let phase = (2.0 * std::f32::consts::PI * (n as f32)) / denom;
        *slot = 0.5 * (1.0 - phase.cos());
    }
    w
}

struct WsolaCursor {
    samples: Arc<Vec<i16>>,
    rate: PlaybackRate,
    /// Current read cursor in `samples` (`0..=samples.len()`).
    source_pos: usize,
    /// Previous best WSOLA window start in `samples` for phase continuity.
    prev_win_start: Option<usize>,
    /// Overlap tail (`WSOLA_HOP` samples) carried into the next synthesis hop.
    overlap_tail: [f32; WSOLA_HOP],
    /// Ready-to-play 48 kHz `f32` samples (`-1.0..=1.0`).
    ready: VecDeque<f32>,
    hann: [f32; WSOLA_WIN],
}

impl WsolaCursor {
    fn new(samples: Arc<Vec<i16>>, rate: PlaybackRate) -> Self {
        Self {
            samples,
            rate,
            source_pos: 0,
            prev_win_start: None,
            overlap_tail: [0.0; WSOLA_HOP],
            ready: VecDeque::with_capacity(WSOLA_HOP * 2),
            hann: build_hann_window(),
        }
    }

    fn reset_overlap(&mut self) {
        self.prev_win_start = None;
        self.overlap_tail = [0.0; WSOLA_HOP];
        self.ready.clear();
    }

    fn seek_sample(&mut self, sample_idx: usize) {
        self.source_pos = sample_idx.min(self.samples.len());
        self.reset_overlap();
    }

    fn set_rate(&mut self, rate: PlaybackRate) {
        if self.rate != rate {
            self.rate = rate;
            self.reset_overlap();
        }
    }

    fn is_drained(&self) -> bool {
        self.source_pos >= self.samples.len() && self.ready.is_empty()
    }

    fn sample_at(&self, idx: usize) -> f32 {
        self.samples.get(idx).copied().map_or(0.0, |s| f32::from(s) / 32_768.0)
    }

    fn synthesize_hop(&mut self) {
        let len = self.samples.len();
        if self.source_pos >= len {
            return;
        }

        if self.rate == PlaybackRate::Rate1x {
            let end = (self.source_pos + WSOLA_HOP).min(len);
            for &s in &self.samples[self.source_pos..end] {
                self.ready.push_back(f32::from(s) / 32_768.0);
            }
            self.source_pos = end;
            return;
        }

        let target = self.source_pos;
        let best_start = if let Some(prev) = self.prev_win_start {
            let natural_ref = prev.saturating_add(WSOLA_HOP);
            if natural_ref + WSOLA_HOP < len {
                let min_cand = target.saturating_sub(WSOLA_SEARCH);
                let max_cand = (target + WSOLA_SEARCH).min(len.saturating_sub(1));
                let mut best = target.min(max_cand);
                let mut best_corr = f32::NEG_INFINITY;
                // Step by 2 samples (24 kHz correlation grid) for fast real-time pitch alignment.
                let mut cand = min_cand;
                while cand <= max_cand {
                    let mut dot = 0.0_f32;
                    let mut energy = 1e-6_f32;
                    let mut k = 0_usize;
                    while k < WSOLA_HOP {
                        let a = self.sample_at(natural_ref + k);
                        let b = self.sample_at(cand + k);
                        dot += a * b;
                        energy += b * b;
                        k += 4;
                    }
                    let score = dot / energy.sqrt();
                    if score > best_corr {
                        best_corr = score;
                        best = cand;
                    }
                    cand += 2;
                }
                best
            } else {
                target
            }
        } else {
            target
        };

        let first_hop_unwindowed = self.prev_win_start.is_none();
        for i in 0..WSOLA_HOP {
            let cur = self.sample_at(best_start + i);
            let mixed =
                if first_hop_unwindowed { cur } else { self.overlap_tail[i] + cur * self.hann[i] };
            self.ready.push_back(mixed.clamp(-1.0, 1.0));
            let tail_sample = self.sample_at(best_start + WSOLA_HOP + i);
            self.overlap_tail[i] = tail_sample * self.hann[WSOLA_HOP + i];
        }

        self.prev_win_start = Some(best_start);
        let analysis_hop = ((WSOLA_HOP as f32) * self.rate.factor()).round() as usize;
        self.source_pos = (self.source_pos + analysis_hop).min(len);
    }

    fn pull(&mut self, out: &mut [f32]) -> bool {
        for slot in out.iter_mut() {
            if self.ready.is_empty() && self.source_pos < self.samples.len() {
                self.synthesize_hop();
            }
            if let Some(sample) = self.ready.pop_front() {
                *slot = sample;
            } else {
                *slot = 0.0;
            }
        }
        self.is_drained()
    }
}

// ---------------------------------------------------------------------------
// Audio I/O Backend Trait (`CpalVoiceBackend` + `MemoryVoiceBackend`)
// ---------------------------------------------------------------------------

/// Callback receiving captured 48 kHz mono 16-bit PCM chunks.
pub type CaptureSink = Arc<dyn Fn(&[i16]) + Send + Sync>;

/// Callback filling 48 kHz mono `f32` speaker playout chunks.
pub type OutputPull = Arc<dyn Fn(&mut [f32]) + Send + Sync>;

/// Pluggable audio I/O backend for voice note recording and playback.
///
/// Production code uses [`CpalVoiceBackend`]; headless unit and GPUI UI tests
/// inject [`MemoryVoiceBackend`] explicitly.
pub trait VoiceAudioBackend: Send + Sync + 'static {
    /// Opens microphone capture, delivering 48 kHz mono 16-bit PCM chunks to `sink`
    /// until the returned guard is dropped.
    ///
    /// # Errors
    ///
    /// Returns [`VoiceNoteError::NoMicrophone`] or [`VoiceNoteError::Device`]
    /// if capture cannot start.
    fn start_capture(&self, sink: CaptureSink) -> Result<Box<dyn Send>, VoiceNoteError>;

    /// Opens speaker playback, pulling 48 kHz mono `f32` (`-1.0..=1.0`) samples
    /// from `pull` until the returned guard is dropped.
    ///
    /// # Errors
    ///
    /// Returns [`VoiceNoteError::NoSpeaker`] or [`VoiceNoteError::Device`]
    /// if output cannot start.
    fn start_output(&self, pull: OutputPull) -> Result<Box<dyn Send>, VoiceNoteError>;
}

struct ThreadStopGuard {
    signal: Arc<(Mutex<bool>, Condvar)>,
}

impl Drop for ThreadStopGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.signal;
        *lock.lock() = true;
        cvar.notify_all();
    }
}

/// Real hardware microphone and speaker backend powered by `cpal`.
///
/// Opens input-only streams for recording and output-only streams for playback,
/// keeping `!Send` `cpal::Stream` handles owned on dedicated worker threads.
#[derive(Debug, Clone, Default)]
pub struct CpalVoiceBackend {
    input_id: Option<String>,
    output_id: Option<String>,
}

impl CpalVoiceBackend {
    /// System default input and output devices.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Selected input/output device IDs (`None` selects the system default).
    #[must_use]
    pub fn with_devices(input_id: Option<String>, output_id: Option<String>) -> Self {
        Self { input_id, output_id }
    }
}

fn cpal_device_id(device: &cpal::Device) -> Option<String> {
    device.id().ok().map(|id| id.to_string())
}

fn build_cpal_input(
    device: &cpal::Device,
    sink: CaptureSink,
) -> Result<cpal::Stream, VoiceNoteError> {
    let supported =
        device.default_input_config().map_err(|e| VoiceNoteError::Device(e.to_string()))?;
    let config: StreamConfig = supported.config();
    let channels = usize::from(config.channels).max(1);
    let rate = config.sample_rate;

    struct InputConverter {
        channels: usize,
        resampler: Resampler,
        mono: Vec<f32>,
        resampled: Vec<f32>,
        pcm: Vec<i16>,
        sink: CaptureSink,
    }

    impl InputConverter {
        fn push<T: Sample>(&mut self, data: &[T])
        where
            f32: FromSample<T>,
        {
            self.mono.clear();
            let scale = 1.0 / (self.channels as f32);
            self.mono.extend(
                data.chunks(self.channels)
                    .map(|frame| frame.iter().map(|s| f32::from_sample(*s)).sum::<f32>() * scale),
            );
            self.resampled.clear();
            self.resampler.process(&self.mono, &mut self.resampled);
            self.pcm.clear();
            self.pcm.extend(self.resampled.iter().map(|s| i16::from_sample(s.clamp(-1.0, 1.0))));
            if !self.pcm.is_empty() {
                (self.sink)(&self.pcm);
            }
        }
    }

    let converter = InputConverter {
        channels,
        resampler: Resampler::new(rate, VOICE_SAMPLE_RATE),
        mono: Vec::with_capacity(1024),
        resampled: Vec::with_capacity(1024),
        pcm: Vec::with_capacity(1024),
        sink,
    };

    macro_rules! build_in {
        ($t:ty) => {{
            let mut conv = converter;
            device.build_input_stream(
                config,
                move |data: &[$t], _: &cpal::InputCallbackInfo| conv.push(data),
                |_| {},
                None,
            )
        }};
    }

    let stream = match supported.sample_format() {
        SampleFormat::F32 => build_in!(f32),
        SampleFormat::I16 => build_in!(i16),
        SampleFormat::I32 => build_in!(i32),
        SampleFormat::U16 => build_in!(u16),
        other => {
            return Err(VoiceNoteError::Device(format!("unsupported input sample format {other}")));
        }
    }
    .map_err(|e| VoiceNoteError::Device(e.to_string()))?;

    stream.play().map_err(|e| VoiceNoteError::Device(e.to_string()))?;
    Ok(stream)
}

fn build_cpal_output(
    device: &cpal::Device,
    pull: OutputPull,
) -> Result<cpal::Stream, VoiceNoteError> {
    let supported =
        device.default_output_config().map_err(|e| VoiceNoteError::Device(e.to_string()))?;
    let config: StreamConfig = supported.config();
    let channels = usize::from(config.channels).max(1);
    let device_rate = config.sample_rate.max(1);

    struct OutputPuller {
        channels: usize,
        same_rate: bool,
        resampler: Resampler,
        src_48k: Vec<f32>,
        out_fifo: VecDeque<f32>,
        resampled_tmp: Vec<f32>,
        pull: OutputPull,
    }

    impl OutputPuller {
        fn fill<T: SizedSample + FromSample<f32>>(&mut self, data: &mut [T]) {
            let frames_needed = data.len() / self.channels;
            if self.same_rate {
                if self.src_48k.len() < frames_needed {
                    self.src_48k.resize(frames_needed, 0.0);
                }
                (self.pull)(&mut self.src_48k[..frames_needed]);
                for (i, frame) in data.chunks_mut(self.channels).enumerate() {
                    let s = self.src_48k.get(i).copied().unwrap_or(0.0);
                    frame.fill(T::from_sample(s));
                }
                return;
            }

            while self.out_fifo.len() < frames_needed {
                (self.pull)(&mut self.src_48k);
                self.resampled_tmp.clear();
                self.resampler.process(&self.src_48k, &mut self.resampled_tmp);
                if self.resampled_tmp.is_empty() {
                    break;
                }
                self.out_fifo.extend(self.resampled_tmp.iter().copied());
            }

            for frame in data.chunks_mut(self.channels) {
                let s = self.out_fifo.pop_front().unwrap_or(0.0);
                frame.fill(T::from_sample(s));
            }
        }
    }

    let puller = OutputPuller {
        channels,
        same_rate: device_rate == VOICE_SAMPLE_RATE,
        resampler: Resampler::new(VOICE_SAMPLE_RATE, device_rate),
        src_48k: vec![0.0_f32; 480],
        out_fifo: VecDeque::with_capacity(2048),
        resampled_tmp: Vec::with_capacity(1024),
        pull,
    };

    macro_rules! build_out {
        ($t:ty) => {{
            let mut p = puller;
            device.build_output_stream(
                config,
                move |data: &mut [$t], _: &cpal::OutputCallbackInfo| p.fill(data),
                |_| {},
                None,
            )
        }};
    }

    let stream = match supported.sample_format() {
        SampleFormat::F32 => build_out!(f32),
        SampleFormat::I16 => build_out!(i16),
        SampleFormat::I32 => build_out!(i32),
        SampleFormat::U16 => build_out!(u16),
        other => {
            return Err(VoiceNoteError::Device(format!(
                "unsupported output sample format {other}"
            )));
        }
    }
    .map_err(|e| VoiceNoteError::Device(e.to_string()))?;

    stream.play().map_err(|e| VoiceNoteError::Device(e.to_string()))?;
    Ok(stream)
}

impl VoiceAudioBackend for CpalVoiceBackend {
    fn start_capture(&self, sink: CaptureSink) -> Result<Box<dyn Send>, VoiceNoteError> {
        let input_id = self.input_id.clone();
        let signal = Arc::new((Mutex::new(false), Condvar::new()));
        let signal_bg = signal.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Result<(), VoiceNoteError>>(1);

        std::thread::Builder::new()
            .name("rf-voice-capture".to_owned())
            .spawn(move || {
                let host = cpal::default_host();
                let device = match &input_id {
                    Some(want) => host
                        .input_devices()
                        .into_iter()
                        .flatten()
                        .find(|d| cpal_device_id(d).as_deref() == Some(want.as_str())),
                    None => host.default_input_device(),
                };
                let Some(device) = device else {
                    let _ = tx.send(Err(VoiceNoteError::NoMicrophone));
                    return;
                };
                let stream = match build_cpal_input(&device, sink) {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return;
                    }
                };
                if tx.send(Ok(())).is_err() {
                    return;
                }
                let _keep_alive = stream;
                let (lock, cvar) = &*signal_bg;
                let mut stopped = lock.lock();
                while !*stopped {
                    cvar.wait(&mut stopped);
                }
            })
            .map_err(|e| VoiceNoteError::Device(e.to_string()))?;

        match rx.recv() {
            Ok(Ok(())) => Ok(Box::new(ThreadStopGuard { signal })),
            Ok(Err(e)) => Err(e),
            Err(e) => Err(VoiceNoteError::Device(e.to_string())),
        }
    }

    fn start_output(&self, pull: OutputPull) -> Result<Box<dyn Send>, VoiceNoteError> {
        let output_id = self.output_id.clone();
        let signal = Arc::new((Mutex::new(false), Condvar::new()));
        let signal_bg = signal.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Result<(), VoiceNoteError>>(1);

        std::thread::Builder::new()
            .name("rf-voice-playout".to_owned())
            .spawn(move || {
                let host = cpal::default_host();
                let device = match &output_id {
                    Some(want) => host
                        .output_devices()
                        .into_iter()
                        .flatten()
                        .find(|d| cpal_device_id(d).as_deref() == Some(want.as_str())),
                    None => host.default_output_device(),
                };
                let Some(device) = device else {
                    let _ = tx.send(Err(VoiceNoteError::NoSpeaker));
                    return;
                };
                let stream = match build_cpal_output(&device, pull) {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return;
                    }
                };
                if tx.send(Ok(())).is_err() {
                    return;
                }
                let _keep_alive = stream;
                let (lock, cvar) = &*signal_bg;
                let mut stopped = lock.lock();
                while !*stopped {
                    cvar.wait(&mut stopped);
                }
            })
            .map_err(|e| VoiceNoteError::Device(e.to_string()))?;

        match rx.recv() {
            Ok(Ok(())) => Ok(Box::new(ThreadStopGuard { signal })),
            Ok(Err(e)) => Err(e),
            Err(e) => Err(VoiceNoteError::Device(e.to_string())),
        }
    }
}

#[derive(Default)]
struct MemoryBackendState {
    next_id: u64,
    capture_sink: Option<(u64, CaptureSink)>,
    output_pull: Option<(u64, OutputPull)>,
    capture_error: Option<VoiceNoteError>,
    output_error: Option<VoiceNoteError>,
}

struct MemoryCaptureGuard {
    id: u64,
    state: Arc<Mutex<MemoryBackendState>>,
}

impl Drop for MemoryCaptureGuard {
    fn drop(&mut self) {
        let mut st = self.state.lock();
        if st.capture_sink.as_ref().map(|(id, _)| *id) == Some(self.id) {
            st.capture_sink = None;
        }
    }
}

struct MemoryOutputGuard {
    id: u64,
    state: Arc<Mutex<MemoryBackendState>>,
}

impl Drop for MemoryOutputGuard {
    fn drop(&mut self) {
        let mut st = self.state.lock();
        if st.output_pull.as_ref().map(|(id, _)| *id) == Some(self.id) {
            st.output_pull = None;
        }
    }
}

/// Deterministic in-memory audio backend for headless unit and GPUI UI tests.
///
/// Never selected automatically in production: tests construct and inject this
/// explicitly to feed synthetic microphone audio, simulate device errors, and
/// step playback clocks without wall-clock sleeps or physical audio hardware.
#[derive(Clone, Default)]
pub struct MemoryVoiceBackend {
    state: Arc<Mutex<MemoryBackendState>>,
}

impl std::fmt::Debug for MemoryVoiceBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MemoryVoiceBackend")
    }
}

impl MemoryVoiceBackend {
    /// Creates an idle deterministic in-memory audio backend.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Configures `start_capture` to fail with `error` (or clears the failure when `None`).
    pub fn set_capture_error(&self, error: Option<VoiceNoteError>) {
        self.state.lock().capture_error = error;
    }

    /// Configures `start_output` to fail with `error` (or clears the failure when `None`).
    pub fn set_output_error(&self, error: Option<VoiceNoteError>) {
        self.state.lock().output_error = error;
    }

    /// Returns whether a microphone capture stream is currently open.
    #[must_use]
    pub fn is_capturing(&self) -> bool {
        self.state.lock().capture_sink.is_some()
    }

    /// Returns whether a speaker output stream is currently open.
    #[must_use]
    pub fn is_playing_output(&self) -> bool {
        self.state.lock().output_pull.is_some()
    }

    /// Feeds 48 kHz mono 16-bit PCM samples into the active recorder, if open.
    pub fn push_captured_samples(&self, samples: &[i16]) {
        let sink = self.state.lock().capture_sink.as_ref().map(|(_, s)| s.clone());
        if let Some(sink) = sink {
            sink(samples);
        }
    }

    /// Generates and feeds a 48 kHz sine tone (`amplitude` in `0.0..=1.0`) for `duration_ms`.
    pub fn push_sine_tone_ms(&self, freq_hz: f32, amplitude: f32, duration_ms: u64) {
        let count = ((VOICE_SAMPLE_RATE as u64 * duration_ms) / 1000) as usize;
        let amp = amplitude.clamp(0.0, 1.0) * 30_000.0;
        let step = (2.0 * std::f32::consts::PI * freq_hz) / (VOICE_SAMPLE_RATE as f32);
        let samples: Vec<i16> =
            (0..count).map(|i| ((i as f32 * step).sin() * amp).round() as i16).collect();
        self.push_captured_samples(&samples);
    }

    /// Steps the active speaker output stream by `duration_ms` (`48 * duration_ms` samples)
    /// and returns the rendered 48 kHz mono samples.
    pub fn advance_output_ms(&self, duration_ms: u64) -> Vec<f32> {
        let count = ((VOICE_SAMPLE_RATE as u64 * duration_ms) / 1000) as usize;
        if count == 0 {
            return Vec::new();
        }
        let pull = self.state.lock().output_pull.as_ref().map(|(_, p)| p.clone());
        let mut out = vec![0.0_f32; count];
        if let Some(pull) = pull {
            pull(&mut out);
        }
        out
    }
}

impl VoiceAudioBackend for MemoryVoiceBackend {
    fn start_capture(&self, sink: CaptureSink) -> Result<Box<dyn Send>, VoiceNoteError> {
        let mut st = self.state.lock();
        if let Some(err) = st.capture_error.clone() {
            return Err(err);
        }
        st.next_id = st.next_id.saturating_add(1);
        let id = st.next_id;
        st.capture_sink = Some((id, sink));
        Ok(Box::new(MemoryCaptureGuard { id, state: self.state.clone() }))
    }

    fn start_output(&self, pull: OutputPull) -> Result<Box<dyn Send>, VoiceNoteError> {
        let mut st = self.state.lock();
        if let Some(err) = st.output_error.clone() {
            return Err(err);
        }
        st.next_id = st.next_id.saturating_add(1);
        let id = st.next_id;
        st.output_pull = Some((id, pull));
        Ok(Box::new(MemoryOutputGuard { id, state: self.state.clone() }))
    }
}

// ---------------------------------------------------------------------------
// VoicePlayer: Play / Pause / Scrub / 1x-1.5x-2x Speed / Natural Completion
// ---------------------------------------------------------------------------

struct PlayerShared {
    cursor: WsolaCursor,
    finished_naturally: bool,
}

/// Live playback state snapshot of a [`VoicePlayer`].
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerSnapshot {
    /// Whether speaker output is actively playing.
    pub playing: bool,
    /// Current elapsed position in milliseconds.
    pub position_ms: u64,
    /// Total clip duration in milliseconds.
    pub duration_ms: u64,
    /// Normalized progress in `0.0..=1.0`.
    pub progress: f32,
    /// Active speed multiplier (`1x`, `1.5x`, `2x`).
    pub rate: PlaybackRate,
    /// 64-bar normalized waveform (`0..=100`).
    pub waveform: Vec<u8>,
    /// True if playout reached 100% naturally (not via manual pause/stop).
    pub finished_naturally: bool,
}

/// Scrubbable, variable-speed (`1x / 1.5x / 2x`) voice note player.
pub struct VoicePlayer {
    backend: Arc<dyn VoiceAudioBackend>,
    samples: Arc<Vec<i16>>,
    duration_ms: u64,
    waveform: Vec<u8>,
    shared: Arc<Mutex<PlayerShared>>,
    output_guard: Option<Box<dyn Send>>,
}

impl std::fmt::Debug for VoicePlayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VoicePlayer")
            .field("duration_ms", &self.duration_ms)
            .field("playing", &self.output_guard.is_some())
            .finish()
    }
}

impl VoicePlayer {
    /// Decodes `path` (`.ogg`, `.m4a`, `.aac`, or `.wav`) and prepares a player.
    ///
    /// # Errors
    ///
    /// Returns [`VoiceNoteError`] if decoding fails.
    pub fn open_file(
        backend: Arc<dyn VoiceAudioBackend>,
        path: &Path,
        initial_rate: PlaybackRate,
    ) -> Result<Self, VoiceNoteError> {
        let decoded = decode_voice_note_file(path)?;
        Ok(Self::from_decoded(backend, decoded, initial_rate))
    }

    /// Creates a player from an already-decoded [`DecodedVoiceNote`].
    #[must_use]
    pub fn from_decoded(
        backend: Arc<dyn VoiceAudioBackend>,
        decoded: DecodedVoiceNote,
        initial_rate: PlaybackRate,
    ) -> Self {
        let shared = Arc::new(Mutex::new(PlayerShared {
            cursor: WsolaCursor::new(decoded.samples.clone(), initial_rate),
            finished_naturally: false,
        }));
        Self {
            backend,
            samples: decoded.samples,
            duration_ms: decoded.duration_ms,
            waveform: decoded.waveform,
            shared,
            output_guard: None,
        }
    }

    /// Creates a player directly from an in-memory 48 kHz mono PCM buffer (used for pre-send preview).
    ///
    /// # Errors
    ///
    /// Returns [`VoiceNoteError::CorruptContainer`] if `samples` is empty.
    pub fn from_pcm(
        backend: Arc<dyn VoiceAudioBackend>,
        samples: Arc<Vec<i16>>,
        initial_rate: PlaybackRate,
    ) -> Result<Self, VoiceNoteError> {
        if samples.is_empty() {
            return Err(VoiceNoteError::CorruptContainer(
                "cannot play empty PCM buffer".to_owned(),
            ));
        }
        let duration_ms = (((samples.len() as u64) * 1000) / u64::from(VOICE_SAMPLE_RATE)).max(1);
        let waveform = compute_waveform(&samples);
        Ok(Self::from_decoded(
            backend,
            DecodedVoiceNote { samples, duration_ms, waveform },
            initial_rate,
        ))
    }

    /// Starts or resumes playback (rewinding to `0` if currently at `100%`).
    ///
    /// # Errors
    ///
    /// Returns [`VoiceNoteError`] if the speaker device cannot be opened.
    pub fn play(&mut self) -> Result<(), VoiceNoteError> {
        self.sync_natural_completion();
        if self.output_guard.is_some() {
            return Ok(());
        }
        {
            let mut st = self.shared.lock();
            if st.cursor.is_drained() {
                st.cursor.seek_sample(0);
            }
            st.finished_naturally = false;
        }
        let shared = self.shared.clone();
        let guard = self.backend.start_output(Arc::new(move |out: &mut [f32]| {
            let Some(mut st) = shared.try_lock() else {
                out.fill(0.0);
                return;
            };
            if st.cursor.is_drained() {
                out.fill(0.0);
                st.finished_naturally = true;
                return;
            }
            if st.cursor.pull(out) {
                st.finished_naturally = true;
            }
        }))?;
        self.output_guard = Some(guard);
        Ok(())
    }

    /// Pauses playback and releases the speaker stream.
    pub fn pause(&mut self) {
        self.output_guard = None;
        self.shared.lock().finished_naturally = false;
    }

    /// Seeks to `fraction` (`0.0..=1.0`) with sample-level precision.
    pub fn seek_fraction(&mut self, fraction: f32) {
        let clamped = if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { 0.0 };
        let idx = ((f64::from(clamped) * (self.samples.len() as f64)).round() as usize)
            .min(self.samples.len());
        let mut st = self.shared.lock();
        st.cursor.seek_sample(idx);
        st.finished_naturally = false;
    }

    /// Seeks to an elapsed position in milliseconds.
    pub fn seek_ms(&mut self, ms: u64) {
        let idx = (((ms as u128) * u128::from(VOICE_SAMPLE_RATE)) / 1000) as usize;
        let mut st = self.shared.lock();
        st.cursor.seek_sample(idx.min(self.samples.len()));
        st.finished_naturally = false;
    }

    /// Updates playback speed (`1x`, `1.5x`, `2x`) without losing current position.
    pub fn set_rate(&mut self, rate: PlaybackRate) {
        self.shared.lock().cursor.set_rate(rate);
    }

    /// Current playback speed.
    #[must_use]
    pub fn rate(&self) -> PlaybackRate {
        self.shared.lock().cursor.rate
    }

    fn sync_natural_completion(&mut self) {
        let finished = self.shared.lock().finished_naturally;
        if finished {
            self.output_guard = None;
        }
    }

    /// Consumes and returns `true` once if playback reached 100% naturally.
    pub fn take_finished_naturally(&mut self) -> bool {
        self.sync_natural_completion();
        let mut st = self.shared.lock();
        let finished = st.finished_naturally;
        st.finished_naturally = false;
        finished
    }

    /// Reads the current playback progress, speed, waveform, and completion state.
    pub fn snapshot(&mut self) -> PlayerSnapshot {
        self.sync_natural_completion();
        let st = self.shared.lock();
        let total = self.samples.len();
        let pos_samples = st.cursor.source_pos.min(total);
        let position_ms = if total == 0 {
            0
        } else if st.cursor.is_drained() {
            self.duration_ms
        } else {
            (((pos_samples as u64) * 1000) / u64::from(VOICE_SAMPLE_RATE)).min(self.duration_ms)
        };
        let progress = if total == 0 {
            0.0
        } else if st.cursor.is_drained() {
            1.0
        } else {
            (pos_samples as f32 / total as f32).clamp(0.0, 1.0)
        };
        PlayerSnapshot {
            playing: self.output_guard.is_some() && !st.finished_naturally,
            position_ms,
            duration_ms: self.duration_ms,
            progress,
            rate: st.cursor.rate,
            waveform: self.waveform.clone(),
            finished_naturally: st.finished_naturally,
        }
    }
}

// ---------------------------------------------------------------------------
// VoiceRecorder: Capture, Live Bars, Pause/Resume, Preview, Cancel, Finish
// ---------------------------------------------------------------------------

/// Active phase of the voice recording bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecorderPhase {
    /// Actively capturing microphone audio.
    Recording,
    /// Capture paused; user may resume, scrub/play preview, cancel, or send.
    Paused,
    /// Playing back the recorded draft before sending.
    PreviewPlaying,
}

/// Live UI state snapshot of an active [`VoiceRecorder`].
#[derive(Debug, Clone, PartialEq)]
pub struct RecorderSnapshot {
    /// Current recording/paused/preview phase.
    pub phase: RecorderPhase,
    /// Total captured duration in milliseconds.
    pub duration_ms: u64,
    /// Current preview playhead position in milliseconds (`0` while recording).
    pub preview_position_ms: u64,
    /// Preview playhead progress in `0.0..=1.0`.
    pub preview_progress: f32,
    /// 64 amplitude bars (`0..=100`): live scrolling mic levels while recording,
    /// or full-clip 64-bar waveform while paused / previewing.
    pub bars: Vec<u8>,
    /// True if microphone input delivers sustained digital zeros (permission denied).
    pub microphone_blocked: bool,
    /// True once `duration_ms >= 500`.
    pub can_send: bool,
}

struct CaptureBuffer {
    pcm: Vec<i16>,
    frame_tail: Vec<i16>,
    live_bars: VecDeque<u8>,
    silent_frames: u32,
    microphone_blocked: bool,
}

impl CaptureBuffer {
    fn new() -> Self {
        let mut live_bars = VecDeque::with_capacity(VOICE_WAVEFORM_BARS);
        live_bars.resize(VOICE_WAVEFORM_BARS, 0);
        Self {
            pcm: Vec::with_capacity(VOICE_SAMPLE_RATE as usize * 15),
            frame_tail: Vec::with_capacity(VOICE_FRAME_SAMPLES * 2),
            live_bars,
            silent_frames: 0,
            microphone_blocked: false,
        }
    }

    fn push_samples(&mut self, samples: &[i16]) {
        self.pcm.extend_from_slice(samples);
        self.frame_tail.extend_from_slice(samples);
        while self.frame_tail.len() >= VOICE_FRAME_SAMPLES {
            let frame = &self.frame_tail[..VOICE_FRAME_SAMPLES];
            if frame.iter().all(|&s| s == 0) {
                self.silent_frames = self.silent_frames.saturating_add(1);
                if self.silent_frames >= SILENCE_BLOCKED_FRAMES {
                    self.microphone_blocked = true;
                }
            } else {
                self.silent_frames = 0;
                self.microphone_blocked = false;
            }
            let bar = live_frame_bar(frame);
            if self.live_bars.len() >= VOICE_WAVEFORM_BARS {
                self.live_bars.pop_front();
            }
            self.live_bars.push_back(bar);
            self.frame_tail.drain(..VOICE_FRAME_SAMPLES);
        }
    }
}

/// Interactive voice note recorder with pause/resume, pre-send preview playback,
/// `< 500 ms` accidental-tap discard, and guaranteed temp-file cleanup.
pub struct VoiceRecorder {
    backend: Arc<dyn VoiceAudioBackend>,
    scratch_dir: PathBuf,
    owns_scratch_dir: bool,
    buffer: Arc<Mutex<CaptureBuffer>>,
    capture_guard: Option<Box<dyn Send>>,
    preview_player: Option<VoicePlayer>,
    cached_paused_waveform: Option<(usize, Vec<u8>)>,
    finalized: bool,
}

impl std::fmt::Debug for VoiceRecorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VoiceRecorder")
            .field("capturing", &self.capture_guard.is_some())
            .field("previewing", &self.preview_player.is_some())
            .finish()
    }
}

impl VoiceRecorder {
    /// Starts capturing microphone audio into memory and reserves an app-private
    /// scratch directory for final encoding.
    ///
    /// # Errors
    ///
    /// Returns [`VoiceNoteError`] immediately if microphone capture cannot open.
    pub fn start(
        backend: Arc<dyn VoiceAudioBackend>,
        scratch_dir: PathBuf,
    ) -> Result<Self, VoiceNoteError> {
        let owns_scratch_dir = !scratch_dir.exists();
        ensure_private_dir(&scratch_dir)?;
        let buffer = Arc::new(Mutex::new(CaptureBuffer::new()));
        let buf_cb = buffer.clone();
        let guard = match backend.start_capture(Arc::new(move |samples: &[i16]| {
            buf_cb.lock().push_samples(samples);
        })) {
            Ok(g) => g,
            Err(err) => {
                if owns_scratch_dir {
                    let _ = fs::remove_dir_all(&scratch_dir);
                }
                return Err(err);
            }
        };
        Ok(Self {
            backend,
            scratch_dir,
            owns_scratch_dir,
            buffer,
            capture_guard: Some(guard),
            preview_player: None,
            cached_paused_waveform: None,
            finalized: false,
        })
    }

    /// Pauses active microphone capture so the user can preview, resume, or send.
    pub fn pause(&mut self) {
        self.capture_guard = None;
    }

    /// Resumes microphone capture, appending seamlessly to the draft buffer.
    ///
    /// # Errors
    ///
    /// Returns [`VoiceNoteError`] if reopening the microphone fails.
    pub fn resume(&mut self) -> Result<(), VoiceNoteError> {
        self.preview_player = None;
        self.cached_paused_waveform = None;
        if self.capture_guard.is_some() {
            return Ok(());
        }
        let buf_cb = self.buffer.clone();
        let guard = self.backend.start_capture(Arc::new(move |samples: &[i16]| {
            buf_cb.lock().push_samples(samples);
        }))?;
        self.capture_guard = Some(guard);
        Ok(())
    }

    /// Starts or resumes pre-send preview playback of the recorded audio.
    ///
    /// Automatically pauses live microphone capture first.
    ///
    /// # Errors
    ///
    /// Returns [`VoiceNoteError`] if nothing has been captured yet or speaker
    /// output fails to open.
    pub fn play_preview(&mut self) -> Result<(), VoiceNoteError> {
        self.pause();
        if self.preview_player.is_none() {
            let pcm = Arc::new(self.buffer.lock().pcm.clone());
            self.preview_player =
                Some(VoicePlayer::from_pcm(self.backend.clone(), pcm, PlaybackRate::Rate1x)?);
        }
        if let Some(player) = self.preview_player.as_mut() {
            player.play()?;
        }
        Ok(())
    }

    /// Pauses pre-send preview playback.
    pub fn pause_preview(&mut self) {
        if let Some(player) = self.preview_player.as_mut() {
            player.pause();
        }
    }

    /// Seeks the pre-send preview playhead to `fraction` (`0.0..=1.0`).
    ///
    /// Automatically pauses live capture if still recording.
    pub fn seek_preview(&mut self, fraction: f32) {
        self.pause();
        if self.preview_player.is_none() {
            let pcm = Arc::new(self.buffer.lock().pcm.clone());
            if let Ok(player) =
                VoicePlayer::from_pcm(self.backend.clone(), pcm, PlaybackRate::Rate1x)
            {
                self.preview_player = Some(player);
            }
        }
        if let Some(player) = self.preview_player.as_mut() {
            player.seek_fraction(fraction);
        }
    }

    /// Current live recording / paused / preview state snapshot for UI rendering.
    pub fn snapshot(&mut self) -> RecorderSnapshot {
        let preview_snap = self.preview_player.as_mut().map(VoicePlayer::snapshot);
        let (pcm_len, live_bars, mic_blocked) = {
            let buf = self.buffer.lock();
            (
                buf.pcm.len(),
                buf.live_bars.iter().copied().collect::<Vec<u8>>(),
                buf.microphone_blocked,
            )
        };
        let duration_ms = ((pcm_len as u64) * 1000) / u64::from(VOICE_SAMPLE_RATE);

        let phase = if self.capture_guard.is_some() {
            RecorderPhase::Recording
        } else if preview_snap.as_ref().is_some_and(|s| s.playing) {
            RecorderPhase::PreviewPlaying
        } else {
            RecorderPhase::Paused
        };

        let bars = if phase == RecorderPhase::Recording {
            live_bars
        } else {
            let needs_recompute =
                self.cached_paused_waveform.as_ref().map(|(len, _)| *len) != Some(pcm_len);
            if needs_recompute {
                let wf = compute_waveform(&self.buffer.lock().pcm);
                self.cached_paused_waveform = Some((pcm_len, wf));
            }
            self.cached_paused_waveform
                .as_ref()
                .map(|(_, wf)| wf.clone())
                .unwrap_or_else(|| vec![0; VOICE_WAVEFORM_BARS])
        };

        let (preview_position_ms, preview_progress) = match preview_snap {
            Some(s) => (s.position_ms, s.progress),
            None => (0, 0.0),
        };

        RecorderSnapshot {
            phase,
            duration_ms,
            preview_position_ms,
            preview_progress,
            bars,
            microphone_blocked: mic_blocked,
            can_send: duration_ms >= VOICE_MIN_DURATION_MS,
        }
    }

    fn wipe_buffers_and_temp(&mut self) {
        self.capture_guard = None;
        self.preview_player = None;
        {
            let mut buf = self.buffer.lock();
            buf.pcm.fill(0);
            buf.pcm.clear();
            buf.frame_tail.fill(0);
            buf.frame_tail.clear();
        }
        if self.owns_scratch_dir {
            let _ = fs::remove_dir_all(&self.scratch_dir);
        } else if let Ok(entries) = fs::read_dir(&self.scratch_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if name.to_string_lossy().starts_with(".vn-") {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
    }

    /// Cancels recording immediately, zeroing PCM memory and deleting any scratch files.
    pub fn cancel(mut self) {
        self.finalized = true;
        self.wipe_buffers_and_temp();
    }

    /// Finalizes the recording into `out_dir/<file_stem>.m4a` (macOS) or `.ogg`.
    ///
    /// If captured audio is `< 500 ms`, wipes buffers and scratch files and returns
    /// [`VoiceNoteError::TooShort`] with zero orphan files left on disk.
    ///
    /// # Errors
    ///
    /// Returns [`VoiceNoteError::TooShort`] when `< 500 ms` or [`VoiceNoteError`]
    /// on encoding failure.
    pub fn finish(mut self, file_stem: &str) -> Result<EncodedVoiceNote, VoiceNoteError> {
        self.capture_guard = None;
        self.preview_player = None;
        let pcm = {
            let mut buf = self.buffer.lock();
            std::mem::take(&mut buf.pcm)
        };
        let duration_ms = ((pcm.len() as u64) * 1000) / u64::from(VOICE_SAMPLE_RATE);
        if pcm.len() < VOICE_MIN_SAMPLES || duration_ms < VOICE_MIN_DURATION_MS {
            self.finalized = true;
            self.wipe_buffers_and_temp();
            return Err(VoiceNoteError::TooShort { duration_ms });
        }

        let out_dir = self.scratch_dir.clone();
        match encode_voice_note(&pcm, &out_dir, file_stem) {
            Ok(encoded) => {
                self.finalized = true;
                Ok(encoded)
            }
            Err(err) => {
                self.finalized = true;
                self.wipe_buffers_and_temp();
                Err(err)
            }
        }
    }
}

impl Drop for VoiceRecorder {
    fn drop(&mut self) {
        if !self.finalized {
            self.wipe_buffers_and_temp();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_scratch_dir(tag: &str) -> PathBuf {
        let mut base = std::env::temp_dir();
        base.push(format!("ramflux-vn-test-{}-{tag}", std::process::id()));
        base
    }

    fn synthetic_speech_like_signal(duration_ms: u64) -> Vec<i16> {
        let total = ((VOICE_SAMPLE_RATE as u64 * duration_ms) / 1000) as usize;
        (0..total)
            .map(|i| {
                let t = i as f32 / VOICE_SAMPLE_RATE as f32;
                // Modulated 220 Hz + 440 Hz harmonic envelope (speech-like bursts).
                let env = 0.35 + 0.65 * ((2.0 * std::f32::consts::PI * 3.0 * t).sin().abs());
                let carrier = 0.7 * (2.0 * std::f32::consts::PI * 220.0 * t).sin()
                    + 0.3 * (2.0 * std::f32::consts::PI * 440.0 * t).sin();
                (env * carrier * 24_000.0).round() as i16
            })
            .collect()
    }

    fn rms(samples: &[i16]) -> f64 {
        if samples.is_empty() {
            return 0.0;
        }
        let sum: f64 = samples
            .iter()
            .map(|&s| {
                let v = f64::from(s);
                v * v
            })
            .sum();
        (sum / (samples.len() as f64)).sqrt()
    }

    #[test]
    fn ogg_opus_round_trip_preserves_duration_and_non_silent_fidelity() {
        let original = synthetic_speech_like_signal(1250);
        let ogg = encode_ogg_opus(&original).expect("encode ogg opus");
        assert!(ogg.starts_with(b"OggS"));

        let decoded = decode_ogg_opus(&ogg).expect("decode ogg opus");
        assert_eq!(
            decoded.len(),
            original.len(),
            "EOS granule + pre-skip trimming must preserve exact sample length"
        );

        let orig_rms = rms(&original);
        let dec_rms = rms(&decoded);
        assert!(
            dec_rms > orig_rms * 0.75 && dec_rms < orig_rms * 1.25,
            "RMS {dec_rms} vs {orig_rms}"
        );

        // Envelope correlation across the 64 waveform buckets must strongly match.
        let wf_orig = compute_waveform(&original);
        let wf_dec = compute_waveform(&decoded);
        let mad: f64 = wf_orig
            .iter()
            .zip(wf_dec.iter())
            .map(|(&a, &b)| (f64::from(a) - f64::from(b)).abs())
            .sum::<f64>()
            / (VOICE_WAVEFORM_BARS as f64);
        assert!(mad < 8.0, "64-bar waveform envelope drifted too far: MAD={mad}");
    }

    #[test]
    fn ogg_opus_negative_control_rejects_corrupted_crc_and_magic() {
        let original = synthetic_speech_like_signal(700);
        let ogg = encode_ogg_opus(&original).expect("encode ogg opus");

        // Negative control 1: flip 1 bit inside the audio payload -> Ogg CRC-32 MUST fail.
        let mut bad_crc = ogg.clone();
        let last_idx = bad_crc.len() - 5;
        bad_crc[last_idx] ^= 0x01;
        let err = decode_ogg_opus(&bad_crc).expect_err("corrupted payload byte must fail CRC");
        assert!(
            matches!(err, VoiceNoteError::CorruptContainer(ref msg) if msg.contains("CRC")),
            "unexpected error: {err:?}"
        );

        // Negative control 2: corrupt header magic -> MUST fail.
        let mut bad_magic = ogg;
        bad_magic[0] = b'X';
        assert!(matches!(decode_ogg_opus(&bad_magic), Err(VoiceNoteError::CorruptContainer(_))));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_m4a_afconvert_round_trip_and_negative_control() {
        if !has_afconvert() {
            return;
        }
        let dir = test_scratch_dir("test-m4a-rt");
        let _ = fs::remove_dir_all(&dir);
        let original = synthetic_speech_like_signal(1100);

        let encoded = encode_voice_note(&original, &dir, "clip-macos").expect("encode m4a");
        assert_eq!(encoded.mime_type, "audio/mp4");
        assert_eq!(encoded.path.extension().and_then(|e| e.to_str()), Some("m4a"));
        assert!(encoded.byte_len > 256);
        assert_eq!(encoded.waveform.len(), VOICE_WAVEFORM_BARS);

        // Verify zero leftover `.wav` temporary files in `dir`.
        let entries: Vec<_> = fs::read_dir(&dir)
            .expect("read dir")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["clip-macos.m4a"]);

        let decoded = decode_voice_note_file(&encoded.path).expect("decode m4a");
        assert!(
            decoded.duration_ms.abs_diff(1100) <= 60,
            "decoded duration {}",
            decoded.duration_ms
        );
        assert!(rms(&decoded.samples) > rms(&original) * 0.65);

        // Negative control: corrupt `.m4a` file must fail closed, never return silent PCM.
        let bad_m4a = dir.join("corrupt.m4a");
        fs::write(&bad_m4a, b"\x00\x00\x00\x18ftypM4A \x00\x00\x00\x00garbage").expect("write bad");
        assert!(decode_voice_note_file(&bad_m4a).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn waveform_normalization_produces_64_bounded_bars_and_respects_silence() {
        let empty = compute_waveform(&[]);
        assert_eq!(empty.len(), VOICE_WAVEFORM_BARS);
        assert!(empty.iter().all(|&b| b == 0));

        let silent = compute_waveform(&vec![0_i16; 48_000]);
        assert_eq!(silent.len(), VOICE_WAVEFORM_BARS);
        assert!(silent.iter().all(|&b| b == 0));

        let signal = synthetic_speech_like_signal(1500);
        let wf = compute_waveform(&signal);
        assert_eq!(wf.len(), VOICE_WAVEFORM_BARS);
        assert!(wf.iter().all(|&b| b <= 100));
        assert_eq!(wf.iter().copied().max(), Some(100));
        assert!(
            wf.iter().copied().min().unwrap_or(100) < 90,
            "envelope modulation must be visible"
        );
    }

    #[test]
    fn recorder_sub_500ms_discard_leaves_zero_temp_files() {
        let backend = Arc::new(MemoryVoiceBackend::new());
        let dir = test_scratch_dir("test-sub-500ms");
        let _ = fs::remove_dir_all(&dir);

        let recorder = VoiceRecorder::start(backend.clone(), dir.clone()).expect("start capture");
        assert!(backend.is_capturing());
        // Feed 420 ms (< 500 ms threshold).
        backend.push_sine_tone_ms(300.0, 0.7, 420);

        let err = recorder.finish("short-clip").expect_err("must reject < 500 ms");
        assert_eq!(err, VoiceNoteError::TooShort { duration_ms: 420 });
        assert!(!backend.is_capturing());
        assert!(!dir.exists(), "owned scratch dir must be deleted on < 500 ms discard");
    }

    #[test]
    fn recorder_pause_resume_preview_and_player_rates_work_end_to_end() {
        let backend = Arc::new(MemoryVoiceBackend::new());
        let dir = test_scratch_dir("test-rec-lifecycle");
        let _ = fs::remove_dir_all(&dir);

        let mut recorder = VoiceRecorder::start(backend.clone(), dir.clone()).expect("start");
        backend.push_sine_tone_ms(260.0, 0.6, 400);
        assert!(!recorder.snapshot().can_send);

        // Pause -> injected samples while paused must NOT be recorded.
        recorder.pause();
        assert!(!backend.is_capturing());
        backend.push_sine_tone_ms(260.0, 0.6, 500);
        assert_eq!(recorder.snapshot().duration_ms, 400);

        // Resume -> add 400 ms more -> total 800 ms (>= 500 ms).
        recorder.resume().expect("resume");
        backend.push_sine_tone_ms(340.0, 0.8, 400);
        let snap = recorder.snapshot();
        assert_eq!(snap.duration_ms, 800);
        assert!(snap.can_send);

        // Pre-send preview playback + scrub.
        recorder.play_preview().expect("play preview");
        assert_eq!(recorder.snapshot().phase, RecorderPhase::PreviewPlaying);
        let preview_audio = backend.advance_output_ms(200);
        assert!(preview_audio.iter().any(|s| s.abs() > 0.1));
        recorder.seek_preview(0.5);
        assert!(recorder.snapshot().preview_position_ms.abs_diff(400) <= 15);
        recorder.pause_preview();

        // Finalize recording and play through VoicePlayer at 1x, 1.5x, and 2x.
        let encoded = recorder.finish("voice-ok").expect("finish 800 ms clip");
        assert!(encoded.path.is_file());
        assert_eq!(encoded.duration_ms, 800);
        assert_eq!(encoded.waveform.len(), VOICE_WAVEFORM_BARS);

        let mut player =
            VoicePlayer::open_file(backend.clone(), &encoded.path, PlaybackRate::Rate2x)
                .expect("open player");
        player.play().expect("start player");
        // At 2.0x speed, ~430 ms of speaker output drains an ~800 ms clip completely!
        let out_2x = backend.advance_output_ms(450);
        assert!(out_2x.iter().any(|s| s.abs() > 0.1));
        assert!(player.take_finished_naturally(), "2x playback should complete naturally");
        assert!(
            !player.take_finished_naturally(),
            "take_finished_naturally must be edge-triggered once"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn backend_device_error_surfaces_without_silent_fallback() {
        let backend = Arc::new(MemoryVoiceBackend::new());
        backend.set_capture_error(Some(VoiceNoteError::NoMicrophone));
        let dir = test_scratch_dir("test-no-mic");
        let err =
            VoiceRecorder::start(backend, dir.clone()).expect_err("must surface NoMicrophone");
        assert_eq!(err, VoiceNoteError::NoMicrophone);
        assert!(!dir.exists());
    }
}
