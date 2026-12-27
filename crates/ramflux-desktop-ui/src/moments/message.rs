// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Message moments: text, delivery receipt (outbound), tombstones and an
//! attachment row. The text comes from the store's body cache; while it is
//! not in memory a placeholder shows and the conversation asks for it.
//!
//! The attachment row shows the object's transfer state: a working
//! indicator while it moves (no percentage the source did not report), and
//! the reason when it failed.
//!
//! A file a message carries (a media row) is shown with its object when
//! the source reports one: an image as the image once its bytes are here,
//! any other file as a file row; the bytes moved while it travels; and the
//! actions its state allows (Download, Cancel, Retry, Save). A file that
//! was not sent says why; when the contact's home node is not pinned, the
//! row offers the contacts dock to exchange contact cards.

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{App, IntoElement, SharedString, Window, div};
use ramflux_desktop_core::{
    BlockId, Direction, MediaState, MediaView, MessagePayload, Object, ObjectAction, ObjectId,
    Scope, TransferState, UiEventKind,
};
use ramflux_desktop_navigation::direction::{DirectionalExt as _, h_flex};
use ramflux_desktop_navigation::scale::{
    DesignText as _, TextStyle, design_px, space, style, text_caption, text_secondary,
};

use super::{MomentRow, RowState, markdown, message_text};
use crate::bubble::EventSink;
use crate::i18n::{self, tr, tr_args};
use crate::style::DesignButton as _;

/// Renders a message body.
pub fn render(
    payload: &MessagePayload,
    row: &MomentRow,
    state: &RowState,
    sink: &EventSink,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let body = row.body.as_ref();
    let refs = &row.refs;
    let outbound = row.outbound;
    let selection = state.message_text.as_ref();
    let palette = ramflux_desktop_navigation::palette(cx);
    let foreground = if outbound { palette.outgoing_text } else { cx.theme().foreground };
    let muted = if outbound { palette.outgoing_meta } else { cx.theme().muted_foreground };
    if payload.tombstone {
        // One rule for both sides: the text says who deleted it.
        let text =
            tr(if outbound { "moment.message.deleted_own" } else { "moment.message.deleted" });
        return v_flex()
            .id("message-body")
            .text_size(text_secondary())
            .italic()
            .text_color(muted)
            .child(
                div().id("message-deleted").aria_label(text.clone()).child(text).test_support(),
            );
    }
    let attachment = payload
        .attachment
        .as_ref()
        .filter(|id| !payload.media.iter().any(|m| &m.object_id == *id))
        .map(|id| {
            let object = refs.objects.get(id);
            let name = object
                .and_then(|o| o.name.as_deref())
                .filter(|name| !name.trim().is_empty())
                // A file name never carries directional controls (a spoofed
                // extension); it is shown as it reads.
                .map_or_else(
                    || tr("moment.message.attachment"),
                    |name| crate::i18n::bidi::strip_controls(name).into_owned().into(),
                );
            let moving =
                object.is_some_and(|o| matches!(o.transfer, TransferState::Transferring { .. }));
            let failed = object.is_some_and(|o| matches!(o.transfer, TransferState::Failed { .. }));
            let detail = object.map(|o| match &o.transfer {
                TransferState::Failed { reason } => i18n::join(
                    &i18n::join(&i18n::size(o.size), &i18n::transfer(&o.transfer)),
                    &i18n::backend_text(reason),
                )
                .to_string(),
                other => i18n::join(&i18n::size(o.size), &i18n::transfer(other)).to_string(),
            });
            let label = detail
                .as_ref()
                .map_or_else(|| name.to_string(), |detail| i18n::join(&name, detail).to_string());
            div()
                .id("message-attachment")
                .aria_label(label)
                .min_w_0()
                .w_full()
                .overflow_hidden()
                // Design B24 (message attachments): a file row inside the bubble, a 40 px
                // icon tile, the name over its size and state.
                .child(file_row(
                    name,
                    detail.unwrap_or_default().into(),
                    outbound,
                    h_flex()
                        .when(moving, |row| row.child(Icon::new(IconName::LoaderCircle).xsmall()))
                        .when(failed, |row| {
                            row.child(
                                Icon::new(IconName::TriangleAlert)
                                    .xsmall()
                                    .text_color(crate::tone::text(cx.theme().danger, cx)),
                            )
                        }),
                    cx,
                ))
                .test_support()
        });
    let text = body.cloned();
    let reply = payload.reply_to.as_ref().map(|target| {
        let label = if refs.reply_deleted {
            tr("message_ui.reply_deleted")
        } else {
            refs.reply_excerpt.as_deref().map_or_else(
                || {
                    tr(if refs.reply_available {
                        "message_ui.reply_not_loaded"
                    } else {
                        "moment.message.reply_missing"
                    })
                },
                ramflux_desktop_navigation::row::list_text,
            )
        };
        // The accessible name says it is a reply, as the visual quote does.
        let spoken = if refs.reply_excerpt.is_some() && !refs.reply_deleted {
            // The isolate marks only protect the visual layout of the excerpt.
            let text = label.trim_start_matches('\u{2068}').trim_end_matches('\u{2069}');
            i18n::tr_args("moment.message.reply", &[("text", text)])
        } else {
            label.clone()
        };
        let jump = sink.clone();
        let target = target.message_id.clone();
        Button::new("message-reply")
            .ghost()
            .h_auto()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .p_0()
            .accessibility_label(spoken)
            .disabled(!refs.reply_available)
            .on_click(move |_, window, cx| {
                jump.emit(
                    UiEventKind::FocusMomentRequested { moment_id: target.clone() },
                    window,
                    cx,
                )
            })
            .child(ramflux_desktop_navigation::generated::catalog::quote_excerpt(
                refs.reply_author.clone().unwrap_or_else(|| tr("message_ui.quoted")),
                label,
                ramflux_desktop_navigation::palette(cx),
            ))
    });
    let forwarded = payload.forward.as_ref().map(|forward| {
        let label = forward.from_name.as_deref().map_or_else(
            || tr("moment.message.forwarded"),
            |name| i18n::tr_args("moment.message.forwarded_from", &[("name", name)]),
        );
        div()
            .id("message-forward")
            .aria_label(label.clone())
            .text_size(text_caption())
            .italic()
            .text_color(muted)
            .child(label)
            .test_support()
    });
    let is_agent = refs
        .people
        .get(&row.moment.origin)
        .is_some_and(|p| p.kind == ramflux_desktop_core::ParticipantKind::Agent || p.ai_flag);
    let body_size = gpui_kit::rems(ramflux_desktop_navigation::palette(cx).size_body / 15.0);
    let is_sticker = super::is_chromeless_sticker(row, payload);
    let is_mls_moment =
        row.moment.id.as_str().starts_with(ramflux_desktop_core::mls_group::CONTEXT_PREFIX);
    let mls_react_target = is_mls_moment
        .then(|| {
            if !crate::root::intent_map::mls_posted(&row.moment.id) || refs.mls_deleting {
                return None;
            }
            let group_id =
                ramflux_desktop_core::mls_group::group_of(&row.moment.context_id)?.to_owned();
            let post_id = refs.mls_post_id.clone()?;
            Some((group_id, post_id))
        })
        .flatten();
    let dm_react_enabled = !is_mls_moment
        && !payload.tombstone
        && (!outbound
            || !matches!(
                payload.receipt,
                ramflux_desktop_core::Receipt::Sending
                    | ramflux_desktop_core::Receipt::Failed { .. }
                    | ramflux_desktop_core::Receipt::WaitingForNode { .. }
                    | ramflux_desktop_core::Receipt::Queued { .. }
                    | ramflux_desktop_core::Receipt::Delayed { .. }
                    | ramflux_desktop_core::Receipt::NotSent { .. }
            ))
        && !refs.react_gated
        && ramflux_desktop_core::projection::messages::Mutation::React.check().is_ok();
    v_flex()
        .id("message-body")
        .gap(space(1.))
        // A message reads in its own direction, whatever the interface's.
        .text_start_in(super::body_direction(row))
        // Message text: 15 px on the boards' 24 px message line.
        .design_text(message_style())
        .text_color(foreground)
        .children(forwarded)
        .children(reply)
        .when_some(payload.voice_note.as_deref(), |col, vn| {
            col.child(super::voice_note::render(payload, vn, row, sink, refs.in_active_call, cx))
        })
        .when_some(text.filter(|t| !t.is_empty()), |col, text| {
            if payload.spans.is_empty() && markdown::should_render_markdown(&text, is_agent) {
                col.child(markdown::render_chat_markdown(
                    &text,
                    row.moment.id.as_str(),
                    markdown::ChatMarkdownStyle { foreground, muted, outbound },
                    window,
                    cx,
                ))
            } else if let Some(selection) = selection.filter(|_| payload.spans.is_empty()) {
                col.child(
                    // Kit insets a multi-line editor by its size's padding
                    // (4 px across, none down at the smallest size): the
                    // negative margin lines the text up with the sender.
                    div().id("message-text").test_support().min_w_0().mx(gpui_kit::px(-4.)).child(
                        gpui_kit::component::input::Textarea::new(selection)
                            .xsmall()
                            .text_size(body_size)
                            .line_height(design_px(message_style().line))
                            .w_full()
                            .readonly(true)
                            .appearance(false)
                            .bordered(false)
                            .p_0()
                            .aria_label(tr("message_ui.body"))
                            .text_color(foreground),
                    ),
                )
            } else {
                col.child(message_text::render(&text, &payload.spans, foreground, cx))
            }
        })
        .when(body.is_none(), |col| {
            col.child(
                div()
                    .id("message-not-loaded")
                    .italic()
                    .text_color(muted)
                    .child(tr("moment.message.not_loaded"))
                    .test_support(),
            )
        })
        .children(attachment)
        .when(payload.revision > 0, |col| {
            col.child(
                div()
                    .id("message-edited")
                    .aria_label(tr("moment.message.edited"))
                    .text_size(text_caption())
                    .text_color(muted)
                    .child(tr("moment.message.edited"))
                    .test_support(),
            )
        })
        .when(!payload.reactions.is_empty(), |col| {
            col.child(
                h_flex()
                    .id("message-reactions")
                    .test_support()
                    .flex_wrap()
                    .gap(space(1.))
                    .children(payload.reactions.iter().map(|chip| {
                        let count = chip.count.to_string();
                        let key = if chip.mine {
                            "moment.message.reaction_mine"
                        } else {
                            "moment.message.reaction"
                        };
                        let label =
                            i18n::tr_args(key, &[("token", &chip.token), ("count", &count)]);
                        let react_event =
                            if let Some((group_id, post_id)) = mls_react_target.clone() {
                                Some(UiEventKind::MlsMessageReactPressed {
                                    group_id,
                                    post_id,
                                    token: chip.token.clone(),
                                    remove: chip.mine,
                                })
                            } else if dm_react_enabled {
                                Some(UiEventKind::MessageReactPressed {
                                    token: chip.token.clone(),
                                    remove: chip.mine,
                                })
                            } else {
                                None
                            };
                        let sink = sink.clone();
                        div()
                            .id(SharedString::from(format!("message-reaction-{}", chip.token)))
                            .aria_label(label.clone())
                            .px(space(2.))
                            .border_1()
                            .border_color(if chip.mine {
                                cx.theme().primary
                            } else {
                                cx.theme().border
                            })
                            .bg(if chip.mine { cx.theme().muted } else { cx.theme().background })
                            .rounded(cx.theme().radius)
                            .text_size(text_caption())
                            .text_color(cx.theme().foreground)
                            .when_some(react_event, |el, kind| {
                                el.cursor_pointer().on_click(move |_, window, cx| {
                                    sink.emit(kind.clone(), window, cx);
                                })
                            })
                            .child(label)
                            .test_support()
                    })),
            )
        })
        .when(!payload.media.is_empty(), |col| {
            if is_sticker && let Some(media) = payload.media.first() {
                col.child(sticker_section(media, refs, (outbound, refs.download_pause), sink, cx))
            } else {
                col.child(media_section(payload, refs, outbound, sink, cx))
            }
        })
}

/// Block id stamped on a click-to-download video poster so the conversation
/// view knows to auto-open the video once download completes.
pub(crate) const VIDEO_OPEN_PULL_BLOCK: &str = "video-open-pull";

/// The reason keys after which a transfer cannot be tried again.
pub(super) const FINAL_REASONS: [&str; 2] = ["backend.media.expired", "backend.media.deleted"];

/// The reason key of a send the contact's missing home node refused.
const NO_HOME_REASON: &str = "backend.media.no_home";

/// The width of an inline image and of a file row, in pixels.
pub(crate) const MEDIA_WIDTH_PX: f32 = 280.0;

/// The gap between the tiles of an album, in pixels.
const ALBUM_GAP_PX: f32 = 2.0;

/// How a media row is drawn: a picture, an animated picture, a video, or a
/// file row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Visual {
    Image,
    Animated,
    Video,
    File,
}

/// What a row is, from what its sender declared, its verified object state,
/// and its media type / filename extension.
fn visual(row: &MediaView, object: Option<&Object>) -> Visual {
    let mime = row.mime.to_ascii_lowercase();
    if mime.starts_with("video/")
        || object.is_some_and(|o| o.playable)
        || ((mime.is_empty() || mime == "application/octet-stream")
            && ramflux_desktop_core::is_video_filename(&row.name))
    {
        Visual::Video
    } else if row.facts.animated == Some(true) {
        Visual::Animated
    } else if matches!(
        mime.as_str(),
        "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/bmp"
    ) {
        Visual::Image
    } else {
        Visual::File
    }
}

/// The files of a message: pictures and videos as an album grid when there
/// are two or more, a single one as its box over its file row, and other
/// files as file rows.
fn media_section(
    payload: &MessagePayload,
    refs: &super::RowRefs,
    outbound: bool,
    sink: &EventSink,
    cx: &App,
) -> impl IntoElement {
    // An album is the pictures and videos the source reports objects for
    // (a row without one keeps its plain row).
    let in_album = |row: &MediaView| {
        let obj = refs.objects.get(&row.object_id);
        obj.is_some() && visual(row, obj) != Visual::File
    };
    let visuals: Vec<(usize, &MediaView)> =
        payload.media.iter().enumerate().filter(|(_, row)| in_album(row)).collect();
    let album = visuals.len() >= 2;
    let mut col = v_flex().gap(space(1.));
    if album {
        col = col.child(album_grid(&visuals, refs, outbound, sink, cx));
    }
    for (index, media) in payload.media.iter().enumerate() {
        if album && in_album(media) {
            continue;
        }
        col = col.child(match refs.objects.get(&media.object_id) {
            Some(object) => {
                media_file(index, media, object, (outbound, refs.download_pause), sink, cx)
                    .into_any_element()
            }
            None => media_row(index, media, cx).into_any_element(),
        });
    }
    col
}

/// Chromeless transparent 160x160 sticker rendering (`STICKER-MEDIA-SPEC-01` §4.4):
/// - Transparent background (no `incoming_quote` fill, no 280 px forced width).
/// - `ObjectFit::Contain` inside 160x160 px.
/// - Immediately shows inline WebP thumbnail before full download finishes.
/// - Hides `file_row` (filename/size/Save buttons) when ready or inline-previewed.
/// - Obeys `MediaPolicy` tap-to-download for untrusted senders without thumbnails.
fn sticker_section(
    row: &MediaView,
    refs: &super::RowRefs,
    (outbound, download_pause): (bool, bool),
    sink: &EventSink,
    cx: &App,
) -> impl IntoElement {
    let palette = ramflux_desktop_navigation::palette(cx);
    let object = refs.objects.get(&row.object_id);
    let local = object
        .filter(|o| {
            matches!(o.transfer, TransferState::Complete) || o.direction == Direction::Outbound
        })
        .and_then(|o| o.local_path.clone())
        .filter(|path| !path.is_empty());
    let thumb = thumbnail_image(row);
    let has_preview = local.is_some() || thumb.is_some();
    let picture = match (local, thumb) {
        (Some(path), _) => Some(
            gpui_kit::img(std::path::PathBuf::from(path))
                .size_full()
                .object_fit(gpui_kit::ObjectFit::Contain)
                .into_any_element(),
        ),
        (None, Some((_, image))) => Some(
            gpui_kit::img(image)
                .size_full()
                .object_fit(gpui_kit::ObjectFit::Contain)
                .into_any_element(),
        ),
        (None, None) => None,
    };
    let size = gpui_kit::px(ramflux_desktop_core::STICKER_DISPLAY_PX);
    let aria = tr("moment.message.media.sticker");
    let mut visual_el = div()
        .id("message-sticker-visual")
        .test_support()
        .aria_label(aria)
        .flex_none()
        .w(size)
        .h(size)
        .flex()
        .items_center()
        .justify_center()
        .when(picture.is_none(), |el| {
            el.rounded(gpui_kit::rems(palette.radius_md / 15.0))
                .border_1()
                .border_color(cx.theme().border)
                .child(
                    Icon::new(gpui_kit::assets::IconName::Sticker)
                        .with_size(gpui_kit::px(36.0))
                        .text_color(palette.secondary),
                )
        })
        .children(picture);

    // Tap-to-download when queued inbound (both untrusted tap-to-reveal and
    // manual pull while thumbnail is shown).
    if let Some(obj) = object.filter(|o| {
        o.direction == Direction::Inbound && matches!(o.transfer, TransferState::Queued)
    }) {
        let action_sink = sink.scoped(Scope::Block(BlockId::new("object-actions")));
        let object_id = obj.id.clone();
        visual_el = visual_el.cursor_pointer().on_click(move |_, window, cx| {
            action_sink.emit(
                UiEventKind::ObjectActionPressed {
                    object_id: object_id.clone(),
                    action: ObjectAction::Pull,
                },
                window,
                cx,
            );
        });
    }

    let failure = object.and_then(|o| match &o.transfer {
        TransferState::Failed { reason } => Some(reason.clone()),
        _ => None,
    });
    let show_controls = object.is_some_and(|o| {
        matches!(
            o.transfer,
            TransferState::Failed { .. }
                | TransferState::Paused { .. }
                | TransferState::NotDeleted { .. }
                | TransferState::SendStopped
        ) || (!has_preview
            && o.direction == Direction::Inbound
            && matches!(o.transfer, TransferState::Queued))
    });

    v_flex()
        .id("message-sticker")
        .test_support()
        .gap(space(1.))
        .child(visual_el)
        .when_some(failure, |col, reason| {
            let text = if outbound {
                i18n::tr_args(
                    "moment.message.media.not_sent",
                    &[("reason", &i18n::backend_text(&reason))],
                )
            } else {
                i18n::backend_text(&reason)
            };
            col.child(
                div()
                    .id("message-sticker-failure")
                    .role(gpui_kit::Role::Status)
                    .aria_label(text.clone())
                    .text_size(text_caption())
                    .line_height(gpui_kit::relative(CAPTION_LINE))
                    .text_color(crate::tone::text(cx.theme().danger, cx))
                    .child(text)
                    .test_support(),
            )
        })
        .when(show_controls, |col| {
            col.when_some(object, |col, obj| {
                col.child(transfer_actions("sticker", obj, (outbound, download_pause), sink, cx))
            })
        })
}

/// The share a transfer shows, as a whole percent rounded down.
fn share_text(fraction: ramflux_desktop_core::Fraction) -> SharedString {
    i18n::percent(f64::from(fraction.percent()) / 100.0)
}

/// The state line of a file: what its transfer is doing, in the user's
/// words (the media transfer states the clients share).
fn state_text(object: &Object, outbound: bool) -> SharedString {
    let fraction = object.fraction();
    match &object.transfer {
        TransferState::Preparing { fraction } => {
            tr_args("moment.message.media.preparing", &[("percent", &share_text(*fraction))])
        }
        TransferState::Transferring { .. } => match fraction.filter(|f| f.basis_points() > 0) {
            Some(fraction) => tr_args(
                if outbound {
                    "moment.message.media.sending"
                } else {
                    "moment.message.media.downloading"
                },
                &[("percent", &share_text(fraction))],
            ),
            None if outbound => tr("moment.message.media.sending_waiting"),
            None => tr("moment.message.media.downloading_waiting"),
        },
        TransferState::Paused { fraction } => {
            tr_args("moment.message.media.paused", &[("percent", &share_text(*fraction))])
        }
        TransferState::Complete if outbound => tr("moment.message.media.sent"),
        TransferState::Complete => tr("moment.message.media.downloaded"),
        TransferState::Queued => tr("moment.message.media.not_downloaded"),
        // The second line of these goes on its own line
        // ([`may_have_reached`]), never cut off with the row.
        TransferState::NotDeleted { undecided: true } => tr("object.not_deleted"),
        TransferState::SendStopped => tr("object.send_aborted"),
        other => i18n::transfer(other),
    }
}

/// The second line of a send that may have reached the chat (a delete for
/// everyone nothing decided, or a send the desktop stopped itself).
fn may_have_reached(object: &Object) -> Option<SharedString> {
    matches!(
        object.transfer,
        TransferState::NotDeleted { undecided: true } | TransferState::SendStopped
    )
    .then(|| tr("object.may_have_reached"))
}

/// The size line under a transfer's bar: "{done} of {total}" while a share
/// is known.
fn size_progress(object: &Object) -> Option<SharedString> {
    let (fraction, size) = (object.fraction()?, object.size?);
    object.transfer.is_under_way().then(|| {
        tr_args(
            "moment.message.media.size_progress",
            &[
                ("done", &i18n::size(Some(fraction.of_bytes(size)))),
                ("total", &i18n::size(Some(size))),
            ],
        )
    })
}

/// A transfer's bar, drawn in the bubble's own text colour on an outgoing
/// bubble (the default colour does not show on its dark fill).
fn share_bar(
    id: SharedString,
    fraction: ramflux_desktop_core::Fraction,
    label: SharedString,
    outbound: bool,
    cx: &App,
) -> gpui_kit::component::progress::Progress {
    let bar = gpui_kit::component::progress::Progress::new(id)
        .value(fraction.ratio() * 100.0)
        .accessibility_label(label);
    if outbound { bar.color(ramflux_desktop_navigation::palette(cx).outgoing_text) } else { bar }
}

/// A duration as `m:ss` (or `h:mm:ss`), Western digits in every locale.
fn duration_text(millis: u64) -> String {
    let seconds = millis / 1_000;
    let (hours, minutes, seconds) = (seconds / 3_600, (seconds / 60) % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// The box a picture or video is drawn in: from the declared pixels, else
/// the thumbnail's, else 4:3; never changed by the transfer state.
fn box_ratio(row: &MediaView) -> f32 {
    row.facts
        .ratio()
        .or_else(|| {
            row.thumbnail.as_ref().filter(|t| t.width > 0 && t.height > 0).map(|t| {
                // Display only.
                #[allow(clippy::cast_precision_loss)]
                let ratio = t.width as f32 / t.height as f32;
                ratio.clamp(0.5, 2.0)
            })
        })
        .unwrap_or(4.0 / 3.0)
}

/// The content of a picture or video box: the private copy of a finished
/// picture, else the checked thumbnail, else a neutral placeholder; a badge
/// for an animated picture, the duration for a video, and a play mark only
/// on a received video that is downloaded and may be opened (a click on the
/// box then opens it, see [`open_on_click`]).
fn visual_box(
    id: SharedString,
    row: &MediaView,
    object: Option<&Object>,
    (width, height): (f32, f32),
    cx: &App,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let palette = ramflux_desktop_navigation::palette(cx);
    let kind = visual(row, object);
    // The private copy of a finished download, or this device's own file
    // while it is sent.
    let local = object
        .filter(|o| {
            matches!(o.transfer, TransferState::Complete) || o.direction == Direction::Outbound
        })
        .filter(|_| matches!(kind, Visual::Image | Visual::Animated))
        .and_then(|o| o.local_path.clone());
    let picture = match (local, thumbnail_image(row)) {
        (Some(path), _) => Some(
            gpui_kit::img(std::path::PathBuf::from(path))
                .size_full()
                .object_fit(gpui_kit::ObjectFit::Cover)
                .into_any_element(),
        ),
        (None, Some((_, image))) => Some(
            gpui_kit::img(image)
                .size_full()
                .object_fit(gpui_kit::ObjectFit::Cover)
                .into_any_element(),
        ),
        (None, None) => None,
    };
    let placeholder = picture.is_none();
    // The chip sits in the bottom trailing corner: a direction-aware row
    // pushes it to the end, so it mirrors in a right-to-left interface.
    let chip = |text: SharedString| {
        v_flex().absolute().inset_0().p(gpui_kit::px(6.)).child(div().flex_1()).child(
            h_flex().child(div().flex_1()).child(
                div()
                    .px(gpui_kit::px(6.))
                    .rounded(gpui_kit::px(4.))
                    .bg(gpui_kit::black().opacity(0.6))
                    .text_color(gpui_kit::white())
                    .text_size(text_caption())
                    .child(text),
            ),
        )
    };
    div()
        .id(id)
        .relative()
        .flex_none()
        .w(gpui_kit::px(width))
        .h(gpui_kit::px(height))
        .overflow_hidden()
        .rounded(gpui_kit::rems(palette.radius_md / 15.0))
        .bg(palette.incoming_quote)
        .flex()
        .items_center()
        .justify_center()
        .children(picture)
        .when(placeholder && kind != Visual::Video, |el| {
            el.child(
                Icon::new(IconName::File)
                    .with_size(gpui_kit::px(24.))
                    .text_color(palette.incoming_meta),
            )
        })
        .when(kind == Visual::Video, |el| {
            let center_icon = if object.is_some_and(Object::openable) {
                Some(IconName::Play)
            } else if object.is_some_and(|o| o.transfer.is_under_way()) {
                Some(IconName::LoaderCircle)
            } else if object.is_some_and(video_pull_action_needed) {
                Some(IconName::ArrowDown)
            } else {
                None
            };
            el.when_some(center_icon, |el, icon| {
                el.child(
                    div()
                        .absolute()
                        .size(gpui_kit::px(40.))
                        .rounded_full()
                        .bg(gpui_kit::black().opacity(0.55))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::new(icon)
                                .with_size(gpui_kit::px(20.))
                                .text_color(gpui_kit::white()),
                        ),
                )
            })
        })
        .when(kind == Visual::Video, |el| {
            el.when_some(row.facts.duration_ms, |el, millis| {
                el.child(chip(duration_text(millis).into()))
            })
        })
        .when(kind == Visual::Animated, |el| el.child(chip(tr("moment.message.media.gif_badge"))))
}

/// The video Enter opens on a focused message: its one received,
/// downloaded video that may be opened (none when it has no such video or
/// more than one).
pub(super) fn open_target(
    payload: &ramflux_desktop_core::MessagePayload,
    refs: &super::RowRefs,
) -> Option<ObjectId> {
    let mut openable = payload
        .media
        .iter()
        .filter_map(|row| refs.objects.get(&row.object_id))
        .filter(|object| object.openable() && object.is_video());
    let first = openable.next()?;
    openable.next().is_none().then(|| first.id.clone())
}

/// Opens `object` in another app (through the same confirmation as its
/// Open button and its poster).
pub(super) fn emit_open(
    object_id: ObjectId,
    sink: &EventSink,
    window: &mut gpui_kit::Window,
    cx: &mut App,
) {
    sink.scoped(Scope::Block(BlockId::new("object-actions"))).emit(
        UiEventKind::ObjectActionPressed { object_id, action: ObjectAction::Open },
        window,
        cx,
    );
}

/// Action to fetch an undownloaded video (inbound queued/failed, or outbound
/// synced from a sibling device with no local copy yet).
fn video_pull_action(object: &Object) -> Option<ObjectAction> {
    if object.direction == Direction::Inbound {
        match &object.transfer {
            TransferState::Queued => Some(ObjectAction::Pull),
            TransferState::Failed { reason } if !FINAL_REASONS.contains(&reason.as_str()) => {
                Some(ObjectAction::Retry)
            }
            _ => None,
        }
    } else if object.local_path.is_none() {
        match &object.transfer {
            TransferState::Complete => Some(ObjectAction::Pull),
            TransferState::Failed { reason } if !FINAL_REASONS.contains(&reason.as_str()) => {
                Some(ObjectAction::Retry)
            }
            _ => None,
        }
    } else {
        None
    }
}

fn video_pull_action_needed(object: &Object) -> bool {
    video_pull_action(object).is_some()
}

/// A click on a video box opens it when ready (inbound or outbound), or pulls
/// (or retries) an undownloaded video and arms auto-open on completion.
fn open_on_click(
    target: gpui_kit::Stateful<gpui_kit::Div>,
    kind: Visual,
    object: Option<&Object>,
    sink: &EventSink,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let Some(object) = object else { return target };
    if object.openable() {
        let sink = sink.clone();
        let object_id = object.id.clone();
        return target
            .cursor_pointer()
            .on_click(move |_, window, cx| emit_open(object_id.clone(), &sink, window, cx));
    }
    if kind == Visual::Video
        && let Some(action) = video_pull_action(object)
    {
        let sink = sink.scoped(Scope::Block(BlockId::new(VIDEO_OPEN_PULL_BLOCK)));
        let object_id = object.id.clone();
        return target.cursor_pointer().on_click(move |_, window, cx| {
            sink.emit(
                UiEventKind::ObjectActionPressed {
                    object_id: object_id.clone(),
                    action: action.clone(),
                },
                window,
                cx,
            );
        });
    }
    target
}

/// The colour of a failure line: the bubble's own text colour on an
/// outgoing bubble (red would not reach 4.5:1 on its fill; the alert glyph
/// keeps the red), red on an incoming one.
fn failure_color(outbound: bool, cx: &App) -> gpui_kit::Hsla {
    if outbound {
        ramflux_desktop_navigation::palette(cx).outgoing_text
    } else {
        crate::tone::text(cx.theme().danger, cx)
    }
}

/// The line height of a caption-size line that may wrap.
const CAPTION_LINE: f32 = 1.3;

/// An album: up to 16 pictures and videos in a grid of square tiles, each
/// with its own state over it, then one line for the whole message (the
/// share or state of its first file, and its actions).
fn album_grid(
    visuals: &[(usize, &MediaView)],
    refs: &super::RowRefs,
    outbound: bool,
    sink: &EventSink,
    cx: &App,
) -> impl IntoElement {
    let columns: usize = match visuals.len() {
        2 | 4 => 2,
        _ => 3,
    };
    // Display only: at most 3 columns.
    #[allow(clippy::cast_precision_loss)]
    let gaps = (columns - 1) as f32 * ALBUM_GAP_PX;
    #[allow(clippy::cast_precision_loss)]
    let tile = (MEDIA_WIDTH_PX - gaps) / columns as f32;
    let count = visuals.len().to_string();
    let label = tr_args("moment.message.media.album", &[("count", &count)]);
    let tiles = visuals.iter().map(|(index, row)| {
        let object = refs.objects.get(&row.object_id);
        let overlay = object.filter(|o| !matches!(o.transfer, TransferState::Complete)).map(|o| {
            let text = match &o.transfer {
                TransferState::Queued if !outbound => i18n::size(o.size).into(),
                _ => o.fraction().map_or_else(|| state_text(o, outbound), share_text),
            };
            // Top leading corner, mirrored with the interface direction.
            div().absolute().inset_0().p(gpui_kit::px(4.)).child(
                h_flex().child(
                    div()
                        .px(gpui_kit::px(4.))
                        .rounded(gpui_kit::px(4.))
                        .bg(gpui_kit::black().opacity(0.6))
                        .text_color(gpui_kit::white())
                        .text_size(text_caption())
                        .child(text),
                ),
            )
        });
        let name = row.name.clone();
        let mut tile_box = visual_box(
            SharedString::from(format!("message-album-tile-{index}")),
            row,
            object,
            (tile, tile),
            cx,
        )
        .aria_label(i18n::labeled(
            &name,
            &object.map_or_else(|| tr("moment.message.attachment"), |o| state_text(o, outbound)),
        ))
        .children(overlay);
        let kind = visual(row, object);
        tile_box = open_on_click(tile_box, kind, object, sink);
        if kind != Visual::Video
            && let Some(object) = object.filter(|o| {
                o.direction == Direction::Inbound && matches!(o.transfer, TransferState::Queued)
            })
        {
            let sink = sink.scoped(Scope::Block(BlockId::new("object-actions")));
            let object_id = object.id.clone();
            tile_box = tile_box.cursor_pointer().on_click(move |_, window, cx| {
                sink.emit(
                    UiEventKind::ObjectActionPressed {
                        object_id: object_id.clone(),
                        action: ObjectAction::Pull,
                    },
                    window,
                    cx,
                );
            });
        }
        tile_box.test_support()
    });
    let lead = visuals.first().and_then(|(_, row)| refs.objects.get(&row.object_id));
    // Received files not downloaded yet: one Download takes them all.
    let queued: Vec<ObjectId> = visuals
        .iter()
        .filter_map(|(_, row)| refs.objects.get(&row.object_id))
        .filter(|o| {
            o.direction == Direction::Inbound && matches!(o.transfer, TransferState::Queued)
        })
        .map(|o| o.id.clone())
        .collect();
    let status = lead.map(|object| {
        let text = state_text(object, outbound);
        let failure = match &object.transfer {
            TransferState::Failed { reason } => Some(reason.clone()),
            _ => None,
        };
        let line = match &failure {
            Some(reason) if outbound => i18n::tr_args(
                "moment.message.media.not_sent",
                &[("reason", &i18n::backend_text(reason))],
            ),
            Some(reason) => i18n::backend_text(reason),
            // The album's line wraps, so both lines are read in full.
            None => match may_have_reached(object) {
                Some(second) => format!("{text} {second}").into(),
                None => text,
            },
        };
        v_flex()
            .gap(space(1.))
            .when_some(object.fraction().filter(|_| object.transfer.is_under_way()), |col, f| {
                col.child(share_bar(
                    "message-album-progress".into(),
                    f,
                    label.clone(),
                    outbound,
                    cx,
                ))
            })
            .child(
                div()
                    .id("message-album-status")
                    .role(gpui_kit::Role::Status)
                    .aria_label(line.clone())
                    .text_size(text_caption())
                    .line_height(gpui_kit::relative(CAPTION_LINE))
                    .text_color(if failure.is_some() {
                        failure_color(outbound, cx)
                    } else if outbound {
                        ramflux_desktop_navigation::palette(cx).outgoing_meta
                    } else {
                        cx.theme().muted_foreground
                    })
                    .child(line)
                    .test_support(),
            )
            .child(if queued.is_empty() {
                transfer_actions("album", object, (outbound, refs.download_pause), sink, cx)
            } else {
                download_all(&queued, sink, cx)
            })
    });
    v_flex()
        .id("message-album")
        .aria_label(label)
        .gap(space(1.))
        .child(
            h_flex()
                .flex_wrap()
                .w(gpui_kit::px(MEDIA_WIDTH_PX))
                .gap(gpui_kit::px(ALBUM_GAP_PX))
                .children(tiles),
        )
        .children(status)
        .test_support()
}

/// The Download of an album: every file of it not downloaded yet.
fn download_all(objects: &[ObjectId], sink: &EventSink, cx: &App) -> gpui_kit::Div {
    let sink = sink.scoped(Scope::Block(BlockId::new("object-actions")));
    let objects = objects.to_vec();
    h_flex().child(
        Button::new("message-media-download-album")
            .xsmall()
            .design_primary(cx)
            .icon(IconName::ArrowDown)
            .design_label(tr("moment.message.media.download"))
            .on_click(move |_, window, cx| {
                for object_id in &objects {
                    sink.emit(
                        UiEventKind::ObjectActionPressed {
                            object_id: object_id.clone(),
                            action: ObjectAction::Pull,
                        },
                        window,
                        cx,
                    );
                }
            }),
    )
}

/// The actions a file's transfer state allows (`scope` keeps the ids of
/// the rows of one message apart).
fn transfer_actions(
    scope: &str,
    object: &Object,
    (outbound, download_pause): (bool, bool),
    sink: &EventSink,
    cx: &App,
) -> gpui_kit::Div {
    let action_sink = sink.scoped(Scope::Block(BlockId::new("object-actions")));
    let emit = |action: ObjectAction| {
        let sink = action_sink.clone();
        let object_id = object.id.clone();
        move |_: &gpui_kit::ClickEvent, window: &mut gpui_kit::Window, cx: &mut App| {
            sink.emit(
                UiEventKind::ObjectActionPressed {
                    object_id: object_id.clone(),
                    action: action.clone(),
                },
                window,
                cx,
            );
        }
    };
    let id = |what: &str| SharedString::from(format!("message-media-{what}-{scope}"));
    let mut actions = h_flex().gap(space(2.)).flex_wrap();
    match &object.transfer {
        TransferState::Queued if object.direction == Direction::Inbound => {
            actions = actions.child(
                Button::new(id("download"))
                    .xsmall()
                    .design_primary(cx)
                    .icon(IconName::ArrowDown)
                    .design_label(tr("moment.message.media.download"))
                    .accessibility_label(tr_args(
                        "moment.message.media.download_named",
                        &[("name", &object.label())],
                    ))
                    .on_click(emit(ObjectAction::Pull)),
            );
        }
        // A download waiting for its turn can only be cancelled.
        TransferState::Transferring { .. }
        | TransferState::Preparing { .. }
        | TransferState::Waiting => {
            // A send pauses while it uploads; a download once the local
            // service has the download form of the pause.
            if (outbound || download_pause)
                && matches!(object.transfer, TransferState::Transferring { .. })
            {
                actions = actions.child(
                    Button::new(id("pause"))
                        .xsmall()
                        .design_secondary(cx)
                        .icon(IconName::Pause)
                        .design_label(tr("moment.message.media.pause"))
                        .on_click(emit(ObjectAction::Pause)),
                );
            }
            actions = actions.child(
                Button::new(id("cancel"))
                    .xsmall()
                    .design_secondary(cx)
                    .design_label(tr("moment.message.media.cancel"))
                    .on_click(emit(ObjectAction::Cancel)),
            );
        }
        TransferState::Paused { .. } => {
            actions = actions
                .child(
                    Button::new(id("resume"))
                        .xsmall()
                        // An outgoing bubble's own fill hides the primary role.
                        .when(outbound, |button| button.design_secondary(cx))
                        .when(!outbound, |button| button.design_primary(cx))
                        .icon(IconName::Play)
                        .design_label(tr("moment.message.media.resume"))
                        .on_click(emit(ObjectAction::Resume)),
                )
                .child(
                    Button::new(id("cancel"))
                        .xsmall()
                        .design_secondary(cx)
                        .design_label(tr("moment.message.media.cancel"))
                        .on_click(emit(ObjectAction::Cancel)),
                );
        }
        TransferState::Failed { reason } if !FINAL_REASONS.contains(&reason.as_str()) => {
            if reason == NO_HOME_REASON {
                actions = actions.child(
                    Button::new(id("cards"))
                        .xsmall()
                        .when(outbound, |button| button.design_secondary(cx))
                        .when(!outbound, |button| button.design_primary(cx))
                        .design_label(tr("moment.message.media.exchange_cards"))
                        .on_click(|_, window, cx| {
                            window.dispatch_action(
                                crate::workspace::DockTool::Contacts.toggle_action(),
                                cx,
                            );
                        }),
                );
            }
            actions = actions.child(
                Button::new(id("retry"))
                    .xsmall()
                    .design_secondary(cx)
                    .icon(IconName::RotateCw)
                    .design_label(tr("moment.object.retry"))
                    .on_click(emit(ObjectAction::Retry)),
            );
        }
        // A delete for everyone that did not finish: Retry, or remove it
        // from this device (confirmed first).
        TransferState::NotDeleted { .. } => {
            actions = actions
                .child(
                    Button::new(id("retry"))
                        .xsmall()
                        .design_secondary(cx)
                        .icon(IconName::RotateCw)
                        .design_label(tr("moment.object.retry"))
                        .on_click(emit(ObjectAction::Retry)),
                )
                .child(
                    Button::new(id("remove"))
                        .xsmall()
                        .design_secondary(cx)
                        .design_label(tr("moment.message.media.remove_local"))
                        .on_click(emit(ObjectAction::Remove)),
                );
        }
        // A send the client stopped itself: Delete for everyone (confirmed
        // first) or remove it from this device; no Retry.
        TransferState::SendStopped => {
            actions = actions
                .child(
                    Button::new(id("delete"))
                        .xsmall()
                        .design_secondary(cx)
                        .design_label(tr("confirm.media.delete_accept"))
                        .on_click(emit(ObjectAction::Cancel)),
                )
                .child(
                    Button::new(id("remove"))
                        .xsmall()
                        .design_secondary(cx)
                        .design_label(tr("moment.message.media.remove_local"))
                        .on_click(emit(ObjectAction::Remove)),
                );
        }
        TransferState::Complete if object.local_path.is_some() => {
            // Any complete local file verified as safe (playable video or
            // non-executable attachment) may be opened.
            if object.openable() {
                actions = actions.child(
                    Button::new(id("open"))
                        .xsmall()
                        .when(outbound, |button| button.design_secondary(cx))
                        .when(!outbound, |button| button.design_primary(cx))
                        .icon(if object.is_video() { IconName::Play } else { IconName::File })
                        .design_label(tr("moment.message.media.open"))
                        .on_click(emit(ObjectAction::Open)),
                );
            }
            actions = actions.child(
                Button::new(id("save"))
                    .xsmall()
                    .design_secondary(cx)
                    .design_label(tr("moment.object.save"))
                    .on_click(super::object_transfer::save_with_dialog(&action_sink, object)),
            );
        }
        _ => {}
    }
    actions
}

/// A file of a message with its object: its picture or video box (a
/// single one), the file row with its size and state, the share while it
/// moves, the reason when it failed, and the actions its state allows.
fn media_file(
    index: usize,
    row: &MediaView,
    object: &Object,
    (outbound, download_pause): (bool, bool),
    sink: &EventSink,
    cx: &App,
) -> impl IntoElement {
    let name: SharedString = object
        .name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        // A file name never carries directional controls (a spoofed
        // extension); it is shown as it reads.
        .map_or_else(
            || tr("moment.message.attachment"),
            |name| crate::i18n::bidi::strip_controls(name).into_owned().into(),
        );
    let fraction = object.fraction().filter(|_| object.transfer.is_under_way());
    let waiting = matches!(object.transfer, TransferState::Transferring { .. })
        && fraction.is_none_or(|f| f.basis_points() == 0);
    let failure = match &object.transfer {
        TransferState::Failed { reason } => Some(reason.clone()),
        _ => None,
    };
    let state = state_text(object, outbound);
    // While a share is known the row says what moves and the size line goes
    // under the bar; otherwise the row reads "<size> · <state>".
    let progress_line = size_progress(object);
    let detail = if progress_line.is_some() {
        state.to_string()
    } else {
        i18n::join(&i18n::size(object.size), &state).to_string()
    };
    let second = may_have_reached(object);
    // The row reads as one element, both lines included.
    let label = match &second {
        Some(second) => format!("{} {second}", i18n::join(&name, &detail)),
        None => i18n::join(&name, &detail).to_string(),
    };
    let muted = if outbound {
        ramflux_desktop_navigation::palette(cx).outgoing_meta
    } else {
        cx.theme().muted_foreground
    };
    let kind = visual(row, Some(object));
    let image = (kind != Visual::File).then(|| {
        let ratio = box_ratio(row);
        let id = SharedString::from(format!("message-media-image-{index}"));
        let aria = tr_args(
            match kind {
                Visual::Video => "moment.message.media.video",
                Visual::Animated => "moment.message.media.animated",
                _ => "moment.message.media.image",
            },
            &[("name", &name)],
        );
        let picture =
            visual_box(id, row, Some(object), (MEDIA_WIDTH_PX, MEDIA_WIDTH_PX / ratio), cx)
                .aria_label(aria);
        open_on_click(picture, kind, Some(object), sink).test_support()
    });
    let danger = crate::tone::text(cx.theme().danger, cx);
    v_flex()
        .id(SharedString::from(format!("message-media-{index}")))
        .aria_label(label)
        .min_w(gpui_kit::px(MEDIA_WIDTH_PX))
        .w_full()
        .gap(space(1.))
        .children(image)
        .child(file_row(
            name.clone(),
            detail.into(),
            outbound,
            h_flex()
                .when(waiting, |row| row.child(Icon::new(IconName::LoaderCircle).xsmall()))
                .when(failure.is_some(), |row| {
                    row.child(Icon::new(IconName::TriangleAlert).xsmall().text_color(danger))
                }),
            cx,
        ))
        .when_some(fraction.filter(|f| f.basis_points() > 0 || !waiting), |col, fraction| {
            col.child(share_bar(
                SharedString::from(format!("message-media-progress-{index}")),
                fraction,
                name.clone(),
                outbound,
                cx,
            ))
            .children(progress_line.map(|line| {
                div()
                    .id(SharedString::from(format!("message-media-size-{index}")))
                    .text_size(text_caption())
                    .text_color(muted)
                    .child(line)
                    .test_support()
            }))
        })
        .when_some(second, |col, second| {
            col.child(
                div()
                    .id(SharedString::from(format!("message-media-note-{index}")))
                    .text_size(text_caption())
                    .line_height(gpui_kit::relative(CAPTION_LINE))
                    .text_color(muted)
                    .child(second)
                    .test_support(),
            )
        })
        .when_some(failure, |col, reason| {
            let text = if outbound {
                i18n::tr_args(
                    "moment.message.media.not_sent",
                    &[("reason", &i18n::backend_text(&reason))],
                )
            } else {
                i18n::backend_text(&reason)
            };
            col.child(
                div()
                    .id(SharedString::from(format!("message-media-failure-{index}")))
                    .role(gpui_kit::Role::Status)
                    .aria_label(text.clone())
                    .text_size(text_caption())
                    .line_height(gpui_kit::relative(CAPTION_LINE))
                    .text_color(failure_color(outbound, cx))
                    .child(text)
                    .test_support(),
            )
        })
        .when_some(object.saved_to.clone(), |col, path| {
            col.child(
                div()
                    .text_size(text_caption())
                    .child(tr_args("moment.object.saved_to", &[("path", &path)])),
            )
        })
        .child(transfer_actions(&index.to_string(), object, (outbound, download_pause), sink, cx))
        .test_support()
}

/// One media row of a v1 message: the file name and facts, the thumbnail
/// only when the policy kept one, and the reason when the object cannot be
/// opened.
fn media_row(index: usize, row: &MediaView, cx: &App) -> impl IntoElement {
    let name = if row.name.trim().is_empty() {
        tr("moment.message.attachment")
    } else {
        SharedString::from(row.name.clone())
    };
    let state = match row.state {
        MediaState::Available => None,
        MediaState::Revoked => Some(tr("moment.message.media.revoked")),
        MediaState::Unavailable => Some(tr("moment.message.media.unavailable")),
    };
    let detail = match &state {
        Some(state) => i18n::join(&i18n::size(Some(row.size)), state).to_string(),
        None => i18n::size(Some(row.size)),
    };
    let label = i18n::join(&name, &detail).to_string();
    let thumbnail = thumbnail_image(row);
    let thumbnail = thumbnail.map(|(thumbnail, image)| {
        div()
            .id(SharedString::from(format!("message-media-thumbnail-{index}")))
            .aria_label(tr_args("moment.message.media.thumbnail", &[("name", &name)]))
            .child(
                gpui_kit::img(image)
                    .max_w(gpui_kit::px(f32::from(u16::try_from(thumbnail.width).unwrap_or(512))))
                    .max_h(gpui_kit::px(f32::from(u16::try_from(thumbnail.height).unwrap_or(512)))),
            )
            .test_support()
    });
    v_flex()
        .id(SharedString::from(format!("message-media-{index}")))
        .aria_label(label)
        .gap(space(1.))
        .children(thumbnail)
        .child(file_row(name, detail.into(), false, div(), cx))
        .test_support()
}

/// A file row (design `B24`): a 40 px icon tile, the name in the body size
/// over its facts in the meta size, and trailing state.
fn file_row(
    name: SharedString,
    detail: SharedString,
    outbound: bool,
    trailing: impl IntoElement,
    cx: &App,
) -> impl IntoElement {
    let palette = ramflux_desktop_navigation::palette(cx);
    let (background, text, meta) = if outbound {
        (palette.outgoing_quote, palette.outgoing_text, palette.outgoing_meta)
    } else {
        (palette.incoming_quote, palette.text, palette.incoming_meta)
    };
    h_flex()
        .w_full()
        .min_w_0()
        .gap(space(2.))
        .p(space(2.))
        .rounded(gpui_kit::rems(palette.radius_md / 15.0))
        .bg(background)
        .child(
            div()
                .flex_none()
                .size(gpui_kit::rems(40.0 / 15.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(gpui_kit::rems(palette.radius_sm / 15.0))
                .bg(palette.surface_white)
                .text_color(palette.text)
                .child(Icon::new(IconName::FileText).with_size(gpui_kit::px(20.))),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .text_size(gpui_kit::rems(palette.size_body / 15.0))
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(text)
                        .child(name),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(gpui_kit::rems(palette.size_meta / 15.0))
                        .text_color(meta)
                        .child(detail),
                ),
        )
        .child(trailing)
}

/// Maximum inline message thumbnails cached in memory (FIFO eviction).
const THUMBNAIL_CACHE_CAP: usize = 256;

#[derive(Hash, PartialEq, Eq, Clone)]
struct ThumbnailCacheKey {
    object_id: ObjectId,
    bytes_hash: u64,
    bytes_len: usize,
}

struct ThumbnailCache {
    map: std::collections::HashMap<ThumbnailCacheKey, std::sync::Arc<gpui_kit::Image>>,
    order: std::collections::VecDeque<ThumbnailCacheKey>,
}

static THUMBNAIL_CACHE: parking_lot::Mutex<Option<ThumbnailCache>> = parking_lot::Mutex::new(None);

fn thumbnail_cache_key(object_id: &ObjectId, bytes: &[u8]) -> ThumbnailCacheKey {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::hash::DefaultHasher::new();
    bytes.hash(&mut hasher);
    ThumbnailCacheKey {
        object_id: object_id.clone(),
        bytes_hash: hasher.finish(),
        bytes_len: bytes.len(),
    }
}

/// The thumbnail of a row and its cached `Arc<Image>`. It is decoded as what
/// its own bytes are, not as the file's type: a JPEG attachment can carry a
/// PNG preview. Caching avoids cloning `Vec<u8>` and allocating `Image` every
/// frame.
fn thumbnail_image(
    row: &MediaView,
) -> Option<(&ramflux_desktop_core::Thumbnail, std::sync::Arc<gpui_kit::Image>)> {
    let thumbnail = row.thumbnail.as_ref()?;
    let format = image_format(&thumbnail.bytes)?;
    let key = thumbnail_cache_key(&row.object_id, &thumbnail.bytes);
    let mut guard = THUMBNAIL_CACHE.lock();
    let cache = guard.get_or_insert_with(|| ThumbnailCache {
        map: std::collections::HashMap::new(),
        order: std::collections::VecDeque::new(),
    });
    if let Some(cached) = cache.map.get(&key) {
        return Some((thumbnail, std::sync::Arc::clone(cached)));
    }
    let image = std::sync::Arc::new(gpui_kit::Image::from_bytes(format, thumbnail.bytes.clone()));
    while cache.order.len() >= THUMBNAIL_CACHE_CAP {
        if let Some(evicted) = cache.order.pop_front() {
            cache.map.remove(&evicted);
        }
    }
    cache.order.push_back(key.clone());
    cache.map.insert(key, std::sync::Arc::clone(&image));
    Some((thumbnail, image))
}

/// The codec of encoded image bytes, from their signature.
fn image_format(bytes: &[u8]) -> Option<gpui_kit::ImageFormat> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        Some(gpui_kit::ImageFormat::Png)
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some(gpui_kit::ImageFormat::Jpeg)
    } else if bytes.len() >= 12
        && bytes.get(..4) == Some(b"RIFF".as_slice())
        && bytes.get(8..12) == Some(b"WEBP".as_slice())
    {
        Some(gpui_kit::ImageFormat::Webp)
    } else {
        None
    }
}

/// The message text style (boards 00B, 02, H04): the body size on a 24 px
/// line, with the 8 px bubble inset a one-line bubble is 40 px high.
pub(crate) fn message_style() -> TextStyle {
    style::body().line(MESSAGE_LINE_PX)
}

/// The message line of the boards.
const MESSAGE_LINE_PX: f32 = 24.0;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ramflux_desktop_test::v1_fixtures::{REAL_JPEG, REAL_PNG, REAL_WEBP};

    use super::*;

    /// Whether the image decoder accepts `bytes` as the format found in them.
    fn decodes(bytes: &[u8]) -> bool {
        let renderer = gpui_kit::SvgRenderer::new(Arc::new(crate::AppAssets));
        image_format(bytes)
            .map(|format| gpui_kit::Image::from_bytes(format, bytes.to_vec()))
            .is_some_and(|image| image.to_image_data(renderer).is_ok())
    }

    /// Enter opens the one received, downloaded video that checked out;
    /// none when it is not openable or when there are two.
    #[test]
    fn enter_opens_only_a_single_openable_video() {
        let video = |id: &str, playable: bool| Object {
            id: ObjectId::new(id),
            name: Some("clip.mp4".to_owned()),
            size: Some(10),
            direction: Direction::Inbound,
            transfer: TransferState::Complete,
            saved_to: None,
            preview: None,
            mime: Some("video/mp4".to_owned()),
            local_path: Some(format!("/media/{id}")),
            playable,
            safe_open: false,
        };
        let row = |id: &str| MediaView {
            object_id: ObjectId::new(id),
            name: "clip.mp4".to_owned(),
            mime: "video/mp4".to_owned(),
            size: 10,
            state: MediaState::Available,
            thumbnail: None,
            facts: ramflux_desktop_core::MediaFacts::default(),
        };
        let mut refs = super::super::RowRefs::default();
        refs.objects.insert(ObjectId::new("v1"), video("v1", true));
        refs.objects.insert(ObjectId::new("v2"), video("v2", false));
        let one = MessagePayload { media: vec![row("v1"), row("v2")], ..MessagePayload::default() };
        assert_eq!(open_target(&one, &refs), Some(ObjectId::new("v1")));
        let unchecked = MessagePayload { media: vec![row("v2")], ..MessagePayload::default() };
        assert_eq!(open_target(&unchecked, &refs), None, "content did not check out");
        refs.objects.insert(ObjectId::new("v2"), video("v2", true));
        assert_eq!(open_target(&one, &refs), None, "two videos: Enter does not choose");
    }

    #[test]
    fn real_png_jpeg_and_webp_thumbnails_decode_as_their_own_codec() {
        assert!(decodes(REAL_PNG), "png");
        assert!(decodes(REAL_JPEG), "jpeg");
        assert!(decodes(REAL_WEBP), "webp");
    }

    #[test]
    fn a_jpeg_attachment_with_a_png_preview_decodes_the_preview() {
        let row = MediaView {
            object_id: ramflux_desktop_core::ObjectId::new("o-1"),
            name: "photo.jpg".to_owned(),
            mime: "image/jpeg".to_owned(),
            size: 5,
            state: MediaState::Available,
            thumbnail: Some(ramflux_desktop_core::Thumbnail {
                width: 1,
                height: 1,
                bytes: REAL_PNG.to_vec(),
            }),
            facts: ramflux_desktop_core::MediaFacts::default(),
        };
        let (_, image) = thumbnail_image(&row).expect("a thumbnail image");
        let renderer = gpui_kit::SvgRenderer::new(Arc::new(crate::AppAssets));
        assert!(image.to_image_data(renderer).is_ok(), "the PNG preview decodes");
    }

    #[test]
    fn the_codec_follows_the_thumbnail_bytes_not_the_file_type() {
        // A JPEG attachment carrying a PNG preview: the preview is a PNG.
        assert!(matches!(image_format(REAL_PNG), Some(gpui_kit::ImageFormat::Png)));
        assert!(matches!(image_format(REAL_JPEG), Some(gpui_kit::ImageFormat::Jpeg)));
        assert!(image_format(b"not an image").is_none());
    }

    #[test]
    fn thumbnail_image_returns_cached_arc_for_same_object_and_bytes() {
        let row = MediaView {
            object_id: ramflux_desktop_core::ObjectId::new("o-cached-arc"),
            name: "photo.png".to_owned(),
            mime: "image/png".to_owned(),
            size: 5,
            state: MediaState::Available,
            thumbnail: Some(ramflux_desktop_core::Thumbnail {
                width: 1,
                height: 1,
                bytes: REAL_PNG.to_vec(),
            }),
            facts: ramflux_desktop_core::MediaFacts::default(),
        };
        let (_, first) = thumbnail_image(&row).expect("first");
        let (_, second) = thumbnail_image(&row).expect("second");
        assert!(Arc::ptr_eq(&first, &second), "cached thumbnail Arc reused across frames");
    }
}
