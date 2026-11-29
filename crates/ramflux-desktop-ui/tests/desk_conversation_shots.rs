// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! Source-backed conversation references through the production root.
//!
//! `RAMFLUX_SHOTS_SET=media` captures the media transfer states instead (see
//! `media` below).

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
