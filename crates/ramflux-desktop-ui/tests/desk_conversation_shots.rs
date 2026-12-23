// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Source-backed conversation references through the production root.
//!
//! `RAMFLUX_SHOTS_SET=media` captures the media transfer states instead (see
//! `media` below); `RAMFLUX_SHOTS_SET=media-clean` captures the cleaning
//! notices, refusals with their measured contrast, the video before and
//! after download, and the starred states in right-to-left (see `clean`);
//! `RAMFLUX_SHOTS_SET=media-elsewhere` captures the notice shown when the
//! account's media is open in another window (see `elsewhere`).

#[path = "support/desk_conversation.rs"]
mod source_facts;

use gpui_kit::HeadlessAppContext;
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Bounds, Point, WindowBounds, WindowOptions, px, size};
use ramflux_desktop_ui::{AppAssets, Shell};
use std::{error::Error, path::PathBuf, sync::Arc};

fn main() -> Result<(), Box<dyn Error>> {
    let Some(out) = std::env::var_os("RAMFLUX_SHOTS_DIR").map(PathBuf::from) else {
        println!("desk conversation shots: skipped; set RAMFLUX_SHOTS_DIR to the output directory");
        return Ok(());
    };
    std::fs::create_dir_all(&out)?;
    if std::env::var("RAMFLUX_SHOTS_SET").as_deref() == Ok("media") {
        return media::run(&out);
    }
    if std::env::var("RAMFLUX_SHOTS_SET").as_deref() == Ok("media-clean") {
        return clean::run(&out);
    }
    if std::env::var("RAMFLUX_SHOTS_SET").as_deref() == Ok("media-elsewhere") {
        return elsewhere::run(&out);
    }
    for width in [640., 800., 1024., 1440.] {
        for (label, mode) in [("light", ThemeMode::Light), ("dark", ThemeMode::Dark)] {
            let mut cx = HeadlessAppContext::with_platform(
                gpui_kit::platform::current_platform(true).text_system(),
                Arc::new(AppAssets),
                gpui_kit::platform::current_headless_renderer,
            );
            cx.update(|cx| {
                gpui_kit::init(cx);
                ramflux_desktop_ui::init(cx);
                Theme::change(mode, None, cx);
                ramflux_desktop_ui::i18n::select_locale("en", cx);
            });
            let (handle, shell) = cx
                .update(|cx| {
                    gpui_kit::open_window(
                        WindowOptions {
                            window_bounds: Some(WindowBounds::Windowed(Bounds {
                                origin: Point::default(),
                                size: size(px(width), px(860.)),
                            })),
                            focus: false,
                            show: false,
                            ..Default::default()
                        },
                        cx,
                        |window, cx| {
                            cx.new(|cx| Shell::with_scenario("s02_daily", false, window, cx))
                        },
                    )
                })
                .map_err(|e| e.to_string())?;
            let store = cx.update(|cx| shell.read(cx).store().clone());
            cx.update(|cx| {
                store.update(cx, |store, cx| {
                    store.load_scenario(&source_facts::scenario(), cx);
                    store.advance(1_000, cx);
                })
            });
            cx.run_until_parked();
            let workspace = cx.update(|cx| shell.read(cx).workspace().clone());
            cx.update_window(handle, |_, window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.select_context(
                        Some(ramflux_desktop_core::ContextId::new("c-lena")),
                        window,
                        cx,
                    )
                });
                let field = workspace.read(cx).conversation().clone();
                field.update(cx, |field, cx| {
                    field.focus_moment(&ramflux_desktop_core::MomentId::new("x-05"), cx)
                });
            })
            .map_err(|e| e.to_string())?;
            cx.run_until_parked();
            cx.update_window(handle, |_, window, cx| window.render_frame(cx))
                .map_err(|e| e.to_string())?;
            let screenshot = cx.capture_screenshot(handle).map_err(|e| e.to_string())?;
            let path = out.join(format!("desk-conversation-{width}-{label}.png"));
            screenshot.save(&path)?;
            println!("wrote {}", path.display());
        }
    }
    Ok(())
}

/// The media transfer states (media M2): one message per state in a
/// conversation, each focused and captured in en and zh-CN, light and
/// dark. Run with `RAMFLUX_SHOTS_SET=media`.
mod media {
    use std::error::Error;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use gpui_kit::HeadlessAppContext;
    use gpui_kit::component::{Theme, ThemeMode};
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, Bounds, Point, WindowBounds, WindowOptions, px, size};
    use ramflux_desktop_core::{
        ContextId, Direction, DomainEvent, Fraction, Lifecycle, MediaFacts, MediaState, MediaView,
        MessagePayload, Moment, MomentId, MomentKind, Object, ObjectId, ParticipantId, Receipt,
        Thumbnail, Timestamp, TransferState,
    };
    use ramflux_desktop_test::{Scenario, load_fixture};
    use ramflux_desktop_ui::{AppAssets, Shell};

    const CONTEXT: &str = "c-lena";

    /// A colourful picture, as PNG bytes.
    fn picture(width: u32, height: u32, hue: u8) -> Vec<u8> {
        let image = image::RgbImage::from_fn(width, height, |x, y| {
            let fx = u8::try_from(x * 255 / width.max(1)).unwrap_or(255);
            let fy = u8::try_from(y * 255 / height.max(1)).unwrap_or(255);
            image::Rgb([hue.wrapping_add(fx / 2), fy, 255 - fx / 2])
        });
        let mut bytes = Vec::new();
        image
            .write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Jpeg)
            .expect("test: encode");
        bytes
    }

    fn thumb(width: u32, height: u32, hue: u8) -> Thumbnail {
        Thumbnail { width, height, bytes: picture(width, height, hue) }
    }

    struct Item {
        name: &'static str,
        mime: &'static str,
        size: u64,
        transfer: TransferState,
        direction: Direction,
        facts: MediaFacts,
        thumbnail: Option<Thumbnail>,
        local: Option<PathBuf>,
    }

    fn image_item(n: u8, transfer: TransferState, direction: Direction) -> Item {
        Item {
            name: "IMG_20261129_181530.jpg",
            mime: "image/jpeg",
            size: 2_400_000,
            transfer,
            direction,
            facts: MediaFacts { width: Some(2_560), height: Some(1_920), ..MediaFacts::default() },
            thumbnail: Some(thumb(320, 240, n.wrapping_mul(37))),
            local: None,
        }
    }

    fn video_item(transfer: TransferState, direction: Direction) -> Item {
        Item {
            name: "harbour.mp4",
            mime: "video/mp4",
            size: 126_000_000,
            transfer,
            direction,
            facts: MediaFacts {
                width: Some(1_280),
                height: Some(720),
                duration_ms: Some(94_000),
                animated: None,
            },
            thumbnail: None,
            local: None,
        }
    }

    fn file_item(transfer: TransferState, direction: Direction) -> Item {
        Item {
            name: "survey-raw-data.zip",
            mime: "application/zip",
            size: 125_829_120,
            transfer,
            direction,
            facts: MediaFacts::default(),
            thumbnail: None,
            local: None,
        }
    }

    fn failed(reason: &str) -> TransferState {
        TransferState::Failed { reason: reason.to_owned() }
    }

    fn share(points: u16) -> Fraction {
        Fraction::from_basis_points(points)
    }

    /// The states, in order: (shot name, sender, items, caption).
    fn states(files: &Path) -> Vec<(&'static str, &'static str, Vec<Item>, &'static str)> {
        use Direction::{Inbound, Outbound};
        let downloaded = files.join("downloaded.mp4");
        std::fs::write(&downloaded, b"video").expect("test: file");
        let gif = files.join("wave.gif");
        std::fs::write(&gif, picture(240, 180, 200)).expect("test: file");
        let album = |count: u8, transfer: TransferState, direction| {
            (0..count).map(|n| image_item(n, transfer.clone(), direction)).collect::<Vec<_>>()
        };
        let sixty = TransferState::Transferring { transferred: share(6_000).of_bytes(2_400_000) };
        vec![
            ("album_2", "p-lena", album(2, TransferState::Queued, Inbound), "Two from the hike"),
            ("album_3", "p-me", album(3, TransferState::Complete, Outbound), ""),
            ("album_4", "p-lena", album(4, TransferState::Queued, Inbound), ""),
            ("album_7", "p-me", album(7, sixty.clone(), Outbound), "Seven, still sending"),
            (
                "s1_preparing",
                "p-me",
                vec![file_item(TransferState::Preparing { fraction: share(3_500) }, Outbound)],
                "",
            ),
            (
                "s2_sending_60",
                "p-me",
                vec![file_item(
                    TransferState::Transferring { transferred: share(6_000).of_bytes(125_829_120) },
                    Outbound,
                )],
                "",
            ),
            (
                "s3_paused",
                "p-me",
                vec![file_item(TransferState::Paused { fraction: share(6_000) }, Outbound)],
                "",
            ),
            (
                "s5_peer_upgrade",
                "p-me",
                vec![file_item(
                    failed("backend.media.peer_upgrade_named {\"name\":\"Lena\"}"),
                    Outbound,
                )],
                "",
            ),
            (
                "s5_recipient_limit",
                "p-me",
                vec![file_item(
                    failed("backend.media.recipient_limit {\"max_devices\":\"64\"}"),
                    Outbound,
                )],
                "",
            ),
            (
                "s5_manifest_too_large",
                "p-me",
                vec![file_item(failed("backend.media.manifest_too_large"), Outbound)],
                "",
            ),
            (
                "s5_quota_exceeded",
                "p-me",
                vec![file_item(failed("backend.media.quota"), Outbound)],
                "",
            ),
            ("d1_not_downloaded", "p-lena", vec![video_item(TransferState::Queued, Inbound)], ""),
            (
                "d3_downloading_40",
                "p-lena",
                vec![video_item(
                    TransferState::Transferring { transferred: share(4_000).of_bytes(126_000_000) },
                    Inbound,
                )],
                "",
            ),
            // A download waiting for its turn (three run at once).
            ("d2_waiting", "p-lena", vec![file_item(TransferState::Waiting, Inbound)], ""),
            (
                "d5_paused",
                "p-lena",
                vec![video_item(TransferState::Paused { fraction: share(4_000) }, Inbound)],
                "",
            ),
            (
                "d7_failed",
                "p-lena",
                vec![file_item(failed("backend.media.download_failed"), Inbound)],
                "",
            ),
            ("d8_expired", "p-lena", vec![file_item(TransferState::Expired, Inbound)], ""),
            ("d9_removed", "p-lena", vec![file_item(TransferState::Removed, Inbound)], ""),
            (
                "d10_not_on_device",
                "p-lena",
                vec![file_item(TransferState::NotOnThisDevice, Inbound)],
                "",
            ),
            (
                "video_ready",
                "p-lena",
                vec![Item {
                    local: Some(downloaded),
                    ..video_item(TransferState::Complete, Inbound)
                }],
                "The harbour at dusk",
            ),
            (
                "animated_gif",
                "p-lena",
                vec![Item {
                    name: "wave.gif",
                    mime: "image/gif",
                    size: 820_000,
                    facts: MediaFacts {
                        width: Some(240),
                        height: Some(180),
                        duration_ms: None,
                        animated: Some(true),
                    },
                    thumbnail: Some(thumb(240, 180, 200)),
                    local: Some(gif),
                    ..image_item(0, TransferState::Complete, Inbound)
                }],
                "",
            ),
            // Delete for everyone of an unfinished send: at work, undecided,
            // and refused with the id known.
            ("o3_deleting", "p-me", vec![file_item(TransferState::Deleting, Outbound)], ""),
            (
                "o4_undecided",
                "p-me",
                vec![file_item(TransferState::NotDeleted { undecided: true }, Outbound)],
                "",
            ),
            (
                "o5_not_deleted",
                "p-me",
                vec![file_item(TransferState::NotDeleted { undecided: false }, Outbound)],
                "",
            ),
            ("o6_stopped", "p-me", vec![file_item(TransferState::SendStopped, Outbound)], ""),
        ]
    }

    fn scenario(files: &Path) -> (Scenario, Vec<&'static str>) {
        let mut scenario = load_fixture("s02_daily").expect("test: source scenario");
        scenario.timeline.retain(|(_, event)| {
            !matches!(event, DomainEvent::MomentAdded(m) if m.context_id == ContextId::new(CONTEXT))
        });
        let mut names = Vec::new();
        for (n, (name, origin, items, caption)) in states(files).into_iter().enumerate() {
            let at = 400 + u64::try_from(n).unwrap_or(0) * 10;
            let message = format!("media-{name}");
            // The receipt an own message has in that state.
            let receipt = match items.first().map(|item| &item.transfer) {
                Some(TransferState::Failed { .. }) => Receipt::Failed { retryable: false },
                Some(transfer)
                    if transfer.is_under_way()
                        || matches!(
                            transfer,
                            TransferState::Deleting
                                | TransferState::NotDeleted { .. }
                                | TransferState::SendStopped
                        ) =>
                {
                    Receipt::Sending
                }
                _ => Receipt::Delivered,
            };
            let mut media = Vec::new();
            for (index, item) in items.into_iter().enumerate() {
                let id = ObjectId::new(format!("{message}#{index}"));
                scenario.timeline.push((
                    at,
                    DomainEvent::ObjectUpserted(Object {
                        id: id.clone(),
                        name: Some(item.name.to_owned()),
                        size: Some(item.size),
                        direction: item.direction,
                        transfer: item.transfer,
                        saved_to: None,
                        preview: None,
                        mime: Some(item.mime.to_owned()),
                        playable: item.direction == Direction::Inbound
                            && item.mime.starts_with("video/")
                            && item.local.is_some(),
                        safe_open: false,
                        local_path: item.local.map(|p| p.display().to_string()),
                    }),
                ));
                media.push(MediaView {
                    object_id: id,
                    name: item.name.to_owned(),
                    mime: item.mime.to_owned(),
                    size: item.size,
                    state: MediaState::Available,
                    thumbnail: item.thumbnail,
                    facts: item.facts,
                });
            }
            scenario.timeline.push((
                at + 1,
                DomainEvent::MomentAdded(Box::new(Moment {
                    id: MomentId::new(&message),
                    context_id: ContextId::new(CONTEXT),
                    origin: ParticipantId::new(origin),
                    at: Timestamp(0),
                    order: None,
                    journal: None,
                    lifecycle: Lifecycle::Done,
                    kind: MomentKind::Message(MessagePayload {
                        text: caption.into(),
                        receipt: if origin == "p-me" { receipt } else { Receipt::default() },
                        media,
                        ..Default::default()
                    }),
                })),
            ));
            names.push(name);
        }
        scenario.timeline.sort_by_key(|(at, _)| *at);
        (scenario, names)
    }

    pub fn run(out: &Path) -> Result<(), Box<dyn Error>> {
        let files = std::env::temp_dir().join(format!("rf-media-shots-{}", std::process::id()));
        std::fs::create_dir_all(&files)?;
        for locale in ["en", "zh-CN"] {
            for (label, mode) in [("light", ThemeMode::Light), ("dark", ThemeMode::Dark)] {
                let (scenario, names) = scenario(&files);
                let mut cx = HeadlessAppContext::with_platform(
                    gpui_kit::platform::current_platform(true).text_system(),
                    Arc::new(AppAssets),
                    gpui_kit::platform::current_headless_renderer,
                );
                cx.update(|cx| {
                    gpui_kit::init(cx);
                    ramflux_desktop_ui::init(cx);
                    Theme::change(mode, None, cx);
                    ramflux_desktop_ui::i18n::select_locale(locale, cx);
                });
                let (handle, shell) = cx
                    .update(|cx| {
                        gpui_kit::open_window(
                            WindowOptions {
                                window_bounds: Some(WindowBounds::Windowed(Bounds {
                                    origin: Point::default(),
                                    size: size(px(1024.), px(860.)),
                                })),
                                focus: false,
                                show: false,
                                ..Default::default()
                            },
                            cx,
                            |window, cx| {
                                cx.new(|cx| Shell::with_scenario("s02_daily", false, window, cx))
                            },
                        )
                    })
                    .map_err(|e| e.to_string())?;
                let store = cx.update(|cx| shell.read(cx).store().clone());
                cx.update(|cx| {
                    store.update(cx, |store, cx| {
                        store.load_scenario(&scenario, cx);
                        store.advance(1_000, cx);
                    })
                });
                cx.run_until_parked();
                let workspace = cx.update(|cx| shell.read(cx).workspace().clone());
                cx.update_window(handle, |_, window, cx| {
                    workspace.update(cx, |workspace, cx| {
                        workspace.select_context(Some(ContextId::new(CONTEXT)), window, cx)
                    });
                })
                .map_err(|e| e.to_string())?;
                cx.run_until_parked();
                let capture = |cx: &mut HeadlessAppContext,
                               name: &str|
                 -> Result<(), Box<dyn Error>> {
                    cx.run_until_parked();
                    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
                        .map_err(|e| e.to_string())?;
                    let screenshot = cx.capture_screenshot(handle).map_err(|e| e.to_string())?;
                    let path = out.join(format!("media-{name}-{locale}-{label}.png"));
                    screenshot.save(&path)?;
                    println!("wrote {}", path.display());
                    Ok(())
                };
                for name in &names {
                    let moment = MomentId::new(format!("media-{name}"));
                    cx.update_window(handle, |_, _, cx| {
                        let field = workspace.read(cx).conversation().clone();
                        field.update(cx, |field, cx| field.focus_moment(&moment, cx));
                    })
                    .map_err(|e| e.to_string())?;
                    capture(&mut cx, name)?;
                }
                // "Open in the system player?" on the downloaded video.
                cx.update_window(handle, |_, window, cx| {
                    let field = workspace.read(cx).conversation().clone();
                    field.update(cx, |field, cx| {
                        field.focus_moment(&MomentId::new("media-video_ready"), cx)
                    });
                    window.render_frame(cx);
                    window.click("message-media-open-0", cx);
                })
                .map_err(|e| e.to_string())?;
                capture(&mut cx, "open_confirm")?;
                // "Delete for everyone?" on a send that is uploading, the
                // focus on "Keep sending".
                cx.update_window(handle, |_, window, cx| {
                    window.press("escape", cx);
                    let field = workspace.read(cx).conversation().clone();
                    field.update(cx, |field, cx| {
                        field.focus_moment(&MomentId::new("media-s2_sending_60"), cx)
                    });
                    window.render_frame(cx);
                    window.within("moment-media-s2_sending_60").click("message-media-cancel-0", cx);
                })
                .map_err(|e| e.to_string())?;
                capture(&mut cx, "cancel_send_confirm")?;
                // "Remove from this device?" on the undecided row.
                cx.update_window(handle, |_, window, cx| {
                    window.press("escape", cx);
                    let field = workspace.read(cx).conversation().clone();
                    field.update(cx, |field, cx| {
                        field.focus_moment(&MomentId::new("media-o4_undecided"), cx)
                    });
                    window.render_frame(cx);
                    window.within("moment-media-o4_undecided").click("message-media-remove-0", cx);
                })
                .map_err(|e| e.to_string())?;
                capture(&mut cx, "remove_local_confirm")?;
                // The album send preview: five pictures staged in the composer.
                let paths: Vec<String> = (0..5_u8)
                    .map(|n| {
                        let path = files.join(format!("pick-{n}.jpg"));
                        std::fs::write(&path, picture(400, 300, n.wrapping_mul(50)))
                            .expect("test: file");
                        path.display().to_string()
                    })
                    .collect();
                cx.update_window(handle, |_, window, cx| {
                    window.press("escape", cx);
                    let composer = workspace.read(cx).composer().clone();
                    composer.update(cx, |c, cx| c.attach_chosen_all(&paths, window, cx));
                })
                .map_err(|e| e.to_string())?;
                capture(&mut cx, "album_send_preview")?;
            }
        }
        let _ = std::fs::remove_dir_all(&files);
        Ok(())
    }
}

/// The cleaning notices and the visual fixes of the media round: the album
/// send preview with an item that cannot be cleaned (a picture over its cap,
/// a WebM video), an animated picture over 15 MB, and an original chosen as
/// a file; refusals on the user's own and an incoming bubble, with the
/// contrast of the reason line measured on the capture; a received video
/// before download, while downloading and downloaded (with its Open
/// confirmation); and the starred states (album send preview, an album at
/// 60 %, a paused send, a download at 40 %) in Arabic. Every capture is in
/// light and dark; en, zh-CN and ar. Run with `RAMFLUX_SHOTS_SET=media-clean`.
mod clean {
    use std::error::Error;
    use std::fmt::Write as _;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use gpui_kit::HeadlessAppContext;
    use gpui_kit::component::{Theme, ThemeMode};
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, Bounds, Point, WindowBounds, WindowOptions, px, size};
    use ramflux_desktop_core::{
        ContextId, Direction, DomainEvent, Fraction, Lifecycle, MediaFacts, MediaState, MediaView,
        MessagePayload, Moment, MomentId, MomentKind, Object, ObjectId, ParticipantId, Receipt,
        Thumbnail, Timestamp, TransferState,
    };
    use ramflux_desktop_test::{Scenario, load_fixture};
    use ramflux_desktop_ui::{AppAssets, Shell};

    const CONTEXT: &str = "c-lena";
    const WIDTH: f32 = 1024.;

    fn picture(width: u32, height: u32, hue: u8) -> Vec<u8> {
        let image = image::RgbImage::from_fn(width, height, |x, y| {
            let fx = u8::try_from(x * 255 / width.max(1)).unwrap_or(255);
            let fy = u8::try_from(y * 255 / height.max(1)).unwrap_or(255);
            image::Rgb([hue.wrapping_add(fx / 2), fy, 255 - fx / 2])
        });
        let mut bytes = Vec::new();
        image
            .write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Jpeg)
            .expect("test: encode");
        bytes
    }

    /// A two-frame GIF.
    fn animated_gif() -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
            for n in 0..2_u8 {
                let frame = image::Frame::new(image::RgbaImage::from_pixel(
                    60,
                    40,
                    image::Rgba([n * 120, 90, 160, 255]),
                ));
                encoder.encode_frame(frame).expect("test: frame");
            }
        }
        bytes
    }

    /// `head`, then zeros up to `length` bytes (a sparse file).
    fn padded(path: &Path, head: &[u8], length: u64) {
        std::fs::write(path, head).expect("test: file");
        let file = std::fs::OpenOptions::new().write(true).open(path).expect("test: open");
        file.set_len(length).expect("test: length");
    }

    struct Item {
        name: &'static str,
        mime: &'static str,
        size: u64,
        transfer: TransferState,
        direction: Direction,
        facts: MediaFacts,
        thumbnail: Option<Thumbnail>,
        local: Option<PathBuf>,
        playable: bool,
    }

    fn image_item(n: u8, transfer: TransferState, direction: Direction) -> Item {
        Item {
            name: "IMG_20261129_181530.jpg",
            mime: "image/jpeg",
            size: 2_400_000,
            transfer,
            direction,
            facts: MediaFacts { width: Some(2_560), height: Some(1_920), ..MediaFacts::default() },
            thumbnail: Some(Thumbnail {
                width: 320,
                height: 240,
                bytes: picture(320, 240, n.wrapping_mul(37)),
            }),
            local: None,
            playable: false,
        }
    }

    fn video_item(transfer: TransferState) -> Item {
        Item {
            name: "harbour.mp4",
            mime: "video/mp4",
            size: 126_000_000,
            transfer,
            direction: Direction::Inbound,
            facts: MediaFacts {
                width: Some(1_280),
                height: Some(720),
                duration_ms: Some(94_000),
                animated: None,
            },
            thumbnail: None,
            local: None,
            playable: false,
        }
    }

    fn file_item(transfer: TransferState, direction: Direction) -> Item {
        Item {
            name: "survey-raw-data.zip",
            mime: "application/zip",
            size: 125_829_120,
            transfer,
            direction,
            facts: MediaFacts::default(),
            thumbnail: None,
            local: None,
            playable: false,
        }
    }

    fn failed(reason: &str) -> TransferState {
        TransferState::Failed { reason: reason.to_owned() }
    }

    fn share(points: u16) -> Fraction {
        Fraction::from_basis_points(points)
    }

    type State = (&'static str, &'static str, Vec<Item>, &'static str);

    fn states(files: &Path) -> Vec<State> {
        use Direction::{Inbound, Outbound};
        let downloaded = files.join("downloaded");
        std::fs::write(&downloaded, b"video").expect("test: file");
        let sixty = TransferState::Transferring { transferred: share(6_000).of_bytes(2_400_000) };
        vec![
            (
                "own_refused",
                "p-me",
                vec![file_item(
                    failed("backend.media.peer_upgrade_named {\"name\":\"Lena\"}"),
                    Outbound,
                )],
                "",
            ),
            (
                "own_refused_two_lines",
                "p-me",
                vec![file_item(failed("backend.media.manifest_too_large"), Outbound)],
                "",
            ),
            (
                "own_refused_too_large",
                "p-me",
                vec![file_item(failed("backend.media.file_too_large"), Outbound)],
                "",
            ),
            (
                "incoming_refused",
                "p-lena",
                vec![file_item(failed("backend.media.download_failed"), Inbound)],
                "",
            ),
            ("video_d1", "p-lena", vec![video_item(TransferState::Queued)], ""),
            (
                "video_d3",
                "p-lena",
                vec![video_item(TransferState::Transferring {
                    transferred: share(4_000).of_bytes(126_000_000),
                })],
                "",
            ),
            (
                "video_d6",
                "p-lena",
                vec![Item {
                    local: Some(downloaded),
                    playable: true,
                    ..video_item(TransferState::Complete)
                }],
                "The harbour at dusk",
            ),
            (
                "album_7",
                "p-me",
                (0..7).map(|n| image_item(n, sixty.clone(), Outbound)).collect(),
                "Seven, still sending",
            ),
            (
                "s3_paused",
                "p-me",
                vec![file_item(TransferState::Paused { fraction: share(6_000) }, Outbound)],
                "",
            ),
        ]
    }

    fn scenario(files: &Path) -> (Scenario, Vec<&'static str>) {
        let mut scenario = load_fixture("s02_daily").expect("test: source scenario");
        scenario.timeline.retain(|(_, event)| {
            !matches!(event, DomainEvent::MomentAdded(m) if m.context_id == ContextId::new(CONTEXT))
        });
        let mut names = Vec::new();
        for (n, (name, origin, items, caption)) in states(files).into_iter().enumerate() {
            let at = 400 + u64::try_from(n).unwrap_or(0) * 10;
            let message = format!("media-{name}");
            let receipt = match items.first().map(|item| &item.transfer) {
                Some(TransferState::Failed { .. }) => Receipt::Failed { retryable: false },
                Some(transfer) if transfer.is_under_way() => Receipt::Sending,
                _ => Receipt::Delivered,
            };
            let mut media = Vec::new();
            for (index, item) in items.into_iter().enumerate() {
                let id = ObjectId::new(format!("{message}#{index}"));
                scenario.timeline.push((
                    at,
                    DomainEvent::ObjectUpserted(Object {
                        id: id.clone(),
                        name: Some(item.name.to_owned()),
                        size: Some(item.size),
                        direction: item.direction,
                        transfer: item.transfer,
                        saved_to: None,
                        preview: None,
                        mime: Some(item.mime.to_owned()),
                        local_path: item.local.map(|p| p.display().to_string()),
                        playable: item.playable,
                        safe_open: false,
                    }),
                ));
                media.push(MediaView {
                    object_id: id,
                    name: item.name.to_owned(),
                    mime: item.mime.to_owned(),
                    size: item.size,
                    state: MediaState::Available,
                    thumbnail: item.thumbnail,
                    facts: item.facts,
                });
            }
            scenario.timeline.push((
                at + 1,
                DomainEvent::MomentAdded(Box::new(Moment {
                    id: MomentId::new(&message),
                    context_id: ContextId::new(CONTEXT),
                    origin: ParticipantId::new(origin),
                    at: Timestamp(0),
                    order: None,
                    journal: None,
                    lifecycle: Lifecycle::Done,
                    kind: MomentKind::Message(MessagePayload {
                        text: caption.into(),
                        receipt: if origin == "p-me" { receipt } else { Receipt::default() },
                        media,
                        ..Default::default()
                    }),
                })),
            ));
            names.push(name);
        }
        scenario.timeline.sort_by_key(|(at, _)| *at);
        (scenario, names)
    }

    /// The pictures and videos picked for the send preview: two pictures,
    /// a picture over 50 MB, a WebM video, and an animated GIF over 15 MB.
    fn picks(files: &Path) -> Vec<String> {
        let mut paths = Vec::new();
        for n in 0..2_u8 {
            let path = files.join(format!("pick-{n}.jpg"));
            std::fs::write(&path, picture(400, 300, n.wrapping_mul(70))).expect("test: file");
            paths.push(path);
        }
        let huge = files.join("panorama.jpg");
        padded(&huge, &picture(40, 30, 10), 51 * 1024 * 1024);
        paths.push(huge);
        let webm = files.join("clip.webm");
        std::fs::write(&webm, [0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x86, 0x81, 0x01])
            .expect("test: file");
        paths.push(webm);
        let gif = files.join("party.gif");
        padded(&gif, &animated_gif(), 16 * 1024 * 1024);
        paths.push(gif);
        paths.into_iter().map(|p| p.display().to_string()).collect()
    }

    /// Whether a capture is kept: the notices, refusals and video states in
    /// en and zh-CN; the starred states and the notices in ar. (Every
    /// refusal is measured either way.)
    fn kept(name: &str, locale: &str) -> bool {
        const LTR: [&str; 8] = [
            "notice_not_cleaned",
            "notice_send_as_file",
            "own_refused",
            "incoming_refused",
            "video_d1",
            "video_d6",
            "open_confirm",
            "open_confirm_keyboard",
        ];
        const RTL: [&str; 4] = ["album_send_preview", "album_7", "video_d3", "notice_not_cleaned"];
        if locale == "ar" { RTL.contains(&name) } else { LTR.contains(&name) }
    }

    /// WCAG contrast of two sRGB colours.
    fn contrast(a: [u8; 3], b: [u8; 3]) -> f64 {
        let luminance = |c: [u8; 3]| {
            let channel = |v: u8| {
                let v = f64::from(v) / 255.0;
                if v <= 0.039_28 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * channel(c[0]) + 0.7152 * channel(c[1]) + 0.0722 * channel(c[2])
        };
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    /// The contrast of the text in `bounds` (logical pixels) of `shot`: the
    /// pixel with the highest contrast against the most frequent colour of
    /// the box (its background), as the review measured it.
    fn measure(
        shot: &image::RgbaImage,
        bounds: Bounds<gpui_kit::Pixels>,
    ) -> ([u8; 3], [u8; 3], f64) {
        let scale = f64::from(shot.width()) / f64::from(WIDTH);
        let to = |v: f32| (f64::from(v) * scale).round().max(0.0) as u32;
        let (x0, y0) = (to(bounds.origin.x.into()), to(bounds.origin.y.into()));
        let (x1, y1) = (
            to((bounds.origin.x + bounds.size.width).into()).min(shot.width()),
            to((bounds.origin.y + bounds.size.height).into()).min(shot.height()),
        );
        let mut counts = std::collections::HashMap::<[u8; 3], usize>::new();
        for y in y0..y1 {
            for x in x0..x1 {
                let p = shot.get_pixel(x, y).0;
                *counts.entry([p[0], p[1], p[2]]).or_default() += 1;
            }
        }
        let background = counts.iter().max_by_key(|(_, n)| **n).map(|(c, _)| *c).unwrap_or([0; 3]);
        let text = counts
            .keys()
            .copied()
            .max_by(|a, b| contrast(*a, background).total_cmp(&contrast(*b, background)))
            .unwrap_or(background);
        (background, text, contrast(text, background))
    }

    pub fn run(out: &Path) -> Result<(), Box<dyn Error>> {
        let files =
            std::env::temp_dir().join(format!("rf-media-clean-shots-{}", std::process::id()));
        std::fs::create_dir_all(&files)?;
        let mut report = String::new();
        for locale in ["en", "zh-CN", "ar"] {
            for (label, mode) in [("light", ThemeMode::Light), ("dark", ThemeMode::Dark)] {
                let (scenario, names) = scenario(&files);
                let mut cx = HeadlessAppContext::with_platform(
                    gpui_kit::platform::current_platform(true).text_system(),
                    Arc::new(AppAssets),
                    gpui_kit::platform::current_headless_renderer,
                );
                cx.update(|cx| {
                    gpui_kit::init(cx);
                    ramflux_desktop_ui::init(cx);
                    Theme::change(mode, None, cx);
                    ramflux_desktop_ui::i18n::select_locale(locale, cx);
                });
                let (handle, shell) = cx
                    .update(|cx| {
                        gpui_kit::open_window(
                            WindowOptions {
                                window_bounds: Some(WindowBounds::Windowed(Bounds {
                                    origin: Point::default(),
                                    size: size(px(WIDTH), px(860.)),
                                })),
                                focus: false,
                                show: false,
                                ..Default::default()
                            },
                            cx,
                            |window, cx| {
                                cx.new(|cx| Shell::with_scenario("s02_daily", false, window, cx))
                            },
                        )
                    })
                    .map_err(|e| e.to_string())?;
                let store = cx.update(|cx| shell.read(cx).store().clone());
                cx.update(|cx| {
                    store.update(cx, |store, cx| {
                        store.load_scenario(&scenario, cx);
                        store.advance(1_000, cx);
                    })
                });
                cx.run_until_parked();
                let workspace = cx.update(|cx| shell.read(cx).workspace().clone());
                cx.update_window(handle, |_, window, cx| {
                    workspace.update(cx, |workspace, cx| {
                        workspace.select_context(Some(ContextId::new(CONTEXT)), window, cx)
                    });
                })
                .map_err(|e| e.to_string())?;
                cx.run_until_parked();
                let shoot = |cx: &mut HeadlessAppContext,
                             name: &str|
                 -> Result<image::RgbaImage, Box<dyn Error>> {
                    cx.run_until_parked();
                    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
                        .map_err(|e| e.to_string())?;
                    let screenshot = cx.capture_screenshot(handle).map_err(|e| e.to_string())?;
                    if kept(name, locale) {
                        let path = out.join(format!("media-{name}-{locale}-{label}.png"));
                        screenshot.save(&path)?;
                        println!("wrote {}", path.display());
                    }
                    Ok(screenshot)
                };
                for name in &names {
                    let moment = MomentId::new(format!("media-{name}"));
                    cx.update_window(handle, |_, _, cx| {
                        let field = workspace.read(cx).conversation().clone();
                        field.update(cx, |field, cx| field.focus_moment(&moment, cx));
                    })
                    .map_err(|e| e.to_string())?;
                    let shot = shoot(&mut cx, name)?;
                    if name.contains("refused") {
                        // The reason line of this message (its row's id
                        // carries the message id).
                        let message = format!("media-{name}");
                        let found = cx
                            .update_window(handle, |_, window, _| {
                                window
                                    .find_all("message-media-failure-0")
                                    .into_iter()
                                    .filter(|e| {
                                        e.visible() && format!("{:?}", e.path()).contains(&message)
                                    })
                                    .map(|e| e.bounds())
                                    .next()
                            })
                            .map_err(|e| e.to_string())?;
                        let bounds = found.ok_or_else(|| format!("no reason line for {name}"))?;
                        let (bg, text, ratio) = measure(&shot, bounds);
                        let _ = writeln!(
                            report,
                            "{name} {locale} {label}: text {text:?} on {bg:?} = {ratio:.2}:1"
                        );
                    }
                }
                // "Open in another app?" on the downloaded video.
                cx.update_window(handle, |_, window, cx| {
                    let field = workspace.read(cx).conversation().clone();
                    field.update(cx, |field, cx| {
                        field.focus_moment(&MomentId::new("media-video_d6"), cx)
                    });
                    window.render_frame(cx);
                    window.click("message-media-open-0", cx);
                })
                .map_err(|e| e.to_string())?;
                shoot(&mut cx, "open_confirm")?;
                // The same confirmation from the keyboard: Enter on the
                // focused message with the downloaded video.
                cx.update_window(handle, |_, window, cx| {
                    window.press("escape", cx);
                    let field = workspace.read(cx).conversation().clone();
                    field.update(cx, |field, cx| {
                        field.focus_moment(&MomentId::new("media-video_d6"), cx)
                    });
                    window.render_frame(cx);
                    field.update(cx, |field, cx| field.focus_highlighted(window, cx));
                    window.render_frame(cx);
                    window.press("enter", cx);
                })
                .map_err(|e| e.to_string())?;
                let strip = cx
                    .update_window(handle, |_, window, _| {
                        window.find_all("confirm-strip").into_iter().any(|e| e.visible())
                    })
                    .map_err(|e| e.to_string())?;
                if !strip {
                    return Err("Enter on the focused video did not ask to open it".into());
                }
                shoot(&mut cx, "open_confirm_keyboard")?;
                // The send preview with its notices, then one original
                // chosen as a file.
                let paths = picks(&files);
                cx.update_window(handle, |_, window, cx| {
                    window.press("escape", cx);
                    let composer = workspace.read(cx).composer().clone();
                    composer.update(cx, |c, cx| c.attach_chosen_all(&paths, window, cx));
                })
                .map_err(|e| e.to_string())?;
                shoot(&mut cx, "notice_not_cleaned")?;
                cx.update_window(handle, |_, window, cx| {
                    window.render_frame(cx);
                    window.click("composer-album-send-as-file-2", cx);
                })
                .map_err(|e| e.to_string())?;
                shoot(&mut cx, "notice_send_as_file")?;
                // The plain album send preview (five pictures).
                let pictures: Vec<String> = (0..5_u8)
                    .map(|n| {
                        let path = files.join(format!("plain-{n}.jpg"));
                        std::fs::write(&path, picture(400, 300, n.wrapping_mul(50)))
                            .expect("test: file");
                        path.display().to_string()
                    })
                    .collect();
                cx.update_window(handle, |_, window, cx| {
                    let composer = workspace.read(cx).composer().clone();
                    composer.update(cx, |c, cx| {
                        c.remove_staged(cx);
                        c.attach_chosen_all(&pictures, window, cx);
                    });
                })
                .map_err(|e| e.to_string())?;
                shoot(&mut cx, "album_send_preview")?;
            }
        }
        std::fs::write(out.join("contrast.txt"), &report)?;
        print!("{report}");
        let _ = std::fs::remove_dir_all(&files);
        Ok(())
    }
}

/// The notice shown when the account's media is open in another window: the
/// conversation with the notice in the status strip, light, en and zh-CN.
/// Run with `RAMFLUX_SHOTS_SET=media-elsewhere`.
mod elsewhere {
    use std::error::Error;
    use std::path::Path;
    use std::sync::Arc;

    use gpui_kit::HeadlessAppContext;
    use gpui_kit::component::{Theme, ThemeMode};
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, Bounds, Point, WindowBounds, WindowOptions, px, size};
    use ramflux_desktop_core::{ContextId, DomainEvent, EffectFailure, FailureCode};
    use ramflux_desktop_test::load_fixture;
    use ramflux_desktop_ui::{AppAssets, Shell};

    pub fn run(out: &Path) -> Result<(), Box<dyn Error>> {
        for locale in ["en", "zh-CN"] {
            let mut scenario = load_fixture("s02_daily").map_err(|e| e.to_string())?;
            // As the engine reports it (`media_notice`).
            scenario.timeline.push((
                900,
                DomainEvent::EffectFailed(EffectFailure {
                    method: ramflux_desktop_core::methods::ATTACH_OBJECT.to_owned(),
                    code: FailureCode::Daemon("media_restart".to_owned()),
                    message: "backend.media.open_elsewhere".to_owned(),
                    context_id: None,
                }),
            ));
            scenario.timeline.sort_by_key(|(at, _)| *at);
            let mut cx = HeadlessAppContext::with_platform(
                gpui_kit::platform::current_platform(true).text_system(),
                Arc::new(AppAssets),
                gpui_kit::platform::current_headless_renderer,
            );
            cx.update(|cx| {
                gpui_kit::init(cx);
                ramflux_desktop_ui::init(cx);
                Theme::change(ThemeMode::Light, None, cx);
                ramflux_desktop_ui::i18n::select_locale(locale, cx);
            });
            let (handle, shell) = cx
                .update(|cx| {
                    gpui_kit::open_window(
                        WindowOptions {
                            window_bounds: Some(WindowBounds::Windowed(Bounds {
                                origin: Point::default(),
                                size: size(px(1024.), px(860.)),
                            })),
                            focus: false,
                            show: false,
                            ..Default::default()
                        },
                        cx,
                        |window, cx| {
                            cx.new(|cx| Shell::with_scenario("s02_daily", false, window, cx))
                        },
                    )
                })
                .map_err(|e| e.to_string())?;
            let store = cx.update(|cx| shell.read(cx).store().clone());
            cx.update(|cx| {
                store.update(cx, |store, cx| {
                    store.load_scenario(&scenario, cx);
                    store.advance(1_000, cx);
                })
            });
            cx.run_until_parked();
            let workspace = cx.update(|cx| shell.read(cx).workspace().clone());
            cx.update_window(handle, |_, window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.select_context(Some(ContextId::new("c-lena")), window, cx)
                });
            })
            .map_err(|e| e.to_string())?;
            cx.run_until_parked();
            cx.update_window(handle, |_, window, cx| window.render_frame(cx))
                .map_err(|e| e.to_string())?;
            let shown = cx
                .update_window(handle, |_, window, _| {
                    window.find_all("status-failure").into_iter().any(|e| e.visible())
                })
                .map_err(|e| e.to_string())?;
            if !shown {
                return Err("the notice is not shown".into());
            }
            let screenshot = cx.capture_screenshot(handle).map_err(|e| e.to_string())?;
            let path = out.join(format!("media-open_elsewhere-{locale}-light.png"));
            screenshot.save(&path)?;
            println!("wrote {}", path.display());
        }
        Ok(())
    }
}
