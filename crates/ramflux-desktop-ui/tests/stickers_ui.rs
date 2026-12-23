// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! GPUI integration tests for the composer Expression Popover (Stickers + Emoji)
//! and chromeless transparent sticker rendering (`STICKER-MEDIA-SPEC-01`).

mod common;

use common::*;
use gpui_kit::TestAppContext;
use ramflux_desktop_core::{
    ContextId, Direction, DomainEvent, Lifecycle, MediaFacts, MediaState, MediaView,
    MessagePayload, Moment, MomentId, MomentKind, Object, ObjectId, ParticipantId, Receipt,
    Thumbnail, Timestamp, TransferState, methods,
};
use ramflux_desktop_ui::stickers::{STICKER_THUMB_HEIGHT, STICKER_THUMB_WIDTH, StickerCatalog};

#[gpui_kit::test]
fn composer_expression_popover_toggles_inserts_emoji_and_sends_sticker_immediately(
    cx: &mut TestAppContext,
) {
    let (handle, shell) = open(cx, "s02_daily");
    advance(cx, 3_000);

    // Popover starts closed; clicking the composer Smile trigger opens it.
    assert!(!exists(cx, handle, "composer-expression-panel"));
    click(cx, handle, "composer-expression");
    assert!(exists(cx, handle, "composer-expression-panel"), "popover opens on click");
    assert!(exists(cx, handle, "expression-sticker-grid"), "Stickers tab active by default");
    assert!(exists(cx, handle, "expression-sticker-fluent3d-rofl"), "Fluent 3D stickers shown");

    // Pressing Escape dismisses the open popover.
    in_window(cx, handle, |window, cx| gpui_kit::test::TestWindowExt::press(window, "escape", cx));
    assert!(!exists(cx, handle, "composer-expression-panel"), "Escape closes the popover");

    // Typing into composer-input while popover is open also dismisses it via click-outside.
    click(cx, handle, "composer-expression");
    assert!(exists(cx, handle, "composer-expression-panel"));
    type_into(cx, handle, "composer-input", "Hi ");
    assert!(!exists(cx, handle, "composer-expression-panel"), "click outside closes popover");

    // Reopen popover, switch to Emoji tab, and click an emoji -> inserts into composer Textarea.
    click(cx, handle, "composer-expression");
    click(cx, handle, "expression-tab-emoji");
    assert!(exists(cx, handle, "expression-emoji-grid"), "Emoji tab shown");
    click(cx, handle, "expression-emoji-0");
    let draft = cx.read(|cx| {
        shell.read(cx).workspace().read(cx).composer().read(cx).input().read(cx).value().to_string()
    });
    assert_eq!(draft, "Hi \u{1F600}", "clicked emoji inserted at cursor");

    // Switch back to Stickers tab, switch pack to Blobs, click a sticker -> sends immediately
    // without touching the attachment staging bar, closes popover, and records in Recents.
    click(cx, handle, "expression-tab-stickers");
    click(cx, handle, "expression-pack-blobs");
    assert!(exists(cx, handle, "expression-sticker-blobs-happy"));
    click(cx, handle, "expression-sticker-blobs-happy");

    assert!(!exists(cx, handle, "composer-expression-panel"), "popover closes after sticker send");
    assert!(!exists(cx, handle, "composer-attachment"), "sticker bypasses attachment staging bar");

    let body = last_body(cx, &shell, methods::ATTACH_OBJECT);
    assert_eq!(body["context_id"], "c-team");
    assert_eq!(body["sticker"]["file_name"], "rf-sticker-blobs-happy.webp");
    assert_eq!(body["sticker"]["width"], 256);
    assert_eq!(body["sticker"]["height"], 256);
    assert_eq!(body["sticker"]["thumb_width"], STICKER_THUMB_WIDTH);
    assert_eq!(body["sticker"]["thumb_height"], STICKER_THUMB_HEIGHT);
    assert!(body["sticker"]["payload_base64"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(body["sticker"]["thumb_base64"].as_str().is_some_and(|s| !s.is_empty()));

    // Reopening the popover now exposes the Recents pack pill.
    click(cx, handle, "composer-expression");
    assert!(exists(cx, handle, "expression-pack-recents"), "Recents tab appears once used");
}

#[gpui_kit::test]
fn sticker_message_renders_chromeless_without_file_row_and_spoofed_falls_back(
    cx: &mut TestAppContext,
) {
    let (handle, shell) = open(cx, "s02_daily");
    advance(cx, 3_000);

    let sample = StickerCatalog::bundled().sticker("fluent3d", "rofl").expect("bundled rofl");
    let store = store_handle(cx, &shell);

    cx.update(|cx| {
        store.update(cx, |h, _| {
            let mock = h.mock_mut().expect("mock source");
            // 1. Valid sticker message (empty text, 1 valid WebP sticker with inline thumbnail).
            let valid_obj = ObjectId::new("m-sticker-valid#0");
            mock.inject(
                0,
                DomainEvent::ObjectUpserted(Object {
                    id: valid_obj.clone(),
                    name: Some(sample.wire_file_name()),
                    size: Some(sample.bytes().len() as u64),
                    direction: Direction::Outbound,
                    transfer: TransferState::Complete,
                    saved_to: None,
                    preview: None,
                    mime: Some("image/webp".to_owned()),
                    local_path: None,
                    playable: false,
                    safe_open: false,
                }),
            );
            mock.inject(
                0,
                DomainEvent::MomentAdded(Box::new(Moment {
                    id: MomentId::new("m-sticker-valid"),
                    context_id: ContextId::new("c-team"),
                    origin: ParticipantId::new("p-me"),
                    at: Timestamp(9_000_000),
                    lifecycle: Lifecycle::Done,
                    order: None,
                    journal: None,
                    kind: MomentKind::Message(MessagePayload {
                        text: String::new(),
                        receipt: Receipt::Sent,
                        media: vec![MediaView {
                            object_id: valid_obj,
                            name: sample.wire_file_name(),
                            mime: "image/webp".to_owned(),
                            size: sample.bytes().len() as u64,
                            state: MediaState::Available,
                            thumbnail: Some(Thumbnail {
                                width: STICKER_THUMB_WIDTH,
                                height: STICKER_THUMB_HEIGHT,
                                bytes: sample.thumb_bytes().to_vec(),
                            }),
                            facts: MediaFacts {
                                width: Some(256),
                                height: Some(256),
                                duration_ms: None,
                                animated: Some(false),
                            },
                        }],
                        ..MessagePayload::default()
                    }),
                })),
            );

            // 2. Spoofed sticker message (non-empty caption text -> must NOT render as chromeless sticker).
            let spoof_obj = ObjectId::new("m-sticker-spoof#0");
            mock.inject(
                0,
                DomainEvent::ObjectUpserted(Object {
                    id: spoof_obj.clone(),
                    name: Some(sample.wire_file_name()),
                    size: Some(sample.bytes().len() as u64),
                    direction: Direction::Outbound,
                    transfer: TransferState::Complete,
                    saved_to: None,
                    preview: None,
                    mime: Some("image/webp".to_owned()),
                    local_path: None,
                    playable: false,
                    safe_open: false,
                }),
            );
            mock.inject(
                0,
                DomainEvent::MomentAdded(Box::new(Moment {
                    id: MomentId::new("m-sticker-spoof"),
                    context_id: ContextId::new("c-team"),
                    origin: ParticipantId::new("p-me"),
                    at: Timestamp(9_000_100),
                    lifecycle: Lifecycle::Done,
                    order: None,
                    journal: None,
                    kind: MomentKind::Message(MessagePayload {
                        text: "Not a pure sticker".to_owned(),
                        receipt: Receipt::Sent,
                        media: vec![MediaView {
                            object_id: spoof_obj,
                            name: sample.wire_file_name(),
                            mime: "image/webp".to_owned(),
                            size: sample.bytes().len() as u64,
                            state: MediaState::Available,
                            thumbnail: Some(Thumbnail {
                                width: STICKER_THUMB_WIDTH,
                                height: STICKER_THUMB_HEIGHT,
                                bytes: sample.thumb_bytes().to_vec(),
                            }),
                            facts: MediaFacts {
                                width: Some(256),
                                height: Some(256),
                                duration_ms: None,
                                animated: Some(false),
                            },
                        }],
                        ..MessagePayload::default()
                    }),
                })),
            );
        });
    });
    advance(cx, 100);

    // Valid sticker renders chromeless (`message-sticker`) and hides `message-media-0` / file row.
    assert!(
        exists_in(cx, handle, "moment-m-sticker-valid", "message-sticker"),
        "valid sticker renders in chromeless sticker mode"
    );
    assert!(
        !exists_in(cx, handle, "moment-m-sticker-valid", "message-media-0"),
        "valid sticker hides standard media file row"
    );

    // Spoofed sticker (with caption text) falls back to standard media attachment rendering.
    assert!(
        !exists_in(cx, handle, "moment-m-sticker-spoof", "message-sticker"),
        "text+sticker must not render in chromeless sticker mode"
    );
    assert!(
        exists_in(cx, handle, "moment-m-sticker-spoof", "message-media-0"),
        "text+sticker falls back to standard media row"
    );
}
