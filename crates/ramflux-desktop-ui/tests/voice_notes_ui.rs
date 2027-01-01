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
            s.reload(cx);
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
            s.reload(cx);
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
            s.reload(cx);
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

#[gpui_kit::test]
fn voice_offline_cached_playback_and_uncached_offline_vs_expired_play_and_transcribe_ux(
    cx: &mut TestAppContext,
) {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use ramflux_desktop_sdk::SdkConfig;
    use ramflux_desktop_test::fake_bus::{FakeBus, Reply, socket_path};
    use ramflux_desktop_ui::i18n::{self, tr};
    use ramflux_desktop_ui::shell::{ShellOptions, SourceChoice};
    use ramflux_desktop_ui::workspace::PrefsStore;
    use serde_json::{Value, json};

    let _locale = locale_guard();
    let scratch = temp_ui_voice_dir("offline-ux");
    let (cached_ogg_path, cached_bars) = write_test_ogg(&scratch, "cached.ogg", 900, 440.0);
    let cached_ogg_bytes = std::fs::read(&cached_ogg_path).expect("read cached ogg");

    let frames: BTreeMap<String, Value> = serde_json::from_str(include_str!(
        "../../ramflux-desktop-sdk/tests/fixtures/rfd_frames.json"
    ))
    .expect("rfd_frames fixture");

    let import_begin_calls = Arc::new(AtomicUsize::new(0));
    let import_begin_calls_bus = Arc::clone(&import_begin_calls);
    let bars_for_bus = cached_bars.clone();
    let cached_len = cached_ogg_bytes.len();

    let path = socket_path("ui-vn-offline-ux");
    let state_dir = path.with_extension("state");
    let _ = std::fs::remove_dir_all(&state_dir);
    let media_folder = state_dir.join("media").join("acct-main");
    std::fs::create_dir_all(&media_folder).expect("create media folder");

    // Pre-populate the verified BLAKE3 disk cache for `m-vn-cached#0` to simulate
    // a voice note downloaded or sent in a prior Desktop session before going offline.
    let persisted = ramflux_desktop_sdk::local::media_index::persist_outbound_file(
        &media_folder,
        "m-vn-cached#0",
        &cached_ogg_path,
        Some("audio/ogg"),
    )
    .expect("persist cached voice note");
    assert!(persisted.is_file());

    let fake = FakeBus::start(&path, move |method, _, body| match method {
        "mcp.approval.list" => Reply::Ok(json!({ "approvals": [], "next_cursor": null })),
        "account.list" => {
            let mut list = frames["account.list"].clone();
            if let Some(details) = list["account_details"].as_array_mut() {
                for row in details {
                    row["networking"] = json!("pending");
                }
            }
            Reply::Ok(list)
        }
        "account.status" => {
            let mut st = frames["account.status"].clone();
            st["state"] = json!("unlocked");
            st["networking"] = json!("pending");
            Reply::Ok(st)
        }
        "message.read" if body["conversation_id"] == "dm-ana" => {
            let mut page = frames["message.read"].clone();
            let base = page["messages"][1].clone();

            let mut cached = base.clone();
            cached["id"] = json!("m-vn-cached");
            cached["is_own"] = json!(true);
            cached["text"] = json!("");
            cached["hlc_ms"] = json!(1_790_200_100_000_u64);
            cached["voice_note"] = json!({
                "mime_type": "audio/ogg",
                "size": cached_len,
                "duration_ms": 900,
                "waveform": bars_for_bus
            });

            let mut offline_uncached = base.clone();
            offline_uncached["id"] = json!("m-vn-offline");
            offline_uncached["is_own"] = json!(false);
            offline_uncached["text"] = json!("");
            offline_uncached["hlc_ms"] = json!(1_790_200_200_000_u64);
            offline_uncached["voice_played"] = json!(false);
            offline_uncached["voice_note"] = json!({
                "mime_type": "audio/ogg",
                "size": 2048,
                "duration_ms": 3400,
                "waveform": [20, 55, 80, 35],
                "expires_at": 4_102_444_800_u64
            });

            let mut expired_uncached = base;
            expired_uncached["id"] = json!("m-vn-expired");
            expired_uncached["is_own"] = json!(false);
            expired_uncached["text"] = json!("");
            expired_uncached["hlc_ms"] = json!(1_700_000_000_000_u64);
            expired_uncached["voice_played"] = json!(false);
            expired_uncached["voice_note"] = json!({
                "mime_type": "audio/ogg",
                "size": 2048,
                "duration_ms": 4800,
                "waveform": [15, 45, 70, 25],
                "expires_at": 1_700_086_400_u64
            });

            page["messages"] = json!([offline_uncached, cached, expired_uncached]);
            page["snapshot_sequence"] = json!(30);
            Reply::Ok(page)
        }
        "attachment.enable" => {
            Reply::Error("NetworkingPending", "networking_pending: node unreachable".to_owned())
        }
        "attachment.import.begin" => {
            import_begin_calls_bus.fetch_add(1, Ordering::SeqCst);
            let mid = body["message_id"].as_str().unwrap_or_default();
            if mid == "m-vn-expired" {
                Reply::Error("ValidationFailed", "expired: relay retention ended".to_owned())
            } else {
                Reply::Error(
                    "NetworkingPending",
                    "networking_pending: voice message not cached locally".to_owned(),
                )
            }
        }
        "conversation.transcribe_voice" => {
            let mid = body["message_id"].as_str().unwrap_or_default();
            if mid == "m-vn-expired" {
                Reply::Error("ValidationFailed", "attachment_expired: retention ended".to_owned())
            } else {
                Reply::Error(
                    "NetworkingPending",
                    "attachment_unavailable_offline: offline and uncached".to_owned(),
                )
            }
        }
        _ => Reply::Ok(frames.get(method).cloned().unwrap_or_else(|| json!({}))),
    });
    fake.enable_stream();

    let mut cfg = SdkConfig::new(&path);
    cfg.call_api = false;
    cfg.backup_api = false;
    cfg.settings_path = Some(state_dir.join("desktop-settings.json"));
    let options = ShellOptions {
        source: SourceChoice::Rfd(cfg),
        scenario: String::new(),
        start_clock: true,
        wall_clock: false,
        prefs: PrefsStore::in_memory(),
        launch: ramflux_desktop_ui::launch::LaunchOptions::in_memory(),
    };
    let (handle, shell) = open_sized(cx, options, 1180.);
    cx.update(|cx| i18n::select_locale("en", cx));

    let backend = Arc::new(MemoryVoiceBackend::new());
    cx.update(|cx| {
        install_voice_backend(backend.clone(), cx);
    });

    fn wait_for(
        cx: &mut TestAppContext,
        what: &str,
        mut cond: impl FnMut(&mut TestAppContext) -> bool,
    ) {
        let limit = Instant::now() + WAIT_LIMIT;
        while !cond(cx) {
            assert!(Instant::now() < limit, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
            advance(cx, 50);
        }
    }
    let label_in = |cx: &mut TestAppContext, scope: &str, id: &'static str| -> Option<String> {
        let scope = scope.to_owned();
        in_window(cx, handle, move |window, _| {
            window.within(scope).try_find(id).and_then(|el| el.label().map(str::to_owned))
        })
    };

    wait_for_workspace(cx, &shell);
    wait_for(cx, "stream active", |_| fake.streaming("acct-main"));

    let ws = workspace(cx, &shell);
    in_window(cx, handle, |window, cx| {
        ws.update(cx, |w, cx| w.select_context(Some(ContextId::new("dm-ana")), window, cx));
    });

    let cached_scope = "moment-msg:dm-ana:m-vn-cached";
    let offline_scope = "moment-msg:dm-ana:m-vn-offline";
    let expired_scope = "moment-msg:dm-ana:m-vn-expired";

    wait_for(cx, "all 3 voice note rows painted", |cx| {
        exists_in(cx, handle, cached_scope, "voice-note-play")
            && exists_in(cx, handle, offline_scope, "voice-note-play")
            && exists_in(cx, handle, expired_scope, "voice-note-play")
    });

    // 1. POSITIVE OFFLINE PLAYBACK CONTROL: `m-vn-cached` plays immediately from BLAKE3-verified disk cache
    // with ZERO `attachment.import.begin` calls for `m-vn-cached`!
    assert!(
        !fake
            .seen()
            .iter()
            .any(|r| r.method == "attachment.import.begin" && r.body["message_id"] == "m-vn-cached"),
        "BLAKE3-verified cached voice note must NEVER trigger attachment.import.begin"
    );
    click_in(cx, handle, cached_scope, "voice-note-play");
    advance(cx, 60);
    let cached_playing = cx.update(|cx| {
        let p = playback_entity(cx);
        p.update(cx, |p, _| {
            p.bubble_state(
                &MomentId::new("msg:dm-ana:m-vn-cached"),
                &ObjectId::new("m-vn-cached#0"),
            )
            .playing
        })
    });
    assert!(cached_playing, "cached voice note plays 100% offline immediately after restart");
    assert!(
        !exists_in(cx, handle, cached_scope, "voice-note-error"),
        "cached offline playback must render zero error text"
    );
    // Pause cached playback before testing uncached error states.
    click_in(cx, handle, cached_scope, "voice-note-play");
    advance(cx, 40);

    // 2. EXPIRED ANCIENT VOICE NOTE CONTROL (`expires_at < now`, uncached):
    // Immediately displays inline expired notice, Play is disabled/muted, and `->A` renders expired transcribe copy without Retry!
    assert_eq!(
        label_in(cx, expired_scope, "voice-note-error").as_deref(),
        Some("Voice message expired and isn't cached on this device")
    );
    let imports_before_expired_click = import_begin_calls.load(Ordering::SeqCst);
    click_in(cx, handle, expired_scope, "voice-note-play");
    advance(cx, 80);
    assert_eq!(
        import_begin_calls.load(Ordering::SeqCst),
        imports_before_expired_click,
        "clicking disabled Play on an expired uncached voice note must issue zero import RPCs"
    );
    let expired_snap = cx.update(|cx| {
        let p = playback_entity(cx);
        p.update(cx, |p, _| {
            p.bubble_state(
                &MomentId::new("msg:dm-ana:m-vn-expired"),
                &ObjectId::new("m-vn-expired#0"),
            )
        })
    });
    assert!(!expired_snap.awaiting_download && !expired_snap.playing);

    click_in(cx, handle, expired_scope, "voice-note-transcribe");
    wait_for(cx, "expired transcribe notice rendered", |cx| {
        exists_in(cx, handle, expired_scope, "voice-note-transcript-error")
    });
    assert_eq!(
        label_in(cx, expired_scope, "voice-note-transcript-error").as_deref(),
        Some("Voice message expired and can't be transcribed")
    );
    assert!(
        !exists_in(cx, handle, expired_scope, "voice-note-transcript-retry"),
        "expired uncached voice note transcript error must omit pointless Retry button"
    );

    // 3. UNCACHED OFFLINE VOICE NOTE CONTROL (`NetworkingPending` / `attachment_unavailable_offline`):
    // Clicking Play cancels `awaiting_download` spinner immediately on offline refusal, keeps unheard dot intact,
    // and renders distinct offline playback & offline transcribe notices (with `[Retry]` on transcribe)!
    click_in(cx, handle, offline_scope, "voice-note-play");
    wait_for(cx, "offline uncached playback notice rendered and spinner stopped", |cx| {
        label_in(cx, offline_scope, "voice-note-error").as_deref()
            == Some("Offline \u{2014} voice message isn't cached on this device")
    });
    let offline_snap = cx.update(|cx| {
        let p = playback_entity(cx);
        p.update(cx, |p, _| {
            p.bubble_state(
                &MomentId::new("msg:dm-ana:m-vn-offline"),
                &ObjectId::new("m-vn-offline#0"),
            )
        })
    });
    assert!(
        !offline_snap.awaiting_download,
        "Play loading spinner MUST stop immediately when offline download fails"
    );
    assert!(
        exists_in(cx, handle, offline_scope, "voice-note-unheard"),
        "failed offline Play attempt MUST NOT clear the unheard indicator"
    );

    click_in(cx, handle, offline_scope, "voice-note-transcribe");
    wait_for(cx, "offline transcribe notice rendered", |cx| {
        exists_in(cx, handle, offline_scope, "voice-note-transcript-error")
    });
    assert_eq!(
        label_in(cx, offline_scope, "voice-note-transcript-error").as_deref(),
        Some("Offline \u{2014} download this voice message when back online to transcribe")
    );
    assert!(
        exists_in(cx, handle, offline_scope, "voice-note-transcript-retry"),
        "offline transcribe failure must retain Retry button for reconnection"
    );

    // 4. Switch to `zh-CN` live and verify exact canonical `zh-CN` contract copy on all 4 surfaces!
    cx.update(|cx| i18n::select_locale("zh-CN", cx));
    in_window(cx, handle, |window, cx| {
        window.refresh();
        window.render_frame(cx);
    });
    assert_eq!(
        label_in(cx, offline_scope, "voice-note-error").as_deref(),
        Some(tr("moment.voice_note.offline_uncached").as_ref())
    );
    assert_eq!(
        tr("moment.voice_note.offline_uncached").as_ref(),
        "\u{5f53}\u{524d}\u{79bb}\u{7ebf}\u{ff0c}\u{6b64}\u{8bed}\u{97f3}\u{672a}\u{5728}\u{672c}\u{5730}\u{7f13}\u{5b58}"
    );
    assert_eq!(
        label_in(cx, expired_scope, "voice-note-error").as_deref(),
        Some(
            "\u{8bed}\u{97f3}\u{5df2}\u{8fc7}\u{671f}\u{ff0c}\u{4e14}\u{672a}\u{5728}\u{672c}\u{5730}\u{7f13}\u{5b58}"
        )
    );
    assert_eq!(
        label_in(cx, offline_scope, "voice-note-transcript-error").as_deref(),
        Some(
            "\u{5f53}\u{524d}\u{79bb}\u{7ebf}\u{4e14}\u{8bed}\u{97f3}\u{672a}\u{7f13}\u{5b58}\u{ff0c}\u{6062}\u{590d}\u{8054}\u{7f51}\u{540e}\u{53ef}\u{8f6c}\u{6587}\u{5b57}"
        )
    );
    assert_eq!(
        label_in(cx, expired_scope, "voice-note-transcript-error").as_deref(),
        Some(
            "\u{8bed}\u{97f3}\u{5df2}\u{8fc7}\u{671f}\u{ff0c}\u{65e0}\u{6cd5}\u{8f6c}\u{6587}\u{5b57}"
        )
    );

    cx.update(|cx| i18n::select_locale("en", cx));
    fake.shutdown();
    let _ = std::fs::remove_dir_all(&scratch);
    let _ = std::fs::remove_dir_all(&state_dir);
}

#[gpui_kit::test]
fn voice_play_p0_p1_audit_inbound_missing_waiting_refused_and_empty_reason(
    cx: &mut TestAppContext,
) {
    use ramflux_desktop_ui::i18n::{self, tr};
    use ramflux_desktop_ui::voice_playback::VoicePlayFailure;

    let _locale = locale_guard();
    let (handle, shell) = open(cx, "s02_daily");
    cx.update(|cx| i18n::select_locale("en", cx));
    advance(cx, 3_000);

    let backend = Arc::new(MemoryVoiceBackend::new());
    cx.update(|cx| install_voice_backend(backend.clone(), cx));

    let scratch = temp_ui_voice_dir("p0-p1-audit");
    let (real_ogg, bars) = write_test_ogg(&scratch, "recovered.ogg", 900, 520.0);
    let real_len = std::fs::metadata(&real_ogg).expect("ogg len").len();

    let ctx_id = ContextId::new("c-team");
    let base_at = with_store(cx, &shell, |s| {
        s.context_moments(&ctx_id).next_back().map_or(2_000_000_000_000, |m| m.at.0)
    });
    let store = store_handle(cx, &shell);
    let push = |cx: &mut TestAppContext, event: DomainEvent| {
        cx.update(|cx| {
            store.update(cx, |h, cx| {
                h.mock_mut().expect("mock source").inject(0, event);
                h.step(cx);
            });
        });
        cx.run_until_parked();
    };
    let sender = ParticipantId::new("p-ana");
    let make_voice_moment = |id: &str, oid: &str, at: i64| {
        DomainEvent::MomentAdded(Box::new(Moment {
            id: MomentId::new(id),
            context_id: ctx_id.clone(),
            origin: sender.clone(),
            at: Timestamp(at),
            lifecycle: Lifecycle::Done,
            journal: None,
            order: None,
            kind: MomentKind::Message(MessagePayload {
                text: String::new(),
                receipt: Receipt::Delivered,
                tombstone: false,
                attachment: None,
                voice_note: Some(Box::new(VoiceNoteView {
                    object_id: ObjectId::new(oid),
                    mime_type: "audio/ogg".to_owned(),
                    size: real_len,
                    duration_ms: 900,
                    waveform: bars.clone(),
                    duration_text: None,
                })),
                voice_played: false,
                ..Default::default()
            }),
        }))
    };
    let make_unrelated_object = |id: &str| {
        DomainEvent::ObjectUpserted(Object {
            id: ObjectId::new(id),
            name: Some("other.bin".to_owned()),
            size: Some(64),
            direction: Direction::Inbound,
            transfer: TransferState::Queued,
            saved_to: None,
            preview: None,
            mime: Some("application/octet-stream".to_owned()),
            local_path: None,
            playable: false,
            safe_open: false,
        })
    };

    // Seed 4 audit-covered inbound voice notes into the open conversation:
    // (1) Inbound Complete whose cached file vanished from disk (`!is_file()`)
    // (2) Inbound Waiting (queued offline) with no local file
    // (3) Inbound Deleting (policy refuses PullObject -> must immediately fail, never spin)
    // (4) Inbound Failed { reason: "" } (empty reason must render generic failure, never silent)
    push(
        cx,
        DomainEvent::ObjectUpserted(Object {
            id: ObjectId::new("o-vn-stale"),
            name: Some("stale.ogg".to_owned()),
            size: Some(real_len),
            direction: Direction::Inbound,
            transfer: TransferState::Complete,
            saved_to: None,
            preview: None,
            mime: Some("audio/ogg".to_owned()),
            local_path: Some(scratch.join("deleted-file.ogg").display().to_string()),
            playable: true,
            safe_open: true,
        }),
    );
    push(cx, make_voice_moment("m-vn-stale", "o-vn-stale", base_at + 10_001));

    push(
        cx,
        DomainEvent::ObjectUpserted(Object {
            id: ObjectId::new("o-vn-wait"),
            name: Some("wait.ogg".to_owned()),
            size: Some(real_len),
            direction: Direction::Inbound,
            transfer: TransferState::Waiting,
            saved_to: None,
            preview: None,
            mime: Some("audio/ogg".to_owned()),
            local_path: None,
            playable: false,
            safe_open: false,
        }),
    );
    push(cx, make_voice_moment("m-vn-wait", "o-vn-wait", base_at + 10_002));

    push(
        cx,
        DomainEvent::ObjectUpserted(Object {
            id: ObjectId::new("o-vn-refused"),
            name: Some("refused.ogg".to_owned()),
            size: Some(real_len),
            direction: Direction::Inbound,
            transfer: TransferState::Deleting,
            saved_to: None,
            preview: None,
            mime: Some("audio/ogg".to_owned()),
            local_path: None,
            playable: false,
            safe_open: false,
        }),
    );
    push(cx, make_voice_moment("m-vn-refused", "o-vn-refused", base_at + 10_003));

    push(
        cx,
        DomainEvent::ObjectUpserted(Object {
            id: ObjectId::new("o-vn-empty-fail"),
            name: Some("empty-fail.ogg".to_owned()),
            size: Some(real_len),
            direction: Direction::Inbound,
            transfer: TransferState::Failed { reason: String::new() },
            saved_to: None,
            preview: None,
            mime: Some("audio/ogg".to_owned()),
            local_path: None,
            playable: false,
            safe_open: false,
        }),
    );
    push(cx, make_voice_moment("m-vn-empty-fail", "o-vn-empty-fail", base_at + 10_004));

    in_window(cx, handle, |window, cx| {
        window.refresh();
        window.render_frame(cx);
    });

    let label_in = |cx: &mut TestAppContext, scope: &str, id: &'static str| -> Option<String> {
        let scope = scope.to_owned();
        in_window(cx, handle, move |window, _| {
            window.within(scope).try_find(id).and_then(|el| el.label().map(str::to_owned))
        })
    };

    // --- Path 1: Inbound Complete + missing local file -> PullObject accepted, then plays on recovery ---
    click_in(cx, handle, "moment-m-vn-stale", "voice-note-play");
    assert_eq!(
        last_body(cx, &shell, methods::OBJECT_PULL)["object_id"],
        "o-vn-stale",
        "Inbound Complete object whose cached file is missing MUST dispatch PullObject"
    );
    // Unrelated store event while PullObject is submitted must NOT cancel pending playback!
    push(cx, make_unrelated_object("o-unrelated-1"));
    let stale_mid = MomentId::new("m-vn-stale");
    let stale_oid = ObjectId::new("o-vn-stale");
    let still_pending = cx
        .update(|cx| playback_entity(cx).update(cx, |p, _| p.bubble_state(&stale_mid, &stale_oid)));
    assert!(
        still_pending.awaiting_download,
        "unrelated store update must not drop Submitted pending playback before object updates"
    );
    // Recovery delivers a real file -> playback begins automatically!
    push(
        cx,
        DomainEvent::ObjectUpserted(Object {
            id: stale_oid.clone(),
            name: Some("stale.ogg".to_owned()),
            size: Some(real_len),
            direction: Direction::Inbound,
            transfer: TransferState::Complete,
            saved_to: None,
            preview: None,
            mime: Some("audio/ogg".to_owned()),
            local_path: Some(real_ogg.display().to_string()),
            playable: true,
            safe_open: true,
        }),
    );
    let playing_snap = cx
        .update(|cx| playback_entity(cx).update(cx, |p, _| p.bubble_state(&stale_mid, &stale_oid)));
    assert!(playing_snap.playing && !playing_snap.awaiting_download);

    // --- Path 2: Waiting (offline) -> PullObject accepted, offline failure stops spinner & shows offline notice ---
    click_in(cx, handle, "moment-m-vn-wait", "voice-note-play");
    assert_eq!(
        last_body(cx, &shell, methods::OBJECT_PULL)["object_id"],
        "o-vn-wait",
        "Waiting object with no local file MUST dispatch PullObject"
    );
    push(
        cx,
        DomainEvent::ObjectUpserted(Object {
            id: ObjectId::new("o-vn-wait"),
            name: Some("wait.ogg".to_owned()),
            size: Some(real_len),
            direction: Direction::Inbound,
            transfer: TransferState::Failed { reason: "networking_pending".to_owned() },
            saved_to: None,
            preview: None,
            mime: Some("audio/ogg".to_owned()),
            local_path: None,
            playable: false,
            safe_open: false,
        }),
    );
    in_window(cx, handle, |window, cx| {
        window.refresh();
        window.render_frame(cx);
    });
    let wait_snap = cx.update(|cx| {
        playback_entity(cx).update(cx, |p, _| {
            p.bubble_state(&MomentId::new("m-vn-wait"), &ObjectId::new("o-vn-wait"))
        })
    });
    assert!(!wait_snap.awaiting_download);
    assert_eq!(wait_snap.failure, Some(VoicePlayFailure::TransferFailed));
    assert_eq!(
        label_in(cx, "moment-m-vn-wait", "voice-note-error").as_deref(),
        Some(tr("moment.voice_note.offline_uncached").as_ref()),
        "offline refusal must render localized offline notice rather than generic failure"
    );

    // --- Path 3: PullObject refused by policy -> IntentRoot feeds refusal back immediately ---
    click_in(cx, handle, "moment-m-vn-refused", "voice-note-play");
    in_window(cx, handle, |window, cx| {
        window.refresh();
        window.render_frame(cx);
    });
    let refused_snap = cx.update(|cx| {
        playback_entity(cx).update(cx, |p, _| {
            p.bubble_state(&MomentId::new("m-vn-refused"), &ObjectId::new("o-vn-refused"))
        })
    });
    assert!(
        !refused_snap.awaiting_download,
        "refused PullObject MUST clear pending immediately (never spin forever)"
    );
    assert_eq!(refused_snap.failure, Some(VoicePlayFailure::TransferFailed));
    assert_eq!(
        label_in(cx, "moment-m-vn-refused", "voice-note-error").as_deref(),
        Some(tr("moment.voice_note.decode_failed").as_ref()),
        "refused PullObject must surface visible play failure copy"
    );

    // --- Path 4: Failed { reason: "" } empty reason -> RetryTransfer accepted, immediate failure (no 500ms timer!) ---
    assert_eq!(
        label_in(cx, "moment-m-vn-empty-fail", "voice-note-error").as_deref(),
        Some(tr("moment.voice_note.decode_failed").as_ref()),
        "TransferState::Failed with empty reason must never render silently"
    );
    click_in(cx, handle, "moment-m-vn-empty-fail", "voice-note-play");
    assert_eq!(
        last_body(cx, &shell, methods::OBJECT_RETRY)["object_id"],
        "o-vn-empty-fail",
        "clicking Play on Failed voice note MUST dispatch RetryTransfer"
    );
    // An unrelated store change right after RetryTransfer must NOT abort the pending retry!
    push(cx, make_unrelated_object("o-unrelated-2"));
    let retry_mid = MomentId::new("m-vn-empty-fail");
    let retry_oid = ObjectId::new("o-vn-empty-fail");
    let retry_pending = cx
        .update(|cx| playback_entity(cx).update(cx, |p, _| p.bubble_state(&retry_mid, &retry_oid)));
    assert!(
        retry_pending.awaiting_download,
        "unrelated store update must not drop Submitted RetryTransfer (event-driven, zero 500ms timer)"
    );
    // As soon as the object itself updates to Failed { reason: "" } (0ms elapsed!), pending clears and failure surfaces!
    push(
        cx,
        DomainEvent::ObjectUpserted(Object {
            id: retry_oid.clone(),
            name: Some("empty-fail.ogg".to_owned()),
            size: Some(real_len),
            direction: Direction::Inbound,
            transfer: TransferState::Failed { reason: String::new() },
            saved_to: None,
            preview: None,
            mime: Some("audio/ogg".to_owned()),
            local_path: None,
            playable: false,
            safe_open: false,
        }),
    );
    in_window(cx, handle, |window, cx| {
        window.refresh();
        window.render_frame(cx);
    });
    let empty_fail_snap = cx
        .update(|cx| playback_entity(cx).update(cx, |p, _| p.bubble_state(&retry_mid, &retry_oid)));
    assert!(
        !empty_fail_snap.awaiting_download,
        "object-specific Failed update MUST clear pending immediately with zero 500ms delay"
    );
    assert_eq!(empty_fail_snap.failure, Some(VoicePlayFailure::TransferFailed));
    assert_eq!(
        label_in(cx, "moment-m-vn-empty-fail", "voice-note-error").as_deref(),
        Some(tr("moment.voice_note.decode_failed").as_ref()),
        "Failed with empty reason must display visible fallback failure text"
    );

    let _ = std::fs::remove_dir_all(&scratch);
}
