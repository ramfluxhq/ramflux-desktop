// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! GPUI integration tests for the Telegram-style Voice Recording Bar,
//! dedicated Voice Message Bubble, localized previews (`en` & `zh-CN`),
//! speed cycling (`1x -> 1.5x -> 2x`), unheard dot clearing, and sequential
//! chronological auto-play.

mod common;

use std::path::PathBuf;
use std::sync::Arc;

use common::*;
use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use ramflux_desktop_core::{
    ContextId, Direction, DomainEvent, Lifecycle, MessagePayload, Moment, MomentId, MomentKind,
    Object, ObjectId, ParticipantId, Receipt, Timestamp, TransferState, VoiceNoteView, methods,
};
use ramflux_desktop_media::voice_note::{
    MemoryVoiceBackend, PlaybackRate, VoiceNoteError, compute_waveform, decode_voice_note_file,
    encode_ogg_opus,
};
use ramflux_desktop_ui::voice_playback::{install_voice_backend, playback_entity};

fn temp_ui_voice_dir(tag: &str) -> PathBuf {
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("ramflux-ui-vn-{tag}-{pid}-{nanos}"));
    std::fs::create_dir_all(&dir).expect("create temp ui voice dir");
    dir
}

fn write_test_ogg(
    dir: &std::path::Path,
    name: &str,
    duration_ms: u64,
    freq: f32,
) -> (PathBuf, Vec<u8>) {
    let count = ((duration_ms * 48_000) / 1000) as usize;
    let pcm: Vec<i16> = (0..count)
        .map(|i| {
            let t = i as f32 / 48_000.0;
            ((t * std::f32::consts::TAU * freq).sin() * 18_000.0).round() as i16
        })
        .collect();
    let bars = compute_waveform(&pcm);
    let ogg_bytes = encode_ogg_opus(&pcm).expect("encode test ogg");
    let path = dir.join(name);
    std::fs::write(&path, &ogg_bytes).expect("write test ogg");
    (path, bars)
}

#[gpui_kit::test]
fn composer_mic_transitions_recording_bar_discard_pause_preview_cancel_and_send(
    cx: &mut TestAppContext,
) {
    let (handle, shell) = open(cx, "s02_daily");
    ramflux_desktop_ui::i18n::set_locale("en");
    advance(cx, 3_000);

    let backend = Arc::new(MemoryVoiceBackend::new());
    cx.update(|cx| {
        install_voice_backend(backend.clone(), cx);
    });

    // 1. Empty composer shows Microphone vector button (`#composer-voice-record`), NOT `#composer-send`.
    assert!(exists(cx, handle, "composer-voice-record"), "Mic button shown when input is empty");
    assert!(!exists(cx, handle, "composer-send"), "Send button hidden when input is empty");

    // Typing text transitions `#composer-voice-record` -> `#composer-send`; clearing restores Mic.
    type_into(cx, handle, "composer-input", "Hello");
    assert!(exists(cx, handle, "composer-send"), "Send button shown when text is typed");
    assert!(!exists(cx, handle, "composer-voice-record"), "Mic button hidden when text is typed");

    let input_entity =
        cx.update(|cx| shell.read(cx).workspace().read(cx).composer().read(cx).input().clone());
    in_window(cx, handle, move |window, cx| {
        input_entity.update(cx, |input, cx| input.set_value("", window, cx));
    });
    assert!(exists(cx, handle, "composer-voice-record"), "Mic button returns when input cleared");

    // 2. Negative control A: `NoMicrophone` hardware error fails closed with alert notice (never fake-records!).
    backend.set_capture_error(Some(VoiceNoteError::NoMicrophone));
    click(cx, handle, "composer-voice-record");
    assert!(!exists(cx, handle, "composer-voice-bar"), "recording bar must not open without mic");
    assert!(exists(cx, handle, "composer-voice-notice"), "typed microphone error notice shown");
    backend.set_capture_error(None);

    // 3. Negative control B: `< 500 ms` accidental-tap discard produces zero sent intent!
    click(cx, handle, "composer-voice-record");
    assert!(exists(cx, handle, "composer-voice-bar"), "Voice Recording Bar opens");
    backend.push_sine_tone_ms(440.0, 0.55, 320);
    advance(cx, 60);
    click(cx, handle, "composer-voice-send");
    assert!(!exists(cx, handle, "composer-voice-bar"), "short tap exits recording bar");
    assert!(exists(cx, handle, "composer-voice-notice"), "short-tap hint displayed");
    assert!(
        !bodies(cx, &shell).iter().any(|(_, b)| b.get("voice_note").is_some()),
        "NEGATIVE CONTROL: < 500 ms voice clip must never dispatch SendVoiceNote"
    );

    // 4. Cancel (`#composer-voice-cancel`) discards buffered audio without sending.
    click(cx, handle, "composer-voice-record");
    assert!(exists(cx, handle, "composer-voice-bar"));
    backend.push_sine_tone_ms(440.0, 0.55, 800);
    advance(cx, 60);
    click(cx, handle, "composer-voice-cancel");
    assert!(!exists(cx, handle, "composer-voice-bar"), "Cancel closes Voice Recording Bar");
    assert!(
        !bodies(cx, &shell).iter().any(|(_, b)| b.get("voice_note").is_some()),
        "Cancel must not dispatch SendVoiceNote"
    );

    // 5. Full Pause -> Preview Play -> Resume -> Send workflow (>= 500 ms).
    click(cx, handle, "composer-voice-record");
    assert!(exists(cx, handle, "composer-voice-bar"));
    backend.push_sine_tone_ms(440.0, 0.5, 450);
    advance(cx, 60);

    // Pause recording -> start pre-send Preview Play -> verify output stream active -> Resume recording!
    click(cx, handle, "composer-voice-pause");
    assert!(!backend.is_capturing(), "Pause stops active mic capture");
    click(cx, handle, "composer-voice-preview");
    assert!(backend.is_playing_output(), "Preview Play opens audio output stream");
    backend.advance_output_ms(150);
    advance(cx, 60);

    // Resume recording and add another 450 ms (900 ms total).
    click(cx, handle, "composer-voice-pause");
    assert!(backend.is_capturing(), "Resume restarts mic capture");
    backend.push_sine_tone_ms(660.0, 0.65, 450);
    advance(cx, 60);

    click(cx, handle, "composer-voice-send");
    assert!(!exists(cx, handle, "composer-voice-bar"), "Send closes Voice Recording Bar");

    let body = last_body(cx, &shell, methods::ATTACH_OBJECT);
    assert_eq!(body["context_id"], "c-team");
    let vn = &body["voice_note"];
    assert_eq!(vn["duration_ms"], 900);
    let wf = vn["waveform"].as_array().expect("64-bar waveform");
    assert_eq!(wf.len(), 64);
    assert!(wf.iter().any(|v| v.as_u64().unwrap_or(0) > 25), "non-silent recorded waveform");

    let encoded_path = PathBuf::from(vn["path"].as_str().expect("encoded path"));
    let mime = vn["mime_type"].as_str().expect("mime_type");
    assert!(matches!(mime, "audio/mp4" | "audio/ogg"), "unexpected voice note mime_type: {mime}");
    let decoded = decode_voice_note_file(&encoded_path).expect("decode recorded clip");
    assert!(
        (820..=1_050).contains(&decoded.duration_ms),
        "decoded duration {} ms should match 900 ms recording",
        decoded.duration_ms
    );
    let peak = decoded.samples.iter().fold(0_i32, |acc, &s| acc.max(i32::from(s).abs()));
    assert!(peak > 4_000, "decoded recorded voice note is non-silent (peak={peak})");
    if let Some(parent) = encoded_path.parent() {
        let _ = std::fs::remove_dir_all(parent);
    }
}

#[gpui_kit::test]
fn voice_note_bubble_unheard_dot_speed_cycle_sequential_autoplay_and_localized_previews(
    cx: &mut TestAppContext,
) {
    let _guard = locale_guard();
    ramflux_desktop_ui::i18n::set_locale("en");

    let scratch = temp_ui_voice_dir("bubbles");
    let (vn1_path, vn1_bars) = write_test_ogg(&scratch, "vn1.ogg", 600, 440.0);
    let (vn2_path, vn2_bars) = write_test_ogg(&scratch, "vn2.ogg", 700, 554.0);
    let (vn3_path, vn3_bars) = write_test_ogg(&scratch, "vn3.ogg", 420, 660.0);

    let (handle, shell) = open(cx, "s02_daily");
    ramflux_desktop_ui::i18n::set_locale("en");
    advance(cx, 3_000);

    let backend = Arc::new(MemoryVoiceBackend::new());
    cx.update(|cx| {
        install_voice_backend(backend.clone(), cx);
    });

    let base_at = with_store(cx, &shell, |s| {
        s.context_moments(&ContextId::new("c-team"))
            .next_back()
            .map_or(2_000_000_000_000, |m| m.at.0)
    });
    let store = store_handle(cx, &shell);
    cx.update(|cx| {
        store.update(cx, |h, _| {
            let mock = h.mock_mut().expect("mock source");
            for (mid, oid, origin, at_ms, dur_ms, path, bars, played) in [
                (
                    "m-vn-1",
                    "obj-vn-1",
                    "p-ana",
                    base_at + 10_000,
                    600_u64,
                    &vn1_path,
                    &vn1_bars,
                    false,
                ),
                (
                    "m-vn-2",
                    "obj-vn-2",
                    "p-ana",
                    base_at + 20_000,
                    700_u64,
                    &vn2_path,
                    &vn2_bars,
                    false,
                ),
                (
                    "m-vn-3",
                    "obj-vn-3",
                    "p-me",
                    base_at + 30_000,
                    12_340_u64,
                    &vn3_path,
                    &vn3_bars,
                    true,
                ),
            ] {
                let obj_id = ObjectId::new(oid);
                let size = std::fs::metadata(path).map_or(1024, |m| m.len());
                mock.inject(
                    0,
                    DomainEvent::ObjectUpserted(Object {
                        id: obj_id.clone(),
                        name: Some("voice.ogg".to_owned()),
                        size: Some(size),
                        direction: if origin == "p-me" {
                            Direction::Outbound
                        } else {
                            Direction::Inbound
                        },
                        transfer: TransferState::Complete,
                        saved_to: None,
                        preview: None,
                        mime: Some("audio/ogg".to_owned()),
                        local_path: Some(path.to_string_lossy().into_owned()),
                        playable: true,
                        safe_open: false,
                    }),
                );
                mock.inject(
                    0,
                    DomainEvent::MomentAdded(Box::new(Moment {
                        id: MomentId::new(mid),
                        context_id: ContextId::new("c-team"),
                        origin: ParticipantId::new(origin),
                        at: Timestamp(at_ms),
                        lifecycle: Lifecycle::Done,
                        order: None,
                        journal: None,
                        kind: MomentKind::Message(MessagePayload {
                            text: String::new(),
                            receipt: Receipt::Delivered,
                            voice_note: Some(Box::new(VoiceNoteView {
                                object_id: obj_id,
                                mime_type: "audio/ogg".to_owned(),
                                size,
                                duration_ms: dur_ms,
                                duration_text: None,
                                waveform: bars.clone(),
                            })),
                            voice_played: played,
                            ..MessagePayload::default()
                        }),
                    })),
                );
            }
        });
    });
    advance(cx, 100);

    ramflux_desktop_ui::i18n::set_locale("en");
    let stack = cx.update(|cx| shell.read(cx).workspace().read(cx).conversation_list().clone());
    in_window(cx, handle, |window, cx| {
        stack.update(cx, |s, cx| {
            s.set_unread_only(true, cx);
            s.set_unread_only(false, cx);
        });
        window.refresh();
        window.render_frame(cx);
    });

    // 1. Verify localized sidebar preview in English ("Voice message (0:12)") and Simplified Chinese.
    let en_row_label = in_window(cx, handle, |w, _| {
        w.try_find("stack-c-team").and_then(|el| el.label().map(str::to_owned)).unwrap_or_default()
    });
    assert!(
        en_row_label.contains("Voice message (0:12)"),
        "English sidebar preview renders 'Voice message (0:12)', got: {en_row_label:?}"
    );

    ramflux_desktop_ui::i18n::set_locale("zh-CN");
    in_window(cx, handle, |window, cx| {
        stack.update(cx, |s, cx| {
            s.set_unread_only(true, cx);
            s.set_unread_only(false, cx);
        });
        window.refresh();
        window.render_frame(cx);
    });
    let zh_expected = "\u{8bed}\u{97f3}\u{6d88}\u{606f} (0:12)";
    assert_eq!(
        ramflux_desktop_ui::i18n::tr_args(
            "moment.voice_note.with_duration",
            &[("duration", "0:12")],
        )
        .as_ref(),
        zh_expected
    );
    assert_eq!(
        ramflux_desktop_ui::i18n::tr_args(
            "moment.voice_note.with_duration",
            &[("duration", "0:01")],
        )
        .as_ref(),
        "\u{8bed}\u{97f3}\u{6d88}\u{606f} (0:01)"
    );
    let zh_row_label = in_window(cx, handle, |w, _| {
        w.try_find("stack-c-team").and_then(|el| el.label().map(str::to_owned)).unwrap_or_default()
    });
    assert!(
        zh_row_label.contains(zh_expected),
        "zh-CN voice note preview painted in sidebar, got: {zh_row_label:?}"
    );

    // Restore English for remaining UI assertions.
    ramflux_desktop_ui::i18n::set_locale("en");
    in_window(cx, handle, |window, cx| {
        stack.update(cx, |s, cx| {
            s.set_unread_only(true, cx);
            s.set_unread_only(false, cx);
        });
        window.refresh();
        window.render_frame(cx);
    });

    // 2. Verify 3 voice note bubbles rendered, and ONLY the 2 incoming unplayed ones show `#voice-note-unheard`.
    let (bubble_count, unheard_before) = in_window(cx, handle, |window, _| {
        (window.find_all("message-voice-note").len(), window.find_all("voice-note-unheard").len())
    });
    assert_eq!(bubble_count, 3, "all 3 voice note bubbles painted");
    assert_eq!(
        unheard_before, 2,
        "strictly 2 unheard dots (incoming unplayed m-vn-1 & m-vn-2; never outgoing m-vn-3)"
    );

    // 3. Click `#voice-note-speed` to verify `1x -> 1.5x -> 2x -> 1x` global speed toggle.
    let rate_of = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let p = playback_entity(cx);
            p.read(cx).rate()
        })
    };
    assert_eq!(rate_of(cx), PlaybackRate::Rate1x);
    click_in(cx, handle, "moment-m-vn-1", "voice-note-speed");
    assert_eq!(rate_of(cx), PlaybackRate::Rate1_5x);
    click_in(cx, handle, "moment-m-vn-1", "voice-note-speed");
    assert_eq!(rate_of(cx), PlaybackRate::Rate2x);
    click_in(cx, handle, "moment-m-vn-1", "voice-note-speed");
    assert_eq!(rate_of(cx), PlaybackRate::Rate1x);

    // 4. Click Play on `m-vn-1`: marks `m-vn-1` played (`MESSAGE_VOICE_PLAYED`), clears 1 unheard dot,
    // and starts audio playback!
    click_in(cx, handle, "moment-m-vn-1", "voice-note-play");
    advance(cx, 80);

    let vn1_playing = cx.update(|cx| {
        let p = playback_entity(cx);
        p.update(cx, |p, _| {
            p.bubble_state(&MomentId::new("m-vn-1"), &ObjectId::new("obj-vn-1")).playing
        })
    });
    assert!(vn1_playing, "m-vn-1 is actively playing");
    let vp_body_1 = last_body(cx, &shell, methods::MESSAGE_VOICE_PLAYED);
    assert_eq!(vp_body_1["moment_id"], "m-vn-1");

    let unheard_after_first =
        in_window(cx, handle, |window, _| window.find_all("voice-note-unheard").len());
    assert_eq!(unheard_after_first, 1, "m-vn-1 unheard dot cleared after play");

    // 5. Advance audio output past `m-vn-1`'s 600 ms duration -> natural 100% completion triggers
    // sequential chronological auto-play of `m-vn-2` and marks `m-vn-2` played too!
    backend.advance_output_ms(750);
    advance(cx, 120);
    in_window(cx, handle, |_, _| {});
    advance(cx, 80);

    let vn2_playing = cx.update(|cx| {
        let p = playback_entity(cx);
        p.update(cx, |p, _| {
            p.bubble_state(&MomentId::new("m-vn-2"), &ObjectId::new("obj-vn-2")).playing
        })
    });
    assert!(
        vn2_playing,
        "SEQUENTIAL AUTO-PLAY: completing m-vn-1 automatically advances to m-vn-2"
    );
    let vp_body_2 = last_body(cx, &shell, methods::MESSAGE_VOICE_PLAYED);
    assert_eq!(vp_body_2["moment_id"], "m-vn-2");

    let unheard_after_second =
        in_window(cx, handle, |window, _| window.find_all("voice-note-unheard").len());
    assert_eq!(unheard_after_second, 0, "m-vn-2 unheard dot cleared on auto-play");

    let _ = std::fs::remove_dir_all(&scratch);
}
